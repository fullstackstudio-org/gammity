//! The gammity link (AD-72, task 15L.2): `GET /link` (the peers without their keys, their
//! running pulls and the refusal counters) and `DELETE /link/sessions/{id}` (ends a pull; the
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
