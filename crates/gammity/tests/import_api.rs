//! `POST /api/v1/import/{platform}`: admin only, converts without saving, and with
//! `?merge=` returns the running config combined with the import, its secrets redacted, in
//! a form `PUT /config` accepts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Server, fixture};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSPHRASE: &str = "existing-srt-passphrase";

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

async fn start(tag: &str) -> (Server, Tokens) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        "api_tokens": [
            { "name": "a", "role": "admin", "token_hash": admin_hash },
            { "name": "o", "role": "operator", "token_hash": operator_hash },
            { "name": "b", "role": "observer", "token_hash": observer_hash }
        ],
        "streams": [ {
            "id": "news",
            "inputs": [ { "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") } ],
            "outputs": [ { "type": "srt", "id": "s", "mode": "listener", "port": 19999,
                           "passphrase": PASSPHRASE, "enabled": false } ]
        } ]
    });
    let server = Server::start(tag, &serde_json::to_string_pretty(&config).unwrap()).await;
    (
        server,
        Tokens {
            admin,
            operator,
            observer,
        },
    )
}

/// An Astra config with a stream whose id collides with the running config.
fn astra() -> String {
    json!({
        "make_stream": [
            { "id": "news", "name": "News", "input": [ format!("file://{}", fixture("h264_aac_spts.ts")) ] },
            { "id": "sport", "name": "Sport", "input": [ format!("file://{}", fixture("h264_aac_spts.ts")) ],
              "output": [ "udp://239.255.10.1:1234#ttl=4" ] }
        ],
        "users": { "ops": { "type": 2, "cipher": "0123456789abcdef0123456789abcdef", "enable": true } },
        "gid": 1
    })
    .to_string()
}

async fn post(server: &Server, token: &str, uri: &str, body: String) -> (StatusCode, Value) {
    request(server, Method::POST, token, uri, body, None).await
}

async fn request(
    server: &Server,
    method: Method,
    token: &str,
    uri: &str,
    body: String,
    if_match: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/octet-stream");
    if let Some(rev) = if_match {
        builder = builder.header(header::IF_MATCH, rev);
    }
    let mut req = builder.body(Body::from(body)).unwrap();
    let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(peer));
    let response = server.app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_admins_import_and_nothing_is_saved() {
    let (server, tokens) = start("import-roles").await;
    let before = std::fs::read_to_string(&server.path).unwrap();
    let revision = server.store.revision().short().to_owned();

    for token in [&tokens.operator, &tokens.observer] {
        let (status, _) = post(&server, token, "/api/v1/import/astra", astra()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, body) = post(&server, "not-a-token", "/api/v1/import/astra", astra()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, body) = post(&server, &tokens.admin, "/api/v1/import/astra", astra()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["platform"], "astra");
    let streams = data["config"]["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[1]["outputs"][0]["ttl"], 4);
    assert_eq!(data["config"]["users"][0]["enabled"], false);
    let report = data["report"].as_array().unwrap();
    assert!(
        report
            .iter()
            .any(|r| r["severity"] == "warning" && r["path_in_source"] == "users.ops")
    );
    assert!(data.get("merged").is_none());

    // Nothing was written or applied.
    assert_eq!(std::fs::read_to_string(&server.path).unwrap(), before);
    assert_eq!(server.store.revision().short(), revision);
    assert!(server.store.config().stream("sport").is_none());

    let (status, _) = post(&server, &tokens.admin, "/api/v1/import/flussonic", astra()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = post(
        &server,
        &tokens.admin,
        "/api/v1/import/astra",
        "{ not json".into(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "import_failed", "{body}");
    let (status, _) = post(
        &server,
        &tokens.admin,
        "/api/v1/import/astra?merge=sideways",
        astra(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merged_config_hides_running_secrets_and_saves_with_put() {
    let (server, tokens) = start("import-merge").await;

    let (status, body) = post(
        &server,
        &tokens.admin,
        "/api/v1/import/astra?merge=rename",
        astra(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    let merged = data["merged"].clone();
    let ids: Vec<&str> = merged["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["news", "news-2", "sport"]);
    assert!(
        !merged.to_string().contains(PASSPHRASE),
        "the running config's secret must not leak: {merged}"
    );
    assert_eq!(merged["streams"][0]["outputs"][0]["passphrase"], "***");
    assert_eq!(data["merge_problems"], json!([]), "{data}");

    // Skip mode leaves the existing stream alone.
    let (_, skipped) = post(
        &server,
        &tokens.admin,
        "/api/v1/import/astra?merge=skip",
        astra(),
    )
    .await;
    let ids: Vec<&str> = skipped["data"]["merged"]["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["news", "sport"]);

    // Saving goes through PUT /config with If-Match; the stored passphrase is kept.
    let revision = server.store.revision().short().to_owned();
    let (status, body) = request(
        &server,
        Method::PUT,
        &tokens.admin,
        "/api/v1/config",
        merged.to_string(),
        Some(&revision),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    server
        .wait_until("the imported stream is applied", async |s| {
            s.store.config().stream("sport").is_some()
        })
        .await;
    let file = std::fs::read_to_string(&server.path).unwrap();
    assert!(file.contains(PASSPHRASE), "the stored passphrase is kept");
    assert!(file.contains("\"news-2\""));
}
