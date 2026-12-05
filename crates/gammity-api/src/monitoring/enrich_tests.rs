//! `alert.enrich` end to end (R3-7): an exporter with an `enrich` binding asks a hook for
//! extra fields (a local fake hook server) before it delivers to a fake receiver on loopback.
//! Nothing here reaches a real receiver.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_config::Config;
use gammity_config::model::WebhookEvent;
use serde_json::{Value, json};

use super::Alert;
use super::events::AlertEvent;
use super::pipeline_tests::{Rig, exporter, settle, switch};
use super::sink::{Context, SinkConfig};
use super::testing::{FakeHttp, Reply};
use crate::hooks::HookSet;
use crate::hooks::enrich::Enricher;

pub(super) fn answer(v: &Value) -> Reply {
    Reply::status(200, &v.to_string())
}

/// A config with the `alert_enrich` endpoint `cmdb` at `hook_url` (extra keys in `hook`).
pub(super) fn config_with(hook_url: &str, hook: Value) -> Arc<Config> {
    let mut endpoint = json!({ "type": "alert_enrich", "id": "cmdb", "url": hook_url });
    if let (Some(o), Value::Object(e)) = (endpoint.as_object_mut(), hook) {
        o.extend(e);
    }
    Arc::new(
        serde_json::from_value(json!({
            "version": 1,
            "hooks": { "endpoints": [endpoint] },
            "streams": [{
                "id": "news", "name": "News HD",
                "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
                "outputs": [{ "id": "o", "type": "http_ts" }]
            }]
        }))
        .unwrap(),
    )
}

/// A running sink of `exporter` (with `enrich` set in it) that asks the hook of `config`.
pub(super) fn start(
    exporter_json: Value,
    config: &Arc<Config>,
    tweak: impl FnOnce(&mut SinkConfig),
) -> Rig {
    let e = exporter(exporter_json);
    let binding = e
        .enrich()
        .expect("the exporter has an enrich binding")
        .clone();
    let hook_id = binding.hook.clone();
    let hooks = Arc::new(HookSet::default());
    let cfg = Arc::clone(config);
    let enricher = Enricher::new("x", &binding, Some("edge1".to_owned()), move || {
        hooks.get(&cfg, &hook_id)
    });
    let ctx_config = Arc::clone(config);
    let ctx = Context::new(Some("edge1".to_owned()), move || Arc::clone(&ctx_config));
    let (sink_config, delivery) = Alert::build(&e, ctx).unwrap().unwrap();
    let mut sink_config = sink_config.enriching(enricher);
    tweak(&mut sink_config);
    Rig::run(sink_config, delivery)
}

fn plain_body(event: &AlertEvent) -> String {
    event.to_json(Some("edge1")).to_string()
}

#[tokio::test]
async fn an_enriched_webhook_body_carries_extra() {
    let hook = FakeHttp::start(vec![answer(&json!({
        "fields": { "customer": "ACME", "tier": 2, "runbook": "https://wiki.example.net/r/42" }
    }))])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let body = receiver.wait_for(1).await[0].json();
    assert_eq!(body["extra"]["customer"], "ACME");
    assert_eq!(body["extra"]["tier"], 2);
    assert_eq!(body["extra"]["runbook"], "https://wiki.example.net/r/42");
    assert_eq!(body["event"], "input_switch");
    // The hook was asked once, with the exporter and the webhook JSON of the event.
    let asked = hook.wait_for(1).await[0].clone();
    assert_eq!(asked.header("x-gammity-hook"), Some("alert.enrich"));
    let request = asked.json();
    assert_eq!(request["exporter"], "x");
    assert_eq!(request["event"]["event"], "input_switch");
    assert_eq!(request["event"]["stream"], "news");
    assert_eq!(request["event"]["input"], "backup");
    assert!(request["event"].get("extra").is_none());
    settle().await;
    let snap = rig.stats.snapshot();
    assert_eq!(
        (snap.enriched, snap.enrich_failed, snap.enrich_suppressed),
        (1, 0, 0)
    );
}

#[tokio::test]
async fn a_template_renders_extra_fields() {
    let hook = FakeHttp::start(vec![answer(
        &json!({ "fields": { "customer": "ACME \"BV\"" } }),
    )])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "template": "{\"msg\": \"{{stream}} for {{extra.customer}} ({{extra.missing}})\"}",
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let body = receiver.wait_for(1).await[0].json();
    assert_eq!(body["msg"], "news for ACME \"BV\" ()");
}

#[tokio::test]
async fn slack_and_telegram_text_has_the_lines() {
    let hook = FakeHttp::start(vec![
        answer(&json!({ "fields": { "customer": "ACME <!channel>", "tier": 2 } })),
        answer(&json!({ "fields": { "customer": "ACME", "tier": 2 } })),
    ])
    .await;
    let config = config_with(&hook.url("/e"), json!({}));

    let slack = FakeHttp::start(Vec::new()).await;
    let rig = start(
        json!({
            "type": "slack", "id": "s", "url": slack.url("/services/T/B/x"),
            "style": "plain", "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let text = slack.wait_for(1).await[0].json()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].contains("input_switch"), "{text}");
    // A hook cannot ping a channel through Slack's markup.
    assert_eq!(lines[1], "customer: ACME &lt;!channel&gt;");
    assert_eq!(lines[2], "tier: 2");

    let telegram = FakeHttp::start(Vec::new()).await;
    let tg_exporter = exporter(json!({
        "type": "telegram", "id": "t", "bot_token": "123:abcdef", "chat_id": "42",
        "enrich": { "hook": "cmdb" }
    }));
    let binding = tg_exporter.enrich().unwrap().clone();
    let hooks = Arc::new(HookSet::default());
    let cfg = Arc::clone(&config);
    let enricher = Enricher::new("t", &binding, None, move || hooks.get(&cfg, "cmdb"));
    let ctx_config = Arc::clone(&config);
    let ctx = Context::new(None, move || Arc::clone(&ctx_config));
    let super::Exporter::Telegram(cfg) = &tg_exporter else {
        panic!("telegram")
    };
    let delivery =
        super::telegram::Telegram::with_base(cfg, ctx, &format!("http://{}", telegram.addr))
            .unwrap();
    let sink_config =
        SinkConfig::new("t", "telegram", &tg_exporter.alerts().unwrap()).enriching(enricher);
    let rig = Rig::run(sink_config, delivery);
    rig.bus.publish(switch("news"));
    let text = telegram.wait_for(1).await[0].json()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(text.ends_with("\ncustomer: ACME\ntier: 2"), "{text}");
}

#[tokio::test]
async fn a_hook_that_is_down_sends_the_plain_alert() {
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&format!("http://127.0.0.1:{dead}/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb", "may_suppress": true }
        }),
        &config,
        |_| {},
    );
    let event = switch("news");
    rig.bus.publish(event.clone());
    let got = &receiver.wait_for(1).await[0];
    assert_eq!(got.body, plain_body(&event));
    assert!(got.json().get("extra").is_none());
    let snap = rig.stats.snapshot();
    assert_eq!(
        (snap.enriched, snap.enrich_failed, snap.enrich_suppressed),
        (0, 1, 0)
    );
}

#[tokio::test]
async fn a_hook_that_never_answers_delays_the_alert_by_its_timeout_only() {
    // Accepts connections and says nothing.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(
        &format!("http://127.0.0.1:{port}/e"),
        json!({ "timeout_ms": 200 }),
    );
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    let started = Instant::now();
    rig.bus.publish(switch("news"));
    receiver.wait_for(1).await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(rig.stats.snapshot().enrich_failed, 1);
}

#[tokio::test]
async fn unusable_answers_send_the_plain_alert() {
    let hook = FakeHttp::start(vec![
        answer(&json!({ "fields": { "Bad Key": "x" } })),
        Reply::status(500, "boom"),
        Reply::status(403, r#"{"reason":"no"}"#),
        Reply::status(204, ""),
    ])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    for _ in 0..4 {
        rig.bus.publish(switch("news"));
    }
    let got = receiver.wait_for(4).await;
    assert!(got.iter().all(|r| r.json().get("extra").is_none()));
    settle().await;
    let snap = rig.stats.snapshot();
    // The no-opinion answer is not a failure.
    assert_eq!((snap.enriched, snap.enrich_failed, snap.sent), (0, 3, 4));
}

#[tokio::test]
async fn suppress_is_honoured_only_with_the_flag() {
    // Without `may_suppress`: the alert goes out, with the fields.
    let hook = FakeHttp::start(vec![answer(&json!({
        "fields": { "customer": "ACME" }, "suppress": true
    }))])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let got = receiver.wait_for(1).await;
    assert_eq!(got[0].json()["extra"]["customer"], "ACME");
    assert_eq!(rig.stats.snapshot().enrich_suppressed, 0);

    // With it: the alert is dropped and counted, the next one is sent.
    let hook = FakeHttp::start(vec![
        answer(&json!({ "suppress": true })),
        answer(&json!({ "fields": { "customer": "ACME" } })),
    ])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb", "may_suppress": true }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    settle().await;
    assert!(receiver.requests().is_empty());
    assert_eq!(rig.stats.snapshot().enrich_suppressed, 1);
    let mut second = switch("news");
    second.input = Some("other".into());
    rig.bus.publish(second);
    let got = receiver.wait_for(1).await;
    assert_eq!(got[0].json()["input"], "other");
    let snap = rig.stats.snapshot();
    assert_eq!(
        (snap.enrich_suppressed, snap.enriched, snap.sent),
        (1, 1, 1)
    );
}

#[tokio::test]
async fn the_hook_is_asked_once_per_event_not_per_retry() {
    let hook = FakeHttp::start(vec![answer(&json!({ "fields": { "customer": "ACME" } }))]).await;
    let receiver = FakeHttp::start(vec![Reply::status(503, "later")]).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"), "retries": 2,
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    // The first attempt fails, the retry after the first backoff works, with the same body.
    let got = receiver.wait_for(2).await;
    assert_eq!(got[0].body, got[1].body);
    assert_eq!(got[1].json()["extra"]["customer"], "ACME");
    assert_eq!(hook.requests().len(), 1);
}

#[tokio::test]
async fn session_events_and_test_messages_are_never_sent_to_the_hook() {
    let hook = FakeHttp::start(Vec::new()).await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "events": ["session_start", "session_end"],
            "enrich": { "hook": "cmdb", "may_suppress": true }
        }),
        &config,
        |_| {},
    );
    rig.bus
        .publish(AlertEvent::new(WebhookEvent::SessionStart, "news"));
    rig.bus
        .publish(AlertEvent::new(WebhookEvent::SessionEnd, "news"));
    receiver.wait_for(2).await;
    settle().await;
    assert!(hook.requests().is_empty());

    // A test message goes through the delivery directly, without a sink: no hook either.
    let outcome = super::deliver_test(
        &Alert::build(
            &exporter(json!({
                "type": "webhook", "id": "w", "url": receiver.url("/test"),
                "enrich": { "hook": "cmdb" }
            })),
            Context::new(None, move || Arc::clone(&config)),
        )
        .unwrap()
        .unwrap()
        .1,
        5,
    )
    .await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert!(hook.requests().is_empty());
    let sent = receiver.wait_for(3).await;
    assert!(sent[2].json().get("extra").is_none());
}

#[tokio::test]
async fn cache_s_reuses_an_answer_for_the_same_kind_stream_and_input() {
    let hook = FakeHttp::start(vec![
        answer(&json!({ "fields": { "customer": "ACME" } })),
        answer(&json!({ "fields": { "customer": "OTHER" } })),
    ])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({ "cache_s": 60 }));
    let rig = start(
        json!({
            "type": "webhook", "id": "w", "url": receiver.url("/hook"),
            "enrich": { "hook": "cmdb" }
        }),
        &config,
        |_| {},
    );
    rig.bus.publish(switch("news"));
    rig.bus.publish(switch("news"));
    let mut other_input = switch("news");
    other_input.input = Some("third".into());
    rig.bus.publish(other_input);
    let got = receiver.wait_for(3).await;
    assert_eq!(got[0].json()["extra"]["customer"], "ACME");
    assert_eq!(got[1].json()["extra"]["customer"], "ACME");
    assert_eq!(got[2].json()["extra"]["customer"], "OTHER");
    assert_eq!(hook.requests().len(), 2);
}

#[tokio::test]
async fn an_exporter_without_enrich_is_untouched() {
    let receiver = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({ "type": "webhook", "id": "w", "url": receiver.url("/hook") })),
        |c| assert!(c.enrich.is_none()),
    );
    let event = switch("news");
    rig.bus.publish(event.clone());
    assert_eq!(receiver.wait_for(1).await[0].body, plain_body(&event));
}
