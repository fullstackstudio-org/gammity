//! Hot-standby merge of redundant sources (the idea of SMPTE 2022-7, for internet sources).
//!
//! Two or more sources with the same encoder output (two CDNs, two edges, two HLS variants of
//! one encoder) are fetched at the same time and cut into units by their keyframes
//! ([`super::cutter`]). Units of different sources with the same key (the PTS of the
//! keyframe) carry the same pictures. The merger builds the output as a chain of units: after
//! a unit whose successor is K it takes a unit with key K from whichever source delivers it,
//! preferring, in this order, a clean unit whose end is known, a clean unit whose end is not
//! known (a loss right after it in its source), and a damaged unit; among equals the one that
//! was complete first. A loss, a stall or a dead connection on one source is therefore
//! invisible as long as another source has the unit.
//!
//! The merger takes the best copy at once when it is perfect, or as soon as no other source
//! can still deliver a better one (every live source is past K). Otherwise it waits up to
//! `wait` (less when the delay buffer gets low). After a unit whose end is not known, the
//! next unit is the one with the smallest key after it.
//!
//! When no source has K at all, the merger waits (unless every live source is past K) and
//! then continues with the next unit of a source that lines up (a gap, marked as a jump), or
//! else with the oldest unit of another source (a hot-standby switch, also a jump).
//!
//! Alignment: a source whose keys never match those of the others for a while is *unaligned*
//! (another encoder, other timestamps). It is then only used for hot-standby switches; the
//! report and the log say so.
//!
//! Memory: the waiting units are bounded by a byte budget ([`Merger::with_budget`]); over it,
//! the oldest units of unaligned sources go first, then the oldest units of any source.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

use super::cutter::Unit;

/// Keys closer than this (90 kHz ticks) are the same picture.
const KEY_TOLERANCE: u64 = 10;
/// Keys remembered per source for the alignment check.
const RECENT_KEYS: usize = 32;
/// Units in a row without a match that make a source unaligned.
const UNALIGNED_AFTER: u32 = 6;
/// A source holds at most this many units waiting.
const MAX_QUEUED: usize = 256;
/// PTS values wrap at 2^33.
const PTS_WRAP: u64 = 1 << 33;

fn key_diff(a: u64, b: u64) -> i64 {
    let d = a.wrapping_sub(b) & (PTS_WRAP - 1);
    if d >= PTS_WRAP / 2 {
        d as i64 - PTS_WRAP as i64
    } else {
        d as i64
    }
}

fn same_key(a: u64, b: u64) -> bool {
    key_diff(a, b).unsigned_abs() <= KEY_TOLERANCE
}

fn after(a: u64, b: u64) -> bool {
    key_diff(a, b) > KEY_TOLERANCE as i64
}

fn quality(u: &Unit) -> u8 {
    match (u.clean, u.tail_known) {
        (true, true) => 2,
        (true, false) => 1,
        _ => 0,
    }
}

/// What the merger knows about one source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Alignment {
    /// Not decided yet.
    #[default]
    Unknown,
    /// Its keys match those of another source.
    Aligned,
    /// Its keys do not match: used as hot standby only.
    Unaligned,
}

#[derive(Debug, Default)]
struct Member {
    queue: VecDeque<Unit>,
    recent: VecDeque<u64>,
    alignment: Alignment,
    misses: u32,
    latest_key: Option<u64>,
    last_push: Option<Instant>,
    won: u64,
    units: u64,
}

/// What comes next in the output chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// Nothing decided yet.
    Start,
    /// The unit with this key.
    Key(u64),
    /// The unit with the smallest key after this one.
    After(u64),
    /// The next unit of this source (the last unit had no key for its successor).
    Source(usize),
}

/// A unit chosen for the output.
#[derive(Debug)]
pub struct Decided {
    /// The unit.
    pub unit: Unit,
    /// It does not continue the unit decided before (gap or hot-standby switch).
    pub jump: bool,
}

/// Per-source figures of a merger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemberCounters {
    /// Units that arrived.
    pub units: u64,
    /// Units taken for the output.
    pub won: u64,
    /// See [`Alignment`].
    pub alignment: Alignment,
}

/// Figures of a merger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergeCounters {
    /// Damaged units taken because no source had a clean one.
    pub damaged: u64,
    /// Gaps: no source had the unit.
    pub gaps: u64,
    /// Hot-standby switches to an unaligned source.
    pub standby_switches: u64,
}

/// See the module documentation.
#[derive(Debug)]
pub struct Merger {
    members: Vec<Member>,
    expect: Expect,
    /// Source of the last unit decided.
    last_source: usize,
    /// Since when the next unit is missing everywhere.
    missing_since: Option<Instant>,
    wait: Duration,
    keep: Duration,
    counters: MergeCounters,
    /// Alignment changes not reported yet (source, new state).
    changes: Vec<(usize, Alignment)>,
    budget: usize,
    /// Units dropped for the byte budget.
    evicted: u64,
}

impl Merger {
    /// A merger of `members` sources that waits up to `wait` for a missing unit and keeps
    /// waiting units for at most `keep`.
    #[must_use]
    pub fn new(members: usize, wait: Duration, keep: Duration) -> Self {
        Self {
            members: (0..members.max(1)).map(|_| Member::default()).collect(),
            expect: Expect::Start,
            last_source: 0,
            missing_since: None,
            wait,
            keep: keep.max(wait),
            counters: MergeCounters::default(),
            changes: Vec::new(),
            budget: usize::MAX,
            evicted: 0,
        }
    }

    /// Holds at most `bytes` of waiting units.
    #[must_use]
    pub fn with_budget(mut self, bytes: usize) -> Self {
        self.budget = bytes.max(1);
        self
    }

    /// Units dropped for the byte budget so far.
    #[must_use]
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Drops the oldest waiting units while over the budget: unaligned sources first.
    fn enforce_budget(&mut self) {
        let mut held = self.held_bytes();
        while held > self.budget {
            let pick = |unaligned: bool| {
                self.members
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| !unaligned || m.alignment == Alignment::Unaligned)
                    .filter_map(|(i, m)| m.queue.front().map(|u| (i, u.arrived)))
                    .min_by_key(|&(_, a)| a)
                    .map(|(i, _)| i)
            };
            let Some(i) = pick(true).or_else(|| pick(false)) else {
                return;
            };
            if let Some(u) = self.members[i].queue.pop_front() {
                held -= u.data.len();
                self.evicted += 1;
            }
        }
    }

    /// Figures so far.
    #[must_use]
    pub fn counters(&self) -> MergeCounters {
        self.counters
    }

    /// Figures of source `i`.
    #[must_use]
    pub fn member(&self, i: usize) -> MemberCounters {
        self.members
            .get(i)
            .map_or_else(MemberCounters::default, |m| MemberCounters {
                units: m.units,
                won: m.won,
                alignment: m.alignment,
            })
    }

    /// Alignment changes since the last call.
    pub fn take_changes(&mut self) -> Vec<(usize, Alignment)> {
        std::mem::take(&mut self.changes)
    }

    /// Bytes held in the queues.
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        self.members
            .iter()
            .flat_map(|m| m.queue.iter())
            .map(|u| u.data.len())
            .sum()
    }

    /// Adds a complete unit of its source.
    pub fn push(&mut self, unit: Unit) {
        let source = unit.source;
        if source >= self.members.len() {
            return;
        }
        if let Some(key) = unit.key {
            self.note_key(source, key);
        }
        let expect = self.expect;
        let m = &mut self.members[source];
        m.units += 1;
        m.last_push = Some(unit.arrived);
        if let Some(key) = unit.key {
            m.latest_key = Some(key);
        }
        // An aligned source that delivers a unit the output already passed: too late.
        if m.alignment == Alignment::Aligned
            && let Some(key) = unit.key
        {
            let stale = match expect {
                Expect::Key(k) => key_diff(key, k) < -(KEY_TOLERANCE as i64),
                Expect::After(k) => !after(key, k),
                _ => false,
            };
            if stale {
                return;
            }
        }
        m.queue.push_back(unit);
        if m.queue.len() > MAX_QUEUED {
            m.queue.pop_front();
        }
        self.enforce_budget();
    }

    /// A key arrived: sources whose recent keys contain it line up.
    fn note_key(&mut self, source: usize, key: u64) {
        let mut matched: Vec<usize> = self
            .members
            .iter()
            .enumerate()
            .filter(|(i, o)| *i != source && o.recent.iter().any(|&k| same_key(k, key)))
            .map(|(i, _)| i)
            .collect();
        let m = &mut self.members[source];
        m.recent.push_back(key);
        if m.recent.len() > RECENT_KEYS {
            m.recent.pop_front();
        }
        if !matched.is_empty() {
            matched.push(source);
            for i in matched {
                self.members[i].misses = 0;
                self.set_alignment(i, Alignment::Aligned);
            }
        }
    }

    /// A unit with `key` from `source` went to the output: the other sources that deliver
    /// but never had that key drift towards unaligned.
    fn note_decided(&mut self, source: usize, key: u64, now: Instant) {
        self.members[source].misses = 0;
        for i in 0..self.members.len() {
            let m = &self.members[i];
            if i == source
                || m.recent.is_empty()
                || !m
                    .last_push
                    .is_some_and(|t| now.saturating_duration_since(t) <= self.keep)
            {
                continue;
            }
            if m.recent.iter().any(|&k| same_key(k, key)) {
                self.members[i].misses = 0;
                self.set_alignment(i, Alignment::Aligned);
            } else {
                self.members[i].misses += 1;
                if self.members[i].misses >= UNALIGNED_AFTER {
                    self.set_alignment(i, Alignment::Unaligned);
                }
            }
        }
    }

    fn set_alignment(&mut self, i: usize, a: Alignment) {
        let m = &mut self.members[i];
        if m.alignment != a {
            m.alignment = a;
            self.changes.push((i, a));
        }
    }

    /// Decides what can be decided at `now`; `fill` is what the delay buffer still holds (the
    /// merger stops waiting when it gets low).
    pub fn poll(&mut self, now: Instant, fill: Duration, out: &mut Vec<Decided>) {
        let low = fill < Duration::from_secs(2).min(self.wait);
        for m in &mut self.members {
            while m
                .queue
                .front()
                .is_some_and(|u| now.saturating_duration_since(u.arrived) > self.keep)
            {
                m.queue.pop_front();
            }
        }
        while let Some(decided) = self.decide(now, low) {
            self.missing_since = None;
            if let Some(key) = decided.unit.key {
                self.note_decided(decided.unit.source, key, now);
            }
            let u = &decided.unit;
            self.members[u.source].won += 1;
            self.last_source = u.source;
            self.expect = match (u.next_key, u.tail_known, u.key) {
                (Some(next), true, _) => Expect::Key(next),
                (Some(_), false, Some(key)) => Expect::After(key),
                _ => Expect::Source(u.source),
            };
            out.push(decided);
        }
    }

    /// Whether source `m` takes part in waiting: it lines up and delivered within twice the
    /// wait (a source that just lost a GOP is quiet for two GOPs).
    fn live(&self, m: &Member, now: Instant) -> bool {
        m.alignment != Alignment::Unaligned
            && m.last_push
                .is_some_and(|t| now.saturating_duration_since(t) <= self.wait * 2)
    }

    /// Every live source is past `key`: nothing better for it will come.
    fn all_past(&self, key: u64, now: Instant) -> bool {
        self.members
            .iter()
            .filter(|m| self.live(m, now))
            .all(|m| m.latest_key.is_some_and(|l| after(l, key)))
    }

    /// No live source can still deliver a copy of `key` better than `q`.
    fn settled(&self, key: u64, q: u8, now: Instant) -> bool {
        self.members.iter().filter(|m| self.live(m, now)).all(|m| {
            m.latest_key.is_some_and(|l| after(l, key))
                || m.queue
                    .iter()
                    .any(|u| u.key.is_some_and(|k| same_key(k, key)) && quality(u) >= q)
        })
    }

    fn decide(&mut self, now: Instant, low: bool) -> Option<Decided> {
        match self.expect {
            Expect::Start => self.start(now, low),
            Expect::Source(s) => {
                if let Some(unit) = self.members[s].queue.pop_front() {
                    return Some(Decided { unit, jump: false });
                }
                self.fallback(now, low, None)
            }
            Expect::Key(key) => {
                let mut best: Option<(usize, usize, u8, Instant)> = None;
                for (i, m) in self.members.iter().enumerate() {
                    for (pos, u) in m.queue.iter().enumerate() {
                        if !u.key.is_some_and(|k| same_key(k, key)) {
                            continue;
                        }
                        let q = quality(u);
                        let better =
                            best.is_none_or(|(_, _, bq, ba)| q > bq || (q == bq && u.arrived < ba));
                        if better {
                            best = Some((i, pos, q, u.arrived));
                        }
                    }
                }
                if let Some((i, pos, q, arrived)) = best {
                    let take = q == 2
                        || low
                        || self.settled(key, q, now)
                        || now.saturating_duration_since(arrived) >= self.wait;
                    if !take {
                        return None;
                    }
                    if q == 0 {
                        self.counters.damaged += 1;
                    }
                    let unit = self.take(i, pos, key);
                    return Some(Decided { unit, jump: false });
                }
                self.fallback(now, low, Some(key))
            }
            Expect::After(key) => {
                // The smallest key after `key` of a source that lines up.
                let mut best: Option<(usize, usize, u64, u8)> = None;
                for (i, m) in self.members.iter().enumerate() {
                    if m.alignment == Alignment::Unaligned {
                        continue;
                    }
                    for (pos, u) in m.queue.iter().enumerate() {
                        let Some(k) = u.key else { continue };
                        if !after(k, key) {
                            continue;
                        }
                        let q = quality(u);
                        let better = best.is_none_or(|(_, _, bk, bq)| {
                            key_diff(k, bk) < -(KEY_TOLERANCE as i64) || (same_key(k, bk) && q > bq)
                        });
                        if better {
                            best = Some((i, pos, k, q));
                        }
                    }
                }
                let Some((i, pos, k, q)) = best else {
                    return self.fallback(now, low, Some(key));
                };
                let since = *self.missing_since.get_or_insert(now);
                let take = low
                    || self.all_past(key, now)
                    || now.saturating_duration_since(since) >= self.wait;
                if !take {
                    return None;
                }
                if q == 0 {
                    self.counters.damaged += 1;
                }
                let unit = self.take(i, pos, k);
                Some(Decided { unit, jump: false })
            }
        }
    }

    /// Removes unit `pos` of source `i` and every unit that is now stale.
    fn take(&mut self, i: usize, pos: usize, key: u64) -> Unit {
        let m = &mut self.members[i];
        m.queue.drain(..pos);
        let unit = m.queue.pop_front().expect("position is in the queue");
        for (j, m) in self.members.iter_mut().enumerate() {
            if j == i || m.alignment == Alignment::Unaligned {
                continue;
            }
            // Units up to and including the decided key are not needed any more.
            while m
                .queue
                .front()
                .is_some_and(|u| u.key.is_none_or(|k| !after(k, key)))
            {
                m.queue.pop_front();
            }
        }
        unit
    }

    fn start(&mut self, now: Instant, low: bool) -> Option<Decided> {
        // Start at a keyframe: the earliest perfect keyed unit of any source.
        let pick = |min_q: u8| {
            self.members
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    m.queue
                        .iter()
                        .position(|u| u.key.is_some() && quality(u) >= min_q)
                        .map(|pos| (i, pos, m.queue[pos].arrived))
                })
                .min_by_key(|&(_, _, arrived)| arrived)
        };
        let first = pick(2).or_else(|| {
            pick(0).filter(|&(_, _, a)| low || now.saturating_duration_since(a) >= self.wait)
        });
        if let Some((i, pos, _)) = first {
            let key = self.members[i].queue[pos].key.unwrap_or_default();
            let unit = self.take(i, pos, key);
            return Some(Decided { unit, jump: false });
        }
        // No keyframe anywhere yet: after a while, take what there is.
        let oldest = self
            .members
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.queue.front().map(|u| (i, u.arrived)))
            .min_by_key(|&(_, a)| a)?;
        if low || now.saturating_duration_since(oldest.1) >= self.wait {
            let unit = self.members[oldest.0].queue.pop_front()?;
            return Some(Decided { unit, jump: false });
        }
        None
    }

    /// No source has the expected unit: wait, then skip or switch.
    fn fallback(&mut self, now: Instant, low: bool, key: Option<u64>) -> Option<Decided> {
        if self.members.iter().all(|m| m.queue.is_empty()) {
            return None;
        }
        let since = *self.missing_since.get_or_insert(now);
        let past = key.is_some_and(|k| self.all_past(k, now));
        if !low && !past && now.saturating_duration_since(since) < self.wait {
            return None;
        }
        // A source that lines up and is past the missing unit: continue there (a gap).
        let mut skip: Option<(usize, usize, u64)> = None;
        for (i, m) in self.members.iter().enumerate() {
            if m.alignment == Alignment::Unaligned {
                continue;
            }
            for (pos, u) in m.queue.iter().enumerate() {
                let Some(k) = u.key else { continue };
                if key.is_none_or(|key| after(k, key))
                    && skip.is_none_or(|(_, _, best)| key_diff(k, best) < 0)
                {
                    skip = Some((i, pos, k));
                }
            }
        }
        if let Some((i, pos, k)) = skip {
            self.counters.gaps += 1;
            let unit = self.take(i, pos, k);
            return Some(Decided { unit, jump: true });
        }
        // Hot standby: the source on air has nothing; take the oldest unit elsewhere.
        let last = self.last_source;
        let other = self
            .members
            .iter()
            .enumerate()
            .filter(|(i, m)| *i != last && !m.queue.is_empty())
            .min_by_key(|(_, m)| m.queue.front().map(|u| u.arrived))
            .map(|(i, _)| i)
            .or_else(|| (!self.members[last].queue.is_empty()).then_some(last))?;
        let m = &mut self.members[other];
        // Prefer starting at a keyframe.
        if let Some(pos) = m.queue.iter().position(|u| u.key.is_some()) {
            m.queue.drain(..pos);
        }
        let unit = m.queue.pop_front()?;
        if other == last {
            self.counters.gaps += 1;
        } else {
            self.counters.standby_switches += 1;
        }
        Some(Decided { unit, jump: true })
    }
}
