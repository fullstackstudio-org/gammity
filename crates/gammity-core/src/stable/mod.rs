//! Stable mode for unstable network sources (`stable` on an input).
//!
//! [`StableFactory`] wraps the factory of an input (and of its redundant partners) into one
//! source. Its task runs the inner sources itself, on private buses, and feeds what they
//! deliver through:
//!
//! ```text
//! inner source(s) --> cutter per source --> merger --> delay buffer --> continuity --> source bus
//! ```
//!
//! - [`cutter`]: units (GOPs) with a source time per packet;
//! - [`merge`]: the first complete, clean unit of the redundant sources wins (only with
//!   `redundant` partners; a single source passes straight through);
//! - [`buffer`]: plays out `delay` behind live, paced by the source clock, holds when it runs
//!   dry and skips forward at a keyframe when it gets too far behind;
//! - [`continuity`]: continuity counters and timestamps stay continuous across switches,
//!   skips and reconnects.
//!
//! The figures go to a [`StableReport`] (buffer, merge) next to the [`FetchReport`] of the
//! input driver (segments, retries, mirrors), both shown by the API and the metrics.
//!
//! Memory per stable source: the delay buffer, the open GOPs of the cutters and the units
//! waiting in the merger together stay within `max_bytes` (`max_delay` times the bit-rate
//! cap), plus the GOP being played. The merger has a budget of a quarter of it and every
//! cutter cuts a GOP at a quarter of it at the latest, so neither can crowd out the buffer for
//! long; the buffer gives way by dropping its oldest GOPs.

pub mod buffer;
pub mod continuity;
pub mod cutter;
pub mod merge;
#[cfg(any(test, feature = "test-util"))]
pub mod synth;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::BytesMut;
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::bus::{BusTx, RecvError};
use crate::chunk::TsChunk;
use crate::source::{Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus};
use crate::stats::{Counter, SourceStats};

pub use self::buffer::Refill;
use self::buffer::{DelayBuffer, State};
use self::continuity::Continuity;
use self::cutter::{Cutter, Unit};
use self::merge::{Alignment, Merger};

/// Packets per published chunk (one stream bus chunk).
const PACKETS_PER_CHUNK: usize = 7;
/// The task wakes at most once per this long to play what is due.
const PACE_QUANTUM: Duration = Duration::from_millis(4);
/// Housekeeping interval (merge deadlines, report, status).
const TICK: Duration = Duration::from_millis(200);
/// Chunks a private bus of an inner source holds.
const INNER_BUS_CAPACITY: usize = 2048;
/// Restart backoff of an inner source.
const INNER_BACKOFF_MIN: Duration = Duration::from_millis(250);
const INNER_BACKOFF_MAX: Duration = Duration::from_secs(10);
/// An inner run longer than this resets the backoff.
const INNER_HEALTHY_RUN: Duration = Duration::from_secs(10);

/// Settings of a stable source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StableSettings {
    /// Target delay behind the source.
    pub delay: Duration,
    /// Beyond this the buffer skips forward to `delay`.
    pub max_delay: Duration,
    /// How long the output may hold (buffer dry) before the source reports a failure.
    pub hold: Duration,
    /// Memory bound of the stable source (buffer, open GOPs, merge queue).
    pub max_bytes: usize,
    /// How far the buffer refills after it ran dry.
    pub refill: Refill,
}

impl StableSettings {
    /// Settings from the configured values; `max_bitrate_bps` bounds the memory to
    /// `max_delay` times that rate.
    #[must_use]
    pub fn new(delay: Duration, max_delay: Duration, hold: Duration, max_bitrate_bps: u64) -> Self {
        let max_delay = max_delay.max(delay + Duration::from_secs(1));
        let max_bytes = u128::from(max_bitrate_bps / 8) * max_delay.as_millis() / 1000;
        Self {
            delay,
            max_delay,
            hold,
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            refill: Refill::Half,
        }
    }

    /// The settings with another refill level.
    #[must_use]
    pub fn with_refill(mut self, refill: Refill) -> Self {
        self.refill = refill;
        self
    }

    /// Byte budget of the merge queue.
    #[must_use]
    pub fn merge_budget(&self) -> usize {
        (self.max_bytes / 4).max(1 << 20)
    }

    /// Byte cap of the GOP a cutter collects.
    #[must_use]
    pub fn cutter_cap(&self) -> usize {
        (self.max_bytes / 4).clamp(1 << 20, cutter::MAX_UNIT_BYTES)
    }

    /// How long the merger waits for a unit that is missing everywhere.
    #[must_use]
    pub fn merge_wait(&self) -> Duration {
        (self.delay / 2).clamp(Duration::from_millis(500), Duration::from_secs(10))
    }
}

/// One mirror (alternate URL) of a network input, as the driver scores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorState {
    /// Host (and port) of the mirror; never the path or query (they may hold tokens).
    pub label: String,
    /// The mirror is usable (not in its penalty time after failures).
    pub up: bool,
    /// Health score, 0 (failing) to 100 (no recent failures).
    pub score: u32,
    /// Requests that succeeded.
    pub successes: u64,
    /// Requests that failed.
    pub failures: u64,
    /// The last request went to this mirror.
    pub active: bool,
}

/// Figures of a network input driver (HLS, HTTP-TS) about fetching; shared over restarts.
#[derive(Debug, Default)]
pub struct FetchReport {
    /// Segments (HLS) or connections (HTTP-TS) that delivered.
    pub segments: Counter,
    /// Segments given up after their retries.
    pub segment_failures: Counter,
    /// Requests repeated after a failure.
    pub retries: Counter,
    /// Playlists fetched again out of turn (stuck playlist, expired token).
    pub refetches: Counter,
    /// Times the playlist did not advance in time.
    pub stuck_playlists: Counter,
    /// Reconnects of the whole input.
    pub reconnects: Counter,
    /// Variant changes of the adaptive choice (`abr`).
    pub variant_switches: Counter,
    /// Times a mirror went down (event `mirror_down`).
    pub mirror_down_events: Counter,
    mirrors: Mutex<Vec<MirrorState>>,
}

impl FetchReport {
    /// A shared, empty report.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Replaces the mirror list.
    pub fn set_mirrors(&self, mirrors: Vec<MirrorState>) {
        if let Ok(mut m) = self.mirrors.lock() {
            *m = mirrors;
        }
    }

    /// The mirrors as last scored.
    #[must_use]
    pub fn mirrors(&self) -> Vec<MirrorState> {
        self.mirrors.lock().map(|m| m.clone()).unwrap_or_default()
    }
}

/// One source of a stable group as reported.
#[derive(Debug)]
pub struct MemberReport {
    /// Display form of the source key.
    pub label: String,
    /// Units (GOPs) that arrived.
    pub units: Counter,
    /// Units that went to the output.
    pub won: Counter,
    /// Continuity counter errors on the way in.
    pub cc_errors: Counter,
    alignment: AtomicU8,
    running: AtomicBool,
    /// The fetch figures of the source's driver, if it keeps any.
    pub fetch: Option<Arc<FetchReport>>,
}

impl MemberReport {
    /// See [`Alignment`].
    #[must_use]
    pub fn alignment(&self) -> Alignment {
        match self.alignment.load(Ordering::Relaxed) {
            1 => Alignment::Aligned,
            2 => Alignment::Unaligned,
            _ => Alignment::Unknown,
        }
    }

    /// Whether the inner source is running (delivering).
    #[must_use]
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

/// Playout state of a stable source as reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferState {
    /// Filling to the target delay.
    Filling,
    /// Playing.
    Playing,
    /// Ran dry; holding.
    Holding,
}

/// Figures of a stable source; shared over restarts.
#[derive(Debug)]
pub struct StableReport {
    /// Target delay.
    pub delay: Duration,
    /// Skip-forward limit.
    pub max_delay: Duration,
    /// Memory bound of the buffer.
    pub max_bytes: usize,
    /// Media held ahead of playout, in milliseconds.
    pub buffer_ms: Counter,
    /// Bytes held (buffer, cutters and merger).
    pub buffer_bytes: Counter,
    /// Times the buffer ran dry while playing (event `buffer_underrun`).
    pub underruns: Counter,
    /// Time spent holding after underruns, in milliseconds.
    pub stall_ms: Counter,
    /// Holds that lasted longer than `hold` (the input then counts as failed).
    pub long_stalls: Counter,
    /// Skips forward to the target delay.
    pub skips: Counter,
    /// Damaged units played because no source had a clean one.
    pub damaged_units: Counter,
    /// Units missing on every source.
    pub gaps: Counter,
    /// Hot-standby switches to an unaligned source.
    pub standby_switches: Counter,
    /// Index of the source of the unit played last.
    pub chosen: Counter,
    /// Packets timed by the estimated bit rate because the source sent no usable PCR.
    pub rate_timed: Counter,
    /// Units dropped from the merge queue for its byte budget.
    pub evicted: Counter,
    capped: AtomicBool,
    state: AtomicU8,
    /// The sources, the input itself first.
    pub members: Vec<MemberReport>,
}

impl StableReport {
    fn new(settings: &StableSettings, members: &[Member]) -> Self {
        Self {
            delay: settings.delay,
            max_delay: settings.max_delay,
            max_bytes: settings.max_bytes,
            buffer_ms: Counter::default(),
            buffer_bytes: Counter::default(),
            underruns: Counter::default(),
            stall_ms: Counter::default(),
            long_stalls: Counter::default(),
            skips: Counter::default(),
            damaged_units: Counter::default(),
            gaps: Counter::default(),
            standby_switches: Counter::default(),
            chosen: Counter::default(),
            rate_timed: Counter::default(),
            evicted: Counter::default(),
            capped: AtomicBool::new(false),
            state: AtomicU8::new(0),
            members: members
                .iter()
                .map(|m| MemberReport {
                    label: m.factory.key().display().to_owned(),
                    units: Counter::default(),
                    won: Counter::default(),
                    cc_errors: Counter::default(),
                    alignment: AtomicU8::new(0),
                    running: AtomicBool::new(false),
                    fetch: m.factory.fetch_report(),
                })
                .collect(),
        }
    }

    /// The bit-rate cap does not leave room for the delay: the buffer plays with what fits.
    #[must_use]
    pub fn capped(&self) -> bool {
        self.capped.load(Ordering::Relaxed)
    }

    /// The playout state.
    #[must_use]
    pub fn state(&self) -> BufferState {
        match self.state.load(Ordering::Relaxed) {
            1 => BufferState::Playing,
            2 => BufferState::Holding,
            _ => BufferState::Filling,
        }
    }
}

#[derive(Debug, Clone)]
struct Member {
    factory: Arc<dyn SourceFactory>,
}

/// Wraps an input's factory (and its redundant partners) into a stable source; see the module
/// documentation.
#[derive(Debug, Clone)]
pub struct StableFactory {
    key: SourceKey,
    settings: StableSettings,
    members: Vec<Member>,
    report: Arc<StableReport>,
}

impl StableFactory {
    /// A stable source over `primary`, merged with `redundant` (may be empty).
    #[must_use]
    pub fn new(
        primary: Arc<dyn SourceFactory>,
        redundant: Vec<Arc<dyn SourceFactory>>,
        settings: StableSettings,
    ) -> Self {
        let members: Vec<Member> = std::iter::once(primary)
            .chain(redundant)
            .map(|factory| Member { factory })
            .collect();
        let tag = format!(
            "stable delay={}ms max={}ms hold={}ms bytes={}",
            settings.delay.as_millis(),
            settings.max_delay.as_millis(),
            settings.hold.as_millis(),
            settings.max_bytes
        );
        let identity = members
            .iter()
            .map(|m| m.factory.key().as_str().to_owned())
            .collect::<Vec<_>>()
            .join(" + ");
        let display = members
            .iter()
            .map(|m| m.factory.key().display().to_owned())
            .collect::<Vec<_>>()
            .join(" + ");
        let report = Arc::new(StableReport::new(&settings, &members));
        Self {
            key: SourceKey::with_display(
                format!("{tag} {identity}"),
                format!("{display} (stable)"),
            ),
            settings,
            members,
            report,
        }
    }

    /// The report shared by every source this factory creates.
    #[must_use]
    pub fn report(&self) -> Arc<StableReport> {
        Arc::clone(&self.report)
    }
}

impl SourceFactory for StableFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(StableSource {
            settings: self.settings,
            members: self.members.clone(),
            report: Arc::clone(&self.report),
        }))
    }

    fn t2mi_slot(&self) -> Option<Arc<crate::t2mi::T2miSlot>> {
        self.members.first().and_then(|m| m.factory.t2mi_slot())
    }

    fn fetch_report(&self) -> Option<Arc<FetchReport>> {
        self.members.first().and_then(|m| m.factory.fetch_report())
    }

    fn stable_report(&self) -> Option<Arc<StableReport>> {
        Some(Arc::clone(&self.report))
    }

    fn bond_report(&self) -> Option<Arc<crate::bond::BondReport>> {
        self.members.first().and_then(|m| m.factory.bond_report())
    }
}

struct StableSource {
    settings: StableSettings,
    members: Vec<Member>,
    report: Arc<StableReport>,
}

/// What a forwarder hands the stable task.
enum Inbound {
    Chunk(usize, TsChunk),
    /// Chunks of this source were lost on its private bus.
    Lost(usize),
    /// The inner source of this index changed its status.
    Status(usize, bool),
}

#[async_trait]
impl Source for StableSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let StableSource {
            settings,
            members,
            report,
        } = *self;
        let (tx, mut rx) = mpsc::channel::<Inbound>(1024);
        let inner_cancel = ctx.cancel.child_token();
        let mut tasks = JoinSet::new();
        for (index, member) in members.iter().enumerate() {
            spawn_member(&mut tasks, index, member, &ctx, &inner_cancel, tx.clone());
        }
        drop(tx);

        let multi = members.len() > 1;
        let mut cutters: Vec<Cutter> = (0..members.len())
            .map(|i| {
                let c = Cutter::new(i).with_cap(settings.cutter_cap());
                if multi { c } else { c.streaming() }
            })
            .collect();
        let mut merger = Merger::new(members.len(), settings.merge_wait(), settings.max_delay)
            .with_budget(settings.merge_budget());
        let mut buffer = DelayBuffer::new(settings.delay, settings.max_delay, settings.max_bytes)
            .with_refill(settings.refill);
        let mut seen = Seen::default();
        let mut capped_warned = false;
        let mut continuity = Continuity::new();
        let mut scte35_version = 0;
        let mut units: Vec<Unit> = Vec::new();
        let mut decided = Vec::new();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_wake = Instant::now();
        let mut holding_reported = false;
        let mut started = false;
        ctx.set_status(SourceStatus::Connecting);

        let result = loop {
            let wake = buffer
                .next_due()
                .map(|due| due.max(last_wake + PACE_QUANTUM));
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => break Ok(()),
                msg = rx.recv() => match msg {
                    None => break Err(SourceError::Other("stable source: inner sources ended".into())),
                    Some(Inbound::Chunk(i, chunk)) => {
                        let now = Instant::now();
                        if let Some(c) = cutters.get_mut(i) {
                            c.push(chunk.data(), now, &mut units);
                        }
                        follow_scte35(&cutters, &mut continuity, &mut scte35_version);
                        buffer.set_external(external(&merger, &cutters));
                        for unit in units.drain(..) {
                            report.members[unit.source].units.inc();
                            if multi {
                                merger.push(unit);
                            } else {
                                report.members[unit.source].won.inc();
                                buffer.push(unit, false);
                            }
                        }
                    }
                    Some(Inbound::Lost(i)) => {
                        if let Some(c) = cutters.get_mut(i) {
                            c.gap();
                        }
                    }
                    Some(Inbound::Status(i, running)) => {
                        report.members[i].running.store(running, Ordering::Relaxed);
                    }
                },
                () = sleep_until_opt(wake) => {}
                _ = tick.tick() => {}
            }
            let now = Instant::now();
            if multi {
                // While filling, nothing is short yet: the merger may wait the full time.
                let fill = match buffer.state() {
                    State::Filling => Duration::MAX,
                    _ => buffer.fill(),
                };
                merger.poll(now, fill, &mut decided);
                buffer.set_external(external(&merger, &cutters));
                for d in decided.drain(..) {
                    buffer.push(d.unit, d.jump);
                }
                for (i, a) in merger.take_changes() {
                    let r = &report.members[i];
                    r.alignment.store(alignment_code(a), Ordering::Relaxed);
                    if a == Alignment::Unaligned {
                        tracing::warn!(
                            source = %ctx.key,
                            redundant = %r.label,
                            "stable: redundant source does not line up with the others \
                             (different timestamps): used as hot standby only"
                        );
                    }
                }
            }
            if buffer.next_due().is_none_or(|due| due <= now) {
                last_wake = now;
                play(&mut buffer, &mut continuity, &ctx, &report, now);
            }

            // Status and report.
            let state = buffer.state();
            match state {
                State::Playing { .. } => {
                    if !started {
                        started = true;
                        ctx.set_status(SourceStatus::Running);
                    } else if holding_reported {
                        ctx.set_status(SourceStatus::Running);
                    }
                    holding_reported = false;
                }
                State::Holding { since } => {
                    if !holding_reported && now.saturating_duration_since(since) >= settings.hold {
                        holding_reported = true;
                        report.long_stalls.inc();
                        warn_or_debug(&ctx, "stable: buffer empty, the source stalls");
                        ctx.set_status(SourceStatus::Failed {
                            reason: "buffer empty: the source stalls".into(),
                        });
                    }
                }
                State::Filling => {}
            }
            if buffer.capped() && !capped_warned {
                capped_warned = true;
                tracing::warn!(
                    source = %ctx.key,
                    "stable: the bit rate is above max_bitrate_mbps; the buffer holds less than \
                     delay_s"
                );
            }
            seen.update(&report, &buffer, &merger, &cutters, multi, state);
        };
        inner_cancel.cancel();
        while tasks.join_next().await.is_some() {}
        result
    }
}

fn alignment_code(a: Alignment) -> u8 {
    match a {
        Alignment::Unknown => 0,
        Alignment::Aligned => 1,
        Alignment::Unaligned => 2,
    }
}

fn warn_or_debug(ctx: &SourceCtx, msg: &str) {
    if ctx.on_air() {
        tracing::warn!(source = %ctx.key, "{msg}");
    } else {
        tracing::debug!(source = %ctx.key, "{msg}");
    }
}

/// Gives the continuity stage the SCTE-35 PIDs of the members' programs when they change, so
/// cues follow every fold of the timestamps.
fn follow_scte35(cutters: &[Cutter], continuity: &mut Continuity, seen: &mut u64) {
    let version = cutters.iter().map(Cutter::scte35_version).sum();
    if version == *seen {
        return;
    }
    *seen = version;
    let mut pids: Vec<u16> = cutters
        .iter()
        .flat_map(|c| c.scte35_pids().iter().copied())
        .collect();
    pids.sort_unstable();
    pids.dedup();
    continuity.set_scte35_pids(&pids);
}

async fn sleep_until_opt(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Plays what is due and publishes it.
fn play(
    buffer: &mut DelayBuffer,
    continuity: &mut Continuity,
    ctx: &SourceCtx,
    report: &StableReport,
    now: Instant,
) {
    let recv = std::time::Instant::now();
    let underruns = buffer.counters().underruns;
    buffer.play(now, |boundary, data| {
        continuity.boundary(boundary);
        let mut out = BytesMut::from(data);
        continuity.process(&mut out);
        let mut out = out.freeze();
        while !out.is_empty() {
            let n = out.len().min(PACKETS_PER_CHUNK * TS_PACKET_SIZE);
            ctx.publish(TsChunk::new_unchecked(out.split_to(n), recv));
        }
    });
    let after = buffer.counters();
    if after.underruns > underruns {
        report.underruns.add(after.underruns - underruns);
        warn_or_debug(ctx, "stable: buffer ran dry, holding");
    }
}

/// Bytes held for the source outside the buffer: the open GOPs and the merge queue.
fn external(merger: &Merger, cutters: &[Cutter]) -> usize {
    merger.held_bytes() + cutters.iter().map(Cutter::held_bytes).sum::<usize>()
}

/// The values of this run that were reported last: the shared report only gets the
/// increases, so it keeps counting over restarts of the source.
#[derive(Debug, Default)]
struct Seen {
    stall_ms: u64,
    skips: u64,
    damaged: u64,
    gaps: u64,
    standby: u64,
    evicted: u64,
    won: Vec<u64>,
    cc: Vec<u64>,
    rate_timed: Vec<u64>,
}

fn delta(counter: &Counter, last: &mut u64, now: u64) {
    if now > *last {
        counter.add(now - *last);
    }
    *last = now;
}

impl Seen {
    fn update(
        &mut self,
        report: &StableReport,
        buffer: &DelayBuffer,
        merger: &Merger,
        cutters: &[Cutter],
        multi: bool,
        state: State,
    ) {
        report
            .buffer_ms
            .set(u64::try_from(buffer.fill().as_millis()).unwrap_or(u64::MAX));
        report
            .buffer_bytes
            .set((buffer.bytes() + external(merger, cutters)) as u64);
        report.capped.store(buffer.capped(), Ordering::Relaxed);
        let c = buffer.counters();
        delta(
            &report.stall_ms,
            &mut self.stall_ms,
            u64::try_from(c.stalled.as_millis()).unwrap_or(u64::MAX),
        );
        delta(&report.skips, &mut self.skips, c.skips);
        report.state.store(
            match state {
                State::Filling => 0,
                State::Playing { .. } => 1,
                State::Holding { .. } => 2,
            },
            Ordering::Relaxed,
        );
        if let Some(source) = buffer.last_source() {
            report.chosen.set(source as u64);
        }
        let n = report.members.len();
        self.won.resize(n, 0);
        self.cc.resize(n, 0);
        self.rate_timed.resize(n, 0);
        let mut timed = 0;
        for (i, (r, cutter)) in report.members.iter().zip(cutters).enumerate() {
            delta(&r.cc_errors, &mut self.cc[i], cutter.cc_errors());
            let before = self.rate_timed[i];
            self.rate_timed[i] = cutter.rate_timed();
            timed += self.rate_timed[i].saturating_sub(before);
        }
        report.rate_timed.add(timed);
        if multi {
            let m = merger.counters();
            delta(&report.damaged_units, &mut self.damaged, m.damaged);
            delta(&report.gaps, &mut self.gaps, m.gaps);
            delta(
                &report.standby_switches,
                &mut self.standby,
                m.standby_switches,
            );
            delta(&report.evicted, &mut self.evicted, merger.evicted());
            for (i, r) in report.members.iter().enumerate() {
                delta(&r.won, &mut self.won[i], merger.member(i).won);
            }
        }
    }
}

/// Runs inner source `index` with restarts, and forwards its chunks.
fn spawn_member(
    tasks: &mut JoinSet<()>,
    index: usize,
    member: &Member,
    ctx: &SourceCtx,
    cancel: &CancellationToken,
    tx: mpsc::Sender<Inbound>,
) {
    let bus = BusTx::new(INNER_BUS_CAPACITY);
    let mut rx = bus.subscribe();
    let (status_tx, mut status_rx) = watch::channel(SourceStatus::Idle);
    let factory = Arc::clone(&member.factory);
    let demand = ctx.demand.clone();
    let air = ctx.air.clone();
    let key = factory.key();
    let stats = Arc::new(SourceStats::default());
    let run_cancel = cancel.clone();
    tasks.spawn(async move {
        let mut backoff = INNER_BACKOFF_MIN;
        loop {
            let started = Instant::now();
            let inner = SourceCtx {
                key: key.clone(),
                bus: bus.clone(),
                status: status_tx.clone(),
                demand: demand.clone(),
                cancel: run_cancel.child_token(),
                stats: Arc::clone(&stats),
                air: air.clone(),
            };
            let result = match factory.create() {
                Ok(source) => source.run(inner).await,
                Err(e) => Err(e),
            };
            if run_cancel.is_cancelled() {
                return;
            }
            if let Err(e) = result {
                tracing::debug!(source = %key, "stable: inner source failed: {e}");
            }
            let _ = status_tx.send(SourceStatus::Failed {
                reason: "restarting".into(),
            });
            if started.elapsed() >= INNER_HEALTHY_RUN {
                backoff = INNER_BACKOFF_MIN;
            }
            tokio::select! {
                () = run_cancel.cancelled() => return,
                () = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(INNER_BACKOFF_MAX);
        }
    });
    let fwd_cancel = cancel.clone();
    tasks.spawn(async move {
        loop {
            let msg = tokio::select! {
                biased;
                () = fwd_cancel.cancelled() => return,
                r = rx.recv() => match r {
                    Ok(chunk) => Inbound::Chunk(index, chunk),
                    Err(RecvError::Lagged(_)) => Inbound::Lost(index),
                    Err(RecvError::Closed) => return,
                },
                r = status_rx.changed() => {
                    if r.is_err() {
                        return;
                    }
                    let running = matches!(*status_rx.borrow_and_update(), SourceStatus::Running);
                    Inbound::Status(index, running)
                }
            };
            if tx.send(msg).await.is_err() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_edge;
