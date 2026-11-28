//! Astra-style URL options through the real loader: the typed model gets the values, the
//! findings reach `Loaded::warnings`, and errors stop the load.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::model::{Input, RtpMode, SrtMode};
use gammity_config::{ConfigError, load_value};
use serde_json::{Value, json};
use support::base;

fn with_input(input: Value) -> Value {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([input]);
    c
}

#[test]
fn http_url_options_reach_the_typed_input() {
    let c = with_input(json!({
        "id": "i", "type": "http",
        "url": "http://host.example/live.ts#ua=VLC/3.0&timeout=10&no_reload"
    }));
    let loaded = load_value(&c).unwrap();
    let Input::Http(http) = &loaded.config.streams[0].inputs[0] else {
        panic!("not an http input");
    };
    assert_eq!(http.url, "http://host.example/live.ts");
    assert_eq!(http.user_agent.as_deref(), Some("VLC/3.0"));
    assert_eq!(http.timeout_s, Some(10));
    // no_reload is accepted but explained.
    assert!(
        loaded
            .warnings
            .iter()
            .any(|w| w.message.contains("no_reload") && w.path == "streams[0].inputs[0].url"),
        "{:?}",
        loaded.warnings
    );
}

#[test]
fn srt_url_becomes_a_caller_with_a_secret_passphrase() {
    let c = with_input(json!({
        "id": "i", "type": "srt",
        "url": "srt://203.0.113.5:9000#passphrase=0123456789abc&latency=200&streamid=live%2Fa"
    }));
    let loaded = load_value(&c).unwrap();
    let Input::Srt(srt) = &loaded.config.streams[0].inputs[0] else {
        panic!("not an srt input");
    };
    assert_eq!(srt.mode, SrtMode::Caller);
    assert_eq!(srt.host.as_deref(), Some("203.0.113.5"));
    assert_eq!((srt.port, srt.latency_ms), (9000, 200));
    assert_eq!(srt.streamid.as_deref(), Some("live/a"));
    let pass = srt.passphrase.as_ref().unwrap();
    assert_eq!(pass.raw(), "0123456789abc");
    assert!(!format!("{srt:?}").contains("0123456789abc"));
}

#[test]
fn srt_listener_url() {
    let c = with_input(json!({ "id": "i", "type": "srt", "url": "srt://:9000#latency=80" }));
    let loaded = load_value(&c).unwrap();
    let Input::Srt(srt) = &loaded.config.streams[0].inputs[0] else {
        panic!("not an srt input");
    };
    assert_eq!(srt.mode, SrtMode::Listener);
    assert_eq!(
        (srt.host.clone(), srt.port, srt.latency_ms),
        (None, 9000, 80)
    );
}

#[test]
fn udp_url_options_reach_the_typed_input() {
    let c = with_input(json!({
        "id": "i", "type": "udp",
        "url": "udp://eth0@239.1.1.1:1234#src=10.0.0.1&renew=60&socket_size=2097152&rtp=1"
    }));
    let loaded = load_value(&c).unwrap();
    let Input::Udp(udp) = &loaded.config.streams[0].inputs[0] else {
        panic!("not a udp input");
    };
    assert_eq!(udp.interface.as_deref(), Some("eth0"));
    assert_eq!(udp.address.to_string(), "239.1.1.1");
    assert_eq!(udp.port, 1234);
    assert_eq!(
        udp.source.map(|s| s.to_string()).as_deref(),
        Some("10.0.0.1")
    );
    assert_eq!(udp.igmp_renew_s, Some(60));
    assert_eq!(udp.socket_buffer_kb, Some(2048));
    assert_eq!(udp.rtp, RtpMode::On);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn structured_fields_win_and_unknown_options_warn_with_the_path() {
    let c = with_input(json!({
        "id": "i", "type": "http", "url": "http://h/p#ua=FromUrl&weird=1",
        "user_agent": "FromField"
    }));
    let loaded = load_value(&c).unwrap();
    let Input::Http(http) = &loaded.config.streams[0].inputs[0] else {
        panic!("not an http input");
    };
    assert_eq!(http.user_agent.as_deref(), Some("FromField"));
    let texts: Vec<String> = loaded.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[0].starts_with("streams[0].inputs[0].url: ") && texts[0].contains("user_agent"));
    assert!(texts[1].contains("unknown option \"weird\""));
}

#[test]
fn a_bad_option_value_is_an_error_naming_the_path() {
    let c =
        with_input(json!({ "id": "i", "type": "udp", "url": "udp://239.1.1.1:1234#renew=often" }));
    let Err(ConfigError::Invalid(issues)) = load_value(&c) else {
        panic!("expected an invalid config");
    };
    let error = issues.iter().find(|i| i.is_error()).unwrap();
    assert_eq!(error.path, "streams[0].inputs[0].url");
    assert!(error.message.contains("renew"));
}

#[test]
fn the_json_schema_knows_the_url_shorthand() {
    let schema = gammity_config::json_schema();
    let text = serde_json::to_string(&schema).unwrap();
    assert!(text.contains("Astra-style options"));
}
