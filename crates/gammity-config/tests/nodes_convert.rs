//! The converter of the older spelling into `nodes[]` (`nodes::convert_document`): the
//! converted config must resolve to the same machinery as the original, over the examples,
//! the import fixtures, hand-written configs and generated ones, and converting twice must
//! change nothing.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use gammity_config::{
    Config, document, load_value,
    nodes::{Moved, convert_counted, convert_document, resolves_equal},
};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use serde_json::{Value, json};

const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn load(doc: &Value) -> Config {
    load_value(doc)
        .unwrap_or_else(|e| panic!("must load: {e}\n{doc:#}"))
        .config
}

/// Every config file the repo has: the examples and the import fixtures.
fn known_configs() -> Vec<(String, Value)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    for (dir, suffix) in [
        ("examples", ".json"),
        ("crates/gammity-import/tests/fixtures", ".expected.json"),
    ] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(suffix) {
                continue;
            }
            let mut doc: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            // The import fixtures wrap the config: `{ "config": {...}, "report": ... }`.
            if let Some(inner) = doc.get_mut("config").filter(|c| c.is_object()) {
                doc = inner.take();
            }
            out.push((name, doc));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(out.len() >= 20, "the configs were not found");
    out
}

/// Hand-written configs with every list the nodes replace, and the cases around `take`.
fn hand_written() -> Vec<(String, Value)> {
    let link = json!({
        "version": 1,
        "link": {
            "id": "edge-1",
            "peers": [
                { "id": "partner", "key": KEY_A, "streams": { "tags": ["p"] }, "max_streams": 5 },
                { "id": "origin", "key": KEY_B }
            ],
            "upstreams": [
                { "id": "origin", "url": "https://origin.example.net:8443", "peer": "edge-1", "key": KEY_A },
                { "id": "fra", "url": "https://fra.example.net:8443", "peer": "edge-1", "key": KEY_B,
                  "transport": "srt", "enabled": false },
                { "id": "ams", "url": "https://ams.example.net:8443", "peer": "edge-1", "key": KEY_B },
                { "id": "lon", "url": "https://lon.example.net:8443", "peer": "edge-1", "key": KEY_B }
            ],
            "mirrors": [
                { "id": "all", "from": ["origin", "fra"] },
                { "id": "ams-tv", "from": ["ams"], "include": { "tags": ["tv"] },
                  "exclude": { "ids": ["x"] }, "enabled": true, "on_demand": false,
                  "outputs": [{ "type": "hls", "id": "hls" }] },
                { "id": "lon-1", "from": ["lon"] },
                { "id": "lon-2", "from": ["lon"], "include": { "tags": ["news"] } }
            ]
        },
        "ui": { "servers": [{ "name": "Headend B", "url": "https://headend-b.example.net:8000", "token": "t" },
                            { "name": "Headend C", "url": "https://headend-c.example.net:8000" }],
                "review_changes": true }
    });
    let cluster = json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "link", "cluster"] }] },
        "cluster": {
            "id": "a", "secret": SECRET,
            "nodes": [
                { "id": "a", "url": "https://192.0.2.1:8443", "roles": ["controller", "ingest", "deliver"],
                  "api_url": "https://192.0.2.1:8000" },
                { "id": "b", "url": "https://192.0.2.2:8443", "roles": ["deliver"], "zone": "z",
                  "api_url": "https://192.0.2.2:8000/" }
            ],
            "groups": [{ "id": "g", "nodes": ["a", "b"], "roles": ["deliver"] }]
        },
        "link": {
            "id": "a",
            "upstreams": [
                { "id": "up1", "url": "https://up1.example.net:8443", "peer": "a", "key": KEY_A },
                { "id": "up2", "url": "https://up2.example.net:8443", "peer": "a", "key": KEY_B }
            ],
            "mirrors": [
                { "id": "mine", "from": ["up1"], "nodes": ["a"] },
                { "id": "theirs", "from": ["up2"] }
            ]
        },
        "ui": { "servers": [
            { "name": "Node A", "url": "https://192.0.2.1:8000", "token": "${env:TOKEN_A}" },
            { "name": "b", "url": "https://192.0.2.2:8000" },
            { "name": "Elsewhere", "url": "https://198.51.100.7:8000" }
        ] }
    });
    let shared = json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "link", "cluster"] }] },
        "cluster": { "id": "a", "secret": SECRET, "sync": { "share": ["defaults"] },
                     "nodes": [{ "id": "a", "url": "https://192.0.2.1:8443", "roles": ["controller", "deliver"] }] },
        "link": {
            "id": "a",
            "upstreams": [{ "id": "up1", "url": "https://up1.example.net:8443", "peer": "a", "key": KEY_A }],
            "mirrors": [{ "id": "mine", "from": ["up1"], "nodes": ["a"] }]
        }
    });
    let partly = json!({
        "version": 1,
        "link": {
            "upstreams": [{ "id": "hq", "url": "https://hq.example.net:8443", "peer": "e", "key": KEY_A,
                            "take": {} }],
            "mirrors": [{ "id": "extra", "from": ["hq"] }]
        },
        "nodes": [{ "relation": "downstream", "id": "d", "key": KEY_B }]
    });
    vec![
        ("link".to_owned(), link),
        ("cluster".to_owned(), cluster),
        ("shared".to_owned(), shared),
        ("partly".to_owned(), partly),
    ]
}

/// What a conversion must keep, checked on one config.
fn check(name: &str, doc: &Value) -> Moved {
    let before = load(doc);
    let (converted, notes, moved) = convert_counted(doc);
    let after = load(&converted);
    assert!(
        resolves_equal(&before, &after),
        "{name}: the converted config resolves differently\nbefore: {doc:#}\nafter: {converted:#}"
    );
    // The canonical form of the converted config loads to the same config again.
    assert!(
        resolves_equal(&after, &load(&document::canonical(&after))),
        "{name}: the canonical form of the converted config differs"
    );
    // Converting again changes nothing, and reports what stays the same way.
    let (again, again_notes) = convert_document(&converted);
    assert!(
        document::same_order(&again, &converted),
        "{name}: converting twice changed the document:\n{converted:#}\n{again:#}"
    );
    assert_eq!(
        notes.iter().map(|n| &n.message).collect::<Vec<_>>(),
        again_notes.iter().map(|n| &n.message).collect::<Vec<_>>(),
        "{name}"
    );
    if moved.is_empty() {
        assert!(document::same_order(&converted, doc), "{name}");
    }
    moved
}

#[test]
fn the_examples_and_fixtures_convert_without_loss() {
    let mut total = Moved::default();
    for (name, doc) in known_configs().into_iter().chain(hand_written()) {
        let m = check(&name, &doc);
        total.upstreams += m.upstreams;
        total.downstreams += m.downstreams;
        total.neighbors += m.neighbors;
        total.managed += m.managed;
        total.manage += m.manage;
        total.takes += m.takes;
    }
    // The set is not vacuous: every kind of move happened.
    assert!(total.upstreams >= 5, "{total:?}");
    assert!(total.downstreams >= 3, "{total:?}");
    assert!(total.neighbors >= 4, "{total:?}");
    assert!(total.managed >= 3, "{total:?}");
    assert!(total.manage >= 2, "{total:?}");
    assert!(total.takes >= 3, "{total:?}");
}

#[test]
fn what_stays_is_named() {
    let docs = hand_written();
    let get = |name: &str| docs.iter().find(|(n, _)| n == name).unwrap().1.clone();
    // Two rules on one upstream stay; the lone rule of its upstream and the scoped one go.
    let (out, notes) = convert_document(&get("link"));
    let stays: Vec<&str> = notes.iter().map(|n| n.path.as_str()).collect();
    assert_eq!(stays, ["link.mirrors[2]", "link.mirrors[3]"]);
    assert_eq!(out["link"]["mirrors"].as_array().unwrap().len(), 2);
    // Cluster: the rule of this node goes, the one for the deliver nodes stays.
    let (_, notes) = convert_document(&get("cluster"));
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].path, "link.mirrors[1]");
    assert!(notes[0].message.contains("applies to other nodes"));
    // Shared: it stays.
    let (_, notes) = convert_document(&get("shared"));
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("shares link.mirrors"));
    // An upstream that already has a take: its rule stays.
    let (out, notes) = convert_document(&get("partly"));
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("already has a take"));
    assert_eq!(out["nodes"][0]["id"], "hq", "converted entries come first");
    assert_eq!(out["nodes"][1]["id"], "d");
}

#[test]
fn the_check_catches_a_loss() {
    let docs = hand_written();
    let doc = &docs[0].1;
    let before = load(doc);
    let (converted, _) = convert_document(doc);
    let mut lost = converted.clone();
    lost["nodes"][0]["url"] = json!("https://elsewhere.example.net:8443");
    assert!(!resolves_equal(&before, &load(&lost)));
    let mut no_take = converted.clone();
    for node in no_take["nodes"].as_array_mut().unwrap() {
        node.as_object_mut().unwrap().shift_remove("take");
    }
    assert!(!resolves_equal(&before, &load(&no_take)));
    let mut no_server = converted;
    no_server["nodes"].as_array_mut().unwrap().pop();
    assert!(!resolves_equal(&before, &load(&no_server)));
}

#[test]
fn secrets_are_neither_resolved_nor_changed() {
    let doc = json!({
        "version": 1,
        "link": {
            "id": "me",
            "upstreams": [{ "id": "a", "url": "https://a.example.net:8443", "peer": "me",
                            "key": "${env:GAMMITY_TEST_NOT_SET}", "srt_passphrase": "literal-pass-phrase" }],
            "peers": [{ "id": "p", "key": KEY_A, "previous_key": KEY_B }]
        },
        "ui": { "servers": [{ "name": "S", "url": "https://s.example.net:8000", "token": "literal-token" }] }
    });
    let (out, _) = convert_document(&doc);
    let text = out.to_string();
    for secret in [
        "${env:GAMMITY_TEST_NOT_SET}",
        "literal-pass-phrase",
        KEY_A,
        KEY_B,
        "literal-token",
    ] {
        assert_eq!(text.matches(secret).count(), 1, "{secret}: {text}");
    }
}

// ---- generated configs ------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Plan {
    cluster: bool,
    upstreams: usize,
    peers: usize,
    neighbors: usize,
    /// Per dashboard server: whether it names a neighbor's `api_url` (and with a trailing
    /// slash or not).
    servers: Vec<u8>,
    /// Per rule: the upstreams it names, a scope, a selector and whether `enabled` is written.
    rules: Vec<(Vec<usize>, u8, u8, bool)>,
    shared: bool,
    in_nodes: bool,
}

fn plans() -> impl Strategy<Value = Plan> {
    (
        any::<bool>(),
        0usize..5,
        0usize..4,
        1usize..4,
        proptest::collection::vec(0u8..4, 0..5),
        proptest::collection::vec(
            (
                proptest::collection::vec(0usize..5, 1..4),
                0u8..3,
                0u8..3,
                any::<bool>(),
            ),
            0..5,
        ),
        0u8..4,
        any::<bool>(),
    )
        .prop_map(
            |(cluster, upstreams, peers, neighbors, servers, rules, shared, in_nodes)| Plan {
                cluster,
                upstreams,
                peers,
                neighbors,
                servers,
                rules,
                shared: shared == 0,
                in_nodes,
            },
        )
}

fn key(i: usize) -> String {
    char::from(b'a' + u8::try_from(i % 20).unwrap())
        .to_string()
        .repeat(40)
}

fn build(plan: &Plan) -> Value {
    let mut doc = json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "link", "cluster"] }] },
    });
    let own = "n0";
    let mut link = json!({ "id": "me" });
    let upstream = |i: usize| {
        json!({ "id": format!("u{i}"), "url": format!("https://u{i}.example.net:8443"),
                "peer": "me", "key": key(i) })
    };
    // One upstream may already live in nodes[].
    let first_plain = usize::from(plan.in_nodes && plan.upstreams > 0);
    link["upstreams"] = (first_plain..plan.upstreams).map(upstream).collect();
    link["peers"] = (0..plan.peers)
        .map(|i| json!({ "id": format!("p{i}"), "key": key(i + 7), "streams": "all" }))
        .collect();
    if plan.upstreams > 0 {
        let rules: Vec<Value> = plan
            .rules
            .iter()
            .enumerate()
            .map(|(r, (from, scope, selector, enabled))| {
                let mut names: Vec<String> = Vec::new();
                for f in from {
                    let name = format!("u{}", f % plan.upstreams);
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                let mut rule = json!({ "id": format!("r{r}"), "from": names });
                if plan.cluster {
                    match scope {
                        1 => rule["nodes"] = json!([own]),
                        2 => rule["nodes"] = json!(["n0", "n1"]),
                        _ => {}
                    }
                }
                match selector {
                    1 => rule["include"] = json!({ "tags": ["tv"] }),
                    2 => rule["exclude"] = json!({ "ids": ["x"] }),
                    _ => {}
                }
                if *enabled {
                    rule["enabled"] = json!(true);
                }
                rule
            })
            .collect();
        link["mirrors"] = Value::Array(rules);
    }
    doc["link"] = link;
    if plan.cluster {
        let mut cluster = json!({
            "id": own, "secret": SECRET,
            "nodes": (0..plan.neighbors.max(2)).map(|i| json!({
                "id": format!("n{i}"), "url": format!("https://192.0.2.{}:8443", i + 1),
                "roles": ["controller", "deliver"],
                "api_url": format!("https://192.0.2.{}:8000", i + 1) })).collect::<Vec<_>>(),
        });
        if plan.shared {
            cluster["sync"] = json!({ "share": ["defaults"] });
        }
        doc["cluster"] = cluster;
    }
    let neighbors = plan.neighbors.max(2);
    doc["ui"] = json!({ "servers": plan.servers.iter().enumerate().map(|(i, kind)| {
        let mut s = if plan.cluster && *kind >= 2 {
            let slash = if *kind == 3 { "/" } else { "" };
            json!({ "name": format!("Site {i}"),
                    "url": format!("https://192.0.2.{}:8000{slash}", i % neighbors + 1) })
        } else {
            json!({ "name": format!("Site {i}"), "url": format!("https://198.51.100.{i}:8000") })
        };
        if *kind % 2 == 1 {
            s["token"] = json!(format!("${{env:TOKEN_{i}}}"));
        }
        s
    }).collect::<Vec<_>>() });
    if plan.in_nodes && plan.upstreams > 0 {
        let mut node = upstream(0);
        node["relation"] = json!("upstream");
        doc["nodes"] = json!([node]);
    }
    doc
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

    #[test]
    fn a_generated_config_converts_without_loss(plan in plans()) {
        let doc = build(&plan);
        // Only valid configs are the converter's business.
        prop_assume!(load_value(&doc).is_ok());
        check("generated", &doc);
    }
}

#[test]
fn the_generator_makes_configs_that_convert() {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut total = Moved::default();
    let mut valid = 0;
    for _ in 0..200 {
        let plan = plans().new_tree(&mut runner).unwrap().current();
        let doc = build(&plan);
        if load_value(&doc).is_err() {
            continue;
        }
        valid += 1;
        let m = check("generated", &doc);
        total.takes += m.takes;
        total.manage += m.manage;
        total.managed += m.managed;
        total.neighbors += m.neighbors;
    }
    assert!(valid >= 100, "only {valid} generated configs were valid");
    assert!(total.takes >= 20, "{total:?}");
    assert!(total.manage >= 10, "{total:?}");
    assert!(total.managed >= 10, "{total:?}");
    assert!(total.neighbors >= 20, "{total:?}");
}
