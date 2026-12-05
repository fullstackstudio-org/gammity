//! The status and test routes of the round 3 hooks (hooks plan, round 3, task R3-9):
//! `POST /hooks/test` for the seven new endpoint types (a sample request, a summary without a
//! value, nothing counted, nothing touched), `GET /hooks` with the new bindings, the queue of
//! the two new notify types and what an `input_select` task did, the `external` layer in the
//! failover state of a stream, the enrich counters of an exporter and the new metric
//! families. The balancer's redirect counters are checked in `cluster_balancer.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use common::{Server, fixture};
use serde_json::{Value, json};

/// Long and unique, so a leak into an answer is found.
const TOKEN: &str = "tokR3-7c1d9e5b2a";

/// One `refresh_s` / `ttl_s` second of the end-to-end test.
const UNIT: Duration = Duration::from_millis(100);

/// What each path of the hook server answers.
#[derive(Clone, Default)]
struct Mock {
    seen: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    /// While set, `/sel` answers `500`.
    select_fails: Arc<AtomicBool>,
}

impl Mock {
    fn seen(&self, path: &str) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_default()
    }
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
        // input.select
        "sel" if m.select_fails.load(Ordering::Relaxed) => {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        "sel" => Json(json!({ "prefer": "backup", "ttl_s": 300 })).into_response(),
        "sel_avoid" => {
            Json(json!({ "prefer": "main", "avoid": ["backup"], "ttl_s": 120 })).into_response()
        }
        "sel_ghost" => Json(json!({ "prefer": "ghost" })).into_response(),
        // scte35.decide
        "ad_slate" => Json(json!({ "action": "slate", "duration_s": 20 })).into_response(),
        "ad_replace" => Json(json!({ "action": "replace", "input": "main" })).into_response(),
        "ad_ghost" => Json(json!({ "action": "replace", "input": "ghost" })).into_response(),
        // play.redirect
        "red_node" => Json(json!({ "node": "node-b", "ttl_s": 30 })).into_response(),
        "red_url" => {
            Json(json!({ "url": format!("http://127.0.0.1:9/lb?token={TOKEN}") })).into_response()
        }
        "red_url_ok" => Json(json!({ "url": "http://127.0.0.1:9/lb" })).into_response(),
        "red_ghost" => Json(json!({ "node": "node-z" })).into_response(),
        // stream.metadata
        "meta" => Json(json!({
            "etag": "v1",
            "streams": {
                "s": { "name": "Seen on TV", "logo": "https://logos.example.net/s.png" },
                "other": { "name": "Not here" },
                "bad id!": { "name": "Nope" }
            }
        }))
        .into_response(),
        // alert.enrich
        "enr" => Json(json!({
            "fields": { "customer": "ACME", "tier": 2, "token": TOKEN },
            "suppress": true
        }))
        .into_response(),
        "enr_quiet" => Json(json!({ "fields": { "customer": "ACME" } })).into_response(),
        "enr_bad" => Json(json!({ "fields": { "Bad Key": 1 } })).into_response(),
        // notify class and the receiver of the exporter
        "ack" | "receiver" => Json(json!({})).into_response(),
        // every type
        "noop" => StatusCode::NO_CONTENT.into_response(),
        "refuse" => (
            StatusCode::FORBIDDEN,
            Json(json!({ "reason": "not for this stream" })),
        )
            .into_response(),
        "slow" => {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Json(json!({})).into_response()
        }
        "boom" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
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

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A config with one endpoint of each round 3 type, a stream that asks the `input_select` and
/// `scte35_decide` hooks and an exporter that asks the `alert_enrich` hook. The stream has two
/// UDP inputs on `ports` (fed by the end-to-end test).
fn config(port: u16, ports: (u16, u16)) -> String {
    let url = |p: &str| format!("http://127.0.0.1:{port}/{p}");
    json!({
        "version": 1,
        "hooks": { "endpoints": [
            { "type": "input_select", "id": "noc", "url": url("sel"), "timeout_ms": 1000 },
            { "type": "scte35_decide", "id": "breaks", "url": url("ad_slate"), "timeout_ms": 1000 },
            { "type": "alert_enrich", "id": "cmdb", "url": url("enr_quiet"), "timeout_ms": 1000 },
            { "type": "record_done", "id": "archive", "url": url("ack"), "batch_ms": 100 },
            { "type": "config_changed", "id": "audit", "url": url("ack"), "batch_ms": 100 }
        ] },
        "monitoring": { "exporters": [{
            "type": "webhook", "id": "ops", "url": url("receiver"),
            "enrich": { "hook": "cmdb", "may_suppress": true }
        }] },
        "streams": [{
            "id": "s",
            "inputs": [
                { "type": "udp", "id": "main", "address": "127.0.0.1", "port": ports.0 },
                { "type": "udp", "id": "backup", "address": "127.0.0.1", "port": ports.1 }
            ],
            "backup": {
                "down_after_s": 1, "return_after_s": 1, "initial_delay_s": 1,
                "warm_standby": true,
                "select": { "hook": "noc", "refresh_s": 10 }
            },
            "processing": { "scte35": { "decide": { "hook": "breaks", "slate": "backup" } } },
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

/// A candidate endpoint of `kind` that points at the mock.
fn candidate(id: &str, kind: &str, port: u16, path: &str, extra: &Value) -> Value {
    let mut endpoint = json!({
        "type": kind, "id": id, "url": format!("http://127.0.0.1:{port}/{path}"),
        "timeout_ms": 1000
    });
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        endpoint[k] = v;
    }
    json!({ "id": id, "endpoint": endpoint })
}

/// A candidate with extra keys at the top of the request (`stream`, ...).
fn candidate_for(id: &str, kind: &str, port: u16, path: &str, extra: &Value, top: &Value) -> Value {
    let mut body = candidate(id, kind, port, path, extra);
    for (k, v) in top.as_object().cloned().unwrap_or_default() {
        body[k] = v;
    }
    body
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
async fn failures_of(s: &Server, id: &str, kind: &str, port: u16, extra: &Value) {
    let d = data(&test_call(s, &candidate(id, kind, port, "refuse", extra)).await);
    assert_eq!(d["ok"], false, "{kind}: {d}");
    assert_eq!(d["status"], 403, "{kind}: {d}");
    assert!(
        d["summary"]
            .as_str()
            .unwrap()
            .contains("not for this stream"),
        "{kind}: {d}"
    );
    let d = data(&test_call(s, &candidate(id, kind, port, "boom", extra)).await);
    assert_eq!(d["ok"], false, "{kind}: {d}");
    assert_eq!(d["status"], 500, "{kind}: {d}");
    let d = data(&test_call(s, &candidate(id, kind, port, "slow", extra)).await);
    assert_eq!(d["ok"], false, "{kind}: {d}");
    assert!(
        d["summary"].as_str().unwrap().contains("in time"),
        "{kind}: {d}"
    );
    let dead = dead_port();
    let r = test_call(s, &candidate(id, kind, dead, "ack", extra)).await;
    assert_eq!(data(&r)["ok"], false, "{kind}: {}", r.text);
    assert!(!r.text.contains(&dead.to_string()), "{kind}: {}", r.text);
}

fn endpoint_of(status: &Value, id: &str) -> Value {
    status["data"]["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no endpoint {id} in {status}"))
        .clone()
}

// ------------------------------------------------------------------ the test calls

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_an_input_select_hook_reads_the_advice_and_touches_no_stream() {
    let (m, port) = start_mock().await;
    let s = Server::start(
        "hooks-r3-select",
        &config(port, (free_udp_port(), free_udp_port())),
    )
    .await;

    // The stream that asks the hook supplies its inputs; the hook sees them as the failover
    // would show them.
    let r = test_call(
        &s,
        &candidate_for(
            "noc",
            "input_select",
            port,
            "sel_avoid",
            &json!({}),
            &json!({ "stream": "s" }),
        ),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(
        d["summary"], "The hook prefers input main and avoids 1 input",
        "{d}"
    );
    let f = facts(&d);
    assert_eq!(f["Stream"], "s");
    assert_eq!(f["Avoids"], "backup");
    assert_eq!(f["Valid for"], "120 s");
    let ask = m.seen("sel_avoid").remove(0);
    assert_eq!(ask["hook"], "input.select");
    assert_eq!(ask["test"], true);
    assert_eq!(ask["stream"], "s");
    assert_eq!(ask["reason"], "start");
    assert_eq!(ask["inputs"].as_array().unwrap().len(), 2);
    assert_eq!(ask["inputs"][0]["id"], "main");
    assert_eq!(ask["inputs"][1]["id"], "backup");

    // Without a stream that asks it: two sample inputs. No opinion and an unknown input.
    let d = data(
        &test_call(
            &s,
            &candidate("loose", "input_select", port, "sel", &json!({})),
        )
        .await,
    );
    assert_eq!(d["summary"], "The hook prefers input backup", "{d}");
    assert_eq!(m.seen("sel").remove(0)["stream"], "sample");
    let d = data(
        &test_call(
            &s,
            &candidate("noc", "input_select", port, "noop", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(d["summary"].as_str().unwrap().contains("no opinion"), "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate("noc", "input_select", port, "sel_ghost", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("unusable answer"),
        "{d}"
    );

    // A stream that does not ask this hook is refused.
    let r = test_call(
        &s,
        &candidate_for(
            "other",
            "input_select",
            port,
            "sel",
            &json!({}),
            &json!({ "stream": "s" }),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);

    failures_of(&s, "noc", "input_select", port, &json!({})).await;

    // Nothing was counted, nothing was handed to the failover.
    let status = s.get("/api/v1/hooks").await.json();
    let noc = endpoint_of(&status, "noc");
    assert_eq!(noc["calls"], 0, "{noc}");
    assert!(noc.get("select").is_none(), "no task ran: {noc}");
    let st = s.runtime.get(&gammity_core::StreamId::new("s")).unwrap();
    assert!(st.backup.status().preference.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_scte35_hook_sends_a_sample_break_and_switches_nothing() {
    let (m, port) = start_mock().await;
    let s = Server::start(
        "hooks-r3-scte35",
        &config(port, (free_udp_port(), free_udp_port())),
    )
    .await;

    // The stream that asks the hook: `slate` is its slate input (`backup`).
    let d = data(
        &test_call(
            &s,
            &candidate_for(
                "breaks",
                "scte35_decide",
                port,
                "ad_slate",
                &json!({}),
                &json!({ "stream": "s" }),
            ),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(
        d["summary"], "For a 30 s break the hook switches to the slate",
        "{d}"
    );
    let f = facts(&d);
    assert_eq!(f["Input"], "backup");
    assert_eq!(f["Action"], "slate");
    assert_eq!(f["Break length"], "20 s");
    let ask = m.seen("ad_slate").remove(0);
    assert_eq!(ask["hook"], "scte35.decide");
    assert_eq!(ask["test"], true);
    assert_eq!(ask["stream"], "s");
    assert_eq!(ask["starts_in_ms"], 5000);
    assert_eq!(ask["cue"]["command"], "splice_insert");
    assert_eq!(ask["cue"]["kind"], "out");
    assert_eq!(ask["cue"]["duration_ms"], 30_000);
    assert_eq!(ask["inputs"], json!(["main", "backup"]));

    // The sample stream has `main` and `slate`.
    let d = data(
        &test_call(
            &s,
            &candidate("loose", "scte35_decide", port, "ad_replace", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("another input"),
        "{d}"
    );
    assert_eq!(m.seen("ad_replace").remove(0)["stream"], "sample");
    // No answer: the break passes. An input the stream does not have: unusable.
    let d = data(
        &test_call(
            &s,
            &candidate("breaks", "scte35_decide", port, "noop", &json!({})),
        )
        .await,
    );
    assert!(d["summary"].as_str().unwrap().contains("passes"), "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate("breaks", "scte35_decide", port, "ad_ghost", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");

    failures_of(&s, "breaks", "scte35_decide", port, &json!({})).await;

    let status = s.get("/api/v1/hooks").await.json();
    assert_eq!(endpoint_of(&status, "breaks")["calls"], 0);
    let st = s.runtime.get(&gammity_core::StreamId::new("s")).unwrap();
    assert!(st.backup.status().timed_override.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_redirect_hook_names_a_node_or_a_host_never_an_address() {
    let (m, port) = start_mock().await;
    let s = Server::start(
        "hooks-r3-redirect",
        &config(port, (free_udp_port(), free_udp_port())),
    )
    .await;
    let listed = json!({ "allowed_hosts": ["127.0.0.1"] });

    let r = test_call(
        &s,
        &candidate("geo", "play_redirect", port, "red_node", &listed),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(
        d["summary"], "The hook sends the viewer to node node-b",
        "{d}"
    );
    assert_eq!(facts(&d)["Valid for"], "30 s");
    // What the hook saw: no path, no query, no token; two candidates.
    let ask = m.seen("red_node").remove(0);
    assert_eq!(ask["hook"], "play.redirect");
    assert_eq!(ask["test"], true);
    assert_eq!(ask["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(ask["default"], "node-a");
    assert_eq!(ask["ip"], "192.0.2.10");

    let r = test_call(
        &s,
        &candidate("geo", "play_redirect", port, "red_url_ok", &listed),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(
        d["summary"], "The hook sends the viewer to a base URL on 127.0.0.1",
        "{d}"
    );
    assert!(!r.text.contains("/lb"), "the URL showed: {}", r.text);
    assert!(!r.text.contains("127.0.0.1:9"), "{}", r.text);

    // A `url` answer without allowed_hosts is never followed; a node that is no candidate
    // either; the answer of the refusal does not repeat the URL.
    let r = test_call(
        &s,
        &candidate("geo", "play_redirect", port, "red_url", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], false, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("allowed_hosts"),
        "{d}"
    );
    assert!(!r.text.contains(TOKEN), "{}", r.text);
    let d = data(
        &test_call(
            &s,
            &candidate("geo", "play_redirect", port, "red_ghost", &listed),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");
    assert!(d["summary"].as_str().unwrap().contains("candidates"), "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate("geo", "play_redirect", port, "noop", &listed),
        )
        .await,
    );
    assert!(
        d["summary"].as_str().unwrap().contains("balancer chooses"),
        "{d}"
    );

    failures_of(&s, "geo", "play_redirect", port, &listed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_metadata_hook_summarises_the_answer_and_stores_nothing() {
    let (m, port) = start_mock().await;
    let s = Server::start(
        "hooks-r3-meta",
        &config(port, (free_udp_port(), free_udp_port())),
    )
    .await;

    let r = test_call(
        &s,
        &candidate("cms", "stream_metadata", port, "meta", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["summary"], "Read 2 streams, 1 skipped", "{d}");
    let f = facts(&d);
    assert_eq!(f["Streams in this config"], "1");
    assert_eq!(f["Fields set"], "name, logo");
    assert!(
        f["First skipped"].contains("not a valid stream id"),
        "{f:?}"
    );
    assert!(!r.text.contains("logos.example.net"), "{}", r.text);
    // The request names the covered streams and the sample source.
    let ask = m.seen("meta").remove(0);
    assert_eq!(ask["hook"], "stream.metadata");
    assert_eq!(ask["test"], true);
    assert_eq!(ask["source"], "sample");
    assert_eq!(ask["streams"][0]["id"], "s");

    let d = data(
        &test_call(
            &s,
            &candidate("cms", "stream_metadata", port, "noop", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(d["summary"].as_str().unwrap().contains("unchanged"), "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate("cms", "stream_metadata", port, "sel", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");

    failures_of(&s, "cms", "stream_metadata", port, &json!({})).await;

    // Nothing was stored or proposed.
    let overview = s.get("/api/v1/provisioning").await.json();
    assert_eq!(
        overview["data"]["sources"].as_array().map_or(0, Vec::len),
        0,
        "{overview}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_an_enrich_hook_names_the_fields_and_says_whether_a_suppress_counts() {
    let (m, port) = start_mock().await;
    let s = Server::start(
        "hooks-r3-enrich",
        &config(port, (free_udp_port(), free_udp_port())),
    )
    .await;

    // `cmdb` is bound to the exporter `ops` with `may_suppress`: the suppress would count.
    let r = test_call(
        &s,
        &candidate("cmdb", "alert_enrich", port, "enr", &json!({})),
    )
    .await;
    let d = data(&r);
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["summary"], "The hook added 3 fields", "{d}");
    let f = facts(&d);
    assert_eq!(f["Fields set"], "customer, tier, token");
    assert_eq!(f["Suppress"], "yes, the alert would be dropped");
    // Names only, never a value.
    assert!(!r.text.contains("ACME"), "{}", r.text);
    assert!(!r.text.contains(TOKEN), "{}", r.text);
    // The hook saw one marked sample alert and the exporter it is bound to.
    let ask = m.seen("enr").remove(0);
    assert_eq!(ask["hook"], "alert.enrich");
    assert_eq!(ask["test"], true);
    assert_eq!(ask["exporter"], "ops");
    assert_eq!(ask["event"]["event"], "input_switch");
    assert_eq!(ask["event"]["stream"], "sample");

    // An endpoint no exporter asks: the flag would be ignored.
    let d = data(
        &test_call(
            &s,
            &candidate("loose", "alert_enrich", port, "enr", &json!({})),
        )
        .await,
    );
    assert_eq!(
        facts(&d)["Suppress"],
        "asked, ignored because may_suppress is off",
        "{d}"
    );
    assert_eq!(m.seen("enr").remove(1)["exporter"], "sample");
    let d = data(
        &test_call(
            &s,
            &candidate("cmdb", "alert_enrich", port, "enr_quiet", &json!({})),
        )
        .await,
    );
    assert_eq!(facts(&d)["Suppress"], "no", "{d}");
    assert_eq!(d["summary"], "The hook added 1 field", "{d}");
    let d = data(
        &test_call(
            &s,
            &candidate("cmdb", "alert_enrich", port, "enr_bad", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], false, "{d}");

    failures_of(&s, "cmdb", "alert_enrich", port, &json!({})).await;

    // The sample alert never reached the exporter's receiver (the stream has no feed, so real
    // alerts may). The `suppress` of the sample counted for nothing.
    assert!(
        m.seen("receiver").iter().all(|b| b["stream"] != "sample"),
        "{:?}",
        m.seen("receiver")
    );
    let monitoring = s.get("/api/v1/monitoring").await.json();
    let delivery = &monitoring["data"]["exporters"][0]["delivery"];
    assert_eq!(delivery["enrich_suppressed"], 0, "{monitoring}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_a_record_or_config_hook_sends_one_marked_batch_and_spools_nothing() {
    let (m, port) = start_mock().await;
    let s = Server::start(
        "hooks-r3-notify",
        &config(port, (free_udp_port(), free_udp_port())),
    )
    .await;
    s.api.hook_notify().start(&s.api, s.cancel.child_token());

    let d = data(
        &test_call(
            &s,
            &candidate("archive", "record_done", port, "ack", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");
    assert!(
        d["summary"].as_str().unwrap().contains("acknowledged"),
        "{d}"
    );
    assert_eq!(facts(&d)["Events"], "1");
    let d = data(
        &test_call(
            &s,
            &candidate("audit", "config_changed", port, "ack", &json!({})),
        )
        .await,
    );
    assert_eq!(d["ok"], true, "{d}");

    let seen = m.seen("ack");
    assert_eq!(seen.len(), 2, "{seen:?}");
    let record = &seen[0];
    assert_eq!(record["hook"], "record.done");
    assert_eq!(record["test"], true);
    assert_eq!(record["epoch"], "test");
    let event = &record["events"][0];
    assert_eq!(event["event"], "record.done");
    assert_eq!(event["unit"], "extent");
    assert_eq!(event["stream"], "sample");
    assert_eq!(event["test"], true);
    assert_eq!(event["seq"], 0);
    assert_eq!(event["sha256"].as_str().unwrap().len(), 64);
    let changed = &seen[1];
    assert_eq!(changed["hook"], "config.changed");
    let event = &changed["events"][0];
    assert_eq!(event["event"], "config.changed");
    assert_eq!(event["origin"], "api");
    assert_eq!(event["test"], true);
    assert_eq!(event["seq"], 0);

    failures_of(
        &s,
        "archive",
        "record_done",
        port,
        &json!({ "batch_ms": 100 }),
    )
    .await;
    failures_of(
        &s,
        "audit",
        "config_changed",
        port,
        &json!({ "batch_ms": 100 }),
    )
    .await;

    // The queues did not see any of it.
    let status = s.get("/api/v1/hooks").await.json();
    for id in ["archive", "audit"] {
        let e = endpoint_of(&status, id);
        assert_eq!(e["calls"], 0, "{e}");
        assert_eq!(e["queue"]["last_seq"], 0, "{e}");
        assert_eq!(e["queue"]["queued"], 0, "{e}");
        assert_eq!(e["queue"]["delivered"], 0, "{e}");
        assert_eq!(e["queue"]["spooled_bytes"], 0, "{e}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_administrators_test_the_round_3_hook_types() {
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
    let s = Server::start("hooks-roles-3", &text).await;
    let (m, port) = start_mock().await;
    for kind in [
        "input_select",
        "play_redirect",
        "stream_metadata",
        "scte35_decide",
        "alert_enrich",
        "record_done",
        "config_changed",
    ] {
        let body = candidate("t", kind, port, "ack", &json!({}));
        for token in [Some(&observer), Some(&operator), None] {
            let header = token.map(|t| format!("Bearer {t}"));
            let want = if header.is_none() {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::FORBIDDEN
            };
            let mut builder = axum::http::Request::builder()
                .method(Method::POST)
                .uri("/api/v1/hooks/test")
                .header("content-type", "application/json");
            if let Some(h) = &header {
                builder = builder.header("authorization", h);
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
            assert_eq!(response.status(), want, "{kind}");
        }
    }
    assert!(m.seen("ack").is_empty(), "a refused test reached the hook");
}

// ------------------------------------------------------------------ the status

/// Feeds a UDP port with the fixture at roughly its rate until dropped.
struct Feed {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Feed {
    fn start(port: u16) -> Self {
        let data = std::fs::read(fixture("h264_aac_spts.ts")).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut i = 0usize;
            while !flag.load(Ordering::Relaxed) {
                let end = (i + 1316).min(data.len());
                let _ = sock.send_to(&data[i..end], ("127.0.0.1", port));
                i = if end >= data.len() { 0 } else { end };
                std::thread::sleep(Duration::from_micros(1500));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_status_shows_bindings_the_advice_the_enrich_counters_and_the_metrics() {
    let (m, port) = start_mock().await;
    let ports = (free_udp_port(), free_udp_port());
    let _main = Feed::start(ports.0);
    let _backup = Feed::start(ports.1);
    let s = Server::start("hooks-r3-status", &config(port, ports)).await;
    gammity_api::hooks::select::start_scaled(&s.api, s.cancel.child_token(), UNIT);
    s.api.hook_notify().start(&s.api, s.cancel.child_token());

    // The bindings of the new types, and the queue of the two new notify types.
    s.wait_until("the notify endpoints have a queue", async |s| {
        let status = s.get("/api/v1/hooks").await.json();
        ["archive", "audit"]
            .iter()
            .all(|id| endpoint_of(&status, id)["queue"].is_object())
    })
    .await;
    let status = s.get("/api/v1/hooks").await.json();
    assert_eq!(endpoint_of(&status, "noc")["bindings"], json!(["select:s"]));
    assert_eq!(
        endpoint_of(&status, "breaks")["bindings"],
        json!(["scte35:s"])
    );
    assert_eq!(
        endpoint_of(&status, "cmdb")["bindings"],
        json!(["exporter:ops"])
    );
    assert_eq!(endpoint_of(&status, "archive")["bindings"], json!([]));
    assert_eq!(endpoint_of(&status, "archive")["type"], "record_done");
    for id in ["archive", "audit"] {
        assert!(
            endpoint_of(&status, id)["queue"].is_object(),
            "{id} has a queue: {status}"
        );
    }
    assert!(endpoint_of(&status, "noc").get("queue").is_none());

    // The advice moves the stream; the hook endpoint shows what it advised.
    s.wait_until("the advice is in force", async |s| {
        let status = s.get("/api/v1/hooks").await.json();
        endpoint_of(&status, "noc")["select"][0]["outcome"] == "advice"
    })
    .await;
    let status = s.get("/api/v1/hooks").await.json();
    let select = endpoint_of(&status, "noc")["select"][0].clone();
    assert_eq!(select["stream"], "s", "{select}");
    assert_eq!(select["prefer"], "backup", "{select}");
    assert!(select["until"].as_str().is_some(), "{select}");
    assert!(select["last_asked"].as_str().is_some(), "{select}");
    assert_eq!(select["last_reason"], "start", "{select}");
    assert_eq!(select["failed"], 0, "{select}");
    assert!(select["asked"].as_u64().unwrap() >= 1, "{select}");

    // The stream shows the external layer.
    s.wait_until("the stream shows the preference", async |s| {
        let r = s.get("/api/v1/streams/s/status").await.json();
        r["data"]["backup"]["external"]["prefer"] == "backup"
    })
    .await;
    let r = s.get("/api/v1/streams/s/status").await;
    let external = r.json()["data"]["backup"]["external"].clone();
    assert_eq!(external["source"], "select", "{external}");
    assert_eq!(external["hook"], "noc", "{external}");
    assert_eq!(external["avoid"], Value::Null, "{external}");
    assert!(external["until_ms"].as_u64().unwrap() > 0, "{external}");
    assert!(external.get("from_ms").is_none(), "{external}");

    // The switch is an alert: the exporter asks the enrich hook before it sends it.
    s.wait_until("the exporter enriched an alert", async |s| {
        let r = s.get("/api/v1/monitoring").await.json();
        r["data"]["exporters"][0]["delivery"]["enriched"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    })
    .await;
    let monitoring = s.get("/api/v1/monitoring").await.json();
    let delivery = &monitoring["data"]["exporters"][0]["delivery"];
    assert_eq!(delivery["enrich_failed"], 0, "{monitoring}");
    assert_eq!(delivery["enrich_suppressed"], 0, "{monitoring}");
    assert_eq!(delivery["suppressed"], 0, "{monitoring}");
    let received = m.seen("receiver");
    assert!(
        received.iter().any(|b| b["extra"]["customer"] == "ACME"),
        "{received:?}"
    );

    // A hook that fails: the questions that went wrong are counted next to the counters.
    m.select_fails.store(true, Ordering::Relaxed);
    s.wait_until("a question failed", async |s| {
        let status = s.get("/api/v1/hooks").await.json();
        endpoint_of(&status, "noc")["select"][0]["failed"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    })
    .await;
    let status = s.get("/api/v1/hooks").await.json();
    let select = endpoint_of(&status, "noc")["select"][0].clone();
    assert_eq!(select["outcome"], "failed", "{select}");
    assert!(select["error"].as_str().is_some(), "{select}");
    assert!(
        !status.to_string().contains("127.0.0.1:"),
        "an address showed: {status}"
    );

    // The metrics.
    let metrics = s.get("/metrics").await;
    assert_eq!(metrics.status, StatusCode::OK, "{}", metrics.text);
    for family in [
        "gammity_hook_select_questions_total{hook=\"noc\",stream=\"s\"}",
        "gammity_hook_select_failed_total{hook=\"noc\",stream=\"s\"}",
        "gammity_alert_enrich_total{exporter=\"ops\",hook=\"cmdb\",result=\"enriched\"}",
        "gammity_alert_enrich_total{exporter=\"ops\",hook=\"cmdb\",result=\"suppressed\"} 0",
        "gammity_alert_enrich_total{exporter=\"ops\",hook=\"cmdb\",result=\"failed\"} 0",
        "gammity_hook_queue_events{hook=\"archive\"}",
        "gammity_hook_queue_events{hook=\"audit\"}",
        "gammity_hook_calls_total{hook=\"noc\",point=\"input.select\",result=\"error\"}",
    ] {
        assert!(
            metrics.text.contains(family),
            "{family} missing in:\n{}",
            metrics.text
        );
    }
    assert!(!metrics.text.contains(TOKEN));
}
