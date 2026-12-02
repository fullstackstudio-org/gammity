//! `/{stream}/media_info.json` and `/{stream}/recording_status.json`, the Flussonic-shaped JSON
//! of a stream, against a real engine: a stream that plays a fixture file, the access gate, a
//! stream that does not run, and the paths that must never be answered.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{Reply, Server};
use serde_json::Value;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

fn config(settings: &str) -> String {
    format!(
        r#"{{ "version": 1, {settings}
  "auth": {{ "backends": [{{ "type": "static", "id": "list", "tokens": [
      {{ "token": "tok-locked", "streams": ["locked"] }},
      {{ "token": "tok-tv", "streams": ["tv"] }} ] }}] }},
  "streams": [
    {{ "id": "tv", "name": "Test TV",
       "inputs": [{{ "type": "file", "id": "f", "path": "{subs}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "locked", "play": {{ "backend": "list" }},
       "inputs": [{{ "type": "file", "id": "f", "path": "{h264}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "off", "enabled": false,
       "inputs": [{{ "type": "file", "id": "f", "path": "{h264}" }}] }},
    {{ "id": "mux", "name": "Muxed",
       "inputs": [{{ "type": "file", "id": "f", "path": "{mpts}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "mp2", "inputs": [{{ "type": "file", "id": "f", "path": "{mp2}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
  ] }}"#,
        subs = fixture("subtitles_spts.ts"),
        h264 = fixture("h264_aac_spts.ts"),
        mp2 = fixture("mpeg2_mp2_spts.ts"),
        mpts = fixture("mpts_3programs.ts"),
    )
}

async fn get(s: &Server, path: &str) -> Reply {
    s.call(Method::GET, path, "127.0.0.1", &[]).await
}

/// Waits until `path` answers 200, and returns its JSON.
async fn wait_json(s: &Server, path: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = get(s, path).await;
        if r.status == StatusCode::OK {
            return r.json();
        }
        assert!(Instant::now() < deadline, "{path}: {} {}", r.status, r.text);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn track<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["track_id"] == id)
        .unwrap_or_else(|| panic!("no track {id} in {v}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_info_describes_the_programme_and_its_tracks() {
    let s = Server::start("media-info", &config("")).await;
    let v = wait_json(&s, "/tv/media_info.json").await;

    let r = get(&s, "/tv/media_info.json").await;
    assert_eq!(r.headers.get("content-type").unwrap(), "application/json");
    assert_eq!(r.headers.get("cache-control").unwrap(), "no-store");
    assert_eq!(r.headers.get("access-control-allow-origin").unwrap(), "*");

    assert_eq!(v["flow_type"], "stream");
    assert_eq!(v["stream_id"], 0);
    assert_eq!(v["program_id"], 1);
    // The title is the SDT service name when the stream carries one, else the stream's name.
    assert!(v["title"].is_string(), "{v}");

    // The fixture: H.264 Main 320x180 at 25 Hz with a keyframe every 50 pictures and two
    // B-frames, mono AAC at 48 kHz, a teletext stream and a DVB subtitle stream (`nld`).
    let video = track(&v, "v1");
    assert_eq!(video["content"], "video");
    assert_eq!(video["codec"], "h264");
    assert_eq!(video["width"], 320);
    assert_eq!(video["height"], 180);
    assert_eq!(video["pixel_width"], 320);
    assert_eq!(video["profile"], "Main");
    assert_eq!(video["level"], "1.2");
    assert_eq!(video["pix_fmt"], "yuv420p");
    assert_eq!(video["is_progressive"], true);
    assert_eq!(video["sar_width"], 1);
    assert_eq!(video["sar_height"], 1);
    assert_eq!(video["fps"], 25.0);
    assert_eq!(video["avg_fps"], 25.0);
    assert_eq!(video["bframes"], 2);
    assert!(video["closed_captions"].is_array(), "{v}");
    assert_eq!(video["last_gop"], 50, "{v}");
    assert_eq!(video["avg_gop"], 50);
    assert!(video["bitrate"].as_u64().unwrap() > 0);
    assert!(video.get("length_size").is_none());

    let audio = track(&v, "a1");
    assert_eq!(audio["content"], "audio");
    assert_eq!(audio["codec"], "aac");
    assert_eq!(audio["channels"], 1);
    assert_eq!(audio["sample_rate"], 48000);
    assert_eq!(audio["avg_fps"], 46.88);

    let teletext = track(&v, "t1");
    assert_eq!(teletext["content"], "text");
    assert_eq!(teletext["codec"], "text");
    assert_eq!(teletext["language"], "nld");
    let subtitle = track(&v, "l1");
    assert_eq!(subtitle["content"], "application");
    assert_eq!(subtitle["codec"], "subtitle");
    assert_eq!(subtitle["language"], "nld");
    assert_eq!(v["tracks"].as_array().unwrap().len(), 4);

    // HEAD answers the headers of the GET; the sample is cached, so a second read is the same.
    let head = s
        .call(Method::HEAD, "/tv/media_info.json", "127.0.0.1", &[])
        .await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(
        head.headers
            .get("content-length")
            .unwrap()
            .to_str()
            .unwrap(),
        r.text.len().to_string()
    );
    assert!(head.text.is_empty());
    let again = get(&s, "/tv/media_info.json").await.json();
    assert_eq!(again["tracks"][1]["width"], 320);
    assert_eq!(again["tracks"][1]["avg_gop"], 50);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_title_is_the_sdt_service_name_of_the_programme() {
    let s = Server::start("media-info-sdt", &config("")).await;
    // The first programme of a multiplex: its SDT name wins over the name of the stream.
    let v = wait_json(&s, "/mux/media_info.json").await;
    assert_eq!(v["title"], "Een", "{v}");
    assert_eq!(v["program_id"], 101);
    let video = track(&v, "v1");
    assert_eq!(video["codec"], "h264");
    assert!(video["width"].as_u64().unwrap() > 0, "{v}");
    assert_eq!(track(&v, "a1")["codec"], "aac");
    // The provider is left out when the SDT names none.
    if let Some(p) = v.get("provider") {
        assert!(p.as_str().is_some_and(|p| !p.is_empty()), "{v}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_info_of_an_mpeg2_stream_and_the_track_ids_match_the_selectors() {
    let s = Server::start("media-info-mpeg2", &config("")).await;
    let v = wait_json(&s, "/mp2/media_info.json").await;
    let video = track(&v, "v1");
    assert_eq!(video["codec"], "mpeg2video");
    assert!(video["width"].as_u64().unwrap() > 0, "{v}");
    assert!(video["height"].as_u64().unwrap() > 0);
    // Not told by an MPEG-2 sequence header: left out.
    assert!(video.get("profile").is_none());
    let audio = track(&v, "a1");
    assert_eq!(audio["codec"], "mp2");
    assert_eq!(audio["language"], "nld");
    assert!(audio["sample_rate"].as_u64().unwrap() > 0);

    // The ids are selectors of a play request too: `a1`, `v1`, `l1` and `t1` are accepted.
    let tv = get(&s, "/tv/media_info.json").await;
    assert_eq!(tv.status, StatusCode::OK);
    for selector in ["v1", "a1", "t1", "l1", "v1a1"] {
        let r = s
            .call(
                Method::HEAD,
                &format!("/play/tv?tracks={selector}"),
                "127.0.0.1",
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{selector}: {}", r.text);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_info_is_admitted_like_a_play_request() {
    let s = Server::start("media-info-access", &config("")).await;
    // Without a token a stream with a policy refuses, whatever the method.
    let r = get(&s, "/locked/media_info.json").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
    let r = s
        .call(Method::HEAD, "/locked/media_info.json", "127.0.0.1", &[])
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The refusal of a play request of the stream is the same.
    let play = get(&s, "/play/locked").await;
    assert_eq!(play.status, StatusCode::UNAUTHORIZED);
    assert_eq!(play.text, get(&s, "/locked/media_info.json").await.text);
    // A token of another stream is refused (403), the right one opens it.
    let r = get(&s, "/locked/media_info.json?token=tok-tv").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let v = wait_json(&s, "/locked/media_info.json?token=tok-locked").await;
    assert_eq!(v["flow_type"], "stream");
    // The status of a stream without an archive is policed the same way.
    let r = get(&s, "/locked/recording_status.json").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
    let r = get(&s, "/locked/recording_status.json?token=tok-locked").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.text, r#"{"locked":{}}"#);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_does_not_run_is_not_ready_and_other_paths_are_not_answered() {
    let s = Server::start("media-info-off", &config("")).await;
    // Configured but disabled: there is nothing to describe yet.
    let r = get(&s, "/off/media_info.json").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text);
    assert_eq!(r.headers.get("retry-after").unwrap(), "1");
    assert_eq!(r.json()["error"], "stream_not_running");
    // The empty answer of the status of a stream that records nothing.
    let r = get(&s, "/off/recording_status.json").await;
    assert_eq!(r.text, r#"{"off":{}}"#);
    // Unknown streams and other names under a stream are nobody's JSON.
    for path in [
        "/nosuch/media_info.json",
        "/tv/media_info.json/",
        "/tv/media_info",
        "/tv/media_info.json.gz",
        "/tv/Media_Info.json",
        "/dvr/media_info.json",
        "/tv~source/media_info.json",
    ] {
        let r = get(&s, path).await;
        assert!(
            r.json().get("flow_type").is_none() && !r.text.contains("\"tracks\""),
            "{path}: {} {}",
            r.status,
            r.text
        );
    }
    // POST is not allowed, OPTIONS is the CORS preflight.
    let r = s
        .call(Method::POST, "/tv/media_info.json", "127.0.0.1", &[])
        .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    let r = s
        .call(Method::OPTIONS, "/tv/media_info.json", "127.0.0.1", &[])
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flussonic_urls_off_switches_the_json_files_off() {
    let s = Server::start(
        "media-info-off-switch",
        &config(r#""settings": { "dvr": { "flussonic_urls": false } },"#),
    )
    .await;
    for path in ["/tv/media_info.json", "/tv/recording_status.json"] {
        let r = get(&s, path).await;
        assert!(
            !r.text.contains("flow_type") && !r.text.contains(r#"{"tv":"#),
            "{path}: {} {}",
            r.status,
            r.text
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inline_transcoded_stream_answers_for_the_parent_without_internal_ids() {
    let text = format!(
        r#"{{ "version": 1, "streams": [ {{ "id": "tv", "name": "Inline",
            "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
            "transcode": {{ "renditions": [
              {{ "id": "hd", "video": {{ "codec": "h264", "height": 720, "bitrate_kbps": 2000 }} }},
              {{ "id": "sd", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 800 }} }} ] }} }} ] }}"#,
        fixture("h264_aac_spts.ts")
    );
    let s = Server::start("media-info-inline", &text).await;
    // Whether or not an encoder runs here, nothing but the parent's id is ever answered.
    let r = get(&s, "/tv/media_info.json").await;
    assert!(
        r.status == StatusCode::OK || r.status == StatusCode::SERVICE_UNAVAILABLE,
        "{} {}",
        r.status,
        r.text
    );
    assert!(!r.text.contains('~'), "{}", r.text);
    for internal in ["tv~source", "tv~sd", "tv~transcode"] {
        let r = get(&s, &format!("/{internal}/media_info.json")).await;
        assert!(!r.text.contains("\"tracks\""), "{internal}: {}", r.text);
    }
}
