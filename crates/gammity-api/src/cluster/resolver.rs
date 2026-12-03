//! The cluster resolver (task 15.4, AD-50 as revised by AD-72 point 6): the providers of a
//! `gammity` input whose `from` names cluster nodes or groups, ranked from the
//! [`ClusterView`](super::view::ClusterView).
//!
//! **Candidates** are the nodes of `from` (groups replaced by their members) that are `up`,
//! have the stream in their catalogue, run the stage the input asks for (`stage`; `any` or
//! unset takes every stage), and that the link can pull from (the descriptor fetched from the
//! node says the stream is on air or starts on demand, and it does not loop back).
//!
//! A node in maintenance (`draining`) is a candidate of last resort: it comes after every
//! node that is `up`, so it is not chosen again while another node can serve, and an input
//! that has nothing else keeps pulling from it (maintenance never cuts a stream off).
//!
//! **Order**: candidates before everything else; nodes in maintenance after the others;
//! among them nodes below the overload mark ([`OVERLOADED`] of their scarcest resource)
//! before overloaded ones, so an overloaded node is skipped while another one can serve; then
//! the node the input pulled from last (stickiness), then the most free outgoing bandwidth
//! (when both nodes know their bandwidth capacity, declared or detected), then the least
//! loaded, then the order of `from`. The source itself never
//! leaves a provider that works for a better ranked one; stickiness makes the choice after a
//! short failure or a rebuild of the source land on the same node.
//!
//! **Assignments** (tasks 15.6/15.7): when the assignment generation of the
//! [`ClusterService`] moves, every source is woken, the sticky choices made before stop
//! counting, and a source whose working provider is no longer the best choice leaves it once
//! ([`ProviderResolver::should_move`]); a node that no longer runs the stage is `missing` for
//! the input, which leaves it anyway. Stickiness is recorded when data arrives, not when a
//! ranking is asked for.
//!
//! Providers of `from` that are not cluster nodes (link upstreams) follow, ranked by the
//! standalone resolver. Without a controller nothing changes: `from` is static.
//!
//! **Transport per hop** (task 15.13, AD-50): [`ProviderResolver::pull_hint`] hands the
//! source the transport and SRT latency of the hop between this node and the chosen provider,
//! from `cluster.transport` and `cluster.transport_rules` of the running config ([`hop_hint`]).
//! The source reads it when a pull starts and again every second: a changed rule restarts the
//! pulls whose transport changed and leaves the others running. The resolver adds no SRT code;
//! the pull itself, its signed stream id and its keys are the link's (15L.11).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use gammity_config::model::{Cluster, ClusterTransport};
use gammity_core::{ProviderChoice, ProviderResolver, ProviderState, PullHint};
use tokio::sync::watch;

use super::ClusterService;
use crate::dto::{NodeState, NodeStatus};
use crate::link::state::LinkState;

/// The share of its scarcest resource above which a node counts as overloaded.
pub const OVERLOADED: f64 = 0.85;

/// The stage that takes every stage.
const ANY_STAGE: &str = "any";

/// What the resolver knows of one node of `from`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeFacts {
    /// Node id.
    pub id: String,
    /// The node's state in the view.
    pub state: NodeState,
    /// Its load: the used share of its scarcest resource (0 when nothing is known).
    pub load: f64,
    /// Whether its catalogue was read at all.
    pub catalogue_known: bool,
    /// The stage it runs the stream as, when its catalogue lists the stream.
    pub stage: Option<String>,
    /// Its free outgoing bandwidth, Mbit/s, when it reports a bandwidth capacity.
    pub free_mbps: Option<f64>,
}

/// The free outgoing bandwidth of a node from its status (capacity minus what it sends),
/// when it reports a capacity (declared or detected).
#[must_use]
pub fn free_mbps(status: &NodeStatus) -> Option<f64> {
    status
        .capacity
        .mbps_out
        .filter(|c| *c > 0.0)
        .map(|c| (c - status.load.mbps_out).max(0.0))
}

/// The load of a node from its status: the largest used share of CPU, outgoing bandwidth and
/// viewer sessions that the node reports a capacity for (0 when it reports none).
#[must_use]
pub fn node_load(status: &NodeStatus) -> f64 {
    let mut load: f64 = 0.0;
    if let Some(cpu) = status.load.host_cpu_percent.or(status.load.cpu_percent) {
        load = load.max(f64::from(cpu) / 100.0);
    }
    if let Some(cap) = status.capacity.mbps_out.filter(|c| *c > 0.0) {
        load = load.max(status.load.mbps_out / cap);
    }
    if let Some(cap) = status.capacity.sessions.filter(|c| *c > 0) {
        load = load.max(f64::from(status.load.sessions) / f64::from(cap));
    }
    load
}

/// Ranks `nodes` for `stream` (pure). `stage` filters by the stage a node runs the stream as;
/// `sticky` is the node chosen last; `link` tells what the link knows of a node for this
/// stream (its descriptor).
#[must_use]
pub fn rank_nodes(
    nodes: &[NodeFacts],
    stage: Option<&str>,
    sticky: Option<&str>,
    link: impl Fn(&str) -> ProviderState,
) -> Vec<ProviderChoice> {
    let wanted_stage = stage.filter(|s| *s != ANY_STAGE);
    let mut ready: Vec<(usize, &NodeFacts)> = Vec::new();
    let mut rest: Vec<ProviderChoice> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        let state = if matches!(node.state, NodeState::Up | NodeState::Draining) {
            match &node.stage {
                None if !node.catalogue_known => ProviderState::Pending,
                None => ProviderState::Missing,
                Some(s) if wanted_stage.is_some_and(|w| w != s) => ProviderState::Missing,
                Some(_) => link(&node.id),
            }
        } else {
            ProviderState::Down(format!("the node is {}", node.state.as_str()))
        };
        if state == ProviderState::Ready {
            ready.push((index, node));
        } else {
            rest.push(ProviderChoice {
                provider: node.id.clone(),
                state,
            });
        }
    }
    ready.sort_by(|(ia, a), (ib, b)| {
        let draining = |n: &NodeFacts| n.state == NodeState::Draining;
        let over = |n: &NodeFacts| n.load >= OVERLOADED;
        let not_sticky = |n: &NodeFacts| sticky != Some(n.id.as_str());
        // More free bandwidth first, when both know theirs.
        let free = match (a.free_mbps, b.free_mbps) {
            (Some(fa), Some(fb)) => fb.total_cmp(&fa),
            _ => std::cmp::Ordering::Equal,
        };
        draining(a)
            .cmp(&draining(b))
            .then(over(a).cmp(&over(b)))
            .then(not_sticky(a).cmp(&not_sticky(b)))
            .then(free)
            .then(a.load.total_cmp(&b.load))
            .then(ia.cmp(ib))
    });
    ready
        .into_iter()
        .map(|(_, n)| ProviderChoice {
            provider: n.id.clone(),
            state: ProviderState::Ready,
        })
        .chain(rest)
        .collect()
}

/// The [`ProviderResolver`] of a `gammity` input whose `from` names cluster nodes or groups.
#[derive(Debug)]
pub struct ClusterResolver {
    cluster: ClusterService,
    state: LinkState,
    stage: Option<String>,
    /// Per stream: the node the input received data from last, and the assignment
    /// generation of that moment.
    sticky: Mutex<HashMap<String, (String, u64)>>,
}

impl ClusterResolver {
    /// A resolver over the view of `cluster` and the descriptors of `state`, for an input
    /// that asks for `stage`.
    #[must_use]
    pub fn new(cluster: ClusterService, state: LinkState, stage: Option<String>) -> Self {
        Self {
            cluster,
            state,
            stage,
            sticky: Mutex::new(HashMap::new()),
        }
    }

    fn sticky(&self) -> std::sync::MutexGuard<'_, HashMap<String, (String, u64)>> {
        self.sticky.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The nodes of `from` (groups replaced by their members, without this node) and the
    /// other providers, from the running config.
    fn split(&self, from: &[String]) -> (Vec<String>, Vec<String>) {
        let config = self.state.config();
        let Some(cluster) = config.cluster.as_ref() else {
            return (Vec::new(), from.to_vec());
        };
        let mut nodes: Vec<String> = Vec::new();
        let mut others: Vec<String> = Vec::new();
        let push = |list: &mut Vec<String>, id: &String| {
            if *id != cluster.id && !list.contains(id) {
                list.push(id.clone());
            }
        };
        for p in from {
            if let Some(group) = cluster.groups.iter().find(|g| g.id == *p) {
                for n in &group.nodes {
                    push(&mut nodes, n);
                }
            } else if cluster.node(p).is_some() {
                push(&mut nodes, p);
            } else {
                push(&mut others, p);
            }
        }
        (nodes, others)
    }

    /// The facts of the nodes in `ids` for `stream`, read under the view's lock.
    fn facts(&self, stream: &str, ids: &[String]) -> Vec<NodeFacts> {
        self.cluster.with_view(|view| {
            ids.iter()
                .map(|id| {
                    let peer = view.peer(id);
                    NodeFacts {
                        id: id.clone(),
                        state: peer.map_or(NodeState::Down, |p| p.state),
                        load: peer
                            .and_then(|p| p.status.as_deref())
                            .map_or(0.0, node_load),
                        free_mbps: peer.and_then(|p| p.status.as_deref()).and_then(free_mbps),
                        catalogue_known: peer.is_some_and(|p| p.catalogue.is_some()),
                        stage: peer
                            .and_then(|p| p.catalogue_entry(stream))
                            .map(|e| e.stage.clone()),
                    }
                })
                .collect()
        })
    }
}

impl ProviderResolver for ClusterResolver {
    fn rank(&self, stream: &str, from: &[String]) -> Vec<ProviderChoice> {
        let (nodes, others) = self.split(from);
        let facts = self.facts(stream, &nodes);
        let generation = self.cluster.assignment_generation();
        // A choice made before the assignments moved no longer counts.
        let sticky = self
            .sticky()
            .get(stream)
            .filter(|(_, g)| *g >= generation)
            .map(|(n, _)| n.clone());
        let ranked = rank_nodes(&facts, self.stage.as_deref(), sticky.as_deref(), |node| {
            self.state
                .rank(stream, &[node.to_owned()])
                .pop()
                .map_or(ProviderState::Pending, |c| c.state)
        });
        if others.is_empty() {
            return ranked;
        }
        // Link upstreams after the nodes, ready ones before the rest.
        let standalone = self.state.rank(stream, &others);
        let (mut out, rest): (Vec<_>, Vec<_>) = ranked
            .into_iter()
            .partition(|c| c.state == ProviderState::Ready);
        let (ready_up, rest_up): (Vec<_>, Vec<_>) = standalone
            .into_iter()
            .partition(|c| c.state == ProviderState::Ready);
        out.extend(ready_up);
        out.extend(rest);
        out.extend(rest_up);
        out
    }

    fn changes(&self) -> watch::Receiver<u64> {
        self.state.changes()
    }

    fn should_move(&self, stream: &str, from: &[String], current: &str) -> bool {
        let generation = self.cluster.assignment_generation();
        let moved = self
            .sticky()
            .get(stream)
            .is_some_and(|(_, g)| *g < generation);
        if !moved {
            return false;
        }
        let ranked = self.rank(stream, from);
        // Asked once per move of the assignments: the answer stands until the next one.
        if let Some(entry) = self.sticky().get_mut(stream) {
            entry.1 = generation;
        }
        ranked
            .first()
            .is_some_and(|c| c.state == ProviderState::Ready && c.provider != current)
    }

    fn pulled(&self, stream: &str, provider: &str) {
        let generation = self.cluster.assignment_generation();
        self.sticky()
            .insert(stream.to_owned(), (provider.to_owned(), generation));
    }

    fn pull_hint(&self, provider: &str) -> Option<PullHint> {
        // Read from the running config on every call: a changed rule applies to the next
        // check of every pull without a restart of the sources.
        let config = self.state.config();
        hop_hint(config.cluster.as_ref()?, provider)
    }
}

/// The transport the cluster config asks for on the hop from `provider` to this node; `None`
/// when `provider` is not a node of the cluster.
#[must_use]
pub fn hop_hint(cluster: &Cluster, provider: &str) -> Option<PullHint> {
    cluster.node(provider)?;
    let hop = cluster.hop(&cluster.id, provider);
    Some(PullHint {
        srt: hop.transport == ClusterTransport::Srt,
        latency_ms: hop.latency_ms,
        origin: hop.source.describe(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, load: f64, stage: Option<&str>) -> NodeFacts {
        NodeFacts {
            id: id.to_owned(),
            state: NodeState::Up,
            load,
            catalogue_known: true,
            stage: stage.map(str::to_owned),
            free_mbps: None,
        }
    }

    fn ids(ranked: &[ProviderChoice]) -> Vec<(&str, &ProviderState)> {
        ranked
            .iter()
            .map(|c| (c.provider.as_str(), &c.state))
            .collect()
    }

    fn all_ready(_: &str) -> ProviderState {
        ProviderState::Ready
    }

    #[test]
    fn the_hop_hint_follows_the_rules_between_this_node_and_the_provider() {
        let cluster: Cluster = serde_json::from_str(
            r#"{ "id": "a1", "secret": "0123456789abcdef0123456789abcdef", "srt_latency_ms": 250,
                 "nodes": [
                   { "id": "a1", "url": "http://127.0.0.1:1", "zone": "a" },
                   { "id": "a2", "url": "http://127.0.0.1:2", "zone": "a" },
                   { "id": "b1", "url": "http://127.0.0.1:3", "zone": "b" } ],
                 "transport_rules": [
                   { "a": ["zone:a"], "b": ["zone:b"], "transport": "srt" } ] }"#,
        )
        .unwrap();
        let far = hop_hint(&cluster, "b1").unwrap();
        assert!(far.srt, "another site: SRT");
        assert_eq!(far.latency_ms, Some(250));
        assert_eq!(far.origin, "cluster.transport_rules[0]");
        let near = hop_hint(&cluster, "a2").unwrap();
        assert!(!near.srt, "the same site: HTTP");
        assert_eq!(near.origin, "cluster.transport");
        assert_eq!(hop_hint(&cluster, "hq"), None, "not a node: no say");
    }

    #[test]
    fn the_least_loaded_node_comes_first() {
        let nodes = [
            node("a", 0.6, Some("local")),
            node("b", 0.2, Some("local")),
            node("c", 0.4, Some("local")),
        ];
        let r = rank_nodes(&nodes, None, None, all_ready);
        let order: Vec<&str> = r.iter().map(|c| c.provider.as_str()).collect();
        assert_eq!(order, ["b", "c", "a"]);
        // Equal loads keep the order of `from`.
        let even = [node("x", 0.3, Some("local")), node("y", 0.3, Some("local"))];
        let r = rank_nodes(&even, None, None, all_ready);
        assert_eq!(r[0].provider, "x");
    }

    #[test]
    fn the_node_pulled_from_last_stays_first() {
        let nodes = [node("a", 0.1, Some("local")), node("b", 0.5, Some("local"))];
        let r = rank_nodes(&nodes, None, Some("b"), all_ready);
        assert_eq!(r[0].provider, "b", "sticky beats a lower load");
        // Unless it is overloaded now.
        let nodes = [
            node("a", 0.1, Some("local")),
            node("b", 0.95, Some("local")),
        ];
        let r = rank_nodes(&nodes, None, Some("b"), all_ready);
        assert_eq!(r[0].provider, "a");
        // Or no longer a candidate at all.
        let mut gone = node("b", 0.1, Some("local"));
        gone.state = NodeState::Down;
        let r = rank_nodes(
            &[node("a", 0.4, Some("local")), gone],
            None,
            Some("b"),
            all_ready,
        );
        assert_eq!(r[0].provider, "a");
    }

    #[test]
    fn nodes_that_are_not_up_are_down() {
        let mut down = node("a", 0.0, Some("local"));
        down.state = NodeState::Down;
        let mut suspect = node("b", 0.0, Some("local"));
        suspect.state = NodeState::Suspect;
        let r = rank_nodes(
            &[down, suspect, node("c", 0.9, Some("local"))],
            None,
            None,
            all_ready,
        );
        assert_eq!(
            r[0].provider, "c",
            "only the up node is a candidate, overloaded or not"
        );
        assert_eq!(r[0].state, ProviderState::Ready);
        assert_eq!(
            r[1].state,
            ProviderState::Down("the node is down".to_owned())
        );
        assert_eq!(
            r[2].state,
            ProviderState::Down("the node is suspect".to_owned())
        );
    }

    #[test]
    fn a_node_in_maintenance_is_a_last_resort() {
        let mut maint = node("m", 0.0, Some("local"));
        maint.state = NodeState::Draining;
        // Sticky and the least loaded, yet after every up node, even an overloaded one.
        let r = rank_nodes(
            &[maint.clone(), node("hot", 0.95, Some("local"))],
            None,
            Some("m"),
            all_ready,
        );
        assert_eq!(
            ids(&r),
            vec![("hot", &ProviderState::Ready), ("m", &ProviderState::Ready)]
        );
        // Nothing else: it still serves (maintenance never cuts a stream off).
        let r = rank_nodes(std::slice::from_ref(&maint), None, None, all_ready);
        assert_eq!(ids(&r), vec![("m", &ProviderState::Ready)]);
    }

    #[test]
    fn the_node_with_the_most_free_bandwidth_comes_first() {
        let mut a = node("a", 0.1, Some("local"));
        a.free_mbps = Some(200.0);
        let mut b = node("b", 0.5, Some("local"));
        b.free_mbps = Some(8_000.0);
        let r = rank_nodes(&[a.clone(), b.clone()], None, None, all_ready);
        assert_eq!(r[0].provider, "b", "more free bandwidth beats a lower load");
        // Stickiness and the overload mark still come first.
        let r = rank_nodes(&[a.clone(), b.clone()], None, Some("a"), all_ready);
        assert_eq!(r[0].provider, "a");
        b.load = 0.9;
        let r = rank_nodes(&[a.clone(), b], None, None, all_ready);
        assert_eq!(r[0].provider, "a");
        // Unknown on one side: the load decides.
        let c = node("c", 0.05, Some("local"));
        let r = rank_nodes(&[a, c], None, None, all_ready);
        assert_eq!(r[0].provider, "c");
        // From a status: capacity (declared or detected) minus what it sends.
        let mut s = NodeStatus::default();
        assert_eq!(free_mbps(&s), None);
        s.capacity.mbps_out = Some(10_000.0);
        s.load.mbps_out = 3_200.0;
        assert_eq!(free_mbps(&s), Some(6_800.0));
    }

    #[test]
    fn an_overloaded_node_is_skipped_while_another_can_serve() {
        let nodes = [
            node("hot", 0.90, Some("local")),
            node("warm", 0.70, Some("local")),
        ];
        let r = rank_nodes(&nodes, None, None, all_ready);
        assert_eq!(r[0].provider, "warm");
        assert_eq!(r[1].provider, "hot", "still listed, last");
        // All overloaded: the least loaded one serves.
        let nodes = [
            node("a", 0.99, Some("local")),
            node("b", 0.88, Some("local")),
        ];
        let r = rank_nodes(&nodes, None, None, all_ready);
        assert_eq!(r[0].provider, "b");
    }

    #[test]
    fn the_stage_filters_the_candidates() {
        let nodes = [
            node("ing", 0.1, Some("ingest")),
            node("tc", 0.5, Some("transcode")),
            node("none", 0.0, None),
        ];
        let r = rank_nodes(&nodes, Some("transcode"), None, all_ready);
        assert_eq!(
            ids(&r),
            [
                ("tc", &ProviderState::Ready),
                ("ing", &ProviderState::Missing),
                ("none", &ProviderState::Missing),
            ]
        );
        // `any` (or no stage) takes every stage.
        let r = rank_nodes(&nodes, Some("any"), None, all_ready);
        assert_eq!(r[0].provider, "ing");
        assert_eq!(r[1].provider, "tc");
        let r = rank_nodes(&nodes, None, None, all_ready);
        assert_eq!(r[0].provider, "ing");
    }

    #[test]
    fn the_link_state_decides_for_a_candidate() {
        let nodes = [
            node("loop", 0.0, Some("local")),
            node("off", 0.1, Some("local")),
            node("ok", 0.8, Some("local")),
        ];
        let r = rank_nodes(&nodes, None, None, |n| match n {
            "loop" => ProviderState::Loop,
            "off" => ProviderState::Standby,
            _ => ProviderState::Ready,
        });
        assert_eq!(
            ids(&r),
            [
                ("ok", &ProviderState::Ready),
                ("loop", &ProviderState::Loop),
                ("off", &ProviderState::Standby),
            ]
        );
        // A catalogue not read yet is pending, not missing.
        let mut unknown = node("u", 0.0, None);
        unknown.catalogue_known = false;
        let r = rank_nodes(&[unknown], None, None, all_ready);
        assert_eq!(r[0].state, ProviderState::Pending);
    }

    #[test]
    fn the_load_is_the_scarcest_resource() {
        let mut s = NodeStatus::default();
        assert!(node_load(&s).abs() < f64::EPSILON, "nothing known");
        s.load.cpu_percent = Some(40.0);
        assert!((node_load(&s) - 0.4).abs() < 1e-9);
        s.load.host_cpu_percent = Some(20.0);
        assert!((node_load(&s) - 0.2).abs() < 1e-9, "the host CPU wins");
        s.load.mbps_out = 900.0;
        s.capacity.mbps_out = Some(1000.0);
        assert!((node_load(&s) - 0.9).abs() < 1e-9);
        s.load.sessions = 10;
        s.capacity.sessions = Some(10);
        assert!((node_load(&s) - 1.0).abs() < 1e-9);
    }
}
