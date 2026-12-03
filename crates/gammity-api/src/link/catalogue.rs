//! `GET /link/v1/streams/{id}` (the descriptor) and `GET /link/v1/catalogue` (what a peer may
//! see), AD-72 points 4 and 8.
//!
//! Both read the facts and generations the tick recorded ([`super::generation`]); a request
//! collects nothing. A stream outside the peer's grant is `404`, the same answer as an
//! unknown id, and is absent from the catalogue.

use std::io::Write;

use axum::Extension;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use flate2::Compression;
use flate2::write::GzEncoder;
use gammity_config::model::LinkShare;
use serde::Deserialize;

use super::descriptor::{self, MAX_DESCRIPTOR_BYTES};
use super::generation::Snapshot;
use super::grants::{self, ShareSet};
use super::not_found;
use crate::ApiState;
use crate::dto::{LinkCatalogueEntry, LinkCataloguePage};
use crate::peer::{PeerSender, refuse};

/// Most entries of one catalogue page.
pub const PAGE_MAX: usize = 500;

/// The entity tag of a descriptor: its generation and the peer's share of the stream (the
/// same generation reads differently with a different share).
#[must_use]
pub fn etag(generation: u64, share: ShareSet) -> String {
    format!("\"{generation}-{:x}\"", share.bits())
}

/// Whether `If-None-Match` names `etag` (or everything).
fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(str::trim)
                .any(|candidate| candidate == "*" || candidate == etag)
        })
}

fn json_with_etag(status: StatusCode, etag: &str, body: Vec<u8>) -> Response {
    let mut r = Response::new(axum::body::Body::from(body));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    r
}

/// `GET /link/v1/streams/{id}`.
pub(crate) async fn describe(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let link = api.link();
    let config = link.served_now(&api);
    link.ensure_current(&config);
    // The old id of a renamed stream reaches it for a while; the descriptor then names the
    // new id, which tells the peer to follow (see `super::renames`).
    let requested = id;
    let id = link.renames().resolve(&config, &requested);
    let renamed = id != requested;
    // The grant is read from the config of this very moment, not from the last tick: a
    // stream that left the peer's grant is gone at once.
    let (Some(peer), Some(stream)) = (grants::peer(&config, &sender.0), config.stream(&id)) else {
        return not_found();
    };
    let peer = &*peer;
    if !grants::visible(peer, stream) {
        return not_found();
    }
    link.renames().read(&config, &sender.0, &requested, &id);
    let share = grants::share(peer, stream, grants::facilities(stream));
    let Some(snapshot) = link.generations().snapshot(&id) else {
        return not_found();
    };
    // A changed filter is a new document for the same generation: it is part of the tag.
    let output_filter = grants::link_output(stream).map(|o| &o.filter);
    let filters: Vec<&gammity_config::model::ComponentFilter> = output_filter
        .into_iter()
        .chain([&peer.filter])
        .filter(|f| !f.is_empty())
        .collect();
    let filter_tag =
        gammity_output::filter::combined(filters.iter().copied()).map_or(0, |f| f.fingerprint());
    let mut tag = if filter_tag == 0 {
        etag(snapshot.generation, share)
    } else {
        format!(
            "\"{}-{:x}-{filter_tag:x}\"",
            snapshot.generation,
            share.bits()
        )
    };
    // The answer for an old id is another document than the one cached under it.
    if renamed {
        tag.insert_str(1, "renamed-");
    }
    if not_modified(request.headers(), &tag) {
        return json_with_etag(StatusCode::NOT_MODIFIED, &tag, Vec::new());
    }
    let mut descriptor = descriptor::build(
        &snapshot.facts,
        snapshot.generation,
        snapshot.ranges_generation,
        share,
        &link.instance(&config),
    );
    descriptor::apply_filter(&mut descriptor, &filters);
    match serde_json::to_vec(&descriptor) {
        Ok(body) if body.len() <= MAX_DESCRIPTOR_BYTES => {
            json_with_etag(StatusCode::OK, &tag, body)
        }
        _ => {
            tracing::error!(stream = %id, "a link descriptor is too large or cannot be encoded");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "descriptor",
                "the descriptor cannot be made",
            )
        }
    }
}

/// The query of the catalogue.
#[derive(Debug, Deserialize)]
pub(crate) struct CatalogueQuery {
    /// Continue after this id (the `next` of the previous page).
    cursor: Option<String>,
    /// Entries per page (at most [`PAGE_MAX`]).
    limit: Option<usize>,
}

/// The catalogue entry of one stream for a peer whose effective share is `share`.
#[must_use]
pub fn entry(id: &str, snapshot: &Snapshot, share: ShareSet) -> LinkCatalogueEntry {
    let facts = &snapshot.facts;
    let f = &*facts.fixed;
    let meta = share.contains(LinkShare::Meta);
    LinkCatalogueEntry {
        id: id.to_owned(),
        generation: snapshot.generation,
        on_air: facts.dynamic.on_air,
        name: meta.then(|| f.name.clone()),
        category: f.category.clone().filter(|_| meta),
        tags: if meta { f.tags.clone() } else { Vec::new() },
        epg: f.epg.is_some() && share.contains(LinkShare::Epg),
        preview: f.preview.is_some() && share.contains(LinkShare::Preview),
        dvr: f.dvr.is_some()
            && (share.contains(LinkShare::Dvr) || share.contains(LinkShare::DvrMirror)),
        codecs: if share.contains(LinkShare::Ts) {
            descriptor::codecs(facts)
        } else {
            Vec::new()
        },
    }
}

/// Compresses `body` when the peer accepts gzip. The answer is signed over the bytes on the
/// wire, so the compressed bytes are what the signature covers.
fn maybe_gzip(headers: &HeaderMap, body: Vec<u8>) -> Response {
    let accepts = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|e| e.trim().starts_with("gzip")));
    let mut r = Response::new(axum::body::Body::empty());
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if accepts {
        let mut encoder = GzEncoder::new(Vec::with_capacity(body.len() / 4), Compression::fast());
        if encoder.write_all(&body).is_ok()
            && let Ok(compressed) = encoder.finish()
        {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            *r.body_mut() = axum::body::Body::from(compressed);
            return r;
        }
    }
    *r.body_mut() = axum::body::Body::from(body);
    r
}

/// `GET /link/v1/catalogue?cursor=&limit=`.
pub(crate) async fn catalogue(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    Query(query): Query<CatalogueQuery>,
    request: Request,
) -> Response {
    let link = api.link();
    let config = link.served_now(&api);
    link.ensure_current(&config);
    if grants::peer(&config, &sender.0).is_none() {
        return not_found();
    }
    if query.cursor.as_ref().is_some_and(|c| c.len() > 128) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_cursor",
            "the cursor is too long",
        );
    }
    let limit = query.limit.unwrap_or(PAGE_MAX).clamp(1, PAGE_MAX);
    let gens = link.generations();
    // The watch cursor is read first: whatever changes while the pages are read is told by
    // the watch again.
    let cursor = gens.cursor();
    let (page, next) = gens.page(&sender.0, query.cursor.as_deref(), limit);
    let answer = LinkCataloguePage {
        catalogue_generation: gens.catalogue_generation(&sender.0),
        cursor,
        epg_revision: link.epg_revision(&api),
        streams: page
            .iter()
            .map(|(id, snapshot, share)| entry(id, snapshot, *share))
            .collect(),
        next,
    };
    match serde_json::to_vec(&answer) {
        Ok(body) => maybe_gzip(request.headers(), body),
        Err(_) => refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalogue",
            "the catalogue cannot be made",
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::Read;
    use std::sync::Arc;

    use super::*;
    use crate::link::descriptor::{DynamicFacts, FixedFacts, StreamFacts};

    fn snapshot(on_air: bool) -> Snapshot {
        let config: gammity_config::model::Config = serde_json::from_str(
            r#"{ "version": 1, "streams": [ { "id": "ch1", "name": "Channel 1", "category": "tv",
                "tags": ["hd"],
                "inputs": [{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }],
                "outputs": [{ "type": "preview", "id": "pv" }],
                "epg": { "source": "s", "channel": "c" } } ] }"#,
        )
        .unwrap();
        Snapshot {
            facts: Arc::new(StreamFacts {
                fixed: Arc::new(FixedFacts::from_config(&config, &config.streams[0])),
                dynamic: DynamicFacts {
                    on_air,
                    ..DynamicFacts::default()
                },
            }),
            generation: 7,
            ranges_generation: 1,
        }
    }

    #[test]
    fn entries_follow_the_share() {
        let all = entry("ch1", &snapshot(true), ShareSet::all());
        assert_eq!(all.name.as_deref(), Some("Channel 1"));
        assert!(
            all.on_air && all.epg && all.preview && !all.dvr,
            "no DVR on this stream"
        );

        let basics = entry(
            "ch1",
            &snapshot(false),
            ShareSet::of(&LinkShare::DEFAULT_PEER),
        );
        assert!(!basics.on_air);

        let bare = entry("ch1", &snapshot(true), ShareSet::of(&[LinkShare::Ts]));
        assert_eq!(bare.name, None);
        assert!(bare.tags.is_empty() && bare.category.is_none());
        assert!(!bare.epg && !bare.preview, "not shared");
        assert_eq!(bare.generation, 7);
    }

    #[test]
    fn the_etag_names_generation_and_share() {
        let a = etag(5, ShareSet::all());
        assert_eq!(a, etag(5, ShareSet::all()));
        assert_ne!(a, etag(6, ShareSet::all()));
        assert_ne!(a, etag(5, ShareSet::of(&[LinkShare::Ts])));
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&a).unwrap());
        assert!(not_modified(&headers, &a));
        assert!(!not_modified(&headers, &etag(6, ShareSet::all())));
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(not_modified(&headers, &a));
        assert!(!not_modified(&HeaderMap::new(), &a));
    }

    #[tokio::test]
    async fn gzip_only_when_asked_for() {
        let body = vec![b'a'; 4096];
        let plain = maybe_gzip(&HeaderMap::new(), body.clone());
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br, gzip"),
        );
        let zipped = maybe_gzip(&headers, body.clone());
        assert_eq!(zipped.headers()[header::CONTENT_ENCODING], "gzip");
        let bytes = axum::body::to_bytes(zipped.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(bytes.len() < body.len() / 4);
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, body);
    }
}
