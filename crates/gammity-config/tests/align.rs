//! Cluster alignment (`streams[].align`, `settings.align`): parsing, canonical form,
//! validation, diff, sharing and rename.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use gammity_config::diff::{SectionAction, StreamChange, diff};
use gammity_config::inline::lower;
use gammity_config::model::{AlignRetarget, effective_align};
use gammity_config::shared::Selector;
use gammity_config::{IdKind, load_str, parse_value, rename_id_json};
use serde_json::{Value, json};
use support::{assert_error, assert_valid, assert_warning, base, errors, issues, warnings};

/// A valid two-node cluster config; stream `a` is aligned (`align` given).
fn clustered(align: Value) -> Value {
    let mut c = base();
    c["http"] = json!({ "listeners": [
        { "bind": "127.0.0.1:8000", "roles": ["api", "ui"] },
        { "bind": "127.0.0.1:8443", "roles": ["cluster"] }
    ] });
    c["cluster"] = json!({
        "id": "n1",
        "secret": "0123456789abcdef0123456789abcdef",
        "allow_plaintext": true,
        "nodes": [
            { "id": "n1", "url": "http://127.0.0.1:8443", "roles": ["controller"] },
            { "id": "n2", "url": "http://127.0.0.2:8443" }
        ],
        "groups": [ { "id": "pair", "nodes": ["n1", "n2"] } ]
    });
    c["streams"][0]["align"] = align;
    c
}

fn parsed(v: &Value) -> gammity_config::Config {
    parse_value(v).unwrap()
}

// --- parsing and canonical form -----------------------------------------------------------

#[test]
fn the_example_of_the_plan_parses_and_round_trips() {
    let mut c = clustered(json!({}));
    c["cluster"]["groups"] = json!([{ "id": "ingest", "nodes": ["n1", "n2"] }]);
    c["settings"] = json!({ "align": { "min_s": 2, "max_s": 30 } });
    c["streams"] = json!([
        { "id": "news", "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
          "align": { "with": ["ingest"], "min_s": 3, "max_s": 45 } },
        { "id": "sport", "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.2", "port": 5000 }], "align": {} }
    ]);
    let config = load_str(&c.to_string()).unwrap().config;
    let text = config.to_canonical_json();
    // The defaults of settings.align are not written, the empty section is kept (presence).
    assert!(!text.contains("\"settings\""), "{text}");
    assert!(text.contains("\"align\": {}"), "{text}");
    assert!(text.contains("\"max_s\": 45"), "{text}");
    let again = load_str(&text).unwrap().config;
    assert_eq!(config, again);
    assert_eq!(text, again.to_canonical_json());
}

#[test]
fn explicit_defaults_normalise_to_the_same_bytes() {
    let plain = load_str(&base().to_string()).unwrap().config;
    let mut verbose = base();
    verbose["settings"] = json!({ "align": {
        "min_s": 2, "max_s": 30, "retarget": "auto", "max_bitrate_mbps": 20,
        "tolerance_ms": 100, "slew_ppm": 200, "raise_after_s": 60, "memory_mb": 1024
    } });
    let verbose = load_str(&verbose.to_string()).unwrap().config;
    assert_eq!(plain, verbose);
    assert_eq!(plain.to_canonical_json(), verbose.to_canonical_json());
}

#[test]
fn non_default_settings_survive() {
    let mut c = base();
    c["settings"] = json!({ "align": { "min_s": 5, "retarget": "manual", "slew_ppm": 0 } });
    let config = load_str(&c.to_string()).unwrap().config;
    let text = config.to_canonical_json();
    assert!(text.contains("\"min_s\": 5"), "{text}");
    assert!(text.contains("\"retarget\": \"manual\""), "{text}");
    assert!(text.contains("\"slew_ppm\": 0"), "{text}");
    assert!(!text.contains("max_s"), "{text}");
}

#[test]
fn unknown_align_keys_are_rejected() {
    let mut c = base();
    c["streams"][0]["align"] = json!({ "nope": 1 });
    assert!(parse_value(&c).is_err());
    let mut c = base();
    c["settings"] = json!({ "align": { "nope": 1 } });
    assert!(parse_value(&c).is_err());
}

#[test]
fn the_schema_records_the_defaults() {
    let schema = gammity_config::json_schema();
    let defs = &schema["$defs"]["AlignDefaults"]["properties"];
    assert_eq!(defs["min_s"]["default"], json!(2));
    assert_eq!(defs["max_s"]["default"], json!(30));
    assert_eq!(defs["retarget"]["default"], json!("auto"));
    assert_eq!(defs["max_bitrate_mbps"]["default"], json!(20));
    assert_eq!(defs["tolerance_ms"]["default"], json!(100));
    assert_eq!(defs["slew_ppm"]["default"], json!(200));
    assert_eq!(defs["raise_after_s"]["default"], json!(60));
    assert_eq!(defs["memory_mb"]["default"], json!(1024));
}

// --- validation: errors -------------------------------------------------------------------

#[test]
fn clustered_base_is_valid_without_issues() {
    let c = clustered(json!({ "with": ["n2"] }));
    assert_valid(&c);
    assert!(warnings(&c).is_empty(), "{:?}", warnings(&c));
}

#[test]
fn settings_ranges() {
    for (field, bad) in [
        ("min_s", json!(0)),
        ("min_s", json!(61)),
        ("max_s", json!(1)),
        ("max_s", json!(121)),
        ("max_bitrate_mbps", json!(0)),
        ("max_bitrate_mbps", json!(201)),
        ("tolerance_ms", json!(49)),
        ("tolerance_ms", json!(2001)),
        ("slew_ppm", json!(20_001)),
        ("raise_after_s", json!(9)),
        ("raise_after_s", json!(3601)),
        ("memory_mb", json!(63)),
        ("memory_mb", json!(65_537)),
    ] {
        let mut c = base();
        c["settings"] = json!({ "align": { field: bad } });
        assert_error(&c, &format!("settings.align.{field}"), "must be between");
    }
}

#[test]
fn settings_max_must_exceed_min() {
    let mut c = base();
    c["settings"] = json!({ "align": { "min_s": 10, "max_s": 10 } });
    assert_error(&c, "settings.align.max_s", "must be above min_s");
    c["settings"] = json!({ "align": { "min_s": 10, "max_s": 11 } });
    assert_valid(&c);
}

#[test]
fn stream_ranges() {
    for (field, bad) in [
        ("min_s", json!(0)),
        ("max_s", json!(121)),
        ("max_bitrate_mbps", json!(201)),
        ("tolerance_ms", json!(10)),
        ("slew_ppm", json!(20_001)),
        ("raise_after_s", json!(5)),
    ] {
        let mut c = clustered(json!({}));
        c["streams"][0]["align"] = json!({ field: bad });
        assert_error(&c, &format!("streams[0].align.{field}"), "must be between");
    }
}

#[test]
fn effective_max_must_exceed_effective_min() {
    // The stream writes max_s below the default min_s... min_s 2, max_s 2.
    let mut c = clustered(json!({ "max_s": 2 }));
    assert_error(&c, "streams[0].align.max_s", "must be above min_s");
    // The stream writes min_s above the default max_s: reported on min_s.
    c = clustered(json!({ "min_s": 40 }));
    assert_error(&c, "streams[0].align.min_s", "must be above min_s");
    // Both written: reported on max_s.
    c = clustered(json!({ "min_s": 20, "max_s": 15 }));
    assert_error(&c, "streams[0].align.max_s", "must be above min_s");
    // Settings written and stream inherits: only the settings are reported.
    c = clustered(json!({}));
    c["settings"] = json!({ "align": { "min_s": 30, "max_s": 30 } });
    assert_error(&c, "settings.align.max_s", "must be above min_s");
    assert!(!errors(&c).iter().any(|i| i.path.starts_with("streams[0]")));
}

#[test]
fn with_must_name_nodes_or_groups() {
    let c = clustered(json!({ "with": ["n2", "pair", "ghost"] }));
    assert_error(
        &c,
        "streams[0].align.with[2]",
        "is not a cluster node or group",
    );
    assert_eq!(
        errors(&c)
            .iter()
            .filter(|i| i.path.starts_with("streams[0].align.with"))
            .count(),
        1
    );
}

#[test]
fn with_without_a_cluster_is_an_error() {
    let mut c = base();
    c["streams"][0]["align"] = json!({ "with": ["n2"] });
    assert_error(&c, "streams[0].align.with[0]", "none is defined yet");
}

#[test]
fn with_must_not_name_a_link_upstream() {
    let mut c = clustered(json!({ "with": ["up1"] }));
    c["link"] = json!({ "upstreams": [{ "id": "up1", "url": "https://up.example:8890", "peer": "p", "key": "0123456789abcdef0123456789abcdef" }] });
    assert_error(&c, "streams[0].align.with[0]", "link upstream");
}

#[test]
fn a_rendition_stream_of_a_standalone_transcoder_cannot_be_aligned() {
    let mut c = clustered(json!({}));
    c["streams"] = json!([
        { "id": "src", "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }] },
        { "id": "hd", "align": {},
          "inputs": [{ "id": "t", "type": "transcode", "transcoder": "tc1", "rendition": "hd" }],
          "outputs": [{ "id": "o", "type": "http_ts" }] }
    ]);
    c["transcoders"] = json!([{
        "id": "tc1", "source": "src",
        "renditions": [{ "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 3000 } }]
    }]);
    assert_error(
        &c,
        "streams[1].align",
        "align the source stream src instead",
    );
}

#[test]
fn key_must_be_a_valid_id() {
    for bad in ["Has Upper", "", "a/b", "-x"] {
        let c = clustered(json!({ "key": bad }));
        assert_error(&c, "streams[0].align.key", "not a valid key");
    }
    assert_valid(&clustered(json!({ "key": "news-1" })));
}

#[test]
fn stable_delay_above_max_s_is_an_error() {
    // Explicit delay above the stream's max_s.
    let mut c = clustered(json!({ "max_s": 12 }));
    c["streams"][0]["inputs"][0]["stable"] = json!({ "delay_s": 20 });
    assert_error(
        &c,
        "streams[0].inputs[0].stable.delay_s",
        "never buffers more than align.max_s",
    );
    // The default delay follows min_s (clamped to 10): max_s 5 cannot hold the 10 s buffer.
    let mut c = clustered(json!({ "min_s": 3, "max_s": 5 }));
    c["streams"][0]["inputs"][0]["stable"] = json!({});
    assert_error(
        &c,
        "streams[0].inputs[0].stable.delay_s",
        "never buffers more than align.max_s",
    );
    // A delay equal to max_s leaves no room for the alignment.
    let mut c = clustered(json!({ "max_s": 20 }));
    c["streams"][0]["inputs"][0]["stable"] = json!({ "delay_s": 20 });
    assert_error(
        &c,
        "streams[0].inputs[0].stable.delay_s",
        "never buffers more than align.max_s",
    );
    // Within max_s it is fine (the unwritten max_delay_s stays below max_s).
    let mut c = clustered(json!({ "min_s": 12, "max_s": 20 }));
    c["streams"][0]["inputs"][0]["stable"] = json!({});
    assert_valid(&c);
}

#[test]
fn stable_max_delay_at_or_above_max_s_is_an_error() {
    let mut c = clustered(json!({ "max_s": 30 }));
    c["streams"][0]["inputs"][0]["stable"] = json!({ "delay_s": 10, "max_delay_s": 30 });
    assert_error(
        &c,
        "streams[0].inputs[0].stable.max_delay_s",
        "set stable.max_delay_s to at most 29 s",
    );
    c["streams"][0]["inputs"][0]["stable"] = json!({ "delay_s": 10, "max_delay_s": 29 });
    assert_valid(&c);
}

// --- validation: warnings -----------------------------------------------------------------

#[test]
fn align_without_a_cluster_warns() {
    let mut c = base();
    c["streams"][0]["align"] = json!({});
    assert_valid(&c);
    assert_warning(&c, "streams[0].align", "no cluster section");
}

#[test]
fn with_that_names_only_this_node_warns() {
    let c = clustered(json!({ "with": ["n1"] }));
    assert_valid(&c);
    assert_warning(&c, "streams[0].align.with", "nothing to align with");
}

#[test]
fn on_demand_warns() {
    let mut c = clustered(json!({}));
    c["streams"][0]["on_demand"] = json!({});
    assert_warning(&c, "streams[0].on_demand", "first byte");
}

#[test]
fn hls_without_stable_and_a_short_min_s_warns() {
    let mut c = clustered(json!({ "min_s": 3 }));
    c["streams"][0]["inputs"] =
        json!([{ "id": "h", "type": "hls", "url": "http://example.com/a.m3u8" }]);
    assert_warning(&c, "streams[0].inputs[0]", "bursts");
    let mut c = clustered(json!({ "min_s": 10 }));
    c["streams"][0]["inputs"] =
        json!([{ "id": "h", "type": "hls", "url": "http://example.com/a.m3u8" }]);
    assert!(warnings(&c).is_empty(), "{:?}", warnings(&c));
}

#[test]
fn passthrough_timestamps_warn_that_alignment_folds_them() {
    let mut c = clustered(json!({}));
    c["streams"][0]["processing"] = json!({ "timestamps": "passthrough" });
    assert_warning(
        &c,
        "streams[0].processing.timestamps",
        "timestamps are folded at alignment steps",
    );
}

#[test]
fn a_standby_pair_aligns_without_a_warning() {
    // The active node of the pair decides (Task 13): no warning that it has no effect.
    let mut c = clustered(json!({ "with": ["n2"] }));
    c["cluster"]["standby"] = json!({ "peer": "n2" });
    c["cluster"]["nodes"][0]["roles"] = json!([]);
    c["cluster"]["groups"] = json!([]);
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    let align: Vec<String> = warnings(&c)
        .into_iter()
        .map(|w| w.to_string())
        .filter(|w| w.contains("align"))
        .collect();
    assert!(align.is_empty(), "{align:?}");
}

#[test]
fn worst_case_memory_warns_once_on_the_settings() {
    // 120 s * 200 Mbit/s / 8 = 3000 MB per stream.
    let mut c = clustered(json!({ "max_s": 120, "max_bitrate_mbps": 200 }));
    assert_warning(&c, "settings.align", "1 streams hold 3000 MB");
    assert_eq!(
        warnings(&c)
            .iter()
            .filter(|i| i.path == "settings.align")
            .count(),
        1
    );
    // Within the bound: no warning (30 s * 20 Mbit/s / 8 = 75 MB).
    c["streams"][0]["align"] = json!({});
    assert!(warnings(&c).iter().all(|i| i.path != "settings.align"));
}

#[test]
fn the_memory_budget_is_the_bound_of_the_worst_case_warning() {
    // 3000 MB per stream is fine with a budget of 4096 MB, and warns with the default 1024 MB.
    let mut c = clustered(json!({ "max_s": 120, "max_bitrate_mbps": 200 }));
    c["settings"]["align"]["memory_mb"] = json!(4096);
    assert!(warnings(&c).iter().all(|i| i.path != "settings.align"));
    c["settings"]["align"]["memory_mb"] = json!(1024);
    assert_warning(&c, "settings.align", "settings.align.memory_mb (1024 MB)");
}

// --- inline transcoding -------------------------------------------------------------------

fn inline_config(align: Value) -> Value {
    let mut c = clustered(json!({}));
    c["streams"] = json!([{
        "id": "npo1",
        "align": align,
        "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
        "transcode": { "renditions": [
            { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 3000 } },
            { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } }
        ] },
        "outputs": [{ "id": "o", "type": "hls" }]
    }]);
    c
}

#[test]
fn lowering_gives_align_to_the_source_only() {
    let config = parsed(&inline_config(json!({ "min_s": 4 })));
    let lowered = lower(&std::sync::Arc::new(config));
    let c = &lowered.config;
    let source = c.stream("npo1~source").expect("source part");
    assert!(source.align.is_some());
    assert_eq!(source.align.as_ref().unwrap().min_s, Some(4));
    for s in c.streams.iter().filter(|s| s.id != "npo1~source") {
        assert!(s.align.is_none(), "{} must not be aligned", s.id);
    }
    // The part aligns under the key of its stream.
    let eff = effective_align(source, &c.settings).unwrap();
    assert_eq!(eff.key, "npo1");
    assert_eq!(eff.min_s, 4);
}

#[test]
fn inline_align_issues_show_file_paths() {
    let c = inline_config(json!({ "min_s": 0 }));
    let found = errors(&c);
    assert!(
        found
            .iter()
            .any(|i| i.path == "streams[0].align.min_s" && i.message.contains("must be between")),
        "{found:?}"
    );
    assert!(found.iter().all(|i| !i.path.contains('~')), "{found:?}");
    // A bad `with` and a stable buffer on the source map back as well.
    let mut c = inline_config(json!({ "with": ["ghost"], "max_s": 12 }));
    c["streams"][0]["inputs"][0]["stable"] = json!({ "delay_s": 20 });
    let all = issues(&c);
    assert!(
        all.iter().any(|i| i.path == "streams[0].align.with[0]"),
        "{all:?}"
    );
    assert!(
        all.iter()
            .any(|i| i.path == "streams[0].inputs[0].stable.delay_s"),
        "{all:?}"
    );
    assert!(all.iter().all(|i| !i.path.contains('~')), "{all:?}");
    // A valid inline aligned stream raises nothing about the renditions.
    assert_valid(&inline_config(json!({})));
}

// --- diff ---------------------------------------------------------------------------------

#[test]
fn adding_or_removing_align_restarts_the_stream() {
    let off = parsed(&clustered(json!(null)).tap_remove_align());
    let on = parsed(&clustered(json!({})));
    assert_eq!(diff(&off, &on).streams[0].change, StreamChange::Restart);
    assert_eq!(diff(&on, &off).streams[0].change, StreamChange::Restart);
}

#[test]
fn changing_align_values_is_live() {
    let a = parsed(&clustered(json!({ "min_s": 3 })));
    let b = parsed(&clustered(
        json!({ "min_s": 5, "with": ["n2"], "key": "k", "retarget": "manual" }),
    ));
    assert_eq!(diff(&a, &b).streams[0].change, StreamChange::UpdateMeta);
    assert_eq!(diff(&a, &a).streams[0].change, StreamChange::Unchanged);
}

#[test]
fn changing_settings_align_is_live() {
    let a = parsed(&clustered(json!({})));
    let mut v = clustered(json!({}));
    v["settings"] = json!({ "align": { "max_s": 60 } });
    let b = parsed(&v);
    let d = diff(&a, &b);
    assert_eq!(d.streams[0].change, StreamChange::Unchanged);
    assert_eq!(d.sections.len(), 1);
    assert_eq!(d.sections[0].action, SectionAction::Live);
    assert_eq!(d.sections[0].fields, vec!["settings.align".to_owned()]);
}

trait TapRemoveAlign {
    fn tap_remove_align(self) -> Value;
}

impl TapRemoveAlign for Value {
    fn tap_remove_align(mut self) -> Value {
        self["streams"][0].as_object_mut().unwrap().remove("align");
        self
    }
}

// --- sharing and rename -------------------------------------------------------------------

#[test]
fn settings_align_is_a_shareable_selector() {
    assert_eq!(
        Selector::parse("settings.align").unwrap(),
        vec![Selector::Part("settings", "align".to_owned())]
    );
}

#[test]
fn renaming_a_stream_leaves_an_explicit_key_alone() {
    let mut c = clustered(json!({ "key": "news", "with": ["n2"] }));
    c["streams"][0]["id"] = json!("news");
    rename_id_json(&mut c, &IdKind::Stream, "news", "news2");
    assert_eq!(c["streams"][0]["id"], json!("news2"));
    assert_eq!(c["streams"][0]["align"]["key"], json!("news"));
    assert_eq!(c["streams"][0]["align"]["with"], json!(["n2"]));
}

#[test]
fn retarget_values_parse() {
    let c = parsed(&clustered(json!({ "retarget": "manual" })));
    assert_eq!(
        c.streams[0].align.as_ref().unwrap().retarget,
        Some(AlignRetarget::Manual)
    );
}

#[test]
fn the_documented_example_loads_and_aligns_two_channels() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/align.json");
    let loaded = gammity_config::load_file(path).unwrap();
    assert!(
        loaded.warnings.iter().all(|w| !w.is_error()),
        "{:?}",
        loaded.warnings
    );
    let config = &loaded.config;
    assert_eq!(config.streams.len(), 2);
    let sport = config.streams[1].align.as_ref().unwrap();
    assert_eq!(sport.with, ["dvb-2", "cdn-1"]);
    let news = effective_align(&config.streams[0], &config.settings).unwrap();
    assert_eq!((news.min_s, news.max_s), (3, 45));
    // The servers are written as `nodes[]` and still end up in the cluster.
    assert_eq!(config.cluster.as_ref().unwrap().nodes.len(), 3);
    let text = config.to_canonical_json();
    assert_eq!(config, &load_str(&text).unwrap().config);
}
