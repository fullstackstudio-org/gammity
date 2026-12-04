//! Finding and changing an entry of another server where it is written.
//!
//! An upstream, a downstream or a neighbor is written either in `nodes[]` (the authored form)
//! or in the older spelling (`link.upstreams`, `link.peers`, `cluster.nodes`). Code that pairs,
//! rotates a key or adds a cluster member works on one such entry by id and should neither
//! care where it is written nor move it: [`edit`] changes it in place, [`insert`] adds a new
//! one in the spelling asked for. Both leave the config resolved, so the runtime lists (and
//! everything that reads them, the shared-config gate included) see the change at once.

use crate::model::{
    Authored, ClusterNode, Config, LinkPeer, LinkUpstream, Made, Node, NodeMark, Relation,
};

/// Where a new entry is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spelling {
    /// In `nodes[]`, with its `relation`.
    Nodes,
    /// In the runtime list of its relation (`link.upstreams`, `link.peers`, `cluster.nodes`).
    Older,
}

/// An entry that both a node of `nodes[]` and a runtime list can hold.
pub trait NodeEntry: Sized + Clone {
    /// The relation of a node that is such an entry.
    const RELATION: Relation;
    /// The entry's id.
    fn entry_id(&self) -> &str;
    /// Its marker.
    fn entry_mark(&self) -> NodeMark;
    /// The entry inside `node`, when the node has this relation.
    fn in_node(node: &mut Node) -> Option<&mut Self>;
    /// The node that is this entry.
    fn into_node(self) -> Node;
    /// The runtime list (`None`: a neighbor without a `cluster` section).
    fn list(config: &Config) -> Option<&Vec<Self>>;
    /// The runtime list, to change.
    fn list_mut(config: &mut Config) -> Option<&mut Vec<Self>>;
    /// Where entry `j` of the runtime list is written when it is written there itself.
    fn at(j: u32) -> Authored;
}

impl NodeEntry for LinkUpstream {
    const RELATION: Relation = Relation::Upstream;
    fn entry_id(&self) -> &str {
        &self.id
    }
    fn entry_mark(&self) -> NodeMark {
        self.node
    }
    fn in_node(node: &mut Node) -> Option<&mut Self> {
        match node {
            Node::Upstream(u) => Some(u),
            _ => None,
        }
    }
    fn into_node(self) -> Node {
        Node::Upstream(self)
    }
    fn list(config: &Config) -> Option<&Vec<Self>> {
        Some(&config.link.upstreams)
    }
    fn list_mut(config: &mut Config) -> Option<&mut Vec<Self>> {
        Some(&mut config.link.upstreams)
    }
    fn at(j: u32) -> Authored {
        Authored::Upstream(j)
    }
}

impl NodeEntry for LinkPeer {
    const RELATION: Relation = Relation::Downstream;
    fn entry_id(&self) -> &str {
        &self.id
    }
    fn entry_mark(&self) -> NodeMark {
        self.node
    }
    fn in_node(node: &mut Node) -> Option<&mut Self> {
        match node {
            Node::Downstream(p) => Some(p),
            _ => None,
        }
    }
    fn into_node(self) -> Node {
        Node::Downstream(self)
    }
    fn list(config: &Config) -> Option<&Vec<Self>> {
        Some(&config.link.peers)
    }
    fn list_mut(config: &mut Config) -> Option<&mut Vec<Self>> {
        Some(&mut config.link.peers)
    }
    fn at(j: u32) -> Authored {
        Authored::Peer(j)
    }
}

impl NodeEntry for ClusterNode {
    const RELATION: Relation = Relation::Neighbor;
    fn entry_id(&self) -> &str {
        &self.id
    }
    fn entry_mark(&self) -> NodeMark {
        self.node
    }
    fn in_node(node: &mut Node) -> Option<&mut Self> {
        match node {
            Node::Neighbor(n) => Some(n),
            _ => None,
        }
    }
    fn into_node(self) -> Node {
        Node::Neighbor(self)
    }
    fn list(config: &Config) -> Option<&Vec<Self>> {
        config.cluster.as_ref().map(|c| &c.nodes)
    }
    fn list_mut(config: &mut Config) -> Option<&mut Vec<Self>> {
        config.cluster.as_mut().map(|c| &mut c.nodes)
    }
    fn at(j: u32) -> Authored {
        Authored::ClusterNode(j)
    }
}

fn index(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

/// Where the entry `id` of type `T` is written: `nodes[i]` or its place in the older spelling.
/// `None` when there is none. Reads the config as it is; resolve it first inside a change.
#[must_use]
pub fn written_at<T: NodeEntry>(config: &Config, id: &str) -> Option<Authored> {
    if let Some((j, e)) = T::list(config)
        .into_iter()
        .flatten()
        .enumerate()
        .find(|(_, e)| e.entry_id() == id)
    {
        return match e.entry_mark().made() {
            Some(Made::Node(i)) => Some(Authored::Node(i)),
            Some(_) => None,
            None => Some(T::at(index(j))),
        };
    }
    // A node that reached no runtime list (a neighbor without a `cluster` section).
    let relation = T::RELATION;
    config
        .nodes
        .iter()
        .position(|n| n.relation() == relation && n.id() == id)
        .map(|i| Authored::Node(index(i)))
}

/// Changes the entry `id` of type `T` where it is written (`nodes[i]` or the older spelling)
/// with `f`, and resolves the config. `None` (and `f` not called) when there is no such entry.
pub fn edit<T: NodeEntry, R>(
    config: &mut Config,
    id: &str,
    f: impl FnOnce(&mut T) -> R,
) -> Option<R> {
    config.resolve();
    let r = match written_at::<T>(config, id)? {
        Authored::Node(i) => {
            let node = config.nodes.get_mut(usize::try_from(i).ok()?)?;
            f(T::in_node(node)?)
        }
        _ => {
            let list = T::list_mut(config)?;
            let entry = list
                .iter_mut()
                .find(|e| !e.entry_mark().is_made() && e.entry_id() == id)?;
            f(entry)
        }
    };
    config.resolve();
    Some(r)
}

/// Adds `entry` in `spelling` and resolves the config. In the older spelling a neighbor needs
/// a `cluster` section; without one it is written in `nodes[]` (where validation names the
/// missing section).
pub fn insert<T: NodeEntry>(config: &mut Config, entry: T, spelling: Spelling) {
    config.resolve();
    match (spelling, T::list_mut(config)) {
        (Spelling::Older, Some(list)) => list.push(entry),
        _ => config.nodes.push(entry.into_node()),
    }
    config.resolve();
}

/// The spelling the neighbors of `config` are written in: `nodes[]` when any neighbor is
/// written there, else the older one (`cluster.nodes`).
#[must_use]
pub fn neighbor_spelling(config: &Config) -> Spelling {
    if config
        .nodes
        .iter()
        .any(|n| n.relation() == Relation::Neighbor)
    {
        Spelling::Nodes
    } else {
        Spelling::Older
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::secret::Secret;
    use serde_json::json;

    const SECRET: &str = "test-cluster-secret-0123456789abcdef";
    const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn config() -> Config {
        crate::load::parse_value(&json!({
            "version": 1,
            "link": {
                "peers": [{ "id": "old", "key": KEY_A }],
                "upstreams": [{ "id": "up-old", "url": "https://192.0.2.1:8443",
                                "peer": "me", "key": KEY_A }]
            },
            "cluster": { "id": "a", "secret": SECRET, "allow_plaintext": true,
                         "nodes": [{ "id": "a", "url": "http://192.0.2.10:8443",
                                     "roles": ["controller"] }] },
            "nodes": [
                { "relation": "downstream", "id": "new", "key": KEY_A },
                { "relation": "upstream", "id": "up-new", "url": "https://192.0.2.2:8443",
                  "peer": "me", "key": KEY_A },
                { "relation": "neighbor", "id": "b", "url": "http://192.0.2.11:8443" }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn an_entry_is_found_where_it_is_written() {
        let c = config();
        assert_eq!(written_at::<LinkPeer>(&c, "old"), Some(Authored::Peer(0)));
        assert_eq!(written_at::<LinkPeer>(&c, "new"), Some(Authored::Node(0)));
        assert_eq!(
            written_at::<LinkUpstream>(&c, "up-old"),
            Some(Authored::Upstream(0))
        );
        assert_eq!(
            written_at::<LinkUpstream>(&c, "up-new"),
            Some(Authored::Node(1))
        );
        assert_eq!(
            written_at::<ClusterNode>(&c, "a"),
            Some(Authored::ClusterNode(0))
        );
        assert_eq!(written_at::<ClusterNode>(&c, "b"), Some(Authored::Node(2)));
        assert_eq!(written_at::<LinkPeer>(&c, "b"), None);
        assert_eq!(neighbor_spelling(&c), Spelling::Nodes);
    }

    #[test]
    fn an_edit_changes_the_entry_where_it_lives() {
        let mut c = config();
        for id in ["old", "new"] {
            let done = edit::<LinkPeer, _>(&mut c, id, |p| {
                p.previous_key = Some(std::mem::replace(&mut p.key, Secret::new(KEY_B)));
            });
            assert_eq!(done, Some(()));
        }
        assert!(edit::<LinkPeer, _>(&mut c, "nobody", |_| ()).is_none());
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["link"]["peers"][0]["key"], KEY_B);
        assert_eq!(json["link"]["peers"].as_array().unwrap().len(), 1);
        assert_eq!(json["nodes"][0]["key"], KEY_B);
        assert_eq!(json["nodes"][0]["previous_key"], KEY_A);
        // The runtime list sees both at once.
        assert_eq!(c.link.peer("new").unwrap().key.literal(), Some(KEY_B));
        assert!(c.is_resolved());
        let back = crate::load::parse_value(&json).unwrap();
        assert_eq!(back.link.peers, c.link.peers);
    }

    #[test]
    fn an_insert_writes_the_spelling_asked_for() {
        let mut c = config();
        let peer: LinkPeer =
            serde_json::from_value(json!({ "id": "p2", "key": KEY_B, "streams": "all" })).unwrap();
        insert(&mut c, peer.clone(), Spelling::Nodes);
        let mut older = peer;
        older.id = "p3".to_owned();
        insert(&mut c, older, Spelling::Older);
        let n: ClusterNode =
            serde_json::from_value(json!({ "id": "c", "url": "http://192.0.2.12:8443" })).unwrap();
        insert(&mut c, n, Spelling::Nodes);
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["nodes"][3]["relation"], "downstream");
        assert_eq!(json["nodes"][3]["id"], "p2");
        assert_eq!(json["nodes"][4]["relation"], "neighbor");
        assert_eq!(json["link"]["peers"][1]["id"], "p3");
        assert!(c.link.peer("p2").is_some() && c.link.peer("p3").is_some());
        assert!(c.cluster.as_ref().unwrap().node("c").is_some());
        assert!(c.is_resolved());
    }

    #[test]
    fn a_neighbor_outside_a_cluster_is_still_found_and_kept_in_nodes() {
        let mut c = crate::load::parse_value(&json!({ "version": 1 })).unwrap();
        let n: ClusterNode =
            serde_json::from_value(json!({ "id": "x", "url": "http://192.0.2.12:8443" })).unwrap();
        insert(&mut c, n, Spelling::Older);
        assert_eq!(written_at::<ClusterNode>(&c, "x"), Some(Authored::Node(0)));
        assert_eq!(
            edit::<ClusterNode, _>(&mut c, "x", |n| n.zone = Some("z".to_owned())),
            Some(())
        );
        assert!(matches!(&c.nodes[0], Node::Neighbor(n) if n.zone.as_deref() == Some("z")));
        assert_eq!(
            neighbor_spelling(&crate::load::parse_value(&json!({ "version": 1 })).unwrap()),
            Spelling::Older
        );
    }
}
