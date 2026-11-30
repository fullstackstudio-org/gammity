//! `POST /streams/{id}/dvr/urls` (tasks 10.3 and 10.4): ready-to-use catch-up, timeshift and
//! clip download URLs of the
//! archive of a stream, signed when the effective policy of the archive (`streams[].dvr.play`,
//! else the normal precedence) requires a token. Operators and admins only: a signed URL
//! admits whoever holds it.

use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{PlayPolicy, PlayRequire};

use crate::ApiState;
use crate::auth::play_policy::{DVR_OUTPUT, effective_policy};
use crate::auth::token_format::{Signing, sign_query};
use crate::dto::{DvrUrlSet, DvrUrls, DvrUrlsRequest};
use crate::router::{fail, ok};
use crate::session_stats::record::parse_rfc3339;

/// Default length of the catch-up range and delay of the timeshift playlist.
const DEFAULT_DURATION_S: u32 = 3600;
const DEFAULT_DELAY_S: u32 = 60;

fn bad(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Unix seconds or RFC 3339, between 2000 and 2100 (what the play routes accept).
fn parse_from(text: &str) -> Option<i64> {
    let text = text.trim();
    let secs = match text.parse::<i64>() {
        Ok(s) => s,
        Err(_) => parse_rfc3339(text)?.div_euclid(1000),
    };
    (946_684_800..4_102_444_800).contains(&secs).then_some(secs)
}

/// The query (`token=...`) that admits a client under `policy` for files below `dir`, or an
/// error message.
fn signed_query(
    policy: &PlayPolicy,
    stream: &str,
    dir: &str,
    ip: Option<IpAddr>,
    expires: u64,
    now: u64,
) -> Result<String, String> {
    let secret = policy
        .token_secret
        .as_ref()
        .ok_or("the policy has no token_secret")?
        .resolve()
        .map_err(|e| format!("the token secret cannot be read: {e}"))?;
    let salt = crate::auth::crypto::random_hex(8).ok_or("no random bytes available")?;
    Ok(sign_query(
        policy.token_format,
        &Signing {
            secret: secret.as_bytes(),
            stream,
            path: dir,
            expires,
            start: now.saturating_sub(10),
            ip: if policy.token_bind_ip { ip } else { None },
            salt: &salt,
        },
    ))
}

fn url_set(dir: &str, from: i64, duration_s: u32, delay_s: u32, query: Option<&str>) -> DvrUrlSet {
    let q = query.map(|q| format!("?{q}")).unwrap_or_default();
    DvrUrlSet {
        vod: format!("{dir}index-{from}-{duration_s}.m3u8{q}"),
        event: format!("{dir}index-{from}-now.m3u8{q}"),
        timeshift: format!("{dir}timeshift_rel-{delay_s}.m3u8{q}"),
        clip: format!("{dir}archive-{from}-{duration_s}.ts{q}"),
        timeshift_ts: format!("{dir}timeshift_rel-{delay_s}.ts{q}"),
        thumbnail: format!("{dir}{from}-preview.jpg{q}"),
        thumbnail_mp4: format!("{dir}{from}-preview.mp4{q}"),
        thumbnails: format!("{dir}thumbnails-{from}-{duration_s}.vtt{q}"),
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
    let ip = match req.ip.as_deref().map(str::parse::<IpAddr>) {
        None => None,
        Some(Ok(ip)) => Some(ip.to_canonical()),
        Some(Err(_)) => return bad("ip must be an IP address"),
    };
    let policy = effective_policy(&config, &id, DVR_OUTPUT);
    let signed = policy.require == PlayRequire::Token;
    if signed && policy.token_bind_ip && ip.is_none() {
        return bad("the policy binds tokens to the client address: give ip");
    }
    let ttl = u64::from(req.ttl_s.unwrap_or(policy.token_ttl_s).max(1));
    let expires = now + ttl;
    let dir = format!("/dvr/{id}/");
    let alias = format!("/{id}/");
    let sign = |dir: &str| -> Result<Option<String>, String> {
        if signed {
            signed_query(policy, &id, dir, ip, expires, now).map(Some)
        } else {
            Ok(None)
        }
    };
    let (q, alias_q) = match (sign(&dir), sign(&alias)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            return fail(StatusCode::CONFLICT, "token_unavailable", &e, &[]);
        }
    };
    ok(
        &api,
        &DvrUrls {
            stream: id.clone(),
            from,
            duration_s,
            delay_s,
            signed,
            expires: signed.then_some(expires),
            requires_user: policy.require == PlayRequire::User,
            urls: url_set(&dir, from, duration_s, delay_s, q.as_deref()),
            flussonic: config
                .settings
                .dvr
                .flussonic_urls
                .then(|| url_set(&alias, from, duration_s, delay_s, alias_q.as_deref())),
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
    fn url_sets_use_the_file_name_patterns() {
        let s = url_set(
            "/dvr/news/",
            1_796_040_000,
            120,
            60,
            Some("token=a&expires=1"),
        );
        assert_eq!(
            s.vod,
            "/dvr/news/index-1796040000-120.m3u8?token=a&expires=1"
        );
        assert_eq!(
            s.event,
            "/dvr/news/index-1796040000-now.m3u8?token=a&expires=1"
        );
        assert_eq!(
            s.timeshift,
            "/dvr/news/timeshift_rel-60.m3u8?token=a&expires=1"
        );
        assert_eq!(
            s.clip,
            "/dvr/news/archive-1796040000-120.ts?token=a&expires=1"
        );
        assert_eq!(
            s.timeshift_ts,
            "/dvr/news/timeshift_rel-60.ts?token=a&expires=1"
        );
        let s = url_set("/news/", 1_796_040_000, 120, 60, None);
        assert_eq!(s.vod, "/news/index-1796040000-120.m3u8");
        assert_eq!(s.clip, "/news/archive-1796040000-120.ts");
        assert_eq!(s.thumbnail, "/news/1796040000-preview.jpg");
        assert_eq!(s.thumbnail_mp4, "/news/1796040000-preview.mp4");
        assert_eq!(s.thumbnails, "/news/thumbnails-1796040000-120.vtt");
    }
}
