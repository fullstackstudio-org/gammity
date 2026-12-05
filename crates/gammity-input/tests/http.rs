//! HTTP-TS source against a tiny local server (plain TCP, hand-written HTTP/1.1 responses so
//! the test controls exactly when a connection is dropped).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{collect, fixture, registry, subscribe};
use gammity_config::Secret;
use gammity_config::model::HttpInput;
use gammity_input::HttpFactory;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What the server saw and did.
#[derive(Default)]
struct Server {
    /// Raw request heads, in order of arrival.
    requests: Mutex<Vec<String>>,
    /// Number of `/ts` requests handled.
    ts_requests: AtomicUsize,
    /// Number of `/loop` requests (a redirect to itself).
    loop_requests: AtomicUsize,
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
            break;
        }
        head.push(byte[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

async fn handle(mut stream: TcpStream, server: Arc<Server>, data: Arc<Vec<u8>>) {
    let head = read_head(&mut stream).await;
    let path = head
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    server.requests.lock().unwrap().push(head);
    match path.as_str() {
        "/loop" => {
            server.loop_requests.fetch_add(1, Ordering::SeqCst);
            let _ = stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
        "/start" => {
            let _ = stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: /ts\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
        "/to-loopback" => {
            // A redirect to the loopback literal of this same server.
            let port = stream.local_addr().map(|a| a.port()).unwrap_or_default();
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/ts\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
        "/ts" => {
            let n = server.ts_requests.fetch_add(1, Ordering::SeqCst);
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n",
                )
                .await;
            if n == 0 {
                // First connection: half of the file, then the server drops the connection.
                let half = data.len() / 2 / 188 * 188;
                let _ = stream.write_all(&data[..half]).await;
                let _ = stream.shutdown().await;
            } else {
                let _ = stream.write_all(&data).await;
                // Keep the connection open like a live stream.
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
        _ => {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    }
}

async fn start_server(data: Arc<Vec<u8>>) -> (u16, Arc<Server>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = Arc::new(Server::default());
    let shared = Arc::clone(&server);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(handle(stream, Arc::clone(&shared), Arc::clone(&data)));
        }
    });
    (port, server)
}

fn http_input(port: u16, path: &str) -> HttpInput {
    let mut input: HttpInput = serde_json::from_value(serde_json::json!({
        "id": "h",
        "url": format!("http://127.0.0.1:{port}{path}"),
        "reconnect_delay_s": 0,
        "user_agent": "gammity-test/1",
    }))
    .unwrap();
    input
        .headers
        .insert("X-Test".into(), Secret::new("secret-value"));
    input
}

#[tokio::test(flavor = "multi_thread")]
async fn follows_redirect_sends_headers_and_reconnects_after_a_drop() {
    let data = Arc::new(fixture());
    let (port, server) = start_server(Arc::clone(&data)).await;
    let factory = HttpFactory::new(&http_input(port, "/start")).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);

    // First connection delivers half the file, then it is dropped; the source reconnects and
    // gets the whole file.
    let half = data.len() / 2 / 188 * 188;
    let want_len = half + data.len();
    let (got, _, _) = collect(&mut sub, want_len, Duration::from_secs(15)).await;
    assert_eq!(got.len(), want_len);
    assert!(got[..half] == data[..half], "first connection differs");
    assert!(got[half..] == data[..], "data after the reconnect differs");

    assert!(server.ts_requests.load(Ordering::SeqCst) >= 2);
    assert!(stats.disconnects.get() >= 1);
    assert!(stats.connections.get() >= 2);
    let requests = server.requests.lock().unwrap();
    assert!(requests.len() >= 3, "start + two /ts requests expected");
    for head in requests.iter() {
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("user-agent: gammity-test/1"), "{head}");
        assert!(lower.contains("x-test: secret-value"), "{head}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_status_is_retried_not_fatal() {
    let data = Arc::new(fixture());
    let (port, server) = start_server(data).await;
    let mut input = http_input(port, "/missing");
    input.headers.clear();
    let factory = HttpFactory::new(&input).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let _sub = subscribe(&registry, factory);

    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(
        stats.attempts.get() >= 2,
        "attempts: {}",
        stats.attempts.get()
    );
    assert_eq!(stats.connections.get(), 0);
    assert!(server.requests.lock().unwrap().len() >= 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn follows_at_most_five_redirects() {
    let data = Arc::new(fixture());
    let (port, server) = start_server(data).await;
    let mut input = http_input(port, "/loop");
    input.headers.clear();
    // One attempt only within the test window.
    input.reconnect_delay_s = 60;
    let factory = HttpFactory::new(&input).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let _sub = subscribe(&registry, factory);

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while stats.disconnects.get() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(stats.disconnects.get(), 1, "the attempt must fail");
    assert_eq!(stats.connections.get(), 0);
    // The original request plus five redirects.
    assert_eq!(server.loop_requests.load(Ordering::SeqCst), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn ua_option_in_the_url_is_sent_as_user_agent() {
    let data = Arc::new(fixture());
    let (port, server) = start_server(Arc::clone(&data)).await;
    // The URL form goes through the real config loader, like a config file would.
    let config = gammity_config::load_value(&serde_json::json!({
        "version": 1,
        "streams": [{
            "id": "a",
            "inputs": [{
                "id": "h", "type": "http",
                "url": format!("http://127.0.0.1:{port}/ts#ua=Astra/Test%201.0&timeout=7"),
                "reconnect_delay_s": 0
            }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }]
    }))
    .unwrap()
    .config;
    let gammity_config::model::Input::Http(input) = &config.streams[0].inputs[0] else {
        panic!("not an http input");
    };
    assert_eq!(input.timeout_s, Some(7));
    assert_eq!(input.url, format!("http://127.0.0.1:{port}/ts"));

    let factory = HttpFactory::new(input).unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    let (got, _, _) = collect(&mut sub, 188 * 20, Duration::from_secs(15)).await;
    assert!(got.len() >= 188 * 20);
    let requests = server.requests.lock().unwrap();
    assert!(!requests.is_empty());
    for head in requests.iter() {
        assert!(
            head.to_ascii_lowercase()
                .contains("user-agent: astra/test 1.0"),
            "{head}"
        );
    }
}

/// A bound input sends its configured headers per address: to the configured host (and hosts
/// listed in `allowed_hosts`), never to a mirror on another host the hook named. The answer's
/// own headers go to the answer's hosts.
#[tokio::test(flavor = "multi_thread")]
async fn configured_headers_never_reach_a_mirror_on_another_host() {
    let data = Arc::new(fixture());
    let (main_port, main) = start_server(Arc::clone(&data)).await;
    let (mirror_port, mirror) = start_server(Arc::clone(&data)).await;
    // The main address refuses (404), so the mirror is used.
    let main_url = format!("http://127.0.0.1:{main_port}/missing");
    let mirror_url = format!("http://localhost:{mirror_port}/ts");
    let resolver = common::Scripted::new(move |_| {
        gammity_core::ResolveOutcome::Resolved(Arc::new(gammity_core::ResolvedTarget {
            url: main_url.clone(),
            mirrors: vec![mirror_url.clone()],
            headers: vec![("X-Answer".into(), "answer-value".into())],
            credentials: gammity_core::ResolvedCredentials::default(),
            valid_until: None,
            origin: gammity_core::TargetOrigin::Fresh,
            use_configured_credentials: true,
            credential_hosts: vec!["127.0.0.1".into()],
            guard: gammity_core::AddressGuard::any(),
        }))
    });
    let input: gammity_config::model::Input = serde_json::from_value(serde_json::json!({
        "type": "http", "id": "h",
        "url": format!("http://127.0.0.1:{main_port}/configured"),
        "headers": { "X-Test": "secret-value" },
        "reconnect_delay_s": 0,
        "resolve": { "hook": "provider" }
    }))
    .unwrap();
    let factory = common::bound(&input, resolver);
    let registry = registry();
    let mut sub = common::subscribe_arc(&registry, &factory);
    let (got, _, _) = collect(&mut sub, 188 * 20, Duration::from_secs(15)).await;
    assert!(got.len() >= 188 * 20, "no media through the mirror");

    let main = main.requests.lock().unwrap();
    assert!(!main.is_empty());
    for head in main.iter() {
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("x-test: secret-value"), "{head}");
        assert!(lower.contains("x-answer: answer-value"), "{head}");
    }
    let mirror = mirror.requests.lock().unwrap();
    assert!(!mirror.is_empty());
    for head in mirror.iter() {
        let lower = head.to_ascii_lowercase();
        assert!(
            !lower.contains("x-test"),
            "configured header sent to a mirror: {head}"
        );
        assert!(lower.contains("x-answer: answer-value"), "{head}");
    }
}

/// An input with a `guard` (as provisioning writes it) for `url`, listing `allowed_hosts`.
fn guarded_input(url: String, allowed_hosts: &[&str]) -> HttpInput {
    serde_json::from_value(serde_json::json!({
        "id": "h",
        "url": url,
        "reconnect_delay_s": 0,
        "guard": { "allowed_hosts": allowed_hosts },
    }))
    .unwrap()
}

/// Waits until `done` holds or 10 s passed.
async fn wait_for(done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A provisioned input whose host is listed in `allowed_hosts` may not be redirected to a
/// loopback address that is not listed: the redirect is never followed.
#[tokio::test(flavor = "multi_thread")]
async fn a_guarded_input_refuses_a_redirect_from_an_allowed_host_to_loopback() {
    let data = Arc::new(fixture());
    let (port, server) = start_server(Arc::clone(&data)).await;
    let url = format!("http://localhost:{port}/to-loopback");

    let factory = HttpFactory::new(&guarded_input(url.clone(), &["localhost"])).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let sub = subscribe(&registry, factory);
    wait_for(|| stats.disconnects.get() >= 2).await;
    assert!(stats.disconnects.get() >= 2, "the attempts must fail");
    assert_eq!(stats.connections.get(), 0);
    let heads = server.requests.lock().unwrap().clone();
    assert!(heads.iter().any(|h| h.starts_with("GET /to-loopback")));
    assert_eq!(server.ts_requests.load(Ordering::SeqCst), 0, "{heads:?}");
    drop(sub);

    // The same redirect is followed when the operator lists the loopback address too.
    let factory = HttpFactory::new(&guarded_input(url, &["localhost", "127.0.0.1"])).unwrap();
    let registry = common::registry();
    let mut sub = subscribe(&registry, factory);
    let (got, _, _) = collect(&mut sub, 188 * 10, Duration::from_secs(15)).await;
    assert!(
        got.len() >= 188 * 10,
        "no media through the listed redirect"
    );
    assert!(server.ts_requests.load(Ordering::SeqCst) >= 1);
}

/// A provisioned input whose host name is not listed may not connect to an address of that
/// name that is loopback (a name that points inside, or one rebound after the answer was
/// checked).
#[tokio::test(flavor = "multi_thread")]
async fn a_guarded_input_refuses_a_name_that_resolves_to_loopback() {
    let data = Arc::new(fixture());
    let (port, server) = start_server(data).await;
    let factory =
        HttpFactory::new(&guarded_input(format!("http://localhost:{port}/ts"), &[])).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let _sub = subscribe(&registry, factory);
    wait_for(|| stats.disconnects.get() >= 2).await;
    assert!(stats.disconnects.get() >= 2, "the attempts must fail");
    assert!(server.requests.lock().unwrap().is_empty());
}
