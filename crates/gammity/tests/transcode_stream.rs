//! A rendition as a stream (task 13.4) with the real ffmpeg of this machine: stream `src`
//! (looping fixture) -> transcoder `t` -> stream `out` with a `transcode` input and the
//! untranscoded fixture as backup. The rendition must reach the analyzer as a clean TS, the
//! API must show the worker, and killing ffmpeg must fail `out` over to the backup while the
//! manager starts a new worker. Skipped when there is no ffmpeg with libx264.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::Server;
use serde_json::Value;

fn has_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("libx264"))
}

fn config() -> String {
    let fixture = common::fixture("h264_aac_spts.ts");
    format!(
        r#"{{ "version": 1,
          "transcoders": [{{
            "id": "t", "source": "src",
            "renditions": [{{ "id": "low",
              "video": {{ "codec": "h264", "height": 180, "bitrate_kbps": 300, "preset": "ultrafast" }} }}]
          }}],
          "streams": [
            {{ "id": "src", "inputs": [{{ "type": "file", "id": "f", "path": "{fixture}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "out", "backup": {{ "return_after_s": 1, "down_after_s": 1, "warm_standby": true }},
               "inputs": [
                 {{ "type": "transcode", "id": "tc", "transcoder": "t", "rendition": "low", "timeout_s": 1 }},
                 {{ "type": "file", "id": "backup", "path": "{fixture}", "loop": true }}
               ],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#
    )
}

async fn transcoder(server: &Server) -> Value {
    server.get("/api/v1/transcoders/t").await.json()["data"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rendition_is_a_clean_stream_and_a_dead_worker_fails_over() {
    if !has_ffmpeg() {
        eprintln!("skipped: no ffmpeg with libx264");
        return;
    }
    let server = Server::start("tc-stream", &config()).await;

    let list = server.get("/api/v1/transcoders").await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert_eq!(list.json()["data"][0]["id"], "t");

    // The first start runs the capability probe (a test encode per encoder), which takes a
    // while on a busy machine.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let t = transcoder(&server).await;
        if t["state"] == "running" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the transcoder does not run: {t}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // `out` may have started on the backup while the probe ran; it returns after 1 s.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let row = server.row("out").await;
        if row["active_input"]["id"] == "tc" && row["bitrate_bps"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "out is not on air from the rendition: {row}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // A few seconds of the rendition: no new continuity errors (a switch from the backup may
    // have counted some before).
    let before = server.row("out").await["cc_errors"].as_u64().unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let row = server.row("out").await;
    assert_eq!(row["active_input"]["id"], "tc");
    assert_eq!(row["cc_errors"].as_u64().unwrap(), before, "{row}");
    let status = transcoder(&server).await;
    assert_eq!(status["renditions"][0]["subscribers"], 1);
    assert!(status["renditions"][0]["bytes"].as_u64().unwrap() > 0);
    assert!(
        status["command"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "libx264")
    );
    let metrics = server.get("/api/v1/metrics").await;
    if metrics.status == StatusCode::OK {
        assert!(
            metrics
                .text
                .contains("gammity_transcoder_state{transcoder=\"t\",state=\"running\"} 1"),
            "{}",
            metrics.text
        );
    }

    // kill -9 of ffmpeg. The new worker delivers about 3 s later (1 s backoff, then ffmpeg
    // probes its input), so `out` fails over after 1 s without data plus `down_after_s: 1` to
    // the warm backup; the default `down_after_s` (5 s) would outlast the outage.
    let pid = status["pid"].as_u64().unwrap();
    let killed = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut saw_backup = false;
    loop {
        if server.row("out").await["active_input"]["id"] == "backup" {
            saw_backup = true;
        }
        let t = transcoder(&server).await;
        if saw_backup && t["state"] == "running" && t["pid"].as_u64() != Some(pid) {
            assert!(t["stats"]["failures"].as_u64().unwrap() >= 1, "{t}");
            break;
        }
        assert!(Instant::now() < deadline, "no failover and recovery: {t}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // A restart through the API starts a new worker.
    let before = transcoder(&server).await["pid"].as_u64();
    let r = server
        .call(
            Method::POST,
            "/api/v1/transcoders/t/restart",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    server
        .wait_until("a new worker after the restart", async |s| {
            let t = transcoder(s).await;
            t["state"] == "running" && t["pid"].as_u64() != before
        })
        .await;
    let missing = server.get("/api/v1/transcoders/nope").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}
