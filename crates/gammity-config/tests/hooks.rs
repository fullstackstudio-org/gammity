//! The hooks configuration (docs/hooks.md): parsing and round trip, every validation rule and
//! warning, redaction and restoring, the diff classification, the shared section and the
//! file-only script switch.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::diff::{Section, SectionAction, restart_required};
use gammity_config::model::{HookEndpoint, WebhookEvent};
use gammity_config::redact::{REDACTED, placeholders, redact, restore};
use gammity_config::shared::{Selector, check_sync};
use gammity_config::{StreamChange, diff, load_str};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors, warnings};

const SECRET: &str = "0123456789abcdef-long-enough-secret";

fn url_endpoint(kind: &str, id: &str) -> Value {
    json!({ "type": kind, "id": id, "url": "https://hooks.example.net/gammity" })
}

fn exec_endpoint(kind: &str, id: &str) -> Value {
    json!({ "type": kind, "id": id, "exec": { "file": "hook.py" } })
}

fn with_endpoints(endpoints: Vec<Value>) -> Value {
    let mut c = base();
    c["hooks"] = json!({ "endpoints": endpoints });
    c
}

fn with_endpoint(endpoint: Value) -> Value {
    with_endpoints(vec![endpoint])
}

fn scripts_on(mut c: Value) -> Value {
    c["settings"] = json!({ "hook_scripts": { "enabled": true } });
    c
}

/// `base()` with a `resolve` binding on its input, which becomes an `http` input.
fn with_binding(hook: &str, endpoints: Vec<Value>) -> Value {
    let mut c = with_endpoints(endpoints);
    c["streams"][0]["inputs"] = json!([{
        "id": "i", "type": "http", "url": "https://origin.example.net/live.ts",
        "resolve": { "hook": hook }
    }]);
    c
}

// ---- parsing and round trip -------------------------------------------------------------

#[test]
fn a_default_config_serialises_without_hooks_or_hook_scripts() {
    let config = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let written = serde_json::to_value(&config).unwrap();
    assert!(written.get("hooks").is_none());
    assert!(
        written
            .get("settings")
            .is_none_or(|s| s.get("hook_scripts").is_none())
    );
    assert!(config.hooks.endpoints.is_empty());
    assert!(!config.settings.hook_scripts.enabled);
    assert_eq!(config.settings.hook_scripts.dir, "/etc/gammity/hooks.d");
    // Spelling the defaults out changes nothing in the written form.
    let spelled = load_str(
        r#"{ "version": 1, "hooks": { "endpoints": [] },
             "settings": { "hook_scripts": { "enabled": false, "dir": "/etc/gammity/hooks.d" } } }"#,
    )
    .unwrap()
    .config;
    assert_eq!(spelled, config);
}

#[test]
fn the_example_file_parses_validates_and_round_trips() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hooks.json");
    let text = std::fs::read_to_string(path).unwrap();
    let loaded = load_str(&text).unwrap();
    let config = loaded.config;
    assert_eq!(config.hooks.endpoints.len(), 3);
    assert!(config.settings.hook_scripts.enabled);
    let issues = gammity_config::validate(&config);
    assert!(
        issues.iter().all(|i| !i.is_error()),
        "{}",
        support::render(&issues)
    );
    let again = load_str(&config.to_canonical_json()).unwrap().config;
    assert_eq!(again, config);
    let HookEndpoint::InputResolve(provider) = &config.hooks.endpoints[0] else {
        panic!("first endpoint is input_resolve");
    };
    assert_eq!(provider.max_concurrency, Some(8));
    assert_eq!(config.hooks.endpoints[0].max_concurrency(), 8);
    // A script endpoint without its own limit gets the script default.
    assert_eq!(config.hooks.endpoints[2].max_concurrency(), 2);
    assert!(config.hooks.endpoints[2].is_script());
}

#[test]
fn defaults_per_endpoint_type() {
    let config = load_str(
        r#"{ "version": 1, "hooks": { "endpoints": [
            { "type": "input_resolve", "id": "r", "url": "https://h.example.net/" },
            { "type": "config_validate", "id": "v", "url": "https://h.example.net/" },
            { "type": "epg_fetch", "id": "e", "url": "https://h.example.net/" } ] } }"#,
    )
    .unwrap()
    .config;
    let e = &config.hooks.endpoints;
    assert_eq!(e[0].timeout_ms(), 3000);
    assert_eq!(e[1].timeout_ms(), 3000);
    assert_eq!(e[2].timeout_ms(), 30_000);
    let HookEndpoint::InputResolve(r) = &e[0] else {
        panic!()
    };
    assert_eq!((r.cache_s, r.max_stale_s), (0, 300));
    assert!(r.enabled);
    assert!(r.allowed_hosts.is_empty());
    assert_eq!(e[0].hook_point(), "input.resolve");
    assert_eq!(e[1].hook_point(), "config.validate");
    assert_eq!(e[2].hook_point(), "epg.fetch");
    // Defaults are not written back.
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        written["hooks"]["endpoints"][0],
        json!({ "type": "input_resolve", "id": "r", "url": "https://h.example.net/" })
    );
}

#[test]
fn unknown_keys_and_types_do_not_parse() {
    for bad in [
        json!({ "type": "input_resolve", "id": "r", "url": "https://h.example.net/", "nope": 1 }),
        // `cache_s` belongs to input_resolve only.
        json!({ "type": "config_validate", "id": "r", "url": "https://h.example.net/", "cache_s": 1 }),
        json!({ "type": "epg_fetch", "id": "r", "url": "https://h.example.net/", "on_error": "deny" }),
        // A type of a later round does not exist yet.
        json!({ "type": "input_select", "id": "r", "url": "https://h.example.net/" }),
        json!({ "type": "input_resolve", "id": "r", "exec": { "file": "a.sh", "shell": true } }),
        json!({ "type": "input_resolve", "id": "r", "url": "https://h.example.net/", "on_error": "allow" }),
    ] {
        let c = with_endpoint(bad.clone());
        assert!(gammity_config::parse_value(&c).is_err(), "{bad}");
    }
    // `resolve` on an input kind that has no address does not exist.
    let mut c = base();
    c["streams"][0]["inputs"][0]["resolve"] = json!({ "hook": "x" });
    assert!(gammity_config::parse_value(&c).is_err());
}

// ---- validation: endpoints --------------------------------------------------------------

#[test]
fn endpoint_ids_must_be_valid_and_unique() {
    let c = with_endpoint(url_endpoint("input_resolve", "Bad Id"));
    assert_error(&c, "hooks.endpoints[0].id", "invalid id");
    let c = with_endpoints(vec![
        url_endpoint("input_resolve", "a"),
        url_endpoint("config_validate", "a"),
    ]);
    assert_error(
        &c,
        "hooks.endpoints[1].id",
        "also appears in hooks.endpoints[0]",
    );
    assert_valid(&with_endpoints(vec![
        url_endpoint("input_resolve", "a"),
        url_endpoint("config_validate", "b"),
    ]));
}

#[test]
fn exactly_one_of_url_and_exec() {
    let mut both = url_endpoint("input_resolve", "a");
    both["exec"] = json!({ "file": "a.sh" });
    assert_error(
        &scripts_on(with_endpoint(both)),
        "hooks.endpoints[0]",
        "not both",
    );
    assert_error(
        &with_endpoint(json!({ "type": "input_resolve", "id": "a" })),
        "hooks.endpoints[0]",
        "specify a url or an exec",
    );
}

#[test]
fn the_url_must_be_http_or_https() {
    for bad in [
        "ftp://h.example.net/x",
        "h.example.net/x",
        "https://",
        "http://a b/",
    ] {
        let mut e = url_endpoint("input_resolve", "a");
        e["url"] = json!(bad);
        assert_error(&with_endpoint(e), "hooks.endpoints[0].url", "http");
    }
}

#[test]
fn plain_http_to_another_host_is_a_warning_loopback_is_not() {
    let mut remote = url_endpoint("config_validate", "a");
    remote["url"] = json!("http://policy.example.net:9100/validate");
    assert_valid(&with_endpoint(remote.clone()));
    assert_warning(
        &with_endpoint(remote),
        "hooks.endpoints[0].url",
        "clear text",
    );
    for local in [
        "http://127.0.0.1:9100/validate",
        "http://localhost:9100/validate",
        "http://[::1]:9100/validate",
        "https://policy.example.net/validate",
    ] {
        let mut e = url_endpoint("config_validate", "a");
        e["url"] = json!(local);
        let w = warnings(&with_endpoint(e));
        assert!(
            w.iter().all(|i| !i.message.contains("clear text")),
            "{local}"
        );
    }
}

#[test]
fn script_endpoints_are_checked() {
    let on = |e: Value| scripts_on(with_endpoint(e));
    for file in ["dir/a.sh", "../a.sh", "", ".hidden", "a b.sh", "a\0b"] {
        let e = json!({ "type": "epg_fetch", "id": "a", "exec": { "file": file } });
        assert_error(&on(e), "hooks.endpoints[0].exec.file", "file name");
    }
    let e = json!({ "type": "epg_fetch", "id": "a", "exec": { "file": "a.sh", "args": vec!["x"; 33] } });
    assert_error(&on(e), "hooks.endpoints[0].exec.args", "at most 32");
    let e = json!({ "type": "epg_fetch", "id": "a",
        "exec": { "file": "a.sh", "args": ["x".repeat(1025)] } });
    assert_error(&on(e), "hooks.endpoints[0].exec.args[0]", "1024");
    for name in [
        "lower",
        "1ABC",
        "PATH",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "GAMMITY_HOOK_ID",
        "A-B",
        "BASH_ENV",
        "ENV",
        "IFS",
        "SHELLOPTS",
        "BASHOPTS",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "PYTHONHOME",
        "PERL5OPT",
        "PERL5LIB",
        "PERLLIB",
        "NODE_OPTIONS",
        "NODE_PATH",
        "RUBYOPT",
        "RUBYLIB",
        "GCONV_PATH",
        "JAVA_TOOL_OPTIONS",
        "LUA_INIT",
    ] {
        let e = json!({ "type": "epg_fetch", "id": "a",
            "exec": { "file": "a.sh", "env": { name: "v" } } });
        assert_error(
            &on(e),
            &format!("hooks.endpoints[0].exec.env.{name}"),
            "name",
        );
    }
    let env: serde_json::Map<String, Value> =
        (0..33).map(|n| (format!("VAR_{n}"), json!("v"))).collect();
    let e = json!({ "type": "epg_fetch", "id": "a", "exec": { "file": "a.sh", "env": env } });
    assert_error(&on(e), "hooks.endpoints[0].exec.env", "at most 32");
    // A good one is valid.
    let e = json!({ "type": "epg_fetch", "id": "a",
        "exec": { "file": "guide.py", "args": ["--days", "7"], "env": { "GUIDE_KEY": "k" } } });
    assert_valid(&on(e));
}

#[test]
fn secret_and_headers_are_errors_on_a_script_endpoint() {
    let mut e = exec_endpoint("epg_fetch", "a");
    e["secret"] = json!(SECRET);
    e["headers"] = json!({ "X-Api-Key": "k" });
    let c = scripts_on(with_endpoint(e));
    assert_error(&c, "hooks.endpoints[0].secret", "endpoint with a url");
    assert_error(&c, "hooks.endpoints[0].headers", "endpoint with a url");
}

#[test]
fn a_script_endpoint_warns_while_scripts_are_off() {
    let c = with_endpoint(exec_endpoint("epg_fetch", "a"));
    assert_valid(&c);
    assert_warning(&c, "hooks.endpoints[0].exec", "will not run");
    // Nothing to warn about with the switch on, or for a disabled endpoint.
    let on = scripts_on(with_endpoint(exec_endpoint("epg_fetch", "a")));
    assert!(
        warnings(&on)
            .iter()
            .all(|w| !w.message.contains("will not run"))
    );
    let mut off = exec_endpoint("epg_fetch", "a");
    off["enabled"] = json!(false);
    assert!(
        warnings(&with_endpoint(off))
            .iter()
            .all(|w| !w.message.contains("will not run"))
    );
}

#[test]
fn turning_scripts_on_is_an_insecure_warning_and_the_dir_must_be_absolute() {
    let c = scripts_on(base());
    assert_valid(&c);
    assert_warning(&c, "settings.hook_scripts.enabled", "insecure");
    assert!(
        warnings(&base())
            .iter()
            .all(|w| !w.path.contains("hook_scripts"))
    );
    let mut c = base();
    c["settings"] = json!({ "hook_scripts": { "dir": "hooks.d" } });
    assert_error(&c, "settings.hook_scripts.dir", "absolute path");
    let mut c = base();
    c["settings"] = json!({ "hook_scripts": { "enabled": true, "uid": 990, "gid": 990 } });
    assert_valid(&c);
    // A uid without a gid would keep gammity's group (root's, when it runs as root).
    let mut c = base();
    c["settings"] = json!({ "hook_scripts": { "enabled": true, "uid": 990 } });
    assert_error(&c, "settings.hook_scripts.gid", "required with uid");
    let mut c = base();
    c["settings"] = json!({ "hook_scripts": { "enabled": true, "gid": 990 } });
    assert_valid(&c);
}

#[test]
fn limits_per_endpoint_type() {
    for (kind, bad_low, bad_high, ok) in [
        ("input_resolve", 99, 30_001, 30_000),
        ("config_validate", 99, 10_001, 10_000),
        ("epg_fetch", 999, 300_001, 300_000),
    ] {
        for bad in [bad_low, bad_high] {
            let mut e = url_endpoint(kind, "a");
            e["timeout_ms"] = json!(bad);
            assert_error(
                &with_endpoint(e),
                "hooks.endpoints[0].timeout_ms",
                "between",
            );
        }
        let mut e = url_endpoint(kind, "a");
        e["timeout_ms"] = json!(ok);
        assert_valid(&with_endpoint(e));
    }
    let mut e = url_endpoint("input_resolve", "a");
    e["max_concurrency"] = json!(257);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].max_concurrency",
        "between 1 and 256",
    );
    let mut e = url_endpoint("input_resolve", "a");
    e["max_concurrency"] = json!(0);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].max_concurrency",
        "between 1 and 256",
    );
    let mut e = exec_endpoint("input_resolve", "a");
    e["max_concurrency"] = json!(17);
    assert_error(
        &scripts_on(with_endpoint(e)),
        "hooks.endpoints[0].max_concurrency",
        "between 1 and 16",
    );
    let mut e = exec_endpoint("input_resolve", "a");
    e["max_concurrency"] = json!(16);
    assert_valid(&scripts_on(with_endpoint(e)));
    let mut e = url_endpoint("input_resolve", "a");
    e["cache_s"] = json!(86_401);
    e["max_stale_s"] = json!(86_401);
    let c = with_endpoint(e);
    assert_error(&c, "hooks.endpoints[0].cache_s", "between");
    assert_error(&c, "hooks.endpoints[0].max_stale_s", "between");
}

#[test]
fn allowed_hosts_must_be_hosts_patterns_or_addresses() {
    let mut e = url_endpoint("input_resolve", "a");
    e["allowed_hosts"] = json!([
        "edge.example.net",
        "*.cdn.example.net",
        "203.0.113.7",
        "2001:db8::1"
    ]);
    assert_valid(&with_endpoint(e));
    for bad in [
        "",
        "*",
        "*.",
        "a/b",
        "http://x.example.net",
        "*.*.example.net",
        "bad host",
        "-x.net",
    ] {
        let mut e = url_endpoint("input_resolve", "a");
        e["allowed_hosts"] = json!([bad]);
        assert_error(
            &with_endpoint(e),
            "hooks.endpoints[0].allowed_hosts[0]",
            "host name",
        );
    }
}

#[test]
fn deny_on_a_validator_warns_about_the_lock_out() {
    let mut e = url_endpoint("config_validate", "a");
    e["on_error"] = json!("deny");
    let c = with_endpoint(e);
    assert_valid(&c);
    assert_warning(&c, "hooks.endpoints[0].on_error", "no change can be saved");
    assert!(
        warnings(&with_endpoint(url_endpoint("config_validate", "a")))
            .iter()
            .all(|w| !w.path.ends_with("on_error"))
    );
}

#[test]
fn a_short_signing_secret_warns_a_reference_does_not() {
    let mut e = url_endpoint("input_resolve", "a");
    e["secret"] = json!("short");
    assert_warning(
        &with_endpoint(e),
        "hooks.endpoints[0].secret",
        "shorter than 16",
    );
    let mut e = url_endpoint("input_resolve", "a");
    e["secret"] = json!(SECRET);
    assert!(
        warnings(&with_endpoint(e))
            .iter()
            .all(|w| !w.path.ends_with(".secret"))
    );
    let mut e = url_endpoint("input_resolve", "a");
    e["secret"] = json!("${env:GAMMITY_TEST_HOOK_SECRET_THAT_IS_NOT_SET}");
    let w = warnings(&with_endpoint(e));
    assert!(w.iter().any(|w| w.message.contains("is not set")));
    assert!(w.iter().all(|w| !w.message.contains("shorter")));
    let mut e = url_endpoint("input_resolve", "a");
    e["secret"] = json!("bad ${ref");
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].secret",
        "invalid reference",
    );
    let mut e = url_endpoint("input_resolve", "a");
    e["headers"] = json!({ "bad name": "v" });
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].headers.bad name",
        "header name",
    );
}

// ---- validation: references --------------------------------------------------------------

#[test]
fn resolve_must_name_an_input_resolve_endpoint() {
    let ok = with_binding("p", vec![url_endpoint("input_resolve", "p")]);
    assert_valid(&ok);
    let unknown = with_binding("nope", vec![url_endpoint("input_resolve", "p")]);
    assert_error(&unknown, "streams[0].inputs[0].resolve.hook", "\"nope\"");
    let none = with_binding("nope", vec![]);
    assert_error(
        &none,
        "streams[0].inputs[0].resolve.hook",
        "none is defined yet",
    );
    let wrong = with_binding("v", vec![url_endpoint("config_validate", "v")]);
    assert_error(
        &wrong,
        "streams[0].inputs[0].resolve.hook",
        "not an input_resolve hook endpoint",
    );
}

#[test]
fn resolve_on_a_disabled_endpoint_warns() {
    let mut e = url_endpoint("input_resolve", "p");
    e["enabled"] = json!(false);
    let c = with_binding("p", vec![e]);
    assert_valid(&c);
    assert_warning(
        &c,
        "streams[0].inputs[0].resolve.hook",
        "configured address is used",
    );
}

#[test]
fn resolve_params_are_limited() {
    let mut c = with_binding("p", vec![url_endpoint("input_resolve", "p")]);
    let many: serde_json::Map<String, Value> =
        (0..17).map(|n| (format!("k{n}"), json!("v"))).collect();
    c["streams"][0]["inputs"][0]["resolve"]["params"] = json!(many);
    assert_error(&c, "streams[0].inputs[0].resolve.params", "at most 16");
    let mut c = with_binding("p", vec![url_endpoint("input_resolve", "p")]);
    c["streams"][0]["inputs"][0]["resolve"]["params"] = json!({ "channel": "x".repeat(257) });
    assert_error(&c, "streams[0].inputs[0].resolve.params.channel", "256");
    let mut c = with_binding("p", vec![url_endpoint("input_resolve", "p")]);
    c["streams"][0]["inputs"][0]["resolve"]["params"] = json!({ "channel": "x".repeat(256) });
    assert_valid(&c);
}

#[test]
fn resolve_works_on_every_caller_input_and_not_on_listeners() {
    let endpoints = vec![url_endpoint("input_resolve", "p")];
    let inputs = [
        json!({ "id": "i", "type": "hls", "url": "https://o.example.net/a.m3u8" }),
        json!({ "id": "i", "type": "rtsp", "url": "rtsp://cam.example.net/a" }),
        json!({ "id": "i", "type": "rtmp", "mode": "caller", "url": "rtmp://o.example.net/app/name" }),
        json!({ "id": "i", "type": "srt", "mode": "caller", "host": "o.example.net", "port": 9000 }),
    ];
    for mut input in inputs {
        input["resolve"] = json!({ "hook": "p", "params": { "channel": "news" } });
        let mut c = with_endpoints(endpoints.clone());
        c["streams"][0]["inputs"] = json!([input.clone()]);
        assert_valid(&c);
        assert!(errors(&c).is_empty(), "{input}");
    }
    let mut c = with_endpoints(endpoints);
    c["streams"][0]["inputs"] = json!([{
        "id": "i", "type": "srt", "mode": "listener", "port": 9000,
        "resolve": { "hook": "p" }
    }]);
    assert_error(&c, "streams[0].inputs[0].resolve", "caller mode");
    c["streams"][0]["inputs"] = json!([{
        "id": "i", "type": "rtmp", "mode": "listener", "resolve": { "hook": "p" }
    }]);
    assert_error(&c, "streams[0].inputs[0].resolve", "caller mode");
}

#[test]
fn resolve_is_refused_on_a_bonded_srt_input() {
    let mut c = with_endpoints(vec![url_endpoint("input_resolve", "p")]);
    c["streams"][0]["inputs"] = json!([{
        "id": "i", "type": "srt", "mode": "caller", "bonding": "backup",
        "paths": [{ "host": "a.example.net", "port": 9000 }, { "host": "b.example.net", "port": 9000 }],
        "resolve": { "hook": "p" }
    }]);
    assert_error(&c, "streams[0].inputs[0].resolve", "bonded SRT input");
}

fn with_hook_source(source: Value, endpoints: Vec<Value>) -> Value {
    let mut c = with_endpoints(endpoints);
    c["epg"] = json!({ "sources": [source] });
    c
}

#[test]
fn an_epg_hook_source_names_an_epg_fetch_endpoint() {
    let ok = with_hook_source(
        json!({ "id": "g", "type": "hook", "hook": "guide", "refresh_s": 3600,
                "params": { "region": "nl" } }),
        vec![url_endpoint("epg_fetch", "guide")],
    );
    assert_valid(&ok);
    assert!(warnings(&ok).iter().all(|w| !w.path.starts_with("epg")));
    let missing = with_hook_source(json!({ "id": "g", "type": "hook" }), vec![]);
    assert_error(&missing, "epg.sources[0].hook", "is required");
    let unknown = with_hook_source(
        json!({ "id": "g", "type": "hook", "hook": "nope" }),
        vec![url_endpoint("epg_fetch", "guide")],
    );
    assert_error(&unknown, "epg.sources[0].hook", "\"nope\"");
    let wrong = with_hook_source(
        json!({ "id": "g", "type": "hook", "hook": "r" }),
        vec![url_endpoint("input_resolve", "r")],
    );
    assert_error(
        &wrong,
        "epg.sources[0].hook",
        "not an epg_fetch hook endpoint",
    );
    let mut off = url_endpoint("epg_fetch", "guide");
    off["enabled"] = json!(false);
    let disabled = with_hook_source(
        json!({ "id": "g", "type": "hook", "hook": "guide" }),
        vec![off],
    );
    assert_warning(&disabled, "epg.sources[0].hook", "stays empty");
}

#[test]
fn an_epg_hook_source_rejects_the_keys_of_other_types() {
    let endpoints = vec![url_endpoint("epg_fetch", "guide")];
    for (key, value) in [
        ("url", json!("https://epg.example.net/x.xml")),
        ("path", json!("/x.xml")),
        ("timezone", json!("Europe/Amsterdam")),
        ("stream", json!("a")),
        ("days", json!(3)),
        ("tables", json!("both")),
    ] {
        let mut s = json!({ "id": "g", "type": "hook", "hook": "guide" });
        s[key] = value;
        assert_error(
            &with_hook_source(s, endpoints.clone()),
            &format!("epg.sources[0].{key}"),
            "only valid for sources of type",
        );
    }
    let s = json!({ "id": "g", "type": "hook", "hook": "guide", "refresh_s": 30 });
    assert_error(
        &with_hook_source(s, endpoints.clone()),
        "epg.sources[0].refresh_s",
        "at least 60",
    );
    // The keys of a hook source are errors on the other types.
    for kind in ["xmltv", "eit"] {
        let mut s = json!({ "id": "g", "type": kind, "hook": "guide", "params": { "a": "b" } });
        if kind == "xmltv" {
            s["url"] = json!("https://epg.example.net/x.xml");
        } else {
            s["stream"] = json!("a");
        }
        let c = with_hook_source(s, endpoints.clone());
        assert_error(
            &c,
            "epg.sources[0].hook",
            "only valid for sources of type \"hook\"",
        );
        assert_error(
            &c,
            "epg.sources[0].params",
            "only valid for sources of type \"hook\"",
        );
    }
}

// ---- webhook exporter, access backend and events -----------------------------------------

#[test]
fn the_webhook_and_the_http_backend_take_a_secret() {
    let mut c = base();
    c["monitoring"] = json!({ "exporters": [{
        "type": "webhook", "id": "w", "url": "https://alerts.example.net/x", "secret": SECRET }] });
    c["auth"] = json!({ "backends": [{
        "type": "http", "id": "b", "url": "https://auth.example.net/x", "secret": SECRET }] });
    assert_valid(&c);
    let config = gammity_config::parse_value(&c).unwrap();
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written["monitoring"]["exporters"][0]["secret"], SECRET);
    assert_eq!(written["auth"]["backends"][0]["secret"], SECRET);
    let mut redacted = written;
    redact(&mut redacted);
    assert_eq!(redacted["monitoring"]["exporters"][0]["secret"], REDACTED);
    assert_eq!(redacted["auth"]["backends"][0]["secret"], REDACTED);
}

#[test]
fn the_new_alert_events() {
    assert_eq!(WebhookEvent::HookFailing.as_str(), "hook_failing");
    assert_eq!(WebhookEvent::HookRecovered.as_str(), "hook_recovered");
    assert_eq!(WebhookEvent::ConfigChanged.as_str(), "config_changed");
    for e in [
        WebhookEvent::HookFailing,
        WebhookEvent::HookRecovered,
        WebhookEvent::ConfigChanged,
    ] {
        assert!(WebhookEvent::ALL.contains(&e));
        let text = serde_json::to_value(e).unwrap();
        assert_eq!(text, e.as_str());
    }
    // On by default: the two hook events; opt-in: the config change.
    assert!(!WebhookEvent::HookFailing.opt_in());
    assert!(!WebhookEvent::HookRecovered.opt_in());
    assert!(WebhookEvent::ConfigChanged.opt_in());
    let config = load_str(
        r#"{ "version": 1, "monitoring": { "exporters": [
            { "type": "webhook", "id": "all", "url": "https://a.example.net/" },
            { "type": "webhook", "id": "some", "url": "https://a.example.net/",
              "events": ["config_changed"] } ] } }"#,
    )
    .unwrap()
    .config;
    let routing = |i: usize| config.monitoring.exporters[i].alerts().unwrap();
    assert!(routing(0).wants(WebhookEvent::HookFailing));
    assert!(routing(0).wants(WebhookEvent::HookRecovered));
    assert!(!routing(0).wants(WebhookEvent::ConfigChanged));
    assert!(routing(1).wants(WebhookEvent::ConfigChanged));
    assert!(!routing(1).wants(WebhookEvent::HookFailing));
}

// ---- redaction ----------------------------------------------------------------------------

fn redaction_sample() -> Value {
    json!({
        "hooks": { "endpoints": [
            { "type": "input_resolve", "id": "p",
              "url": "https://user:pw@hooks.example.net/resolve?token=abc&x=1",
              "secret": SECRET, "headers": { "X-Api-Key": "k-1", "Authorization": "${env:AUTH}" },
              "allowed_hosts": ["*.cdn.example.net"] },
            { "type": "epg_fetch", "id": "g",
              "exec": { "file": "guide.py", "args": ["--days", "7"],
                        "env": { "GUIDE_KEY": "gk-1", "OTHER": "${env:OTHER}" } } }
        ] },
        "streams": [{ "id": "a", "inputs": [{ "id": "i", "type": "http",
            "url": "https://o.example.net/live.ts",
            "resolve": { "hook": "p", "params": { "channel": "news", "token": "visible", "key": "also-visible" } } }] }]
    })
}

#[test]
fn redaction_covers_secrets_headers_exec_env_and_url_credentials() {
    let mut v = redaction_sample();
    redact(&mut v);
    let p = &v["hooks"]["endpoints"][0];
    assert_eq!(p["secret"], REDACTED);
    assert_eq!(p["headers"]["X-Api-Key"], REDACTED);
    // A reference to the environment is not a secret.
    assert_eq!(p["headers"]["Authorization"], "${env:AUTH}");
    assert_eq!(
        p["url"],
        "https://***@hooks.example.net/resolve?token=***&x=***"
    );
    assert_eq!(p["allowed_hosts"][0], "*.cdn.example.net");
    let g = &v["hooks"]["endpoints"][1]["exec"];
    assert_eq!(g["env"]["GUIDE_KEY"], REDACTED);
    assert_eq!(g["env"]["OTHER"], "${env:OTHER}");
    assert_eq!(g["file"], "guide.py");
    assert_eq!(g["args"], json!(["--days", "7"]));
    // The params of a binding stay visible, also a param that is called like a secret.
    let params = &v["streams"][0]["inputs"][0]["resolve"]["params"];
    assert_eq!(params["channel"], "news");
    assert_eq!(params["token"], "visible");
    assert_eq!(params["key"], "also-visible");
    // Nothing of the original secrets is left anywhere in the text.
    let text = v.to_string();
    for secret in [SECRET, "k-1", "gk-1", "user:pw"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

#[test]
fn a_redacted_hooks_section_is_restored_from_the_running_config() {
    let current = redaction_sample();
    let mut incoming = current.clone();
    redact(&mut incoming);
    assert!(!placeholders(&incoming).is_empty());
    let issues = restore(&mut incoming, &current, "");
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(incoming, current);
    // A new exec env variable with the placeholder has nothing to be restored from.
    let mut incoming = current.clone();
    redact(&mut incoming);
    incoming["hooks"]["endpoints"][1]["exec"]["env"]["NEW_ONE"] = json!(REDACTED);
    let issues = restore(&mut incoming, &current, "");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, "hooks.endpoints[1].exec.env.NEW_ONE");
    // Placeholders in `exec.env` are found like any other.
    assert_eq!(
        placeholders(&incoming),
        vec!["hooks.endpoints[1].exec.env.NEW_ONE"]
    );
    // An endpoint with another id does not inherit the secrets of a stored one.
    let mut incoming = current.clone();
    redact(&mut incoming);
    incoming["hooks"]["endpoints"][0]["id"] = json!("other");
    let issues = restore(&mut incoming, &current, "");
    assert!(issues.iter().any(|i| i.path == "hooks.endpoints[0].secret"));
}

// ---- diff ---------------------------------------------------------------------------------

fn parsed(c: &Value) -> gammity_config::Config {
    gammity_config::parse_value(c).unwrap()
}

#[test]
fn a_changed_endpoint_is_applied_live_and_restarts_no_stream() {
    let a = with_binding("p", vec![url_endpoint("input_resolve", "p")]);
    let mut b = a.clone();
    b["hooks"]["endpoints"][0]["url"] = json!("https://hooks2.example.net/resolve");
    b["hooks"]["endpoints"][0]["cache_s"] = json!(60);
    let d = diff(&parsed(&a), &parsed(&b));
    assert_eq!(d.sections.len(), 1);
    assert_eq!(d.sections[0].section, Section::Hooks);
    assert_eq!(d.sections[0].action, SectionAction::Live);
    assert_eq!(d.sections[0].fields, vec!["hooks"]);
    assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
    assert!(diff(&parsed(&a), &parsed(&a)).is_empty());
    assert_eq!(Section::Hooks.as_str(), "hooks");
}

#[test]
fn a_changed_resolve_binding_is_an_ordinary_input_change() {
    let a = with_binding("p", vec![url_endpoint("input_resolve", "p")]);
    let mut b = a.clone();
    b["streams"][0]["inputs"][0]["resolve"]["params"] = json!({ "channel": "news-hd" });
    let d = diff(&parsed(&a), &parsed(&b));
    // The only input of the stream changes: the stream restarts, and the hooks section is
    // untouched.
    assert_eq!(d.stream("a"), Some(StreamChange::Restart));
    assert!(d.sections.is_empty());
    // Removing the binding is the same.
    let mut c = a.clone();
    c["streams"][0]["inputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("resolve");
    assert_eq!(
        diff(&parsed(&a), &parsed(&c)).stream("a"),
        Some(StreamChange::Restart)
    );
}

#[test]
fn the_script_switch_needs_a_process_restart() {
    let a = parsed(&base());
    let b = parsed(&scripts_on(base()));
    let d = diff(&a, &b);
    assert_eq!(d.sections.len(), 1);
    assert_eq!(d.sections[0].section, Section::Settings);
    assert_eq!(d.sections[0].action, SectionAction::ProcessRestartRequired);
    assert_eq!(d.sections[0].fields, vec!["settings.hook_scripts"]);
    assert_eq!(
        restart_required(&a.settings, &b.settings),
        vec!["settings.hook_scripts"]
    );
    // The directory and the identity count too.
    let mut c = base();
    c["settings"] = json!({ "hook_scripts": { "dir": "/srv/hooks", "uid": 5, "gid": 5 } });
    assert_eq!(
        restart_required(&a.settings, &parsed(&c).settings),
        vec!["settings.hook_scripts"]
    );
    assert!(restart_required(&b.settings, &b.settings).is_empty());
}

// ---- the shared section --------------------------------------------------------------------

#[test]
fn hooks_can_be_shared_but_the_script_switch_never() {
    assert_eq!(
        Selector::parse("hooks").unwrap(),
        vec![Selector::Section("hooks")]
    );
    assert_eq!(
        Selector::parse("hooks:none").unwrap(),
        vec![Selector::None("hooks")]
    );
    let e = Selector::parse("settings.hook_scripts").unwrap_err();
    assert!(e.contains("always local"), "{e}");
    // "defaults" never reaches the switch.
    let defaults = Selector::parse("defaults").unwrap();
    assert!(!defaults.contains(&Selector::Part("settings", "hook_scripts".to_owned())));
    // A cluster that tries to share it is a configuration error.
    let sync = gammity_config::model::ClusterSync {
        share: vec!["settings.hook_scripts".to_owned()],
        exclude: Vec::new(),
        own: Vec::new(),
    };
    let problems = check_sync(&sync);
    assert!(
        problems.iter().any(|p| p.contains("always local")),
        "{problems:?}"
    );
    let sync = gammity_config::model::ClusterSync {
        share: vec!["hooks".to_owned()],
        exclude: Vec::new(),
        own: Vec::new(),
    };
    assert!(check_sync(&sync).is_empty());
}

#[test]
fn a_shared_hooks_section_travels_whole_and_leaves_the_switch_alone() {
    use gammity_config::shared::{Part, Piece, extract_piece, overlay_piece};
    let piece = Piece {
        scope: "*".to_owned(),
        section: "hooks",
        part: Part::Whole { except: Vec::new() },
        narrow: None,
        local_fields: Vec::new(),
    };
    let controller = serde_json::to_value(parsed(&with_endpoints(vec![
        url_endpoint("input_resolve", "p"),
        exec_endpoint("epg_fetch", "g"),
    ])))
    .unwrap();
    let shared = extract_piece(&controller, &piece);
    assert_eq!(shared["endpoints"].as_array().unwrap().len(), 2);
    // A node with its own switch keeps it when the hooks section arrives.
    let mut node = serde_json::to_value(parsed(&scripts_on(base()))).unwrap();
    overlay_piece(&mut node, &piece, &shared).unwrap();
    assert_eq!(node["hooks"], shared);
    assert_eq!(node["settings"]["hook_scripts"]["enabled"], true);
    let merged = parsed(&node);
    assert!(merged.settings.hook_scripts.enabled);
    assert_eq!(merged.hooks.endpoints.len(), 2);
    // A node without the switch gets the endpoints but they stay inert (a warning says so).
    let mut node = serde_json::to_value(parsed(&base())).unwrap();
    overlay_piece(&mut node, &piece, &shared).unwrap();
    let merged = parsed(&node);
    assert!(!merged.settings.hook_scripts.enabled);
    assert_warning(&node, "hooks.endpoints[1].exec", "will not run");
}
