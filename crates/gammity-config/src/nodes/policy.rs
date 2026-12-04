//! Per-node policy of a neighbor (`sync`): where it lives in a config and how the controller's
//! manifest writes it there.
//!
//! The policy of every neighbor is controller-managed (AD-N7): the controller distributes it
//! in the manifest of the shared config and every node writes it into the matching entry of
//! its own file, in whichever spelling that entry is written (`nodes[]` or `cluster.nodes`).

use crate::model::{ClusterNode, Config, Node, NodeSync};

pub use super::components::effective_sync;

/// Runs `f` on every neighbor entry of `config` in the places a typed change reaches the
/// file: the `neighbor` entries of `nodes[]` and every entry of `cluster.nodes` (those made
/// from `nodes[]` included, so the resolved lists agree without resolving again).
pub fn for_each_neighbor_mut(config: &mut Config, mut f: impl FnMut(&mut ClusterNode)) {
    for node in &mut config.nodes {
        if let Node::Neighbor(n) = node {
            f(n);
        }
    }
    if let Some(cluster) = config.cluster.as_mut() {
        for n in &mut cluster.nodes {
            f(n);
        }
    }
}

/// Sets the `sync` of every neighbor of `config` to `policy(id)` (in either spelling).
/// Returns whether anything changed.
pub fn set_node_syncs(config: &mut Config, policy: impl Fn(&str) -> Option<NodeSync>) -> bool {
    let mut changed = false;
    for_each_neighbor_mut(config, |n| {
        let next = policy(&n.id);
        if n.sync != next {
            n.sync = next;
            changed = true;
        }
    });
    changed
}

/// The `sync` of node `id` of the cluster section of `config`.
#[must_use]
pub fn node_sync<'a>(config: &'a Config, id: &str) -> Option<&'a NodeSync> {
    config.cluster.as_ref()?.node(id)?.sync.as_ref()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::model::{NodeSelection, NoneKeyword};

    #[test]
    fn a_policy_lands_in_either_spelling() {
        let mut c = crate::parse_str(
            r#"{ "version": 1,
                "cluster": { "id": "a", "secret": "test-cluster-secret-0123456789abcdef",
                  "allow_plaintext": true,
                  "nodes": [ { "id": "a", "url": "http://127.0.0.1:1" } ] },
                "nodes": [ { "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2" } ] }"#,
        )
        .unwrap();
        let none = NodeSync {
            streams: Some(NodeSelection::None(NoneKeyword::None)),
            ..NodeSync::default()
        };
        assert!(set_node_syncs(&mut c, |id| (id == "b").then(|| none.clone())));
        assert!(!set_node_syncs(&mut c, |id| (id == "b").then(|| none.clone())));
        assert_eq!(node_sync(&c, "b"), Some(&none));
        assert_eq!(node_sync(&c, "a"), None);
        // The policy is written into `nodes[]`, where the node is written.
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["nodes"][0]["sync"]["streams"], "none");
        assert!(json["cluster"]["nodes"][0].get("sync").is_none());
        let back = crate::load::parse_value(&json).unwrap();
        assert_eq!(node_sync(&back, "b"), Some(&none));
    }
}
