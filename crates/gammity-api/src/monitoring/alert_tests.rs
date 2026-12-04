//! The alert rules and the integrations (Slack attachments, Teams, PagerDuty, Opsgenie), the
//! severity filter, quiet hours, grouping and the rate limit, end to end up to a fake HTTP
//! receiver on loopback.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{AlertRule, AlertSeverity, QuietHours, RuleMetric, WebhookEvent};
use serde_json::{Value, json};

use super::events::AlertEvent;
use super::pipeline_tests::{Rig, ctx, exporter, settle, switch};
use super::rules::{Engine, Measurement};
use super::sink::{Delivery, SinkConfig, is_quiet};
use super::testing::{FakeHttp, Reply};
use super::{Alert, deliver_test};

fn rule(value: Value) -> AlertRule {
    serde_json::from_value(value).unwrap()
}

/// A rule that fired for `news`: the event the engine publishes.
fn firing() -> AlertEvent {
    let r = rule(json!({
        "id": "low-bitrate", "name": "Low bit rate", "metric": "input_bitrate_kbps",
        "threshold": 1500, "for_s": 0, "severity": "critical", "exporters": []
    }));
    let mut engine = Engine::new();
    let mut e = engine
        .evaluate(
            1_795_865_696_789,
            &[r],
            &[Measurement::new(
                RuleMetric::InputBitrateKbps,
                "news",
                700.0,
            )],
        )
        .remove(0);
    e.at_ms = 1_795_865_696_789;
    e
}

fn resolved() -> AlertEvent {
    let mut e = firing();
    e.kind = WebhookEvent::RuleResolved;
    e.reason = Some("Input bit rate: back to normal at 3000 kbit/s".into());
    e
}

// ---- golden payloads -------------------------------------------------------------------

#[test]
fn the_webhook_json_of_a_rule_alert_carries_rule_and_severity() {
    let v = firing().to_json(Some("edge1"));
    assert_eq!(v["event"], "rule_firing");
    assert_eq!(v["rule"], "low-bitrate");
    assert_eq!(v["severity"], "critical");
    assert_eq!(v["stream"], "news");
    assert_eq!(v["value"], 700);
    assert_eq!(
        v["reason"],
        "Input bit rate: 700 kbit/s is below 1500 kbit/s"
    );
}

#[test]
fn the_slack_attachment_golden() {
    let c = ctx();
    let e = firing();
    let a = super::slack::attachment(&e, &c.fields(&e));
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        a,
        json!({
            "fallback": "[edge1] News HD (news): rule_firing, rule low-bitrate (critical) - Input bit rate: 700 kbit/s is below 1500 kbit/s",
            "color": "#d93025",
            "title": "Firing: Low bit rate",
            "text": "Input bit rate: 700 kbit/s is below 1500 kbit/s",
            "fields": [
                { "title": "Stream", "value": "News HD (news)", "short": true },
                { "title": "Severity", "value": "critical", "short": true },
                { "title": "Value", "value": "700", "short": true },
                { "title": "Host", "value": "edge1", "short": true },
                { "title": "Time", "value": "2026-11-28T11:34:56.789Z", "short": true },
            ],
            "footer": format!("gammity {version}"),
            "ts": 1_795_865_696,
            "title_link": "https://gammity.example.net/#/streams/news",
        })
    );
    // An alert that ended is green.
    let r = resolved();
    assert_eq!(
        super::slack::attachment(&r, &c.fields(&r))["color"],
        "#188038"
    );
}

#[test]
fn the_teams_card_golden() {
    let c = ctx();
    let e = firing();
    let f = c.fields(&e);
    let card = super::teams::card(&[(&e, &f)]);
    assert_eq!(card["type"], "message");
    let att = &card["attachments"][0];
    assert_eq!(
        att["contentType"],
        "application/vnd.microsoft.card.adaptive"
    );
    let content = &att["content"];
    assert_eq!(content["type"], "AdaptiveCard");
    assert_eq!(content["version"], "1.4");
    assert_eq!(content["body"][0]["text"], "Firing: Low bit rate");
    assert_eq!(content["body"][0]["color"], "Attention");
    assert_eq!(
        content["body"][1]["text"],
        "Input bit rate: 700 kbit/s is below 1500 kbit/s"
    );
    assert_eq!(content["body"][2]["type"], "FactSet");
    assert_eq!(
        content["body"][2]["facts"][0],
        json!({ "title": "Stream", "value": "News HD (news)" })
    );
    assert_eq!(
        content["actions"][0]["url"],
        "https://gammity.example.net/#/streams/news"
    );
}

#[test]
fn the_pagerduty_trigger_and_resolve_golden() {
    let c = ctx();
    let e = firing();
    let f = c.fields(&e);
    let trigger = super::pagerduty::trigger("KEY", &e, &f, "summary", Some("edge1"));
    assert_eq!(
        trigger,
        json!({
            "routing_key": "KEY",
            "event_action": "trigger",
            "dedup_key": "gammity/edge1/rule_firing/low-bitrate/news",
            "payload": {
                "summary": "summary",
                "source": "edge1",
                "severity": "critical",
                "timestamp": "2026-11-28T11:34:56.789Z",
                "class": "rule_firing",
                "component": "news",
                "group": "low-bitrate",
                "custom_details": {
                    "event": "rule_firing",
                    "rule": "low-bitrate",
                    "stream": "news",
                    "reason": "Input bit rate: 700 kbit/s is below 1500 kbit/s",
                    "value": "700",
                },
            },
            "client": "gammity",
            "links": [{ "href": "https://gammity.example.net/#/streams/news", "text": "Open in gammity" }],
        })
    );
    // The end of the problem has the key of its start.
    let r = resolved();
    assert_eq!(r.dedup_key(Some("edge1")), e.dedup_key(Some("edge1")));
    assert_eq!(
        super::pagerduty::resolve("KEY", &r.dedup_key(Some("edge1"))),
        json!({
            "routing_key": "KEY", "event_action": "resolve",
            "dedup_key": "gammity/edge1/rule_firing/low-bitrate/news"
        })
    );
}

#[test]
fn the_opsgenie_create_and_close_golden() {
    let c = ctx();
    let e = firing();
    let f = c.fields(&e);
    let create = super::opsgenie::create(&e, &f, "msg", "alias-1", Some("ops"), Some("edge1"));
    assert_eq!(create["message"], "msg");
    assert_eq!(create["alias"], "alias-1");
    assert_eq!(create["priority"], "P1");
    assert_eq!(create["entity"], "news");
    assert_eq!(create["source"], "edge1");
    assert_eq!(
        create["responders"],
        json!([{ "type": "team", "name": "ops" }])
    );
    assert_eq!(
        create["tags"],
        json!(["gammity", "rule_firing", "critical"])
    );
    assert_eq!(create["details"]["rule"], "low-bitrate");
    let close = super::opsgenie::close(&c.fields(&resolved()), Some("edge1"));
    assert_eq!(close["source"], "edge1");
    assert_eq!(
        close["note"],
        "Input bit rate: back to normal at 3000 kbit/s"
    );
}

#[test]
fn events_that_end_a_problem_share_its_dedup_key_and_severity() {
    let off = AlertEvent::new(WebhookEvent::StreamOffair, "news");
    let on = AlertEvent::new(WebhookEvent::StreamOnair, "news");
    let failed = AlertEvent::new(WebhookEvent::AllFailed, "news");
    assert_eq!(off.dedup_key(Some("h")), on.dedup_key(Some("h")));
    assert_eq!(off.dedup_key(Some("h")), failed.dedup_key(Some("h")));
    // On air is as serious as the off air it ends, so a severity filter keeps both.
    assert_eq!(on.severity(), AlertSeverity::Critical);
    assert!(on.is_resolution());
    assert!(!off.is_resolution());
    let down = |input| {
        let mut e = AlertEvent::new(WebhookEvent::InputDown, "news");
        e.input = Some(input);
        e.dedup_key(Some("h"))
    };
    assert_ne!(down("a".into()), down("b".into()));
}

// ---- the integrations over HTTP ---------------------------------------------------------

#[tokio::test]
async fn teams_posts_an_adaptive_card_and_never_leaks_the_url() {
    let fake = FakeHttp::start(vec![Reply::status(
        400,
        "bad request for /workflows/SECRETPATH123/triggers",
    )])
    .await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "teams", "id": "t", "url": fake.url("/workflows/SECRETPATH123/triggers"),
            "retries": 0
        })),
        |_| {},
    );
    rig.bus.publish(firing());
    let got = &fake.wait_for(1).await[0];
    assert_eq!(got.path, "/workflows/SECRETPATH123/triggers");
    assert_eq!(
        got.json()["attachments"][0]["content"]["type"],
        "AdaptiveCard"
    );
    settle().await;
    let snap = rig.stats.snapshot();
    assert_eq!(snap.failed, 1, "a rejected request is not retried");
    let error = snap.last_error.unwrap().1;
    assert!(!error.contains("SECRETPATH123"), "{error}");
}

#[tokio::test]
async fn pagerduty_triggers_and_resolves_the_same_incident() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "pagerduty", "id": "pd", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU",
            "api_url": fake.url("/v2/enqueue")
        })),
        |_| {},
    );
    rig.bus.publish(firing());
    rig.bus.publish(resolved());
    // Something that is no problem of its own (a notice) is not sent to PagerDuty.
    rig.bus.publish(switch("news"));
    let got = fake.wait_for(2).await;
    settle().await;
    assert_eq!(fake.requests().len(), 2);
    assert_eq!(got[0].path, "/v2/enqueue");
    assert_eq!(got[0].json()["event_action"], "trigger");
    assert_eq!(got[1].json()["event_action"], "resolve");
    assert_eq!(got[0].json()["dedup_key"], got[1].json()["dedup_key"]);
    assert_eq!(
        got[0].json()["routing_key"],
        "R0123456789ABCDEFGHIJKLMNOPQRSTU"
    );
}

#[tokio::test]
async fn pagerduty_test_message_is_a_change_event_that_pages_nobody() {
    let fake = FakeHttp::start(Vec::new()).await;
    let e = exporter(json!({
        "type": "pagerduty", "id": "pd", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU",
        "api_url": fake.url("/v2/enqueue")
    }));
    let (_, delivery) = Alert::build(&e, ctx()).unwrap().unwrap();
    let outcome = deliver_test(&delivery, 5).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    let got = fake.requests();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].path, "/v2/change/enqueue");
    assert!(got[0].json().get("event_action").is_none());
}

#[tokio::test]
async fn pagerduty_masks_its_key_in_errors() {
    let fake = FakeHttp::start(vec![Reply::status(
        400,
        "invalid routing key R0123456789ABCDEFGHIJKLMNOPQRSTU",
    )])
    .await;
    let e = exporter(json!({
        "type": "pagerduty", "id": "pd", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU",
        "api_url": fake.url("/v2/enqueue")
    }));
    let (_, delivery) = Alert::build(&e, ctx()).unwrap().unwrap();
    let err = delivery.deliver(&[firing()]).await.unwrap_err();
    assert!(err.permanent);
    assert!(err.message.contains("***"), "{}", err.message);
    assert!(!err.message.contains("R0123456789"), "{}", err.message);
}

#[tokio::test]
async fn opsgenie_creates_and_closes_by_alias() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "opsgenie", "id": "og", "api_key": "og-key-1234", "team": "ops",
            "api_url": fake.url("")
        })),
        |_| {},
    );
    rig.bus.publish(firing());
    rig.bus.publish(resolved());
    let got = fake.wait_for(2).await;
    assert_eq!(got[0].method, "POST");
    assert_eq!(got[0].path, "/v2/alerts");
    assert_eq!(got[0].header("authorization"), Some("GenieKey og-key-1234"));
    let alias = got[0].json()["alias"].as_str().unwrap().to_owned();
    assert_eq!(alias, "gammity/edge1/rule_firing/low-bitrate/news");
    assert_eq!(
        got[1].path,
        "/v2/alerts/gammity%2Fedge1%2Frule_firing%2Flow-bitrate%2Fnews/close?identifierType=alias"
    );
}

#[tokio::test]
async fn opsgenie_closing_an_alert_that_is_gone_is_fine_and_a_test_checks_the_key() {
    let fake = FakeHttp::start(vec![Reply::status(404, "not found")]).await;
    let e = exporter(json!({
        "type": "opsgenie", "id": "og", "api_key": "og-key-1234", "api_url": fake.url("")
    }));
    let (_, delivery) = Alert::build(&e, ctx()).unwrap().unwrap();
    delivery.deliver(&[resolved()]).await.unwrap();
    let outcome = deliver_test(&delivery, 5).await;
    assert!(outcome.ok);
    let got = fake.requests();
    assert_eq!(got[1].method, "GET");
    assert_eq!(got[1].path, "/v2/account");
}

// ---- grouping, severity, quiet hours, rate, targets -------------------------------------

#[tokio::test]
async fn grouped_events_share_one_slack_message_and_one_telegram_message() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "slack", "id": "s", "url": fake.url("/services/x"), "group_s": 1
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    rig.bus.publish(switch("sport"));
    rig.bus.publish(firing());
    let got = fake.wait_for(1).await;
    settle().await;
    assert_eq!(fake.requests().len(), 1, "one message for the group");
    assert_eq!(got[0].json()["attachments"].as_array().unwrap().len(), 3);
    drop(rig);

    let fake = FakeHttp::start(Vec::new()).await;
    let e = exporter(json!({
        "type": "slack", "id": "s", "url": fake.url("/services/x"), "style": "plain"
    }));
    let (_, delivery) = Alert::build(&e, ctx()).unwrap().unwrap();
    delivery
        .deliver(&[switch("news"), switch("sport")])
        .await
        .unwrap();
    let got = fake.requests();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].json()["text"].as_str().unwrap().lines().count(), 2);
}

#[tokio::test]
async fn a_rule_that_names_its_exporters_reaches_only_those() {
    let a = FakeHttp::start(Vec::new()).await;
    let b = FakeHttp::start(Vec::new()).await;
    let rig_a = Rig::start(
        &exporter(json!({ "type": "slack", "id": "a", "url": a.url("/x") })),
        |_| {},
    );
    let rig_b = Rig::start(
        &exporter(
            json!({ "type": "slack", "id": "b", "url": b.url("/x"), "events": ["input_down"] }),
        ),
        |_| {},
    );
    let mut e = firing();
    e.targets = vec!["b".into()];
    rig_a.bus.publish(e.clone());
    rig_b.bus.publish(e);
    // `b` lists no rule events and still gets the one that names it; `a` is not named.
    b.wait_for(1).await;
    settle().await;
    assert_eq!(a.requests().len(), 0);
    assert_eq!(b.requests().len(), 1);
    // Untargeted rule events follow the normal selection: `b` does not list them.
    rig_b.bus.publish(firing());
    settle().await;
    assert_eq!(b.requests().len(), 1);
}

#[test]
fn the_severity_filter_keeps_the_start_and_the_end_of_a_problem() {
    let e = exporter(json!({
        "type": "slack", "id": "s", "url": "http://127.0.0.1:9/", "min_severity": "critical"
    }));
    let (cfg, _) = Alert::build(&e, ctx()).unwrap().unwrap();
    assert!(cfg.accepts(&AlertEvent::new(WebhookEvent::StreamOffair, "n")));
    assert!(cfg.accepts(&AlertEvent::new(WebhookEvent::StreamOnair, "n")));
    assert!(!cfg.accepts(&AlertEvent::new(WebhookEvent::InputSwitch, "n")));
    assert!(cfg.accepts(&firing()));
    let mut warning = firing();
    warning.severity = Some(AlertSeverity::Warning);
    assert!(!cfg.accepts(&warning));
}

#[test]
fn incident_exporters_default_to_events_that_need_someone() {
    let e = exporter(json!({
        "type": "pagerduty", "id": "pd", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU"
    }));
    let (cfg, _) = Alert::build(&e, ctx()).unwrap().unwrap();
    assert_eq!(cfg.min_severity, Some(AlertSeverity::Warning));
    assert!(cfg.accepts(&AlertEvent::new(WebhookEvent::StreamOffair, "n")));
    assert!(cfg.accepts(&AlertEvent::new(WebhookEvent::InputDown, "n")));
    assert!(cfg.accepts(&firing()));
    assert!(!cfg.accepts(&AlertEvent::new(WebhookEvent::InputSwitch, "n")));
    assert!(!cfg.accepts(&AlertEvent::new(WebhookEvent::SessionStart, "n")));
}

#[test]
fn quiet_hours_let_only_serious_alerts_through_in_the_zone_of_the_window() {
    let q = QuietHours {
        from: "22:00".into(),
        to: "07:00".into(),
        timezone: Some("Europe/Amsterdam".into()),
        allow_severity: AlertSeverity::Critical,
    };
    // 2026-11-28 23:30 UTC is 00:30 in Amsterdam (CET, UTC+1): inside the window.
    let at = |h: u64, m: u64| {
        let mut e = AlertEvent::new(WebhookEvent::InputSwitch, "n");
        e.at_ms = 1_795_824_000_000 + (h * 60 + m) * 60_000;
        e
    };
    // 1_795_824_000_000 is 2026-11-28T00:00:00Z.
    assert!(is_quiet(Some(&q), &at(23, 30)));
    // 12:00 UTC is 13:00 in Amsterdam.
    assert!(!is_quiet(Some(&q), &at(12, 0)));
    // 21:00 UTC is 22:00 in Amsterdam: the window opens.
    assert!(is_quiet(Some(&q), &at(21, 0)));
    // 05:59 UTC is 06:59, 06:00 UTC is 07:00: the window closes.
    assert!(is_quiet(Some(&q), &at(5, 59)));
    assert!(!is_quiet(Some(&q), &at(6, 0)));
    // A critical alert breaks the quiet; no quiet hours means no quiet.
    let mut critical = at(23, 30);
    critical.kind = WebhookEvent::StreamOffair;
    assert!(!is_quiet(Some(&q), &critical));
    assert!(!is_quiet(None, &at(23, 30)));
}

#[tokio::test]
async fn quiet_hours_suppress_in_the_sink_and_count_it() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "slack", "id": "s", "url": fake.url("/x"),
            "quiet_hours": { "from": "00:00", "to": "00:00" }
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    rig.bus
        .publish(AlertEvent::new(WebhookEvent::StreamOffair, "news"));
    fake.wait_for(1).await;
    settle().await;
    assert_eq!(fake.requests().len(), 1, "only the critical one");
    assert_eq!(rig.stats.snapshot().suppressed, 1);
}

#[tokio::test(start_paused = true)]
async fn max_per_minute_spreads_the_messages_over_time() {
    struct Count(Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>);
    impl Delivery for Count {
        async fn deliver(&self, _: &[AlertEvent]) -> Result<(), super::sink::DeliveryError> {
            self.0.lock().unwrap().push(tokio::time::Instant::now());
            Ok(())
        }
    }
    let times = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut cfg: SinkConfig = {
        let e = exporter(json!({ "type": "slack", "id": "s", "url": "http://127.0.0.1:9/" }));
        Alert::build(&e, ctx()).unwrap().unwrap().0
    };
    cfg.max_per_minute = Some(2);
    let rig = Rig::run(cfg, Count(Arc::clone(&times)));
    let start = tokio::time::Instant::now();
    for _ in 0..3 {
        rig.bus.publish(switch("news"));
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(times.lock().unwrap().len(), 2, "two go out at once");
    tokio::time::sleep(Duration::from_secs(60)).await;
    let t = times.lock().unwrap().clone();
    assert_eq!(t.len(), 3);
    assert!(t[2].duration_since(start) >= Duration::from_secs(60));
}

// ---- rules, end to end -----------------------------------------------------------------

#[tokio::test]
async fn a_rule_alert_travels_from_the_engine_to_the_receiver() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/hook")
        })),
        |_| {},
    );
    let r = rule(json!({
        "id": "low", "metric": "input_bitrate_kbps", "threshold": 1500, "for_s": 10, "clear_s": 0
    }));
    let mut engine = Engine::new();
    let m = |v| [Measurement::new(RuleMetric::InputBitrateKbps, "news", v)];
    let mut out = engine.evaluate(0, std::slice::from_ref(&r), &m(100.0));
    out.extend(engine.evaluate(10_000, std::slice::from_ref(&r), &m(100.0)));
    out.extend(engine.evaluate(20_000, std::slice::from_ref(&r), &m(4000.0)));
    assert_eq!(out.len(), 2);
    for e in out {
        rig.bus.publish(e);
    }
    let got = fake.wait_for(2).await;
    assert_eq!(got[0].json()["event"], "rule_firing");
    assert_eq!(got[0].json()["severity"], "warning");
    assert_eq!(got[1].json()["event"], "rule_resolved");
    assert_eq!(got[1].json()["rule"], "low");
}
