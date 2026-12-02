//! `GET /api/v1/streams/{id}/media`, the tracks the active input delivers and the tracks the
//! stream sends, against a real engine playing fixture files: ids that are the selectors of
//! `?tracks=` and the `track_id`s of `media_info.json`, the properties the media sampler finds,
//! the PIDs of a remapped track on both sides, and the refusals.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use serde_json::Value;

fn config() -> String {
    format!(
        r#"{{ "version": 1,
  "streams": [
    {{ "id": "sub", "inputs": [{{ "type": "file", "id": "f", "path": "{subs}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "mp2", "inputs": [{{ "type": "file", "id": "f", "path": "{mp2}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "dolby", "inputs": [{{ "type": "file", "id": "f", "path": "{hevc}" }}],
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "remap", "inputs": [{{ "type": "file", "id": "f", "path": "{h264}" }}],
       "processing": {{ "pid_map": [{{ "from": 257, "to": 600 }}] }},
       "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
    {{ "id": "off", "enabled": false,
       "inputs": [{{ "type": "file", "id": "f", "path": "{h264}" }}] }}
  ] }}"#,
        subs = fixture("subtitles_spts.ts"),
        mp2 = fixture("mpeg2_mp2_spts.ts"),
        hevc = fixture("hevc_ac3_spts.ts"),
        h264 = fixture("h264_aac_spts.ts"),
    )
}

/// Waits until the media of `stream` has a video size on the output (the sample is in), and
/// returns the `data` of the answer.
async fn media(s: &Server, stream: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let r = s.get(&format!("/api/v1/streams/{stream}/media")).await;
        if r.status == StatusCode::OK {
            let data = r.json()["data"].clone();
            let sized = data["output"]["tracks"].as_array().is_some_and(|t| {
                t.iter()
                    .any(|t| t["kind"] == "video" && t["width"].is_u64())
            });
            if sized {
                return data;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{stream}: {} {}",
            r.status,
            r.text
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn track<'a>(side: &'a Value, id: &str) -> &'a Value {
    side["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("no track {id} in {side}"))
}

fn ids(side: &Value) -> Vec<&str> {
    side["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_sides_list_the_tracks_with_their_selector_ids() {
    let s = Server::start("stream-media", &config()).await;
    let m = media(&s, "sub").await;
    assert_eq!(m["stream"], "sub");
    assert_eq!(m["running"], true);
    assert_eq!(m["input"]["input"], "f");
    assert_eq!(m["input"]["program"], 1);

    // The fixture: H.264 Main 320x180 at 25 Hz, mono AAC at 48 kHz, teletext and a DVB
    // subtitle stream (`nld`). Video, audio, subtitles, teletext, each kind in PMT order.
    for side in [&m["input"], &m["output"]] {
        assert_eq!(ids(side), ["v1", "a1", "l1", "t1"], "{side}");
        let v = track(side, "v1");
        assert_eq!(v["kind"], "video");
        assert_eq!(v["codec"], "h264");
        assert_eq!(v["pid"], 0x100);
        assert_eq!(
            (v["width"].as_u64(), v["height"].as_u64()),
            (Some(320), Some(180))
        );
        assert_eq!(v["fps"], 25.0);
        assert_eq!(v["progressive"], true);
        assert_eq!(v["profile"], "Main");
        assert!(v["bitrate_bps"].as_u64().unwrap() > 0);
        let a = track(side, "a1");
        assert_eq!(a["codec"], "aac");
        assert_eq!(a["channels"], 1);
        assert_eq!(a["sample_rate"], 48000);
        assert_eq!(track(side, "l1")["codec"], "subtitle");
        assert_eq!(track(side, "l1")["language"], "nld");
        assert_eq!(track(side, "t1")["codec"], "teletext");
        // Nothing moved: no source PID is named.
        assert!(
            side["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t.get("source_pid").is_none())
        );
    }
    // A stream that is not transcoded has no renditions.
    assert!(m["output"].get("renditions").is_none(), "{m}");

    // The ids are the `track_id`s of media_info.json and selectors of a play request.
    let info = s.get("/sub/media_info.json").await;
    assert_eq!(info.status, StatusCode::OK, "{}", info.text);
    let mut info_ids: Vec<String> = info.json()["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["track_id"].as_str().unwrap().to_owned())
        .collect();
    let mut ours: Vec<String> = ids(&m["output"]).iter().map(|s| (*s).to_owned()).collect();
    info_ids.sort();
    ours.sort();
    assert_eq!(ours, info_ids);
    for id in ours {
        let r = s
            .call(
                Method::HEAD,
                &format!("/play/sub?tracks={id}"),
                "127.0.0.1",
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{id}: {}", r.text);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codecs_and_scan_type_of_other_fixtures() {
    let s = Server::start("stream-media-codecs", &config()).await;
    let mp2 = media(&s, "mp2").await;
    let v = track(&mp2["input"], "v1");
    assert_eq!(v["codec"], "mpeg2video");
    assert!(v["width"].as_u64().unwrap() > 0 && v["height"].as_u64().unwrap() > 0);
    assert_eq!(v["progressive"], true);
    let a = track(&mp2["input"], "a1");
    assert_eq!(a["codec"], "mp2");
    assert_eq!(a["language"], "nld");

    let dolby = media(&s, "dolby").await;
    assert_eq!(ids(&dolby["output"]), ["v1", "a1", "a2"]);
    assert_eq!(track(&dolby["output"], "v1")["codec"], "hevc");
    assert_eq!(track(&dolby["output"], "a1")["codec"], "ac3");
    assert_eq!(track(&dolby["output"], "a1")["language"], "eng");
    assert_eq!(track(&dolby["output"], "a2")["codec"], "eac3");
    assert_eq!(track(&dolby["output"], "a2")["language"], "deu");
    assert!(track(&dolby["output"], "a1")["channels"].as_u64().unwrap() >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remapped_track_shows_both_pids() {
    let s = Server::start("stream-media-remap", &config()).await;
    let m = media(&s, "remap").await;
    let input = track(&m["input"], "a1");
    let output = track(&m["output"], "a1");
    assert_eq!(input["pid"], 257);
    assert_eq!(output["pid"], 600);
    assert_eq!(output["source_pid"], 257);
    // The input's audio format is the format of the track that arrives at 600.
    assert_eq!(input["codec"], "aac");
    assert_eq!(input["channels"], output["channels"]);
    // The video was not touched.
    assert!(track(&m["output"], "v1").get("source_pid").is_none());
    assert_eq!(
        track(&m["input"], "v1")["width"],
        track(&m["output"], "v1")["width"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_does_not_run_has_nothing_to_show_and_an_unknown_one_is_404() {
    let s = Server::start("stream-media-off", &config()).await;
    let r = s.get("/api/v1/streams/off/media").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let data = &r.json()["data"];
    assert_eq!(data["running"], false);
    assert_eq!(data["input"]["tracks"].as_array().unwrap().len(), 0);
    assert_eq!(data["output"]["tracks"].as_array().unwrap().len(), 0);

    let r = s.get("/api/v1/streams/nope/media").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "stream_not_found");
}
