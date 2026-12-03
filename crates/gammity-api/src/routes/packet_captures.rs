//! Packet captures (`/captures`, see [`crate::packet_capture`] and `docs/packet-capture.md`):
//! start a recording of what one input receives or one output sends, list the recordings,
//! download one as a pcap or `.ts` file, stop or delete it.
//!
//! - `POST /captures` (operators): start; audited.
//! - `GET /captures`, `GET /captures/{id}` (every dashboard role): the records, no content.
//! - `GET /captures/{id}/download` (operators): the file; audited, because it hands out stream
//!   content.
//! - `POST /captures/{id}/stop` and `DELETE /captures/{id}` (operators): audited.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::BTreeSet;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_core::{Demand, StreamId};
use serde_json::json;
use tokio::io::AsyncReadExt;

use crate::ApiState;
use crate::dto::{
    PacketCapture, PacketCaptureFormat, PacketCaptureSide, PacketCaptureStart, PacketCaptureState,
};
use crate::inline_facade::{Facade, Facet};
use crate::packet_capture::{
    DEFAULT_MB, DEFAULT_SECONDS, MAX_MB, MAX_SECONDS, Spec, StartError, TapTarget, data_dir_of,
};
use crate::router::{fail, ok, stream_not_found};

fn bad(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "capture_not_found",
        &format!("there is no capture '{id}'"),
        &[],
    )
}

fn hint(action: &str, capture: &PacketCapture) {
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: Some(action.to_owned()),
            target: Some(capture.id.clone()),
            detail: Some(json!({
                "stream": capture.stream,
                "side": capture.side,
                "target": capture.target,
                "format": capture.format,
                "seconds": capture.seconds,
            })),
        });
    }
}

/// `POST /captures`.
pub(crate) async fn start(
    State(api): State<ApiState>,
    Json(body): Json<PacketCaptureStart>,
) -> Response {
    let seconds = body.seconds.unwrap_or(DEFAULT_SECONDS);
    if seconds == 0 || seconds > MAX_SECONDS {
        return bad(&format!("`seconds` is 1 to {MAX_SECONDS}"));
    }
    let max_mb = body.max_mb.unwrap_or(DEFAULT_MB);
    if max_mb == 0 || max_mb > MAX_MB {
        return bad(&format!("`max_mb` is 1 to {MAX_MB}"));
    }
    let facade = Facade::of(&api);
    let Some(stream) = facade.config().stream(&body.stream) else {
        return stream_not_found(&body.stream);
    };
    let facet = match body.side {
        PacketCaptureSide::Input => Facet::Capture,
        PacketCaptureSide::Output => Facet::Output,
    };
    let part = match facade.resolve(&body.stream, None, facet) {
        Ok(t) => t,
        Err(r) => return *r,
    };
    let stream_id = StreamId::new(&part);
    let target = match body.side {
        PacketCaptureSide::Input => {
            let Some(runtime) = api.runtime().get(&stream_id) else {
                return not_running(&body.stream);
            };
            let Some(input) = runtime.inputs.iter().find(|i| i.id == body.target) else {
                return fail(
                    StatusCode::NOT_FOUND,
                    "input_not_found",
                    &format!("stream '{}' has no input '{}'", body.stream, body.target),
                    &[],
                );
            };
            let (Some(factory), Some(key)) = (&input.factory, &input.source) else {
                return fail(
                    StatusCode::CONFLICT,
                    "input_not_running",
                    &format!(
                        "input '{}' cannot be used (see the stream status)",
                        body.target
                    ),
                    &[],
                );
            };
            let Some(sources) = api.sources() else {
                return fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "this server cannot tap an input",
                    &[],
                );
            };
            // Only a source that runs: a capture opens nothing.
            if !sources.contains(key) {
                return fail(
                    StatusCode::CONFLICT,
                    "input_not_running",
                    &format!(
                        "input '{}' is not receiving right now (it is a standby input, or the stream is stopped)",
                        body.target
                    ),
                    &[],
                );
            }
            // An empty demand: the union with what the running streams want stays what it was.
            let demand = Demand {
                programs: Some(BTreeSet::new()),
                pids: Some(BTreeSet::new()),
                emm_caids: BTreeSet::new(),
            };
            match sources.subscribe(factory, demand) {
                Ok(sub) => TapTarget::Source(Box::new(sub)),
                Err(e) => {
                    return fail(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        &e.to_string(),
                        &[],
                    );
                }
            }
        }
        PacketCaptureSide::Output => {
            if !stream.outputs.iter().any(|o| o.id() == body.target) {
                return fail(
                    StatusCode::NOT_FOUND,
                    "output_not_found",
                    &format!("stream '{}' has no output '{}'", body.stream, body.target),
                    &[],
                );
            }
            let Some(info) = api.runtime().view().stream(&stream_id) else {
                return not_running(&body.stream);
            };
            let Some(output) = info.outputs.iter().find(|o| o.id.as_str() == body.target) else {
                return fail(
                    StatusCode::CONFLICT,
                    "output_not_running",
                    &format!("output '{}' is not running", body.target),
                    &[],
                );
            };
            TapTarget::Output(std::sync::Arc::clone(&output.stats))
        }
    };
    let spec = Spec {
        stream: body.stream.clone(),
        side: body.side,
        target: body.target.clone(),
        format: body.format.unwrap_or(PacketCaptureFormat::Pcap),
        seconds,
        max_bytes: u64::from(max_mb) << 20,
        by: crate::routes::mutate::actor_label(),
    };
    let data_dir = data_dir_of(&api);
    let captures = std::sync::Arc::clone(api.captures().jobs());
    match captures.start(&data_dir, &spec, target, api.cancel()) {
        Ok(capture) => {
            hint("capture.start", &capture);
            ok(&api, &capture)
        }
        Err(StartError::TooManyRunning) => fail(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            &format!(
                "{} captures are running already; stop one or wait for it to end",
                crate::packet_capture::MAX_RUNNING
            ),
            &[],
        ),
        Err(StartError::DiskFull { used }) => fail(
            StatusCode::CONFLICT,
            "capture_disk_full",
            &format!(
                "the captures use {} MiB of the {} MiB they may use; delete some, or lower `max_mb`",
                used >> 20,
                crate::packet_capture::MAX_TOTAL_BYTES >> 20
            ),
            &[],
        ),
        Err(StartError::Io(e)) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "capture_io",
            &format!("cannot create the capture file: {e}"),
            &[],
        ),
    }
}

fn not_running(stream: &str) -> Response {
    fail(
        StatusCode::CONFLICT,
        "stream_not_running",
        &format!("stream '{stream}' is not running"),
        &[],
    )
}

/// `GET /captures`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let data_dir = data_dir_of(&api);
    let captures = std::sync::Arc::clone(api.captures().jobs());
    match tokio::task::spawn_blocking(move || {
        captures.sweep(&data_dir, now_ms());
        captures.list(&data_dir)
    })
    .await
    {
        Ok(list) => ok(&api, &list),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "capture_io",
            &format!("cannot list the captures: {e}"),
            &[],
        ),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `GET /captures/{id}`.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let data_dir = data_dir_of(&api);
    let captures = std::sync::Arc::clone(api.captures().jobs());
    let wanted = id.clone();
    match tokio::task::spawn_blocking(move || captures.get(&data_dir, &wanted)).await {
        Ok(Some(capture)) => ok(&api, &capture),
        Ok(None) => not_found(&id),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "capture_io",
            &format!("cannot read the capture: {e}"),
            &[],
        ),
    }
}

/// `POST /captures/{id}/stop`.
pub(crate) async fn stop(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let captures = std::sync::Arc::clone(api.captures().jobs());
    if !captures.stop(&id) {
        return not_found(&id);
    }
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: Some("capture.stop".to_owned()),
            target: Some(id),
            detail: None,
        });
    }
    ok(&api, &json!({ "stopping": true }))
}

/// `DELETE /captures/{id}`.
pub(crate) async fn delete(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let data_dir = data_dir_of(&api);
    let captures = std::sync::Arc::clone(api.captures().jobs());
    let wanted = id.clone();
    let found = tokio::task::spawn_blocking(move || captures.delete(&data_dir, &wanted))
        .await
        .unwrap_or(false);
    if !found {
        return not_found(&id);
    }
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: Some("capture.delete".to_owned()),
            target: Some(id),
            detail: None,
        });
    }
    ok(&api, &json!({ "deleted": true }))
}

/// `GET /captures/{id}/download`: the file. A running capture gives what is written so far.
pub(crate) async fn download(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let data_dir = data_dir_of(&api);
    let captures = std::sync::Arc::clone(api.captures().jobs());
    let wanted = id.clone();
    let found = tokio::task::spawn_blocking(move || captures.file_of(&data_dir, &wanted))
        .await
        .ok()
        .flatten();
    let Some((path, capture)) = found else {
        return not_found(&id);
    };
    let Ok(file) = tokio::fs::File::open(&path).await else {
        return not_found(&id);
    };
    let running = capture.state == PacketCaptureState::Running;
    let length = if running {
        None
    } else {
        file.metadata().await.ok().map(|m| m.len())
    };
    let stream = futures_util::stream::unfold(file, |mut file| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), file))
            }
            Err(e) => Some((Err(e), file)),
        }
    });
    let mut response = Response::new(Body::from_stream(stream));
    let headers = response.headers_mut();
    let content_type = match capture.format {
        PacketCaptureFormat::Pcap => "application/vnd.tcpdump.pcap",
        PacketCaptureFormat::Ts => "video/mp2t",
    };
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(value) =
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", capture.file_name))
    {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Some(length) = length
        && let Ok(value) = HeaderValue::from_str(&length.to_string())
    {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    hint("capture.download", &capture);
    response
}
