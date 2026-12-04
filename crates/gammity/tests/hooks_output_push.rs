//! `output.resolve` end to end for the HTTP push family (task R2-4 of the hooks plan, rounds 2
//! and 3): an HLS output pushes to a local S3-like origin with temporary SigV4 credentials a
//! local hook hands out, and an `http_push` output takes its bearer token from the hook.
//! Loopback only; the origin checks every signature.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use common::Server;
use futures_util::StreamExt;
use gammity_api::LogBuffer;
use gammity_output::push_testing::{Sigv4Expect, sigv4_valid};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Every log line of the process (debug and up), for the leak check.
fn logs() -> &'static LogBuffer {
    static LOGS: OnceLock<LogBuffer> = OnceLock::new();
    LOGS.get_or_init(|| {
        use tracing_subscriber::layer::SubscriberExt;
        let logs = LogBuffer::new(50_000);
        let subscriber = tracing_subscriber::registry()
            .with(logs.layer())
            .with(tracing_subscriber::filter::LevelFilter::DEBUG);
        let _ = tracing::subscriber::set_global_default(subscriber);
        logs
    })
}

/// Secrets are long and unique so a leak into a log line is found.
const MARK: &str = "q7Zx3";

fn access_key(n: u32) -> String {
    format!("AKID{MARK}{n:04}")
}
fn secret_key(n: u32) -> String {
    format!("SECRET{MARK}{n:04}")
}
fn session_token(n: u32) -> String {
    format!("SESSION{MARK}{n:04}")
}
fn bearer(n: u32) -> String {
    format!("BEARER{MARK}{n:04}")
}

fn assert_no_secret_in_logs() {
    for line in logs().tail(&gammity_api::LogFilter::default(), 50_000) {
        let text = serde_json::to_string(&*line).unwrap();
        assert!(!text.contains(MARK), "a secret in a log line: {text}");
    }
}

// ------------------------------------------------------------------ the origin

/// One pair of temporary credentials the origin knows.
#[derive(Debug, Clone)]
struct Cred {
    n: u32,
    /// Refused (`400 ExpiredToken`) from then on.
    expires: Option<Instant>,
}

/// One request the origin answered.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    /// The credentials it was signed with (or the bearer token number).
    cred: Option<u32>,
    status: u16,
}

/// An S3-like store: accepts uploads signed (SigV4) with credentials it knows and that have
/// not expired; also takes an `http_push` stream with a known bearer token.
#[derive(Clone, Default)]
struct Origin {
    creds: Arc<Mutex<Vec<Cred>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The bearer token number the `http_push` ingest accepts.
    bearer: Arc<AtomicU32>,
}

impl Origin {
    fn know(&self, n: u32, life: Option<Duration>) {
        self.creds.lock().unwrap().push(Cred {
            n,
            expires: life.map(|l| Instant::now() + l),
        });
    }

    /// The store expires credentials `n` now (earlier than the hook said).
    fn expire(&self, n: u32) {
        for c in self.creds.lock().unwrap().iter_mut().filter(|c| c.n == n) {
            c.expires = Some(Instant::now());
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn uploads_with(&self, n: u32) -> usize {
        self.seen()
            .iter()
            .filter(|s| s.status == 200 && s.cred == Some(n) && s.method == "PUT")
            .count()
    }

    fn playlist_uploads_with(&self, n: u32) -> usize {
        self.seen()
            .iter()
            .filter(|s| s.status == 200 && s.cred == Some(n) && s.path.ends_with(".m3u8"))
            .count()
    }

    async fn serve(self) -> String {
        let app = Router::new()
            .route("/ingest", post(ingest))
            .route("/bucket/{*rest}", any(store))
            .with_state(self);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }

    fn note(&self, method: &Method, path: &str, cred: Option<u32>, status: StatusCode) {
        self.seen.lock().unwrap().push(Seen {
            method: method.to_string(),
            path: path.to_owned(),
            cred,
            status: status.as_u16(),
        });
    }
}

const EXPIRED: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>ExpiredToken</Code>\
    <Message>The provided token has expired.</Message></Error>";

async fn store(
    State(o): State<Origin>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let list: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let cred = o.creds.lock().unwrap().iter().find_map(|c| {
        auth.contains(&format!("Credential={}/", access_key(c.n)))
            .then(|| c.clone())
    });
    let path = uri.path().to_owned();
    let Some(cred) = cred else {
        o.note(&method, &path, None, StatusCode::FORBIDDEN);
        return StatusCode::FORBIDDEN.into_response();
    };
    let (ak, sk, st) = (
        access_key(cred.n),
        secret_key(cred.n),
        session_token(cred.n),
    );
    let valid = sigv4_valid(
        method.as_str(),
        &path,
        uri.query().unwrap_or(""),
        &list,
        &body,
        &Sigv4Expect {
            access_key: &ak,
            secret_key: &sk,
            session_token: Some(&st),
            region: "eu-west-1",
            service: "s3",
        },
    );
    if !valid {
        o.note(&method, &path, Some(cred.n), StatusCode::FORBIDDEN);
        return StatusCode::FORBIDDEN.into_response();
    }
    if cred.expires.is_some_and(|e| Instant::now() >= e) {
        o.note(&method, &path, Some(cred.n), StatusCode::BAD_REQUEST);
        return (StatusCode::BAD_REQUEST, EXPIRED).into_response();
    }
    o.note(&method, &path, Some(cred.n), StatusCode::OK);
    StatusCode::OK.into_response()
}

/// The `http_push` ingest: takes the stream for two seconds with the current bearer token,
/// then ends the request (so the output reconnects); `401` for any other token.
async fn ingest(State(o): State<Origin>, headers: HeaderMap, body: Body) -> Response {
    let want = format!("Bearer {}", bearer(o.bearer.load(Ordering::SeqCst)));
    let got = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let n = (1..100).find(|n| got == format!("Bearer {}", bearer(*n)));
    if got != want {
        o.note(&Method::POST, "/ingest", n, StatusCode::UNAUTHORIZED);
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut stream = body.into_data_stream();
    let end = Instant::now() + Duration::from_secs(2);
    let mut bytes = 0usize;
    while Instant::now() < end {
        match tokio::time::timeout(Duration::from_millis(200), stream.next()).await {
            Ok(Some(Ok(c))) => bytes += c.len(),
            Ok(_) => break,
            Err(_) => {}
        }
    }
    let status = if bytes > 0 {
        StatusCode::OK
    } else {
        StatusCode::NO_CONTENT
    };
    o.note(&Method::POST, "/ingest", n, status);
    StatusCode::OK.into_response()
}

// ------------------------------------------------------------------ the hook

/// What the hook answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// New temporary SigV4 credentials (registered at the origin).
    Sigv4,
    /// A new bearer token (the origin's ingest accepts only the newest).
    Bearer,
    /// An address on another host than the configured one.
    OtherHost,
}

#[derive(Clone)]
struct Hook {
    origin: Origin,
    origin_url: String,
    answer: Answer,
    ttl_s: u64,
    /// Credentials die at the origin at the end of their TTL.
    enforce_ttl: bool,
    next: Arc<AtomicU32>,
    reasons: Arc<Mutex<Vec<String>>>,
    /// Answer 500 instead.
    failing: Arc<AtomicBool>,
}

impl Hook {
    fn new(origin: &Origin, origin_url: &str, answer: Answer, ttl_s: u64) -> Self {
        Self {
            origin: origin.clone(),
            origin_url: origin_url.to_owned(),
            answer,
            ttl_s,
            enforce_ttl: false,
            next: Arc::new(AtomicU32::new(1)),
            reasons: Arc::default(),
            failing: Arc::default(),
        }
    }

    fn reasons(&self) -> Vec<String> {
        self.reasons.lock().unwrap().clone()
    }

    async fn serve(self) -> String {
        let app = Router::new().route("/vault", post(vault)).with_state(self);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}/vault")
    }
}

async fn vault(State(h): State<Hook>, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    h.reasons
        .lock()
        .unwrap()
        .push(request["reason"].as_str().unwrap_or("?").to_owned());
    if h.failing.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let n = h.next.fetch_add(1, Ordering::SeqCst);
    let answer = match h.answer {
        Answer::Sigv4 => {
            let life = h.enforce_ttl.then(|| Duration::from_secs(h.ttl_s));
            h.origin.know(n, life);
            json!({
                "auth": {
                    "type": "sigv4",
                    "access_key": access_key(n),
                    "secret_key": secret_key(n),
                    "session_token": session_token(n),
                },
                "ttl_s": h.ttl_s,
            })
        }
        Answer::Bearer => {
            h.origin.bearer.store(n, Ordering::SeqCst);
            json!({ "auth": { "type": "bearer", "token": bearer(n) }, "ttl_s": h.ttl_s })
        }
        Answer::OtherHost => {
            let other = h.origin_url.replace("127.0.0.1", "localhost");
            json!({
                "url": format!("{other}/bucket/live"),
                "auth": { "type": "bearer", "token": bearer(n) },
            })
        }
    };
    axum::Json(answer).into_response()
}

// ------------------------------------------------------------------ helpers

fn hook_def(hook_url: &str, extra: Value) -> Value {
    let mut hook = json!({
        "type": "output_resolve", "id": "vault", "url": hook_url, "timeout_ms": 2000
    });
    if let (Some(o), Value::Object(e)) = (hook.as_object_mut(), extra) {
        o.extend(e);
    }
    hook
}

fn config(hook: Value, push: Value) -> String {
    json!({
        "version": 1,
        "hooks": { "endpoints": [hook] },
        "streams": [{
            "id": "news",
            "inputs": [ { "type": "file", "id": "file", "path": common::fixture("h264_aac_spts.ts") } ],
            "outputs": [ { "type": "http_ts", "id": "play" }, push ]
        }]
    })
    .to_string()
}

/// An HLS output pushing to the origin's bucket; the configured credentials are useless
/// (the origin knows none of them).
fn hls_push(origin: &str) -> Value {
    json!({
        "type": "hls", "id": "pushed", "segment_s": 1, "window": 3,
        "push": {
            "url": format!("{origin}/bucket/live"),
            "retries": 0,
            "auth": {
                "type": "sigv4", "region": "eu-west-1",
                "access_key": "configured-access", "secret_key": "configured-secret"
            },
            "resolve": { "hook": "vault", "params": { "bucket": "live" } }
        }
    })
}

/// The status of output `id` of stream `news`.
async fn output(s: &Server, id: &str) -> Value {
    let body = s.get("/api/v1/streams/news/status").await.json();
    body["data"]["outputs"]
        .as_array()
        .and_then(|o| o.iter().find(|o| o["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

async fn wait_for(what: &str, within: Duration, mut f: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !f().await {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn on_air(s: &Server) -> bool {
    s.row("news").await["status"] == "onair" && output(s, "play").await["state"] == "running"
}

// ------------------------------------------------------------------ the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_use_the_resolved_credentials_and_a_refusal_costs_one_rejected_call() {
    logs();
    let origin = Origin::default();
    let base = origin.clone().serve().await;
    let hook = Hook::new(&origin, &base, Answer::Sigv4, 3600);
    let hook_url = hook.clone().serve().await;
    let s = Server::start(
        "output-resolve-reject",
        &config(hook_def(&hook_url, json!({})), hls_push(&base)),
    )
    .await;
    wait_for(
        "playlists with the first credentials",
        Duration::from_secs(30),
        async || origin.playlist_uploads_with(1) >= 2,
    )
    .await;
    assert_eq!(hook.reasons(), ["start"]);
    // Only resolved credentials reached the origin, all signed correctly.
    assert!(
        origin.seen().iter().all(|r| r.status == 200),
        "{:?}",
        origin.seen()
    );

    // The store expires the credentials early: the next upload is refused with
    // `ExpiredToken`, one `rejected` call brings new ones, and the refused upload is retried.
    origin.expire(1);
    wait_for(
        "playlists with the second credentials",
        Duration::from_secs(20),
        async || origin.playlist_uploads_with(2) >= 2,
    )
    .await;
    assert_eq!(hook.reasons(), ["start", "rejected"]);
    let refused: Vec<Seen> = origin
        .seen()
        .into_iter()
        .filter(|r| r.status != 200)
        .collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].status, 400);
    // No upload was lost: the refused one went again with the new credentials.
    let push = output(&s, "pushed").await["push"].clone();
    assert_eq!(push["failed"], 0, "{push}");
    assert!(origin.uploads_with(2) >= 2);
    assert!(on_air(&s).await);
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_expiring_refresh_comes_before_the_credentials_expire() {
    logs();
    let origin = Origin::default();
    let base = origin.clone().serve().await;
    // 12 s of life, enforced by the origin: the refresh runs 5 s before the end.
    let mut hook = Hook::new(&origin, &base, Answer::Sigv4, 12);
    hook.enforce_ttl = true;
    let hook_url = hook.clone().serve().await;
    let s = Server::start(
        "output-resolve-expiring",
        &config(hook_def(&hook_url, json!({})), hls_push(&base)),
    )
    .await;
    wait_for(
        "uploads with the first credentials",
        Duration::from_secs(30),
        async || origin.uploads_with(1) >= 1,
    )
    .await;
    wait_for("an expiring refresh", Duration::from_secs(15), async || {
        hook.reasons().iter().any(|r| r == "expiring")
    })
    .await;
    wait_for(
        "uploads with the second credentials",
        Duration::from_secs(10),
        async || origin.playlist_uploads_with(2) >= 2,
    )
    .await;
    // Past the end of the first credentials: nothing was refused, nothing failed.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let refused: Vec<Seen> = origin
        .seen()
        .into_iter()
        .filter(|r| r.status != 200)
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
    assert!(
        !hook.reasons().iter().any(|r| r == "rejected"),
        "{:?}",
        hook.reasons()
    );
    assert_eq!(output(&s, "pushed").await["push"]["failed"], 0);
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_hook_keeps_uploading_until_max_stale_then_only_the_push_fails() {
    logs();
    let origin = Origin::default();
    let base = origin.clone().serve().await;
    let hook = Hook::new(&origin, &base, Answer::Sigv4, 6);
    let hook_url = hook.clone().serve().await;
    let s = Server::start(
        "output-resolve-stale",
        &config(
            hook_def(&hook_url, json!({ "max_stale_s": 8, "on_error": "fail" })),
            hls_push(&base),
        ),
    )
    .await;
    wait_for("uploads", Duration::from_secs(30), async || {
        origin.uploads_with(1) >= 1
    })
    .await;
    let since = Instant::now();
    hook.failing.store(true, Ordering::SeqCst);
    // The old answer goes on for a while (stale).
    tokio::time::sleep(Duration::from_secs(6)).await;
    let before = origin.uploads_with(1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(origin.uploads_with(1) > before, "uploads stopped too early");
    // Past TTL + max_stale_s the push shows the failure.
    wait_for("the push failing", Duration::from_secs(40), async || {
        let push = output(&s, "pushed").await["push"].clone();
        push["failed"].as_u64().unwrap_or(0) > 0
            && push["last_error"]
                .as_str()
                .is_some_and(|e| e.contains("hook `vault`"))
    })
    .await;
    assert!(since.elapsed() >= Duration::from_secs(8));
    // The stream and its play output are untouched.
    assert!(on_air(&s).await);
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_for_another_host_is_refused() {
    logs();
    let origin = Origin::default();
    let base = origin.clone().serve().await;
    let hook = Hook::new(&origin, &base, Answer::OtherHost, 0);
    let hook_url = hook.clone().serve().await;
    let s = Server::start(
        "output-resolve-host",
        &config(hook_def(&hook_url, json!({})), hls_push(&base)),
    )
    .await;
    wait_for("the push failing", Duration::from_secs(30), async || {
        let push = output(&s, "pushed").await["push"].clone();
        push["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("not the configured host"))
    })
    .await;
    assert!(origin.seen().is_empty(), "{:?}", origin.seen());
    assert!(on_air(&s).await);
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_push_reconnects_with_a_new_token_after_a_refusal() {
    logs();
    let origin = Origin::default();
    let base = origin.clone().serve().await;
    let hook = Hook::new(&origin, &base, Answer::Bearer, 3600);
    let hook_url = hook.clone().serve().await;
    let push = json!({
        "type": "http_push", "id": "pushed", "url": format!("{base}/ingest"),
        "reconnect_s": 1,
        "auth": { "type": "bearer", "token": "configured-token" },
        "resolve": { "hook": "vault" }
    });
    let s = Server::start(
        "output-resolve-http-push",
        &config(hook_def(&hook_url, json!({})), push),
    )
    .await;
    wait_for(
        "a connection with the first token",
        Duration::from_secs(30),
        async || {
            origin
                .seen()
                .iter()
                .any(|r| r.cred == Some(1) && r.status == 200)
        },
    )
    .await;
    // The ingest takes a new token only (as if the old one was revoked): the reconnect with
    // the cached answer is refused, one `rejected` call brings the new one.
    origin.bearer.store(99, Ordering::SeqCst);
    hook.next.store(99, Ordering::SeqCst);
    wait_for(
        "a connection with the new token",
        Duration::from_secs(20),
        async || {
            origin
                .seen()
                .iter()
                .any(|r| r.cred == Some(99) && r.status == 200)
        },
    )
    .await;
    let reasons = hook.reasons();
    assert_eq!(reasons[0], "start", "{reasons:?}");
    assert_eq!(
        reasons.iter().filter(|r| *r == "rejected").count(),
        1,
        "{reasons:?}"
    );
    assert!(on_air(&s).await);
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dash_push_uses_the_resolved_credentials() {
    logs();
    let origin = Origin::default();
    let base = origin.clone().serve().await;
    let hook = Hook::new(&origin, &base, Answer::Sigv4, 3600);
    let hook_url = hook.clone().serve().await;
    let mut push = hls_push(&base);
    push["type"] = json!("dash");
    push["segment_s"] = json!(2);
    push["window"] = json!(4);
    let s = Server::start(
        "output-resolve-dash",
        &config(hook_def(&hook_url, json!({})), push),
    )
    .await;
    wait_for(
        "manifests with the resolved credentials",
        Duration::from_secs(30),
        async || {
            origin
                .seen()
                .iter()
                .filter(|r| r.status == 200 && r.cred == Some(1) && r.path.ends_with(".mpd"))
                .count()
                >= 2
        },
    )
    .await;
    assert_eq!(hook.reasons(), ["start"]);
    assert!(
        origin.seen().iter().all(|r| r.status == 200),
        "{:?}",
        origin.seen()
    );
    assert!(on_air(&s).await);
    assert_no_secret_in_logs();
}
