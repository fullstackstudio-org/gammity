//! The cluster part of the derivation (AD-51 as revised by AD-72 point 8, task 15.5).
//!
//! The derivation of the effective config (`link::derive`) is a pure function of the file
//! config, a snapshot of the link state and an `extra` input. The cluster's share of that
//! input is a [`ClusterContext`]: this node's id, roles and groups, and what each group
//! stands for. It answers the two questions a mirror rule (`link.mirrors[]`) has inside a
//! cluster:
//!
//! - **scope**: does this node apply the rule at all? (`nodes` names nodes and groups;
//!   without it the rule is for the nodes with the role `deliver`; a node outside the scope
//!   ignores the rule, and never reads the catalogues it names);
//! - **providers**: which upstreams does `from` stand for? Groups are replaced by their
//!   member nodes (this node left out), nodes and the ids of `link.upstreams` stay as they
//!   are, in the order of `from`.
//!
//! Outside a cluster there is no context and every rule applies to the upstreams it names.
//! Everything here is pure and linear in the size of the rule.

use std::collections::{BTreeMap, HashSet};

use gammity_config::model::{ClusterRole, Config, LinkMirror};

/// What derivation knows of the cluster this node belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterContext {
    /// The id of this node.
    pub own: String,
    /// The roles of this node.
    pub roles: Vec<ClusterRole>,
    /// The groups this node is a member of.
    pub own_groups: Vec<String>,
    /// Every group, with its members other than this node.
    pub groups: BTreeMap<String, Vec<String>>,
}

impl ClusterContext {
    /// The context of `config`; `None` without a `cluster` section.
    #[must_use]
    pub fn of(config: &Config) -> Option<Self> {
        let cluster = config.cluster.as_ref()?;
        Some(Self {
            own: cluster.id.clone(),
            roles: cluster.own().map(|n| n.roles.clone()).unwrap_or_default(),
            own_groups: cluster.groups_of(&cluster.id),
            groups: cluster
                .groups
                .iter()
                .map(|g| {
                    (
                        g.id.clone(),
                        g.nodes
                            .iter()
                            .filter(|n| **n != cluster.id)
                            .cloned()
                            .collect(),
                    )
                })
                .collect(),
        })
    }

    /// Whether this node applies `rule`: it or one of its groups is in `nodes`, or, when the
    /// rule has no `nodes`, this node has the role `deliver`.
    #[must_use]
    pub fn applies(&self, rule: &LinkMirror) -> bool {
        if rule.nodes.is_empty() {
            return self.roles.contains(&ClusterRole::Deliver);
        }
        rule.nodes
            .iter()
            .any(|n| *n == self.own || self.own_groups.contains(n))
    }

    /// The upstreams `from` stands for: groups replaced by their members (without this
    /// node), everything else as it is; each once, in order.
    #[must_use]
    pub fn expand(&self, from: &[String]) -> Vec<String> {
        let mut seen: HashSet<&str> = HashSet::with_capacity(from.len());
        let mut out: Vec<String> = Vec::with_capacity(from.len());
        for name in from {
            match self.groups.get(name) {
                Some(members) => {
                    for m in members {
                        if seen.insert(m) {
                            out.push(m.clone());
                        }
                    }
                }
                None => {
                    if *name != self.own && seen.insert(name) {
                        out.push(name.clone());
                    }
                }
            }
        }
        out
    }
}

/// Whether the rule is applied by this node: always outside a cluster.
#[must_use]
pub fn rule_applies(ctx: Option<&ClusterContext>, rule: &LinkMirror) -> bool {
    rule.enabled && ctx.is_none_or(|c| c.applies(rule))
}

/// The upstreams `rule` takes its streams from on this node.
#[must_use]
pub fn rule_providers(ctx: Option<&ClusterContext>, rule: &LinkMirror) -> Vec<String> {
    match ctx {
        Some(c) => c.expand(&rule.from),
        None => rule.from.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn config(own: &str, rule: &str) -> Config {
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
                "link": {{ "mirrors": [{rule}] }} }}"#
        );
        gammity_config::load_str(&json).unwrap().config
    }

    fn ctx(own: &str, rule: &str) -> (ClusterContext, LinkMirror) {
        let c = config(own, rule);
        (
            ClusterContext::of(&c).unwrap(),
            c.link.mirrors.first().unwrap().clone(),
        )
    }

    #[test]
    fn the_default_scope_is_the_deliver_nodes() {
        let rule = r#"{ "id": "m", "from": ["origins"] }"#;
        for (own, applies) in [("e1", true), ("e2", true), ("o1", false), ("x1", false)] {
            let (c, r) = ctx(own, rule);
            assert_eq!(c.applies(&r), applies, "{own}");
        }
    }

    #[test]
    fn nodes_scope_by_node_and_by_group() {
        let (c, r) = ctx(
            "e1",
            r#"{ "id": "m", "from": ["origins"], "nodes": ["e1"] }"#,
        );
        assert!(c.applies(&r));
        let (c, r) = ctx(
            "e2",
            r#"{ "id": "m", "from": ["origins"], "nodes": ["e1"] }"#,
        );
        assert!(!c.applies(&r));
        let (c, r) = ctx(
            "e2",
            r#"{ "id": "m", "from": ["origins"], "nodes": ["edges"] }"#,
        );
        assert!(c.applies(&r));
        // The scope wins over the role: x1 has no deliver role and is named.
        let (c, r) = ctx(
            "x1",
            r#"{ "id": "m", "from": ["origins"], "nodes": ["x1", "o1"] }"#,
        );
        assert!(c.applies(&r));
        let (c, r) = ctx(
            "o2",
            r#"{ "id": "m", "from": ["origins"], "nodes": ["edges"] }"#,
        );
        assert!(!c.applies(&r));
    }

    #[test]
    fn from_expands_groups_without_this_node_and_keeps_order() {
        let (c, mut r) = ctx(
            "e1",
            r#"{ "id": "m", "from": ["origins"], "nodes": ["edges"] }"#,
        );
        // Names a validated config would refuse (this node, an upstream id) are still
        // handled: this node is left out, other ids stay.
        r.from = ["e2", "origins", "hq", "e1", "o2"]
            .map(String::from)
            .to_vec();
        assert_eq!(c.expand(&r.from), vec!["e2", "o1", "o2", "hq"]);
        // A group this node is a member of loses this node.
        r.from = vec!["edges".to_owned()];
        assert_eq!(c.expand(&r.from), vec!["e2"]);
    }

    #[test]
    fn outside_a_cluster_every_rule_applies_to_what_it_names() {
        let json = r#"{ "version": 1, "link": { "mirrors": [{ "id": "m", "from": ["hq"] }],
            "upstreams": [{ "id": "hq", "url": "https://hq.example.net", "peer": "edge",
                            "key": "0123456789abcdef0123456789abcdef" }] } }"#;
        let c = gammity_config::load_str(json).unwrap().config;
        assert!(ClusterContext::of(&c).is_none());
        let rule = &c.link.mirrors[0];
        assert!(rule_applies(None, rule));
        assert_eq!(rule_providers(None, rule), vec!["hq"]);
    }
}
