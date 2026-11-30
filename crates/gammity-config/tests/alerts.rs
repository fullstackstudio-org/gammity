//! Validation of the alert exporters (AD-43): webhook templates, Slack and Telegram.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors};

fn with(exporter: Value) -> Value {
    let mut c = base();
    c["monitoring"] = json!({ "exporters": [exporter] });
    c
}

#[test]
fn a_webhook_with_a_template_and_content_type_is_valid() {
    let c = with(json!({
        "type": "webhook", "id": "w", "url": "https://hooks.example.com/in",
        "template": "{\"msg\": \"{{stream}}: {{event}} {{reason}}\"}",
        "cooldown_s": 30, "content_type": "application/json"
    }));
    assert_valid(&c);
}

#[test]
fn a_plain_text_webhook_template_need_not_be_json() {
    let c = with(json!({
        "type": "webhook", "id": "w", "url": "https://hooks.example.com/in",
        "template": "{{event}} {{stream}}", "content_type": "text/plain"
    }));
    assert_valid(&c);
    // Without a content type the body is JSON, so the template must be JSON as well.
    let c = with(json!({
        "type": "webhook", "id": "w", "url": "https://hooks.example.com/in",
        "template": "{{event}} {{stream}}"
    }));
    assert_error(&c, "monitoring.exporters[0].template", "JSON");
}

#[test]
fn unknown_template_fields_are_errors() {
    let c = with(json!({
        "type": "webhook", "id": "w", "url": "https://hooks.example.com/in",
        "template": "{\"x\": \"{{strem}}\"}"
    }));
    assert_error(
        &c,
        "monitoring.exporters[0].template",
        "unknown template field",
    );
    let c = with(json!({
        "type": "telegram", "id": "t", "bot_token": "123:abc", "chat_id": "-100",
        "template": "{{event} on {{stream}}"
    }));
    assert!(!errors(&c).is_empty());
}

#[test]
fn a_bad_content_type_is_an_error() {
    let c = with(json!({
        "type": "webhook", "id": "w", "url": "https://hooks.example.com/in",
        "content_type": " "
    }));
    assert_error(&c, "monitoring.exporters[0].content_type", "media type");
}

#[test]
fn slack_needs_an_http_url_and_warns_about_clear_text() {
    let c = with(
        json!({ "type": "slack", "id": "s", "url": "https://hooks.example.com/services/T/B/x" }),
    );
    assert_valid(&c);
    let c = with(json!({ "type": "slack", "id": "s", "url": "not a url" }));
    assert_error(&c, "monitoring.exporters[0].url", "http");
    let c = with(json!({ "type": "slack", "id": "s", "url": "http://hooks.example.com/x" }));
    assert_warning(&c, "monitoring.exporters[0].url", "not https");
    let c = with(json!({ "type": "slack", "id": "s", "url": "${env:GAMMITY_TEST_SLACK_URL}" }));
    assert_warning(&c, "monitoring.exporters[0].url", "GAMMITY_TEST_SLACK_URL");
}

#[test]
fn a_slack_template_must_render_to_json() {
    let c = with(json!({
        "type": "slack", "id": "s", "url": "https://hooks.example.com/x",
        "template": "{\"text\": \"{{stream}} is {{event}}\"}"
    }));
    assert_valid(&c);
    let c = with(json!({
        "type": "slack", "id": "s", "url": "https://hooks.example.com/x",
        "template": "{{stream}} is {{event}}"
    }));
    assert_error(&c, "monitoring.exporters[0].template", "JSON");
}

#[test]
fn telegram_checks_the_token_and_the_chat() {
    let c = with(
        json!({ "type": "telegram", "id": "t", "bot_token": "123456:ABC-def", "chat_id": "-1001234" }),
    );
    assert_valid(&c);
    let c = with(
        json!({ "type": "telegram", "id": "t", "bot_token": "123456:ABC-def", "chat_id": "@alerts_channel" }),
    );
    assert_valid(&c);
    let c = with(json!({ "type": "telegram", "id": "t", "bot_token": "12 34/5", "chat_id": "1" }));
    assert_error(&c, "monitoring.exporters[0].bot_token", "BotFather");
    let c = with(
        json!({ "type": "telegram", "id": "t", "bot_token": "123:abc", "chat_id": "somebody" }),
    );
    assert_error(&c, "monitoring.exporters[0].chat_id", "chat id");
    // The template of a Telegram message is plain text, not JSON.
    let c = with(json!({
        "type": "telegram", "id": "t", "bot_token": "123:abc", "chat_id": "1",
        "template": "{{stream}}: {{event}}"
    }));
    assert_valid(&c);
}

#[test]
fn the_shared_alert_settings_are_checked_on_every_type() {
    for exporter in [
        json!({ "type": "webhook", "id": "x", "url": "https://hooks.example.com/in" }),
        json!({ "type": "slack", "id": "x", "url": "https://hooks.example.com/in" }),
        json!({ "type": "telegram", "id": "x", "bot_token": "1:a", "chat_id": "1" }),
    ] {
        let mut e = exporter;
        e["events"] = json!(["input_up", "input_up"]);
        e["queue"] = json!(0);
        e["timeout_s"] = json!(0);
        e["errors_threshold"] = json!(0);
        let c = with(e);
        assert_error(&c, "monitoring.exporters[0].events[1]", "duplicate");
        assert_error(&c, "monitoring.exporters[0].queue", "at least 1");
        assert_error(&c, "monitoring.exporters[0].timeout_s", "at least 1");
        assert_error(&c, "monitoring.exporters[0].errors_threshold", "at least 1");
    }
}

#[test]
fn the_rtmp_publish_events_can_be_listed() {
    let c = with(json!({
        "type": "slack", "id": "s", "url": "https://hooks.example.com/x",
        "events": ["rtmp_publish_start", "rtmp_publish_end"]
    }));
    assert_valid(&c);
}

#[test]
fn the_dashboard_url_must_be_an_http_url() {
    let mut c = base();
    c["monitoring"] = json!({ "dashboard_url": "https://gammity.example.net" });
    assert_valid(&c);
    c["monitoring"] = json!({ "dashboard_url": "gammity.example.net" });
    assert_error(&c, "monitoring.dashboard_url", "http");
}

fn email() -> Value {
    json!({
        "type": "email", "id": "mail", "host": "smtp.example.com",
        "from": "gammity@example.com", "to": ["ops@example.com"]
    })
}

#[test]
fn an_email_exporter_with_defaults_is_valid() {
    assert_valid(&with(email()));
    let mut e = email();
    e["tls"] = json!("tls");
    e["port"] = json!(465);
    e["username"] = json!("alerts");
    e["password"] = json!("secret");
    e["subject"] = json!("[{{host}}] {{event}} {{stream_name}}");
    e["template"] = json!("{{time}} {{stream}}: {{event}} {{reason}}");
    assert_valid(&with(e));
}

#[test]
fn email_without_tls_is_a_warning() {
    let mut e = email();
    e["tls"] = json!("none");
    assert_warning(&with(e), "monitoring.exporters[0].tls", "clear text");
}

#[test]
fn email_addresses_and_recipients_are_checked() {
    let mut e = email();
    e["from"] = json!("Gammity <gammity@example.com>");
    e["to"] = json!(["ops@example.com", "not an address", "ops@example.com"]);
    let c = with(e);
    assert_error(&c, "monitoring.exporters[0].from", "plain address");
    assert_error(&c, "monitoring.exporters[0].to[1]", "plain address");
    assert_error(&c, "monitoring.exporters[0].to[2]", "duplicate");
    let mut e = email();
    e["to"] = json!([]);
    assert_error(&with(e), "monitoring.exporters[0].to", "at least one");
}

#[test]
fn email_login_needs_both_halves() {
    let mut e = email();
    e["username"] = json!("alerts");
    assert_error(&with(e), "monitoring.exporters[0].password", "together");
    let mut e = email();
    e["password"] = json!("secret");
    assert_error(&with(e), "monitoring.exporters[0].username", "together");
}

#[test]
fn email_host_port_and_templates_are_checked() {
    let mut e = email();
    e["host"] = json!("smtp example.com");
    e["port"] = json!(0);
    e["subject"] = json!("{{nope}}");
    e["template"] = json!("{{event");
    let c = with(e);
    assert_error(&c, "monitoring.exporters[0].host", "host name");
    assert_error(&c, "monitoring.exporters[0].port", "port 0");
    assert_error(
        &c,
        "monitoring.exporters[0].subject",
        "unknown template field",
    );
    assert_error(&c, "monitoring.exporters[0].template", "never closed");
}
