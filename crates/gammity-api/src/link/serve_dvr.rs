//! `GET /link/v1/streams/{id}/dvr/<file>` (AD-72 point 7 "DVR", task 15L.8): catch-up of a
//! stream for a verified peer with the `dvr` share.
//!
//! Every file form of AD-19 and of task 16.9 is answered by the archive code of the play
//! routes in its *peer mode* ([`crate::PlayState::serve_dvr_peer`]): no play policy (the
//! peer's grant is the policy), no viewer session, never encrypted (no `EXT-X-KEY`, no key
//! route: the peer applies its own encryption, or refuses), no Flussonic alias; the limits of
//! the archive stay (clip length, concurrent exports and requests counted per peer). A stream
//! that itself relays catch-up from its own upstream (`dvr.sync.mode: "proxy"`) relays the
//! peer's request onwards, one hop further.
//!
//! The old id of a renamed stream reaches it while it is a live alias ([`super::renames`]),
//! as for the TS: a peer that has not followed yet keeps its catch-up.
//!
//! Order of checks, after the transport verified the peer: the peer and the stream (outside
//! the grant: the same 404 as an unknown stream), the stream's catch-up (`no_dvr`), the share
//! (`not_shared`), the hop counter ([`dvr_proxy::MAX_HOPS`]), then the file. Every answer of
//! this route, whatever its status, is signed like a stream (over `streaming`): its body may
//! be an export of hours.

use axum::Extension;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{Config, LinkShare};

use super::dvr_proxy::{self, HOPS_HEADER};
use super::renames::Renames;
use super::{grants, not_found};
use crate::ApiState;
use crate::peer::{PeerSender, refuse};

/// What the checks before the archive decided.
#[derive(Debug)]
pub(crate) enum Admission {
    /// Serve the file with this many hops so far.
    Serve { hops: u32 },
    /// Answer this.
    Refuse(Response),
}

/// The hop count of a request (absent: a first hop; unreadable: too many).
fn hops_of(request: &Request) -> u32 {
    match request.headers().get(HOPS_HEADER) {
        None => 0,
        Some(v) => v
            .to_str()
            .ok()
            .filter(|t| t.len() <= 3)
            .and_then(|t| t.parse().ok())
            .unwrap_or(u32::MAX),
    }
}

/// The checks of the module documentation, for `peer` asking for stream `id`.
pub(crate) fn admit(config: &Config, peer: &str, id: &str, hops: u32) -> Admission {
    let (Some(peer), Some(stream)) = (grants::peer(config, peer), config.stream(id)) else {
        return Admission::Refuse(not_found());
    };
    let peer = &*peer;
    if !peer.enabled || !grants::visible(peer, stream) {
        return Admission::Refuse(not_found());
    }
    let facilities = grants::facilities(stream);
    if !facilities.contains(LinkShare::Dvr) {
        return Admission::Refuse(refuse(
            StatusCode::NOT_FOUND,
            "no_dvr",
            "this stream has no catch-up",
        ));
    }
    if !grants::share(peer, stream, facilities).contains(LinkShare::Dvr) {
        return Admission::Refuse(refuse(
            StatusCode::FORBIDDEN,
            "not_shared",
            "the catch-up of this stream is not shared with you",
        ));
    }
    if hops > dvr_proxy::MAX_HOPS {
        return Admission::Refuse(refuse(
            StatusCode::LOOP_DETECTED,
            "too_many_hops",
            "the catch-up request passed too many servers",
        ));
    }
    Admission::Serve { hops }
}

/// [`admit`] for a request of `requested`, which may be the old id of a renamed stream (a
/// live alias, see [`super::renames`]): the stream it reaches now and the admission. An
/// admitted read through an alias makes the peer a dependent of it, like a TS pull.
pub(crate) fn admit_requested(
    config: &Config,
    renames: &Renames,
    peer: &str,
    requested: &str,
    hops: u32,
) -> (String, Admission) {
    let id = renames.resolve(config, requested);
    let admission = admit(config, peer, &id, hops);
    if matches!(admission, Admission::Serve { .. }) {
        renames.pulled(config, peer, requested, &id);
    }
    (id, admission)
}

/// The handler.
pub(crate) async fn serve(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    Path((requested, file)): Path<(String, String)>,
    request: Request,
) -> Response {
    let config = api.config().effective();
    // The raw archive (task 15L.9) lives below the same prefix; no catch-up file name of
    // AD-19 starts with `extents`.
    if let Some(rest) = file.strip_prefix("extents")
        && (rest.is_empty() || rest.starts_with('/'))
    {
        let rest = rest.to_owned();
        let id = api.link().renames().resolve(&config, &requested);
        return super::serve_extents::serve(&api, &sender.0, &id, &rest, request).await;
    }
    let (id, admission) = admit_requested(
        &config,
        api.link().renames(),
        &sender.0,
        &requested,
        hops_of(&request),
    );
    let hops = match admission {
        Admission::Serve { hops } => hops,
        Admission::Refuse(r) => return r,
    };
    let max_streams = grants::peer(&config, &sender.0).map_or(0, |p| p.max_streams);
    let Some(play) = api.link().play() else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "catch-up is not served on this server",
        );
    };
    play.serve_dvr_peer(
        &id,
        &file,
        &sender.0,
        hops,
        max_streams,
        request.method(),
        request.headers(),
    )
    .await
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

    fn status(a: Admission) -> u16 {
        match a {
            Admission::Serve { .. } => 200,
            Admission::Refuse(r) => r.status().as_u16(),
        }
    }

    #[test]
    fn share_and_grant_are_enforced() {
        let streams = r#"
            { "id": "rec", "dvr": { "retention_h": 1 }, "outputs": [{ "type": "link", "id": "link" }] },
            { "id": "hidden", "dvr": { "retention_h": 1 } },
            { "id": "live", "outputs": [{ "type": "link", "id": "link" }] },
            { "id": "narrow", "dvr": { "retention_h": 1 },
              "outputs": [{ "type": "link", "id": "link", "share": ["ts"] }] }"#;
        let c = config(
            &format!(
                r#"{{ "id": "edge", {KEY} }},
                   {{ "id": "tsonly", {KEY}, "share": ["ts"] }},
                   {{ "id": "off", {KEY}, "enabled": false }}"#
            ),
            streams,
        );
        assert_eq!(status(admit(&c, "edge", "rec", 0)), 200);
        // Outside the grant (no link output for a "linked" peer) or unknown: the same 404.
        assert_eq!(status(admit(&c, "edge", "hidden", 0)), 404);
        assert_eq!(status(admit(&c, "edge", "nope", 0)), 404);
        assert_eq!(status(admit(&c, "stranger", "rec", 0)), 404);
        assert_eq!(status(admit(&c, "off", "rec", 0)), 404);
        // A stream without catch-up.
        assert_eq!(status(admit(&c, "edge", "live", 0)), 404);
        // The share of the peer, and of the stream's link output.
        assert_eq!(status(admit(&c, "tsonly", "rec", 0)), 403);
        assert_eq!(status(admit(&c, "edge", "narrow", 0)), 403);
        // The hop counter.
        assert_eq!(status(admit(&c, "edge", "rec", 4)), 200);
        assert_eq!(status(admit(&c, "edge", "rec", 5)), 508);
    }

    #[test]
    fn the_old_id_of_a_renamed_stream_reaches_its_catch_up() {
        let c = config(
            &format!(r#"{{ "id": "edge", {KEY} }}"#),
            r#"{ "id": "sport", "dvr": { "retention_h": 1 }, "outputs": [{ "type": "link", "id": "link" }] }"#,
        );
        let renames = Renames::default();
        // Before the rename `rec` is unknown here, like any other id.
        let (id, admission) = admit_requested(&c, &renames, "edge", "rec", 0);
        assert_eq!((id.as_str(), status(admission)), ("rec", 404));
        renames.renamed(&c, "rec", "sport", &[]);
        let (id, admission) = admit_requested(&c, &renames, "edge", "rec", 0);
        assert_eq!((id.as_str(), status(admission)), ("sport", 200));
        // The read through the alias makes the edge a dependent that has not followed yet.
        let aliases = renames.list();
        let edge = aliases[0]
            .dependents
            .get("edge")
            .expect("edge depends on the alias");
        assert!(edge.followed_ms.is_none());
        // A peer outside the grant is not recorded.
        let (_, admission) = admit_requested(&c, &renames, "stranger", "rec", 0);
        assert_eq!(status(admission), 404);
        assert!(!renames.list()[0].dependents.contains_key("stranger"));
    }

    #[test]
    fn a_relaying_stream_offers_catch_up_but_not_its_raw_archive() {
        let c = config(
            &format!(r#"{{ "id": "edge", {KEY}, "share": ["ts", "dvr", "dvr_mirror"] }}"#),
            r#"{ "id": "relay", "dvr": { "enabled": false, "sync": { "mode": "proxy" } },
                 "outputs": [{ "type": "link", "id": "link" }] }"#,
        );
        assert_eq!(status(admit(&c, "edge", "relay", 0)), 200);
        let f = grants::facilities(c.stream("relay").unwrap());
        assert!(f.contains(LinkShare::Dvr) && !f.contains(LinkShare::DvrMirror));
    }

    #[test]
    fn the_hop_header_is_read_strictly() {
        let req = |v: Option<&str>| {
            let mut b = axum::http::Request::builder();
            if let Some(v) = v {
                b = b.header(HOPS_HEADER, v);
            }
            b.body(axum::body::Body::empty()).unwrap()
        };
        assert_eq!(hops_of(&req(None)), 0);
        assert_eq!(hops_of(&req(Some("3"))), 3);
        assert_eq!(hops_of(&req(Some("x"))), u32::MAX);
        assert_eq!(hops_of(&req(Some("12345"))), u32::MAX);
    }
}
