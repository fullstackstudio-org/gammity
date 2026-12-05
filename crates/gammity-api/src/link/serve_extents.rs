//! `GET /link/v1/streams/{id}/dvr/extents` and `.../dvr/extents/{day}/{name}.idx|.ts` (AD-53,
//! task 15L.9): the raw archive of a stream for a verified peer with the `dvr_mirror` share,
//! the publisher side of `dvr.sync.mode: "mirror"`.
//!
//! - The **list** (`?from=&to=`, Unix seconds, both optional) names every extent with its
//!   start, end, sequences, whether it is sealed, the committed lengths of its two files, its
//!   record count and, when sealed, the SHA-256 of its data ([`gammity_dvr::sync::protocol`]).
//! - A **ranged read** of one file answers committed bytes only (of the extent being
//!   written, up to its last complete record and the data that record names), at most
//!   [`MAX_READ`] per request, `206` with `Content-Range` (the total is `*` while the extent
//!   grows), `416` when the range starts at or past the committed length. `?wait=1` on an index
//!   read waits up to [`MAX_WAIT`] for bytes beyond the range start: the mirror's live tail.
//!   `day` and `name` are parsed as digits only ([`parse_extent_path`]): nothing else can name
//!   a file.
//!
//! Reads run on the blocking pool against the archive's reader, never through the recorder's
//! queue, so a mirror cannot slow a recording. Every answer is signed like a stream (the
//! route policy of `/dvr/`). Order of checks: the peer and the stream (outside the grant: the
//! same 404 as an unknown stream), the stream records (`no_dvr`: a relaying stream has no raw
//! archive to give), the share (`not_shared`), this node's own `storage_sync` (`storage_sync_off`:
//! a node that exchanges no archive data is no source for anyone, whatever the grant says),
//! then the request.

// The checks answer the refusal itself, as the other link routes do.
#![allow(clippy::result_large_err)]

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::{Config, LinkShare};
use gammity_dvr::sync::protocol::{
    ExtentFile, ExtentList, MAX_READ, MAX_WAIT, parse_extent_path, wait_for_index,
};

use super::{grants, not_found};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::ApiState;
use crate::peer::refuse;

/// The checks before the archive (see the module documentation).
pub(crate) fn admit(config: &Config, peer: &str, id: &str) -> Result<(), Response> {
    // `grants::peer`: a node of the cluster is an implicit peer (task 15.4), which is what
    // lets cluster nodes replicate archives (task 15.10).
    let (Some(peer), Some(stream)) = (grants::peer(config, peer), config.stream(id)) else {
        return Err(not_found());
    };
    let peer = &*peer;
    if !peer.enabled || !grants::visible(peer, stream) {
        return Err(not_found());
    }
    let facilities = grants::facilities(stream);
    if !facilities.contains(LinkShare::DvrMirror) {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "no_dvr",
            "this stream keeps no archive",
        ));
    }
    if !grants::share(peer, stream, facilities).contains(LinkShare::DvrMirror) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "not_shared",
            "the raw archive of this stream is not shared with you",
        ));
    }
    // `dvr.storage_sync: false` of this node works in both directions (docs/nodes.md): the
    // cluster never picks it as a source, and a direct request is refused the same way.
    if let Some(cluster) = &config.cluster
        && !cluster.syncs_storage(&cluster.id)
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "storage_sync_off",
            "this server exchanges no archive data with other servers (storage_sync is off)",
        ));
    }
    Ok(())
}

/// A Unix-seconds query value: at most 12 digits.
fn seconds(v: &str) -> Option<i64> {
    (!v.is_empty() && v.len() <= 12 && v.bytes().all(|b| b.is_ascii_digit()))
        .then(|| v.parse().ok())
        .flatten()
}

/// The query parameters of a request, as far as they are understood.
#[derive(Debug, Default, PartialEq, Eq)]
struct Query {
    from_s: Option<i64>,
    to_s: Option<i64>,
    wait: bool,
}

fn query(q: Option<&str>) -> Result<Query, Response> {
    let mut out = Query::default();
    for pair in q.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let bad = || {
            refuse(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "unknown or malformed query parameter",
            )
        };
        match k {
            "from" => out.from_s = Some(seconds(v).ok_or_else(bad)?),
            "to" => out.to_s = Some(seconds(v).ok_or_else(bad)?),
            "wait" => out.wait = v == "1",
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// `Range: bytes=<a>-<b>` or `bytes=<a>-` (digits only): the first and the last byte wanted.
fn byte_range(v: Option<&HeaderValue>) -> Result<Option<(u64, Option<u64>)>, Response> {
    let Some(v) = v else {
        return Ok(None);
    };
    let bad = || {
        refuse(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "bad_range",
            "only one plain byte range is understood",
        )
    };
    let text = v.to_str().map_err(|_| bad())?;
    let (a, b) = text
        .strip_prefix("bytes=")
        .and_then(|s| s.split_once('-'))
        .ok_or_else(bad)?;
    let num = |s: &str| {
        (s.len() <= 19 && !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let start = num(a).ok_or_else(bad)?;
    let end = if b.is_empty() {
        None
    } else {
        Some(num(b).filter(|e| *e >= start).ok_or_else(bad)?)
    };
    Ok(Some((start, end)))
}

fn json_answer(list: &ExtentList) -> Response {
    let mut r = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_vec(list).unwrap_or_default(),
    )
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn unavailable() -> Response {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "the archive cannot be read now",
    )
}

/// Answers `rest` (what follows `/dvr/extents`: empty for the list, else `/{day}/{file}`) of
/// stream `id` for `peer`.
pub(crate) async fn serve(
    api: &ApiState,
    peer: &str,
    id: &str,
    rest: &str,
    request: Request,
) -> Response {
    let config = api.config().effective();
    if let Err(r) = admit(&config, peer, id) {
        return r;
    }
    let q = match query(request.uri().query()) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let range = match byte_range(request.headers().get(header::RANGE)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    drop(request);
    // A peer gets a few reads and long polls at a time; more wait for a slot on its side.
    let is_wait = q.wait && rest.ends_with(".idx");
    let Some(_slot) = api.link().extent_slots().take(peer, is_wait) else {
        let mut r = refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "too many archive reads at once, try again shortly",
        );
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return r;
    };
    answer(api, id, rest, q, range).await
}

/// Archive reads one peer may run at the same time (lists and ranged reads).
pub const READS_PER_PEER: usize = 4;
/// Index long polls one peer may hold at the same time.
pub const WAITS_PER_PEER: usize = 4;

/// The read and the long-poll slots of one peer.
type PeerSlots = (Arc<Semaphore>, Arc<Semaphore>);

/// The per-peer limits of the extent routes.
#[derive(Debug, Default)]
pub(crate) struct ExtentSlots {
    peers: Mutex<HashMap<String, PeerSlots>>,
}

impl ExtentSlots {
    /// A read (or, with `wait`, a long-poll) slot of `peer`; `None` while all are taken.
    pub(crate) fn take(&self, peer: &str, wait: bool) -> Option<OwnedSemaphorePermit> {
        let (reads, waits) = {
            let mut map = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
            let (r, w) = map.entry(peer.to_owned()).or_insert_with(|| {
                (
                    Arc::new(Semaphore::new(READS_PER_PEER)),
                    Arc::new(Semaphore::new(WAITS_PER_PEER)),
                )
            });
            (Arc::clone(r), Arc::clone(w))
        };
        if wait { waits } else { reads }.try_acquire_owned().ok()
    }
}

async fn answer(
    api: &ApiState,
    id: &str,
    rest: &str,
    q: Query,
    range: Option<(u64, Option<u64>)>,
) -> Response {
    let Some(manager) = api.dvr().and_then(gammity_dvr::DvrHandle::get) else {
        return unavailable();
    };
    // The archive of a stream is named after it.
    let reader = manager.reader(id);
    if rest.is_empty() {
        let Some(reader) = reader else {
            return json_answer(&ExtentList::default());
        };
        let from = q.from_s.map(|s| s.saturating_mul(1000));
        let to = q.to_s.map(|s| s.saturating_mul(1000));
        return match reader.extent_page_async(from, to).await {
            Ok(page) => json_answer(&page),
            Err(e) => {
                tracing::warn!(stream = id, error = %e, "listing the archive for a mirror failed");
                unavailable()
            }
        };
    }
    let Some((day, file)) = rest.strip_prefix('/').and_then(|r| r.split_once('/')) else {
        return not_found();
    };
    let Some((name, kind)) = parse_extent_path(day, file) else {
        return not_found();
    };
    let Some(reader) = reader else {
        return not_found();
    };
    let (start, end) = range.unwrap_or((0, None));
    if q.wait
        && kind == ExtentFile::Index
        && wait_for_index(&reader, name, start, MAX_WAIT)
            .await
            .is_none()
    {
        return not_found();
    }
    let want = end.map_or(MAX_READ, |e| e - start + 1);
    let (bytes, len, sealed) = match reader.read_extent_async(name, kind, start, want).await {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => {
            tracing::warn!(stream = id, error = %e, "reading the archive for a mirror failed");
            return unavailable();
        }
    };
    let total = if sealed {
        len.to_string()
    } else {
        "*".to_owned()
    };
    if bytes.is_empty() {
        let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total}")) {
            r.headers_mut().insert(header::CONTENT_RANGE, v);
        }
        return r;
    }
    let n = bytes.len() as u64;
    let whole = range.is_none() && start == 0 && n == len;
    let mut r = Response::new(Body::from(bytes));
    *r.status_mut() = if whole {
        StatusCode::OK
    } else {
        StatusCode::PARTIAL_CONTENT
    };
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if !whole
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{total}", start + n - 1))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    r
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(peers: &str, streams: &str) -> Config {
        let streams = streams.replace(r#"{ "id":"#, r#"{ "inputs": [], "id":"#);
        serde_json::from_str(&format!(
            r#"{{ "version": 1, "link": {{ "peers": [{peers}] }}, "streams": [{streams}] }}"#
        ))
        .unwrap()
    }

    const KEY: &str = r#""key": "0123456789abcdef0123456789abcdef""#;

    fn status(r: Result<(), Response>) -> u16 {
        r.map_or_else(|r| r.status().as_u16(), |()| 200)
    }

    #[test]
    fn the_raw_archive_needs_its_own_share() {
        let c = config(
            &format!(
                r#"{{ "id": "mirror", {KEY}, "share": ["ts", "dvr", "dvr_mirror"] }},
                   {{ "id": "viewer", {KEY} }}"#
            ),
            r#"
            { "id": "rec", "dvr": { "retention_h": 1 }, "outputs": [{ "type": "link", "id": "link" }] },
            { "id": "relay", "dvr": { "enabled": false, "sync": { "mode": "proxy" } },
              "outputs": [{ "type": "link", "id": "link" }] },
            { "id": "narrow", "dvr": { "retention_h": 1 },
              "outputs": [{ "type": "link", "id": "link", "share": ["ts", "dvr"] }] },
            { "id": "hidden", "dvr": { "retention_h": 1 } }"#,
        );
        assert_eq!(status(admit(&c, "mirror", "rec")), 200);
        // The default share has catch-up but never the raw archive.
        assert_eq!(status(admit(&c, "viewer", "rec")), 403);
        // A relaying stream has no archive of its own to give.
        assert_eq!(status(admit(&c, "mirror", "relay")), 404);
        // The stream's link output narrows the share.
        assert_eq!(status(admit(&c, "mirror", "narrow")), 403);
        // Outside the grant or unknown: the same 404.
        assert_eq!(status(admit(&c, "mirror", "hidden")), 404);
        assert_eq!(status(admit(&c, "mirror", "nope")), 404);
        assert_eq!(status(admit(&c, "stranger", "rec")), 404);
    }

    #[test]
    fn a_node_of_the_cluster_may_read_the_raw_archive_without_a_peer_entry() {
        // Task 15.10: nodes replicate archives over the implicit peers of task 15.4.
        let c: Config = serde_json::from_str(
            r#"{ "version": 1,
                 "http": { "listeners": [{ "bind": "127.0.0.1:8000" },
                                          { "bind": "127.0.0.1:9000", "roles": ["cluster"] }] },
                 "cluster": { "id": "n0", "secret": "cluster-secret-0123456789abcdef-0123",
                     "allow_plaintext": true,
                     "nodes": [ { "id": "n0", "url": "http://127.0.0.1:9001" },
                                { "id": "n1", "url": "http://127.0.0.1:9002" } ] },
                 "streams": [ { "id": "rec", "inputs": [], "dvr": { "retention_h": 1 } },
                              { "id": "relay", "inputs": [],
                                "dvr": { "enabled": false, "sync": { "mode": "proxy" } } } ] }"#,
        )
        .unwrap();
        assert_eq!(status(admit(&c, "n1", "rec")), 200);
        assert_eq!(
            status(admit(&c, "n1", "relay")),
            404,
            "no archive of its own"
        );
        assert_eq!(status(admit(&c, "n0", "rec")), 404, "never itself");
        assert_eq!(status(admit(&c, "stranger", "rec")), 404);
    }

    #[test]
    fn a_node_with_storage_sync_off_is_no_source() {
        let make = |dvr: &str| -> Config {
            serde_json::from_str(&format!(
                r#"{{ "version": 1,
                 "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }},
                                          {{ "bind": "127.0.0.1:9000", "roles": ["cluster"] }}] }},
                 "cluster": {{ "id": "n0", "secret": "cluster-secret-0123456789abcdef-0123",
                     "allow_plaintext": true,
                     "nodes": [ {{ "id": "n0", "url": "http://127.0.0.1:9001"{dvr} }},
                                {{ "id": "n1", "url": "http://127.0.0.1:9002" }} ] }},
                 "streams": [ {{ "id": "rec", "inputs": [], "dvr": {{ "retention_h": 1 }} }} ] }}"#
            ))
            .unwrap()
        };
        let on = make("");
        assert_eq!(status(admit(&on, "n1", "rec")), 200);
        let on = make(r#", "dvr": { "storage_sync": true }"#);
        assert_eq!(status(admit(&on, "n1", "rec")), 200);
        let off = make(r#", "dvr": { "storage_sync": false }"#);
        let refused = admit(&off, "n1", "rec").unwrap_err();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        // An unknown stream or peer still answers 404 first: nothing leaks.
        assert_eq!(status(admit(&off, "stranger", "rec")), 404);
        assert_eq!(status(admit(&off, "n1", "nope")), 404);
    }

    #[test]
    fn a_peer_gets_a_few_reads_and_long_polls_at_a_time() {
        let slots = ExtentSlots::default();
        let reads: Vec<_> = (0..READS_PER_PEER)
            .map(|_| slots.take("edge", false).unwrap())
            .collect();
        assert!(slots.take("edge", false).is_none());
        let waits: Vec<_> = (0..WAITS_PER_PEER)
            .map(|_| slots.take("edge", true).unwrap())
            .collect();
        assert!(slots.take("edge", true).is_none());
        assert!(slots.take("other", false).is_some(), "per peer");
        drop(reads);
        assert!(slots.take("edge", false).is_some());
        drop(waits);
    }

    #[test]
    fn queries_and_ranges_are_read_strictly() {
        assert_eq!(
            query(Some("from=1796000000&to=1796003600")).unwrap(),
            Query {
                from_s: Some(1_796_000_000),
                to_s: Some(1_796_003_600),
                wait: false
            }
        );
        assert!(query(Some("wait=1")).unwrap().wait);
        assert!(query(None).unwrap() == Query::default());
        for bad in ["from=-1", "from=1e9", "to=", "x=1", "from=1234567890123"] {
            assert!(query(Some(bad)).is_err(), "{bad}");
        }
        let req = |v: &str| HeaderValue::from_str(v).unwrap();
        assert_eq!(
            byte_range(Some(&req("bytes=10-19"))).unwrap(),
            Some((10, Some(19)))
        );
        assert_eq!(
            byte_range(Some(&req("bytes=32-"))).unwrap(),
            Some((32, None))
        );
        for bad in [
            "bytes=-5",
            "bytes=9-3",
            "bytes=1-2,4-5",
            "items=1-2",
            "bytes=a-",
        ] {
            assert!(byte_range(Some(&req(bad))).is_err(), "{bad}");
        }
        assert_eq!(byte_range(None).unwrap(), None);
    }
}
