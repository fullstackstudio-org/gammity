//! Converting the older spelling of the other servers into `nodes[]`.
//!
//! [`convert_document`] works on the config document as it is written (not on a parsed
//! config), so key order, written defaults, `$schema`, `${env:...}` references and literal
//! secrets survive exactly. It never resolves or prints a secret: every value it moves is
//! copied as it is.
//!
//! | From | To |
//! | --- | --- |
//! | `link.upstreams[i]` | `nodes[]` with `relation: "upstream"`, the same keys |
//! | `link.peers[i]` | `nodes[]` with `relation: "downstream"`, the same keys |
//! | `cluster.nodes[i]` | `nodes[]` with `relation: "neighbor"`, the same keys |
//! | `ui.servers[i]` | `manage` on the neighbor whose `api_url` it names, else `nodes[]` with `relation: "managed"` |
//! | `link.mirrors[i]` | `take` on its upstream, when the rule is this server's own and the only one that names that upstream |
//!
//! What stays is reported as a [`Note`]: a mirror rule that is shared through the cluster, that
//! applies to other nodes, or that shares its upstreams with another rule. Converted entries
//! are put in front of the entries that already are in `nodes[]`, so the order of every
//! runtime list stays what it was.
//!
//! Losslessness is a test, not a promise: [`resolves_equal`] is the check, and the CLI runs it
//! before it writes anything.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::model::{Config, TAKE_RULE_PREFIX};

/// Something the conversion left as it was, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// Where it is written (`link.mirrors[1]`).
    pub path: String,
    /// What stays and why, in operator words.
    pub message: String,
}

/// What a conversion moved, for the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Moved {
    /// Entries of `link.upstreams` that became `upstream` nodes.
    pub upstreams: usize,
    /// Entries of `link.peers` that became `downstream` nodes.
    pub downstreams: usize,
    /// Entries of `cluster.nodes` that became `neighbor` nodes.
    pub neighbors: usize,
    /// Entries of `ui.servers` that became `managed` nodes.
    pub managed: usize,
    /// Entries of `ui.servers` that became the `manage` of a neighbor.
    pub manage: usize,
    /// Mirror rules that became the `take` of an upstream.
    pub takes: usize,
}

impl Moved {
    /// Whether anything moved.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// How many entries of `nodes[]` were made.
    #[must_use]
    pub fn nodes(&self) -> usize {
        self.upstreams + self.downstreams + self.neighbors + self.managed
    }
}

/// Converts `doc`: the new document and the notes. A document that has nothing to convert
/// comes back unchanged, and converting the result again changes nothing.
#[must_use]
pub fn convert_document(doc: &Value) -> (Value, Vec<Note>) {
    let (out, notes, _) = convert_counted(doc);
    (out, notes)
}

/// Like [`convert_document`], with what moved.
#[must_use]
pub fn convert_counted(doc: &Value) -> (Value, Vec<Note>, Moved) {
    let mut out = doc.clone();
    let mut notes = Vec::new();
    let mut moved = Moved::default();
    let Some(root) = out.as_object_mut() else {
        return (out, notes, moved);
    };
    let anchor = root
        .keys()
        .position(|k| matches!(k.as_str(), "link" | "cluster" | "ui"));
    let cluster = ClusterFacts::of(root);

    // Entries that are already in nodes[], then the older lists.
    let mut existing: Vec<Value> = match root.get("nodes") {
        Some(Value::Array(list)) => list.clone(),
        _ => Vec::new(),
    };
    let upstreams = drain(root, "link", "upstreams", &mut notes);
    let peers = drain(root, "link", "peers", &mut notes);
    let neighbors = drain(root, "cluster", "nodes", &mut notes);
    let servers = drain(root, "ui", "servers", &mut notes);

    let mut converted: Vec<Value> = Vec::new();
    moved.upstreams = upstreams.len();
    moved.downstreams = peers.len();
    moved.neighbors = neighbors.len();
    for (relation, list) in [
        ("upstream", upstreams),
        ("downstream", peers),
        ("neighbor", neighbors),
    ] {
        converted.extend(list.into_iter().map(|e| node(relation, e)));
    }

    // Mirror rules that are an upstream's `take`.
    let mut all: Vec<&mut Value> = converted.iter_mut().chain(existing.iter_mut()).collect();
    moved.takes = convert_rules(root, &cluster, &mut all, &mut notes);

    // ui.servers: the `manage` of a neighbor, or a managed node.
    let mut taken_ids: HashSet<String> = converted
        .iter()
        .chain(existing.iter())
        .filter_map(|n| n.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut managed = Vec::new();
    for (j, server) in servers.into_iter().enumerate() {
        let mut all: Vec<&mut Value> = converted.iter_mut().chain(existing.iter_mut()).collect();
        if attach_manage(&server, &mut all) {
            moved.manage += 1;
            continue;
        }
        let name = server.get("name").and_then(Value::as_str);
        let Some(name) = name else {
            notes.push(Note {
                path: format!("ui.servers[{j}]"),
                message: "has no name; it stays where it is".to_owned(),
            });
            continue;
        };
        let id = unique_id(name, &mut taken_ids);
        let mut entry = Map::new();
        entry.insert("id".to_owned(), Value::String(id));
        entry.extend(server);
        managed.push(node("managed", entry));
    }
    moved.managed = managed.len();
    converted.extend(managed);

    if moved.is_empty() {
        return (doc.clone(), notes, moved);
    }
    let mut nodes = converted;
    nodes.extend(existing);
    // Only a list something was taken from can be empty now; a list the file wrote as `[]`
    // stays as it is.
    for (taken, section, key) in [
        (moved.upstreams, "link", "upstreams"),
        (moved.downstreams, "link", "peers"),
        (moved.neighbors, "cluster", "nodes"),
        (moved.manage + moved.managed, "ui", "servers"),
        (moved.takes, "link", "mirrors"),
    ] {
        if taken > 0 {
            prune(root, section, key);
        }
    }
    for section in ["link", "ui"] {
        if root
            .get(section)
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            root.shift_remove(section);
        }
    }
    if root.contains_key("nodes") {
        root.insert("nodes".to_owned(), Value::Array(nodes));
    } else {
        let at = anchor.unwrap_or(root.len()).min(root.len());
        root.shift_insert(at, "nodes".to_owned(), Value::Array(nodes));
    }
    (out, notes, moved)
}

/// An entry of `nodes[]`: `relation` first, then the keys of the entry.
fn node(relation: &str, entry: Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("relation".to_owned(), Value::String(relation.to_owned()));
    out.extend(entry);
    Value::Object(out)
}

/// Takes the object entries out of `root[section][key]`. Entries that are not objects (or
/// that already name a `relation`) stay, with a note.
fn drain(
    root: &mut Map<String, Value>,
    section: &str,
    key: &str,
    notes: &mut Vec<Note>,
) -> Vec<Map<String, Value>> {
    let Some(Value::Array(list)) = root
        .get_mut(section)
        .and_then(Value::as_object_mut)
        .and_then(|s| s.get_mut(key))
    else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    let mut kept = Vec::new();
    for (i, entry) in std::mem::take(list).into_iter().enumerate() {
        match entry {
            Value::Object(map) if !map.contains_key("relation") => taken.push(map),
            other => {
                notes.push(Note {
                    path: format!("{section}.{key}[{i}]"),
                    message: "is not an entry gammity writes; it stays where it is".to_owned(),
                });
                kept.push(other);
            }
        }
    }
    *list = kept;
    taken
}

/// Removes `root[section][key]` when its list is empty.
fn prune(root: &mut Map<String, Value>, section: &str, key: &str) {
    let Some(section) = root.get_mut(section).and_then(Value::as_object_mut) else {
        return;
    };
    if section
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        section.shift_remove(key);
    }
}

// ---- mirror rules -> take ---------------------------------------------------------------

/// What the conversion needs to know about the cluster.
struct ClusterFacts {
    /// This server's id in the cluster, when there is a `cluster` section.
    own: Option<String>,
    /// Every id of its nodes and groups (a mirror rule's `from` may name them).
    names: HashSet<String>,
    /// Whether it shares `link.mirrors` (or the defaults that include them) through the
    /// controller.
    shares_mirrors: bool,
}

impl ClusterFacts {
    fn of(root: &Map<String, Value>) -> Self {
        let Some(cluster) = root.get("cluster").and_then(Value::as_object) else {
            return Self {
                own: None,
                names: HashSet::new(),
                shares_mirrors: false,
            };
        };
        let ids = |list: Option<&Value>| -> Vec<String> {
            list.and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|e| e.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        };
        let own = cluster
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default();
        let mut names: HashSet<String> = HashSet::new();
        names.extend(ids(cluster.get("nodes")));
        names.extend(ids(cluster.get("groups")));
        names.extend(
            root.get("nodes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|n| n.get("relation").and_then(Value::as_str) == Some("neighbor"))
                .filter_map(|n| n.get("id").and_then(Value::as_str).map(str::to_owned)),
        );
        names.insert(own.clone());
        // Any share of the link section, or of the defaults, counts: it is a conservative
        // reading of what `exclude` may take out again.
        let shares = |sync: Option<&Value>| {
            sync.and_then(|s| s.get("share"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|s| {
                    let s = s.trim();
                    s == "defaults" || s.starts_with("link")
                })
        };
        let shares_mirrors = shares(cluster.get("sync"))
            || cluster
                .get("groups")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|g| shares(g.get("sync")));
        Self {
            own: Some(own),
            names,
            shares_mirrors,
        }
    }
}

/// The keys a mirror rule may have and `take` has a place for.
const RULE_KEYS: [&str; 12] = [
    "id",
    "from",
    "nodes",
    "include",
    "exclude",
    "on_demand",
    "outputs",
    "play",
    "dvr",
    "mirror",
    "enabled",
    "filter",
];

/// Turns the mirror rules that are an upstream's `take` into one, on the entry of the
/// upstream in `entries`. Returns how many.
fn convert_rules(
    root: &mut Map<String, Value>,
    cluster: &ClusterFacts,
    entries: &mut [&mut Value],
    notes: &mut Vec<Note>,
) -> usize {
    let Some(Value::Array(rules)) = root
        .get_mut("link")
        .and_then(Value::as_object_mut)
        .and_then(|l| l.get_mut("mirrors"))
    else {
        return 0;
    };
    // How often each id of an upstream is the id of an upstream node; ids written twice are
    // not told apart.
    let mut upstream_count: HashMap<String, usize> = HashMap::new();
    for entry in entries.iter() {
        if entry.get("relation").and_then(Value::as_str) == Some("upstream")
            && let Some(id) = entry.get("id").and_then(Value::as_str)
        {
            *upstream_count.entry(id.to_owned()).or_default() += 1;
        }
    }
    // How many rules name each id.
    let mut named: HashMap<String, usize> = HashMap::new();
    for rule in rules.iter() {
        for id in from_of(rule).into_iter().flatten().collect::<HashSet<_>>() {
            *named.entry(id.to_owned()).or_default() += 1;
        }
    }
    let mut keep = Vec::new();
    let mut count = 0;
    for (i, rule) in std::mem::take(rules).into_iter().enumerate() {
        match rule_to_take(&rule, cluster, &upstream_count, &named, entries) {
            Ok((target, take)) => {
                if let Some(entry) = entries
                    .iter_mut()
                    .find(|e| is_upstream(e, &target))
                    .and_then(|e| e.as_object_mut())
                {
                    entry.insert("take".to_owned(), Value::Object(take));
                    count += 1;
                    continue;
                }
                keep.push(rule);
            }
            Err(why) => {
                notes.push(Note {
                    path: format!("link.mirrors[{i}]"),
                    message: format!("stays a mirror rule: {why}"),
                });
                keep.push(rule);
            }
        }
    }
    *rules = keep;
    count
}

fn is_upstream(entry: &Value, id: &str) -> bool {
    entry.get("relation").and_then(Value::as_str) == Some("upstream")
        && entry.get("id").and_then(Value::as_str) == Some(id)
}

/// The names of a rule's `from`, when it is a list of strings.
fn from_of(rule: &Value) -> Option<Vec<&str>> {
    rule.get("from")?
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect()
}

/// The upstream a rule is the `take` of, and the `take`; or why it stays.
fn rule_to_take(
    rule: &Value,
    cluster: &ClusterFacts,
    upstream_count: &HashMap<String, usize>,
    named: &HashMap<String, usize>,
    entries: &[&mut Value],
) -> Result<(String, Map<String, Value>), String> {
    let Value::Object(map) = rule else {
        return Err("it is not a rule".to_owned());
    };
    if let Some(key) = map.keys().find(|k| !RULE_KEYS.contains(&k.as_str())) {
        return Err(format!(
            "it has the key `{key}`, which a take does not have"
        ));
    }
    if map
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with(TAKE_RULE_PREFIX))
    {
        return Err("its id is reserved for the rule of a take".to_owned());
    }
    if cluster.shares_mirrors {
        return Err("the cluster shares link.mirrors, and a take is this server's own".to_owned());
    }
    let from = from_of(rule)
        .filter(|f| !f.is_empty())
        .ok_or_else(|| "its `from` is not a list of names".to_owned())?;
    let scope = map.get("nodes").and_then(Value::as_array);
    match (&cluster.own, scope) {
        (None, None) => {}
        (None, Some(list)) if list.is_empty() => {}
        (Some(own), Some(list)) if list.len() == 1 && list[0].as_str() == Some(own) => {}
        (Some(_), _) => {
            return Err(
                "in a cluster a take applies on this node only, and this rule applies to other nodes (or to the nodes with the role deliver)"
                    .to_owned(),
            );
        }
        (None, Some(_)) => {
            return Err("it names nodes, and there is no cluster".to_owned());
        }
    }
    let mut seen = HashSet::new();
    for id in &from {
        if !seen.insert(*id) {
            return Err(format!("it names `{id}` twice"));
        }
        if cluster.names.contains(*id) {
            return Err(format!("`{id}` is also a node or group of the cluster"));
        }
        if upstream_count.get(*id).copied().unwrap_or(0) != 1 {
            return Err(format!(
                "`{id}` is not (exactly one) upstream written in this file"
            ));
        }
        if named.get(*id).copied().unwrap_or(0) != 1 {
            return Err(format!(
                "another rule names `{id}` too; a take is the only rule of its upstream"
            ));
        }
    }
    let target = from[0].to_owned();
    if entries
        .iter()
        .any(|e| is_upstream(e, &target) && e.get("take").is_some())
    {
        return Err(format!("`{target}` already has a take"));
    }
    let mut take = Map::new();
    for (key, value) in map {
        match key.as_str() {
            "id" | "nodes" => {}
            "from" => {
                if from.len() > 1 {
                    take.insert(
                        "failover".to_owned(),
                        Value::Array(
                            from[1..]
                                .iter()
                                .map(|s| Value::String((*s).to_owned()))
                                .collect(),
                        ),
                    );
                }
            }
            "include" => {
                if !value.is_null() {
                    take.insert("streams".to_owned(), value.clone());
                }
            }
            _ => {
                if !value.is_null() {
                    take.insert(key.clone(), value.clone());
                }
            }
        }
    }
    Ok((target, take))
}

// ---- ui.servers -> manage ---------------------------------------------------------------

/// Makes `server` the `manage` of the neighbor whose `api_url` it names. Returns whether it
/// did.
fn attach_manage(server: &Map<String, Value>, entries: &mut [&mut Value]) -> bool {
    if server
        .keys()
        .any(|k| !matches!(k.as_str(), "name" | "url" | "token"))
    {
        return false;
    }
    let (Some(name), Some(url)) = (
        server.get("name").and_then(Value::as_str),
        server.get("url").and_then(Value::as_str),
    ) else {
        return false;
    };
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    let Some(neighbor) = entries.iter_mut().find(|e| {
        e.get("relation").and_then(Value::as_str) == Some("neighbor")
            && e.get("manage").is_none()
            && e.get("api_url")
                .and_then(Value::as_str)
                .is_some_and(|api| same(api, url))
    }) else {
        return false;
    };
    let Some(entry) = neighbor.as_object_mut() else {
        return false;
    };
    let mut manage = Map::new();
    let api_url = entry.get("api_url").and_then(Value::as_str).unwrap_or("");
    if api_url != url {
        manage.insert("url".to_owned(), Value::String(url.to_owned()));
    }
    if let Some(token) = server.get("token").filter(|t| !t.is_null()) {
        manage.insert("token".to_owned(), token.clone());
    }
    if entry.get("id").and_then(Value::as_str) != Some(name) {
        manage.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    entry.insert("manage".to_owned(), Value::Object(manage));
    true
}

/// The id of a managed node made from a display name: lowercase letters and digits, the rest
/// as single dashes; another id when that one is taken.
fn unique_id(name: &str, taken: &mut HashSet<String>) -> String {
    let mut base = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "server" } else { base };
    let base: String = base.chars().take(60).collect();
    let mut id = base.clone();
    let mut n = 2;
    while !taken.insert(id.clone()) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

// ---- the check ----------------------------------------------------------------------------

/// Whether two configs resolve to the same machinery: the same peers, upstreams, mirror
/// rules, cluster nodes and dashboard servers (in any order, the id of a mirror rule and the
/// markers aside) and the same everything else. This is what the conversion promises.
#[must_use]
pub fn resolves_equal(before: &Config, after: &Config) -> bool {
    normalised(before) == normalised(after)
}

fn normalised(config: &Config) -> Config {
    let mut c = config.clone().resolved();
    c.nodes.clear();
    // `take` and `manage` are written on the entry, but what they mean is the mirror rule and
    // the dashboard server that resolving makes of them, compared below.
    for u in &mut c.link.upstreams {
        u.take = None;
        u.manage = None;
    }
    for p in &mut c.link.peers {
        p.manage = None;
    }
    c.link.upstreams.sort_by(|a, b| a.id.cmp(&b.id));
    c.link.peers.sort_by(|a, b| a.id.cmp(&b.id));
    c.ui.servers.sort_by(|a, b| a.name.cmp(&b.name));
    for rule in &mut c.link.mirrors {
        rule.id.clear();
    }
    c.link
        .mirrors
        .sort_by_key(|r| serde_json::to_string(&r.from).unwrap_or_default());
    if let Some(cluster) = &mut c.cluster {
        for n in &mut cluster.nodes {
            n.manage = None;
        }
        cluster.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    }
    c
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn up(id: &str) -> Value {
        json!({ "id": id, "url": "https://192.0.2.1:8443", "peer": "me", "key": "${env:K}" })
    }

    #[test]
    fn entries_move_with_their_keys_in_their_order() {
        let doc = json!({
            "$schema": "s", "version": 1,
            "link": { "id": "me",
                      "upstreams": [{ "id": "a", "url": "u", "enabled": true, "peer": "me", "key": KEY }],
                      "peers": [{ "id": "p", "key": KEY, "streams": "all" }] },
            "streams": []
        });
        let (out, notes, moved) = convert_counted(&doc);
        assert!(notes.is_empty());
        assert_eq!((moved.upstreams, moved.downstreams), (1, 1));
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            serde_json::to_string(&json!({
                "$schema": "s", "version": 1,
                "nodes": [
                    { "relation": "upstream", "id": "a", "url": "u", "enabled": true, "peer": "me", "key": KEY },
                    { "relation": "downstream", "id": "p", "key": KEY, "streams": "all" }
                ],
                "link": { "id": "me" },
                "streams": []
            }))
            .unwrap(),
            "the nodes sit where link was, the keys keep their order, the written default stays"
        );
    }

    #[test]
    fn an_emptied_section_goes_and_a_list_nothing_was_taken_from_stays() {
        let doc = json!({
            "link": { "upstreams": [up("a")] },
            "ui": { "servers": [], "review_changes": true }
        });
        let (out, _) = convert_document(&doc);
        assert!(out.get("link").is_none());
        assert_eq!(out["ui"], json!({ "servers": [], "review_changes": true }));
        assert_eq!(out["nodes"][0]["id"], "a");
    }

    #[test]
    fn a_document_with_nothing_to_convert_comes_back_the_same() {
        for doc in [
            json!({}),
            json!({ "version": 1, "nodes": [] }),
            json!({ "link": { "id": "x", "upstreams": [] } }),
            json!([1, 2]),
        ] {
            let (out, notes) = convert_document(&doc);
            assert_eq!(out, doc);
            assert!(notes.is_empty());
        }
    }

    #[test]
    fn converted_entries_come_before_the_ones_in_nodes() {
        let doc = json!({
            "link": { "upstreams": [up("a")] },
            "nodes": [{ "relation": "upstream", "id": "b", "url": "u", "peer": "me", "key": "k" }]
        });
        let (out, _) = convert_document(&doc);
        let ids: Vec<&str> = out["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn a_dashboard_server_of_a_neighbor_becomes_its_manage() {
        let doc = json!({
            "cluster": { "id": "n1", "secret": "s", "nodes": [
                { "id": "n1", "url": "https://192.0.2.1:8443", "api_url": "https://192.0.2.1:8000" },
                { "id": "n2", "url": "https://192.0.2.2:8443", "api_url": "https://192.0.2.2:8000/" }
            ] },
            "ui": { "servers": [
                { "name": "N1", "url": "https://192.0.2.1:8000", "token": "${env:T}" },
                { "name": "n2", "url": "https://192.0.2.2:8000" },
                { "name": "Other Site!", "url": "https://192.0.2.9:8000" },
                { "name": "other site", "url": "https://192.0.2.10:8000" }
            ] }
        });
        let (out, notes, moved) = convert_counted(&doc);
        assert!(notes.is_empty());
        assert_eq!((moved.manage, moved.managed), (2, 2));
        let nodes = out["nodes"].as_array().unwrap();
        assert_eq!(
            nodes[0]["manage"],
            json!({ "token": "${env:T}", "name": "N1" })
        );
        assert_eq!(
            nodes[1]["manage"],
            json!({ "url": "https://192.0.2.2:8000" })
        );
        assert_eq!(nodes[2]["id"], "other-site");
        assert_eq!(nodes[2]["name"], "Other Site!");
        assert_eq!(nodes[3]["id"], "other-site-2", "ids stay unique");
        assert!(out.get("ui").is_none());
    }

    #[test]
    fn a_rule_that_is_the_only_one_of_its_upstream_becomes_its_take() {
        let doc = json!({
            "link": {
                "upstreams": [up("a"), up("b"), up("c")],
                "mirrors": [
                    { "id": "all", "from": ["a", "b"], "include": { "tags": ["tv"] },
                      "exclude": { "ids": ["x"] }, "enabled": true },
                    { "id": "c-rule", "from": ["c"] }
                ]
            }
        });
        let (out, notes, moved) = convert_counted(&doc);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(moved.takes, 2);
        let nodes = out["nodes"].as_array().unwrap();
        assert_eq!(
            nodes[0]["take"],
            json!({ "streams": { "tags": ["tv"] }, "failover": ["b"],
                    "exclude": { "ids": ["x"] }, "enabled": true })
        );
        assert!(nodes[1].get("take").is_none());
        assert_eq!(nodes[2]["take"], json!({}));
        assert!(
            out["link"].get("mirrors").is_none(),
            "no mirror rule is left"
        );
    }

    #[test]
    fn a_rule_that_is_not_a_take_stays_with_the_reason() {
        let doc = json!({
            "link": {
                "upstreams": [up("a"), up("b"), up("c"), up("d")],
                "mirrors": [
                    { "id": "two-1", "from": ["a"] },
                    { "id": "two-2", "from": ["a", "b"] },
                    { "id": "gone", "from": ["nobody"] },
                    { "id": "scoped", "from": ["c"], "nodes": ["x"] },
                    { "id": "_node_d", "from": ["d"] }
                ]
            }
        });
        let (out, notes, moved) = convert_counted(&doc);
        assert_eq!(moved.takes, 0);
        assert_eq!(notes.len(), 5, "{notes:?}");
        assert!(notes.iter().all(|n| n.path.starts_with("link.mirrors[")));
        assert!(notes[0].message.contains("another rule names `a`"));
        assert!(notes[3].message.contains("no cluster"));
        assert_eq!(out["link"]["mirrors"], doc["link"]["mirrors"]);
    }

    #[test]
    fn a_shared_rule_or_one_for_other_nodes_stays() {
        let cluster = |sync: Value, scope: Option<Value>| {
            let mut rule = json!({ "id": "r", "from": ["a"] });
            if let Some(scope) = scope {
                rule["nodes"] = scope;
            }
            json!({
                "cluster": { "id": "n1", "secret": "s", "sync": sync,
                             "nodes": [{ "id": "n1", "url": "u" }] },
                "link": { "upstreams": [up("a")], "mirrors": [rule] }
            })
        };
        // Shared: stays, though the upstream itself moves.
        let (out, notes, moved) = convert_counted(&cluster(json!({ "share": ["defaults"] }), None));
        assert_eq!((moved.takes, notes.len()), (0, 1), "{notes:?}");
        assert!(notes[0].message.contains("shares link.mirrors"));
        assert_eq!(out["link"]["mirrors"][0]["id"], "r");
        // No scope: the nodes with the role deliver, not this node.
        let (_, notes, moved) = convert_counted(&cluster(json!({}), None));
        assert_eq!((moved.takes, notes.len()), (0, 1));
        // Scoped to this node: the same thing as a take.
        let (out, notes, moved) = convert_counted(&cluster(json!({}), Some(json!(["n1"]))));
        assert_eq!((moved.takes, notes.len()), (1, 0));
        assert_eq!(out["nodes"][0]["take"], json!({}));
    }

    #[test]
    fn converting_twice_changes_nothing() {
        let doc = json!({
            "link": { "upstreams": [up("a"), up("b")], "peers": [{ "id": "p", "key": KEY }],
                      "mirrors": [{ "id": "m1", "from": ["a", "b"] }, { "id": "m2", "from": ["b"] }] },
            "ui": { "servers": [{ "name": "S", "url": "https://192.0.2.9:8000" }] }
        });
        let (once, notes) = convert_document(&doc);
        assert_eq!(notes.len(), 2);
        let (twice, again) = convert_document(&once);
        assert_eq!(
            serde_json::to_string(&twice).unwrap(),
            serde_json::to_string(&once).unwrap()
        );
        assert_eq!(again.len(), 2, "what stays is still reported");
    }

    #[test]
    fn secrets_are_moved_as_written() {
        let doc = json!({
            "link": { "upstreams": [{ "id": "a", "url": "u", "peer": "p", "key": "${env:LINK_KEY}",
                                      "srt_passphrase": "literal-passphrase" }] },
            "ui": { "servers": [{ "name": "S", "url": "u", "token": "literal-token" }] }
        });
        let (out, _) = convert_document(&doc);
        assert_eq!(out["nodes"][0]["key"], "${env:LINK_KEY}");
        assert_eq!(out["nodes"][0]["srt_passphrase"], "literal-passphrase");
        assert_eq!(out["nodes"][1]["token"], "literal-token");
    }

    #[test]
    fn entries_that_are_not_objects_stay() {
        let doc = json!({ "link": { "peers": [3, { "id": "p", "key": KEY }] } });
        let (out, notes) = convert_document(&doc);
        assert_eq!(out["link"]["peers"], json!([3]));
        assert_eq!(notes[0].path, "link.peers[0]");
        assert_eq!(out["nodes"][0]["id"], "p");
    }
}
