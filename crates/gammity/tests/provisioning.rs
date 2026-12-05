//! Provisioning end to end (task R2-9 of the hooks plan, rounds 2 and 3): a local
//! `source.discover` hook lists channels whose inputs are HTTP-TS streams of a local origin.
//!
//! - Review mode changes nothing until `apply`; then the selected streams exist and run, the
//!   history shows origin `provision` and the operator, the audit log the counts; a restart
//!   keeps the pending proposal without asking the hook (and an applied stream read back
//!   from the file proposes nothing); removing the source keeps its streams and drops its
//!   answer file.
//! - A `config.validate` hook can refuse an apply.
//! - Auto mode applies adds and updates as `hook:<source>`, and is held by the missing-share
//!   guard and by an item that does not validate (alert raised once, nothing applied).
//!
//! Loopback only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::Server;
use gammity_api::monitoring::{AlertBus, AlertEvent};
use gammity_config::model::WebhookEvent;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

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

async fn discover(State(h): State<Hook>, body: String) -> Response {
    h.calls.fetch_add(1, Ordering::SeqCst);
    h.seen
        .lock()
        .unwrap()
        .push(serde_json::from_str(&body).unwrap_or(Value::Null));
    let answer = h.answer.lock().unwrap().clone();
    Json(answer).into_response()
}

/// A validator that refuses every change and records the origin it was told.
async fn validate(State(origins): State<Arc<Mutex<Vec<String>>>>, body: String) -> Response {
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    origins
        .lock()
        .unwrap()
        .push(body["origin"].as_str().unwrap_or("").to_owned());
    Json(json!({ "allow": false, "problems": [
        { "path": "streams", "message": "no new channels today" }
    ] }))
    .into_response()
}

async fn serve(app: axum::Router) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

async fn start_hook() -> (Hook, u16) {
    let hook = Hook::default();
    let app = axum::Router::new()
        .route("/discover", axum::routing::post(discover))
        .with_state(hook.clone());
    (hook.clone(), serve(app).await)
}

async fn start_validator() -> (Arc<Mutex<Vec<String>>>, u16) {
    let origins: Arc<Mutex<Vec<String>>> = Arc::default();
    let app = axum::Router::new()
        .route("/validate", axum::routing::post(validate))
        .with_state(Arc::clone(&origins));
    (origins, serve(app).await)
}

// ------------------------------------------------------------------ the origin

/// An endless HTTP-TS body: the fixture, 32 packets every 100 ms.
async fn ts(State(data): State<Arc<Vec<u8>>>) -> Response {
    let stream = futures_util::stream::unfold(0usize, move |n| {
        let data = Arc::clone(&data);
        async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let chunk = 188 * 32;
            let chunks = data.len() / chunk;
            let start = (n % chunks) * chunk;
            let bytes = bytes::Bytes::copy_from_slice(&data[start..start + chunk]);
            Some((Ok::<_, std::io::Error>(bytes), n + 1))
        }
    });
    Body::from_stream(stream).into_response()
}

async fn start_origin() -> String {
    let data = std::fs::read(common::fixture("h264_aac_spts.ts")).unwrap();
    let app = axum::Router::new()
        .route("/{channel}", axum::routing::get(ts))
        .with_state(Arc::new(data));
    format!("http://127.0.0.1:{}", serve(app).await)
}

// ------------------------------------------------------------------ helpers

fn channel(origin: &str, key: &str, name: &str) -> Value {
    json!({ "key": key, "name": name, "category": "News",
        "inputs": [{ "type": "http", "id": "main", "url": format!("{origin}/{key}") }] })
}

fn complete(channels: &[Value]) -> Value {
    json!({ "etag": "v1", "complete": true, "channels": channels })
}

fn config(hook_port: u16, apply: &str, template_outputs: &Value, extra_hooks: &[Value]) -> String {
    let mut endpoints = vec![json!({
        "type": "source_discover", "id": "channels",
        "url": format!("http://127.0.0.1:{hook_port}/discover"),
        "timeout_ms": 5000, "allowed_hosts": ["127.0.0.1"]
    })];
    endpoints.extend(extra_hooks.iter().cloned());
    json!({
        "version": 1,
        "hooks": { "endpoints": endpoints },
        "provisioning": { "sources": [{
            "type": "discover", "id": "prov", "hook": "channels", "template": "tpl",
            "id_prefix": "p-", "apply": apply, "params": { "package": "basic" }
        }] },
        "streams": [{
            "id": "tpl", "enabled": false, "description": "from the template",
            "inputs": [], "outputs": template_outputs
        }]
    })
    .to_string()
}

/// Starts the runner (and the alert bus) the way `gammity run` does.
fn start(s: &Server) -> broadcast::Receiver<Arc<AlertEvent>> {
    let bus = AlertBus::new();
    s.api.hooks().set_alerts(bus.clone());
    let alerts = bus.subscribe();
    gammity_api::hooks::start_background(&s.api, s.cancel.child_token());
    alerts
}

async fn overview(s: &Server) -> Value {
    s.get("/api/v1/provisioning").await.json()["data"]["sources"][0].clone()
}

async fn proposal(s: &Server) -> Value {
    let r = s.get("/api/v1/provisioning/prov").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"].clone()
}

async fn apply(s: &Server, body: &Value) -> common::Reply {
    s.call_json(Method::POST, "/api/v1/provisioning/prov/apply", None, body)
        .await
}

async fn run_now(s: &Server) -> Value {
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/provisioning/prov/run",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"].clone()
}

fn ids(s: &Server) -> Vec<String> {
    s.store
        .config()
        .streams
        .iter()
        .map(|s| s.id.clone())
        .collect()
}

async fn latest_version(s: &Server) -> Value {
    s.get("/api/v1/config/history").await.json()["data"]["versions"][0].clone()
}

async fn audit_record(s: &Server, action: &str) -> Option<Value> {
    let r = s.get("/api/v1/audit").await;
    r.json()["data"]["records"]
        .as_array()?
        .iter()
        .find(|r| r["action"] == action)
        .cloned()
}

fn pending_alerts(alerts: &mut broadcast::Receiver<Arc<AlertEvent>>) -> Vec<Arc<AlertEvent>> {
    let mut out = Vec::new();
    while let Ok(event) = alerts.try_recv() {
        if event.kind == WebhookEvent::ProvisioningPending {
            out.push(event);
        }
    }
    out
}

// ------------------------------------------------------------------ the tests

#[tokio::test(flavor = "multi_thread")]
async fn review_mode_changes_nothing_until_applied() {
    let (hook, port) = start_hook().await;
    let origin = start_origin().await;
    hook.answer(complete(&[
        channel(&origin, "news", "Example News"),
        channel(&origin, "sport", "Example Sport"),
        channel(&origin, "music", "Example Music"),
    ]));
    let tag = "prov-review";
    let s = Server::start(
        tag,
        &config(
            port,
            "review",
            &json!([{ "type": "http_ts", "id": "http" }]),
            &[],
        ),
    )
    .await;
    let _alerts = start(&s);

    // The schedule asks at once (no answer yet); nothing changes.
    s.wait_until("the first run", async |s| {
        overview(s).await["pending"]["add"] == 3
    })
    .await;
    assert_eq!(hook.calls(), 1);
    let asked = hook.last();
    assert_eq!(asked["hook"], "source.discover");
    assert_eq!(asked["source"], "prov");
    assert_eq!(asked["params"]["package"], "basic");
    assert_eq!(asked["known"], json!([]));
    assert_eq!(ids(&s), ["tpl"]);
    let status = overview(&s).await;
    assert_eq!(status["state"], "ok", "{status}");
    assert_eq!(status["apply"], "review");
    assert_eq!(status["channels"], 3);
    assert_eq!(status["has_answer"], true);
    assert!(status["next_run"].is_string(), "{status}");
    assert_eq!(
        s.get("/api/v1/provisioning").await.json()["data"]["schedules"],
        true
    );
    let file = s.dir.join("data").join("provisioning").join("prov.json");
    assert!(file.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // The proposal: three adds and the plan of applying them.
    let p = proposal(&s).await;
    let items = p["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{p}");
    assert!(
        items
            .iter()
            .all(|i| i["action"] == "add" && i["problems"] == json!([]))
    );
    assert_eq!(items[0]["stream"], "p-news");
    assert_eq!(p["plan"]["validation"]["valid"], true, "{p}");
    assert!(!p["plan"]["items"].as_array().unwrap().is_empty(), "{p}");
    // The plan of a selection.
    let selected = s.get("/api/v1/provisioning/prov?keys=news").await.json();
    let summary = selected["data"]["plan"]["summary"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!summary.is_empty());

    // Apply two of them: one ordinary config change.
    let r = apply(&s, &json!({ "keys": ["news", "sport"] })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let body = r.json();
    assert_eq!(body["data"]["applied"]["add"], 2, "{body}");
    assert!(body["revision"].is_string());
    assert!(body["plan"]["items"].is_array());
    assert_eq!(ids(&s), ["tpl", "p-news", "p-sport"]);
    let config = s.store.config();
    let news = config.stream("p-news").unwrap();
    assert_eq!(news.name.as_deref(), Some("Example News"));
    assert_eq!(news.description.as_deref(), Some("from the template"));
    assert_eq!(news.provisioned.as_ref().unwrap().key, "news");
    assert_eq!(news.outputs.len(), 1);
    assert!(news.enabled);
    assert!(!config.stream("tpl").unwrap().enabled);

    // The new streams run; the template never does.
    for id in ["p-news", "p-sport"] {
        s.wait_until(&format!("{id} runs"), async |s| {
            s.row(id).await["bitrate_bps"].as_u64().unwrap_or(0) > 0
        })
        .await;
    }
    assert_eq!(s.row("tpl").await["bitrate_bps"].as_u64().unwrap_or(0), 0);

    // History: origin `provision`, the operator as actor. Audit: the counts.
    let version = latest_version(&s).await;
    assert_eq!(version["source"], "provision", "{version}");
    assert!(version["actor"].is_string(), "{version}");
    assert_ne!(version["actor"], "hook:prov");
    s.wait_until("the audit record", async |s| {
        audit_record(s, "provisioning.apply").await.is_some()
    })
    .await;
    let record = audit_record(&s, "provisioning.apply").await.unwrap();
    assert_eq!(record["target"], "prov", "{record}");
    assert_eq!(record["detail"]["origin"], "provision", "{record}");
    assert_eq!(record["detail"]["items"]["add"], 2, "{record}");

    // The rest is still pending.
    let p = proposal(&s).await;
    assert_eq!(p["items"].as_array().unwrap().len(), 1, "{p}");
    assert_eq!(p["items"][0]["key"], "music");

    // A restart keeps the pending proposal without asking the hook again, and the streams
    // read back from the file propose nothing (no churn from normalisation).
    let s = s.restart(tag).await;
    let _alerts = start(&s);
    s.wait_until("the stored answer", async |s| {
        overview(s).await["has_answer"] == true
    })
    .await;
    let p = proposal(&s).await;
    let items = p["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{p}");
    assert_eq!(items[0]["key"], "music");
    assert_eq!(items[0]["action"], "add");
    assert_eq!(hook.calls(), 1);

    // Apply the rest (no keys: everything); the proposal is empty afterwards.
    let r = apply(&s, &json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["data"]["applied"]["add"], 1);
    assert!(proposal(&s).await["items"].as_array().unwrap().is_empty());
    assert_eq!(overview(&s).await["managed"], 3);

    // Removing the source keeps its streams (with their marker) but stops managing them; its
    // answer file goes.
    let view = s.get("/api/v1/config").await.json();
    let rev = view["revision"].as_str().unwrap().to_owned();
    let mut doc = view["data"]["config"].clone();
    doc.as_object_mut().unwrap().remove("provisioning");
    let r = s
        .call_json(
            Method::PUT,
            "/api/v1/config",
            Some(&rev),
            &json!({ "config": doc }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(ids(&s), ["tpl", "p-news", "p-sport", "p-music"]);
    assert!(
        s.store
            .config()
            .stream("p-music")
            .unwrap()
            .provisioned
            .is_some()
    );
    let file = s.dir.join("data").join("provisioning").join("prov.json");
    s.wait_until("the answer file is removed", async |_| !file.exists())
        .await;
    let r = s.get("/api/v1/provisioning/prov").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_validator_can_refuse_an_apply() {
    let (hook, port) = start_hook().await;
    let (origins, vport) = start_validator().await;
    let origin = start_origin().await;
    hook.answer(complete(&[channel(&origin, "news", "Example News")]));
    let validator = json!({
        "type": "config_validate", "id": "policy",
        "url": format!("http://127.0.0.1:{vport}/validate"), "timeout_ms": 2000
    });
    let s = Server::start(
        "prov-validate",
        &config(port, "review", &json!([]), &[validator]),
    )
    .await;
    let _alerts = start(&s);
    s.wait_until("the first run", async |s| {
        overview(s).await["pending"]["add"] == 1
    })
    .await;

    let rev = s.revision();
    let r = apply(&s, &json!({ "revision": rev })).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert!(
        r.text.contains("hook policy: no new channels today"),
        "{}",
        r.text
    );
    assert_eq!(ids(&s), ["tpl"]);
    assert_eq!(
        origins.lock().unwrap().last().map(String::as_str),
        Some("provision")
    );
    // The plan of the proposal does not ask the validator.
    let asked = origins.lock().unwrap().len();
    let _ = proposal(&s).await;
    assert_eq!(origins.lock().unwrap().len(), asked);
    // An unknown source and a stale revision are the usual errors.
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/provisioning/nope/apply",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = apply(&s, &json!({ "revision": "0123456789abcdef" })).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    let r = apply(&s, &json!({ "keys": ["not a key"] })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_mode_applies_and_is_held_by_its_guards() {
    let (hook, port) = start_hook().await;
    let origin = start_origin().await;
    hook.answer(complete(&[
        channel(&origin, "news", "Example News"),
        channel(&origin, "sport", "Example Sport"),
        channel(&origin, "music", "Example Music"),
    ]));
    let s = Server::start("prov-auto", &config(port, "auto", &json!([]), &[])).await;
    let mut alerts = start(&s);

    // Added by the source itself.
    s.wait_until("the automatic apply", async |s| ids(s).len() == 4)
        .await;
    assert_eq!(ids(&s), ["tpl", "p-news", "p-sport", "p-music"]);
    // The store shows a change before it saved its version in the history (a file of its
    // own): wait for that version like for the audit record below.
    s.wait_until("the version in the history", async |s| {
        latest_version(s).await["source"] == "provision"
    })
    .await;
    let version = latest_version(&s).await;
    assert_eq!(version["actor"], "hook:prov", "{version}");
    s.wait_until("the audit record", async |s| {
        audit_record(s, "provisioning.apply").await.is_some()
    })
    .await;
    let record = audit_record(&s, "provisioning.apply").await.unwrap();
    assert_eq!(record["actor"], "system", "{record}");
    assert_eq!(record["actor_name"], "hook:prov", "{record}");
    assert_eq!(record["detail"]["items"]["add"], 3, "{record}");
    assert_eq!(record["detail"]["hook"], "channels", "{record}");
    assert!(proposal(&s).await["items"].as_array().unwrap().is_empty());
    s.wait_until("p-news runs", async |s| {
        s.row("p-news").await["bitrate_bps"].as_u64().unwrap_or(0) > 0
    })
    .await;

    // An update of an owned field is applied too.
    hook.answer(complete(&[
        channel(&origin, "news", "Example News HD"),
        channel(&origin, "sport", "Example Sport"),
        channel(&origin, "music", "Example Music"),
    ]));
    let status = run_now(&s).await;
    assert_eq!(status["state"], "ok", "{status}");
    assert_eq!(
        s.store.config().stream("p-news").unwrap().name.as_deref(),
        Some("Example News HD")
    );
    assert!(status.get("held").is_none(), "{status}");
    assert!(pending_alerts(&mut alerts).is_empty());

    // Two of three channels gone: more than max_missing_pct (20 %). Held, alert raised once.
    let rev = s.revision();
    hook.answer(complete(&[channel(&origin, "news", "Example News HD")]));
    let status = run_now(&s).await;
    let held = status["held"].as_str().unwrap_or("").to_owned();
    assert!(held.contains("max_missing_pct"), "{status}");
    assert_eq!(status["pending"]["disable"], 2, "{status}");
    assert_eq!(s.revision(), rev);
    assert!(
        s.store
            .config()
            .streams
            .iter()
            .all(|s| s.id == "tpl" || s.enabled)
    );
    let raised = pending_alerts(&mut alerts);
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert_eq!(raised[0].input.as_deref(), Some("prov"));
    let _ = run_now(&s).await;
    assert!(
        pending_alerts(&mut alerts).is_empty(),
        "the alert is raised once per proposal"
    );

    // The operator applies it by hand: the streams are disabled and marked missing.
    let r = apply(&s, &json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let config = s.store.config();
    let sport = config.stream("p-sport").unwrap();
    assert!(!sport.enabled);
    assert!(sport.provisioned.as_ref().unwrap().missing);
    assert!(overview(&s).await.get("held").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_does_not_validate_holds_the_automatic_apply() {
    let (hook, port) = start_hook().await;
    let origin = start_origin().await;
    hook.answer(complete(&[
        channel(&origin, "news", "Example News"),
        channel(&origin, "sport", "Example Sport"),
    ]));
    // Every copy of the template sends to the same UDP destination.
    let outputs = json!([{ "type": "udp", "id": "out", "address": "239.255.10.1", "port": 41234 }]);
    let s = Server::start("prov-auto-invalid", &config(port, "auto", &outputs, &[])).await;
    let mut alerts = start(&s);

    s.wait_until("the held proposal", async |s| {
        overview(s).await["held"].is_string()
    })
    .await;
    let status = overview(&s).await;
    assert!(
        status["held"]
            .as_str()
            .unwrap()
            .contains("cannot be applied"),
        "{status}"
    );
    assert_eq!(status["pending"]["problems"], 2, "{status}");
    assert_eq!(ids(&s), ["tpl"]);
    let p = proposal(&s).await;
    assert!(
        p["items"][0]["problems"][0]
            .as_str()
            .unwrap()
            .contains("already used"),
        "{p}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let raised = pending_alerts(&mut alerts);
    assert_eq!(raised.len(), 1, "{raised:?}");

    // A manual apply skips what cannot be applied and says so.
    let r = apply(&s, &json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let body = r.json();
    assert_eq!(body["data"]["applied"]["add"], 0, "{body}");
    assert_eq!(
        body["data"]["skipped"].as_array().unwrap().len(),
        2,
        "{body}"
    );
    assert_eq!(ids(&s), ["tpl"]);
}
