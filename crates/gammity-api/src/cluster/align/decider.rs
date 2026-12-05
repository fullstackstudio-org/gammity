//! The decider: from the members' facts to plans, as a pure function of its state, the facts
//! and the time (no I/O, no clock reads; deterministic).
//!
//! # Timelines
//!
//! Every member reports the keyframes it received: `(PTS, digest, arrival)`. The decider keeps
//! them for [`HISTORY_US`] per member, so a member that lags by up to two minutes still finds
//! its keyframes in the history of the earliest one. Two members are on the same timeline when
//! a run of at least [`MATCH_RUN`] consecutive keyframes of one is found in the other's history
//! with the same digest and one lag (within [`MATCH_SPREAD_US`]). The matched members form
//! components; the largest carries the plan, the others are `different_source`.
//!
//! # The same encode with other timestamps (stage 3a)
//!
//! When no run matches with equal PTS, keyframes are matched on their digest alone: a run of
//! [`SHIFTED_RUN`] consecutive keyframes of one member found in the other's history with the
//! same digests, one lag and one PTS difference (within [`SHIFT_TOL_TICKS`], taken around the
//! 33-bit wrap). That is the same encode passed through a hop that restamped it (a provider's
//! remux, a relay that rebases timestamps, a gammity relay with `continuous` timestamps after
//! it failed over). Every member then has a **shift**: added to its PTS it gives the PTS of the
//! plan's timeline, and the plan it is sent carries it (`pts_shift`), so its buffer places
//! content by the plan's PTS. Only keyframe digests count (the digest of a PCR grid packet
//! contains the PCR, which a restamp changes). A run that fits more than one difference (a
//! picture that does not change, so every keyframe has the same digest) is no match, unless
//! one of them is the difference the two members already had. A difference closer than
//! [`SHIFT_MIN_TICKS`] to zero or to the difference two members had may be content that
//! repeats within the history (a loop, a clip played twice): it is taken only when the other
//! member refutes the old difference (it recorded the moments the run maps to there and has
//! other pictures at them; see `Peer::refutes`). Members of different encodes have
//! different digests and stay `different_source`.
//!
//! The matches form groups strongest first (confirmed by a third member, then equal PTS); a
//! match that contradicts its group is left out, and a member most of whose matches
//! contradict is set apart (`group`). The shifts of a group are fixed up to one
//! constant, the timeline of the plan. It is chosen so the most members are consistent with
//! the plan, then so the most keep the shift they had, then so the most have none. A member
//! that does not say it applies shifts (`applies_pts_shift`, an older version) is only ever
//! given a shift of zero: when the plan's timeline needs another one for it, it is
//! `different_source`, as before stage 3a. A change of a member's shift is a new generation (it
//! moves where its content belongs). A member present but off the plan's timeline forgets its
//! shift after [`SHIFT_FORGET_US`].
//!
//! A channel without clear video (radio, passed on scrambled) is sampled on its PCR grid
//! instead of at keyframes. Samples match only samples of their kind, and a plan is in the
//! space of one kind: a member whose latest sample is of another kind is not on it, so a
//! channel that changes kind (scrambling ends) is laid on a new timeline like a jump.
//!
//! # The base and the target
//!
//! A plan is a **base** mapping (content to a moment: the arrival of the content at a member
//! with lag zero) plus the **target** `t`: the group sends the picture with PTS `p` at
//! `base(p) + t`. Every member `n` has an arrival offset `a(n)` against the base (its lag), so
//! it holds `t - a(n)` and can follow targets in `[a(n) + floor(n), a(n) + max(n)]`. The offsets
//! are kept per member and per input; a member that is away keeps its last one.
//!
//! The base never moves with the target. It is re-anchored on recent content (the same
//! mapping), follows the rate of the source (the median over members of what their arrivals
//! say, over at least [`RATE_MIN_SPAN_US`]), and is laid on a new timeline when the source
//! jumps (preserving every member's offset, so nobody's delay changes).
//!
//! # Choosing and keeping the target
//!
//! The first plan takes the smallest target inside the most intervals. It waits (up to
//! [`FIRST_PLAN_GRACE_US`] after the largest maximum) for every member that may still turn out
//! to be on the timeline: one that missed an exchange, one without enough keyframes, and one
//! whose keyframes are near the others' but do not match yet (a lagging member whose input
//! was flowing before its server started reports content the others never saw at first).
//! After that the target
//! is sticky: it stays while it is inside as many intervals (widened by [`MARGIN_US`]) as any
//! other choice. It rises by itself only with `retarget: auto` on every member, when a member
//! has been behind for `raise_after_s` and a higher target fits more members, never above the
//! maximum of a member that fits now, and at most once per [`GUARD_US`]. It never falls by
//! itself: `tighten` (smallest target inside the most intervals of the members that are
//! there) and `fit` (the most intervals, the current target on a tie) are requests. A change is coordinated: it holds
//! from a picture the group sends [`LEAD_US`] later, on every member at the same picture.
//!
//! # Takeover
//!
//! A decider without a plan for a key first adopts the plan most of the aligned members apply,
//! so a change of controller moves nothing.
//!
//! # What a decider is given at its start
//!
//! The nodes persist the plans they received (`store`): the group target and the lag table of
//! the members, absent ones included. [`Decider::restore`] hands that to a new decider. It
//! brings back the lags (and windows) of the members that are not there, so a server that was
//! away when the controller changed or the cluster restarted still counts, and it makes the
//! first plan keep the earlier target when that fits as many members as the best choice: a full
//! restart lands on the same target.

use std::collections::{BTreeMap, HashMap, VecDeque};

use gammity_core::align::schedule::{pts_add, pts_diff};
use gammity_core::align::{AlignReason, AlignState, SampleKind};

use super::plan::{Anchor, MemberFacts, MemberRow, Plan, Sample, US_PER_S, ticks_us, us_ticks};

/// Consecutive keyframes that must match for two members to be on the same timeline.
pub const MATCH_RUN: usize = 4;
/// The lags of a matching run agree within this.
pub const MATCH_SPREAD_US: i64 = 20_000;
/// Keyframes of a member looked up in the history of another.
const MATCH_RECENT: usize = 16;
/// PTS differences of a run matched on the digest alone agree within this (90 kHz ticks).
pub const SHIFT_TOL_TICKS: i64 = 2;
/// A recent run whose digests point to more PTS differences than this is a picture that does
/// not change: it matches nothing on its digest alone.
const MAX_SHIFT_CANDIDATES: usize = 64;
/// Keyframes a run matched on the digest alone needs (more than [`MATCH_RUN`]: there is no
/// PTS to cross-check, and the digest covers only the start of a picture).
pub const SHIFTED_RUN: usize = 8;
/// A PTS difference matched on the digest alone that is closer than this to zero or to the
/// difference two members already had (90 kHz ticks: five minutes, twice the history) needs
/// evidence: content that repeats within the history (a loop, a test pattern, a repeated
/// clip) would otherwise match itself a few seconds or minutes off. The evidence is that the
/// other member recorded the moments the pictures belong to at the old difference and has
/// other pictures there (a relay with `continuous` timestamps that failed over and back).
pub const SHIFT_MIN_TICKS: i64 = 2 * HISTORY_US / 1000 * 90;
/// A member that has been off the plan's timeline this long forgets its shift: it is
/// matched afresh, without the old difference standing in the way.
pub const SHIFT_FORGET_US: i64 = 60 * US_PER_S;
/// The current target counts an interval it misses by at most this.
pub const MARGIN_US: i64 = 250_000;
/// At most one automatic move of the target per this long (per key).
pub const GUARD_US: i64 = 600 * US_PER_S;
/// Keyframes are kept this long per member.
pub const HISTORY_US: i64 = 150 * US_PER_S;
/// Most keyframes kept per member.
const HISTORY_MAX: usize = 512;
/// A coordinated change holds from the picture the group sends this much later.
pub const LEAD_US: i64 = 5 * US_PER_S;
/// A pending change is folded into the plan this long after it took effect.
const SETTLE_US: i64 = 2 * US_PER_S;
/// The base is re-anchored on recent content at least this often.
pub const REANCHOR_US: i64 = 10 * US_PER_S;
/// A member's arrivals say something about the source rate over at least this long.
pub const RATE_MIN_SPAN_US: i64 = 120 * US_PER_S;
/// A point of a member's rate track is taken this often.
const RATE_POINT_US: i64 = 30 * US_PER_S;
/// Points of a rate track kept (40 points of 30 s: 20 minutes).
const RATE_POINTS: usize = 40;
/// The base rate follows the measured rate when they differ by more than this (ppb).
const RATE_DEADBAND_PPB: i64 = 500;
/// A change of a member's offset beyond this between two steps is a step of its lag (its
/// rate track starts again).
const LAG_STEP_US: i64 = 50_000;
/// The base follows the arrivals when they drifted from it by more than this (the median
/// over the members of how far their offsets moved).
const PHASE_DEADBAND_US: i64 = 2_000;
/// ... at most this fast (ppb): the moments of sending of the group change no faster.
const PHASE_SLEW_PPB: i64 = 100_000;
/// A measured rate beyond this (ppb) is no rate of a source (a track over a lag step): it is
/// left out.
const RATE_LIMIT_PPB: i64 = 1_000_000;
/// The first plan of a key waits until every member it has seen is matched with the others
/// (or is on another source), or this long after the largest maximum (counted from when the
/// key was first seen): a member that lags by up to its maximum is then in the first choice.
pub const FIRST_PLAN_GRACE_US: i64 = 10 * US_PER_S;
/// A new decider adopts the plan the members apply once the drift of its clock against the
/// member it adopts from is known within this (ppb): the rate of the base is converted with
/// it, and an error of the rate moves the whole group until the rate is measured again.
pub const ADOPT_DRIFT_PPB: i64 = 10_000;
/// It adopts with the best drift it has after this long (counted from when the key was
/// first seen); the members keep their plans meanwhile.
pub const ADOPT_WAIT_US: i64 = 60 * US_PER_S;
/// A member away this long is forgotten.
pub const FORGET_US: i64 = 24 * 3600 * US_PER_S;

/// What a previous decider knew of a key (see the module documentation).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Restored {
    /// The highest generation it issued.
    pub generation: u64,
    /// Its group target: how long after the earliest member the group sent.
    pub target_us: Option<i64>,
    /// The members of its table.
    pub members: Vec<RestoredMember>,
}

/// One member of a [`Restored`] table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoredMember {
    /// The node.
    pub node: String,
    /// How much later than the earliest member it received the content.
    pub lag_us: i64,
    /// Its smallest buffer.
    pub floor_us: i64,
    /// Its largest buffer.
    pub max_us: i64,
}

/// A restored table is dropped when it found no member to take its reference from after this.
const RESTORE_WAIT_US: i64 = 600 * US_PER_S;

/// An operator's request for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// The smallest target inside the most intervals (may fall).
    Tighten,
    /// The target inside the most intervals; the current one on a tie.
    Fit,
}

/// A move of the group target of a key (the event `align_retarget`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetargetEvent {
    /// The align key.
    pub key: String,
    /// The group target before, how long after the earliest member the group sent,
    /// microseconds.
    pub from_us: i64,
    /// The group target after, microseconds. The members hold `to - from` longer (a pause
    /// at a keyframe) or, when negative, skip that much content.
    pub to_us: i64,
    /// Who asked: `auto` for the automatic rise, else the actor of the operator's request.
    pub by: String,
}

/// The plan of one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GroupPlan {
    generation: u64,
    /// Content to the arrival at lag zero, decider clock.
    base: Anchor,
    /// When the base was last re-anchored.
    based_at: i64,
    /// When the base last followed the arrivals.
    phased_at: i64,
    /// The target in force: the group sends at `base + target`.
    target: i64,
    /// A coordinated change: from this PTS on, the target is the second value.
    next: Option<(u64, i64)>,
    /// The kind of sample its timeline is in.
    kind: SampleKind,
}

impl GroupPlan {
    fn target_for(&self, pts: u64) -> i64 {
        match self.next {
            Some((from, t)) if pts_diff(pts, from) >= 0 => t,
            _ => self.target,
        }
    }
}

/// What the decider knows about one member of one key.
#[derive(Debug, Clone, Default)]
struct Member {
    history: VecDeque<Sample>,
    facts: Option<MemberFacts>,
    present: bool,
    last_seen: i64,
    /// The arrival offset against the base, per input (`""`: no input name).
    offsets: BTreeMap<String, i64>,
    /// The input the offsets were last taken on.
    input: String,
    floor: i64,
    max: i64,
    /// On the timeline of the plan in the last step.
    on_plan: bool,
    /// Present, eligible and with enough keyframes to be matched.
    matchable: bool,
    behind_since: Option<i64>,
    /// `(arrival, pts)` of the plan's timeline on one input, every [`RATE_POINT_US`].
    rate_track: VecDeque<(i64, u64)>,
    rate_input: String,
    /// Its offset when it was first measured against the current base (on this input): how
    /// far its offset moved since says how far the base drifted from the arrivals.
    phase_ref: Option<i64>,
    /// Added to its PTS, the PTS of the plan's timeline (stage 3a); `None` until it was on a
    /// timeline with others.
    shift: Option<i64>,
    /// Since when it is present but off the plan's timeline (it forgets its shift after
    /// [`SHIFT_FORGET_US`]).
    off_since: Option<i64>,
}

impl Member {
    /// Its newest sample, its PTS on the plan's timeline.
    fn latest(&self) -> Option<Sample> {
        self.latest_shifted(self.shift.unwrap_or(0))
    }

    /// Its newest sample with its PTS shifted by `shift`.
    fn latest_shifted(&self, shift: i64) -> Option<Sample> {
        let s = self.history.back()?;
        Some(Sample {
            pts: pts_add(s.pts, shift),
            ..*s
        })
    }

    /// Whether it applies a shift (stage 3a).
    fn can_shift(&self) -> bool {
        self.facts.as_ref().is_some_and(|f| f.applies_pts_shift)
    }

    /// The shift its plan carries.
    fn plan_shift(&self) -> i64 {
        if self.can_shift() {
            self.shift.unwrap_or(0)
        } else {
            0
        }
    }

    fn fed(&self) -> bool {
        self.present && self.facts.as_ref().is_some_and(MemberFacts::fed)
    }

    fn offset(&self) -> Option<i64> {
        self.offsets.get(&self.input).copied()
    }

    /// The arrival of `pts` here, from the latest keyframe (same timeline assumed).
    fn arrival_of(&self, pts: u64) -> Option<i64> {
        let s = self.latest()?;
        Some(s.arrival_us + ticks_us(pts_diff(pts, s.pts)))
    }

    fn record(&mut self, f: &MemberFacts, now: i64) {
        for s in &f.samples {
            if self
                .history
                .iter()
                .rev()
                .take(64)
                .any(|h| h.kind == s.kind && h.pts == s.pts && h.digest == s.digest)
            {
                continue;
            }
            if self
                .history
                .back()
                .is_some_and(|b| s.arrival_us < b.arrival_us)
            {
                // Out of order (should not happen): kept in arrival order.
                let at = self
                    .history
                    .iter()
                    .rposition(|h| h.arrival_us <= s.arrival_us)
                    .map_or(0, |i| i + 1);
                self.history.insert(at, *s);
            } else {
                self.history.push_back(*s);
            }
        }
        while self
            .history
            .front()
            .is_some_and(|h| h.arrival_us < now - HISTORY_US)
            || self.history.len() > HISTORY_MAX
        {
            self.history.pop_front();
        }
        self.present = true;
        self.last_seen = now;
        self.input = f.input.clone().unwrap_or_default();
        self.floor = f.floor_us;
        self.max = f.max_us.max(f.floor_us);
        self.facts = Some(f.clone());
        if !f.applies_pts_shift {
            // A version without shifts (or one that went back to it) is on its own PTS.
            self.shift = self.shift.filter(|sh| sh.abs() <= SHIFT_TOL_TICKS);
        }
    }
}

/// The state of one key.
#[derive(Debug, Clone, Default)]
struct Key {
    /// When the key was first seen.
    seen_since: Option<i64>,
    plan: Option<GroupPlan>,
    members: BTreeMap<String, Member>,
    request: Option<Request>,
    /// Who asked for `request`.
    request_by: Option<String>,
    last_move: Option<i64>,
    retargets: u64,
    /// What an earlier decider knew, until it is used.
    restored: Option<Restored>,
}

/// A target interval of one member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    /// The smallest target it can follow.
    pub lo: i64,
    /// The largest.
    pub hi: i64,
}

impl Interval {
    fn holds(&self, t: i64, margin: i64) -> bool {
        self.lo - margin <= t && t <= self.hi + margin
    }
}

/// How many intervals hold `t`, each widened by `margin`.
#[must_use]
pub fn count(intervals: &[Interval], t: i64, margin: i64) -> usize {
    intervals.iter().filter(|i| i.holds(t, margin)).count()
}

/// The smallest target in `(above, up_to]` inside the most intervals, with that number;
/// `None` when no interval starts in the range. Without bounds this is the free choice.
#[must_use]
pub fn best_target(
    intervals: &[Interval],
    above: Option<i64>,
    up_to: Option<i64>,
) -> Option<(i64, usize)> {
    let mut best: Option<(i64, usize)> = None;
    for lo in intervals.iter().map(|i| i.lo) {
        if above.is_some_and(|a| lo <= a) || up_to.is_some_and(|u| lo > u) {
            continue;
        }
        let n = count(intervals, lo, 0);
        if best.is_none_or(|(t, c)| n > c || (n == c && lo < t)) {
            best = Some((lo, n));
        }
    }
    best
}

/// The target of a request (or of the first plan).
#[must_use]
pub fn requested_target(
    intervals: &[Interval],
    current: Option<i64>,
    request: Request,
) -> Option<i64> {
    let (t, n) = best_target(intervals, None, None)?;
    match (request, current) {
        (Request::Fit, Some(c)) if count(intervals, c, 0) >= n => Some(c),
        _ => Some(t),
    }
}

/// The automatic rise: a higher target that fits more members than `current` does (counted
/// with the margin), never above the maximum of a member that fits now. `None`: stay.
#[must_use]
pub fn rise_target(intervals: &[Interval], current: i64) -> Option<i64> {
    let now = count(intervals, current, MARGIN_US);
    let cap = intervals
        .iter()
        .filter(|i| i.holds(current, MARGIN_US))
        .map(|i| i.hi)
        .min();
    let (t, n) = best_target(intervals, Some(current), cap)?;
    (n > now).then_some(t)
}

fn median(mut v: Vec<i64>) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(v[(v.len() - 1) / 2])
}

/// The samples of a member by kind and PTS: `(digest, arrival)`.
type PtsMap = HashMap<(SampleKind, u64), (u64, i64)>;
/// The keyframes of a member by digest: `(PTS, arrival)` (stage 3a).
type DigestMap = HashMap<u64, Vec<(u64, i64)>>;

/// A PTS difference (90 kHz ticks) the short way around the 33-bit wrap.
fn norm(ticks: i64) -> i64 {
    pts_diff(pts_add(0, ticks), 0)
}

fn same_shift(a: i64, b: i64) -> bool {
    norm(a - b).abs() <= SHIFT_TOL_TICKS
}

/// Pushes a lag (with what it was measured on) onto a run, dropping its oldest entries while
/// the lags spread more than [`MATCH_SPREAD_US`]; whether the run has `need` entries.
fn extend_run<T>(run: &mut VecDeque<(i64, T)>, lag: i64, item: T, need: usize) -> bool {
    run.push_back((lag, item));
    loop {
        let lags = run.iter().map(|(l, _)| *l);
        let spread = lags.clone().max().unwrap_or(0) - lags.min().unwrap_or(0);
        if run.len() <= 1 || spread <= MATCH_SPREAD_US {
            break;
        }
        run.pop_front();
    }
    run.len() >= need
}

/// Whether a run of [`MATCH_RUN`] consecutive recent keyframes of `x` is in `y`'s history with
/// the same PTS and digests and one lag. Samples match only samples of their kind.
fn match_exact(x: &Member, y: &PtsMap) -> bool {
    let skip = x.history.len().saturating_sub(MATCH_RECENT);
    let mut run: VecDeque<(i64, ())> = VecDeque::new();
    let mut found = false;
    for s in x.history.iter().skip(skip) {
        match y.get(&(s.kind, s.pts)) {
            Some(&(digest, arrival)) if digest == s.digest => {
                found |= extend_run(&mut run, s.arrival_us - arrival, (), MATCH_RUN);
            }
            _ => run.clear(),
        }
    }
    found
}

/// What the matching knows of the other member of a pair.
struct Peer<'a> {
    /// Its samples by kind and PTS.
    pts: &'a PtsMap,
    /// Its keyframes by digest.
    digests: &'a DigestMap,
    /// The PTS of its oldest and newest keyframe.
    span: Option<(u64, u64)>,
}

impl Peer<'_> {
    /// Whether the keyframes `run` (PTS and digest) are refuted at the PTS difference `r`:
    /// the peer recorded the moments they map to (inside its span) and has none of these
    /// pictures there, at least [`MATCH_RUN`] times and never the same picture. Content that
    /// repeats gives moments the peer has not recorded, or the same pictures; a restamp moves
    /// the pictures away from the moments the peer recorded them at.
    fn refutes(&self, run: &[(u64, u64)], r: i64) -> bool {
        let Some((first, last)) = self.span else {
            return false;
        };
        let mut refuted = 0;
        for &(pts, digest) in run {
            let q = pts_add(pts, r);
            if pts_diff(q, first) < 0 || pts_diff(q, last) > 0 {
                continue;
            }
            let same = (-SHIFT_TOL_TICKS..=SHIFT_TOL_TICKS).any(|t| {
                self.pts
                    .get(&(SampleKind::Keyframe, pts_add(q, t)))
                    .is_some_and(|(d, _)| *d == digest)
            });
            if same {
                return false;
            }
            refuted += 1;
        }
        refuted >= MATCH_RUN
    }
}

/// The PTS differences (ticks added to `x`'s PTS give `y`'s) at which a run of [`SHIFTED_RUN`]
/// consecutive recent keyframes of `x` is in `y`'s history with the same digests, one lag
/// and that difference (stage 3a). When the digests point to too many differences only
/// `known` (the difference the two had) is tried. A difference closer than
/// [`SHIFT_MIN_TICKS`] to zero or to `known` is taken only when `y` refutes that one.
fn match_shifted(x: &Member, y: &Peer, known: Option<i64>) -> Vec<i64> {
    let skip = x.history.len().saturating_sub(MATCH_RECENT);
    let recent: Vec<&Sample> = x.history.iter().skip(skip).collect();
    let mut candidates: Vec<i64> = known.into_iter().collect();
    'collect: for s in recent.iter().filter(|s| s.kind == SampleKind::Keyframe) {
        for &(pts, _) in y.digests.get(&s.digest).map_or(&[][..], Vec::as_slice) {
            let d = pts_diff(pts, s.pts);
            if !candidates.contains(&d) {
                candidates.push(d);
            }
            if candidates.len() > MAX_SHIFT_CANDIDATES {
                candidates = known.into_iter().collect();
                break 'collect;
            }
        }
    }
    let mut found: Vec<i64> = Vec::new();
    for delta in candidates {
        if found.iter().any(|f| same_shift(*f, delta)) {
            continue;
        }
        let mut run: VecDeque<(i64, (u64, u64))> = VecDeque::new();
        let mut matched: Option<Vec<(u64, u64)>> = None;
        for s in &recent {
            let hit = (s.kind == SampleKind::Keyframe)
                .then(|| y.digests.get(&s.digest))
                .flatten()
                .and_then(|list| {
                    list.iter()
                        .find(|(pts, _)| same_shift(pts_diff(*pts, s.pts), delta))
                });
            match hit {
                Some(&(_, arrival)) => {
                    let lag = s.arrival_us - arrival;
                    if extend_run(&mut run, lag, (s.pts, s.digest), SHIFTED_RUN) {
                        matched = Some(run.iter().map(|(_, k)| *k).collect());
                    }
                }
                None => run.clear(),
            }
        }
        let Some(matched) = matched else {
            continue;
        };
        // Near zero or near the known difference: content that repeats, unless the peer
        // shows that difference is wrong for these pictures.
        let repeat = [Some(0), known].into_iter().flatten().any(|r| {
            !same_shift(delta, r)
                && norm(delta - r).abs() < SHIFT_MIN_TICKS
                && !y.refutes(&matched, r)
        });
        if !repeat {
            found.push(delta);
        }
    }
    found
}

/// The PTS difference from `a` to `b` (ticks added to `a`'s PTS give `b`'s) when they are on
/// one timeline: zero for equal PTS (stage 1), else the one difference their digests fit
/// (stage 3a), or of several the one they had.
fn link(a: &Member, b: &Member, pa: &Peer, pb: &Peer) -> Option<i64> {
    if match_exact(a, pb.pts) || match_exact(b, pa.pts) {
        return Some(0);
    }
    let known = a.shift.zip(b.shift).map(|(sa, sb)| norm(sa - sb));
    let mut found = match_shifted(a, pb, known);
    for d in match_shifted(b, pa, known.map(|k| norm(-k))) {
        let d = norm(-d);
        if !found.iter().any(|f| same_shift(*f, d)) {
            found.push(d);
        }
    }
    match found[..] {
        [] => None,
        [d] => Some(d),
        _ => {
            // A picture that does not change: only the difference they had is kept.
            let known = known?;
            found
                .into_iter()
                .find(|d| same_shift(*d, known))
                .map(|_| known)
        }
    }
}

/// The timelines of a key: groups of members (in node order) and the shift of every member
/// against the first of its group.
#[derive(Debug, Default)]
struct Components {
    groups: Vec<Vec<String>>,
    rel: HashMap<String, i64>,
}

/// See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct Decider {
    keys: BTreeMap<String, Key>,
    /// The highest generation issued or seen.
    generation: u64,
    /// Restored tables of keys that have no member yet.
    restored: BTreeMap<String, Restored>,
    /// Moves of targets not yet taken with [`Decider::take_events`].
    events: Vec<RetargetEvent>,
}

impl Decider {
    /// A decider that knows nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Hands the decider what an earlier one knew of `key` (see the module documentation).
    /// Call it before the first step.
    pub fn restore(&mut self, key: &str, restored: Restored) {
        self.generation = self.generation.max(restored.generation);
        self.restored.insert(key.to_owned(), restored);
    }

    /// An operator's request for `key`; carried out at the next step.
    pub fn request(&mut self, key: &str, request: Request) {
        self.request_by(key, request, "");
    }

    /// [`Decider::request`] with the name of who asked (for the event of the move).
    pub fn request_by(&mut self, key: &str, request: Request, actor: &str) {
        if let Some(k) = self.keys.get_mut(key) {
            k.request = Some(request);
            k.request_by = Some(actor.to_owned());
        }
    }

    /// The moves of targets since the last call.
    pub fn take_events(&mut self) -> Vec<RetargetEvent> {
        std::mem::take(&mut self.events)
    }

    /// The keys the decider knows.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.keys.keys().map(String::as_str)
    }

    /// The automatic and requested moves of `key`'s target so far.
    #[must_use]
    pub fn retargets(&self, key: &str) -> u64 {
        self.keys.get(key).map_or(0, |k| k.retargets)
    }

    /// The group target of `key` (lag of the group behind its earliest known member) and the
    /// generation, once there is a plan.
    #[must_use]
    pub fn target(&self, key: &str) -> Option<(i64, u64)> {
        let k = self.keys.get(key)?;
        let plan = k.plan?;
        let earliest = k.members.values().filter_map(Member::offset).min()?;
        Some((plan.target - earliest, plan.generation))
    }

    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// One step at `now` (decider clock) with the facts of the members that answered: the
    /// plans to send, by member. Keys and members not in `facts` are kept as last known.
    pub fn step(&mut self, now: i64, facts: &[MemberFacts]) -> Vec<(String, Plan)> {
        let mut by_key: BTreeMap<&str, Vec<&MemberFacts>> = BTreeMap::new();
        for f in facts {
            by_key.entry(f.key.as_str()).or_default().push(f);
            if let Some(a) = &f.applied {
                self.generation = self.generation.max(a.generation);
            }
        }
        let mut out = Vec::new();
        let names: Vec<String> = self.keys.keys().cloned().collect();
        for name in names
            .into_iter()
            .chain(by_key.keys().map(|k| (*k).to_owned()))
            .collect::<std::collections::BTreeSet<_>>()
        {
            let present = by_key.get(name.as_str()).cloned().unwrap_or_default();
            let mut key = self.keys.remove(&name).unwrap_or_default();
            if !present.is_empty()
                && key.restored.is_none()
                && let Some(r) = self.restored.remove(&name)
            {
                key.restored = Some(r);
            }
            // While a takeover waits, nothing is sent: the members keep the plan they have.
            if self.step_key(&name, &mut key, now, &present) {
                out.extend(plans_of(&name, &key, now));
            }
            if !key.members.is_empty() {
                self.keys.insert(name, key);
            }
        }
        out
    }

    /// `false`: a takeover is waiting for the clocks (send nothing for the key).
    fn step_key(&mut self, name: &str, key: &mut Key, now: i64, present: &[&MemberFacts]) -> bool {
        for m in key.members.values_mut() {
            m.present = false;
        }
        for f in present {
            key.members
                .entry(f.node.clone())
                .or_default()
                .record(f, now);
        }
        key.seen_since.get_or_insert(now);
        key.members
            .retain(|_, m| m.present || now - m.last_seen < FORGET_US);
        if key.plan.is_none() && self.adopt(key, now) {
            // Waiting for the clocks: no plan yet, and none made from scratch.
            return false;
        }
        let components = components(key);
        self.follow_timeline(key, now, &components);
        restore_absent(key, now);
        if let Some(plan) = key.plan.as_mut() {
            // Fold a change that took effect into the plan.
            if let Some((from, t)) = plan.next
                && now >= plan.base.time_of(from) + t + SETTLE_US
            {
                plan.target = t;
                plan.next = None;
            }
            refine_base(key, now);
            self.retarget(name, key, now);
        }
        true
    }

    /// Adopts the plan most aligned members apply (a new controller). `true`: there is such a
    /// plan, but the clocks are not known well enough yet to take it over.
    fn adopt(&mut self, key: &mut Key, now: i64) -> bool {
        let applied: Vec<(&MemberFacts, super::plan::Applied)> = key
            .members
            .values()
            .filter(|m| m.present && !m.fed())
            .filter_map(|m| Some((m.facts.as_ref()?, m.facts.as_ref()?.applied?)))
            .collect();
        let aligned: Vec<_> = applied
            .iter()
            .filter(|(f, _)| matches!(f.state, AlignState::Aligned | AlignState::Converging))
            .collect();
        let pool: Vec<_> = if aligned.is_empty() {
            applied.iter().collect()
        } else {
            aligned
        };
        let mut by_generation: BTreeMap<u64, Vec<&(&MemberFacts, super::plan::Applied)>> =
            BTreeMap::new();
        for a in pool {
            by_generation.entry(a.1.generation).or_default().push(a);
        }
        let Some((_, group)) = by_generation.into_iter().max_by_key(|(g, v)| (v.len(), *g)) else {
            return false;
        };
        let Some((facts, applied)) = group.iter().min_by_key(|(f, _)| {
            (
                f.clock_drift_err_ppb.max(ADOPT_DRIFT_PPB),
                f.clock_bound_us,
                f.node.clone(),
            )
        }) else {
            return false;
        };
        let waited = now - key.seen_since.unwrap_or(now) >= ADOPT_WAIT_US;
        if facts.clock_drift_err_ppb > ADOPT_DRIFT_PPB && !waited {
            return true;
        }
        // The plan is in the space of the samples that member takes.
        let kind = facts.samples.last().map(|s| s.kind).unwrap_or_default();
        let (base, next) = match applied.next {
            Some((from, next)) => {
                let shift = next.time_of(from) - applied.anchor.time_of(from);
                if applied.anchor.time_of(from) > now {
                    (applied.anchor, Some((from, shift)))
                } else {
                    (next, None)
                }
            }
            None => (applied.anchor, None),
        };
        key.plan = Some(GroupPlan {
            generation: applied.generation,
            base,
            based_at: now,
            phased_at: now,
            target: 0,
            next,
            kind,
        });
        key.last_move = Some(now);
        let generation = applied.generation;
        for m in key.members.values_mut() {
            m.offsets.clear();
            m.rate_track.clear();
            m.phase_ref = None;
            // The plan is on the timeline of the members that apply it: their shifts stay.
            m.shift = m
                .facts
                .as_ref()
                .and_then(|f| f.applied)
                .filter(|a| a.generation == generation)
                .map(|a| a.pts_shift);
        }
        false
    }

    /// Finds the timeline of the plan (or makes the first plan) and updates the offsets.
    fn follow_timeline(&mut self, key: &mut Key, now: i64, components: &Components) {
        for m in key.members.values_mut() {
            m.on_plan = false;
        }
        // The largest component carries the plan (counting the members that can take the
        // shift its timeline needs); on a tie the one with the most on the plan, then the
        // first by node id.
        let chosen = components
            .groups
            .iter()
            .map(|c| {
                let shifts = shifts_of(key, c, &components.rel);
                let on = shifts
                    .iter()
                    .filter(|(id, sh)| consistent(key, id, **sh))
                    .count();
                (c, shifts, on)
            })
            .filter(|(_, shifts, _)| !shifts.is_empty())
            .max_by(|(_, a, an), (_, b, bn)| {
                (a.len(), *an)
                    .cmp(&(b.len(), *bn))
                    .then_with(|| b.keys().next().cmp(&a.keys().next()))
            });
        let Some((group, shifts, on)) = chosen else {
            return;
        };
        let component: Vec<String> = shifts.keys().cloned().collect();
        let component = &component[..];
        // The shifts of its members; a change is a new generation (it moves where the
        // member's content belongs).
        let mut shifted = false;
        for (id, sh) in &shifts {
            let Some(m) = key.members.get_mut(id) else {
                continue;
            };
            let before = m.plan_shift();
            m.shift = Some(*sh);
            if m.plan_shift() != before {
                shifted = true;
                m.rate_track.clear();
                m.phase_ref = None;
            }
        }
        // A member off the timeline for a while forgets its shift: an old difference must not
        // keep it from being matched at a new one.
        for (id, m) in &mut key.members {
            if shifts.contains_key(id) || !m.present {
                m.off_since = None;
            } else if m.shift.is_some() {
                let since = *m.off_since.get_or_insert(now);
                if now - since >= SHIFT_FORGET_US {
                    m.shift = None;
                    m.off_since = None;
                }
            }
        }
        let generation_before = key.plan.map(|p| p.generation);
        if key.plan.is_none() {
            let waiting = key
                .members
                .iter()
                // A member of the group that cannot take its shift is known not to join.
                .any(|(id, m)| !group.contains(id) && may_still_join(key, m, component));
            let longest = key.members.values().map(|m| m.max).max().unwrap_or(0);
            let waited = now - key.seen_since.unwrap_or(now) >= longest + FIRST_PLAN_GRACE_US;
            if component.len() < 2 || (waiting && !waited) {
                return;
            }
            self.first_plan(key, component, now);
        } else if on == 0 {
            let known = component
                .iter()
                .any(|id| key.members.get(id).is_some_and(|m| m.offset().is_some()));
            if known {
                self.new_timeline(key, component, now);
            } else if component.len() >= 2 {
                // Other members, on another timeline, outnumber the plan's: a plan of theirs.
                self.first_plan(key, component, now);
            } else {
                return;
            }
        }
        let Some(plan) = key.plan else {
            return;
        };
        for id in component {
            // A member whose latest keyframe is far from the plan is past a jump of the source
            // that the others have not reached yet: its offset is kept until the base is laid
            // on the new timeline.
            if !consistent(
                key,
                id,
                key.members.get(id).map_or(0, |m| m.shift.unwrap_or(0)),
            ) {
                continue;
            }
            let Some(m) = key.members.get_mut(id) else {
                continue;
            };
            let Some(s) = m.latest() else {
                continue;
            };
            m.on_plan = true;
            let offset = s.arrival_us - plan.base.time_of(s.pts);
            let before = m.offsets.insert(m.input.clone(), offset);
            // A step of the lag (another path, a stale keyframe around a switch) is no rate.
            let stepped = before.is_some_and(|b| (offset - b).abs() > LAG_STEP_US);
            if m.rate_input != m.input || stepped {
                m.rate_track.clear();
                m.rate_input = m.input.clone();
                m.phase_ref = Some(offset);
            }
            m.phase_ref.get_or_insert(offset);
            if m.rate_track
                .back()
                .is_none_or(|(at, _)| s.arrival_us - at >= RATE_POINT_US)
            {
                m.rate_track.push_back((s.arrival_us, s.pts));
                while m.rate_track.len() > RATE_POINTS {
                    m.rate_track.pop_front();
                }
            }
        }
        for m in key.members.values_mut() {
            if m.present && !m.on_plan {
                m.rate_track.clear();
                m.phase_ref = None;
            }
        }
        // A shift that changed with no new plan or timeline: a generation of its own.
        if shifted
            && let Some(plan) = key.plan.as_mut()
            && generation_before == Some(plan.generation)
        {
            self.generation += 1;
            plan.generation = self.generation;
        }
    }

    /// The first plan of a key: base on the earliest arrival, the smallest target inside the
    /// most intervals.
    fn first_plan(&mut self, key: &mut Key, component: &[String], now: i64) {
        let Some((kind, members)) = of_latest_kind(key, component) else {
            return;
        };
        let Some(p) = members
            .iter()
            .filter_map(|m| m.latest())
            .max_by_key(|s| s.arrival_us)
            .map(|s| s.pts)
        else {
            return;
        };
        let Some(earliest) = members.iter().filter_map(|m| m.arrival_of(p)).min() else {
            return;
        };
        let base = Anchor {
            pts: p,
            at_us: earliest,
            rate_ppb: 0,
        };
        let intervals: Vec<Interval> = members
            .iter()
            .filter_map(|m| {
                let a = m.arrival_of(p)? - earliest;
                Some(Interval {
                    lo: a + m.floor,
                    hi: a + m.max,
                })
            })
            .collect();
        let Some(mut target) = requested_target(&intervals, None, Request::Tighten) else {
            return;
        };
        // The target an earlier decider chose stays when it fits as many members as the best
        // choice (it is in the frame of the earliest member then; the lags of the members that
        // are here say how far that frame is from this one).
        if let Some(r) = key.restored.as_ref()
            && let Some(old) = r.target_us
        {
            let fresh: Vec<(&str, i64)> = component
                .iter()
                .filter_map(|id| {
                    let m = key.members.get(id)?;
                    if m.latest()?.kind != kind {
                        return None;
                    }
                    Some((id.as_str(), m.arrival_of(p)? - earliest))
                })
                .collect();
            if let Some(delta) = restored_delta(r, &fresh) {
                let hint = old - delta;
                let best = count(&intervals, target, 0);
                if count(&intervals, hint, MARGIN_US) >= best {
                    target = hint;
                }
            }
        }
        let generation = self.next_generation();
        for m in key.members.values_mut() {
            m.rate_track.clear();
            m.phase_ref = None;
        }
        key.plan = Some(GroupPlan {
            generation,
            base,
            based_at: now,
            phased_at: now,
            target,
            next: None,
            kind,
        });
        key.last_move = Some(now);
    }

    /// The source jumped to another timeline: the base is laid on it so every known member
    /// keeps its offset (and its delay).
    fn new_timeline(&mut self, key: &mut Key, component: &[String], now: i64) {
        let Some((kind, members)) = of_latest_kind(key, component) else {
            return;
        };
        let Some(p) = members
            .iter()
            .filter_map(|m| m.latest())
            .max_by_key(|s| s.arrival_us)
            .map(|s| s.pts)
        else {
            return;
        };
        let implied: Vec<i64> = members
            .iter()
            .filter_map(|m| Some(m.arrival_of(p)? - m.offset()?))
            .collect();
        let at = median(implied).or_else(|| members.iter().filter_map(|m| m.arrival_of(p)).min());
        let Some(at) = at else {
            return;
        };
        let generation = self.next_generation();
        let Some(plan) = key.plan.as_mut() else {
            return;
        };
        plan.generation = generation;
        plan.kind = kind;
        plan.base = Anchor {
            pts: p,
            at_us: at,
            rate_ppb: plan.base.rate_ppb,
        };
        plan.based_at = now;
        if let Some((_, t)) = plan.next.take() {
            plan.target = t;
        }
        for m in key.members.values_mut() {
            m.rate_track.clear();
            m.phase_ref = None;
        }
    }

    /// Requests and the automatic rise.
    fn retarget(&mut self, name: &str, key: &mut Key, now: i64) {
        let Some(plan) = key.plan else {
            return;
        };
        // A member that is away counts with its last interval (it may come back), except for
        // `tighten`: that is the smallest target for the members that are there now.
        let interval = |m: &Member| {
            let a = m.offset()?;
            Some(Interval {
                lo: a + m.floor,
                hi: a + m.max,
            })
        };
        let intervals: Vec<Interval> = key
            .members
            .values()
            .filter(|m| !m.fed() && (m.on_plan || !m.present))
            .filter_map(interval)
            .collect();
        let present: Vec<Interval> = key
            .members
            .values()
            .filter(|m| m.present && !m.fed() && m.on_plan)
            .filter_map(interval)
            .collect();
        let mut behind_long = false;
        for m in key.members.values_mut() {
            let behind = m.present
                && m.on_plan
                && m.offset()
                    .is_some_and(|a| plan.target < a + m.floor - MARGIN_US);
            if behind {
                let since = *m.behind_since.get_or_insert(now);
                let raise_after = m
                    .facts
                    .as_ref()
                    .map_or(60, |f| i64::from(f.policy.raise_after_s));
                behind_long |= now - since >= raise_after * US_PER_S;
            } else {
                m.behind_since = None;
            }
        }
        if plan.next.is_some() {
            return;
        }
        let request = key.request.take();
        let asked_by = key.request_by.take();
        let target = if let Some(r) = request {
            let pool = if r == Request::Tighten {
                &present
            } else {
                &intervals
            };
            requested_target(pool, Some(plan.target), r)
        } else {
            let auto = key
                .members
                .values()
                .filter(|m| m.present)
                .filter_map(|m| m.facts.as_ref())
                .all(|f| f.policy.auto);
            let guarded = key.last_move.is_some_and(|l| now - l < GUARD_US);
            if !auto || guarded || !behind_long {
                return;
            }
            rise_target(&intervals, plan.target)
        };
        let Some(target) = target else {
            return;
        };
        if (target - plan.target).abs() < 1_000 {
            return;
        }
        let generation = self.next_generation();
        let earliest = key.members.values().filter_map(Member::offset).min();
        let Some(p) = key.plan.as_mut() else {
            return;
        };
        let from = p.base.pts_at(now + LEAD_US - p.target);
        if let Some(e) = earliest {
            let by = match request {
                Some(_) => asked_by.filter(|a| !a.is_empty()),
                None => Some("auto".to_owned()),
            };
            self.events.push(RetargetEvent {
                key: name.to_owned(),
                from_us: p.target - e,
                to_us: target - e,
                by: by.unwrap_or_else(|| "operator".to_owned()),
            });
        }
        p.next = Some((from, target));
        p.generation = generation;
        key.last_move = Some(now);
        key.retargets += 1;
    }
}

/// How far the frame of a restored table (lags behind its earliest member) is from the frame
/// of `offsets` (the same members measured now): the median of the differences.
fn restored_delta(r: &Restored, offsets: &[(&str, i64)]) -> Option<i64> {
    median(
        offsets
            .iter()
            .filter_map(|(node, o)| {
                let m = r.members.iter().find(|m| m.node == *node)?;
                Some(o - m.lag_us)
            })
            .collect(),
    )
}

/// Brings the members of a restored table that are not here back as absent members with
/// their last lag and window, once the offsets of the members that are here give the frame.
fn restore_absent(key: &mut Key, now: i64) {
    let Some(r) = key.restored.as_ref() else {
        return;
    };
    if key.plan.is_none() {
        return;
    }
    let offsets: Vec<(&str, i64)> = key
        .members
        .iter()
        .filter(|(_, m)| m.present && m.on_plan)
        .filter_map(|(id, m)| Some((id.as_str(), m.offset()?)))
        .collect();
    let Some(delta) = restored_delta(r, &offsets) else {
        if now - key.seen_since.unwrap_or(now) > RESTORE_WAIT_US {
            key.restored = None;
        }
        return;
    };
    let Some(r) = key.restored.take() else {
        return;
    };
    for rm in r.members {
        if key.members.contains_key(&rm.node) {
            continue;
        }
        // No input name: its own offsets take over when it is back.
        key.members.insert(
            rm.node,
            Member {
                present: false,
                last_seen: now,
                offsets: BTreeMap::from([(String::new(), rm.lag_us + delta)]),
                floor: rm.floor_us,
                max: rm.max_us.max(rm.floor_us),
                ..Member::default()
            },
        );
    }
}

/// Whether member `id`'s newest sample, its PTS shifted by `shift`, is on the plan's
/// timeline: its buffer could place it near its window.
fn consistent(key: &Key, id: &str, shift: i64) -> bool {
    let (Some(plan), Some(m)) = (key.plan.as_ref(), key.members.get(id)) else {
        return false;
    };
    let Some(s) = m.latest_shifted(shift) else {
        return false;
    };
    if s.kind != plan.kind {
        return false;
    }
    let d = plan.target_for(s.pts) - (s.arrival_us - plan.base.time_of(s.pts));
    m.floor - m.max <= d && d <= 2 * m.max
}

/// The shifts the members of `group` take, given their shifts against the first of the group
/// (`rel`): the timeline is chosen as the module documentation says. A member that cannot
/// take its shift is left out.
fn shifts_of(key: &Key, group: &[String], rel: &HashMap<String, i64>) -> BTreeMap<String, i64> {
    let rel_of = |id: &String| rel.get(id).copied().unwrap_or(0);
    // Every timeline that keeps one member's shift, or gives one member none.
    let mut candidates: Vec<i64> = Vec::new();
    for id in group {
        let Some(m) = key.members.get(id) else {
            continue;
        };
        let r = rel_of(id);
        for c in m.shift.map(|sh| norm(sh - r)).into_iter().chain([norm(-r)]) {
            if !candidates.iter().any(|x| same_shift(*x, c)) {
                candidates.push(c);
            }
        }
    }
    let assign = |c: i64| -> BTreeMap<String, i64> {
        group
            .iter()
            .filter_map(|id| {
                let m = key.members.get(id)?;
                let mut sh = norm(rel_of(id) + c);
                // Within the tolerance the shift it has stays (no new generation for a tick).
                if let Some(old) = m.shift.filter(|o| same_shift(*o, sh)) {
                    sh = old;
                }
                (sh.abs() <= SHIFT_TOL_TICKS || m.can_shift()).then(|| (id.clone(), sh))
            })
            .collect()
    };
    // (on the plan, can take their shift, keep their shift, without a shift)
    type Score = (usize, usize, usize, usize);
    let mut best: Option<(Score, BTreeMap<String, i64>)> = None;
    for c in candidates {
        let shifts = assign(c);
        let on = shifts
            .iter()
            .filter(|(id, sh)| consistent(key, id, **sh))
            .count();
        let kept = shifts
            .iter()
            .filter(|(id, sh)| key.members.get(*id).is_some_and(|m| m.shift == Some(**sh)))
            .count();
        let zero = shifts.values().filter(|sh| **sh == 0).count();
        let score = (on, shifts.len(), kept, zero);
        if best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, shifts));
        }
    }
    best.map(|(_, shifts)| shifts).unwrap_or_default()
}

/// The kind of the most recent sample of a component, with its members whose latest sample is
/// of that kind (a member that has not changed kind yet says nothing about the new timeline).
fn of_latest_kind<'a>(key: &'a Key, component: &[String]) -> Option<(SampleKind, Vec<&'a Member>)> {
    let members: Vec<&Member> = component
        .iter()
        .filter_map(|id| key.members.get(id))
        .collect();
    let kind = members
        .iter()
        .filter_map(|m| m.latest())
        .max_by_key(|s| s.arrival_us)?
        .kind;
    let members = members
        .into_iter()
        .filter(|m| m.latest().is_some_and(|s| s.kind == kind))
        .collect();
    Some((kind, members))
}

/// Whether `m`, outside `component`, may still turn out to be on its timeline, so the first
/// plan waits for it (up to its grace): a member that missed this exchange, one without
/// enough keyframes yet, and one whose newest sample is within the history span of a member
/// of the component without matching it yet. The last is a member that lags and whose input
/// was already flowing when it started: its first keyframes are content the faster members
/// never saw, and it matches only once its run reaches what they recorded. Likewise a member
/// whose newest keyframe is in the history of a member of the component by its digest, or
/// the other way round (a restamped one, stage 3a). A member on another source (its content
/// far from the component's) does not hold the plan back.
fn may_still_join(key: &Key, m: &Member, component: &[String]) -> bool {
    if m.facts.as_ref().is_some_and(MemberFacts::fed) {
        return false;
    }
    if !m.present || !m.matchable {
        return true;
    }
    let Some(s) = m.latest() else {
        return true;
    };
    let span = us_ticks(HISTORY_US);
    let has_digest = |x: &Member, digest: u64| {
        x.history
            .iter()
            .any(|h| h.kind == SampleKind::Keyframe && h.digest == digest)
    };
    component
        .iter()
        .filter_map(|id| key.members.get(id))
        .any(|y| {
            // The component's PTS are on the plan's timeline (its members' shifts).
            let near = y
                .history
                .iter()
                .rev()
                .find(|h| h.kind == s.kind)
                .is_some_and(|h| {
                    pts_diff(s.pts, pts_add(h.pts, y.shift.unwrap_or(0))).abs() <= span
                });
            let shared = s.kind == SampleKind::Keyframe
                && (has_digest(y, s.digest)
                    || y.history.back().is_some_and(|h| {
                        h.kind == SampleKind::Keyframe && has_digest(m, h.digest)
                    }));
            near || shared
        })
}

/// The components of the present, eligible members with enough keyframes; every other
/// present eligible member is a component of its own.
fn components(key: &mut Key) -> Components {
    let ids: Vec<String> = key
        .members
        .iter()
        .filter(|(_, m)| m.present && !m.fed() && m.latest().is_some())
        .map(|(id, _)| id.clone())
        .collect();
    for (id, m) in &mut key.members {
        m.matchable = ids.contains(id) && m.history.len() >= MATCH_RUN;
    }
    let maps: Vec<PtsMap> = ids
        .iter()
        .map(|id| {
            key.members[id]
                .history
                .iter()
                .map(|s| ((s.kind, s.pts), (s.digest, s.arrival_us)))
                .collect()
        })
        .collect();
    let digests: Vec<DigestMap> = ids
        .iter()
        .map(|id| {
            let mut map = DigestMap::new();
            for s in &key.members[id].history {
                if s.kind == SampleKind::Keyframe {
                    map.entry(s.digest).or_default().push((s.pts, s.arrival_us));
                }
            }
            map
        })
        .collect();
    let spans: Vec<Option<(u64, u64)>> = ids
        .iter()
        .map(|id| {
            let mut kf = key.members[id]
                .history
                .iter()
                .filter(|s| s.kind == SampleKind::Keyframe);
            let first = kf.next()?.pts;
            Some((first, kf.next_back().map_or(first, |s| s.pts)))
        })
        .collect();
    let peers: Vec<Peer> = (0..ids.len())
        .map(|i| Peer {
            pts: &maps[i],
            digests: &digests[i],
            span: spans[i],
        })
        .collect();
    // Links `(i, j, d)`: PTS of `i` plus `d` is PTS of `j`.
    let mut links: Vec<Vec<(usize, i64)>> = vec![Vec::new(); ids.len()];
    for i in 0..ids.len() {
        for j in i + 1..ids.len() {
            let (a, b) = (&key.members[&ids[i]], &key.members[&ids[j]]);
            if !a.matchable || !b.matchable {
                continue;
            }
            if let Some(d) = link(a, b, &peers[i], &peers[j]) {
                links[i].push((j, d));
                links[j].push((i, norm(-d)));
            }
        }
    }
    let (groups, rel) = group(&links);
    Components {
        groups: groups
            .into_iter()
            .map(|g| g.into_iter().map(|i| ids[i].clone()).collect())
            .collect(),
        rel: ids.iter().cloned().zip(rel).collect(),
    }
}

/// Groups members by their links (`links[i]`: `(j, d)`, PTS of `i` plus `d` is PTS of `j`):
/// the groups (members in order, groups by their first member) and every member's shift
/// against the first of its group (`shift(j) = shift(i) - d`).
///
/// Links are joined strongest first: the ones most other members confirm (a path through a
/// third member with the same difference), then exact links (equal PTS) before shifted ones.
/// A link that contradicts what is already joined is left out. A member most of whose links
/// contradict its group is put in a group of its own, its links left out.
fn group(links: &[Vec<(usize, i64)>]) -> (Vec<Vec<usize>>, Vec<i64>) {
    let n = links.len();
    let find = |i: usize, j: usize| links[i].iter().find(|(k, _)| *k == j).map(|(_, d)| *d);
    let mut out_of: Vec<bool> = vec![false; n];
    loop {
        let mut edges: Vec<(usize, usize, usize, i64)> = Vec::new();
        for i in (0..n).filter(|i| !out_of[*i]) {
            for &(j, d) in links[i].iter().filter(|(j, _)| *j > i && !out_of[*j]) {
                let support = (0..n)
                    .filter(|k| !out_of[*k] && *k != i && *k != j)
                    .filter(|&k| {
                        matches!((find(i, k), find(k, j)), (Some(a), Some(b)) if same_shift(a + b, d))
                    })
                    .count();
                edges.push((support, i, j, d));
            }
        }
        edges.sort_by_key(|&(support, i, j, d)| (std::cmp::Reverse(support), d != 0, i, j));
        // Join, keeping every member's group (by index) and its shift in that group.
        let mut comp: Vec<usize> = (0..n).collect();
        let mut rel: Vec<i64> = vec![0; n];
        for &(_, i, j, d) in &edges {
            if comp[i] != comp[j] {
                let (from, delta) = (comp[j], norm(rel[i] - d - rel[j]));
                for k in 0..n {
                    if comp[k] == from {
                        comp[k] = comp[i];
                        rel[k] = norm(rel[k] + delta);
                    }
                }
            }
        }
        // Members whose links mostly contradict the shifts found.
        let mut changed = false;
        for i in 0..n {
            if out_of[i] {
                continue;
            }
            let (mut agree, mut contradict) = (0, 0);
            for &(j, d) in links[i].iter().filter(|(j, _)| !out_of[*j]) {
                if same_shift(rel[j], rel[i] - d) {
                    agree += 1;
                } else {
                    contradict += 1;
                }
            }
            if contradict > agree {
                out_of[i] = true;
                changed = true;
            }
        }
        if changed {
            continue;
        }
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut first: Vec<Option<usize>> = vec![None; n];
        for i in 0..n {
            match first[comp[i]] {
                Some(g) => groups[g].push(i),
                None => {
                    first[comp[i]] = Some(groups.len());
                    groups.push(vec![i]);
                }
            }
        }
        let mut shifts = vec![0; n];
        for g in &groups {
            for &i in g {
                shifts[i] = norm(rel[i] - rel[g[0]]);
            }
        }
        return (groups, shifts);
    }
}

/// Re-anchors the base on recent content and lets it follow the source rate.
fn refine_base(key: &mut Key, now: i64) {
    let rates: Vec<i64> = key
        .members
        .values()
        .filter(|m| m.on_plan)
        .filter_map(|m| {
            let (a0, p0) = *m.rate_track.front()?;
            let (a1, p1) = *m.rate_track.back()?;
            let content = ticks_us(pts_diff(p1, p0));
            if a1 - a0 < RATE_MIN_SPAN_US || content <= 0 {
                return None;
            }
            i64::try_from(i128::from(a1 - a0 - content) * 1_000_000_000 / i128::from(content))
                .ok()
                .filter(|r| r.abs() <= RATE_LIMIT_PPB)
        })
        .collect();
    let drifts: Vec<i64> = key
        .members
        .values()
        .filter(|m| m.on_plan)
        .filter_map(|m| Some(m.offset()? - m.phase_ref?))
        .collect();
    let Some(plan) = key.plan.as_mut() else {
        return;
    };
    // The base is the arrival at lag zero: when the offsets of the members all moved (a rate
    // not measured yet, a rate a takeover converted with an estimated drift), it follows
    // them back, slowly.
    if let Some(drift) = median(drifts)
        && drift.abs() > PHASE_DEADBAND_US
    {
        let most = i64::try_from(
            i128::from(now - plan.phased_at) * i128::from(PHASE_SLEW_PPB) / 1_000_000_000,
        )
        .unwrap_or(0);
        plan.base = plan.base.shifted(drift.clamp(-most, most));
    }
    plan.phased_at = now;
    // Anchored on the picture the group sends now: a member converts the rate of its plan
    // with an estimated drift, and the error of that grows with the distance to the anchor.
    let recent = Some(plan.base.pts_at(now - plan.target));
    let rate = median(rates);
    let rerate = rate.filter(|r| (r - plan.base.rate_ppb).abs() > RATE_DEADBAND_PPB);
    if (rerate.is_some() || now - plan.based_at >= REANCHOR_US)
        && let Some(p) = recent
    {
        let moved = plan.base.moved_to(p);
        plan.base = Anchor {
            rate_ppb: rerate.unwrap_or(moved.rate_ppb),
            ..moved
        };
        plan.based_at = now;
    }
}

/// The plans of a key for its present members.
fn plans_of(name: &str, key: &Key, now: i64) -> Vec<(String, Plan)> {
    let plan = key.plan;
    let earliest = key.members.values().filter_map(Member::offset).min();
    let rows: Vec<(MemberRow, Option<u64>)> = key
        .members
        .iter()
        .map(|(id, m)| row(id, m, plan.as_ref(), earliest, now))
        .collect();
    let table: Vec<MemberRow> = rows.iter().map(|(r, _)| r.clone()).collect();
    key.members
        .iter()
        .zip(rows)
        .filter(|((_, m), _)| m.present)
        .map(|((id, m), (row, reason_ms))| {
            let anchor = plan.filter(|_| !m.fed());
            (
                id.clone(),
                Plan {
                    key: name.to_owned(),
                    generation: plan.map_or(0, |p| p.generation),
                    anchor: anchor.map(|p| p.base.shifted(p.target)),
                    next: anchor.and_then(|p| p.next.map(|(from, t)| (from, p.base.shifted(t)))),
                    pts_shift: if m.fed() { 0 } else { m.plan_shift() },
                    state: row.state,
                    reason: row.reason,
                    reason_ms,
                    target_us: plan.zip(earliest).map(|(p, e)| p.target - e),
                    members: table.clone(),
                },
            )
        })
        .collect()
}

fn row(
    id: &str,
    m: &Member,
    plan: Option<&GroupPlan>,
    earliest: Option<i64>,
    _now: i64,
) -> (MemberRow, Option<u64>) {
    let facts = m.facts.as_ref();
    let mut row = MemberRow {
        node: id.to_owned(),
        state: AlignState::NoPlan,
        reason: None,
        lag_us: m.offset().zip(earliest).map(|(a, e)| a - e),
        delay_us: facts.and_then(|f| f.delay_us),
        error_us: facts.and_then(|f| f.error_us),
        floor_us: (m.max > 0).then_some(m.floor),
        max_us: (m.max > 0).then_some(m.max),
        present: m.present,
        clock_bound_us: facts.map(|f| f.clock_bound_us),
    };
    let mut reason_ms = None;
    if m.fed() {
        row.state = AlignState::FedByMember;
        return (row, None);
    }
    let Some(plan) = plan else {
        return (row, None);
    };
    if m.present && !m.on_plan {
        row.state = if m.matchable {
            AlignState::DifferentSource
        } else {
            AlignState::NoPlan
        };
        if m.matchable {
            row.reason = Some(AlignReason::TimelineJump);
        }
        return (row, None);
    }
    let Some(a) = m.offset() else {
        return (row, None);
    };
    let tolerance = facts.map_or(100_000, |f| i64::from(f.policy.tolerance_ms) * 1000);
    let d = plan.target - a;
    if d < m.floor - tolerance {
        row.state = AlignState::Behind;
        row.reason = Some(AlignReason::TooFarBehind);
        reason_ms = u64::try_from((m.floor - d) / 1000).ok();
        row.delay_us = Some(m.floor);
    } else if d > m.max + tolerance {
        row.state = AlignState::Ahead;
        row.reason = Some(AlignReason::MaxReached);
        reason_ms = u64::try_from((d - m.max) / 1000).ok();
        row.delay_us = Some(m.max);
    } else {
        row.delay_us = Some(d.clamp(m.floor, m.max));
        let close = facts
            .and_then(|f| f.error_us)
            .is_some_and(|e| e.abs() <= tolerance);
        row.state = if close || facts.is_none() {
            AlignState::Aligned
        } else {
            AlignState::Converging
        };
    }
    (row, reason_ms)
}

#[cfg(test)]
mod tests;
