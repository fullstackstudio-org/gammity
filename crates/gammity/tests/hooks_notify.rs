//! `record.done` and `config.changed` end to end (hooks plan round 3, task R3-8): a recording
//! stream announces every sealed extent with the checksum of its file, every change of the
//! config (API, file reload, restore) reaches a `config_changed` endpoint with its origin and
//! actor and without any config content, and a receiver that was away gets the events
//! afterwards.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::extract::{Path, State};
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server, fixture};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

/// The secret that must never appear in an event.
const SECRET: &str = "play-secret-that-stays-in-the-config";

#[derive(Clone, Default)]
struct Receiver {
    events: Arc<Mutex<Vec<Value>>>,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Receiver {
    fn all(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }
}

type Receivers = Arc<HashMap<String, Receiver>>;

async fn receive(
    State(rs): State<Receivers>,
    Path(name): Path<String>,
    body: String,
) -> StatusCode {
    let Some(r) = rs.get(&name) else {
        return StatusCode::NOT_FOUND;
    };
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if let Some(events) = parsed["events"].as_array() {
        r.events.lock().unwrap().extend(events.iter().cloned());
    }
    r.bodies.lock().unwrap().push(body);
    StatusCode::OK
}

/// A receiver on `port` (bound now) with one path per name: `http://127.0.0.1:<port>/<name>`.
async fn serve_on(port: u16, names: &[&str]) -> Receivers {
    let receivers: Receivers = Arc::new(
        names
            .iter()
            .map(|n| ((*n).to_owned(), Receiver::default()))
            .collect(),
    );
    let app = axum::Router::new()
        .route("/{name}", axum::routing::post(receive))
        .with_state(Arc::clone(&receivers));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    receivers
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[allow(clippy::needless_pass_by_value)]
fn endpoint(kind: &str, id: &str, port: u16, extra: Value) -> Value {
    let mut e = json!({
        "type": kind, "id": id,
        "url": format!("http://127.0.0.1:{port}/{id}"),
        "batch_ms": 100, "timeout_ms": 2000
    });
    e.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    e
}

/// Starts the server and the notify producers (the harness does not call `start_background`)
/// and waits until every notify endpoint has a delivery.
async fn start(tag: &str, text: &str, ids: &[&str]) -> Server {
    let s = Server::start(tag, text).await;
    s.api.hook_notify().start(&s.api, s.cancel.child_token());
    gammity_api::hooks::record::start(&s.api, s.cancel.child_token());
    gammity_api::hooks::changed::start(&s.api, s.cancel.child_token());
    let ids: Vec<String> = ids.iter().map(|i| (*i).to_owned()).collect();
    s.wait_until("the deliveries", async |s| {
        ids.iter()
            .all(|id| s.api.hook_notify().snapshot(id).is_some())
    })
    .await;
    s
}

// ---- record.done ---------------------------------------------------------------------

fn recording_config(port: u16, recording: bool) -> String {
    json!({
        "version": 1,
        "settings": { "dvr": { "dir": "dvr", "min_free_gb": 1 } },
        "hooks": { "endpoints": [
            endpoint("record_done", "all", port, json!({})),
            endpoint("record_done", "tagged", port, json!({ "streams": ["tag:gold"] })),
            endpoint("record_done", "other", port, json!({ "streams": ["nope"] })),
            endpoint("record_done", "programmes", port, json!({ "units": ["programme"] })),
        ] },
        "streams": [{
            "id": "ch1", "tags": ["gold"],
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "outputs": [{ "type": "http_ts", "id": "http" }],
            "dvr": { "enabled": recording, "retention_h": 24, "segment_s": 1 }
        }]
    })
    .to_string()
}

async fn dvr_state(s: &Server) -> Value {
    s.get("/api/v1/streams/ch1/dvr").await.json()["data"].clone()
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recording_stream_gives_one_event_per_sealed_extent() {
    let port = free_port();
    let receivers = serve_on(port, &["all", "tagged", "other", "programmes"]).await;
    let text = recording_config(port, true);
    let s = start(
        "hooks-record-done",
        &text,
        &["all", "tagged", "other", "programmes"],
    )
    .await;
    s.wait_until("some archive", async |s| {
        let d = dvr_state(s).await;
        d["state"] == "recording" && d["seconds"].as_f64().unwrap_or(0.0) >= 3.0
    })
    .await;
    // Nothing is announced while the extent is still being written.
    assert!(receivers["all"].all().is_empty());

    // Switching the recorder off seals the extent being written.
    let edit = |enabled: bool| s.write_config(&recording_config(port, enabled));
    edit(false);
    s.wait_until("the first extent event", async |_| {
        !receivers["all"].all().is_empty()
    })
    .await;
    let first = receivers["all"].all();
    assert_eq!(first.len(), 1, "{first:?}");
    let e = &first[0];
    assert_eq!(e["event"], "record.done");
    assert_eq!(e["unit"], "extent");
    assert_eq!(e["stream"], "ch1");
    assert_eq!(e["archive"], "ch1");
    assert!(e["seq"].is_u64(), "{e}");
    let path = e["path"].as_str().unwrap();
    assert!(path.starts_with("ch1/") && path.ends_with(".ts"), "{path}");
    assert!(!path.starts_with('/') && !path.contains(".."), "{path}");
    let data = std::fs::read(s.dir.join("dvr").join(path)).expect("the data file");
    assert_eq!(e["bytes"].as_u64().unwrap(), data.len() as u64);
    assert_eq!(e["sha256"].as_str().unwrap(), sha256_hex(&data));
    assert!(e["duration_ms"].as_i64().unwrap() >= 2000, "{e}");
    assert!(e["from"].as_str().unwrap() < e["to"].as_str().unwrap());

    // A second recording period is a second extent, with a later seq.
    let before = dvr_state(&s).await["seconds"].as_f64().unwrap_or(0.0);
    edit(true);
    s.wait_until("recording again", async |s| {
        let d = dvr_state(s).await;
        d["state"] == "recording" && d["seconds"].as_f64().unwrap_or(0.0) >= before + 3.0
    })
    .await;
    edit(false);
    s.wait_until("the second extent event", async |_| {
        receivers["all"].all().len() >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let all = receivers["all"].all();
    assert_eq!(all.len(), 2, "{all:?}");
    assert_ne!(all[0]["path"], all[1]["path"]);
    assert!(all[0]["seq"].as_u64().unwrap() < all[1]["seq"].as_u64().unwrap());
    let data = std::fs::read(s.dir.join("dvr").join(all[1]["path"].as_str().unwrap())).unwrap();
    assert_eq!(all[1]["sha256"].as_str().unwrap(), sha256_hex(&data));

    // The tag filter matches; a stream filter that does not and `programme` get nothing.
    assert_eq!(receivers["tagged"].all().len(), 2);
    assert!(receivers["other"].all().is_empty());
    assert!(receivers["programmes"].all().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receiver_that_was_away_gets_the_extent_afterwards() {
    let port = free_port();
    let text = recording_config(port, true);
    let s = start("hooks-record-away", &text, &["all"]).await;
    s.wait_until("some archive", async |s| {
        dvr_state(s).await["seconds"].as_f64().unwrap_or(0.0) >= 3.0
    })
    .await;
    s.write_config(&recording_config(port, false));
    s.wait_until("the event is queued", async |s| {
        s.api
            .hook_notify()
            .snapshot("all")
            .is_some_and(|q| q.queued > 0)
    })
    .await;
    let receivers = serve_on(port, &["all", "tagged", "other", "programmes"]).await;
    s.wait_until("the event arrives", async |_| {
        !receivers["all"].all().is_empty()
    })
    .await;
    assert_eq!(receivers["all"].all().len(), 1);
}

// ---- config.changed ------------------------------------------------------------------

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn stream(id: &str) -> Value {
    json!({
        "id": id,
        "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    })
}

fn changed_config(port: u16, down_port: u16) -> (String, String) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        "auth": { "backends": [{ "type": "static", "id": "list", "tokens": [{ "token": SECRET }] }] },
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("correct horse") }],
        "api_tokens": [{ "name": "root", "role": "admin", "token_hash": admin_hash }],
        "hooks": { "endpoints": [
            endpoint("config_changed", "everything", port, json!({})),
            endpoint("config_changed", "files", port, json!({ "origins": ["file"] })),
            endpoint("config_changed", "boot", port, json!({ "origins": ["start"] })),
            endpoint("config_changed", "off", port, json!({ "enabled": false })),
            endpoint("config_changed", "later", down_port, json!({})),
        ] },
        "streams": [stream("a"), stream("b")],
    });
    (serde_json::to_string_pretty(&config).unwrap(), admin)
}

async fn call(
    s: &Server,
    token: &str,
    method: Method,
    uri: &str,
    if_match: Option<&str>,
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(rev) = if_match {
        builder = builder.header(header::IF_MATCH, rev);
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// Renames stream `a` through the API; returns the new revision.
async fn rename(s: &Server, token: &str, name: &str) -> String {
    let r = call(
        s,
        token,
        Method::PATCH,
        "/api/v1/streams/a",
        Some(&s.revision()),
        Some(json!({ "name": name })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["revision"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_origin_reaches_the_endpoint_with_its_actor_and_no_content() {
    let port = free_port();
    let down = free_port();
    let receivers = serve_on(port, &["everything", "files", "boot", "off"]).await;
    let (text, admin) = changed_config(port, down);
    let s = start(
        "hooks-config-changed",
        &text,
        &["everything", "files", "boot", "later"],
    )
    .await;
    let started = s.revision();

    // The start event goes to the endpoint that asks for `start`, and only that one.
    s.wait_until("the start event", async |_| {
        !receivers["boot"].all().is_empty()
    })
    .await;
    let boot = receivers["boot"].all();
    assert_eq!(boot.len(), 1, "{boot:?}");
    assert_eq!(boot[0]["origin"], "start");
    assert_eq!(boot[0]["revision"], started);

    // An API change.
    let rev_a = rename(&s, &admin, "Alpha").await;
    // A file reload.
    let mut on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    on_disk["streams"][1]["name"] = json!("Gamma");
    s.write_config(&serde_json::to_string_pretty(&on_disk).unwrap());
    s.wait_until("the file reload", async |s| s.revision() != rev_a)
        .await;
    let rev_file = s.revision();
    // A restore of the starting config.
    let r = call(
        &s,
        &admin,
        Method::POST,
        &format!("/api/v1/config/history/{started}/restore"),
        Some(&rev_file),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let rev_restore = r.json()["revision"].as_str().unwrap().to_owned();

    s.wait_until("three events", async |_| {
        receivers["everything"].all().len() >= 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let events = receivers["everything"].all();
    assert_eq!(events.len(), 3, "{events:?}");
    let shape = |e: &Value| {
        (
            e["origin"].as_str().unwrap().to_owned(),
            e["actor"].as_str().map(str::to_owned),
            e["revision"].as_str().unwrap().to_owned(),
        )
    };
    assert_eq!(
        shape(&events[0]),
        ("api".into(), Some("root".into()), rev_a)
    );
    assert_eq!(
        shape(&events[1]),
        ("file".into(), Some("file".into()), rev_file.clone())
    );
    assert_eq!(
        shape(&events[2]),
        ("restore".into(), Some("root".into()), rev_restore.clone())
    );
    let seqs: Vec<u64> = events.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    for e in &events {
        assert_eq!(e["event"], "config.changed");
        let keys: Vec<&str> = e.as_object().unwrap().keys().map(String::as_str).collect();
        for key in keys {
            assert!(
                ["event", "seq", "origin", "actor", "revision"].contains(&key),
                "unexpected key {key}: {e}"
            );
        }
    }

    // No config content and no secret anywhere in what was sent.
    for r in receivers.values() {
        for body in r.bodies() {
            assert!(!body.contains(SECRET), "{body}");
            assert!(
                !body.contains("token_hash") && !body.contains("password"),
                "{body}"
            );
        }
    }

    // `origins` filters; a disabled endpoint receives nothing.
    let files = receivers["files"].all();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0]["origin"], "file");
    assert_eq!(files[0]["revision"], rev_file);
    assert_eq!(receivers["boot"].all().len(), 1);
    assert!(receivers["off"].all().is_empty());

    // A receiver that was down gets all three afterwards, in order.
    let later = serve_on(down, &["later"]).await;
    s.wait_until("the events of the late receiver", async |_| {
        later["later"].all().len() >= 3
    })
    .await;
    let late: Vec<String> = later["later"]
        .all()
        .iter()
        .map(|e| e["revision"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(late[late.len() - 1], rev_restore);
    assert_eq!(late.len(), 3, "{late:?}");
}

/// A config saved with `PUT /config?origin=import` (an imported config) is announced with the
/// `import` origin, and the version keeps that cause; an unknown origin is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_config_is_announced_with_the_import_origin() {
    let port = free_port();
    let receivers = serve_on(port, &["everything", "imports"]).await;
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("correct horse") }],
        "api_tokens": [{ "name": "root", "role": "admin", "token_hash": admin_hash }],
        "hooks": { "endpoints": [
            endpoint("config_changed", "everything", port, json!({})),
            endpoint("config_changed", "imports", port, json!({ "origins": ["import"] })),
        ] },
        "streams": [stream("a")],
    });
    let s = start(
        "hooks-config-changed-import",
        &serde_json::to_string_pretty(&config).unwrap(),
        &["everything", "imports"],
    )
    .await;

    let mut next: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    next["streams"]
        .as_array_mut()
        .unwrap()
        .push(stream("imported"));

    let started = s.revision();
    let bad = call(
        &s,
        &admin,
        Method::PUT,
        "/api/v1/config?origin=elsewhere",
        Some(&started),
        Some(json!({ "config": next.clone() })),
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
    assert!(bad.text.contains("bad_origin"), "{}", bad.text);
    assert_eq!(s.revision(), started, "a refused origin saves nothing");

    let r = call(
        &s,
        &admin,
        Method::PUT,
        "/api/v1/config?origin=import",
        Some(&started),
        Some(json!({ "config": next })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let rev = r.json()["revision"].as_str().unwrap().to_owned();

    s.wait_until("the import event", async |_| {
        !receivers["imports"].all().is_empty()
    })
    .await;
    let imports = receivers["imports"].all();
    assert_eq!(imports.len(), 1, "{imports:?}");
    assert_eq!(imports[0]["origin"], "import");
    assert_eq!(imports[0]["actor"], "root");
    assert_eq!(imports[0]["revision"], rev);
    s.wait_until("the event on the catch-all endpoint", async |_| {
        !receivers["everything"].all().is_empty()
    })
    .await;
    assert_eq!(receivers["everything"].all()[0]["origin"], "import");

    // The saved version keeps the cause.
    let history = call(
        &s,
        &admin,
        Method::GET,
        "/api/v1/config/history",
        None,
        None,
    )
    .await;
    assert_eq!(history.status, StatusCode::OK, "{}", history.text);
    let list = history.json();
    let found = list["data"]["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["revision"] == rev.as_str())
        .unwrap_or_else(|| panic!("version {rev} not in {}", history.text));
    assert_eq!(found["source"], "import", "{found}");
}
