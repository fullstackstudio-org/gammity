//! The configuration of hooks round 3: the endpoints `input_select`, `play_redirect`,
//! `stream_metadata`, `scte35_decide`, `alert_enrich`, `record_done` and `config_changed`, the
//! bindings `backup.select`, `scte35.decide`, `balancer.redirect` and `enrich`, and the
//! provisioning source `metadata`. Parsing and round trip, every validation rule and warning,
//! redaction per endpoint type and the diff classification.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use gammity_config::diff::{Section, SectionAction};
use gammity_config::model::{
    ConfigChangedInclude, HookEndpoint, ProvisionApply, ProvisionField, ProvisioningSource,
    RecordUnit, RedirectCacheKey,
};
use gammity_config::redact::{REDACTED, placeholders, redact, restore};
use gammity_config::{StreamChange, diff, load_str};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors, warnings};

const SECRET: &str = "0123456789abcdef-long-enough-secret";

fn url_endpoint(kind: &str, id: &str) -> Value {
    json!({ "type": kind, "id": id, "url": "https://hooks.example.net/gammity" })
}

fn parsed(c: &Value) -> gammity_config::Config {
    gammity_config::parse_value(c).unwrap()
}

fn with_endpoints(endpoints: Vec<Value>) -> Value {
    let mut c = base();
    c["hooks"] = json!({ "endpoints": endpoints });
    c
}

fn with_endpoint(endpoint: Value) -> Value {
    with_endpoints(vec![endpoint])
}

/// `base()` whose stream has two inputs, `i` and `slate`.
fn two_inputs(endpoints: Vec<Value>) -> Value {
    let mut c = with_endpoints(endpoints);
    c["streams"][0]["inputs"] = json!([
        { "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 },
        { "id": "slate", "type": "udp", "address": "239.1.1.2", "port": 5000 }
    ]);
    c
}

const KINDS: [(&str, &str); 7] = [
    ("input_select", "input.select"),
    ("play_redirect", "play.redirect"),
    ("stream_metadata", "stream.metadata"),
    ("scte35_decide", "scte35.decide"),
    ("alert_enrich", "alert.enrich"),
    ("record_done", "record.done"),
    ("config_changed", "config.changed"),
];

// ---- parsing, defaults and round trip ----------------------------------------------------

#[test]
fn the_example_loads_validates_and_round_trips() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hooks-round3.json");
    let config = load_str(&std::fs::read_to_string(path).unwrap())
        .unwrap()
        .config;
    let issues = gammity_config::validate(&config);
    assert!(
        issues.iter().all(|i| !i.is_error()),
        "{}",
        support::render(&issues)
    );
    let again = load_str(&config.to_canonical_json()).unwrap().config;
    assert_eq!(again, config);
    assert_eq!(config.hooks.endpoints.len(), 7);
    assert!(config.cluster.as_ref().unwrap().balancer.redirect.is_some());
    assert!(config.streams[0].backup.select.is_some());
    assert!(
        config.streams[0]
            .processing
            .scte35
            .as_ref()
            .unwrap()
            .decide
            .is_some()
    );
    assert!(
        config
            .monitoring
            .exporters
            .iter()
            .all(|e| e.enrich().is_some())
    );
    assert!(matches!(
        config.provisioning.sources[0],
        ProvisioningSource::Metadata(_)
    ));
}

#[test]
fn a_config_without_the_round_three_keys_serialises_as_before() {
    let mut c = base();
    c["monitoring"] = json!({ "exporters": [
        { "type": "webhook", "id": "w", "url": "https://h.example.net/" }
    ] });
    c["streams"][0]["processing"] = json!({ "scte35": { "insert": true } });
    let text = serde_json::to_value(parsed(&c)).unwrap().to_string();
    for key in ["select", "decide", "enrich", "redirect"] {
        assert!(!text.contains(key), "{key} is written by default: {text}");
    }
}

#[test]
fn kind_and_hook_point_of_every_new_endpoint_type() {
    let endpoints: Vec<Value> = KINDS
        .iter()
        .map(|(kind, _)| url_endpoint(kind, kind))
        .collect();
    let config = parsed(&with_endpoints(endpoints));
    for (e, (kind, point)) in config.hooks.endpoints.iter().zip(KINDS) {
        assert_eq!((e.kind(), e.hook_point()), (kind, point));
        assert!(e.enabled());
        assert_eq!(e.url(), Some("https://hooks.example.net/gammity"));
    }
    // Defaults are not written back.
    let written = serde_json::to_value(&config).unwrap();
    for (i, (kind, _)) in KINDS.iter().enumerate() {
        assert_eq!(written["hooks"]["endpoints"][i], url_endpoint(kind, kind));
    }
}

#[test]
fn defaults_per_new_endpoint_type() {
    let endpoints: Vec<Value> = KINDS
        .iter()
        .map(|(kind, _)| url_endpoint(kind, kind))
        .collect();
    let config = parsed(&with_endpoints(endpoints));
    let e = &config.hooks.endpoints;
    let timeouts: Vec<u32> = e.iter().map(HookEndpoint::timeout_ms).collect();
    assert_eq!(timeouts, [3000, 500, 30_000, 1000, 1000, 10_000, 10_000]);
    let concurrency: Vec<u32> = e.iter().map(HookEndpoint::max_concurrency).collect();
    // The notify endpoints deliver one batch at a time.
    assert_eq!(concurrency, [8, 8, 8, 8, 8, 1, 1]);
    assert!(e[5].is_notify() && e[6].is_notify() && !e[0].is_notify());
    let HookEndpoint::PlayRedirect(r) = &e[1] else {
        panic!()
    };
    assert_eq!(r.cache_s, 0);
    assert!(r.cache_key.is_empty() && r.allowed_hosts.is_empty());
    let HookEndpoint::RecordDone(d) = &e[5] else {
        panic!()
    };
    assert!(d.units.is_empty() && d.streams.is_empty());
    assert_eq!(
        (d.batch_max, d.batch_ms, d.spool_mb, d.max_age_s),
        (200, 1000, 64, 86_400)
    );
    let HookEndpoint::ConfigChanged(g) = &e[6] else {
        panic!()
    };
    assert_eq!(g.include, ConfigChangedInclude::Changes);
    assert!(g.origins.is_empty());
    // The bindings.
    let mut c = two_inputs(vec![
        url_endpoint("input_select", "noc"),
        url_endpoint("scte35_decide", "ads"),
    ]);
    c["streams"][0]["backup"] = json!({ "select": { "hook": "noc" } });
    c["streams"][0]["processing"] = json!({ "scte35": { "decide": { "hook": "ads" } } });
    let config = parsed(&c);
    assert_eq!(
        config.streams[0].backup.select.as_ref().unwrap().refresh_s,
        60
    );
    let decide = config.streams[0]
        .processing
        .scte35
        .as_ref()
        .unwrap()
        .decide
        .as_ref()
        .unwrap();
    assert_eq!((decide.max_break_s, decide.slate.as_deref()), (600, None));
    assert_valid(&c);
    let mut c = base();
    c["monitoring"] = json!({ "exporters": [
        { "type": "webhook", "id": "w", "url": "https://h.example.net/", "enrich": { "hook": "x" } }
    ] });
    let config = parsed(&c);
    assert!(
        !config.monitoring.exporters[0]
            .enrich()
            .unwrap()
            .may_suppress
    );
}

#[test]
fn units_origins_and_cache_keys_parse() {
    let mut r = url_endpoint("record_done", "r");
    r["units"] = json!(["extent", "programme"]);
    let mut g = url_endpoint("config_changed", "g");
    g["include"] = json!("config");
    g["origins"] = json!(["api", "cluster", "start"]);
    let mut p = url_endpoint("play_redirect", "p");
    p["cache_key"] = json!(["stream", "country", "family", "ip"]);
    let config = parsed(&with_endpoints(vec![r, g, p]));
    let HookEndpoint::RecordDone(r) = &config.hooks.endpoints[0] else {
        panic!()
    };
    assert_eq!(r.units, [RecordUnit::Extent, RecordUnit::Programme]);
    let HookEndpoint::ConfigChanged(g) = &config.hooks.endpoints[1] else {
        panic!()
    };
    assert_eq!(g.include, ConfigChangedInclude::Config);
    assert_eq!(g.origins.len(), 3);
    let HookEndpoint::PlayRedirect(p) = &config.hooks.endpoints[2] else {
        panic!()
    };
    assert_eq!(p.cache_key.len(), 4);
    assert_eq!(RedirectCacheKey::DEFAULT.len(), 2);
}

#[test]
fn unknown_keys_do_not_parse() {
    for (kind, key) in [
        ("input_select", "cache_s"),
        ("stream_metadata", "allowed_hosts"),
        ("scte35_decide", "units"),
        ("alert_enrich", "cache_key"),
        ("record_done", "include"),
        ("config_changed", "units"),
        ("config_changed", "streams"),
    ] {
        let mut e = url_endpoint(kind, "a");
        e[key] = json!(1);
        assert!(
            gammity_config::parse_value(&with_endpoint(e)).is_err(),
            "{kind}.{key} parsed"
        );
    }
}

// ---- endpoint validation -----------------------------------------------------------------

#[test]
fn limits_per_new_endpoint_type() {
    for (kind, low, high) in [
        ("input_select", 100, 30_000),
        ("play_redirect", 50, 5000),
        ("stream_metadata", 1000, 300_000),
        ("scte35_decide", 100, 5000),
        ("alert_enrich", 100, 10_000),
        ("record_done", 1000, 60_000),
        ("config_changed", 1000, 60_000),
    ] {
        for bad in [low - 1, high + 1] {
            let mut e = url_endpoint(kind, "a");
            e["timeout_ms"] = json!(bad);
            assert_error(
                &with_endpoint(e),
                "hooks.endpoints[0].timeout_ms",
                "between",
            );
        }
        for ok in [low, high] {
            let mut e = url_endpoint(kind, "a");
            e["timeout_ms"] = json!(ok);
            assert_valid(&with_endpoint(e));
        }
    }
    for kind in ["play_redirect", "alert_enrich"] {
        let mut e = url_endpoint(kind, "a");
        e["cache_s"] = json!(3601);
        assert_error(
            &with_endpoint(e.clone()),
            "hooks.endpoints[0].cache_s",
            "between",
        );
        e["cache_s"] = json!(3600);
        assert_valid(&with_endpoint(e));
    }
    for kind in ["input_select", "play_redirect", "scte35_decide"] {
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
fn play_redirect_is_http_only() {
    let mut e = json!({ "type": "play_redirect", "id": "p",
        "exec": { "file": "redirect.py" } });
    let c = with_endpoint(e.clone());
    assert_error(&c, "hooks.endpoints[0].exec", "HTTP only");
    // The script is refused whether or not the url is there, and never warned about as a script.
    e["url"] = json!("https://hooks.example.net/r");
    assert_error(&with_endpoint(e), "hooks.endpoints[0].exec", "HTTP only");
    assert_error(
        &with_endpoint(json!({ "type": "play_redirect", "id": "p" })),
        "hooks.endpoints[0]",
        "specify a url",
    );
    // Every other round 3 endpoint may be a script.
    let script = json!({ "type": "input_select", "id": "s", "exec": { "file": "select.py" } });
    assert_valid(&with_endpoint(script));
}

#[test]
fn play_redirect_cache_key_has_no_duplicates() {
    let mut e = url_endpoint("play_redirect", "p");
    e["cache_key"] = json!(["stream", "country", "stream"]);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].cache_key[2]",
        "twice",
    );
}

#[test]
fn a_notify_endpoint_has_its_own_ranges_and_no_concurrency() {
    for kind in ["record_done", "config_changed"] {
        for (key, bad_low, bad_high) in [
            ("batch_max", 0, 1001),
            ("batch_ms", 99, 60_001),
            ("spool_mb", 0, 4097),
            ("max_age_s", 59, 604_801),
        ] {
            for bad in [bad_low, bad_high] {
                let mut e = url_endpoint(kind, "a");
                e[key] = json!(bad);
                assert_error(
                    &with_endpoint(e),
                    &format!("hooks.endpoints[0].{key}"),
                    "between",
                );
            }
        }
        let mut e = url_endpoint(kind, "a");
        e["max_concurrency"] = json!(2);
        assert_error(
            &with_endpoint(e),
            "hooks.endpoints[0].max_concurrency",
            "delivered one at a time",
        );
    }
}

#[test]
fn units_and_origins_have_no_duplicates() {
    let mut e = url_endpoint("record_done", "a");
    e["units"] = json!(["extent", "extent"]);
    assert_error(&with_endpoint(e), "hooks.endpoints[0].units[1]", "twice");
    let mut e = url_endpoint("config_changed", "a");
    e["origins"] = json!(["api", "file", "api"]);
    assert_error(&with_endpoint(e), "hooks.endpoints[0].origins[2]", "twice");
}

#[test]
fn record_done_stream_selectors_are_ids_or_tags() {
    let mut e = url_endpoint("record_done", "a");
    e["streams"] = json!(["tag:", "BAD ID", "missing", "a"]);
    let c = with_endpoint(e);
    assert_error(&c, "hooks.endpoints[0].streams[0]", "needs a tag");
    assert_error(&c, "hooks.endpoints[0].streams[1]", "stream id or tag");
    assert_warning(&c, "hooks.endpoints[0].streams[2]", "does not exist");
    assert!(
        !warnings(&c)
            .iter()
            .any(|i| i.path == "hooks.endpoints[0].streams[3]")
    );
}

#[test]
fn a_star_in_allowed_hosts_warns_on_play_redirect() {
    let mut e = url_endpoint("play_redirect", "a");
    e["allowed_hosts"] = json!(["*"]);
    assert_warning(
        &with_endpoint(e),
        "hooks.endpoints[0].allowed_hosts[0]",
        "send the viewer anywhere",
    );
    let mut e = url_endpoint("output_resolve", "a");
    e["allowed_hosts"] = json!(["*"]);
    assert_warning(
        &with_endpoint(e),
        "hooks.endpoints[0].allowed_hosts[0]",
        "send the stream anywhere",
    );
    let mut e = url_endpoint("play_redirect", "a");
    e["allowed_hosts"] = json!(["bad host"]);
    assert_error(
        &with_endpoint(e),
        "hooks.endpoints[0].allowed_hosts[0]",
        "host name",
    );
}

// ---- bindings ----------------------------------------------------------------------------

#[test]
fn backup_select_names_an_input_select_endpoint() {
    let select = |hook: &str| {
        let mut c = two_inputs(vec![
            url_endpoint("input_select", "noc"),
            url_endpoint("play_redirect", "p"),
        ]);
        c["streams"][0]["backup"] = json!({ "select": { "hook": hook } });
        c
    };
    assert_valid(&select("noc"));
    assert_error(&select("nope"), "streams[0].backup.select.hook", "nope");
    assert_error(
        &select("p"),
        "streams[0].backup.select.hook",
        "play_redirect",
    );
    // Disabled: a warning that says what happens instead.
    let mut c = select("noc");
    c["hooks"]["endpoints"][0]["enabled"] = json!(false);
    assert_warning(&c, "streams[0].backup.select.hook", "own rules");
    // Refresh: 0 (events only) or 10..=3600.
    for bad in [1, 9, 3601] {
        let mut c = select("noc");
        c["streams"][0]["backup"]["select"]["refresh_s"] = json!(bad);
        assert_error(&c, "streams[0].backup.select.refresh_s", "between");
    }
    for ok in [0, 10, 3600] {
        let mut c = select("noc");
        c["streams"][0]["backup"]["select"]["refresh_s"] = json!(ok);
        assert_valid(&c);
    }
    // Params are limited as for the other bindings.
    let mut c = select("noc");
    c["streams"][0]["backup"]["select"]["params"] = json!({ "k": "x".repeat(257) });
    assert_error(&c, "streams[0].backup.select.params.k", "at most 256");
    // One input: nothing to choose between.
    let mut c = select("noc");
    c["streams"][0]["inputs"] =
        json!([{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }]);
    assert_warning(&c, "streams[0].backup.select", "one input");
}

#[test]
fn scte35_decide_is_checked() {
    let decide = |d: Value| {
        let mut c = two_inputs(vec![url_endpoint("scte35_decide", "ads")]);
        c["streams"][0]["processing"] = json!({ "scte35": { "decide": d } });
        c
    };
    // It works without `insert`.
    assert_valid(&decide(json!({ "hook": "ads", "slate": "slate" })));
    let c = decide(json!({ "hook": "ads", "slate": "gone" }));
    assert_error(&c, "streams[0].processing.scte35.decide.slate", "gone");
    assert_error(
        &decide(json!({ "hook": "i" })),
        "streams[0].processing.scte35.decide.hook",
        "",
    );
    for bad in [0, 3601] {
        assert_error(
            &decide(json!({ "hook": "ads", "max_break_s": bad })),
            "streams[0].processing.scte35.decide.max_break_s",
            "between",
        );
    }
    assert_valid(&decide(json!({ "hook": "ads", "max_break_s": 3600 })));
    assert_error(
        &decide(json!({ "hook": "ads", "params": { "": "v" } })),
        "streams[0].processing.scte35.decide.params.",
        "param name",
    );
    let mut c = decide(json!({ "hook": "ads" }));
    c["streams"][0]["inputs"] =
        json!([{ "id": "slate", "type": "udp", "address": "239.1.1.1", "port": 5000 }]);
    assert_warning(&c, "streams[0].processing.scte35.decide", "one input");
}

fn cluster(redirect: Value, balancer_role: bool) -> Value {
    let mut c = with_endpoints(vec![
        url_endpoint("play_redirect", "geo"),
        url_endpoint("input_select", "noc"),
    ]);
    c["http"]["listeners"] = json!([
        { "bind": "127.0.0.1:8000" },
        { "bind": "10.0.0.11:8443", "roles": ["cluster"] }
    ]);
    let roles: Vec<&str> = if balancer_role {
        vec!["controller", "balancer"]
    } else {
        vec!["controller", "ingest"]
    };
    c["cluster"] = json!({
        "id": "n1", "secret": "${env:GAMMITY_CLUSTER_SECRET}", "allow_plaintext": true,
        "nodes": [
            { "id": "n1", "url": "http://10.0.0.11:8443", "roles": roles },
            { "id": "n2", "url": "http://10.0.0.12:8443", "play_url": "https://e.example.net",
              "roles": ["deliver"] }
        ],
        "balancer": { "redirect": redirect }
    });
    c
}

#[test]
fn balancer_redirect_names_a_play_redirect_endpoint() {
    assert_valid(&cluster(json!({ "hook": "geo" }), true));
    assert!(
        !warnings(&cluster(json!({ "hook": "geo" }), true))
            .iter()
            .any(|i| i.path.starts_with("cluster.balancer"))
    );
    assert_error(
        &cluster(json!({ "hook": "nope" }), true),
        "cluster.balancer.redirect.hook",
        "nope",
    );
    assert_error(
        &cluster(json!({ "hook": "noc" }), true),
        "cluster.balancer.redirect.hook",
        "input_select",
    );
    // Without a balancer node the hook is never asked.
    assert_warning(
        &cluster(json!({ "hook": "geo" }), false),
        "cluster.balancer.redirect",
        "balancer role",
    );
    let mut c = cluster(json!({ "hook": "geo" }), true);
    c["hooks"]["endpoints"][0]["enabled"] = json!(false);
    assert_warning(
        &c,
        "cluster.balancer.redirect.hook",
        "balancer uses its own choice",
    );
}

#[test]
fn exporter_enrich_names_an_alert_enrich_endpoint() {
    let exporters = |enrich: Value| {
        let mut c = with_endpoints(vec![
            url_endpoint("alert_enrich", "cmdb"),
            url_endpoint("input_select", "noc"),
        ]);
        c["monitoring"] = json!({ "exporters": [
            { "type": "webhook", "id": "w", "url": "https://h.example.net/", "enrich": enrich },
            { "type": "slack", "id": "s", "url": "${env:SLACK}", "enrich": enrich },
            { "type": "telegram", "id": "t", "bot_token": "${env:TG}", "chat_id": "-100123",
              "enrich": enrich },
            { "type": "email", "id": "e", "host": "smtp.example.net", "from": "a@example.net",
              "to": ["b@example.net"], "enrich": enrich },
            { "type": "teams", "id": "tm", "url": "${env:TEAMS}", "enrich": enrich },
            { "type": "pagerduty", "id": "pd", "routing_key": "${env:PD}", "enrich": enrich },
            { "type": "opsgenie", "id": "og", "api_key": "${env:OG}", "enrich": enrich }
        ] });
        c
    };
    assert_valid(&exporters(json!({ "hook": "cmdb", "may_suppress": true })));
    let c = exporters(json!({ "hook": "nope" }));
    let c2 = exporters(json!({ "hook": "noc" }));
    for i in 0..7 {
        assert_error(
            &c,
            &format!("monitoring.exporters[{i}].enrich.hook"),
            "nope",
        );
        assert_error(
            &c2,
            &format!("monitoring.exporters[{i}].enrich.hook"),
            "input_select",
        );
    }
}

// ---- the metadata source -----------------------------------------------------------------

fn metadata_source() -> Value {
    json!({ "type": "metadata", "id": "meta", "hook": "cms" })
}

fn with_metadata(edit: impl FnOnce(&mut Value)) -> Value {
    let mut c = with_endpoints(vec![
        url_endpoint("stream_metadata", "cms"),
        url_endpoint("source_discover", "disc"),
    ]);
    let mut source = metadata_source();
    edit(&mut source);
    c["provisioning"] = json!({ "sources": [source] });
    c
}

#[test]
fn a_minimal_metadata_source_is_valid_and_has_its_defaults() {
    let c = with_metadata(|_| {});
    assert_valid(&c);
    assert!(warnings(&c).is_empty());
    let config = parsed(&c);
    let source = &config.provisioning.sources[0];
    assert_eq!(
        (source.id(), source.kind(), source.hook()),
        ("meta", "metadata", "cms")
    );
    assert!(source.enabled());
    let ProvisioningSource::Metadata(m) = source else {
        panic!()
    };
    assert_eq!(m.refresh_s, 3600);
    assert_eq!(m.apply(), ProvisionApply::Auto);
    assert_eq!(
        m.fields(),
        [
            ProvisionField::Name,
            ProvisionField::Description,
            ProvisionField::Category,
            ProvisionField::Logo,
            ProvisionField::TvgId,
            ProvisionField::ServiceName,
            ProvisionField::Provider
        ]
    );
    assert!(m.streams.is_empty());
    // Defaults are not written back.
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written["provisioning"]["sources"][0], metadata_source());
}

#[test]
fn a_metadata_source_names_a_stream_metadata_endpoint() {
    assert_error(
        &with_metadata(|s| s["hook"] = json!("nope")),
        "provisioning.sources[0].hook",
        "nope",
    );
    assert_error(
        &with_metadata(|s| s["hook"] = json!("disc")),
        "provisioning.sources[0].hook",
        "source_discover",
    );
    assert_error(
        &with_metadata(|s| s["hook"] = json!("")),
        "provisioning.sources[0].hook",
        "required",
    );
    // And a discover source cannot take a stream_metadata endpoint.
    let mut c = with_metadata(|_| {});
    c["streams"] = json!([{ "id": "tpl", "enabled": false }]);
    c["provisioning"]["sources"] =
        json!([{ "type": "discover", "id": "d", "hook": "cms", "template": "tpl" }]);
    assert_error(&c, "provisioning.sources[0].hook", "stream_metadata");
}

#[test]
fn a_metadata_source_never_makes_or_removes_streams() {
    for (key, value) in [
        ("template", json!("tpl")),
        ("id_prefix", json!("x-")),
        ("on_missing", json!("remove")),
        ("max_missing_pct", json!(10)),
        ("ignore", json!(["k"])),
    ] {
        assert_error(
            &with_metadata(|s| s[key] = value.clone()),
            &format!("provisioning.sources[0].{key}"),
            "discover",
        );
    }
    // max_channels is not a key of it at all.
    let mut c = with_metadata(|_| {});
    c["provisioning"]["sources"][0]["max_channels"] = json!(10);
    assert!(gammity_config::parse_value(&c).is_err());
}

#[test]
fn metadata_fields_streams_and_ranges() {
    for field in ["inputs", "tags"] {
        assert_error(
            &with_metadata(|s| s["fields"] = json!(["name", field])),
            "provisioning.sources[0].fields[1]",
            "cannot be owned",
        );
    }
    assert_error(
        &with_metadata(|s| s["fields"] = json!(["name", "name"])),
        "provisioning.sources[0].fields[1]",
        "twice",
    );
    assert_valid(&with_metadata(|s| {
        s["fields"] = json!(["service_name", "provider"])
    }));
    for bad in [1, 59, 604_801] {
        assert_error(
            &with_metadata(|s| s["refresh_s"] = json!(bad)),
            "provisioning.sources[0].refresh_s",
            "between",
        );
    }
    assert_valid(&with_metadata(|s| s["refresh_s"] = json!(0)));
    let c = with_metadata(|s| s["streams"] = json!(["tag:", "missing", "a", "tag:paid"]));
    assert_error(&c, "provisioning.sources[0].streams[0]", "needs a tag");
    assert_warning(&c, "provisioning.sources[0].streams[1]", "does not exist");
    assert_error(
        &with_metadata(|s| s["params"] = json!({ "k": "x".repeat(257) })),
        "provisioning.sources[0].params.k",
        "at most 256",
    );
}

#[test]
fn source_ids_are_unique_across_the_types_and_prefixes_only_among_discover() {
    let mut c = with_metadata(|_| {});
    c["streams"] = json!([{ "id": "tpl", "enabled": false }]);
    c["provisioning"]["sources"] = json!([
        { "type": "discover", "id": "meta", "hook": "disc", "template": "tpl" },
        metadata_source(),
        { "type": "discover", "id": "other", "hook": "disc", "template": "tpl" }
    ]);
    let found = errors(&c);
    assert!(
        found
            .iter()
            .any(|i| i.path == "provisioning.sources[1].id" && i.message.contains("also appears")),
        "{}",
        support::render(&found)
    );
    assert!(!found.iter().any(|i| i.message.contains("prefix")));
}

// ---- redaction ---------------------------------------------------------------------------

fn redaction_sample() -> Value {
    json!({
        "hooks": { "endpoints": [
            { "type": "input_select", "id": "noc", "url": "https://u1:p1@h.example.net/s?token=a",
              "secret": SECRET, "headers": { "X-Api-Key": "k-1" } },
            { "type": "play_redirect", "id": "geo", "url": "https://u2:p2@h.example.net/r?sig=b",
              "secret": SECRET, "headers": { "X-Api-Key": "k-2" }, "allowed_hosts": ["cdn.example.net"] },
            { "type": "stream_metadata", "id": "cms", "url": "https://u3:p3@h.example.net/m?key=c",
              "secret": SECRET, "headers": { "X-Api-Key": "k-3" } },
            { "type": "scte35_decide", "id": "ads",
              "exec": { "file": "ads.py", "env": { "ADS_KEY": "env-4", "OTHER": "${env:OTHER}" } } },
            { "type": "alert_enrich", "id": "cmdb", "url": "https://u5:p5@h.example.net/e?x=d",
              "secret": SECRET, "headers": { "Authorization": "bearer-5" } },
            { "type": "record_done", "id": "archive", "url": "https://u6:p6@h.example.net/a?y=e",
              "secret": SECRET, "headers": { "X-Api-Key": "k-6" }, "streams": ["tag:paid"] },
            { "type": "config_changed", "id": "git", "url": "https://u7:p7@h.example.net/g?z=f",
              "secret": SECRET, "headers": { "X-Api-Key": "k-7" }, "include": "config" }
        ] },
        "provisioning": { "sources": [
            { "type": "metadata", "id": "meta", "hook": "cms",
              "params": { "token": "visible", "key": "also-visible" } }
        ] },
        "streams": [{
            "id": "a",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "backup": { "select": { "hook": "noc", "params": { "token": "visible-2" } } },
            "processing": { "scte35": { "decide": { "hook": "ads", "params": { "key": "visible-3" } } } }
        }]
    })
}

#[test]
fn redaction_covers_every_new_endpoint_type() {
    let mut v = redaction_sample();
    redact(&mut v);
    let e = &v["hooks"]["endpoints"];
    for i in [0, 1, 2, 4, 5, 6] {
        assert_eq!(e[i]["secret"], REDACTED, "endpoint {i}");
    }
    for (i, header) in [
        (0, "X-Api-Key"),
        (1, "X-Api-Key"),
        (2, "X-Api-Key"),
        (4, "Authorization"),
        (5, "X-Api-Key"),
        (6, "X-Api-Key"),
    ] {
        assert_eq!(e[i]["headers"][header], REDACTED, "endpoint {i}");
    }
    assert_eq!(e[0]["url"], "https://***@h.example.net/s?token=***");
    assert_eq!(e[1]["url"], "https://***@h.example.net/r?sig=***");
    assert_eq!(e[2]["url"], "https://***@h.example.net/m?key=***");
    assert_eq!(e[4]["url"], "https://***@h.example.net/e?x=***");
    assert_eq!(e[5]["url"], "https://***@h.example.net/a?y=***");
    assert_eq!(e[6]["url"], "https://***@h.example.net/g?z=***");
    assert_eq!(e[3]["exec"]["env"]["ADS_KEY"], REDACTED);
    assert_eq!(e[3]["exec"]["env"]["OTHER"], "${env:OTHER}");
    // Not secrets: what the operator needs to see.
    assert_eq!(e[1]["allowed_hosts"][0], "cdn.example.net");
    assert_eq!(e[5]["streams"], json!(["tag:paid"]));
    assert_eq!(e[6]["include"], "config");
    // Params stay visible, also when called like a secret.
    assert_eq!(
        v["provisioning"]["sources"][0]["params"]["token"],
        "visible"
    );
    assert_eq!(
        v["provisioning"]["sources"][0]["params"]["key"],
        "also-visible"
    );
    assert_eq!(
        v["streams"][0]["backup"]["select"]["params"]["token"],
        "visible-2"
    );
    assert_eq!(
        v["streams"][0]["processing"]["scte35"]["decide"]["params"]["key"],
        "visible-3"
    );
    let text = v.to_string();
    for secret in [
        SECRET, "k-1", "k-2", "k-3", "k-6", "k-7", "env-4", "bearer-5", "u1", "u2", "u3", "u5",
        "u6", "u7",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

#[test]
fn a_redacted_round_three_config_is_restored() {
    let current = redaction_sample();
    let mut incoming = current.clone();
    redact(&mut incoming);
    assert!(!placeholders(&incoming).is_empty());
    let issues = restore(&mut incoming, &current, "");
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(incoming, current);
}

#[test]
fn the_redaction_sample_is_a_valid_config() {
    // The sample doubles as a parse check of every new type at once.
    let mut c = redaction_sample();
    c["version"] = json!(1);
    c["http"] = json!({ "listeners": [{ "bind": "127.0.0.1:8000" }] });
    c["streams"][0]["inputs"] = json!([
        { "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 },
        { "id": "j", "type": "udp", "address": "239.1.1.2", "port": 5000 }
    ]);
    parsed(&c);
}

// ---- diff --------------------------------------------------------------------------------

fn bound_config() -> Value {
    let mut c = cluster(json!({ "hook": "geo" }), true);
    c["hooks"]["endpoints"] = json!([
        url_endpoint("play_redirect", "geo"),
        url_endpoint("input_select", "noc"),
        url_endpoint("scte35_decide", "ads"),
        url_endpoint("alert_enrich", "cmdb"),
        url_endpoint("stream_metadata", "cms"),
        url_endpoint("record_done", "archive"),
        url_endpoint("config_changed", "git")
    ]);
    c["streams"][0]["inputs"] = json!([
        { "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 },
        { "id": "slate", "type": "udp", "address": "239.1.1.2", "port": 5000 }
    ]);
    c["streams"][0]["backup"] = json!({ "select": { "hook": "noc" } });
    c["streams"][0]["processing"] =
        json!({ "scte35": { "insert": true, "decide": { "hook": "ads", "slate": "slate" } } });
    c["monitoring"] = json!({ "exporters": [
        { "type": "webhook", "id": "w", "url": "https://h.example.net/", "enrich": { "hook": "cmdb" } }
    ] });
    c["provisioning"] = json!({ "sources": [metadata_source()] });
    c
}

#[test]
fn the_bound_config_is_valid() {
    assert_valid(&bound_config());
}

#[test]
fn a_changed_endpoint_or_source_is_applied_live_and_restarts_nothing() {
    let a = bound_config();
    for (edit, section) in [
        (
            (|c: &mut Value| c["hooks"]["endpoints"][0]["cache_s"] = json!(30)) as fn(&mut Value),
            Section::Hooks,
        ),
        (
            |c| c["hooks"]["endpoints"][5]["units"] = json!(["extent"]),
            Section::Hooks,
        ),
        (
            |c| c["hooks"]["endpoints"][6]["include"] = json!("config"),
            Section::Hooks,
        ),
        (
            |c| c["provisioning"]["sources"][0]["apply"] = json!("review"),
            Section::Provisioning,
        ),
    ] {
        let mut b = a.clone();
        edit(&mut b);
        let d = diff(&parsed(&a), &parsed(&b));
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, section);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
    }
}

#[test]
fn a_changed_binding_is_live() {
    let a = bound_config();
    // A stream binding changes only the stream's meta: backup and the scte35 hook apply to
    // the running stream.
    for edit in [
        (|c: &mut Value| c["streams"][0]["backup"]["select"]["refresh_s"] = json!(120))
            as fn(&mut Value),
        |c| c["streams"][0]["backup"]["select"]["params"] = json!({ "site": "ams" }),
        |c| c["streams"][0]["processing"]["scte35"]["decide"]["max_break_s"] = json!(30),
        |c| c["streams"][0]["processing"]["scte35"]["decide"]["params"] = json!({ "m": "nl" }),
        |c| {
            c["streams"][0]["processing"]["scte35"]
                .as_object_mut()
                .unwrap()
                .remove("decide");
        },
    ] {
        let mut b = a.clone();
        edit(&mut b);
        let change = diff(&parsed(&a), &parsed(&b)).stream("a");
        assert_eq!(change, Some(StreamChange::UpdateMeta));
    }
    // The balancer redirect and the exporter enrichment are live sections.
    let mut b = a.clone();
    b["cluster"]["balancer"]["redirect"] = json!({ "hook": "geo2" });
    b["hooks"]["endpoints"]
        .as_array_mut()
        .unwrap()
        .push(url_endpoint("play_redirect", "geo2"));
    let d = diff(&parsed(&a), &parsed(&b));
    assert!(
        d.sections.iter().all(|s| s.action == SectionAction::Live),
        "{d:?}"
    );
    assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
    let mut b = a.clone();
    b["monitoring"]["exporters"][0]["enrich"] = json!({ "hook": "cmdb", "may_suppress": true });
    let d = diff(&parsed(&a), &parsed(&b));
    assert_eq!(d.sections.len(), 1);
    assert_eq!(d.sections[0].section, Section::Monitoring);
    assert_eq!(d.sections[0].action, SectionAction::Live);
    assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
}

#[test]
fn a_decide_binding_does_not_restart_a_stream_that_had_no_scte35_section() {
    let mut a = bound_config();
    a["streams"][0]["processing"] = json!({});
    let mut b = a.clone();
    b["streams"][0]["processing"] = json!({ "scte35": { "decide": { "hook": "ads" } } });
    assert_eq!(
        diff(&parsed(&a), &parsed(&b)).stream("a"),
        Some(StreamChange::UpdateMeta)
    );
    // A change of what the datapath does with the section still restarts the stream.
    let mut c = b.clone();
    c["streams"][0]["processing"]["scte35"]["insert"] = json!(true);
    assert_ne!(
        diff(&parsed(&a), &parsed(&c)).stream("a"),
        Some(StreamChange::UpdateMeta)
    );
}

#[test]
fn resolve_on_a_multiplex_output_is_an_error() {
    let mut c = with_endpoints(vec![url_endpoint("output_resolve", "vault")]);
    c["multiplexes"] = json!([{
        "id": "mux", "tsid": 1, "onid": 1, "bitrate_kbps": 20000,
        "services": [{ "stream": "a", "service_id": 1 }],
        "outputs": [{ "id": "o", "type": "srt", "mode": "caller", "host": "203.0.113.5",
                      "port": 9000, "resolve": { "hook": "vault" } }]
    }]);
    assert_error(&c, "multiplexes[0].outputs[0].resolve", "multiplex");
}
