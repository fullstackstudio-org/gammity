//! `settings.dvr.flussonic_urls`: with the switch off none of the Flussonic-style addresses
//! (`/{stream}/...`: archive playlists, clips, stills, thumbnails, the live picture and the two
//! JSON files) is answered, while gammity's own routes (`/dvr/{stream}/...`,
//! `/preview/{id}.jpg`, the API) keep working; and the switch is read on every request, so a
//! config reload turns the addresses off and on again without a restart.
//!
//! What "not served" means here: the router has no other route for such a path, so the request
//! falls through to the dashboard shell (`200 text/html`, the listener of this harness has
//! the UI role) or to a `404` (a play-only listener). Never to the media or JSON the address
//! would answer when the switch is on.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{Reply, Server, fixture};
use serde_json::{Value, json};

/// A looping stream with a preview output and an archive of one-second segments.
fn config(flussonic_urls: bool) -> String {
    json!({
        "version": 1,
        "settings": { "dvr": { "dir": "dvr", "min_free_gb": 1, "flussonic_urls": flussonic_urls } },
        "streams": [{
            "id": "cam",
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts"), "loop": true }],
            "outputs": [
                { "type": "http_ts", "id": "http" },
                { "type": "preview", "id": "pv" }
            ],
            "dvr": { "retention_h": 1, "segment_s": 1 }
        }]
    })
    .to_string()
}

fn ffmpeg_present() -> bool {
    std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// What a Flussonic-style address answers when it is served.
#[derive(Clone, Copy)]
enum Kind {
    /// An HLS playlist (`mpegurl`).
    Playlist,
    /// A DASH manifest.
    Dash,
    /// A clip export (`video/mp2t`).
    Clip,
    /// A JPEG still (`503` without ffmpeg).
    Jpeg,
    /// A one-frame MP4, or the 302 to the keyframe's own second.
    Mp4OrRedirect,
    /// A redirect (`preview.mp4` -> newest keyframe).
    Redirect,
    /// A WebVTT thumbnail track.
    Vtt,
    /// A JSON document.
    Json,
}

impl Kind {
    fn matches(self, r: &Reply, ffmpeg: bool) -> bool {
        let ct = r
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        match self {
            Self::Playlist => r.status == StatusCode::OK && ct.contains("mpegurl"),
            Self::Dash => r.status == StatusCode::OK && ct.contains("dash"),
            Self::Clip => r.status == StatusCode::OK && ct.contains("mp2t"),
            Self::Jpeg if ffmpeg => r.status == StatusCode::OK && ct.contains("image/jpeg"),
            Self::Jpeg => r.status == StatusCode::SERVICE_UNAVAILABLE && !ct.contains("html"),
            Self::Mp4OrRedirect => {
                (r.status == StatusCode::OK && ct.contains("video/mp4"))
                    || r.status.is_redirection()
            }
            Self::Redirect => r.status.is_redirection(),
            Self::Vtt => r.status == StatusCode::OK && ct.contains("text/vtt"),
            Self::Json => r.status == StatusCode::OK && ct.contains("application/json"),
        }
    }
}

/// The address is not answered by any play or archive route: a `404`, or the dashboard shell
/// (never a redirect, a playlist, a picture, JSON or media).
fn assert_not_served(path: &str, r: &Reply) {
    let ct = r
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let shell = r.status == StatusCode::OK && ct.starts_with("text/html");
    assert!(
        r.status == StatusCode::NOT_FOUND || shell,
        "{path} is served with the switch off: {} {ct} {}",
        r.status,
        r.text.chars().take(120).collect::<String>()
    );
    assert!(
        !r.text.contains("#EXTM3U") && !r.text.contains("<MPD") && !r.text.contains("WEBVTT"),
        "{path} answered a manifest with the switch off"
    );
    assert!(
        !r.headers.contains_key("location"),
        "{path} redirects with the switch off"
    );
}

async fn get(s: &Server, path: &str) -> Reply {
    s.call(Method::GET, path, "127.0.0.1", &[]).await
}

/// `YYYY/MM/DD/HH/MM/SS` (UTC) of Unix seconds: Flussonic's dated name of a still (civil from
/// days, Howard Hinnant).
fn dated_name(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}/{m:02}/{d:02}/{:02}/{:02}/{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// `(path, what it answers when on)` for the Flussonic-style addresses of the stream `cam`,
/// for a recording that covers `from_s..from_s+3`.
fn alias_routes(from_s: i64) -> Vec<(String, Kind)> {
    vec![
        (format!("/cam/index-{from_s}-3.m3u8"), Kind::Playlist),
        (format!("/cam/index-{from_s}-now.m3u8"), Kind::Playlist),
        ("/cam/timeshift_rel-2.m3u8".into(), Kind::Playlist),
        (format!("/cam/timeshift_abs-{from_s}.m3u8"), Kind::Playlist),
        (format!("/cam/index-{from_s}-3.mpd"), Kind::Dash),
        (format!("/cam/archive-{from_s}-3.ts"), Kind::Clip),
        (format!("/cam/{from_s}-preview.jpg"), Kind::Jpeg),
        (
            format!("/cam/{}-preview.jpg", dated_name(from_s)),
            Kind::Jpeg,
        ),
        (format!("/cam/{from_s}-preview.mp4"), Kind::Mp4OrRedirect),
        ("/cam/preview.mp4".into(), Kind::Redirect),
        (format!("/cam/thumbnails-{from_s}-3.vtt"), Kind::Vtt),
        ("/cam/preview.jpg".into(), Kind::Jpeg),
        ("/cam/recording_status.json".into(), Kind::Json),
        ("/cam/media_info.json".into(), Kind::Json),
    ]
}

/// gammity's own addresses, served whatever the switch says. (`/api/v1/streams/{id}/preview.jpg`
/// is not among them: the shared harness does not hand the preview registry to the API, as
/// `gammity run` does; the switch does not govern it, see `tests/preview.rs`.)
fn own_routes(from_s: i64) -> Vec<(String, Kind)> {
    vec![
        (format!("/dvr/cam/index-{from_s}-3.m3u8"), Kind::Playlist),
        (format!("/dvr/cam/index-{from_s}-now.m3u8"), Kind::Playlist),
        ("/dvr/cam/timeshift_rel-2.m3u8".into(), Kind::Playlist),
        (format!("/dvr/cam/index-{from_s}-3.mpd"), Kind::Dash),
        (format!("/dvr/cam/archive-{from_s}-3.ts"), Kind::Clip),
        (format!("/dvr/cam/{from_s}-preview.jpg"), Kind::Jpeg),
        (
            format!("/dvr/cam/{from_s}-preview.mp4"),
            Kind::Mp4OrRedirect,
        ),
        ("/dvr/cam/preview.mp4".into(), Kind::Redirect),
        (format!("/dvr/cam/thumbnails-{from_s}-3.vtt"), Kind::Vtt),
        ("/dvr/cam/recording_status.json".into(), Kind::Json),
        ("/preview/cam.jpg".into(), Kind::Jpeg),
    ]
}

/// Waits until `path` is answered as `kind` (the first pictures and playlists need the
/// recording and the preview to have started).
async fn wait_kind(s: &Server, path: &str, kind: Kind, ffmpeg: bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let r = get(s, path).await;
        if kind.matches(&r, ffmpeg) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{path} never answered: {} {}",
            r.status,
            r.text.chars().take(120).collect::<String>()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn assert_own_routes(s: &Server, from_s: i64, ffmpeg: bool) {
    for (path, kind) in own_routes(from_s) {
        wait_kind(s, &path, kind, ffmpeg).await;
    }
}

async fn assert_aliases_off(s: &Server, from_s: i64) {
    for (path, _) in alias_routes(from_s) {
        assert_not_served(&path, &get(s, &path).await);
    }
    // HEAD and OPTIONS (the CORS preflight of `media_info.json`) are not answered either.
    for (method, path) in [
        (Method::HEAD, format!("/cam/index-{from_s}-3.m3u8")),
        (Method::OPTIONS, "/cam/media_info.json".to_owned()),
    ] {
        let r = s.call(method, &path, "127.0.0.1", &[]).await;
        assert!(
            r.status != StatusCode::NO_CONTENT
                && !r
                    .headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|c| c.contains("mpegurl")),
            "{path}: {}",
            r.status
        );
    }
}

async fn assert_aliases_on(s: &Server, from_s: i64, ffmpeg: bool) {
    for (path, kind) in alias_routes(from_s) {
        wait_kind(s, &path, kind, ffmpeg).await;
    }
}

/// The URL set of `POST /streams/cam/dvr/urls`: the Flussonic addresses are listed only while
/// the switch is on.
async fn urls(s: &Server, from_s: i64) -> Value {
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/streams/cam/dvr/urls",
            None,
            &json!({ "from": from_s.to_string(), "duration_s": 3 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"].clone()
}

/// Rewrites the config with `flussonic_urls` and waits until the running config shows it.
async fn reload(s: &Server, flussonic_urls: bool) {
    s.write_config(&config(flussonic_urls));
    s.wait_until("the reload", async |s| {
        s.store.config().settings.dvr.flussonic_urls == flussonic_urls
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flussonic_addresses_follow_the_switch_and_a_reload_flips_them_without_a_restart() {
    let ffmpeg = ffmpeg_present();
    let s = Server::start_with_guide("dvr-flussonic-off", &config(false)).await;

    // Wait for a recording of a few seconds, with the switch off: only gammity's own address
    // can tell that it exists.
    let deadline = Instant::now() + Duration::from_secs(40);
    let from_s = loop {
        let info = s.get("/api/v1/streams/cam/dvr").await.json();
        let from_ms = info["data"]["from_ms"].as_i64().unwrap_or(0);
        let to_ms = info["data"]["to_ms"].as_i64().unwrap_or(0);
        if from_ms > 0 && to_ms - from_ms >= 6000 {
            break from_ms / 1000 + 1;
        }
        assert!(Instant::now() < deadline, "no recording yet: {info}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    wait_kind(&s, "/dvr/cam/recording_status.json", Kind::Json, ffmpeg).await;
    wait_kind(&s, "/preview/cam.jpg", Kind::Jpeg, ffmpeg).await;

    // Off: the aliases are gone, gammity's own routes work, the URL builder lists no alias.
    assert_aliases_off(&s, from_s).await;
    assert_own_routes(&s, from_s, ffmpeg).await;
    let set = urls(&s, from_s).await;
    assert!(set["flussonic"].is_null(), "{set}");
    assert!(set["live_preview"].is_null(), "{set}");
    assert_eq!(
        set["urls"]["vod"],
        format!("/dvr/cam/index-{from_s}-3.m3u8"),
        "{set}"
    );

    // On, by a reload: the aliases answer at once, without a restart.
    reload(&s, true).await;
    assert_aliases_on(&s, from_s, ffmpeg).await;
    assert_own_routes(&s, from_s, ffmpeg).await;
    let set = urls(&s, from_s).await;
    assert_eq!(
        set["flussonic"]["vod"],
        format!("/cam/index-{from_s}-3.m3u8"),
        "{set}"
    );
    assert_eq!(set["live_preview"], "/cam/preview.jpg", "{set}");
    // The same file under both prefixes.
    let own = get(&s, &format!("/dvr/cam/index-{from_s}-3.m3u8")).await;
    let alias = get(&s, &format!("/cam/index-{from_s}-3.m3u8")).await;
    assert_eq!(own.text, alias.text);
    assert_eq!(
        set["flussonic"]["thumbnail_dated"],
        format!("/cam/{}-preview.jpg", dated_name(from_s)),
        "{set}"
    );

    // Off again.
    reload(&s, false).await;
    assert_aliases_off(&s, from_s).await;
    assert_own_routes(&s, from_s, ffmpeg).await;
    let set = urls(&s, from_s).await;
    assert!(set["flussonic"].is_null(), "{set}");
    assert!(set["live_preview"].is_null(), "{set}");
}
