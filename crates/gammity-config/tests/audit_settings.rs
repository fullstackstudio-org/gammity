//! `settings.audit`: defaults, parsing, the round trip and how a change counts in a diff.

#![allow(clippy::unwrap_used)]

use gammity_config::load_str;
use gammity_config::model::AuditSettings;

#[test]
fn defaults_record_for_a_year() {
    let loaded = load_str(r#"{ "version": 1 }"#).unwrap();
    let a = &loaded.config.settings.audit;
    assert_eq!(*a, AuditSettings::default());
    assert!(a.enabled);
    assert_eq!(a.retention_days, 365);
}

#[test]
fn the_fields_parse_and_defaults_are_left_out_of_the_file() {
    let text =
        r#"{ "version": 1, "settings": { "audit": { "enabled": false, "retention_days": 30 } } }"#;
    let config = load_str(text).unwrap().config;
    let a = &config.settings.audit;
    assert_eq!((a.enabled, a.retention_days), (false, 30));
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["settings"]["audit"],
        serde_json::json!({ "enabled": false, "retention_days": 30 })
    );
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain["settings"].get("audit").is_none());
    assert!(load_str(r#"{ "version": 1, "settings": { "audit": { "keep": 3 } } }"#).is_err());
}

#[test]
fn a_change_applies_live() {
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let b = load_str(r#"{ "version": 1, "settings": { "audit": { "enabled": false } } }"#)
        .unwrap()
        .config;
    let diff = gammity_config::diff(&a, &b);
    assert!(
        gammity_config::diff::restart_required(&a.settings, &b.settings).is_empty(),
        "no restart"
    );
    assert!(!diff.is_empty());
}
