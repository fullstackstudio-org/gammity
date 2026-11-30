//! RTMP ingest (task 9.2): `GET /rtmp` (listeners, publish names of the running listener
//! inputs, connected publishers with their codecs and counters) and
//! `DELETE /rtmp/publishers/{id}` (disconnects a publisher; it may reconnect). The server
//! and the inputs are configured through `PUT /config` (`rtmp`, inputs of type `rtmp`);
//! stream keys never appear here.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_input::rtmp::RtmpSnapshot;
use serde_json::json;

use crate::ApiState;
use crate::dto::{
    RtmpListenerInfo, RtmpNameEntry, RtmpOverview, RtmpPlayEntry, RtmpPublisherEntry,
};
use crate::router::{fail, ok};

/// The API view of a registry snapshot.
#[must_use]
pub fn overview(snapshot: &RtmpSnapshot) -> RtmpOverview {
    RtmpOverview {
        running: snapshot.app.is_some(),
        app: snapshot.app.clone(),
        listeners: snapshot
            .listeners
            .iter()
            .map(|l| RtmpListenerInfo {
                bind: l.bind.to_string(),
                tls: l.tls,
                bound: l.local.is_some(),
                error: l.error.clone(),
            })
            .collect(),
        names: snapshot
            .names
            .iter()
            .map(|n| RtmpNameEntry {
                name: n.name.clone(),
                stream: n.stream.clone(),
                input: n.input.clone(),
                key_required: n.key_required,
                publisher: n.publisher,
            })
            .collect(),
        plays: snapshot
            .plays
            .iter()
            .map(|p| RtmpPlayEntry {
                name: p.name.clone(),
                stream: p.stream.clone(),
                output: p.output.clone(),
            })
            .collect(),
        publishers: snapshot
            .publishers
            .iter()
            .map(|p| RtmpPublisherEntry {
                id: p.id,
                name: p.name.clone(),
                stream: p.stream.clone(),
                input: p.input.clone(),
                remote: p.remote.to_string(),
                tls: p.tls,
                user: p.user.clone(),
                started_ms: p.started_ms,
                video_codec: p.stats.video_codec().map(str::to_owned),
                audio_codec: p.stats.audio_codec().map(str::to_owned),
                bytes: p.stats.bytes.get(),
                video_frames: p.stats.video_frames.get(),
                audio_frames: p.stats.audio_frames.get(),
                keyframes: p.stats.keyframes.get(),
                dropped_frames: p.stats.dropped_frames.get(),
                discontinuities: p.stats.discontinuities.get(),
            })
            .collect(),
    }
}

/// `GET /rtmp`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    let snapshot = api.rtmp().map(|r| r.snapshot()).unwrap_or_default();
    ok(&api, &overview(&snapshot))
}

/// `DELETE /rtmp/publishers/{id}`.
pub(crate) async fn disconnect(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let found = id
        .parse::<u64>()
        .ok()
        .zip(api.rtmp())
        .is_some_and(|(id, registry)| registry.disconnect(id, gammity_core::session::REASON_ADMIN));
    if found {
        tracing::info!(publisher = %id, "RTMP publisher disconnected by an operator");
        ok(&api, &json!({ "disconnected": true }))
    } else {
        fail(
            StatusCode::NOT_FOUND,
            "publisher_not_found",
            &format!("no RTMP publisher with id '{id}'"),
            &[],
        )
    }
}
