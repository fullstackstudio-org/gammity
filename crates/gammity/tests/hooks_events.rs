//! The alert event `config_changed` end to end (hooks plan, task 9): a change through the
//! API reaches a webhook exporter that lists the event, with the new short revision and who
//! made it, and no config content. An edit of the file itself is not announced.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use common::{Server, fixture};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Receiver {
    seen: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

async fn receive(State(r): State<Receiver>, headers: HeaderMap, body: String) -> StatusCode {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    r.seen.lock().unwrap().push((headers, parsed));
    StatusCode::OK
}

fn config(port: u16, name: &str) -> String {
    json!({
        "version": 1,
        "monitoring": { "exporters": [{
            "type": "webhook", "id": "audit-hook",
            "url": format!("http://127.0.0.1:{port}/events"),
            "events": ["config_changed"]
        }] },
        "streams": [{
            "id": "a", "name": name,
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }]
        }]
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_api_change_is_announced_with_its_revision() {
    let receiver = Receiver::default();
    let app = axum::Router::new()
        .route("/events", axum::routing::post(receive))
        .with_state(receiver.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let s = Server::start("hooks-events", &config(port, "First")).await;
    // Let the event producer subscribe.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let rev = s.revision();
    let r = s
        .call_json(
            Method::PATCH,
            "/api/v1/streams/a",
            Some(&rev),
            &json!({ "name": "Second" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let new_rev = r.json()["revision"].as_str().unwrap().to_owned();
    s.wait_until("the event", async |_| {
        !receiver.seen.lock().unwrap().is_empty()
    })
    .await;
    let (headers, body) = receiver.seen.lock().unwrap()[0].clone();
    assert_eq!(headers["x-gammity-hook"], "event.notify");
    assert_eq!(body["event"], "config_changed");
    assert_eq!(body["stream"], "");
    assert_eq!(body["input"], new_rev.as_str());
    let reason = body["reason"].as_str().unwrap();
    assert!(reason.starts_with("api by "), "{reason}");
    assert!(
        !body.to_string().contains("Second"),
        "no config content: {body}"
    );

    // An edit of the file is not announced.
    s.write_config(&config(port, "Third"));
    let store = s.store.clone();
    let _ = tokio::task::spawn_blocking(move || store.reload())
        .await
        .unwrap();
    assert_eq!(s.store.config().streams[0].name.as_deref(), Some("Third"));
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(receiver.seen.lock().unwrap().len(), 1);
}
