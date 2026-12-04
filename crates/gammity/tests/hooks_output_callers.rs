//! `output.resolve` end to end for the connecting outputs that are no HTTP push (task R2-5 of
//! the hooks plan, rounds 2 and 3): an `rtmp` push takes its stream key from the hook and an
//! `srt` caller its passphrase and stream id. Loopback only: the RTMP server and the SRT
//! listener below accept only what the hook handed out, and a log check proves that no key or
//! passphrase is ever logged.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod common;

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use common::Server;
use gammity_api::LogBuffer;
use gammity_config::model::{RtmpOutput, SrtOutput};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    AddressGuard, ApplyPlan, OutputId, OutputResolveGate, OutputResolveOutcome,
    OutputResolveReason, OutputResolveRequest, OutputResolver, OutputSpec, ResolvedPushTarget,
    SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TargetOrigin, TaskTracker,
};
use gammity_output::testing::{read_fixture, spawn_feeder, stream_spec};
use gammity_output::{RtmpOutputFactory, SrtOutputFactory};
use gammity_rtmp::session::ServerConfig;
use gammity_rtmp::{MediaKind, ServerSession, SessionEvent};
use gammity_srt::{SrtOptions, SrtPassphrase, SrtServer};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Secrets are long and unique so a leak into a log line is found.
const MARK: &str = "q7Zx3";

fn key(n: u32) -> String {
    format!("KEY{MARK}{n:04}")
}
fn passphrase(n: u32) -> String {
    format!("PASS{MARK}{n:04}pad")
}
fn streamid(n: u32) -> String {
    format!("SID{MARK}{n:04}")
}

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

fn assert_no_secret_in_logs() {
    for line in logs().tail(&gammity_api::LogFilter::default(), 50_000) {
        let text = serde_json::to_string(&*line).unwrap();
        assert!(!text.contains(MARK), "a secret in a log line: {text}");
    }
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn wait_for(what: &str, within: Duration, mut f: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !f().await {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ------------------------------------------------------------------ the RTMP server

/// An RTMP server that lets a publish through only under a key it accepts, and refuses the
/// others with a description that names the key (as servers do).
#[derive(Clone, Default)]
struct RtmpSink {
    inner: Arc<RtmpSinkInner>,
}

#[derive(Default)]
struct RtmpSinkInner {
    /// TCP connections accepted.
    accepted: AtomicUsize,
    /// Keys that may publish.
    keys: Mutex<HashSet<String>>,
    /// Every stream name a publish asked for, in order.
    tried: Mutex<Vec<String>>,
    /// Video frames received per key.
    videos: Mutex<Vec<(String, usize)>>,
    /// Closes the connections that are open.
    kill: Notify,
}

impl RtmpSink {
    async fn start(keys: &[String]) -> (Self, u16) {
        let sink = Self::default();
        *sink.inner.keys.lock().unwrap() = keys.iter().cloned().collect();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let s = sink.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                s.inner.accepted.fetch_add(1, Ordering::SeqCst);
                let s = s.clone();
                tokio::spawn(async move {
                    let _ = s.serve(socket).await;
                });
            }
        });
        (sink, port)
    }

    /// Accept only `keys` from now on and close the open connections.
    fn rotate(&self, keys: &[String]) {
        *self.inner.keys.lock().unwrap() = keys.iter().cloned().collect();
        self.inner.kill.notify_waiters();
    }

    fn accepted(&self) -> usize {
        self.inner.accepted.load(Ordering::SeqCst)
    }

    fn tried(&self) -> Vec<String> {
        self.inner.tried.lock().unwrap().clone()
    }

    fn videos(&self, key: &str) -> usize {
        self.inner
            .videos
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, n)| *n)
            .sum()
    }

    async fn serve(&self, mut socket: TcpStream) -> Result<(), std::io::Error> {
        let mut session = ServerSession::new(ServerConfig::default());
        let mut buf = vec![0u8; 16 * 1024];
        let mut name = String::new();
        loop {
            let n = tokio::select! {
                () = self.inner.kill.notified() => return Ok(()),
                n = socket.read(&mut buf) => n?,
            };
            if n == 0 || session.push(&buf[..n]).is_err() {
                return Ok(());
            }
            loop {
                while let Some(event) = session.poll_event() {
                    match event {
                        SessionEvent::ConnectRequest { .. } => {
                            session.accept_connect().unwrap();
                        }
                        SessionEvent::PublishRequest {
                            stream_id,
                            name: asked,
                            ..
                        } => {
                            self.inner.tried.lock().unwrap().push(asked.clone());
                            if self.inner.keys.lock().unwrap().contains(&asked) {
                                name = asked;
                                session.accept_publish(stream_id).unwrap();
                            } else {
                                session
                                    .reject_publish(
                                        stream_id,
                                        "NetStream.Publish.BadName",
                                        &format!("unknown key: {asked}"),
                                    )
                                    .unwrap();
                            }
                        }
                        SessionEvent::Media(m) if m.kind == MediaKind::Video => {
                            let mut videos = self.inner.videos.lock().unwrap();
                            match videos.iter_mut().find(|(k, _)| *k == name) {
                                Some((_, n)) => *n += 1,
                                None => videos.push((name.clone(), 1)),
                            }
                        }
                        _ => {}
                    }
                }
                if !session.awaiting_decision() {
                    break;
                }
            }
            let out = session.take_output();
            if !out.is_empty() {
                socket.write_all(&out).await?;
            }
        }
    }
}

// ------------------------------------------------------------------ the SRT listener

/// What one caller of the SRT listener did.
#[derive(Debug, Clone)]
struct SrtCall {
    passphrase: String,
    streamid: Option<String>,
    bytes: usize,
}

/// An SRT listener with one passphrase, which can be replaced (the old one is stopped, with
/// its connections, and a new one binds the same port).
struct SrtSink {
    port: u16,
    calls: Arc<Mutex<Vec<SrtCall>>>,
    task: Option<JoinHandle<()>>,
}

impl SrtSink {
    async fn start(passphrase: &str) -> Self {
        let mut sink = Self {
            port: free_port(),
            calls: Arc::default(),
            task: None,
        };
        sink.listen(passphrase).await;
        sink
    }

    async fn listen(&mut self, pass: &str) {
        let opts = SrtOptions {
            passphrase: Some(SrtPassphrase::new(pass).unwrap()),
            latency: Duration::from_millis(200),
            connect_timeout: Duration::from_secs(2),
            local_ip: Some("127.0.0.1".parse().unwrap()),
            ..SrtOptions::default()
        };
        let mut server = SrtServer::bind(self.port, &opts, None).await.unwrap();
        let calls = Arc::clone(&self.calls);
        let pass = pass.to_owned();
        self.task = Some(tokio::spawn(async move {
            let mut readers = tokio::task::JoinSet::new();
            while let Some(request) = server.next_request().await {
                let Ok(mut conn) = request.accept().await else {
                    continue;
                };
                let index = {
                    let mut calls = calls.lock().unwrap();
                    calls.push(SrtCall {
                        passphrase: pass.clone(),
                        streamid: conn.stream_id(),
                        bytes: 0,
                    });
                    calls.len() - 1
                };
                let calls = Arc::clone(&calls);
                readers.spawn(async move {
                    while let Some(msg) = conn.recv().await {
                        calls.lock().unwrap()[index].bytes += msg.len();
                    }
                });
            }
        }));
    }

    /// Stops the listener and its connections, and listens again with `pass`.
    async fn rotate(&mut self, pass: &str) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.listen(pass).await;
    }

    fn calls(&self) -> Vec<SrtCall> {
        self.calls.lock().unwrap().clone()
    }

    fn bytes_with(&self, pass: &str) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.passphrase == pass)
            .map(|c| c.bytes)
            .sum()
    }
}

impl Drop for SrtSink {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

// ------------------------------------------------------------------ the hook

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rtmp,
    Srt,
}

#[derive(Clone)]
struct Hook {
    kind: Kind,
    next: Arc<AtomicU32>,
    reasons: Arc<Mutex<Vec<String>>>,
}

impl Hook {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            next: Arc::new(AtomicU32::new(1)),
            reasons: Arc::default(),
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
    let n = h.next.fetch_add(1, Ordering::SeqCst);
    let answer = match h.kind {
        Kind::Rtmp => json!({ "key": key(n), "ttl_s": 3600 }),
        Kind::Srt => json!({
            "passphrase": passphrase(n), "streamid": streamid(n), "ttl_s": 3600
        }),
    };
    axum::Json(answer).into_response()
}

// ------------------------------------------------------------------ helpers

fn config(hook_url: &str, push: Value) -> String {
    json!({
        "version": 1,
        "hooks": { "endpoints": [{
            "type": "output_resolve", "id": "vault", "url": hook_url, "timeout_ms": 2000
        }] },
        "streams": [{
            "id": "news",
            "inputs": [ { "type": "file", "id": "file", "path": common::fixture("h264_aac_spts.ts") } ],
            "outputs": [ { "type": "http_ts", "id": "play" }, push ]
        }]
    })
    .to_string()
}

/// The status of output `id` of stream `news`, as the API shows it.
async fn status(s: &Server) -> Value {
    s.get("/api/v1/streams/news/status").await.json()
}

async fn output(s: &Server, id: &str) -> Value {
    status(s).await["data"]["outputs"]
        .as_array()
        .and_then(|o| o.iter().find(|o| o["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

async fn on_air(s: &Server) -> bool {
    s.row("news").await["status"] == "onair" && output(s, "play").await["state"] == "running"
}

// ------------------------------------------------------------------ the tests, with a hook

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_publishes_with_the_resolved_key_and_a_rotated_key_costs_one_rejected_call() {
    logs();
    let (sink, port) = RtmpSink::start(&[key(1)]).await;
    let hook = Hook::new(Kind::Rtmp);
    let hook_url = hook.clone().serve().await;
    // The configured key is useless: the server knows only what the hook hands out.
    let s = Server::start(
        "output-resolve-rtmp",
        &config(
            &hook_url,
            json!({
                "type": "rtmp", "id": "pushed", "url": format!("rtmp://127.0.0.1:{port}/live"),
                "key": "configured-key", "reconnect_s": 1,
                "resolve": { "hook": "vault", "params": { "channel": "news" } }
            }),
        ),
    )
    .await;
    wait_for(
        "frames under the first key",
        Duration::from_secs(30),
        async || sink.videos(&key(1)) >= 20,
    )
    .await;
    assert_eq!(hook.reasons(), ["start"]);
    assert_eq!(sink.tried(), [key(1)], "the configured key was sent");
    assert_eq!(output(&s, "pushed").await["state"], "running");

    // The server rotates the key and drops the publisher. The reconnect uses the cached
    // answer and is refused; one `rejected` call brings the new key and the publish recovers.
    sink.rotate(&[key(2)]);
    wait_for(
        "frames under the second key",
        Duration::from_secs(30),
        async || sink.videos(&key(2)) >= 20,
    )
    .await;
    assert_eq!(hook.reasons(), ["start", "rejected"]);
    assert_eq!(sink.tried(), [key(1), key(1), key(2)]);
    wait_for("the output running", Duration::from_secs(10), async || {
        output(&s, "pushed").await["state"] == "running"
    })
    .await;
    // The stream and its play output are untouched, and no key is in a status or a log.
    assert!(on_air(&s).await);
    assert!(!status(&s).await.to_string().contains(MARK));
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srt_calls_with_the_resolved_passphrase_and_a_rotated_one_costs_one_rejected_call() {
    logs();
    let mut sink = SrtSink::start(&passphrase(1)).await;
    let hook = Hook::new(Kind::Srt);
    let hook_url = hook.clone().serve().await;
    let s = Server::start(
        "output-resolve-srt",
        &config(
            &hook_url,
            json!({
                "type": "srt", "id": "pushed", "mode": "caller", "host": "127.0.0.1",
                "port": sink.port, "latency_ms": 200, "connect_timeout_s": 2,
                "passphrase": "configured-passphrase", "streamid": "configured-id",
                "resolve": { "hook": "vault" }
            }),
        ),
    )
    .await;
    wait_for(
        "data under the first passphrase",
        Duration::from_secs(30),
        async || sink.bytes_with(&passphrase(1)) > 50_000,
    )
    .await;
    assert_eq!(hook.reasons(), ["start"]);
    // The resolved stream id went along; the configured one did not.
    let calls = sink.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].streamid.as_deref(), Some(streamid(1).as_str()));
    assert_eq!(output(&s, "pushed").await["state"], "running");

    // The listener takes a new passphrase (and drops the caller): the reconnect with the
    // cached answer is refused, one `rejected` call brings the new one and the call recovers.
    sink.rotate(&passphrase(2)).await;
    wait_for(
        "data under the second passphrase",
        Duration::from_secs(40),
        async || sink.bytes_with(&passphrase(2)) > 50_000,
    )
    .await;
    assert_eq!(hook.reasons(), ["start", "rejected"]);
    let calls = sink.calls();
    assert!(
        calls
            .iter()
            .filter(|c| c.passphrase == passphrase(2))
            .all(|c| c.streamid.as_deref() == Some(streamid(2).as_str())),
        "{calls:?}"
    );
    wait_for("the output running", Duration::from_secs(10), async || {
        output(&s, "pushed").await["state"] == "running"
    })
    .await;
    assert!(on_air(&s).await);
    assert!(!status(&s).await.to_string().contains(MARK));
    assert_no_secret_in_logs();
}

// ------------------------------------------------------------------ the tests, with a script

/// Answers every request with one outcome and records the reasons.
struct Script {
    outcome: OutputResolveOutcome,
    reasons: Mutex<VecDeque<OutputResolveReason>>,
}

#[async_trait::async_trait]
impl OutputResolver for Script {
    async fn resolve(&self, request: OutputResolveRequest) -> OutputResolveOutcome {
        self.reasons.lock().unwrap().push_back(request.reason);
        self.outcome.clone()
    }
}

impl Script {
    fn new(outcome: OutputResolveOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome,
            reasons: Mutex::default(),
        })
    }

    fn calls(&self) -> usize {
        self.reasons.lock().unwrap().len()
    }
}

fn gate_of(script: &Arc<Script>) -> OutputResolveGate {
    OutputResolveGate::new(Arc::clone(script) as Arc<dyn OutputResolver>)
}

/// An answer for `url` that the strict guard refuses (it is a loopback address) and that is
/// for another host than the configured one.
fn refused_target(url: String, guard: AddressGuard) -> OutputResolveOutcome {
    OutputResolveOutcome::Resolved(Arc::new(ResolvedPushTarget {
        url: Some(url),
        key: Some(key(7)),
        streamid: Some(streamid(7)),
        passphrase: Some(passphrase(7)),
        headers: Vec::new(),
        auth: None,
        valid_until: None,
        origin: TargetOrigin::Fresh,
        guard,
        same_host: false,
    }))
}

struct Running {
    sup: Supervisor,
    _registry: SourceRegistry,
    feeder: JoinHandle<()>,
}

impl Running {
    async fn start(
        factory: Arc<dyn gammity_core::OutputFactory>,
        gate: gammity_core::gate::SendGate,
        name: &str,
    ) -> Self {
        let spec = OutputSpec {
            id: OutputId::new("pushed"),
            fingerprint: 1,
            factory,
            gate,
        };
        let source = MockSourceFactory::new(name);
        let registry = SourceRegistry::new(TaskTracker::new());
        let mut sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
        sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
            .await;
        assert!(wait_until(Duration::from_secs(15), || source.is_running()).await);
        let feeder = spawn_feeder(source, read_fixture("h264_aac_spts.ts"), 2000);
        Self {
            sup,
            _registry: registry,
            feeder,
        }
    }

    async fn stop(mut self) {
        self.feeder.abort();
        self.sup.shutdown().await;
    }
}

fn rtmp_factory(port: u16, gate: &OutputResolveGate) -> RtmpOutputFactory {
    let cfg: RtmpOutput = serde_json::from_value(json!({
        "id": "pushed", "url": format!("rtmp://127.0.0.1:{port}/live"), "key": "configured-key",
        "reconnect_s": 1, "resolve": { "hook": "vault" }
    }))
    .unwrap();
    RtmpOutputFactory::new("s1", &cfg)
        .unwrap()
        .with_resolve(gate)
}

fn srt_factory(port: u16, gate: &OutputResolveGate) -> SrtOutputFactory {
    let cfg: SrtOutput = serde_json::from_value(json!({
        "id": "pushed", "mode": "caller", "host": "127.0.0.1", "port": port,
        "latency_ms": 200, "connect_timeout_s": 2, "passphrase": "configured-passphrase",
        "resolve": { "hook": "vault" }
    }))
    .unwrap();
    SrtOutputFactory::new("s1", &cfg, SessionRegistry::new())
        .unwrap()
        .with_resolve(gate)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_with_a_refused_address_makes_no_connection() {
    logs();
    let (sink, port) = RtmpSink::start(&[key(7)]).await;
    // The answer names a loopback address and its guard refuses those.
    let script = Script::new(refused_target(
        format!("rtmp://127.0.0.1:{port}/live"),
        AddressGuard::strict(),
    ));
    let gate = gate_of(&script);
    let factory = rtmp_factory(port, &gate);
    let stats = factory.stats();
    let run = Running::start(
        Arc::new(factory),
        gammity_core::gate::SendGate::open(),
        "mock://rtmp-resolve-refused",
    )
    .await;
    assert!(wait_until(Duration::from_secs(15), || script.calls() >= 1).await);
    assert!(
        wait_until(Duration::from_secs(10), || stats
            .last_error()
            .is_some_and(|e| e.contains("not allowed")))
        .await,
        "{:?}",
        stats.last_error()
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(sink.accepted(), 0, "a connection was made");
    assert_eq!(stats.connections.get(), 0);
    assert!(sink.tried().is_empty());
    run.stop().await;
    assert_no_secret_in_logs();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srt_with_a_refused_address_makes_no_connection() {
    logs();
    let sink = SrtSink::start(&passphrase(7)).await;
    let script = Script::new(refused_target(
        format!("srt://127.0.0.1:{}", sink.port),
        AddressGuard::strict(),
    ));
    let gate = gate_of(&script);
    let factory = srt_factory(sink.port, &gate);
    let stats = factory.stats();
    let run = Running::start(
        Arc::new(factory),
        gammity_core::gate::SendGate::open(),
        "mock://srt-resolve-refused",
    )
    .await;
    assert!(wait_until(Duration::from_secs(15), || stats.attempts.get() >= 1).await);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(script.calls() >= 1);
    assert_eq!(stats.connections.get(), 0);
    assert!(sink.calls().is_empty(), "{:?}", sink.calls());
    run.stop().await;
    assert_no_secret_in_logs();
}

static GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn gate_now() -> u64 {
    GATE_NOW.load(Ordering::SeqCst)
}

/// A target for the configured host that carries only a key / a passphrase.
fn plain_target(key: Option<String>, pass: Option<String>) -> OutputResolveOutcome {
    OutputResolveOutcome::Resolved(Arc::new(ResolvedPushTarget {
        url: None,
        key,
        streamid: None,
        passphrase: pass,
        headers: Vec::new(),
        auth: None,
        valid_until: None,
        origin: TargetOrigin::Fresh,
        guard: AddressGuard::any(),
        same_host: true,
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passive_node_asks_no_hook_for_rtmp_and_srt() {
    logs();
    let gates = gammity_core::gate::Gates::new(gate_now);
    let rtmp_cell = gates.cell("s1/rtmp");
    let srt_cell = gates.cell("s1/srt");
    let (rtmp_sink, rtmp_port) = RtmpSink::start(&[key(3)]).await;
    let srt_sink = SrtSink::start(&passphrase(3)).await;
    let rtmp_script = Script::new(plain_target(Some(key(3)), None));
    let srt_script = Script::new(plain_target(None, Some(passphrase(3))));
    let rtmp = Running::start(
        Arc::new(rtmp_factory(rtmp_port, &gate_of(&rtmp_script))),
        gates.gate("s1/rtmp"),
        "mock://rtmp-resolve-passive",
    )
    .await;
    let srt = Running::start(
        Arc::new(srt_factory(srt_sink.port, &gate_of(&srt_script))),
        gates.gate("s1/srt"),
        "mock://srt-resolve-passive",
    )
    .await;
    // The gates are closed: no hook call and no connection.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(rtmp_script.calls(), 0);
    assert_eq!(srt_script.calls(), 0);
    assert_eq!(rtmp_sink.accepted(), 0);
    assert!(srt_sink.calls().is_empty());

    // The gates open: one call each, and the data flows under what the hook said.
    rtmp_cell.set_until(gate_now() + 600_000);
    srt_cell.set_until(gate_now() + 600_000);
    assert!(wait_until(Duration::from_secs(20), || rtmp_sink.videos(&key(3)) >= 10).await);
    assert!(
        wait_until(Duration::from_secs(20), || srt_sink
            .bytes_with(&passphrase(3))
            > 20_000)
        .await
    );
    assert_eq!(rtmp_script.calls(), 1);
    assert_eq!(srt_script.calls(), 1);
    rtmp.stop().await;
    srt.stop().await;
    assert_no_secret_in_logs();
}
