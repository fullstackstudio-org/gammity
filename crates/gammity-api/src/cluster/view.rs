//! The `ClusterView` (AD-46): what this node knows about every other node, updated by the
//! heartbeat poller and read by everything else. All cluster decisions read this in-memory
//! view; none does I/O on a request path.
//!
//! The transitions take the time as an argument, so they are tested with a fake clock:
//!
//! - an answer with a valid signature makes a node `up` (`draining` when it says so,
//!   `incompatible` when its major protocol version differs);
//! - an answer that refuses our signature, or whose signature does not verify, makes it
//!   `unauthorized` at once;
//! - a failed poll counts as a miss: after [`SUSPECT_AFTER_MISSES`] misses in a row the node
//!   is `suspect`, and once nothing was heard for `dead_after` (or never) it is `down`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::dto::{Catalogue, DvrRanges, NodeState, NodeStatus};

/// Misses in a row after which a node is `suspect`.
pub const SUSPECT_AFTER_MISSES: u32 = 2;

/// A clock skew above this is a warning state.
pub const SKEW_WARNING: Duration = Duration::from_secs(5);

/// The cluster protocol version this build speaks. A newer minor version is compatible; the
/// minor version says which features of the shared config a node understands:
///
/// - `1.1`: inline stream transcoding (`streams[].transcode`, `outputs[].rendition`, AD-75),
///   lowered by every node itself.
/// - `1.2`: node-level sharing (AD-N15): the policy of each node in the manifest
///   (`cluster.nodes[].sync`) and the stream fields every node keeps for itself
///   (`cluster.sync.own`).
pub const PROTOCOL: &str = "1.2";

/// The protocol minor version (of major 1) from which a node lowers inline transcoding.
pub const INLINE_TRANSCODING_MINOR: u32 = 1;

/// The protocol minor version (of major 1) from which a node applies node-level sharing.
pub const NODE_POLICY_MINOR: u32 = 2;

/// The major part of a `major.minor` protocol version.
#[must_use]
pub fn protocol_major(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// The minor part of a `major.minor` protocol version (`0` when there is none).
#[must_use]
pub fn protocol_minor(version: &str) -> Option<u32> {
    match version.split_once('.') {
        Some((_, minor)) => minor.parse().ok(),
        None => version.parse::<u32>().ok().map(|_| 0),
    }
}

/// Whether a node that speaks protocol `version` lowers inline transcoding (AD-75) like this
/// build: nodes that lower differently would disagree on the jobs.
#[must_use]
pub fn supports_inline_transcoding(version: &str) -> bool {
    at_least(version, INLINE_TRANSCODING_MINOR)
}

/// Whether a node that speaks protocol `version` applies node-level sharing (AD-N15): the
/// node policies of the manifest and `own`. An older node would ignore them silently (the
/// manifest) or refuse the whole shared state (`own`).
#[must_use]
pub fn supports_node_policy(version: &str) -> bool {
    at_least(version, NODE_POLICY_MINOR)
}

/// Whether `version` is at least `1.<minor>`.
fn at_least(version: &str, minor: u32) -> bool {
    match (protocol_major(version), protocol_minor(version)) {
        (Some(1), Some(m)) => m >= minor,
        (Some(major), Some(_)) => major > 1,
        _ => false,
    }
}

/// Why a poll did not produce a usable status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollFailure {
    /// The peer refused our signature (401).
    Refused(String),
    /// The peer's answer carries no valid signature: it uses another secret, or someone else
    /// answers at its address.
    BadResponseSignature,
    /// The peer verified our request but is over its request quota (a signed `busy`): it is
    /// alive and shares our key, so it never becomes `down` or `unauthorized` for this.
    Busy,
    /// The peer did not answer (connection, timeout, server error, garbage).
    Unreachable(String),
}

/// What this node knows about one other node.
#[derive(Debug, Clone)]
pub struct PeerView {
    /// Current state.
    pub state: NodeState,
    /// When it entered this state.
    pub state_since: Instant,
    /// When it last answered with a valid status.
    pub last_ok: Option<Instant>,
    /// Polls missed in a row.
    pub missed: u32,
    /// Round trip of the last successful poll.
    pub rtt: Option<Duration>,
    /// Estimated clock difference, peer minus us, milliseconds.
    pub skew_ms: Option<i64>,
    /// The last status document.
    pub status: Option<Arc<NodeStatus>>,
    /// Why the last poll failed.
    pub error: Option<String>,
    /// The last catalogue fetched, with its generation.
    pub catalogue: Option<Arc<Catalogue>>,
    /// The position of every stream id in [`PeerView::catalogue`].
    pub catalogue_index: Arc<std::collections::HashMap<String, usize>>,
    /// The last DVR range table fetched.
    pub dvr: Option<Arc<DvrRanges>>,
    /// The cluster clock ([`super::clock`], `CLOCK_BOOTTIME` on Linux) when the last
    /// successful poll was sent: what its answer says was true at or after this moment.
    pub sent_at_ms: Option<u64>,
    /// The cluster clock when the last successful poll's answer arrived (stamped per answer,
    /// not after the whole round). Placement measures "last heard from" with this.
    pub last_ok_ms: Option<u64>,
}

impl PeerView {
    fn new(now: Instant) -> Self {
        Self {
            state: NodeState::Down,
            state_since: now,
            last_ok: None,
            missed: 0,
            rtt: None,
            skew_ms: None,
            status: None,
            error: Some("not reached yet".to_owned()),
            catalogue: None,
            catalogue_index: Arc::default(),
            dvr: None,
            sent_at_ms: None,
            last_ok_ms: None,
        }
    }

    /// The catalogue entry of stream `id`, when the catalogue was read and lists it.
    #[must_use]
    pub fn catalogue_entry(&self, id: &str) -> Option<&crate::dto::CatalogueEntry> {
        let i = *self.catalogue_index.get(id)?;
        self.catalogue.as_ref()?.streams.get(i)
    }

    /// How many streams of the catalogue are `behind` or `ahead` of their alignment plan.
    #[must_use]
    pub fn unaligned_streams(&self) -> u32 {
        let n = self.catalogue.as_ref().map_or(0, |c| {
            c.streams
                .iter()
                .filter(|e| e.aligned == Some(false))
                .count()
        });
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    fn set_state(&mut self, state: NodeState, now: Instant) {
        if self.state != state {
            self.state = state;
            self.state_since = now;
        }
    }

    /// Whether the clock skew is above [`SKEW_WARNING`].
    #[must_use]
    pub fn clock_warning(&self) -> bool {
        let limit = i64::try_from(SKEW_WARNING.as_millis()).unwrap_or(i64::MAX);
        self.skew_ms.is_some_and(|s| s.abs() > limit)
    }

    /// Whether the peer's catalogue changed since the one we hold (or we hold none).
    #[must_use]
    pub fn needs_catalogue(&self) -> bool {
        match (&self.status, &self.catalogue) {
            (Some(s), Some(c)) => usable(self.state) && s.catalogue_gen != c.generation,
            (Some(_), None) => usable(self.state),
            (None, _) => false,
        }
    }

    /// Whether the peer's DVR range table changed since the one we hold.
    #[must_use]
    pub fn needs_dvr(&self) -> bool {
        match (&self.status, &self.dvr) {
            (Some(s), Some(d)) => usable(self.state) && s.dvr_gen != d.generation,
            // Generation 0 means "no archive": nothing to fetch.
            (Some(s), None) => usable(self.state) && s.dvr_gen != 0,
            (None, _) => false,
        }
    }
}

/// Whether a node in `state` is worth fetching from.
fn usable(state: NodeState) -> bool {
    matches!(state, NodeState::Up | NodeState::Draining)
}

/// What this node knows about the others, by node id.
#[derive(Debug, Clone, Default)]
pub struct ClusterView {
    peers: BTreeMap<String, PeerView>,
}

impl ClusterView {
    /// An empty view.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps exactly the peers `ids` (new ones start `down`; removed ones are forgotten).
    pub fn set_peers<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>, now: Instant) {
        let ids: Vec<&str> = ids.into_iter().collect();
        self.peers.retain(|id, _| ids.contains(&id.as_str()));
        for id in ids {
            self.peers
                .entry(id.to_owned())
                .or_insert_with(|| PeerView::new(now));
        }
    }

    /// The view of `id`.
    #[must_use]
    pub fn peer(&self, id: &str) -> Option<&PeerView> {
        self.peers.get(id)
    }

    /// Every peer, by id.
    pub fn peers(&self) -> impl Iterator<Item = (&String, &PeerView)> {
        self.peers.iter()
    }

    /// Records a valid status of `id`, polled with round trip `rtt`; `local_mid_ms` is our
    /// clock halfway through the poll, for the skew estimate.
    pub fn record_ok(
        &mut self,
        id: &str,
        status: NodeStatus,
        rtt: Duration,
        local_mid_ms: u64,
        now: Instant,
    ) {
        let Some(peer) = self.peers.get_mut(id) else {
            return;
        };
        let theirs = i128::from(status.now_ms);
        let ours = i128::from(local_mid_ms);
        peer.skew_ms = i64::try_from(theirs - ours).ok();
        peer.rtt = Some(rtt);
        peer.last_ok = Some(now);
        peer.missed = 0;
        let ours_major = protocol_major(PROTOCOL);
        let state = if protocol_major(&status.protocol) != ours_major {
            peer.error = Some(format!(
                "protocol {} is not compatible with {PROTOCOL}",
                status.protocol
            ));
            NodeState::Incompatible
        } else if status.draining {
            peer.error = None;
            NodeState::Draining
        } else {
            peer.error = None;
            NodeState::Up
        };
        peer.set_state(state, now);
        peer.status = Some(Arc::new(status));
    }

    /// Records the cluster clock of the poll of `id` that [`ClusterView::record_ok`] just
    /// recorded: when it was sent and when its answer arrived.
    pub fn record_clock(&mut self, id: &str, sent_at_ms: u64, answered_ms: u64) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.sent_at_ms = Some(sent_at_ms);
            peer.last_ok_ms = Some(answered_ms);
        }
    }

    /// Records a failed poll of `id`.
    pub fn record_failure(
        &mut self,
        id: &str,
        failure: PollFailure,
        dead_after: Duration,
        now: Instant,
    ) {
        let Some(peer) = self.peers.get_mut(id) else {
            return;
        };
        match failure {
            PollFailure::Refused(reason) => {
                peer.missed = peer.missed.saturating_add(1);
                peer.error = Some(format!("the node refuses our signature: {reason}"));
                peer.set_state(NodeState::Unauthorized, now);
            }
            PollFailure::BadResponseSignature => {
                peer.missed = peer.missed.saturating_add(1);
                peer.error = Some(
                    "the answer carries no valid cluster signature (another secret?)".to_owned(),
                );
                peer.set_state(NodeState::Unauthorized, now);
            }
            PollFailure::Busy => {
                peer.missed = peer.missed.saturating_add(1);
                peer.error = Some("the node is busy (too many requests from this node)".to_owned());
                let state = match peer.state {
                    NodeState::Up | NodeState::Draining if peer.missed < SUSPECT_AFTER_MISSES => {
                        peer.state
                    }
                    NodeState::Up | NodeState::Draining | NodeState::Down => NodeState::Suspect,
                    other => other,
                };
                peer.set_state(state, now);
            }
            PollFailure::Unreachable(reason) => {
                peer.missed = peer.missed.saturating_add(1);
                peer.error = Some(reason);
                let dead = peer
                    .last_ok
                    .is_none_or(|t| now.saturating_duration_since(t) >= dead_after);
                let state = if dead {
                    NodeState::Down
                } else if peer.missed >= SUSPECT_AFTER_MISSES {
                    NodeState::Suspect
                } else {
                    peer.state
                };
                peer.set_state(state, now);
            }
        }
    }

    /// Stores the catalogue fetched from `id`.
    pub fn record_catalogue(&mut self, id: &str, catalogue: Catalogue) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.catalogue_index = Arc::new(
                catalogue
                    .streams
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.id.clone(), i))
                    .collect(),
            );
            peer.catalogue = Some(Arc::new(catalogue));
        }
    }

    /// Stores the DVR range table fetched from `id`.
    pub fn record_dvr(&mut self, id: &str, dvr: DvrRanges) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.dvr = Some(Arc::new(dvr));
        }
    }

    /// The peers whose catalogue or DVR table should be fetched, at most `limit` of each
    /// (oldest state first, so no peer starves).
    #[must_use]
    pub fn fetch_plan(&self, limit: usize) -> (Vec<String>, Vec<String>) {
        let mut catalogue: Vec<(&String, &PeerView)> = self
            .peers
            .iter()
            .filter(|(_, p)| p.needs_catalogue())
            .collect();
        catalogue.sort_by_key(|(_, p)| p.catalogue.as_ref().map(|c| c.generation));
        let dvr: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, p)| p.needs_dvr())
            .take(limit)
            .map(|(id, _)| id.clone())
            .collect();
        (
            catalogue
                .into_iter()
                .take(limit)
                .map(|(id, _)| id.clone())
                .collect(),
            dvr,
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DEAD: Duration = Duration::from_millis(4000);

    fn status(gen_: u64) -> NodeStatus {
        NodeStatus {
            protocol: PROTOCOL.to_owned(),
            node: "b".into(),
            now_ms: 1_000_500,
            catalogue_gen: gen_,
            ..NodeStatus::default()
        }
    }

    fn unreachable() -> PollFailure {
        PollFailure::Unreachable("connection refused".into())
    }

    fn view(t0: Instant) -> ClusterView {
        let mut v = ClusterView::new();
        v.set_peers(["b", "c"], t0);
        v
    }

    #[test]
    fn a_new_peer_is_down_until_it_answers() {
        let t0 = Instant::now();
        let mut v = view(t0);
        assert_eq!(v.peer("b").unwrap().state, NodeState::Down);
        v.record_ok("b", status(1), Duration::from_millis(4), 1_000_000, t0);
        let b = v.peer("b").unwrap();
        assert_eq!(b.state, NodeState::Up);
        assert_eq!(b.skew_ms, Some(500));
        assert_eq!(b.rtt, Some(Duration::from_millis(4)));
        assert!(!b.clock_warning());
    }

    #[test]
    fn up_suspect_down_and_back() {
        let t0 = Instant::now();
        let s = |ms| t0 + Duration::from_millis(ms);
        let mut v = view(t0);
        v.record_ok("b", status(1), Duration::ZERO, 0, t0);
        // One miss is tolerated.
        v.record_failure("b", unreachable(), DEAD, s(1000));
        assert_eq!(v.peer("b").unwrap().state, NodeState::Up);
        v.record_failure("b", unreachable(), DEAD, s(2000));
        assert_eq!(v.peer("b").unwrap().state, NodeState::Suspect);
        assert_eq!(v.peer("b").unwrap().state_since, s(2000));
        v.record_failure("b", unreachable(), DEAD, s(3000));
        assert_eq!(v.peer("b").unwrap().state, NodeState::Suspect);
        assert_eq!(v.peer("b").unwrap().state_since, s(2000), "unchanged");
        v.record_failure("b", unreachable(), DEAD, s(4000));
        assert_eq!(v.peer("b").unwrap().state, NodeState::Down);
        v.record_ok("b", status(1), Duration::ZERO, 0, s(5000));
        let b = v.peer("b").unwrap();
        assert_eq!(b.state, NodeState::Up);
        assert_eq!(b.missed, 0);
        assert_eq!(b.error, None);
    }

    #[test]
    fn a_peer_that_never_answered_stays_down() {
        let t0 = Instant::now();
        let mut v = view(t0);
        for k in 1..5 {
            v.record_failure("c", unreachable(), DEAD, t0 + Duration::from_secs(k));
            assert_eq!(v.peer("c").unwrap().state, NodeState::Down);
        }
    }

    #[test]
    fn refusals_and_bad_signatures_are_unauthorized_at_once() {
        let t0 = Instant::now();
        let mut v = view(t0);
        v.record_ok("b", status(1), Duration::ZERO, 0, t0);
        v.record_failure("b", PollFailure::Refused("unauthorized".into()), DEAD, t0);
        assert_eq!(v.peer("b").unwrap().state, NodeState::Unauthorized);
        v.record_failure("c", PollFailure::BadResponseSignature, DEAD, t0);
        assert_eq!(v.peer("c").unwrap().state, NodeState::Unauthorized);
    }

    #[test]
    fn a_busy_node_is_at_worst_suspect() {
        let t0 = Instant::now();
        let mut v = view(t0);
        v.record_ok("b", status(1), Duration::ZERO, 0, t0);
        v.record_failure("b", PollFailure::Busy, DEAD, t0);
        assert_eq!(v.peer("b").unwrap().state, NodeState::Up);
        // Long after the last answer it is still not down: it answers, signed, that it is busy.
        let later = t0 + DEAD * 3;
        for _ in 0..5 {
            v.record_failure("b", PollFailure::Busy, DEAD, later);
        }
        let b = v.peer("b").unwrap();
        assert_eq!(b.state, NodeState::Suspect);
        assert!(b.error.as_deref().unwrap().contains("busy"));
    }

    #[test]
    fn draining_incompatible_and_skew() {
        let t0 = Instant::now();
        let mut v = view(t0);
        let mut s = status(1);
        s.draining = true;
        v.record_ok("b", s, Duration::ZERO, 0, t0);
        assert_eq!(v.peer("b").unwrap().state, NodeState::Draining);
        let mut s = status(1);
        s.protocol = "2.0".into();
        s.now_ms = 10_000;
        v.record_ok("c", s, Duration::ZERO, 2_000, t0);
        let c = v.peer("c").unwrap();
        assert_eq!(c.state, NodeState::Incompatible);
        assert_eq!(c.skew_ms, Some(8_000));
        assert!(c.clock_warning());
        // A newer minor version is compatible.
        let mut s = status(1);
        s.protocol = "1.7".into();
        v.record_ok("c", s, Duration::ZERO, 0, t0);
        assert_eq!(v.peer("c").unwrap().state, NodeState::Up);
    }

    #[test]
    fn the_catalogue_is_fetched_only_when_its_generation_changed() {
        let t0 = Instant::now();
        let mut v = view(t0);
        assert!(!v.peer("b").unwrap().needs_catalogue(), "no status yet");
        v.record_ok("b", status(3), Duration::ZERO, 0, t0);
        assert!(v.peer("b").unwrap().needs_catalogue());
        assert_eq!(v.fetch_plan(4).0, vec!["b".to_owned()]);
        v.record_catalogue(
            "b",
            Catalogue {
                generation: 3,
                streams: Vec::new(),
            },
        );
        assert!(!v.peer("b").unwrap().needs_catalogue());
        // Polls with the same generation do not ask for it again.
        for k in 1..4 {
            v.record_ok(
                "b",
                status(3),
                Duration::ZERO,
                0,
                t0 + Duration::from_secs(k),
            );
            assert!(v.fetch_plan(4).0.is_empty());
        }
        v.record_ok(
            "b",
            status(4),
            Duration::ZERO,
            0,
            t0 + Duration::from_secs(5),
        );
        assert_eq!(v.fetch_plan(4).0, vec!["b".to_owned()]);
        // A peer that is down is not fetched from.
        v.record_failure(
            "b",
            unreachable(),
            Duration::ZERO,
            t0 + Duration::from_secs(9),
        );
        assert!(v.fetch_plan(4).0.is_empty());
        // DVR generation 0 means no archive.
        assert!(v.fetch_plan(4).1.is_empty());
    }

    #[test]
    fn the_fetch_plan_is_bounded() {
        let t0 = Instant::now();
        let mut v = ClusterView::new();
        let ids: Vec<String> = (0..20).map(|i| format!("n{i}")).collect();
        v.set_peers(ids.iter().map(String::as_str), t0);
        for id in &ids {
            v.record_ok(id, status(1), Duration::ZERO, 0, t0);
        }
        assert_eq!(v.fetch_plan(4).0.len(), 4);
    }

    #[test]
    fn peers_follow_the_config() {
        let t0 = Instant::now();
        let mut v = view(t0);
        v.record_ok("b", status(1), Duration::ZERO, 0, t0);
        v.set_peers(["b", "d"], t0);
        assert!(v.peer("c").is_none());
        assert_eq!(v.peer("b").unwrap().state, NodeState::Up, "kept");
        assert_eq!(v.peer("d").unwrap().state, NodeState::Down);
    }

    #[test]
    fn protocol_major_parses() {
        assert_eq!(protocol_major("1.0"), Some(1));
        assert_eq!(protocol_major("12.3"), Some(12));
        assert_eq!(protocol_major("x"), None);
    }

    #[test]
    fn the_protocol_says_who_lowers_inline_transcoding() {
        assert_eq!(protocol_minor("1.1"), Some(1));
        assert_eq!(protocol_minor("1"), Some(0));
        assert_eq!(protocol_minor("1.x"), None);
        assert!(supports_inline_transcoding(PROTOCOL));
        assert!(supports_node_policy(PROTOCOL));
        assert!(!supports_node_policy("1.1"));
        assert!(supports_node_policy("2.0"));
        assert!(supports_inline_transcoding("1.7"));
        assert!(supports_inline_transcoding("2.0"));
        assert!(!supports_inline_transcoding("1.0"));
        assert!(!supports_inline_transcoding("1"));
        assert!(!supports_inline_transcoding("garbage"));
    }
}
