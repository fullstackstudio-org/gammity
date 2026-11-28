//! Access backends end to end (task 3.4b): a local HTTP server plays the PHP script and
//! decides about HTTP-TS clients, SRT callers of a listener output and SRT publishers of a
//! listener input; plus caching, re-checks that revoke running sessions, `on_error` with an
//! unreachable backend and the static backend.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use gammity::engine::Engine;
use gammity_api::{PlayState, Roles, router_with_api};
use gammity_config::ConfigStore;
use gammity_core::{SessionRegistry, TaskTracker};
use gammity_srt::{SrtConnection, SrtOptions};
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(15);

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn dead_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The test backend: admits the tokens in `allowed` (as user `u-<token>`), refuses others
/// with 403, and records every request.
#[derive(Clone, Default)]
struct AuthServer {
    allowed: Arc<Mutex<HashSet<String>>>,
    requests: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

impl AuthServer {
    fn allow(&self, token: &str) {
        self.allowed.lock().unwrap().insert(token.to_owned());
    }

    fn revoke(&self, token: &str) {
        self.allowed.lock().unwrap().remove(token);
    }

    /// Requests that carried `token`.
    fn calls_with(&self, token: &str) -> Vec<HashMap<String, String>> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.get("token").map(String::as_str) == Some(token))
            .cloned()
            .collect()
    }
}

async fn auth_handler(
    State(server): State<AuthServer>,
    Query(fields): Query<HashMap<String, String>>,
) -> Response {
    let token = fields.get("token").cloned().unwrap_or_default();
    server.requests.lock().unwrap().push(fields);
    if server.allowed.lock().unwrap().contains(&token) {
        axum::Json(serde_json::json!({ "allow": true, "user": format!("u-{token}") }))
            .into_response()
    } else {
        (StatusCode::FORBIDDEN, r#"{"reason":"unknown token"}"#).into_response()
    }
}

async fn start_auth_server() -> (AuthServer, SocketAddr) {
    let server = AuthServer::default();
    let app = axum::Router::new()
        .fallback(auth_handler)
        .with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (server, addr)
}

struct Harness {
    app: axum::Router,
    sessions: SessionRegistry,
    auth: AuthServer,
    srt_out: u16,
    srt_in: u16,
    _dir: PathBuf,
}

impl Harness {
    async fn start() -> Self {
        let (auth, auth_addr) = start_auth_server().await;
        let dead = dead_tcp_port();
        let srt_out = free_udp_port();
        let srt_in = free_udp_port();
        let file = fixture("h264_aac_spts.ts").display().to_string();
        let input = format!(r#"[{{ "type": "file", "id": "f", "path": "{file}" }}]"#);
        let text = format!(
            r#"{{ "version": 1,
              "auth": {{ "backends": [
                {{ "type": "http", "id": "php", "url": "http://{auth_addr}/auth.php",
                   "cache_s": 60, "deny_cache_s": 0, "recheck_s": 1, "timeout_ms": 1000 }},
                {{ "type": "http", "id": "down", "url": "http://127.0.0.1:{dead}/auth.php" }},
                {{ "type": "http", "id": "down_open", "url": "http://127.0.0.1:{dead}/auth.php",
                   "on_error": "allow" }},
                {{ "type": "static", "id": "list",
                   "tokens": [{{ "token": "static-tok", "streams": ["st"] }}] }} ] }},
              "streams": [
                {{ "id": "a", "inputs": {input}, "play": {{ "backend": "php" }},
                   "outputs": [
                     {{ "type": "http_ts", "id": "http" }},
                     {{ "type": "srt", "id": "srt", "mode": "listener", "port": {srt_out},
                        "host": "127.0.0.1" }} ] }},
                {{ "id": "down", "inputs": {input}, "play": {{ "backend": "down" }},
                   "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
                {{ "id": "open", "inputs": {input}, "play": {{ "backend": "down_open" }},
                   "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
                {{ "id": "st", "inputs": {input}, "play": {{ "backend": "list" }},
                   "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
                {{ "id": "pub",
                   "inputs": [{{ "type": "srt", "id": "in", "mode": "listener", "port": {srt_in},
                                 "host": "127.0.0.1", "publish": {{ "backend": "php" }} }}],
                   "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
              ] }}"#
        );
        let dir = std::env::temp_dir().join(format!("gammity-authbackend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        std::fs::write(&path, text).unwrap();
        let store = ConfigStore::open(&path).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        engine
            .play()
            .sessions()
            .access()
            .set(Arc::new(gammity_api::PolicyDecider::new(store.clone())));
        engine.apply(store.config()).await;
        // `apply` returns before the output tasks have registered their play paths; a request
        // that arrives earlier gets a 404. Wait until every path is served.
        let registry = engine.play().clone();
        let paths = [
            "/play/a",
            "/play/down",
            "/play/open",
            "/play/st",
            "/play/pub",
        ];
        assert!(
            wait_until(|| paths.iter().all(|p| registry.lookup(p).is_some())).await,
            "play paths not registered: {:?}",
            registry.paths()
        );
        let sessions = engine.play().sessions().clone();
        let play = PlayState::new(engine.play().clone(), engine.view());
        let app = router_with_api(Roles::ALL, Some(play), None);
        // The engine lives as long as the test process.
        Box::leak(Box::new(engine));
        Self {
            app,
            sessions,
            auth,
            srt_out,
            srt_in,
            _dir: dir,
        }
    }

    async fn play(&self, uri: &str) -> Response {
        let mut request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let peer: SocketAddr = "192.0.2.20:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        self.app.clone().oneshot(request).await.unwrap()
    }

    /// Plays `uri` until the stream is up (the file input needs a moment) and returns the
    /// final status.
    async fn play_status(&self, uri: &str) -> (StatusCode, Response) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let r = self.play(uri).await;
            // 404 only occurs while an output has not registered its path yet.
            if !matches!(
                r.status(),
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::NOT_FOUND
            ) || tokio::time::Instant::now() > deadline
            {
                return (r.status(), r);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Reads at least `n` bytes of a play response body.
async fn read_body(r: Response, n: usize) -> usize {
    let mut stream = r.into_body().into_data_stream();
    let mut got = 0;
    while got < n {
        let chunk = tokio::time::timeout(WAIT, stream.next())
            .await
            .expect("no data")
            .expect("body ended")
            .unwrap();
        got += chunk.len();
    }
    got
}

fn srt_opts(streamid: &str) -> SrtOptions {
    SrtOptions {
        latency: Duration::from_millis(120),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: Some(streamid.to_owned()),
        ..SrtOptions::default()
    }
}

async fn srt_connect(port: u16, streamid: &str) -> SrtConnection {
    let remote = format!("127.0.0.1:{port}");
    tokio::time::timeout(WAIT, async {
        loop {
            match gammity_srt::connect(&remote, &srt_opts(streamid)).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("SRT listener never accepted")
}

/// Waits until the SRT peer receives data (`true`) or the connection ends (`false`).
async fn srt_receives(conn: &mut SrtConnection) -> bool {
    tokio::time::timeout(WAIT, conn.recv())
        .await
        .expect("neither data nor a disconnect")
        .is_some()
}

async fn wait_until(mut f: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn access_backends_end_to_end() {
    let h = Harness::start().await;

    // HTTP-TS: allowed and refused by the backend; the user comes from its JSON answer.
    h.auth.allow("good-http");
    let (status, r) = h.play_status("/play/a?token=good-http&extra=1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(read_body(r, 1316).await >= 1316);
    let (status, _) = h.play_status("/play/a?token=bad-http").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let calls = h.auth.calls_with("good-http");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["protocol"], "http_ts");
    assert_eq!(calls[0]["stream"], "a");
    assert_eq!(calls[0]["output"], "http");
    assert_eq!(calls[0]["ip"], "192.0.2.20");
    assert_eq!(calls[0]["q_extra"], "1");

    // The cache: the same client again does not ask the backend.
    let (status, r) = h.play_status("/play/a?token=good-http&extra=1").await;
    assert_eq!(status, StatusCode::OK);
    drop(r);
    assert_eq!(h.auth.calls_with("good-http").len(), 1);

    // Re-check: revoking the token closes the running session with `access_revoked`.
    h.auth.allow("revoke-http");
    let (status, held) = h.play_status("/play/a?token=revoke-http").await;
    assert_eq!(status, StatusCode::OK);
    let session = h
        .sessions
        .list()
        .into_iter()
        .find(|s| s.user() == Some("u-revoke-http"))
        .expect("session with the backend's user");
    h.auth.revoke("revoke-http");
    assert!(
        wait_until(|| session.is_closed()).await,
        "session not closed"
    );
    assert_eq!(session.close_reason(), Some("access_revoked"));
    drop(held);

    // Unreachable backend: on_error deny / allow.
    let (status, _) = h.play_status("/play/down").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = h.play_status("/play/open").await;
    assert_eq!(status, StatusCode::OK);

    // Static backend.
    let (status, _) = h.play_status("/play/st?token=static-tok").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = h.play_status("/play/st?token=other").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // SRT caller with a stream id to the listener output: admitted, then refused.
    h.auth.allow("good-srt");
    let mut caller = srt_connect(h.srt_out, "#!::r=a,u=box,s=good-srt,m=request").await;
    assert!(srt_receives(&mut caller).await, "admitted caller gets data");
    let calls = h.auth.calls_with("good-srt");
    assert_eq!(calls[0]["protocol"], "srt");
    assert_eq!(calls[0]["output"], "srt");
    assert_eq!(calls[0]["srt_u"], "box");
    assert_eq!(calls[0]["srt_m"], "request");
    assert_eq!(calls[0]["streamid"], "#!::r=a,u=box,s=good-srt,m=request");
    let srt_session = h
        .sessions
        .list()
        .into_iter()
        .find(|s| s.user() == Some("u-good-srt"))
        .expect("SRT session with the backend's user");

    let mut refused = srt_connect(h.srt_out, "#!::s=bad-srt").await;
    assert!(
        !srt_receives(&mut refused).await,
        "refused caller is disconnected"
    );

    // Re-check revokes the SRT caller too.
    h.auth.revoke("good-srt");
    assert!(wait_until(|| srt_session.is_closed()).await);
    assert_eq!(srt_session.close_reason(), Some("access_revoked"));
    let ended = tokio::time::timeout(WAIT, async { while caller.recv().await.is_some() {} }).await;
    assert!(ended.is_ok(), "revoked caller is disconnected");

    // SRT publisher to the listener input: refused, then admitted (its data plays).
    let ts = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
    let refused = srt_connect(h.srt_in, "#!::r=pub,s=bad-pub,m=publish").await;
    let closed = tokio::time::timeout(WAIT, refused.closed()).await;
    assert!(closed.is_ok(), "refused publisher is disconnected");
    let calls = h.auth.calls_with("bad-pub");
    assert_eq!(calls[0]["protocol"], "srt_publish");
    assert_eq!(calls[0]["stream"], "pub");
    assert_eq!(calls[0]["output"], "in");

    h.auth.allow("good-pub");
    let publisher = srt_connect(h.srt_in, "#!::r=pub,s=good-pub,m=publish").await;
    let sender = tokio::spawn(async move {
        for chunk in ts.chunks(1316).cycle() {
            if publisher.send(chunk).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    let (status, r) = h.play_status("/play/pub").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        read_body(r, 20 * 1316).await >= 20 * 1316,
        "published data plays"
    );
    sender.abort();
}
