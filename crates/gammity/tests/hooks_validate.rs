//! `config.validate` end to end (hooks plan, task 7): a local validator decides about config
//! changes made through the API. An allowed change saves; a refused one is a `422` with the
//! validator's path and message and leaves file and running config alone; the plan route
//! shows the same problems with `dry_run: true`; a dead validator lets changes through with
//! `on_error: "allow"` and blocks them with `"deny"`, while editing the file still works; an
//! invalid draft never reaches a validator; and the request carries no secret.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use serde_json::{Value, json};

const PASSPHRASE: &str = "srt-passphrase-only-in-the-file";

/// What the validator answers next, and what it was asked.
#[derive(Clone)]
struct Validator {
    answer: Arc<Mutex<(u16, Value)>>,
    seen: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

impl Validator {
    fn answer(&self, status: u16, body: Value) {
        *self.answer.lock().unwrap() = (status, body);
    }

    fn seen(&self) -> Vec<(HeaderMap, Value)> {
        self.seen.lock().unwrap().clone()
    }
}

async fn validate(State(v): State<Validator>, headers: HeaderMap, body: String) -> Response {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    v.seen.lock().unwrap().push((headers, parsed));
    let (status, answer) = v.answer.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), Json(answer)).into_response()
}

async fn start_validator() -> (Validator, u16) {
    let v = Validator {
        answer: Arc::new(Mutex::new((200, json!({})))),
        seen: Arc::default(),
    };
    let app = axum::Router::new()
        .route("/validate", axum::routing::post(validate))
        .with_state(v.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (v, port)
}

/// A port nothing listens on.
fn dead_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(port: u16, on_error: &str) -> String {
    json!({
        "version": 1,
        "hooks": { "endpoints": [{
            "type": "config_validate", "id": "policy",
            "url": format!("http://127.0.0.1:{port}/validate"),
            "timeout_ms": 2000, "on_error": on_error
        }] },
        "streams": [{
            "id": "a",
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "outputs": [
                { "type": "http_ts", "id": "http" },
                { "type": "srt", "id": "srt", "enabled": false, "mode": "listener",
                  "port": 39071, "passphrase": PASSPHRASE }
            ]
        }]
    })
    .to_string()
}

async fn patch(s: &Server, body: &Value) -> common::Reply {
    let rev = s.revision();
    s.call_json(Method::PATCH, "/api/v1/streams/a", Some(&rev), body)
        .await
}

async fn plan(s: &Server, body: &Value) -> common::Reply {
    s.call_json(
        Method::POST,
        "/api/v1/streams/a/plan?action=patch",
        None,
        body,
    )
    .await
}

fn name_of(s: &Server) -> Option<String> {
    s.store.config().streams[0].name.clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn validators_decide_about_api_changes() {
    let (v, port) = start_validator().await;
    let s = Server::start("hooks-validate", &config(port, "allow")).await;

    // Allowed (no opinion): saved, and the validator saw the change.
    let r = patch(&s, &json!({ "name": "First" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(name_of(&s).as_deref(), Some("First"));
    let seen = v.seen();
    assert_eq!(seen.len(), 1);
    let (headers, body) = &seen[0];
    assert_eq!(headers["x-gammity-hook"], "config.validate");
    assert_eq!(body["hook"], "config.validate");
    assert_eq!(body["dry_run"], false);
    assert_eq!(body["origin"], "api");
    assert_eq!(body["config"]["streams"][0]["name"], "First");
    assert!(
        body["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().unwrap().contains("name")),
        "{body}"
    );
    // The candidate is redacted: no secret travels to a hook.
    let raw = serde_json::to_string(body).unwrap();
    assert!(!raw.contains(PASSPHRASE), "{raw}");
    assert!(raw.contains("***"));

    // Allowed with a warning: saved, the warning is in the plan of the answer.
    v.answer(
        200,
        json!({ "allow": true, "warnings": ["names are shown to viewers"] }),
    );
    let r = patch(&s, &json!({ "name": "Second" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let warnings = r.json()["plan"]["validation"]["warnings"].to_string();
    assert!(
        warnings.contains("hook policy: names are shown to viewers"),
        "{warnings}"
    );

    // Refused: 422 with the hook's path and message; nothing changed.
    v.answer(
        200,
        json!({ "allow": false, "problems": [
            { "path": "streams[0].inputs", "message": "every channel needs a backup input" }
        ] }),
    );
    let file_before = std::fs::read(&s.path).unwrap();
    let rev_before = s.revision();
    let r = patch(&s, &json!({ "name": "Third" })).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    let error = &r.json()["error"];
    assert_eq!(error["code"], "config_invalid");
    assert_eq!(error["details"][0]["path"], "streams[0].inputs");
    assert_eq!(
        error["details"][0]["message"],
        "hook policy: every channel needs a backup input"
    );
    assert_eq!(std::fs::read(&s.path).unwrap(), file_before);
    assert_eq!(s.revision(), rev_before);
    assert_eq!(name_of(&s).as_deref(), Some("Second"));

    // A 4xx refusal with a reason.
    v.answer(403, json!({ "reason": "changes are frozen tonight" }));
    let r = patch(&s, &json!({ "name": "Third" })).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(
        r.json()["error"]["details"][0]["message"],
        "hook policy: changes are frozen tonight"
    );

    // The plan shows the same problems; the validator was told it is a dry run.
    v.answer(
        200,
        json!({ "allow": false, "problems": [
            { "path": "streams[0].inputs", "message": "every channel needs a backup input" }
        ] }),
    );
    let asked = v.seen().len();
    let r = plan(&s, &json!({ "name": "Third" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let validation = &r.json()["data"]["validation"];
    assert_eq!(validation["valid"], false, "{validation}");
    assert_eq!(validation["problems"][0]["path"], "streams[0].inputs");
    assert_eq!(
        validation["problems"][0]["message"],
        "hook policy: every channel needs a backup input"
    );
    let seen = v.seen();
    assert_eq!(seen.len(), asked + 1);
    assert_eq!(seen[asked].1["dry_run"], true);
    assert_eq!(name_of(&s).as_deref(), Some("Second"));

    // An invalid draft (two outputs with one id) gets the built-in error; no hook is asked.
    v.answer(200, json!({}));
    let asked = v.seen().len();
    let r = patch(
        &s,
        &json!({ "outputs": [
            { "type": "http_ts", "id": "dup" }, { "type": "http_ts", "id": "dup" }
        ] }),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert!(!r.text.contains("hook policy"), "{}", r.text);
    let r = plan(
        &s,
        &json!({ "outputs": [
            { "type": "http_ts", "id": "dup" }, { "type": "http_ts", "id": "dup" }
        ] }),
    )
    .await;
    assert_eq!(r.json()["data"]["validation"]["valid"], false);
    assert_eq!(
        v.seen().len(),
        asked,
        "an invalid draft reached the validator"
    );

    // A change that changes nothing asks nobody.
    let r = patch(&s, &json!({ "name": "Second" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(v.seen().len(), asked);

    // The refused change is in the audit log.
    let audit = s.get("/api/v1/audit?limit=50").await.json();
    let records = audit["data"]["records"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let refused: Vec<&Value> = records
        .iter()
        .filter(|r| r["action"] == "config.refused_by_hook")
        .collect();
    assert!(!refused.is_empty(), "{audit:#}");
    assert_eq!(refused[0]["detail"]["hooks"][0]["hook"], "policy");
    assert_eq!(refused[0]["result"], "failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_validator_follows_on_error_and_the_file_stays_open() {
    let port = dead_port();
    let s = Server::start("hooks-validate-dead", &config(port, "allow")).await;

    // allow (the default): saved, with a warning that the hook could not be asked.
    let r = patch(&s, &json!({ "name": "Allowed" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let warnings = r.json()["plan"]["validation"]["warnings"].to_string();
    assert!(
        warnings.contains("hook policy: could not be asked"),
        "{warnings}"
    );
    assert_eq!(name_of(&s).as_deref(), Some("Allowed"));

    // deny, set in the file and reloaded: no validator is asked for a reload.
    s.write_config(&config(port, "deny"));
    let store = s.store.clone();
    let _ = tokio::task::spawn_blocking(move || store.reload())
        .await
        .unwrap();
    assert_eq!(name_of(&s), None, "the file has no name");
    let r = patch(&s, &json!({ "name": "Denied" })).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    let message = r.json()["error"]["details"][0]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.starts_with("hook policy: could not be asked"),
        "{message}"
    );
    assert!(
        message.contains("config file can still be edited"),
        "{message}"
    );
    assert_eq!(name_of(&s), None);

    // The way out: the file. Removing the validator there works without it.
    let mut text: Value = serde_json::from_str(&config(port, "deny")).unwrap();
    text.as_object_mut().unwrap().remove("hooks");
    text["streams"][0]["name"] = json!("From the file");
    s.write_config(&text.to_string());
    let store = s.store.clone();
    let _ = tokio::task::spawn_blocking(move || store.reload())
        .await
        .unwrap();
    assert_eq!(name_of(&s).as_deref(), Some("From the file"));
    let r = patch(&s, &json!({ "name": "Through the API again" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}
