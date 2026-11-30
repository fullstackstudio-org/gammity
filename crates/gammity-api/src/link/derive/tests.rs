//! Pure tests of the derivation: filters, precedence, metadata, the part mechanism, the
//! diff it causes and its speed.

use std::sync::Arc;

use gammity_config::diff::StreamChange;
use gammity_config::model::{Config, Input, Output};
use gammity_config::{DerivedPart, Origin, Part, effective};

use super::*;
use crate::dto::{LinkCatalogueEntry, LinkDescriptor, LinkStreamMeta};

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn config(mirrors: &str, streams: &str) -> Arc<Config> {
    let json = format!(
        r#"{{ "version": 1, "link": {{ "upstreams": [
            {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{KEY}" }},
            {{ "id": "fra", "url": "https://fra.example.net", "peer": "edge", "key": "{KEY}" }}
        ], "mirrors": {mirrors} }}, "streams": {streams} }}"#
    );
    Arc::new(gammity_config::load_str(&json).unwrap().config)
}

fn entry(id: &str, category: Option<&str>, tags: &[&str]) -> LinkCatalogueEntry {
    LinkCatalogueEntry {
        id: id.to_owned(),
        generation: 1,
        on_air: true,
        name: Some(format!("Name of {id}")),
        category: category.map(str::to_owned),
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        ..LinkCatalogueEntry::default()
    }
}

fn snapshot(upstreams: &[(&str, Vec<LinkCatalogueEntry>)]) -> LinkSnapshot {
    let mut snap = LinkSnapshot::default();
    for (id, entries) in upstreams {
        snap.upstreams.insert(
            (*id).to_owned(),
            UpstreamSnapshot {
                up: true,
                url: format!("https://{id}.example.net"),
                catalogue: Some(entries.clone()),
                ..UpstreamSnapshot::default()
            },
        );
    }
    snap
}

fn ids(overlay: &Overlay) -> Vec<&str> {
    overlay
        .streams
        .iter()
        .map(|s| s.stream.id.as_str())
        .collect()
}

fn providers(overlay: &Overlay, id: &str) -> Vec<String> {
    let s = overlay.streams.iter().find(|s| s.stream.id == id).unwrap();
    match &s.stream.inputs[0] {
        Input::Gammity(g) => g.from.clone(),
        other => panic!("{other:?}"),
    }
}

const LOCAL: &str = r#"[{ "id": "local", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }],
    "outputs": [{ "type": "http_ts", "id": "http" }] }]"#;

/// Every config of the repo: the examples and the importer's expected configs.
fn repo_configs() -> Vec<(String, Config)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    for dir in ["examples", "crates/gammity-import/tests/fixtures"] {
        for e in std::fs::read_dir(root.join(dir)).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let usable = if dir == "examples" {
                name.ends_with(".json")
            } else {
                name.ends_with(".expected.json")
            };
            if !usable {
                continue;
            }
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let value = value.get("config").cloned().unwrap_or(value);
            let config = gammity_config::load_value(&value).unwrap().config;
            out.push((name, config));
        }
    }
    assert!(out.len() >= 15);
    out
}

#[test]
fn without_link_state_nothing_is_derived_for_any_repo_config() {
    for (name, config) in repo_configs() {
        let overlay = derive(&config, &LinkSnapshot::default(), &DeriveExtra::default());
        assert!(
            overlay.is_empty() && overlay.warnings.is_empty(),
            "{name}: {overlay:?}"
        );
        let config = Arc::new(config);
        let e = effective::merge(&config, &overlay);
        assert!(Arc::ptr_eq(&e.config, &config), "{name}");
        assert!(
            gammity_config::diff(&config, &e.config).is_empty(),
            "{name}"
        );
        // Without a link or cluster section nothing would even be looked at.
        if config.cluster.is_none() && config.link == Default::default() {
            assert!(!is_active(&config), "{name}");
        }
    }
}

#[test]
fn a_rule_derives_every_matching_stream_with_every_matching_upstream() {
    let file = config(
        r#"[{ "id": "news", "from": ["hq", "fra"], "include": { "categories": ["news"] },
              "exclude": { "tags": ["test"] }, "outputs": [{ "type": "hls", "id": "hls" }],
              "on_demand": { "idle_timeout_s": 20 } }]"#,
        LOCAL,
    );
    let snap = snapshot(&[
        (
            "hq",
            vec![
                entry("n1", Some("news"), &[]),
                entry("n2", Some("news"), &["test"]),
                entry("s1", Some("sport"), &[]),
            ],
        ),
        (
            "fra",
            vec![
                entry("n1", Some("news"), &[]),
                entry("n3", Some("news"), &[]),
            ],
        ),
    ]);
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    assert_eq!(ids(&overlay), vec!["n1", "n3"]);
    assert_eq!(providers(&overlay, "n1"), vec!["hq", "fra"]);
    assert_eq!(providers(&overlay, "n3"), vec!["fra"]);
    let n1 = &overlay.streams[0];
    assert_eq!(n1.stream.name.as_deref(), Some("Name of n1"));
    assert_eq!(n1.stream.category.as_deref(), Some("news"));
    assert_eq!(n1.stream.on_demand.as_ref().unwrap().idle_timeout_s, 20);
    assert_eq!(n1.stream.outputs.len(), 1);
    assert_eq!(n1.origin.origin, "link");
    assert_eq!(n1.origin.rule.as_deref(), Some("news"));
    assert_eq!(n1.origin.providers, vec!["hq", "fra"]);
    // The derived stream is a valid stream of the effective config.
    let e = effective::merge(&file, &overlay);
    let issues = gammity_config::validate(&e.config);
    assert!(
        !gammity_config::has_errors(&issues),
        "derived streams validate: {issues:?}"
    );
}

#[test]
fn the_first_rule_wins_and_a_configured_stream_wins_over_a_derived_one() {
    let file = config(
        r#"[{ "id": "first", "from": ["hq"], "include": { "ids": ["a"] } },
            { "id": "second", "from": ["hq", "fra"] }]"#,
        r#"[{ "id": "b", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }] }]"#,
    );
    let snap = snapshot(&[
        ("hq", vec![entry("a", None, &[]), entry("b", None, &[])]),
        (
            "fra",
            vec![entry("a", None, &[]), entry("Bad Id", None, &[])],
        ),
    ]);
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    assert_eq!(ids(&overlay), vec!["a", "b"]);
    let a = &overlay.streams[0];
    assert_eq!(a.origin.rule.as_deref(), Some("first"));
    assert_eq!(
        providers(&overlay, "a"),
        vec!["hq"],
        "only the first rule's upstreams"
    );
    assert!(
        overlay.warnings.iter().any(|w| w.contains("\"Bad Id\"")),
        "{:?}",
        overlay.warnings
    );
    let e = effective::merge(&file, &overlay);
    // The configured `b` stays itself; the clash is a warning naming both.
    assert!(matches!(
        e.config.stream("b").unwrap().inputs[0],
        Input::Udp(_)
    ));
    assert!(e.markers.stream("b").is_none());
    assert!(e.markers.stream("a").is_some());
    assert!(
        e.markers
            .warnings
            .iter()
            .any(|w| w.contains("configured stream \"b\"") && w.contains("mirror rule \"second\"")),
        "{:?}",
        e.markers.warnings
    );
}

#[test]
fn a_rule_without_include_mirrors_everything_and_a_disabled_rule_nothing() {
    let file = config(r#"[{ "id": "all", "from": ["hq"] }]"#, "[]");
    let snap = snapshot(&[("hq", vec![entry("x", None, &[]), entry("y", None, &[])])]);
    assert_eq!(
        ids(&derive(&file, &snap, &DeriveExtra::default())),
        vec!["x", "y"]
    );
    let off = config(
        r#"[{ "id": "all", "from": ["hq"], "enabled": false }]"#,
        "[]",
    );
    assert!(derive(&off, &snap, &DeriveExtra::default()).is_empty());
    // An upstream whose catalogue is unknown derives nothing (yet).
    assert!(derive(&file, &LinkSnapshot::default(), &DeriveExtra::default()).is_empty());
}

#[test]
fn one_stream_added_upstream_starts_exactly_one_stream() {
    let file = config(
        r#"[{ "id": "all", "from": ["hq"], "outputs": [{ "type": "hls", "id": "hls" }] }]"#,
        LOCAL,
    );
    let before = snapshot(&[("hq", vec![entry("x", None, &[])])]);
    let after = snapshot(&[("hq", vec![entry("x", None, &[]), entry("y", None, &[])])]);
    let a = effective::merge(&file, &derive(&file, &before, &DeriveExtra::default()));
    let b = effective::merge(&file, &derive(&file, &after, &DeriveExtra::default()));
    let d = gammity_config::diff(&a.config, &b.config);
    let changed: Vec<_> = d
        .changed_streams()
        .map(|s| (s.id.as_str(), s.change))
        .collect();
    assert_eq!(changed, vec![("y", StreamChange::Add)]);
    // And one that leaves stops exactly that one.
    let d = gammity_config::diff(&b.config, &a.config);
    let changed: Vec<_> = d
        .changed_streams()
        .map(|s| (s.id.as_str(), s.change))
        .collect();
    assert_eq!(changed, vec![("y", StreamChange::Remove)]);
}

fn descriptor(id: &str, meta: LinkStreamMeta) -> Arc<LinkDescriptor> {
    Arc::new(LinkDescriptor {
        v: 1,
        generation: 1,
        stream: LinkStreamMeta {
            id: id.to_owned(),
            ..meta
        },
        ..LinkDescriptor::default()
    })
}

#[test]
fn a_configured_stream_gets_the_metadata_it_leaves_unset() {
    let file = config(
        "[]",
        r#"[{ "id": "ch1", "name": "Local name", "inputs": [{ "type": "gammity", "id": "g", "from": ["fra", "hq"] }] },
            { "id": "ch2", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"], "mirror": { "meta": false } }] }]"#,
    );
    let mut snap = LinkSnapshot::default();
    let meta = LinkStreamMeta {
        name: Some("Upstream name".into()),
        category: Some("news".into()),
        logo_url: Some("file:///etc/passwd".into()),
        tvg_id: Some("ch1.example".into()),
        ..LinkStreamMeta::default()
    };
    snap.upstreams.insert(
        "hq".into(),
        UpstreamSnapshot {
            up: true,
            descriptors: [
                ("ch1".to_owned(), descriptor("ch1", meta.clone())),
                ("ch2".to_owned(), descriptor("ch2", meta)),
            ]
            .into(),
            ..UpstreamSnapshot::default()
        },
    );
    let overlay = derive(&file, &snap, &DeriveExtra::default());
    assert_eq!(overlay.parts.len(), 1, "ch2 does not mirror its metadata");
    let e = effective::merge(&file, &overlay);
    let ch1 = e.config.stream("ch1").unwrap();
    assert_eq!(ch1.name.as_deref(), Some("Local name"), "local wins");
    assert_eq!(ch1.category.as_deref(), Some("news"));
    assert_eq!(ch1.tvg_id.as_deref(), Some("ch1.example"));
    assert_eq!(ch1.logo, None, "only http(s) logos travel");
    assert_eq!(e.markers.parts_of("ch1")[0].kind, "meta");
    assert_eq!(e.markers.parts_of("ch1")[0].origin.providers, vec!["hq"]);
    assert_eq!(
        gammity_config::diff(&file, &e.config).stream("ch1"),
        Some(StreamChange::UpdateMeta)
    );
}

/// The test-only deriver of the part mechanism: a preview output for every configured stream
/// that pulls from upstream `hq` while `hq` is up.
#[derive(Debug)]
struct PreviewDeriver;

impl PartDeriver for PreviewDeriver {
    fn derive(&self, file: &Config, link: &LinkSnapshot) -> Vec<DerivedPart> {
        if !link.upstreams.get("hq").is_some_and(|u| u.up) {
            return Vec::new();
        }
        file.streams
            .iter()
            .filter(|s| {
                s.inputs
                    .iter()
                    .any(|i| matches!(i, Input::Gammity(g) if g.from.iter().any(|f| f == "hq")))
            })
            .map(|s| DerivedPart {
                stream: s.id.clone(),
                part: Part::Output(
                    serde_json::from_str::<Output>(r#"{ "type": "preview", "id": "preview" }"#)
                        .unwrap(),
                ),
                origin: Origin::link("preview of upstream \"hq\"", vec!["hq".into()], None),
            })
            .collect()
    }
}

#[test]
fn a_derived_part_added_to_a_configured_stream_restarts_nothing_else() {
    let file = config(
        "[]",
        r#"[{ "id": "ch1", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"], "mirror": { "meta": false } }],
              "outputs": [{ "type": "http_ts", "id": "http" }] },
            { "id": "other", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }] }]"#,
    );
    let extra = DeriveExtra {
        parts: vec![Arc::new(PreviewDeriver)],
    };
    let down = LinkSnapshot::default();
    let mut up = LinkSnapshot::default();
    up.upstreams.insert(
        "hq".into(),
        UpstreamSnapshot {
            up: true,
            ..UpstreamSnapshot::default()
        },
    );
    let a = effective::merge(&file, &derive(&file, &down, &extra));
    let b = effective::merge(&file, &derive(&file, &up, &extra));
    assert!(Arc::ptr_eq(&a.config, &file));
    assert!(b.markers.output("ch1", "preview").is_some());
    let d = gammity_config::diff(&a.config, &b.config);
    let changed: Vec<_> = d
        .changed_streams()
        .map(|s| (s.id.as_str(), s.change))
        .collect();
    assert_eq!(changed, vec![("ch1", StreamChange::ReconcileOutputs)]);
    assert!(d.sections.is_empty());
    let d = gammity_config::diff(&b.config, &a.config);
    let changed: Vec<_> = d
        .changed_streams()
        .map(|s| (s.id.as_str(), s.change))
        .collect();
    assert_eq!(changed, vec![("ch1", StreamChange::ReconcileOutputs)]);
}

#[test]
fn five_thousand_streams_derive_quickly() {
    let file = config(
        r#"[{ "id": "all", "from": ["hq", "fra"], "exclude": { "tags": ["x"] },
              "outputs": [{ "type": "hls", "id": "hls" }] }]"#,
        LOCAL,
    );
    let entries: Vec<LinkCatalogueEntry> = (0..5000)
        .map(|i| entry(&format!("ch{i:04}"), Some("tv"), &["hd"]))
        .collect();
    let snap = snapshot(&[("hq", entries.clone()), ("fra", entries)]);
    // Warm up, then measure the best of three.
    let _ = derive(&file, &snap, &DeriveExtra::default());
    let mut best = Duration::MAX;
    let mut overlay = Overlay::default();
    for _ in 0..3 {
        let started = std::time::Instant::now();
        overlay = derive(&file, &snap, &DeriveExtra::default());
        best = best.min(started.elapsed());
    }
    assert_eq!(overlay.streams.len(), 5000);
    // 50 ms is the budget of an optimised build; a debug build is several times slower.
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(50)
    };
    assert!(best < budget, "derive took {best:?} (budget {budget:?})");
}

#[test]
fn upstream_package_names_are_taken_over_only_on_opt_in() {
    let mut packaged = entry("p1", None, &[]);
    packaged.packages = vec!["premium".into()];
    let snap = |d: bool| {
        let mut s = snapshot(&[("hq", vec![packaged.clone()])]);
        if d {
            s.upstreams.get_mut("hq").unwrap().descriptors.insert(
                "own".into(),
                descriptor(
                    "own",
                    LinkStreamMeta {
                        packages: vec!["premium".into()],
                        ..LinkStreamMeta::default()
                    },
                ),
            );
        }
        s
    };
    // Default: neither a derived nor a configured stream gets the upstream's packages.
    let off = config(
        r#"[{ "id": "all", "from": ["hq"] }]"#,
        r#"[{ "id": "own", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"] }] }]"#,
    );
    let e = effective::merge(&off, &derive(&off, &snap(true), &DeriveExtra::default()));
    assert!(e.config.stream("p1").unwrap().packages.is_empty());
    assert!(e.config.stream("own").unwrap().packages.is_empty());
    // Opted in on the rule and on the input: both take them over.
    let on = config(
        r#"[{ "id": "all", "from": ["hq"], "mirror": { "packages": true } }]"#,
        r#"[{ "id": "own", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"], "mirror": { "packages": true } }] }]"#,
    );
    let e = effective::merge(&on, &derive(&on, &snap(true), &DeriveExtra::default()));
    assert_eq!(e.config.stream("p1").unwrap().packages, vec!["premium"]);
    assert_eq!(e.config.stream("own").unwrap().packages, vec!["premium"]);
}
