//! `stream.metadata` end to end (task R3-6 of the hooks plan, rounds 2 and 3): a local hook
//! answers the descriptive fields of the streams a `metadata` provisioning source covers.
//!
//! - Auto mode (the default): the owned fields that the answer carries are applied as
//!   `hook:<source>` with origin `provision`; fields the answer leaves out and streams the
//!   source does not cover stay as they are; stream ids that are not covered are ignored and
//!   counted. The change is `update_meta`: the running stream does not restart, and the new
//!   `service_name` and `provider` reach the SDT of its output.
//! - Review mode changes nothing until the proposal is applied; its items name streams.
//!
//! Loopback only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use gammity_config::StreamChange;
use serde_json::{Value, json};
use tokio::net::TcpListener;

// ------------------------------------------------------------------ the hook

/// What the hook answers next, and what it was asked.
#[derive(Clone, Default)]
struct Hook {
    answer: Arc<Mutex<Value>>,
    seen: Arc<Mutex<Vec<Value>>>,
    calls: Arc<AtomicUsize>,
}

impl Hook {
    fn answer(&self, body: Value) {
        *self.answer.lock().unwrap() = body;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last(&self) -> Value {
        self.seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or(Value::Null)
    }
}

async fn metadata(State(h): State<Hook>, body: String) -> Response {
    h.calls.fetch_add(1, Ordering::SeqCst);
    h.seen
        .lock()
        .unwrap()
        .push(serde_json::from_str(&body).unwrap_or(Value::Null));
    let answer = h.answer.lock().unwrap().clone();
    Json(answer).into_response()
}

async fn start_hook(answer: Value) -> (Hook, u16) {
    let hook = Hook::default();
    hook.answer(answer);
    let app = axum::Router::new()
        .route("/metadata", axum::routing::post(metadata))
        .with_state(hook.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (hook, port)
}

// ------------------------------------------------------------------ helpers

/// Two streams playing the fixture: `news` (tagged `fta`, covered by the source) and `sport`
/// (not covered).
fn config(hook_port: u16, apply: Option<&str>) -> String {
    let mut source = json!({ "type": "metadata", "id": "cms", "hook": "cms",
        "streams": ["tag:fta"], "params": { "site": "main" } });
    if let Some(apply) = apply {
        source["apply"] = json!(apply);
    }
    let file = fixture("h264_aac_spts.ts");
    json!({
        "version": 1,
        "hooks": { "endpoints": [{
            "type": "stream_metadata", "id": "cms",
            "url": format!("http://127.0.0.1:{hook_port}/metadata"), "timeout_ms": 5000
        }] },
        "provisioning": { "sources": [source] },
        "streams": [
            { "id": "news", "name": "News", "category": "General", "tags": ["fta"],
              "inputs": [{ "type": "file", "id": "f", "path": file }],
              "processing": { "service": { "name": "News SD", "provider": "Old" } },
              "outputs": [{ "type": "http_ts", "id": "http" }] },
            { "id": "sport", "name": "Sport",
              "inputs": [{ "type": "file", "id": "f", "path": file }],
              "outputs": [{ "type": "http_ts", "id": "http" }] }
        ]
    })
    .to_string()
}

fn answer() -> Value {
    json!({ "etag": "e1", "streams": {
        "news": { "name": "Example News", "description": "Daily news",
                  "service_name": "Example News HD", "provider": "Example" },
        "sport": { "name": "Changed Sport" },
        "ghost": { "name": "Nobody" }
    } })
}

/// Starts the runner the way `gammity run` does.
fn start(s: &Server) {
    gammity_api::hooks::start_background(&s.api, s.cancel.child_token());
}

async fn overview(s: &Server) -> Value {
    s.get("/api/v1/provisioning").await.json()["data"]["sources"][0].clone()
}

async fn starts(s: &Server, stream: &str) -> Value {
    s.get(&format!("/api/v1/streams/{stream}/status"))
        .await
        .json()["data"]["counters"]["starts"]
        .clone()
}

/// The first service of the SDT of the outgoing stream of `stream`: (name, provider).
async fn sdt_service(s: &Server, stream: &str) -> (Option<String>, Option<String>) {
    let tree =
        s.get(&format!("/api/v1/streams/{stream}/psi")).await.json()["data"]["tree"]["sdt_actual"]
            ["services"][0]
            .clone();
    let text = |v: &Value| v.as_str().map(str::to_owned);
    (text(&tree["name"]), text(&tree["provider"]))
}

async fn latest_version(s: &Server) -> Value {
    s.get("/api/v1/config/history").await.json()["data"]["versions"][0].clone()
}

// ------------------------------------------------------------------ the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metadata_is_applied_live_without_a_restart() {
    let (hook, port) = start_hook(answer()).await;
    let s = Server::start("prov-metadata-auto", &config(port, None)).await;

    // The stream runs with its configured service before the source is asked.
    s.wait_until("the configured service in the SDT", async |s| {
        sdt_service(s, "news").await == (Some("News SD".into()), Some("Old".into()))
    })
    .await;
    assert_eq!(starts(&s, "news").await, 1);
    let before = s.store.config();
    start(&s);

    // The schedule asks at once and applies by itself.
    s.wait_until("the automatic apply", async |s| {
        s.store
            .config()
            .stream("news")
            .is_some_and(|n| n.name.as_deref() == Some("Example News"))
    })
    .await;
    let asked = hook.last();
    assert_eq!(asked["hook"], "stream.metadata", "{asked}");
    assert_eq!(asked["source"], "cms");
    assert_eq!(asked["params"]["site"], "main");
    assert_eq!(asked["etag"], Value::Null);
    assert_eq!(
        asked["streams"],
        json!([{ "id": "news", "name": "News", "tags": ["fta"], "tvg_id": null }]),
        "only the covered streams are listed"
    );

    // The owned fields the answer carries changed; the rest stayed.
    let after = s.store.config();
    let news = after.stream("news").unwrap();
    assert_eq!(news.description.as_deref(), Some("Daily news"));
    assert_eq!(news.category.as_deref(), Some("General"));
    assert_eq!(news.tags, ["fta"]);
    assert_eq!(
        news.processing.service.name.as_deref(),
        Some("Example News HD")
    );
    assert_eq!(news.processing.service.provider.as_deref(), Some("Example"));
    assert_eq!(news.inputs, before.stream("news").unwrap().inputs);
    assert_eq!(news.outputs, before.stream("news").unwrap().outputs);
    assert_eq!(news.provisioned, None, "metadata never marks a stream");
    // `sport` is not covered: its entry is ignored, like the unknown `ghost`.
    assert_eq!(
        after.stream("sport").unwrap().name.as_deref(),
        Some("Sport")
    );
    assert_eq!(after.streams.len(), 2);

    // Counted, and nothing is left pending.
    let status = overview(&s).await;
    assert_eq!(status["type"], "metadata", "{status}");
    assert_eq!(status["apply"], "auto", "{status}");
    assert_eq!(status["state"], "ok", "{status}");
    assert_eq!(status["channels"], 3, "{status}");
    assert_eq!(status["skipped"], 2, "{status}");
    assert!(
        status["skipped_reason"]
            .as_str()
            .unwrap_or("")
            .contains("sport"),
        "{status}"
    );
    assert_eq!(status["managed"], 1, "{status}");
    assert_eq!(status["pending"]["update"], 0, "{status}");
    let p = s.get("/api/v1/provisioning/cms").await.json();
    assert_eq!(p["data"]["items"], json!([]), "{p}");

    // One config change by the source, classified as metadata only.
    let version = latest_version(&s).await;
    assert_eq!(version["source"], "provision", "{version}");
    assert_eq!(version["actor"], "hook:cms", "{version}");
    let diff = gammity_config::diff(&before, &after);
    assert_eq!(diff.stream("news"), Some(StreamChange::UpdateMeta));
    assert_eq!(diff.stream("sport"), Some(StreamChange::Unchanged));

    // The new service reaches the SDT of the running stream, which did not restart.
    s.wait_until("the new service in the SDT", async |s| {
        sdt_service(s, "news").await == (Some("Example News HD".into()), Some("Example".into()))
    })
    .await;
    assert_eq!(starts(&s, "news").await, 1, "news never restarted");
    assert_eq!(starts(&s, "sport").await, 1, "sport never restarted");

    // The same answer again (with its etag) changes nothing.
    let revision = s.revision();
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/provisioning/cms/run",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(hook.calls(), 2);
    assert_eq!(hook.last()["etag"], "e1");
    assert_eq!(s.revision(), revision);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_mode_waits_for_apply() {
    let (hook, port) = start_hook(answer()).await;
    let s = Server::start("prov-metadata-review", &config(port, Some("review"))).await;
    start(&s);

    s.wait_until("the proposal", async |s| {
        overview(s).await["pending"]["update"] == 1
    })
    .await;
    assert_eq!(hook.calls(), 1);
    assert_eq!(
        s.store.config().stream("news").unwrap().name.as_deref(),
        Some("News")
    );
    let p = s.get("/api/v1/provisioning/cms").await.json()["data"].clone();
    let items = p["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{p}");
    assert_eq!(items[0]["action"], "update");
    assert_eq!(items[0]["key"], "news");
    assert_eq!(items[0]["stream"], "news");
    assert_eq!(
        items[0]["changes"],
        json!([
            "name",
            "description",
            "processing.service.name",
            "processing.service.provider"
        ])
    );
    assert_eq!(p["plan"]["validation"]["valid"], true, "{p}");

    let r = s
        .call_json(
            Method::POST,
            "/api/v1/provisioning/cms/apply",
            None,
            &json!({ "keys": ["news"] }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["data"]["applied"]["update"], 1, "{}", r.text);
    let config = s.store.config();
    assert_eq!(
        config.stream("news").unwrap().name.as_deref(),
        Some("Example News")
    );
    assert_eq!(
        config.stream("sport").unwrap().name.as_deref(),
        Some("Sport")
    );
    let version = latest_version(&s).await;
    assert_eq!(version["source"], "provision", "{version}");
    assert_ne!(version["actor"], "hook:cms", "{version}");
}
