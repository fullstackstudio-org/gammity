//! Validation of the alert rules, the Teams, PagerDuty and Opsgenie exporters and the
//! shared severity, quiet hours and rate keys.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::model::{AlertSeverity, QuietHours, WebhookEvent};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base};

fn with(exporters: Value, rules: Value) -> Value {
    let mut c = base();
    c["monitoring"] = json!({ "exporters": exporters, "rules": rules });
    c
}

fn slack() -> Value {
    json!({ "type": "slack", "id": "chat", "url": "https://hooks.example.com/services/T0/B0/xyz" })
}

#[test]
fn a_numeric_rule_with_scope_and_routing_is_valid() {
    let c = with(
        json!([slack()]),
        json!([{
            "id": "low-bitrate", "metric": "input_bitrate_kbps", "op": "below", "threshold": 1500,
            "for_s": 30, "severity": "critical", "tags": ["hd"], "exporters": ["chat"],
            "repeat_s": 600
        }]),
    );
    assert_valid(&c);
}

#[test]
fn a_rule_needs_a_threshold_unless_it_is_a_condition() {
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "viewers" }]),
    );
    assert_error(&c, "monitoring.rules[0].threshold", "needs a threshold");
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "on_backup_input", "threshold": 3 }]),
    );
    assert_error(&c, "monitoring.rules[0].threshold", "yes/no");
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "scrambled", "for_s": 120 }]),
    );
    assert_valid(&c);
}

#[test]
fn rule_ids_are_unique_and_exporters_must_exist() {
    let rule = json!({ "id": "r", "metric": "viewers", "threshold": 1 });
    let c = with(json!([slack()]), json!([rule.clone(), rule]));
    assert_error(&c, "monitoring.rules[1].id", "also appears");
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "viewers", "threshold": 1, "exporters": ["nope"] }]),
    );
    assert_error(&c, "monitoring.rules[0].exporters[0]", "no exporter");
    let c = with(
        json!([{ "type": "zabbix", "id": "z", "address": "z.example.com", "host": "h" }]),
        json!([{ "id": "r", "metric": "viewers", "threshold": 1, "exporters": ["z"] }]),
    );
    assert_error(&c, "monitoring.rules[0].exporters[0]", "pushes metrics");
}

#[test]
fn scopes_are_checked_per_metric() {
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "disk_free_percent", "threshold": 10, "streams": ["x"] }]),
    );
    assert_error(&c, "monitoring.rules[0].streams", "about the server");
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "disk_free_percent", "threshold": 120 }]),
    );
    assert_error(&c, "monitoring.rules[0].threshold", "at most 100");
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "viewers", "threshold": 1, "streams": ["ghost"] }]),
    );
    assert_warning(&c, "monitoring.rules[0].streams[0]", "no stream");
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "adapter_no_lock", "tags": ["x"] }]),
    );
    assert_error(&c, "monitoring.rules[0].tags", "no tags");
}

#[test]
fn a_rule_without_any_alert_exporter_warns() {
    let c = with(
        json!([]),
        json!([{ "id": "r", "metric": "viewers", "threshold": 1 }]),
    );
    assert_warning(&c, "monitoring.rules[0]", "go nowhere");
}

#[test]
fn repeat_is_zero_or_at_least_a_minute() {
    let c = with(
        json!([slack()]),
        json!([{ "id": "r", "metric": "viewers", "threshold": 1, "repeat_s": 5 }]),
    );
    assert_error(&c, "monitoring.rules[0].repeat_s", "at least 60");
}

#[test]
fn teams_pagerduty_and_opsgenie_are_valid_and_checked() {
    let c = with(
        json!([
            { "type": "teams", "id": "t", "url": "https://example.webhook.office.com/webhookb2/abc" },
            { "type": "pagerduty", "id": "pd", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU" },
            { "type": "opsgenie", "id": "og", "api_key": "${env:OG_KEY}", "region": "eu", "team": "ops" }
        ]),
        json!([]),
    );
    assert_valid(&c);
    let c = with(
        json!([{ "type": "teams", "id": "t", "url": "ftp://x" }]),
        json!([]),
    );
    assert_error(&c, "monitoring.exporters[0].url", "http");
    let c = with(
        json!([{ "type": "pagerduty", "id": "pd", "routing_key": "short" }]),
        json!([]),
    );
    assert_error(&c, "monitoring.exporters[0].routing_key", "integration key");
    let c = with(
        json!([{ "type": "opsgenie", "id": "og", "api_key": "k", "team": " " }]),
        json!([]),
    );
    assert_error(&c, "monitoring.exporters[0].team", "must not be empty");
}

#[test]
fn quiet_hours_and_rates_are_checked_on_every_alert_exporter() {
    let mut e = slack();
    e["quiet_hours"] = json!({ "from": "22:00", "to": "07:00", "timezone": "Europe/Amsterdam" });
    e["max_per_minute"] = json!(10);
    e["group_s"] = json!(30);
    e["min_severity"] = json!("warning");
    assert_valid(&with(json!([e]), json!([])));

    let mut e = slack();
    e["quiet_hours"] = json!({ "from": "25:00", "to": "07:00", "timezone": "Mars/Base" });
    e["max_per_minute"] = json!(0);
    let c = with(json!([e]), json!([]));
    assert_error(&c, "monitoring.exporters[0].quiet_hours.from", "24-hour");
    assert_error(
        &c,
        "monitoring.exporters[0].quiet_hours.timezone",
        "time zone",
    );
    assert_error(&c, "monitoring.exporters[0].max_per_minute", "at least 1");
}

#[test]
fn quiet_hours_cross_midnight() {
    let q = QuietHours {
        from: "22:00".into(),
        to: "07:00".into(),
        timezone: None,
        allow_severity: AlertSeverity::Critical,
    };
    assert!(q.contains(23 * 60));
    assert!(q.contains(0));
    assert!(q.contains(6 * 60 + 59));
    assert!(!q.contains(7 * 60));
    assert!(!q.contains(12 * 60));
    let day = QuietHours {
        from: "09:00".into(),
        to: "17:00".into(),
        ..q.clone()
    };
    assert!(day.contains(9 * 60));
    assert!(!day.contains(17 * 60));
    let all = QuietHours {
        from: "00:00".into(),
        to: "00:00".into(),
        ..q
    };
    assert!(all.contains(1234));
}

#[test]
fn severities_and_resolutions_of_events() {
    assert_eq!(
        WebhookEvent::StreamOffair.severity(),
        AlertSeverity::Critical
    );
    assert_eq!(WebhookEvent::InputSwitch.severity(), AlertSeverity::Warning);
    assert_eq!(
        WebhookEvent::StreamOnair.resolves(),
        Some(WebhookEvent::StreamOffair)
    );
    assert_eq!(
        WebhookEvent::RuleResolved.resolves(),
        Some(WebhookEvent::RuleFiring)
    );
    assert!(WebhookEvent::RuleFiring.is_incident());
    assert!(!WebhookEvent::InputSwitch.is_incident());
    assert!(AlertSeverity::Info < AlertSeverity::Warning);
    assert!(AlertSeverity::Warning < AlertSeverity::Critical);
}

#[test]
fn secrets_of_the_new_exporters_are_redacted() {
    let c = with(
        json!([
            { "type": "teams", "id": "t", "url": "https://example.webhook.office.com/webhookb2/abc" },
            { "type": "pagerduty", "id": "pd", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU" },
            { "type": "opsgenie", "id": "og", "api_key": "0000-1111-2222" }
        ]),
        json!([]),
    );
    let loaded = gammity_config::load_str(&c.to_string()).unwrap();
    let mut value = serde_json::to_value(&loaded.config).unwrap();
    gammity_config::redact::redact(&mut value);
    let text = value.to_string();
    for secret in ["webhookb2/abc", "R0123456789", "0000-1111-2222"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}
