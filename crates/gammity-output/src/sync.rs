//! [`SegmentSync`]: shared segment numbering for the members of an ABR ladder (AD-36).
//!
//! The renditions of one transcoder are cut in grid mode, so the same piece of media starts
//! at the same PTS in every rendition. Each segmented output of a rendition asks the ladder's
//! `SegmentSync` for the number (and program date time) of every segment it starts, by its
//! start PTS. Equal segments therefore get equal media sequence numbers and dates in every
//! media playlist and every DASH representation, whichever member started first, joined
//! later (also minutes later, see [`LadderNumbering`]) or lost a few chunks.
//!
//! **Epochs.** Numbers are kept per epoch, a run of segments on one timeline. When a member
//! reports a timeline break it did not cause itself (a worker restart: the manager flags the
//! first PCR of a new worker; or an input switch of the member's stream), it joins the
//! newest epoch that knows the start or continues right before it (within
//! [`CONTINUE_CELLS`] grid cells after its newest segment), else it opens a new epoch. A new
//! epoch starts at the highest number given out so far plus one, so numbers only grow over
//! epochs; a member that switched to an unaligned backup numbers on in its own epoch at about
//! the pace of the others, and joins their epoch again when it is back. A break an output
//! caused itself (it lagged behind the bus) is no new epoch: the timeline did not change.
//!
//! **Allocation** within an epoch, on the grid of `segment_s` cells the cutters cut on:
//! - a start within one frame of a known segment gets its number and date;
//! - a start later in the grid cell of a known segment, that does not follow on from the
//!   member's previous segment, is *partial* (the member joined mid-segment, or restarted at
//!   a keyframe after lost data): it is the end of that segment and gets its number;
//! - a start that follows on from the member's previous segment in an earlier cell, in a
//!   cell another member already numbered, gets that cell's number: the member's keyframes
//!   sit elsewhere in the cells (its stream failed over on its own to an unaligned input
//!   with continuous timestamps, so there was no break and it stays in the epoch);
//! - any other start gets a number by grid-cell distance from the segment before it (at
//!   least one more: a segment split at an SCTE-35 cue inside a cell is a segment of its
//!   own, the same in every member), capped below the segment after it.
//!
//! Dates are the date of the neighbouring known segment plus the PTS distance, so the
//! reference moves on with every segment and the 33-bit PTS never has to be compared over
//! more than a few segments (an epoch can run for weeks).
//!
//! The state is bounded ([`MAX_ENTRIES`] segments per epoch, [`MAX_EPOCHS`] epochs) and
//! every call holds one mutex for a few comparisons; no lock is held across outputs. The
//! sync also carries the [`TimelineAnchor`] the CMAF packagers of the ladder share, so the
//! fMP4 and DASH members have the same decode times as well.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use gammity_segment::TimelineAnchor;

use crate::segmented::first_sequence;

/// Two starts this close (90 kHz) are the same segment: one frame at 23.976 fps, so
/// renditions with different frame rates (25/50, 30/60) still match.
pub const DEFAULT_TOLERANCE_90K: u64 = 3_754;
/// A start this little before a grid line counts as on it (as in the cutter; 5 ms).
const GRID_SLACK_90K: u64 = 450;
/// Segments remembered per epoch (about 50 minutes of 6 s segments).
pub const MAX_ENTRIES: usize = 512;
/// Epochs remembered.
pub const MAX_EPOCHS: usize = 8;
/// A break whose first segment starts at most this many grid cells after the newest segment
/// of an epoch continues that epoch.
pub const CONTINUE_CELLS: u64 = 4;
/// A member at most this many numbers ahead of the shared numbering leaves segments out
/// until it is aligned again (more: it keeps its own numbers).
pub const MAX_CATCH_UP: u64 = 3;

const WRAP: u64 = 1 << 33;

/// `to - from` on the 33-bit PTS clock, within half the clock range either way.
fn delta(to: u64, from: u64) -> i64 {
    let d = to.wrapping_sub(from) % WRAP;
    if d >= WRAP / 2 {
        d as i64 - WRAP as i64
    } else {
        d as i64
    }
}

/// `time` moved by `ticks` of the 90 kHz clock (either way).
fn shift(time: SystemTime, ticks: i64) -> SystemTime {
    let d = Duration::from_micros(ticks.unsigned_abs() * 1_000_000 / 90_000);
    if ticks >= 0 {
        time + d
    } else {
        time.checked_sub(d).unwrap_or(time)
    }
}

/// The number a member gives a segment, the epoch it belongs to and its program time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Numbered {
    /// Media sequence number.
    pub sequence: u64,
    /// Ladder epoch.
    pub epoch: u64,
    /// Wall-clock time of the segment's start (`EXT-X-PROGRAM-DATE-TIME`), the same in
    /// every member.
    pub program_time: SystemTime,
    /// The segment starts later in its grid cell than the segment another member numbered
    /// and does not follow on from the member's previous segment: it is only the end of
    /// that segment.
    pub partial: bool,
}

/// How a segment starts, as the member saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
    /// Start PTS.
    pub pts: u64,
    /// The member's timeline broke right before it, and not by its own fault (a worker
    /// restart or an input switch).
    pub restart: bool,
    /// It follows on from the member's previous segment without a break.
    pub continuous: bool,
    /// When the member thinks it started (dates a new epoch).
    pub started: SystemTime,
}

/// What one output remembers between calls: the epoch it is in and where its previous
/// segment started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncCursor {
    epoch: Option<u64>,
    last_pts: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    pts: u64,
    sequence: u64,
    time: SystemTime,
}

#[derive(Debug)]
struct Epoch {
    id: u64,
    /// Number of the first segment of the epoch.
    base: u64,
    /// The known segments in timeline order.
    entries: VecDeque<Entry>,
}

#[derive(Debug, Default)]
struct State {
    epochs: VecDeque<Epoch>,
    /// Highest number given out.
    max_sequence: Option<u64>,
}

/// The cells segments are cut on, and the tolerance of a start.
#[derive(Debug, Clone, Copy)]
struct Grid {
    cell: u64,
    tolerance: i64,
}

impl Grid {
    fn cell_of(self, pts: u64) -> u64 {
        (pts % WRAP + GRID_SLACK_90K).min(WRAP - 1) / self.cell
    }

    fn cell_ticks(self) -> i64 {
        i64::try_from(self.cell).unwrap_or(i64::MAX)
    }

    /// Whether `a` lies in the grid cell of `b` (the cutter's cells, near each other).
    fn same_cell(self, a: u64, b: u64) -> bool {
        delta(a, b).abs() < self.cell_ticks() && self.cell_of(a) == self.cell_of(b)
    }

    /// Grid lines crossed from `from` to the later `to`.
    fn cells_between(self, from: u64, to: u64) -> u64 {
        let d = delta(to, from).max(0).unsigned_abs();
        let offset = (from % WRAP + GRID_SLACK_90K) % self.cell;
        (offset + d) / self.cell
    }
}

/// Shared numbering of the segments of one ladder; see the module documentation. Cheap to
/// clone; clones share state.
#[derive(Debug, Clone)]
pub struct SegmentSync {
    state: Arc<Mutex<State>>,
    grid: Grid,
    anchor: TimelineAnchor,
}

impl SegmentSync {
    /// An empty sync for segments cut on a grid of `segment_s` seconds, with the default
    /// tolerance of one frame.
    #[must_use]
    pub fn new(segment_s: u32) -> Self {
        Self::with_tolerance(segment_s, DEFAULT_TOLERANCE_90K)
    }

    /// An empty sync: starts this close (90 kHz) count as the same segment.
    #[must_use]
    pub fn with_tolerance(segment_s: u32, tolerance_90k: u64) -> Self {
        Self {
            state: Arc::default(),
            grid: Grid {
                cell: u64::from(segment_s.max(1)) * 90_000,
                tolerance: i64::try_from(tolerance_90k).unwrap_or(i64::MAX),
            },
            anchor: TimelineAnchor::default(),
        }
    }

    /// The timeline the CMAF packagers of the ladder share.
    #[must_use]
    pub fn anchor(&self) -> TimelineAnchor {
        self.anchor.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of the segment that starts as `start` says, for the output whose state is
    /// `cursor`.
    pub fn number(&self, cursor: &mut SyncCursor, start: Start) -> Numbered {
        let pts = start.pts % WRAP;
        let grid = self.grid;
        let mut state = self.lock();
        let current = cursor
            .epoch
            .and_then(|e| state.epochs.iter().position(|x| x.id == e));
        let index = match current {
            Some(i) if !start.restart => i,
            _ => match state.find_epoch(pts, grid) {
                Some(j) => j,
                None => state.open_epoch(),
            },
        };
        // The start of this output's previous segment, when this one follows on from it in
        // the same epoch.
        let previous = cursor
            .last_pts
            .filter(|_| start.continuous && current == Some(index));
        let (sequence, program_time, partial) =
            state.allocate(index, pts, start.continuous, previous, start.started, grid);
        let epoch = state.epochs[index].id;
        cursor.epoch = Some(epoch);
        cursor.last_pts = Some(pts);
        Numbered {
            sequence,
            epoch,
            program_time,
            partial,
        }
    }
}

impl State {
    /// The newest epoch that knows a segment in the cell of `pts`, or whose newest segment
    /// is at most [`CONTINUE_CELLS`] cells before it.
    fn find_epoch(&self, pts: u64, grid: Grid) -> Option<usize> {
        self.epochs.iter().rposition(|e| {
            let Some(newest) = e.entries.back() else {
                return false;
            };
            let d = delta(pts, newest.pts);
            e.entries.iter().any(|x| grid.same_cell(pts, x.pts))
                || (d > 0 && grid.cells_between(newest.pts, pts) <= CONTINUE_CELLS)
        })
    }

    /// Opens a new epoch numbered on from every number given out; returns its index.
    fn open_epoch(&mut self) -> usize {
        let id = self.epochs.back().map_or(0, |e| e.id + 1);
        if self.epochs.len() == MAX_EPOCHS {
            self.epochs.pop_front();
        }
        let base = self.max_sequence.map_or_else(first_sequence, |m| m + 1);
        self.epochs.push_back(Epoch {
            id,
            base,
            entries: VecDeque::new(),
        });
        self.epochs.len() - 1
    }

    /// `(number, date, partial)` of the segment that starts at `pts` in epoch `index`.
    /// `previous` is the start of the member's own previous segment when this one follows
    /// on from it.
    fn allocate(
        &mut self,
        index: usize,
        pts: u64,
        continuous: bool,
        previous: Option<u64>,
        started: SystemTime,
        grid: Grid,
    ) -> (u64, SystemTime, bool) {
        let epoch = &mut self.epochs[index];
        if let Some(e) = epoch
            .entries
            .iter()
            .find(|e| delta(pts, e.pts).abs() <= grid.tolerance)
        {
            return (e.sequence, e.time, false);
        }
        // The newest known segment of the same cell that starts before this one.
        if !continuous
            && let Some(e) = epoch
                .entries
                .iter()
                .rev()
                .find(|e| grid.same_cell(pts, e.pts) && delta(pts, e.pts) > 0)
        {
            return (e.sequence, shift(e.time, delta(pts, e.pts)), true);
        }
        // A member that follows on from its previous segment in an earlier cell, in a cell
        // another member already numbered, but not at that member's start: its keyframes sit
        // elsewhere in the cells (a rendition stream that failed over on its own to an
        // input whose GOPs are not aligned, with continuous timestamps: no break, so no
        // epoch of its own). Its segment is the segment of that cell. Numbered "one more
        // than the segment before it", it would be one ahead of the other member, which
        // would then be one ahead of it at the next cell, and so on: every member would
        // clear its store at every segment. (A split at a cue is in the cell of the
        // member's own previous segment and numbers on below.)
        if continuous && previous.is_some_and(|p| !grid.same_cell(pts, p)) {
            let in_cell = |e: &&Entry| grid.same_cell(pts, e.pts);
            if let Some(e) = epoch
                .entries
                .iter()
                .rev()
                .filter(in_cell)
                .find(|e| delta(pts, e.pts) > 0)
                .or_else(|| epoch.entries.iter().find(in_cell))
            {
                return (e.sequence, shift(e.time, delta(pts, e.pts)), false);
            }
        }
        let after = epoch.entries.iter().position(|e| delta(e.pts, pts) > 0);
        let before = match after {
            Some(0) => None,
            Some(i) => Some(i - 1),
            None => epoch.entries.len().checked_sub(1),
        };
        let (sequence, time) = match (before, after) {
            (Some(b), next) => {
                let p = epoch.entries[b];
                let cells = grid.cells_between(p.pts, pts).max(1);
                let mut sequence = p.sequence + cells;
                if let Some(n) = next.map(|i| epoch.entries[i]) {
                    sequence = sequence
                        .min(n.sequence.saturating_sub(1))
                        .max(p.sequence + 1);
                }
                (sequence, shift(p.time, delta(pts, p.pts)))
            }
            (None, Some(a)) => {
                let n = epoch.entries[a];
                let cells = grid.cells_between(pts, n.pts).max(1);
                (
                    n.sequence.saturating_sub(cells),
                    shift(n.time, -delta(n.pts, pts)),
                )
            }
            (None, None) => (epoch.base, started),
        };
        let at = after.unwrap_or(epoch.entries.len());
        epoch.entries.insert(
            at,
            Entry {
                pts,
                sequence,
                time,
            },
        );
        while epoch.entries.len() > MAX_ENTRIES {
            epoch.entries.pop_front();
        }
        self.max_sequence = Some(self.max_sequence.map_or(sequence, |m| m.max(sequence)));
        (sequence, time, false)
    }
}

/// What a segmented output of a ladder member needs: grid cuts and the shared numbering.
#[derive(Debug, Clone)]
pub struct Ladder {
    /// The ladder's numbering (one per transcoder and segment length).
    pub sync: SegmentSync,
}

/// The numbering state of one running output of a ladder member.
#[derive(Debug, Default)]
pub(crate) struct LadderNumbering {
    cursor: SyncCursor,
    /// The output itself caused the next discontinuity (it lagged behind the bus).
    local_gap: bool,
    /// A segment was numbered before (the next may follow on from it).
    numbered_before: bool,
    /// Warned that this output could not follow the shared numbering.
    warned: bool,
}

/// What [`LadderNumbering::number`] decided for a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub(crate) sequence: u64,
    pub(crate) epoch: Option<u64>,
    pub(crate) program_time: Option<SystemTime>,
    /// Leave the segment (and its parts) out.
    pub(crate) skip: bool,
    /// The output's media has a hole before its next segment (a segment was left out to
    /// catch up with the shared numbering): mark that one as a discontinuity.
    pub(crate) gap: bool,
}

impl LadderNumbering {
    /// The output lost chunks: the next discontinuity is its own, not a worker restart.
    pub(crate) fn lagged(&mut self) {
        self.local_gap = true;
    }

    /// The number for a segment that starts at `start_pts` (with the discontinuity flag
    /// `discontinuity`) at about `started`. `next` is the number the output would give it on
    /// its own; `fresh` says the output holds no segment (it just started, or its store was
    /// cleared): then it takes the shared number whatever its own was, so a member that
    /// starts minutes after the others is aligned at once.
    pub(crate) fn number(
        &mut self,
        sync: &SegmentSync,
        start_pts: Option<u64>,
        discontinuity: bool,
        next: u64,
        fresh: bool,
        started: SystemTime,
    ) -> Assigned {
        let restart = discontinuity && !std::mem::take(&mut self.local_gap);
        let continuous = std::mem::replace(&mut self.numbered_before, true) && !discontinuity;
        let own = Assigned {
            sequence: next,
            epoch: self.cursor.epoch,
            program_time: None,
            skip: false,
            gap: false,
        };
        let Some(pts) = start_pts else {
            return own;
        };
        let n = sync.number(
            &mut self.cursor,
            Start {
                pts,
                restart,
                continuous,
                started,
            },
        );
        let shared = Assigned {
            sequence: n.sequence,
            epoch: Some(n.epoch),
            program_time: Some(n.program_time),
            skip: false,
            gap: false,
        };
        if fresh {
            // A partial first segment is left out: the next one is a whole one.
            return Assigned {
                skip: n.partial,
                ..shared
            };
        }
        if n.sequence >= next {
            return shared;
        }
        if next - n.sequence <= MAX_CATCH_UP {
            // Numbers already given out by this output: leave the segment out.
            return Assigned {
                skip: true,
                gap: true,
                ..shared
            };
        }
        if !self.warned {
            self.warned = true;
            tracing::warn!(
                shared = n.sequence,
                own = next,
                "a ladder member is ahead of the shared segment numbering: it keeps its own numbers"
            );
        }
        Assigned {
            epoch: Some(n.epoch),
            ..own
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 540_000; // 6 s segments
    const T0: SystemTime = SystemTime::UNIX_EPOCH;

    fn start(n: u64) -> u64 {
        2 * S + n * S
    }

    fn at(pts: u64, continuous: bool) -> Start {
        Start {
            pts,
            restart: false,
            continuous,
            started: T0,
        }
    }

    fn num(sync: &SegmentSync, c: &mut SyncCursor, s: Start) -> u64 {
        sync.number(c, s).sequence
    }

    #[test]
    fn members_get_the_same_numbers_whoever_comes_first() {
        let sync = SegmentSync::new(6);
        let (mut a, mut b, mut c) = Default::default();
        let first = sync.number(&mut a, at(start(0), false));
        assert!(first.sequence >= 1_700_000_000, "starts at the Unix time");
        let s = first.sequence;
        assert_eq!(num(&sync, &mut a, at(start(1), true)), s + 1);
        // B lags behind and reports later, with a frame of jitter.
        assert_eq!(num(&sync, &mut b, at(start(0), false)), s);
        assert_eq!(num(&sync, &mut b, at(start(1) + 1800, true)), s + 1);
        // B gets ahead of A.
        assert_eq!(num(&sync, &mut b, at(start(2), true)), s + 2);
        assert_eq!(num(&sync, &mut a, at(start(2), true)), s + 2);
        // C joins late, mid-segment: its first segment is the end of segment 2.
        let n = sync.number(&mut c, at(start(2) + 2 * 90_000, false));
        assert_eq!((n.sequence, n.partial), (s + 2, true));
        assert_eq!(num(&sync, &mut c, at(start(3), true)), s + 3);
        assert_eq!(num(&sync, &mut a, at(start(3), true)), s + 3);
    }

    #[test]
    fn numbers_go_by_grid_cells_not_by_arrival() {
        let sync = SegmentSync::new(6);
        let (mut a, mut b) = (SyncCursor::default(), SyncCursor::default());
        let s = num(&sync, &mut a, at(start(0), false));
        // A lost cell 1 and reports cell 2 first; B then reports cell 1 and cell 2.
        assert_eq!(num(&sync, &mut a, at(start(2), false)), s + 2);
        assert_eq!(num(&sync, &mut b, at(start(0), false)), s);
        assert_eq!(num(&sync, &mut b, at(start(1), true)), s + 1);
        assert_eq!(num(&sync, &mut b, at(start(2), true)), s + 2);
        assert_eq!(num(&sync, &mut b, at(start(3), true)), s + 3);
        assert_eq!(num(&sync, &mut a, at(start(3), true)), s + 3);
    }

    #[test]
    fn a_split_at_a_cue_is_a_segment_of_its_own_in_every_member() {
        let sync = SegmentSync::new(6);
        let (mut a, mut b, mut c) = Default::default();
        let s = num(&sync, &mut a, at(start(0), false));
        let cue = start(0) + 3 * 90_000; // mid-cell, after the grid start
        assert_eq!(num(&sync, &mut b, at(start(0), false)), s);
        for m in [&mut a, &mut b] {
            let split = sync.number(m, at(cue, true));
            assert_eq!((split.sequence, split.partial), (s + 1, false));
            assert_eq!(num(&sync, m, at(start(1), true)), s + 2);
        }
        // A member that joins at the cue keyframe gets the split segment, whole.
        let n = sync.number(&mut c, at(cue, false));
        assert_eq!((n.sequence, n.partial), (s + 1, false));
    }

    #[test]
    fn a_member_whose_keyframes_moved_in_the_cells_takes_the_cells_numbers() {
        // B failed over to an unaligned input with continuous timestamps: no restart, its
        // segments now start 240 ms into the cells. Whoever reports a cell first, both get
        // one number per cell, so neither has to skip ahead (and clear its store).
        let sync = SegmentSync::new(6);
        let (mut a, mut b) = (SyncCursor::default(), SyncCursor::default());
        let s = num(&sync, &mut a, at(start(0), false));
        assert_eq!(num(&sync, &mut b, at(start(0), false)), s);
        let off = 21_600;
        for n in 1..12 {
            let (x, y) = if n % 2 == 0 {
                let x = num(&sync, &mut a, at(start(n), true));
                (x, num(&sync, &mut b, at(start(n) + off, true)))
            } else {
                let y = num(&sync, &mut b, at(start(n) + off, true));
                (num(&sync, &mut a, at(start(n), true)), y)
            };
            assert_eq!((x, y), (s + n, s + n), "cell {n}");
        }
        // A cue split inside B's own cell is still a segment of its own.
        let cue = start(12) + 3 * 90_000;
        assert_eq!(num(&sync, &mut b, at(start(12) + off, true)), s + 12);
        assert_eq!(num(&sync, &mut b, at(cue, true)), s + 13);
    }

    #[test]
    fn a_member_that_lost_data_and_restarts_mid_cell_gets_the_cells_number() {
        let sync = SegmentSync::new(6);
        let (mut a, mut b) = (SyncCursor::default(), SyncCursor::default());
        let s = num(&sync, &mut a, at(start(0), false));
        for n in 1..4 {
            num(&sync, &mut a, at(start(n), true));
        }
        assert_eq!(num(&sync, &mut b, at(start(0), false)), s);
        // B lost data in segment 1: it restarted at a keyframe 2 s into segment 2.
        let mid = sync.number(&mut b, at(start(2) + 180_000, false));
        assert_eq!((mid.sequence, mid.partial), (s + 2, true));
        assert_eq!(num(&sync, &mut b, at(start(3), true)), s + 3);
    }

    #[test]
    fn a_worker_restart_opens_an_epoch_that_every_member_joins() {
        let sync = SegmentSync::new(6);
        let (mut a, mut b) = (SyncCursor::default(), SyncCursor::default());
        let s = num(&sync, &mut a, at(start(0), false));
        num(&sync, &mut a, at(start(1), true));
        num(&sync, &mut b, at(start(0), false));
        num(&sync, &mut b, at(start(1), true));
        // The new worker restarts the timestamps far away: other media.
        let restart = |pts| Start {
            pts,
            restart: true,
            continuous: false,
            started: T0,
        };
        let far = start(5000);
        let e1 = sync.number(&mut a, restart(far));
        assert_eq!((e1.sequence, e1.epoch), (s + 2, 1));
        let b1 = sync.number(&mut b, restart(far));
        assert_eq!(b1, e1, "B joins the epoch A opened");
        assert_eq!(num(&sync, &mut b, at(far + S, true)), s + 3);
        assert_eq!(num(&sync, &mut a, at(far + S, true)), s + 3);
        // A restart whose timeline continues the epoch stays in it.
        let near = sync.number(&mut a, restart(far + 3 * S));
        assert_eq!((near.sequence, near.epoch), (s + 5, 1));
    }

    #[test]
    fn a_member_on_an_unaligned_backup_numbers_on_and_comes_back() {
        let sync = SegmentSync::new(6);
        let (mut a, mut b) = (SyncCursor::default(), SyncCursor::default());
        let s = num(&sync, &mut a, at(start(0), false));
        num(&sync, &mut b, at(start(0), false));
        let mut own_b = s;
        // B fails over to a backup on another timeline: its own epoch, numbered on.
        let backup = 7_777_777;
        let r = sync.number(
            &mut b,
            Start {
                pts: backup,
                restart: true,
                continuous: false,
                started: T0,
            },
        );
        assert!(r.sequence > own_b && r.epoch == 1);
        own_b = r.sequence;
        for n in 1..4 {
            let x = num(&sync, &mut b, at(backup + n * S, true));
            assert_eq!(x, own_b + 1, "B's numbers grow");
            own_b = x;
            num(&sync, &mut a, at(start(n), true));
        }
        // B is back on the transcoder: it joins A's epoch again.
        let back = sync.number(
            &mut b,
            Start {
                pts: start(5),
                restart: true,
                continuous: false,
                started: T0,
            },
        );
        assert_eq!(back.epoch, 0);
        assert_eq!(num(&sync, &mut a, at(start(4), true)), s + 4);
        assert_eq!(num(&sync, &mut a, at(start(5), true)), back.sequence);
        // Every new epoch starts above every number given out.
        let max = sync.lock().max_sequence.unwrap();
        let e = sync.number(
            &mut a,
            Start {
                pts: 99_999_999,
                restart: true,
                continuous: false,
                started: T0,
            },
        );
        assert_eq!(e.sequence, max + 1);
    }

    #[test]
    fn dates_follow_the_pts_over_epochs_longer_than_half_the_clock() {
        // 30 hours of 6 s segments with keyframes every second, across the 33-bit wrap, as
        // the cutter cuts them (the grid restarts at the wrap).
        let sync = SegmentSync::new(6);
        let (mut a, mut b) = (SyncCursor::default(), SyncCursor::default());
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut prev: Option<u64> = None; // the previous number
        let mut cell = None;
        let mut first = true;
        for k in 0..(30 * 3600_u64) {
            let unwrapped = 1_000_000 + k * 90_000;
            let pts = unwrapped % WRAP;
            let c = (pts + GRID_SLACK_90K) / S;
            if cell == Some(c) {
                continue;
            }
            cell = Some(c);
            let s = Start {
                pts,
                restart: false,
                continuous: !first,
                started: t0,
            };
            first = false;
            let n = sync.number(&mut a, s);
            if let Some(ps) = prev {
                assert_eq!(n.sequence, ps + 1, "at {k}");
                let expected = shift(t0, i64::try_from(unwrapped - 1_000_000).unwrap());
                let diff = n
                    .program_time
                    .duration_since(expected)
                    .unwrap_or_else(|e| e.duration());
                assert!(diff < Duration::from_millis(50), "{k}: {diff:?}");
            }
            // A second member reports every segment a little later: the same answers.
            assert_eq!(
                sync.number(
                    &mut b,
                    Start {
                        continuous: true,
                        ..s
                    }
                ),
                n
            );
            prev = Some(n.sequence);
        }
        let state = sync.lock();
        assert!(state.epochs.iter().all(|e| e.entries.len() <= MAX_ENTRIES));
        assert_eq!(state.epochs.len(), 1);
    }

    #[test]
    fn epochs_stay_bounded() {
        let sync = SegmentSync::new(6);
        let mut a = SyncCursor::default();
        for i in 0..(MAX_EPOCHS as u64 * 3) {
            sync.number(
                &mut a,
                Start {
                    pts: (i * 1_000_000_007) % WRAP,
                    restart: true,
                    continuous: false,
                    started: T0,
                },
            );
        }
        assert!(sync.lock().epochs.len() <= MAX_EPOCHS);
    }

    #[test]
    fn a_late_member_adopts_the_shared_numbers_and_a_member_ahead_catches_up() {
        let sync = SegmentSync::new(6);
        let mut a = SyncCursor::default();
        let s = num(&sync, &mut a, at(start(0), false));
        num(&sync, &mut a, at(start(1), true));
        // An output that starts minutes later seeds its own numbering with the Unix time,
        // far above the shared numbers: being empty, it takes the shared number.
        let mut late = LadderNumbering::default();
        let x = late.number(&sync, Some(start(1)), false, s + 600, true, T0);
        assert_eq!((x.sequence, x.skip), (s + 1, false));
        // A partial first segment is left out.
        let mut partial = LadderNumbering::default();
        assert!(
            partial
                .number(&sync, Some(start(1) + 90_000), false, s + 600, true, T0)
                .skip
        );
        // An own gap is no new epoch.
        let mut own = LadderNumbering::default();
        assert_eq!(
            own.number(&sync, Some(start(0)), false, 0, true, T0)
                .sequence,
            s
        );
        own.lagged();
        let g = own.number(&sync, Some(start(1)), true, s + 1, false, T0);
        assert_eq!((g.sequence, g.epoch), (s + 1, Some(0)));
        // A member one number ahead leaves a segment out, then is aligned.
        let mut ahead = LadderNumbering::default();
        ahead.number(&sync, Some(start(0)), false, s, true, T0);
        let skip = ahead.number(&sync, Some(start(1)), false, s + 2, false, T0);
        assert!(skip.skip && skip.gap);
        let ok = ahead.number(&sync, Some(start(2)), false, s + 2, false, T0);
        assert_eq!((ok.sequence, ok.skip), (s + 2, false));
        // Far ahead: it keeps its own numbers.
        let far = ahead.number(&sync, Some(start(3)), false, s + 100, false, T0);
        assert_eq!(
            (far.sequence, far.skip, far.program_time),
            (s + 100, false, None)
        );
    }
}
