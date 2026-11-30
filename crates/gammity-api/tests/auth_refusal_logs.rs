//! Every refusal of the access policy is one `warn` line with the backend, stream, output,
//! protocol, client address, user agent, the HTTP status of the backend (or `error` or
//! `timeout`), the reason and whether the answer was cached, and it never holds a credential.
//! A test binary of its own, because the log capture uses a thread-local subscriber.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use gammity_api::auth::refusal::{RefusalLog, Source, WINDOW};
use gammity_api::{LogBuffer, LogFilter, PolicyDecider};
use gammity_config::ConfigStore;
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};
use gammity_core::{OutputId, StreamId};
use tracing_subscriber::layer::SubscriberExt;

const SECRETS: [&str; 5] = [
    "tok-secret-1",
    "hdr-secret-2",
    "url-secret-3",
    "pw-secret-4",
    "val-secret-5",
];

async fn http_server(status: Arc<AtomicU16>, delay: Duration) -> SocketAddr {
    let app = axum::Router::new().fallback(move || {
        let status = Arc::clone(&status);
        async move {
            tokio::time::sleep(delay).await;
            (
                StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap(),
                r#"{"reason":"plan expired"}"#,
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn store(addr: SocketAddr, tag: &str) -> ConfigStore {
    let dir = std::env::temp_dir().join(format!("gammity-refusal-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let input = r#"{ "type": "udp", "id": "i", "address": "239.0.0.1", "port": 1234 }"#;
    std::fs::write(
        &path,
        format!(
            r#"{{ "version": 1,
              "auth": {{ "backends": [
                {{ "type": "http", "id": "php", "url": "http://{addr}/check?key=url-secret-3",
                   "headers": {{ "X-Key": "hdr-secret-2" }}, "timeout_ms": 300 }},
                {{ "type": "static", "id": "list",
                   "tokens": [{{ "token": "tok-secret-1", "streams": ["s_static"] }}],
                   "users": [{{ "name": "ann", "password": "pw-secret-4" }}] }}
              ] }},
              "streams": [
                {{ "id": "s_allow", "inputs": [{input}], "play": {{ "allow": ["10.0.0.0/8"] }} }},
                {{ "id": "s_user", "inputs": [{input}], "play": {{ "require": "user" }} }},
                {{ "id": "s_http", "inputs": [{input}], "play": {{ "backend": "php" }} }},
                {{ "id": "s_static", "inputs": [{input}], "play": {{ "backend": "list" }} }}
              ] }}"#
        ),
    )
    .unwrap();
    ConfigStore::open(&path).unwrap()
}

fn request(stream: &str, ip: &str) -> AccessRequest {
    let mut r = AccessRequest::new(
        StreamId::new(stream),
        OutputId::new("play"),
        AccessProtocol::HttpTs,
    );
    r.ip = Some(ip.parse().unwrap());
    r.user_agent = Some("VLC/3.0 (test)".into());
    r.token = Some("tok-secret-1".into());
    r.query = vec![
        ("token".into(), "tok-secret-1".into()),
        ("box".into(), "val-secret-5".into()),
        ("password".into(), "pw-secret-4".into()),
    ];
    r
}

fn refusals(logs: &LogBuffer) -> Vec<String> {
    logs.tail(&LogFilter::default(), 100_000)
        .iter()
        .filter(|l| l.message.starts_with("access refused"))
        // The `stream` field is the stream of the line (so the dashboard can filter on it).
        .map(|l| format!("stream={} {}", l.stream.as_deref().unwrap_or(""), l.message))
        .collect()
}

fn has(line: &str, needle: &str) -> bool {
    line.contains(needle)
}

/// Current-thread runtime: every task runs on this thread, so the thread-local subscriber
/// sees all events.
#[tokio::test]
async fn every_refusal_is_logged_with_its_details_and_no_secrets() {
    let logs = LogBuffer::new(100_000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);

    let status = Arc::new(AtomicU16::new(403));
    let addr = http_server(Arc::clone(&status), Duration::ZERO).await;
    let decider = PolicyDecider::new(store(addr, "all"));

    // The allow list.
    let d = decider.decide(&request("s_allow", "203.0.113.9")).await;
    assert!(!d.allow);
    // A login that is missing.
    assert!(
        !decider
            .decide(&request("s_user", "203.0.113.9"))
            .await
            .allow
    );
    // The HTTP backend: a fresh 403 with its reason, then the same answer from the cache.
    assert!(
        !decider
            .decide(&request("s_http", "203.0.113.9"))
            .await
            .allow
    );
    assert!(
        !decider
            .decide(&request("s_http", "203.0.113.9"))
            .await
            .allow
    );
    // A static backend: a token for another stream.
    let d = decider.decide(&request("s_http", "198.51.100.1")).await;
    assert!(!d.allow);
    let mut other = request("s_static", "203.0.113.9");
    other.token = Some("wrong".into());
    assert!(!decider.decide(&other).await.allow);
    // An HTTP answer that is neither 200 nor 4xx follows on_error (deny).
    status.store(500, Ordering::SeqCst);
    assert!(!decider.decide(&request("s_http", "192.0.2.77")).await.allow);

    let lines = refusals(&logs);
    let find = |needle: &str| -> &String {
        lines
            .iter()
            .find(|l| has(l, needle))
            .unwrap_or_else(|| panic!("no refusal line with {needle}: {lines:#?}"))
    };

    let allow = find("source=allow_list");
    for part in [
        "stream=s_allow",
        "output=play",
        "protocol=http_ts",
        "ip=203.0.113.9",
        "ua=VLC/3.0 (test)",
        "client_status=403",
        "reason=address not allowed",
        "query=token,box,password",
    ] {
        assert!(has(allow, part), "{part} missing in {allow}");
    }
    assert!(has(find("source=require_user"), "client_status=401"));

    let fresh = lines
        .iter()
        .find(|l| has(l, "source=http") && has(l, "status=403") && has(l, "cached=false"))
        .expect("the fresh 403 is logged");
    for part in [
        "backend=php",
        "stream=s_http",
        "ip=203.0.113.9",
        "reason=plan expired",
        "client_status=403",
        "on_error=false",
    ] {
        assert!(has(fresh, part), "{part} missing in {fresh}");
    }
    assert!(
        lines
            .iter()
            .any(|l| has(l, "source=http") && has(l, "cached=true") && has(l, "status=403")),
        "the cached refusal is logged as cached: {lines:#?}"
    );
    let stat = find("source=static");
    assert!(
        has(stat, "backend=list") && has(stat, "stream=s_static"),
        "{stat}"
    );
    let on_error = lines
        .iter()
        .find(|l| has(l, "status=500"))
        .expect("the 500 is logged");
    assert!(
        has(on_error, "on_error=true") && has(on_error, "backend=php"),
        "{on_error}"
    );

    // No credential in any line: not the token, the password, the value of a parameter, the
    // value of a header or the key in the URL.
    for line in logs
        .tail(&LogFilter::default(), 100_000)
        .iter()
        .map(|l| serde_json::to_string(&**l).unwrap())
    {
        for secret in SECRETS {
            assert!(!line.contains(secret), "{secret} leaked: {line}");
        }
    }
}

/// A playlist filters its entries with the same decider: an entry the client may not play is
/// just left out, and that is not a blocked client.
#[tokio::test]
async fn listing_probes_log_nothing_but_a_real_request_does() {
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let addr = http_server(Arc::new(AtomicU16::new(403)), Duration::ZERO).await;
    let decider = PolicyDecider::new(store(addr, "listing"));
    // A token scoped to `s_static` fetching the playlist: every other entry is refused.
    for stream in ["s_allow", "s_user", "s_http", "s_static"] {
        let mut r = request(stream, "203.0.113.9");
        r.probe = true;
        r.listing = true;
        let d = decider.decide(&r).await;
        assert_eq!(d.allow, stream == "s_static", "{stream}");
    }
    assert!(refusals(&logs).is_empty(), "{:#?}", refusals(&logs));
    // The same refusal of a real request is logged, and so is a HEAD probe.
    assert!(
        !decider
            .decide(&request("s_allow", "203.0.113.9"))
            .await
            .allow
    );
    let mut head = request("s_user", "203.0.113.9");
    head.probe = true;
    assert!(!decider.decide(&head).await.allow);
    assert_eq!(refusals(&logs).len(), 2);
}

/// Many clients cannot flood the log either: at most `MAX_PER_SECOND` lines per second, and the
/// next line says how many were left out. A bare key that looks like a token is not logged.
#[test]
fn the_log_has_a_global_cap_and_hides_secret_looking_names() {
    use gammity_api::auth::refusal::MAX_PER_SECOND;
    let logs = LogBuffer::new(10_000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let log = RefusalLog::default();
    let denied = Decision::forbidden("address not allowed");
    let source = Source::policy("allow_list");
    // 100 different clients in the same instant.
    for n in 0..100 {
        log.log(
            &request("s_allow", &format!("203.0.113.{n}")),
            &denied,
            &source,
        );
    }
    let lines = refusals(&logs);
    assert_eq!(
        lines.len(),
        MAX_PER_SECOND as usize,
        "{} lines",
        lines.len()
    );

    // A bare key that is a token, and a very long name, are not shown; normal names are.
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _inner = tracing::subscriber::set_default(subscriber);
    let log = RefusalLog::default();
    let mut r = request("s_allow", "203.0.113.9");
    r.query = vec![
        ("token".into(), "tok-secret-1".into()),
        ("0f3a9c1d27b4e5f68a90b1c2d3e4f506".into(), String::new()),
        ("x".repeat(60), String::new()),
        ("box".into(), "7".into()),
    ];
    log.log(&r, &denied, &source);
    let line = &refusals(&logs)[0];
    assert!(has(line, "query=token,<redacted>,box"), "{line}");
    assert!(!has(line, "0f3a9c1d27b4e5f6"), "{line}");
}

#[tokio::test]
async fn a_slow_backend_is_logged_as_a_timeout() {
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let addr = http_server(Arc::new(AtomicU16::new(200)), Duration::from_secs(5)).await;
    let decider = PolicyDecider::new(store(addr, "slow"));
    assert!(
        !decider
            .decide(&request("s_http", "203.0.113.9"))
            .await
            .allow
    );
    let lines = refusals(&logs);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert!(
        has(&lines[0], "status=timeout") && has(&lines[0], "on_error=true"),
        "{}",
        lines[0]
    );
}

#[tokio::test]
async fn a_dead_backend_is_logged_as_an_error() {
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let addr = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap()
    };
    let decider = PolicyDecider::new(store(addr, "dead"));
    assert!(
        !decider
            .decide(&request("s_http", "203.0.113.9"))
            .await
            .allow
    );
    let lines = refusals(&logs);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert!(
        has(&lines[0], "status=error") && has(&lines[0], "on_error=true"),
        "{}",
        lines[0]
    );
}

/// A client that retries every second does not flood the log: identical refusals are logged
/// once per window, and the next one says how many were left out.
#[test]
fn identical_refusals_are_rate_limited_per_client() {
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let log = RefusalLog::default();
    let denied = Decision::forbidden("address not allowed");
    let a = request("s_allow", "203.0.113.9");
    let b = request("s_allow", "203.0.113.10");
    let source = Source::policy("allow_list");
    for _ in 0..50 {
        log.log(&a, &denied, &source);
    }
    // Another client is another line.
    log.log(&b, &denied, &source);
    assert_eq!(refusals(&logs).len(), 2);
    assert!(WINDOW >= Duration::from_secs(1));
}
