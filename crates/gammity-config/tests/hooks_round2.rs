//! The configuration of hooks round 2 (docs/hooks-output-resolve.md, hooks-sessions.md,
//! hooks-source-discover.md): `output_resolve`, `session_events` and `source_discover`
//! endpoints, the `resolve` binding of push outputs, `provisioning` and the `provisioned`
//! marker. Parsing and round trip, every validation rule and warning, redaction per endpoint
//! type, the diff classification and the shared section.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::diff::{Section, SectionAction};
use gammity_config::model::{
    HookEndpoint, Output, ProvisionApply, ProvisionField, ProvisionOnMissing, ProvisioningSource,
    SessionHookEvent, WebhookEvent,
};
use gammity_config::redact::{REDACTED, placeholders, redact, restore};
use gammity_config::shared::Selector;
use gammity_config::{StreamChange, VersionSource, diff, load_str};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors, warnings};

const SECRET: &str = "0123456789abcdef-long-enough-secret";

fn url_endpoint(kind: &str, id: &str) -> Value {
    json!({ "type": kind, "id": id, "url": "https://hooks.example.net/gammity" })
}

fn with_endpoints(endpoints: Vec<Value>) -> Value {
    let mut c = base();
    c["hooks"] = json!({ "endpoints": endpoints });
    c
}

fn with_endpoint(endpoint: Value) -> Value {
    with_endpoints(vec![endpoint])
}

fn parsed(c: &Value) -> gammity_config::Config {
    gammity_config::parse_value(c).unwrap()
}

fn example(name: &str) -> gammity_config::Config {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name);
    let text = std::fs::read_to_string(path).unwrap();
    load_str(&text).unwrap().config
}

/// `base()` with one output replacing the stream's outputs, and the endpoints given.
fn with_output(output: Value, endpoints: Vec<Value>) -> Value {
    let mut c = with_endpoints(endpoints);
    c["streams"][0]["outputs"] = json!([output]);
    c
}

fn vault() -> Value {
    url_endpoint("output_resolve", "vault")
}

// ---- parsing, defaults and round trip ----------------------------------------------------

#[test]
fn a_config_without_the_new_keys_serialises_exactly_as_before() {
    let config = load_str(r#"{ "version": 1 }"#).unwrap().config;
    let written = serde_json::to_value(&config).unwrap();
    for key in ["hooks", "provisioning"] {
        assert!(written.get(key).is_none(), "{key} is written by default");
    }
    assert!(config.provisioning.sources.is_empty());
    // Spelling the defaults out changes nothing.
    let spelled = load_str(
        r#"{ "version": 1, "hooks": { "endpoints": [] }, "provisioning": { "sources": [] } }"#,
    )
    .unwrap()
    .config;
    assert_eq!(spelled, config);
    // A stream without a marker, and an output without a binding, write neither key.
    let mut c = base();
    c["streams"][0]["outputs"] = json!([
        { "id": "r", "type": "rtmp", "url": "rtmp://live.example.net/app" },
        { "id": "s", "type": "srt", "mode": "caller", "host": "203.0.113.5", "port": 9000 },
        { "id": "p", "type": "http_push", "url": "https://i.example.net/x.ts" },
        { "id": "h", "type": "hls", "push": { "url": "https://i.example.net/h/" } }
    ]);
    let written = serde_json::to_value(parsed(&c)).unwrap();
    let text = written.to_string();
    assert!(!text.contains("resolve"), "{text}");
    assert!(!text.contains("provisioned"), "{text}");
}

#[test]
fn the_round_one_variants_keep_their_json_shape() {
    let endpoints = vec![
        json!({ "type": "input_resolve", "id": "r", "url": "https://h.example.net/" }),
        json!({ "type": "config_validate", "id": "v", "url": "https://h.example.net/" }),
        json!({ "type": "epg_fetch", "id": "e", "url": "https://h.example.net/" }),
        json!({ "type": "input_resolve", "id": "full", "url": "https://h.example.net/",
                "secret": SECRET, "headers": { "X-Api-Key": "k" }, "timeout_ms": 5000,
                "max_concurrency": 4, "cache_s": 60, "max_stale_s": 10, "on_error": "configured",
                "allowed_hosts": ["a.example.net"] }),
    ];
    let config = parsed(&with_endpoints(endpoints.clone()));
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written["hooks"]["endpoints"], json!(endpoints));
    // The accessors still read every variant.
    let e = &config.hooks.endpoints;
    assert_eq!(e[0].kind(), "input_resolve");
    assert_eq!(e[1].hook_point(), "config.validate");
    assert_eq!(e[2].timeout_ms(), 30_000);
    assert_eq!(e[3].max_concurrency(), 4);
    assert_eq!(e[3].allowed_hosts(), ["a.example.net"]);
    assert!(e[1].allowed_hosts().is_empty());
}

#[test]
fn the_example_files_parse_validate_and_round_trip() {
    for name in ["hooks-outputs.json", "provisioning.json"] {
        let config = example(name);
        let issues = gammity_config::validate(&config);
        assert!(
            issues.iter().all(|i| !i.is_error()),
            "{name}: {}",
            support::render(&issues)
        );
        let again = load_str(&config.to_canonical_json()).unwrap().config;
        assert_eq!(again, config, "{name}");
    }
    let outputs = example("hooks-outputs.json");
    assert_eq!(outputs.hooks.endpoints.len(), 3);
    let stream = &outputs.streams[0];
    let bound: Vec<&str> = stream
        .outputs
        .iter()
        .filter(|o| o.resolve().is_some())
        .map(Output::id)
        .collect();
    assert_eq!(bound, ["platform", "contribution", "origin", "hls"]);
    let provisioning = example("provisioning.json");
    let ProvisioningSource::Discover(source) = &provisioning.provisioning.sources[0] else {
        panic!("a discover source")
    };
    assert_eq!(source.hook, "channels");
    assert_eq!(
        provisioning.streams[1].provisioned.as_ref().unwrap().key,
        "news-hd"
    );
}

#[test]
fn defaults_per_new_endpoint_type() {
    let config = load_str(
        r#"{ "version": 1, "hooks": { "endpoints": [
            { "type": "output_resolve", "id": "o", "url": "https://h.example.net/" },
            { "type": "session_events", "id": "s", "url": "https://h.example.net/" },
            { "type": "source_discover", "id": "d", "url": "https://h.example.net/" } ] } }"#,
    )
    .unwrap()
    .config;
    let e = &config.hooks.endpoints;
    assert_eq!(
        [e[0].kind(), e[1].kind(), e[2].kind()],
        ["output_resolve", "session_events", "source_discover"]
    );
    assert_eq!(
        [e[0].hook_point(), e[1].hook_point(), e[2].hook_point()],
        ["output.resolve", "session.events", "source.discover"]
    );
    assert_eq!(e[0].timeout_ms(), 3000);
    assert_eq!(e[1].timeout_ms(), 10_000);
    assert_eq!(e[2].timeout_ms(), 30_000);
    assert!(e.iter().all(HookEndpoint::enabled));
    assert_eq!(e[0].max_concurrency(), 8);
    // Delivery is ordered: one batch at a time, whatever the transport.
    assert_eq!(e[1].max_concurrency(), 1);
    assert_eq!(e[2].max_concurrency(), 8);
    assert_eq!(e[0].url(), Some("https://h.example.net/"));
    let HookEndpoint::OutputResolve(o) = &e[0] else {
        panic!()
    };
    assert_eq!((o.cache_s, o.max_stale_s), (0, 300));
    assert!(o.allowed_hosts.is_empty());
    let HookEndpoint::SessionEvents(s) = &e[1] else {
        panic!()
    };
    assert!(s.events.is_empty());
    assert_eq!(
        s.effective_events(),
        [SessionHookEvent::Start, SessionHookEvent::End]
    );
    assert_eq!(
        (s.update_s, s.batch_max, s.batch_ms, s.spool_mb, s.max_age_s),
        (0, 200, 1000, 64, 86_400)
    );
    assert!(s.streams.is_empty());
    // Defaults are not written back.
    let written = serde_json::to_value(&config).unwrap();
    for (i, (kind, id)) in [
        ("output_resolve", "o"),
        ("session_events", "s"),
        ("source_discover", "d"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            written["hooks"]["endpoints"][i],
            json!({ "type": kind, "id": id, "url": "https://h.example.net/" })
        );
    }
}

#[test]
fn session_events_resolve_to_the_delivered_set() {
    let events = |events: Value, update_s: u32| {
        let mut e = url_endpoint("session_events", "s");
        e["events"] = events;
        e["update_s"] = json!(update_s);
        let config = parsed(&with_endpoint(e));
        let HookEndpoint::SessionEvents(s) = &config.hooks.endpoints[0] else {
            panic!()
        };
        s.effective_events()
    };
    assert_eq!(
        events(json!(["end", "update", "start"]), 60),
        [
            SessionHookEvent::Start,
            SessionHookEvent::Update,
            SessionHookEvent::End
        ]
    );
    // Without `update_s` an update is never produced.
    assert_eq!(events(json!(["update", "end"]), 0), [SessionHookEvent::End]);
    assert_eq!(SessionHookEvent::Update.event_name(), "session.update");
}

#[test]
fn unknown_keys_and_types_do_not_parse() {
    for bad in [
        // Keys of another endpoint type.
        json!({ "type": "output_resolve", "id": "r", "url": "https://h.example.net/", "events": ["start"] }),
        json!({ "type": "session_events", "id": "r", "url": "https://h.example.net/", "cache_s": 1 }),
        json!({ "type": "session_events", "id": "r", "url": "https://h.example.net/", "on_error": "fail" }),
        json!({ "type": "source_discover", "id": "r", "url": "https://h.example.net/", "cache_s": 1 }),
        json!({ "type": "source_discover", "id": "r", "url": "https://h.example.net/", "batch_max": 1 }),
        json!({ "type": "session_events", "id": "r", "url": "https://h.example.net/", "events": ["begin"] }),
        json!({ "type": "output_resolve", "id": "r", "url": "https://h.example.net/", "nope": 1 }),
        // A type that does not exist.
        json!({ "type": "no_such_hook", "id": "r", "url": "https://h.example.net/" }),
    ] {
        let c = with_endpoint(bad.clone());
        assert!(gammity_config::parse_value(&c).is_err(), "{bad}");
    }
    // `resolve` on an output type that has no destination does not exist.
    let mut c = base();
    c["streams"][0]["outputs"][0]["resolve"] = json!({ "hook": "x" });
    assert!(gammity_config::parse_value(&c).is_err());
    // `resolve` takes a hook and params, nothing else.
    let c = with_output(
        json!({ "id": "p", "type": "http_push", "url": "https://i.example.net/x.ts",
                "resolve": { "hook": "vault", "ttl": 3 } }),
        vec![vault()],
    );
    assert!(gammity_config::parse_value(&c).is_err());
    // Provisioning: unknown source types, unknown keys and values.
    for bad in [
        json!({ "type": "no_such_source", "id": "m", "hook": "d" }),
        json!({ "type": "discover", "id": "m", "hook": "d", "template": "a", "nope": 1 }),
        json!({ "type": "discover", "id": "m", "hook": "d", "template": "a", "apply": "ask" }),
        json!({ "type": "discover", "id": "m", "hook": "d", "template": "a", "on_missing": "x" }),
        json!({ "type": "discover", "id": "m", "hook": "d", "template": "a", "fields": ["inputs", "outputs"] }),
        // `hook` and `template` are required.
        json!({ "type": "discover", "id": "m", "template": "a" }),
        json!({ "type": "discover", "id": "m", "hook": "d" }),
    ] {
        let mut c = base();
        c["provisioning"] = json!({ "sources": [bad] });
        assert!(gammity_config::parse_value(&c).is_err(), "{bad}");
    }
    let mut c = base();
    c["streams"][0]["provisioned"] = json!({ "source": "s", "key": "k", "extra": 1 });
    assert!(gammity_config::parse_value(&c).is_err());
}

// ---- validation: endpoints ---------------------------------------------------------------

#[test]
fn limits_per_new_endpoint_type() {
    for (kind, bad_low, bad_high, ok_low, ok_high) in [
        ("output_resolve", 99, 30_001, 100, 30_000),
        ("session_events", 999, 60_001, 1000, 60_000),
        ("source_discover", 999, 300_001, 1000, 300_000),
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
        for ok in [ok_low, ok_high] {
            let mut e = url_endpoint(kind, "a");
            e["timeout_ms"] = json!(ok);
            assert_valid(&with_endpoint(e));
        }
    }
    // `output_resolve` has the cache of `input_resolve`.
    let mut e = url_endpoint("output_resolve", "a");
    e["cache_s"] = json!(86_401);
    e["max_stale_s"] = json!(86_401);
    let c = with_endpoint(e);
    assert_error(&c, "hooks.endpoints[0].cache_s", "between");
    assert_error(&c, "hooks.endpoints[0].max_stale_s", "between");
    let mut e = url_endpoint("output_resolve", "a");
    e["cache_s"] = json!(86_400);
    e["max_stale_s"] = json!(0);
    assert_valid(&with_endpoint(e));
    for kind in ["output_resolve", "source_discover"] {
        let mut e = url_endpoint(kind, "a");
        e["max_concurrency"] = json!(257);
        assert_error(
            &with_endpoint(e),
            "hooks.endpoints[0].max_concurrency",
            "between 1 and 256",
        );
    }
}

#[test]
fn a_session_endpoint_has_its_own_ranges() {
    for (key, bad, ok) in [
        ("batch_max", vec![0, 1001], vec![1, 1000]),
        ("batch_ms", vec![99, 60_001], vec![100, 60_000]),
        ("spool_mb", vec![0, 4097], vec![1, 4096]),
        ("max_age_s", vec![59, 604_801], vec![60, 604_800]),
    ] {
        for value in bad {
            let mut e = url_endpoint("session_events", "s");
            e[key] = json!(value);
            assert_error(
                &with_endpoint(e),
                &format!("hooks.endpoints[0].{key}"),
                "between",
            );
        }
        for value in ok {
            let mut e = url_endpoint("session_events", "s");
            e[key] = json!(value);
            assert_valid(&with_endpoint(e));
        }
    }
    // `update_s`: 0 is off, else 60 to 86400.
    for bad in [1, 59, 86_401] {
        let mut e = url_endpoint("session_events", "s");
        e["update_s"] = json!(bad);
        e["events"] = json!(["start", "update", "end"]);
        assert_error(&with_endpoint(e), "hooks.endpoints[0].update_s", "between");
    }
    for ok in [60, 86_400] {
        let mut e = url_endpoint("session_events", "s");
        e["update_s"] = json!(ok);
        e["events"] = json!(["update"]);
        assert_valid(&with_endpoint(e));
    }
}

#[test]
fn a_session_endpoint_does_not_accept_max_concurrency() {
    let mut e = url_endpoint("session_events", "s");
    e["max_concurrency"] = json!(2);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].max_concurrency",
        "delivered one at a time",
    );
    // The key is not in the schema: the dashboard never offers it.
    let schema = gammity_config::schema::json_schema();
    let variants = schema["$defs"]["HookEndpoint"]["oneOf"].as_array().unwrap();
    let session = variants
        .iter()
        .find(|v| v["properties"]["type"]["const"] == "session_events")
        .unwrap();
    assert!(session["properties"].get("max_concurrency").is_none());
    assert!(session["properties"].get("batch_max").is_some());
    let discover = variants
        .iter()
        .find(|v| v["properties"]["type"]["const"] == "source_discover")
        .unwrap();
    assert!(discover["properties"].get("max_concurrency").is_some());
}

#[test]
fn session_update_events_need_update_s() {
    let mut e = url_endpoint("session_events", "s");
    e["events"] = json!(["start", "update"]);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].update_s",
        "is required",
    );
    // `update_s` without `update` in the list is a warning, not a silent no-op.
    let mut e = url_endpoint("session_events", "s");
    e["update_s"] = json!(300);
    assert_warning(
        &with_endpoint(e),
        "hooks.endpoints[0].update_s",
        "has no effect",
    );
    let mut e = url_endpoint("session_events", "s");
    e["update_s"] = json!(300);
    e["events"] = json!(["start", "end"]);
    assert_warning(
        &with_endpoint(e),
        "hooks.endpoints[0].update_s",
        "add \"update\"",
    );
    let mut e = url_endpoint("session_events", "s");
    e["update_s"] = json!(300);
    e["events"] = json!(["start", "update", "end"]);
    assert!(
        warnings(&with_endpoint(e))
            .iter()
            .all(|w| w.path != "hooks.endpoints[0].update_s")
    );
    let mut e = url_endpoint("session_events", "s");
    e["events"] = json!(["start", "end", "start"]);
    assert_error(&with_endpoint(e), "hooks.endpoints[0].events[2]", "twice");
}

#[test]
fn session_stream_selectors_are_ids_or_tags() {
    let mut c = with_endpoint({
        let mut e = url_endpoint("session_events", "s");
        e["streams"] = json!(["a", "tag:news", "tag:with space"]);
        e
    });
    assert_valid(&c);
    assert!(warnings(&c).iter().all(|w| !w.path.contains("streams[")));
    c["hooks"]["endpoints"][0]["streams"] = json!(["tag:"]);
    assert_error(&c, "hooks.endpoints[0].streams[0]", "needs a tag");
    c["hooks"]["endpoints"][0]["streams"] = json!(["Bad Id"]);
    assert_error(&c, "hooks.endpoints[0].streams[0]", "stream id or tag");
    // A stream that does not exist (yet) is a warning: provisioning may make it later.
    c["hooks"]["endpoints"][0]["streams"] = json!(["later"]);
    assert_valid(&c);
    assert_warning(&c, "hooks.endpoints[0].streams[0]", "does not exist");
}

#[test]
fn a_session_endpoint_over_plain_http_warns_and_scripts_are_allowed() {
    let mut e = url_endpoint("session_events", "s");
    e["url"] = json!("http://billing.example.net/sessions");
    assert_warning(&with_endpoint(e), "hooks.endpoints[0].url", "clear text");
    let mut e = url_endpoint("session_events", "s");
    e["url"] = json!("http://127.0.0.1:9000/sessions");
    assert!(
        warnings(&with_endpoint(e))
            .iter()
            .all(|w| w.path != "hooks.endpoints[0].url")
    );
    // Scripts are allowed for every new hook point (AD-H2 only excludes play.redirect).
    for kind in ["output_resolve", "session_events", "source_discover"] {
        let e = json!({ "type": kind, "id": "x", "exec": { "file": "hook.py" } });
        let mut c = with_endpoint(e);
        c["settings"] = json!({ "hook_scripts": { "enabled": true } });
        assert_valid(&c);
        let mut e = json!({ "type": kind, "id": "x", "exec": { "file": "hook.py" } });
        e["secret"] = json!(SECRET);
        let mut c = with_endpoint(e);
        c["settings"] = json!({ "hook_scripts": { "enabled": true } });
        assert_error(
            &c,
            "hooks.endpoints[0].secret",
            "only applies to an endpoint with a url",
        );
    }
}

#[test]
fn allowed_hosts_of_the_new_endpoint_types() {
    for kind in ["output_resolve", "source_discover"] {
        let mut e = url_endpoint(kind, "a");
        e["allowed_hosts"] = json!(["edge.example.net", "*.cdn.example.net", "203.0.113.7"]);
        assert_valid(&with_endpoint(e));
        let mut e = url_endpoint(kind, "a");
        e["allowed_hosts"] = json!(["bad host"]);
        assert_error(
            &with_endpoint(e),
            "hooks.endpoints[0].allowed_hosts[0]",
            "host name",
        );
    }
    // A lone `*` on an output_resolve endpoint is accepted with a warning: the hook could
    // send the stream anywhere.
    let mut e = url_endpoint("output_resolve", "a");
    e["allowed_hosts"] = json!(["*"]);
    let c = with_endpoint(e);
    assert_valid(&c);
    assert_warning(&c, "hooks.endpoints[0].allowed_hosts[0]", "anywhere");
    // Elsewhere it stays an error, as for input_resolve.
    let mut e = url_endpoint("source_discover", "a");
    e["allowed_hosts"] = json!(["*"]);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].allowed_hosts[0]",
        "host name",
    );
}

// ---- validation: the output binding ------------------------------------------------------

fn outputs_with_binding() -> Vec<Value> {
    vec![
        json!({ "id": "o", "type": "rtmp", "url": "rtmp://live.example.net/app", "key": "k-1" }),
        json!({ "id": "o", "type": "srt", "mode": "caller", "host": "203.0.113.5", "port": 9000 }),
        json!({ "id": "o", "type": "http_push", "url": "https://i.example.net/x.ts" }),
    ]
}

#[test]
fn resolve_works_on_every_push_output() {
    for mut output in outputs_with_binding() {
        output["resolve"] = json!({ "hook": "vault", "params": { "channel": "news" } });
        let c = with_output(output.clone(), vec![vault()]);
        assert_valid(&c);
        assert!(errors(&c).is_empty(), "{output}");
        let config = parsed(&c);
        let resolve = config.streams[0].outputs[0].resolve().unwrap();
        assert_eq!(resolve.hook, "vault");
        assert_eq!(resolve.params["channel"], "news");
    }
    for kind in ["hls", "dash"] {
        let c = with_output(
            json!({ "id": "o", "type": kind,
                    "push": { "url": "https://i.example.net/h/", "resolve": { "hook": "vault" } } }),
            vec![vault()],
        );
        assert_valid(&c);
        assert_eq!(
            parsed(&c).streams[0].outputs[0].resolve().unwrap().hook,
            "vault"
        );
        // Without a push there is nothing to resolve.
        let c = with_output(json!({ "id": "o", "type": kind }), vec![vault()]);
        assert!(parsed(&c).streams[0].outputs[0].resolve().is_none());
    }
}

#[test]
fn resolve_is_refused_on_listeners() {
    let c = with_output(
        json!({ "id": "o", "type": "srt", "mode": "listener", "port": 9000,
                "resolve": { "hook": "vault" } }),
        vec![vault()],
    );
    assert_error(&c, "streams[0].outputs[0].resolve", "pushes");
    let c = with_output(
        json!({ "id": "o", "type": "rtmp", "mode": "listener", "resolve": { "hook": "vault" } }),
        vec![vault()],
    );
    assert_error(&c, "streams[0].outputs[0].resolve", "pushes");
}

#[test]
fn resolve_is_refused_on_a_bonded_srt_output() {
    let c = with_output(
        json!({ "id": "o", "type": "srt", "mode": "caller", "bonding": "broadcast",
                "paths": [{ "host": "a.example.net", "port": 9000 },
                          { "host": "b.example.net", "port": 9000 }],
                "resolve": { "hook": "vault" } }),
        vec![vault()],
    );
    assert_error(&c, "streams[0].outputs[0].resolve", "bonded SRT output");
}

#[test]
fn resolve_must_name_an_output_resolve_endpoint() {
    let output = |hook: &str| {
        json!({ "id": "o", "type": "http_push", "url": "https://i.example.net/x.ts",
                "resolve": { "hook": hook } })
    };
    // Unknown id.
    let c = with_output(output("nope"), vec![vault()]);
    assert_error(&c, "streams[0].outputs[0].resolve.hook", "nope");
    // An endpoint of another type.
    let c = with_output(output("p"), vec![url_endpoint("input_resolve", "p")]);
    assert_error(
        &c,
        "streams[0].outputs[0].resolve.hook",
        "not an output_resolve",
    );
    // And an input cannot use an output_resolve endpoint.
    let mut c = with_endpoint(vault());
    c["streams"][0]["inputs"] = json!([{
        "id": "i", "type": "http", "url": "https://o.example.net/live.ts",
        "resolve": { "hook": "vault" }
    }]);
    assert_error(
        &c,
        "streams[0].inputs[0].resolve.hook",
        "not an input_resolve",
    );
    // A disabled endpoint is a warning that says what happens instead.
    let mut e = vault();
    e["enabled"] = json!(false);
    let c = with_output(output("vault"), vec![e]);
    assert_valid(&c);
    assert_warning(&c, "streams[0].outputs[0].resolve.hook", "disabled");
    // Inside `push` the path says so.
    let c = with_output(
        json!({ "id": "o", "type": "hls",
                "push": { "url": "https://i.example.net/h/", "resolve": { "hook": "nope" } } }),
        vec![vault()],
    );
    assert_error(&c, "streams[0].outputs[0].push.resolve.hook", "nope");
}

#[test]
fn output_resolve_params_are_limited() {
    let output = |params: Value| {
        json!({ "id": "o", "type": "http_push", "url": "https://i.example.net/x.ts",
                "resolve": { "hook": "vault", "params": params } })
    };
    let many: serde_json::Map<String, Value> =
        (0..17).map(|i| (format!("k{i}"), json!("v"))).collect();
    let c = with_output(output(Value::Object(many)), vec![vault()]);
    assert_error(&c, "streams[0].outputs[0].resolve.params", "at most 16");
    let c = with_output(output(json!({ "channel": "x".repeat(257) })), vec![vault()]);
    assert_error(&c, "streams[0].outputs[0].resolve.params.channel", "256");
    let c = with_output(output(json!({ "channel": "x".repeat(256) })), vec![vault()]);
    assert_valid(&c);
}

// ---- validation: provisioning ------------------------------------------------------------

fn discover_endpoint() -> Value {
    url_endpoint("source_discover", "channels")
}

fn template_stream() -> Value {
    json!({ "id": "tpl", "enabled": false,
            "outputs": [{ "id": "o", "type": "http_ts" }] })
}

fn source() -> Value {
    json!({ "type": "discover", "id": "prov-a", "hook": "channels", "template": "tpl" })
}

/// A valid config with the endpoint, the template and one source; `edit` changes the source.
fn with_source(edit: impl FnOnce(&mut Value)) -> Value {
    let mut c = with_endpoint(discover_endpoint());
    c["streams"].as_array_mut().unwrap().push(template_stream());
    let mut s = source();
    edit(&mut s);
    c["provisioning"] = json!({ "sources": [s] });
    c
}

#[test]
fn a_minimal_source_is_valid_and_has_its_defaults() {
    let c = with_source(|_| {});
    assert_valid(&c);
    assert!(errors(&c).is_empty());
    let config = parsed(&c);
    let ProvisioningSource::Discover(s) = &config.provisioning.sources[0] else {
        panic!("a discover source")
    };
    assert!(s.enabled);
    assert_eq!(
        (s.refresh_s, s.max_missing_pct, s.max_channels),
        (3600, 20, 5000)
    );
    assert_eq!(s.apply, ProvisionApply::Review);
    assert_eq!(s.on_missing, ProvisionOnMissing::Disable);
    assert_eq!(s.id_prefix(), "prov-a-");
    assert_eq!(s.fields(), ProvisionField::DEFAULT);
    assert!(s.ignore.is_empty());
    assert_eq!(config.provisioning.sources[0].kind(), "discover");
    assert_eq!(config.provisioning.sources[0].id(), "prov-a");
    // Defaults are not written back.
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written["provisioning"]["sources"][0], source());
}

#[test]
fn a_source_names_a_source_discover_endpoint() {
    let c = with_source(|s| s["hook"] = json!("nope"));
    assert_error(&c, "provisioning.sources[0].hook", "nope");
    let mut c = with_source(|s| s["hook"] = json!("p"));
    c["hooks"]["endpoints"]
        .as_array_mut()
        .unwrap()
        .push(url_endpoint("input_resolve", "p"));
    assert_error(&c, "provisioning.sources[0].hook", "not a source_discover");
    let mut c = with_source(|_| {});
    c["hooks"]["endpoints"][0]["enabled"] = json!(false);
    assert_valid(&c);
    assert_warning(&c, "provisioning.sources[0].hook", "disabled");
    let c = with_source(|s| s["hook"] = json!(""));
    assert_error(&c, "provisioning.sources[0].hook", "is required");
}

#[test]
fn the_template_must_be_a_disabled_stream_of_your_own() {
    let c = with_source(|s| s["template"] = json!("nope"));
    assert_error(&c, "provisioning.sources[0].template", "nope");
    let c = with_source(|s| s["template"] = json!(""));
    assert_error(&c, "provisioning.sources[0].template", "is required");
    // An enabled stream is no template.
    let mut c = with_source(|_| {});
    c["streams"][1]["enabled"] = json!(true);
    assert_error(&c, "provisioning.sources[0].template", "is enabled");
    // A stream that provisioning made is no template either.
    let mut c = with_source(|_| {});
    c["streams"][1]["provisioned"] = json!({ "source": "prov-a", "key": "x" });
    assert_error(
        &c,
        "provisioning.sources[0].template",
        "made by provisioning",
    );
}

#[test]
fn id_prefixes_are_checked_and_unique() {
    for bad in ["", "A", "-x", "has space", "a-very-long-prefix-xx"] {
        let c = with_source(|s| s["id_prefix"] = json!(bad));
        assert_error(&c, "provisioning.sources[0].id_prefix", "lower case");
    }
    for ok in ["a-", "x", "tv_", "0a"] {
        assert_valid(&with_source(|s| s["id_prefix"] = json!(ok)));
    }
    // Two sources may not share a prefix, written or defaulted.
    let mut c = with_source(|s| s["id_prefix"] = json!("same-"));
    c["provisioning"]["sources"].as_array_mut().unwrap().push(
        json!({ "type": "discover", "id": "prov-b", "hook": "channels",
                      "template": "tpl", "id_prefix": "same-" }),
    );
    assert_error(&c, "provisioning.sources[1].id_prefix", "also used by");
    let mut c = with_source(|_| {});
    c["provisioning"]["sources"].as_array_mut().unwrap().push(
        json!({ "type": "discover", "id": "prov-b", "hook": "channels",
                      "template": "tpl", "id_prefix": "prov-a-" }),
    );
    assert_error(&c, "provisioning.sources[1].id_prefix", "also used by");
    // A source id that is too long for the default prefix needs an explicit one.
    let long = "x".repeat(40);
    let c = with_source(|s| s["id"] = json!(long));
    assert_error(&c, "provisioning.sources[0].id_prefix", "default prefix");
    assert_valid(&with_source(|s| {
        s["id"] = json!("x".repeat(40));
        s["id_prefix"] = json!("x-");
    }));
}

#[test]
fn source_ids_are_valid_and_unique() {
    let c = with_source(|s| s["id"] = json!("Bad Id"));
    assert_error(&c, "provisioning.sources[0].id", "invalid id");
    let mut c = with_source(|_| {});
    c["provisioning"]["sources"].as_array_mut().unwrap().push(
        json!({ "type": "discover", "id": "prov-a", "hook": "channels",
                      "template": "tpl", "id_prefix": "b-" }),
    );
    assert_error(
        &c,
        "provisioning.sources[1].id",
        "also appears in provisioning.sources[0]",
    );
}

#[test]
fn source_ranges() {
    for bad in [1, 59, 604_801] {
        let c = with_source(|s| s["refresh_s"] = json!(bad));
        assert_error(&c, "provisioning.sources[0].refresh_s", "between");
    }
    for ok in [0, 60, 604_800] {
        assert_valid(&with_source(|s| s["refresh_s"] = json!(ok)));
    }
    let c = with_source(|s| s["max_missing_pct"] = json!(101));
    assert_error(&c, "provisioning.sources[0].max_missing_pct", "between");
    for ok in [0, 100] {
        assert_valid(&with_source(|s| s["max_missing_pct"] = json!(ok)));
    }
    for bad in [0, 20_001] {
        let c = with_source(|s| s["max_channels"] = json!(bad));
        assert_error(&c, "provisioning.sources[0].max_channels", "between");
    }
    for ok in [1, 20_000] {
        assert_valid(&with_source(|s| s["max_channels"] = json!(ok)));
    }
    let many: serde_json::Map<String, Value> =
        (0..17).map(|i| (format!("k{i}"), json!("v"))).collect();
    let c = with_source(|s| s["params"] = Value::Object(many));
    assert_error(&c, "provisioning.sources[0].params", "at most 16");
}

#[test]
fn fields_and_ignore_are_checked() {
    let c = with_source(|s| s["fields"] = json!(["name", "inputs", "name"]));
    assert_error(&c, "provisioning.sources[0].fields[2]", "twice");
    let c = with_source(|s| {
        s["fields"] = json!(["name", "description", "tags", "service_name", "provider"]);
    });
    assert_valid(&c);
    let config = parsed(&c);
    let ProvisioningSource::Discover(s) = &config.provisioning.sources[0] else {
        panic!("a discover source")
    };
    assert_eq!(s.fields().len(), 5);
    assert_eq!(s.fields()[3], ProvisionField::ServiceName);
    assert_eq!(ProvisionField::TvgId.as_str(), "tvg_id");
    let c = with_source(|s| s["ignore"] = json!(["ok.key-1", "bad key"]));
    assert_error(&c, "provisioning.sources[0].ignore[1]", "channel key");
    let c = with_source(|s| s["ignore"] = json!([""]));
    assert_error(&c, "provisioning.sources[0].ignore[0]", "channel key");
}

#[test]
fn automatic_removal_warns() {
    let c = with_source(|s| {
        s["apply"] = json!("auto");
        s["on_missing"] = json!("remove");
    });
    assert_valid(&c);
    assert_warning(&c, "provisioning.sources[0].on_missing", "cannot");
    // Each alone is fine.
    for edit in [("apply", "auto"), ("on_missing", "remove")] {
        let c = with_source(|s| s[edit.0] = json!(edit.1));
        assert!(
            warnings(&c)
                .iter()
                .all(|w| w.path != "provisioning.sources[0].on_missing")
        );
    }
}

#[test]
fn the_provisioned_marker_is_checked() {
    let mut c = with_source(|_| {});
    c["streams"][0]["provisioned"] = json!({ "source": "prov-a", "key": "news-hd.1_x" });
    assert_valid(&c);
    assert!(warnings(&c).iter().all(|w| !w.path.contains("provisioned")));
    for bad in ["", "-x", "has space", "a/b", &"x".repeat(65)] {
        let mut c = with_source(|_| {});
        c["streams"][0]["provisioned"] = json!({ "source": "prov-a", "key": bad });
        assert_error(&c, "streams[0].provisioned.key", "channel key");
    }
    // A marker of a source that is gone is a warning: the stream just stays as it is.
    let mut c = with_source(|_| {});
    c["streams"][0]["provisioned"] = json!({ "source": "gone", "key": "k", "missing": true });
    assert_valid(&c);
    assert_warning(&c, "streams[0].provisioned.source", "not configured");
    let config = parsed(&c);
    assert!(config.streams[0].provisioned.as_ref().unwrap().missing);
    // `missing: false` is the default and is not written.
    let mut c = with_source(|_| {});
    c["streams"][0]["provisioned"] = json!({ "source": "prov-a", "key": "k", "missing": false });
    let written = serde_json::to_value(parsed(&c)).unwrap();
    assert_eq!(
        written["streams"][0]["provisioned"],
        json!({ "source": "prov-a", "key": "k" })
    );
}

// ---- alert events and history ------------------------------------------------------------

#[test]
fn the_new_alert_events_are_on_by_default() {
    for (event, name) in [
        (WebhookEvent::HookQueueDropping, "hook_queue_dropping"),
        (WebhookEvent::ProvisioningPending, "provisioning_pending"),
    ] {
        assert_eq!(event.as_str(), name);
        assert!(WebhookEvent::ALL.contains(&event));
        assert_eq!(serde_json::to_value(event).unwrap(), name);
        assert!(!event.opt_in());
    }
    let config = load_str(
        r#"{ "version": 1, "monitoring": { "exporters": [
            { "type": "webhook", "id": "all", "url": "https://a.example.net/" },
            { "type": "webhook", "id": "some", "url": "https://a.example.net/",
              "events": ["hook_queue_dropping"] } ] } }"#,
    )
    .unwrap()
    .config;
    let routing = |i: usize| config.monitoring.exporters[i].alerts().unwrap();
    assert!(routing(0).wants(WebhookEvent::HookQueueDropping));
    assert!(routing(0).wants(WebhookEvent::ProvisioningPending));
    assert!(routing(1).wants(WebhookEvent::HookQueueDropping));
    assert!(!routing(1).wants(WebhookEvent::ProvisioningPending));
}

#[test]
fn the_provision_version_source_is_read_back() {
    assert_eq!(VersionSource::Provision.as_str(), "provision");
    let text = serde_json::to_string(&VersionSource::Provision).unwrap();
    assert_eq!(text, "\"provision\"");
    let back: VersionSource = serde_json::from_str(&text).unwrap();
    assert_eq!(back, VersionSource::Provision);
}

// ---- redaction ---------------------------------------------------------------------------

fn redaction_sample() -> Value {
    json!({
        "hooks": { "endpoints": [
            { "type": "output_resolve", "id": "vault",
              "url": "https://user:pw@hooks.example.net/o?token=abc&x=1",
              "secret": SECRET, "headers": { "X-Api-Key": "ok-1", "Authorization": "${env:AUTH}" } },
            { "type": "session_events", "id": "billing",
              "url": "https://user2:pw2@billing.example.net/s?sig=def",
              "secret": SECRET, "headers": { "X-Api-Key": "sk-1" },
              "streams": ["tag:paid"] },
            { "type": "source_discover", "id": "channels",
              "exec": { "file": "list.py", "env": { "LIST_KEY": "lk-1", "OTHER": "${env:OTHER}" } },
              "allowed_hosts": ["*.example.net"] }
        ] },
        "provisioning": { "sources": [
            { "type": "discover", "id": "prov-a", "hook": "channels", "template": "tpl",
              "params": { "token": "visible", "key": "also-visible", "package": "basic" },
              "ignore": ["a", "b"] }
        ] },
        "streams": [
            { "id": "tpl", "enabled": false },
            { "id": "a-news", "provisioned": { "source": "prov-a", "key": "news-hd" },
              "outputs": [
                { "id": "r", "type": "rtmp", "url": "rtmp://user3:pw3@live.example.net/app",
                  "key": "stream-key-1",
                  "resolve": { "hook": "vault", "params": { "channel": "news", "key": "visible-too" } } },
                { "id": "h", "type": "hls", "push": { "url": "https://i.example.net/h/",
                  "auth": { "type": "bearer", "token": "bt-1" },
                  "resolve": { "hook": "vault", "params": { "token": "visible-three" } } } }
              ] }
        ]
    })
}

#[test]
fn redaction_covers_every_new_endpoint_type() {
    let mut v = redaction_sample();
    redact(&mut v);
    let e = &v["hooks"]["endpoints"];
    // output_resolve
    assert_eq!(e[0]["secret"], REDACTED);
    assert_eq!(e[0]["headers"]["X-Api-Key"], REDACTED);
    assert_eq!(e[0]["headers"]["Authorization"], "${env:AUTH}");
    assert_eq!(
        e[0]["url"],
        "https://***@hooks.example.net/o?token=***&x=***"
    );
    // session_events
    assert_eq!(e[1]["secret"], REDACTED);
    assert_eq!(e[1]["headers"]["X-Api-Key"], REDACTED);
    assert_eq!(e[1]["url"], "https://***@billing.example.net/s?sig=***");
    assert_eq!(e[1]["streams"], json!(["tag:paid"]));
    // source_discover
    assert_eq!(e[2]["exec"]["env"]["LIST_KEY"], REDACTED);
    assert_eq!(e[2]["exec"]["env"]["OTHER"], "${env:OTHER}");
    assert_eq!(e[2]["exec"]["file"], "list.py");
    assert_eq!(e[2]["allowed_hosts"][0], "*.example.net");
    // The params of a source and of an output binding stay visible, also when a param is
    // called like a secret.
    let params = &v["provisioning"]["sources"][0]["params"];
    assert_eq!(params["token"], "visible");
    assert_eq!(params["key"], "also-visible");
    assert_eq!(v["provisioning"]["sources"][0]["ignore"], json!(["a", "b"]));
    let outputs = &v["streams"][1]["outputs"];
    assert_eq!(outputs[0]["resolve"]["params"]["key"], "visible-too");
    assert_eq!(
        outputs[1]["push"]["resolve"]["params"]["token"],
        "visible-three"
    );
    // The configured credentials of a bound output are still secrets.
    assert_eq!(outputs[0]["key"], REDACTED);
    assert_eq!(outputs[0]["url"], "rtmp://***@live.example.net/app");
    assert_eq!(outputs[1]["push"]["auth"]["token"], REDACTED);
    // The channel key of a provisioned stream is an identity, not a secret.
    assert_eq!(v["streams"][1]["provisioned"]["key"], "news-hd");
    assert_eq!(v["streams"][1]["provisioned"]["source"], "prov-a");
    let text = v.to_string();
    for secret in [
        SECRET,
        "ok-1",
        "sk-1",
        "lk-1",
        "user:pw",
        "user2",
        "user3",
        "stream-key-1",
        "bt-1",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

#[test]
fn a_redacted_round_two_config_is_restored() {
    let current = redaction_sample();
    let mut incoming = current.clone();
    redact(&mut incoming);
    assert!(!placeholders(&incoming).is_empty());
    // The visible channel key is not a placeholder and is never reported as one.
    assert!(
        !placeholders(&incoming)
            .iter()
            .any(|p| p.contains("provisioned"))
    );
    let issues = restore(&mut incoming, &current, "");
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(incoming, current);
    // A changed channel key stays as the client sent it.
    let mut incoming = current.clone();
    redact(&mut incoming);
    incoming["streams"][1]["provisioned"]["key"] = json!("other-key");
    let issues = restore(&mut incoming, &current, "");
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(incoming["streams"][1]["provisioned"]["key"], "other-key");
    // A new session endpoint with a placeholder has nothing to be restored from.
    let mut incoming = current.clone();
    redact(&mut incoming);
    incoming["hooks"]["endpoints"][1]["id"] = json!("other");
    let issues = restore(&mut incoming, &current, "");
    assert!(issues.iter().any(|i| i.path == "hooks.endpoints[1].secret"));
}

// ---- diff --------------------------------------------------------------------------------

fn bound_config() -> Value {
    let mut c = with_output(
        json!({ "id": "p", "type": "http_push", "url": "https://i.example.net/x.ts",
                "resolve": { "hook": "vault" } }),
        vec![vault(), url_endpoint("session_events", "billing")],
    );
    c["streams"][0]["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "web", "type": "http_ts" }));
    c
}

#[test]
fn a_changed_endpoint_is_applied_live_and_restarts_nothing() {
    let a = bound_config();
    for edit in [
        |c: &mut Value| c["hooks"]["endpoints"][0]["url"] = json!("https://h2.example.net/o"),
        |c: &mut Value| c["hooks"]["endpoints"][1]["batch_max"] = json!(50),
        |c: &mut Value| c["hooks"]["endpoints"][1]["streams"] = json!(["a"]),
    ] {
        let mut b = a.clone();
        edit(&mut b);
        let d = diff(&parsed(&a), &parsed(&b));
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Hooks);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
    }
}

#[test]
fn a_changed_output_binding_reconnects_that_output_only() {
    let a = bound_config();
    let mut b = a.clone();
    b["streams"][0]["outputs"][0]["resolve"]["params"] = json!({ "channel": "news" });
    let d = diff(&parsed(&a), &parsed(&b));
    // An ordinary output change: the stream keeps running, its outputs are reconciled one
    // by one, and the section of hooks is untouched.
    assert_eq!(d.stream("a"), Some(StreamChange::ReconcileOutputs));
    assert!(d.sections.is_empty());
    let (old, new) = (parsed(&a), parsed(&b));
    assert_ne!(old.streams[0].outputs[0], new.streams[0].outputs[0]);
    assert_eq!(old.streams[0].outputs[1], new.streams[0].outputs[1]);
    // Removing the binding is the same.
    let mut c = a.clone();
    c["streams"][0]["outputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("resolve");
    assert_eq!(
        diff(&parsed(&a), &parsed(&c)).stream("a"),
        Some(StreamChange::ReconcileOutputs)
    );
    // The `push.resolve` of an HLS output is the same kind of change.
    let hls = |hook: &str| {
        with_output(
            json!({ "id": "h", "type": "hls",
                    "push": { "url": "https://i.example.net/h/", "resolve": { "hook": hook } } }),
            vec![vault(), url_endpoint("output_resolve", "vault2")],
        )
    };
    assert_eq!(
        diff(&parsed(&hls("vault")), &parsed(&hls("vault2"))).stream("a"),
        Some(StreamChange::ReconcileOutputs)
    );
}

#[test]
fn provisioning_is_live_and_provisioned_is_a_meta_change() {
    let a = with_source(|_| {});
    let mut b = a.clone();
    b["provisioning"]["sources"][0]["refresh_s"] = json!(600);
    b["provisioning"]["sources"][0]["apply"] = json!("auto");
    let d = diff(&parsed(&a), &parsed(&b));
    assert_eq!(d.sections.len(), 1);
    assert_eq!(d.sections[0].section, Section::Provisioning);
    assert_eq!(d.sections[0].action, SectionAction::Live);
    assert_eq!(d.sections[0].fields, vec!["provisioning"]);
    assert_eq!(Section::Provisioning.as_str(), "provisioning");
    assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
    assert!(diff(&parsed(&a), &parsed(&a)).is_empty());
    // The marker only labels a stream: no restart.
    let mut m = with_endpoint(discover_endpoint());
    m["streams"][0]["provisioned"] = json!({ "source": "s", "key": "k" });
    let plain = with_endpoint(discover_endpoint());
    assert_eq!(
        diff(&parsed(&plain), &parsed(&m)).stream("a"),
        Some(StreamChange::UpdateMeta)
    );
    let mut m2 = m.clone();
    m2["streams"][0]["provisioned"]["missing"] = json!(true);
    assert_eq!(
        diff(&parsed(&m), &parsed(&m2)).stream("a"),
        Some(StreamChange::UpdateMeta)
    );
}

// ---- the shared section ------------------------------------------------------------------

#[test]
fn provisioning_can_be_shared_whole() {
    use gammity_config::shared::{Part, Piece, extract_piece, overlay_piece};
    assert_eq!(
        Selector::parse("provisioning").unwrap(),
        vec![Selector::Section("provisioning")]
    );
    assert_eq!(
        Selector::parse("provisioning:none").unwrap(),
        vec![Selector::None("provisioning")]
    );
    let piece = Piece {
        scope: "*".to_owned(),
        section: "provisioning",
        part: Part::Whole { except: Vec::new() },
        narrow: None,
        local_fields: Vec::new(),
    };
    let controller = serde_json::to_value(parsed(&with_source(|_| {}))).unwrap();
    let shared = extract_piece(&controller, &piece);
    assert_eq!(shared["sources"].as_array().unwrap().len(), 1);
    let mut node = serde_json::to_value(parsed(&base())).unwrap();
    overlay_piece(&mut node, &piece, &shared).unwrap();
    assert_eq!(node["provisioning"], shared);
    assert_eq!(parsed(&node).provisioning.sources.len(), 1);
}
