//! The gammity link (AD-72, tasks 15L.2 and 15L.4): `GET /link` (the peers and upstreams without their keys, their
//! running pulls and the refusal counters), `GET /link/renames` (stream renames on the link) and `DELETE /link/sessions/{id}` (ends a pull; the
//! peer may pull again). Peers are configured through `PUT /config` (`link.peers`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;

use crate::ApiState;
use crate::router::{fail, ok};

/// `GET /link`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    ok(&api, &api.link().overview())
}

/// `GET /link/renames`: the stream renames on the link. `aliases`: the old ids of streams of
/// this server that still reach the renamed stream, with the servers that depend on each and
/// whether they followed. `followed` and `pending`: what this server changed (or could not
/// change yet) of its own references when an upstream renamed a stream.
pub(crate) async fn renames(State(api): State<ApiState>) -> Response {
    let link = api.link();
    let status = link.follower().status();
    ok(
        &api,
        &json!({
            "aliases": link.renames().list(),
            "followed": status.followed,
            "pending": status.pending,
        }),
    )
}

/// `GET /link/upstreams/{id}/catalogue`: the streams the upstream offers this server (for the
/// stream picker), cached for 5 s.
pub(crate) async fn upstream_catalogue(
    State(api): State<ApiState>,
    Path(id): Path<String>,
) -> Response {
    match api.link().state().catalogue_of(&id).await {
        Ok(Some(catalogue)) => ok(&api, &*catalogue),
        Ok(None) => fail(
            StatusCode::NOT_FOUND,
            "upstream_not_found",
            &format!("no upstream with id {id:?}"),
            &[],
        ),
        Err(reason) => fail(
            StatusCode::BAD_GATEWAY,
            "upstream_unavailable",
            &format!("upstream {id:?} cannot be reached: {reason}"),
            &[],
        ),
    }
}

/// `DELETE /link/sessions/{id}`.
pub(crate) async fn close(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let closed = id.parse::<u64>().is_ok_and(|n| api.link().close_session(n));
    if closed {
        tracing::info!(session = %id, "link session closed by an operator");
        ok(&api, &json!({ "closed": true }))
    } else {
        fail(
            StatusCode::NOT_FOUND,
            "session_not_found",
            &format!("no link session with id {id:?}"),
            &[],
        )
    }
}
