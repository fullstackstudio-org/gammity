//! The publisher side of the gammity link (AD-72, task 15L.2), in process: refusals that look
//! alike, credentials that never cross over between `/link/v1/`, `/api/v1` and `/play`, a
//! signed pull that is a clean TS and a peer session (not a viewer session), revoking a peer,
//! `max_streams`, and on-demand streams started by a pull.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_api::peer::auth::{
    CLUSTER, LINK, NODE_HEADER, NONCE_HEADER, RequestFacts, SIGNATURE_HEADER, SigningKeys,
    TIMESTAMP_HEADER, body_hash, new_nonce, now_ms,
};
use gammity_api::peer::client::{Call, FetchError, PeerClient};
use serde_json::Value;

/// Test keys only.
const EDGE_KEY: &str = "edge-link-key-0123456789abcdef-0123456789";
const EDGE_OLD_KEY: &str = "edge-old-link-key-0123456789abcdef-012345";
const LAN_KEY: &str = "lan-link-key-0123456789abcdef-0123456789ab";
const OFF_KEY: &str = "off-link-key-0123456789abcdef-0123456789ab";
const PLAY_TOKEN: &str = "play-token-for-the-link-tests";

fn hash(text: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(text.as_bytes())
        .unwrap()
        .to_string()
}

fn input() -> String {
    format!(
        r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
        fixture("h264_aac_spts.ts")
    )
}

/// The config: three peers (`edge` with a rotation in progress, `lan` only from 10/8, `off`
/// disabled), a linked stream, an on-demand linked stream and a stream that is not linked.
fn config(token_hash: &str, edge_extra: &str, link_output: &str) -> String {
    let input = input();
    format!(
        r#"{{ "version": 1,
          "users": [{{ "name": "ann", "role": "admin", "password_hash": "{user}" }}],
          "api_tokens": [{{ "name": "ci", "role": "operator", "token_hash": "{token_hash}" }}],
          "auth": {{ "backends": [{{ "type": "static", "id": "list",
                     "tokens": [{{ "token": "{PLAY_TOKEN}", "streams": ["ch1"] }}] }}] }},
          "link": {{ "id": "origin", "peers": [
            {{ "id": "edge", "key": "{EDGE_KEY}", "previous_key": "{EDGE_OLD_KEY}" {edge_extra} }},
            {{ "id": "lan", "key": "{LAN_KEY}", "allow": ["10.0.0.0/8"] }},
            {{ "id": "off", "key": "{OFF_KEY}", "enabled": false }} ] }},
          "streams": [
            {{ "id": "ch1", "inputs": {input},
               "play": {{ "backend": "list" }},
               "outputs": [ {link_output}, {{ "type": "http_ts", "id": "http" }} ] }},
            {{ "id": "od", "on_demand": {{ "idle_timeout_s": 1 }}, "inputs": {input},
               "outputs": [ {{ "type": "link", "id": "link" }} ] }},
            {{ "id": "hidden", "inputs": {input}, "outputs": [ {{ "type": "http_ts", "id": "http" }} ] }}
          ] }}"#,
        user = hash("not-used-in-these-tests"),
    )
}

const LINK_OUTPUT: &str = r#"{ "type": "link", "id": "link" }"#;

fn keys(secret: &str) -> std::sync::Arc<SigningKeys> {
    std::sync::Arc::new(SigningKeys::single(LINK, secret.as_bytes()))
}

/// The signing headers of a GET of `path` by `sender` to `audience`.
fn signed(keys: &SigningKeys, sender: &str, audience: &str, path: &str) -> Vec<(String, String)> {
    let nonce = new_nonce().unwrap();
    let h = keys.sign_request(
        sender,
        &RequestFacts {
            method: "GET",
            path_and_query: path,
            body_hash: &body_hash(b""),
            audience,
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    vec![
        (NODE_HEADER.to_owned(), h.node),
        (TIMESTAMP_HEADER.to_owned(), h.timestamp),
        (NONCE_HEADER.to_owned(), h.nonce),
        (SIGNATURE_HEADER.to_owned(), h.signature),
    ]
}

struct Rig {
    server: Server,
    app: axum::Router,
    base: String,
    token: String,
}

impl Rig {
    async fn start(tag: &str) -> Self {
        let (token, token_hash) = gammity_api::auth::new_api_token().unwrap();
        let server = Server::start(tag, &config(&token_hash, "", LINK_OUTPUT)).await;
        // A listener with every role plus `link`, as `http.rs` builds it.
        let app = server
            .app
            .clone()
            .merge(gammity_api::link::peer_router(server.api.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(gammity_api::serve_router(
            listener,
            server.cancel.clone(),
            app.clone(),
        ));
        let rig = Self {
            server,
            app,
            base,
            token,
        };
        rig.wait_status("ch1", "onair").await;
        rig
    }

    /// The row of stream `id` in `GET /api/v1/streams`.
    async fn row(&self, id: &str) -> Value {
        let rows = self.api("/api/v1/streams").await;
        rows["data"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == id).cloned())
            .unwrap_or(Value::Null)
    }

    async fn wait_status(&self, id: &str, status: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.row(id).await["status"] != status {
            assert!(Instant::now() < deadline, "{id} never became {status}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn call(&self, path: &str, peer_ip: &str, headers: &[(String, String)]) -> common::Reply {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.server
            .call_to(&self.app, Method::GET, path, peer_ip, &headers)
            .await
    }

    async fn api(&self, path: &str) -> Value {
        let auth = format!("Bearer {}", self.token);
        let r = self
            .server
            .call_to(
                &self.app,
                Method::GET,
                path,
                "192.0.2.10",
                &[("authorization", &auth)],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text);
        r.json()
    }

    async fn metrics(&self) -> String {
        let auth = format!("Bearer {}", self.token);
        self.server
            .call_to(
                &self.app,
                Method::GET,
                "/metrics",
                "192.0.2.10",
                &[("authorization", &auth)],
            )
            .await
            .text
    }

    fn rewrite(&self, edge_extra: &str, link_output: &str) {
        let current: Value =
            serde_json::from_str(&std::fs::read_to_string(&self.server.path).unwrap()).unwrap();
        let token_hash = current["api_tokens"][0]["token_hash"]
            .as_str()
            .unwrap()
            .to_owned();
        self.server
            .write_config(&config(&token_hash, edge_extra, link_output));
        // The file watcher may have been first; either way the new config runs.
        let outcome = self.server.store.reload();
        assert!(
            !matches!(outcome, gammity_config::ReloadOutcome::Invalid(_)),
            "{outcome:?}"
        );
    }

    fn client(&self) -> PeerClient {
        PeerClient::new(LINK, "edge", None).unwrap()
    }
}

fn call<'a>(keys: &std::sync::Arc<SigningKeys>, base: &'a str, path: &'a str) -> Call<'a> {
    Call {
        keys: std::sync::Arc::clone(keys),
        peer: "origin",
        base_url: base,
        path,
        limit: 1 << 20,
        timeout: Duration::from_secs(15),
    }
}

/// Every 188th byte is a sync byte and the PAT (PID 0) is there.
fn assert_clean_ts(bytes: &[u8]) {
    assert!(bytes.len() >= 188 * 50, "only {} bytes", bytes.len());
    let whole = bytes.len() / 188 * 188;
    let mut pat = false;
    for packet in bytes[..whole].chunks(188) {
        assert_eq!(packet[0], 0x47, "lost sync");
        let pid = (u16::from(packet[1] & 0x1f) << 8) | u16::from(packet[2]);
        pat |= pid == 0;
    }
    assert!(pat, "no PAT in the pulled TS");
}

#[tokio::test]
async fn refusals_look_alike_and_credentials_never_cross_over() {
    let rig = Rig::start("link-refusals").await;
    let edge = keys(EDGE_KEY);
    let path = "/link/v1/hello";

    // A good request, and its answer.
    let ok = rig
        .call(path, "192.0.2.10", &signed(&edge, "edge", "origin", path))
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
    let hello = ok.json();
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["id"], "origin");
    assert!(
        hello["instance"].as_str().is_some_and(|i| i.len() == 32),
        "{hello}"
    );
    assert_eq!(
        hello["share"],
        serde_json::json!(["ts", "meta", "epg", "preview", "dvr"])
    );
    assert!(ok.headers.contains_key(SIGNATURE_HEADER));

    // Unknown peer, bad signature, address not allowed, disabled peer, another receiver and a
    // cluster signature: one answer, byte for byte, unsigned.
    let refusals = [
        (
            "unknown",
            signed(&keys(EDGE_KEY), "ghost", "origin", path),
            "192.0.2.10",
        ),
        (
            "bad signature",
            signed(&keys(LAN_KEY), "edge", "origin", path),
            "192.0.2.10",
        ),
        (
            "address",
            signed(&keys(LAN_KEY), "lan", "origin", path),
            "192.0.2.10",
        ),
        (
            "disabled",
            signed(&keys(OFF_KEY), "off", "origin", path),
            "192.0.2.10",
        ),
        (
            "audience",
            signed(&edge, "edge", "someone-else", path),
            "192.0.2.10",
        ),
        (
            "cluster",
            signed(
                &SigningKeys::single(CLUSTER, EDGE_KEY.as_bytes()),
                "edge",
                "origin",
                path,
            ),
            "192.0.2.10",
        ),
    ];
    let mut bodies = Vec::new();
    for (what, headers, ip) in &refusals {
        let r = rig.call(path, ip, headers).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{what}: {}", r.text);
        assert!(
            !r.headers.contains_key(SIGNATURE_HEADER),
            "{what} is signed"
        );
        bodies.push((what, r.text));
    }
    for (what, body) in &bodies {
        assert_eq!(body, &bodies[0].1, "{what} answers differently");
    }
    // The same peer from an allowed address is fine.
    let r = rig
        .call(
            path,
            "10.1.2.3",
            &signed(&keys(LAN_KEY), "lan", "origin", path),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    // A replay is refused; the previous key of a rotation still works.
    let once = signed(&edge, "edge", "origin", path);
    assert_eq!(
        rig.call(path, "192.0.2.10", &once).await.status,
        StatusCode::OK
    );
    assert_eq!(
        rig.call(path, "192.0.2.10", &once).await.status,
        StatusCode::UNAUTHORIZED
    );
    let old = signed(&keys(EDGE_OLD_KEY), "edge", "origin", path);
    assert_eq!(
        rig.call(path, "192.0.2.10", &old).await.status,
        StatusCode::OK
    );

    // API and play credentials mean nothing on /link/v1/.
    let bearer = vec![("authorization".to_owned(), format!("Bearer {}", rig.token))];
    let r = rig.call(path, "192.0.2.10", &bearer).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
    let r = rig
        .call(
            &format!("/link/v1/streams/ch1/ts?token={PLAY_TOKEN}"),
            "192.0.2.10",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);

    // A link signature means nothing on /api/v1 or /play.
    let r = rig
        .call(
            "/api/v1/link",
            "192.0.2.10",
            &signed(&edge, "edge", "origin", "/api/v1/link"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
    let r = rig
        .call(
            "/play/ch1",
            "192.0.2.10",
            &signed(&edge, "edge", "origin", "/play/ch1"),
        )
        .await;
    assert!(
        r.status == StatusCode::UNAUTHORIZED || r.status == StatusCode::FORBIDDEN,
        "{}: {}",
        r.status,
        r.text
    );

    // The local reasons are counted; the API shows the peers without their keys.
    let metrics = rig.metrics().await;
    for (reason, n) in [
        ("unknown_peer", 2),
        ("address", 1),
        ("bad_signature", 3),
        ("replay", 1),
        ("malformed", 2),
    ] {
        let line = format!("gammity_link_refusals_total{{reason=\"{reason}\"}} {n}");
        assert!(metrics.contains(&line), "missing {line}:\n{metrics}");
    }
    let overview = rig.api("/api/v1/link").await;
    let text = overview.to_string();
    for secret in [EDGE_KEY, EDGE_OLD_KEY, LAN_KEY, OFF_KEY] {
        assert!(!text.contains(secret), "a key leaks: {text}");
    }
    assert_eq!(overview["data"]["id"], "origin");
    assert_eq!(overview["data"]["peers"][0]["id"], "edge");
    assert_eq!(overview["data"]["peers"][0]["usable"], true);
}

#[tokio::test]
async fn without_peers_the_link_does_not_exist() {
    let server = Server::start(
        "link-none",
        &format!(
            r#"{{ "version": 1, "streams": [{{ "id": "ch1", "inputs": {}, "outputs": [{{ "type": "link", "id": "link" }}] }}] }}"#,
            input()
        ),
    )
    .await;
    let app = server
        .app
        .clone()
        .merge(gammity_api::link::peer_router(server.api.clone()));
    let path = "/link/v1/hello";
    for headers in [vec![], signed(&keys(EDGE_KEY), "edge", "origin", path)] {
        let pairs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = server
            .call_to(&app, Method::GET, path, "192.0.2.10", &pairs)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
        assert_eq!(r.json()["error"]["code"], "not_found", "{}", r.text);
    }
    let overview = server.get("/api/v1/link").await.json();
    assert_eq!(overview["data"]["publishing"], false, "{overview}");
}

#[tokio::test]
async fn a_signed_pull_is_a_clean_ts_and_a_peer_session_that_ends_with_its_grant() {
    let rig = Rig::start("link-pull").await;
    let edge = keys(EDGE_KEY);
    let client = rig.client();
    let starts_before =
        rig.api("/api/v1/streams/ch1/status").await["data"]["counters"]["starts"].clone();

    let mut pull = client
        .get_stream(
            &call(&edge, &rig.base, "/link/v1/streams/ch1/ts"),
            Duration::from_secs(10),
        )
        .await
        .expect("the pull is answered and signed");
    let mut got = Vec::new();
    while got.len() < 188 * 400 {
        let chunk = pull.next_chunk().await.unwrap().expect("data");
        got.extend_from_slice(&chunk);
    }
    assert_clean_ts(&got);

    // A peer session, not a viewer session.
    let link = rig.api("/api/v1/link").await;
    let sessions = link["data"]["sessions"].as_array().unwrap().clone();
    assert_eq!(sessions.len(), 1, "{link}");
    assert_eq!(sessions[0]["peer"], "edge");
    assert_eq!(sessions[0]["stream"], "ch1");
    assert_eq!(sessions[0]["transport"], "http");
    let viewers = rig.api("/api/v1/sessions").await;
    assert!(
        viewers["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["stream"] != "ch1"),
        "{viewers}"
    );
    assert!(
        rig.metrics()
            .await
            .contains("gammity_link_peer_sessions{peer=\"edge\"} 1")
    );

    // A stream outside the grant does not exist, like an unknown one.
    for path in ["/link/v1/streams/hidden/ts", "/link/v1/streams/nope/ts"] {
        let e = client
            .get_stream(&call(&edge, &rig.base, path), Duration::from_secs(5))
            .await
            .err()
            .unwrap();
        assert_eq!(e, FetchError::Unreachable("HTTP 404".into()), "{path}");
    }

    // Changing the link output restarts nothing and keeps the pull.
    rig.rewrite(
        "",
        r#"{ "type": "link", "id": "link", "share": ["ts", "meta"] }"#,
    );
    let chunk = pull.next_chunk().await.unwrap();
    assert!(chunk.is_some(), "the pull continues");
    let status = rig.api("/api/v1/streams/ch1/status").await;
    assert_eq!(
        status["data"]["counters"]["starts"], starts_before,
        "{status}"
    );

    // Disabling the peer ends the pull within a second.
    rig.rewrite(r#", "enabled": false"#, LINK_OUTPUT);
    let disabled = Instant::now();
    loop {
        match tokio::time::timeout(Duration::from_secs(2), pull.next_chunk()).await {
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None) | Err(_)) => break,
            Err(_) => panic!("the pull did not end"),
        }
        assert!(disabled.elapsed() < Duration::from_secs(2), "still pulling");
    }
    assert!(
        disabled.elapsed() <= Duration::from_millis(1200),
        "took {:?}",
        disabled.elapsed()
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rig.api("/api/v1/link").await["data"]["sessions"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        assert!(Instant::now() < deadline, "the peer session stays");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // And the disabled peer is refused like an unknown one.
    let e = client
        .get_stream(
            &call(&edge, &rig.base, "/link/v1/streams/ch1/ts"),
            Duration::from_secs(5),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(e, FetchError::Refused("unauthorized".into()));
}

#[tokio::test]
async fn max_streams_bounds_the_pulls_of_a_peer() {
    let rig = Rig::start("link-max").await;
    rig.rewrite(r#", "max_streams": 1"#, LINK_OUTPUT);
    let edge = keys(EDGE_KEY);
    let client = rig.client();
    let mut first = client
        .get_stream(
            &call(&edge, &rig.base, "/link/v1/streams/ch1/ts"),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    assert!(first.next_chunk().await.unwrap().is_some());
    let path = "/link/v1/streams/ch1/ts";
    let r = rig
        .call(path, "192.0.2.10", &signed(&edge, "edge", "origin", path))
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text);
    assert_eq!(r.headers["retry-after"], "5");
    assert!(
        r.headers.contains_key(SIGNATURE_HEADER),
        "an authentic answer is signed"
    );
    drop(first);
}

#[tokio::test]
async fn an_on_demand_stream_starts_with_the_first_pull_and_stops_after_the_idle_timeout() {
    let rig = Rig::start("link-od").await;
    assert_eq!(rig.row("od").await["status"], "idle");
    let edge = keys(EDGE_KEY);
    let client = rig.client();
    let mut pull = client
        .get_stream(
            &call(&edge, &rig.base, "/link/v1/streams/od/ts"),
            Duration::from_secs(15),
        )
        .await
        .unwrap();
    let mut got = Vec::new();
    while got.len() < 188 * 200 {
        got.extend_from_slice(&pull.next_chunk().await.unwrap().expect("data"));
    }
    assert_clean_ts(&got);
    assert_eq!(rig.row("od").await["status"], "onair");
    // Held well past the idle timeout while the pull runs.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(rig.row("od").await["status"], "onair");
    drop(pull);
    rig.wait_status("od", "idle").await;
}

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_ws(client: &mut WsClient, what: &str, wanted: &str) -> Value {
    use futures_util::StreamExt;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let message = tokio::time::timeout_at(deadline, client.next())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("closed")
            .expect("error");
        if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            assert!(
                !text.as_str().contains(EDGE_KEY) && !text.as_str().contains(EDGE_OLD_KEY),
                "a key travelled over the WebSocket: {text}"
            );
            if v["type"] == wanted {
                return v;
            }
        }
    }
}

#[tokio::test]
async fn the_link_topic_sends_a_snapshot_and_then_updates_without_keys() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let rig = Rig::start("link-ws").await;
    let mut request = format!("ws://{}/api/v1/ws", rig.server.addr)
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", rig.token).parse().unwrap(),
    );
    let mut client = tokio_tungstenite::connect_async(request).await.unwrap().0;
    next_ws(&mut client, "hello", "hello").await;
    client
        .send(WsMessage::text(
            serde_json::json!({ "type": "subscribe", "topics": ["link"] }).to_string(),
        ))
        .await
        .unwrap();
    let snapshot = next_ws(&mut client, "link.snapshot", "link.snapshot").await;
    assert_eq!(snapshot["id"], "origin");
    assert_eq!(snapshot["peers"].as_array().unwrap().len(), 3);
    assert!(snapshot["sessions"].as_array().unwrap().is_empty());

    // A pull of the peer `edge` shows up as an update with its session.
    let edge = keys(EDGE_KEY);
    let mut pull = rig
        .client()
        .get_stream(
            &call(&edge, &rig.base, "/link/v1/streams/ch1/ts"),
            Duration::from_secs(10),
        )
        .await
        .expect("the pull is answered");
    let _ = pull.next_chunk().await;
    let update = next_ws(&mut client, "link.update", "link.update").await;
    assert_eq!(update["sessions"][0]["peer"], "edge");
    assert_eq!(update["sessions"][0]["stream"], "ch1");
}
