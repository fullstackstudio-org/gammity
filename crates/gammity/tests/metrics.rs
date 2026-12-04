//! `/metrics`: the Prometheus text format, the numbers it reports and who may read it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, HashSet};

use axum::http::{Method, StatusCode, header};
use common::{Server, fixture};
use gammity_api::{Roles, router_with_api};

fn streams() -> String {
    let input = format!(
        r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
        fixture("h264_aac_spts.ts")
    );
    format!(
        r#"{{ "id": "a", "inputs": {input}, "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
           {{ "id": "od", "on_demand": {{ "idle_timeout_s": 30 }}, "inputs": {input},
              "outputs": [{{ "type": "http_ts", "id": "http" }}] }}"#
    )
}

/// A strict reader of the text exposition format: every sample belongs to a family with
/// `# HELP` and `# TYPE` above it, counters end in `_total`, labels are quoted, values are
/// numbers and no series appears twice. Returns the samples by `name{labels}`.
fn parse(text: &str) -> HashMap<String, f64> {
    assert!(text.ends_with('\n'), "the exposition ends with a newline");
    let mut types: HashMap<String, String> = HashMap::new();
    let mut helped: HashSet<String> = HashSet::new();
    let mut samples = HashMap::new();
    for line in text.lines() {
        assert!(!line.is_empty(), "no empty lines");
        if let Some(rest) = line.strip_prefix("# HELP ") {
            let (name, help) = rest.split_once(' ').expect("HELP has text");
            assert!(!help.is_empty());
            assert!(helped.insert(name.to_owned()), "HELP twice for {name}");
        } else if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (name, kind) = rest.split_once(' ').expect("TYPE has a type");
            assert!(helped.contains(name), "TYPE of {name} without HELP above");
            assert!(matches!(kind, "gauge" | "counter" | "histogram"), "{kind}");
            if kind == "counter" {
                assert!(
                    name.ends_with("_total"),
                    "counter {name} must end in _total"
                );
            }
            assert!(types.insert(name.to_owned(), kind.to_owned()).is_none());
        } else {
            assert!(!line.starts_with('#'), "{line}");
            let (series, value) = line.rsplit_once(' ').expect("a value");
            let name = series.split('{').next().unwrap();
            let family = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|suffix| {
                    name.strip_suffix(suffix)
                        .filter(|f| types.get(*f).is_some_and(|k| k == "histogram"))
                })
                .unwrap_or(name);
            assert!(
                types.contains_key(family),
                "sample of undeclared family: {line}"
            );
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'),
                "{name}"
            );
            if let Some(labels) = series.strip_prefix(name).filter(|l| !l.is_empty()) {
                let inner = labels
                    .strip_prefix('{')
                    .and_then(|l| l.strip_suffix('}'))
                    .expect("labels in braces");
                // `key="value"` pairs; values here never contain commas or quotes.
                for pair in inner.split(',') {
                    let (k, v) = pair.split_once('=').expect("key=value");
                    assert!(
                        k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                        "{k}"
                    );
                    assert!(
                        v.starts_with('"') && v.ends_with('"') && v.len() >= 2,
                        "{pair}"
                    );
                    // Bounded labels only: no PIDs, no addresses.
                    assert!(
                        [
                            "stream",
                            "input",
                            "output",
                            "protocol",
                            "state",
                            "version",
                            "reason",
                            "le",
                            "hook",
                            "point",
                            "result",
                            "priority",
                            "indicator",
                            "path",
                            "source",
                            "action"
                        ]
                        .contains(&k),
                        "unexpected label {k}"
                    );
                }
            }
            let v: f64 = value.parse().unwrap_or_else(|_| panic!("number: {line}"));
            assert!(
                samples.insert(series.to_owned(), v).is_none(),
                "duplicate {series}"
            );
        }
    }
    samples
}

#[tokio::test]
async fn the_exposition_is_valid_and_reports_the_streams() {
    let s = Server::start(
        "metrics",
        &format!(r#"{{ "version": 1, "streams": [{}] }}"#, streams()),
    )
    .await;
    s.wait_until("a is on air", async |s| {
        s.row("a").await["status"] == "onair"
    })
    .await;
    let (_, _conn) = s.open_stream("/play/a", 1316).await;
    s.wait_until("the session is counted", async |s| {
        s.row("a").await["sessions"] == 1
    })
    .await;

    let r = s.get("/metrics").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.headers[header::CONTENT_TYPE],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let m = parse(&r.text);
    let get = |k: &str| {
        m.get(k)
            .copied()
            .unwrap_or_else(|| panic!("missing {k}\n{}", r.text))
    };

    assert_eq!(
        get(&format!(
            "gammity_build_info{{version=\"{}\"}}",
            env!("CARGO_PKG_VERSION")
        )),
        1.0
    );
    assert_eq!(get("gammity_stream_onair{stream=\"a\"}"), 1.0);
    assert_eq!(get("gammity_stream_onair{stream=\"od\"}"), 0.0);
    assert_eq!(get("gammity_stream_idle{stream=\"od\"}"), 1.0);
    assert_eq!(get("gammity_stream_idle{stream=\"a\"}"), 0.0);
    assert!(get("gammity_stream_output_bitrate_bps{stream=\"a\"}") > 0.0);
    assert_eq!(
        get("gammity_stream_sessions{stream=\"a\",protocol=\"http_ts\"}"),
        1.0
    );
    assert_eq!(
        get("gammity_stream_sessions{stream=\"a\",protocol=\"hls\"}"),
        0.0
    );
    assert_eq!(get("gammity_sessions"), 1.0);
    assert_eq!(get("gammity_streams"), 2.0);
    assert_eq!(
        get("gammity_stream_active_input_priority{stream=\"a\"}"),
        1.0
    );
    assert_eq!(get("gammity_stream_failovers_total{stream=\"a\"}"), 0.0);
    assert_eq!(get("gammity_stream_cc_errors_total{stream=\"a\"}"), 0.0);
    assert_eq!(get("gammity_input_up{stream=\"a\",input=\"f\"}"), 1.0);
    assert!(get("gammity_input_bitrate_bps{stream=\"a\",input=\"f\"}") >= 0.0);
    assert_eq!(
        get("gammity_input_health{stream=\"a\",input=\"f\",state=\"healthy\"}"),
        1.0
    );
    assert_eq!(
        get("gammity_input_health{stream=\"a\",input=\"f\",state=\"stopped\"}"),
        0.0
    );
    assert_eq!(get("gammity_input_up{stream=\"od\",input=\"f\"}"), 0.0);
    assert_eq!(
        get("gammity_output_status{stream=\"a\",output=\"http\",state=\"running\"}"),
        1.0
    );
    assert!(get("gammity_output_bytes_total{stream=\"a\",output=\"http\"}") >= 0.0);
    assert_eq!(
        get("gammity_output_dropped_chunks_total{stream=\"a\",output=\"http\"}"),
        0.0
    );
    if cfg!(target_os = "linux") {
        assert!(get("process_resident_memory_bytes") > 0.0);
        assert!(get("process_threads") >= 1.0);
        assert!(get("process_open_fds") > 0.0);
        assert!(get("process_cpu_seconds_total") >= 0.0);
    }
}

#[tokio::test]
async fn metrics_follow_the_api_roles_when_users_exist() {
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let (streamer, streamer_hash) = gammity_api::auth::new_api_token().unwrap();
    // A user makes the API authenticated for everybody; its hash is never used here.
    let text = format!(
        r#"{{ "version": 1,
            "users": [{{ "name": "u", "role": "admin",
                         "password_hash": "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHRzYWx0$3ocZzBo1sYc4xT4ZEHcqeRcQvdFzS2nUU6k1dtSGvrM" }}],
            "api_tokens": [
              {{ "name": "prom", "role": "observer", "token_hash": "{observer_hash}" }},
              {{ "name": "player", "role": "stream", "token_hash": "{streamer_hash}" }}],
            "streams": [{}] }}"#,
        streams()
    );
    let s = Server::start("metrics-roles", &text).await;
    let get = |auth: Option<String>| {
        let s = &s;
        async move {
            let value = auth.map(|t| format!("Bearer {t}"));
            let headers: Vec<(&str, &str)> = value
                .as_deref()
                .map(|v| vec![("authorization", v)])
                .unwrap_or_default();
            s.call(Method::GET, "/metrics", "192.0.2.10", &headers)
                .await
        }
    };
    assert_eq!(get(None).await.status, StatusCode::UNAUTHORIZED);
    let ok = get(Some(observer)).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
    parse(&ok.text);
    assert_eq!(get(Some(streamer)).await.status, StatusCode::FORBIDDEN);
    assert_eq!(
        get(Some("not-a-token".to_owned())).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_play_listener_serves_metrics_only_when_made_public() {
    let base = |public: bool| {
        format!(
            r#"{{ "version": 1, "http": {{ "metrics_public": {public} }}, "streams": [{}] }}"#,
            streams()
        )
    };
    let s = Server::start("metrics-public", &base(false)).await;
    let play_only = router_with_api(
        Roles {
            api: false,
            ui: false,
            play: true,
        },
        Some(s.play.clone()),
        Some(s.api.clone()),
    );
    let r = s
        .call_to(&play_only, Method::GET, "/metrics", "192.0.2.10", &[])
        .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "private by default: {}",
        r.text
    );

    s.write_config(&base(true));
    s.wait_until("the config is applied", async |s| {
        s.store.config().http.metrics_public
    })
    .await;
    let r = s
        .call_to(&play_only, Method::GET, "/metrics", "192.0.2.10", &[])
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    parse(&r.text);
}

#[tokio::test]
async fn input_switches_are_counted_as_failovers() {
    let text = format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "fo",
               "backup": {{ "down_after_s": 1, "initial_delay_s": 1, "start_delay_s": 1 }},
               "inputs": [
                 {{ "type": "file", "id": "bad", "path": "/nonexistent/gammity-test.ts" }},
                 {{ "type": "file", "id": "good", "path": "{}" }} ],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#,
        fixture("h264_aac_spts.ts")
    );
    let s = Server::start("metrics-failover", &text).await;
    s.wait_until("the stream failed over to the second input", async |s| {
        let m = parse(&s.get("/metrics").await.text);
        m.get("gammity_stream_failovers_total{stream=\"fo\"}")
            .is_some_and(|v| *v >= 1.0)
    })
    .await;
    let m = parse(&s.get("/metrics").await.text);
    assert_eq!(
        m["gammity_stream_active_input_priority{stream=\"fo\"}"],
        2.0
    );
    assert_eq!(
        m["gammity_input_health{stream=\"fo\",input=\"bad\",state=\"unhealthy\"}"],
        1.0
    );
    assert!(m["gammity_input_switches_total{stream=\"fo\",reason=\"failover\"}"] >= 1.0);
    // The first input never delivered a packet: no gap to measure.
    assert!(!m.contains_key("gammity_input_switch_gap_seconds_count{stream=\"fo\"}"));
}

#[tokio::test]
async fn hook_calls_show_in_the_metrics() {
    // A hook that answers an address nobody listens on: the input keeps trying, the hook is
    // asked, and its counters move.
    let app = axum::Router::new().route(
        "/resolve",
        axum::routing::post(|| async {
            axum::Json(serde_json::json!({
                "url": "http://127.0.0.1:9/live.ts?token=metrics-token-4f2a",
                "ttl_s": 30
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let text = format!(
        r#"{{ "version": 1,
            "hooks": {{ "endpoints": [
              {{ "type": "input_resolve", "id": "provider", "allowed_hosts": ["127.0.0.1"],
                 "url": "http://127.0.0.1:{port}/resolve", "timeout_ms": 1000 }},
              {{ "type": "config_validate", "id": "idle", "url": "http://127.0.0.1:9/v" }} ] }},
            "streams": [{{ "id": "h",
              "inputs": [{{ "type": "http", "id": "in", "url": "http://127.0.0.1:9/configured.ts",
                           "resolve": {{ "hook": "provider" }} }}],
              "outputs": [{{ "type": "http_ts", "id": "http" }}] }}] }}"#
    );
    let s = Server::start("metrics-hooks", &text).await;
    let ok = "gammity_hook_calls_total{hook=\"provider\",point=\"input.resolve\",result=\"ok\"}";
    s.wait_until("the hook was asked", async |s| {
        parse(&s.get("/metrics").await.text)
            .get(ok)
            .is_some_and(|v| *v >= 1.0)
    })
    .await;
    let r = s.get("/metrics").await;
    let m = parse(&r.text);
    assert!(!r.text.contains("metrics-token-4f2a"), "{}", r.text);
    assert!(!r.text.contains("127.0.0.1"), "no address in the metrics");
    for result in ["refused", "error", "timeout", "breaker_open"] {
        assert_eq!(
            m[&format!(
                "gammity_hook_calls_total{{hook=\"provider\",point=\"input.resolve\",result=\"{result}\"}}"
            )],
            0.0
        );
    }
    // A hook never called still has its series, at zero.
    assert_eq!(
        m["gammity_hook_calls_total{hook=\"idle\",point=\"config.validate\",result=\"ok\"}"],
        0.0
    );
    assert_eq!(m["gammity_hook_breaker_open{hook=\"provider\"}"], 0.0);
    assert!(m.contains_key("gammity_hook_in_flight{hook=\"provider\"}"));
    assert!(m["gammity_hook_call_duration_seconds_count{hook=\"provider\"}"] >= 1.0);
    assert!(m["gammity_hook_call_duration_seconds_bucket{hook=\"provider\",le=\"+Inf\"}"] >= 1.0);
    assert!(m.contains_key("gammity_hook_call_duration_seconds_sum{hook=\"provider\"}"));
    assert!(m.contains_key("gammity_hook_cache_total{hook=\"provider\",result=\"hit\"}"));
    assert!(m.contains_key("gammity_hook_cache_total{hook=\"provider\",result=\"stale\"}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_and_provisioning_families_show_in_the_metrics() {
    // A session receiver (its queue) and a channel list (its pending proposal).
    let app = axum::Router::new()
        .route(
            "/sessions",
            axum::routing::post(|| async { axum::Json(serde_json::json!({})) }),
        )
        .route(
            "/discover",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({
                    "complete": true,
                    "channels": [
                        { "key": "a1", "name": "One", "inputs": [
                            { "type": "http", "id": "main", "url": "http://127.0.0.1:9/a1.ts" }] },
                        { "key": "b2", "name": "Two", "inputs": [
                            { "type": "http", "id": "main", "url": "http://127.0.0.1:9/b2.ts" }] }
                    ]
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let text = format!(
        r#"{{ "version": 1,
            "hooks": {{ "endpoints": [
              {{ "type": "session_events", "id": "billing", "timeout_ms": 1000,
                 "url": "http://127.0.0.1:{port}/sessions" }},
              {{ "type": "source_discover", "id": "channels", "allowed_hosts": ["127.0.0.1"],
                 "url": "http://127.0.0.1:{port}/discover", "timeout_ms": 1000 }} ] }},
            "provisioning": {{ "sources": [{{ "type": "discover", "id": "prov",
                 "hook": "channels", "template": "tpl", "refresh_s": 0 }}] }},
            "streams": [
              {{ "id": "tpl", "enabled": false, "inputs": [], "outputs": [] }},
              {{ "id": "h", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
                 "outputs": [{{ "type": "http_ts", "id": "http" }}] }}] }}"#,
        fixture("h264_aac_spts.ts")
    );
    let s = Server::start("metrics-queue-prov", &text).await;
    gammity_api::hooks::start_background(&s.api, s.cancel.child_token());
    let run = s
        .call_json(
            Method::POST,
            "/api/v1/provisioning/prov/run",
            None,
            &serde_json::json!({}),
        )
        .await;
    assert_eq!(run.status, StatusCode::OK, "{}", run.text);

    let r = s.get("/metrics").await;
    let m = parse(&r.text);
    // The queue of the notify endpoint, with all five reasons, at zero.
    assert_eq!(m["gammity_hook_queue_events{hook=\"billing\"}"], 0.0);
    assert_eq!(m["gammity_hook_queue_bytes{hook=\"billing\"}"], 0.0);
    for reason in [
        "queue_full",
        "spool_full",
        "expired",
        "refused",
        "disk_error",
    ] {
        assert_eq!(
            m[&format!("gammity_hook_dropped_total{{hook=\"billing\",reason=\"{reason}\"}}")],
            0.0,
            "{reason}"
        );
    }
    // Only a notify endpoint has a queue.
    assert!(!m.contains_key("gammity_hook_queue_events{hook=\"channels\"}"));
    // The existing families carry the new hook points.
    assert!(m.contains_key(
        "gammity_hook_calls_total{hook=\"billing\",point=\"session.events\",result=\"ok\"}"
    ));
    assert!(
        m["gammity_hook_calls_total{hook=\"channels\",point=\"source.discover\",result=\"ok\"}"]
            >= 1.0
    );
    // The pending proposal by action and the time of the last good run.
    assert_eq!(
        m["gammity_provisioning_pending{source=\"prov\",action=\"add\"}"],
        2.0
    );
    for action in ["update", "enable", "disable", "remove"] {
        assert_eq!(
            m[&format!("gammity_provisioning_pending{{source=\"prov\",action=\"{action}\"}}")],
            0.0,
            "{action}"
        );
    }
    let at = m["gammity_provisioning_last_success_timestamp_seconds{source=\"prov\"}"];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert!((now - at).abs() < 120.0, "{at} vs {now}");
    assert!(!r.text.contains("127.0.0.1"), "no address in the metrics");
}
