//! Config versions and rollback end to end (AD-42): every accepted change is a version, a
//! restore goes through the normal change path (If-Match, change plan, audit, new version),
//! versions that no longer validate can be read but not restored, and none of it is for
//! anyone but administrators.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server, fixture};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const SECRET: &str = "play-secret-that-stays-in-the-version";

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

fn stream(id: &str) -> Value {
    json!({
        "id": id,
        "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    })
}

fn config() -> (String, Tokens) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        // The secret of the tests: the token of a static access backend.
        "auth": { "backends": [{ "type": "static", "id": "list", "tokens": [{ "token": SECRET }] }] },
        // Users make the API require credentials (without any it is localhost only).
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("correct horse") }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": admin_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash },
            { "name": "look", "role": "observer", "token_hash": observer_hash },
        ],
        "streams": [stream("a"), stream("b")],
    });
    (
        serde_json::to_string_pretty(&config).unwrap(),
        Tokens {
            admin,
            operator,
            observer,
        },
    )
}

/// One request with a Bearer token; writes carry `if_match` as `If-Match`.
async fn call(
    s: &Server,
    token: &str,
    method: Method,
    uri: &str,
    if_match: Option<&str>,
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(rev) = if_match {
        builder = builder.header(header::IF_MATCH, rev);
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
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

async fn get(s: &Server, t: &Tokens, uri: &str) -> Reply {
    call(s, &t.admin, Method::GET, uri, None, None).await
}

/// Renames stream `a` through the API (a PATCH), as the admin.
async fn rename(s: &Server, t: &Tokens, name: &str) -> String {
    let r = call(
        s,
        &t.admin,
        Method::PATCH,
        "/api/v1/streams/a",
        Some(&s.revision()),
        Some(json!({ "name": name })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["revision"].as_str().unwrap().to_owned()
}

async fn versions(s: &Server, t: &Tokens) -> Vec<Value> {
    let r = get(s, t, "/api/v1/config/history").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"]["versions"].as_array().unwrap().clone()
}

async fn audit_records(s: &Server, t: &Tokens) -> Vec<Value> {
    s.api.audit().flush().await;
    let r = get(s, t, "/api/v1/audit?limit=1000").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let mut list = r.json()["data"]["records"].as_array().unwrap().clone();
    list.reverse();
    list
}

fn stream_name(s: &Server, id: &str) -> Option<String> {
    s.store
        .config()
        .streams
        .iter()
        .find(|st| st.id == id)
        .and_then(|st| st.name.clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_make_versions_and_a_restore_is_one_more() {
    let (text, t) = config();
    let s = Server::start("history-restore", &text).await;
    let start = s.revision();

    // The starting config is the first version.
    let list = versions(&s, &t).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["source"], "start");
    assert_eq!(list[0]["revision"], start);
    assert_eq!(list[0]["current"], true);

    // Change A, then change B.
    let rev_a = rename(&s, &t, "Alpha").await;
    let rev_b = rename(&s, &t, "Beta").await;
    let list = versions(&s, &t).await;
    assert_eq!(list.len(), 3);
    assert_eq!(list[0]["revision"], rev_b);
    assert_eq!(list[0]["current"], true);
    assert_eq!(list[0]["source"], "api");
    assert_eq!(list[0]["actor"], "root");
    assert_eq!(list[0]["summary"]["streams"], 1);
    assert_eq!(list[1]["revision"], rev_a);
    assert_eq!(list[1]["current"], false);
    assert_eq!(stream_name(&s, "a").as_deref(), Some("Beta"));

    // The plan of restoring A: nothing is written.
    let plan = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{rev_a}/plan"),
        None,
        None,
    )
    .await;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.text);
    let plan = plan.json()["data"].clone();
    assert_eq!(plan["validation"]["valid"], true, "{plan}");
    assert_ne!(plan["severity"], "none", "{plan}");
    assert!(!plan["items"].as_array().unwrap().is_empty());
    assert_eq!(s.revision(), rev_b);

    // Restore A.
    let r = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{rev_a}/restore"),
        Some(&rev_b),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let body = r.json();
    assert_eq!(stream_name(&s, "a").as_deref(), Some("Alpha"));
    let restored = s.revision();
    assert_eq!(body["revision"], restored);
    assert_ne!(restored, rev_b);
    assert_eq!(body["plan"]["base_revision"], rev_b);
    assert_ne!(body["plan"]["severity"], "none");
    // The file on disk is the restored config.
    let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    assert_eq!(on_disk["streams"][0]["name"], "Alpha");

    // A new version, saying it is a restore and who did it.
    let list = versions(&s, &t).await;
    assert_eq!(list.len(), 4);
    assert_eq!(list[0]["source"], "restore");
    assert_eq!(list[0]["actor"], "root");
    assert_eq!(list[0]["revision"], restored);
    assert_eq!(list[0]["current"], true);
    assert_eq!(list[1]["current"], false);

    // Exactly one audit record, with the revision that was restored.
    let records = audit_records(&s, &t).await;
    let restores: Vec<&Value> = records
        .iter()
        .filter(|r| r["action"] == "config.restore")
        .collect();
    assert_eq!(restores.len(), 1, "{records:?}");
    let record = restores[0];
    assert_eq!(record["actor_name"], "root");
    assert_eq!(record["target"], rev_a);
    assert_eq!(record["detail"]["source_revision"], rev_a);
    assert_eq!(record["revision_before"], rev_b);
    assert_eq!(record["revision_after"], restored);
    assert_eq!(record["changes"][0]["path"], "streams[a].name");
    assert_eq!(record["changes"][0]["after"], "Alpha");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_the_hand_written_start_gives_a_canonical_new_revision() {
    let (text, t) = config();
    let s = Server::start("history-start", &text).await;
    let start = s.revision();
    let rev_a = rename(&s, &t, "Alpha").await;
    let r = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{start}/restore"),
        Some(&rev_a),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // The file was pretty-printed by hand; the restore writes the canonical form, so it is a
    // revision of its own, not the starting one.
    assert_ne!(s.revision(), start);
    assert_ne!(s.revision(), rev_a);
    assert_eq!(stream_name(&s, "a"), None);
    assert_eq!(versions(&s, &t).await.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_if_match_is_a_conflict_and_changes_nothing() {
    let (text, t) = config();
    let s = Server::start("history-conflict", &text).await;
    let rev_a = rename(&s, &t, "Alpha").await;
    let rev_b = rename(&s, &t, "Beta").await;
    let audit_before = audit_records(&s, &t).await.len();

    let r = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{rev_a}/restore"),
        Some(&rev_a),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "revision_conflict");
    assert_eq!(r.json()["revision"], rev_b);
    assert_eq!(s.revision(), rev_b);
    assert_eq!(stream_name(&s, "a").as_deref(), Some("Beta"));
    assert_eq!(versions(&s, &t).await.len(), 3);
    assert_eq!(audit_records(&s, &t).await.len(), audit_before);

    // No If-Match at all: 428.
    let r = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{rev_a}/restore"),
        None,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_REQUIRED, "{}", r.text);

    // An unknown version.
    let r = call(
        &s,
        &t.admin,
        Method::POST,
        "/api/v1/config/history/0000000000000000/restore",
        Some(&rev_b),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "version_not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_that_no_longer_validates_can_be_read_but_not_restored() {
    let (text, t) = config();
    let s = Server::start("history-invalid", &text).await;
    // A version of an older schema: it has a key this gammity does not know.
    let old = r#"{ "version": 1, "retired_setting": { "token": "old-secret" } }"#;
    let name = "1000-feedfacefeedface.json";
    let dir = s.dir.join("data").join("config-history");
    std::fs::write(dir.join(name), old).unwrap();
    let rev = "feedfacefeedface";

    let list = versions(&s, &t).await;
    assert_eq!(list.len(), 2);
    assert_eq!(list[1]["revision"], rev);
    assert_eq!(list[1]["source"], "unknown");

    let r = get(&s, &t, &format!("/api/v1/config/history/{rev}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let data = &r.json()["data"];
    assert_eq!(data["restorable"], false);
    assert!(!data["problems"].as_array().unwrap().is_empty());
    assert_eq!(data["config"]["retired_setting"]["token"], "***");
    assert!(!r.text.contains("old-secret"));

    // It can be compared as JSON.
    let r = get(&s, &t, &format!("/api/v1/config/history/{rev}/diff")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let changes = r.json()["data"]["changes"].as_array().unwrap().clone();
    assert!(
        changes
            .iter()
            .any(|c| c["path"].as_str().unwrap().starts_with("retired_setting"))
    );
    assert!(!r.text.contains("old-secret"));

    // The plan says it is invalid; the restore answers with the problems and changes nothing.
    let plan = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{rev}/plan"),
        None,
        None,
    )
    .await;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.text);
    assert_eq!(plan.json()["data"]["validation"]["valid"], false);
    let before = s.revision();
    let r = call(
        &s,
        &t.admin,
        Method::POST,
        &format!("/api/v1/config/history/{rev}/restore"),
        Some(&before),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "config_invalid");
    assert!(!r.json()["error"]["details"].as_array().unwrap().is_empty());
    assert_eq!(s.revision(), before);
    assert_eq!(versions(&s, &t).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn versions_are_redacted_unless_the_secrets_are_asked_for_and_diffs_never_show_them() {
    let (text, t) = config();
    let s = Server::start("history-secrets", &text).await;
    let start = s.revision();
    let rev_a = rename(&s, &t, "Alpha").await;

    let r = get(&s, &t, &format!("/api/v1/config/history/{start}")).await;
    assert_eq!(r.status, StatusCode::OK);
    let data = r.json()["data"].clone();
    assert_eq!(data["redacted"], true);
    assert_eq!(data["restorable"], true);
    assert_eq!(
        data["config"]["auth"]["backends"][0]["tokens"][0]["token"],
        "***"
    );
    assert!(!r.text.contains(SECRET));

    let r = get(&s, &t, &format!("/api/v1/config/history/{start}?secrets=1")).await;
    let data = r.json()["data"].clone();
    assert_eq!(data["redacted"], false);
    assert_eq!(
        data["config"]["auth"]["backends"][0]["tokens"][0]["token"],
        SECRET
    );

    // The structured diff of the start against the running config, and against a version.
    let r = get(&s, &t, &format!("/api/v1/config/history/{start}/diff")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let diff = r.json()["data"].clone();
    assert_eq!(diff["from"]["revision"], start);
    assert_eq!(diff["against"]["kind"], "current");
    assert_eq!(diff["against"]["revision"], rev_a);
    let changes = diff["changes"].as_array().unwrap();
    let name = changes
        .iter()
        .find(|c| c["path"] == "streams[a].name")
        .unwrap_or_else(|| panic!("{changes:?}"));
    assert_eq!(name["after"], "Alpha");
    assert!(name.get("before").is_none());
    assert!(!r.text.contains(SECRET));

    let r = get(
        &s,
        &t,
        &format!("/api/v1/config/history/{rev_a}/diff?against={start}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let diff = r.json()["data"].clone();
    assert_eq!(diff["against"]["kind"], "version");
    assert_eq!(diff["changes"][0]["before"], "Alpha");
    let r = get(
        &s,
        &t,
        &format!("/api/v1/config/history/{start}/diff?against=nope0000nope0000"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_edit_is_a_version_too() {
    let (text, t) = config();
    let s = Server::start("history-file", &text).await;
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v["streams"][0]["name"] = json!("Edited by hand");
    std::fs::write(&s.path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    // The version is saved just before the reloaded config becomes current, so wait for both.
    s.wait_until("the version of the file edit", async |s| {
        let list = versions(s, &t).await;
        list.len() == 2 && list[0]["current"] == true
    })
    .await;
    let list = versions(&s, &t).await;
    assert_eq!(list[0]["source"], "file");
    assert_eq!(list[0]["actor"], "file");
    assert_eq!(list[0]["current"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_administrators_get_versions() {
    let (text, t) = config();
    let s = Server::start("history-roles", &text).await;
    let rev = s.revision();
    for token in [&t.operator, &t.observer] {
        for (method, uri) in [
            (Method::GET, "/api/v1/config/history".to_owned()),
            (Method::GET, format!("/api/v1/config/history/{rev}")),
            (
                Method::GET,
                format!("/api/v1/config/history/{rev}?secrets=1"),
            ),
            (Method::GET, format!("/api/v1/config/history/{rev}/diff")),
            (Method::POST, format!("/api/v1/config/history/{rev}/plan")),
            (
                Method::POST,
                format!("/api/v1/config/history/{rev}/restore"),
            ),
        ] {
            let r = call(&s, token, method.clone(), &uri, Some(&rev), None).await;
            assert_eq!(
                r.status,
                StatusCode::FORBIDDEN,
                "{method} {uri}: {}",
                r.text
            );
            assert!(!r.text.contains(SECRET));
        }
    }
    // And without any credentials.
    let r = s
        .call(Method::GET, "/api/v1/config/history", "192.0.2.10", &[])
        .await;
    assert!(
        r.status == StatusCode::UNAUTHORIZED || r.status == StatusCode::FORBIDDEN,
        "{}",
        r.status
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keep_zero_saves_nothing_new() {
    let (text, t) = config();
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v["settings"] = json!({ "config_history": { "keep": 0 } });
    let s = Server::start("history-off", &serde_json::to_string_pretty(&v).unwrap()).await;
    rename(&s, &t, "Alpha").await;
    let r = get(&s, &t, "/api/v1/config/history").await;
    assert_eq!(r.json()["data"]["keep"], 0);
    assert!(versions(&s, &t).await.is_empty());
}
