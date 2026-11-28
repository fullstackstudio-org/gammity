//! Conditional access through the API (task 8.7): a BISS-scrambled file stream, a stream with
//! a wrong BISS key, and a softcam on an in-process fake newcamd server.
//!
//! - `GET /streams/{id}/status` has a `descramble` block per input, the stream rows a `ca`
//!   badge; `GET /softcams` shows connection state, card and users; nothing anywhere carries
//!   a key, password or DES key.
//! - Roles: every dashboard role reads, `reconnect` needs an operator.
//! - WebSocket: `cas.snapshot` after subscribing, `cas.update` when a softcam goes down, and a
//!   `stream.event` of kind `bad_key` for the wrong key.
//! - Prometheus: softcam and descramble families.
//!
//! Test keys and a loopback server only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::Method;
use common::{Server, fixture};
use futures_util::{SinkExt, StreamExt};
use gammity_cas::descramble::biss;
use gammity_cas::newcamd::{CardData, CardProvider};
use gammity_cas::testing::{FakeNewcamdConfig, FakeNewcamdServer};
use gammity_config::model::BissChecksum;
use gammity_core::analyzer::psi::{ProgramFilter, PsiTracker};
use gammity_csa::{Parity, scramble_packets_where};
use gammity_ts::TsPacket;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const PEER: &str = "192.0.2.10";
const KEY: &str = "A1B2C3D4E5F6";
const WRONG: &str = "0102030405AA";
const DES_HEX: &str = "0102030405060708091011121314";
const DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];
const PASSWORD: &str = "softcam-pass-for-tests";

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

/// The fixture with its elementary streams scrambled under the test BISS key.
fn scrambled_fixture(dir: &std::path::Path) -> String {
    let data = std::fs::read(fixture("mpeg2_mp2_spts.ts")).unwrap();
    let mut t = PsiTracker::new(ProgramFilter::First);
    let mut es = Vec::new();
    for raw in data.as_chunks::<188>().0 {
        t.push(&TsPacket::new(raw));
        if let Some((_, pmt)) = t.first_pmt() {
            es = pmt.streams.iter().map(|s| s.pid).collect();
            break;
        }
    }
    assert!(!es.is_empty());
    let mut pkts = data.as_chunks::<188>().0.to_vec();
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    scramble_packets_where(&mut pkts, &key, Parity::Even, |p| {
        es.contains(&TsPacket::new(p).pid())
    });
    let path = dir.join("scrambled.ts");
    std::fs::write(&path, pkts.concat()).unwrap();
    path.display().to_string()
}

async fn fake_server() -> FakeNewcamdServer {
    FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "tester".into(),
        password: PASSWORD.into(),
        des_key: DES,
        card: CardData {
            caid: 0x7F01,
            au: true,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 0x0102,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(10),
    })
    .await
    .unwrap()
}

fn config(
    file: &str,
    clear: &str,
    port: u16,
    hashes: &[(&str, &str, String)],
    wrong_enabled: bool,
) -> String {
    let tokens: Vec<Value> = hashes
        .iter()
        .map(|(name, role, hash)| json!({ "name": name, "role": role, "token_hash": hash }))
        .collect();
    json!({
        "version": 1,
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("pw-for-tests-only") }],
        "api_tokens": tokens,
        "softcam": [{
            "id": "cam1", "name": "Test card", "type": "newcamd",
            "host": "127.0.0.1", "port": port, "user": "tester",
            "password": PASSWORD, "des_key": DES_HEX
        }],
        "streams": [
            {
                "id": "biss",
                "inputs": [{ "type": "file", "id": "f", "path": file, "loop": true,
                             "descramble": { "type": "biss", "key": KEY } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            },
            {
                "id": "wrong", "enabled": wrong_enabled,
                "inputs": [{ "type": "file", "id": "f", "path": file, "loop": true,
                             "descramble": { "type": "biss", "key": WRONG } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            },
            {
                "id": "softcam",
                "inputs": [{ "type": "file", "id": "c", "path": clear, "loop": true,
                             "descramble": { "type": "cam", "cams": ["cam1"] } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            },
            {
                "id": "plain",
                "inputs": [{ "type": "file", "id": "p", "path": clear, "loop": true }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            }
        ]
    })
    .to_string()
}

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

async fn start(tag: &str, wrong_enabled: bool) -> (Server, FakeNewcamdServer, Tokens) {
    let srv = fake_server().await;
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let dir = std::env::temp_dir().join(format!("gammity-cas-api-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = scrambled_fixture(&dir);
    let text = config(
        &file,
        &fixture("mpeg2_mp2_spts.ts"),
        srv.addr().port(),
        &[
            ("admin", "admin", admin_hash),
            ("operator", "operator", operator_hash),
            ("observer", "observer", observer_hash),
        ],
        wrong_enabled,
    );
    let server = Server::start(&format!("cas-{tag}"), &text).await;
    (
        server,
        srv,
        Tokens {
            admin,
            operator,
            observer,
        },
    )
}

async fn call(s: &Server, token: &str, method: Method, uri: &str) -> (u16, Value) {
    let auth = format!("Bearer {token}");
    let r = s
        .call(method, uri, PEER, &[("authorization", auth.as_str())])
        .await;
    (r.status.as_u16(), r.json())
}

/// Asserts that `text` carries no secret of the test config.
fn assert_no_secrets(what: &str, text: &str) {
    for secret in [KEY, WRONG, DES_HEX, PASSWORD, "password", "des_key"] {
        assert!(
            !text.to_lowercase().contains(&secret.to_lowercase()),
            "{what} contains {secret}: {text}"
        );
    }
}

async fn wait_for(
    s: &Server,
    token: &str,
    uri: &str,
    what: &str,
    f: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (_, body) = call(s, token, Method::GET, uri).await;
        if f(&body["data"]) {
            return body["data"].clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}: {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn descramble_status_softcams_roles_and_metrics() {
    let (s, srv, t) = start("rest", true).await;

    // The BISS stream descrambles; its input shows it with a verified key.
    let status = wait_for(
        &s,
        &t.observer,
        "/api/v1/streams/biss/status",
        "descrambling",
        |d| {
            let d = &d["inputs"][0]["descramble"];
            d["state"] == "descrambling"
                && d["scrambled_before"] == true
                && d["descrambled_packets"].as_u64().unwrap_or(0) > 100
        },
    )
    .await;
    let d = &status["inputs"][0]["descramble"];
    assert_eq!(d["mode"], "biss");
    assert_eq!(d["hardware_verified"], true);
    assert_eq!(d["key"], "verified");
    assert_eq!(d["scrambled_before"], true, "{}", status["inputs"][0]);
    assert_eq!(d["scrambled_after"], false);
    assert!(d["descrambled_packets"].as_u64().unwrap() > 0);
    assert!(d["last_cw_change_ms"].as_u64().is_some());
    assert_no_secrets("stream status", &status.to_string());

    // The wrong key is recognised; nothing scrambled passes by default (drop).
    let wrong = wait_for(
        &s,
        &t.observer,
        "/api/v1/streams/wrong/status",
        "bad key",
        |d| d["inputs"][0]["descramble"]["state"] == "bad_key",
    )
    .await;
    assert!(
        wrong["inputs"][0]["descramble"]["bad_key"]
            .as_u64()
            .unwrap()
            >= 1
    );

    // The rows: descrambled, key problem, clear.
    let rows = wait_for(&s, &t.observer, "/api/v1/streams", "badges", |rows| {
        let ca = |id: &str| {
            rows.as_array()
                .and_then(|r| r.iter().find(|r| r["id"] == id))
                .map(|r| r["ca"].clone())
        };
        ca("biss") == Some(json!("descrambled"))
            && ca("wrong") == Some(json!("key_problem"))
            && ca("plain") == Some(json!("clear"))
    })
    .await;
    assert_no_secrets("stream rows", &rows.to_string());
    // A stream without descrambling has no block.
    let (_, plain) = call(&s, &t.observer, Method::GET, "/api/v1/streams/plain/status").await;
    assert!(plain["data"]["inputs"][0].get("descramble").is_none());

    // Softcams: connected, card data, the input that uses it.
    let softcams = wait_for(
        &s,
        &t.observer,
        "/api/v1/softcams",
        "softcam connected",
        |d| d[0]["state"] == "connected",
    )
    .await;
    let c = &softcams[0];
    assert_eq!(c["id"], "cam1");
    assert_eq!(c["name"], "Test card");
    assert_eq!(c["kind"], "newcamd");
    assert_eq!(c["caid"], 0x7F01);
    assert_eq!(c["providers"], json!([0x0102]));
    assert_eq!(c["connections"], 1);
    assert_eq!(c["users"][0]["stream"], "softcam");
    assert_eq!(c["users"][0]["input"], "c");
    assert_no_secrets("softcams", &softcams.to_string());
    let (_, sc) = call(
        &s,
        &t.observer,
        Method::GET,
        "/api/v1/streams/softcam/status",
    )
    .await;
    assert_eq!(sc["data"]["inputs"][0]["descramble"]["mode"], "cam");
    assert_eq!(
        sc["data"]["inputs"][0]["descramble"]["cams"],
        json!(["cam1"])
    );

    // Roles: an observer reads but may not reconnect; an operator may.
    let (code, _) = call(
        &s,
        &t.observer,
        Method::POST,
        "/api/v1/softcams/cam1/reconnect",
    )
    .await;
    assert_eq!(code, 403);
    let (code, body) = call(
        &s,
        &t.operator,
        Method::POST,
        "/api/v1/softcams/cam1/reconnect",
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["data"]["reconnecting"], true);
    let (code, body) = call(
        &s,
        &t.admin,
        Method::POST,
        "/api/v1/softcams/nope/reconnect",
    )
    .await;
    assert_eq!(code, 404, "{body}");
    assert_eq!(body["error"]["code"], "softcam_not_found");
    wait_for(&s, &t.observer, "/api/v1/softcams", "reconnected", |d| {
        d[0]["connects"].as_u64().unwrap_or(0) >= 2 && d[0]["state"] == "connected"
    })
    .await;
    assert!(srv.logins().0 >= 2);

    // Prometheus.
    let auth = format!("Bearer {}", t.observer);
    let m = s
        .call(
            Method::GET,
            "/metrics",
            PEER,
            &[("authorization", auth.as_str())],
        )
        .await;
    assert_eq!(m.status.as_u16(), 200);
    for line in [
        "gammity_softcam_up{softcam=\"cam1\"} 1",
        "gammity_descramble_descrambling{stream=\"biss\",input=\"f\"} 1",
        "gammity_descramble_bad_key_total{stream=\"wrong\",input=\"f\"}",
        "gammity_descramble_cw_changes_total{stream=\"biss\",input=\"f\"} 1",
        "gammity_softcam_ecm_failures_total{softcam=\"cam1\",reason=\"timeout\"} 0",
    ] {
        assert!(m.text.contains(line), "metrics lack {line}:\n{}", m.text);
    }
    assert_no_secrets("metrics", &m.text);
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws(s: &Server, token: &str) -> Client {
    let mut request = format!("ws://{}/api/v1/ws", s.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(request).await.unwrap().0
}

async fn next_of(client: &mut Client, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let message = tokio::time::timeout_at(deadline, client.next())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("closed")
            .expect("error");
        if let WsMessage::Text(text) = message {
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            assert_no_secrets("WebSocket message", text.as_str());
            if f(&v) {
                return v;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websocket_cas_topic_and_descramble_events() {
    let (s, srv, t) = start("ws", false).await;
    let mut client = ws(&s, &t.observer).await;
    next_of(&mut client, "hello", |m| m["type"] == "hello").await;
    client
        .send(WsMessage::text(
            json!({ "type": "subscribe", "topics": ["cas", "streams"] }).to_string(),
        ))
        .await
        .unwrap();
    let snap = next_of(&mut client, "cas.snapshot", |m| m["type"] == "cas.snapshot").await;
    assert_eq!(snap["softcams"][0]["id"], "cam1");
    next_of(&mut client, "softcam connected", |m| {
        m["type"].as_str().is_some_and(|t| t.starts_with("cas."))
            && m["softcams"][0]["state"] == "connected"
    })
    .await;

    // The wrong BISS key turns into a `bad_key` event of that stream.
    let auth = format!("Bearer {}", t.admin);
    let (_, body) = call(&s, &t.admin, Method::GET, "/api/v1/streams").await;
    let revision = body["revision"].as_str().unwrap().to_owned();
    let r = s
        .call(
            Method::POST,
            "/api/v1/streams/wrong/enable",
            PEER,
            &[
                ("authorization", auth.as_str()),
                ("if-match", revision.as_str()),
            ],
        )
        .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    let ev = next_of(&mut client, "bad_key event", |m| {
        m["type"] == "stream.event" && m["kind"] == "bad_key"
    })
    .await;
    assert_eq!(ev["stream"], "wrong");
    assert_eq!(ev["input"], "f");

    // The server goes away: `cas.update` shows the softcam no longer connected.
    srv.stop();
    let up = next_of(&mut client, "softcam down", |m| {
        m["type"] == "cas.update" && m["softcams"][0]["state"] != "connected"
    })
    .await;
    assert!(up["time_ms"].as_u64().unwrap() > 0);
}
