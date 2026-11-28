//! Softcams: `GET /softcams` (state, card, ECM numbers, failover) and
//! `POST /softcams/{id}/reconnect` (drops the connection and connects again; writes nothing).
//! Simulcrypt CA systems: `GET /cas` and `GET /cas/{id}` (ECMG channel, EMMG listener and its
//! EMM generators, the streams and multiplex services that use it). Both are configured through
//! `PUT /config` like the rest of `softcam[]` and `cas[]`; passwords, DES keys, control words
//! and ECM/EMM content never appear here (CAS-AD-10).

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

/// `GET /cas`: every configured CA system with its state.
pub(crate) async fn systems(State(api): State<ApiState>) -> Response {
    match hub(&api) {
        Ok(hub) => ok(&api, &hub.systems()),
        Err(r) => r,
    }
}

/// `GET /cas/{id}`: one CA system.
pub(crate) async fn system(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let hub = match hub(&api) {
        Ok(hub) => hub,
        Err(r) => return r,
    };
    match hub.systems().into_iter().find(|s| s.id == id) {
        Some(s) => ok(&api, &s),
        None => fail(
            StatusCode::NOT_FOUND,
            "cas_not_found",
            &format!("CA system '{id}' does not exist"),
            &[],
        ),
    }
}
