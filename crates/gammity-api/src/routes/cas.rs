//! Softcams: `GET /softcams` (state, card, ECM numbers, failover) and
//! `POST /softcams/{id}/reconnect` (drops the connection and connects again; writes nothing).
//! Softcams are configured through `PUT /config` like the rest of `softcam[]`; their password
//! and DES key never appear here (CAS-AD-10).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;

use crate::router::{fail, ok};
use crate::{ApiState, CasHub};

fn unavailable() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "cas_unavailable",
        "this server publishes no conditional access",
        &[],
    )
}

fn hub(api: &ApiState) -> Result<&CasHub, Response> {
    api.cas().ok_or_else(unavailable)
}

/// `GET /softcams`: every configured softcam with its state.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    match hub(&api) {
        Ok(hub) => ok(&api, &hub.softcams()),
        Err(r) => r,
    }
}

/// `POST /softcams/{id}/reconnect`.
pub(crate) async fn reconnect(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    if hub.reconnect(&id) {
        ok(&api, &json!({ "reconnecting": true }))
    } else if hub.exists(&id) {
        fail(
            StatusCode::CONFLICT,
            "softcam_not_running",
            &format!("softcam '{id}' is disabled or not running"),
            &[],
        )
    } else {
        fail(
            StatusCode::NOT_FOUND,
            "softcam_not_found",
            &format!("softcam '{id}' does not exist"),
            &[],
        )
    }
}
