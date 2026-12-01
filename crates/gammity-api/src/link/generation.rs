//! Generations and the change cursor of the link (AD-72 point 5): how a peer learns that a
//! stream changed.
//!
//! [`Generations`] keeps, per stream, the facts the descriptor is built from (so a request
//! never collects anything), a monotonic **generation** that moves when the stable part of
//! the descriptor moves, and a global **change cursor** with a ring of the last
//! [`RING`] changes.
//!
//! - *Stable* means: everything except `state.bitrate_kbps` and `state.since` (volatile, the
//!   value of the moment) and the recorded DVR ranges. The ranges move the generation (and
//!   `ranges_generation`) at most once per [`RANGES_EVERY`] per stream.
//! - A tick ([`Generations::apply`]) takes one observation per enabled stream, so the work
//!   per second is one hash per stream and a ring entry per *change*, whatever the number of
//!   peers watching.
//! - What a peer may see is a map of the config ([`Generations::grant`]), rebuilt when the
//!   config changes. A stream that *enters* a peer's grant produces a change for that peer
//!   only; one that *leaves* it (or is gone) produces a `removed` entry for that peer only,
//!   so a peer never learns anything about streams outside its grant, not even that they
//!   changed.
//! - The cursor starts at `unix seconds << 20`, so after a restart an old cursor is below the
//!   new floor and the subscriber is told to read the catalogue again (`reset`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::Config;
use tokio::sync::watch;

use super::descriptor::{StreamFacts, limit_ranges, quantize_peak};
use super::grants::{self, ShareSet};

/// The grant class every other node of the cluster shares (task 15.4): one map and one set of
/// changes for all of them, whatever the number of nodes. No configured peer id can look like
/// this (ids start with a letter or digit).
pub const CLUSTER_CLASS: &str = "\u{0}cluster";

/// Changes remembered; an older cursor answers `reset`.
pub const RING: usize = 4096;

/// The recorded ranges of a stream move the generation at most this often.
pub const RANGES_EVERY: Duration = Duration::from_secs(10);

/// What one tick observed of one stream.
#[derive(Debug)]
pub struct Observation {
    /// Stream id.
    pub id: String,
    /// The facts of the moment. `ranges` and `max_bitrate_kbps` are ignored: the registry
    /// owns them (throttle and peak).
    pub facts: StreamFacts,
    /// The recorded ranges (Unix seconds), when the tick read them (it does so at most once
    /// per [`RANGES_EVERY`] per stream); `None` keeps the previous ones.
    pub ranges: Option<Vec<(u64, u64)>>,
}

#[derive(Debug)]
struct Entry {
    facts: Arc<StreamFacts>,
    stable: u64,
    ranges: u64,
    generation: u64,
    ranges_generation: u64,
    ranges_at: Option<Instant>,
    peak_kbps: u32,
    moved_tick: u64,
}

#[derive(Debug)]
struct Change {
    cursor: u64,
    id: String,
    /// `Some(peer)`: only that peer is told (it entered or left the grant).
    peer: Option<String>,
}

#[derive(Debug)]
struct State {
    /// The last cursor handed out.
    cursor: u64,
    /// The highest cursor that fell out of the ring (cursors at or below it are gone).
    floor: u64,
    ring: VecDeque<Change>,
    entries: BTreeMap<String, Entry>,
    /// Per peer: the streams it may see and what it may read of each.
    grants: HashMap<String, HashMap<String, ShareSet>>,
    /// Per peer and stream: the fingerprint of the component filter of its pull (task
    /// 15L.13; 0 without one). A change is a change of that peer's descriptor.
    filters: HashMap<String, HashMap<String, u64>>,
    /// Per peer: moves when its catalogue changed in any way.
    catalogue: HashMap<String, u64>,
    config: Option<Arc<Config>>,
    populated: bool,
    /// Counts the ticks (a stream that moved in this tick needs no second step).
    tick: u64,
    /// Streams whose share changed for some peer, to be stepped once at the end of the tick.
    reshaped: HashSet<String>,
}

/// The facts, generations and change cursor of every stream the publisher offers.
#[derive(Debug)]
pub struct Generations {
    state: Mutex<State>,
    wake: watch::Sender<u64>,
}

/// What a stream looks like to the registry.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The facts the descriptor is built from.
    pub facts: Arc<StreamFacts>,
    /// Generation of the descriptor.
    pub generation: u64,
    /// Generation of the recorded ranges.
    pub ranges_generation: u64,
}

/// The answer of [`Generations::changes`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Delta {
    /// The cursor is from another run or older than the ring.
    pub reset: bool,
    /// `(stream, Some(generation))`, or `(stream, None)` for a stream that left the grant.
    pub streams: Vec<(String, Option<u64>)>,
    /// The cursor to continue from.
    pub cursor: u64,
    /// More changes wait.
    pub more: bool,
}

/// The start of the cursor space of this run.
#[must_use]
pub fn clock_base() -> u64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    secs << 20
}

impl Generations {
    /// An empty registry whose cursors start after `base`.
    #[must_use]
    pub fn new(base: u64) -> Self {
        Self {
            state: Mutex::new(State {
                cursor: base,
                floor: base,
                ring: VecDeque::new(),
                entries: BTreeMap::new(),
                grants: HashMap::new(),
                filters: HashMap::new(),
                catalogue: HashMap::new(),
                config: None,
                populated: false,
                tick: 0,
                reshaped: HashSet::new(),
            }),
            wake: watch::channel(base).0,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A receiver that is notified (with the cursor) whenever a change was recorded.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.wake.subscribe()
    }

    /// The last cursor handed out.
    #[must_use]
    pub fn cursor(&self) -> u64 {
        self.lock().cursor
    }

    /// Whether the registry was built from this very config (by pointer).
    #[must_use]
    pub fn is_current(&self, config: &Arc<Config>) -> bool {
        self.lock()
            .config
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, config))
    }

    /// Brings the grants in line with `config` (records the changes of every peer's view).
    /// Cheap when the config is the one already seen.
    pub fn sync(&self, config: &Arc<Config>) {
        let mut s = self.lock();
        let changed = Self::sync_locked(&mut s, config);
        Self::flush_reshaped(&mut s);
        if changed {
            self.wake.send_replace(s.cursor);
        }
    }

    fn push(s: &mut State, id: &str, peer: Option<&str>) {
        s.cursor += 1;
        s.ring.push_back(Change {
            cursor: s.cursor,
            id: id.to_owned(),
            peer: peer.map(str::to_owned),
        });
        while s.ring.len() > RING {
            if let Some(old) = s.ring.pop_front() {
                s.floor = old.cursor;
            }
        }
    }

    /// The key `peer` is kept under: the shared class for another node of the cluster.
    fn class<'a>(s: &State, peer: &'a str) -> &'a str {
        let node = s
            .config
            .as_ref()
            .and_then(|c| c.cluster.as_ref())
            .is_some_and(|c| crate::cluster::link_keys::is_other_node(c, peer));
        if node { CLUSTER_CLASS } else { peer }
    }

    fn bump_catalogue(s: &mut State, peer: &str) {
        *s.catalogue.entry(peer.to_owned()).or_insert(0) += 1;
    }

    fn sync_locked(s: &mut State, config: &Arc<Config>) -> bool {
        if s.config.as_ref().is_some_and(|c| Arc::ptr_eq(c, config)) {
            return false;
        }
        let mut fresh: HashMap<String, HashMap<String, ShareSet>> = HashMap::new();
        let mut fresh_filters: HashMap<String, HashMap<String, u64>> = HashMap::new();
        let cluster_peer = config
            .cluster
            .as_ref()
            .filter(|c| c.nodes.iter().any(|n| n.id != c.id))
            .map(|_| gammity_config::model::LinkPeer::cluster_node(CLUSTER_CLASS));
        for peer in config
            .link
            .peers
            .iter()
            .filter(|p| p.enabled)
            .chain(cluster_peer.as_ref())
        {
            let mut streams = HashMap::new();
            let mut filters = HashMap::new();
            for stream in &config.streams {
                if grants::visible(peer, stream) {
                    streams.insert(
                        stream.id.clone(),
                        grants::share(peer, stream, grants::facilities(stream)),
                    );
                    let fp = super::serve_ts::effective_filter(peer, stream)
                        .map_or(0, |f| f.fingerprint());
                    if fp != 0 {
                        filters.insert(stream.id.clone(), fp);
                    }
                }
            }
            fresh.insert(peer.id.clone(), streams);
            fresh_filters.insert(peer.id.clone(), filters);
        }
        let mut changed = false;
        if s.populated {
            // What entered and what left each peer's view; a grant whose share changed is a
            // change of the descriptor of that peer too (the generation moves, so a peer that
            // fetches only on a new generation notices).
            for (peer, streams) in &fresh {
                let before = s.grants.get(peer);
                let filter_of = |m: Option<&HashMap<String, u64>>, id: &str| {
                    m.and_then(|f| f.get(id)).copied().unwrap_or(0)
                };
                let old_filters = s.filters.get(peer);
                let new_filters = fresh_filters.get(peer);
                let mut moves: Vec<String> = Vec::new();
                for (id, share) in streams {
                    let same_filter = filter_of(old_filters, id) == filter_of(new_filters, id);
                    match before.and_then(|b| b.get(id)) {
                        Some(old) if old == share && same_filter => {}
                        Some(_) => {
                            s.reshaped.insert(id.clone());
                            moves.push(id.clone());
                        }
                        // A new peer knows nothing: its first read is the catalogue.
                        None if before.is_some() => moves.push(id.clone()),
                        None => {}
                    }
                }
                if let Some(before) = before {
                    moves.extend(
                        before
                            .keys()
                            .filter(|id| !streams.contains_key(*id))
                            .cloned(),
                    );
                }
                moves.sort_unstable();
                for id in &moves {
                    Self::push(s, id, Some(peer));
                    changed = true;
                }
                if !moves.is_empty() {
                    Self::bump_catalogue(s, peer);
                }
            }
        }
        s.catalogue.retain(|p, _| fresh.contains_key(p));
        s.grants = fresh;
        s.filters = fresh_filters;
        s.config = Some(Arc::clone(config));
        changed
    }

    /// Applies one tick: the grants of `config`, then one observation per enabled stream
    /// (streams not observed are dropped). `now` is the time of the tick (the throttle of
    /// the ranges).
    pub fn apply(&self, config: &Arc<Config>, observations: Vec<Observation>, now: Instant) {
        let mut s = self.lock();
        s.tick += 1;
        let mut changed = Self::sync_locked(&mut s, config);
        let populated = s.populated;
        let mut seen: HashSet<String> = HashSet::with_capacity(observations.len());
        for o in observations {
            seen.insert(o.id.clone());
            if Self::observe_locked(&mut s, o, now, populated) {
                changed = true;
            }
        }
        s.entries.retain(|id, _| seen.contains(id));
        Self::flush_reshaped(&mut s);
        s.populated = true;
        if changed {
            self.wake.send_replace(s.cursor);
        }
    }

    /// Steps the generation of the streams whose share changed for a peer, unless they
    /// moved in this very tick anyway (a change counts once).
    fn flush_reshaped(s: &mut State) {
        let tick = s.tick;
        for id in std::mem::take(&mut s.reshaped) {
            if let Some(e) = s.entries.get_mut(&id)
                && e.moved_tick != tick
            {
                e.generation += 1;
                e.moved_tick = tick;
            }
        }
    }

    /// Records one observation; whether it was a change anyone may care about.
    fn observe_locked(s: &mut State, o: Observation, now: Instant, populated: bool) -> bool {
        let Observation {
            id,
            mut facts,
            ranges,
        } = o;
        let entry = s.entries.get(&id);
        let tick = s.tick;
        let e_moved = entry.map_or(0, |e| e.moved_tick);
        // The peak since on air, in steps.
        let mut peak = entry.map_or(0, |e| e.peak_kbps);
        if facts.dynamic.on_air {
            peak = peak.max(facts.dynamic.bitrate_kbps);
        } else {
            peak = 0;
        }
        facts.dynamic.max_bitrate_kbps = (peak > 0).then(|| quantize_peak(peak));
        // The ranges: only a fresh reading that the throttle lets through.
        let mut ranges_at = entry.and_then(|e| e.ranges_at);
        let mut accepted = false;
        facts.dynamic.ranges =
            entry.map_or_else(Default::default, |e| Arc::clone(&e.facts.dynamic.ranges));
        if let Some(fresh) = ranges {
            let due = ranges_at.is_none_or(|t| now.saturating_duration_since(t) >= RANGES_EVERY);
            let fresh = Arc::new(limit_ranges(fresh));
            if due && *fresh != *facts.dynamic.ranges {
                facts.dynamic.ranges = fresh;
                accepted = true;
            }
        }
        let stable = facts.stable_hash();
        let ranges_hash = facts.ranges_hash();
        let facts = Arc::new(facts);

        let (generation, ranges_generation, moved) = match entry {
            None => (1, 1, true),
            Some(e) => {
                let stable_moved = e.stable != stable;
                let ranges_moved = accepted && e.ranges != ranges_hash;
                (
                    e.generation + u64::from(stable_moved || ranges_moved),
                    e.ranges_generation + u64::from(ranges_moved),
                    stable_moved || ranges_moved,
                )
            }
        };
        if accepted || entry.is_none() {
            ranges_at = Some(now);
        }
        s.entries.insert(
            id.clone(),
            Entry {
                facts,
                stable,
                ranges: ranges_hash,
                generation,
                ranges_generation,
                ranges_at,
                peak_kbps: peak,
                moved_tick: if moved { tick } else { e_moved },
            },
        );
        if !moved || !populated {
            return false;
        }
        Self::push(s, &id, None);
        let peers: Vec<String> = s
            .grants
            .iter()
            .filter(|(_, streams)| streams.contains_key(&id))
            .map(|(p, _)| p.clone())
            .collect();
        for peer in &peers {
            Self::bump_catalogue(s, peer);
        }
        true
    }

    /// The facts and generations of stream `id`.
    #[must_use]
    pub fn snapshot(&self, id: &str) -> Option<Snapshot> {
        self.lock().entries.get(id).map(|e| Snapshot {
            facts: Arc::clone(&e.facts),
            generation: e.generation,
            ranges_generation: e.ranges_generation,
        })
    }

    /// The generation of the descriptor of `id` (0 when unknown).
    #[must_use]
    pub fn generation_of(&self, id: &str) -> u64 {
        self.lock().entries.get(id).map_or(0, |e| e.generation)
    }

    /// What `peer` may read of stream `id`, or `None` when the stream does not exist for it.
    #[must_use]
    pub fn grant(&self, peer: &str, id: &str) -> Option<ShareSet> {
        let s = self.lock();
        s.grants.get(Self::class(&s, peer))?.get(id).copied()
    }

    /// The catalogue generation of `peer`.
    #[must_use]
    pub fn catalogue_generation(&self, peer: &str) -> u64 {
        let s = self.lock();
        s.catalogue.get(Self::class(&s, peer)).copied().unwrap_or(0)
    }

    /// One page of the catalogue of `peer`: the streams after `after` (exclusive, ordered by
    /// id) it may see, at most `limit`, with the id to continue from.
    #[must_use]
    pub fn page(
        &self,
        peer: &str,
        after: Option<&str>,
        limit: usize,
    ) -> (Vec<(String, Snapshot, ShareSet)>, Option<String>) {
        let s = self.lock();
        let Some(grants) = s.grants.get(Self::class(&s, peer)) else {
            return (Vec::new(), None);
        };
        let lower = after.map_or(std::ops::Bound::Unbounded, |a| {
            std::ops::Bound::Excluded(a.to_owned())
        });
        let mut out = Vec::new();
        let mut more = false;
        for (id, e) in s.entries.range((lower, std::ops::Bound::Unbounded)) {
            let Some(share) = grants.get(id) else {
                continue;
            };
            if out.len() == limit {
                more = true;
                break;
            }
            out.push((
                id.clone(),
                Snapshot {
                    facts: Arc::clone(&e.facts),
                    generation: e.generation,
                    ranges_generation: e.ranges_generation,
                },
                *share,
            ));
        }
        let next = more
            .then(|| out.last().map(|(id, _, _)| id.clone()))
            .flatten();
        (out, next)
    }

    /// The changes after `cursor` that `peer` may be told about (at most `max` streams, the
    /// newest state of each).
    #[must_use]
    pub fn changes(&self, peer: &str, cursor: u64, max: usize) -> Delta {
        let s = self.lock();
        if cursor > s.cursor || cursor < s.floor {
            return Delta {
                reset: true,
                cursor: s.cursor,
                ..Delta::default()
            };
        }
        let peer = Self::class(&s, peer);
        let grants = s.grants.get(peer);
        let first = s.ring.partition_point(|c| c.cursor <= cursor);
        let mut order: Vec<String> = Vec::new();
        let mut latest: HashMap<&str, Option<u64>> = HashMap::new();
        let mut reached = cursor;
        let mut more = false;
        for change in s.ring.iter().skip(first) {
            let visible = grants.is_some_and(|g| g.contains_key(&change.id));
            let told = match &change.peer {
                None => visible,
                Some(p) => p == peer,
            };
            if told {
                if !latest.contains_key(change.id.as_str()) && order.len() == max {
                    more = true;
                    break;
                }
                let generation = if visible {
                    match s.entries.get(&change.id) {
                        Some(e) => Some(e.generation),
                        None => {
                            reached = change.cursor;
                            continue;
                        }
                    }
                } else {
                    None
                };
                if latest.insert(&change.id, generation).is_none() {
                    order.push(change.id.clone());
                }
            }
            reached = change.cursor;
        }
        let streams = order
            .into_iter()
            .map(|id| {
                let g = latest.get(id.as_str()).copied().flatten();
                (id, g)
            })
            .collect();
        Delta {
            reset: false,
            streams,
            cursor: if more { reached } else { s.cursor },
            more,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod testing {
    use super::*;
    use crate::link::descriptor::{DynamicFacts, FixedFacts};

    /// A config with `streams` linked streams (`s0000`, ..., three categories) and `peers`.
    pub(crate) fn config(streams: usize, peers: &str) -> Arc<Config> {
        let list: Vec<String> = (0..streams)
            .map(|i| {
                format!(
                    r#"{{ "id": "s{i:04}", "name": "Stream {i}", "category": "c{}",
                      "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                      "outputs": [{{ "type": "link", "id": "l" }}] }}"#,
                    i % 3
                )
            })
            .collect();
        Arc::new(
            serde_json::from_str(&format!(
                r#"{{ "version": 1, "link": {{ "peers": [{peers}] }}, "streams": [{}] }}"#,
                list.join(",")
            ))
            .unwrap(),
        )
    }

    pub(crate) const PEER_A: &str = r#"{ "id": "a", "key": "0123456789abcdef0123456789abcdef" }"#;
    pub(crate) const PEER_B: &str = r#"{ "id": "b", "key": "0123456789abcdef0123456789abcdef", "streams": { "categories": ["c0"] } }"#;

    /// One observation per enabled stream, with the dynamic facts of `f`.
    pub(crate) fn observe(config: &Config, f: impl Fn(&str) -> DynamicFacts) -> Vec<Observation> {
        config
            .streams
            .iter()
            .filter(|s| s.enabled)
            .map(|s| Observation {
                id: s.id.clone(),
                facts: StreamFacts {
                    fixed: Arc::new(FixedFacts::from_config(config, s)),
                    dynamic: f(&s.id),
                },
                ranges: None,
            })
            .collect()
    }

    /// Every stream on air at `bitrate` kbit/s.
    pub(crate) fn up(bitrate: u32) -> impl Fn(&str) -> DynamicFacts {
        move |_| DynamicFacts {
            on_air: true,
            bitrate_kbps: bitrate,
            ..DynamicFacts::default()
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::link::descriptor::{DynamicFacts, FixedFacts};

    #[test]
    fn a_bitrate_change_moves_nothing_and_a_state_change_moves_exactly_once() {
        let g = Generations::new(1000);
        let c = config(2, PEER_A);
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1000)), t);
        assert_eq!(g.generation_of("s0000"), 1);
        let cursor = g.cursor();
        g.apply(&c, observe(&c, up(600)), t);
        assert_eq!(g.generation_of("s0000"), 1, "the bitrate is volatile");
        assert_eq!(g.cursor(), cursor, "and no change is recorded");
        // The first tick only populates: no change entries.
        assert_eq!(cursor, 1000);
        // Off air: moves once, however long it stays.
        let down = |_: &str| DynamicFacts::default();
        g.apply(&c, observe(&c, down), t);
        g.apply(&c, observe(&c, down), t);
        assert_eq!(g.generation_of("s0000"), 2);
        assert_eq!(g.cursor(), cursor + 2, "one change per stream");
        // The peak rose with the bitrate and fell to nothing when the stream went off air.
        assert_eq!(
            g.snapshot("s0000").unwrap().facts.dynamic.max_bitrate_kbps,
            None
        );
    }

    /// [`config`] with a cluster of `nodes` nodes (`n0` is this one).
    fn in_cluster(streams: usize, nodes: usize) -> Arc<Config> {
        let mut v = serde_json::to_value(&*config(streams, PEER_A)).unwrap();
        let list: Vec<serde_json::Value> = (0..nodes)
            .map(|i| serde_json::json!({ "id": format!("n{i}"), "url": format!("http://127.0.0.1:{}", 9000 + i) }))
            .collect();
        v["cluster"] = serde_json::json!({
            "id": "n0", "secret": "cluster-secret-0123456789abcdef-0123",
            "allow_plaintext": true, "nodes": list,
        });
        // The peer key was redacted on the way out; put a valid one back.
        v["link"]["peers"][0]["key"] = "0123456789abcdef0123456789abcdef".into();
        Arc::new(serde_json::from_value(v).unwrap())
    }

    #[test]
    fn every_node_of_the_cluster_shares_one_grant() {
        let g = Generations::new(0);
        let c = in_cluster(50, 64);
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1000)), t);
        // One map for the link peer, one for all 63 other nodes.
        assert_eq!(g.lock().grants.len(), 2);
        for node in ["n1", "n63"] {
            assert!(
                g.grant(node, "s0000")
                    .is_some_and(|s| s.contains(gammity_config::model::LinkShare::Ts))
            );
            assert_eq!(g.page(node, None, 500).0.len(), 50);
        }
        assert!(g.grant("n0", "s0000").is_none(), "not this node");
        assert!(g.grant("n64", "s0000").is_none(), "not a node");
        // A change is told to every node with one ring entry.
        let cursor = g.cursor();
        let down = |_: &str| DynamicFacts::default();
        g.apply(&c, observe(&c, down), t);
        assert_eq!(
            g.cursor(),
            cursor + 50,
            "one entry per stream, not per node"
        );
        let delta = g.changes("n7", cursor, 500);
        assert_eq!(delta.streams.len(), 50);
    }

    #[test]
    fn the_peak_moves_the_generation_only_when_a_new_step_is_reached() {
        let g = Generations::new(0);
        let c = config(1, PEER_A);
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1000)), t);
        let gen_ = g.generation_of("s0000");
        g.apply(&c, observe(&c, up(900)), t);
        assert_eq!(g.generation_of("s0000"), gen_, "lower: nothing");
        g.apply(&c, observe(&c, up(1100)), t);
        assert_eq!(g.generation_of("s0000"), gen_ + 1, "a new step");
        g.apply(&c, observe(&c, up(1200)), t);
        assert_eq!(g.generation_of("s0000"), gen_ + 1, "same step");
        assert_eq!(
            g.snapshot("s0000").unwrap().facts.dynamic.max_bitrate_kbps,
            Some(1250)
        );
    }

    #[test]
    fn config_changes_move_the_generation_once() {
        let g = Generations::new(0);
        let a = config(1, PEER_A);
        let t = Instant::now();
        g.apply(&a, observe(&a, up(1)), t);
        let renamed: Arc<Config> = Arc::new({
            let mut c = (*a).clone();
            c.streams[0].name = Some("Renamed".into());
            c
        });
        g.apply(&renamed, observe(&renamed, up(1)), t);
        g.apply(&renamed, observe(&renamed, up(1)), t);
        assert_eq!(g.generation_of("s0000"), 2);
        // A preview output added moves it once.
        let with_preview: Arc<Config> = Arc::new({
            let mut c = (*renamed).clone();
            c.streams[0]
                .outputs
                .push(serde_json::from_str(r#"{ "type": "preview", "id": "pv" }"#).unwrap());
            c
        });
        g.apply(&with_preview, observe(&with_preview, up(1)), t);
        g.apply(&with_preview, observe(&with_preview, up(1)), t);
        assert_eq!(g.generation_of("s0000"), 3);
        // The DVR state moves it once.
        let recording = |_: &str| DynamicFacts {
            on_air: true,
            dvr_state: Some("recording"),
            ..DynamicFacts::default()
        };
        g.apply(&with_preview, observe(&with_preview, recording), t);
        g.apply(&with_preview, observe(&with_preview, recording), t);
        assert_eq!(g.generation_of("s0000"), 4);
    }

    #[test]
    fn recorded_ranges_move_the_generation_at_most_once_per_ten_seconds() {
        let g = Generations::new(0);
        let c = config(1, PEER_A);
        let t0 = Instant::now();
        let with = |ranges: Vec<(u64, u64)>| {
            let mut o = observe(&c, up(1));
            o[0].ranges = Some(ranges);
            o
        };
        g.apply(&c, with(vec![(0, 10)]), t0);
        let first = g.snapshot("s0000").unwrap();
        assert_eq!(first.facts.dynamic.ranges.as_slice(), &[(0, 10)]);
        g.apply(&c, with(vec![(0, 20)]), t0 + Duration::from_secs(3));
        let held = g.snapshot("s0000").unwrap();
        assert_eq!(held.generation, first.generation, "too soon");
        assert_eq!(held.facts.dynamic.ranges.as_slice(), &[(0, 10)]);
        g.apply(&c, with(vec![(0, 30)]), t0 + Duration::from_secs(11));
        let moved = g.snapshot("s0000").unwrap();
        assert_eq!(moved.generation, first.generation + 1);
        assert_eq!(moved.ranges_generation, first.ranges_generation + 1);
        assert_eq!(moved.facts.dynamic.ranges.as_slice(), &[(0, 30)]);
        // The same ranges again: nothing.
        g.apply(&c, with(vec![(0, 30)]), t0 + Duration::from_secs(30));
        assert_eq!(g.snapshot("s0000").unwrap().generation, moved.generation);
        // Not read this tick: kept.
        g.apply(&c, observe(&c, up(1)), t0 + Duration::from_secs(60));
        assert_eq!(
            g.snapshot("s0000").unwrap().facts.dynamic.ranges.as_slice(),
            &[(0, 30)]
        );
    }

    #[test]
    fn a_peer_is_told_only_about_its_own_streams() {
        let g = Generations::new(100);
        let c = config(6, &format!("{PEER_A},{PEER_B}"));
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1)), t);
        // a sees all six, b only category c0 (s0000 and s0003).
        let ids = |peer: &str| -> Vec<String> {
            g.page(peer, None, 100)
                .0
                .into_iter()
                .map(|(id, _, _)| id)
                .collect()
        };
        assert_eq!(ids("a").len(), 6);
        assert_eq!(ids("b"), vec!["s0000", "s0003"]);
        assert!(ids("nobody").is_empty());
        assert_eq!(g.grant("b", "s0001"), None);

        let cursor = g.cursor();
        let off = |id: &str| DynamicFacts {
            on_air: id != "s0001" && id != "s0003",
            ..DynamicFacts::default()
        };
        g.apply(&c, observe(&c, off), t);
        let a = g.changes("a", cursor, 500);
        let b = g.changes("b", cursor, 500);
        assert_eq!(
            a.streams
                .iter()
                .map(|(i, _)| i.as_str())
                .collect::<Vec<_>>(),
            ["s0001", "s0003"]
        );
        assert_eq!(
            b.streams
                .iter()
                .map(|(i, _)| i.as_str())
                .collect::<Vec<_>>(),
            ["s0003"],
            "s0001 is not b's"
        );
        assert!(a.streams.iter().all(|(_, g)| g.is_some()));
        assert_eq!(a.cursor, g.cursor());
        // b's catalogue moved for s0003 only; a stream outside the grant moves nothing of b.
        let (ca, cb) = (g.catalogue_generation("a"), g.catalogue_generation("b"));
        let off1 = |id: &str| DynamicFacts {
            on_air: id != "s0001",
            ..DynamicFacts::default()
        };
        g.apply(&c, observe(&c, off1), t);
        assert_eq!(g.catalogue_generation("b"), cb + 1, "s0003 came back");
        g.apply(&c, observe(&c, off1), t);
        assert_eq!(g.catalogue_generation("b"), cb + 1);
        assert_eq!(g.catalogue_generation("a"), ca + 1);
    }

    #[test]
    fn a_changed_peer_filter_is_a_change_for_that_peer_only() {
        let g = Generations::new(100);
        let t = Instant::now();
        let c = config(6, &format!("{PEER_A},{PEER_B}"));
        g.apply(&c, observe(&c, up(1)), t);
        let cursor = g.cursor();
        let generation = g.generation_of("s0000");
        let filtered: Arc<Config> = Arc::new({
            let mut m = (*c).clone();
            let b = m.link.peers.iter_mut().find(|p| p.id == "b").unwrap();
            b.filter = serde_json::from_value(serde_json::json!({ "drop": ["eit"] })).unwrap();
            m
        });
        g.apply(&filtered, observe(&filtered, up(1)), t);
        let b = g.changes("b", cursor, 500);
        assert!(
            b.streams.iter().any(|(i, g)| i == "s0000" && g.is_some()),
            "b is told its streams changed: {b:?}"
        );
        assert!(
            g.generation_of("s0000") > generation,
            "a new generation (and ETag)"
        );
        let a = g.changes("a", cursor, 500);
        assert!(a.streams.is_empty(), "a is not told anything: {a:?}");
        // Removing it again is a change too.
        let cursor = g.cursor();
        g.apply(&c, observe(&c, up(1)), t);
        let b = g.changes("b", cursor, 500);
        assert!(b.streams.iter().any(|(i, _)| i == "s0000"), "{b:?}");
    }

    #[test]
    fn leaving_and_entering_a_grant_is_told_to_that_peer_only() {
        let g = Generations::new(100);
        let t = Instant::now();
        let c = config(6, &format!("{PEER_A},{PEER_B}"));
        g.apply(&c, observe(&c, up(1)), t);
        let cursor = g.cursor();

        // s0003 changes category: it leaves b's grant (c0), a is unaffected in its view.
        let moved: Arc<Config> = Arc::new({
            let mut m = (*c).clone();
            m.streams[3].category = Some("c9".into());
            m
        });
        g.apply(&moved, observe(&moved, up(1)), t);
        let b = g.changes("b", cursor, 500);
        assert!(
            b.streams.contains(&("s0003".to_owned(), None)),
            "removed for b: {b:?}"
        );
        assert_eq!(g.grant("b", "s0003"), None);
        // The stream's own descriptor moved too (category), so a is told it changed, not removed.
        let a = g.changes("a", cursor, 500);
        assert!(a.streams.iter().any(|(i, g)| i == "s0003" && g.is_some()));

        // And back: b is told again, with a generation.
        let cursor = g.cursor();
        g.apply(&c, observe(&c, up(1)), t);
        let b = g.changes("b", cursor, 500);
        assert!(
            b.streams.iter().any(|(i, g)| i == "s0003" && g.is_some()),
            "{b:?}"
        );

        // A stream removed from the config altogether: removed for everyone who had it.
        let cursor = g.cursor();
        let smaller: Arc<Config> = Arc::new({
            let mut m = (*c).clone();
            m.streams.remove(0);
            m
        });
        g.apply(&smaller, observe(&smaller, up(1)), t);
        for peer in ["a", "b"] {
            let d = g.changes(peer, cursor, 500);
            assert!(
                d.streams.contains(&("s0000".to_owned(), None)),
                "{peer}: {d:?}"
            );
        }
        assert!(g.snapshot("s0000").is_none());
    }

    #[test]
    fn a_peer_that_is_disabled_has_no_view() {
        let g = Generations::new(100);
        let t = Instant::now();
        let c = config(2, PEER_A);
        g.apply(&c, observe(&c, up(1)), t);
        let off: Arc<Config> = Arc::new({
            let mut m = (*c).clone();
            m.link.peers[0].enabled = false;
            m
        });
        g.apply(&off, observe(&off, up(1)), t);
        assert!(g.page("a", None, 10).0.is_empty());
        assert_eq!(g.grant("a", "s0000"), None);
    }

    #[test]
    fn old_and_foreign_cursors_are_reset() {
        let g = Generations::new(1_000_000);
        let c = config(1, PEER_A);
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1)), t);
        assert!(g.changes("a", 0, 10).reset, "from before this run");
        assert!(g.changes("a", g.cursor() + 5, 10).reset, "from the future");
        let ok = g.changes("a", g.cursor(), 10);
        assert!(!ok.reset && ok.streams.is_empty());

        // A ring that wrapped forgets the old cursors.
        let start = g.cursor();
        let flip = |on: bool| {
            move |_: &str| DynamicFacts {
                on_air: on,
                ..DynamicFacts::default()
            }
        };
        for i in 0..(RING + 10) {
            g.apply(&c, observe(&c, flip(i % 2 == 1)), t);
        }
        assert!(g.changes("a", start, 10).reset);
        assert!(!g.changes("a", g.cursor(), 10).reset);
    }

    #[test]
    fn watch_answers_are_paged_and_deduplicated() {
        let g = Generations::new(100);
        let c = config(1200, PEER_A);
        let t = Instant::now();
        g.apply(&c, observe(&c, |_| DynamicFacts::default()), t);
        let cursor = g.cursor();
        g.apply(&c, observe(&c, up(1)), t);
        // Everything changed once; a second change of one stream is folded in.
        let first = g.changes("a", cursor, 500);
        assert_eq!(first.streams.len(), 500);
        assert!(first.more);
        let second = g.changes("a", first.cursor, 500);
        assert_eq!(second.streams.len(), 500);
        assert!(second.more);
        let third = g.changes("a", second.cursor, 500);
        assert_eq!(third.streams.len(), 200);
        assert!(!third.more);
        assert_eq!(third.cursor, g.cursor());
        let mut all: Vec<_> = first
            .streams
            .iter()
            .chain(&second.streams)
            .chain(&third.streams)
            .map(|(i, _)| i.clone())
            .collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 1200);

        // Two changes of one stream: one entry, the newest generation.
        let cursor = g.cursor();
        g.apply(&c, observe(&c, |_| DynamicFacts::default()), t);
        g.apply(&c, observe(&c, up(1)), t);
        let d = g.changes("a", cursor, 5000);
        assert_eq!(d.streams.len(), 1200);
        assert!(d.streams.iter().all(|(_, g)| *g == Some(4)));
    }

    #[test]
    fn pages_follow_the_id_order() {
        let g = Generations::new(0);
        let c = config(25, PEER_A);
        g.apply(&c, observe(&c, up(1)), Instant::now());
        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        let mut pages = 0;
        loop {
            let (page, next) = g.page("a", after.as_deref(), 10);
            seen.extend(page.into_iter().map(|(id, _, _)| id));
            pages += 1;
            match next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        assert_eq!(pages, 3);
        assert_eq!(seen.len(), 25);
        assert!(seen.windows(2).all(|w| w[0] < w[1]));
    }

    #[tokio::test]
    async fn a_recorded_change_wakes_the_watchers() {
        let g = Generations::new(0);
        let c = config(1, PEER_A);
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1)), t);
        let mut rx = g.subscribe();
        rx.borrow_and_update();
        g.apply(&c, observe(&c, up(1)), t);
        assert!(!rx.has_changed().unwrap(), "no change, no wake-up");
        g.apply(&c, observe(&c, |_| DynamicFacts::default()), t);
        assert!(rx.has_changed().unwrap());
    }

    /// 5,000 streams: one steady-state tick stays far below the budget of 20 ms. (Debug
    /// builds are an order of magnitude slower than the release builds the budget is for.)
    #[test]
    fn a_tick_over_five_thousand_streams_is_cheap() {
        let g = Generations::new(0);
        let c = config(5000, &format!("{PEER_A},{PEER_B}"));
        let t = Instant::now();
        g.apply(&c, observe(&c, up(1)), t);
        let fixed: Vec<Arc<FixedFacts>> = c
            .streams
            .iter()
            .map(|s| Arc::new(FixedFacts::from_config(&c, s)))
            .collect();
        let batch = |bitrate: u32| -> Vec<Observation> {
            fixed
                .iter()
                .map(|f| Observation {
                    id: f.id.clone(),
                    facts: StreamFacts {
                        fixed: Arc::clone(f),
                        dynamic: DynamicFacts {
                            on_air: true,
                            bitrate_kbps: bitrate,
                            ..DynamicFacts::default()
                        },
                    },
                    ranges: None,
                })
                .collect()
        };
        let batch = batch(2);
        let start = Instant::now();
        g.apply(&c, batch, t);
        let took = start.elapsed();
        let budget = if cfg!(debug_assertions) {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(20)
        };
        assert!(took < budget, "a tick took {took:?}");
        assert_eq!(g.generation_of("s4999"), 1, "volatile only: no change");
    }
}
