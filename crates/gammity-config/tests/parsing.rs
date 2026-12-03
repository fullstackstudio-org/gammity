//! Loading: syntax errors, unknown keys and type errors must name the offending path.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::{ConfigError, load_str, parse_value};
use serde_json::{Value, json};
use support::base;

fn parse_error(config: &Value) -> (String, String) {
    match parse_value(config) {
        Err(ConfigError::Parse(issue)) => (issue.path, issue.message),
        other => panic!("expected a parse error, got {other:?}"),
    }
}

#[test]
fn unknown_top_level_key() {
    let mut c = base();
    c["strems"] = json!([]);
    let (path, message) = parse_error(&c);
    assert_eq!(path, "strems");
    assert!(message.contains("unknown key"), "{message}");
    assert!(
        message.contains("streams"),
        "lists the allowed keys: {message}"
    );
}

#[test]
fn unknown_key_in_a_nested_section() {
    let mut c = base();
    c["http"]["listeners"][0]["bnid"] = json!("x");
    assert_eq!(parse_error(&c).0, "http.listeners[0].bnid");

    let mut c = base();
    c["streams"][0]["processing"] = json!({ "psi": { "tdtt": "pass" } });
    assert_eq!(parse_error(&c).0, "streams[0].processing.psi.tdtt");
}

#[test]
fn unknown_key_inside_a_tagged_input_or_output() {
    let mut c = base();
    c["streams"][0]["inputs"][0]["prot"] = json!(1);
    assert_eq!(parse_error(&c).0, "streams[0].inputs[0].prot");

    let mut c = base();
    c["streams"][0]["outputs"][0]["pth"] = json!("/x");
    assert_eq!(parse_error(&c).0, "streams[0].outputs[0].pth");
}

#[test]
fn key_of_another_type_is_unknown() {
    // `host` belongs to srt, not udp.
    let mut c = base();
    c["streams"][0]["inputs"][0]["host"] = json!("x");
    assert_eq!(parse_error(&c).0, "streams[0].inputs[0].host");
}

#[test]
fn wrong_value_type_reports_the_path() {
    let mut c = base();
    c["streams"][0]["inputs"][0]["port"] = json!("5000");
    let (path, message) = parse_error(&c);
    assert_eq!(path, "streams[0].inputs[0].port");
    assert!(message.contains("invalid type"), "{message}");

    let mut c = base();
    c["streams"][0]["outputs"][0]["max_clients"] = json!(-1);
    assert_eq!(parse_error(&c).0, "streams[0].outputs[0].max_clients");
}

#[test]
fn missing_required_key_reports_the_object() {
    let mut c = base();
    c["streams"][0]["inputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("address");
    let (path, message) = parse_error(&c);
    assert_eq!(path, "streams[0].inputs[0]");
    assert!(message.contains("\"address\" ontbreekt"), "{message}");

    let mut c = base();
    c.as_object_mut().unwrap().remove("version");
    let (path, message) = parse_error(&c);
    assert_eq!(path, "");
    assert!(message.contains("\"version\" ontbreekt"), "{message}");
}

#[test]
fn unknown_type_value() {
    let mut c = base();
    c["streams"][0]["inputs"][0]["type"] = json!("ndi");
    let (path, message) = parse_error(&c);
    assert_eq!(path, "streams[0].inputs[0].type");
    assert!(message.contains("ndi"), "{message}");
}

#[test]
fn compound_pid_selectors_parse_and_explain_mistakes() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({
        "pid_map": [
            { "from": "audio:aac:nl", "to": 600 },
            { "from": "video#0", "to": 601 },
            { "from": 256, "to": 602 }
        ],
        "drop_pids": ["audio:mp2a:deu"]
    });
    let loaded = load_str(&c.to_string()).expect("valid config").config;
    let p = &loaded.streams[0].processing;
    let from: Vec<String> = p.pid_map.iter().map(|e| e.from.to_string()).collect();
    assert_eq!(from, ["audio:aac:nld", "video#0", "256"]);
    assert_eq!(p.drop_pids[0].to_string(), "audio:mp2:deu");

    for (sel, why) in [
        ("audio:aac:mp2", "two codecs"),
        ("video:aac", "aac belongs to audio, not video"),
        ("audio#one", "counted from 0"),
        ("audio:zz", "three-letter ISO 639-2"),
        ("sound", "unknown kind"),
    ] {
        let mut c = base();
        c["streams"][0]["processing"] = json!({ "pid_map": [{ "from": sel, "to": 600 }] });
        let (path, message) = parse_error(&c);
        assert_eq!(path, "streams[0].processing.pid_map[0].from", "{sel}");
        assert!(message.contains(why), "{sel}: {message}");
    }
}

#[test]
fn pid_selector_fallbacks_load_everywhere_and_explain_mistakes() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({
        "pid_map": [{ "from": "Audio:AAC:NL|audio:nld |  audio#0", "to": 600 }],
        "keep_pids": ["video#0", "audio:eng | audio#1"]
    });
    c["streams"][0]["outputs"] = json!([{
        "type": "http_ts", "id": "h",
        "filter": { "keep": ["video", "audio:aac:nld | audio#0"] }
    }]);
    let loaded = load_str(&c.to_string()).expect("valid config");
    let s = &loaded.config.streams[0];
    assert_eq!(
        s.processing.pid_map[0].from.to_string(),
        "audio:aac:nld | audio:nld | audio#0"
    );
    assert_eq!(s.processing.keep_pids[1].to_string(), "audio:eng | audio#1");
    let written = serde_json::to_value(&loaded.config).unwrap();
    assert_eq!(
        written["streams"][0]["outputs"][0]["filter"]["keep"][1],
        json!("audio:aac:nld | audio#0")
    );

    for (sel, why) in [
        ("audio:nld |", "alternative 2 is empty"),
        ("audio:nld | | audio#0", "alternative 2 is empty"),
        ("audio:nld | video:aac", "alternative 2"),
    ] {
        let mut c = base();
        c["streams"][0]["processing"] = json!({ "pid_map": [{ "from": sel, "to": 600 }] });
        let (path, message) = parse_error(&c);
        assert_eq!(path, "streams[0].processing.pid_map[0].from", "{sel}");
        assert!(message.contains(why), "{sel}: {message}");
    }
    // A filter follows the PMT: no PID numbers, not even as a fallback.
    let mut c = base();
    c["streams"][0]["outputs"] = json!([{
        "type": "http_ts", "id": "h", "filter": { "drop": ["audio:eng | 256"] }
    }]);
    let (path, message) = parse_error(&c);
    assert_eq!(path, "streams[0].outputs[0].filter.drop[0]");
    assert!(message.contains("fallback alternative"), "{message}");
}

#[test]
fn a_duplicate_fallback_alternative_is_a_warning() {
    let mut c = base();
    c["streams"][0]["processing"] = json!({
        "drop_pids": ["audio:nld | audio#0 | audio:nl"],
        "pid_map": [{ "from": "audio#0 | audio#0", "to": 600 }]
    });
    support::assert_warning(
        &c,
        "streams[0].processing.drop_pids[0]",
        "audio:nld is listed twice",
    );
    support::assert_warning(
        &c,
        "streams[0].processing.pid_map[0].from",
        "audio#0 is listed twice",
    );
    let mut c = base();
    c["streams"][0]["outputs"] = json!([{
        "type": "http_ts", "id": "h", "filter": { "drop": ["audio:eng | audio:eng"] }
    }]);
    support::assert_warning(&c, "streams[0].outputs[0].filter.drop[0]", "listed twice");
}

#[test]
fn bad_values_of_custom_types() {
    let mut c = base();
    c["http"]["trusted_proxies"] = json!(["10.0.0.0/33"]);
    assert_eq!(parse_error(&c).0, "http.trusted_proxies[0]");

    let mut c = base();
    c["streams"][0]["processing"] = json!({ "drop_pids": ["video", "audio:xx"] });
    assert_eq!(parse_error(&c).0, "streams[0].processing.drop_pids[1]");

    let mut c = base();
    c["streams"][0]["inputs"][0]["rtp"] = json!("maybe");
    assert_eq!(parse_error(&c).0, "streams[0].inputs[0].rtp");

    let mut c = base();
    c["http"]["listeners"][0]["bind"] = json!("not an address");
    assert_eq!(parse_error(&c).0, "http.listeners[0].bind");
}

#[test]
fn rtsp_input_fields() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([{ "id": "r", "type": "rtsp", "url": "rtsp://x.example/a" }]);
    let config = load_str(&c.to_string()).unwrap().config;
    let gammity_config::model::Input::Rtsp(i) = &config.streams[0].inputs[0] else {
        panic!("not an rtsp input");
    };
    assert_eq!(i.transport, gammity_config::model::RtspTransport::Tcp);
    assert_eq!(i.tracks, gammity_config::model::RtspTracks::All);
    assert_eq!(
        (i.connect_timeout_s, i.reconnect_delay_s, i.tls_verify),
        (5, 2, true)
    );

    let mut c = base();
    c["streams"][0]["inputs"] =
        json!([{ "id": "r", "type": "rtsp", "url": "rtsp://x.example/a", "transport": "quic" }]);
    assert_eq!(parse_error(&c).0, "streams[0].inputs[0].transport");
}

#[test]
fn syntax_errors_carry_line_and_column() {
    match load_str("{\n  \"version\": 1,\n  \"http\": }\n") {
        Err(ConfigError::Syntax { line, column, .. }) => {
            assert_eq!(line, 3);
            assert!(column > 1);
        }
        other => panic!("expected a syntax error, got {other:?}"),
    }
}

#[test]
fn load_str_reports_semantic_errors_with_warnings() {
    let text = serde_json::to_string(&{
        let mut c = base();
        c["http"]["listeners"] = json!([]);
        c["streams"][0]["id"] = json!("BAD");
        c
    })
    .unwrap();
    match load_str(&text) {
        Err(ConfigError::Invalid(issues)) => {
            assert!(
                issues
                    .iter()
                    .any(|i| i.is_error() && i.path == "streams[0].id")
            );
            assert!(
                issues
                    .iter()
                    .any(|i| !i.is_error() && i.path == "http.listeners")
            );
        }
        other => panic!("expected invalid, got {other:?}"),
    }
}

#[test]
fn load_str_returns_warnings_for_a_valid_config() {
    let mut c = base();
    c["http"]["listeners"] = json!([]);
    let loaded = load_str(&c.to_string()).unwrap();
    assert_eq!(loaded.warnings.len(), 1);
}

#[test]
fn missing_file_is_a_read_error() {
    let err = gammity_config::load_file("/nonexistent/gammity.json").unwrap_err();
    assert!(matches!(err, ConfigError::Read { .. }), "{err:?}");
}

#[test]
fn debug_output_never_contains_secrets() {
    let mut c = base();
    c["streams"][0]["inputs"] = json!([
        { "id": "s", "type": "srt", "mode": "caller", "host": "x.example", "port": 9000,
          "passphrase": "super-secret-passphrase" },
        { "id": "h", "type": "http", "url": "https://x.example/a",
          "headers": { "Authorization": "Bearer abc123token" } }
    ]);
    c["auth"] = json!({ "backends": [{ "type": "static", "id": "l",
        "tokens": [{ "token": "hmac-secret-value" }] }] });
    let config = parse_value(&c).unwrap();
    let debug = format!("{config:?}");
    for secret in [
        "super-secret-passphrase",
        "abc123token",
        "hmac-secret-value",
    ] {
        assert!(!debug.contains(secret), "{secret} leaked into Debug output");
    }
    assert!(debug.contains("Secret(***)"));
}
