//! `input.resolve` end to end (task 5 of the hooks plan): `http` and `hls` inputs open the
//! address a local hook gives, at a local origin that only serves URLs carrying its current
//! token. Loopback only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use common::Server;
use gammity_api::LogBuffer;
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Tokens are long and unique so a leak into a log line is found.
const TOKEN_A: &str = "tokA-7f3e9c1d2b8a";
const TOKEN_B: &str = "tokB-5c2d8e1f4a9b";
const CONFIGURED_TOKEN: &str = "tokC-1a2b3c4d5e6f";
const PACKETS_PER_SEGMENT: usize = 128;

/// Every log line of the process (debug and up), for the leak check.
fn logs() -> &'static LogBuffer {
    static LOGS: OnceLock<LogBuffer> = OnceLock::new();
    LOGS.get_or_init(|| {
        use tracing_subscriber::layer::SubscriberExt;
        let logs = LogBuffer::new(20_000);
        let subscriber = tracing_subscriber::registry()
            .with(logs.layer())
            .with(tracing_subscriber::filter::LevelFilter::DEBUG);
        let _ = tracing::subscriber::set_global_default(subscriber);
        logs
    })
}

fn assert_no_token_in_logs() {
    for line in logs().tail(&gammity_api::LogFilter::default(), 20_000) {
        let text = serde_json::to_string(&*line).unwrap();
        for token in [TOKEN_A, TOKEN_B, CONFIGURED_TOKEN] {
            assert!(!text.contains(token), "token in a log line: {text}");
        }
    }
}

// ------------------------------------------------------------------ the origin

#[derive(Clone)]
struct Origin {
    token: Arc<Mutex<String>>,
    /// Also accepted (the configured URL of the `configured` test).
    extra: Arc<Mutex<Option<String>>>,
    segments: Arc<Vec<Vec<u8>>>,
    started: Instant,
    /// An HTTP-TS body ends after this long (forces reconnects); `None`: never.
    ts_life: Option<Duration>,
    refused: Arc<AtomicU64>,
}

type Token = std::collections::HashMap<String, String>;

impl Origin {
    fn new(ts_life: Option<Duration>) -> Self {
        let path = common::fixture("h264_aac_spts.ts");
        let data = std::fs::read(path).unwrap();
        let segments = data
            .chunks(188 * PACKETS_PER_SEGMENT)
            .filter(|c| c.len() == 188 * PACKETS_PER_SEGMENT)
            .map(<[u8]>::to_vec)
            .collect();
        Self {
            token: Arc::new(Mutex::new(TOKEN_A.to_owned())),
            extra: Arc::new(Mutex::new(None)),
            segments: Arc::new(segments),
            started: Instant::now(),
            ts_life,
            refused: Arc::new(AtomicU64::new(0)),
        }
    }

    fn rotate(&self, to: &str) {
        *self.token.lock().unwrap() = to.to_owned();
    }

    fn ok(&self, token: Option<&str>) -> bool {
        let ok = token.is_some_and(|t| {
            t == *self.token.lock().unwrap() || self.extra.lock().unwrap().as_deref() == Some(t)
        });
        if !ok {
            self.refused.fetch_add(1, Ordering::SeqCst);
        }
        ok
    }

    async fn serve(self) -> String {
        let app = Router::new()
            .route("/live/index.m3u8", get(playlist))
            .route("/seg/{n}", get(segment))
            .route("/ts", get(ts))
            .with_state(self);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }
}

async fn playlist(State(o): State<Origin>, Query(q): Query<Token>) -> Response {
    if !o.ok(q.get("token").map(String::as_str)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let token = q["token"].clone();
    let now = o.started.elapsed().as_secs();
    let first = now.saturating_sub(3);
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
    );
    for n in first..=now {
        text.push_str(&format!("#EXTINF:1.0,\n/seg/{n}.ts?token={token}\n"));
    }
    text.into_response()
}

async fn segment(
    State(o): State<Origin>,
    axum::extract::Path(n): axum::extract::Path<String>,
    Query(q): Query<Token>,
) -> Response {
    if !o.ok(q.get("token").map(String::as_str)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let n: usize = n.trim_end_matches(".ts").parse().unwrap_or(0);
    o.segments[n % o.segments.len()].clone().into_response()
}

async fn ts(State(o): State<Origin>, Query(q): Query<Token>) -> Response {
    if !o.ok(q.get("token").map(String::as_str)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let token = q["token"].clone();
    let ends = o.ts_life.map(|l| Instant::now() + l);
    let stream = futures_util::stream::unfold(0usize, move |n| {
        let o = o.clone();
        let token = token.clone();
        async move {
            // The connection ends when its token is rotated away (or its life is over).
            if !o.ok(Some(&token)) || ends.is_some_and(|e| Instant::now() >= e) {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            let chunk = bytes::Bytes::from(o.segments[n % o.segments.len()][..188 * 32].to_vec());
            Some((Ok::<_, std::io::Error>(chunk), n + 1))
        }
    });
    Body::from_stream(stream).into_response()
}

// ------------------------------------------------------------------ the hook

#[derive(Clone)]
struct Hook {
    origin: String,
    path: &'static str,
    token: Arc<Mutex<String>>,
    ttl: u64,
    reasons: Arc<Mutex<Vec<String>>>,
    /// Answer 500 instead.
    failing: Arc<AtomicBool>,
    sleep: Duration,
}

impl Hook {
    fn new(origin: &str, path: &'static str, ttl: u64) -> Self {
        Self {
            origin: origin.to_owned(),
            path,
            token: Arc::new(Mutex::new(TOKEN_A.to_owned())),
            ttl,
            reasons: Arc::new(Mutex::new(Vec::new())),
            failing: Arc::new(AtomicBool::new(false)),
            sleep: Duration::ZERO,
        }
    }

    fn reasons(&self) -> Vec<String> {
        self.reasons.lock().unwrap().clone()
    }

    /// Serves the hook; dropping the returned sender stops it (the port then refuses).
    async fn serve(self) -> (String, tokio::sync::oneshot::Sender<()>) {
        let app = Router::new()
            .route("/resolve", post(resolve))
            .with_state(self);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        (format!("http://{addr}/resolve"), tx)
    }
}

async fn resolve(State(h): State<Hook>, body: axum::body::Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    h.reasons
        .lock()
        .unwrap()
        .push(request["reason"].as_str().unwrap_or("?").to_owned());
    if !h.sleep.is_zero() {
        tokio::time::sleep(h.sleep).await;
    }
    if h.failing.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let token = h.token.lock().unwrap().clone();
    axum::Json(json!({
        "url": format!("{}{}?token={token}", h.origin, h.path),
        "ttl_s": h.ttl,
    }))
    .into_response()
}

// ------------------------------------------------------------------ helpers

fn config(hook_url: &str, hook_extra: Value, inputs: Value, more: Value) -> String {
    let mut hook = json!({
        "type": "input_resolve", "id": "provider", "url": hook_url,
        "timeout_ms": 2000, "allowed_hosts": ["127.0.0.1"]
    });
    if let (Some(o), Value::Object(e)) = (hook.as_object_mut(), hook_extra) {
        o.extend(e);
    }
    let mut streams = vec![json!({
        "id": "news",
        "inputs": inputs,
        "outputs": [ { "type": "http_ts", "id": "play" } ]
    })];
    if let Value::Array(extra) = more {
        streams.extend(extra);
    }
    json!({ "version": 1, "hooks": { "endpoints": [hook] }, "streams": streams }).to_string()
}

fn backup() -> Value {
    json!({ "type": "file", "id": "backup", "path": common::fixture("h264_aac_spts.ts"), "priority": 2 })
}

async fn wait_on(server: &Server, stream: &str, input: &str, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let row = server.row(stream).await;
        if row["status"] == "onair" && row["active_input"]["id"] == input {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{stream} not on air through {input}: {row}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn stays_on(server: &Server, stream: &str, input: &str, period: Duration) {
    let end = Instant::now() + period;
    while Instant::now() < end {
        let row = server.row(stream).await;
        assert_eq!(row["active_input"]["id"], input, "{row}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// ------------------------------------------------------------------ the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_follows_the_hook_and_a_rotated_token_costs_one_rejected_call() {
    logs();
    let origin = Origin::new(None);
    let base = origin.clone().serve().await;
    let hook = Hook::new(&base, "/live/index.m3u8", 3600);
    let (hook_url, _stop) = hook.clone().serve().await;
    let text = config(
        &hook_url,
        json!({}),
        json!([
            { "type": "hls", "id": "main", "priority": 1,
              "url": format!("{base}/live/index.m3u8?token=wrong-configured"),
              "resolve": { "hook": "provider", "params": { "channel": "news-hd" } } },
            backup()
        ]),
        json!([]),
    );
    let s = Server::start("resolve-hls", &text).await;
    wait_on(&s, "news", "main", Duration::from_secs(30)).await;
    assert_eq!(hook.reasons().first().map(String::as_str), Some("start"));

    // The origin rotates its token; the hook knows the new one.
    origin.rotate(TOKEN_B);
    *hook.token.lock().unwrap() = TOKEN_B.to_owned();
    let before = hook.reasons().len();
    stays_on(&s, "news", "main", Duration::from_secs(8)).await;
    let after: Vec<String> = hook.reasons()[before..].to_vec();
    assert_eq!(after, ["rejected"], "{after:?}");
    wait_on(&s, "news", "main", Duration::from_secs(5)).await;
    assert_no_token_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_ts_follows_the_hook_and_recovers_from_a_rotated_token() {
    logs();
    let origin = Origin::new(None);
    let base = origin.clone().serve().await;
    let hook = Hook::new(&base, "/ts", 3600);
    let (hook_url, _stop) = hook.clone().serve().await;
    let text = config(
        &hook_url,
        json!({}),
        json!([
            { "type": "http", "id": "main", "priority": 1,
              "url": format!("{base}/ts?token=wrong-configured"),
              "resolve": { "hook": "provider" } },
            backup()
        ]),
        json!([]),
    );
    let s = Server::start("resolve-http", &text).await;
    wait_on(&s, "news", "main", Duration::from_secs(30)).await;

    origin.rotate(TOKEN_B);
    *hook.token.lock().unwrap() = TOKEN_B.to_owned();
    let before = hook.reasons().len();
    // The body ends; the reconnect with the cached address is refused (403), one
    // `rejected` call brings the new token.
    let deadline = Instant::now() + Duration::from_secs(15);
    while !hook.reasons()[before..].contains(&"rejected".to_owned()) {
        assert!(
            Instant::now() < deadline,
            "no rejected call: {:?}",
            hook.reasons()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    wait_on(&s, "news", "main", Duration::from_secs(15)).await;
    let after: Vec<String> = hook.reasons()[before..].to_vec();
    assert_eq!(
        after.iter().filter(|r| *r == "rejected").count(),
        1,
        "{after:?}"
    );
    assert_no_token_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_hook_serves_stale_then_fails_over() {
    logs();
    // Connections end every 2 s, so the input asks the hook again and again.
    let origin = Origin::new(Some(Duration::from_secs(2)));
    let base = origin.clone().serve().await;
    let hook = Hook::new(&base, "/ts", 2);
    let (hook_url, stop) = hook.clone().serve().await;
    let text = config(
        &hook_url,
        json!({ "max_stale_s": 6, "on_error": "fail" }),
        json!([
            { "type": "http", "id": "main", "priority": 1,
              "url": format!("{base}/ts?token=wrong-configured"),
              "resolve": { "hook": "provider" } },
            backup()
        ]),
        json!([]),
    );
    let s = Server::start("resolve-stale", &text).await;
    wait_on(&s, "news", "main", Duration::from_secs(30)).await;
    // The hook goes away: the old answer keeps the stream on its input for a while.
    drop(stop);
    tokio::time::sleep(Duration::from_millis(300)).await;
    stays_on(&s, "news", "main", Duration::from_secs(5)).await;
    // Past TTL + max_stale_s: no address, the stream fails over.
    wait_on(&s, "news", "backup", Duration::from_secs(30)).await;
    assert_no_token_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_error_configured_opens_the_configured_address() {
    logs();
    let origin = Origin::new(None);
    *origin.extra.lock().unwrap() = Some(CONFIGURED_TOKEN.to_owned());
    let base = origin.clone().serve().await;
    let hook = Hook::new(&base, "/ts", 0);
    hook.failing.store(true, Ordering::SeqCst);
    let (hook_url, _stop) = hook.clone().serve().await;
    let text = config(
        &hook_url,
        json!({ "on_error": "configured" }),
        json!([
            { "type": "http", "id": "main", "priority": 1,
              "url": format!("{base}/ts?token={CONFIGURED_TOKEN}"),
              "resolve": { "hook": "provider" } },
            backup()
        ]),
        json!([]),
    );
    let s = Server::start("resolve-configured", &text).await;
    wait_on(&s, "news", "main", Duration::from_secs(30)).await;
    assert!(!hook.reasons().is_empty());
    assert_no_token_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_hook_delays_only_its_own_input_and_the_probe_resolves() {
    logs();
    let origin = Origin::new(None);
    let base = origin.clone().serve().await;
    let mut slow = Hook::new(&base, "/ts", 0);
    slow.sleep = Duration::from_secs(10);
    let (slow_url, _stop) = slow.clone().serve().await;
    let other = json!([{
        "id": "other",
        "inputs": [ { "type": "file", "id": "f", "path": common::fixture("h264_aac_spts.ts") } ],
        "outputs": [ { "type": "http_ts", "id": "play" } ]
    }]);
    let text = config(
        &slow_url,
        json!({ "timeout_ms": 3000 }),
        json!([
            { "type": "http", "id": "main",
              "url": format!("{base}/ts?token=wrong-configured"),
              "resolve": { "hook": "provider" } }
        ]),
        other,
    );
    let s = Server::start("resolve-slow", &text).await;
    // The other stream is on air and delivering while `news` waits for its hook.
    wait_on(&s, "other", "f", Duration::from_secs(20)).await;
    for _ in 0..10 {
        let news = s.row("news").await;
        assert_ne!(news["status"], "onair", "{news}");
        let row = s.row("other").await;
        assert_eq!(row["status"], "onair", "{row}");
        assert!(row["bitrate_bps"].as_u64().unwrap() > 0, "{row}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    // The probe route asks the hook with the reason `probe`.
    let fast = Hook::new(&base, "/ts", 0);
    let (fast_url, _stop2) = fast.clone().serve().await;
    let probe = json!({
        "stream": "news",
        "seconds": 2,
        "input": { "type": "http", "id": "main",
                   "url": format!("{base}/ts?token=wrong-configured"),
                   "resolve": { "hook": "fast" } }
    });
    // Add the fast hook to the running config through the file.
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    file["hooks"]["endpoints"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type": "input_resolve", "id": "fast", "url": fast_url, "allowed_hosts": ["127.0.0.1"]
        }));
    std::fs::write(&s.path, file.to_string()).unwrap();
    let r = s
        .call(
            axum::http::Method::POST,
            "/api/v1/config/reload",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = s
        .call_json(
            axum::http::Method::POST,
            "/api/v1/inputs/probe",
            None,
            &probe,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["data"]["ok"], true, "{}", r.text);
    assert_eq!(fast.reasons(), ["probe"]);
    assert_no_token_in_logs();
}

// ------------------------------------------------------------- a rotating bearer token

/// Every rotating token starts with this, for the leak check.
const ROTATING: &str = "tokR-3b9e";

/// An origin at a stable URL that takes `Authorization: Bearer <token>` with its current or
/// its previous token, and records the tokens it was sent.
#[derive(Clone)]
struct BearerOrigin {
    tokens: Arc<Mutex<(String, String)>>,
    sent: Arc<Mutex<Vec<String>>>,
    refused: Arc<AtomicU64>,
    segments: Arc<Vec<Vec<u8>>>,
    started: Instant,
}

impl BearerOrigin {
    fn new() -> Self {
        let o = Origin::new(None);
        Self {
            tokens: Arc::new(Mutex::new((String::new(), String::new()))),
            sent: Arc::new(Mutex::new(Vec::new())),
            refused: Arc::new(AtomicU64::new(0)),
            segments: o.segments,
            started: o.started,
        }
    }

    fn rotate(&self, to: String) {
        let mut t = self.tokens.lock().unwrap();
        t.1 = std::mem::replace(&mut t.0, to);
    }

    fn ok(&self, headers: &axum::http::HeaderMap) -> bool {
        let token = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default()
            .to_owned();
        let t = self.tokens.lock().unwrap().clone();
        let ok = !token.is_empty() && (token == t.0 || token == t.1);
        if ok {
            self.sent.lock().unwrap().push(token);
        } else {
            self.refused.fetch_add(1, Ordering::SeqCst);
        }
        ok
    }

    async fn serve(self) -> String {
        let app = Router::new()
            .route("/b/index.m3u8", get(bearer_playlist))
            .route("/b/seg/{n}", get(bearer_segment))
            .with_state(self);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }
}

async fn bearer_playlist(
    State(o): State<BearerOrigin>,
    headers: axum::http::HeaderMap,
) -> Response {
    if !o.ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let now = o.started.elapsed().as_secs();
    let first = now.saturating_sub(3);
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
    );
    for n in first..=now {
        text.push_str(&format!("#EXTINF:1.0,\n/b/seg/{n}.ts\n"));
    }
    text.into_response()
}

async fn bearer_segment(
    State(o): State<BearerOrigin>,
    axum::extract::Path(n): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    if !o.ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let n: usize = n.trim_end_matches(".ts").parse().unwrap_or(0);
    o.segments[n % o.segments.len()].clone().into_response()
}

/// A hook that hands out a new bearer token on every call (the origin takes it at once and
/// keeps the previous one), always for the same URL.
#[derive(Clone)]
struct BearerHook {
    origin: BearerOrigin,
    url: String,
    ttl: u64,
    calls: Arc<AtomicU64>,
    reasons: Arc<Mutex<Vec<String>>>,
}

async fn bearer_resolve(State(h): State<BearerHook>, body: axum::body::Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    h.reasons
        .lock()
        .unwrap()
        .push(request["reason"].as_str().unwrap_or("?").to_owned());
    let n = h.calls.fetch_add(1, Ordering::SeqCst) + 1;
    let token = format!("{ROTATING}-{n}");
    h.origin.rotate(token.clone());
    axum::Json(json!({
        "url": h.url,
        "headers": { "Authorization": format!("Bearer {token}") },
        "ttl_s": h.ttl,
    }))
    .into_response()
}

/// A rotating bearer token behind a stable URL: every `expiring` refresh brings the next
/// token, the input sends it at once and schedules the next refresh, and nothing is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_takes_a_rotated_bearer_token_behind_a_stable_url() {
    logs();
    let origin = BearerOrigin::new();
    let base = origin.clone().serve().await;
    let hook = BearerHook {
        origin: origin.clone(),
        url: format!("{base}/b/index.m3u8"),
        // A refresh about every 5 s (never sooner, whatever the TTL).
        ttl: 2,
        calls: Arc::new(AtomicU64::new(0)),
        reasons: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/resolve", post(bearer_resolve))
        .with_state(hook.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_url = format!("http://{}/resolve", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let text = config(
        &hook_url,
        json!({}),
        json!([
            { "type": "hls", "id": "main", "priority": 1,
              "url": format!("{base}/b/index.m3u8"),
              "resolve": { "hook": "provider" } },
            backup()
        ]),
        json!([]),
    );
    let s = Server::start("resolve-bearer", &text).await;
    wait_on(&s, "news", "main", Duration::from_secs(30)).await;
    let started = Instant::now();
    stays_on(&s, "news", "main", Duration::from_secs(13)).await;
    let reasons = hook.reasons.lock().unwrap().clone();
    assert_eq!(reasons.first().map(String::as_str), Some("start"));
    let expiring = reasons.iter().filter(|r| *r == "expiring").count();
    assert!(
        expiring >= 2,
        "the refresh was not rescheduled: {reasons:?}"
    );
    // Not much more often than every 5 s, although the TTL is 2 s.
    let most = 2 + usize::try_from(started.elapsed().as_secs() / 5).unwrap();
    assert!(expiring <= most, "refreshed too often: {reasons:?}");
    assert!(
        !reasons.iter().any(|r| r == "rejected"),
        "a token was refused: {reasons:?}"
    );
    // The newer tokens were really sent.
    let newest = hook.calls.load(Ordering::SeqCst);
    let sent = origin.sent.lock().unwrap().clone();
    let wanted = format!("{ROTATING}-{}", newest - 1);
    assert!(
        sent.contains(&wanted),
        "token {wanted} never sent: {:?}",
        sent.iter().collect::<std::collections::BTreeSet<_>>()
    );
    assert_eq!(origin.refused.load(Ordering::SeqCst), 0);
    for line in logs().tail(&gammity_api::LogFilter::default(), 20_000) {
        let text = serde_json::to_string(&*line).unwrap();
        assert!(!text.contains(ROTATING), "token in a log line: {text}");
    }
}
