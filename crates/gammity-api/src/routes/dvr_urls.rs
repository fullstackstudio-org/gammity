//! `POST /streams/{id}/dvr/urls` (tasks 10.3 and 10.4): ready-to-use catch-up, timeshift and
//! clip download URLs of the
//! archive of a stream. The addresses are plain paths: the effective policy of the archive
//! (`streams[].dvr.play`, else the normal precedence) decides when they are fetched. Operators
//! and admins only.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::PlayRequire;

use crate::ApiState;
use crate::auth::play_policy::{DVR_OUTPUT, effective_policy};
use crate::dto::{DvrUrlSet, DvrUrls, DvrUrlsRequest};
use crate::router::{fail, ok};
use crate::session_stats::record::parse_rfc3339;

/// Default length of the catch-up range and delay of the timeshift playlist.
const DEFAULT_DURATION_S: u32 = 3600;
const DEFAULT_DELAY_S: u32 = 60;

fn bad(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

pub(crate) fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Unix seconds or RFC 3339, between 2000 and 2100 (what the play routes accept).
pub(crate) fn parse_from(text: &str) -> Option<i64> {
    let text = text.trim();
    let secs = match text.parse::<i64>() {
        Ok(s) => s,
        Err(_) => parse_rfc3339(text)?.div_euclid(1000),
    };
    (946_684_800..4_102_444_800).contains(&secs).then_some(secs)
}

fn url_set(dir: &str, from: i64, duration_s: u32, delay_s: u32) -> DvrUrlSet {
    DvrUrlSet {
        vod: format!("{dir}index-{from}-{duration_s}.m3u8"),
        event: format!("{dir}index-{from}-now.m3u8"),
        timeshift: format!("{dir}timeshift_rel-{delay_s}.m3u8"),
        clip: format!("{dir}archive-{from}-{duration_s}.ts"),
        timeshift_ts: format!("{dir}timeshift_rel-{delay_s}.ts"),
        thumbnail: format!("{dir}{from}-preview.jpg"),
        thumbnail_mp4: format!("{dir}{from}-preview.mp4"),
        thumbnail_dated: format!("{dir}{}-preview.jpg", crate::play::dvr::dated_name(from)),
        thumbnails: format!("{dir}thumbnails-{from}-{duration_s}.vtt"),
    }
}

/// `POST /streams/{id}/dvr/urls`.
pub(crate) async fn build(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let req: DvrUrlsRequest = if body.iter().all(u8::is_ascii_whitespace) {
        DvrUrlsRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => return bad(&format!("invalid body: {e}")),
        }
    };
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
    let now = now_s();
    let duration_s = req.duration_s.unwrap_or(DEFAULT_DURATION_S);
    if duration_s == 0 || u64::from(duration_s) > u64::from(dvr.max_clip_h) * 3600 {
        return bad(&format!(
            "duration_s must be between 1 and {} (max_clip_h)",
            u64::from(dvr.max_clip_h) * 3600
        ));
    }
    let delay_s = req.delay_s.unwrap_or(DEFAULT_DELAY_S);
    if delay_s > 999_999 {
        return bad("delay_s must be at most 999999");
    }
    let from = match req.from.as_deref() {
        Some(text) => match parse_from(text) {
            Some(f) => f,
            None => return bad("from must be Unix seconds or an RFC 3339 timestamp"),
        },
        None => default_from(&api, &id, now, duration_s).await,
    };
    let policy = effective_policy(&config, &id, DVR_OUTPUT);
    let dir = format!("/dvr/{id}/");
    let alias = format!("/{id}/");
    ok(
        &api,
        &DvrUrls {
            stream: id.clone(),
            from,
            duration_s,
            delay_s,
            requires_user: policy.require == PlayRequire::User,
            urls: url_set(&dir, from, duration_s, delay_s),
            flussonic: config
                .settings
                .dvr
                .flussonic_urls
                .then(|| url_set(&alias, from, duration_s, delay_s)),
            live_preview: config
                .settings
                .dvr
                .flussonic_urls
                .then(|| format!("{alias}preview.jpg")),
        },
    )
}

/// One `duration_s` before the end of the recording, not before its start; without a
/// recording, `duration_s` before now.
async fn default_from(api: &ApiState, id: &str, now: u64, duration_s: u32) -> i64 {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let fallback = now - i64::from(duration_s);
    let Some(reader) = api
        .dvr()
        .and_then(gammity_dvr::DvrHandle::get)
        .and_then(|m| m.reader(id))
    else {
        return fallback;
    };
    match reader.ranges_async().await {
        Ok(ranges) => match (ranges.first(), ranges.last()) {
            (Some(first), Some(last)) => (last.end_ms.div_euclid(1000) - i64::from(duration_s))
                .max(first.start_ms.div_euclid(1000)),
            _ => fallback,
        },
        Err(_) => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_takes_unix_seconds_or_rfc_3339_in_range() {
        assert_eq!(parse_from("1796040000"), Some(1_796_040_000));
        assert_eq!(parse_from("2026-11-30T12:00:00Z"), Some(1_796_040_000));
        assert_eq!(parse_from("5"), None);
        assert_eq!(parse_from("99999999999"), None);
        assert_eq!(parse_from("soon"), None);
    }

    #[test]
    fn the_removed_signing_fields_are_refused() {
        // `ip` and `ttl_s` belonged to signed URLs; an old client gets a 400, not a silent
        // answer without the signature it expects.
        for body in [r#"{"ip":"192.0.2.1"}"#, r#"{"ttl_s":60}"#] {
            assert!(
                serde_json::from_str::<DvrUrlsRequest>(body).is_err(),
                "{body}"
            );
        }
        assert!(serde_json::from_str::<DvrUrlsRequest>(r#"{"from":"1796040000"}"#).is_ok());
    }

    #[test]
    fn url_sets_use_the_file_name_patterns() {
        let s = url_set("/dvr/news/", 1_796_040_000, 120, 60);
        assert_eq!(s.vod, "/dvr/news/index-1796040000-120.m3u8");
        assert_eq!(s.event, "/dvr/news/index-1796040000-now.m3u8");
        assert_eq!(s.timeshift, "/dvr/news/timeshift_rel-60.m3u8");
        assert_eq!(s.clip, "/dvr/news/archive-1796040000-120.ts");
        assert_eq!(s.timeshift_ts, "/dvr/news/timeshift_rel-60.ts");
        let s = url_set("/news/", 1_796_040_000, 120, 60);
        assert_eq!(s.vod, "/news/index-1796040000-120.m3u8");
        assert_eq!(s.clip, "/news/archive-1796040000-120.ts");
        assert_eq!(s.thumbnail, "/news/1796040000-preview.jpg");
        assert_eq!(s.thumbnail_mp4, "/news/1796040000-preview.mp4");
        assert_eq!(s.thumbnail_dated, "/news/2026/11/30/12/00/00-preview.jpg");
        assert_eq!(s.thumbnails, "/news/thumbnails-1796040000-120.vtt");
    }
}
