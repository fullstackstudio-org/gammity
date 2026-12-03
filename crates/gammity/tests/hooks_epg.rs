//! `epg.fetch` end to end (hooks plan, task 8): a local hook serves an invented guide as
//! gammity EPG JSON for an EPG source of type `hook`. The stream that uses the source shows
//! it; the second refresh sends the `etag` and `{ "unchanged": true }` keeps the data; a
//! failing hook keeps the data and shows the error.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use serde_json::{Value, json};

#[derive(Clone)]
struct GuideHook {
    answer: Arc<Mutex<(u16, Value)>>,
    seen: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

impl GuideHook {
    fn answer(&self, status: u16, body: Value) {
        *self.answer.lock().unwrap() = (status, body);
    }

    fn seen(&self) -> Vec<(HeaderMap, Value)> {
        self.seen.lock().unwrap().clone()
    }
}

async fn guide(State(h): State<GuideHook>, headers: HeaderMap, body: String) -> Response {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    h.seen.lock().unwrap().push((headers, parsed));
    let (status, answer) = h.answer.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), Json(answer)).into_response()
}

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn rfc3339(unix: i64) -> String {
    gammity_epg::format_rfc3339(unix)
}

fn document() -> Value {
    let n = now();
    json!({
        "etag": "e1",
        "channels": [
            { "id": "101", "name": "Example News", "icon": "https://img.example.net/news.png" },
            { "id": "102", "name": [ { "lang": "en", "text": "Example Sport" } ] }
        ],
        "programmes": [
            { "channel": "101", "start": rfc3339(n - 1800), "stop": rfc3339(n + 1800),
              "title": "Evening News", "desc": "The news of the day.",
              "sub_title": [ { "lang": "en", "text": "Thursday" } ],
              "categories": ["News"], "rating": { "system": "NICAM", "value": "AL" } },
            { "channel": "101", "start": n + 1800, "stop": n + 3600, "title": "Weather" },
            { "channel": "101", "start": n + 3600, "stop": n + 3000, "title": "Backwards" },
            { "channel": "102", "start": n - 600, "stop": n + 600, "title": "Not used" }
        ]
    })
}

fn config(port: u16) -> String {
    json!({
        "version": 1,
        "hooks": { "endpoints": [{
            "type": "epg_fetch", "id": "guide-api",
            "url": format!("http://127.0.0.1:{port}/guide"),
            "timeout_ms": 5000
        }] },
        "epg": { "sources": [{
            "id": "guide", "type": "hook", "hook": "guide-api",
            "params": { "region": "nl" }, "id_map": { "101": "news" }
        }] },
        "streams": [{
            "id": "one",
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "epg": { "source": "guide", "channel": "news" }
        }]
    })
    .to_string()
}

async fn source(s: &Server) -> Value {
    s.get("/api/v1/epg/sources").await.json()["data"][0].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_source_fills_the_guide_and_keeps_it() {
    let hook = GuideHook {
        answer: Arc::new(Mutex::new((200, document()))),
        seen: Arc::default(),
    };
    let app = axum::Router::new()
        .route("/guide", axum::routing::post(guide))
        .with_state(hook.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let s = Server::start_with_guide("hooks-epg", &config(port)).await;
    s.wait_until("the source to load", async |s| {
        source(s).await["loads"] == 1
    })
    .await;

    let src = source(&s).await;
    assert_eq!(src["kind"], "hook", "{src}");
    assert_eq!(src["state"], "ok", "{src}");
    assert_eq!(src["channels"], 2, "{src}");
    // Only the channel the stream uses keeps programmes; the backwards one is skipped.
    assert_eq!(src["events"], 2, "{src}");
    assert!(src.to_string().contains("hook:guide-api"), "{src}");

    let (headers, request) = hook.seen()[0].clone();
    assert_eq!(headers["x-gammity-hook"], "epg.fetch");
    assert_eq!(request["hook"], "epg.fetch");
    assert_eq!(request["source"], "guide");
    assert_eq!(request["params"], json!({ "region": "nl" }));
    // The channel as the hook knows it: before the id map.
    assert_eq!(request["channels"], json!(["101"]));
    assert!(request["etag"].is_null());
    assert!(request["from"].as_str().unwrap().ends_with('Z'));
    assert!(request["to"].as_str().unwrap() > request["from"].as_str().unwrap());

    let now_next = s.get("/api/v1/epg/channels/news/now").await;
    assert_eq!(now_next.status, StatusCode::OK, "{}", now_next.text);
    let body = now_next.json();
    assert_eq!(body["data"]["now"]["titles"][0]["text"], "Evening News");
    assert_eq!(
        body["data"]["now"]["descs"][0]["text"],
        "The news of the day."
    );
    assert_eq!(body["data"]["next"]["titles"][0]["text"], "Weather");
    let channels = s.get("/api/v1/epg/channels?source=guide").await.json();
    let names = channels.to_string();
    assert!(
        names.contains("Example News") && names.contains("Example Sport"),
        "{names}"
    );

    // The second refresh sends the etag; "unchanged" keeps the data.
    hook.answer(200, json!({ "unchanged": true }));
    let r = s
        .call(
            Method::POST,
            "/api/v1/epg/sources/guide/refresh",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("the second ask", async |_| hook.seen().len() >= 2)
        .await;
    assert_eq!(hook.seen()[1].1["etag"], "e1");
    s.wait_until("the check after the second ask", async |s| {
        !source(s).await["refreshing"].as_bool().unwrap_or(true)
    })
    .await;
    let src = source(&s).await;
    assert_eq!(src["state"], "ok", "{src}");
    assert_eq!(src["events"], 2, "{src}");

    // A failing hook keeps the data and shows the error.
    hook.answer(503, json!({}));
    let r = s
        .call(
            Method::POST,
            "/api/v1/epg/sources/guide/refresh",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("the error", async |s| source(s).await["state"] == "error")
        .await;
    let src = source(&s).await;
    assert!(src["last_error"].as_str().unwrap().contains("503"), "{src}");
    assert_eq!(src["events"], 2, "{src}");
    let body = s.get("/api/v1/epg/channels/news/now").await.json();
    assert_eq!(body["data"]["now"]["titles"][0]["text"], "Evening News");
}
