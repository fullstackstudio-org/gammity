//! The multiplex API (task 6.2g) against a real engine, config store and listener: the
//! read routes and their numbers, the roles, restart, the metrics, the configuration CRUD
//! with revisions and validation paths, and the WebSocket topics `multiplexes` and
//! `multiplex:<id>`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use gammity::engine::Engine;
use gammity_api::dto::ServerMessage;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::TaskTracker;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn stream(id: &str, name: &str, fixture_name: &str) -> Value {
    json!({
        "id": id, "name": name,
        "inputs": [{ "type": "file", "id": "f", "path": fixture(fixture_name) }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    })
}

/// A multiplex of the streams `a` and `b`.
fn mux(id: &str, tsid: u16, lcns: [u16; 2], ids: [u16; 2]) -> Value {
    json!({
        "id": id, "name": format!("Mux {id}"),
        "tsid": tsid, "onid": 8720, "network_id": 8720, "network_name": "Test Net",
        "bitrate_kbps": 8000,
        "services": [
            { "stream": "a", "service_id": ids[0], "lcn": lcns[0] },
            { "stream": "b", "service_id": ids[1], "lcn": lcns[1], "name": "Second" }
        ],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    })
}

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

struct Harness {
    dir: PathBuf,
    path: PathBuf,
    store: ConfigStore,
    app: axum::Router,
    addr: SocketAddr,
    cancel: CancellationToken,
    tokens: Tokens,
    _watcher: gammity_config::ConfigWatcher,
}

struct Reply {
    status: StatusCode,
    text: String,
    body: Value,
}

impl Harness {
    async fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-muxapi-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
        let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let config = json!({
            "version": 1,
            "users": [{ "name": "ann", "role": "admin", "password_hash": hash("pw-for-tests") }],
            "api_tokens": [
                { "name": "t-admin", "role": "admin", "token_hash": admin_hash },
                { "name": "t-operator", "role": "operator", "token_hash": operator_hash },
                { "name": "t-observer", "role": "observer", "token_hash": observer_hash },
            ],
            "streams": [
                stream("a", "Alpha", "h264_aac_spts.ts"),
                stream("b", "Bravo", "mpeg2_mp2_spts.ts"),
            ],
            "multiplexes": [mux("m1", 1001, [1, 2], [101, 102])],
        });
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        let store = ConfigStore::open(&path).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        let mut events = store.subscribe();
        engine.apply(store.config()).await;
        let cancel = CancellationToken::new();
        let (api, mut commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        engine
            .play()
            .sessions()
            .access()
            .set(Arc::new(gammity_api::PolicyDecider::new(store.clone())));
        api.start();
        let play =
            PlayState::new(engine.play().clone(), engine.view()).with_auth(api.auth().clone());
        let app = router_with_api(Roles::ALL, Some(play), Some(api));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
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
                    Some(command) = commands.recv() => match command {
                        ControlCommand::RestartStream { id, reply } => {
                            let _ = reply.send(engine.restart_stream(&id).await);
                        }
                        ControlCommand::RestartMux { id, reply } => {
                            let _ = reply.send(engine.restart_mux(&id).await);
                        }
                    },
                }
            }
            engine.shutdown().await;
        });
        let watcher = store.watch().expect("watch");
        Self {
            dir,
            path,
            store,
            app,
            addr,
            cancel,
            tokens: Tokens {
                admin,
                operator,
                observer,
            },
            _watcher: watcher,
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
        let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
            text,
        }
    }

    async fn get(&self, token: &str, uri: &str) -> Reply {
        self.call(token, Method::GET, uri, None, None).await
    }

    /// A change as the admin, based on the running revision.
    async fn admin(&self, method: Method, uri: &str, body: Option<Value>) -> Reply {
        let rev = self.revision();
        self.call(&self.tokens.admin, method, uri, Some(&rev), body)
            .await
    }

    fn revision(&self) -> String {
        self.store.revision().short().to_owned()
    }

    async fn wait_until(&self, what: &str, mut f: impl AsyncFnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if f(self).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    async fn status(&self, id: &str) -> Value {
        self.get(
            &self.tokens.observer,
            &format!("/api/v1/multiplexes/{id}/status"),
        )
        .await
        .body["data"]
            .clone()
    }

    async fn wait_onair(&self, id: &str) {
        self.wait_until(&format!("{id} on air"), async |h| {
            let s = h.status(id).await;
            s["summary"]["status"] == "onair"
                && s["services"]
                    .as_array()
                    .is_some_and(|l| !l.is_empty() && l.iter().all(|s| s["state"] == "running"))
        })
        .await;
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Opens `path` over TCP and returns the connection once the head and some body arrived.
async fn open_play(addr: SocketAddr, path: &str) -> (String, TcpStream) {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut buf = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut chunk = [0u8; 8192];
        let n = tokio::time::timeout(Duration::from_secs(20), tcp.read(&mut chunk))
            .await
            .expect("response in time")
            .unwrap();
        assert!(n > 0, "closed early: {}", String::from_utf8_lossy(&buf));
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            && buf.len() >= i + 4 + 188
        {
            break;
        }
        assert!(Instant::now() < deadline, "no body in time");
    }
    (String::from_utf8_lossy(&buf).into_owned(), tcp)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_routes_numbers_roles_restart_and_metrics() {
    let h = Harness::start("read").await;
    let t = &h.tokens;

    // The table, for any dashboard role.
    let r = h.get(&t.observer, "/api/v1/multiplexes").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let rows = r.body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "m1");
    assert_eq!(rows[0]["name"], "Mux m1");
    assert_eq!(rows[0]["tsid"], 1001);
    assert_eq!(rows[0]["services_total"], 2);
    assert_eq!(rows[0]["target_bitrate_bps"], 8_000_000);

    // Unknown ids are 404 on every read route.
    for path in ["", "/status", "/psi", "/pids", "/sessions"] {
        let r = h
            .get(&t.observer, &format!("/api/v1/multiplexes/nope{path}"))
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.text);
        assert_eq!(r.body["error"]["code"], "multiplex_not_found");
    }

    // The configuration of one multiplex.
    let r = h.get(&t.observer, "/api/v1/multiplexes/m1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["data"]["id"], "m1");
    assert_eq!(r.body["data"]["services"][1]["name"], "Second");
    assert_eq!(r.body["revision"], h.revision());

    // Numbers once it runs.
    h.wait_onair("m1").await;
    h.wait_until("rates", async |h| {
        let s = h.status("m1").await;
        s["summary"]["payload_bps"].as_u64().unwrap_or(0) > 0
            && s["summary"]["null_bps"].as_u64().unwrap_or(0) > 0
            && s["services"][0]["bitrate_bps"].as_u64().unwrap_or(0) > 0
            && s["services"][0]["stream_status"] == "onair"
            && s["summary"]["outputs_running"] == 1
            && s["si"]["sdt_services"] == 2
            && s["si"]["nit_version"].is_number()
    })
    .await;
    let s = h.status("m1").await;
    assert_eq!(s["summary"]["services_running"], 2);
    assert_eq!(s["summary"]["services_waiting"], 0);
    assert_eq!(s["summary"]["outputs_running"], 1);
    assert_eq!(s["delay_ms"], 250);
    assert_eq!(s["pids"]["mode"], "auto");
    assert_eq!(s["pids"]["block"], 16);
    let first = &s["services"][0];
    assert_eq!(first["service_id"], 101);
    assert_eq!(first["stream"], "a");
    assert_eq!(first["stream_name"], "Alpha");
    assert_eq!(first["stream_status"], "onair");
    assert_eq!(first["lcn"], 1);
    assert_eq!(first["pid_base"], 256);
    assert_eq!(first["pid_end"], 271);
    assert_eq!(s["services"][1]["name"], "Second");
    assert_eq!(s["services"][1]["pid_base"], 272);
    assert_eq!(s["outputs"][0]["kind"], "http_ts");
    assert_eq!(s["outputs"][0]["target"], "/play/m1");
    assert_eq!(s["outputs"][0]["state"], "running");
    assert!(s["counters"]["slots"].as_u64().unwrap() > 0);
    assert!(s["analyzer"]["onair"].as_bool().unwrap());
    // The file inputs loop, which shows as continuity errors of the source (like a stream).
    assert!(s["summary"]["cc_errors"].is_number());

    // The SI tree and PID table of the outgoing stream.
    let r = h.get(&t.observer, "/api/v1/multiplexes/m1/psi").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let tree = &r.body["data"]["tree"];
    assert_eq!(tree["pat"]["programs"].as_array().unwrap().len(), 2);
    assert_eq!(tree["pat"]["network_pid"], 16);
    let names: Vec<&str> = tree["sdt_actual"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(names.contains(&"Second"), "{names:?}");
    assert_eq!(tree["nit_actual"]["name"], "Test Net");
    let r = h.get(&t.observer, "/api/v1/multiplexes/m1/pids").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(
        !r.body["data"]["analyzer"]["pids"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // A play client is a session of the multiplex.
    let (head, tcp) = open_play(h.addr, "/play/m1").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    h.wait_until("session", async |h| {
        let r = h
            .get(&h.tokens.observer, "/api/v1/multiplexes/m1/sessions")
            .await;
        r.body["data"].as_array().is_some_and(|l| l.len() == 1)
    })
    .await;
    h.wait_until("session in the row", async |h| {
        let r = h.get(&h.tokens.observer, "/api/v1/multiplexes").await;
        r.body["data"][0]["sessions"] == 1
    })
    .await;
    drop(tcp);

    // Roles: observers only read, operators restart, only admins change the config.
    let restart = "/api/v1/multiplexes/m1/restart";
    let r = h.call(&t.observer, Method::POST, restart, None, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "forbidden_role");
    let rev = h.revision();
    for (method, uri) in [
        (Method::POST, "/api/v1/multiplexes"),
        (Method::PUT, "/api/v1/multiplexes/m1"),
        (Method::PATCH, "/api/v1/multiplexes/m1"),
        (Method::DELETE, "/api/v1/multiplexes/m1"),
    ] {
        let r = h
            .call(
                &t.operator,
                method.clone(),
                uri,
                Some(&rev),
                Some(json!({})),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "operator {method} {uri}");
        let r = h
            .call(
                &t.observer,
                method.clone(),
                uri,
                Some(&rev),
                Some(json!({})),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "observer {method} {uri}");
    }
    let r = h.call(&t.operator, Method::POST, restart, None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["data"]["restarted"], true);
    // The restart is counted and the multiplex keeps running.
    h.wait_until("restart counted", async |h| {
        h.status("m1").await["counters"]["planned_restarts"] == 1
    })
    .await;
    h.wait_onair("m1").await;
    let r = h
        .call(
            &t.admin,
            Method::POST,
            "/api/v1/multiplexes/nope/restart",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);

    // Prometheus.
    let r = h.get(&t.observer, "/metrics").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    for needle in [
        "gammity_mux_onair{mux=\"m1\"} 1",
        "gammity_mux_target_bitrate_bps{mux=\"m1\"} 8000000",
        "gammity_mux_null_fill_percent{mux=\"m1\"}",
        "gammity_mux_service_queue_time_seconds{mux=\"m1\",service=\"101\"}",
        "gammity_mux_service_late_packets_total{mux=\"m1\",service=\"102\"}",
        "gammity_mux_service_overflow_dropped_total{mux=\"m1\",service=\"101\"}",
        "gammity_mux_service_state{mux=\"m1\",service=\"101\",state=\"running\"} 1",
        "gammity_mux_output_status{mux=\"m1\",output=\"http\",state=\"running\"} 1",
    ] {
        assert!(r.text.contains(needle), "missing {needle} in:\n{}", r.text);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crud_with_revisions_validation_paths_and_live_apply() {
    let h = Harness::start("crud").await;
    let t = &h.tokens;
    let rev0 = h.revision();
    let new = mux("m2", 1002, [3, 4], [201, 202]);

    // No revision: 428. A stale one: 409 with the running revision.
    let r = h
        .call(
            &t.admin,
            Method::POST,
            "/api/v1/multiplexes",
            None,
            Some(new.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_REQUIRED, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "revision_required");
    let r = h
        .call(
            &t.admin,
            Method::POST,
            "/api/v1/multiplexes",
            Some("0000000000000000"),
            Some(new.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "revision_conflict");
    assert_eq!(r.body["revision"], rev0);

    // A body without an id gets one (see the id tests) and is then judged like any other: this one
    // misses its `tsid`. A list is a bad request.
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(json!({ "name": "x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    let r = h
        .admin(Method::POST, "/api/v1/multiplexes", Some(json!([1])))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);

    // Validation errors carry config paths and change nothing.
    let mut bad = new.clone();
    bad["services"][1]["stream"] = json!("missing");
    let r = h
        .admin(Method::POST, "/api/v1/multiplexes", Some(bad))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "config_invalid");
    let paths: Vec<&str> = r.body["error"]["details"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .collect();
    assert!(
        paths
            .iter()
            .any(|p| p.starts_with("multiplexes[1].services[1]")),
        "{paths:?}"
    );
    let mut clash = new.clone();
    clash["id"] = json!("a");
    let r = h
        .admin(Method::POST, "/api/v1/multiplexes", Some(clash))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(h.revision(), rev0);

    // Create.
    let r = h
        .admin(Method::POST, "/api/v1/multiplexes", Some(new.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["data"]["id"], "m2");
    let rev1 = r.body["revision"].as_str().unwrap().to_owned();
    assert_ne!(rev1, rev0);
    assert_eq!(rev1, h.revision());
    h.wait_until("m2 in the table", async |h| {
        let rows = h.get(&h.tokens.observer, "/api/v1/multiplexes").await.body["data"].clone();
        let ids: Vec<String> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_str().map(str::to_owned))
            .collect();
        // Appended to the list.
        ids == ["m1", "m2"]
    })
    .await;
    // It is applied live and runs; the other multiplex keeps running.
    h.wait_onair("m2").await;
    h.wait_onair("m1").await;
    // The file has it too.
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&h.path).unwrap()).unwrap();
    assert_eq!(file["multiplexes"].as_array().unwrap().len(), 2);
    assert_eq!(file["multiplexes"][1]["id"], "m2");

    // The same id again: 409. LCN clash inside the network: 422.
    let r = h
        .admin(Method::POST, "/api/v1/multiplexes", Some(new.clone()))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "multiplex_exists");
    let r = h
        .admin(
            Method::POST,
            "/api/v1/multiplexes",
            Some(mux("m3", 1003, [1, 5], [301, 302])),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "config_invalid");

    // Replace: same position, the id cannot change.
    let mut changed = new.clone();
    changed["name"] = json!("Renamed");
    let r = h
        .admin(Method::PUT, "/api/v1/multiplexes/m2", Some(changed.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = h.get(&t.observer, "/api/v1/multiplexes/m2").await;
    assert_eq!(r.body["data"]["name"], "Renamed");
    let mut other_id = changed.clone();
    other_id["id"] = json!("m9");
    let r = h
        .admin(Method::PUT, "/api/v1/multiplexes/m2", Some(other_id))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "id_mismatch");
    let r = h
        .admin(Method::PUT, "/api/v1/multiplexes/nope", Some(changed))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);

    // Patch: a merge patch; services are replaced as a list. A bitrate change restarts only
    // that multiplex.
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/multiplexes/m2",
            Some(json!({ "description": "second", "bitrate_kbps": 9000 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = h.get(&t.observer, "/api/v1/multiplexes/m2").await;
    assert_eq!(r.body["data"]["description"], "second");
    assert_eq!(r.body["data"]["bitrate_kbps"], 9000);
    h.wait_until("new bitrate", async |h| {
        h.status("m2").await["summary"]["target_bitrate_bps"] == 9_000_000
    })
    .await;
    let r = h
        .admin(
            Method::PATCH,
            "/api/v1/multiplexes/m2",
            Some(json!({ "services": [{ "stream": "a", "service_id": 201, "lcn": 3 }] })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    h.wait_until("one service", async |h| {
        h.status("m2").await["services"].as_array().map(Vec::len) == Some(1)
    })
    .await;
    assert_eq!(h.status("m1").await["summary"]["status"], "onair");

    // Enable and disable are operator actions that write `enabled`.
    let rev = h.revision();
    let r = h
        .call(
            &t.operator,
            Method::POST,
            "/api/v1/multiplexes/m2/disable",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    h.wait_until("off", async |h| {
        h.status("m2").await["summary"]["status"] == "off"
    })
    .await;
    let r = h
        .call(
            &t.operator,
            Method::POST,
            "/api/v1/multiplexes/m2/restart",
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.body["error"]["code"], "multiplex_disabled");
    let rev = h.revision();
    let r = h
        .call(
            &t.operator,
            Method::POST,
            "/api/v1/multiplexes/m2/enable",
            Some(&rev),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    h.wait_onair("m2").await;

    // Delete.
    let r = h
        .admin(Method::DELETE, "/api/v1/multiplexes/m2", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = h.get(&t.observer, "/api/v1/multiplexes/m2").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = h
        .admin(Method::DELETE, "/api/v1/multiplexes/m2", None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    h.wait_until("row gone", async |h| {
        h.get(&h.tokens.observer, "/api/v1/multiplexes").await.body["data"]
            .as_array()
            .is_some_and(|l| l.len() == 1)
    })
    .await;
    h.wait_onair("m1").await;
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(h: &Harness) -> Client {
    let mut request = format!("ws://{}/api/v1/ws", h.addr)
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", h.tokens.observer).parse().unwrap(),
    );
    let (client, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("connect");
    client
}

async fn send(client: &mut Client, value: &Value) {
    client
        .send(WsMessage::text(value.to_string()))
        .await
        .expect("send");
}

async fn next_message(client: &mut Client) -> ServerMessage {
    let message = tokio::time::timeout(Duration::from_secs(25), client.next())
        .await
        .expect("timed out waiting for a message")
        .expect("closed")
        .expect("error");
    match message {
        WsMessage::Text(text) => serde_json::from_str(text.as_str()).expect("server message"),
        other => panic!("unexpected frame {other:?}"),
    }
}

async fn next_until(
    client: &mut Client,
    mut accept: impl FnMut(&ServerMessage) -> bool,
) -> ServerMessage {
    loop {
        let m = next_message(client).await;
        if accept(&m) {
            return m;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websocket_snapshot_updates_detail_and_removal() {
    let h = Harness::start("ws").await;
    h.wait_onair("m1").await;
    let mut client = connect(&h).await;
    assert!(matches!(
        next_message(&mut client).await,
        ServerMessage::Hello(_)
    ));

    // Snapshot after subscribing, then an update every second.
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["multiplexes"] }),
    )
    .await;
    let ServerMessage::MuxesSnapshot(snapshot) = next_message(&mut client).await else {
        panic!("expected a snapshot");
    };
    assert_eq!(snapshot.multiplexes.len(), 1);
    assert_eq!(snapshot.multiplexes[0].id, "m1");
    let ServerMessage::MuxesUpdate(update) = next_until(
        &mut client,
        |m| matches!(m, ServerMessage::MuxesUpdate(u) if u.seq > snapshot.seq),
    )
    .await
    else {
        unreachable!()
    };
    assert!(update.removed.is_empty());
    assert!(update.order.is_none());

    // The detail topic: numbers every second, the PSI tree when it is known.
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["multiplex:m1", "multiplex:nope"] }),
    )
    .await;
    let (mut error, mut detail, mut psi) = (None, None, None);
    while error.is_none() || detail.is_none() || psi.is_none() {
        match next_message(&mut client).await {
            ServerMessage::Error(e) => error = Some(e),
            ServerMessage::MuxDetail(d) => detail = Some(d),
            ServerMessage::MuxPsi(p) => psi = Some(p),
            _ => {}
        }
    }
    assert_eq!(error.unwrap().code, "unknown_multiplex");
    let detail = detail.unwrap();
    assert_eq!(detail.multiplex, "m1");
    assert_eq!(detail.status.services.len(), 2);
    assert_eq!(detail.status.summary.id, "m1");
    let psi = psi.unwrap();
    assert_eq!(psi.multiplex, "m1");
    assert!(psi.tree.is_some());

    // A status change shows up as a changed row: disable, then delete.
    let r = h
        .admin(Method::POST, "/api/v1/multiplexes/m1/disable", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let ServerMessage::ConfigChanged(changed) = next_until(&mut client, |m| {
        matches!(m, ServerMessage::ConfigChanged(c) if c.multiplexes.contains(&"m1".to_owned()))
    })
    .await
    else {
        unreachable!()
    };
    assert!(changed.streams.is_empty());
    let changed = next_until(&mut client, |m| {
        matches!(m, ServerMessage::MuxesUpdate(u)
            if u.changed.iter().any(|r| r.id == "m1" && r.status == gammity_api::dto::MuxState::Off))
    })
    .await;
    assert!(matches!(changed, ServerMessage::MuxesUpdate(_)));
    let r = h
        .admin(Method::DELETE, "/api/v1/multiplexes/m1", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let ServerMessage::MuxesUpdate(gone) = next_until(
        &mut client,
        |m| matches!(m, ServerMessage::MuxesUpdate(u) if u.removed.contains(&"m1".to_owned())),
    )
    .await
    else {
        unreachable!()
    };
    assert_eq!(gone.order, Some(Vec::new()));
    // The detail topic of a removed multiplex ends with an error.
    let ServerMessage::Error(e) = next_until(
        &mut client,
        |m| matches!(m, ServerMessage::Error(e) if e.message.contains("removed")),
    )
    .await
    else {
        unreachable!()
    };
    assert_eq!(e.code, "unknown_multiplex");
}
