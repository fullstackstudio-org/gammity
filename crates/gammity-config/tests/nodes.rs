//! `nodes[]`: parsing, resolution into the runtime lists, the document as written, typed
//! changes, redaction, renames and the diff. The older spelling must resolve to exactly the
//! same config (losslessness).

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use std::path::{Path, PathBuf};

use gammity_config::{
    Config, ConfigStore, Draft, IdKind, Section, document, load_value,
    model::{LinkPeer, Made, Node, TAKE_RULE_PREFIX},
    parse_value, redact, rename_id_json,
};
use serde_json::{Value, json};

const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// A config with one node of every relation (and a mutual pair: upstream and downstream
/// `origin`), in a cluster.
fn every_relation() -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "link", "cluster"] }] },
        "cluster": { "id": "n1", "secret": SECRET },
        "nodes": [
            { "id": "n1", "relation": "neighbor", "url": "https://192.0.2.11:8443",
              "roles": ["controller", "ingest", "deliver"] },
            { "id": "n2", "relation": "neighbor", "url": "https://192.0.2.12:8443",
              "roles": ["deliver"], "api_url": "https://192.0.2.12:8000",
              "manage": { "token": "${env:GAMMITY_TOKEN_N2}" } },
            { "id": "origin", "relation": "upstream", "url": "https://origin.example.net:8443",
              "peer": "edge-1", "key": KEY_A, "srt_passphrase": "passphrase-123",
              "take": { "streams": { "categories": ["tv"] }, "failover": ["backup"],
                        "outputs": [{ "type": "hls", "id": "hls" }] },
              "mirror": { "dvr": "off" } },
            { "id": "backup", "relation": "upstream", "url": "https://backup.example.net:8443",
              "peer": "edge-1", "key": KEY_B },
            { "id": "origin", "relation": "downstream", "key": KEY_B, "previous_key": KEY_A,
              "streams": "all", "share": ["ts", "meta"] },
            { "id": "headend-b", "relation": "managed", "name": "Headend B",
              "url": "https://headend-b.example.net:8000", "token": "plain-token" }
        ]
    })
}

fn load(value: &Value) -> Config {
    load_value(value)
        .unwrap_or_else(|e| panic!("must load: {e}"))
        .config
}

fn ids<T>(list: &[T], id: impl Fn(&T) -> &str) -> Vec<String> {
    list.iter().map(|e| id(e).to_owned()).collect()
}

#[test]
fn every_relation_lands_in_its_runtime_list() {
    let c = load(&every_relation());
    assert_eq!(ids(&c.link.upstreams, |u| &u.id), ["origin", "backup"]);
    assert_eq!(ids(&c.link.peers, |p| &p.id), ["origin"]);
    let cluster = c.cluster.as_ref().unwrap();
    assert_eq!(ids(&cluster.nodes, |n| &n.id), ["n1", "n2"]);
    // `manage` of n2 takes its `api_url`; the managed node its name.
    assert_eq!(ids(&c.ui.servers, |s| &s.name), ["n2", "Headend B"]);
    assert_eq!(c.ui.servers[0].url, "https://192.0.2.12:8000");
    // `take` is one rule `_node_origin` that applies on this node only.
    assert_eq!(c.link.mirrors.len(), 1);
    let rule = &c.link.mirrors[0];
    assert_eq!(rule.id, format!("{TAKE_RULE_PREFIX}origin"));
    assert_eq!(rule.from, ["origin", "backup"]);
    assert_eq!(rule.nodes, ["n1"]);
    assert_eq!(rule.include.as_ref().unwrap().categories, ["tv"]);
    assert_eq!(rule.outputs.len(), 1);
    assert_eq!(rule.node.made().unwrap().path(), "nodes[2].take");
    // Every entry knows where it was written.
    assert_eq!(c.link.peers[0].node.made(), Some(Made::Node(4)));
    assert_eq!(
        c.ui.servers[0].node.made().unwrap().path(),
        "nodes[1].manage"
    );
    assert!(c.is_resolved());
}

#[test]
fn the_canonical_form_is_the_document_and_round_trips() {
    let doc = every_relation();
    let c = load(&doc);
    let canonical = document::canonical(&c);
    // No entry twice: the runtime lists hold only what is written there.
    assert!(canonical.get("link").is_none(), "{canonical}");
    assert!(canonical.get("ui").is_none(), "{canonical}");
    assert!(canonical["cluster"].get("nodes").is_none(), "{canonical}");
    assert_eq!(canonical["nodes"].as_array().unwrap().len(), 6);
    assert_eq!(canonical["nodes"], doc["nodes"]);
    // parse -> canonical -> parse.
    let again = load(&canonical);
    assert_eq!(again, c);
    assert!(resolve_lists_equal(&again, &c));
}

#[test]
fn each_relation_round_trips_alone() {
    let full = every_relation();
    for node in full["nodes"].as_array().unwrap() {
        let mut doc = json!({ "version": 1, "nodes": [node] });
        if node["relation"] == "neighbor" {
            doc["cluster"] = json!({ "id": node["id"], "secret": SECRET });
        }
        let c = parse_value(&doc).unwrap();
        let canonical = document::canonical(&c);
        assert_eq!(canonical, doc, "{node}");
        assert_eq!(parse_value(&canonical).unwrap(), c);
    }
}

#[test]
fn resolving_twice_is_resolving_once() {
    let mut c = load(&every_relation());
    let once = c.clone();
    c.resolve();
    assert_eq!(c, once);
    assert!(resolve_lists_equal(&c, &once));
    c.resolve();
    assert!(resolve_lists_equal(&c, &once));
}

/// Same entries and the same markers in every runtime list.
fn resolve_lists_equal(a: &Config, b: &Config) -> bool {
    fn marks<T: gammity_config::model::Marked>(l: &[T]) -> Vec<Option<Made>> {
        l.iter().map(|e| e.mark().made()).collect()
    }
    let cluster_marks = |c: &Config| c.cluster.as_ref().map(|k| marks(&k.nodes));
    a.link == b.link
        && a.ui == b.ui
        && a.cluster == b.cluster
        && cluster_marks(a) == cluster_marks(b)
        && marks(&a.link.peers) == marks(&b.link.peers)
        && marks(&a.link.upstreams) == marks(&b.link.upstreams)
        && marks(&a.link.mirrors) == marks(&b.link.mirrors)
        && marks(&a.ui.servers) == marks(&b.ui.servers)
}

#[test]
fn unknown_keys_in_a_node_are_reported_at_their_path() {
    let mut doc = every_relation();
    doc["nodes"][3]["kee"] = json!("x");
    let err = parse_value(&doc).unwrap_err().to_string();
    assert!(err.contains("nodes[3].kee"), "{err}");
    let mut doc = every_relation();
    doc["nodes"][2]["take"]["streamz"] = json!("all");
    let err = parse_value(&doc).unwrap_err().to_string();
    assert!(err.contains("nodes[2].take.streamz"), "{err}");
    let mut doc = every_relation();
    doc["nodes"][5]["relation"] = json!("friend");
    assert!(parse_value(&doc).is_err());
}

// ---- typed changes ----------------------------------------------------------------------

fn draft(doc: &Value) -> Draft {
    Draft::new(load(doc), doc.clone())
}

fn peer(id: &str) -> LinkPeer {
    serde_json::from_value(json!({ "id": id, "key": KEY_A })).unwrap()
}

#[test]
fn a_node_added_through_the_helper_lands_in_nodes() {
    let doc = every_relation();
    let mut d = draft(&doc);
    d.add_node(Node::Downstream(peer("partner-1")));
    assert!(d.link.peer("partner-1").is_some());
    let written = d.document().clone();
    let nodes = written["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 7);
    assert_eq!(
        nodes[6],
        json!({ "relation": "downstream", "id": "partner-1", "key": KEY_A })
    );
    assert!(written.get("link").is_none(), "{written}");
    // The rest of the document is untouched, key order included.
    assert!(document::same_order(
        &Value::Array(nodes[..6].to_vec()),
        &doc["nodes"]
    ));
}

#[test]
fn a_typed_change_of_a_resolved_entry_goes_back_into_its_node() {
    let doc = every_relation();
    let mut d = draft(&doc);
    // A key rotation as `link/rotation.rs` makes it: on the runtime list.
    let p = d.link.peers.iter_mut().find(|p| p.id == "origin").unwrap();
    p.previous_key = Some(p.key.clone());
    p.key = gammity_config::Secret::new(KEY_A);
    let written = d.document().clone();
    assert_eq!(written["nodes"][4]["key"], KEY_A);
    assert_eq!(written["nodes"][4]["previous_key"], KEY_B);
    // The upstream with the same id is left alone, and nothing is written to link.peers.
    assert_eq!(written["nodes"][2]["key"], KEY_A);
    assert_eq!(written["nodes"][3]["key"], KEY_B);
    assert!(written.get("link").is_none());
    assert_eq!(d.link.peers.len(), 1);
    assert!(d.config().is_resolved());
}

#[test]
fn a_removed_runtime_entry_removes_its_node() {
    let doc = every_relation();
    let mut d = draft(&doc);
    d.link.upstreams.retain(|u| u.id != "backup");
    d.cluster.as_mut().unwrap().nodes.retain(|n| n.id != "n2");
    let written = d.document().clone();
    let ids: Vec<&str> = written["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["n1", "origin", "origin", "headend-b"]);
    // n2's dashboard entry went with it.
    assert_eq!(d.ui.servers.len(), 1);
}

#[test]
fn a_change_of_the_node_itself_wins_over_its_runtime_entry() {
    let doc = every_relation();
    let mut d = draft(&doc);
    d.link.upstreams[1].enabled = false;
    if let Node::Upstream(u) = &mut d.nodes[3] {
        u.url = "https://backup2.example.net:8443".to_owned();
    }
    let written = d.document().clone();
    assert_eq!(
        written["nodes"][3]["url"],
        "https://backup2.example.net:8443"
    );
    assert!(written["nodes"][3].get("enabled").is_none());
    assert!(!d.link.upstream("backup").unwrap().url.contains("//backup."));
}

#[test]
fn an_entry_pushed_in_the_older_spelling_stays_there() {
    let doc = every_relation();
    let mut d = draft(&doc);
    d.link.peers.push(peer("old-style"));
    let written = d.document().clone();
    assert_eq!(written["link"]["peers"][0]["id"], "old-style");
    assert_eq!(written["nodes"], doc["nodes"]);
    // Entries written in the list come first.
    assert_eq!(ids(&d.link.peers, |p| &p.id), ["old-style", "origin"]);
}

#[test]
fn the_store_writes_a_typed_change_at_nodes() {
    let dir = std::env::temp_dir().join(format!("gammity-nodes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    std::fs::write(&file, document::to_text(&every_relation())).unwrap();
    let store = ConfigStore::open(&file).unwrap();
    store
        .apply_mutation(store.revision().short(), |c: &mut Config| {
            c.add_node(Node::Downstream(peer("partner-1")));
            let up = c
                .link
                .upstreams
                .iter_mut()
                .find(|u| u.id == "backup")
                .unwrap();
            up.enabled = false;
            Ok(())
        })
        .unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["nodes"][6]["id"], "partner-1");
    assert_eq!(written["nodes"][3]["enabled"], false);
    assert!(written.get("link").is_none(), "{text}");
    assert_eq!(store.config().link.peers.len(), 2);
    assert!(store.config().is_resolved());
    std::fs::remove_dir_all(&dir).ok();
}

// ---- redaction --------------------------------------------------------------------------

#[test]
fn every_secret_of_nodes_is_redacted_and_restored_per_relation() {
    let mut doc = every_relation();
    doc["nodes"][1]["manage"]["token"] = json!("manage-token-1");
    let mut shown = doc.clone();
    redact::redact(&mut shown);
    let text = shown.to_string();
    for secret in [
        KEY_A,
        KEY_B,
        "passphrase-123",
        "plain-token",
        "manage-token-1",
    ] {
        assert!(!text.contains(secret), "{secret} is shown: {text}");
    }
    // Every key, passphrase and token, and the cluster secret.
    assert_eq!(redact::placeholders(&shown).len(), 8, "{shown}");
    // Restored by relation and id: the upstream and the downstream `origin` keep their own.
    let issues = redact::restore(&mut shown, &doc, "");
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(shown, doc);
    // The downstream listed before the upstream still gets its own key.
    let mut swapped = doc.clone();
    let list = swapped["nodes"].as_array_mut().unwrap();
    list.swap(2, 4);
    let mut shown = swapped.clone();
    redact::redact(&mut shown);
    assert!(redact::restore(&mut shown, &doc, "").is_empty());
    assert_eq!(shown, swapped);
}

// ---- renames ----------------------------------------------------------------------------

#[test]
fn renaming_an_upstream_follows_into_nodes_and_take() {
    let mut doc = every_relation();
    doc["streams"] =
        json!([{ "id": "s", "inputs": [{ "type": "gammity", "id": "g", "from": ["backup"] }] }]);
    let places = rename_id_json(&mut doc, &IdKind::LinkUpstream, "backup", "fra");
    assert_eq!(places[0], "nodes[backup].id");
    assert_eq!(doc["nodes"][3]["id"], "fra");
    assert_eq!(doc["nodes"][2]["take"]["failover"], json!(["fra"]));
    assert_eq!(doc["streams"][0]["inputs"][0]["from"], json!(["fra"]));
    // The downstream with the id of an upstream is another entry.
    rename_id_json(&mut doc, &IdKind::LinkUpstream, "origin", "ams");
    assert_eq!(doc["nodes"][2]["id"], "ams");
    assert_eq!(doc["nodes"][4]["id"], "origin");
    rename_id_json(&mut doc, &IdKind::LinkPeer, "origin", "partner");
    assert_eq!(doc["nodes"][4]["id"], "partner");
    assert!(parse_value(&doc).is_ok());
}

#[test]
fn renaming_a_neighbor_follows_everywhere() {
    let mut doc = every_relation();
    doc["cluster"]["groups"] = json!([{ "id": "edge", "nodes": ["n1", "n2"] }]);
    doc["cluster"]["transport_rules"] = json!([{ "a": ["n2"], "b": ["edge"], "transport": "srt" }]);
    doc["link"] = json!({ "mirrors": [{ "id": "m", "from": ["n2"], "nodes": ["n2"] }] });
    let places = rename_id_json(&mut doc, &IdKind::ClusterNode, "n2", "n3");
    assert_eq!(places[0], "nodes[n2].id");
    assert_eq!(doc["nodes"][1]["id"], "n3");
    assert_eq!(doc["cluster"]["groups"][0]["nodes"], json!(["n1", "n3"]));
    assert_eq!(doc["cluster"]["transport_rules"][0]["a"], json!(["n3"]));
    assert_eq!(doc["link"]["mirrors"][0]["from"], json!(["n3"]));
    assert_eq!(doc["link"]["mirrors"][0]["nodes"], json!(["n3"]));
    // This server's own id follows too.
    rename_id_json(&mut doc, &IdKind::ClusterNode, "n1", "home");
    assert_eq!(doc["cluster"]["id"], "home");
    assert_eq!(doc["nodes"][0]["id"], "home");
    // And in the older spelling.
    let mut old = json!({ "cluster": { "id": "a", "nodes": [{ "id": "a" }, { "id": "b" }],
                                        "standby": { "peer": "b" } } });
    rename_id_json(&mut old, &IdKind::ClusterNode, "b", "c");
    assert_eq!(old["cluster"]["nodes"][1]["id"], "c");
    assert_eq!(old["cluster"]["standby"]["peer"], "c");
}

// ---- diff -------------------------------------------------------------------------------

#[test]
fn a_node_change_is_listed_and_reaches_the_link_section() {
    let before = load(&every_relation());
    let mut doc = every_relation();
    doc["nodes"][4]["share"] = json!(["ts"]);
    let after = load(&doc);
    let d = gammity_config::diff(&before, &after);
    let nodes = d
        .sections
        .iter()
        .find(|s| s.section == Section::Nodes)
        .unwrap();
    // `origin` is an upstream and a downstream: the field says which.
    assert_eq!(nodes.fields, ["nodes[downstream:origin]"]);
    assert!(d.sections.iter().any(|s| s.section == Section::Link));
    // Nothing changed: nothing listed.
    assert!(
        gammity_config::diff(&before, &before.clone())
            .sections
            .is_empty()
    );
}

// ---- the older spelling: no-op and losslessness -------------------------------------------

/// Every config file the tests know: the examples and the import fixtures.
fn known_configs() -> Vec<(String, Value)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    let mut add = |dir: &Path, keep: &dyn Fn(&str) -> bool| {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if keep(&name) {
                let text = std::fs::read_to_string(&path).unwrap();
                let mut doc: Value = serde_json::from_str(&text).unwrap();
                // The import fixtures wrap the config: `{ "config": {...}, "report": ... }`.
                if let Some(inner) = doc.get_mut("config").filter(|c| c.is_object()) {
                    doc = inner.take();
                }
                // A config already written with `nodes[]` is the other spelling these tests
                // compare against; it is loaded by the example tests.
                if doc
                    .get("nodes")
                    .and_then(Value::as_array)
                    .is_some_and(|n| !n.is_empty())
                {
                    continue;
                }
                out.push((name, doc));
            }
        }
    };
    add(&root.join("examples"), &|n| n.ends_with(".json"));
    add(&root.join("crates/gammity-import/tests/fixtures"), &|n| {
        n.ends_with(".expected.json")
    });
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(out.len() >= 20, "the configs were not found");
    out
}

/// Generated configs in the older spelling with every list the nodes replace.
fn generated_configs() -> Vec<(String, Value)> {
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
                  "transport": "srt", "enabled": false }
            ],
            "mirrors": [{ "id": "all", "from": ["origin", "fra"] }]
        },
        "ui": { "servers": [{ "name": "Headend B", "url": "https://headend-b.example.net:8000", "token": "t" },
                            { "name": "Headend C", "url": "https://headend-c.example.net:8000" }],
                "review_changes": true }
    });
    let cluster = json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "cluster"] }] },
        "cluster": {
            "id": "a", "secret": SECRET,
            "nodes": [
                { "id": "a", "url": "https://192.0.2.1:8443", "roles": ["controller", "ingest", "deliver"] },
                { "id": "b", "url": "https://192.0.2.2:8443", "roles": ["deliver"], "zone": "z" }
            ],
            "groups": [{ "id": "g", "nodes": ["a", "b"], "roles": ["deliver"] }]
        }
    });
    vec![("link".to_owned(), link), ("cluster".to_owned(), cluster)]
}

/// The config in the `nodes[]` spelling: every entry of `link.upstreams`, `link.peers`,
/// `cluster.nodes` and `ui.servers` moved, the same keys plus `relation`.
fn to_nodes(doc: &Value) -> Value {
    let mut out = doc.clone();
    let mut nodes = Vec::new();
    let mut take = |path: &[&str], relation: &str, nodes: &mut Vec<Value>| {
        let mut cur = Some(&mut out);
        for key in &path[..path.len() - 1] {
            cur = cur.and_then(|c| c.get_mut(*key));
        }
        let Some(parent) = cur.and_then(Value::as_object_mut) else {
            return;
        };
        let Some(Value::Array(list)) = parent.shift_remove(path[path.len() - 1]) else {
            return;
        };
        for entry in list {
            let mut node = serde_json::Map::new();
            node.insert("relation".to_owned(), json!(relation));
            let Value::Object(fields) = entry else {
                panic!("not an object");
            };
            for (k, v) in fields {
                if relation == "managed" && k == "name" {
                    node.insert("id".to_owned(), json!(slug(v.as_str().unwrap())));
                }
                node.insert(k, v);
            }
            nodes.push(Value::Object(node));
        }
    };
    take(&["cluster", "nodes"], "neighbor", &mut nodes);
    take(&["link", "upstreams"], "upstream", &mut nodes);
    take(&["link", "peers"], "downstream", &mut nodes);
    take(&["ui", "servers"], "managed", &mut nodes);
    for (section, _) in [("link", ()), ("ui", ())] {
        if out[section]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            out.as_object_mut().unwrap().shift_remove(section);
        }
    }
    if !nodes.is_empty() {
        out["nodes"] = Value::Array(nodes);
    }
    out
}

fn slug(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[test]
fn a_config_without_nodes_resolves_to_exactly_what_it_parsed_to() {
    for (name, doc) in known_configs().into_iter().chain(generated_configs()) {
        // An example written in the `nodes` spelling is not a config without `nodes`.
        if doc.get("nodes").is_some() {
            continue;
        }
        let loaded =
            load_value(&doc).unwrap_or_else(|e| panic!("{name}: a known config must load: {e}"));
        let c = loaded.config;
        assert!(c.nodes.is_empty(), "{name}");
        // Nothing was made: the runtime lists are the parsed lists.
        let made = c.link.peers.iter().any(|e| e.node.is_made())
            || c.link.upstreams.iter().any(|e| e.node.is_made())
            || c.link.mirrors.iter().any(|e| e.node.is_made())
            || c.ui.servers.iter().any(|e| e.node.is_made())
            || c.cluster
                .as_ref()
                .is_some_and(|k| k.nodes.iter().any(|e| e.node.is_made()));
        assert!(!made, "{name}: resolve made entries");
        assert!(c.is_resolved(), "{name}");
        // And the canonical form is unchanged by it.
        assert_eq!(load(&document::canonical(&c)), c, "{name}");
    }
}

#[test]
fn the_nodes_spelling_resolves_to_the_same_config() {
    let mut converted_any = 0;
    let mut relations: std::collections::BTreeMap<String, usize> = Default::default();
    for (name, doc) in known_configs().into_iter().chain(generated_configs()) {
        // Already written in the `nodes` spelling (the examples that follow the docs).
        if doc.get("nodes").is_some() {
            continue;
        }
        let before =
            load_value(&doc).unwrap_or_else(|e| panic!("{name}: a known config must load: {e}"));
        let converted = to_nodes(&doc);
        let Some(nodes) = converted.get("nodes").and_then(Value::as_array) else {
            continue;
        };
        for n in nodes {
            *relations
                .entry(n["relation"].as_str().unwrap().to_owned())
                .or_default() += 1;
        }
        converted_any += 1;
        let after = load_value(&converted)
            .unwrap_or_else(|e| panic!("{name}: the nodes spelling does not load: {e}"));
        let (before, mut after) = (before.config, after.config);
        assert_eq!(after.link, before.link, "{name}");
        assert_eq!(after.cluster, before.cluster, "{name}");
        assert_eq!(after.ui, before.ui, "{name}");
        after.nodes.clear();
        assert_eq!(after, before, "{name}");
        // And the canonical form of the converted config is the converted document.
        let canonical = document::canonical(&load(&converted));
        assert_eq!(load(&canonical), load(&converted), "{name}");
    }
    assert!(
        converted_any >= 3,
        "only {converted_any} configs had entries to convert"
    );
    for relation in ["upstream", "downstream", "neighbor", "managed"] {
        let n = relations.get(relation).copied().unwrap_or(0);
        assert!(
            n >= 2,
            "only {n} {relation} entries were converted: {relations:?}"
        );
    }
}

#[test]
fn take_and_manage_in_the_older_spelling_resolve_too() {
    let doc = json!({
        "version": 1,
        "link": {
            "upstreams": [{ "id": "hq", "url": "https://hq.example.net:8443", "peer": "edge",
                            "key": KEY_A, "take": {},
                            "manage": { "url": "https://hq.example.net:8000", "name": "HQ" } }],
            "peers": [{ "id": "edge-2", "key": KEY_B,
                        "manage": { "url": "https://edge-2.example.net:8000" } }]
        }
    });
    let c = load(&doc);
    assert_eq!(c.link.mirrors.len(), 1);
    assert_eq!(c.link.mirrors[0].id, "_node_hq");
    assert!(
        c.link.mirrors[0].include.is_none(),
        "take {{}} takes every channel"
    );
    assert!(c.link.mirrors[0].nodes.is_empty(), "no cluster: no scope");
    assert_eq!(
        c.link.mirrors[0].node.made().unwrap().path(),
        "link.upstreams[0].take"
    );
    assert_eq!(ids(&c.ui.servers, |s| &s.name), ["HQ", "edge-2"]);
    assert_eq!(document::canonical(&c), doc);
    // A typed change of a made rule is a view: the next resolve makes it again.
    let mut d = draft(&doc);
    d.link.mirrors[0].enabled = false;
    assert_eq!(d.document().clone(), doc);
    assert!(d.link.mirrors[0].enabled);
}

#[test]
fn a_removed_node_and_a_rotated_key_in_one_change_both_land() {
    let doc = every_relation();
    let mut d = draft(&doc);
    // nodes[0] goes on nodes[] itself; the runtime entry of nodes[2] gets a new key.
    d.nodes.remove(0);
    let up = d
        .link
        .upstreams
        .iter_mut()
        .find(|u| u.id == "origin")
        .unwrap();
    up.key = gammity_config::Secret::new(KEY_B);
    let written = d.document().clone();
    let nodes = written["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 5);
    assert_eq!(nodes[0]["id"], "n2");
    assert_eq!(nodes[1]["id"], "origin");
    assert_eq!(nodes[1]["key"], KEY_B);
    assert_eq!(
        nodes[3]["key"], KEY_B,
        "the downstream origin keeps its own"
    );
    assert_eq!(ids(&d.cluster.as_ref().unwrap().nodes, |n| &n.id), ["n2"]);
}

#[test]
fn a_neighbor_waits_for_its_cluster_section() {
    let mut doc = every_relation();
    let cluster = doc
        .as_object_mut()
        .unwrap()
        .shift_remove("cluster")
        .unwrap();
    let c = parse_value(&doc).unwrap();
    assert!(c.cluster.is_none());
    // Not placed: no dashboard entry for n2 either.
    assert_eq!(ids(&c.ui.servers, |s| &s.name), ["Headend B"]);
    let mut d = Draft::new(c, doc.clone());
    // A typed change elsewhere keeps the unplaced neighbors.
    d.link.peers[0].max_streams = 7;
    assert_eq!(d.document()["nodes"].as_array().unwrap().len(), 6);
    // The cluster section arrives later: they are placed then.
    d.cluster = Some(serde_json::from_value(cluster).unwrap());
    let written = d.document().clone();
    assert_eq!(written["nodes"].as_array().unwrap().len(), 6);
    assert_eq!(
        ids(&d.cluster.as_ref().unwrap().nodes, |n| &n.id),
        ["n1", "n2"]
    );
    assert_eq!(ids(&d.ui.servers, |s| &s.name), ["n2", "Headend B"]);
}

#[test]
fn a_runtime_entry_replaced_by_a_new_struct_stays_a_node() {
    let doc = every_relation();
    let mut d = draft(&doc);
    // As code that rebuilds an entry does it: remove, then push a new value with the same id.
    d.link.peers.retain(|p| p.id != "origin");
    let mut fresh = peer("origin");
    fresh.max_streams = 9;
    d.link.peers.push(fresh);
    let written = d.document().clone();
    assert!(written.get("link").is_none(), "{written}");
    assert_eq!(written["nodes"][4]["relation"], "downstream");
    assert_eq!(written["nodes"][4]["max_streams"], 9);
    assert_eq!(written["nodes"][4]["key"], KEY_A);
    assert_eq!(d.link.peers.len(), 1);
}
