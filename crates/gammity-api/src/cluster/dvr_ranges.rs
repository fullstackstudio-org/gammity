//! The DVR range table of a node (task 15.10, AD-53): which time ranges of which streams the
//! node's archive holds and how the node keeps them (it records, mirrors another node's
//! archive, or repairs its holes from one). Peers fetch it from `GET /cluster/v1/dvr/ranges`
//! when the generation in the node status moved, never on a request path; the
//! [`ClusterView`](super::view::ClusterView) keeps the last one of every node, and
//! `GET /api/v1/cluster/dvr` and the provider choice of the replication workers read it.
//!
//! The table is bounded like a link descriptor: the ranges of a stream come from the link's
//! generation registry (at most [`MAX_RANGES`](crate::link::descriptor::MAX_RANGES) per
//! stream, read from the archive at most once per ten seconds), so nothing here touches the
//! disk. Its generation moves when the ranges changed by more than [`END_TOLERANCE_MS`] at
//! the open end, or when the sync state changed in a way worth showing; lag and bytes behind
//! are rounded so a copy that is catching up does not move it every second.

use std::collections::BTreeMap;

use gammity_dvr::sync::{MirrorState, MirrorStatus, RepairState, RepairStatus};

use crate::dto::{
    ClusterDvr, ClusterDvrNode, ClusterDvrStream, DvrNodeSync, DvrRange, DvrRanges,
    DvrStreamRanges, NodeState,
};

/// The open end of a range that grew by less than this does not move the generation (the
/// published end then lags the truth, which only ever under-claims).
pub const END_TOLERANCE_MS: u64 = 30_000;

/// How a node keeps the archive of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keeping {
    /// It records the stream.
    Record,
    /// It copies another node's archive (`sync.mode: "mirror"`).
    Mirror,
    /// It records and fills its holes from another node (`sync.mode: "repair"`).
    Repair,
}

impl Keeping {
    /// The name in the table and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Mirror => "mirror",
            Self::Repair => "repair",
        }
    }
}

/// What the node knows of one archive it keeps, as the table is built from it.
#[derive(Debug, Clone)]
pub struct LocalArchive {
    /// Stream id.
    pub stream: String,
    /// How the node keeps it.
    pub keeping: Keeping,
    /// The recorded ranges in Unix seconds (the link registry's, already bounded).
    pub ranges_s: Vec<(u64, u64)>,
    /// The mirror's status, for [`Keeping::Mirror`].
    pub mirror: Option<MirrorStatus>,
    /// The repair's status, for [`Keeping::Repair`].
    pub repair: Option<RepairStatus>,
}

/// Rounds a lag in milliseconds: under 5 s it is live (0), up to a minute 5 s steps, then
/// 30 s steps (always up).
#[must_use]
pub fn round_lag_ms(ms: u64) -> u64 {
    match ms {
        0..5_000 => 0,
        5_000..=60_000 => ms.div_ceil(5_000) * 5_000,
        _ => ms.div_ceil(30_000) * 30_000,
    }
}

/// Rounds a byte count up to a power of two (0 stays 0).
#[must_use]
pub fn round_bytes(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.checked_next_power_of_two().unwrap_or(u64::MAX)
    }
}

fn sync_of(a: &LocalArchive) -> DvrNodeSync {
    let mut out = DvrNodeSync {
        mode: a.keeping.as_str().to_owned(),
        ..DvrNodeSync::default()
    };
    match (a.keeping, &a.mirror, &a.repair) {
        (Keeping::Mirror, Some(m), _) => {
            out.state = Some(m.state.as_str().to_owned());
            out.provider.clone_from(&m.provider);
            out.lag_ms = m
                .lag_ms
                .map(|l| round_lag_ms(u64::try_from(l).unwrap_or(0)));
            out.bytes_behind = Some(round_bytes(m.bytes_behind));
        }
        (Keeping::Mirror, None, _) => out.state = Some(MirrorState::Starting.as_str().to_owned()),
        (Keeping::Repair, _, Some(r)) => {
            out.state = Some(r.state.as_str().to_owned());
            out.provider.clone_from(&r.provider);
            out.holes = Some(r.holes);
        }
        (Keeping::Repair, _, None) => out.state = Some(RepairState::default().as_str().to_owned()),
        (Keeping::Record, ..) => {}
    }
    out
}

/// The table entries of `archives`, by stream id, with the ranges in milliseconds.
#[must_use]
pub fn entries(archives: &[LocalArchive]) -> Vec<DvrStreamRanges> {
    let mut out: Vec<DvrStreamRanges> = archives
        .iter()
        .map(|a| DvrStreamRanges {
            stream: a.stream.clone(),
            ranges: a
                .ranges_s
                .iter()
                .filter(|(s, e)| e > s)
                .map(|(s, e)| (s.saturating_mul(1000), e.saturating_mul(1000)))
                .collect(),
            sync: sync_of(a),
        })
        .collect();
    out.sort_by(|a, b| a.stream.cmp(&b.stream));
    out
}

/// Whether two range lists are the same, the open end of the last range excepted as long as
/// it moved less than [`END_TOLERANCE_MS`] forward.
fn same_ranges(old: &[(u64, u64)], new: &[(u64, u64)]) -> bool {
    if old.len() != new.len() {
        return false;
    }
    let Some(last) = old.len().checked_sub(1) else {
        return true;
    };
    old[..last] == new[..last]
        && old[last].0 == new[last].0
        && new[last].1 >= old[last].1
        && new[last].1 - old[last].1 < END_TOLERANCE_MS
}

/// The table after `fresh` was observed: `None` when nothing worth a fetch changed, else the
/// new entries with the next generation. A stream whose ranges only grew at the open end
/// keeps its previous ranges, so the published end lags by less than [`END_TOLERANCE_MS`]
/// plus the sampling interval.
#[must_use]
pub fn next_table(previous: &DvrRanges, mut fresh: Vec<DvrStreamRanges>) -> Option<DvrRanges> {
    let old: BTreeMap<&str, &DvrStreamRanges> = previous
        .streams
        .iter()
        .map(|s| (s.stream.as_str(), s))
        .collect();
    let mut changed = old.len() != fresh.len();
    for entry in &mut fresh {
        match old.get(entry.stream.as_str()) {
            Some(before) if before.sync == entry.sync => {
                if same_ranges(&before.ranges, &entry.ranges) {
                    entry.ranges.clone_from(&before.ranges);
                } else {
                    changed = true;
                }
            }
            _ => changed = true,
        }
    }
    changed.then(|| DvrRanges {
        generation: previous.generation + 1,
        streams: fresh,
    })
}

/// The largest replication lag among the mirrors of `archives`, in milliseconds.
#[must_use]
pub fn worst_lag_ms(archives: &[LocalArchive]) -> Option<u64> {
    archives
        .iter()
        .filter_map(|a| a.mirror.as_ref())
        .filter(|m| matches!(m.state, MirrorState::Syncing | MirrorState::Live))
        .filter_map(|m| m.lag_ms)
        .map(|l| u64::try_from(l).unwrap_or(0))
        .max()
}

/// Milliseconds of `ranges` (`[start, end)` pairs in milliseconds) inside `[from, to)`.
#[must_use]
pub fn coverage_ms(ranges: &[(u64, u64)], from: u64, to: u64) -> u64 {
    ranges
        .iter()
        .map(|&(s, e)| e.min(to).saturating_sub(s.max(from)))
        .sum()
}

/// Whether one of `ranges` holds all of `[from, to)`.
#[must_use]
pub fn covers(ranges: &[(u64, u64)], from: u64, to: u64) -> bool {
    ranges.iter().any(|&(s, e)| s <= from && e >= to)
}

/// What the provider choice knows of one node of a replication's `from`.
#[derive(Debug, Clone, PartialEq)]
pub struct DvrFacts {
    /// Node id.
    pub id: String,
    /// The node's state in the view.
    pub state: NodeState,
    /// Its load (see [`super::resolver::node_load`]).
    pub load: f64,
    /// Milliseconds of the wanted window its archive holds (0 when its table was not read).
    pub coverage_ms: u64,
    /// Whether it exchanges archive data with other nodes (its DVR policy's `storage_sync`):
    /// a node that does not is never a source.
    pub storage_sync: bool,
}

/// Coverage differences below this do not decide between two nodes: a copy that is a few
/// seconds behind is as good as the one it follows, and the choice must not flip between
/// two replicas of one archive.
pub const COVERAGE_STEP_MS: u64 = 60_000;

/// Ranks the nodes a replication of one stream may copy from: nodes that answer (`up`,
/// `draining`; `suspect` last) by the share of the window their archive holds (in steps of
/// [`COVERAGE_STEP_MS`]), then the less loaded, then the order of `from`. Nodes that are
/// `down`, `unauthorized` or `incompatible` are left out, and so are nodes with
/// `storage_sync: false` in their DVR policy (AD-N11).
#[must_use]
pub fn rank_sources(nodes: &[DvrFacts]) -> Vec<String> {
    let mut ranked: Vec<(usize, &DvrFacts)> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            n.storage_sync
                && matches!(
                    n.state,
                    NodeState::Up | NodeState::Draining | NodeState::Suspect
                )
        })
        .collect();
    ranked.sort_by(|(ia, a), (ib, b)| {
        let suspect = |n: &DvrFacts| n.state == NodeState::Suspect;
        let overloaded = |n: &DvrFacts| n.load >= super::resolver::OVERLOADED;
        suspect(a)
            .cmp(&suspect(b))
            .then((b.coverage_ms / COVERAGE_STEP_MS).cmp(&(a.coverage_ms / COVERAGE_STEP_MS)))
            .then(overloaded(a).cmp(&overloaded(b)))
            .then(a.load.total_cmp(&b.load))
            .then(ia.cmp(ib))
    });
    ranked.into_iter().map(|(_, n)| n.id.clone()).collect()
}

/// The nodes that hold all of `[from, to)` of `stream`, from the tables of `tables` (node id,
/// state, table), in the order given; only nodes that are `up` or `draining` count. This is
/// what the catch-up of task 15.11 looks up (O(nodes), no I/O). It takes the published ranges
/// as they are; [`nodes_covering_at`] allows for their under-claimed open end.
#[must_use]
pub fn nodes_covering<'a>(
    tables: impl IntoIterator<Item = (&'a str, NodeState, &'a DvrRanges)>,
    stream: &str,
    from: u64,
    to: u64,
) -> Vec<&'a str> {
    nodes_covering_at(tables, stream, from, to, u64::MAX)
}

/// [`nodes_covering`] at `now_ms` (Unix milliseconds), allowing for the published open end:
/// a range whose published end is within [`PUBLISHED_LAG_MS`] of now is still being recorded
/// (a table end under-claims by up to that), so it counts as reaching `now_ms`. A range whose
/// end is older is closed and counts as published, so a node that stopped recording is never
/// credited with the time since.
#[must_use]
pub fn nodes_covering_at<'a>(
    tables: impl IntoIterator<Item = (&'a str, NodeState, &'a DvrRanges)>,
    stream: &str,
    from: u64,
    to: u64,
    now_ms: u64,
) -> Vec<&'a str> {
    tables
        .into_iter()
        .filter(|(_, state, _)| matches!(state, NodeState::Up | NodeState::Draining))
        .filter(|(_, _, table)| {
            table
                .streams
                .iter()
                .find(|s| s.stream == stream)
                .is_some_and(|s| {
                    s.ranges.iter().any(|&(start, end)| {
                        let end = if end.saturating_add(PUBLISHED_LAG_MS) >= now_ms {
                            end.max(now_ms)
                        } else {
                            end
                        };
                        start <= from && end >= to
                    })
                })
        })
        .map(|(id, _, _)| id)
        .collect()
}

/// How far behind the truth a published range end can be: the table moves only when a range
/// grew by more than [`END_TOLERANCE_MS`] (the end under-claims by up to that), the archive
/// is sampled every ten seconds, and a peer reads the table a poll or two later.
pub const PUBLISHED_LAG_MS: u64 = END_TOLERANCE_MS + 15_000;

/// The answer of `GET /api/v1/cluster/dvr`: one row per stream with an archive on any node,
/// with the nodes in the order of `nodes` (this node first). `nodes` is, per node, its id,
/// whether it is this one, its state and its last table (`None` when none was fetched).
#[must_use]
pub fn overview<'a>(
    nodes: impl IntoIterator<Item = (&'a str, bool, NodeState, Option<&'a DvrRanges>)>,
) -> ClusterDvr {
    let mut streams: BTreeMap<String, Vec<ClusterDvrNode>> = BTreeMap::new();
    for (id, is_self, state, table) in nodes {
        for s in table.map_or(&[][..], |t| t.streams.as_slice()) {
            let ranges: Vec<DvrRange> = s
                .ranges
                .iter()
                .map(|&(a, b)| DvrRange {
                    from_ms: i64::try_from(a).unwrap_or(i64::MAX),
                    to_ms: i64::try_from(b).unwrap_or(i64::MAX),
                })
                .collect();
            let seconds = ranges
                .iter()
                .map(|r| (r.to_ms - r.from_ms) as f64 / 1000.0)
                .sum();
            streams
                .entry(s.stream.clone())
                .or_default()
                .push(ClusterDvrNode {
                    node: id.to_owned(),
                    is_self,
                    state,
                    mode: s.sync.mode.clone(),
                    sync_state: s.sync.state.clone(),
                    provider: s.sync.provider.clone(),
                    lag_s: s.sync.lag_ms.map(|l| l as f64 / 1000.0),
                    holes: s.sync.holes,
                    bytes_behind: s.sync.bytes_behind,
                    seconds,
                    ranges,
                });
        }
    }
    ClusterDvr {
        enabled: true,
        streams: streams
            .into_iter()
            .map(|(stream, nodes)| ClusterDvrStream { stream, nodes })
            .collect(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn archive(stream: &str, keeping: Keeping, ranges_s: &[(u64, u64)]) -> LocalArchive {
        LocalArchive {
            stream: stream.to_owned(),
            keeping,
            ranges_s: ranges_s.to_vec(),
            mirror: None,
            repair: None,
        }
    }

    fn mirror(state: MirrorState, lag_ms: Option<i64>, behind: u64) -> MirrorStatus {
        MirrorStatus {
            state,
            provider: Some("n0".to_owned()),
            lag_ms,
            bytes_behind: behind,
            ..MirrorStatus::default()
        }
    }

    #[test]
    fn lag_and_bytes_are_rounded_up() {
        assert_eq!(round_lag_ms(0), 0);
        assert_eq!(round_lag_ms(4_999), 0, "live");
        assert_eq!(round_lag_ms(5_000), 5_000);
        assert_eq!(round_lag_ms(5_001), 10_000);
        assert_eq!(round_lag_ms(60_000), 60_000);
        assert_eq!(round_lag_ms(60_001), 90_000);
        assert_eq!(round_bytes(0), 0);
        assert_eq!(round_bytes(1), 1);
        assert_eq!(round_bytes(1_000), 1_024);
        assert_eq!(round_bytes(u64::MAX), u64::MAX);
    }

    #[test]
    fn entries_are_sorted_and_in_milliseconds() {
        let e = entries(&[
            archive("b", Keeping::Record, &[(10, 20), (30, 30)]),
            archive("a", Keeping::Record, &[(5, 6)]),
        ]);
        assert_eq!(e[0].stream, "a");
        assert_eq!(e[1].ranges, vec![(10_000, 20_000)], "empty range dropped");
        assert_eq!(e[1].sync.mode, "record");
        assert!(e[1].sync.state.is_none());
    }

    #[test]
    fn a_mirror_reports_its_provider_and_rounded_lag() {
        let mut a = archive("cam", Keeping::Mirror, &[(0, 100)]);
        a.mirror = Some(mirror(MirrorState::Syncing, Some(12_345), 3_000));
        let e = entries(&[a]);
        let s = &e[0].sync;
        assert_eq!(s.mode, "mirror");
        assert_eq!(s.state.as_deref(), Some("syncing"));
        assert_eq!(s.provider.as_deref(), Some("n0"));
        assert_eq!(s.lag_ms, Some(15_000));
        assert_eq!(s.bytes_behind, Some(4_096));
        // Before the first status the mirror is starting.
        let e = entries(&[archive("cam", Keeping::Mirror, &[])]);
        assert_eq!(e[0].sync.state.as_deref(), Some("starting"));
    }

    #[test]
    fn a_repair_reports_its_holes() {
        let mut a = archive("cam", Keeping::Repair, &[(0, 100)]);
        a.repair = Some(RepairStatus {
            holes: 2,
            provider: Some("n1".to_owned()),
            ..RepairStatus::default()
        });
        let e = entries(&[a]);
        assert_eq!(e[0].sync.mode, "repair");
        assert_eq!(e[0].sync.holes, Some(2));
        assert_eq!(e[0].sync.provider.as_deref(), Some("n1"));
    }

    /// The table after one observation (the previous one when nothing changed).
    fn step(previous: &DvrRanges, fresh: Vec<DvrStreamRanges>) -> DvrRanges {
        next_table(previous, fresh).unwrap_or_else(|| previous.clone())
    }

    #[test]
    fn the_generation_moves_only_for_changes_worth_a_fetch() {
        let mut t = DvrRanges::default();
        let rec = |ends: u64| entries(&[archive("cam", Keeping::Record, &[(100, ends)])]);
        t = step(&t, rec(200));
        assert_eq!(t.generation, 1);
        // The open end grows by less than the tolerance: same table, same generation, and
        // the old (smaller) end stays published.
        let same = step(&t, rec(220));
        assert_eq!(same, t);
        assert_eq!(same.streams[0].ranges, vec![(100_000, 200_000)]);
        // A bigger step moves it.
        let moved = step(&t, rec(231));
        assert_eq!(moved.generation, 2);
        assert_eq!(moved.streams[0].ranges, vec![(100_000, 231_000)]);
        // A start that moved (retention) or a new range moves it.
        let t2 = step(
            &moved,
            entries(&[archive("cam", Keeping::Record, &[(110, 231)])]),
        );
        assert_eq!(t2.generation, 3);
        let t3 = step(
            &t2,
            entries(&[archive("cam", Keeping::Record, &[(110, 150), (160, 231)])]),
        );
        assert_eq!(t3.generation, 4);
        // A stream added or removed moves it; an unchanged table does not.
        let t4 = step(
            &t3,
            entries(&[
                archive("cam", Keeping::Record, &[(110, 150), (160, 231)]),
                archive("tv", Keeping::Record, &[]),
            ]),
        );
        assert_eq!(t4.generation, 5);
        assert_eq!(step(&t4, t4.streams.clone()), t4);
        assert_eq!(step(&t4, Vec::new()).generation, 6);
    }

    #[test]
    fn a_mirror_in_step_with_its_provider_does_not_move_the_generation() {
        let status = |lag| {
            let mut a = archive("cam", Keeping::Mirror, &[(0, 100)]);
            a.mirror = Some(mirror(MirrorState::Live, Some(lag), 0));
            entries(&[a])
        };
        let t = step(&DvrRanges::default(), status(300));
        let again = step(&t, status(2_900));
        assert_eq!(again.generation, t.generation, "both are live");
        let behind = step(&t, status(20_000));
        assert_eq!(behind.generation, t.generation + 1);
    }

    #[test]
    fn worst_lag_counts_copies_that_follow_a_provider() {
        let mut a = archive("a", Keeping::Mirror, &[]);
        a.mirror = Some(mirror(MirrorState::Live, Some(3_000), 0));
        let mut b = archive("b", Keeping::Mirror, &[]);
        b.mirror = Some(mirror(MirrorState::Syncing, Some(90_000), 0));
        let mut c = archive("c", Keeping::Mirror, &[]);
        c.mirror = Some(mirror(MirrorState::Unavailable, Some(900_000), 0));
        assert_eq!(worst_lag_ms(&[a, b, c]), Some(90_000));
        assert_eq!(worst_lag_ms(&[archive("r", Keeping::Record, &[])]), None);
    }

    #[test]
    fn coverage_counts_the_overlap_with_the_window() {
        let r = [(0, 10_000), (20_000, 30_000)];
        assert_eq!(coverage_ms(&r, 0, 100_000), 20_000);
        assert_eq!(coverage_ms(&r, 5_000, 25_000), 10_000);
        assert_eq!(coverage_ms(&r, 40_000, 50_000), 0);
        assert!(covers(&r, 21_000, 29_000));
        assert!(!covers(&r, 5_000, 25_000), "a hole in between");
    }

    fn facts(id: &str, state: NodeState, load: f64, coverage_ms: u64) -> DvrFacts {
        DvrFacts {
            id: id.to_owned(),
            state,
            load,
            coverage_ms,
            storage_sync: true,
        }
    }

    #[test]
    fn a_node_without_storage_sync_is_never_a_source() {
        let mut off = facts("off", NodeState::Up, 0.0, 600_000);
        off.storage_sync = false;
        let nodes = [off, facts("on", NodeState::Up, 0.9, 60_000)];
        assert_eq!(rank_sources(&nodes), ["on"]);
        assert!(rank_sources(&nodes[..1]).is_empty());
    }

    #[test]
    fn the_node_with_the_most_complete_range_comes_first() {
        let nodes = [
            facts("a", NodeState::Up, 0.1, 600_000),
            facts("b", NodeState::Up, 0.9, 3_600_000),
            facts("c", NodeState::Up, 0.2, 1_800_000),
        ];
        assert_eq!(rank_sources(&nodes), ["b", "c", "a"]);
    }

    #[test]
    fn nodes_within_a_step_of_each_other_are_equal() {
        // 30 s apart: the load decides, then the order of `from`.
        let nodes = [
            facts("a", NodeState::Up, 0.5, 3_600_000),
            facts("b", NodeState::Up, 0.2, 3_630_000),
        ];
        assert_eq!(rank_sources(&nodes), ["b", "a"]);
        let even = [
            facts("x", NodeState::Up, 0.3, 3_600_000),
            facts("y", NodeState::Up, 0.3, 3_630_000),
        ];
        assert_eq!(rank_sources(&even), ["x", "y"]);
        // Two steps apart decide at once.
        let far = [
            facts("a", NodeState::Up, 0.0, 3_600_000),
            facts("b", NodeState::Up, 0.9, 3_720_000),
        ];
        assert_eq!(rank_sources(&far), ["b", "a"]);
    }

    #[test]
    fn nodes_that_do_not_answer_are_left_out() {
        let nodes = [
            facts("down", NodeState::Down, 0.0, 9_000_000),
            facts("unauth", NodeState::Unauthorized, 0.0, 9_000_000),
            facts("old", NodeState::Incompatible, 0.0, 9_000_000),
            facts("shaky", NodeState::Suspect, 0.0, 9_000_000),
            facts("drain", NodeState::Draining, 0.0, 600_000),
            facts("up", NodeState::Up, 0.0, 0),
        ];
        // A suspect node is the last resort, whatever it holds; a draining one still serves;
        // a node whose table is unknown (0) is still a candidate.
        assert_eq!(rank_sources(&nodes), ["drain", "up", "shaky"]);
        assert!(rank_sources(&nodes[..3]).is_empty());
    }

    #[test]
    fn an_overloaded_node_comes_after_an_equal_one() {
        let nodes = [
            facts("hot", NodeState::Up, 0.95, 3_600_000),
            facts("warm", NodeState::Up, 0.80, 3_600_000),
        ];
        assert_eq!(rank_sources(&nodes), ["warm", "hot"]);
    }

    #[test]
    fn nodes_covering_a_range_are_found_without_io() {
        let table = |ranges: &[(u64, u64)]| DvrRanges {
            generation: 1,
            streams: vec![DvrStreamRanges {
                stream: "cam".to_owned(),
                ranges: ranges.to_vec(),
                sync: DvrNodeSync::default(),
            }],
        };
        let (a, b, c) = (
            table(&[(0, 100_000)]),
            table(&[(0, 50_000), (60_000, 200_000)]),
            table(&[(0, 500_000)]),
        );
        let tables = [
            ("a", NodeState::Up, &a),
            ("b", NodeState::Up, &b),
            ("c", NodeState::Down, &c),
        ];
        assert_eq!(nodes_covering(tables, "cam", 70_000, 90_000), ["a", "b"]);
        assert_eq!(nodes_covering(tables, "cam", 40_000, 90_000), ["a"]);
        assert!(nodes_covering(tables, "other", 0, 1).is_empty());
        assert!(
            nodes_covering(tables, "cam", 0, 400_000).is_empty(),
            "c is down"
        );
    }

    fn cam(ranges: &[(u64, u64)]) -> DvrRanges {
        DvrRanges {
            generation: 1,
            streams: vec![DvrStreamRanges {
                stream: "cam".to_owned(),
                ranges: ranges.to_vec(),
                sync: DvrNodeSync::default(),
            }],
        }
    }

    #[test]
    fn the_open_end_of_a_published_range_is_credited_up_to_now_and_a_closed_one_is_not() {
        let now: u64 = 2_000_000_000;
        // `live` published an end 40 s behind now (the table under-claims by design); `closed`
        // stopped recording ten minutes ago; `exact` is up to date.
        let live = cam(&[(1_000, now - 40_000)]);
        let closed = cam(&[(1_000, now - 600_000)]);
        let exact = cam(&[(1_000, now)]);
        let tables = [
            ("live", NodeState::Up, &live),
            ("closed", NodeState::Up, &closed),
            ("exact", NodeState::Draining, &exact),
        ];
        // Plain lookup: only what was published, so the live node does not hold the last 40 s.
        assert_eq!(
            nodes_covering(tables, "cam", now - 100_000, now - 5_000),
            ["exact"]
        );
        assert_eq!(
            nodes_covering(tables, "cam", 2_000, now - 41_000),
            ["live", "exact"]
        );
        // Allowing for the lag the newest seconds belong to the node that is still recording.
        assert_eq!(
            nodes_covering_at(tables, "cam", now - 100_000, now - 5_000, now),
            ["live", "exact"]
        );
        // A timeshift at the live edge (a point at now).
        assert_eq!(
            nodes_covering_at(tables, "cam", now - 1, now, now),
            ["live", "exact"]
        );
        // The closed range is never stretched, whatever the window.
        assert_eq!(
            nodes_covering_at(tables, "cam", now - 590_000, now - 580_000, now),
            ["live", "exact"]
        );
        assert_eq!(
            nodes_covering_at(tables, "cam", 2_000, 100_000, now),
            ["live", "closed", "exact"]
        );
        // Just beyond the lag a range is closed: 45 s is the edge, 46 s is not credited.
        let edge = cam(&[(1_000, now - PUBLISHED_LAG_MS)]);
        let behind = cam(&[(1_000, now - PUBLISHED_LAG_MS - 1_000)]);
        let t = [
            ("edge", NodeState::Up, &edge),
            ("behind", NodeState::Up, &behind),
        ];
        assert_eq!(
            nodes_covering_at(t, "cam", now - 10_000, now - 1_000, now),
            ["edge"]
        );
        // Down nodes never count.
        let down = [("d", NodeState::Down, &exact)];
        assert!(nodes_covering_at(down, "cam", 2_000, 3_000, now).is_empty());
    }

    #[test]
    fn the_overview_groups_by_stream_with_this_node_first() {
        let mine = DvrRanges {
            generation: 3,
            streams: entries(&[archive("cam", Keeping::Record, &[(0, 100)])]),
        };
        let mut copy = archive("cam", Keeping::Mirror, &[(0, 90)]);
        copy.mirror = Some(mirror(MirrorState::Live, Some(7_000), 0));
        let theirs = DvrRanges {
            generation: 1,
            streams: entries(&[copy, archive("tv", Keeping::Record, &[(10, 20)])]),
        };
        let o = overview([
            ("n0", true, NodeState::Up, Some(&mine)),
            ("n1", false, NodeState::Up, Some(&theirs)),
            ("n2", false, NodeState::Down, None),
        ]);
        assert!(o.enabled);
        assert_eq!(o.streams.len(), 2);
        let cam = &o.streams[0];
        assert_eq!(cam.stream, "cam");
        assert_eq!(cam.nodes.len(), 2);
        assert!(cam.nodes[0].is_self && cam.nodes[0].mode == "record");
        let n1 = &cam.nodes[1];
        assert_eq!(n1.mode, "mirror");
        assert_eq!(n1.provider.as_deref(), Some("n0"));
        assert_eq!(n1.lag_s, Some(10.0), "7 s rounds up to 10 s");
        assert!((n1.seconds - 90.0).abs() < f64::EPSILON);
        assert_eq!(o.streams[1].nodes.len(), 1);
    }
}
