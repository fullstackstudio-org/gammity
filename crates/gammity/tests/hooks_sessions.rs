//! `session.events` end to end (hooks plan round 2, task R2-7): real HTTP-TS and HLS viewers
//! against a running engine reach a `session_events` hook as `session.start` then
//! `session.end` through the notify class, also while the receiver is away and while the
//! statistics storage is off.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Receiver {
    events: Arc<Mutex<Vec<Value>>>,
}

impl Receiver {
    fn all(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    fn named(&self, name: &str) -> Vec<Value> {
        self.all()
            .into_iter()
            .filter(|e| e["event"] == name)
            .collect()
    }
}

async fn receive(State(r): State<Receiver>, body: String) -> StatusCode {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if let Some(events) = parsed["events"].as_array() {
        r.events.lock().unwrap().extend(events.iter().cloned());
    }
    StatusCode::OK
}

/// A receiver on `port` (bound now).
async fn serve_on(port: u16) -> Receiver {
    let receiver = Receiver::default();
    let app = axum::Router::new()
        .route("/sessions", axum::routing::post(receive))
        .with_state(receiver.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    receiver
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[allow(clippy::needless_pass_by_value)]
fn config(port: u16, hook: Value, settings: Value) -> String {
    let mut endpoint = json!({
        "type": "session_events", "id": "billing",
        "url": format!("http://127.0.0.1:{port}/sessions"),
        "batch_ms": 100, "timeout_ms": 2000
    });
    endpoint
        .as_object_mut()
        .unwrap()
        .extend(hook.as_object().unwrap().clone());
    json!({
        "version": 1,
        "settings": settings,
        "hooks": { "endpoints": [endpoint] },
        "streams": [{
            "id": "news", "name": "News", "tags": ["gold"],
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "outputs": [
                { "type": "http_ts", "id": "http" },
                { "type": "hls", "id": "hls", "segment_s": 1, "window": 4 }
            ]
        }]
    })
    .to_string()
}

/// Starts the server and the hooks (the harness does not call `start_background`); the
/// length of an `update_s` second is `unit`.
async fn start(tag: &str, text: &str, unit: Duration) -> Server {
    let s = Server::start(tag, text).await;
    s.api.hook_notify().start(&s.api, s.cancel.child_token());
    gammity_api::hooks::session::start_scaled(&s.api, s.cancel.child_token(), unit);
    tokio::time::sleep(Duration::from_millis(400)).await;
    s.wait_until("the stream is on air", async |s| {
        s.get("/api/v1/streams").await.json()["data"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["id"] == "news" && r["status"] == "onair")
            })
    })
    .await;
    s
}

async fn http_viewer(s: &Server) {
    let (_, conn) = s.open_stream("/play/news", 20_000).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    drop(conn);
}

async fn hls_viewer(s: &Server, peer: &str) {
    let playlist = s.call(Method::GET, "/hls/news/index.m3u8", peer, &[]).await;
    assert_eq!(playlist.status, StatusCode::OK, "{}", playlist.text);
    let segment = playlist
        .text
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .expect("a segment")
        .to_owned();
    let r = s
        .call(Method::GET, &format!("/hls/news/{segment}"), peer, &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

/// The events of session `id`, in delivery order.
fn of_session(r: &Receiver, id: &str) -> Vec<Value> {
    r.all()
        .into_iter()
        .filter(|e| e["session"]["id"] == id)
        .collect()
}

async fn wait_for_ends(s: &Server, r: &Receiver, n: usize) {
    s.wait_until("the session.end events", async |_| {
        r.named("session.end").len() >= n
    })
    .await;
}

fn assert_start_then_end(r: &Receiver, protocol: &str) {
    let ends: Vec<Value> = r
        .named("session.end")
        .into_iter()
        .filter(|e| e["session"]["protocol"] == protocol)
        .collect();
    assert_eq!(ends.len(), 1, "{protocol}: {:?}", r.all());
    let end = &ends[0];
    let id = end["session"]["id"].as_str().unwrap();
    let of = of_session(r, id);
    assert_eq!(of.len(), 2, "{of:?}");
    assert_eq!(of[0]["event"], "session.start");
    assert_eq!(of[1]["event"], "session.end");
    assert!(of[0]["seq"].as_u64().unwrap() < of[1]["seq"].as_u64().unwrap());
    assert_eq!(of[0]["session"]["stream"], "news");
    assert_eq!(of[0]["session"]["protocol"], protocol);
    assert!(of[0]["session"]["started_at"].is_string());
    assert!(of[1]["session"]["end_reason"].is_string());
    assert!(of[1]["session"]["bytes"].as_u64().unwrap() > 0, "{end}");
    assert!(of[1]["session"]["duration_s"].is_u64(), "{end}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_ts_and_hls_viewers_give_start_then_end() {
    let port = free_port();
    let receiver = serve_on(port).await;
    let s = start(
        "hooks-sessions",
        &config(port, json!({ "streams": ["tag:gold"] }), json!({})),
        Duration::from_secs(1),
    )
    .await;
    http_viewer(&s).await;
    hls_viewer(&s, "192.0.2.77").await;
    wait_for_ends(&s, &receiver, 2).await;
    assert_start_then_end(&receiver, "http_ts");
    assert_start_then_end(&receiver, "hls");
    assert_eq!(receiver.named("session.update").len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_filter_that_does_not_match_gets_nothing() {
    let port = free_port();
    let receiver = serve_on(port).await;
    let s = start(
        "hooks-sessions-filter",
        &config(
            port,
            json!({ "streams": ["tag:silver", "other"] }),
            json!({}),
        ),
        Duration::from_secs(1),
    )
    .await;
    http_viewer(&s).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(receiver.all().is_empty(), "{:?}", receiver.all());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receiver_that_was_away_for_the_whole_session_gets_both_afterwards() {
    let port = free_port();
    let s = start(
        "hooks-sessions-away",
        &config(port, json!({}), json!({})),
        Duration::from_secs(1),
    )
    .await;
    http_viewer(&s).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let receiver = serve_on(port).await;
    wait_for_ends(&s, &receiver, 1).await;
    let ends = receiver.named("session.end");
    let of = of_session(&receiver, ends[0]["session"]["id"].as_str().unwrap());
    assert_eq!(of[0]["event"], "session.start");
    assert_eq!(of[1]["event"], "session.end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn update_s_gives_progress_events_of_open_sessions() {
    let port = free_port();
    let receiver = serve_on(port).await;
    // `update_s` 60 is three seconds with a unit of 50 ms.
    let s = start(
        "hooks-sessions-update",
        &config(
            port,
            json!({ "events": ["start", "update", "end"], "update_s": 60 }),
            json!({}),
        ),
        Duration::from_millis(50),
    )
    .await;
    let (_, conn) = s.open_stream("/play/news", 5_000).await;
    s.wait_until("a progress event", async |_| {
        !receiver.named("session.update").is_empty()
    })
    .await;
    drop(conn);
    wait_for_ends(&s, &receiver, 1).await;
    let update = &receiver.named("session.update")[0];
    assert_eq!(update["session"]["stream"], "news");
    assert!(update["session"].get("end_reason").is_none(), "{update}");
    assert!(update["session"]["bytes"].as_u64().unwrap() > 0);
    let id = update["session"]["id"].as_str().unwrap();
    let names: Vec<String> = of_session(&receiver, id)
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names.first().unwrap(), "session.start");
    assert_eq!(names.last().unwrap(), "session.end");
    assert!(names.iter().any(|n| n == "session.update"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn record_ip_off_cuts_the_address_in_both_events() {
    let port = free_port();
    let receiver = serve_on(port).await;
    let s = start(
        "hooks-sessions-ip",
        &config(
            port,
            json!({}),
            json!({ "sessions": { "record_ip": false } }),
        ),
        Duration::from_secs(1),
    )
    .await;
    http_viewer(&s).await;
    wait_for_ends(&s, &receiver, 1).await;
    for e in receiver.all() {
        assert_eq!(e["session"]["ip"], "127.0.0.0", "{e}");
    }
    assert_eq!(receiver.all().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hook_delivers_when_statistics_storage_is_off() {
    let port = free_port();
    let receiver = serve_on(port).await;
    let s = start(
        "hooks-sessions-off",
        &config(port, json!({}), json!({ "sessions": { "enabled": false } })),
        Duration::from_secs(1),
    )
    .await;
    http_viewer(&s).await;
    wait_for_ends(&s, &receiver, 1).await;
    assert_eq!(receiver.named("session.start").len(), 1);
}
