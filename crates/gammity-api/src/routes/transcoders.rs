//! Transcoding (task 13.1): `GET /transcoding/capabilities` shows what this node's ffmpeg and
//! GPUs can do (the cached result of the capability probe) and
//! `POST /transcoding/capabilities/refresh` runs the probe again. The probe starts ffmpeg and
//! `nvidia-smi`, so it runs on a blocking thread, never on a stream worker.
//!
//! The capabilities also carry `gpus`: the live table of the GPU manager (task 13.6) with the
//! limits, reserved sessions, measured use and degraded marks of every GPU.
//!
//! The running transcoders (task 13.4): `GET /transcoders` and `GET /transcoders/{id}` show
//! the state of every transcoder (its worker, renditions, progress, counters, the ffmpeg
//! command and its last messages); `POST /transcoders/{id}/restart` restarts the worker now,
//! also out of `backoff`, `failed` or `unavailable`. Nothing is written to the config.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_transcode::{ProbeOptions, TranscoderManager};
use serde_json::json;

use crate::ApiState;
use crate::dto::TranscodingCapabilities;
use crate::router::{fail, ok};

fn manager(api: &ApiState) -> Option<&TranscoderManager> {
    api.hub().transcoders()
}

fn unavailable() -> Response {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "transcoders_unavailable",
        "this server runs no transcoders",
        &[],
    )
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "transcoder_not_found",
        &format!("transcoder '{id}' does not exist"),
        &[],
    )
}

/// `GET /transcoders`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    match manager(&api) {
        Some(m) => ok(&api, &m.list()),
        None => unavailable(),
    }
}

/// `GET /transcoders/{id}`.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(m) = manager(&api) else {
        return unavailable();
    };
    match m.status(&id) {
        Some(status) => ok(&api, &status),
        None => not_found(&id),
    }
}

/// `POST /transcoders/{id}/restart`: restarts the worker now. Writes nothing.
pub(crate) async fn restart(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(m) = manager(&api) else {
        return unavailable();
    };
    if m.restart(&id) {
        ok(&api, &json!({ "restarted": true }))
    } else {
        not_found(&id)
    }
}

/// The probe options for the running config (`settings.ffmpeg_path`).
fn options(api: &ApiState) -> ProbeOptions {
    let config = api.config().config();
    ProbeOptions::detect(config.settings.ffmpeg_path.as_deref())
}

/// The probe result with the GPU table of the manager (synced to this probe result).
fn with_gpus(api: &ApiState, caps: &gammity_transcode::Capabilities) -> TranscodingCapabilities {
    let gpus = match manager(api) {
        Some(m) => {
            m.gpus().sync(caps);
            m.gpus().snapshot()
        }
        None => Vec::new(),
    };
    TranscodingCapabilities {
        capabilities: caps.clone(),
        gpus,
    }
}

/// `GET /transcoding/capabilities`.
pub(crate) async fn capabilities(State(api): State<ApiState>) -> Response {
    let caps = api.transcode_probe().get(options(&api)).await;
    ok(&api, &with_gpus(&api, &caps))
}

/// `POST /transcoding/capabilities/refresh`.
pub(crate) async fn refresh(State(api): State<ApiState>) -> Response {
    let caps = api.transcode_probe().refresh(options(&api)).await;
    ok(&api, &with_gpus(&api, &caps))
}
