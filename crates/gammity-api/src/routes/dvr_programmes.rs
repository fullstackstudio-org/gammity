//! `GET /streams/{id}/dvr/programmes?from=&to=` (task 10.5, AD-21): the programmes of the
//! guide channel of a stream, each with how much of it the archive holds and, where something
//! is recorded, the URLs to play it. A lookup on request: nothing is stored with the archive.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_dvr::TimeRange;

use super::dvr_urls::{now_s, parse_from};
use crate::ApiState;
use crate::dto::DvrProgrammes;
use crate::dvr_programmes::{JoinOptions, MAX_PROGRAMMES, Padding, join};
use crate::router::{fail, ok};

/// Default window: this long before `to`.
const DEFAULT_WINDOW_S: i64 = 24 * 3600;
/// Longest window asked for (the guide holds at most this many days).
const MAX_WINDOW_S: i64 = 14 * 24 * 3600;

fn bad(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// The recorded ranges of `id`: the local archive and, for a stream that relays its catch-up
/// from link upstreams (`dvr.sync.mode: "proxy"`), the ranges of the upstreams, and in a
/// cluster those of the other nodes that this node's fallback can serve
/// (`nodes::policy::dvr_fallback`). The programmes join merges them.
pub(crate) async fn recorded_ranges(
    api: &ApiState,
    id: &str,
    dvr: &gammity_config::model::StreamDvr,
) -> std::io::Result<Vec<TimeRange>> {
    let mut ranges = match api
        .dvr()
        .and_then(gammity_dvr::DvrHandle::get)
        .and_then(|m| m.reader(id))
    {
        Some(reader) => reader.ranges_async().await?,
        None => Vec::new(),
    };
    if dvr.falls_back() {
        ranges.extend(
            api.link()
                .dvr_proxy()
                .remote(id)
                .ranges
                .iter()
                .map(|&(start_ms, end_ms)| TimeRange { start_ms, end_ms }),
        );
    }
    // The other nodes of a cluster that answer catch-up for this node (task 15.11).
    ranges.extend(
        api.link()
            .dvr_proxy()
            .cluster_ranges(id)
            .into_iter()
            .map(|(start_ms, end_ms)| TimeRange { start_ms, end_ms }),
    );
    Ok(ranges)
}

/// `GET /streams/{id}/dvr/programmes`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let config = api.config().effective();
    let Some(stream) = config.stream(&id) else {
        return fail(
            StatusCode::NOT_FOUND,
            "stream_not_found",
            &format!("no stream '{id}'"),
            &[],
        );
    };
    let Some(dvr) = stream.dvr.as_ref() else {
        return fail(
            StatusCode::NOT_FOUND,
            "dvr_not_found",
            &format!("stream '{id}' has no DVR archive"),
            &[],
        );
    };
    let Some(epg) = stream.epg.as_ref() else {
        return fail(
            StatusCode::NOT_FOUND,
            "epg_not_found",
            &format!("stream '{id}' has no guide channel (streams[].epg)"),
            &[],
        );
    };
    let now = i64::try_from(now_s()).unwrap_or(i64::MAX);
    let to = match params.get("to") {
        Some(text) => match parse_from(text) {
            Some(t) => t,
            None => return bad("to must be Unix seconds or an RFC 3339 timestamp"),
        },
        None => now,
    };
    let from = match params.get("from") {
        Some(text) => match parse_from(text) {
            Some(f) => f,
            None => return bad("from must be Unix seconds or an RFC 3339 timestamp"),
        },
        None => to - DEFAULT_WINDOW_S,
    };
    if to <= from || to - from > MAX_WINDOW_S {
        return bad("the window must be between 1 second and 14 days");
    }

    // A source that has not delivered the channel yet is an empty guide, not an error.
    let programmes = api
        .epg()
        .and_then(|manager| {
            manager
                .store()
                .programmes_between(&epg.source, &epg.channel, from, to)
        })
        .unwrap_or_default();
    let ranges = match recorded_ranges(&api, &id, dvr).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(stream = %id, error = %e, "reading the DVR ranges failed");
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "dvr_read_failed",
                "the archive could not be read",
                &[],
            );
        }
    };
    let dir = format!("/dvr/{id}/");
    let rows = join(
        &programmes[..programmes.len().min(MAX_PROGRAMMES)],
        ranges,
        &JoinOptions {
            dir: &dir,
            padding: Padding::of(dvr),
            max_clip_h: dvr.max_clip_h,
            language: epg.language.as_deref(),
        },
    );
    ok(
        &api,
        &DvrProgrammes {
            stream: id,
            from,
            to,
            padding_s: dvr.epg_padding_s,
            padding_after_s: dvr.padding_after_s(),
            programmes: rows,
        },
    )
}
