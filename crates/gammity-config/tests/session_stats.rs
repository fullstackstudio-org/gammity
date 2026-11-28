//! `settings.sessions`: defaults, parsing, the round trip and how a change counts in a diff.

#![allow(clippy::unwrap_used)]

use gammity_config::load_str;
use gammity_config::model::{SessionStats, WebhookEvent};

#[test]
fn defaults_record_for_ninety_days_with_the_full_ip() {
    let loaded = load_str(r#"{ "version": 1 }"#).unwrap();
    let s = &loaded.config.settings.sessions;
    assert_eq!(*s, SessionStats::default());
    assert!(s.enabled);
    assert!(s.record_ip);
    assert_eq!(s.retention_days, 90);
}

#[test]
fn the_fields_parse_and_defaults_are_left_out_of_the_file() {
    let text = r#"{ "version": 1, "settings": { "sessions": { "enabled": true, "retention_days": 30, "record_ip": false } } }"#;
    let config = load_str(text).unwrap().config;
    let s = &config.settings.sessions;
    assert_eq!(
        (s.enabled, s.retention_days, s.record_ip),
        (true, 30, false)
    );

    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["settings"]["sessions"],
        serde_json::json!({ "retention_days": 30, "record_ip": false })
    );
    // All defaults: the block is not written at all.
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain["settings"].get("sessions").is_none());

    // Unknown keys are refused like everywhere else.
    assert!(load_str(r#"{ "version": 1, "settings": { "sessions": { "keep": 3 } } }"#).is_err());
}

#[test]
fn a_change_applies_live() {
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let b = load_str(r#"{ "version": 1, "settings": { "sessions": { "record_ip": false } } }"#)
        .unwrap()
        .config;
    let diff = gammity_config::diff(&a, &b);
    assert!(
        gammity_config::diff::restart_required(&a.settings, &b.settings).is_empty(),
        "no restart"
    );
    assert!(!diff.is_empty());
}

#[test]
fn the_webhook_knows_the_session_events() {
    assert_eq!(WebhookEvent::SessionStart.as_str(), "session_start");
    assert_eq!(WebhookEvent::SessionEnd.as_str(), "session_end");
    assert!(WebhookEvent::ALL.contains(&WebhookEvent::SessionEnd));
    let text = r#"{ "version": 1, "monitoring": { "exporters": [
        { "type": "webhook", "id": "w", "url": "http://127.0.0.1:9/", "events": ["session_start", "session_end"] } ] } }"#;
    assert!(load_str(text).is_ok());
}
