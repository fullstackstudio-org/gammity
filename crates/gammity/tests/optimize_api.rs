//! `GET /api/v1/system/optimize` and `POST /api/v1/system/optimize/refresh`: the shape of the
//! report, who may read it and who may ask for a new reading. The checks themselves are tested
//! against fixture trees in `gammity-api` (`optimize::*`); this test is about the route on the
//! machine the tests run on, so it only asserts what holds on every host.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashSet;
use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn hash(password: &str) -> String {
    use argon2::password_hash::PasswordHasher;
    let params = argon2::Params::new(8, 1, 1, None).unwrap();
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

struct Setup {
    server: Server,
    admin: String,
    operator: String,
    observer: String,
}

async fn setup(tag: &str) -> Setup {
    let mut tokens = Vec::new();
    let mut hashes = Vec::new();
    for _ in 0..3 {
        let (token, hash) = gammity_api::auth::new_api_token().unwrap();
        tokens.push(token);
        hashes.push(hash);
    }
    let config = json!({
        "version": 1,
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("long enough password") }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": hashes[0] },
            { "name": "ops", "role": "operator", "token_hash": hashes[1] },
            { "name": "eyes", "role": "observer", "token_hash": hashes[2] },
        ],
    });
    let server = Server::start(tag, &serde_json::to_string_pretty(&config).unwrap()).await;
    Setup {
        server,
        admin: tokens[0].clone(),
        operator: tokens[1].clone(),
        observer: tokens[2].clone(),
    }
}

async fn call(s: &Server, token: Option<&str>, method: Method, path: &str) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("/api/v1{path}"));
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let mut request = builder.body(Body::empty()).unwrap();
    let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

const STATUSES: [&str; 5] = ["ok", "warn", "fail", "info", "unknown"];
const CATEGORIES: [&str; 4] = ["network", "system", "gpu", "dvb"];

fn assert_report_shape(data: &Value) {
    assert!(data["generated_at_ms"].as_u64().unwrap() > 0);
    assert!(["linux", "not linux"].contains(&data["platform"].as_str().unwrap()));
    let checks = data["checks"].as_array().unwrap();
    assert!(!checks.is_empty());

    let mut ids = HashSet::new();
    let mut counts = [0u64; 5];
    for c in checks {
        let id = c["id"].as_str().unwrap();
        assert!(ids.insert(id.to_owned()), "duplicate id {id}");
        let category = c["category"].as_str().unwrap();
        assert!(CATEGORIES.contains(&category), "{category}");
        assert!(
            id.starts_with(&format!("{category}.")),
            "{id} in {category}"
        );
        assert!(!c["title"].as_str().unwrap().is_empty());
        let status = c["status"].as_str().unwrap();
        let at = STATUSES.iter().position(|s| *s == status).unwrap();
        counts[at] += 1;
        assert!(c["current"].is_string(), "{id}: current");
        assert!(c["detail"].is_string(), "{id}: detail");
        if let Some(fix) = c.get("fix") {
            assert!(!fix["text"].as_str().unwrap().is_empty(), "{id}: fix text");
            assert!(fix.get("command").is_none_or(Value::is_string));
            assert!(fix.get("docs").is_none_or(Value::is_string));
        }
        // A check that asks for a change says what to change.
        if status == "warn" || status == "fail" {
            assert!(c.get("fix").is_some(), "{id} is {status} without a fix");
        }
    }
    let summary = &data["summary"];
    for (i, name) in STATUSES.iter().enumerate() {
        assert_eq!(summary[name].as_u64().unwrap(), counts[i], "summary.{name}");
    }
    // The categories are grouped: once left, a category does not come back.
    let order: Vec<&str> = checks
        .iter()
        .map(|c| c["category"].as_str().unwrap())
        .collect();
    let mut seen = Vec::new();
    for category in order {
        if seen.last() != Some(&category) {
            assert!(!seen.contains(&category), "category {category} is split");
            seen.push(category);
        }
    }
}

#[tokio::test]
async fn every_dashboard_role_reads_the_report() {
    let s = setup("optimize-read").await;
    for token in [&s.admin, &s.operator, &s.observer] {
        let r = call(&s.server, Some(token), Method::GET, "/system/optimize").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let body = r.json();
        assert_eq!(body["ok"], json!(true));
        assert_report_shape(&body["data"]);
    }
    s.server.cancel.cancel();
}

#[tokio::test]
async fn the_report_needs_a_login() {
    let s = setup("optimize-401").await;
    let r = call(&s.server, None, Method::GET, "/system/optimize").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
    let r = call(&s.server, None, Method::POST, "/system/optimize/refresh").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
    s.server.cancel.cancel();
}

#[tokio::test]
async fn an_observer_may_not_refresh() {
    let s = setup("optimize-refresh-role").await;
    let r = call(
        &s.server,
        Some(&s.observer),
        Method::POST,
        "/system/optimize/refresh",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    s.server.cancel.cancel();
}

#[tokio::test]
async fn the_report_is_cached_and_refresh_reads_again() {
    let s = setup("optimize-cache").await;
    let first = call(
        &s.server,
        Some(&s.operator),
        Method::GET,
        "/system/optimize",
    )
    .await;
    let second = call(
        &s.server,
        Some(&s.observer),
        Method::GET,
        "/system/optimize",
    )
    .await;
    assert_eq!(
        first.json()["data"]["generated_at_ms"],
        second.json()["data"]["generated_at_ms"],
        "a second read within a few seconds is the cached report"
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let r = call(
        &s.server,
        Some(&s.operator),
        Method::POST,
        "/system/optimize/refresh",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_report_shape(&r.json()["data"]);
    assert!(
        r.json()["data"]["generated_at_ms"].as_u64().unwrap()
            > first.json()["data"]["generated_at_ms"].as_u64().unwrap()
    );
    s.server.cancel.cancel();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn on_linux_the_network_checks_read_the_host() {
    let s = setup("optimize-linux").await;
    let r = call(&s.server, Some(&s.admin), Method::GET, "/system/optimize").await;
    let data = r.json()["data"].clone();
    assert_eq!(data["platform"], json!("linux"));
    let checks = data["checks"].as_array().unwrap();
    let rmem = checks.iter().find(|c| c["id"] == "network.rmem").unwrap();
    assert_ne!(rmem["status"], json!("unknown"), "{rmem}");
    assert!(rmem["recommended"].as_str().unwrap().contains("64 MiB"));
    s.server.cancel.cancel();
}
