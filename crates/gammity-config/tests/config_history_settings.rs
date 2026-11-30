//! `settings.config_history`: defaults, parsing, the round trip and how a change counts in a
//! diff.

#![allow(clippy::unwrap_used)]

use gammity_config::load_str;
use gammity_config::model::ConfigHistorySettings;

#[test]
fn defaults_keep_fifty_versions() {
    let loaded = load_str(r#"{ "version": 1 }"#).unwrap();
    let h = &loaded.config.settings.config_history;
    assert_eq!(*h, ConfigHistorySettings::default());
    assert_eq!(h.keep, 50);
}

#[test]
fn keep_parses_and_the_default_is_left_out_of_the_file() {
    let text = r#"{ "version": 1, "settings": { "config_history": { "keep": 0 } } }"#;
    let config = load_str(text).unwrap().config;
    assert_eq!(config.settings.config_history.keep, 0);
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["settings"]["config_history"],
        serde_json::json!({ "keep": 0 })
    );
    let plain = serde_json::to_value(load_str(r#"{ "version": 1 }"#).unwrap().config).unwrap();
    assert!(plain["settings"].get("config_history").is_none());
    assert!(
        load_str(r#"{ "version": 1, "settings": { "config_history": { "max": 3 } } }"#).is_err()
    );
}

#[test]
fn a_change_applies_live() {
    let a = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let b = load_str(r#"{ "version": 1, "settings": { "config_history": { "keep": 5 } } }"#)
        .unwrap()
        .config;
    let diff = gammity_config::diff(&a, &b);
    assert!(gammity_config::diff::restart_required(&a.settings, &b.settings).is_empty());
    assert!(!diff.is_empty());
}
