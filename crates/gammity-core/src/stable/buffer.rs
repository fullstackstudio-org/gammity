//! The delay buffer: holds units and plays them out behind live, paced by the source clock.
//!
//! Units are laid out on a *buffer timeline*: each one starts where the previous one ended,
//! and its packets keep the spacing of their source times. Playout maps that timeline to the
//! wall clock with one anchor, so packets leave at the rate of the source's PCR and not in the
//! bursts in which they arrived (a downloaded HLS segment, a reconnect that delivers a backlog).
//!
//! States:
//!
//! - *filling*: nothing is played until the buffer holds `delay` of media;
//! - *playing*: packets are released when their time comes;
//! - *holding*: the buffer ran dry (an underrun). Nothing is played until it holds `resume`
//!   (half the delay) again; then playout continues with a new anchor. The media itself stays
//!   continuous: a stall shows up as a pause, not as lost content.
//!
//! Catch-up: the buffer never plays faster than the source clock. After an outage the extra
//! delay is kept (nothing visible to decoders) until the buffer holds more than `max_delay` or
//! more than `max_bytes`; then whole units (GOPs) that were not started yet are dropped from
//! the front until it is back at `delay`, and the unit after the drop is marked as a jump.
//!
//! Memory: at most `max_bytes` (the stable mode's `max_delay_s` times its bit-rate cap) plus
//! the unit being played.

use std::collections::VecDeque;
use std::time::Duration;

use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::time::Instant;

use super::cutter::{CLOCK_HZ, Unit};

/// A late wake-up by more than this re-anchors the clock instead of bursting.
const MAX_LAG: Duration = Duration::from_millis(250);
/// A unit is never laid out longer than this (a broken clock).
const MAX_UNIT_SPAN: u64 = 12 * CLOCK_HZ;

/// Where a run of played packets starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Boundary {
    /// The run starts a unit from another source than the unit before.
    pub switch: bool,
    /// The run starts a unit that does not continue the one before (content was skipped,
    /// or the source clock jumped).
    pub jump: bool,
}

/// Playout state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Waiting for `delay` of media.
    Filling,
    /// Playing: the packet at buffer time `at` is due at `anchor`.
    Playing {
        /// Wall time of `at`.
        anchor: Instant,
        /// Buffer time of `anchor`.
        at: u64,
    },
    /// Ran dry at `since`; waiting for `resume` of media.
    Holding {
        /// When the buffer ran dry.
        since: Instant,
    },
}

#[derive(Debug)]
struct Queued {
    unit: Unit,
    /// Buffer time of the first packet.
    start: u64,
    /// Packets played so far.
    pos: usize,
    /// The unit does not continue the unit before it.
    jump: bool,
}

impl Queued {
    fn time_of(&self, k: usize) -> u64 {
        let first = self.unit.times.first().copied().unwrap_or(0);
        self.start
            + self
                .unit
                .times
                .get(k)
                .map_or(0, |t| t.saturating_sub(first))
                .min(MAX_UNIT_SPAN)
    }

    fn span(&self) -> u64 {
        self.unit.duration().min(MAX_UNIT_SPAN)
    }
}

/// Counters of a buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BufferCounters {
    /// Times the buffer ran dry while playing.
    pub underruns: u64,
    /// Total time spent holding after an underrun.
    pub stalled: Duration,
    /// Times the buffer skipped forward to the target delay.
    pub skips: u64,
    /// Media dropped by those skips (27 MHz ticks).
    pub skipped_ticks: u64,
}

/// See the module documentation.
#[derive(Debug)]
pub struct DelayBuffer {
    delay: u64,
    resume: u64,
    max_delay: u64,
    max_bytes: usize,
    units: VecDeque<Queued>,
    /// Buffer time where the next unit starts.
    cursor: u64,
    bytes: usize,
    state: State,
    /// Source of the last unit that started playing.
    last_source: Option<usize>,
    /// The next pushed unit follows a skip.
    jump_next: bool,
    counters: BufferCounters,
}

impl DelayBuffer {
    /// A buffer that plays `delay` behind its input, skips forward when it holds more than
    /// `max_delay`, and holds at most `max_bytes` (beyond the unit being played).
    #[must_use]
    pub fn new(delay: Duration, max_delay: Duration, max_bytes: usize) -> Self {
        let delay = ticks(delay);
        Self {
            delay,
            resume: (delay / 2).max(1),
            max_delay: ticks(max_delay).max(delay + 1),
            max_bytes: max_bytes.max(1),
            units: VecDeque::new(),
            cursor: 0,
            bytes: 0,
            state: State::Filling,
            last_source: None,
            jump_next: false,
            counters: BufferCounters::default(),
        }
    }

    /// The playout state.
    #[must_use]
    pub fn state(&self) -> State {
        self.state
    }

    /// Counters since the buffer was made.
    #[must_use]
    pub fn counters(&self) -> BufferCounters {
        self.counters
    }

    /// Source of the unit that started playing last.
    #[must_use]
    pub fn last_source(&self) -> Option<usize> {
        self.last_source
    }

    /// Bytes held.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Media held ahead of playout.
    #[must_use]
    pub fn fill(&self) -> Duration {
        from_ticks(self.fill_ticks())
    }

    fn head_time(&self) -> u64 {
        self.units.front().map_or(self.cursor, |q| q.time_of(q.pos))
    }

    fn fill_ticks(&self) -> u64 {
        self.cursor.saturating_sub(self.head_time())
    }

    /// Adds a unit; `jump` tells that it does not continue the unit pushed before.
    pub fn push(&mut self, unit: Unit, jump: bool) {
        if unit.data.is_empty() {
            return;
        }
        let jump = jump || unit.jump || std::mem::take(&mut self.jump_next);
        let q = Queued {
            start: self.cursor,
            pos: 0,
            jump,
            unit,
        };
        self.cursor += q.span();
        self.bytes += q.unit.data.len();
        self.units.push_back(q);
        self.trim();
    }

    /// Drops whole units that were not started yet while the buffer is over its limits.
    fn trim(&mut self) {
        if self.fill_ticks() <= self.max_delay && self.bytes <= self.max_bytes {
            return;
        }
        // The unit being played stays; units after it may go.
        let first_droppable = usize::from(self.units.front().is_some_and(|q| q.pos > 0));
        let mut dropped_ticks = 0;
        // Down to the target, then on to the next unit start (a keyframe).
        while self.units.len() > first_droppable + 1
            && (self.fill_ticks() > self.delay
                || self.bytes > self.max_bytes
                || (dropped_ticks > 0
                    && !self
                        .units
                        .get(first_droppable)
                        .is_some_and(|q| q.unit.unit_start)))
        {
            let Some(q) = self.units.remove(first_droppable) else {
                break;
            };
            self.bytes -= q.unit.data.len();
            let span = q.span();
            dropped_ticks += span;
            // Close the hole: everything after the dropped unit moves up.
            for later in self.units.iter_mut().skip(first_droppable) {
                later.start -= span;
            }
            // A dropped head was not started: the new head takes its place on the timeline,
            // so the anchor stays valid and playout continues without a pause.
            self.cursor -= span;
        }
        if dropped_ticks > 0 {
            self.counters.skips += 1;
            self.counters.skipped_ticks += dropped_ticks;
            match self.units.get_mut(first_droppable) {
                Some(next) => next.jump = true,
                None => self.jump_next = true,
            }
        }
    }

    /// Wall time at which the next packet is due, while playing.
    #[must_use]
    pub fn next_due(&self) -> Option<Instant> {
        let State::Playing { anchor, at } = self.state else {
            return None;
        };
        let q = self.units.front()?;
        Some(due(anchor, at, q.time_of(q.pos)))
    }

    /// Plays every packet that is due at `now`: `emit` gets runs of packets of one unit, with
    /// the boundary when a run starts a unit.
    pub fn play(&mut self, now: Instant, mut emit: impl FnMut(Boundary, &[u8])) {
        match self.state {
            State::Filling => {
                if self.fill_ticks() < self.delay || self.units.is_empty() {
                    return;
                }
                self.state = State::Playing {
                    anchor: now,
                    at: self.head_time(),
                };
            }
            State::Holding { since } => {
                if self.fill_ticks() < self.resume || self.units.is_empty() {
                    return;
                }
                self.counters.stalled += now.saturating_duration_since(since);
                self.state = State::Playing {
                    anchor: now,
                    at: self.head_time(),
                };
            }
            State::Playing { .. } => {}
        }
        let State::Playing { mut anchor, at } = self.state else {
            return;
        };
        // Woken far too late (a busy machine): move the clock instead of bursting.
        if let Some(first_due) = self.next_due()
            && now > first_due + MAX_LAG
        {
            anchor += now - first_due;
            self.state = State::Playing { anchor, at };
        }
        loop {
            let Some(q) = self.units.front_mut() else {
                self.counters.underruns += 1;
                self.state = State::Holding { since: now };
                return;
            };
            let total = q.unit.packets();
            let from = q.pos;
            let mut to = from;
            while to < total && due(anchor, at, q.time_of(to)) <= now {
                to += 1;
            }
            if to > from {
                let boundary = if from == 0 {
                    Boundary {
                        switch: self.last_source.is_some_and(|s| s != q.unit.source),
                        jump: q.jump,
                    }
                } else {
                    Boundary::default()
                };
                if from == 0 {
                    self.last_source = Some(q.unit.source);
                }
                emit(
                    boundary,
                    &q.unit.data[from * TS_PACKET_SIZE..to * TS_PACKET_SIZE],
                );
                q.pos = to;
            }
            if q.pos < total {
                return;
            }
            if let Some(done) = self.units.pop_front() {
                self.bytes -= done.unit.data.len();
            }
        }
    }
}

fn due(anchor: Instant, at: u64, time: u64) -> Instant {
    anchor + from_ticks(time.saturating_sub(at))
}

/// Duration to 27 MHz ticks.
#[must_use]
pub fn ticks(d: Duration) -> u64 {
    u64::try_from(d.as_nanos() * u128::from(CLOCK_HZ) / 1_000_000_000).unwrap_or(u64::MAX)
}

/// 27 MHz ticks to a duration.
#[must_use]
pub fn from_ticks(t: u64) -> Duration {
    Duration::from_nanos(
        u64::try_from(u128::from(t) * 1_000_000_000 / u128::from(CLOCK_HZ)).unwrap_or(u64::MAX),
    )
}
