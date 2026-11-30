//! Overlays through the API (task 13.7): a transcoder with a text burn-in and a clock runs on
//! the real ffmpeg of this machine, `PUT /transcoders/{id}/burn/{name}` changes the text while
//! it runs, and the logo files are managed through `/transcoding/overlays`. Skipped when there
//! is no ffmpeg with libx264.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::Server;
use serde_json::{Value, json};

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
            "burn": [
              {{ "type": "text", "name": "bug", "text": "LIVE", "position": "top_left" }},
              {{ "type": "time", "name": "clock", "format": "%H:%M:%S", "timezone": "utc",
                 "position": "top_right" }}
            ],
            "renditions": [{{ "id": "low",
              "video": {{ "codec": "h264", "width": 320, "height": 180, "bitrate_kbps": 300,
                          "preset": "ultrafast" }} }}]
          }}],
          "streams": [
            {{ "id": "src", "inputs": [{{ "type": "file", "id": "f", "path": "{fixture}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "out",
               "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "t", "rendition": "low", "timeout_s": 1 }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#
    )
}

async fn transcoder(server: &Server) -> Value {
    server.get("/api/v1/transcoders/t").await.json()["data"].clone()
}

async fn put_text(server: &Server, uri: &str, text: &Value) -> common::Reply {
    server.call_json(Method::PUT, uri, None, text).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn burned_in_text_changes_while_the_transcoder_runs() {
    if !has_ffmpeg() {
        eprintln!("skipped: no ffmpeg with libx264");
        return;
    }
    let server = Server::start("tc-overlay", &config()).await;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let t = transcoder(&server).await;
        if t["state"] == "running" {
            // The plane is a subtitle stream of the input and the overlay filter reads it.
            let command: Vec<String> = t["command"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_owned())
                .collect();
            let graph = command
                .iter()
                .skip_while(|a| *a != "-filter_complex")
                .nth(1)
                .unwrap();
            assert!(graph.contains("overlay=x=0:y=0:format=auto"), "{graph}");
            assert!(graph.contains("[0:#8000]"), "{graph}");
            // Neither text nor time format reached ffmpeg.
            assert!(
                !command
                    .iter()
                    .any(|a| a.contains("LIVE") || a.contains("%H"))
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the transcoder does not run: {t}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // The list shows the configured text, not the clock (only texts are settable).
    let list = server.get("/api/v1/transcoders/t/burn").await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert_eq!(
        list.json()["data"],
        json!([{ "name": "bug", "text": "LIVE", "changed": false }])
    );

    let pid = transcoder(&server).await["pid"].as_u64();
    let r = put_text(
        &server,
        "/api/v1/transcoders/t/burn/bug",
        &json!({ "text": "Evening news é" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["data"]["text"], "Evening news é");
    let list = server.get("/api/v1/transcoders/t/burn").await;
    assert_eq!(
        list.json()["data"],
        json!([{ "name": "bug", "text": "Evening news é", "changed": true }])
    );

    // The worker was not restarted and keeps delivering a clean stream.
    let before = server.row("out").await["cc_errors"].as_u64().unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let t = transcoder(&server).await;
    assert_eq!(t["state"], "running", "{t}");
    assert_eq!(t["pid"].as_u64(), pid, "the change must not restart ffmpeg");
    let row = server.row("out").await;
    assert!(row["bitrate_bps"].as_u64().unwrap_or(0) > 0, "{row}");
    assert_eq!(row["cc_errors"].as_u64().unwrap(), before, "{row}");

    // Refusals.
    for (uri, body, status, code) in [
        (
            "/api/v1/transcoders/t/burn/nope",
            json!({ "text": "x" }),
            404,
            "burn_not_found",
        ),
        (
            "/api/v1/transcoders/zz/burn/bug",
            json!({ "text": "x" }),
            404,
            "transcoder_not_found",
        ),
        (
            "/api/v1/transcoders/t/burn/bug",
            json!({ "text": "a\nb" }),
            422,
            "burn_text_invalid",
        ),
        (
            "/api/v1/transcoders/t/burn/bug",
            json!({ "text": "x".repeat(201) }),
            422,
            "burn_text_invalid",
        ),
        (
            "/api/v1/transcoders/t/burn/bug",
            json!({ "wrong": "x" }),
            400,
            "bad_request",
        ),
    ] {
        let r = put_text(&server, uri, &body).await;
        assert_eq!(r.status.as_u16(), status, "{uri} {body}: {}", r.text);
        assert_eq!(r.json()["error"]["code"], code, "{}", r.text);
    }
    // Nothing of this touched the config file.
    let text = std::fs::read_to_string(&server.path).unwrap();
    assert!(!text.contains("Evening news"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logo_files_are_managed_through_the_api() {
    let server = Server::start("tc-logos", r#"{ "version": 1, "streams": [] }"#).await;
    let list = server.get("/api/v1/transcoding/overlays").await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert_eq!(list.json()["data"], json!([]));

    // A PNG (only its signature matters here) is stored below data/overlays/.
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[0; 40]);
    let r = server
        .call_bytes(
            Method::PUT,
            "/api/v1/transcoding/overlays/station.png",
            png.clone(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let stored = server.dir.join("data/overlays/station.png");
    assert_eq!(std::fs::read(&stored).unwrap(), png);
    let list = server.get("/api/v1/transcoding/overlays").await;
    assert_eq!(
        list.json()["data"],
        json!([{ "file": "station.png", "bytes": png.len() }])
    );
    // Replacing a logo is one step.
    let mut other = png.clone();
    other.extend_from_slice(&[1; 10]);
    let r = server
        .call_bytes(
            Method::PUT,
            "/api/v1/transcoding/overlays/station.png",
            other.clone(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(std::fs::read(&stored).unwrap(), other);

    // Refusals: not a PNG, a name with a path, a name without .png, too large.
    let bad = server
        .call_bytes(
            Method::PUT,
            "/api/v1/transcoding/overlays/a.png",
            b"GIF89a".to_vec(),
        )
        .await;
    assert_eq!(
        bad.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "{}",
        bad.text
    );
    for name in [
        "..%2Fx.png",
        "sub%2Fx.png",
        "x.jpg",
        ".hidden.png",
        "a%20b.png",
    ] {
        let r = server
            .call_bytes(
                Method::PUT,
                &format!("/api/v1/transcoding/overlays/{name}"),
                png.clone(),
            )
            .await;
        assert!(
            r.status == StatusCode::BAD_REQUEST || r.status == StatusCode::NOT_FOUND,
            "{name}: {} {}",
            r.status,
            r.text
        );
    }
    let mut huge = b"\x89PNG\r\n\x1a\n".to_vec();
    huge.resize(1024 * 1024 + 1, 0);
    let r = server
        .call_bytes(Method::PUT, "/api/v1/transcoding/overlays/big.png", huge)
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text);
    assert!(!server.dir.join("data/overlays/big.png").exists());
    assert!(!server.dir.join("data/x.png").exists());

    // Delete.
    let r = server
        .call(
            Method::DELETE,
            "/api/v1/transcoding/overlays/station.png",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(!stored.exists());
    let r = server
        .call(
            Method::DELETE,
            "/api/v1/transcoding/overlays/station.png",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
