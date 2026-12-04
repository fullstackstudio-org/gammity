//! Validation of `nodes[]` and the places a node's `take` and `manage` are written.
//!
//! Every link, cluster and dashboard-server check runs on the runtime lists that
//! [`Config::resolve`] fills (so a node entry gets exactly the checks of the older spelling).
//! This module adds what only the authored form can say, and maps every issue found on an
//! entry that resolving made back to the place the operator wrote it: `nodes[3].key`, not
//! `link.upstreams[2].key`; `nodes[3].take.failover[0]`, not `link.mirrors[1].from[1]`.

use std::collections::HashSet;

use super::{ID_RULE, Issue, Validator, valid_id};
use crate::model::{Authored, Config, Made, Marked, Node, NodeManage, NodeTake};

impl Validator {
    /// The rules that exist only for the authored form.
    pub(super) fn nodes(&mut self, c: &Config) {
        let upstream_ids: Vec<&str> = c.link.upstreams.iter().map(|u| u.id.as_str()).collect();
        let mut managed: HashSet<&str> = HashSet::new();
        for (i, node) in c.nodes.iter().enumerate() {
            let base = format!("nodes[{i}]");
            match node {
                Node::Neighbor(_) if c.cluster.is_none() => self.error(
                    &base,
                    "a neighbor is a member of this server's cluster, but there is no cluster section: add one, or give this node another relation",
                ),
                Node::Managed(m) => {
                    if !valid_id(&m.id) {
                        self.error(&format!("{base}.id"), ID_RULE);
                    } else if !managed.insert(&m.id) {
                        self.error(
                            &format!("{base}.id"),
                            format!("managed node id {:?} is used by an earlier entry", m.id),
                        );
                    }
                }
                _ => {}
            }
        }
        for Entry {
            at,
            id,
            manage,
            api_url,
            take,
        } in authored(c)
        {
            if let Some(manage) = manage
                && manage.url.is_none()
                && api_url.is_none()
            {
                self.error(
                    &format!("{}.manage", at.path()),
                    format!(
                        "manage needs a url: the base URL of the API listener of {id:?}, for example https://tv2.example.net:8000"
                    ),
                );
            }
            if let Some(take) = take {
                self.take_failover(c, &at.path(), id, take, &upstream_ids);
            }
        }
    }

    /// `take.failover` names other upstreams (not cluster nodes or groups: the channels of a
    /// take are pulled over the link).
    fn take_failover(
        &mut self,
        c: &Config,
        base: &str,
        id: &str,
        take: &NodeTake,
        upstream_ids: &[&str],
    ) {
        for (k, name) in take.failover.iter().enumerate() {
            let path = format!("{base}.take.failover[{k}]");
            if name == id {
                // Listed twice: the rule check warns about it.
                continue;
            }
            if upstream_ids.contains(&name.as_str()) {
                continue;
            }
            if self.cluster_names.is_node_or_group(name) {
                self.error(
                    &path,
                    format!(
                        "{name:?} is a node or group of the cluster: failover names upstreams only"
                    ),
                );
            } else if c.cluster.is_some() && self.cluster_names.own.as_deref() == Some(name) {
                self.error(
                    &path,
                    format!("{name:?} is this node: failover names upstreams only"),
                );
            } else {
                self.error(
                    &path,
                    super::unknown_reference(
                        name,
                        "an upstream",
                        "nodes (relation \"upstream\") or link.upstreams",
                        upstream_ids,
                    ),
                );
            }
        }
    }
}

/// An entry that can carry `take` or `manage`, and where it is written.
struct Entry<'a> {
    at: Authored,
    id: &'a str,
    manage: Option<&'a NodeManage>,
    /// The URL a neighbor's `manage` falls back to.
    api_url: Option<&'a str>,
    take: Option<&'a NodeTake>,
}

/// Every entry that can carry `take` or `manage`, where it is written: `nodes[]` (a neighbor
/// only when its cluster section exists) and the entries written in the runtime lists.
fn authored(c: &Config) -> Vec<Entry<'_>> {
    let mut out = Vec::new();
    let index = |i: usize| u32::try_from(i).unwrap_or(u32::MAX);
    for (j, u) in c.link.upstreams.iter().enumerate() {
        if let Some(at) = written(u.node, Authored::Upstream(index(j))) {
            out.push(Entry {
                at,
                id: u.id.as_str(),
                manage: u.manage.as_ref(),
                api_url: None,
                take: u.take.as_ref(),
            });
        }
    }
    for (j, p) in c.link.peers.iter().enumerate() {
        if let Some(at) = written(p.node, Authored::Peer(index(j))) {
            out.push(Entry {
                at,
                id: p.id.as_str(),
                manage: p.manage.as_ref(),
                api_url: None,
                take: None,
            });
        }
    }
    if let Some(cluster) = &c.cluster {
        for (j, n) in cluster.nodes.iter().enumerate() {
            if let Some(at) = written(n.node, Authored::ClusterNode(index(j))) {
                out.push(Entry {
                    at,
                    id: n.id.as_str(),
                    manage: n.manage.as_ref(),
                    api_url: n.api_url.as_deref(),
                    take: None,
                });
            }
        }
    }
    for (i, node) in c.nodes.iter().enumerate() {
        let at = Authored::Node(index(i));
        match node {
            Node::Upstream(u) => {
                out.push(Entry {
                    at,
                    id: u.id.as_str(),
                    manage: u.manage.as_ref(),
                    api_url: None,
                    take: u.take.as_ref(),
                });
            }
            Node::Downstream(p) => out.push(Entry {
                at,
                id: p.id.as_str(),
                manage: p.manage.as_ref(),
                api_url: None,
                take: None,
            }),
            Node::Neighbor(n) if c.cluster.is_some() => out.push(Entry {
                at,
                id: n.id.as_str(),
                manage: n.manage.as_ref(),
                api_url: n.api_url.as_deref(),
                take: None,
            }),
            _ => {}
        }
    }
    out
}

/// `at` when the entry is written in its list itself (not made by resolving).
fn written(mark: crate::model::NodeMark, at: Authored) -> Option<Authored> {
    (!mark.is_made()).then_some(at)
}

/// What an issue found on the resolved lists becomes at the authored path.
enum Mapped {
    /// Reported at this path.
    To(String),
    /// Reported at this path when it is a warning; an error is not (a check of the authored
    /// form names it).
    WarningAt(String),
    /// Not reported: another check names the same problem at the authored path.
    Drop,
}

/// Moves every issue found on an entry made by [`Config::resolve`] to the path it was written
/// at (paths and the paths inside messages), and drops the ones about derived-only parts.
pub(super) fn at_authored_paths(c: &Config, issues: Vec<Issue>) -> Vec<Issue> {
    let mut out: Vec<Issue> = Vec::with_capacity(issues.len());
    for mut issue in issues {
        match map_path(c, &issue.path) {
            Some(Mapped::To(path)) => issue.path = path,
            Some(Mapped::WarningAt(path)) if !issue.is_error() => issue.path = path,
            Some(Mapped::WarningAt(_)) => continue,
            Some(Mapped::Drop) => continue,
            None => {}
        }
        issue.message = map_message(c, &issue.message);
        if !out.contains(&issue) {
            out.push(issue);
        }
    }
    out
}

/// The list an entry of the runtime lists belongs to, and its index, at the start of `s`:
/// `link.peers[3]` gives `("link.peers", 3, rest after the bracket)`.
fn list_entry(s: &str) -> Option<(&'static str, usize, &str)> {
    for list in [
        "link.peers",
        "link.upstreams",
        "link.mirrors",
        "cluster.nodes",
        "ui.servers",
    ] {
        let Some(rest) = s.strip_prefix(list).and_then(|r| r.strip_prefix('[')) else {
            continue;
        };
        let (digits, rest) = rest.split_once(']')?;
        if let Ok(n) = digits.parse() {
            return Some((list, n, rest));
        }
    }
    None
}

fn made_of(c: &Config, list: &str, n: usize) -> Option<Made> {
    match list {
        "link.peers" => c.link.peers.get(n).and_then(|e| e.mark().made()),
        "link.upstreams" => c.link.upstreams.get(n).and_then(|e| e.mark().made()),
        "link.mirrors" => c.link.mirrors.get(n).and_then(|e| e.mark().made()),
        "cluster.nodes" => c
            .cluster
            .as_ref()
            .and_then(|cl| cl.nodes.get(n))
            .and_then(|e| e.mark().made()),
        "ui.servers" => c.ui.servers.get(n).and_then(|e| e.mark().made()),
        _ => None,
    }
}

/// `manage` and `api_url` of the entry written at `at`.
fn manage_at(c: &Config, at: Authored) -> Option<(&NodeManage, Option<&str>)> {
    match at {
        Authored::Node(i) => match c.nodes.get(i as usize)? {
            Node::Upstream(u) => u.manage.as_ref().map(|m| (m, None)),
            Node::Downstream(p) => p.manage.as_ref().map(|m| (m, None)),
            Node::Neighbor(n) => n.manage.as_ref().map(|m| (m, n.api_url.as_deref())),
            Node::Managed(_) => None,
        },
        Authored::Upstream(i) => c
            .link
            .upstreams
            .get(i as usize)?
            .manage
            .as_ref()
            .map(|m| (m, None)),
        Authored::Peer(i) => c
            .link
            .peers
            .get(i as usize)?
            .manage
            .as_ref()
            .map(|m| (m, None)),
        Authored::ClusterNode(i) => {
            let n = c.cluster.as_ref()?.nodes.get(i as usize)?;
            n.manage.as_ref().map(|m| (m, n.api_url.as_deref()))
        }
    }
}

fn map_path(c: &Config, path: &str) -> Option<Mapped> {
    let (list, n, rest) = list_entry(path)?;
    let made = made_of(c, list, n)?;
    Some(match made {
        // The entry is `nodes[i]` itself, with the same keys.
        Made::Node(i) => {
            let base = format!("nodes[{i}]");
            match (list, rest) {
                // The dashboard entry of a managed node: its name is optional.
                ("ui.servers", ".name") => {
                    let named = matches!(
                        c.nodes.get(i as usize),
                        Some(Node::Managed(m)) if m.name.is_some()
                    );
                    Mapped::To(format!("{base}.{}", if named { "name" } else { "id" }))
                }
                _ => Mapped::To(format!("{base}{rest}")),
            }
        }
        Made::Manage(at) => {
            let base = format!("{}.manage", at.path());
            let manage = manage_at(c, at);
            match rest {
                ".name" => match manage {
                    Some((m, _)) if m.name.is_some() => Mapped::To(format!("{base}.name")),
                    _ => Mapped::To(format!("{}.id", at.path())),
                },
                ".url" => match manage {
                    Some((m, _)) if m.url.is_some() => Mapped::To(format!("{base}.url")),
                    Some((_, Some(_))) => Mapped::To(format!("{}.api_url", at.path())),
                    _ => Mapped::To(base),
                },
                _ => Mapped::To(format!("{base}{rest}")),
            }
        }
        Made::Take(at) => {
            let base = format!("{}.take", at.path());
            map_take_path(&base, &at.path(), rest)
        }
    })
}

/// A path inside the mirror rule made from a `take`, back at the `take`.
fn map_take_path(base: &str, entry: &str, rest: &str) -> Mapped {
    if rest.is_empty() {
        return Mapped::To(base.to_owned());
    }
    // The rule's id is made from the upstream's id, which is checked on the upstream.
    if rest == ".id" {
        return Mapped::Drop;
    }
    if rest == ".from" || rest == ".nodes" {
        return Mapped::To(base.to_owned());
    }
    if let Some(k) = rest
        .strip_prefix(".from[")
        .and_then(|r| r.strip_suffix(']'))
        .and_then(|d| d.parse::<usize>().ok())
    {
        return match k {
            // The first name is the upstream itself.
            0 => Mapped::To(format!("{entry}.id")),
            // Failover names are checked where they are written.
            _ => Mapped::WarningAt(format!("{base}.failover[{}]", k - 1)),
        };
    }
    if rest.starts_with(".nodes[") {
        return Mapped::To(base.to_owned());
    }
    // `include` is `take.streams`.
    match rest.strip_prefix(".include") {
        Some(tail) if tail.is_empty() || tail.starts_with(['.', '[']) => {
            Mapped::To(format!("{base}.streams{tail}"))
        }
        _ => Mapped::To(format!("{base}{rest}")),
    }
}

/// Replaces the runtime-list paths a message mentions (`also appears in link.peers[0]`) by
/// the paths they were written at.
fn map_message(c: &Config, message: &str) -> String {
    if !message.contains('[') {
        return message.to_owned();
    }
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while !rest.is_empty() {
        let at_word_start = out
            .chars()
            .next_back()
            .is_none_or(|p| !(p.is_ascii_alphanumeric() || p == '.' || p == '_'));
        if at_word_start
            && let Some((_, _, tail)) = list_entry(rest)
            && let Some(Mapped::To(to) | Mapped::WarningAt(to)) =
                map_path(c, &rest[..rest.len() - tail.len()])
        {
            out.push_str(&to);
            rest = tail;
            continue;
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            out.push(ch);
        }
        rest = chars.as_str();
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::model::Config;
    use crate::validate::{Issue, Severity, validate};

    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const SECRET: &str = "cluster-secret-0123456789abcdef-0123";
    const LISTENERS: &str = r#"[{ "bind": "127.0.0.1:8000" }, { "bind": "0.0.0.0:8443", "roles": ["link", "cluster"] }]"#;

    fn issues(json: &str) -> Vec<Issue> {
        let c: Config = serde_json::from_str(json).unwrap();
        validate(&c)
    }

    /// A config with the given top-level members (`"link": {...}, "nodes": [...]`).
    fn doc(members: &str) -> String {
        format!(
            r#"{{ "version": 1, "http": {{ "listeners": {LISTENERS} }}, "streams": [], {members} }}"#
        )
    }

    fn cluster(nodes: &str) -> String {
        format!(
            r#""cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true, "nodes": [{nodes}] }}"#
        )
    }

    const A: &str = r#"{ "id": "a", "url": "http://127.0.0.1:8443" }"#;

    /// `(severity, path)` of every issue, with `from` replaced by `to` at the start of paths.
    fn shape(found: &[Issue], from: &str, to: &str) -> Vec<(Severity, String)> {
        let mut shape: Vec<(Severity, String)> = found
            .iter()
            .map(|i| {
                let path = match i.path.strip_prefix(from) {
                    Some(rest) => format!("{to}{rest}"),
                    None => i.path.clone(),
                };
                (i.severity, path)
            })
            .collect();
        shape.sort_by(|a, b| a.1.cmp(&b.1));
        shape
    }

    fn at<'a>(found: &'a [Issue], path: &str) -> Vec<&'a Issue> {
        found.iter().filter(|i| i.path == path).collect()
    }

    /// The same entries written in the older list and in `nodes[]` give the same issues; the
    /// ones of the node form are at `nodes[i]`.
    fn same_issues(old: &str, new: &str, list: &str) {
        // Issues about a whole list (its size, a single-node cluster) stay at the list.
        let whole = |found: Vec<Issue>| -> Vec<Issue> {
            found.into_iter().filter(|i| i.path != list).collect()
        };
        let before = shape(&whole(issues(old)), list, "nodes");
        let after = shape(&whole(issues(new)), "nodes", "nodes");
        assert!(!before.is_empty(), "the case finds nothing: {old}");
        assert_eq!(before, after, "old: {old}\nnew: {new}");
    }

    #[test]
    fn downstream_entries_get_the_peer_checks_at_nodes() {
        let entries = [
            r#"{ "id": "Bad", "key": "short" }"#,
            r#"{ "id": "edge", "key": "short", "share": ["ts", "ts"] }"#,
            r#"{ "id": "edge", "key": "0123456789abcdef0123456789abcdef", "max_streams": 0 }"#,
        ];
        let old = doc(&format!(
            r#""link": {{ "peers": [{}] }}"#,
            entries.join(",")
        ));
        let tagged: Vec<String> = entries
            .iter()
            .map(|e| e.replacen('{', r#"{ "relation": "downstream","#, 1))
            .collect();
        let new = doc(&format!(r#""nodes": [{}]"#, tagged.join(",")));
        same_issues(&old, &new, "link.peers");
        let found = issues(&new);
        assert!(at(&found, "nodes[0].id")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[1].key")[0].is_error(), "{found:?}");
        let dup = at(&found, "nodes[2].id");
        assert!(dup[0].message.contains("nodes[1]"), "{dup:?}");
        assert!(
            found
                .iter()
                .all(|i| !i.path.contains("link.") && !i.message.contains("link.peers[")),
            "{found:?}"
        );
    }

    #[test]
    fn upstream_entries_get_the_upstream_checks_at_nodes() {
        let entries = [
            r#"{ "id": "Bad", "url": "ftp://hq.example.net", "peer": "me", "key": "short" }"#,
            r#"{ "id": "hq", "url": "http://hq.example.net", "peer": "Me", "key": "0123456789abcdef0123456789abcdef", "srt_latency_ms": 5 }"#,
            r#"{ "id": "hq", "url": "https://hq.example.net/path", "peer": "me", "key": "0123456789abcdef0123456789abcdef" }"#,
        ];
        let old = doc(&format!(
            r#""link": {{ "upstreams": [{}] }}"#,
            entries.join(",")
        ));
        let tagged: Vec<String> = entries
            .iter()
            .map(|e| e.replacen('{', r#"{ "relation": "upstream","#, 1))
            .collect();
        let new = doc(&format!(r#""nodes": [{}]"#, tagged.join(",")));
        same_issues(&old, &new, "link.upstreams");
        let found = issues(&new);
        assert!(at(&found, "nodes[0].url")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[1].peer")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[2].id")[0].is_error(), "{found:?}");
    }

    #[test]
    fn neighbor_entries_get_the_cluster_node_checks_at_nodes() {
        let entries = [
            A,
            r#"{ "id": "a", "url": "http://127.0.0.1:8443" }"#,
            r#"{ "id": "c", "url": "http://127.0.0.1:8443", "play_url": "nope" }"#,
        ];
        let secret = format!(r#""secret": "{SECRET}", "allow_plaintext": true"#);
        let old = doc(&format!(
            r#""cluster": {{ "id": "a", {secret}, "nodes": [{}] }}"#,
            entries.join(",")
        ));
        let tagged: Vec<String> = entries
            .iter()
            .map(|e| e.replacen('{', r#"{ "relation": "neighbor","#, 1))
            .collect();
        let new = doc(&format!(
            r#""cluster": {{ "id": "a", {secret} }}, "nodes": [{}]"#,
            tagged.join(",")
        ));
        same_issues(&old, &new, "cluster.nodes");
        let found = issues(&new);
        assert!(at(&found, "nodes[1].id")[0].is_error(), "{found:?}");
    }

    #[test]
    fn managed_entries_get_the_server_checks_at_nodes() {
        let old = doc(r#""ui": { "servers": [
                { "name": "One", "url": "https://one.example.net/api" },
                { "name": "One", "url": "https://two.example.net" },
                { "name": "", "url": "https://three.example.net", "token": "short" }] }"#);
        let new = doc(r#""nodes": [
                { "relation": "managed", "id": "one", "name": "One", "url": "https://one.example.net/api" },
                { "relation": "managed", "id": "two", "name": "One", "url": "https://two.example.net" },
                { "relation": "managed", "id": "three", "name": "", "url": "https://three.example.net", "token": "short" }]"#);
        let before = shape(&issues(&old), "ui.servers", "nodes");
        let after = shape(&issues(&new), "nodes", "nodes");
        assert!(!before.is_empty());
        assert_eq!(before, after);
        let found = issues(&new);
        assert!(at(&found, "nodes[0].url")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[1].name")[0].message.contains("nodes[0]"));
    }

    #[test]
    fn a_name_that_defaults_to_the_id_is_reported_at_the_id() {
        let json = doc(r#""nodes": [
                { "relation": "managed", "id": "one", "url": "https://one.example.net" },
                { "relation": "managed", "id": "two", "name": "one", "url": "https://two.example.net" }]"#);
        let found = issues(&json);
        assert_eq!(at(&found, "nodes[1].name").len(), 1, "{found:?}");
        let json = doc(r#""nodes": [
                { "relation": "managed", "id": "one", "name": "x", "url": "https://one.example.net" },
                { "relation": "managed", "id": "x", "url": "https://two.example.net" }]"#);
        let found = issues(&json);
        assert_eq!(at(&found, "nodes[1].id").len(), 1, "{found:?}");
    }

    #[test]
    fn managed_ids_are_valid_and_unique_among_managed_nodes() {
        let found = issues(&doc(r#""nodes": [
                { "relation": "managed", "id": "Bad", "url": "https://a.example.net" },
                { "relation": "managed", "id": "tv", "url": "https://b.example.net" },
                { "relation": "managed", "id": "tv", "name": "Other", "url": "https://c.example.net" }]"#));
        assert!(at(&found, "nodes[0].id")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[1].id").is_empty(), "{found:?}");
        assert!(at(&found, "nodes[2].id")[0].is_error(), "{found:?}");
    }

    #[test]
    fn take_rules_get_the_mirror_checks_at_the_take() {
        let rule = r#""outputs": [{ "type": "hls", "id": "h", "path": "/x" }, { "type": "udp", "id": "u", "address": "239.1.1.1", "port": 5000 }], "dvr": { "segment_s": 99 }"#;
        let upstream =
            format!(r#""id": "hq", "url": "https://hq.example.net", "peer": "me", "key": "{KEY}""#);
        let old = doc(&format!(
            r#""link": {{ "upstreams": [{{ {upstream} }}], "mirrors": [{{ "id": "all", "from": ["hq"], {rule} }}] }}"#
        ));
        let new = doc(&format!(
            r#""nodes": [{{ "relation": "upstream", {upstream}, "take": {{ {rule} }} }}]"#
        ));
        let before = shape(&issues(&old), "link.mirrors[0]", "nodes[0].take");
        let after = shape(&issues(&new), "nodes[0].take", "nodes[0].take");
        assert!(!before.is_empty());
        assert_eq!(before, after);
        let found = issues(&new);
        for path in [
            "nodes[0].take.outputs[0].path",
            "nodes[0].take.outputs[1].type",
            "nodes[0].take.dvr.segment_s",
        ] {
            assert!(at(&found, path)[0].is_error(), "{path}: {found:?}");
        }
        assert!(
            found.iter().all(|i| !i.path.contains("link.mirrors")
                && !i.path.contains(".include")
                && !i.message.contains("_node_")),
            "{found:?}"
        );
    }

    #[test]
    fn take_streams_selectors_report_at_streams() {
        let json = doc(&format!(
            r#""nodes": [{{ "relation": "upstream", "id": "hq", "url": "https://hq.example.net", "peer": "me", "key": "{KEY}",
                "take": {{ "streams": {{ "ids": [] }} }} }}]"#
        ));
        let found = issues(&json);
        assert_eq!(at(&found, "nodes[0].take.streams").len(), 1, "{found:?}");
    }

    #[test]
    fn take_failover_names_upstreams() {
        let up = |id: &str, take: &str| {
            format!(
                r#"{{ "relation": "upstream", "id": "{id}", "url": "https://{id}.example.net", "peer": "me", "key": "{KEY}" {take} }}"#
            )
        };
        let nodes = [
            up(
                "hq",
                r#", "take": { "failover": ["spare", "ghost", "hq"] }"#,
            ),
            up("spare", ""),
        ]
        .join(",");
        let found = issues(&doc(&format!(r#""nodes": [{nodes}]"#)));
        assert!(
            at(&found, "nodes[0].take.failover[0]").is_empty(),
            "{found:?}"
        );
        let ghost = at(&found, "nodes[0].take.failover[1]");
        assert_eq!(ghost.len(), 1, "{found:?}");
        assert!(ghost[0].is_error() && ghost[0].message.contains("ghost"));
        // The upstream itself again is a warning, not an error.
        let twice = at(&found, "nodes[0].take.failover[2]");
        assert!(twice.iter().all(|i| !i.is_error()), "{found:?}");
        // The same rule written in the older spelling is checked at its own path.
        let found = issues(&doc(&format!(
            r#""link": {{ "upstreams": [{{ "id": "hq", "url": "https://hq.example.net", "peer": "me", "key": "{KEY}", "take": {{ "failover": ["ghost"] }} }}] }}"#
        )));
        assert!(
            at(&found, "link.upstreams[0].take.failover[0]")[0].is_error(),
            "{found:?}"
        );
    }

    #[test]
    fn take_failover_refuses_cluster_nodes_and_groups() {
        let json = doc(&format!(
            r#"{cluster}, "nodes": [{{ "relation": "upstream", "id": "hq", "url": "https://hq.example.net", "peer": "a", "key": "{KEY}",
                "take": {{ "failover": ["b", "a"] }} }}, {{ "relation": "neighbor", "id": "b", "url": "http://127.0.0.1:8444" }}]"#,
            cluster = cluster(A)
        ));
        let found = issues(&json);
        for k in 0..2 {
            let e = at(&found, &format!("nodes[0].take.failover[{k}]"));
            assert_eq!(e.len(), 1, "{found:?}");
            assert!(
                e[0].is_error() && e[0].message.contains("upstreams only"),
                "{e:?}"
            );
        }
    }

    #[test]
    fn a_neighbor_needs_a_cluster_section() {
        let json = doc(
            r#""nodes": [{ "relation": "neighbor", "id": "b", "url": "http://127.0.0.1:8444" }]"#,
        );
        let found = issues(&json);
        let e = at(&found, "nodes[0]");
        assert_eq!(e.len(), 1, "{found:?}");
        assert!(
            e[0].is_error() && e[0].message.contains("cluster section"),
            "{e:?}"
        );
        // With the section it is fine.
        let json = doc(&format!(
            r#"{}, "nodes": [{{ "relation": "neighbor", "id": "b", "url": "http://127.0.0.1:8444" }}]"#,
            cluster(A)
        ));
        let found = issues(&json);
        assert!(found.iter().all(|i| !i.is_error()), "{found:?}");
    }

    #[test]
    fn ids_are_unique_per_direction_across_both_spellings() {
        let json = doc(&format!(
            r#""link": {{ "upstreams": [{{ "id": "hq", "url": "https://hq.example.net", "peer": "me", "key": "{KEY}" }}],
                           "peers": [{{ "id": "edge", "key": "{KEY}" }}] }},
               {cluster}, "nodes": [
                {{ "relation": "upstream", "id": "hq", "url": "https://hq2.example.net", "peer": "me", "key": "{KEY}" }},
                {{ "relation": "downstream", "id": "edge", "key": "{KEY}" }},
                {{ "relation": "neighbor", "id": "a", "url": "http://127.0.0.1:8445" }},
                {{ "relation": "downstream", "id": "hq", "key": "{KEY}" }}]"#,
            cluster = cluster(A)
        ));
        let found = issues(&json);
        for path in ["nodes[0].id", "nodes[1].id", "nodes[2].id"] {
            let e = at(&found, path);
            assert!(e.iter().any(|i| i.is_error()), "{path}: {found:?}");
        }
        // The message points at where the other entry was written.
        assert!(
            at(&found, "nodes[0].id")[0]
                .message
                .contains("link.upstreams[0]")
        );
        assert!(
            at(&found, "nodes[1].id")[0]
                .message
                .contains("link.peers[0]")
        );
        assert!(
            at(&found, "nodes[2].id")[0]
                .message
                .contains("cluster.nodes[0]")
        );
        // One id may be an upstream and a downstream (a mutual pair).
        assert!(at(&found, "nodes[3].id").is_empty(), "{found:?}");
    }

    #[test]
    fn a_node_is_never_both_a_cluster_member_and_a_link_node() {
        let json = doc(&format!(
            r#"{}, "nodes": [
                {{ "relation": "neighbor", "id": "b", "url": "http://127.0.0.1:8444" }},
                {{ "relation": "downstream", "id": "b", "key": "{KEY}" }},
                {{ "relation": "upstream", "id": "b", "url": "https://b.example.net", "peer": "a", "key": "{KEY}" }}]"#,
            cluster(A)
        ));
        let found = issues(&json);
        assert!(at(&found, "nodes[1].id")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[2].id")[0].is_error(), "{found:?}");
    }

    #[test]
    fn hand_written_mirror_rules_cannot_use_the_reserved_prefix() {
        let json = doc(&format!(
            r#""link": {{ "upstreams": [{{ "id": "hq", "url": "https://hq.example.net", "peer": "me", "key": "{KEY}" }}],
                "mirrors": [{{ "id": "_node_hq", "from": ["hq"] }}] }}"#
        ));
        let found = issues(&json);
        let e = at(&found, "link.mirrors[0].id");
        assert!(
            e[0].is_error() && e[0].message.contains("reserved"),
            "{found:?}"
        );
    }

    #[test]
    fn manage_follows_the_dashboard_server_rules_at_its_own_path() {
        let json = doc(&format!(
            r#""nodes": [
                {{ "relation": "downstream", "id": "edge", "key": "{KEY}", "manage": {{ "url": "https://edge.example.net/api", "name": "Edge" }} }},
                {{ "relation": "downstream", "id": "edge2", "key": "{KEY}", "manage": {{ "url": "https://edge2.example.net", "name": "Edge" }} }},
                {{ "relation": "downstream", "id": "edge3", "key": "{KEY}", "manage": {{ "token": "x" }} }}]"#
        ));
        let found = issues(&json);
        assert!(at(&found, "nodes[0].manage.url")[0].is_error(), "{found:?}");
        assert!(
            at(&found, "nodes[1].manage.name")[0].is_error(),
            "{found:?}"
        );
        let e = at(&found, "nodes[2].manage");
        assert!(
            e[0].is_error() && e[0].message.contains("manage needs a url"),
            "{found:?}"
        );
        assert!(
            found.iter().all(|i| !i.path.starts_with("ui.servers")),
            "{found:?}"
        );
    }

    #[test]
    fn manage_of_the_older_spelling_is_reported_where_it_is_written() {
        let json = doc(&format!(
            r#""link": {{ "peers": [{{ "id": "edge", "key": "{KEY}", "manage": {{ "url": "ftp://x" }} }},
                {{ "id": "edge2", "key": "{KEY}", "manage": {{}} }}] }}"#
        ));
        let found = issues(&json);
        assert!(
            at(&found, "link.peers[0].manage.url")[0].is_error(),
            "{found:?}"
        );
        assert!(
            at(&found, "link.peers[1].manage")[0].is_error(),
            "{found:?}"
        );
    }

    #[test]
    fn a_neighbor_manage_falls_back_to_its_api_url() {
        let json = doc(&format!(
            r#"{}, "nodes": [{{ "relation": "neighbor", "id": "b", "url": "http://127.0.0.1:8444",
                "api_url": "https://b.example.net/x", "manage": {{ "token": "tok" }} }}]"#,
            cluster(A)
        ));
        let found = issues(&json);
        assert!(at(&found, "nodes[0].api_url")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[0].manage").is_empty(), "{found:?}");
    }

    #[test]
    fn issues_are_not_repeated_and_other_paths_stay() {
        // A config without nodes is unchanged: no remapping, no resolving.
        let found = issues(&doc(&format!(
            r#""link": {{ "peers": [{{ "id": "Bad", "key": "{KEY}" }}] }}"#
        )));
        assert!(at(&found, "link.peers[0].id")[0].is_error(), "{found:?}");
        // A mixed config keeps the written entries at their lists.
        let found = issues(&doc(&format!(
            r#""link": {{ "peers": [{{ "id": "Bad", "key": "{KEY}" }}] }},
               "nodes": [{{ "relation": "downstream", "id": "Worse!", "key": "{KEY}" }}]"#
        )));
        assert!(at(&found, "link.peers[0].id")[0].is_error(), "{found:?}");
        assert!(at(&found, "nodes[0].id")[0].is_error(), "{found:?}");
    }
}
