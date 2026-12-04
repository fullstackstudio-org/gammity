//! Tests of the hook engine against a scripted HTTP server on loopback.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::{Config, HookEndpoint, WebhookEvent};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::breaker::Breaker;
use super::exec::SCRIPTS_OFF;
use super::*;

/// One scripted answer.
#[derive(Debug, Clone)]
pub(super) struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    delay: Duration,
    /// Answered only once the gate has a permit (it stays open after that).
    gate: Option<Arc<tokio::sync::Semaphore>>,
}

impl Reply {
    pub(super) fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
            delay: Duration::ZERO,
            gate: None,
        }
    }

    pub(super) fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Holds the answer until `gate` gets a permit (`add_permits(1)` opens it for good).
    pub(super) fn held(mut self, gate: Arc<tokio::sync::Semaphore>) -> Self {
        self.gate = Some(gate);
        self
    }

    fn header(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }
}

/// A request the server received.
#[derive(Debug, Clone)]
pub(super) struct Seen {
    method: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub(super) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

#[derive(Clone)]
pub(super) struct Server {
    addr: std::net::SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    max_in_flight: Arc<AtomicUsize>,
}

impl Server {
    /// A server that answers request `n` (from 0) with `reply(n)`.
    pub(super) async fn start(reply: impl Fn(usize) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let reply = Arc::new(reply);
        let count = Arc::new(AtomicUsize::new(0));
        {
            let seen = Arc::clone(&seen);
            let max_in_flight = Arc::clone(&max_in_flight);
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let seen = Arc::clone(&seen);
                    let reply = Arc::clone(&reply);
                    let count = Arc::clone(&count);
                    let in_flight = Arc::clone(&in_flight);
                    let max_in_flight = Arc::clone(&max_in_flight);
                    tokio::spawn(async move {
                        let Some(request) = read_request(&mut socket).await else {
                            return;
                        };
                        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_in_flight.fetch_max(now, Ordering::SeqCst);
                        seen.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(request);
                        let r = reply(count.fetch_add(1, Ordering::SeqCst));
                        tokio::time::sleep(r.delay).await;
                        if let Some(gate) = &r.gate {
                            let _ = gate.acquire().await;
                        }
                        let mut head = format!(
                            "HTTP/1.1 {} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                            r.status,
                            r.body.len()
                        );
                        for (n, v) in &r.headers {
                            head.push_str(&format!("{n}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(&r.body).await;
                        let _ = socket.shutdown().await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
        }
        Self {
            addr,
            seen,
            max_in_flight,
        }
    }

    pub(super) async fn fixed(reply: Reply) -> Self {
        Self::start(move |_| reply.clone()).await
    }

    pub(super) fn url(&self) -> String {
        format!("http://{}/hook", self.addr)
    }

    pub(super) fn seen(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Seen> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let method = lines.next()?.split(' ').next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(n, _)| n == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Seen {
        method,
        headers,
        body,
    })
}

/// An `input_resolve` endpoint `provider` at `url` with the extra keys of `extra`.
fn resolve_hook(url: &str, extra: Value) -> HookEndpoint {
    let mut v = json!({ "type": "input_resolve", "id": "provider", "url": url });
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    serde_json::from_value(v).unwrap()
}

fn caller(def: &HookEndpoint) -> HookCaller {
    HookCaller::build(def, AlertSlot::default(), None)
}

fn fields() -> Value {
    json!({ "stream": "news", "input": "main", "type": "hls" })
}

/// A local port nobody listens on.
fn dead_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[tokio::test]
async fn a_call_follows_the_common_contract() {
    let secret = "test-secret-0123456789";
    let srv = Server::fixed(Reply::new(200, r#"{"url":"https://edge.example.net/x"}"#)).await;
    let def = resolve_hook(
        &srv.url(),
        json!({ "secret": secret, "headers": { "X-Api-Key": "key-123" } }),
    );
    let c = caller(&def);
    let answer = c.call(&fields(), CallOpts::resolve()).await.unwrap();
    assert_eq!(
        answer,
        HookAnswer::Answer(br#"{"url":"https://edge.example.net/x"}"#.to_vec())
    );
    let seen = &srv.seen()[0];
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(seen.header("x-gammity-hook"), Some("input.resolve"));
    assert_eq!(seen.header("x-gammity-hook-version"), Some("1"));
    assert_eq!(seen.header("x-api-key"), Some("key-123"));
    assert!(seen.header("user-agent").unwrap().starts_with("gammity/"));
    let body = seen.json();
    assert_eq!(body["hook"], "input.resolve");
    assert_eq!(body["v"], 1);
    assert_eq!(body["stream"], "news");
    assert_eq!(body["gammity_version"], env!("CARGO_PKG_VERSION"));
    assert!(body["time"].as_str().unwrap().ends_with('Z'));
    assert!(body.get("test").is_none());
    assert_eq!(
        Some(body["id"].as_str().unwrap()),
        seen.header("x-gammity-delivery")
    );
    // The signature is over "<t>.<raw body>".
    let signature = seen.header("x-gammity-signature").unwrap();
    let t: u64 = signature
        .strip_prefix("t=")
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.parse().ok())
        .unwrap();
    assert_eq!(signature, sign::signature(secret.as_bytes(), t, &seen.body));
    assert!(t.abs_diff(sign::unix_now()) < 60);
    // Without a secret there is no signature.
    let srv = Server::fixed(Reply::new(204, "")).await;
    caller(&resolve_hook(&srv.url(), json!({})))
        .call(&fields(), CallOpts::resolve())
        .await
        .unwrap();
    assert!(srv.seen()[0].header("x-gammity-signature").is_none());
}

#[tokio::test]
async fn the_status_decides_the_outcome() {
    let cases: Vec<(Reply, Result<HookAnswer, HookFailure>)> = vec![
        (
            Reply::new(200, r#"{"url":"u"}"#),
            Ok(HookAnswer::Answer(br#"{"url":"u"}"#.to_vec())),
        ),
        (Reply::new(200, ""), Ok(HookAnswer::NoOpinion)),
        (Reply::new(200, " {} "), Ok(HookAnswer::NoOpinion)),
        (Reply::new(204, ""), Ok(HookAnswer::NoOpinion)),
        (
            Reply::new(403, r#"{"reason":"channel not licensed"}"#),
            Ok(HookAnswer::Refused {
                status: 403,
                reason: Some("channel not licensed".into()),
            }),
        ),
        (
            Reply::new(404, ""),
            Ok(HookAnswer::Refused {
                status: 404,
                reason: None,
            }),
        ),
        (
            Reply::new(429, "{broken"),
            Ok(HookAnswer::Refused {
                status: 429,
                reason: None,
            }),
        ),
        (Reply::new(500, "oops"), Err(HookFailure::Status(500))),
        (Reply::new(503, ""), Err(HookFailure::Status(503))),
        (Reply::new(201, "{}"), Err(HookFailure::Status(201))),
        (
            Reply::new(200, "[1,2]"),
            Err(HookFailure::BadBody(
                "the answer is not a JSON object".into(),
            )),
        ),
        (
            Reply::new(200, r#"{"url":"#),
            Err(HookFailure::BadBody("the answer is not valid JSON".into())),
        ),
    ];
    for (reply, expected) in cases {
        let status = reply.status;
        let srv = Server::fixed(reply).await;
        let got = caller(&resolve_hook(&srv.url(), json!({})))
            .call(&fields(), CallOpts::resolve())
            .await;
        assert_eq!(got, expected, "status {status}");
    }
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let srv = Server::start(|_| Reply::new(302, "")).await;
    let location = format!("{}/elsewhere", srv.url());
    let srv2 =
        Server::start(move |_| Reply::new(302, "").header("location", location.clone())).await;
    let got = caller(&resolve_hook(&srv2.url(), json!({})))
        .call(&fields(), CallOpts::resolve())
        .await;
    assert_eq!(got, Err(HookFailure::Status(302)));
    assert_eq!(srv2.seen().len(), 1);
    assert!(srv.seen().is_empty());
}

#[tokio::test]
async fn a_transport_error_has_no_url() {
    let url = format!("http://127.0.0.1:{}/hook?token=sekrit", dead_port());
    let got = caller(&resolve_hook(&url, json!({})))
        .call(&fields(), CallOpts::resolve())
        .await;
    let Err(HookFailure::Transport(message)) = got else {
        panic!("expected a transport error, got {got:?}");
    };
    assert!(!message.contains("sekrit"), "{message}");
    assert!(!message.contains("127.0.0.1"), "{message}");
}

#[tokio::test]
async fn a_slow_hook_times_out() {
    let srv = Server::fixed(Reply::new(200, "{}").delayed(Duration::from_secs(3))).await;
    let c = caller(&resolve_hook(&srv.url(), json!({ "timeout_ms": 150 })));
    let started = Instant::now();
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Err(HookFailure::Timeout)
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    let stats = c.stats().snapshot();
    assert_eq!((stats.calls, stats.timeouts), (1, 1));
    assert_eq!(stats.last_error.unwrap().message, "no answer in time");
    assert_eq!(c.state(), HookState::Failing);
}

#[tokio::test]
async fn the_answer_cap_is_the_default_or_raised_per_call() {
    let big = format!(r#"{{"programmes":"{}"}}"#, "x".repeat(70 * 1024));
    let srv = Server::fixed(Reply::new(200, big.clone())).await;
    let c = caller(&resolve_hook(&srv.url(), json!({})));
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Err(HookFailure::TooLarge)
    );
    // The cap of `epg.fetch`: the bytes come back unparsed for the caller.
    assert_eq!(
        c.call(&fields(), CallOpts::epg()).await,
        Ok(HookAnswer::Answer(big.clone().into_bytes()))
    );
    let mut opts = CallOpts::resolve();
    opts.answer_cap = 70 * 1024;
    assert_eq!(c.call(&fields(), opts).await, Err(HookFailure::TooLarge));
}

#[tokio::test]
async fn concurrency_is_limited_and_waiting_calls_queue() {
    let srv = Server::fixed(Reply::new(204, "").delayed(Duration::from_millis(200))).await;
    let c = Arc::new(caller(&resolve_hook(
        &srv.url(),
        json!({ "max_concurrency": 2 }),
    )));
    let calls: Vec<_> = (0..6)
        .map(|_| {
            let c = Arc::clone(&c);
            tokio::spawn(async move { c.call(&fields(), CallOpts::resolve()).await })
        })
        .collect();
    for call in calls {
        assert_eq!(call.await.unwrap(), Ok(HookAnswer::NoOpinion));
    }
    assert_eq!(srv.max_in_flight.load(Ordering::SeqCst), 2);
    assert_eq!(srv.seen().len(), 6);
    assert_eq!(c.stats().snapshot().in_flight, 0);
}

#[tokio::test]
async fn a_separate_slot_wait_ends_without_a_request_and_without_a_breaker_failure() {
    let srv = Server::fixed(Reply::new(204, "").delayed(Duration::from_millis(600))).await;
    let c = Arc::new(caller(&resolve_hook(
        &srv.url(),
        json!({ "max_concurrency": 1, "timeout_ms": 5000 }),
    )));
    let first = {
        let c = Arc::clone(&c);
        tokio::spawn(async move { c.call(&fields(), CallOpts::resolve()).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut opts = CallOpts::resolve();
    opts.slot_wait = SlotWait::Separate(Duration::from_millis(100));
    assert_eq!(c.call(&fields(), opts).await, Err(HookFailure::Timeout));
    assert_eq!(first.await.unwrap(), Ok(HookAnswer::NoOpinion));
    assert_eq!(srv.seen().len(), 1);
    assert_eq!(c.breaker_state().consecutive_failures(), 0);
    assert_eq!(c.stats().snapshot().timeouts, 1);
}

#[tokio::test]
async fn the_slot_wait_counts_inside_the_timeout_or_on_top_of_it() {
    // Every request takes 600 ms; one slot; timeout 1000 ms. A second call waits 600 ms for
    // the slot and then needs 600 ms more.
    let srv = Server::fixed(Reply::new(204, "").delayed(Duration::from_millis(600))).await;
    let c = Arc::new(caller(&resolve_hook(
        &srv.url(),
        json!({ "max_concurrency": 1, "timeout_ms": 1000 }),
    )));
    for (opts, expected) in [
        (CallOpts::validate(), Err(HookFailure::Timeout)),
        (CallOpts::resolve(), Ok(HookAnswer::NoOpinion)),
    ] {
        let first = {
            let c = Arc::clone(&c);
            tokio::spawn(async move { c.call(&fields(), CallOpts::resolve()).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        assert_eq!(c.call(&fields(), opts).await, expected, "{opts:?}");
        let took = started.elapsed();
        match opts.slot_wait {
            // The whole call, slot wait included, is bounded by timeout_ms.
            SlotWait::WithinTimeout => assert!(took < Duration::from_millis(1100), "{took:?}"),
            SlotWait::Separate(_) => assert!(took > Duration::from_millis(1000), "{took:?}"),
        }
        assert_eq!(first.await.unwrap(), Ok(HookAnswer::NoOpinion));
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
}

#[tokio::test]
async fn the_breaker_opens_alerts_once_and_closes_after_a_good_trial() {
    // Five failures, then answers.
    let srv = Server::start(|n| {
        if n < 5 {
            Reply::new(500, "")
        } else {
            Reply::new(204, "")
        }
    })
    .await;
    let bus = AlertBus::new();
    let mut events = bus.subscribe();
    let alerts = AlertSlot::default();
    alerts.set(bus);
    let c = HookCaller::build_with(
        &resolve_hook(&srv.url(), json!({})),
        alerts,
        Breaker::with_timing(Duration::from_millis(300), Duration::from_secs(1)),
        None,
    );
    for _ in 0..5 {
        assert_eq!(
            c.call(&fields(), CallOpts::resolve()).await,
            Err(HookFailure::Status(500))
        );
    }
    assert_eq!(c.state(), HookState::Open);
    // Open: fails at once, nothing is sent.
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Err(HookFailure::BreakerOpen)
    );
    assert_eq!(srv.seen().len(), 5);
    let failing = events.try_recv().unwrap();
    assert_eq!(failing.kind, WebhookEvent::HookFailing);
    assert_eq!(failing.input.as_deref(), Some("provider"));
    assert_eq!(failing.stream, "");
    assert_eq!(
        failing.reason.as_deref(),
        Some("unexpected HTTP status 500")
    );
    assert!(events.try_recv().is_err());
    // A test call goes past the open breaker and does not close it.
    assert_eq!(
        c.call(&fields(), CallOpts::resolve().as_test()).await,
        Ok(HookAnswer::NoOpinion)
    );
    assert_eq!(c.state(), HookState::Open);
    // After the open time one trial goes out; it works and closes the breaker.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Ok(HookAnswer::NoOpinion)
    );
    assert_eq!(c.state(), HookState::Ok);
    let recovered = events.try_recv().unwrap();
    assert_eq!(recovered.kind, WebhookEvent::HookRecovered);
    assert_eq!(recovered.input.as_deref(), Some("provider"));
    let stats = c.stats().snapshot();
    assert_eq!(
        (stats.calls, stats.errors, stats.breaker_open, stats.ok),
        (7, 5, 1, 1)
    );
}

#[tokio::test]
async fn a_failed_trial_reopens_without_a_second_alert() {
    let srv = Server::fixed(Reply::new(500, "")).await;
    let bus = AlertBus::new();
    let mut events = bus.subscribe();
    let alerts = AlertSlot::default();
    alerts.set(bus);
    let c = HookCaller::build_with(
        &resolve_hook(&srv.url(), json!({})),
        alerts,
        Breaker::with_timing(Duration::from_millis(100), Duration::from_secs(1)),
        None,
    );
    for _ in 0..5 {
        let _ = c.call(&fields(), CallOpts::resolve()).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    // The trial fails: open again, for twice as long.
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Err(HookFailure::Status(500))
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Err(HookFailure::BreakerOpen)
    );
    assert_eq!(events.try_recv().unwrap().kind, WebhookEvent::HookFailing);
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn refusals_do_not_open_the_breaker() {
    let srv = Server::fixed(Reply::new(403, "")).await;
    let c = caller(&resolve_hook(&srv.url(), json!({})));
    for _ in 0..8 {
        assert!(matches!(
            c.call(&fields(), CallOpts::resolve()).await,
            Ok(HookAnswer::Refused { status: 403, .. })
        ));
    }
    assert_eq!(c.state(), HookState::Ok);
    assert_eq!(c.stats().snapshot().refused, 8);
}

#[tokio::test]
async fn a_test_call_is_marked_and_not_counted() {
    let srv = Server::fixed(Reply::new(204, "")).await;
    let c = caller(&resolve_hook(&srv.url(), json!({})));
    c.call(&fields(), CallOpts::resolve().as_test())
        .await
        .unwrap();
    assert_eq!(srv.seen()[0].json()["test"], true);
    assert_eq!(c.stats().snapshot().calls, 0);
    assert_eq!(c.state(), HookState::Idle);
}

#[tokio::test]
async fn a_broken_definition_never_calls() {
    let srv = Server::fixed(Reply::new(204, "")).await;
    let def = resolve_hook(
        &srv.url(),
        json!({ "headers": { "X-Api-Key": "${env:GAMMITY_HOOKS_TEST_SURELY_UNSET}" } }),
    );
    let c = caller(&def);
    let Err(HookFailure::Broken(why)) = c.call(&fields(), CallOpts::resolve()).await else {
        panic!("expected a broken hook");
    };
    assert!(why.contains("X-Api-Key"), "{why}");
    assert_eq!(c.state(), HookState::Broken);
    assert_eq!(c.broken().as_deref(), Some(why.as_str()));
    assert!(srv.seen().is_empty());
    assert_eq!(c.stats().snapshot().errors, 1);
    // A script endpoint while the switch is off.
    let script: HookEndpoint = serde_json::from_value(json!({
        "type": "epg_fetch", "id": "guide", "exec": { "file": "guide.py" }
    }))
    .unwrap();
    let c = caller(&script);
    assert_eq!(
        c.call(&json!({}), CallOpts::epg()).await,
        Err(HookFailure::Broken(SCRIPTS_OFF.into()))
    );
    assert_eq!(c.transport_name(), "script");
    assert_eq!(c.state(), HookState::Broken);
}

fn config(b_timeout: u32, with_b: bool) -> Arc<Config> {
    let b = if with_b {
        format!(
            r#", {{ "type": "config_validate", "id": "b", "url": "http://127.0.0.1:9/b", "timeout_ms": {b_timeout}, "enabled": false }}"#
        )
    } else {
        String::new()
    };
    Arc::new(
        gammity_config::parse_str(&format!(
            r#"{{ "version": 1, "hooks": {{ "endpoints": [
                {{ "type": "input_resolve", "id": "a", "url": "http://127.0.0.1:9/a" }}{b}
            ] }} }}"#
        ))
        .unwrap(),
    )
}

#[test]
fn the_set_keeps_unchanged_callers_and_rebuilds_changed_ones() {
    let set = HookSet::default();
    let first = config(1000, true);
    let a1 = set.get(&first, "a").unwrap();
    let b1 = set.get(&first, "b").unwrap();
    assert!(set.get(&first, "c").is_none());
    a1.stats().note_cache_hit();
    // A change of `b` only: `a` keeps its caller (and its counters).
    let second = config(2000, true);
    let a2 = set.get(&second, "a").unwrap();
    assert!(Arc::ptr_eq(&a1, &a2));
    assert_eq!(a2.stats().snapshot().cache_hits, 1);
    assert!(!Arc::ptr_eq(&b1, &set.get(&second, "b").unwrap()));
    // An equal config that is a new allocation changes nothing.
    let third = config(2000, true);
    assert!(Arc::ptr_eq(&a1, &set.get(&third, "a").unwrap()));
    let snapshot = set.snapshot(&third);
    assert_eq!(
        snapshot.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(snapshot[0].kind, "input_resolve");
    assert_eq!(snapshot[0].transport, "http");
    assert_eq!(snapshot[0].state, HookState::Idle);
    assert!(!snapshot[1].enabled);
    // A removed endpoint is gone.
    let fourth = config(2000, false);
    assert!(set.get(&fourth, "b").is_none());
    assert!(Arc::ptr_eq(&a1, &set.get(&fourth, "a").unwrap()));
}

/// A `session_events` endpoint at `url`.
fn session_hook(url: &str) -> HookEndpoint {
    serde_json::from_value(json!({ "type": "session_events", "id": "billing", "url": url }))
        .unwrap()
}

#[tokio::test]
async fn a_notify_call_is_acknowledged_by_any_2xx() {
    for status in [200, 201, 202, 204] {
        // Whatever the body: it is ignored.
        let srv = Server::fixed(Reply::new(status, "not json")).await;
        let c = caller(&session_hook(&srv.url()));
        assert_eq!(
            c.call(&json!({ "events": [] }), CallOpts::notify()).await,
            Ok(HookAnswer::NoOpinion),
            "{status}"
        );
        let seen = &srv.seen()[0];
        assert_eq!(seen.header("x-gammity-hook"), Some("session.events"));
        assert_eq!(seen.json()["hook"], "session.events");
        assert_eq!(c.stats().snapshot().ok, 1);
    }
}

#[tokio::test]
async fn a_notify_call_retries_408_429_and_5xx_and_drops_on_other_4xx() {
    for status in [408, 429, 500, 503] {
        let srv = Server::fixed(Reply::new(status, "")).await;
        let c = caller(&session_hook(&srv.url()));
        assert_eq!(
            c.call(&json!({ "events": [] }), CallOpts::notify()).await,
            Err(HookFailure::Status(status)),
            "{status}"
        );
        assert_eq!(
            c.state(),
            HookState::Failing,
            "{status} counts as a failure"
        );
    }
    let srv = Server::fixed(Reply::new(400, r#"{"reason":"bad batch"}"#)).await;
    let c = caller(&session_hook(&srv.url()));
    assert_eq!(
        c.call(&json!({ "events": [] }), CallOpts::notify()).await,
        Ok(HookAnswer::Refused {
            status: 400,
            reason: Some("bad batch".to_owned())
        })
    );
    // A decision call keeps the round 1 table: 429 is a refusal, a 2xx other than 200 and
    // 204 is a failure.
    let srv = Server::fixed(Reply::new(429, "")).await;
    let c = caller(&resolve_hook(&srv.url(), json!({})));
    assert!(matches!(
        c.call(&fields(), CallOpts::resolve()).await,
        Ok(HookAnswer::Refused { status: 429, .. })
    ));
    let srv = Server::fixed(Reply::new(202, "")).await;
    let c = caller(&resolve_hook(&srv.url(), json!({})));
    assert_eq!(
        c.call(&fields(), CallOpts::resolve()).await,
        Err(HookFailure::Status(202))
    );
}

#[tokio::test]
async fn the_new_call_options() {
    assert_eq!(CallOpts::output_resolve(), CallOpts::resolve());
    let notify = CallOpts::notify();
    assert!(notify.notify && !notify.test);
    assert_eq!(notify.slot_wait, SlotWait::WithinTimeout);
    assert_eq!(notify.answer_cap, DEFAULT_ANSWER_CAP);
    let discover = CallOpts::discover();
    assert!(!discover.notify);
    assert_eq!(discover.slot_wait, SlotWait::WithinTimeout);
    assert_eq!(discover.answer_cap, DISCOVER_ANSWER_CAP);
    assert!(!CallOpts::resolve().notify && !CallOpts::epg().notify);
    // A `source_discover` answer above the default cap comes back unparsed.
    let big = format!(r#"{{"channels":[],"pad":"{}"}}"#, "x".repeat(70 * 1024));
    let srv = Server::fixed(Reply::new(200, big.clone())).await;
    let def: HookEndpoint = serde_json::from_value(
        json!({ "type": "source_discover", "id": "channels", "url": srv.url() }),
    )
    .unwrap();
    let c = caller(&def);
    assert_eq!(
        c.call(&json!({ "source": "a" }), CallOpts::discover())
            .await,
        Ok(HookAnswer::Answer(big.into_bytes()))
    );
    assert_eq!(
        srv.seen()[0].header("x-gammity-hook"),
        Some("source.discover")
    );
    // An `output_resolve` endpoint names its own hook point.
    let srv = Server::fixed(Reply::new(204, "")).await;
    let def: HookEndpoint = serde_json::from_value(
        json!({ "type": "output_resolve", "id": "vault", "url": srv.url() }),
    )
    .unwrap();
    assert_eq!(
        caller(&def)
            .call(&json!({ "stream": "news" }), CallOpts::output_resolve())
            .await,
        Ok(HookAnswer::NoOpinion)
    );
    assert_eq!(
        srv.seen()[0].header("x-gammity-hook"),
        Some("output.resolve")
    );
}
