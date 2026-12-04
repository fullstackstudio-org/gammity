//! `Config::resolve`: `nodes[]`, `take` and `manage` into the runtime lists.
//!
//! Rules:
//!
//! - `upstream` -> `link.upstreams`; its `take` -> one rule `_node_<id>` in `link.mirrors`
//!   (`from`: the upstream, then `take.failover`; in a cluster it applies on this node only).
//! - `downstream` -> `link.peers`.
//! - `neighbor` -> `cluster.nodes` (nothing without a `cluster` section; validation says so).
//! - `managed` -> `ui.servers` (`name`: its name, else its id).
//! - `manage` of any entry (either spelling) -> `ui.servers` (`url`: its own, for a neighbor
//!   else `api_url`; without a URL nothing is added).
//! - Entries written in a runtime list itself come first, then the ones made from the older
//!   spelling's `take` and `manage`, then `nodes[]` in file order.
//!
//! Every entry made here carries a [`NodeMark`]; resolving drops them and makes them again, so
//! it is idempotent. Before that, a typed change made since the last resolve on an entry that
//! is `nodes[i]` itself (a rotated key, a removed peer) is written back into `nodes[i]`, unless
//! `nodes[i]` was changed as well (then the node wins). Changes to entries made from `take`
//! or `manage` are not written back: those are views of their entry.

use crate::model::{
    Authored, ClusterNode, Config, LinkMirror, LinkPeer, LinkUpstream, Made, ManagedNode, Marked,
    Node, NodeManage, NodeMark, NodeTake, NodeTakeStreams, TAKE_RULE_PREFIX, UiServer,
};

use super::Baseline;

/// Resolves `config` in place; see the module documentation.
pub fn resolve(config: &mut Config) {
    let baseline = std::mem::take(&mut config.resolved);
    write_back(config, &baseline);
    strip(config);
    let placed = place(config);
    config.resolved = Baseline {
        nodes: config.nodes.clone(),
        placed,
    };
}

/// An index of `nodes[]` as the marker stores it.
fn index(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

/// The id of the mirror rule made from the `take` of the upstream `id`.
#[must_use]
pub fn take_rule_id(id: &str) -> String {
    format!("{TAKE_RULE_PREFIX}{id}")
}

fn made_here<T: Marked>(entry: &T, i: usize) -> bool {
    entry.mark().made() == Some(Made::Node(index(i)))
}

/// What a typed change did to the runtime entry of a resolved node.
enum Change {
    Removed,
    Changed(Box<Node>),
}

/// The node as its runtime entry reads now (`None`: the entry is gone).
fn read_back(config: &Config, i: usize, before: &Node) -> Option<Node> {
    match before {
        Node::Upstream(_) => config
            .link
            .upstreams
            .iter()
            .find(|e| made_here(*e, i))
            .map(|e| Node::Upstream(unmarked(e.clone()))),
        Node::Downstream(_) => config
            .link
            .peers
            .iter()
            .find(|e| made_here(*e, i))
            .map(|e| Node::Downstream(unmarked(e.clone()))),
        Node::Neighbor(_) => config
            .cluster
            .as_ref()?
            .nodes
            .iter()
            .find(|e| made_here(*e, i))
            .map(|e| Node::Neighbor(unmarked(e.clone()))),
        Node::Managed(m) => config
            .ui
            .servers
            .iter()
            .find(|e| made_here(*e, i))
            .map(|s| {
                Node::Managed(ManagedNode {
                    id: m.id.clone(),
                    name: if s.name == managed_name(m) {
                        m.name.clone()
                    } else {
                        Some(s.name.clone())
                    },
                    url: s.url.clone(),
                    token: s.token.clone(),
                })
            }),
    }
}

/// An entry with its marker cleared.
fn unmarked<T: Clear>(mut entry: T) -> T {
    entry.clear();
    entry
}

trait Clear {
    fn clear(&mut self);
}

macro_rules! clear {
    ($($ty:ty),*) => {
        $(impl Clear for $ty {
            fn clear(&mut self) {
                self.node = NodeMark::default();
            }
        })*
    };
}

clear!(LinkUpstream, LinkPeer, ClusterNode);

/// Takes out of its runtime list the entry without a marker that has the id of `before` (of
/// the same relation), as the node it replaces.
fn take_replacement(config: &mut Config, before: &Node) -> Option<Node> {
    fn take<T>(list: &mut Vec<T>, hit: impl Fn(&T) -> bool) -> Option<T> {
        let at = list.iter().position(hit)?;
        Some(list.remove(at))
    }
    let id = before.id();
    match before {
        Node::Upstream(_) => take(&mut config.link.upstreams, |e| {
            !e.node.is_made() && e.id == id
        })
        .map(Node::Upstream),
        Node::Downstream(_) => {
            take(&mut config.link.peers, |e| !e.node.is_made() && e.id == id).map(Node::Downstream)
        }
        Node::Neighbor(_) => take(&mut config.cluster.as_mut()?.nodes, |e| {
            !e.node.is_made() && e.id == id
        })
        .map(Node::Neighbor),
        Node::Managed(_) => None,
    }
}

/// Writes typed changes of runtime entries made from `nodes[]` back into their node.
fn write_back(config: &mut Config, baseline: &Baseline) {
    let mut changes: Vec<(usize, Change)> = Vec::new();
    for (i, before) in baseline.nodes.iter().enumerate() {
        if !baseline.placed.get(i).copied().unwrap_or(false) {
            continue;
        }
        let now = read_back(config, i, before);
        // Markers are not part of the value: this compares the fields.
        if now.as_ref() == Some(before) {
            continue;
        }
        // The node as it was resolved; a node that was changed itself (or is gone) wins.
        let at = if config.nodes.get(i) == Some(before) {
            Some(i)
        } else {
            config.nodes.iter().position(|n| n == before)
        };
        let Some(at) = at.filter(|at| !changes.iter().any(|(j, _)| j == at)) else {
            continue;
        };
        let change = match now {
            Some(now) => Change::Changed(Box::new(now)),
            // Replaced by an entry without a marker (a new struct with the same id): that is
            // the node's new value, not an entry in the older spelling.
            None => match take_replacement(config, before) {
                Some(now) => Change::Changed(Box::new(now)),
                None => Change::Removed,
            },
        };
        changes.push((at, change));
    }
    let mut removed: Vec<usize> = Vec::new();
    for (at, change) in changes {
        match change {
            Change::Changed(node) => config.nodes[at] = *node,
            Change::Removed => removed.push(at),
        }
    }
    removed.sort_unstable();
    for at in removed.into_iter().rev() {
        config.nodes.remove(at);
    }
}

/// Drops every entry made by an earlier resolve.
fn strip(config: &mut Config) {
    config.link.upstreams.retain(|e| !e.node.is_made());
    config.link.peers.retain(|e| !e.node.is_made());
    config.link.mirrors.retain(|e| !e.node.is_made());
    config.ui.servers.retain(|e| !e.node.is_made());
    if let Some(cluster) = &mut config.cluster {
        cluster.nodes.retain(|e| !e.node.is_made());
    }
}

/// Makes the entries of `nodes[]`, `take` and `manage`. Returns, per node, whether it reached
/// its runtime list.
fn place(config: &mut Config) -> Vec<bool> {
    let own = config.cluster.as_ref().map(|c| c.id.clone());
    let mut mirrors = Vec::new();
    let mut servers = Vec::new();
    // The older spelling first.
    for (j, u) in config.link.upstreams.iter().enumerate() {
        let at = Authored::Upstream(index(j));
        if let Some(take) = &u.take {
            mirrors.push(take_rule(&u.id, take, own.as_deref(), Made::Take(at)));
        }
        servers.extend(manage_entry(
            &u.id,
            u.manage.as_ref(),
            None,
            Made::Manage(at),
        ));
    }
    for (j, p) in config.link.peers.iter().enumerate() {
        let at = Authored::Peer(index(j));
        servers.extend(manage_entry(
            &p.id,
            p.manage.as_ref(),
            None,
            Made::Manage(at),
        ));
    }
    if let Some(cluster) = &config.cluster {
        for (j, n) in cluster.nodes.iter().enumerate() {
            let at = Authored::ClusterNode(index(j));
            servers.extend(manage_entry(
                &n.id,
                n.manage.as_ref(),
                n.api_url.as_deref(),
                Made::Manage(at),
            ));
        }
    }
    // Then `nodes[]` in file order.
    let mut placed = Vec::with_capacity(config.nodes.len());
    for (i, node) in config.nodes.iter().enumerate() {
        let mark = NodeMark::new(Made::Node(index(i)));
        let at = Authored::Node(index(i));
        let mut ok = true;
        match node {
            Node::Upstream(u) => {
                let mut entry = u.clone();
                entry.node = mark;
                config.link.upstreams.push(entry);
                if let Some(take) = &u.take {
                    mirrors.push(take_rule(&u.id, take, own.as_deref(), Made::Take(at)));
                }
                servers.extend(manage_entry(
                    &u.id,
                    u.manage.as_ref(),
                    None,
                    Made::Manage(at),
                ));
            }
            Node::Downstream(p) => {
                let mut entry = p.clone();
                entry.node = mark;
                config.link.peers.push(entry);
                servers.extend(manage_entry(
                    &p.id,
                    p.manage.as_ref(),
                    None,
                    Made::Manage(at),
                ));
            }
            Node::Neighbor(n) => {
                match &mut config.cluster {
                    Some(cluster) => {
                        let mut entry = n.clone();
                        entry.node = mark;
                        cluster.nodes.push(entry);
                    }
                    None => ok = false,
                }
                // A neighbor outside a cluster is not placed: no dashboard entry either.
                if ok {
                    servers.extend(manage_entry(
                        &n.id,
                        n.manage.as_ref(),
                        n.api_url.as_deref(),
                        Made::Manage(at),
                    ));
                }
            }
            Node::Managed(m) => servers.push(UiServer {
                name: managed_name(m).to_owned(),
                url: m.url.clone(),
                token: m.token.clone(),
                node: mark,
            }),
        }
        placed.push(ok);
    }
    config.link.mirrors.extend(mirrors);
    config.ui.servers.extend(servers);
    placed
}

fn managed_name(m: &ManagedNode) -> &str {
    m.name.as_deref().unwrap_or(&m.id)
}

/// The mirror rule of the `take` of upstream `id`. In a cluster it applies on this node only
/// (`own`): the upstream is this node's own.
fn take_rule(id: &str, take: &NodeTake, own: Option<&str>, made: Made) -> LinkMirror {
    LinkMirror {
        id: take_rule_id(id),
        from: std::iter::once(id.to_owned())
            .chain(take.failover.iter().cloned())
            .collect(),
        nodes: own.map(|o| vec![o.to_owned()]).unwrap_or_default(),
        include: match &take.streams {
            NodeTakeStreams::All(_) => None,
            NodeTakeStreams::Selector(s) => Some(s.clone()),
        },
        exclude: take.exclude.clone(),
        on_demand: take.on_demand.clone(),
        outputs: take.outputs.clone(),
        play: take.play.clone(),
        dvr: take.dvr.clone(),
        mirror: take.mirror,
        enabled: take.enabled,
        filter: take.filter.clone(),
        node: NodeMark::new(made),
    }
}

/// The `ui.servers` entry of `manage` of the entry `id`; `None` without a URL.
fn manage_entry(
    id: &str,
    manage: Option<&NodeManage>,
    default_url: Option<&str>,
    made: Made,
) -> Option<UiServer> {
    let manage = manage?;
    let url = manage.url.as_deref().or(default_url)?;
    Some(UiServer {
        name: manage.name.clone().unwrap_or_else(|| id.to_owned()),
        url: url.to_owned(),
        token: manage.token.clone(),
        node: NodeMark::new(made),
    })
}

/// Whether the runtime lists of `a` and `b` hold the same entries with the same markers.
pub(crate) fn same_lists(a: &Config, b: &Config) -> bool {
    fn same<T: Marked + PartialEq>(x: &[T], y: &[T]) -> bool {
        x.len() == y.len()
            && x.iter()
                .zip(y)
                .all(|(p, q)| p == q && p.mark().made() == q.mark().made())
    }
    let nodes = |c: &Config| c.cluster.as_ref().map(|c| c.nodes.clone());
    same(&a.link.upstreams, &b.link.upstreams)
        && same(&a.link.peers, &b.link.peers)
        && same(&a.link.mirrors, &b.link.mirrors)
        && same(&a.ui.servers, &b.ui.servers)
        && match (nodes(a), nodes(b)) {
            (Some(x), Some(y)) => same(&x, &y),
            (None, None) => true,
            _ => false,
        }
}
