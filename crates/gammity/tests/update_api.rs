//! `POST /api/v1/system/update` (AD-73) against a fake GitHub: the route only writes a
//! request for the root helper, and only for an admin, with the feature on and the helper
//! present, one at a time, at most once per 10 minutes, never a pre-release unless allowed,
//! never a silent downgrade and never the running version. `GET /system/update` shows the
//! helper's status file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use axum::{Json, Router, routing::get};
use common::{Reply, Server};
use gammity_api::UpdateApiConfig;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PEER: &str = "192.0.2.10";

fn hash(password: &str) -> String {
    use argon2::password_hash::PasswordHasher;
    let params = argon2::Params::new(8, 1, 1, None).unwrap();
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn release(tag: &str, prerelease: bool) -> Value {
    json!({
        "tag_name": tag,
        "html_url": format!("https://github.com/o/n/releases/tag/{tag}"),
        "prerelease": prerelease,
        "assets": [],
    })
}

async fn fake_github() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/repos/o/n/releases/latest",
            get(|| async { Json(release("v9.0.0", false)) }),
        )
        .route(
            "/repos/o/n/releases/tags/{tag}",
            get(
                |axum::extract::Path(tag): axum::extract::Path<String>| async move {
                    match tag.as_str() {
                        "v9.0.0" | "v1.0.0" | "v0.0.1" => {
                            Json(release(&tag, false)).into_response()
                        }
                        "v8.5.0" => Json(release(&tag, true)).into_response(),
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

use axum::response::IntoResponse;

struct Setup {
    server: Server,
    admin: String,
    operator: String,
    update_dir: PathBuf,
    unit: PathBuf,
}

async fn setup(tag: &str, api_on: bool) -> Setup {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        "settings": { "update": { "api": api_on } },
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("long enough password") }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": admin_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash },
        ],
    });
    let server = Server::start(tag, &serde_json::to_string_pretty(&config).unwrap()).await;
    let update_dir = server.dir.join("state").join("update");
    let unit = server.dir.join("gammity-update.path");
    let github = fake_github().await;
    server.api.hub().set_update_api(
        UpdateApiConfig::new(update_dir.clone(), vec![unit.clone()])
            .with_github(&github, "o/n")
            .with_running("1.0.0"),
    );
    Setup {
        server,
        admin,
        operator,
        update_dir,
        unit,
    }
}

async fn call(s: &Server, token: &str, method: Method, body: Option<Value>) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri("/api/v1/system/update")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    let peer: SocketAddr = format!("{PEER}:50000").parse().unwrap();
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

fn code(r: &Reply) -> String {
    r.json()["error"]["code"].as_str().unwrap_or("").to_owned()
}

async fn post(s: &Setup, version: &str) -> Reply {
    call(
        &s.server,
        &s.admin,
        Method::POST,
        Some(json!({ "version": version })),
    )
    .await
}

fn request_file(dir: &Path) -> PathBuf {
    dir.join("request.json")
}

#[tokio::test]
async fn disabled_or_without_helper_is_refused() {
    let s = setup("upd-off", false).await;
    std::fs::write(&s.unit, "[Path]\n").unwrap();
    let r = post(&s, "latest").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(code(&r), "update_api_disabled");
    s.server.cancel.cancel();

    let s = setup("upd-nohelper", true).await;
    let r = post(&s, "latest").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(code(&r), "update_helper_missing");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sudo gammity update")
    );
    // The status says why the button is not offered.
    let g = call(&s.server, &s.admin, Method::GET, None).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.text);
    assert_eq!(g.json()["data"]["api"]["enabled"], json!(true));
    assert_eq!(g.json()["data"]["api"]["helper"], json!(false));
    assert!(!request_file(&s.update_dir).exists());
    s.server.cancel.cancel();
}

#[tokio::test]
async fn admin_request_is_validated_and_written() {
    let s = setup("upd-on", true).await;
    std::fs::write(&s.unit, "[Path]\n").unwrap();

    // Operators may not.
    let r = call(
        &s.server,
        &s.operator,
        Method::POST,
        Some(json!({ "version": "latest" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    // But they see the status.
    let g = call(&s.server, &s.operator, Method::GET, None).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.text);

    // Malformed bodies and versions.
    let r = call(&s.server, &s.admin, Method::POST, Some(json!({ "v": 1 }))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    for bad in ["v1.2", "1.2.3", "v1.2.3-rc.1", "v1.2.3;id", "../latest"] {
        let r = post(&s, bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text);
        assert_eq!(code(&r), "invalid_version");
    }
    // Unknown release, pre-release, the running version, a downgrade.
    let r = post(&s, "v7.7.7").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = post(&s, "v8.5.0").await;
    assert_eq!(code(&r), "prerelease_refused", "{}", r.text);
    let r = post(&s, "v1.0.0").await;
    assert_eq!(code(&r), "up_to_date", "{}", r.text);
    let r = post(&s, "v0.0.1").await;
    assert_eq!(code(&r), "downgrade_refused", "{}", r.text);
    assert!(!request_file(&s.update_dir).exists());

    // Accepted: "latest" is resolved to the tag the admin gets.
    let r = post(&s, "latest").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text);
    let data = r.json()["data"].clone();
    assert_eq!(data["to"], json!("v9.0.0"));
    assert_eq!(data["from"], json!("1.0.0"));
    assert_eq!(data["state"], json!("requested"));
    let path = request_file(&s.update_dir);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    let req: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(req["format"], json!(1));
    assert_eq!(req["version"], json!("v9.0.0"));
    assert_eq!(req["actor"], json!("root"));
    assert!(req.get("allow_downgrade").is_none());
    assert_eq!(req["id"], data["id"]);
    // The file passes the helper's checks (owned by this user, not writable by others).
    let me = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&path).unwrap());
    let read = gammity_update::request::read_request_file(&path, me).unwrap();
    assert!(read.validate(read.requested_at_ms).is_ok());

    let g = call(&s.server, &s.admin, Method::GET, None).await;
    let run = &g.json()["data"]["api"]["run"];
    assert_eq!(run["state"], json!("requested"), "{}", g.text);
    assert_eq!(run["to"], json!("v9.0.0"));
    assert_eq!(g.json()["data"]["api"]["helper"], json!(true));

    // One at a time.
    let r = post(&s, "latest").await;
    assert_eq!(code(&r), "update_in_progress", "{}", r.text);

    // The helper finished; the next request still waits for the rate limit.
    std::fs::remove_file(&path).unwrap();
    let mut done = gammity_update::status::read_status(&s.update_dir)
        .unwrap()
        .unwrap();
    done.advance(
        gammity_update::status::UpdateState::Failed,
        "test",
        done.updated_at_ms,
    )
    .unwrap();
    gammity_update::status::write_status(&s.update_dir, &done).unwrap();
    let r = post(&s, "latest").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text);
    assert_eq!(code(&r), "rate_limited");

    // Audited as system.update.
    s.server.api.audit().flush().await;
    let a = s
        .server
        .call(
            Method::GET,
            "/api/v1/audit?limit=100",
            PEER,
            &[("authorization", &format!("Bearer {}", s.admin))],
        )
        .await;
    let records = a.json()["data"]["records"].as_array().unwrap().clone();
    let updates: Vec<&Value> = records
        .iter()
        .filter(|r| r["action"] == json!("system.update"))
        .collect();
    assert!(!updates.is_empty(), "{}", a.text);
    assert!(
        updates.iter().any(|r| r["target"] == json!("v9.0.0")),
        "{updates:?}"
    );
    s.server.cancel.cancel();
}

#[tokio::test]
async fn downgrades_are_refused() {
    let s = setup("upd-down", true).await;
    std::fs::write(&s.unit, "[Path]\n").unwrap();
    let r = post(&s, "v0.0.1").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(code(&r), "downgrade_refused");
    let message = r.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("gammity update --version v0.0.1"),
        "{message}"
    );
    assert!(message.contains("--rollback"), "{message}");
    // The removed flag is an unknown field now.
    let r = call(
        &s.server,
        &s.admin,
        Method::POST,
        Some(json!({ "version": "v0.0.1", "allow_downgrade": true })),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    assert!(!request_file(&s.update_dir).exists());
    s.server.cancel.cancel();
}
