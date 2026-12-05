//! What the API shows of alignment: the `align` block of a stream, `GET /streams/{id}/align`,
//! `GET /cluster/align` and the numbers of the metrics. Everything is read from memory (the
//! streams' last published status and the last plan of every key); no request does any I/O.

use std::sync::Arc;
use std::time::Duration;

use super::plan::parse_state;
use super::{AlignStreams, LocalStream};
use crate::cluster::ClusterService;
use crate::dto::{
    AlignMemberView, AlignSetView, AlignStreamView, ClusterAlign, StreamAlign, StreamAlignSet,
};

/// The state name of a member that did not answer the decider's last exchange.
pub const ABSENT: &str = "absent";

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn ms_i(us: i64) -> i64 {
    us / 1000
}

/// The aligned streams of this server and, in a cluster, what is known of their sets. Set on
/// the stats hub by the wiring, so the stream status and its WebSocket topic carry the block.
#[derive(Debug, Clone)]
pub struct AlignSource {
    streams: Arc<dyn AlignStreams>,
    cluster: Option<ClusterService>,
}

impl AlignSource {
    /// The streams of this node and the cluster service, when it has one.
    #[must_use]
    pub fn new(streams: Arc<dyn AlignStreams>, cluster: Option<ClusterService>) -> Self {
        Self { streams, cluster }
    }

    fn locals(&self) -> Vec<LocalStream> {
        self.streams.streams()
    }

    /// The `align` block of stream `id`; `None` for a stream without `align` or not running
    /// here.
    #[must_use]
    pub fn stream_align(&self, id: &str) -> Option<StreamAlign> {
        let local = self.locals().into_iter().find(|l| l.stream == id)?;
        Some(stream_align(&local, self.cluster.as_ref()))
    }

    /// `GET /streams/{id}/align`.
    #[must_use]
    pub fn stream_set(&self, id: &str) -> Option<StreamAlignSet> {
        let local = self.locals().into_iter().find(|l| l.stream == id)?;
        let align = stream_align(&local, self.cluster.as_ref());
        let set = self
            .cluster
            .as_ref()
            .and_then(|c| c.align().sets().into_iter().find(|p| p.key == local.key))
            .map(set_view);
        Some(StreamAlignSet {
            stream: local.stream,
            align,
            set,
        })
    }

    /// Every aligned stream of this server with its block (for the metrics).
    #[must_use]
    pub fn streams(&self) -> Vec<(String, StreamAlign)> {
        let mut list: Vec<(String, StreamAlign)> = self
            .locals()
            .iter()
            .map(|l| (l.stream.clone(), stream_align(l, self.cluster.as_ref())))
            .collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        list
    }

    /// The largest bound of the clock error of every node the sets name, microseconds (for
    /// the metrics).
    #[must_use]
    pub fn clock_bounds(&self) -> Vec<(String, i64)> {
        let Some(c) = &self.cluster else {
            return Vec::new();
        };
        let mut bounds: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
        for p in c.align().sets() {
            for m in p.members.iter().filter(|m| m.present) {
                if let Some(b) = m.clock_bound_us {
                    let e = bounds.entry(m.node.clone()).or_insert(b);
                    *e = (*e).max(b);
                }
            }
        }
        bounds.into_iter().collect()
    }

    /// The stream id and align key of every aligned stream here (to resolve a retarget).
    #[must_use]
    pub fn keys(&self) -> Vec<(String, String)> {
        self.locals()
            .into_iter()
            .map(|l| (l.stream, l.key))
            .collect()
    }
}

/// The block of one local stream; `svc` adds what the cluster knows.
#[must_use]
pub fn stream_align(l: &LocalStream, svc: Option<&ClusterService>) -> StreamAlign {
    let f = &l.status.facts;
    let mut out = StreamAlign {
        key: l.key.clone(),
        state: f.state.as_str().to_owned(),
        reason: f.reason.map(|r| r.as_str().to_owned()),
        reason_ms: f.reason_ms,
        generation: f.generation,
        delay_ms: f.delay.map(ms),
        target_delay_ms: f.target_delay.map(ms),
        error_ms: f.error_ns.map(|ns| ns / 1_000_000),
        floor_ms: ms(f.floor),
        cover_ms: (!f.cover.is_zero()).then(|| ms(f.cover)),
        max_ms: ms(f.max),
        lag_ms: None,
        buffer_bytes: u64::try_from(f.buffer_bytes).unwrap_or(u64::MAX),
        clock_uncertain_ms: None,
        decider: None,
        plan_age_ms: None,
        steps_wait: f.counters.steps_wait,
        steps_drop: f.counters.steps_drop,
        gaps: f.counters.gaps,
        retargets: 0,
        last_change: None,
    };
    let Some(svc) = svc else {
        return out;
    };
    let align = svc.align();
    out.retargets = align.retargets_of(&l.key);
    out.last_change = align.state_changed_ms(&l.stream);
    out.plan_age_ms = align.plan_age(&l.key).map(ms);
    out.decider = if align.is_decider() {
        Some(svc.id().to_owned())
    } else {
        align.heard().map(|h| h.from)
    };
    let own = align
        .sets()
        .into_iter()
        .find(|p| p.key == l.key)
        .and_then(|p| p.members.into_iter().find(|m| m.node == svc.id()));
    if let Some(m) = own {
        out.lag_ms = m.lag_us.map(ms_i);
        out.clock_uncertain_ms = m.clock_bound_us.map(ms_i);
    }
    out
}

/// A set as the API shows it: members that did not answer are `absent`; the spread and the
/// worst error are over the members that did.
#[must_use]
pub fn set_view(p: super::exchange::WirePlan) -> AlignSetView {
    let errors: Vec<i64> = p
        .members
        .iter()
        .filter(|m| m.present)
        .filter_map(|m| m.error_us)
        .collect();
    let spread_ms = errors
        .iter()
        .max()
        .zip(errors.iter().min())
        .map(|(hi, lo)| ms_i(hi - lo));
    let worst_error_ms = errors.iter().map(|e| e.abs()).max().map(ms_i);
    let present = p.members.iter().filter(|m| m.present).count();
    let aligned = p
        .members
        .iter()
        .filter(|m| m.present && m.state == "aligned")
        .count();
    AlignSetView {
        key: p.key,
        generation: p.generation,
        target_ms: p.target_us.map(ms_i),
        aligned: u32::try_from(aligned).unwrap_or(u32::MAX),
        present: u32::try_from(present).unwrap_or(u32::MAX),
        spread_ms,
        worst_error_ms,
        members: p
            .members
            .into_iter()
            .map(|m| {
                if m.present {
                    AlignMemberView {
                        node: m.node,
                        state: m.state,
                        reason: m.reason,
                        lag_ms: m.lag_us.map(ms_i),
                        delay_ms: m.delay_us.map(ms_i),
                        error_ms: m.error_us.map(ms_i),
                        present: true,
                        floor_ms: m.floor_us.map(ms_i),
                        max_ms: m.max_us.map(ms_i),
                        clock_uncertain_ms: m.clock_bound_us.map(ms_i),
                    }
                } else {
                    // What an absent member last reported says nothing about now (a restored
                    // one never reported): the node, what the decider knows of its lag and
                    // window.
                    AlignMemberView {
                        node: m.node,
                        state: ABSENT.to_owned(),
                        reason: None,
                        lag_ms: m.lag_us.map(ms_i),
                        delay_ms: None,
                        error_ms: None,
                        present: false,
                        floor_ms: m.floor_us.map(ms_i),
                        max_ms: m.max_us.map(ms_i),
                        clock_uncertain_ms: None,
                    }
                }
            })
            .collect(),
    }
}

/// The view of `svc`, only what is in state `only` (streams in that state and sets with a
/// member in it; `absent` too).
#[must_use]
pub fn cluster_align(svc: &ClusterService, only: Option<&str>) -> ClusterAlign {
    let align = svc.align();
    let mut streams: Vec<AlignStreamView> = align
        .local()
        .map(|s| s.streams())
        .unwrap_or_default()
        .iter()
        .map(|l| AlignStreamView {
            stream: l.stream.clone(),
            input: l.status.input.clone(),
            align: stream_align(l, Some(svc)),
        })
        .collect();
    streams.sort_by(|a, b| a.stream.cmp(&b.stream));
    let mut sets: Vec<AlignSetView> = align.sets().into_iter().map(set_view).collect();
    if let Some(state) = only {
        streams.retain(|s| s.align.state == state);
        sets.retain(|s| s.members.iter().any(|m| m.state == state));
    }
    ClusterAlign {
        node: Some(svc.id().to_owned()),
        controller: svc.controller().info().id,
        decider: align.is_decider(),
        streams,
        sets,
    }
}

/// Whether `name` is a state a filter may name.
#[must_use]
pub fn is_state_name(name: &str) -> bool {
    name == ABSENT || parse_state(name).is_some()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::cluster::align::exchange::{WireMember, WirePlan};
    use gammity_core::align::{AlignReason, AlignStatus, Facts};

    fn member(node: &str, present: bool, state: &str, lag: i64, error: Option<i64>) -> WireMember {
        WireMember {
            node: node.to_owned(),
            state: state.to_owned(),
            reason: None,
            lag_us: Some(lag * 1000),
            delay_us: Some(5_000_000),
            error_us: error.map(|e| e * 1000),
            floor_us: Some(2_000_000),
            max_us: Some(30_000_000),
            present,
            clock_bound_us: present.then_some(1_500),
        }
    }

    fn plan(members: Vec<WireMember>) -> WirePlan {
        WirePlan {
            key: "news".to_owned(),
            generation: 4,
            anchor: None,
            next: None,
            pts_shift: 0,
            state: "aligned".to_owned(),
            reason: None,
            reason_ms: None,
            target_us: Some(11_000_000),
            members,
        }
    }

    #[test]
    fn a_set_counts_aligned_members_and_measures_spread_and_worst_error() {
        let view = set_view(plan(vec![
            member("n0", true, "aligned", 0, Some(-40)),
            member("n1", true, "aligned", 4000, Some(70)),
            member("n2", true, "converging", 9000, Some(-300)),
        ]));
        assert_eq!(view.key, "news");
        assert_eq!(view.generation, 4);
        assert_eq!(view.target_ms, Some(11_000));
        assert_eq!((view.aligned, view.present), (2, 3));
        assert_eq!(view.spread_ms, Some(370));
        assert_eq!(view.worst_error_ms, Some(300));
        assert_eq!(view.members[1].lag_ms, Some(4000));
        assert_eq!(view.members[0].clock_uncertain_ms, Some(1));
    }

    #[test]
    fn an_absent_member_shows_its_node_and_what_the_decider_knows_of_its_lag_only() {
        let view = set_view(plan(vec![
            member("n0", true, "aligned", 0, Some(10)),
            member("n2", false, "aligned", 9000, Some(-5000)),
        ]));
        assert_eq!((view.aligned, view.present), (1, 1));
        // The stale error of the absent member is no part of the spread.
        assert_eq!(view.spread_ms, Some(0));
        assert_eq!(view.worst_error_ms, Some(10));
        let gone = &view.members[1];
        assert_eq!(gone.node, "n2");
        assert_eq!(gone.state, ABSENT);
        assert!(!gone.present);
        assert_eq!(gone.lag_ms, Some(9000));
        assert!(gone.delay_ms.is_none() && gone.error_ms.is_none() && gone.reason.is_none());
        assert!(gone.clock_uncertain_ms.is_none());
        let json = serde_json::to_value(gone).unwrap();
        assert!(json.get("delay_ms").is_none(), "{json}");
    }

    #[test]
    fn the_block_of_a_stream_without_a_cluster_has_the_facts_of_its_buffer() {
        let facts = Facts {
            state: gammity_core::align::AlignState::Behind,
            reason: Some(AlignReason::TooFarBehind),
            reason_ms: Some(2300),
            generation: Some(7),
            floor: Duration::from_secs(2),
            max: Duration::from_secs(30),
            delay: Some(Duration::from_millis(2100)),
            target_delay: Some(Duration::from_secs(5)),
            error_ns: Some(-12_000_000),
            buffer_bytes: 4096,
            ..Facts::default()
        };
        let local = LocalStream {
            key: "news".to_owned(),
            stream: "news-hd".to_owned(),
            status: Arc::new(AlignStatus {
                facts,
                ..AlignStatus::default()
            }),
            schedule: None,
            policy: super::super::plan::Policy::default(),
        };
        let a = stream_align(&local, None);
        assert_eq!(a.key, "news");
        assert_eq!(a.state, "behind");
        assert_eq!(a.reason.as_deref(), Some("too_far_behind"));
        assert_eq!(a.reason_ms, Some(2300));
        assert_eq!(a.generation, Some(7));
        assert_eq!(a.delay_ms, Some(2100));
        assert_eq!(a.target_delay_ms, Some(5000));
        assert_eq!(a.error_ms, Some(-12));
        assert_eq!((a.floor_ms, a.max_ms, a.buffer_bytes), (2000, 30_000, 4096));
        assert!(a.lag_ms.is_none() && a.decider.is_none() && a.plan_age_ms.is_none());
        assert_eq!(a.retargets, 0);
        // The same block, flattened, in the view of the cluster.
        let row = AlignStreamView {
            stream: "news-hd".to_owned(),
            input: Some("main".to_owned()),
            align: a,
        };
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["stream"], "news-hd");
        assert_eq!(json["input"], "main");
        assert_eq!(json["state"], "behind");
        assert_eq!(json["target_delay_ms"], 5000);
    }

    #[test]
    fn the_state_filter_knows_every_state_and_absent() {
        for s in [
            "aligned",
            "converging",
            "behind",
            "ahead",
            "alone",
            "no_plan",
            "different_source",
            "unsupported",
            "fed_by_member",
            "off",
            "no_memory",
            "absent",
        ] {
            assert!(is_state_name(s), "{s}");
        }
        assert!(!is_state_name("lost"));
    }
}
