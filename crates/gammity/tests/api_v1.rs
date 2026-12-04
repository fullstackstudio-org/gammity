//! API v1 end to end: REST endpoints and the WebSocket message flow against a real engine,
//! config store and listener, plus the slow-client rules on a fake socket.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod test_auth;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::extract::ws::Message as AxumMessage;
use axum::http::{Method, Request, StatusCode};
use futures_util::{Sink, SinkExt, Stream, StreamExt, stream};
use gammity::engine::Engine;
use gammity_api::dto::ServerMessage;
use gammity_api::{
    ApiState, CloseReason, ControlCommand, LogBuffer, PlayState, Roles, WsLimits, router_with_api,
};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::{StreamId, TaskTracker};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::{CancellationToken, PollSender};
use tower::ServiceExt;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

fn stream_json(id: &str, name: &str, fixture_name: &str, extra: &str) -> String {
    format!(
        r#"{{ "id": "{id}", "name": "{name}", "tags": ["test"],
             "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
             "outputs": [{{ "type": "http_ts", "id": "http" }}] {extra} }}"#,
        fixture(fixture_name)
    )
}

fn config_text(streams: &[String]) -> String {
    format!(
        "{{ \"version\": 1, \"streams\": [{}] }}\n",
        streams.join(",\n")
    )
}

/// Headers that count as credentials for the harness (so it adds no token) but are none: an
/// unrelated cookie.
const NO_CREDENTIALS: [(&str, &str); 1] = [("cookie", "unrelated=1")];

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-api-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// A running gammity: store, engine loop (events and commands), stats hub and a listener.
struct Harness {
    dir: PathBuf,
    path: PathBuf,
    store: ConfigStore,
    api: ApiState,
    play: PlayState,
    app: axum::Router,
    addr: SocketAddr,
    cancel: CancellationToken,
    _watcher: gammity_config::ConfigWatcher,
}

impl Harness {
    async fn start(tag: &str, text: &str) -> Self {
        let dir = temp_dir(tag);
        let path = dir.join("gammity.json");
        std::fs::write(&path, test_auth::with_token(text)).expect("write config");
        let store = ConfigStore::open(&path).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        let mut events = store.subscribe();
        engine.apply(store.config()).await;
        let logs = LogBuffer::new(500);
        let cancel = CancellationToken::new();
        let (api, mut commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            logs,
            cancel.child_token(),
        );
        api.start();
        let play = PlayState::new(engine.play().clone(), engine.view());
        let app = router_with_api(Roles::ALL, Some(play.clone()), Some(api.clone()));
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
                    Some(ControlCommand::RestartStream { id, reply }) = commands.recv() => {
                        let _ = reply.send(engine.restart_stream(&id).await);
                    }
                }
            }
            engine.shutdown().await;
        });
        let watcher = store.watch().expect("watch");
        Self {
            dir,
            path,
            store,
            api,
            play,
            app,
            addr,
            cancel,
            _watcher: watcher,
        }
    }

    /// One request through the router, as if from `peer`.
    async fn call(&self, method: Method, uri: &str, peer: &str) -> (StatusCode, Value) {
        self.call_with(method, uri, Some(peer), &[]).await
    }

    /// One request with extra headers; without `peer` the request has no `ConnectInfo`.
    async fn call_with(
        &self,
        method: Method,
        uri: &str,
        peer: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        if test_auth::wants_token(uri, headers) {
            builder = builder.header("authorization", test_auth::BEARER);
        }
        let mut request = builder.body(Body::empty()).unwrap();
        if let Some(peer) = peer {
            let peer: SocketAddr = if peer.contains(':') {
                format!("[{peer}]:50000").parse().unwrap()
            } else {
                format!("{peer}:50000").parse().unwrap()
            };
            request.extensions_mut().insert(ConnectInfo(peer));
        }
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.call(Method::GET, uri, "127.0.0.1").await
    }

    async fn rows(&self) -> Vec<Value> {
        let (status, body) = self.get("/api/v1/streams").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"].as_array().cloned().unwrap_or_default()
    }

    async fn wait_until(&self, what: &str, mut f: impl AsyncFnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if f(self).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    fn write_config(&self, text: &str) {
        std::fs::write(&self.path, test_auth::with_token(text)).expect("write config");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no row {id}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rest_endpoints_describe_streams_config_and_system() {
    let disabled = stream_json("off", "Uit", "h264_aac_spts.ts", r#", "enabled": false"#);
    let secret_stream = r#"{ "id": "net", "inputs": [{ "type": "http", "id": "h",
              "url": "http://user:pw@127.0.0.1:9/x.ts?token=abc",
              "headers": { "Authorization": "Bearer topsecret" } }] }"#
        .to_owned();
    let text = config_text(&[
        stream_json("a", "Eerste", "h264_aac_spts.ts", ""),
        stream_json("b", "Tweede", "mpeg2_mp2_spts.ts", ""),
        disabled,
        secret_stream,
    ]);
    let h = Harness::start("rest", &text).await;

    // Health and the envelope.
    let (status, body) = h.get("/api/v1/health").await;
    assert_eq!((status, &body), (StatusCode::OK, &json!({ "ok": true })));
    let (status, body) = h.get("/api/v1/streams").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(
        body["revision"].as_str().unwrap(),
        h.store.revision().short()
    );

    // The streams come on air; the disabled one is off; the broken one is an error.
    h.wait_until("streams on air", async |h| {
        let rows = h.rows().await;
        row(&rows, "a")["status"] == "onair" && row(&rows, "b")["status"] == "onair"
    })
    .await;
    let rows = h.rows().await;
    assert_eq!(rows.len(), 4);
    assert_eq!(row(&rows, "off")["status"], "off");
    assert_eq!(row(&rows, "a")["name"], "Eerste");
    assert_eq!(row(&rows, "a")["active_input"]["id"], "f");
    assert_eq!(row(&rows, "a")["active_input"]["kind"], "file");
    assert!(row(&rows, "a")["bitrate_bps"].as_u64().unwrap() > 0);
    assert_eq!(row(&rows, "net")["name"], "net");

    // Stream detail: inputs, outputs, per-PID table and PSI model.
    let (status, body) = h.get("/api/v1/streams/b/status").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["inputs"][0]["active"], true);
    assert_eq!(data["inputs"][0]["signal"], true);
    assert_eq!(data["outputs"][0]["id"], "http");
    assert_eq!(data["outputs"][0]["target"], "/play/b");
    assert_eq!(data["outputs"][0]["state"], "running");
    let pids = data["output_analyzer"]["pids"].as_array().unwrap();
    let labels: Vec<&str> = pids.iter().map(|p| p["label"].as_str().unwrap()).collect();
    assert!(labels.contains(&"PAT"), "{labels:?}");
    assert!(
        labels.iter().any(|l| l.starts_with("MPEG-2 video")),
        "{labels:?}"
    );
    assert!(labels.contains(&"MPEG audio (nld)"), "{labels:?}");
    let program = &data["output_analyzer"]["psi"]["programs"][0];
    assert_eq!(program["program_number"], 0x0102);
    assert_eq!(program["pmt_pid"], 0x0200);
    assert_eq!(program["streams"].as_array().unwrap().len(), 2);
    assert!(data["inputs"][0]["analyzer"]["pids"].is_array());

    let (status, body) = h.get("/api/v1/streams/nope/status").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "stream_not_found");

    // The config: secrets are redacted, the schema is served.
    let (status, body) = h.get("/api/v1/config").await;
    assert_eq!(status, StatusCode::OK);
    let text = body.to_string();
    assert!(!text.contains("topsecret"), "{text}");
    assert!(!text.contains("pw@"), "{text}");
    assert_eq!(body["data"]["status"]["valid"], true);
    assert_eq!(body["data"]["config"]["streams"][3]["id"], "net");
    let (status, body) = h.get("/api/v1/config/schema").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["data"]["$defs"].is_object() || body["data"]["definitions"].is_object());

    // System numbers.
    let (status, body) = h.get("/api/v1/system").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(body["data"]["ffmpeg"].is_boolean());
    assert_eq!(body["data"]["stats"]["streams_total"], 4);
    assert!(body["data"]["cpu_cores"].as_u64().unwrap() >= 1);
    // The data directory may not exist yet; the disk is that of its nearest existing parent.
    let disk = &body["data"]["data_dir_disk"];
    assert!(
        disk["path"].as_str().is_some_and(|p| !p.is_empty()),
        "{disk}"
    );
    assert!(disk["total_bytes"].as_u64().unwrap() > 0, "{disk}");
    assert!(disk["free_bytes"].as_u64().unwrap() <= disk["total_bytes"].as_u64().unwrap());

    // Logs come from the ring buffer, newest last, filtered.
    h.api.logs().push(
        gammity_api::dto::LogLevel::Info,
        "t",
        Some("a".into()),
        "eerste".into(),
    );
    h.api.logs().push(
        gammity_api::dto::LogLevel::Error,
        "t",
        Some("b".into()),
        "tweede".into(),
    );
    let (_, body) = h.get("/api/v1/logs?limit=10").await;
    let lines = body["data"].as_array().unwrap();
    assert_eq!(lines.last().unwrap()["message"], "tweede");
    let (_, body) = h.get("/api/v1/logs?stream=a").await;
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
    let (_, body) = h.get("/api/v1/logs?level=error").await;
    assert_eq!(body["data"].as_array().unwrap().len(), 1);

    // Unknown API paths use the error envelope.
    let (status, body) = h.get("/api/v1/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_sessions_and_reload() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("ctl", &text).await;
    h.wait_until("on air", async |h| {
        row(&h.rows().await, "a")["status"] == "onair"
    })
    .await;

    // Restart: the stream task starts again; a disabled or unknown stream is refused.
    let starts = |h: &Harness| {
        h.api
            .runtime()
            .supervised(&StreamId::new("a"))
            .unwrap()
            .stats
            .starts
            .get()
    };
    let before = starts(&h);
    let (status, body) = h
        .call(Method::POST, "/api/v1/streams/a/restart", "127.0.0.1")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["restarted"], true);
    h.wait_until("stream task restarted", async |h| starts(h) > before)
        .await;
    let (status, _) = h
        .call(Method::POST, "/api/v1/streams/zzz/restart", "127.0.0.1")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Sessions: a play client shows up and can be closed.
    let play_url = format!("http://{}/play/a", h.addr);
    let mut client = tokio::net::TcpStream::connect(h.addr).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut client,
        format!("GET /play/a HTTP/1.1\r\nHost: {}\r\n\r\n", h.addr).as_bytes(),
    )
    .await
    .unwrap();
    let _ = play_url;
    h.wait_until("session listed", async |h| {
        let (_, body) = h.get("/api/v1/sessions").await;
        !body["data"].as_array().unwrap().is_empty()
    })
    .await;
    let (_, body) = h.get("/api/v1/sessions").await;
    let session = &body["data"][0];
    assert_eq!(session["stream"], "a");
    assert_eq!(session["output"], "http");
    let sid = session["id"].as_u64().unwrap();
    let (status, _) = h
        .call(
            Method::DELETE,
            &format!("/api/v1/sessions/{sid}"),
            "127.0.0.1",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    h.wait_until("session closed", async |h| {
        let (_, body) = h.get("/api/v1/sessions").await;
        body["data"].as_array().unwrap().is_empty()
    })
    .await;
    let (status, _) = h
        .call(Method::DELETE, "/api/v1/sessions/99999", "127.0.0.1")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    drop(client);

    // Reload: an unchanged file is a no-op, an edit is applied, a broken file is a 422.
    let (status, body) = h
        .call(Method::POST, "/api/v1/config/reload", "127.0.0.1")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["result"], "unchanged");
    h.write_config(&config_text(&[
        stream_json("a", "A", "h264_aac_spts.ts", ""),
        stream_json("b", "B", "mpeg2_mp2_spts.ts", ""),
    ]));
    let (status, body) = h
        .call(Method::POST, "/api/v1/config/reload", "127.0.0.1")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["result"], "changed");
    assert_eq!(body["data"]["streams"], json!(["b"]));
    h.write_config("{ \"version\": 1, \"streams\": [ { \"id\": ");
    let (status, body) = h
        .call(Method::POST, "/api/v1/config/reload", "127.0.0.1")
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["code"], "config_invalid");
    assert!(!body["error"]["details"].as_array().unwrap().is_empty());
    let (_, body) = h.get("/api/v1/config").await;
    assert_eq!(body["data"]["status"]["valid"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_users_only_loopback_may_use_the_api() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("guard", &text).await;
    let (status, body) = h.call(Method::GET, "/api/v1/streams", "192.0.2.10").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
    // The UI is held back as well, the health check is not.
    let (status, _) = h.call(Method::GET, "/", "192.0.2.10").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = h.call(Method::GET, "/api/v1/health", "192.0.2.10").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = h.call(Method::GET, "/api/v1/streams", "::1").await;
    assert_eq!(status, StatusCode::OK);
    // There is no anonymous administrator any more: localhost needs credentials too.
    let (status, body) = h
        .call_with(Method::GET, "/api/v1/streams", Some("::1"), &NO_CREDENTIALS)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let (status, body) = h
        .call_with(
            Method::GET,
            "/api/v1/auth/me",
            Some("127.0.0.1"),
            &NO_CREDENTIALS,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    // A request without a known peer is denied, not let through.
    let (status, body) = h.call_with(Method::GET, "/api/v1/streams", None, &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
    // Only the exact health path skips the guard.
    let (status, _) = h
        .call(Method::GET, "/api/v1/streams/health", "192.0.2.10")
        .await;
    assert_ne!(status, StatusCode::OK);
}

/// With users configured the API is open to the network but needs a login (task 3.4); the
/// detailed matrix lives in `tests/auth.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_users_the_api_needs_a_login_from_any_address() {
    let text = r#"{ "version": 1,
        "users": [{ "name": "admin", "role": "admin",
          "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$d0ZwXkR2fwK3m8bHB6UJxg$DxdZ98jucdLps3iiwYEbI8dfqu3rYpg/94DrKVP2D5M" }],
        "streams": [] }"#;
    let h = Harness::start("guard-users", text).await;
    assert!(!h.store.config().users.is_empty());
    for peer in ["192.0.2.10", "127.0.0.1"] {
        for uri in ["/api/v1/streams", "/api/v1/config", "/api/v1/logs"] {
            let (status, body) = h
                .call_with(Method::GET, uri, Some(peer), &NO_CREDENTIALS)
                .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{peer} {uri}: {body}");
            assert_eq!(body["error"]["code"], "unauthorized", "{uri}");
        }
    }
    // The login page (the SPA) is served to everyone.
    let (status, _) = h.call(Method::GET, "/", "192.0.2.10").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = h
        .call_with(
            Method::POST,
            "/api/v1/config/reload",
            Some("192.0.2.10"),
            &NO_CREDENTIALS,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// DNS rebinding: a page on `evil.example` that resolves to 127.0.0.1 reaches the API from a
/// loopback peer, but with its own name in `Host`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreign_host_is_refused_against_dns_rebinding() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("host", &text).await;
    for host in ["evil.example", "evil.example:8000", "10.0.0.5:8000"] {
        for uri in ["/api/v1/config", "/api/v1/streams", "/"] {
            let (status, body) = h
                .call_with(Method::GET, uri, Some("127.0.0.1"), &[("host", host)])
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host} {uri}: {body}");
            assert_eq!(body["error"]["code"], "forbidden_host", "{host} {uri}");
        }
    }
    for host in [
        "localhost:8000",
        "localhost",
        "LOCALHOST.:8000",
        "127.0.0.1:8000",
        "127.1.2.3",
        "[::1]:8000",
    ] {
        let (status, body) = h
            .call_with(
                Method::GET,
                "/api/v1/config",
                Some("127.0.0.1"),
                &[("host", host)],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{host}: {body}");
    }
    // Play routes serve players and are not subject to the Host check.
    let (status, _) = h
        .call_with(
            Method::HEAD,
            "/play/a",
            Some("127.0.0.1"),
            &[("host", "evil.example")],
        )
        .await;
    assert_ne!(status, StatusCode::FORBIDDEN);

    // The WebSocket upgrade over a real connection: refused with a foreign Host...
    let mut request = format!("ws://{}/api/v1/ws", h.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("host", "evil.example".parse().unwrap());
    let err = tokio_tungstenite::connect_async(request).await.unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        other => panic!("expected an HTTP 403, got {other:?}"),
    }
    // ...and accepted with a loopback name and port.
    let mut request = format!("ws://{}/api/v1/ws", h.addr)
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "host",
        format!("localhost:{}", h.addr.port()).parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("authorization", test_auth::BEARER.parse().unwrap());
    let (mut client, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert!(matches!(
        next_message(&mut client).await,
        ServerMessage::Hello(_)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_envelopes_carry_the_short_revision() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("revision", &text).await;
    let full = h.store.revision();
    assert_eq!(full.as_str().len(), 64);
    let (status, body) = h.get("/api/v1/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["revision"], full.short());
    assert_eq!(body["revision"].as_str().unwrap().len(), 16);
    assert_eq!(body["data"]["status"]["revision"], full.short());
    // If-Match keeps working with the short form the API hands out.
    assert!(full.matches(body["revision"].as_str().unwrap()));
}

impl Harness {
    /// A POST with a JSON body from loopback.
    async fn post_json(&self, uri: &str, body: &Value) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", test_auth::BEARER)
            .body(Body::from(body.to_string()))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
        ));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_input_selection_and_back_to_automatic() {
    // Two inputs with different PID layouts; the second has priority 2 by position.
    let text = config_text(&[format!(
        r#"{{ "id": "r", "inputs": [
              {{ "type": "file", "id": "main", "path": "{}" }},
              {{ "type": "file", "id": "spare", "path": "{}" }} ],
             "backup": {{ "return_after_s": 1 }},
             "outputs": [{{ "type": "http_ts", "id": "http" }}] }}"#,
        fixture("h264_aac_spts.ts"),
        fixture("mpeg2_mp2_spts.ts")
    )]);
    let h = Harness::start("select", &text).await;
    let mut ws = connect(h.addr).await;
    send(
        &mut ws,
        &json!({ "type": "subscribe", "topics": ["streams"] }),
    )
    .await;

    let status = async |h: &Harness| h.get("/api/v1/streams/r/status").await.1["data"].clone();
    h.wait_until("main on air", async |h| {
        let s = status(h).await;
        s["backup"]["on_air"] == "main" && s["summary"]["status"] == "onair"
    })
    .await;
    let s = status(&h).await;
    assert_eq!(s["inputs"][0]["priority"], 1);
    assert_eq!(s["inputs"][1]["priority"], 2);
    assert_eq!(s["inputs"][0]["health"], "healthy");
    // Cold standby: the spare does not run while the main input is healthy.
    assert_eq!(s["inputs"][1]["running"], false);
    assert_eq!(s["backup"]["automatic"], true);
    assert_eq!(s["backup"]["mode"], "active");

    // Unknown input and malformed bodies are refused.
    let (code, _) = h
        .post_json("/api/v1/streams/r/input", &json!({ "input": "nope" }))
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _) = h
        .post_json(
            "/api/v1/streams/r/input",
            &json!({ "input": "spare", "auto": true }),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, _) = h
        .post_json("/api/v1/streams/missing/input", &json!({ "input": "x" }))
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    // Manual switch to the spare.
    let (code, body) = h
        .post_json("/api/v1/streams/r/input", &json!({ "input": "spare" }))
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["automatic"], false);
    h.wait_until("spare on air", async |h| {
        let s = status(h).await;
        s["backup"]["on_air"] == "spare" && s["inputs"][1]["active"] == true
    })
    .await;
    let s = status(&h).await;
    assert_eq!(s["backup"]["manual"], "spare");
    assert_eq!(s["backup"]["automatic"], false);
    assert_eq!(s["backup"]["last_switch"]["to"], "spare");
    assert_eq!(s["backup"]["last_switch"]["reason"], "manual switch");
    let event = next_until(
        &mut ws,
        // The switch to the main input at startup may still be queued on a fast machine,
        // so wait for the manual switch itself.
        |m| {
            matches!(m, ServerMessage::StreamEvent(e)
                if e.kind == "input_switch" && e.input.as_deref() == Some("spare"))
        },
    )
    .await;
    let ServerMessage::StreamEvent(event) = event else {
        unreachable!()
    };
    assert_eq!(event.stream, "r");
    assert_eq!(event.from.as_deref(), Some("main"));
    // The output stays on air on the other PID layout.
    h.wait_until("on air from the spare", async |h| {
        status(h).await["summary"]["status"] == "onair"
    })
    .await;

    // Back to automatic: the higher priority input returns after return_after_s.
    let (code, body) = h
        .post_json("/api/v1/streams/r/input", &json!({ "auto": true }))
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    h.wait_until("main back on air", async |h| {
        let s = status(h).await;
        s["backup"]["on_air"] == "main" && s["backup"]["automatic"] == true
    })
    .await;
    assert_eq!(status(&h).await["backup"]["last_switch"]["to"], "main");
}

// ---- WebSocket -------------------------------------------------------------------------

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(addr: SocketAddr) -> Client {
    let mut request = format!("ws://{addr}/api/v1/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", test_auth::BEARER.parse().unwrap());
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

/// The next server message, parsed with the API's own type.
async fn next_message(client: &mut Client) -> ServerMessage {
    let message = tokio::time::timeout(Duration::from_secs(20), client.next())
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
async fn websocket_flow_snapshot_updates_and_config_events() {
    let text = config_text(&[
        stream_json("a", "Eerste", "h264_aac_spts.ts", ""),
        stream_json("b", "Tweede", "mpeg2_mp2_spts.ts", ""),
    ]);
    let h = Harness::start("ws", &text).await;
    let mut client = connect(h.addr).await;

    let ServerMessage::Hello(hello) = next_message(&mut client).await else {
        panic!("expected hello first");
    };
    assert_eq!(hello.version, env!("CARGO_PKG_VERSION"));
    assert!(hello.config.valid);
    assert_eq!(hello.revision, h.store.revision().short());

    // Subscribe: a snapshot of all streams, the log backlog and system numbers follow.
    h.api.logs().push(
        gammity_api::dto::LogLevel::Info,
        "t",
        None,
        "before subscribing".into(),
    );
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["streams", "system", "logs"] }),
    )
    .await;
    let ServerMessage::StreamsSnapshot(snapshot) = next_message(&mut client).await else {
        panic!("expected a snapshot");
    };
    assert_eq!(snapshot.streams.len(), 2);
    assert_eq!(snapshot.streams[0].id, "a");
    assert!(snapshot.streams[0].spark.is_some());
    let ServerMessage::SystemStats(stats) = next_message(&mut client).await else {
        panic!("expected system stats");
    };
    assert_eq!(stats.streams_total, 2);
    let ServerMessage::Log(backlog) = next_message(&mut client).await else {
        panic!("expected the log backlog");
    };
    assert!(backlog.backlog);
    assert!(
        backlog
            .lines
            .iter()
            .any(|l| l.message == "before subscribing")
    );

    // Once a second: streams.update (also while nothing changed) and system.stats.
    let mut last_seq = snapshot.seq;
    let mut updates = 0;
    let mut saw_system = false;
    while updates < 2 || !saw_system {
        match next_message(&mut client).await {
            ServerMessage::StreamsUpdate(u) => {
                assert!(u.seq > last_seq, "sequence must increase");
                last_seq = u.seq;
                updates += 1;
            }
            ServerMessage::SystemStats(_) => saw_system = true,
            _ => {}
        }
    }

    // Log lines arrive in batches.
    h.api.logs().push(
        gammity_api::dto::LogLevel::Warn,
        "t",
        Some("a".into()),
        "live regel".into(),
    );
    let ServerMessage::Log(batch) = next_until(
        &mut client,
        |m| matches!(m, ServerMessage::Log(b) if !b.backlog),
    )
    .await
    else {
        unreachable!();
    };
    assert_eq!(batch.lines[0].message, "live regel");
    assert_eq!(batch.dropped, 0);

    // Edit the stream list in the file: the change shows up within two seconds, no refresh.
    let started = Instant::now();
    h.write_config(&config_text(&[
        stream_json("a", "Hernoemd", "h264_aac_spts.ts", ""),
        stream_json("c", "Nieuw", "hevc_ac3_spts.ts", ""),
    ]));
    let mut changed_event = false;
    let mut renamed = false;
    let mut added = false;
    let mut removed = false;
    while !(changed_event && renamed && added && removed) {
        match next_message(&mut client).await {
            ServerMessage::ConfigChanged(c) => {
                changed_event = true;
                assert_eq!(c.source, "file");
                assert!(c.streams.contains(&"c".to_owned()), "{c:?}");
            }
            ServerMessage::StreamsUpdate(u) => {
                renamed |= u
                    .changed
                    .iter()
                    .any(|r| r.id == "a" && r.name == "Hernoemd");
                added |= u.changed.iter().any(|r| r.id == "c");
                removed |= u.removed.contains(&"b".to_owned());
            }
            _ => {}
        }
    }
    let elapsed = started.elapsed();
    eprintln!("config edit visible over the websocket after {elapsed:?}");
    // The edit must arrive by itself (no refresh); the bound is generous for loaded machines.
    assert!(
        elapsed < Duration::from_secs(20),
        "the edit took {elapsed:?} to show up"
    );

    // A broken file produces config.invalid with the problems; the running state stays.
    h.write_config("{ \"version\": 1, \"streams\": [ ");
    let ServerMessage::ConfigInvalid(invalid) = next_until(&mut client, |m| {
        matches!(m, ServerMessage::ConfigInvalid(_))
    })
    .await
    else {
        unreachable!();
    };
    assert!(!invalid.problems.is_empty());

    // Protocol errors do not close the connection.
    client.send(WsMessage::text("{ nonsense")).await.unwrap();
    let ServerMessage::Error(e) =
        next_until(&mut client, |m| matches!(m, ServerMessage::Error(_))).await
    else {
        unreachable!();
    };
    assert_eq!(e.code, "bad_message");
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["bogus"] }),
    )
    .await;
    let ServerMessage::Error(e) =
        next_until(&mut client, |m| matches!(m, ServerMessage::Error(_))).await
    else {
        unreachable!();
    };
    assert_eq!(e.code, "unknown_topic");
    send(&mut client, &json!({ "type": "ping" })).await;
    next_until(&mut client, |m| matches!(m, ServerMessage::Pong)).await;
    send(
        &mut client,
        &json!({ "type": "unsubscribe", "topics": ["streams", "system", "logs"] }),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_endpoint_returns_closed_minutes_and_a_tick_follows_over_the_websocket() {
    let text = config_text(&[stream_json("a", "Eerste", "h264_aac_spts.ts", "")]);
    let h = Harness::start("history", &text).await;

    // Nothing has closed yet.
    let (status, body) = h.get("/api/v1/history").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["interval_s"], 60);
    assert!(body["data"]["buckets"].as_array().unwrap().is_empty());

    let mut client = connect(h.addr).await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["history", "sessions"] }),
    )
    .await;
    // Topics are applied in order, so the sessions snapshot proves the history subscription
    // is registered (a tick sent earlier would be lost). Then close a minute by hand (the
    // hub closes a bucket every 60 samples; no need to wait a real minute).
    next_until(&mut client, |m| {
        matches!(m, ServerMessage::SessionsSnapshot(_))
    })
    .await;
    for _ in 0..60 {
        h.api.hub().collect_now();
    }
    let ServerMessage::HistoryTick(bucket) =
        next_until(&mut client, |m| matches!(m, ServerMessage::HistoryTick(_))).await
    else {
        unreachable!();
    };
    assert_eq!(bucket.seconds, 60);
    assert!(bucket.ts_ms > 0);

    let (status, body) = h.get("/api/v1/history?minutes=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let buckets = body["data"]["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 1);
    // A clean stream has no row.
    assert!(buckets[0]["streams"].as_object().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_checks_the_origin() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("origin", &text).await;
    let attempt = |origin: &'static str| async move {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://{}/api/v1/ws", h.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        request
            .headers_mut()
            .insert("authorization", test_auth::BEARER.parse().unwrap());
        tokio_tungstenite::connect_async(request).await
    };
    assert!(attempt("https://evil.example").await.is_err());
    assert!(attempt("http://localhost:5173").await.is_ok());
}

// ---- slow clients ----------------------------------------------------------------------

/// A socket whose reading side is the test's script and whose writing side is a bounded
/// channel the test may or may not read from (the "browser").
struct FakeSocket {
    incoming: Pin<Box<dyn Stream<Item = Result<AxumMessage, Infallible>> + Send>>,
    out: PollSender<AxumMessage>,
}

impl Stream for FakeSocket {
    type Item = Result<AxumMessage, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.incoming.as_mut().poll_next(cx)
    }
}

impl Sink<AxumMessage> for FakeSocket {
    type Error = Infallible;
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        // A closed receiver ends the writer; here it simply never completes.
        match self.out.poll_reserve(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(_)) => Poll::Pending,
            Poll::Pending => Poll::Pending,
        }
    }
    fn start_send(mut self: Pin<&mut Self>, item: AxumMessage) -> Result<(), Infallible> {
        let _ = self.out.send_item(item);
        Ok(())
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.out.close();
        Poll::Ready(Ok(()))
    }
}

fn fake_socket(script: Vec<Value>) -> (FakeSocket, mpsc::Receiver<AxumMessage>) {
    let (tx, rx) = mpsc::channel(1);
    let messages: Vec<Result<AxumMessage, Infallible>> = script
        .into_iter()
        .map(|v| Ok(AxumMessage::Text(v.to_string().into())))
        .collect();
    let socket = FakeSocket {
        incoming: Box::pin(stream::iter(messages).chain(stream::pending())),
        out: PollSender::new(tx),
    };
    (socket, rx)
}

/// An `ApiState` without streams, with tight WebSocket limits.
async fn bare_api(dir_tag: &str, limits: WsLimits) -> (ApiState, PathBuf, CancellationToken) {
    let dir = temp_dir(dir_tag);
    let path = dir.join("gammity.json");
    std::fs::write(&path, "{ \"version\": 1 }\n").unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let engine = Engine::new(store.boot_settings(), TaskTracker::new());
    let cancel = CancellationToken::new();
    let (api, _commands) = ApiState::new(
        engine.runtime().clone(),
        store,
        LogBuffer::new(100),
        cancel.clone(),
    );
    (api.with_ws_limits(limits), dir, cancel)
}

fn tight_limits() -> WsLimits {
    WsLimits {
        queue_len: 4,
        stall_limit: Duration::from_millis(300),
        write_timeout: Duration::from_secs(60),
        log_flush: Duration::from_millis(10),
        max_pending_logs: 20,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_does_not_read_is_disconnected_when_its_queue_stays_full() {
    let (api, dir, cancel) = bare_api("slow", tight_limits()).await;
    // Subscribed to logs, never reads.
    let (socket, _rx_kept_unread) =
        fake_socket(vec![json!({ "type": "subscribe", "topics": ["logs"] })]);
    let connection = tokio::spawn({
        let api = api.clone();
        let cancel = cancel.clone();
        async move { gammity_api::ws::run_connection(socket, &api, tight_limits(), cancel).await }
    });
    // A busy logger; it must never be held up by the stuck client.
    let logger = tokio::spawn({
        let logs = api.logs().clone();
        async move {
            let started = Instant::now();
            for i in 0..400 {
                logs.push(
                    gammity_api::dto::LogLevel::Info,
                    "t",
                    None,
                    format!("regel {i}"),
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            started.elapsed()
        }
    });
    let reason = tokio::time::timeout(Duration::from_secs(30), connection)
        .await
        .expect("the connection must end")
        .unwrap();
    assert_eq!(reason, CloseReason::SlowClient);
    // The logger ran at its own pace (400 x 5 ms), not blocked by the dead client.
    assert!(logger.await.unwrap() < Duration::from_secs(30));
    cancel.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_client_that_catches_up_gets_a_snapshot_and_counted_log_drops() {
    let limits = WsLimits {
        stall_limit: Duration::from_secs(30),
        ..tight_limits()
    };
    let (api, dir, cancel) = bare_api("catchup", limits).await;
    let (socket, mut rx) = fake_socket(vec![
        json!({ "type": "subscribe", "topics": ["streams", "logs"] }),
    ]);
    let connection = tokio::spawn({
        let api = api.clone();
        let cancel = cancel.clone();
        async move { gammity_api::ws::run_connection(socket, &api, limits, cancel).await }
    });
    // Do not read yet; produce more than the queue and the log batch can hold.
    for tick in 0..6 {
        api.hub().collect_now();
        for i in 0..60 {
            api.logs().push(
                gammity_api::dto::LogLevel::Info,
                "t",
                None,
                format!("tick {tick} regel {i}"),
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Now read everything that comes, while the hub keeps ticking.
    let mut types: Vec<String> = Vec::new();
    let mut dropped = 0;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut snapshots = 0;
    while Instant::now() < deadline && snapshots < 2 {
        api.hub().collect_now();
        while let Ok(Some(message)) =
            tokio::time::timeout(Duration::from_millis(150), rx.recv()).await
        {
            let AxumMessage::Text(text) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            let kind = value["type"].as_str().unwrap().to_owned();
            if kind == "streams.snapshot" {
                snapshots += 1;
            }
            if kind == "log" {
                dropped += value["dropped"].as_u64().unwrap();
            }
            types.push(kind);
        }
    }
    assert!(
        snapshots >= 2,
        "after dropped updates the client must be resynced with a snapshot: {types:?}"
    );
    assert!(dropped > 0, "dropped log lines must be counted: {types:?}");
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), connection).await;
    let _ = std::fs::remove_dir_all(dir);
}

/// Opens a play client with the given request headers and keeps reading its body in the
/// background (the connection stays open until the returned task is aborted).
async fn open_play_client(
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_topic_streams_added_updated_and_removed() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("sessions-ws", &text).await;
    h.wait_until("on air", async |h| {
        row(&h.rows().await, "a")["status"] == "onair"
    })
    .await;
    let mut client = connect(h.addr).await;
    let ServerMessage::Hello(_) = next_message(&mut client).await else {
        panic!("expected hello first");
    };
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["sessions"] }),
    )
    .await;
    let ServerMessage::SessionsSnapshot(snapshot) = next_message(&mut client).await else {
        panic!("expected a sessions snapshot");
    };
    assert!(snapshot.sessions.is_empty());

    // Three viewers with different players; the token must not leak into the list.
    let agents = ["VLC/3.0.21 LibVLC/3.0.21", "ffplay/7.1", "Kodi/21.0"];
    let mut viewers = Vec::new();
    for (n, agent) in agents.iter().enumerate() {
        let path = if n == 0 {
            "/play/a?quality=hd&token=sekrit"
        } else {
            "/play/a"
        };
        viewers.push(open_play_client(h.addr, path, &[("User-Agent", agent)]).await);
    }
    let started = Instant::now();
    let mut seen: Vec<gammity_api::dto::SessionInfo> = Vec::new();
    while seen.len() < 3 {
        if let ServerMessage::SessionsUpdate(u) = next_message(&mut client).await {
            seen.extend(u.added);
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    let mut found: Vec<&str> = seen
        .iter()
        .filter_map(|s| s.user_agent.as_deref())
        .collect();
    found.sort_unstable();
    let mut expected = agents.to_vec();
    expected.sort_unstable();
    assert_eq!(found, expected);
    for s in &seen {
        assert_eq!(s.stream, "a");
        assert_eq!(s.protocol, "http_ts");
        assert_eq!(s.ip.as_deref(), Some("127.0.0.1"));
    }
    let vlc = seen
        .iter()
        .find(|s| s.user_agent.as_deref() == Some(agents[0]))
        .unwrap();
    let query: Vec<(&str, &str)> = vlc
        .query
        .iter()
        .map(|p| (p.key.as_str(), p.value.as_str()))
        .collect();
    assert_eq!(query, [("quality", "hd"), ("token", "***")]);

    // Bytes and bitrate arrive as updates.
    let updated = next_until(&mut client, |m| {
        matches!(m, ServerMessage::SessionsUpdate(u) if u.updated.iter().any(|s| s.bitrate_bps > 0))
    })
    .await;
    assert!(matches!(updated, ServerMessage::SessionsUpdate(_)));

    // A new subscriber gets everything in its snapshot (after unsubscribing and again).
    send(
        &mut client,
        &json!({ "type": "unsubscribe", "topics": ["sessions"] }),
    )
    .await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["sessions"] }),
    )
    .await;
    let ServerMessage::SessionsSnapshot(snapshot) = next_until(&mut client, |m| {
        matches!(m, ServerMessage::SessionsSnapshot(_))
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(snapshot.sessions.len(), 3);

    // Closing through the API shows up as a removal.
    let id = vlc.id;
    let (status, _) = h
        .call(
            Method::DELETE,
            &format!("/api/v1/sessions/{id}"),
            "127.0.0.1",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    next_until(
        &mut client,
        |m| matches!(m, ServerMessage::SessionsUpdate(u) if u.removed.contains(&id)),
    )
    .await;
    for v in viewers {
        v.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forwarded_for_only_counts_from_trusted_proxies() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("sessions-xff", &text).await;
    h.wait_until("on air", async |h| {
        row(&h.rows().await, "a")["status"] == "onair"
    })
    .await;
    let xff = [("X-Forwarded-For", "198.51.100.7")];
    let ips = async |h: &Harness| -> Vec<String> {
        let (_, body) = h.get("/api/v1/sessions").await;
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["ip"].as_str().map(str::to_owned))
            .collect()
    };

    // Without trusted proxies the header is ignored: the peer is the client.
    let untrusted = open_play_client(h.addr, "/play/a", &xff).await;
    h.wait_until("untrusted session", async |h| ips(h).await.len() == 1)
        .await;
    assert_eq!(ips(&h).await, ["127.0.0.1"]);
    untrusted.abort();
    h.wait_until("untrusted session gone", async |h| ips(h).await.is_empty())
        .await;

    // The loopback peer is a trusted proxy now: the header names the client.
    h.play
        .set_trusted_proxies(vec!["127.0.0.0/8".parse().unwrap()]);
    let trusted = open_play_client(h.addr, "/play/a", &xff).await;
    h.wait_until("trusted session", async |h| ips(h).await.len() == 1)
        .await;
    assert_eq!(ips(&h).await, ["198.51.100.7"]);
    trusted.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_psi_pids_and_the_stream_detail_topic() {
    let text = config_text(&[stream_json("m", "Multi", "mpts_3programs.ts", "")]);
    let h = Harness::start("detail", &text).await;
    h.wait_until("stream on air", async |h| {
        row(&h.rows().await, "m")["status"] == "onair"
    })
    .await;

    // The input's tree (straight from the file): PAT, three PMTs and the SDT names.
    h.wait_until("input tree", async |h| {
        let (_, body) = h.get("/api/v1/streams/m/psi?input=f").await;
        body["data"]["tree"]["sdt_actual"].is_object()
    })
    .await;
    let (status, body) = h.get("/api/v1/streams/m/psi?input=f").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tree = &body["data"]["tree"];
    assert_eq!(body["data"]["input"], "f");
    assert_eq!(tree["pat"]["programs"].as_array().unwrap().len(), 3);
    assert_eq!(tree["pmts"].as_array().unwrap().len(), 3);
    let names: Vec<&str> = tree["sdt_actual"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Een", "Twee", "Drie"]);
    let desc = &tree["sdt_actual"]["services"][0]["descriptors"][0];
    assert_eq!(desc["name"], "service");

    // The outgoing stream has a tree too.
    h.wait_until("output tree", async |h| {
        let (_, body) = h.get("/api/v1/streams/m/psi").await;
        body["data"]["tree"]["pat"].is_object()
    })
    .await;

    // PID table with types and PCR numbers.
    let (status, body) = h.get("/api/v1/streams/m/pids?input=f").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pids = body["data"]["analyzer"]["pids"].as_array().unwrap();
    let video = pids.iter().find(|p| p["pid"] == 0x400).expect("0x400");
    assert_eq!(video["codec"], "H.264");
    assert_eq!(video["program"], 101);
    assert_eq!(video["stream_type"], 0x1B);
    assert!(video["pcr"]["pcrs"].as_u64().unwrap() > 0, "{video}");
    assert!(body["data"]["analyzer"].get("psi").is_none());

    // Unknown stream or input.
    let (status, _) = h.get("/api/v1/streams/nope/psi").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = h.get("/api/v1/streams/m/pids?input=zz").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "input_not_found");

    // WebSocket: stream.detail every second, stream.psi once per side.
    let mut client = connect(h.addr).await;
    let _hello = next_message(&mut client).await;
    send(
        &mut client,
        &json!({ "type": "subscribe", "topics": ["stream:m", "stream:nope"] }),
    )
    .await;
    let ServerMessage::StreamDetail(detail) = next_message(&mut client).await else {
        panic!("expected stream.detail first");
    };
    assert_eq!(detail.stream, "m");
    assert!(detail.status.output_analyzer.psi.is_none());
    assert!(!detail.status.output_analyzer.pids.is_empty());
    let mut sides = std::collections::BTreeSet::new();
    let mut details = 1;
    let mut unknown = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && (details < 3 || sides.len() < 2) {
        match next_message(&mut client).await {
            ServerMessage::StreamPsi(psi) => {
                assert_eq!(psi.stream, "m");
                assert!(psi.tree.is_some());
                assert!(
                    sides.insert(psi.input.clone()),
                    "tree sent twice: {:?}",
                    psi.input
                );
            }
            ServerMessage::StreamDetail(_) => details += 1,
            ServerMessage::Error(e) => {
                assert_eq!(e.code, "unknown_stream");
                unknown = true;
            }
            _ => {}
        }
    }
    assert!(unknown, "stream:nope is refused");
    assert_eq!(
        sides.into_iter().collect::<Vec<_>>(),
        [None, Some("f".to_owned())]
    );
    assert!(details >= 3, "one detail per second");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_disconnect_closes_the_sessions_asked_for_and_reports_the_rest() {
    let text = config_text(&[stream_json("a", "A", "h264_aac_spts.ts", "")]);
    let h = Harness::start("bulk-disconnect", &text).await;
    h.wait_until("on air", async |h| {
        row(&h.rows().await, "a")["status"] == "onair"
    })
    .await;

    // Three viewers.
    let mut clients = Vec::new();
    for _ in 0..3 {
        let mut client = tokio::net::TcpStream::connect(h.addr).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(
            &mut client,
            format!("GET /play/a HTTP/1.1\r\nHost: {}\r\n\r\n", h.addr).as_bytes(),
        )
        .await
        .unwrap();
        clients.push(client);
    }
    h.wait_until("three sessions listed", async |h| {
        let (_, body) = h.get("/api/v1/sessions").await;
        body["data"].as_array().unwrap().len() == 3
    })
    .await;
    let (_, body) = h.get("/api/v1/sessions").await;
    let ids: Vec<u64> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_u64().unwrap())
        .collect();

    // Two of them, plus one that does not exist: the request works, the third id fails alone.
    let (status, body) = h
        .post_json(
            "/api/v1/bulk/sessions",
            &json!({ "action": "disconnect", "ids": [ids[0], ids[1].to_string(), 99999] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["done"], 2, "{body}");
    assert_eq!(body["data"]["failed"], 1, "{body}");
    let results = body["data"]["results"].as_array().unwrap();
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["id"], "99999");
    assert_eq!(results[2]["error"]["code"], "session_not_found");
    h.wait_until("one session left", async |h| {
        let (_, body) = h.get("/api/v1/sessions").await;
        let left = body["data"].as_array().unwrap();
        left.len() == 1 && left[0]["id"].as_u64() == Some(ids[2])
    })
    .await;
    drop(clients);
}

/// A stream whose only input stops sending altogether goes off air: the analyzer of the output
/// closes its windows through the stage wakeup even though no packet passes any more (a
/// regression: the last "on air" stayed when nothing arrived at all).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_whose_input_stops_sending_goes_off_air() {
    let port = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap().port()
    };
    let stream = format!(
        r#"{{ "id": "u", "inputs": [{{ "type": "udp", "id": "in", "address": "127.0.0.1", "port": {port}, "timeout_s": 2 }}],
             "outputs": [{{ "type": "http_ts", "id": "http" }}] }}"#
    );
    let h = Harness::start("stall", &config_text(&[stream])).await;

    // Feed the fixture at roughly its rate until the stream is on air.
    let data = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut i = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let end = (i + 1316).min(data.len());
                let _ = sock.send_to(&data[i..end], ("127.0.0.1", port));
                i = if end >= data.len() { 0 } else { end };
                std::thread::sleep(std::time::Duration::from_micros(1500));
            }
        })
    };
    h.wait_until("the stream is on air", async |h| {
        row(&h.rows().await, "u")["status"] == "onair"
    })
    .await;

    // The input stops sending altogether: the stream must not stay on air.
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    sender.join().unwrap();
    h.wait_until("the stream is off air", async |h| {
        row(&h.rows().await, "u")["status"] == "error"
    })
    .await;

    // A restart while the input sends nothing (as after a config change): the new pipeline
    // never sees a packet and must not inherit the old "on air".
    let (status, _) = h.post_json("/api/v1/streams/u/restart", &json!({})).await;
    assert!(status.is_success(), "{status}");
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    assert_ne!(row(&h.rows().await, "u")["status"], "onair");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_on_demand_hls_output_without_viewers_does_not_degrade_the_stream() {
    let port = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap().port()
    };
    let stream = format!(
        r#"{{ "id": "d", "inputs": [{{ "type": "udp", "id": "in", "address": "127.0.0.1", "port": {port} }}],
             "outputs": [{{ "type": "http_ts", "id": "http" }},
                         {{ "type": "hls", "id": "hls", "on_demand": true }}] }}"#
    );
    let h = Harness::start("ondemand", &config_text(&[stream])).await;
    let data = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut i = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let end = (i + 1316).min(data.len());
                let _ = sock.send_to(&data[i..end], ("127.0.0.1", port));
                i = if end >= data.len() { 0 } else { end };
                std::thread::sleep(std::time::Duration::from_micros(1500));
            }
        })
    };
    // Nobody watches the HLS output, so it waits; the stream must still count all outputs.
    h.wait_until(
        "the stream is on air with every output counted",
        async |h| {
            let rows = h.rows().await;
            let r = row(&rows, "d");
            r["status"] == "onair" && r["outputs_total"] == 2 && r["outputs_running"] == 2
        },
    )
    .await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    sender.join().unwrap();
}

/// A generated transport stream with faults at known times: a skipped continuity counter, a
/// PAT that stops for 1.5 s and an unflagged PCR jump.
struct FaultyTs {
    cc: std::collections::HashMap<u16, u8>,
}

impl FaultyTs {
    const VIDEO: u16 = 0x100;
    const PMT: u16 = 0x1000;

    fn section(&mut self, pid: u16, section: &[u8], out: &mut Vec<u8>) {
        let start = self.cc.get(&pid).map_or(0, |c| (c + 1) & 0x0F);
        let next = gammity_ts::SectionPacketizer::new(pid)
            .unwrap()
            .packetize(section, start, out);
        self.cc.insert(pid, next.wrapping_sub(1) & 0x0F);
    }

    /// The packets of the 10 ms step `n`.
    fn step(&mut self, n: u64) -> Vec<u8> {
        let ms = n * 10;
        let mut out = Vec::new();
        // PAT and PMT every 100 ms; the PAT is away from 3.0 s to 4.5 s.
        if ms.is_multiple_of(100) {
            if !(3000..4500).contains(&(ms % 10_000)) {
                let pat = gammity_ts::Pat::new(
                    1,
                    0,
                    vec![gammity_ts::PatEntry {
                        program_number: 1,
                        pid: Self::PMT,
                    }],
                )
                .to_section()
                .unwrap();
                self.section(0, &pat, &mut out);
            }
            let pmt = gammity_ts::Pmt {
                program_number: 1,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: Self::VIDEO,
                program_descriptors: Vec::new(),
                streams: vec![gammity_ts::PmtStream {
                    stream_type: 0x1B,
                    pid: Self::VIDEO,
                    descriptors: Vec::new(),
                }],
            }
            .to_section()
            .unwrap();
            self.section(Self::PMT, &pmt, &mut out);
        }
        // Video: a packet with a PCR every 20 ms, a PES start with PTS every 40 ms, payload.
        let cc = self.cc.entry(Self::VIDEO).or_insert(15);
        if ms % 10_000 == 2000 {
            *cc = (*cc + 1) & 0x0F; // one packet lost
        }
        *cc = (*cc + 1) & 0x0F;
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = (Self::VIDEO >> 8) as u8;
        p[2] = Self::VIDEO as u8;
        if ms.is_multiple_of(20) {
            // Adaptation field with a PCR, then the payload; a jump of 500 ms at 6 s.
            let mut ticks = ms * 27_000;
            if ms % 10_000 >= 6000 {
                ticks += 500 * 27_000;
            }
            let (base, ext) = (ticks / 300, ticks % 300);
            p[3] = 0x30 | *cc;
            p[4] = 7;
            p[5] = 0x10;
            p[6] = (base >> 25) as u8;
            p[7] = (base >> 17) as u8;
            p[8] = (base >> 9) as u8;
            p[9] = (base >> 1) as u8;
            p[10] = ((base & 1) << 7) as u8 | 0x7E | (ext >> 8) as u8;
            p[11] = ext as u8;
        } else {
            p[3] = 0x10 | *cc;
        }
        if ms.is_multiple_of(40) {
            p[1] |= 0x40;
            let at = if p[3] & 0x20 != 0 { 12 } else { 4 };
            p[at..at + 14].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1]);
        }
        out.extend_from_slice(&p);
        out
    }
}

/// The TR 101 290 report of an input that injects a continuity error, a missing PAT and a PCR
/// jump: each shows up under its indicator, in the API and the metrics, and a reset clears it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tr101290_report_counts_injected_faults_and_resets() {
    let port = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap().port()
    };
    let stream = format!(
        r#"{{ "id": "t", "inputs": [{{ "type": "udp", "id": "in", "address": "127.0.0.1", "port": {port} }}],
             "outputs": [{{ "type": "http_ts", "id": "http" }}] }}"#
    );
    let h = Harness::start("tr101290", &config_text(&[stream])).await;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut ts = FaultyTs {
                cc: std::collections::HashMap::new(),
            };
            let start = std::time::Instant::now();
            let mut n = 0u64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for chunk in ts.step(n).chunks(7 * 188) {
                    let _ = sock.send_to(chunk, ("127.0.0.1", port));
                }
                n += 1;
                let due = start + std::time::Duration::from_millis(n * 10);
                if let Some(wait) = due.checked_duration_since(std::time::Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
        })
    };
    let count = |body: &Value, name: &str| -> u64 {
        body["data"]["report"]["indicators"]
            .as_array()
            .and_then(|a| a.iter().find(|i| i["name"] == name))
            .and_then(|i| i["count"].as_u64())
            .unwrap_or(0)
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let body = loop {
        let (status, body) = h.get("/api/v1/streams/t/tr101290?input=in").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if [
            "Continuity_count_error",
            "PAT_error_2",
            "PCR_discontinuity_indicator_error",
        ]
        .iter()
        .all(|n| count(&body, n) > 0)
        {
            break body;
        }
        assert!(Instant::now() < deadline, "faults not reported: {body}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(body["data"]["input"], "in");
    let report = &body["data"]["report"];
    assert!(
        report["priorities"][0]["count"].as_u64().unwrap() >= 2,
        "{report}"
    );
    assert_eq!(count(&body, "TS_sync_loss"), 0);
    assert_eq!(count(&body, "CRC_error"), 0);
    let nit = report["indicators"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "NIT_actual_error")
        .unwrap();
    assert_eq!(nit["status"], "not_present");

    // The metrics carry the indicators that counted errors.
    let response = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .header("authorization", test_auth::BEARER)
                .extension(ConnectInfo(
                    "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let metrics = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        metrics.contains(
            "gammity_input_tr101290_errors_total{stream=\"t\",input=\"in\",priority=\"1\",indicator=\"Continuity_count_error\"}"
        ),
        "{metrics}"
    );
    assert!(metrics.contains("gammity_stream_tr101290_error{stream=\"t\",priority=\"1\"}"));

    // Unknown input; then a reset clears the counters.
    let (status, _) = h.get("/api/v1/streams/t/tr101290?input=zz").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = h
        .post_json("/api/v1/streams/t/tr101290/reset?input=in", &json!({}))
        .await;
    assert!(status.is_success(), "{body}");
    h.wait_until("counters back at zero", async |h| {
        let (_, body) = h.get("/api/v1/streams/t/tr101290?input=in").await;
        count(&body, "PCR_discontinuity_indicator_error") == 0
            && count(&body, "Continuity_count_error") == 0
    })
    .await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    sender.join().unwrap();
}
