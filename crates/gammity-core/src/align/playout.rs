//! The playout buffer: plays the single program of a stream on a content schedule.
//!
//! The buffer cuts what the stream task publishes into GOPs with the stable-mode
//! [`Cutter`] (streaming mode, so a GOP is placed as soon as its keyframe arrived) and gives
//! every GOP a moment of sending by its **content**: the source PTS of its keyframe.
//!
//! # The mapping and the target
//!
//! Playout follows a *mapping* `M`: an affine function from content time to the local clock
//! (an anchor and a rate). At the start of every GOP (and only there) the buffer compares `M`
//! with the *target* of that GOP:
//!
//! - **without a schedule**: the live edge plus the floor (a fixed delay);
//! - **with a [`Schedule`]**: the moment the plan names, kept inside the *window* of this
//!   server: at least the floor and at most the maximum after the live edge (and at most what
//!   the byte cap leaves room for). A plan below the window makes the server `behind` (it
//!   plays with its floor), above it `ahead` (it holds its maximum and never more);
//! - **after a jump of the source timeline** away from the plan: the GOP is laid end to end
//!   after the content before it, as stable mode does, and the server is `different_source`
//!   until a schedule of a new generation comes, or until the source is back on the planned
//!   timeline (content past where it left it, with a plan time inside the window plus one
//!   step: a backup on another timeline gave way to the primary again).
//!
//! A difference of more than half the tolerance is corrected by a **step** at that keyframe:
//! the mapping is re-anchored on the target (a wait, or a skip of the content that would now
//! be due before the content in front of it). A smaller one is corrected by the **servo**: the
//! rate of `M` follows the target rate plus a correction of at most `slew_ppm`. The servo also
//! keeps a long-running buffer from creeping empty or full against the source clock.
//!
//! # Layout by content
//!
//! A GOP goes where its content belongs, not behind the GOP before it:
//!
//! - content that is missing (an outage of the input) leaves a gap of its own length;
//! - a GOP whose content was queued or played already is dropped (a switch to an input that
//!   lags behind does not repeat content);
//! - a GOP whose moment lies before the end of the content in front of it is dropped (the
//!   skipped stretch of a drop step);
//! - a GOP that arrives after its moment is dropped while the server follows a plan (until
//!   the plan is met again, or for [`LATE_PERSIST_NS`], after which the live edge is taken to
//!   have moved); without a plan, or when the plan cannot be followed anyway, the live edge
//!   moves at once and the output waits.
//!
//! The *live edge* is the low envelope over 10 s of arrival minus content time
//! ([`Envelope`]): when this server receives content, without the bursts of its input.
//!
//! # Output
//!
//! [`Continuity`] keeps continuity counters, PCR, PTS and DTS continuous over every drop,
//! gap and step: a GOP whose output timestamps do not advance like its moment of sending is
//! played with a jump boundary, so the timestamps fold there. Memory stays within
//! `max_bytes` (the maximum delay times the bit-rate cap): beyond it the oldest GOPs that were
//! not started yet are dropped at a keyframe.
//!
//! # Holding back at the start
//!
//! A buffer that starts without a plan (a restart of the server, a stream turned on) would
//! play with its floor and step onto the plan when it comes: its first keyframes are off the
//! group by the difference, then a wait or a skip follows. With a start hold
//! ([`PlayoutSettings::with_start_hold`]) it sends nothing until the plan comes, at most for
//! the hold after the first GOP arrived, and keeps queuing meanwhile. A plan in time moves the
//! whole queue onto it (content already overdue on the plan is skipped), so the first keyframe
//! that goes out is on the plan. Without a plan in time it plays with its floor (what became
//! overdue meanwhile is skipped) and steps onto a later plan as before.
//!
//! Content time is the source PTS of the keyframe: the output PTS the cutter sees minus the
//! offset the timeline stage added (the caller's `source_offset`). Within a GOP the packets
//! keep the spacing of their PCR. PTS arithmetic is 33-bit, so the wrap is invisible.
//!
//! # Without a clear video stream
//!
//! Radio and channels passed on scrambled have no picture to key on: the cutter is then clock
//! keyed and cuts on a grid of the PCR (the first PCR packet at or after every half second of
//! PCR time). Everything above holds with "GOP" read as "grid unit": its content time is the
//! source PCR base of its first packet (the output PCR minus the PCR offset of the timeline
//! stage), steps happen at grid packets, and the samples are [`SampleKind::Pcr`] samples of
//! those packets. A change between the two kinds (the scrambling of a channel turned on or
//! off) is a jump of the timeline. Only a source with neither a clear video stream nor a PCR
//! is `unsupported`.

use std::collections::VecDeque;
use std::time::Duration;

use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::time::Instant;

use super::budget::{AlignBudget, Lease};
use super::facts::{AlignReason, AlignState, Facts, LiveEdge, PlayoutCounters, Sample, SampleKind};
use super::sample::{Digest, Envelope, packet_digest};
use super::schedule::{NS_PER_S, PTS_WRAP, Schedule, pts_add, pts_diff, stretch};
use crate::stable::buffer::Boundary;
use crate::stable::continuity::Continuity;
use crate::stable::cutter::{CLOCK_HZ, Cutter, Unit};

/// The smallest floor: what the buffer needs to place a GOP before it is due.
pub const MIN_FLOOR: Duration = Duration::from_millis(300);
/// Content (and moments) closer than this to the end of the content in front count as
/// continuing it; further back, a GOP overlaps; further on, it leaves a gap.
const CONTIG_TOL_NS: i128 = 100_000_000;
/// A GOP whose output timestamps advance more than this differently from its moment of
/// sending is played with a jump boundary.
const JUMP_TOL_NS: i128 = 100_000_000;
/// A change of the arrival offset by more than this is a jump of the source timeline (another
/// encoder, a restart): at least ten minutes, or the maximum plus a minute.
const FAR_MIN_NS: i128 = 600 * NS_PER_S;
/// The servo corrects an error over about this long (60 s), within `slew_ppm`.
const SERVO_HORIZON_NS: i128 = 60 * NS_PER_S;
/// GOPs that keep arriving after their moment for this long (3 s) move the live edge.
pub const LATE_PERSIST_NS: i128 = 3 * NS_PER_S;
/// The smallest step: below it the servo corrects.
const MIN_STEP_NS: i128 = 20_000_000;
/// While the target is the maximum, it is held this far inside it (so the servo never
/// crosses it).
const MAX_MARGIN_NS: i128 = 50_000_000;
/// The cutter hands a packet out one PCR interval after it arrived (at most 100 ms by the
/// standard): the window ends this much before the maximum, so no packet is held longer than
/// the maximum after it arrived.
const CUTTER_SLACK_NS: i128 = 100_000_000;
/// The one exception to "never above the maximum" (a product decision): at a source PCR/PTS
/// jump of more than a second (an input gap, a source restart) the cutter holds the last
/// packets before it until the PCR after it, and they may go out up to this much above the
/// maximum, so the buffer catches up in one step instead of dropping frames. Held longer
/// than the maximum plus this, they are dropped.
const JUMP_GRACE_NS: i128 = 1_000_000_000;
/// A piece is never laid out longer than this (a broken clock).
const MAX_PIECE_TICKS: u64 = 12 * CLOCK_HZ;
/// A GOP start is held for its keyframe packet up to this many packets.
const MAX_HELD_PACKETS: usize = 64;
/// Samples kept for the facts.
const SAMPLES: usize = 6;
/// During an output gap the last PAT and PMT go out again this often (and only when nothing
/// went out for this long and the next packet is further away than this).
const PSI_REPEAT_NS: i128 = 400_000_000;
/// Packets of one PSI section kept for repeating.
const PSI_PACKETS: usize = 8;
/// Keyframes remembered to recognise the overlap of an input that lags.
const RECENT_KEYS: usize = 512;

/// Size of the PCR space (27 MHz ticks): 2^33 * 300.
const PCR_WRAP: u64 = PTS_WRAP * 300;

/// The output timestamp a GOP (or grid unit) starts at, for the `source_offset` of
/// [`Playout::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutKey {
    /// The output PTS (90 kHz) of a keyframe; the offset asked for is in 90 kHz ticks.
    Pts(u64),
    /// The output PCR (27 MHz) of a grid packet; the offset asked for is in 27 MHz ticks.
    Pcr(u64),
}

/// Settings of a playout buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayoutSettings {
    /// The smallest delay after the live edge (at least [`MIN_FLOOR`]).
    pub floor: Duration,
    /// The largest delay after the live edge; never exceeded.
    pub max: Duration,
    /// Memory bound of the buffer (beyond the GOP being played).
    pub max_bytes: usize,
    /// Within this of the plan the buffer counts as aligned; steps correct more than half of
    /// it.
    pub tolerance: Duration,
    /// Largest rate correction of the servo, in parts per million.
    pub slew_ppm: u32,
    /// A buffer that starts without a plan sends nothing for up to this long after its first
    /// GOP arrived, waiting for the plan (zero: it plays with its floor at once).
    pub start_hold: Duration,
}

impl PlayoutSettings {
    /// Settings from the configured values: `max_bitrate_bps` bounds the memory to `max`
    /// times that rate. The floor is at least [`MIN_FLOOR`] and the maximum at least the floor.
    #[must_use]
    pub fn new(
        floor: Duration,
        max: Duration,
        max_bitrate_bps: u64,
        tolerance: Duration,
        slew_ppm: u32,
    ) -> Self {
        let floor = floor.max(MIN_FLOOR);
        let max = max.max(floor);
        let max_bytes = u128::from(max_bitrate_bps / 8) * max.as_millis() / 1000;
        Self {
            floor,
            max,
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX).max(1),
            tolerance,
            slew_ppm,
            start_hold: Duration::ZERO,
        }
    }

    /// The same settings with a start hold (see the module documentation).
    #[must_use]
    pub fn with_start_hold(mut self, hold: Duration) -> Self {
        self.start_hold = hold;
        self
    }

    fn floor_ns(&self) -> i128 {
        self.floor.max(MIN_FLOOR).as_nanos() as i128
    }

    fn max_ns(&self) -> i128 {
        (self.max.as_nanos() as i128).max(self.floor_ns())
    }

    fn step_ns(&self) -> i128 {
        (self.tolerance.as_nanos() as i128 / 2).max(MIN_STEP_NS)
    }

    fn far_ns(&self) -> i128 {
        FAR_MIN_NS.max(self.max_ns() + 60 * NS_PER_S)
    }
}

/// 27 MHz ticks to nanoseconds.
fn ticks_ns(t: i64) -> i128 {
    i128::from(t) * 1000 / 27
}

/// Nanoseconds to 27 MHz ticks.
fn ns_ticks(ns: i128) -> i64 {
    i64::try_from(ns * 27 / 1000).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX })
}

/// Index of the first packet of `data` that starts a PES on `pid`.
fn first_pes_start(data: &[u8], pid: u16) -> Option<usize> {
    data.as_chunks::<TS_PACKET_SIZE>().0.iter().position(|p| {
        let t = gammity_ts::TsPacket::new(p);
        t.pid() == pid && t.pusi()
    })
}

/// Appends the piece `next` to `unit` (the same GOP); it arrived when `next` did.
fn append(unit: &mut Unit, next: &Unit) {
    let base = unit.packets();
    unit.data.extend_from_slice(&next.data);
    unit.times.extend_from_slice(&next.times);
    unit.jumps.extend(next.jumps.iter().map(|j| j + base));
    unit.end = next.end;
    unit.clean &= next.clean;
    unit.arrived = next.arrived;
}

/// Cuts `unit` before packet `at`: the end of the data is the time of that packet.
fn truncate(unit: &mut Unit, at: usize) {
    if let Some(&end) = unit.times.get(at) {
        unit.end = end;
    }
    unit.data.truncate(at * TS_PACKET_SIZE);
    unit.times.truncate(at);
    unit.jumps.retain(|&j| j < at);
}

/// The last PAT and PMT that went out, for repeating them during an output gap.
#[derive(Debug, Default)]
struct Psi {
    /// Packets of the last PAT section.
    pat: Vec<u8>,
    /// Packets of the last PMT section.
    pmt: Vec<u8>,
    /// When the last packet (or repeat) went out (ns since the epoch).
    last_out: Option<i128>,
}

impl Psi {
    /// Keeps the PAT and PMT packets of a run that went out.
    fn observe(&mut self, run: &[u8], pmt_pid: Option<u16>) {
        for packet in run.as_chunks::<TS_PACKET_SIZE>().0 {
            let t = gammity_ts::TsPacket::new(packet);
            let pid = t.pid();
            let keep = if pid == 0 {
                &mut self.pat
            } else if Some(pid) == pmt_pid {
                &mut self.pmt
            } else {
                continue;
            };
            if t.pusi() {
                keep.clear();
            }
            if keep.len() < PSI_PACKETS * TS_PACKET_SIZE {
                keep.extend_from_slice(packet);
            }
        }
    }
}

/// The affine map from content time to the local clock that playout follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mapping {
    /// Content time (27 MHz, unwrapped) of the anchor.
    content: i64,
    /// Its moment (ns since the buffer's epoch).
    at: i128,
    /// Rate correction (parts per billion).
    rate_ppb: i64,
}

impl Mapping {
    fn time(&self, content: i64) -> i128 {
        self.at + stretch(ticks_ns(content - self.content), self.rate_ppb)
    }
}

/// The end of the content queued last (where the next content continues it).
#[derive(Debug, Clone, Copy)]
struct Tail {
    /// Content time after it (27 MHz, unwrapped).
    content_end: i64,
    /// Content time of the keyframe queued last (`i64::MIN` after a timeline jump).
    key: i64,
    /// Output PTS after it (33-bit).
    out_end: u64,
    /// Its moment of sending (ns since the epoch).
    due_end: i128,
    rate_ppb: i64,
}

/// A piece of a GOP waiting to be played.
#[derive(Debug)]
struct Piece {
    data: Vec<u8>,
    times: Vec<u64>,
    /// Packets where the source does not continue (from the cutter).
    jumps: Vec<usize>,
    /// Moment of the first packet (ns since the epoch).
    due: i128,
    rate_ppb: i64,
    /// Packets played so far.
    pos: usize,
    /// The piece does not continue the one played before it.
    jump: bool,
    /// The piece starts a GOP (where it may be dropped).
    unit_start: bool,
    /// Its length on the source clock (27 MHz).
    span: u64,
}

impl Piece {
    fn packets(&self) -> usize {
        self.data.len() / TS_PACKET_SIZE
    }

    fn due_of(&self, k: usize) -> i128 {
        let first = self.times.first().copied().unwrap_or(0);
        let rel = self
            .times
            .get(k)
            .map_or(0, |t| t.saturating_sub(first))
            .min(MAX_PIECE_TICKS);
        self.due + stretch(ticks_ns(rel as i64), self.rate_ppb)
    }

    fn jump_in(&self, from: usize, to: usize) -> Option<usize> {
        self.jumps.iter().copied().find(|&j| j > from && j < to)
    }

    fn jump_at(&self, from: usize) -> bool {
        (from == 0 && self.jump) || self.jumps.contains(&from)
    }
}

/// The last evaluation of the target, at a GOP start (for the facts).
#[derive(Debug, Clone, Copy)]
struct Eval {
    state: AlignState,
    reason: Option<AlignReason>,
    reason_ns: Option<i128>,
    /// Moment of the GOP minus its live-edge arrival.
    delay_ns: i128,
    /// Target minus live-edge arrival.
    target_ns: i128,
    /// Moment minus plan, with a plan.
    error_ns: Option<i128>,
    /// Source PTS and live-edge arrival of the GOP.
    src: u64,
    edge: i128,
}

/// What the target says for one GOP.
#[derive(Debug, Clone, Copy)]
struct Target {
    /// Moment (ns since the epoch).
    at: i128,
    rate_ppb: i64,
    /// The plan's own moment, when there is a plan the content is on.
    plan: Option<i128>,
    state: AlignState,
    reason: Option<AlignReason>,
    reason_ns: Option<i128>,
    /// End of the window of the GOP.
    hi: i128,
}

/// The start hold of a buffer (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// No GOP placed yet.
    Ready,
    /// Nothing goes out before the plan comes, or until this moment (ns since the epoch).
    Until(i128),
    /// Over (or never needed): the buffer plays.
    Done,
}

/// See the module documentation.
#[derive(Debug)]
pub struct Playout {
    settings: PlayoutSettings,
    epoch: Instant,
    cutter: Cutter,
    scratch: Vec<Unit>,
    queue: VecDeque<Piece>,
    bytes: usize,
    continuity: Continuity,
    /// The cutter's SCTE-35 PIDs the continuity stage knows of.
    scte35_version: u64,
    /// The last PAT and PMT that went out (repeated during output gaps).
    psi: Psi,
    schedule: Option<Schedule>,
    /// The source timeline jumped away from the plan of this generation, leaving it at this
    /// source PTS (`None`: nothing was queued).
    off_plan: Option<Option<u64>>,
    map: Option<Mapping>,
    tail: Option<Tail>,
    /// The GOP being received was dropped: its other pieces go too.
    dropping: bool,
    env: Envelope,
    /// The input on air ([`Playout::set_input`]).
    input: Option<String>,
    /// The inputs whose lag the window allows for ([`Playout::set_covered`]).
    covered: Vec<String>,
    /// Per covered input: the low envelope of `arrival - content` while it was on air (its
    /// live edge, on the content timeline of the stream).
    lags: Vec<(String, Envelope)>,
    /// Since when GOPs arrive after their moment (while following a plan).
    late_since: Option<i128>,
    /// Since when (arrival) GOP starts fall on content that was queued already.
    overlap_since: Option<i128>,
    /// The cutter saw the source jump (a PCR jump or a marked discontinuity) since the last
    /// GOP start.
    jump_seen: bool,
    /// Index (in the cutter's count) of the next piece the cutter hands out.
    handed: u64,
    /// The first packet of another input ([`Playout::input_switched`]), until its first GOP
    /// start was placed.
    switch_from: Option<u64>,
    /// Source PTS of the last GOP starts (a switch to an input that lags lands on one of
    /// them).
    recent_keys: VecDeque<u64>,
    digest: Option<(Digest, u64, i128)>,
    /// The kind of the last GOP start (a change is a jump of the timeline).
    kind: Option<SampleKind>,
    /// The kind of content the planned timeline was left on (only that kind can be back on
    /// it).
    off_kind: Option<SampleKind>,
    /// A GOP start waiting for the piece with its keyframe packet.
    held: Option<(Unit, u64)>,
    samples: VecDeque<Sample>,
    eval: Option<Eval>,
    /// Content time and bytes received at the last GOP start (bit-rate estimate).
    rate_mark: Option<(i64, usize)>,
    received: usize,
    /// Smoothed bytes per second of content.
    byte_rate: Option<u64>,
    counters: PlayoutCounters,
    hold: Hold,
    /// The hold ended: what is overdue goes before the next packet is played.
    catch_up: bool,
    /// The share of the server's memory budget, if there is one.
    lease: Option<Lease>,
    /// Set while the budget is spent: the plan waits here and the buffer plays with its floor.
    parked: Option<Parked>,
}

/// The plan of a buffer that plays with its floor because the memory budget is spent.
#[derive(Debug)]
struct Parked {
    schedule: Option<Schedule>,
    /// Bytes the buffer would need to follow the plan (it comes back when that much is free).
    need: usize,
}

impl Playout {
    /// An empty buffer.
    #[must_use]
    pub fn new(settings: PlayoutSettings, now: Instant) -> Self {
        Self {
            settings,
            epoch: now,
            cutter: Cutter::new(0)
                .streaming()
                .with_cap((settings.max_bytes / 4).clamp(1 << 20, 32 << 20)),
            scratch: Vec::new(),
            queue: VecDeque::new(),
            bytes: 0,
            continuity: Continuity::new(),
            scte35_version: 0,
            psi: Psi::default(),
            schedule: None,
            off_plan: None,
            map: None,
            tail: None,
            dropping: false,
            env: Envelope::default(),
            input: None,
            covered: Vec::new(),
            lags: Vec::new(),
            late_since: None,
            overlap_since: None,
            jump_seen: false,
            handed: 0,
            switch_from: None,
            recent_keys: VecDeque::with_capacity(RECENT_KEYS),
            digest: None,
            kind: None,
            off_kind: None,
            held: None,
            samples: VecDeque::with_capacity(SAMPLES),
            eval: None,
            rate_mark: None,
            received: 0,
            byte_rate: None,
            counters: PlayoutCounters::default(),
            lease: None,
            parked: None,
            hold: Hold::Ready,
            catch_up: false,
        }
    }

    /// The settings in force.
    #[must_use]
    pub fn settings(&self) -> PlayoutSettings {
        self.settings
    }

    /// New settings; they apply from the next GOP on (a step when the window moved).
    pub fn set_settings(&mut self, settings: PlayoutSettings) {
        self.settings = settings;
        if settings.start_hold.is_zero() && matches!(self.hold, Hold::Until(_)) {
            // Nothing to wait for any more (alone in the set now): the floor.
            self.hold = Hold::Done;
            self.catch_up = true;
        }
    }

    /// The schedule in force (`None`: play with the floor).
    #[must_use]
    pub fn schedule(&self) -> Option<&Schedule> {
        self.schedule
            .as_ref()
            .or_else(|| self.parked.as_ref().and_then(|p| p.schedule.as_ref()))
    }

    /// A new plan (or none). It applies from the next GOP on; a plan of another generation
    /// ends the `different_source` state of a timeline jump.
    pub fn set_schedule(&mut self, schedule: Option<Schedule>) {
        if let Some(parked) = self.parked.as_mut() {
            parked.schedule = schedule;
            return;
        }
        let generation = schedule.as_ref().map(|s| s.generation);
        if self.schedule.as_ref().map(|s| s.generation) != generation {
            self.off_plan = None;
            tracing::debug!(?generation, "align: new plan");
        }
        self.schedule = schedule;
        if self.schedule.is_some() && matches!(self.hold, Hold::Until(_)) {
            self.release_onto_plan();
        }
    }

    /// The plan came while the start hold keeps the output back: the queue moves onto it as a
    /// whole (it was laid out on the floor), and what is overdue on it goes before the next
    /// packet is played.
    fn release_onto_plan(&mut self) {
        self.hold = Hold::Done;
        self.catch_up = true;
        let (Some(e), Some(m)) = (self.eval, self.map) else {
            return;
        };
        let content = self.unwrap(e.src);
        let target = self.target(content, e.src);
        let shift = target.at - m.time(content);
        for p in &mut self.queue {
            p.due += shift;
        }
        if let Some(t) = &mut self.tail {
            t.due_end += shift;
        }
        self.map = Some(Mapping {
            at: m.at + shift,
            rate_ppb: target.rate_ppb,
            ..m
        });
        tracing::debug!(
            shift_ms = shift as f64 / 1e6,
            queued = self.queue.len(),
            "align: start hold released onto the plan"
        );
    }

    /// The packets pushed from now on come from another input (or a new run of the stream
    /// task): when its first GOP goes back to content that was queued already and lands on a
    /// keyframe seen before, it is the overlap of an input that lags (dropped), not a jump of
    /// the source timeline.
    pub fn input_switched(&mut self) {
        self.switch_from = Some(self.cutter.next_index());
    }

    /// The input on air from now on (its id): what arrives is measured as that input's live
    /// edge, for the inputs whose lag is covered.
    pub fn set_input(&mut self, input: Option<&str>) {
        if self.input.as_deref() != input {
            self.input = input.map(str::to_owned);
        }
    }

    /// The inputs whose lag the window allows for (`cover_backups`; empty: none): the floor
    /// grows by how much the latest of them lags behind the live edge, so a switch to it can
    /// join the content without a gap. An input's lag is known once it was on air.
    pub fn set_covered(&mut self, inputs: &[String]) {
        if self.covered != inputs {
            self.covered = inputs.to_vec();
            self.lags.retain(|(i, _)| inputs.contains(i));
        }
    }

    /// How much later than the live edge the latest covered input delivers the content
    /// (never more than the window allows).
    fn cover_ns(&self) -> i128 {
        let Some(edge) = self.env.min() else {
            return 0;
        };
        let lag = self
            .lags
            .iter()
            .filter_map(|(_, e)| e.min())
            .map(|l| l - edge)
            .max()
            .unwrap_or(0);
        let room = (self.settings.max_ns() - CUTTER_SLACK_NS - self.settings.floor_ns()).max(0);
        lag.clamp(0, room)
    }

    /// Notes the live edge `o` of the input on air at `arrival` (`reset`: it moved).
    fn note_lag(&mut self, arrival: i128, o: i128, reset: bool) {
        let Some(input) = self
            .input
            .as_deref()
            .filter(|i| self.covered.iter().any(|c| c == i))
        else {
            return;
        };
        let k = match self.lags.iter().position(|(i, _)| i == input) {
            Some(k) => k,
            None => {
                self.lags.push((input.to_owned(), Envelope::default()));
                self.lags.len() - 1
            }
        };
        let env = &mut self.lags[k].1;
        if reset {
            env.reset(arrival, o);
        } else {
            env.push(arrival, o);
        }
    }

    /// Counts the bytes this buffer holds against `budget` (`None`: no cap). A buffer that
    /// cannot grow within the budget plays with its floor ([`AlignState::NoMemory`]).
    pub fn set_budget(&mut self, budget: Option<&AlignBudget>) {
        if self
            .lease
            .as_ref()
            .map(|l| budget.is_some_and(|b| l.is_of(b)))
            == Some(true)
        {
            return;
        }
        self.unpark();
        self.lease = budget.map(|b| {
            let mut lease = b.lease();
            lease.set(self.bytes);
            lease
        });
    }

    /// Whether the buffer plays with its floor for lack of memory.
    #[must_use]
    pub fn no_memory(&self) -> bool {
        self.parked.is_some()
    }

    /// The plan comes back.
    fn unpark(&mut self) {
        if let Some(parked) = self.parked.take() {
            self.schedule = parked.schedule;
            self.off_plan = None;
        }
    }

    /// What the buffer needs to hold to play with its floor (the floor, half again for the
    /// GOP being played and one more second): that much is always granted.
    fn floor_bytes(&self) -> usize {
        let floor_ms = self.settings.floor.as_millis()
            + u128::try_from(self.cover_ns() / 1_000_000).unwrap_or(0);
        let ms = floor_ms * 3 / 2 + 1000;
        let bytes = match self.byte_rate {
            Some(rate) => u128::from(rate) * ms / 1000,
            None => self.settings.max_bytes as u128 * ms / self.settings.max.as_millis().max(1),
        };
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }

    /// Reports the bytes held to the budget: a buffer that cannot grow is parked (it plays
    /// with its floor), a parked one comes back when the room for its plan is free.
    fn account(&mut self) {
        let allowance = self.floor_bytes();
        let Some(lease) = self.lease.as_mut() else {
            return;
        };
        if let Some(parked) = &self.parked {
            lease.set(self.bytes);
            if lease.headroom() >= parked.need.saturating_add(parked.need / 4) {
                self.unpark();
            }
            return;
        }
        if lease.try_set(self.bytes, allowance) {
            return;
        }
        let wanted = self.eval.map_or(0, |e| {
            let rate = u128::from(self.byte_rate.unwrap_or(0));
            usize::try_from(rate * u128::try_from(e.target_ns.max(0)).unwrap_or(0) / 1_000_000_000)
                .unwrap_or(usize::MAX)
        });
        let need = self.bytes.max(wanted);
        lease.set(self.bytes);
        self.parked = Some(Parked {
            schedule: self.schedule.take(),
            need,
        });
        self.off_plan = None;
    }

    /// Bytes held.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Counters since the buffer was made.
    #[must_use]
    pub fn counters(&self) -> PlayoutCounters {
        self.counters
    }

    fn ns(&self, t: Instant) -> i128 {
        if t >= self.epoch {
            (t - self.epoch).as_nanos() as i128
        } else {
            -((self.epoch - t).as_nanos() as i128)
        }
    }

    fn instant(&self, ns: i128) -> Instant {
        let d = Duration::from_nanos(u64::try_from(ns.unsigned_abs()).unwrap_or(u64::MAX));
        if ns >= 0 {
            self.epoch + d
        } else {
            self.epoch.checked_sub(d).unwrap_or(self.epoch)
        }
    }

    /// Feeds packets the stream published at `now`. `source_offset` gives the offset (90 kHz)
    /// the timeline stage added to the output PTS it is called with (the PTS of a keyframe);
    /// it is called once per keyframe (or grid packet, with its output PCR; see [`OutKey`]),
    /// in stream order.
    pub fn push(
        &mut self,
        packets: &[u8],
        now: Instant,
        source_offset: &mut dyn FnMut(OutKey) -> i64,
    ) {
        self.received += packets.len();
        let mut units = std::mem::take(&mut self.scratch);
        self.cutter.push(packets, now, &mut units);
        if self.cutter.scte35_version() != self.scte35_version {
            self.scte35_version = self.cutter.scte35_version();
            self.continuity.set_scte35_pids(self.cutter.scte35_pids());
        }
        for unit in units.drain(..) {
            let start = self.handed;
            self.handed += unit.packets() as u64;
            self.push_piece(unit, start, source_offset);
        }
        self.scratch = units;
        self.trim_bytes();
        self.account();
    }

    /// Neither a clear video stream nor a PCR: nothing to sample.
    fn unsupported(&self) -> bool {
        self.cutter.clock_keyed() && !self.cutter.has_pcr()
    }

    /// Index of the packet a GOP start is timed by: the keyframe's PES start, or the grid
    /// packet (the first packet of a clock-keyed unit).
    fn key_index(&self, unit: &Unit) -> Option<usize> {
        if unit.clock_key {
            return Some(0);
        }
        first_pes_start(&unit.data, self.cutter.video_pid()?)
    }

    /// Takes a piece from the cutter. A GOP start is held until the piece with its keyframe
    /// packet came (the cutter may hand out the PAT and PMT in front of it one PCR interval
    /// earlier), so the keyframe packet is what gets its moment.
    fn push_piece(&mut self, unit: Unit, start: u64, source_offset: &mut dyn FnMut(OutKey) -> i64) {
        if unit.data.is_empty() {
            return;
        }
        let keyed = unit.unit_start && unit.key.is_some();
        let (unit, start) = match self.held.take() {
            Some((held, at)) if keyed => {
                self.push_start(held, at, source_offset);
                (unit, start)
            }
            Some((mut held, at)) => {
                append(&mut held, &unit);
                (held, at)
            }
            None => (unit, start),
        };
        if !(unit.unit_start && unit.key.is_some()) {
            self.jump_seen |= !unit.jumps.is_empty();
            self.push_continuation(unit);
            return;
        }
        let has_keyframe = unit.clock_key
            || match self.cutter.video_pid() {
                Some(pid) => first_pes_start(&unit.data, pid).is_some(),
                None => true,
            };
        if has_keyframe || unit.packets() > MAX_HELD_PACKETS {
            self.push_start(unit, start, source_offset);
        } else {
            self.held = Some((unit, start));
        }
    }

    /// A GOP start; `start` is the cutter's index of its first packet.
    fn push_start(&mut self, unit: Unit, start: u64, source_offset: &mut dyn FnMut(OutKey) -> i64) {
        let arrival = self.ns(unit.received);
        let Some(out_key) = unit.key else {
            return;
        };
        if self.stale(&unit) {
            return;
        }
        self.finish_sample();
        self.dropping = false;
        let kind = if unit.clock_key {
            SampleKind::Pcr
        } else {
            SampleKind::Keyframe
        };
        let src = match kind {
            SampleKind::Keyframe => pts_add(out_key, -source_offset(OutKey::Pts(out_key))),
            SampleKind::Pcr => {
                // The exact output PCR of the grid packet (the key is only its base).
                let out = unit
                    .data
                    .get(..TS_PACKET_SIZE)
                    .and_then(gammity_ts::TsPacket::from_slice)
                    .and_then(|p| p.pcr())
                    .map_or(out_key * 300, gammity_ts::Pcr::to_27mhz);
                let offset = source_offset(OutKey::Pcr(out));
                let src = (i128::from(out) - i128::from(offset)).rem_euclid(i128::from(PCR_WRAP));
                (src as u64 / 300) & (PTS_WRAP - 1)
            }
        };
        // Another kind of key is another timeline (the content times of the two kinds differ
        // by the decoder delay of the source).
        let previous = self.kind.replace(kind);
        let kind_changed = previous.is_some_and(|k| k != kind);
        let content = self.unwrap(src);
        self.measure_rate(content);
        let o = arrival - ticks_ns(content);
        let first = content - self.lead(&unit);
        // The source jumped at or before the keyframe (and not because of an input switch).
        let key_at = self.key_index(&unit).unwrap_or(0);
        let jumped = std::mem::take(&mut self.jump_seen) || unit.jumps.iter().any(|&j| j <= key_at);
        let switched = self.switch_from.is_some_and(|s| start + key_at as u64 >= s);
        if switched {
            self.switch_from = None;
        }
        let tol = ns_ticks(CONTIG_TOL_NS);
        // Content that goes back is the source's own timeline going back (a looping file, an
        // encoder restart), whatever the size of the step, unless an input switch explains
        // it: the first GOP of an input that lags lands on a keyframe seen before. Content
        // played already does not come again.
        let seen = self.recent_keys.contains(&src);
        let back = self.tail.is_some_and(|t| first < t.content_end - tol)
            && if switched { !seen } else { jumped };
        if self.recent_keys.len() == RECENT_KEYS {
            self.recent_keys.pop_front();
        }
        self.recent_keys.push_back(src);
        let far = self
            .env
            .min()
            .is_some_and(|edge| (o - edge).abs() > self.settings.far_ns());
        // A jump the cutter saw that takes the content further forward than the maximum (or
        // 30 s) is another timeline too, not a plan to wait for or skip towards.
        let forward = jumped
            && !switched
            && self
                .env
                .min()
                .is_some_and(|edge| edge - o > self.settings.max_ns().max(30 * NS_PER_S));
        if far || back || forward || kind_changed {
            self.timeline_jump(arrival, o, content, first, previous);
            self.note_lag(arrival, o, true);
        } else {
            self.env.push(arrival, o);
            self.note_lag(arrival, o, false);
        }
        let edge = ticks_ns(content) + self.env.min().unwrap_or(o);
        self.start_sample(&unit, kind, src, edge);
        let mut unit = unit;
        // A jump after the keyframe (the source stopped inside this piece): the rest of the GOP
        // cannot be placed by its content.
        let cut = self
            .key_index(&unit)
            .and_then(|first| unit.jumps.iter().copied().find(|&j| j > first));
        if let Some(j) = cut {
            truncate(&mut unit, j);
        }
        self.place_start(unit, content, src, out_key, arrival);
        if cut.is_some() {
            self.dropping = true;
        }
    }

    /// Content time (27 MHz, unwrapped) of a source PTS: the representation closest to the
    /// content queued last.
    fn unwrap(&self, src: u64) -> i64 {
        match &self.tail {
            None => (src * 300) as i64,
            Some(t) => {
                let reference = t.content_end.div_euclid(300);
                let r33 = reference.rem_euclid(PTS_WRAP as i64) as u64;
                (reference + pts_diff(src, r33)) * 300
            }
        }
    }

    /// Whether the cutter held `unit` longer than the maximum plus [`JUMP_GRACE_NS`] (the
    /// last packets before an input gap wait for the PCR after it): played now they would go
    /// out later than the jump exception allows, so they are dropped with the rest of their
    /// GOP.
    fn stale(&mut self, unit: &Unit) -> bool {
        let held = self.ns(unit.arrived) - self.ns(unit.received);
        if held <= self.settings.max_ns() + JUMP_GRACE_NS {
            return false;
        }
        self.dropping = true;
        self.counters.max_cuts += 1;
        true
    }

    /// Source time from the first packet of a GOP start piece to its keyframe packet.
    fn lead(&self, unit: &Unit) -> i64 {
        self.key_index(unit)
            .and_then(|k| Some(unit.times.get(k)?.saturating_sub(*unit.times.first()?)))
            .unwrap_or(0)
            .min(CLOCK_HZ / 2) as i64
    }

    /// The source timeline jumped: lay the GOP with keyframe content `content` (its first
    /// packet at `first`) end to end after what is queued. The keyframe follows the queue:
    /// the packets in front of it are timed on the old clock by the cutter's estimate.
    /// `left_kind`: the kind of the content before the jump.
    fn timeline_jump(
        &mut self,
        arrival: i128,
        o: i128,
        content: i64,
        first: i64,
        left_kind: Option<SampleKind>,
    ) {
        self.counters.timeline_jumps += 1;
        self.env.reset(arrival, o);
        // The lags of the inputs were measured on the timeline left.
        self.lags.clear();
        self.late_since = None;
        self.overlap_since = None;
        if self.schedule.is_some() && self.off_plan.is_none() {
            // Where the planned timeline was left: content after it is back on the plan.
            let left = self
                .tail
                .map(|t| t.content_end.div_euclid(300).rem_euclid(PTS_WRAP as i64) as u64);
            self.off_plan = Some(left);
            self.off_kind = left_kind;
        }
        let floor = self.settings.floor_ns();
        let due = self
            .tail
            .map_or(arrival + floor, |t| t.due_end.max(arrival + floor));
        let rate_ppb = self.map.map_or(0, |m| m.rate_ppb);
        self.map = Some(Mapping {
            content,
            at: due,
            rate_ppb,
        });
        if let Some(t) = &mut self.tail {
            t.content_end = first;
            t.key = i64::MIN;
        }
    }

    fn push_continuation(&mut self, unit: Unit) {
        if let Some((d, _, _)) = &mut self.digest {
            d.feed(&unit.data);
        }
        let Some(tail) = self.tail.filter(|_| !self.dropping) else {
            return;
        };
        let mut unit = unit;
        if let Some(&j) = unit.jumps.first() {
            // The source does not continue inside the GOP (an outage longer than the PCR
            // allows): what follows cannot be placed by its content before the next keyframe.
            self.dropping = true;
            if j == 0 {
                return;
            }
            truncate(&mut unit, j);
        }
        if self.stale(&unit) {
            return;
        }
        let arrival = self.ns(unit.received);
        if self.fit_max(&mut unit, tail.due_end, tail.rate_ppb, arrival) {
            self.counters.max_cuts += 1;
            self.dropping = true;
            if unit.data.is_empty() {
                return;
            }
        }
        let span = unit.duration().min(MAX_PIECE_TICKS);
        let piece = Piece {
            due: tail.due_end,
            rate_ppb: tail.rate_ppb,
            pos: 0,
            jump: false,
            unit_start: false,
            span,
            jumps: unit.jumps,
            times: unit.times,
            data: unit.data,
        };
        self.bytes += piece.data.len();
        self.queue.push_back(piece);
        self.tail = Some(Tail {
            content_end: tail.content_end + span as i64,
            key: tail.key,
            out_end: pts_add(tail.out_end, (span / 300) as i64),
            due_end: tail.due_end + stretch(ticks_ns(span as i64), tail.rate_ppb),
            rate_ppb: tail.rate_ppb,
        });
    }

    fn measure_rate(&mut self, content: i64) {
        if let Some((c, bytes)) = self.rate_mark {
            let span = content - c;
            if span > 0 && span < 20 * CLOCK_HZ as i64 {
                let rate = (self.received - bytes) as i128 * NS_PER_S / ticks_ns(span);
                let rate = u64::try_from(rate).unwrap_or(u64::MAX);
                self.byte_rate = Some(match self.byte_rate {
                    Some(r) => (r * 7 + rate) / 8,
                    None => rate,
                });
            }
        }
        self.rate_mark = Some((content, self.received));
    }

    /// The delay the byte cap leaves room for, once the bit rate is known.
    fn cap_ns(&self) -> Option<i128> {
        let rate = i128::from(self.byte_rate?.max(1));
        Some(self.settings.max_bytes as i128 * NS_PER_S / rate * 9 / 10)
    }

    fn start_sample(&mut self, unit: &Unit, kind: SampleKind, src: u64, edge: i128) {
        if kind == SampleKind::Pcr {
            self.digest = None;
            let digest = packet_digest(unit.data.get(..TS_PACKET_SIZE).unwrap_or(&[]));
            self.push_sample(Sample {
                kind,
                pts: src,
                digest,
                arrival: self.instant(edge),
            });
            return;
        }
        let Some(pid) = self.cutter.video_pid() else {
            self.digest = None;
            return;
        };
        let mut d = Digest::new(pid);
        d.feed(&unit.data);
        self.digest = Some((d, src, edge));
        if self.digest.as_ref().is_some_and(|(d, _, _)| d.done()) {
            self.finish_sample();
        }
    }

    fn finish_sample(&mut self) {
        let Some((d, pts, edge)) = self.digest.take() else {
            return;
        };
        let Some(digest) = d.value() else { return };
        self.push_sample(Sample {
            kind: SampleKind::Keyframe,
            pts,
            digest,
            arrival: self.instant(edge),
        });
    }

    fn push_sample(&mut self, sample: Sample) {
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// The window of the GOP with content `content`: earliest and latest moment, and the
    /// byte cap when it is what limits the latest.
    fn window(&self, content: i64) -> (i128, i128, Option<i128>) {
        let base = ticks_ns(content) + self.env.min().unwrap_or(0);
        let floor = self.settings.floor_ns();
        let max = (self.settings.max_ns() - CUTTER_SLACK_NS).max(floor);
        let cap = self.cap_ns().filter(|&c| c < max);
        let hi = base + cap.unwrap_or(max);
        let lo = (base + floor + self.cover_ns()).min(hi);
        (lo, hi, cap)
    }

    /// The plan's moment for source PTS `src` (with a plan).
    fn plan_time(&self, src: u64) -> Option<i128> {
        let s = self.schedule.as_ref()?;
        let shifted = s.shifted(src);
        let anchor = s.anchor_for(shifted);
        Some(self.ns(anchor.at) + anchor.offset_ns(shifted))
    }

    /// After a jump away from the plan: the source is back on the planned timeline when its
    /// content continues past where it left it and its plan time lies within the window
    /// (plus one step). The buffer then steps onto the plan again.
    fn back_on_plan(&self, content: i64, src: u64) -> bool {
        let Some(left) = self.off_plan else {
            return false;
        };
        if left.is_some_and(|l| pts_diff(src, l) < 0)
            || self.unsupported()
            || (self.off_kind.is_some() && self.off_kind != self.kind)
        {
            return false;
        }
        let Some(plan) = self.plan_time(src) else {
            return false;
        };
        let (lo, hi, _) = self.window(content);
        let step = self.settings.step_ns();
        plan >= lo - step && plan <= hi + step
    }

    /// The target of the GOP with content `content` (source PTS `src`); see the module
    /// documentation.
    fn target(&self, content: i64, src: u64) -> Target {
        let (lo, hi, cap) = self.window(content);
        let free = |state, reason| Target {
            at: lo,
            rate_ppb: 0,
            plan: None,
            state,
            reason,
            reason_ns: None,
            hi,
        };
        if self.unsupported() {
            return free(AlignState::Unsupported, Some(AlignReason::NoPcr));
        }
        if self.off_plan.is_some() {
            // End to end: keep the mapping, inside the window.
            let at = self
                .map
                .map_or(lo, |m| m.time(content).clamp(lo, hi.max(lo)));
            let state = if self.schedule.is_some() {
                AlignState::DifferentSource
            } else {
                AlignState::NoPlan
            };
            return Target {
                at,
                reason: (state == AlignState::DifferentSource).then_some(AlignReason::TimelineJump),
                ..free(state, None)
            };
        }
        let Some(s) = &self.schedule else {
            return free(AlignState::NoPlan, None);
        };
        let anchor = s.anchor_for(s.shifted(src));
        let plan = self.plan_time(src).unwrap_or(lo);
        let far = self.settings.far_ns();
        if plan < lo - far || plan > hi + far {
            let at = self.map.map_or(lo, |m| m.time(content).clamp(lo, hi));
            return Target {
                at,
                reason: Some(AlignReason::TimelineJump),
                ..free(AlignState::DifferentSource, None)
            };
        }
        // A plan a hair earlier than the floor allows is on its edge, not behind it: the
        // slowest server of a group sits exactly there by design, and the lags the decider
        // measured may differ from the server's own by a millisecond.
        if plan < lo - self.settings.step_ns() {
            Target {
                plan: Some(plan),
                reason_ns: Some(lo - plan),
                ..free(AlignState::Behind, Some(AlignReason::TooFarBehind))
            }
        } else if plan > hi {
            let reason = if cap.is_some() {
                AlignReason::ByteCap
            } else {
                AlignReason::MaxReached
            };
            Target {
                at: (hi - MAX_MARGIN_NS.min((hi - lo) / 2)).max(lo),
                plan: Some(plan),
                reason_ns: Some(plan - hi),
                ..free(AlignState::Ahead, Some(reason))
            }
        } else {
            Target {
                at: plan.max(lo),
                rate_ppb: anchor.rate_ppb,
                plan: Some(plan),
                ..free(AlignState::Converging, None)
            }
        }
    }

    /// Places a GOP start: compares the mapping with the target, steps or servos, and queues
    /// the GOP where its content belongs (or drops it).
    ///
    /// The moment of a GOP is the moment of its keyframe packet: the PAT and PMT the cutter
    /// puts in front of it go out just before, so a hop that packs PSI differently does not
    /// move the picture.
    fn place_start(&mut self, unit: Unit, content: i64, src: u64, out_key: u64, arrival: i128) {
        let lead = self.lead(&unit);
        let first = content - lead;
        let span = unit.duration().min(MAX_PIECE_TICKS) as i64;
        let tol = ns_ticks(CONTIG_TOL_NS);
        // A keyframe queued already is an overlap however little of its GOP went out (a GOP
        // cut short at the maximum ends within the tolerance of its own keyframe).
        if let Some(over) = self
            .tail
            .map(|t| {
                let over = t.content_end - first;
                if content <= t.key {
                    over.max(tol + 1)
                } else {
                    over
                }
            })
            .filter(|&o| o > tol)
        {
            // This content was queued or played already (an input that lags took over): it is
            // dropped until the input catches up. Not when it never could within the maximum
            // (it lags more), nor when the overlap has lasted that long already (the source
            // went back without a jump the cutter could see): then it is played on as another
            // timeline rather than leaving the output silent.
            let max = self.settings.max_ns();
            let since = *self.overlap_since.get_or_insert(arrival);
            if ticks_ns(over) <= max && arrival - since <= max {
                self.counters.overlaps += 1;
                self.dropping = true;
                return;
            }
            self.timeline_jump(
                arrival,
                arrival - ticks_ns(content),
                content,
                first,
                self.kind,
            );
        }
        self.overlap_since = None;
        if self.tail.is_some_and(|t| first > t.content_end + tol) {
            self.counters.gaps += 1;
        }
        let rejoined = self.back_on_plan(content, src);
        if rejoined {
            self.off_plan = None;
        }
        let mut target = self.target(content, src);
        self.map = Some(self.steer(content, &target, rejoined));
        let mut due = self.map.map_or(target.at, |m| m.time(content));
        let lead_ns = |rate| stretch(ticks_ns(lead), rate);
        if let Some(t) = &self.tail
            && due - lead_ns(t.rate_ppb) < t.due_end - CONTIG_TOL_NS
        {
            // The skipped stretch of a drop step: due before the content in front ends.
            self.skip(first + span);
            return;
        }
        if due < arrival - CONTIG_TOL_NS {
            let following = matches!(
                target.state,
                AlignState::Aligned | AlignState::Converging | AlignState::Ahead
            );
            let since = *self.late_since.get_or_insert(arrival);
            if following && arrival - since < LATE_PERSIST_NS {
                // Late for the plan: dropped until the plan is met again.
                self.counters.late += 1;
                self.skip(first + span);
                return;
            }
            // The live edge moved: content arrives later than the envelope says.
            self.late_since = None;
            let o = arrival - ticks_ns(content);
            self.env.reset(arrival, o);
            self.note_lag(arrival, o, true);
            target = self.target(content, src);
            let old = due;
            self.map = Some(Mapping {
                content,
                at: target.at,
                rate_ppb: target.rate_ppb,
            });
            due = target.at;
            self.counters.steps_wait += 1;
            self.counters.waited += Duration::from_nanos((due - old).max(0) as u64);
            if due < arrival - CONTIG_TOL_NS {
                self.counters.late += 1;
                self.skip(first + span);
                return;
            }
        } else {
            self.late_since = None;
        }
        let rate_ppb = self.map.map_or(0, |m| m.rate_ppb);
        let start = due - lead_ns(rate_ppb);
        let mut unit = unit;
        let span = if self.fit_max(&mut unit, start, rate_ppb, arrival) {
            self.counters.max_cuts += 1;
            self.dropping = true;
            unit.duration().min(MAX_PIECE_TICKS) as i64
        } else {
            span
        };
        let out_start = pts_add(out_key, -lead / 300);
        // Output timestamps that start before the end of the content in front go back, by
        // however little (content of a looping source joined after a skip can land a frame
        // before where it left off): passed on unfolded, the PCR would step back.
        let jump = self.tail.is_some_and(|t| {
            let out = super::schedule::pts_ns(pts_diff(out_start, t.out_end));
            out < 0 || (out - (start - t.due_end)).abs() > JUMP_TOL_NS
        });
        let piece = Piece {
            due: start,
            rate_ppb,
            pos: 0,
            jump,
            unit_start: true,
            span: span as u64,
            jumps: unit.jumps,
            times: unit.times,
            data: unit.data,
        };
        self.bytes += piece.data.len();
        self.queue.push_back(piece);
        self.tail = Some(Tail {
            content_end: first + span,
            key: content,
            out_end: pts_add(out_start, span / 300),
            due_end: start + stretch(ticks_ns(span), rate_ppb),
            rate_ppb,
        });
        let edge = ticks_ns(content) + self.env.min().unwrap_or(0);
        let error_ns = target.plan.map(|p| due - p);
        let tolerance = self.settings.tolerance.as_nanos() as i128;
        let state = match (target.state, error_ns) {
            (AlignState::Converging, Some(e)) if e.abs() <= tolerance => AlignState::Aligned,
            (s, _) => s,
        };
        tracing::debug!(
            src,
            state = state.as_str(),
            error_ms = error_ns.map(|e| e as f64 / 1e6),
            delay_ms = (due - edge) as f64 / 1e6,
            held_ms = (due - arrival) as f64 / 1e6,
            "align: GOP placed"
        );
        if self.hold == Hold::Ready {
            let hold = self.settings.start_hold.as_nanos() as i128;
            self.hold = if self.schedule.is_none() && hold > 0 {
                Hold::Until(arrival + hold)
            } else {
                Hold::Done
            };
        }
        self.eval = Some(Eval {
            state,
            reason: target.reason,
            reason_ns: target.reason_ns,
            delay_ns: due - edge,
            target_ns: target.at - edge,
            error_ns,
            src,
            edge,
        });
    }

    /// Cuts the packets of a piece that would be held longer than the maximum after the piece
    /// arrived (`due`: moment of its first packet). That happens only inside a GOP placed
    /// during a burst of the input, when the live edge moves before the GOP ends; the next
    /// keyframe is placed inside the window again. Returns whether anything was cut.
    fn fit_max(&self, unit: &mut Unit, due: i128, rate_ppb: i64, arrival: i128) -> bool {
        let limit =
            arrival + (self.settings.max_ns() - CUTTER_SLACK_NS).max(self.settings.floor_ns());
        let first = unit.times.first().copied().unwrap_or(0);
        let at = |t: u64| {
            due + stretch(
                ticks_ns(t.saturating_sub(first).min(MAX_PIECE_TICKS) as i64),
                rate_ppb,
            )
        };
        let Some(k) = unit.times.iter().position(|&t| at(t) > limit) else {
            return false;
        };
        truncate(unit, k);
        true
    }

    /// Drops a GOP whose content counts as passed (skipped or late) up to `end`: what
    /// follows it continues it, so it is no gap; the output timestamps jump there.
    fn skip(&mut self, end: i64) {
        self.dropping = true;
        if let Some(t) = &mut self.tail {
            t.content_end = t.content_end.max(end);
        }
    }

    /// The mapping for the GOP at `content`: a step onto the target, or the servo. Back on
    /// the plan after another timeline (`exact`), any error is stepped away at once: the
    /// timing laid end to end carries the cutter's estimates at both jumps.
    fn steer(&mut self, content: i64, target: &Target, exact: bool) -> Mapping {
        let onto = Mapping {
            content,
            at: target.at,
            rate_ppb: target.rate_ppb,
        };
        let Some(m) = self.map else {
            return onto;
        };
        let current = m.time(content);
        let error = current - target.at;
        if error.abs() > self.settings.step_ns()
            || current > target.hi
            || (exact && error.abs() > MIN_STEP_NS / 20)
        {
            if error > 0 {
                self.counters.steps_drop += 1;
                self.counters.skipped += Duration::from_nanos(error as u64);
            } else {
                self.counters.steps_wait += 1;
                self.counters.waited += Duration::from_nanos((-error) as u64);
            }
            return onto;
        }
        let slew = i128::from(self.settings.slew_ppm) * 1000;
        let correction = (-error * NS_PER_S / SERVO_HORIZON_NS).clamp(-slew, slew);
        Mapping {
            content,
            at: current,
            rate_ppb: target.rate_ppb + correction as i64,
        }
    }

    /// Drops the oldest GOPs that were not started yet while over the byte cap.
    fn trim_bytes(&mut self) {
        while self.bytes > self.settings.max_bytes {
            let first = usize::from(self.queue.front().is_some_and(|p| p.pos > 0));
            // The start of the oldest GOP that may go, and the next GOP after it.
            let Some(start) = (first..self.queue.len()).find(|&i| self.queue[i].unit_start) else {
                break;
            };
            let Some(next) = (start + 1..self.queue.len()).find(|&i| self.queue[i].unit_start)
            else {
                break;
            };
            let mut span = 0;
            for p in self.queue.drain(start..next) {
                self.bytes -= p.data.len();
                span += p.span;
            }
            self.counters.capped += 1;
            self.counters.skipped += Duration::from_nanos(ticks_ns(span as i64) as u64);
        }
    }

    /// After the stream task was down: drops what became overdue (more than the continuity
    /// tolerance) up to the next GOP that is not, so the new run does not burst it out.
    pub fn skip_overdue(&mut self, now: Instant) {
        let now = self.ns(now);
        self.skip_overdue_ns(now);
    }

    fn skip_overdue_ns(&mut self, now: i128) {
        let mut dropped = false;
        while let Some(p) = self.queue.front() {
            let overdue = p.due_of(p.pos) < now - CONTIG_TOL_NS;
            if !overdue && (!dropped || p.unit_start) {
                break;
            }
            if let Some(p) = self.queue.pop_front() {
                self.bytes -= p.data.len();
                self.counters.skipped += Duration::from_nanos(ticks_ns(p.span as i64) as u64);
            }
            dropped = true;
        }
        if dropped {
            match self.queue.front_mut() {
                Some(p) => p.jump = true,
                // Whatever comes is placed anew (its GOP start is dropped).
                None => self.dropping = true,
            }
        }
    }

    /// Moment at which the next packet is due (a packet of the queue, or a PAT and PMT
    /// repeated during an output gap).
    #[must_use]
    pub fn next_due(&self) -> Option<Instant> {
        if let Hold::Until(until) = self.hold {
            return Some(self.instant(until));
        }
        let front = self.queue.front().map(|p| p.due_of(p.pos));
        let due = match (front, self.psi_due(front)) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b)?,
        };
        Some(self.instant(due))
    }

    /// When the PAT and PMT go out again: [`PSI_REPEAT_NS`] after the last packet (or the last
    /// repeat), as long as the next packet of the queue is not due before then.
    fn psi_due(&self, front: Option<i128>) -> Option<i128> {
        let at = self.psi.last_out? + PSI_REPEAT_NS;
        if self.psi.pat.is_empty() && self.psi.pmt.is_empty() {
            return None;
        }
        front.is_none_or(|f| f > at).then_some(at)
    }

    /// Plays every packet that is due at `now`; `emit` gets runs of packets with continuity
    /// counters and timestamps made continuous.
    pub fn play(&mut self, now: Instant, mut emit: impl FnMut(&[u8])) {
        let now = self.ns(now);
        if let Hold::Until(until) = self.hold {
            if now < until {
                return;
            }
            // No plan in time: the floor.
            self.hold = Hold::Done;
            self.catch_up = true;
            tracing::debug!("align: start hold over without a plan");
        }
        if std::mem::take(&mut self.catch_up) {
            self.skip_overdue_ns(now);
        }
        let front = self.queue.front().map(|p| p.due_of(p.pos));
        if self.psi_due(front).is_some_and(|at| at <= now) {
            // An output gap (an outage of the input): receivers keep the program.
            self.psi.last_out = Some(now);
            let Self {
                psi, continuity, ..
            } = self;
            for packets in [&mut psi.pat, &mut psi.pmt] {
                for packet in packets.as_chunks_mut::<TS_PACKET_SIZE>().0 {
                    if continuity.repeat(packet) {
                        emit(packet);
                    }
                }
            }
            self.counters.psi_repeats += 1;
        }
        let pmt_pid = self.cutter.pmt_pid();
        let Self {
            queue,
            continuity,
            bytes,
            psi,
            ..
        } = self;
        while let Some(p) = queue.front_mut() {
            let total = p.packets();
            let mut to = p.pos;
            while to < total && p.due_of(to) <= now {
                to += 1;
            }
            while p.pos < to {
                let from = p.pos;
                let end = p.jump_in(from, to).unwrap_or(to);
                continuity.boundary(Boundary {
                    switch: false,
                    jump: p.jump_at(from),
                });
                let run = &mut p.data[from * TS_PACKET_SIZE..end * TS_PACKET_SIZE];
                continuity.process(run);
                emit(run);
                psi.observe(run, pmt_pid);
                psi.last_out = Some(now);
                p.pos = end;
            }
            if p.pos < total {
                return;
            }
            if let Some(done) = queue.pop_front() {
                *bytes -= done.data.len();
            }
        }
    }

    /// What the buffer reports at `now`.
    #[must_use]
    pub fn facts(&self) -> Facts {
        let eval = self.eval;
        let ms = |ns: i128| u64::try_from(ns.max(0) / 1_000_000).unwrap_or(u64::MAX);
        let dur = |ns: i128| Duration::from_nanos(u64::try_from(ns.max(0)).unwrap_or(u64::MAX));
        let unsupported = self.unsupported();
        let state = match eval {
            _ if unsupported => AlignState::Unsupported,
            _ if self.parked.is_some() => AlignState::NoMemory,
            Some(e) => e.state,
            None => AlignState::NoPlan,
        };
        Facts {
            state,
            reason: if unsupported {
                Some(AlignReason::NoPcr)
            } else {
                eval.filter(|_| self.parked.is_none())
                    .and_then(|e| e.reason)
            },
            reason_ms: eval.and_then(|e| e.reason_ns).map(ms),
            generation: self.schedule.as_ref().map(|s| s.generation),
            samples: self.samples.iter().copied().collect(),
            edge: eval.map(|e| LiveEdge {
                pts: e.src,
                at: self.instant(e.edge),
            }),
            floor: self.settings.floor + dur(self.cover_ns()),
            cover: dur(self.cover_ns()),
            max: self.settings.max,
            delay: eval.map(|e| dur(e.delay_ns)),
            target_delay: eval.map(|e| dur(e.target_ns)),
            error_ns: eval
                .and_then(|e| e.error_ns)
                .map(|e| i64::try_from(e).unwrap_or(if e < 0 { i64::MIN } else { i64::MAX })),
            buffer_bytes: self.bytes,
            counters: self.counters,
        }
    }
}
