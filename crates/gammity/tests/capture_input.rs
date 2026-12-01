//! Capture inputs (AD-74) through the real engine, config store and API: a missing device is
//! `waiting_for_device` in the stream detail (REST and WebSocket), the input is managed through
//! the config API, other streams are not touched by its changes, and the device listing works.
//!
//! No capture device is needed: the device of the input does not exist, which is the state
//! under test. Capture inputs are Linux only (the config validation refuses them elsewhere),
//! and the worker needs ffmpeg to get as far as looking for the device.
//!
//! Real hardware (or `v4l2loopback`, see docs/capture.md) is what shows frames: not covered
//! here.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Command;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{Server, fixture, test_auth};
use futures_util::{SinkExt, StreamExt};
use gammity_api::dto::ServerMessage;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn ffmpeg_present() -> bool {
    let found = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        eprintln!("SKIPPED: ffmpeg is not available on this machine");
    }
    found
}

fn config(device: &str) -> String {
    format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "tv", "inputs": [{{ "type": "file", "id": "f", "path": "{}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "cam",
               "inputs": [{{ "type": "capture", "id": "usb", "video_device": "{device}",
                            "audio_device": "hw:CARD=Nope,DEV=0", "format": "mjpeg",
                            "width": 1280, "height": 720, "fps": 30 }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        fixture("h264_aac_spts.ts")
    )
}

async fn capture_of(s: &Server, stream: &str) -> Value {
    let r = s.get(&format!("/api/v1/streams/{stream}/status")).await;
    r.json()["data"]["inputs"][0]["capture"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_device_waits_and_is_managed_through_the_config_api() {
    if !ffmpeg_present() {
        return;
    }
    let s = Server::start("capture-input", &config("/dev/video97")).await;

    // The state, the device and the reason are in the stream detail.
    s.wait_until("waiting_for_device", async |s| {
        capture_of(s, "cam").await["state"] == "waiting_for_device"
    })
    .await;
    let capture = capture_of(&s, "cam").await;
    assert_eq!(capture["video_device"], "/dev/video97");
    assert_eq!(capture["audio_device"], "hw:CARD=Nope,DEV=0");
    assert!(
        capture["reason"]
            .as_str()
            .unwrap()
            .contains("does not exist"),
        "{capture}"
    );
    assert!(capture["retry_at_ms"].is_u64(), "{capture}");
    let detail = s.get("/api/v1/streams/cam/status").await.json();
    assert_eq!(detail["data"]["inputs"][0]["kind"], "capture");
    assert_eq!(detail["data"]["inputs"][0]["running"], true);
    assert_eq!(detail["data"]["inputs"][0]["signal"], false);
    // The worker is a transcoder of its own for debugging, but not one of the config.
    let list = s.get("/api/v1/transcoders").await.json();
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| !t["id"].as_str().unwrap().starts_with("capture:")),
        "{list}"
    );
    let worker = s.get("/api/v1/transcoders/capture:cam:usb").await.json();
    assert_eq!(worker["data"]["state"], "waiting_for_device", "{worker}");
    // Other kinds of input have no capture block.
    assert!(
        s.get("/api/v1/streams/tv/status").await.json()["data"]["inputs"][0]
            .get("capture")
            .is_none()
    );

    // The WebSocket detail carries it too.
    let mut request = format!("ws://{}/api/v1/ws", s.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", test_auth::BEARER.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    ws.send(WsMessage::text(
        json!({ "type": "subscribe", "topics": ["stream:cam"] }).to_string(),
    ))
    .await
    .unwrap();
    let state = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let WsMessage::Text(text) = ws.next().await.unwrap().unwrap() else {
                continue;
            };
            if let Ok(ServerMessage::StreamDetail(detail)) = serde_json::from_str(text.as_str())
                && let Some(c) = detail.status.inputs.first().and_then(|i| i.capture.clone())
            {
                break c.state;
            }
        }
    })
    .await
    .expect("a stream.detail with the capture state");
    assert_eq!(state, "waiting_for_device");

    // The device listing (the host has no such device; the call itself must work).
    let r = s.get("/api/v1/capture/devices").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let data = &r.json()["data"];
    assert_eq!(data["supported"], true);
    assert!(data["video"].is_array() && data["audio"].is_array());

    // Changing the input through the config API applies live: the stream restarts, the other
    // stream does not.
    let tv_restarts = s.row("tv").await["restarts"].clone();
    let cam = json!({
        "id": "cam",
        "inputs": [{ "type": "capture", "id": "usb", "video_device": "/dev/video96",
                     "format": "yuyv", "width": 640, "height": 480, "fps": 15 }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    });
    let r = s
        .call_json(
            Method::PUT,
            "/api/v1/streams/cam",
            Some(&s.revision()),
            &cam,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("the new device", async |s| {
        let c = capture_of(s, "cam").await;
        c["video_device"] == "/dev/video96" && c["state"] == "waiting_for_device"
    })
    .await;
    assert_eq!(capture_of(&s, "cam").await["audio_device"], Value::Null);
    assert_eq!(
        s.row("tv").await["restarts"],
        tv_restarts,
        "tv was restarted"
    );

    // A bad capture input is refused with the path of the problem.
    let bad = json!({
        "id": "cam",
        "inputs": [{ "type": "capture", "id": "usb", "video_device": "/dev/sda" }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    });
    let r = s
        .call_json(
            Method::PUT,
            "/api/v1/streams/cam",
            Some(&s.revision()),
            &bad,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert!(r.text.contains("video_device"), "{}", r.text);

    // Removing the input (the stream gets a file instead) frees the capture worker.
    let file = json!({
        "id": "cam",
        "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    });
    let r = s
        .call_json(
            Method::PUT,
            "/api/v1/streams/cam",
            Some(&s.revision()),
            &file,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("no capture block", async |s| {
        capture_of(s, "cam").await.is_null()
    })
    .await;
}
