//! Astra parity in the API: stream pictures (`streams[].image`, `POST /streams/{id}/image`),
//! other servers in one dashboard (`ui.servers`, `GET /servers`, `/servers/overview`) and CORS
//! for the API (`http.cors_origins`, Bearer only, WebSocket token as subprotocol).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use common::{Reply, Server, fixture};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery staple";
const ORIGIN: &str = "https://dash.example.test";
/// The smallest valid PNG header plus a little data.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-not-a-real-picture";

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

struct Tokens {
    observer: String,
    operator: String,
    admin: String,
}

fn config(tokens: &[(&str, &str, &str)], extra: &str) -> String {
    let tokens: Vec<String> = tokens
        .iter()
        .map(|(name, role, hash)| {
            format!(r#"{{ "name": "{name}", "role": "{role}", "token_hash": "{hash}" }}"#)
        })
        .collect();
    format!(
        r#"{{ "version": 1, {extra}
          "users": [{{ "name": "admin", "role": "admin", "password_hash": "{}" }}],
          "api_tokens": [{}],
          "streams": [
            {{ "id": "a", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        hash(PASSWORD),
        tokens.join(","),
        fixture("h264_aac_spts.ts")
    )
}

async fn start(tag: &str, extra: &str) -> (Server, Tokens) {
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let text = config(
        &[
            ("obs", "observer", &observer_hash),
            ("ops", "operator", &operator_hash),
            ("adm", "admin", &admin_hash),
        ],
        extra,
    );
    let s = Server::start(tag, &text).await;
    (
        s,
        Tokens {
            observer,
            operator,
            admin,
        },
    )
}

async fn send(
    s: &Server,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (Reply, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(Body::from(body)).unwrap();
    let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        },
        bytes.to_vec(),
    )
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn revision(s: &Server) -> String {
    s.store.revision().short().to_owned()
}

#[tokio::test]
async fn stream_pictures_are_uploaded_served_and_removed() {
    let (s, t) = start("image-api", "").await;
    let op = bearer(&t.operator);
    let obs = bearer(&t.observer);

    // Observers cannot upload; operators can (it writes the config like enable/disable).
    let rev = revision(&s);
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/image",
        &[("authorization", &obs), ("if-match", &rev)],
        PNG.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/image",
        &[("authorization", &op), ("if-match", &rev)],
        b"GIF89a".to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.text);
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/image",
        &[("authorization", &op), ("if-match", &rev)],
        [PNG, &vec![0u8; 1024 * 1024]].concat(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text);
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/image",
        &[("authorization", &op)],
        PNG.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_REQUIRED, "{}", r.text);
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/image",
        &[("authorization", &op), ("if-match", &rev)],
        PNG.to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        s.store.config().stream("a").unwrap().image.as_deref(),
        Some("images/a.png")
    );
    let stored = s.dir.join("data/images/a.png");
    assert_eq!(std::fs::read(&stored).unwrap(), PNG);
    let file = std::fs::read_to_string(&s.path).unwrap();
    assert!(file.contains("\"image\": \"images/a.png\""), "{file}");

    // Every dashboard role reads it; the row points the dashboard there.
    let (r, body) = send(
        &s,
        Method::GET,
        "/api/v1/streams/a/image",
        &[("authorization", &obs)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(body, PNG);
    assert_eq!(r.headers["content-type"], "image/png");
    let etag = r.headers["etag"].to_str().unwrap().to_owned();
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams/a/image",
        &[("authorization", &obs), ("if-none-match", &etag)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    s.wait_until("the row shows the picture", async |s| {
        let (r, _) = send(
            s,
            Method::GET,
            "/api/v1/streams",
            &[("authorization", &obs)],
            Vec::new(),
        )
        .await;
        r.json()["data"][0]["image"] == "/api/v1/streams/a/image"
    })
    .await;

    // Removing it clears the field and deletes the stored file.
    let rev = revision(&s);
    let (r, _) = send(
        &s,
        Method::DELETE,
        "/api/v1/streams/a/image",
        &[("authorization", &op), ("if-match", &rev)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(s.store.config().stream("a").unwrap().image.is_none());
    assert!(!stored.exists());
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams/a/image",
        &[("authorization", &obs)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["error"]["code"], "image_not_set");
}

#[tokio::test]
async fn a_picture_url_is_a_redirect_and_validation_checks_the_field() {
    let (s, t) = start("image-url", "").await;
    let mut config = s.store.config().as_ref().clone();
    config.streams[0].image = Some("https://img.example.test/a.png".into());
    assert!(
        gammity_config::validate(&config)
            .iter()
            .all(|i| !i.is_error())
    );
    config.streams[0].image = Some("picture.gif".into());
    let issues = gammity_config::validate(&config);
    assert!(
        issues.iter().any(|i| i.path == "streams[0].image"),
        "{issues:?}"
    );

    let text = std::fs::read_to_string(&s.path).unwrap().replace(
        r#""id": "a","#,
        r#""id": "a", "image": "https://img.example.test/a.png","#,
    );
    s.write_config(&text);
    s.wait_until("the picture URL is applied", async |s| {
        s.store.config().stream("a").unwrap().image.is_some()
    })
    .await;
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams/a/image",
        &[("authorization", &bearer(&t.observer))],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.headers["location"], "https://img.example.test/a.png");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_picture_uploads_leave_one_consistent_picture() {
    let (s, t) = start("image-race", "").await;
    let s = std::sync::Arc::new(s);
    let op = bearer(&t.operator);
    let rev = revision(&s);
    // Eight uploads with the same revision, each with its own content: one wins, the others
    // get 409, and the file on disk is the winner's.
    let bodies: Vec<Vec<u8>> = (0u8..8).map(|i| [PNG, &[i; 64][..]].concat()).collect();
    let mut tasks = Vec::new();
    for body in bodies.clone() {
        let (s, op, rev) = (std::sync::Arc::clone(&s), op.clone(), rev.clone());
        tasks.push(tokio::spawn(async move {
            let (r, _) = send(
                &s,
                Method::POST,
                "/api/v1/streams/a/image",
                &[("authorization", &op), ("if-match", &rev)],
                body.clone(),
            )
            .await;
            (r.status, body)
        }));
    }
    let mut won = Vec::new();
    for task in tasks {
        let (status, body) = task.await.unwrap();
        match status {
            StatusCode::OK => won.push(body),
            StatusCode::CONFLICT => {}
            other => panic!("unexpected status {other}"),
        }
    }
    assert_eq!(won.len(), 1, "exactly one upload commits");
    let stored = s.dir.join("data/images/a.png");
    assert_eq!(std::fs::read(&stored).unwrap(), won[0]);
    assert_eq!(
        s.store.config().stream("a").unwrap().image.as_deref(),
        Some("images/a.png")
    );
    // No scratch files stay behind.
    let names: Vec<String> = std::fs::read_dir(s.dir.join("data/images"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["a.png"], "{names:?}");

    // A refused upload (stale revision) keeps the stored picture.
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/image",
        &[("authorization", &op), ("if-match", &rev)],
        [PNG, &[0xEE; 64][..]].concat(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(std::fs::read(&stored).unwrap(), won[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_list_gives_tokens_to_admins_only_and_the_overview_asks_each_server() {
    // Server B is the remote one; A lists it with B's observer token.
    let (b, b_tokens) = start("servers-b", "").await;
    let extra = format!(
        r#""ui": {{ "servers": [
            {{ "name": "b", "url": "http://{}/", "token": "{}" }},
            {{ "name": "down", "url": "http://127.0.0.1:9" }} ] }},"#,
        b.addr, b_tokens.observer
    );
    let (a, t) = start("servers-a", &extra).await;

    let (r, _) = send(
        &a,
        Method::GET,
        "/api/v1/servers",
        &[("authorization", &bearer(&t.observer))],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let list = r.json()["data"].clone();
    assert_eq!(list[0]["name"], "b");
    assert_eq!(list[0]["url"], format!("http://{}", b.addr));
    assert_eq!(list[0]["has_token"], true);
    assert!(
        list[0].get("token").is_none(),
        "observers never see a token: {list}"
    );
    assert_eq!(list[1]["has_token"], false);

    // Operators get no token either (they use the overview or paste a token of their own).
    let (r, _) = send(
        &a,
        Method::GET,
        "/api/v1/servers",
        &[("authorization", &bearer(&t.operator))],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let list = r.json()["data"].clone();
    assert!(
        list[0].get("token").is_none(),
        "operators never see a token: {list}"
    );
    assert_eq!(list[0]["has_token"], true);
    assert!(!r.text.contains(&b_tokens.observer), "{}", r.text);

    // Admins get the token.
    let (r, _) = send(
        &a,
        Method::GET,
        "/api/v1/servers",
        &[("authorization", &bearer(&t.admin))],
        Vec::new(),
    )
    .await;
    assert_eq!(r.json()["data"][0]["token"], b_tokens.observer.as_str());

    // GET /config redacts the token like every secret.
    let (r, _) = send(
        &a,
        Method::GET,
        "/api/v1/config",
        &[("authorization", &bearer(&t.operator))],
        Vec::new(),
    )
    .await;
    assert_eq!(
        r.json()["data"]["config"]["ui"]["servers"][0]["token"],
        "***"
    );

    // The overview: this server first, then B (reachable) and the dead one.
    let (r, _) = send(
        &a,
        Method::GET,
        "/api/v1/servers/overview",
        &[("authorization", &bearer(&t.observer))],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let all = r.json()["data"].as_array().unwrap().clone();
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(all[0]["local"], true);
    assert_eq!(all[0]["streams_total"], 1);
    assert_eq!(all[1]["name"], "b");
    assert_eq!(all[1]["reachable"], true, "{:?}", all[1]);
    assert_eq!(all[1]["streams_total"], 1);
    assert_eq!(all[2]["name"], "down");
    assert_eq!(all[2]["reachable"], false);
    assert!(all[2]["error"].is_string());
    assert!(!r.text.contains(&b_tokens.observer), "{}", r.text);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cors_admits_listed_origins_with_a_token_only() {
    let extra = format!(r#""http": {{ "cors_origins": ["{ORIGIN}"] }},"#);
    let (s, t) = start("cors", &extra).await;
    let obs = bearer(&t.observer);

    // Preflight: answered before the login check.
    let (r, _) = send(
        &s,
        Method::OPTIONS,
        "/api/v1/streams/a/restart",
        &[
            ("origin", ORIGIN),
            ("access-control-request-method", "POST"),
            ("access-control-request-headers", "authorization"),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(r.headers["access-control-allow-origin"], ORIGIN);
    assert!(
        r.headers["access-control-allow-headers"]
            .to_str()
            .unwrap()
            .contains("authorization")
    );
    assert!(r.headers.get("access-control-allow-credentials").is_none());

    // A listed origin with a token reads and gets the CORS header.
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams",
        &[("origin", ORIGIN), ("authorization", &obs)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.headers["access-control-allow-origin"], ORIGIN);

    // Another origin gets no CORS header (the browser hides the answer) and cannot mutate.
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams",
        &[
            ("origin", "https://evil.example.test"),
            ("authorization", &obs),
        ],
        Vec::new(),
    )
    .await;
    assert!(r.headers.get("access-control-allow-origin").is_none());
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/restart",
        &[
            ("origin", "https://evil.example.test"),
            ("authorization", &bearer(&t.operator)),
        ],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["error"]["code"], "forbidden_origin");

    // A listed origin may mutate with a token of a sufficient role.
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/restart",
        &[("origin", ORIGIN), ("authorization", &obs)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["error"]["code"], "forbidden_role");
    let (r, _) = send(
        &s,
        Method::POST,
        "/api/v1/streams/a/restart",
        &[("origin", ORIGIN), ("authorization", &bearer(&t.operator))],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    // The dashboard's own origin may be listed as well: its cookie requests stay same-origin.
    let own = format!("http://{}", s.addr);
    let text = std::fs::read_to_string(&s.path).unwrap().replace(
        &format!(r#""{ORIGIN}""#),
        &format!(r#""{ORIGIN}", "{own}""#),
    );
    s.write_config(&text);
    s.wait_until("the own origin is listed", async |s| {
        s.store.config().http.cors_origins.len() == 2
    })
    .await;
    let login = s.login("127.0.0.1", "admin", PASSWORD).await;
    let cookie = login.headers["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let host = s.addr.to_string();
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams",
        &[("origin", &own), ("host", &host), ("cookie", &cookie)],
        Vec::new(),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "own origin keeps the session: {}",
        r.text
    );

    // A session cookie is not accepted from another origin, even a listed one.
    let login = s.login("127.0.0.1", "admin", PASSWORD).await;
    assert_eq!(login.status, StatusCode::OK);
    let cookie = login.headers["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams",
        &[("cookie", &cookie)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "same origin works");
    let (r, _) = send(
        &s,
        Method::GET,
        "/api/v1/streams",
        &[("origin", ORIGIN), ("cookie", &cookie)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);

    // The WebSocket takes the token as a subprotocol from a listed origin.
    let mut request = format!("ws://{}/api/v1/ws", s.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", ORIGIN.parse().unwrap());
    request.headers_mut().insert(
        "sec-websocket-protocol",
        format!("gammity.v1, gammity.bearer.{}", t.observer)
            .parse()
            .unwrap(),
    );
    let (mut ws, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(response.headers()["sec-websocket-protocol"], "gammity.v1");
    let hello = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let hello: serde_json::Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["role"], "observer");

    // Without a token the upgrade from that origin is refused.
    let mut request = format!("ws://{}/api/v1/ws", s.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", ORIGIN.parse().unwrap());
    request
        .headers_mut()
        .insert("cookie", cookie.parse().unwrap());
    assert!(tokio_tungstenite::connect_async(request).await.is_err());
}
