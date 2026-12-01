//! `GET /api/v1/transcoding/capabilities` (task 13.1): the cached capability probe, shown with a
//! fake ffmpeg (no GPU needed) and with the ffmpeg of this machine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;

use axum::http::{Method, StatusCode};
use common::Server;
use serde_json::{Value, json};

fn config(ffmpeg: Option<&str>) -> String {
    let mut settings = json!({});
    if let Some(path) = ffmpeg {
        settings["ffmpeg_path"] = json!(path);
    }
    format!(
        r#"{{ "version": 1, "settings": {settings},
          "streams": [
            {{ "id": "a", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        common::fixture("h264_aac_spts.ts")
    )
}

fn fake_ffmpeg(tag: &str) -> String {
    let dir = std::env::temp_dir().join(format!("gammity-tc-api-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ffmpeg");
    std::fs::write(
        &path,
        r#"#!/bin/sh
case "$*" in
  *-version*) echo "ffmpeg version 7.7.7 test"; echo x >> "$(dirname "$0")/runs";;
  *-encoders*) printf ' V..... = Video\n ------\n V....D libx264 libx264 H.264\n A....D aac AAC\n';;
  *-decoders*) printf ' ------\n V....D h264 H.264\n';;
  *-filters*) printf ' ------\n ... scale V->V Scale\n';;
  *-hwaccels*) printf 'Hardware acceleration methods:\nvaapi\n';;
esac
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn runs(ffmpeg: &str) -> usize {
    let runs = std::path::Path::new(ffmpeg).with_file_name("runs");
    std::fs::read_to_string(runs)
        .unwrap_or_default()
        .lines()
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_come_from_the_probe_and_are_cached() {
    let ffmpeg = fake_ffmpeg("cache");
    let server = Server::start("tc-cache", &config(Some(&ffmpeg))).await;

    let first = server.get("/api/v1/transcoding/capabilities").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text);
    let data = first.json()["data"].clone();
    assert_eq!(data["ffmpeg"]["version"], "7.7.7");
    assert_eq!(data["ffmpeg"]["path"], ffmpeg.as_str());
    let encoders: Vec<&str> = data["encoders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(encoders, ["libx264", "aac"]);
    assert_eq!(data["encoders"][0]["kind"], "video");
    assert_eq!(data["hwaccels"], json!(["vaapi"]));
    assert_eq!(data["filters"], json!(["scale"]));
    // The software encoder was tried on the CPU.
    assert_eq!(data["tests"][0]["device"], "cpu");
    assert_eq!(data["tests"][0]["encoder"], "libx264");
    assert_eq!(data["tests"][0]["ok"], true);
    assert_eq!(data["av1_ts"]["status"], "untested");

    // A second GET is served from the cache; the refresh probes again.
    let second = server.get("/api/v1/transcoding/capabilities").await;
    assert_eq!(second.json()["data"]["probed_at_ms"], data["probed_at_ms"]);
    assert_eq!(runs(&ffmpeg), 1);
    let refreshed = server
        .call(
            Method::POST,
            "/api/v1/transcoding/capabilities/refresh",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.text);
    assert_eq!(runs(&ffmpeg), 2);
    server.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_ffmpeg_is_reported_not_an_error() {
    let server = Server::start("tc-missing", &config(Some("/nonexistent/ffmpeg"))).await;
    let reply = server.get("/api/v1/transcoding/capabilities").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let data = &reply.json()["data"];
    assert!(
        data["ffmpeg"]["error"]
            .as_str()
            .unwrap()
            .contains("not found")
    );
    assert_eq!(data["encoders"], json!([]));
    assert_eq!(data["tests"], json!([]));
    server.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffmpeg_installed_after_start_is_found_by_the_refresh() {
    let installed = fake_ffmpeg("late");
    let late = std::path::Path::new(&installed).with_file_name("late-ffmpeg");
    let late = late.display().to_string();
    let server = Server::start("tc-late", &config(Some(&late))).await;
    let first = server.get("/api/v1/transcoding/capabilities").await;
    assert!(
        first.json()["data"]["ffmpeg"]["error"]
            .as_str()
            .unwrap()
            .contains("not found")
    );

    // ffmpeg appears at the configured path; the refresh looks for it again.
    std::fs::rename(&installed, &late).unwrap();
    let refreshed = server
        .call(
            Method::POST,
            "/api/v1/transcoding/capabilities/refresh",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.text);
    let ffmpeg = &refreshed.json()["data"]["ffmpeg"];
    assert_eq!(ffmpeg["path"], json!(late));
    assert_eq!(ffmpeg["version"], "7.7.7");
    assert!(ffmpeg["error"].is_null(), "{ffmpeg}");
    server.cancel.cancel();
}

/// With the ffmpeg of this machine the encoder list equals `ffmpeg -encoders` (skipped without
/// ffmpeg). On a machine without a GPU the device list is empty and the probe still succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_ffmpeg_matches_its_own_encoder_listing() {
    let Ok(out) = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        eprintln!("skipped: no ffmpeg in PATH");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let by_hand: Vec<String> = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("------"))
        .skip(1)
        .filter_map(|l| l.split_whitespace().nth(1).map(str::to_owned))
        .collect();
    let server = Server::start("tc-real", &config(None)).await;
    let reply = server.get("/api/v1/transcoding/capabilities").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let data: Value = reply.json()["data"].clone();
    let listed: Vec<String> = data["encoders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, by_hand);
    assert!(data["ffmpeg"]["version"].is_string());
    server.cancel.cancel();
}
