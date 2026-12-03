//! DVB adapters through the API (task 7.6), against the fake backend: the list and the detail
//! show lock and signal, an observer may not restart, `restart` shows up as `adapter.event` on
//! the WebSocket, `devices` lists the fake devices with `used_by`, missing signal values are
//! `null`, and the adapter config can be created, replaced and deleted (`409 adapter_in_use`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use gammity::engine::Engine;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::TaskTracker;
use gammity_dvb::backend::fake::{
    DeviceScript, FakeBackend, OpenFault, Scenario, SignalScript, TransponderScript,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const PEER: &str = "192.0.2.10:50000";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

/// One device with two transponders (the second one for retunes), one that cannot be opened.
fn scenario() -> Scenario {
    let mpts = std::fs::read(fixture_path("mpts_3programs.ts")).unwrap();
    let signal = SignalScript {
        // No dBm and no percent on purpose: they must come out as `null`.
        snr_db: Some(13.2),
        ber: Some(1.2e-7),
        unc_total: Some(14),
        ..SignalScript::default()
    };
    let mut denied = DeviceScript::new(1, 0);
    denied.name = "Denied tuner".to_owned();
    denied.accessible = false;
    denied.access_error = Some("add the service user to the video group".to_owned());
    denied.open_error = Some(OpenFault::Eacces);
    let mut first = DeviceScript::new(0, 0)
        .with_transponder(
            TransponderScript::new(474.0)
                .with_data(mpts.clone())
                .with_signal(signal),
        )
        .with_transponder(TransponderScript::new(482.0).with_data(mpts));
    first.name = "Fake tuner".to_owned();
    Scenario {
        cams: Vec::new(),
        devices: vec![first, denied],
    }
}

fn config_text(admin_hash: &str, observer_hash: &str) -> String {
    let streams: Vec<Value> = [101, 102, 103]
        .into_iter()
        .map(|pnr| {
            json!({
                "id": format!("ch{pnr}"),
                "inputs": [{ "type": "dvb", "id": "sat", "adapter": "a1", "pnr": pnr }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            })
        })
        .collect();
    json!({
        "version": 1,
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("pw-for-tests-only") }],
        "api_tokens": [
            { "name": "admin", "role": "admin", "token_hash": admin_hash },
            { "name": "observer", "role": "observer", "token_hash": observer_hash },
        ],
        "adapters": [
            { "id": "a1", "name": "Fake mux", "adapter": 0,
              "tune": { "system": "dvbt", "frequency_mhz": 474 } },
            { "id": "off", "enabled": false, "adapter": 1,
              "tune": { "system": "dvbt", "frequency_mhz": 482 } },
        ],
        "streams": streams
    })
    .to_string()
}

struct Harness {
    sources: gammity_core::SourceRegistry,
    app: axum::Router,
    addr: SocketAddr,
    cancel: CancellationToken,
    admin: String,
    observer: String,
    dir: PathBuf,
}

struct Reply {
    status: StatusCode,
    body: Value,
}

impl Harness {
    async fn start(tag: &str) -> Self {
        let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let dir =
            std::env::temp_dir().join(format!("gammity-dvb-api-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        std::fs::write(&path, config_text(&admin_hash, &observer_hash)).unwrap();
        let store = ConfigStore::open(&path).expect("open config");
        let backend = Arc::new(FakeBackend::new(scenario()));
        let mut engine = Engine::with_backend(store.boot_settings(), TaskTracker::new(), backend);
        let mut events = store.subscribe();
        let sources = engine.sources().clone();
        let cancel = CancellationToken::new();
        let (api, mut commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        let api = api.with_adapters(engine.adapters().clone());
        api.start();
        engine
            .play()
            .sessions()
            .access()
            .set(Arc::new(gammity_api::PolicyDecider::new(store.clone())));
        engine.apply(store.config()).await;
        let play =
            PlayState::new(engine.play().clone(), engine.view()).with_auth(api.auth().clone());
        let app = router_with_api(Roles::ALL, Some(play), Some(api));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(gammity_api::serve_router(
            listener,
            cancel.clone(),
            app.clone(),
        ));
        let loop_store = store.clone();
        let loop_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    event = events.recv() => {
                        if matches!(event, Ok(ConfigEvent::Changed { .. }) | Err(_)) {
                            engine.apply(loop_store.config()).await;
                        }
                    }
                    Some(ControlCommand::RestartStream { id, reply }) = commands.recv() => {
                        let _ = reply.send(engine.restart_stream(&id).await);
                    }
                }
            }
            engine.shutdown().await;
        });
        Self {
            sources,
            app,
            addr,
            cancel,
            admin,
            observer,
            dir,
        }
    }

    async fn call(
        &self,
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
        request
            .extensions_mut()
            .insert(ConnectInfo(PEER.parse::<SocketAddr>().unwrap()));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn get(&self, uri: &str) -> Reply {
        self.call(&self.admin, Method::GET, uri, None, None).await
    }

    async fn revision(&self) -> String {
        let r = self.get("/api/v1/adapters").await;
        r.body["revision"].as_str().unwrap().to_owned()
    }

    /// Polls `GET uri` until `accept` holds on its `data`.
    async fn wait_for(&self, uri: &str, what: &str, accept: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let r = self.get(uri).await;
            if r.status == StatusCode::OK && accept(&r.body["data"]) {
                return r.body["data"].clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for {what}: {}", self.get(uri).await.body);
    }

    async fn ws(&self, token: &str) -> Client {
        let mut request = format!("ws://{}/api/v1/ws", self.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (client, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        client
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next(client: &mut Client) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(20), client.next())
            .await
            .expect("timed out waiting for a message")
            .expect("closed")
            .expect("error");
        if let WsMessage::Text(text) = message {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

async fn next_of(client: &mut Client, kind: &str) -> Value {
    loop {
        let m = next(client).await;
        if m["type"] == kind {
            return m;
        }
    }
}

async fn send(client: &mut Client, value: &Value) {
    client
        .send(WsMessage::text(value.to_string()))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_and_detail_show_lock_signal_and_null_for_the_missing() {
    let h = Harness::start("list").await;

    let list = h
        .wait_for("/api/v1/adapters", "a1 locked", |d| {
            d[0]["status"]["state"] == "locked"
        })
        .await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    let a1 = &list[0];
    assert_eq!(a1["id"], "a1");
    assert_eq!(a1["name"], "Fake mux");
    assert_eq!(a1["system"], "dvbt");
    assert_eq!(a1["tune"], "474 MHz");
    let signal = &a1["status"]["signal"];
    assert_eq!(signal["lock"], true);
    assert_eq!(signal["snr_db"], 13.2);
    assert_eq!(signal["ber"], 1.2e-7);
    // What the driver does not report is null, not absent and not zero.
    assert!(signal["signal_dbm"].is_null(), "{signal}");
    assert!(signal["signal_pct"].is_null(), "{signal}");
    assert!(signal["snr_pct"].is_null(), "{signal}");
    assert!(
        signal.as_object().unwrap().contains_key("signal_dbm"),
        "null values are present: {signal}"
    );
    // The disabled adapter is listed, off.
    assert_eq!(list[1]["id"], "off");
    assert_eq!(list[1]["status"]["state"], "disabled");

    // Detail: services of the transponder, the demux filters, the streams that read from it.
    let detail = h
        .wait_for("/api/v1/adapters/a1", "three services", |d| {
            d["services"]["services"]
                .as_array()
                .is_some_and(|s| s.len() == 3)
                && d["history"]["samples"]
                    .as_array()
                    .is_some_and(|s| !s.is_empty())
        })
        .await;
    assert_eq!(detail["status"]["state"], "locked");
    assert_eq!(detail["config"]["tune"]["frequency_mhz"], 474.0);
    let pnrs: Vec<u64> = detail["services"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["pnr"].as_u64().unwrap())
        .collect();
    assert_eq!(pnrs, vec![101, 102, 103]);
    assert_eq!(detail["filters"]["mode"], "pids");
    assert!(
        detail["filters"]["pids"]
            .as_array()
            .unwrap()
            .contains(&json!(0)),
        "the PAT is filtered: {}",
        detail["filters"]
    );
    assert_eq!(
        detail["streams"],
        json!([
            { "stream": "ch101", "input": "sat", "pnr": 101 },
            { "stream": "ch102", "input": "sat", "pnr": 102 },
            { "stream": "ch103", "input": "sat", "pnr": 103 },
        ])
    );
    assert_eq!(detail["history"]["full"], true);
    assert_eq!(detail["history"]["interval_s"], 1);
    // Three streams read from the adapter through one source in the registry.
    assert_eq!(h.sources.len(), 1);
    assert!(
        h.sources
            .contains(&gammity_core::SourceKey::public("dvb://a1"))
    );
    assert!(detail["status"]["subscribers"].as_u64().unwrap() >= 1);

    let services = h.get("/api/v1/adapters/a1/services").await;
    assert_eq!(services.status, StatusCode::OK);
    assert_eq!(
        services.body["data"]["services"].as_array().unwrap().len(),
        3
    );

    // The stream row shows the adapter of its input.
    let stream = h.get("/api/v1/streams/ch101/status").await;
    assert_eq!(stream.body["data"]["inputs"][0]["adapter"], "a1");
    assert_eq!(
        stream.body["data"]["inputs"][0]["target"],
        "dvb://a1 pnr 101"
    );

    assert_eq!(
        h.get("/api/v1/adapters/nope").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devices_lists_the_fake_devices_with_used_by() {
    let h = Harness::start("devices").await;
    let r = h.get("/api/v1/adapters/devices").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let devices = r.body["data"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    let first = &devices[0];
    assert_eq!(
        (first["adapter"].as_u64(), first["frontend"].as_u64()),
        (Some(0), Some(0))
    );
    assert_eq!(first["name"], "Fake tuner");
    assert_eq!(first["used_by"], "a1");
    assert_eq!(first["accessible"], true);
    // A single-tuner card without a sysfs path: no index, nobody else holds it, no errors.
    assert_eq!(first["card_adapters"], 1);
    assert!(first["device_index"].is_null(), "{first}");
    assert_eq!(first["held_by"], json!([]));
    assert_eq!(first["also_wanted_by"], json!([]));
    assert!(first["last_error"].is_null(), "{first}");
    assert!(
        first["systems"]
            .as_array()
            .unwrap()
            .contains(&json!("dvbt2"))
    );
    let denied = &devices[1];
    assert_eq!(denied["accessible"], false);
    assert!(
        denied["used_by"].is_null(),
        "the disabled adapter uses nothing: {denied}"
    );
    assert!(
        denied["access_error"]
            .as_str()
            .unwrap()
            .contains("video group"),
        "{denied}"
    );
    // The observer may read it too.
    let r = h
        .call(
            &h.observer,
            Method::GET,
            "/api/v1/adapters/devices",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_is_admin_only_and_shows_up_as_an_event_on_the_websocket() {
    let h = Harness::start("restart").await;
    h.wait_for("/api/v1/adapters", "a1 locked", |d| {
        d[0]["status"]["state"] == "locked"
    })
    .await;

    // An observer reads but does not restart.
    let r = h
        .call(&h.observer, Method::GET, "/api/v1/adapters", None, None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = h
        .call(
            &h.observer,
            Method::POST,
            "/api/v1/adapters/a1/restart",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);

    let mut client = h.ws(&h.admin).await;
    next_of(&mut client, "hello").await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["adapters"] }),
    )
    .await;
    let snapshot = next_of(&mut client, "adapters.snapshot").await;
    assert_eq!(snapshot["adapters"][0]["id"], "a1");
    assert_eq!(snapshot["adapters"][0]["status"]["state"], "locked");

    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters/a1/restart",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["restarted"], true);
    let event = next_of(&mut client, "adapter.event").await;
    assert_eq!(event["adapter"], "a1");
    assert_eq!(event["kind"], "restart");
    assert!(event["seq"].as_u64().unwrap() >= 1);

    // A restart of an adapter that does not exist is a 404.
    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters/nope/restart",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // The adapter locks again.
    h.wait_for("/api/v1/adapters/a1", "locked again", |d| {
        d["status"]["state"] == "locked" && d["status"]["restarts"] == 1
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websocket_topics_send_updates_and_details() {
    let h = Harness::start("ws").await;
    let mut client = h.ws(&h.observer).await;
    next_of(&mut client, "hello").await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["adapter:a1", "adapter:nope"] }),
    )
    .await;
    // The known adapter answers with a detail with the backlog, the unknown one with an error.
    let first = next_of(&mut client, "adapter.detail").await;
    let error = next_of(&mut client, "error").await;
    assert_eq!(error["code"], "unknown_adapter");
    assert_eq!(first["id"], "a1");
    assert_eq!(first["history"]["full"], true);
    // Later details carry only what is new.
    let mut later = next_of(&mut client, "adapter.detail").await;
    assert_eq!(later["history"]["full"], false);
    assert_eq!(later["events"], json!([]));
    // Wait for the lock to show: signal values come in the status of the detail.
    for _ in 0..40 {
        if later["status"]["state"] == "locked" {
            break;
        }
        later = next_of(&mut client, "adapter.detail").await;
    }
    assert_eq!(later["status"]["state"], "locked");
    assert_eq!(later["status"]["signal"]["snr_db"], 13.2);

    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["adapters"] }),
    )
    .await;
    let snapshot = next_of(&mut client, "adapters.snapshot").await;
    assert_eq!(snapshot["adapters"].as_array().unwrap().len(), 2);
    // Rows that do not change are not repeated: the next update names no `off` adapter.
    let update = next_of(&mut client, "adapters.update").await;
    let changed: Vec<&str> = update["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert!(!changed.contains(&"off"), "{update}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_adapter_config_can_be_changed_and_a_used_adapter_cannot_be_deleted() {
    let h = Harness::start("crud").await;
    h.wait_for("/api/v1/adapters", "a1 locked", |d| {
        d[0]["status"]["state"] == "locked"
    })
    .await;

    // Read-only roles cannot change anything.
    let rev = h.revision().await;
    let r = h
        .call(
            &h.observer,
            Method::DELETE,
            "/api/v1/adapters/off",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // A stream reads from a1: no deleting it, and the answer names the stream.
    let r = h
        .call(
            &h.admin,
            Method::DELETE,
            "/api/v1/adapters/a1",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "adapter_in_use");
    assert!(
        r.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ch101")
    );
    assert_eq!(r.body["error"]["details"][0]["path"], "streams[id=ch101]");

    // A tuning change is a retune in place: the stream keeps running.
    let r = h
        .call(
            &h.admin,
            Method::PUT,
            "/api/v1/adapters/a1",
            Some(&rev),
            Some(json!({
                "id": "a1", "name": "Fake mux", "adapter": 0,
                "tune": { "system": "dvbt", "frequency_mhz": 482 }
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let detail = h
        .wait_for("/api/v1/adapters/a1", "retuned and locked", |d| {
            d["status"]["state"] == "locked" && d["status"]["retunes"] == 1
        })
        .await;
    assert_eq!(detail["tune"], "482 MHz");
    assert_eq!(detail["status"]["restarts"], 0);
    assert_eq!(h.sources.len(), 1, "the stream's source stayed");
    assert!(
        h.sources
            .contains(&gammity_core::SourceKey::public("dvb://a1"))
    );
    assert!(detail["status"]["subscribers"].as_u64().unwrap() >= 1);

    // Create and delete an adapter nobody uses; a duplicate id is a conflict.
    let rev = h.revision().await;
    let body = json!({
        "id": "extra", "adapter": 2, "enabled": false,
        "tune": { "system": "dvbc", "frequency_mhz": 346, "symbol_rate": 6875 }
    });
    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters",
            Some(&rev),
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], "extra");
    let rev = r.body["data"]["revision"].as_str().unwrap().to_owned();
    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters",
            Some(&rev),
            Some(body),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.body["error"]["code"], "adapter_exists");
    let r = h
        .call(
            &h.admin,
            Method::DELETE,
            "/api/v1/adapters/extra",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        h.get("/api/v1/adapters/extra").await.status,
        StatusCode::NOT_FOUND
    );
}

// -- scans (task 7.7) ------------------------------------------------------------------------

/// `POST /adapters/a1/scan` with `body`.
async fn post_scan(h: &Harness, token: &str, body: Value) -> Reply {
    h.call(
        token,
        Method::POST,
        "/api/v1/adapters/a1/scan",
        None,
        Some(body),
    )
    .await
}

/// Polls `GET /adapters/a1/scan` until the scan is no longer running.
async fn scan_result(h: &Harness) -> Value {
    h.wait_for("/api/v1/adapters/a1/scan", "the scan result", |d| {
        d["state"] != "running"
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scans_start_report_progress_and_follow_the_exclusivity_rule() {
    let h = Harness::start("scan").await;
    h.wait_for("/api/v1/adapters", "a1 locked", |d| {
        d[0]["status"]["state"] == "locked"
    })
    .await;
    // Nothing scanned yet.
    let r = h.get("/api/v1/adapters/a1/scan").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.body["error"]["code"], "scan_not_found");

    let mut client = h.ws(&h.observer).await;
    next_of(&mut client, "hello").await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["adapter:a1"] }),
    )
    .await;
    next_of(&mut client, "adapter.detail").await;

    // Observers read, admins scan.
    let r = post_scan(&h, &h.observer, json!({ "mode": "current" })).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    // The fixture has no NIT: one second for the tables.
    let r = post_scan(&h, &h.admin, json!({ "mode": "current", "timeout_s": 1 })).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let scan_id = r.body["data"]["scan_id"].as_u64().unwrap();
    let r = post_scan(&h, &h.admin, json!({ "mode": "current" })).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.body["error"]["code"], "scan_running");

    let progress = next_of(&mut client, "adapter.scan").await;
    assert_eq!(progress["scan_id"], scan_id);
    assert_eq!(progress["adapter"], "a1");
    assert_eq!(progress["mode"], "current");
    let result = scan_result(&h).await;
    assert_eq!(result["state"], "completed", "{result}");
    assert_eq!(result["scan_id"], scan_id);
    let t = &result["transponders"][0];
    assert_eq!(t["origin"], "configured");
    assert_eq!(t["configured"], true);
    assert_eq!(t["locked"], true);
    assert_eq!(t["summary"], "474 MHz");
    assert_eq!(t["tune"]["system"], "dvbt");
    assert_eq!(t["services"].as_array().unwrap().len(), 3);
    assert_eq!(result["services_found"], 3);
    assert!(t["services"][0]["name"].is_string(), "{t}");
    // The streams kept running: the adapter is locked, no retune.
    let row = h.get("/api/v1/adapters/a1").await.body["data"].clone();
    assert_eq!(row["status"]["state"], "locked");
    assert_eq!(row["status"]["retunes"], 0);

    // Three streams read from a1: an interrupting scan needs "interrupt".
    let r = post_scan(&h, &h.admin, json!({ "mode": "nit" })).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "adapter_in_use");
    // Bad requests.
    let r = post_scan(&h, &h.admin, json!({ "mode": "list" })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.body["error"]["code"], "invalid_scan");
    let r = post_scan(&h, &h.admin, json!({ "mode": "sideways" })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters/nope/scan",
            None,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A list scan with interrupt: the adapter is scanning, then back on 474.
    let r = post_scan(
        &h,
        &h.admin,
        json!({ "mode": "list", "interrupt": true, "timeout_s": 3,
                "transponders": [{ "system": "dvbt", "frequency_mhz": 482 }] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    h.wait_for("/api/v1/adapters/a1", "scanning", |d| {
        d["status"]["state"] == "scanning"
    })
    .await;
    // Cancel it; the adapter tunes back.
    let r = h
        .call(
            &h.admin,
            Method::DELETE,
            "/api/v1/adapters/a1/scan",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["cancelled"], true);
    let result = scan_result(&h).await;
    assert_eq!(result["state"], "cancelled");
    let r = h
        .call(
            &h.admin,
            Method::DELETE,
            "/api/v1/adapters/a1/scan",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.body["error"]["code"], "scan_not_running");
    h.wait_for("/api/v1/adapters/a1", "locked again", |d| {
        d["status"]["state"] == "locked"
    })
    .await;
    let detail = h.get("/api/v1/adapters/a1").await.body["data"].clone();
    assert_eq!(detail["config"]["tune"]["frequency_mhz"], 474.0);

    // The full list scan.
    let r = post_scan(
        &h,
        &h.admin,
        json!({ "mode": "list", "interrupt": true, "timeout_s": 1,
                "transponders": [{ "system": "dvbt", "frequency_mhz": 482 }] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let result = scan_result(&h).await;
    assert_eq!(result["state"], "completed", "{result}");
    let t = &result["transponders"][0];
    assert_eq!(t["origin"], "list");
    assert_eq!(t["configured"], false);
    assert_eq!(t["locked"], true);
    assert_eq!(t["services"].as_array().unwrap().len(), 3);
    h.wait_for("/api/v1/adapters/a1", "locked again", |d| {
        d["status"]["state"] == "locked"
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_are_made_from_scan_results_preview_first() {
    let h = Harness::start("scan-streams").await;
    h.wait_for("/api/v1/adapters", "a1 locked", |d| {
        d[0]["status"]["state"] == "locked"
    })
    .await;
    let streams_uri = "/api/v1/adapters/a1/scan/streams";
    // No scan yet.
    let r = h
        .call(&h.admin, Method::POST, streams_uri, None, Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters/a1/scan",
            None,
            Some(json!({ "mode": "current", "timeout_s": 1 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let result = scan_result(&h).await;
    let services = result["transponders"][0]["services"].clone();
    let names: Vec<String> = services
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect();

    // Preview: nothing is written.
    let revision = h.revision().await;
    let body = json!({
        "services": [101, 103],
        "id_prefix": "tv-",
        "outputs": [{ "type": "udp", "id": "out-{pnr}-{index}", "address": "239.255.1.1",
                      "port": 5000 }],
        "port_step": 2,
    });
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            None,
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let preview = &r.body["data"];
    assert_eq!(preview["written"], false);
    assert!(preview["adapter_tune"].is_null());
    let made = preview["streams"].as_array().unwrap();
    assert_eq!(made.len(), 2);
    assert!(
        made[0]["id"].as_str().unwrap().starts_with("tv-"),
        "{made:?}"
    );
    assert_eq!(made[0]["name"], names[0].as_str());
    assert_eq!(
        made[0]["inputs"],
        json!([{ "type": "dvb", "id": "dvb", "adapter": "a1", "pnr": 101 }])
    );
    assert_eq!(made[0]["outputs"][0]["port"], 5000);
    assert_eq!(made[1]["outputs"][0]["port"], 5002);
    assert_eq!(made[1]["outputs"][0]["id"], "out-103-1");
    assert_eq!(h.revision().await, revision, "a preview writes nothing");
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            None,
            Some(json!({ "services": [999] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.body["error"]["code"], "unknown_service");

    // Writing needs the revision, and an admin.
    let mut write = body.clone();
    write["write"] = json!(true);
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            None,
            Some(write.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_REQUIRED, "{}", r.body);
    let r = h
        .call(
            &h.observer,
            Method::POST,
            streams_uri,
            Some(&revision),
            Some(write.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            Some(&revision),
            Some(write.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["written"], true);
    let new_revision = r.body["revision"].as_str().unwrap().to_owned();
    assert_ne!(new_revision, revision);
    let ids: Vec<String> = r.body["data"]["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();
    // The streams run and read from the adapter.
    for id in &ids {
        h.wait_for(
            &format!("/api/v1/streams/{id}/status"),
            "the new stream",
            |d| d["inputs"][0]["adapter"] == "a1",
        )
        .await;
    }
    // The same request again gets new ids (the old ones are taken now).
    let r = h
        .call(&h.admin, Method::POST, streams_uri, None, Some(body))
        .await;
    let again: Vec<String> = r.body["data"]["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        again,
        vec![format!("{}-2", ids[0]), format!("{}-2", ids[1])]
    );

    // A transponder other than the configured one needs apply_tune.
    let r = h
        .call(
            &h.admin,
            Method::POST,
            "/api/v1/adapters/a1/scan",
            None,
            Some(json!({ "mode": "list", "interrupt": true, "timeout_s": 1,
                         "transponders": [{ "system": "dvbt", "frequency_mhz": 482 }] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    scan_result(&h).await;
    let r = h
        .call(&h.admin, Method::POST, streams_uri, None, Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "no_transponder");
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            None,
            Some(json!({ "transponder": 0, "services": [102] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "other_transponder");
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            Some(&new_revision),
            Some(
                json!({ "transponder": 0, "services": [102], "apply_tune": true,
                         "id_prefix": "t2-", "write": true }),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["adapter_tune"]["frequency_mhz"], 482.0);
    // The adapter is retuned to the new transponder in the same change.
    h.wait_for("/api/v1/adapters/a1", "a1 on 482", |d| {
        d["config"]["tune"]["frequency_mhz"] == 482.0 && d["status"]["state"] == "locked"
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finished_scans_are_saved_listed_read_used_for_streams_and_deleted() {
    let h = Harness::start("scan-saved").await;
    h.wait_for("/api/v1/adapters", "a1 locked", |d| {
        d[0]["status"]["state"] == "locked"
    })
    .await;
    // Nothing saved yet.
    let r = h.get("/api/v1/scans").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"], json!([]));
    let r = h.get("/api/v1/scans/nope").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.body["error"]["code"], "saved_scan_not_found");

    let r = post_scan(&h, &h.admin, json!({ "mode": "current", "timeout_s": 1 })).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let result = scan_result(&h).await;
    assert_eq!(result["state"], "completed", "{result}");

    // The scan ended with services: it is saved, with its metadata.
    let list = h
        .wait_for("/api/v1/scans", "the saved scan", |d| {
            d.as_array().is_some_and(|l| !l.is_empty())
        })
        .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let meta = &list[0];
    let id = meta["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("a1-"), "{id}");
    assert!(id.ends_with('Z'), "{id}");
    assert_eq!(meta["adapter"], "a1");
    assert_eq!(meta["adapter_name"], "Fake mux");
    assert_eq!(meta["device"], "/dev/dvb/adapter0/frontend0");
    assert_eq!(meta["delivery_system"], "dvbt");
    assert_eq!(meta["mode"], "current");
    assert_eq!(meta["state"], "completed");
    assert_eq!(meta["services"], 3);
    assert_eq!(meta["transponders"], 1);
    assert_eq!(meta["frequency_min_mhz"], 474.0);
    assert!(meta["finished_ms"].as_u64().unwrap() >= meta["started_ms"].as_u64().unwrap());
    // The file is in the data directory, private to the owner.
    let file = h.dir.join("data/scans").join(format!("{id}.json"));
    assert!(file.is_file(), "{}", file.display());

    // The filter by adapter.
    let r = h.get("/api/v1/scans?adapter=a1").await;
    assert_eq!(r.body["data"].as_array().unwrap().len(), 1);
    let r = h.get("/api/v1/scans?adapter=off").await;
    assert_eq!(r.body["data"], json!([]));

    // The whole result, readable by an observer.
    let r = h
        .call(
            &h.observer,
            Method::GET,
            &format!("/api/v1/scans/{id}"),
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["meta"]["id"], id.as_str());
    assert_eq!(
        r.body["data"]["scan"]["transponders"][0]["services"],
        result["transponders"][0]["services"]
    );

    // Streams can be made from it, also when the adapter has no scan of its own any more.
    let streams_uri = "/api/v1/adapters/a1/scan/streams";
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            None,
            Some(json!({ "scan": id, "services": [101, 103], "id_prefix": "saved-" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["written"], false);
    let made = r.body["data"]["streams"].as_array().unwrap();
    assert_eq!(made.len(), 2);
    assert_eq!(
        made[0]["inputs"],
        json!([{ "type": "dvb", "id": "dvb", "adapter": "a1", "pnr": 101 }])
    );
    let r = h
        .call(
            &h.admin,
            Method::POST,
            streams_uri,
            None,
            Some(json!({ "scan": "nope" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.body["error"]["code"], "saved_scan_not_found");

    // Observers do not delete; operators and admins do, and it is gone.
    let uri = format!("/api/v1/scans/{id}");
    let r = h.call(&h.observer, Method::DELETE, &uri, None, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(file.is_file());
    let r = h.call(&h.admin, Method::DELETE, &uri, None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!file.exists());
    let r = h.call(&h.admin, Method::DELETE, &uri, None, None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(h.get("/api/v1/scans").await.body["data"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adapter_key_material_is_redacted_and_kept_on_replace() {
    const KEY: &str = "A1B2C3D4E5F6";
    let h = Harness::start("secrets").await;
    let rev = h.revision().await;
    let r = h
        .call(
            &h.admin,
            Method::PUT,
            "/api/v1/adapters/off",
            Some(&rev),
            Some(json!({
                "id": "off", "enabled": false, "adapter": 1,
                "tune": { "system": "dvbt", "frequency_mhz": 482 },
                "descramble": { "type": "biss", "key": KEY }
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Neither the REST detail nor the WebSocket detail shows the key, not even to an admin.
    for token in [&h.observer, &h.admin] {
        let r = h
            .call(token, Method::GET, "/api/v1/adapters/off", None, None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(r.body["data"]["config"]["descramble"]["key"], "***");
        assert!(!r.body.to_string().contains(KEY), "{}", r.body);
    }
    let mut client = h.ws(&h.observer).await;
    next_of(&mut client, "hello").await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["adapter:off"] }),
    )
    .await;
    let detail = next_of(&mut client, "adapter.detail").await;
    assert_eq!(detail["config"]["descramble"]["key"], "***");
    assert!(!detail.to_string().contains(KEY), "{detail}");

    // The redacted config sent back (with another change) keeps the stored key.
    let mut back = h.get("/api/v1/adapters/off").await.body["data"]["config"].clone();
    back["name"] = json!("Renamed");
    let rev = h.revision().await;
    let r = h
        .call(
            &h.admin,
            Method::PUT,
            "/api/v1/adapters/off",
            Some(&rev),
            Some(back),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file = std::fs::read_to_string(h.dir.join("gammity.json")).unwrap();
    assert!(file.contains(KEY), "the stored key was kept");
    assert!(file.contains("Renamed"));
    assert!(!file.contains("\"***\""));
}
