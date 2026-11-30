//! Transcoding (task 13.1): `GET /transcoding/capabilities` shows what this node's ffmpeg and
//! GPUs can do (the cached result of the capability probe) and
//! `POST /transcoding/capabilities/refresh` runs the probe again. The probe starts ffmpeg and
//! `nvidia-smi`, so it runs on a blocking thread, never on a stream worker.

use axum::extract::State;
use axum::response::Response;
use gammity_transcode::ProbeOptions;

use crate::ApiState;
use crate::router::ok;

/// The probe options for the running config (`settings.ffmpeg_path`).
fn options(api: &ApiState) -> ProbeOptions {
    let config = api.config().config();
    ProbeOptions::detect(config.settings.ffmpeg_path.as_deref())
}

/// `GET /transcoding/capabilities`.
pub(crate) async fn capabilities(State(api): State<ApiState>) -> Response {
    let caps = api.transcode_probe().get(options(&api)).await;
    ok(&api, &*caps)
}

/// `POST /transcoding/capabilities/refresh`.
pub(crate) async fn refresh(State(api): State<ApiState>) -> Response {
    let caps = api.transcode_probe().refresh(options(&api)).await;
    ok(&api, &*caps)
}
