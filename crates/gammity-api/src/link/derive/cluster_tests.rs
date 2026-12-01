//! Mirror rules inside a cluster (task 15.5): scope by node and by group, several providers
//! folded into one `gammity` input, a node that leaves the catalogue, and the work a
//! recomputation takes for 5,000 streams on 64 nodes.

use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{Config, Input};

use super::*;
use crate::dto::LinkCatalogueEntry;

/// A cluster of `o1`, `o2` (origins, group `origins`), `e1`, `e2` (deliver, group `edges`)
/// and `x1` (ingest only), seen from node `own`, with the mirror rules `rules`.
fn config(own: &str, rules: &str) -> Arc<Config> {
    let json = format!(
        r#"{{ "version": 1,
            "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}, {{ "bind": "0.0.0.0:9000", "roles": ["cluster"] }}] }},
            "cluster": {{ "id": "{own}", "secret": "cluster-secret-0123456789abcdef-0123", "allow_plaintext": true,
                "nodes": [
                    {{ "id": "o1", "url": "http://127.0.0.1:9001", "roles": ["origin"] }},
                    {{ "id": "o2", "url": "http://127.0.0.1:9002", "roles": ["origin"] }},
                    {{ "id": "e1", "url": "http://127.0.0.1:9003", "roles": ["deliver"] }},
                    {{ "id": "e2", "url": "http://127.0.0.1:9004", "roles": ["deliver"] }},
                    {{ "id": "x1", "url": "http://127.0.0.1:9005", "roles": ["ingest"] }} ],
                "groups": [
                    {{ "id": "origins", "nodes": ["o1", "o2"] }},
                    {{ "id": "edges", "nodes": ["e1", "e2"] }} ] }},
            "link": {{ "mirrors": {rules} }} }}"#
    );
    Arc::new(gammity_config::load_str(&json).unwrap().config)
}

fn entry(id: &str, category: &str) -> LinkCatalogueEntry {
    LinkCatalogueEntry {
        id: id.to_owned(),
        generation: 1,
        on_air: true,
        name: Some(format!("Name of {id}")),
        category: Some(category.to_owned()),
        ..LinkCatalogueEntry::default()
    }
}

fn snap(nodes: &[(&str, &[&str])]) -> LinkSnapshot {
    let mut s = LinkSnapshot::default();
    for (node, ids) in nodes {
        s.upstreams.insert(
            (*node).to_owned(),
            UpstreamSnapshot {
                up: true,
                url: format!("http://{node}.example.net"),
                catalogue: Some(ids.iter().map(|i| entry(i, "tv")).collect()),
                ..UpstreamSnapshot::default()
            },
        );
    }
    s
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

fn run(file: &Config, link: &LinkSnapshot) -> Overlay {
    derive(file, link, &DeriveExtra::default().with_cluster_of(file))
}

const RULE: &str =
    r#"[{ "id": "mirror", "from": ["origins"], "outputs": [{ "type": "hls", "id": "hls" }] }]"#;

#[test]
fn the_default_scope_is_the_deliver_nodes() {
    let link = snap(&[("o1", &["ch1"]), ("o2", &["ch1"])]);
    for (own, derives) in [("e1", true), ("e2", true), ("x1", false), ("o1", false)] {
        let file = config(own, RULE);
        let overlay = run(&file, &link);
        assert_eq!(!ids(&overlay).is_empty(), derives, "{own}");
    }
}

#[test]
fn nodes_scope_a_rule_by_node_and_by_group() {
    let link = snap(&[("o1", &["ch1"]), ("o2", &["ch1"])]);
    let rule =
        |nodes: &str| format!(r#"[{{ "id": "mirror", "from": ["origins"], "nodes": {nodes} }}]"#);
    for (own, nodes, derives) in [
        ("e1", r#"["e1"]"#, true),
        ("e2", r#"["e1"]"#, false),
        ("e2", r#"["edges"]"#, true),
        // The scope wins over the role: x1 is no deliver node but named.
        ("x1", r#"["x1"]"#, true),
        // An origin outside the scope ignores the rule.
        ("o1", r#"["edges"]"#, false),
        ("o1", r#"["origins"]"#, true),
    ] {
        let file = config(own, &rule(nodes));
        let overlay = run(&file, &link);
        assert_eq!(!ids(&overlay).is_empty(), derives, "{own} {nodes}");
    }
}

#[test]
fn a_node_outside_the_scope_never_reads_the_catalogues() {
    let file = config("x1", RULE);
    let set = crate::link::state::mirrored_upstreams(&file);
    assert!(set.is_empty(), "{set:?}");
    let file = config("e1", RULE);
    let mut set: Vec<String> = crate::link::state::mirrored_upstreams(&file)
        .into_iter()
        .collect();
    set.sort();
    // The group stands for its members.
    assert_eq!(set, ["o1", "o2"]);
}

#[test]
fn providers_of_one_stream_fold_into_one_input() {
    let file = config("e1", RULE);
    let link = snap(&[
        ("o1", &["ch1", "only1"]),
        ("o2", &["ch1", "only2"]),
        // Not named by the rule: its streams are not mirrored.
        ("x1", &["other"]),
    ]);
    let overlay = run(&file, &link);
    assert_eq!(ids(&overlay), ["ch1", "only1", "only2"]);
    assert_eq!(providers(&overlay, "ch1"), ["o1", "o2"]);
    assert_eq!(providers(&overlay, "only1"), ["o1"]);
    assert_eq!(providers(&overlay, "only2"), ["o2"]);
    // One stream, one `gammity` input, the rule's outputs, marked as derived.
    let s = &overlay.streams[0];
    assert_eq!(s.stream.inputs.len(), 1);
    assert!(matches!(&s.stream.inputs[0], Input::Gammity(_)));
    assert_eq!(s.stream.outputs.len(), 1);
    assert_eq!(s.origin.providers, ["o1", "o2"]);
    assert_eq!(s.origin.rule.as_deref(), Some("mirror"));
}

#[test]
fn from_may_name_nodes_and_groups_together_and_keeps_its_order() {
    let file = config(
        "e1",
        r#"[{ "id": "m", "from": ["o2", "origins", "e2"], "nodes": ["e1"] }]"#,
    );
    let link = snap(&[("o1", &["ch1"]), ("o2", &["ch1"]), ("e2", &["ch1"])]);
    let overlay = run(&file, &link);
    assert_eq!(providers(&overlay, "ch1"), ["o2", "o1", "e2"]);
}

#[test]
fn a_group_this_node_belongs_to_never_names_this_node() {
    let file = config(
        "e1",
        r#"[{ "id": "m", "from": ["edges"], "nodes": ["edges"] }]"#,
    );
    // The snapshot of a node has no entry for itself, and the rule never asks for one.
    let link = snap(&[("e2", &["ch1"])]);
    let overlay = run(&file, &link);
    assert_eq!(providers(&overlay, "ch1"), ["e2"]);
}

#[test]
fn a_node_that_leaves_the_catalogue_is_dropped_from_the_input() {
    let file = config("e1", RULE);
    let both = snap(&[("o1", &["ch1", "ch2"]), ("o2", &["ch1", "ch2"])]);
    let overlay = run(&file, &both);
    assert_eq!(providers(&overlay, "ch1"), ["o1", "o2"]);
    // o1 stops offering ch1: it is still pulled from o2.
    let less = snap(&[("o1", &["ch2"]), ("o2", &["ch1", "ch2"])]);
    let overlay = run(&file, &less);
    assert_eq!(providers(&overlay, "ch1"), ["o2"]);
    assert_eq!(providers(&overlay, "ch2"), ["o1", "o2"]);
    // o2 leaves too: the stream is gone.
    let none = snap(&[("o1", &["ch2"]), ("o2", &["ch2"])]);
    assert_eq!(ids(&run(&file, &none)), ["ch2"]);
    // A node whose catalogue is not read (yet) offers nothing.
    let mut unread = both;
    unread.upstreams.get_mut("o1").unwrap().catalogue = None;
    let overlay = run(&file, &unread);
    assert_eq!(providers(&overlay, "ch1"), ["o2"]);
}

#[test]
fn filters_and_the_first_matching_rule_work_across_providers() {
    let file = config(
        "e1",
        r#"[{ "id": "news", "from": ["origins"], "include": { "categories": ["news"] } },
            { "id": "rest", "from": ["o2"], "exclude": { "ids": ["skip"] } }]"#,
    );
    let mut link = snap(&[("o1", &["a", "skip"]), ("o2", &["a", "b", "skip"])]);
    for node in ["o1", "o2"] {
        let cat = link
            .upstreams
            .get_mut(node)
            .unwrap()
            .catalogue
            .as_mut()
            .unwrap();
        for e in cat.iter_mut().filter(|e| e.id == "a") {
            e.category = Some("news".into());
        }
    }
    let overlay = run(&file, &link);
    // `a` belongs to the first rule with both providers; `b` to the second.
    assert_eq!(ids(&overlay), ["a", "b"]);
    assert_eq!(providers(&overlay, "a"), ["o1", "o2"]);
    assert_eq!(providers(&overlay, "b"), ["o2"]);
    let origin = |id: &str| {
        overlay
            .streams
            .iter()
            .find(|s| s.stream.id == id)
            .unwrap()
            .origin
            .rule
            .clone()
    };
    assert_eq!(origin("a").as_deref(), Some("news"));
    assert_eq!(origin("b").as_deref(), Some("rest"));
}

#[test]
fn a_configured_stream_wins_over_the_derived_one_inside_a_cluster() {
    let json = r#"{ "version": 1,
            "http": { "listeners": [{ "bind": "127.0.0.1:8000" }, { "bind": "0.0.0.0:9000", "roles": ["cluster"] }] },
            "cluster": { "id": "e1", "secret": "cluster-secret-0123456789abcdef-0123", "allow_plaintext": true,
                "nodes": [{ "id": "e1", "url": "http://127.0.0.1:9003", "roles": ["deliver"] },
                          { "id": "o1", "url": "http://127.0.0.1:9001" }] },
            "link": { "mirrors": [{ "id": "m", "from": ["o1"] }] },
            "streams": [{ "id": "ch1", "inputs": [{ "type": "udp", "id": "in", "address": "239.0.0.1", "port": 1234 }] }] }"#;
    let file = Arc::new(gammity_config::load_str(json).unwrap().config);
    let link = snap(&[("o1", &["ch1", "ch2"])]);
    let overlay = run(&file, &link);
    let effective = gammity_config::effective::merge(&file, &overlay);
    let ids: Vec<&str> = effective
        .config
        .streams
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(ids, ["ch1", "ch2"]);
    assert!(matches!(
        effective.config.stream("ch1").unwrap().inputs[0],
        Input::Udp(_)
    ));
}

#[test]
fn five_thousand_streams_on_sixty_four_nodes_derive_in_bounded_time() {
    // This node is `n0`; 63 other nodes all offer the same 5,000 streams, so every stream
    // folds 63 providers into one input (the worst case for the fold).
    let nodes: Vec<String> = (0..64).map(|i| format!("n{i}")).collect();
    let node_list: Vec<String> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            format!(
                r#"{{ "id": "{n}", "url": "http://127.0.0.1:{}", "roles": ["deliver"] }}"#,
                9100 + i
            )
        })
        .collect();
    let json = format!(
        r#"{{ "version": 1,
            "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}, {{ "bind": "0.0.0.0:9000", "roles": ["cluster"] }}] }},
            "cluster": {{ "id": "n0", "secret": "cluster-secret-0123456789abcdef-0123", "allow_plaintext": true,
                "nodes": [{}], "groups": [{{ "id": "all", "nodes": {} }}] }},
            "link": {{ "mirrors": [{{ "id": "all", "from": ["all"], "exclude": {{ "tags": ["x"] }},
                "outputs": [{{ "type": "hls", "id": "hls" }}] }}] }} }}"#,
        node_list.join(","),
        serde_json::to_string(&nodes).unwrap(),
    );
    let file = Arc::new(gammity_config::load_str(&json).unwrap().config);
    let entries: Vec<LinkCatalogueEntry> = (0..5000)
        .map(|i| entry(&format!("ch{i:04}"), "tv"))
        .collect();
    let mut link = LinkSnapshot::default();
    for n in nodes.iter().skip(1) {
        link.upstreams.insert(
            n.clone(),
            UpstreamSnapshot {
                up: true,
                url: format!("http://{n}.example.net"),
                catalogue: Some(entries.clone()),
                ..UpstreamSnapshot::default()
            },
        );
    }
    let extra = DeriveExtra::default().with_cluster_of(&file);
    let _ = derive(&file, &link, &extra);
    let mut best = Duration::MAX;
    let mut overlay = Overlay::default();
    for _ in 0..3 {
        let started = std::time::Instant::now();
        overlay = derive(&file, &link, &extra);
        best = best.min(started.elapsed());
    }
    eprintln!("derive of 5000 streams over 63 nodes: {best:?}");
    assert_eq!(overlay.streams.len(), 5000);
    assert_eq!(providers(&overlay, "ch0000").len(), 63);
    // 315,000 catalogue entries in one pass; a debug build is several times slower.
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(3000)
    } else {
        Duration::from_millis(250)
    };
    assert!(best < budget, "derive took {best:?} (budget {budget:?})");
}
