//! DVR (task 10.2): `GET /streams/{id}/dvr` (state, recorded ranges, size, drops; for a
//! stream that relays catch-up from link upstreams also their ranges, task 15L.8),
//! `GET /dvr` (every archive and the archive disk) and `DELETE /streams/{id}/dvr?before=`
//! (deletes the closed extents of the archive up to a time; administrators only, audited as
//! `dvr.delete`). The archives are configured through `streams[].dvr` and `settings.dvr`
//! (`PUT /config`).

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;

use crate::ApiState;
use crate::dto::DvrDeleted;
use crate::router::{fail, ok};
use crate::session_stats::record::parse_rfc3339;

/// `GET /dvr`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    let config = api.config().effective();
    ok(
        &api,
        &crate::dvr::overview(
            api.dvr(),
            &config.streams,
            config.settings.dvr.on_full,
            config.settings.dvr.min_free_gb,
        ),
    )
}

/// `GET /streams/{id}/dvr`.
pub(crate) async fn get_stream(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().effective();
    let stream = config.stream(&id);
    let manager = api.dvr().and_then(gammity_dvr::DvrHandle::get);
    let info = match manager {
        Some(manager) => crate::dvr::stream_info(&manager, &id, stream).await,
        // The archives are not ready (yet): a configured stream shows as starting.
        None => stream.map(|s| crate::dto::StreamDvrInfo {
            stream: id.clone(),
            configured: s.dvr.is_some(),
            enabled: crate::dvr::records(s),
            state: if api.dvr().is_some_and(|h| h.error().is_some()) {
                crate::dto::DvrState::Error
            } else if crate::dvr::records(s) {
                crate::dto::DvrState::Starting
            } else {
                crate::dto::DvrState::Disabled
            },
            last_error: api.dvr().and_then(gammity_dvr::DvrHandle::error),
            ranges: Vec::new(),
            from_ms: None,
            to_ms: None,
            bytes: 0,
            seconds: 0.0,
            extents: 0,
            dropped_segments: 0,
            queue_depth: 0,
            retention_h: s.dvr.as_ref().and_then(|d| d.retention_h),
            max_size_gb: s.dvr.as_ref().and_then(|d| d.max_size_gb),
            segment_s: s.dvr.as_ref().map(|d| d.segment_s),
            sync: None,
            remote_ranges: Vec::new(),
        }),
    };
    let info = info.map(|mut info| {
        if let Some(dvr) = stream.and_then(|s| s.dvr.as_ref()) {
            crate::dvr::add_remote(&mut info, dvr, &api.link().dvr_proxy().remote(&id));
            if dvr.mirrors() {
                crate::dvr::add_mirror(&mut info, api.link().dvr_mirrors().status(&id).as_ref());
            } else if dvr.repairs() {
                crate::dvr::add_repair(
                    &mut info,
                    api.link().dvr_mirrors().repair_status(&id).as_ref(),
                );
            }
        }
        info
    });
    match info {
        Some(info) => ok(&api, &info),
        None => not_found(&id),
    }
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "dvr_not_found",
        &format!("stream '{id}' has no DVR archive"),
        &[],
    )
}

/// The time of `before`: Unix seconds, or an RFC 3339 timestamp.
fn parse_before(text: &str) -> Option<i64> {
    let text = text.trim();
    match text.parse::<i64>() {
        Ok(secs) if (0..=253_402_300_799).contains(&secs) => Some(secs * 1000),
        Ok(_) => None,
        Err(_) => parse_rfc3339(text),
    }
}

/// `DELETE /streams/{id}/dvr?before=<unix seconds or RFC 3339>`: deletes the closed extents
/// of the archive that ended at or before that time. The extent being written stays; so does
/// every extent that holds anything newer.
pub(crate) async fn delete(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(r) = crate::inline_facade::Facade::of(&api).managed_conflict(&id) {
        return r;
    }
    let Some(before) = params.get("before").and_then(|b| parse_before(b)) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "'before' is required: a Unix time in seconds or an RFC 3339 timestamp",
            &[],
        );
    };
    let Some(manager) = api.dvr().and_then(gammity_dvr::DvrHandle::get) else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "dvr_unavailable",
            "the DVR archives are not ready",
            &[],
        );
    };
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: None,
            target: Some(id.clone()),
            detail: Some(json!({ "before_ms": before })),
        });
    }
    match manager.delete_before_async(&id, before).await {
        Ok((extents, bytes)) => {
            tracing::info!(archive = %id, extents, bytes, "DVR archive deleted up to a time by an administrator");
            if let Some(request) = crate::audit::context::current() {
                request.set_hint(crate::audit::Hint {
                    action: None,
                    target: Some(id.clone()),
                    detail: Some(
                        json!({ "before_ms": before, "extents": extents, "bytes": bytes }),
                    ),
                });
            }
            ok(
                &api,
                &DvrDeleted {
                    extents: u32::try_from(extents).unwrap_or(u32::MAX),
                    bytes,
                },
            )
        }
        Err(gammity_dvr::DvrError::NotFound(_)) => not_found(&id),
        Err(e) => {
            tracing::warn!(archive = %id, "deleting DVR data failed: {e}");
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "dvr_delete_failed",
                "the archive could not be trimmed",
                &[],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_before;

    #[test]
    fn before_takes_unix_seconds_or_rfc_3339() {
        assert_eq!(parse_before("1796000000"), Some(1_796_000_000_000));
        assert_eq!(parse_before(" 0 "), Some(0));
        assert_eq!(
            parse_before("2026-11-30T12:00:00Z"),
            Some(1_796_040_000_000)
        );
        assert_eq!(
            parse_before("2026-11-30T14:00:00+02:00"),
            Some(1_796_040_000_000)
        );
        for bad in ["", "-5", "soon", "99999999999999", "2026-13-01T00:00:00Z"] {
            assert_eq!(parse_before(bad), None, "{bad:?}");
        }
    }
}
