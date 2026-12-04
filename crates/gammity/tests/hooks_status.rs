//! The status and test routes of the hooks (hooks plan, task 10): `GET /hooks` shows the
//! script switch and what each endpoint did, `POST /hooks/test` makes one uncounted call to a
//! candidate endpoint and answers without an address or a credential, the stream state shows
//! the `resolve` of an input, the EPG source status names its hook, and `/metrics` has the five
//! hook families after one call.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use serde_json::{Value, json};

/// Long and unique, so a leak into an answer is found.
const TOKEN: &str = "tokS-4d8e2f6a1c9b";

/// What each path of the hook server answers.
#[derive(Clone, Default)]
struct Mock {
    seen: Arc<Mutex<HashMap<String, Vec<Value>>>>,
}

async fn hook(State(m): State<Mock>, Path(what): Path<String>, body: String) -> Response {
    let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    m.seen
        .lock()
        .unwrap()
        .entry(what.clone())
        .or_default()
        .push(request);
    match what.as_str() {
        "ok" => Json(json!({
            "url": format!("http://127.0.0.1:9/live/index.m3u8?token={TOKEN}"),
            "mirrors": ["http://127.0.0.1:9/b/index.m3u8"],
            "headers": { "Authorization": format!("Bearer {TOKEN}") },
            "ttl_s": 120
        }))
        .into_response(),
        "refuse" => (
            StatusCode::FORBIDDEN,
            Json(json!({ "reason": "no address for this channel" })),
        )
            .into_response(),
        "slow" => {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Json(json!({ "url": "http://127.0.0.1:9/x" })).into_response()
        }
        "boom" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        "noop" => StatusCode::NO_CONTENT.into_response(),
        "bad" => Json(json!({ "url": "ftp://127.0.0.1:9/x" })).into_response(),
        "allow" => Json(&json!({})).into_response(),
        "deny" => Json(json!({
            "allow": false,
            "problems": [{ "path": "streams[0]", "message": "not on a Thursday" }]
        }))
        .into_response(),
        "guide" => Json(json!({
            "channels": [{ "id": "101", "name": "Example News" }],
            "programmes": [
                { "channel": "101", "start": now(), "stop": now() + 1800, "title": "News" },
                { "channel": "101", "start": now() + 3600, "stop": now() + 3000, "title": "Backwards" }
            ]
        }))
        .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

async fn start_mock() -> (Mock, u16) {
    let m = Mock::default();
    let app = axum::Router::new()
        .route("/{what}", axum::routing::post(hook))
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (m, port)
}

fn dead_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(port: u16) -> String {
    let url = |p: &str| format!("http://127.0.0.1:{port}/{p}");
    json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "input_resolve", "id": "provider", "url": url("ok"),
              "allowed_hosts": ["127.0.0.1"], "timeout_ms": 1000,
              "secret": "signing-secret-only-in-the-file" },
            { "type": "input_resolve", "id": "spare", "url": url("ok"),
              "allowed_hosts": ["127.0.0.1"], "timeout_ms": 1000,
              "headers": { "Authorization": "Bearer header-secret-only-in-the-file" } },
            { "type": "config_validate", "id": "policy", "url": url("allow") },
            { "type": "epg_fetch", "id": "guide-api", "url": url("guide"), "timeout_ms": 5000 },
            { "type": "epg_fetch", "id": "local", "exec": { "file": "guide.sh" } }
        ] },
        "epg": { "sources": [{ "id": "guide", "type": "hook", "hook": "guide-api",
                               "params": { "region": "nl" } }] },
        "streams": [{
            "id": "s",
            "inputs": [{ "type": "hls", "id": "in", "url": "http://127.0.0.1:9/configured.m3u8",
                         "resolve": { "hook": "provider", "params": { "channel": "news-hd" } } }],
            "outputs": [{ "type": "http_ts", "id": "http" }]
        }]
    })
    .to_string()
}

async fn test_call(s: &Server, body: &Value) -> common::Reply {
    s.call_json(Method::POST, "/api/v1/hooks/test", None, body)
        .await
}

fn data(r: &common::Reply) -> Value {
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"].clone()
}

fn candidate(id: &str, kind: &str, port: u16, path: &str, extra: &Value) -> Value {
    let mut endpoint = json!({
        "type": kind, "id": id, "url": format!("http://127.0.0.1:{port}/{path}"),
        "timeout_ms": 1000, "allowed_hosts": ["127.0.0.1"]
    });
    if kind != "input_resolve" {
        endpoint.as_object_mut().unwrap().remove("allowed_hosts");
    }
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        endpoint[k] = v;
    }
    json!({ "id": id, "endpoint": endpoint })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_names_bindings_and_the_state_of_inputs_and_sources() {
    let (_m, port) = start_mock().await;
    let s = Server::start_with_guide("hooks-status", &config(port)).await;

    s.wait_until("the stream asked the hook", async |s| {
        let r = s.get("/api/v1/hooks").await;
        r.json()["data"]["endpoints"][0]["calls"]
            .as_u64()
            .unwrap_or(0)
            > 0
    })
    .await;
    let r = s.get("/api/v1/hooks").await;
    let d = data(&r);
    assert_eq!(d["scripts"]["enabled"], false, "{d}");
    assert_eq!(d["scripts"]["restart_required"], false, "{d}");
    assert!(d["scripts"]["dir"].as_str().is_some_and(|x| !x.is_empty()));
    assert!(d["scripts"].get("user").is_none(), "no user while off: {d}");
    let endpoints = d["endpoints"].as_array().unwrap();
    let ids: Vec<&str> = endpoints
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["provider", "spare", "policy", "guide-api", "local"]);
    let by = |id: &str| endpoints.iter().find(|e| e["id"] == id).unwrap();
    assert_eq!(by("provider")["type"], "input_resolve");
    assert_eq!(by("provider")["transport"], "http");
    assert_eq!(by("provider")["bindings"], json!(["s/in"]));
    assert_eq!(by("guide-api")["bindings"], json!(["epg:guide"]));
    assert_eq!(by("spare")["bindings"], json!([]));
    assert_eq!(by("spare")["state"], "idle");
    assert_eq!(by("spare")["calls"], 0);
    // A script endpoint while scripts are off cannot be used.
    assert_eq!(by("local")["transport"], "script");
    assert_eq!(by("local")["state"], "broken");
    assert!(
        by("local")["error"]
            .as_str()
            .unwrap()
            .contains("not turned on")
    );
    // The provider was called, and says so.
    assert!(by("provider")["calls"].as_u64().unwrap() >= 1);
    assert!(by("provider")["last_call"]["at"].as_str().is_some());
    // Nothing of the address or a header value shows.
    for secret in [TOKEN, "signing-secret", "header-secret", "127.0.0.1:9"] {
        assert!(!r.text.contains(secret), "{secret} in {}", r.text);
    }

    // The input of the stream shows what the hook made of its address: the host only.
    s.wait_until("the input shows its resolve state", async |s| {
        s.get("/api/v1/streams/s/status").await.json()["data"]["inputs"][0]["resolve"]["host"]
            .is_string()
    })
    .await;
    let r = s.get("/api/v1/streams/s/status").await;
    let resolve = &r.json()["data"]["inputs"][0]["resolve"];
    assert_eq!(resolve["hook"], "provider", "{resolve}");
    assert_eq!(resolve["host"], "127.0.0.1:9", "{resolve}");
    assert!(
        [
            "resolving",
            "fresh",
            "cached",
            "stale",
            "configured",
            "failed"
        ]
        .contains(&resolve["state"].as_str().unwrap()),
        "{resolve}"
    );
    assert!(resolve["at"].as_u64().unwrap() > 0);
    assert!(!r.text.contains(TOKEN), "the token must not show");

    // The EPG source names its hook.
    let sources = s.get("/api/v1/epg/sources").await.json();
    assert_eq!(sources["data"][0]["hook"], "guide-api", "{sources}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_call_answers_without_an_address_and_counts_nothing() {
    let (m, port) = start_mock().await;
    let s = Server::start_with_guide("hooks-test", &config(port)).await;

    // ok: the answer passes the checks of the resolver; the host shows, the address does not.
    let r = test_call(
        &s,
        &candidate("spare", "input_resolve", port, "ok", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["status"], 200, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("127.0.0.1:9"),
        "{d}"
    );
    let facts: HashMap<&str, &str> = d["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["label"].as_str().unwrap(), f["value"].as_str().unwrap()))
        .collect();
    assert_eq!(facts["Mirrors"], "1");
    assert_eq!(facts["Headers"], "1");
    assert_eq!(facts["Valid for"], "120 s");
    for secret in [TOKEN, "live/index", "http://"] {
        assert!(!r.text.contains(secret), "{secret} in {}", r.text);
    }
    // The call was marked as a test and was the only one this hook point got from us.
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("ok")
        .cloned()
        .unwrap_or_default();
    let ours: Vec<&Value> = seen.iter().filter(|b| b["test"] == true).collect();
    assert_eq!(ours.len(), 1, "{seen:?}");
    assert_eq!(ours[0]["hook"], "input.resolve");
    // No stream names "spare": a sample binding was used.
    assert_eq!(ours[0]["stream"], "sample");
    assert_eq!(ours[0]["reason"], "probe");

    // refused: the hook says no, with a reason.
    let d = data(
        &test_call(
            &s,
            &candidate("spare", "input_resolve", port, "refuse", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");
    assert_eq!(d["status"], 403, "{d}");
    assert!(
        d["summary"]
            .as_str()
            .unwrap()
            .contains("no address for this channel")
    );
    assert!(d["error"].as_str().is_some());

    // an answer the checks refuse: the rule shows, the address does not.
    let r = test_call(
        &s,
        &candidate("spare", "input_resolve", port, "bad", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], false, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("unusable answer"),
        "{d}"
    );
    assert!(!r.text.contains("ftp://"), "{}", r.text);

    // a failing hook (500) and a hook without an answer in time (timeout).
    let d = data(
        &test_call(
            &s,
            &candidate("spare", "input_resolve", port, "boom", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");
    assert_eq!(d["status"], 500, "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate(
                "spare",
                "input_resolve",
                port,
                "slow",
                &json!({ "timeout_ms": 100 }),
            ),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");
    assert!(d["summary"].as_str().unwrap().contains("in time"), "{d}");

    // a broken endpoint: nothing listens; the address is not in the answer.
    let dead = dead_port();
    let r = test_call(
        &s,
        &candidate("spare", "input_resolve", dead, "ok", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], false, "{d}");
    assert!(!r.text.contains(&dead.to_string()), "{}", r.text);

    // a script endpoint while scripts are off never runs.
    let script = json!({ "id": "local", "endpoint": {
        "type": "epg_fetch", "id": "local", "exec": { "file": "guide.sh" } } });
    let d = data(&test_call(&s, &script).await);
    assert_eq!(d["ok"], false, "{d}");
    assert!(
        d["summary"].as_str().unwrap().starts_with("Will not run"),
        "{d}"
    );

    // config.validate: the running config goes out (redacted) with dry_run.
    let d = data(
        &test_call(
            &s,
            &candidate("policy", "config_validate", port, "allow", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("would allow"),
        "{d}"
    );
    let d = data(
        &test_call(
            &s,
            &candidate("policy", "config_validate", port, "deny", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("would refuse"),
        "{d}"
    );
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("allow")
        .cloned()
        .unwrap_or_default();
    let ask = seen
        .iter()
        .find(|b| b["test"] == true)
        .expect("a test call");
    assert_eq!(ask["dry_run"], true, "{ask}");
    for secret in ["signing-secret", "header-secret"] {
        assert!(!ask.to_string().contains(secret), "{ask}");
    }

    // epg.fetch: the answer is parsed and thrown away.
    let d = data(
        &test_call(
            &s,
            &candidate("guide-api", "epg_fetch", port, "guide", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(
        d["summary"]
            .as_str()
            .unwrap()
            .contains("1 channels with 1 programmes"),
        "{d}"
    );
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("guide")
        .cloned()
        .unwrap_or_default();
    let ask = seen
        .iter()
        .find(|b| b["test"] == true)
        .expect("a test call");
    assert_eq!(
        ask["params"]["region"], "nl",
        "the source that names the hook: {ask}"
    );
    let d = data(
        &test_call(
            &s,
            &candidate("guide-api", "epg_fetch", port, "noop", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");

    // A stream or input that does not exist is a 422.
    let mut body = candidate("provider", "input_resolve", port, "ok", &json!({}));
    body["stream"] = json!("nope");
    assert_eq!(
        test_call(&s, &body).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // A bound input is used as the binding.
    let mut body = candidate("provider", "input_resolve", port, "ok", &json!({}));
    body["stream"] = json!("s");
    assert_eq!(data(&test_call(&s, &body).await)["ok"], true);

    // Secrets shown as *** are put back from the stored endpoint with the same id.
    let mut body = candidate("spare", "input_resolve", port, "ok", &json!({}));
    body["endpoint"]["headers"] = json!({ "Authorization": "***" });
    assert_eq!(data(&test_call(&s, &body).await)["ok"], true);

    // None of that was counted.
    let status = s.get("/api/v1/hooks").await.json();
    let by = |id: &str| {
        status["data"]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by("spare")["calls"], 0, "{}", by("spare"));
    assert_eq!(by("spare")["state"], "idle");
    assert_eq!(by("policy")["calls"], 0);
    assert_eq!(by("guide-api")["errors"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_administrators_use_the_hook_routes() {
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let text = json!({
        "version": 1,
        "users": [{ "name": "u", "role": "admin",
            "password_hash": "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHRzYWx0$3ocZzBo1sYc4xT4ZEHcqeRcQvdFzS2nUU6k1dtSGvrM" }],
        "api_tokens": [
            { "name": "look", "role": "observer", "token_hash": observer_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash }],
        "streams": [{ "id": "a", "inputs": [{ "type": "file", "id": "f",
                      "path": fixture("h264_aac_spts.ts") }] }]
    })
    .to_string();
    let s = Server::start("hooks-roles", &text).await;
    for token in [Some(observer), Some(operator), None] {
        let header = token.map(|t| format!("Bearer {t}"));
        let headers: Vec<(&str, &str)> = header
            .as_deref()
            .map(|h| vec![("authorization", h)])
            .unwrap_or_default();
        let want = if headers.is_empty() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::FORBIDDEN
        };
        for (method, uri) in [
            (Method::GET, "/api/v1/hooks"),
            (Method::POST, "/api/v1/hooks/test"),
        ] {
            let r = s.call(method.clone(), uri, "192.0.2.10", &headers).await;
            assert_eq!(r.status, want, "{method} {uri}: {}", r.text);
        }
    }
}
