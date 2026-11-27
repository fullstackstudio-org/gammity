//! The example config loads, and serialization is canonical: defaults omitted, stable bytes.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use std::path::PathBuf;

use gammity_config::{Config, load_file, load_str, model::Input};
use serde_json::json;
use support::{assert_valid, base};

fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
}

#[test]
fn full_example_loads() {
    let loaded = load_file(example("full.json")).unwrap();
    let config = &loaded.config;
    assert_eq!(config.streams.len(), 2);
    assert_eq!(config.http.listeners.len(), 2);
    assert_eq!(config.users.len(), 2);
    assert_eq!(config.streams[0].inputs.len(), 3);
    assert_eq!(config.streams[0].outputs.len(), 6);
    assert!(matches!(config.streams[0].inputs[0], Input::Udp(_)));
    assert_eq!(config.streams[0].inputs[0].pnr(), Some(1010));
    // Only the unset SRT passphrase variable produces a warning.
    assert!(loaded.warnings.iter().all(|w| !w.is_error()));
}

#[test]
fn minimal_example_loads() {
    load_file(example("minimal.json")).unwrap();
}

#[test]
fn serialization_is_stable_and_reparses_equal() {
    let config = load_file(example("full.json")).unwrap().config;
    let first = config.to_canonical_json();
    let second = config.to_canonical_json();
    assert_eq!(first, second, "serializing twice gives the same bytes");

    let reloaded = load_str(&first).unwrap().config;
    assert_eq!(
        reloaded, config,
        "canonical output parses back to the same config"
    );
    assert_eq!(reloaded.to_canonical_json(), first, "and is a fixed point");
}

#[test]
fn serialization_omits_defaults() {
    let config = load_file(example("full.json")).unwrap().config;
    let text = config.to_canonical_json();
    for default_key in [
        "\"enabled\"",
        "\"flush_ms\"",
        "\"ring_size\"",
        "\"stdout\"",
        "\"session_ttl_s\"",
        "\"refresh_s\"",
        "\"segment_s\"",
        "\"window\"",
        "\"loop\"",
        "\"width\"",
        "\"mode\": \"active\"",
        "\"on_all_failed\"",
        "\"level\"",
        "\"require\"",
        "\"variant\"",
        "\"schedule_days\": 3",
    ] {
        // `schedule_days` equals the built-in default only after resolving; it is `Option`, so
        // it is kept as written. Everything else here equals a field default.
        if default_key.starts_with("\"schedule_days") {
            assert!(text.contains(default_key));
        } else {
            assert!(
                !text.contains(default_key),
                "{default_key} should be omitted:\n{text}"
            );
        }
    }
    // Non-default values survive.
    assert!(text.contains("\"return_delay_s\": 15"));
    assert!(text.contains("\"ttl\": 8"));
    assert!(text.contains("\"interval_s\": 20"));
    assert!(
        text.contains("${env:NPO1_SRT_PASS}"),
        "env references are kept"
    );
}

#[test]
fn explicit_defaults_normalize_to_the_same_bytes() {
    let plain = load_str(&base().to_string()).unwrap().config;

    let mut verbose = base();
    verbose["settings"] =
        json!({ "flush_ms": 5, "config_writable": true, "preview_concurrency": 2 });
    verbose["logging"] =
        json!({ "level": "info", "format": "text", "stdout": true, "ring_size": 2000 });
    verbose["streams"][0]["enabled"] = json!(true);
    verbose["streams"][0]["backup"] =
        json!({ "mode": "active", "start_delay_s": 5, "return_delay_s": 10 });
    verbose["streams"][0]["inputs"][0]["rtp"] = json!("auto");
    verbose["streams"][0]["inputs"][0]["enabled"] = json!(true);
    verbose["streams"][0]["processing"] =
        json!({ "pid_layout": "preserve", "psi": { "mode": "regenerate" } });
    verbose["http"]["listeners"][0]["roles"] = json!(["api", "ui", "play"]);
    let verbose = load_str(&verbose.to_string()).unwrap().config;

    assert_eq!(plain, verbose);
    assert_eq!(plain.to_canonical_json(), verbose.to_canonical_json());
}

#[test]
fn empty_sections_defaults_match_serde_defaults() {
    let from_empty: Config = serde_json::from_value(json!({ "version": 1 })).unwrap();
    assert_eq!(from_empty, Config::default());
    assert_eq!(
        from_empty.to_canonical_json(),
        "{\n  \"version\": 1\n}\n",
        "an all-default config serializes to just the version"
    );

    // A section given as `{}` equals the section default.
    let from_braces: Config = serde_json::from_value(json!({
        "version": 1, "settings": {}, "http": {}, "auth": {}, "logging": {}, "epg": {}
    }))
    .unwrap();
    assert_eq!(from_braces, Config::default());
}

#[test]
fn clone_and_equality_support_diffing() {
    let a = load_file(example("full.json")).unwrap().config;
    let mut b = a.clone();
    assert_eq!(a, b);
    b.streams[1].name = Some("Other".to_owned());
    assert_ne!(a, b);
}

#[test]
fn hls_variants_parse() {
    let mut c = base();
    for (variant, ok) in [
        (json!("highest"), true),
        (json!("lowest"), true),
        (json!({ "max_bandwidth": 2_000_000 }), true),
        (json!({ "index": 1 }), true),
        (json!("middle"), false),
        (json!({ "index": 1, "max_bandwidth": 5 }), false),
    ] {
        c["streams"][0]["inputs"] = json!([{ "id": "h", "type": "hls", "url": "https://x.example/a.m3u8", "variant": variant }]);
        assert_eq!(gammity_config::parse_value(&c).is_ok(), ok, "{variant}");
    }
    c["streams"][0]["inputs"] = json!([{ "id": "h", "type": "hls", "url": "https://x.example/a.m3u8", "variant": { "index": 2 } }]);
    assert_valid(&c);
}

#[test]
fn epg_defaults_resolve() {
    let mut c = base();
    c["epg"] = json!({
        "sources": [{ "id": "nl", "url": "https://epg.example.net/nl.xml" }],
        "defaults": { "language": "nld", "schedule_days": 5 }
    });
    c["streams"][0]["epg"] = json!({ "source": "nl", "channel": "x", "schedule_days": 2 });
    let config = load_str(&c.to_string()).unwrap().config;
    let resolved = config.streams[0]
        .epg
        .as_ref()
        .unwrap()
        .resolve(&config.epg.defaults);
    assert_eq!(resolved.language, "nld");
    assert_eq!(resolved.schedule_days, 2);
    assert!(resolved.present_following);
    assert_eq!(resolved.max_bitrate_kbps, 100);
}

#[test]
fn output_http_path_defaults() {
    let config = load_file(example("full.json")).unwrap().config;
    let stream = &config.streams[0];
    let paths: Vec<Option<String>> = stream
        .outputs
        .iter()
        .map(|o| o.http_path(&stream.id))
        .collect();
    assert_eq!(
        paths,
        vec![
            None,
            Some("/play/npo1".to_owned()),
            Some("/hls/npo1".to_owned()),
            Some("/dash/npo1".to_owned()),
            None,
            Some("/preview/npo1.jpg".to_owned()),
        ]
    );
}
