//! The status and test routes of the hooks (hooks plan, task 10): `GET /hooks` shows the
//! script switch and what each endpoint did, `POST /hooks/test` makes one uncounted call to a
//! candidate endpoint and answers without an address or a credential, the stream state shows
//! the `resolve` of an input, the EPG source status names its hook, and `/metrics` has the five
//! hook families after one call. Round 2 adds the output state (`resolve`), the queue and the
//! wider bindings of `GET /hooks`, the tests of `output_resolve`, `session_events` and
//! `source_discover` endpoints, and the `provisioning` WebSocket topic.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::ws::Message as AxumMessage;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use gammity_api::WsLimits;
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
        // Round 2.
        "out_ok" => Json(json!({
            "url": format!("http://127.0.0.1:9/ingest/x?token={TOKEN}"),
            "headers": { "X-Api-Key": format!("key-{TOKEN}") },
            "ttl_s": 90
        }))
        .into_response(),
        "rtmp_key" => Json(json!({ "key": format!("live-{TOKEN}") })).into_response(),
        "srt_id" => Json(json!({ "streamid": format!("#!::r=ch-{TOKEN}") })).into_response(),
        "out_none" => Json(json!({})).into_response(),
        "out_bad" => Json(json!({ "url": "ftp://127.0.0.1:9/x" })).into_response(),
        "ack" => Json(json!({})).into_response(),
        "chan" => Json(json!({
            "etag": "v1", "complete": true,
            "channels": [
                { "key": "a1", "name": "One",
                  "inputs": [{ "type": "hls", "id": "main", "url": "http://127.0.0.1:9/a1.m3u8" }] },
                { "key": "b2", "name": "Two",
                  "inputs": [{ "type": "udp", "id": "mc", "address": "239.255.0.7", "port": 5000 }] },
                { "key": "not a key", "name": "Three", "inputs": [] }
            ]
        }))
        .into_response(),
        // Host names: a local name, one that does not resolve, and a public address.
        "chan_names" => Json(json!({
            "complete": true,
            "channels": [
                { "key": "loop", "name": "Loop",
                  "inputs": [{ "type": "hls", "id": "main", "url": "http://localhost:9/l.m3u8" }] },
                { "key": "gone", "name": "Gone",
                  "inputs": [{ "type": "http", "id": "main", "url": "http://nothing.invalid/g.ts" }] },
                { "key": "kept", "name": "Kept",
                  "inputs": [{ "type": "hls", "id": "main", "url": "http://198.51.100.7:9/k.m3u8" }] }
            ]
        }))
        .into_response(),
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

// ---- round 2: output.resolve, session.events, source.discover -------------------------------

/// A config with one endpoint of each round 2 type, an output bound to the output hook, a
/// provisioning source and its template.
fn round2_config(port: u16) -> String {
    let url = |p: &str| format!("http://127.0.0.1:{port}/{p}");
    json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "output_resolve", "id": "vault", "url": url("out_ok"),
              "allowed_hosts": ["127.0.0.1"], "timeout_ms": 1000,
              "secret": "signing-secret-only-in-the-file" },
            { "type": "session_events", "id": "billing", "url": url("ack"),
              "timeout_ms": 1000, "batch_ms": 100 },
            { "type": "source_discover", "id": "channels", "url": url("chan"),
              "allowed_hosts": ["127.0.0.1"], "timeout_ms": 1000 }
        ] },
        "provisioning": { "sources": [{
            "type": "discover", "id": "prov", "hook": "channels", "template": "tpl",
            "refresh_s": 0, "params": { "package": "basic" }
        }] },
        "streams": [
            { "id": "s",
              "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
              "outputs": [{ "type": "http_push", "id": "push",
                            "url": "http://127.0.0.1:9/ingest/x?token=cfg-token-77",
                            "resolve": { "hook": "vault", "params": { "channel": "news" } } }] },
            { "id": "tpl", "enabled": false, "inputs": [], "outputs": [] }
        ]
    })
    .to_string()
}

/// A candidate endpoint of a round 2 type that points at the mock.
fn candidate2(id: &str, kind: &str, port: u16, path: &str, extra: &Value) -> Value {
    let mut endpoint = json!({
        "type": kind, "id": id, "url": format!("http://127.0.0.1:{port}/{path}"),
        "timeout_ms": 1000
    });
    if matches!(kind, "output_resolve" | "source_discover") {
        endpoint["allowed_hosts"] = json!(["127.0.0.1"]);
    }
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        endpoint[k] = v;
    }
    json!({ "id": id, "endpoint": endpoint })
}

fn facts(d: &Value) -> HashMap<String, String> {
    d["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["label"].as_str().unwrap().to_owned(),
                f["value"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// The failure cases every type has: refused, a failing hook, no answer in time and nothing
/// listening. None shows the address that was called.
async fn failures_of(s: &Server, id: &str, kind: &str, port: u16, slow: &Value) {
    let d = data(&test_call(s, &candidate2(id, kind, port, "refuse", &json!({}))).await);
    assert_eq!(d["ok"], false, "{kind}: {d}");
    assert_eq!(d["status"], 403, "{kind}: {d}");
    assert!(
        d["summary"]
            .as_str()
            .unwrap()
            .contains("no address for this channel"),
        "{kind}: {d}"
    );
    let d = data(&test_call(s, &candidate2(id, kind, port, "boom", &json!({}))).await);
    assert_eq!(d["ok"], false, "{kind}: {d}");
    assert_eq!(d["status"], 500, "{kind}: {d}");
    let d = data(&test_call(s, &candidate2(id, kind, port, "slow", slow)).await);
    assert_eq!(d["ok"], false, "{kind}: {d}");
    assert!(
        d["summary"].as_str().unwrap().contains("in time"),
        "{kind}: {d}"
    );
    let dead = dead_port();
    let r = test_call(s, &candidate2(id, kind, dead, "ok", &json!({}))).await;
    assert_eq!(data(&r)["ok"], false, "{kind}: {}", r.text);
    assert!(!r.text.contains(&dead.to_string()), "{kind}: {}", r.text);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_an_output_hook_names_the_host_and_the_fields_never_a_value() {
    let (m, port) = start_mock().await;
    let s = Server::start("hooks-test-out", &round2_config(port)).await;

    // The first output bound to the hook is the binding; the answer says host, fields and
    // lifetime but no value.
    let r = test_call(
        &s,
        &candidate2("vault", "output_resolve", port, "out_ok", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["status"], 200, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("127.0.0.1:9"),
        "{d}"
    );
    let f = facts(&d);
    assert_eq!(f["Output type"], "http_push");
    assert_eq!(f["Fields set"], "url, headers");
    assert_eq!(f["Valid for"], "90 s");
    for secret in [TOKEN, "ingest", "http://", "X-Api-Key", "cfg-token-77"] {
        assert!(!r.text.contains(secret), "{secret} in {}", r.text);
    }
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("out_ok")
        .cloned()
        .unwrap_or_default();
    let ours: Vec<&Value> = seen.iter().filter(|b| b["test"] == true).collect();
    assert_eq!(ours.len(), 1, "{seen:?}");
    assert_eq!(ours[0]["hook"], "output.resolve");
    assert_eq!(ours[0]["stream"], "s");
    assert_eq!(ours[0]["output"], "push");
    assert_eq!(ours[0]["type"], "http_push");
    assert_eq!(ours[0]["reason"], "test");
    assert_eq!(ours[0]["params"]["channel"], "news");
    assert!(
        !ours[0].to_string().contains("cfg-token-77"),
        "the configured address is redacted: {}",
        ours[0]
    );

    // An endpoint no output uses is tested with a sample binding.
    let d = data(
        &test_call(
            &s,
            &candidate2("spare", "output_resolve", port, "out_ok", &json!({})),
        )
        .await,
    );
    // The sample's address is on another host than the answer's, which the hook lists.
    assert_eq!(d["ok"], true, "{d}");
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("out_ok")
        .cloned()
        .unwrap_or_default();
    // Requests of the earlier test (stream `s`) may still be recorded after this one, so look
    // for the sample's request instead of taking the last.
    assert!(
        seen.iter().any(|r| r["stream"] == "sample"),
        "no request for the sample stream: {seen:?}"
    );

    // "No opinion" keeps the configured address; a refused answer shows the rule only.
    let d = data(
        &test_call(
            &s,
            &candidate2("vault", "output_resolve", port, "out_none", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(d["summary"].as_str().unwrap().contains("no opinion"), "{d}");
    let r = test_call(
        &s,
        &candidate2("vault", "output_resolve", port, "out_bad", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], false, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("unusable answer"),
        "{d}"
    );
    assert!(!r.text.contains("ftp://"), "{}", r.text);

    failures_of(
        &s,
        "vault",
        "output_resolve",
        port,
        &json!({ "timeout_ms": 100 }),
    )
    .await;

    // An output that does not exist, or one that is not bound to the hook, is a 422.
    let mut body = candidate2("vault", "output_resolve", port, "out_ok", &json!({}));
    body["stream"] = json!("s");
    body["output"] = json!("nope");
    assert_eq!(
        test_call(&s, &body).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut body = candidate2("other", "output_resolve", port, "out_ok", &json!({}));
    body["stream"] = json!("s");
    assert_eq!(
        test_call(&s, &body).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // None of that was counted.
    let status = s.get("/api/v1/hooks").await.json();
    let vault = &status["data"]["endpoints"][0];
    assert_eq!(vault["id"], "vault");
    assert_eq!(vault["errors"], 0, "{vault}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_session_hook_sends_one_marked_batch_and_spools_nothing() {
    let (m, port) = start_mock().await;
    let s = Server::start("hooks-test-sessions", &round2_config(port)).await;
    gammity_api::hooks::start_background(&s.api, s.cancel.child_token());

    let r = test_call(
        &s,
        &candidate2("billing", "session_events", port, "ack", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("acknowledged"),
        "{d}"
    );
    assert_eq!(facts(&d)["Events"], "2");
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("ack")
        .cloned()
        .unwrap_or_default();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["test"], true);
    assert_eq!(seen[0]["hook"], "session.events");
    let events = seen[0]["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "session.start");
    assert_eq!(events[1]["event"], "session.end");
    assert!(events.iter().all(|e| e["test"] == true), "{events:?}");
    // Test events never take a `seq` of a real event (those count from 1).
    assert!(events.iter().all(|e| e["seq"] == 0), "{events:?}");
    assert_eq!(seen[0]["epoch"], "test");

    failures_of(
        &s,
        "billing",
        "session_events",
        port,
        &json!({ "timeout_ms": 1000 }),
    )
    .await;

    // The queue did not see any of it: nothing was spooled, delivered or counted.
    let status = s.get("/api/v1/hooks").await.json();
    let billing = status["data"]["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "billing")
        .unwrap()
        .clone();
    assert_eq!(billing["calls"], 0, "{billing}");
    assert_eq!(billing["queue"]["last_seq"], 0, "{billing}");
    assert_eq!(billing["queue"]["queued"], 0, "{billing}");
    assert_eq!(billing["queue"]["delivered"], 0, "{billing}");
    assert_eq!(billing["queue"]["spooled_bytes"], 0, "{billing}");
}

/// The test of a discover hook screens the host names of the answer as a real run does: a name
/// that `allowed_hosts` does not list and that resolves to an internal address, or not at all,
/// skips its channel, and the summary names the host and why. Nothing is stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_discover_hook_screens_host_names_like_a_run() {
    let (_m, port) = start_mock().await;
    let s = Server::start("hooks-test-discover-names", &round2_config(port)).await;

    // Without allowed_hosts every name is allowed, and screened by what it resolves to.
    let d = data(
        &test_call(
            &s,
            &candidate2(
                "channels",
                "source_discover",
                port,
                "chan_names",
                &json!({ "allowed_hosts": [] }),
            ),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["summary"], "Read 1 channels, 2 skipped", "{d}");
    let f = facts(&d);
    assert_eq!(
        f["Hosts skipped"], "nothing.invalid (could not be resolved)",
        "{f:?}"
    );
    // `localhost` is refused by the name itself, before any lookup, as in a run.
    assert!(f["First skipped"].contains("channel \"loop\""), "{f:?}");

    // Listing a name exactly trusts it without a lookup.
    let d = data(
        &test_call(
            &s,
            &candidate2(
                "channels",
                "source_discover",
                port,
                "chan_names",
                &json!({ "allowed_hosts": ["198.51.100.7", "localhost", "nothing.invalid"] }),
            ),
        )
        .await,
    );
    assert_eq!(d["summary"], "Read 3 channels, 0 skipped", "{d}");
    assert!(!facts(&d).contains_key("Hosts skipped"), "{d}");

    // Nothing was stored: the source has no answer and proposes nothing.
    let status = s.get("/api/v1/provisioning").await.json();
    assert!(!status.to_string().contains("\"loop\""), "{status}");
    assert!(!status.to_string().contains("\"kept\""), "{status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_discover_hook_summarises_the_list_and_stores_nothing() {
    let (m, port) = start_mock().await;
    let s = Server::start("hooks-test-discover", &round2_config(port)).await;

    let r = test_call(
        &s,
        &candidate2("channels", "source_discover", port, "chan", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["summary"], "Read 2 channels, 1 skipped", "{d}");
    let f = facts(&d);
    assert_eq!(f["Inputs"], "hls 1, udp 1");
    assert_eq!(f["Complete list"], "yes");
    assert!(f["First skipped"].contains("channel #3"), "{f:?}");
    for secret in ["127.0.0.1:9", "239.255", "a1.m3u8"] {
        assert!(!r.text.contains(secret), "{secret} in {}", r.text);
    }
    // The source that names the hook supplied the parameters.
    let seen = m
        .seen
        .lock()
        .unwrap()
        .get("chan")
        .cloned()
        .unwrap_or_default();
    let ask = seen
        .iter()
        .find(|b| b["test"] == true)
        .expect("a test call");
    assert_eq!(ask["hook"], "source.discover");
    assert_eq!(ask["source"], "prov");
    assert_eq!(ask["params"]["package"], "basic");

    // "unchanged" and an answer that is no list.
    let d = data(
        &test_call(
            &s,
            &candidate2("channels", "source_discover", port, "noop", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(d["summary"].as_str().unwrap().contains("unchanged"), "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate2("channels", "source_discover", port, "out_bad", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("unusable answer"),
        "{d}"
    );

    failures_of(
        &s,
        "channels",
        "source_discover",
        port,
        &json!({ "timeout_ms": 1000 }),
    )
    .await;

    // Nothing was stored or proposed.
    let overview = s.get("/api/v1/provisioning").await.json();
    let source = &overview["data"]["sources"][0];
    assert_eq!(source["has_answer"], false, "{source}");
    assert_eq!(source["pending"]["add"], 0, "{source}");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_administrators_test_the_round_2_hook_types() {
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
    let s = Server::start("hooks-roles-2", &text).await;
    let (_m, port) = start_mock().await;
    for (kind, path) in [
        ("output_resolve", "out_ok"),
        ("session_events", "ack"),
        ("source_discover", "chan"),
    ] {
        let body = candidate2("t", kind, port, path, &json!({}));
        for token in [Some(&observer), Some(&operator), None] {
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
            let mut builder = axum::http::Request::builder()
                .method(Method::POST)
                .uri("/api/v1/hooks/test")
                .header("content-type", "application/json");
            for (name, value) in &headers {
                builder = builder.header(*name, *value);
            }
            let mut request = builder
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            let peer: std::net::SocketAddr = "192.0.2.10:50000".parse().unwrap();
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(peer));
            let response = tower::ServiceExt::oneshot(s.app.clone(), request)
                .await
                .unwrap();
            let r = (response.status(), kind);
            assert_eq!(r.0, want, "{}", r.1);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_shows_bindings_queue_and_output_resolve_in_rest_and_websocket() {
    let (_m, port) = start_mock().await;
    let s = Server::start("hooks-status-2", &round2_config(port)).await;
    gammity_api::hooks::start_background(&s.api, s.cancel.child_token());

    s.wait_until("the output asked the hook", async |s| {
        s.get("/api/v1/streams/s/status").await.json()["data"]["outputs"][0]["resolve"]["host"]
            .is_string()
    })
    .await;
    let r = s.get("/api/v1/hooks").await;
    let d = data(&r);
    let endpoints = d["endpoints"].as_array().unwrap();
    let by = |id: &str| endpoints.iter().find(|e| e["id"] == id).unwrap();
    assert_eq!(by("vault")["type"], "output_resolve");
    assert_eq!(by("vault")["bindings"], json!(["s/push"]));
    assert_eq!(by("channels")["type"], "source_discover");
    assert_eq!(by("channels")["bindings"], json!(["provisioning:prov"]));
    assert_eq!(by("billing")["type"], "session_events");
    assert_eq!(by("billing")["bindings"], json!([]));
    // Only the notify endpoint has a queue.
    let queue = &by("billing")["queue"];
    for key in ["queued", "spooled_bytes", "delivered", "last_seq"] {
        assert!(queue[key].is_u64(), "{key} in {queue}");
    }
    for key in [
        "queue_full",
        "spool_full",
        "expired",
        "refused",
        "disk_error",
    ] {
        assert_eq!(queue["dropped"][key], 0, "{key} in {queue}");
    }
    assert!(by("vault").get("queue").is_none(), "{}", by("vault"));
    for secret in [TOKEN, "signing-secret", "cfg-token-77", "127.0.0.1:9"] {
        assert!(!r.text.contains(secret), "{secret} in {}", r.text);
    }

    // The output shows what the hook made of its destination: the host only.
    let r = s.get("/api/v1/streams/s/status").await;
    let resolve = &r.json()["data"]["outputs"][0]["resolve"];
    assert_eq!(resolve["hook"], "vault", "{resolve}");
    assert_eq!(resolve["host"], "127.0.0.1:9", "{resolve}");
    assert!(resolve["at"].as_u64().unwrap() > 0);
    for secret in [TOKEN, "signing-secret", "cfg-token-77", "key-"] {
        assert!(!r.text.contains(secret), "{secret} in {}", r.text);
    }

    // The WebSocket carries the same state, and the provisioning topic announces changes.
    let (socket, mut rx) = fake_socket(vec![
        json!({ "type": "subscribe", "topics": ["stream:s", "provisioning"] }),
    ]);
    let connection = tokio::spawn({
        let api = s.api.clone();
        let cancel = s.cancel.child_token();
        async move { gammity_api::ws::run_connection(socket, &api, WsLimits::default(), cancel).await }
    });
    let mut types = Vec::new();
    let mut detail_resolve = None;
    let mut first_revision = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline
        && (detail_resolve.is_none() || first_revision.is_none())
    {
        let Ok(Some(AxumMessage::Text(text))) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        else {
            continue;
        };
        let v: Value = serde_json::from_str(text.as_str()).unwrap();
        types.push(v["type"].as_str().unwrap().to_owned());
        match v["type"].as_str().unwrap() {
            "stream.detail" => {
                detail_resolve = Some(v["status"]["outputs"][0]["resolve"].clone());
            }
            "provisioning.changed" => first_revision = v["revision"].as_u64(),
            _ => {}
        }
    }
    let detail_resolve = detail_resolve.unwrap_or_else(|| panic!("no stream.detail in {types:?}"));
    assert_eq!(detail_resolve["host"], "127.0.0.1:9", "{detail_resolve}");
    let first = first_revision.unwrap_or_else(|| panic!("no provisioning.changed in {types:?}"));

    // "Run now" changes the state of the source: the topic says so.
    let run = s
        .call_json(
            Method::POST,
            "/api/v1/provisioning/prov/run",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(run.status, StatusCode::OK, "{}", run.text);
    let mut next = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline && next.is_none() {
        let Ok(Some(AxumMessage::Text(text))) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        else {
            continue;
        };
        let v: Value = serde_json::from_str(text.as_str()).unwrap();
        if v["type"] == "provisioning.changed" && v["revision"].as_u64() != Some(first) {
            next = v["revision"].as_u64();
        }
    }
    assert!(next.is_some(), "no change announced after the run");
    connection.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rtmp_and_srt_outputs_show_their_resolve_state() {
    let (_m, port) = start_mock().await;
    let url = |p: &str| format!("http://127.0.0.1:{port}/{p}");
    let text = json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "output_resolve", "id": "keys", "url": url("rtmp_key"), "timeout_ms": 1000 },
            { "type": "output_resolve", "id": "ids", "url": url("srt_id"), "timeout_ms": 1000 }
        ] },
        "streams": [{ "id": "s",
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "outputs": [
                { "type": "rtmp", "id": "yt", "url": "rtmp://127.0.0.1:9/live",
                  "key": "configured-key", "resolve": { "hook": "keys" } },
                { "type": "srt", "id": "cal", "mode": "caller", "host": "127.0.0.1", "port": 9,
                  "resolve": { "hook": "ids" } },
                { "type": "http_ts", "id": "http" }
            ] }]
    })
    .to_string();
    let s = Server::start("hooks-status-rtmp-srt", &text).await;
    s.wait_until("both outputs asked their hook", async |s| {
        let r = s.get("/api/v1/streams/s/status").await.json();
        let outputs = &r["data"]["outputs"];
        outputs[0]["resolve"]["host"].is_string() && outputs[1]["resolve"]["host"].is_string()
    })
    .await;
    let r = s.get("/api/v1/streams/s/status").await;
    let outputs = &r.json()["data"]["outputs"];
    assert_eq!(outputs[0]["resolve"]["host"], "127.0.0.1:9", "{outputs}");
    assert_eq!(outputs[1]["resolve"]["host"], "127.0.0.1:9", "{outputs}");
    // An output without `resolve` has no such object.
    assert!(outputs[2].get("resolve").is_none(), "{outputs}");
    assert!(!r.text.contains(TOKEN), "no key or stream id in the status");
}

// ---- a socket for the WebSocket test ------------------------------------------------------------

/// A socket whose reading side is the test's script and whose writing side is a channel the
/// test reads.
struct FakeSocket {
    incoming: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<AxumMessage, std::convert::Infallible>> + Send>,
    >,
    out: tokio_util::sync::PollSender<AxumMessage>,
}

impl futures_util::Stream for FakeSocket {
    type Item = Result<AxumMessage, std::convert::Infallible>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.incoming.as_mut().poll_next(cx)
    }
}

impl futures_util::Sink<AxumMessage> for FakeSocket {
    type Error = std::convert::Infallible;
    fn poll_ready(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        match self.out.poll_reserve(cx) {
            std::task::Poll::Ready(Ok(())) => std::task::Poll::Ready(Ok(())),
            _ => std::task::Poll::Pending,
        }
    }
    fn start_send(
        mut self: std::pin::Pin<&mut Self>,
        item: AxumMessage,
    ) -> Result<(), Self::Error> {
        let _ = self.out.send_item(item);
        Ok(())
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_close(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.out.close();
        std::task::Poll::Ready(Ok(()))
    }
}

fn fake_socket(script: Vec<Value>) -> (FakeSocket, tokio::sync::mpsc::Receiver<AxumMessage>) {
    use futures_util::StreamExt;
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let messages: Vec<Result<AxumMessage, std::convert::Infallible>> = script
        .into_iter()
        .map(|v| Ok(AxumMessage::Text(v.to_string().into())))
        .collect();
    let socket = FakeSocket {
        incoming: Box::pin(
            futures_util::stream::iter(messages).chain(futures_util::stream::pending()),
        ),
        out: tokio_util::sync::PollSender::new(tx),
    };
    (socket, rx)
}
