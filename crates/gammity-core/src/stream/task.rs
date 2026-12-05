//! The stream task: input slots -> failover -> selector -> stages -> stream bus.
//!
//! The synchronous part ([`StreamCore`]) holds the pipeline, the batch and the flush rule,
//! and takes the current time as a parameter so it can be unit tested without a runtime.
//! [`run_stream`] is the async shell: it runs the failover controller every
//! [`CONTROL_TICK`] (input monitors for the inputs that should run, health, switching),
//! subscribes the input on air, applies the fairness budget and the flush timer, and stops on
//! cancellation.
//!
//! # Input switch
//!
//! A switch is "make before break" (see [`crate::stream::splice`]). When the controller picks
//! another input, the task subscribes to it early (a preroll) and buffers what it delivers
//! while the old input stays on air, even degraded. The target is ready once its PAT/PMT are
//! known, data has been flowing for the policy's settle time and it delivered a random access
//! point (video keyframe; for radio an audio PES start). Then:
//!
//! - if the old input still delivers, the cut waits for the target's next keyframe and happens
//!   the moment it arrives: the output goes from the old input's last packet straight to the
//!   new input's keyframe, with no gap;
//! - if the old input delivers nothing (for [`OLD_DEAD_AFTER`]), the cut is made at once at the
//!   newest buffered keyframe when that is at most [`MAX_REPLAY`] old (its data goes out at
//!   once), else at the next keyframe that arrives;
//! - after the policy's `max_wait` the switch happens anyway (at the newest keyframe if there
//!   is one, else at the live edge with every stream starting at its next PES start).
//!
//! The controller also prepares likely switches: while standby inputs are being started for a
//! failing or degraded active input, the most likely target is warmed up the same way, so its
//! newest keyframe is already buffered when the switch is decided.
//!
//! On the cut the stages are told through [`Pipeline::input_switch`]: the selector takes the
//! new program plan from the known PSI (the PMT gets a new version only if the composition
//! differs), the timeline stage rebases PCR/PTS/DTS (continuous timestamps, the default) and
//! `cc_fix` continues every continuity counter (and, with passthrough timestamps, flags a
//! discontinuity on the PCR PID). Every switch is logged and sent as a stream event with the
//! measured gap between the old input's last packet and the new input's first one.
//!
//! # Timer-driven stages (PSI carousel)
//!
//! Stages normally run when an input chunk arrives. A stage that has to emit on time (the PSI
//! carousel) reports its next due instant through [`crate::PacketStage::next_wakeup`]; when
//! no input chunk ran the chain within [`TICK_GRACE`] after that instant, the task runs the
//! stage chain on an empty batch window. So PAT/PMT keep their interval at low bitrates and
//! while the input is stalled, which keeps receivers locked on the program.
//!
//! Decision: there is no PSI without an input. The timer only runs inside the input loop,
//! that is while the stream holds a subscription on its active input; a stream without inputs
//! (or whose input source closed, which ends the task) emits nothing. The carousel also stays
//! empty until the input's own PAT/PMT was seen, so a stream that never received its program
//! emits no made-up PSI either.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::align::AlignHandle;
use crate::align::stream::AlignRun;
use crate::batch::TsBatch;
use crate::bus::{RecvError, SourceBusRx, StreamBusTx, TryRecvError};
use crate::chunk::TsChunk;
use crate::psi_snapshot::{PsiSnapshot, PsiTracker};
use crate::registry::{RegistryError, SourceRegistry, SourceSubscription};
use crate::stats::StreamStats;
use crate::stream::backup::{
    BackupController, BackupEvent, InputDesc, OverrideEndCause, SwitchReason,
};
use crate::stream::control::{
    BackupHandle, BackupStatus, InputBackupStatus, OverrideStatus, PreferenceStatus, StreamEvent,
    StreamEventKind, SwitchMetrics, SwitchRecord, unix_ms,
};
use crate::stream::health::{self, HealthProbe, HealthSample, InputMonitor};
use crate::stream::splice::{
    CutPoint, EsPlan, Holdback, JoinKind, JoinWant, JoinWatch, SpliceBuffer, SpliceGate, SpliceInfo,
};
use crate::stream::{
    InputSlotSpec, LiveInputs, Pipeline, StageCtx, StreamCarry, StreamId, StreamSettings,
    same_input,
};

/// How late a timer-driven stage may run after its wake-up instant. Steady input usually
/// runs the stages before this, so the timer rarely fires on busy streams.
pub(crate) const TICK_GRACE: Duration = Duration::from_millis(20);

/// Why a stream task ended without being cancelled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// The source bus of the active input closed.
    #[error("input source closed")]
    InputClosed,
    /// Subscribing to the source failed.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// Synchronous core of a stream task: pipeline, batch and flush rule.
#[derive(Debug)]
pub(crate) struct StreamCore {
    pipeline: Pipeline,
    batch: TsBatch,
    out: StreamBusTx,
    stats: Arc<StreamStats>,
    settings: StreamSettings,
    /// Context shared by the selector and the stages; lives as long as the pipeline.
    ctx: StageCtx,
    /// When the oldest committed-but-unpublished packet was committed.
    pending_since: Option<Instant>,
    /// Arrival time of the input chunk the oldest pending packet came from.
    pending_recv: Option<std::time::Instant>,
    /// Keeps the shared PAT/PMT snapshot of the stream current.
    psi: PsiTracker,
    /// State handed from the previous pipeline of this stream to this one (and on to the next).
    carry: Option<StreamCarry>,
    /// When the last input packets went into the pipeline.
    last_ingest: Option<Instant>,
    /// When the last chunk of the input on air arrived (also when the feed held it back).
    last_input: Option<Instant>,
    /// The playout buffer of an aligned stream: what the stages produce goes through it, and
    /// what it plays goes to the stream bus.
    align: Option<AlignRun>,
}

impl Drop for StreamCore {
    /// Saves the stages' carried state, also when the task panics or is aborted, so the next
    /// pipeline of the stream continues where this one stopped.
    fn drop(&mut self) {
        if let Some(carry) = &self.carry {
            carry.with(|state| {
                for stage in &mut self.pipeline.stages {
                    stage.suspend(state);
                }
            });
        }
    }
}

/// Filters between the input on air and the pipeline around a switch.
#[derive(Debug, Default)]
pub(crate) struct Feed {
    /// After a cut: starts every stream of the new input cleanly.
    pub gate: Option<SpliceGate>,
    /// While a cut is pending: keeps the old input from ending mid-PES.
    pub holdback: Option<Holdback>,
    /// While a content join is prepared (aligned streams): stops the old input at the join
    /// point.
    pub join: Option<JoinWatch>,
}

/// Result of draining the ready input chunks within one wake-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BurstOutcome {
    /// Chunks processed.
    pub processed: usize,
    /// The budget was used up; the task must yield before reading on.
    pub exhausted: bool,
    /// The input bus closed.
    pub closed: bool,
}

impl StreamCore {
    pub(crate) fn new(
        pipeline: Pipeline,
        out: StreamBusTx,
        stats: Arc<StreamStats>,
        settings: StreamSettings,
    ) -> Self {
        Self {
            pipeline,
            batch: TsBatch::new(),
            out,
            stats,
            settings: StreamSettings {
                chunk_packets: settings.chunk_packets.max(1),
                budget: settings.budget.max(1),
                ..settings
            },
            ctx: StageCtx::new(Instant::now(), 0),
            pending_since: None,
            pending_recv: None,
            psi: PsiTracker::new(Arc::new(PsiSnapshot::new())),
            carry: None,
            last_ingest: None,
            last_input: None,
            align: None,
        }
    }

    /// Sends what the stages produce through a playout buffer (an aligned stream).
    pub(crate) fn with_align(mut self, run: AlignRun) -> Self {
        self.align = Some(run);
        self
    }

    /// When the last chunk of the input on air arrived (`None`: never).
    pub(crate) fn last_input(&self) -> Option<Instant> {
        self.last_input.or(self.last_ingest)
    }

    /// The window of a content join (aligned streams: the maximum delay of the buffer, which
    /// is as far apart as two inputs can be and still be joined); `None`: not aligned.
    pub(crate) fn join_window(&self) -> Option<Duration> {
        self.align.as_ref().map(AlignRun::max)
    }

    /// See [`Pipeline::audio_lead`].
    pub(crate) fn audio_lead(&self) -> u64 {
        self.pipeline.audio_lead()
    }

    /// When the last input packets went into the pipeline (`None`: never).
    pub(crate) fn last_ingest(&self) -> Option<Instant> {
        self.last_ingest
    }

    /// Continues from the state the previous pipeline of this stream left in `carry`, and
    /// leaves this pipeline's state there when it stops.
    pub(crate) fn with_carry(mut self, carry: StreamCarry) -> Self {
        let ctx = &mut self.ctx;
        let stages = &mut self.pipeline.stages;
        carry.with(|state| {
            for stage in stages.iter_mut() {
                stage.resume(state, ctx);
            }
        });
        self.carry = Some(carry);
        self
    }

    /// Publishes the stream's PAT/PMT into a snapshot shared with readers.
    pub(crate) fn with_psi_snapshot(mut self, snapshot: Arc<PsiSnapshot>) -> Self {
        self.psi = PsiTracker::new(snapshot);
        self
    }

    /// Records which input slot is on air (`u64::MAX`: none).
    pub(crate) fn set_active_input(&self, slot: u64) {
        self.stats.active_input.set(slot);
    }

    /// Sets the program number the selector follows on the input on air.
    pub(crate) fn set_input_pnr(&mut self, pnr: Option<u16>) {
        self.ctx.input_pnr = pnr;
    }

    /// Sets the slot of the first input on air (before any packet; not a switch).
    pub(crate) fn set_first_input(&mut self, input: usize) {
        self.ctx.input = input;
    }

    /// Replaces the pipeline between two input chunks (a processing change while the stream
    /// runs). What is pending goes out through the old stages first; they then leave their
    /// state in the carry (continuity counters, timeline) and the new stages continue from it,
    /// as after a restart. The selector starts on the program of the input on air at once
    /// when its PAT/PMT are known (`psi`), as on a hard switch to the same input.
    pub(crate) fn swap_pipeline(
        &mut self,
        pipeline: Pipeline,
        psi: Option<Arc<crate::analyzer::PsiSnapshot>>,
        now: Instant,
    ) {
        self.flush_pending();
        let mut old = std::mem::replace(&mut self.pipeline, pipeline);
        let input = self.ctx.input;
        let pnr = self.ctx.input_pnr;
        if let Some(carry) = &self.carry {
            carry.with(|state| {
                for stage in &mut old.stages {
                    stage.suspend(state);
                }
            });
        }
        drop(old);
        self.ctx = StageCtx::new(now, input);
        self.ctx.input_pnr = pnr;
        if let Some(align) = &mut self.align {
            align.pipeline_replaced();
        }
        if let Some(carry) = &self.carry {
            let ctx = &mut self.ctx;
            let stages = &mut self.pipeline.stages;
            carry.with(|state| {
                for stage in stages.iter_mut() {
                    stage.resume(state, ctx);
                }
            });
        }
        if psi.is_some() {
            self.switch_input(input, None, psi, None, now);
        }
    }

    /// The input on air got another slot index (inputs in front of it were added or removed
    /// while the stream runs); the input itself and the pipeline stay as they are.
    pub(crate) fn renumber_input(&mut self, input: usize) {
        self.ctx.input = input;
        self.set_active_input(input as u64);
    }

    /// Tells the pipeline that input `input` (with id `id`; `None`: the same input again) is on
    /// air from now on; `psi` is what is already known of its PAT/PMT, `splice` where it was
    /// spliced in (`None`: a hard cut).
    pub(crate) fn switch_input(
        &mut self,
        input: usize,
        id: Option<&str>,
        psi: Option<Arc<crate::analyzer::PsiSnapshot>>,
        splice: Option<SpliceInfo>,
        now: Instant,
    ) {
        self.ctx.now = now;
        self.ctx.input = input;
        self.ctx.input_psi = psi;
        self.ctx.splice = splice;
        if let Some(align) = &mut self.align {
            align.input_switched(id);
        }
        self.pipeline.input_switch(&mut self.ctx);
        self.ctx.input_psi = None;
        self.ctx.splice = None;
    }

    /// Like [`Self::ingest`], through the splice gate while there is one. While a content
    /// join is prepared the old input stops at its join point: from there on nothing of it goes
    /// in (and it does not count as delivering).
    pub(crate) fn ingest_gated(&mut self, chunk: &TsChunk, feed: &mut Feed, now: Instant) {
        if let Some(w) = &mut feed.join {
            if w.stopped().is_some() {
                return;
            }
            let n = w.scan(chunk);
            if n < chunk.packet_count() {
                self.last_input = Some(now);
                if n > 0 {
                    let head = TsChunk::new_unchecked(
                        chunk.data().slice(..n * gammity_ts::packet::TS_PACKET_SIZE),
                        chunk.recv(),
                    );
                    self.ingest_filtered(&head, feed, now);
                }
                return;
            }
        }
        self.last_input = Some(now);
        self.ingest_filtered(chunk, feed, now);
    }

    /// Runs a chunk of the input on air through the gate and the holdback into the pipeline.
    fn ingest_filtered(&mut self, chunk: &TsChunk, feed: &mut Feed, now: Instant) {
        if feed.gate.is_none() && feed.holdback.is_none() {
            self.ingest(chunk, now);
            return;
        }
        let mut filtered = Some(chunk.clone());
        if let Some(g) = &mut feed.gate {
            filtered = g.filter(chunk);
            if g.done() {
                feed.gate = None;
            }
        }
        if let (Some(h), Some(c)) = (&mut feed.holdback, &filtered) {
            filtered = h.filter(c);
        }
        if let Some(c) = filtered {
            self.ingest(&c, now);
        }
    }

    /// Runs one input chunk through the pipeline and publishes every full output chunk.
    pub(crate) fn ingest(&mut self, chunk: &TsChunk, now: Instant) {
        if !chunk.is_empty() {
            self.last_ingest = Some(now);
        }
        self.stats.input_chunks.inc();
        self.stats.input_packets.add(chunk.packet_count() as u64);
        self.ctx.now = now;
        self.pipeline
            .selector
            .select(chunk, &mut self.batch, &mut self.ctx);
        self.run_stages(chunk.recv(), now);
    }

    /// Runs the stage chain on the batch window, commits it and publishes full chunks.
    /// `recv` is the arrival time of the data in the window.
    fn run_stages(&mut self, recv: std::time::Instant, now: Instant) {
        let ctx = &mut self.ctx;
        for stage in &mut self.pipeline.stages {
            stage.process(&mut self.batch, ctx);
        }
        self.batch.commit();
        if !self.ctx.timeline_ledger.is_empty() || !self.ctx.timeline_pcr_ledger.is_empty() {
            match &mut self.align {
                Some(align) => align.ledger(
                    &mut self.ctx.timeline_ledger,
                    &mut self.ctx.timeline_pcr_ledger,
                ),
                None => {
                    self.ctx.timeline_ledger.clear();
                    self.ctx.timeline_pcr_ledger.clear();
                }
            }
        }
        if self.align.is_some() {
            // The buffer takes everything at once: it paces the output itself.
            self.flush_pending();
            self.play_due(now);
            return;
        }
        if self.batch.committed_len() > 0 && self.pending_recv.is_none() {
            self.pending_recv = Some(recv);
        }

        let mut emitted = false;
        while self.batch.committed_len() >= self.settings.chunk_packets {
            let r = self.pending_recv.take().unwrap_or(recv);
            self.publish(self.settings.chunk_packets, r);
            emitted = true;
        }
        if self.batch.committed_len() == 0 {
            self.pending_since = None;
            self.pending_recv = None;
        } else if emitted {
            // The remainder came from this window.
            self.pending_since = Some(now);
            self.pending_recv = Some(recv);
        } else {
            self.pending_since.get_or_insert(now);
        }
    }

    /// When the stage chain must run without input: [`TICK_GRACE`] after the earliest
    /// [`crate::PacketStage::next_wakeup`]. With steady input the stages run (and emit what is
    /// due) before this, so the timer only fires when input is slow or stalled.
    pub(crate) fn tick_deadline(&self) -> Option<Instant> {
        self.pipeline
            .stages
            .iter()
            .filter_map(|s| s.next_wakeup())
            .min()
            .map(|t| t + TICK_GRACE)
    }

    /// Runs the stage chain on an empty window when its tick deadline passed (so the PSI
    /// carousel keeps its interval without input). Returns true if it ran.
    pub(crate) fn tick_due(&mut self, now: Instant) -> bool {
        match self.tick_deadline() {
            Some(deadline) if deadline <= now => {
                self.stats.timer_ticks.inc();
                self.ctx.now = now;
                self.run_stages(std::time::Instant::now(), now);
                true
            }
            _ => false,
        }
    }

    /// When the playout buffer of an aligned stream has packets due (`None` without one).
    pub(crate) fn play_deadline(&self) -> Option<Instant> {
        self.align.as_ref().and_then(AlignRun::next_wake)
    }

    /// Plays what the playout buffer of an aligned stream has due at `now`.
    pub(crate) fn play_due(&mut self, now: Instant) {
        let Some(align) = &mut self.align else {
            return;
        };
        let chunk_packets = self.settings.chunk_packets;
        let (out, stats, psi) = (&self.out, &self.stats, &mut self.psi);
        align.play(now, |run| {
            let recv = std::time::Instant::now();
            for part in run.chunks(chunk_packets * gammity_ts::packet::TS_PACKET_SIZE) {
                let chunk = TsChunk::new_unchecked(bytes::Bytes::copy_from_slice(part), recv);
                stats.output_chunks.inc();
                stats.output_packets.add(chunk.packet_count() as u64);
                psi.observe(&chunk);
                out.send(chunk);
            }
        });
    }

    /// Follows the alignment settings, the plan and the input on air (`input`), and publishes
    /// the alignment status. Nothing without a playout buffer.
    pub(crate) fn align_poll(&mut self, now: Instant, input: Option<&str>) {
        if let Some(align) = &mut self.align {
            align.poll(now, input);
        }
    }

    /// The next instant the stream task has to wake up without input (flush or tick).
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        match (self.flush_deadline(), self.tick_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// When the pending partial chunk must be published, if there is one.
    pub(crate) fn flush_deadline(&self) -> Option<Instant> {
        self.pending_since.map(|t| t + self.settings.flush)
    }

    /// Publishes the pending partial chunk if its deadline passed. Returns true if it did.
    pub(crate) fn flush_due(&mut self, now: Instant) -> bool {
        match self.flush_deadline() {
            Some(deadline) if deadline <= now => {
                self.flush_pending();
                self.stats.timed_flushes.inc();
                true
            }
            _ => false,
        }
    }

    /// Publishes whatever is pending, regardless of the deadline.
    pub(crate) fn flush_pending(&mut self) {
        let recv = self.pending_recv.take();
        while self.batch.committed_len() > 0 {
            let n = self.batch.committed_len().min(self.settings.chunk_packets);
            self.publish(n, recv.unwrap_or_else(std::time::Instant::now));
        }
        self.pending_since = None;
    }

    fn publish(&mut self, packets: usize, recv: std::time::Instant) {
        if let Some(data) = self.batch.take_chunk(packets) {
            if let Some(align) = &mut self.align {
                self.stats
                    .aligned_packets
                    .add((data.len() / gammity_ts::packet::TS_PACKET_SIZE) as u64);
                align.push(&data, self.ctx.now);
                return;
            }
            let chunk = TsChunk::new_unchecked(data, recv);
            self.stats.output_chunks.inc();
            self.stats.output_packets.add(chunk.packet_count() as u64);
            self.psi.observe(&chunk);
            self.out.send(chunk);
        }
    }

    /// Processes the input chunks that are ready right now, at most `budget` of them, through
    /// the splice gate while there is one.
    pub(crate) fn drain_ready(
        &mut self,
        rx: &mut SourceBusRx,
        budget: usize,
        feed: &mut Feed,
    ) -> BurstOutcome {
        let mut out = BurstOutcome {
            processed: 0,
            exhausted: false,
            closed: false,
        };
        while out.processed < budget {
            match rx.try_recv() {
                Ok(chunk) => {
                    self.ingest_gated(&chunk, feed, Instant::now());
                    out.processed += 1;
                }
                Err(TryRecvError::Lagged(n)) => self.stats.input_lagged_chunks.add(n),
                Err(TryRecvError::Empty) => return out,
                Err(TryRecvError::Closed) => {
                    out.closed = true;
                    return out;
                }
            }
        }
        out.exhausted = true;
        out
    }
}

/// How often the failover controller evaluates the health of the inputs.
pub(crate) const CONTROL_TICK: Duration = Duration::from_millis(100);

/// The input on air counts as dead (the switch does not wait for the target's next keyframe)
/// when it delivered nothing for this long.
const OLD_DEAD_AFTER: Duration = Duration::from_millis(300);

/// When the old input is dead, the cut goes to the newest buffered keyframe if it is at most
/// this old; the buffered data from there goes out at once, so this bounds that burst (and
/// the extra delay it adds). An older keyframe is skipped for the next one.
const MAX_REPLAY: Duration = Duration::from_secs(1);

/// Preroll chunks taken per wake-up before the task yields.
const PREROLL_BUDGET: usize = 64;

/// Control steps between status publications when nothing happens (about a second).
const PUBLISH_EVERY: u32 = 10;

/// `StreamStats::active_input` while no input is on air.
const NO_INPUT: u64 = u64::MAX;

/// Everything the stream task needs; built by the supervisor on every (re)start.
#[derive(Debug)]
pub(crate) struct StreamTaskCtx {
    pub id: StreamId,
    pub inputs: Vec<InputSlotSpec>,
    pub backup: BackupHandle,
    pub pipeline: Pipeline,
    pub settings: StreamSettings,
    pub registry: SourceRegistry,
    pub out: StreamBusTx,
    pub stats: Arc<StreamStats>,
    pub psi: Arc<PsiSnapshot>,
    pub carry: StreamCarry,
    pub cancel: CancellationToken,
    /// New input sets from the supervisor (`None`: the inputs never change while it runs).
    pub live: Option<LiveLink>,
    /// The alignment of the stream (`None`: not aligned, today's path).
    pub align: Option<AlignHandle>,
}

/// The supervisor's side channel to a running stream task: new input sets, and the flag the
/// task sets when it ends because a new set cannot be applied while it runs (the runner then
/// starts it again at once, without backoff).
#[derive(Debug)]
pub(crate) struct LiveLink {
    pub rx: watch::Receiver<LiveInputs>,
    pub reconfigure: Arc<AtomicBool>,
    /// The processing generation of the pipeline the task runs with.
    pub processing: u64,
}

/// Waits for a new input set (never, without a live link).
async fn live_changed(live: &mut Option<LiveLink>) -> Option<LiveInputs> {
    match live {
        Some(link) => {
            if link.rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
            Some(link.rx.borrow_and_update().clone())
        }
        None => std::future::pending().await,
    }
}

/// Ends the task so the runner starts it again with the new inputs.
fn ask_restart(live: Option<&LiveLink>, id: &StreamId) {
    if let Some(link) = live {
        tracing::info!(stream = %id, "inputs changed where the stream cannot follow while it runs (input on air): restarting the stream task");
        link.reconfigure.store(true, Ordering::Release);
    }
}

/// A target input being warmed up: its subscription and what it delivered so far.
struct Preroll {
    input: usize,
    sub: SourceSubscription,
    buf: SpliceBuffer,
    /// Once a switch to this input is decided: the cut is made at the first random access
    /// point at or after this packet (unless the old input is dead).
    armed: Option<u64>,
}

/// Where the content join of a pending switch stands (aligned streams; see
/// [`Failover::join_step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinPhase {
    /// Not decided yet: the target is not ready, or the input on air gave no key yet.
    Undecided,
    /// No join for this switch (the inputs are not on one timeline, or it was given up): the
    /// usual cut.
    Off,
    /// The target leads: the input on air plays on until it reaches a join point the target
    /// has buffered.
    Lead,
    /// The target lags: the input on air stops at its next join point and the cut waits until
    /// the target delivers that point.
    Lag,
}

/// The content join of the pending switch to input `target`.
#[derive(Debug, Clone, Copy)]
struct Join {
    target: usize,
    phase: JoinPhase,
    /// Since when the join is in this phase (it is given up after the join window).
    since: Instant,
}

/// `a - b` for join keys of `kind` (PTS or PCR), the short way around the wrap.
fn key_diff(kind: JoinKind, a: u64, b: u64) -> i64 {
    match kind {
        JoinKind::Keyframe => crate::stream::splice::pts_diff(a, b),
        JoinKind::Packet => crate::stream::splice::pcr_diff(a, b),
    }
}

/// The join window in the ticks of the keys of `kind`.
fn join_ticks(kind: JoinKind, window: Duration) -> i64 {
    let ms = i64::try_from(window.as_millis()).unwrap_or(i64::MAX / 27_000);
    match kind {
        JoinKind::Keyframe => ms * 90,
        JoinKind::Packet => ms * 27_000,
    }
}

/// A switch that was made and waits for the first packet of the new input in the output.
struct Measure {
    from: Option<usize>,
    to: usize,
    reason: Option<SwitchReason>,
    /// The reason for people, when it differs from the display of `reason`.
    reason_text: Option<String>,
    /// The last packet of the old input went into the pipeline then.
    last_old: Option<Instant>,
    /// The cut was made then.
    cut_at: Instant,
    aligned: bool,
    /// The content of the two inputs was joined exactly.
    join: Option<JoinKind>,
    wait: Duration,
    /// Every input had failed: the switch is one more try, not news.
    quiet: bool,
}

/// Failover state of a running stream task: the controller, the input monitors and the
/// subscription the pipeline is fed from.
struct Failover {
    id: StreamId,
    inputs: Vec<InputSlotSpec>,
    backup: BackupHandle,
    registry: SourceRegistry,
    ctl: BackupController,
    monitors: Vec<Option<InputMonitor>>,
    probes: Vec<Option<HealthProbe>>,
    /// The input the pipeline is fed from.
    on_air: Option<usize>,
    /// Subscription of the input on air.
    sub: Option<SourceSubscription>,
    /// Gate after a splice, holdback while a cut is pending.
    feed: Feed,
    /// The input being warmed up for a switch.
    preroll: Option<Preroll>,
    /// The content join of the pending switch (aligned streams).
    join: Option<Join>,
    /// The elementary streams of the input on air, as last known.
    on_air_plan: Option<EsPlan>,
    /// The pipeline has been fed from an input before (a later activation is a switch).
    had_input: bool,
    /// A switch waiting for its target to be ready, since when.
    pending: Option<(usize, Instant)>,
    /// Why the controller picked its active input (the latest switch decision).
    reason: Option<SwitchReason>,
    /// `reason` for people, when it differs from its display (the external layer).
    reason_text: Option<String>,
    /// The sequence numbers of the external preference and timed override applied to the
    /// controller, with their sources.
    applied_pref: Option<(u64, String)>,
    applied_ovr: Option<(u64, String)>,
    /// A switch whose gap is being measured.
    measure: Option<Measure>,
    last_switch: Option<SwitchRecord>,
    /// Control steps until the status is published again without news.
    publish_in: u32,
    /// Standby inputs were being prepared at the last control step.
    preparing: bool,
    /// The input on air that delivered no data (`no_data`) at the last control step: when data
    /// comes back, the pipeline is told as for a switch to the same input, so the counters and
    /// the time base continue instead of showing the outage as errors.
    outage: Option<usize>,
    /// Cancels the input monitors when the stream task ends.
    cancel: CancellationToken,
}

/// The log label of a content join.
fn join_label(join: Option<JoinKind>) -> &'static str {
    match join {
        Some(JoinKind::Keyframe) => "keyframe",
        Some(JoinKind::Packet) => "packet",
        None => "none",
    }
}

/// The cause label of a switch reason (metrics, events).
fn cause_label(reason: Option<SwitchReason>) -> &'static str {
    match reason {
        Some(SwitchReason::Failover(_)) => "failover",
        Some(SwitchReason::Return) => "return",
        Some(SwitchReason::Manual) => "manual",
        Some(SwitchReason::Recovered) => "recovered",
        Some(SwitchReason::Maintenance) => "maintenance",
        Some(SwitchReason::Advice) => "hook",
        Some(SwitchReason::Override) => "override",
        Some(SwitchReason::OverrideEnd) => "override_end",
        Some(SwitchReason::Start) | None => "start",
    }
}

impl Failover {
    fn new(
        id: StreamId,
        inputs: Vec<InputSlotSpec>,
        backup: BackupHandle,
        registry: SourceRegistry,
        cancel: &CancellationToken,
    ) -> Self {
        let descs: Vec<InputDesc> = inputs
            .iter()
            .map(|s| InputDesc {
                priority: s.priority,
                initial_delay: s.initial_delay,
            })
            .collect();
        let mut ctl = BackupController::new(&descs, backup.policy());
        let manual = backup.manual();
        ctl.set_manual(manual.and_then(|m| inputs.iter().position(|s| s.id == m)));
        // The initial manual selection is not news.
        ctl.take_events();
        let n = inputs.len();
        let mut failover = Self {
            id,
            inputs,
            backup,
            registry,
            ctl,
            monitors: (0..n).map(|_| None).collect(),
            probes: vec![None; n],
            on_air: None,
            sub: None,
            feed: Feed::default(),
            preroll: None,
            join: None,
            on_air_plan: None,
            had_input: false,
            pending: None,
            reason: None,
            reason_text: None,
            applied_pref: None,
            applied_ovr: None,
            measure: None,
            last_switch: None,
            publish_in: 0,
            preparing: false,
            outage: None,
            cancel: cancel.child_token(),
        };
        failover.apply_external();
        failover
    }

    /// Applies what changed in the external layer of the handle (preference, timed override)
    /// to the controller. Input ids that the stream does not have are left out.
    fn apply_external(&mut self) {
        let ext = self.backup.external();
        let index = |id: &str| self.inputs.iter().position(|s| s.id == id);
        let pref_seq = ext.preference.as_ref().map(|s| s.seq);
        if pref_seq != self.applied_pref.as_ref().map(|a| a.0) {
            match &ext.preference {
                Some(s) => {
                    let p = &s.value;
                    let prefer = p.prefer.as_deref().and_then(index);
                    let avoid: BTreeSet<usize> =
                        p.avoid.iter().filter_map(|id| index(id)).collect();
                    self.ctl.set_preference(prefer, &avoid, p.until.into_std());
                    self.applied_pref = Some((s.seq, p.source.clone()));
                }
                None => {
                    self.ctl.clear_preference();
                    self.applied_pref = None;
                }
            }
        }
        let ovr_seq = ext.timed_override.as_ref().map(|s| s.seq);
        if ovr_seq != self.applied_ovr.as_ref().map(|a| a.0) {
            match &ext.timed_override {
                Some(s) => {
                    let o = &s.value;
                    match index(&o.input) {
                        Some(i) => {
                            self.ctl
                                .set_override(i, o.from.into_std(), o.until.into_std());
                        }
                        None => {
                            tracing::warn!(stream = %self.id, input = %o.input, source = %o.source, "timed override for an input the stream does not have: ignored");
                            self.ctl.clear_override();
                        }
                    }
                    self.applied_ovr = Some((s.seq, o.source.clone()));
                }
                None => {
                    self.ctl.clear_override();
                    self.applied_ovr = None;
                }
            }
        }
    }

    /// The text of a switch reason; the external layer names its source.
    fn reason_text(&self, reason: SwitchReason) -> String {
        let source = |a: &Option<(u64, String)>| {
            a.as_ref().map(|(_, s)| s.clone()).filter(|s| !s.is_empty())
        };
        match reason {
            SwitchReason::Advice => source(&self.applied_pref),
            SwitchReason::Override => source(&self.applied_ovr),
            SwitchReason::OverrideEnd => source(&self.applied_ovr).map(|s| format!("end of {s}")),
            _ => None,
        }
        .unwrap_or_else(|| reason.to_string())
    }

    /// Applies a new input set while the stream runs (`ApplyPlan::ReconcileInputs`): inputs
    /// that stay the same ([`same_input`]) keep their monitor, health and index mapping;
    /// changed and new inputs start fresh (when the controller wants them), removed ones stop.
    /// The input on air, the subscription, the pipeline and the stream bus are untouched.
    ///
    /// Returns false, and changes nothing, when the input on air or the controller's active
    /// input is not kept: then the stream task has to restart.
    fn reconcile_inputs(&mut self, mut new: Vec<InputSlotSpec>, core: &mut StreamCore) -> bool {
        let kept: Vec<Option<usize>> = new
            .iter()
            .map(|n| self.inputs.iter().position(|o| same_input(o, n)))
            .collect();
        let remap = |old: usize| kept.iter().position(|k| *k == Some(old));
        let on_air = match self.on_air {
            Some(o) => match remap(o) {
                Some(n) => Some(n),
                None => return false,
            },
            None => None,
        };
        let descs: Vec<InputDesc> = new
            .iter()
            .map(|s| InputDesc {
                priority: s.priority,
                initial_delay: s.initial_delay,
            })
            .collect();
        if !self.ctl.reconcile(&descs, &kept) {
            return false;
        }
        let mut monitors = Vec::with_capacity(new.len());
        let mut probes = Vec::with_capacity(new.len());
        for (slot, k) in new.iter_mut().zip(&kept) {
            match k {
                Some(o) => {
                    // The running monitor feeds the analyzer of the old slot.
                    slot.analyzer = self.inputs[*o].analyzer.clone();
                    monitors.push(self.monitors[*o].take());
                    probes.push(self.probes[*o].take());
                }
                None => {
                    monitors.push(None);
                    probes.push(None);
                }
            }
        }
        let added = kept.iter().filter(|k| k.is_none()).count();
        let removed = self.inputs.len() + added - new.len();
        // Dropping the old vectors stops the monitors of the inputs that are gone.
        self.monitors = monitors;
        self.probes = probes;
        if let Some(p) = self.preroll.as_mut() {
            match remap(p.input) {
                Some(n) => p.input = n,
                None => self.preroll = None,
            }
        }
        self.pending = self
            .pending
            .and_then(|(t, since)| remap(t).map(|n| (n, since)));
        self.measure = self.measure.take().and_then(|mut m| {
            m.to = remap(m.to)?;
            m.from = m.from.and_then(remap);
            Some(m)
        });
        if let Some(n) = on_air
            && Some(n) != self.on_air
        {
            core.renumber_input(n);
        }
        self.on_air = on_air;
        self.inputs = new;
        // A stream that has a backup input now needs the holdback around a cut.
        if self.feed.holdback.is_none()
            && let Some(plan) = &self.on_air_plan
        {
            self.feed.holdback = self.holdback_for(plan);
        }
        tracing::info!(stream = %self.id, added, removed, inputs = self.inputs.len(), "inputs updated while the stream runs");
        self.publish_in = 0;
        true
    }

    /// Puts a pipeline built from new processing settings in place of the running one (see
    /// [`StreamCore::swap_pipeline`]); the input on air stays subscribed.
    fn swap_pipeline(&mut self, core: &mut StreamCore, pipeline: Pipeline, now: Instant) {
        let psi = self.on_air.and_then(|i| {
            let slot = &self.inputs[i];
            slot.analyzer
                .psi()
                .filter(|psi| health::program_known(psi, slot.pnr))
        });
        core.swap_pipeline(pipeline, psi, now);
        // The holdback and gate belong to the old stages' view of the program.
        self.feed = Feed::default();
        self.on_air_plan = None;
        tracing::info!(stream = %self.id, "processing updated while the stream runs");
    }

    /// The holdback for the input on air with elementary streams `plan`: only a stream with a
    /// backup input needs one (see [`Holdback`]).
    fn holdback_for(&self, plan: &EsPlan) -> Option<Holdback> {
        (self.inputs.len() > 1).then(|| Holdback::new(plan))
    }

    fn input_id(&self, i: usize) -> String {
        self.inputs.get(i).map(|s| s.id.clone()).unwrap_or_default()
    }

    /// The id of the input on air.
    fn on_air_id(&self) -> Option<&str> {
        self.on_air
            .and_then(|i| self.inputs.get(i))
            .map(|s| s.id.as_str())
    }

    /// Data of the input on air arrived after it had delivered nothing for the `no_data` window
    /// (a lost lock, a source that reconnected): the source continues with counters and a clock
    /// of its own, so the pipeline treats it like a switch to the same input. The counters
    /// continue, and the PCR PID carries a `discontinuity_indicator` (TR 101 290 1.4 and 2.3.b
    /// stay quiet and receivers resync). Without a backup there is no switch that would do it.
    fn resume_after_outage(&mut self, core: &mut StreamCore, now: Instant) {
        let Some(i) = self.outage.take() else {
            return;
        };
        if self.on_air != Some(i) {
            return;
        }
        let slot = &self.inputs[i];
        let psi = slot
            .analyzer
            .psi()
            .filter(|psi| health::program_known(psi, slot.pnr));
        core.switch_input(i, None, psi, None, now);
        tracing::info!(stream = %self.id, input = %slot.id, "input resumed after an outage: counters and time base marked");
    }

    fn set_manual(&mut self, manual: Option<String>) {
        let index = manual.and_then(|m| self.inputs.iter().position(|s| s.id == m));
        self.ctl.set_manual(index);
    }

    /// One control step: measure, decide, start/stop inputs, move the pipeline.
    fn step(&mut self, core: &mut StreamCore, now: Instant) -> Result<(), StreamError> {
        // Inputs whose source is in maintenance (set by the cluster, runtime state only).
        let avoid = self.backup.avoided();
        let avoided: Vec<bool> = self.inputs.iter().map(|s| avoid.contains(&s.id)).collect();
        self.ctl.set_avoided(&avoided);
        let wall = now.into_std();
        let low_bitrate = self.ctl.policy().low_bitrate;
        let no_data_after = self.ctl.policy().no_data_after;
        for i in 0..self.inputs.len() {
            if !self.ctl.wants_running(i) {
                continue;
            }
            if let Some(probe) = &mut self.probes[i] {
                let slot = &self.inputs[i];
                let mut sample = HealthSample::read(&slot.analyzer, slot.pnr);
                if let Some(signal) = &slot.health {
                    sample = sample.with_signal(signal, self.on_air == Some(i));
                }
                probe.set_low_bitrate(low_bitrate);
                probe.set_no_data_after(no_data_after.unwrap_or(slot.no_data_after));
                let cond = probe.update(sample, wall);
                if cond.no_data && self.on_air == Some(i) && core.last_input().is_some() {
                    self.outage = Some(i);
                }
                let since = probe.no_data_since(wall).filter(|_| cond.no_data);
                self.ctl.report_since(i, cond, since.unwrap_or(wall), wall);
                self.ctl.report_stall(i, probe.stalled_since(wall));
            }
        }
        self.ctl.tick(wall);
        for i in 0..self.inputs.len() {
            let want = self.ctl.wants_running(i);
            if want && self.monitors[i].is_none() {
                let slot = &self.inputs[i];
                self.monitors[i] = Some(InputMonitor::spawn(
                    &self.registry,
                    Arc::clone(&slot.source),
                    slot.demand.clone(),
                    slot.analyzer.clone(),
                    &self.cancel,
                ));
                self.probes[i] = Some(HealthProbe::new(
                    HealthSample::read(&slot.analyzer, slot.pnr),
                    wall,
                ));
            } else if !want && self.monitors[i].is_some() {
                self.monitors[i] = None;
                self.probes[i] = None;
            }
        }
        let events = self.ctl.take_events();
        let news = !events.is_empty();
        for event in events {
            self.on_event(event);
        }
        let preparing = self.ctl.snapshot(wall).preparing;
        if preparing != self.preparing {
            self.preparing = preparing;
            if preparing && !self.ctl.all_failed() {
                let c = self.ctl.active_conditions().unwrap_or_default();
                tracing::info!(stream = %self.id, no_data = c.no_data, no_psi = c.no_psi, cc_errors = c.cc_errors, low_bitrate = c.low_bitrate, "active input degraded or failing: warming up the standby input");
            }
        }
        if let Some(i) = self.on_air {
            let slot = &self.inputs[i];
            if let Some(plan) = slot
                .analyzer
                .psi()
                .and_then(|psi| EsPlan::from_psi(&psi, slot.pnr))
            {
                if self.feed.holdback.is_none() || self.on_air_plan.as_ref() != Some(&plan) {
                    self.feed.holdback = self.holdback_for(&plan);
                }
                self.on_air_plan = Some(plan);
            }
        }
        self.manage_preroll(wall)?;
        self.sync_air();
        let on_air = self.on_air;
        self.move_pipeline(core, now)?;
        // The published state changes with events and switches; otherwise only the "since"
        // durations move, which are whole seconds: publish about once a second.
        self.publish_in = self.publish_in.saturating_sub(1);
        if news || on_air != self.on_air || self.publish_in == 0 {
            self.publish(wall);
            self.publish_in = PUBLISH_EVERY;
        }
        Ok(())
    }

    /// The input that should be warmed up: the target of a pending switch, else the input
    /// the controller prepares for a likely switch.
    fn preroll_target(&self, wall: std::time::Instant) -> Option<usize> {
        let target = self.ctl.active();
        if self.had_input && target.is_some() && target != self.on_air {
            return target;
        }
        self.ctl
            .standby_target(wall)
            .filter(|&t| Some(t) != self.on_air)
    }

    /// Starts, keeps or stops the preroll so it follows [`Self::preroll_target`]. A preroll
    /// needs a running input with known PAT/PMT; when the program plan changes it starts over.
    fn manage_preroll(&mut self, wall: std::time::Instant) -> Result<(), StreamError> {
        let Some(t) = self.preroll_target(wall) else {
            self.preroll = None;
            return Ok(());
        };
        if !self.ctl.wants_running(t) || self.monitors[t].is_none() {
            self.preroll = None;
            return Ok(());
        }
        let slot = &self.inputs[t];
        let plan = slot
            .analyzer
            .psi()
            .and_then(|psi| EsPlan::from_psi(&psi, slot.pnr));
        if let Some(p) = &self.preroll
            && (p.input != t || plan.as_ref() != Some(p.buf.plan()))
        {
            self.preroll = None;
        }
        if self.preroll.is_none()
            && let Some(plan) = plan
        {
            let sub = self.registry.subscribe(&slot.source, slot.demand.clone())?;
            tracing::debug!(stream = %self.id, input = %slot.id, "warming up input");
            self.preroll = Some(Preroll {
                input: t,
                sub,
                buf: SpliceBuffer::new(plan),
                armed: None,
            });
        }
        Ok(())
    }

    /// Tells the sources which of them are used: the one on air, and the target of a switch
    /// that has been decided (it is about to be used). Every other running input is a standby
    /// whose sources only log at debug level. Warming up a standby that is merely being
    /// prepared does not make it loud.
    fn sync_air(&mut self) {
        let target = self.ctl.active();
        let switching = self.had_input && target != self.on_air;
        if let Some(p) = self.preroll.as_mut() {
            p.sub.set_on_air(switching && target == Some(p.input));
        }
        if let Some(sub) = self.sub.as_mut() {
            sub.set_on_air(true);
        }
    }

    /// Whether health changes of `input` are news: it is on air, or a switch to it has been
    /// decided. Everything else is a standby, which stays out of the log above debug level.
    fn is_in_use(&self, input: usize) -> bool {
        Some(input) == self.on_air || Some(input) == self.ctl.active()
    }

    /// Moves the pipeline to the controller's active input: at once for the first input,
    /// otherwise once the target is ready (see [`crate::stream::splice`]), at the latest
    /// after the policy's `max_wait`.
    fn move_pipeline(&mut self, core: &mut StreamCore, now: Instant) -> Result<(), StreamError> {
        let target = self.ctl.active();
        if target == self.on_air {
            if self.pending.take().is_some() {
                tracing::debug!(stream = %self.id, "switch cancelled: the input on air is chosen again");
            }
            self.end_join();
            if self.sub.is_none()
                && let Some(i) = self.on_air
            {
                // The source bus of the input on air closed: subscribe again.
                let slot = &self.inputs[i];
                let mut sub = self.registry.subscribe(&slot.source, slot.demand.clone())?;
                sub.set_on_air(true);
                self.sub = Some(sub);
                self.feed.gate = None;
            }
            return Ok(());
        }
        let Some(t) = target else {
            // Every input failed and the policy says stop.
            core.flush_pending();
            self.sub = None;
            self.feed.gate = None;
            self.on_air = None;
            self.pending = None;
            core.set_active_input(NO_INPUT);
            return Ok(());
        };
        let since = match self.pending {
            Some((p, since)) if p == t => since,
            _ => {
                self.pending = Some((t, now));
                now
            }
        };
        if !self.had_input {
            // The first input on air is not a switch: it goes on air at once.
            let slot = &self.inputs[t];
            let sub = self.registry.subscribe(&slot.source, slot.demand.clone())?;
            core.set_input_pnr(slot.pnr);
            // The stages must know which slot it is (per-input settings such as
            // descrambling).
            core.set_first_input(t);
            self.on_air_plan = None;
            self.go_on_air(core, t, sub, None, (false, None), now, since);
            return Ok(());
        }
        let timing = self.ctl.policy().switch;
        let waited = now.saturating_duration_since(since);
        let old_dead = self.sub.is_none()
            || core
                .last_input()
                .is_none_or(|at| now.saturating_duration_since(at) >= OLD_DEAD_AFTER);
        if self.preroll.as_ref().is_some_and(|p| p.input == t)
            && core.join_window().is_some()
            && self.join_step(core, now)?
        {
            return Ok(());
        }
        if let Some(p) = self.preroll.as_mut().filter(|p| p.input == t) {
            // The old input stays on air until the target's next keyframe from now on (a
            // keyframe buffered before the decision is in the past).
            let armed = *p.armed.get_or_insert(p.buf.end());
            if p.buf.ready(now, timing.settle) {
                if old_dead {
                    // Nothing to bridge: go to the newest keyframe right away, unless that is
                    // too old to replay; then the next one is taken as it arrives.
                    match p.buf.latest_point() {
                        Some(point) if now.saturating_duration_since(point.at) <= MAX_REPLAY => {
                            return self.cut(core, Some(point), now, since);
                        }
                        Some(point) if point.index >= armed => p.armed = Some(point.index + 1),
                        _ => {}
                    }
                } else if let Some(point) = p.buf.point_from(armed) {
                    return self.cut(core, Some(point), now, since);
                }
            }
            if waited >= timing.max_wait {
                let point = p.buf.latest_point();
                return self.cut(core, point, now, since);
            }
            return Ok(());
        }
        if waited >= timing.max_wait {
            // No preroll (the target's PAT/PMT never became known): a hard switch.
            let slot = &self.inputs[t];
            let sub = self.registry.subscribe(&slot.source, slot.demand.clone())?;
            core.set_input_pnr(slot.pnr);
            core.flush_pending();
            let psi = slot
                .analyzer
                .psi()
                .filter(|psi| health::program_known(psi, slot.pnr));
            core.switch_input(t, Some(&slot.id), psi, None, now);
            self.feed = Feed::default();
            // The plan of the new input comes with the next control step.
            self.on_air_plan = None;
            self.go_on_air(core, t, sub, None, (false, None), now, since);
        }
        Ok(())
    }

    /// Gives up the content join of the pending switch: the input on air goes into the pipeline
    /// again (unless the cut follows) and the target's buffer is trimmed as usual.
    fn end_join(&mut self) {
        self.join = None;
        self.feed.join = None;
        if let Some(p) = self.preroll.as_mut() {
            p.buf.hold_from(None);
        }
    }

    /// After a chunk of the input on air went in: when it stopped at its join point, the cut
    /// follows as soon as the target has that point.
    fn on_air_ingested(&mut self, core: &mut StreamCore, now: Instant) -> Result<(), StreamError> {
        let stopped = self
            .feed
            .join
            .as_ref()
            .is_some_and(|w| w.stopped().is_some());
        if stopped && self.pending.is_some() {
            self.join_step(core, now)?;
        }
        Ok(())
    }

    /// The content join of the pending switch of an aligned stream. When the target carries the
    /// same timeline as the input on air (the same keyframes with the same PTS, or the same
    /// transport with the same PCR), the input on air is stopped right before a join point and
    /// the target starts at the same point (see [`JoinWatch`]), so no content repeats and none
    /// is skipped:
    ///
    /// - the target leads: the input on air plays on until it reaches a join point the target
    ///   has buffered (the target keeps its data from there), then the cut replays the target
    ///   from that point at once; the playout buffer places it by its content;
    /// - the target lags (or is level): the input on air stops at its next join point and the
    ///   cut waits until the target delivers that point; the playout buffer bridges the wait
    ///   when it holds enough (see `cover_backups`).
    ///
    /// Inputs further apart than the join window (the buffer's maximum), or not on one
    /// timeline, get the usual cut; so does a join that does not come about within the window.
    /// Returns whether the join decides the switch (it waits, or the cut was made).
    fn join_step(&mut self, core: &mut StreamCore, now: Instant) -> Result<bool, StreamError> {
        let Some((t, since)) = self.pending else {
            return Ok(false);
        };
        let Some(window) = core.join_window() else {
            return Ok(false);
        };
        if self.join.is_none_or(|j| j.target != t) {
            self.end_join();
            self.join = Some(Join {
                target: t,
                phase: JoinPhase::Undecided,
                since: now,
            });
        }
        let Some(join) = self.join else {
            return Ok(false);
        };
        let old_dead = self.sub.is_none()
            || core
                .last_input()
                .is_none_or(|at| now.saturating_duration_since(at) >= OLD_DEAD_AFTER);
        let timing = self.ctl.policy().switch;
        let expired = now.saturating_duration_since(join.since) > window;
        let off = |this: &mut Option<Join>| {
            if let Some(j) = this.as_mut() {
                j.phase = JoinPhase::Off;
            }
            Ok(false)
        };
        let Some(p) = self.preroll.as_mut().filter(|p| p.input == t) else {
            return Ok(false);
        };
        match join.phase {
            JoinPhase::Off => Ok(false),
            JoinPhase::Undecided => {
                if old_dead || now.saturating_duration_since(join.since) >= timing.max_wait {
                    self.feed.join = None;
                    return off(&mut self.join);
                }
                let Some(kind) = p.buf.join_kind() else {
                    return Ok(true);
                };
                let Some(plan) = self.on_air_plan.as_ref() else {
                    self.feed.join = None;
                    return off(&mut self.join);
                };
                if self.feed.join.as_ref().is_none_or(|w| w.kind() != kind) {
                    self.feed.join = Some(JoinWatch::new(plan, kind));
                }
                let Some(w) = self.feed.join.as_mut() else {
                    return Ok(true);
                };
                if !p.buf.ready_to_join(kind, now, timing.settle) {
                    return Ok(true);
                }
                let Some(last) = w.last() else {
                    return Ok(true);
                };
                let points = p.buf.join_points(kind);
                let win = join_ticks(kind, window);
                let ahead: Vec<(u64, u64)> = points
                    .iter()
                    .copied()
                    .filter(|&(_, k)| key_diff(kind, k, last) > 0)
                    .collect();
                let phase = match (ahead.first(), points.last()) {
                    (Some(&(_, key)), _) if key_diff(kind, key, last) <= win => {
                        p.buf.hold_all();
                        w.set_want(JoinWant::Keys(ahead.iter().map(|a| a.1).collect()));
                        JoinPhase::Lead
                    }
                    (None, Some(&(_, newest))) if key_diff(kind, last, newest) <= win => {
                        w.set_want(JoinWant::Next);
                        JoinPhase::Lag
                    }
                    _ => {
                        self.feed.join = None;
                        return off(&mut self.join);
                    }
                };
                tracing::debug!(stream = %self.id, input = %self.inputs[t].id, ?kind, ?phase, "switch joins the content of the inputs");
                self.join = Some(Join {
                    target: t,
                    phase,
                    since: now,
                });
                Ok(true)
            }
            JoinPhase::Lead | JoinPhase::Lag => {
                let Some(w) = self.feed.join.as_mut() else {
                    return off(&mut self.join);
                };
                let kind = w.kind();
                let points = p.buf.join_points(kind);
                if let Some(key) = w.stopped() {
                    if let Some(&(index, _)) = points.iter().find(|&&(_, k)| k == key) {
                        self.cut_join(core, kind, index, now, since)?;
                        return Ok(true);
                    }
                    // The target passed the point without it, or the wait is over: the input
                    // on air stays stopped and the usual cut follows.
                    let passed = points.iter().any(|&(_, k)| key_diff(kind, k, key) > 0);
                    if join.phase == JoinPhase::Lead || passed || expired {
                        tracing::debug!(stream = %self.id, "content join given up: the usual cut follows");
                        p.buf.hold_from(None);
                        return off(&mut self.join);
                    }
                    return Ok(true);
                }
                if old_dead || expired {
                    tracing::debug!(stream = %self.id, "content join given up: the usual cut follows");
                    self.feed.join = None;
                    p.buf.hold_from(None);
                    return off(&mut self.join);
                }
                if join.phase == JoinPhase::Lead
                    && let Some(last) = w.last()
                {
                    let keys = points
                        .iter()
                        .map(|p| p.1)
                        .filter(|&k| key_diff(kind, k, last) > 0)
                        .collect();
                    w.set_want(JoinWant::Keys(keys));
                }
                Ok(true)
            }
        }
    }

    /// Takes the chunks the preroll has ready; cuts when an armed switch finds its keyframe.
    fn on_preroll_chunk(
        &mut self,
        core: &mut StreamCore,
        chunk: TsChunk,
        now: Instant,
    ) -> Result<(), StreamError> {
        let Some(p) = self.preroll.as_mut() else {
            return Ok(());
        };
        p.buf.push(chunk, now);
        for _ in 1..PREROLL_BUDGET {
            match p.sub.rx().try_recv() {
                Ok(chunk) => p.buf.push(chunk, now),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Lagged(_)) => {
                    // Data is missing: start over.
                    let plan = p.buf.plan().clone();
                    p.buf = SpliceBuffer::new(plan);
                    p.armed = None;
                }
                Err(TryRecvError::Closed) => {
                    self.preroll = None;
                    return Ok(());
                }
            }
        }
        let Some((t, since)) = self.pending else {
            return Ok(());
        };
        if self.preroll.as_ref().is_some_and(|p| p.input == t)
            && core.join_window().is_some()
            && self.join_step(core, now)?
        {
            return Ok(());
        }
        let settle = self.ctl.policy().switch.settle;
        let Some(p) = self.preroll.as_mut().filter(|p| p.input == t) else {
            return Ok(());
        };
        let Some(point) = p.armed.and_then(|a| p.buf.point_from(a)) else {
            return Ok(());
        };
        if p.buf.ready(now, settle) {
            return self.cut(core, Some(point), now, since);
        }
        // Too early (not settled): wait for the keyframe after this one.
        p.armed = Some(p.buf.end());
        Ok(())
    }

    /// Cuts over to the preroll's input at `point` (`None`: a hard cut at the live edge).
    fn cut(
        &mut self,
        core: &mut StreamCore,
        point: Option<CutPoint>,
        now: Instant,
        since: Instant,
    ) -> Result<(), StreamError> {
        let Some(p) = self.preroll.take() else {
            return Ok(());
        };
        let (data, gate, info) = p.buf.splice(point, core.audio_lead());
        let info = point.map(|_| info);
        self.cut_over(core, p, data, Some(gate), info, now, since);
        Ok(())
    }

    /// Cuts over to the preroll's input at its join point `index` of `kind`: the input on air
    /// stopped right before the same point (see [`JoinWatch`]).
    fn cut_join(
        &mut self,
        core: &mut StreamCore,
        kind: JoinKind,
        index: u64,
        now: Instant,
        since: Instant,
    ) -> Result<(), StreamError> {
        let Some(p) = self.preroll.take() else {
            return Ok(());
        };
        let ends = self
            .feed
            .join
            .as_ref()
            .map(JoinWatch::audio_ends)
            .unwrap_or_default();
        let Some((data, gate, info)) = p.buf.splice_join(kind, index, core.audio_lead(), &ends)
        else {
            self.preroll = Some(p);
            return Ok(());
        };
        if kind == JoinKind::Packet
            && let Some(h) = self.feed.holdback.as_mut()
        {
            // The new input continues every PES the old one started: what is held goes out.
            let held = h.release_all();
            if !held.is_empty() {
                core.ingest(
                    &TsChunk::new_unchecked(bytes::Bytes::from(held), now.into_std()),
                    now,
                );
            }
        }
        self.cut_over(core, p, data, gate, Some(info), now, since);
        Ok(())
    }

    /// Puts the preroll's input on air: `data` (from the cut on) goes into the pipeline, the
    /// live packets after it through `gate`; `info` is where it was spliced in (`None`: a hard
    /// cut at the live edge).
    #[allow(clippy::too_many_arguments)]
    fn cut_over(
        &mut self,
        core: &mut StreamCore,
        p: Preroll,
        data: bytes::Bytes,
        gate: Option<SpliceGate>,
        info: Option<SpliceInfo>,
        now: Instant,
        since: Instant,
    ) {
        let t = p.input;
        self.on_air_plan = Some(p.buf.plan().clone());
        let slot = &self.inputs[t];
        let psi = slot
            .analyzer
            .psi()
            .filter(|psi| health::program_known(psi, slot.pnr));
        core.set_input_pnr(slot.pnr);
        let last_old = core.last_ingest();
        core.flush_pending();
        core.switch_input(t, Some(&slot.id), psi, info, now);
        if !data.is_empty() {
            core.ingest(&TsChunk::new_unchecked(data, now.into_std()), now);
        }
        self.feed.gate = gate.filter(|g| !g.done());
        // The held tail of the old input is incomplete: it never goes out.
        self.feed.holdback = self.holdback_for(p.buf.plan());
        let aligned = info.is_some_and(|i| i.aligned);
        let join = info.and_then(|i| i.join);
        self.go_on_air(core, t, p.sub, last_old, (aligned, join), now, since);
    }

    /// Bookkeeping once input `t` feeds the pipeline from `sub`.
    #[allow(clippy::too_many_arguments)]
    fn go_on_air(
        &mut self,
        core: &mut StreamCore,
        t: usize,
        sub: SourceSubscription,
        last_old: Option<Instant>,
        (aligned, join): (bool, Option<JoinKind>),
        now: Instant,
        since: Instant,
    ) {
        let first = !self.had_input;
        self.end_join();
        self.measure = Some(Measure {
            from: self.on_air,
            to: t,
            reason: self.reason.take(),
            reason_text: self.reason_text.take(),
            last_old: if first { None } else { last_old },
            cut_at: now,
            aligned,
            join,
            wait: now.saturating_duration_since(since),
            quiet: self.ctl.all_failed(),
        });
        let mut sub = sub;
        // The source now feeds the output: it logs its own trouble at normal levels.
        sub.set_on_air(true);
        self.sub = Some(sub);
        self.on_air = Some(t);
        self.had_input = true;
        self.pending = None;
        core.set_active_input(t as u64);
        self.finish_measure(core);
    }

    /// Completes the measurement of the last switch once the new input reached the output:
    /// logs it, records it as the last switch and sends the `input_switch` event.
    fn finish_measure(&mut self, core: &StreamCore) {
        let Some(m) = &self.measure else { return };
        let Some(first_new) = core.last_ingest().filter(|&at| at >= m.cut_at) else {
            return;
        };
        let Some(m) = self.measure.take() else { return };
        let from = m.from.map(|i| self.input_id(i));
        let to = self.input_id(m.to);
        let metrics = SwitchMetrics {
            cause: cause_label(m.reason),
            gap_us: m.last_old.map(|old| {
                u64::try_from(first_new.saturating_duration_since(old).as_micros())
                    .unwrap_or(u64::MAX)
            }),
            keyframe_aligned: m.aligned,
            wait_ms: u64::try_from(m.wait.as_millis()).unwrap_or(u64::MAX),
        };
        let reason = m.reason_text.clone().unwrap_or_else(|| {
            m.reason
                .map_or_else(|| SwitchReason::Start.to_string(), |r| r.to_string())
        });
        self.last_switch = Some(SwitchRecord {
            from: from.clone(),
            to: to.clone(),
            reason: reason.clone(),
            at_ms: unix_ms(),
            metrics: (!m.quiet).then_some(metrics),
        });
        let gap_ms = metrics.gap_ms();
        let from_log = from.as_deref().unwrap_or("-");
        if m.quiet {
            // Trying the inputs one by one while none delivers: not news every time.
            tracing::debug!(stream = %self.id, from = from_log, to = %to, "input selected");
            return;
        }
        match (m.reason, gap_ms) {
            (Some(SwitchReason::Failover(_)), Some(gap)) => {
                tracing::warn!(stream = %self.id, from = from_log, to = %to, reason = %reason, gap_ms = gap, keyframe_aligned = m.aligned, wait_ms = metrics.wait_ms, "input switch");
            }
            (_, Some(gap)) if m.join.is_some() => {
                let join = join_label(m.join);
                tracing::info!(stream = %self.id, from = from_log, to = %to, reason = %reason, gap_ms = gap, keyframe_aligned = m.aligned, join, wait_ms = metrics.wait_ms, "input switch");
            }
            (_, Some(gap)) => {
                tracing::info!(stream = %self.id, from = from_log, to = %to, reason = %reason, gap_ms = gap, keyframe_aligned = m.aligned, wait_ms = metrics.wait_ms, "input switch");
            }
            (_, None) => {
                tracing::info!(stream = %self.id, from = from_log, to = %to, reason = %reason, "input on air");
            }
        }
        let text = match gap_ms {
            Some(_) if m.join == Some(JoinKind::Keyframe) => {
                format!("{reason}; content joined at a keyframe")
            }
            Some(_) if m.join == Some(JoinKind::Packet) => {
                format!("{reason}; content joined at a PCR packet")
            }
            Some(gap) if m.aligned => format!("{reason}; gap {gap} ms, at a keyframe"),
            Some(gap) => format!("{reason}; gap {gap} ms, not at a keyframe"),
            None => reason,
        };
        self.backup.events().send(StreamEvent {
            stream: self.id.clone(),
            kind: StreamEventKind::InputSwitch,
            input: Some(to),
            from,
            reason: text,
            at_ms: unix_ms(),
            switch: Some(metrics),
        });
    }

    fn on_event(&mut self, event: BackupEvent) {
        if let BackupEvent::Switch { from, to, reason } = event {
            // The switch itself happens (and is reported) when the target is ready.
            self.reason = Some(reason);
            let text = self.reason_text(reason);
            if !self.ctl.all_failed() {
                let from_id = from.map(|i| self.input_id(i));
                tracing::debug!(stream = %self.id, from = from_id.as_deref().unwrap_or("-"), to = %self.input_id(to), reason = %text, "switch decided");
            }
            self.reason_text = Some(text);
            return;
        }
        // The external layer: logged; its own stream events belong to the hooks that set it.
        match event {
            BackupEvent::PreferenceLapsed => {
                let source = self.applied_pref.as_ref().map_or("", |a| a.1.as_str());
                tracing::info!(stream = %self.id, source, "input preference lapsed: automatic input selection");
                if let Some((seq, _)) = self.applied_pref {
                    self.backup.drop_preference(seq);
                }
                return;
            }
            BackupEvent::OverrideStart { input } => {
                let source = self.applied_ovr.as_ref().map_or("", |a| a.1.as_str());
                tracing::info!(stream = %self.id, input = %self.input_id(input), source, "timed override started");
                return;
            }
            BackupEvent::OverrideEnd { cause } => {
                let source = self.applied_ovr.as_ref().map_or("", |a| a.1.as_str());
                tracing::info!(stream = %self.id, %cause, source, "timed override ended");
                // Ended by the stream (not by the handle): forget it, so a restarted stream
                // task does not apply it again.
                if !matches!(
                    cause,
                    OverrideEndCause::Replaced | OverrideEndCause::Cleared
                ) && let Some((seq, _)) = self.applied_ovr
                {
                    self.backup.drop_override(seq);
                }
                return;
            }
            _ => {}
        }
        // While every input has failed, the controller keeps cycling through them; each try
        // is an input-down event. Log those at debug and send no stream events, so an outage
        // is one "all inputs failed" and not a flood.
        if self.ctl.all_failed()
            && let BackupEvent::InputDown { input, cause } = event
        {
            tracing::debug!(stream = %self.id, input = %self.input_id(input), %cause, "input unavailable");
            return;
        }
        let (kind, input, from, reason) = match event {
            BackupEvent::Switch { .. }
            | BackupEvent::PreferenceLapsed
            | BackupEvent::OverrideStart { .. }
            | BackupEvent::OverrideEnd { .. } => return,
            BackupEvent::InputDown { input, cause } => {
                let id = self.input_id(input);
                match health_log_level(self.is_in_use(input), false) {
                    tracing::Level::WARN => {
                        tracing::warn!(stream = %self.id, input = %id, %cause, "input unavailable");
                    }
                    _ => {
                        tracing::debug!(stream = %self.id, input = %id, %cause, "input unavailable");
                    }
                }
                (
                    StreamEventKind::InputDown,
                    Some(id),
                    None,
                    format!("input unavailable ({cause})"),
                )
            }
            BackupEvent::InputUp { input } => {
                let id = self.input_id(input);
                match health_log_level(self.is_in_use(input), true) {
                    tracing::Level::INFO => {
                        tracing::info!(stream = %self.id, input = %id, "input available");
                    }
                    _ => {
                        tracing::debug!(stream = %self.id, input = %id, "input available");
                    }
                }
                (
                    StreamEventKind::InputUp,
                    Some(id),
                    None,
                    "input available".to_owned(),
                )
            }
            BackupEvent::AllFailed => {
                tracing::error!(stream = %self.id, "all inputs failed");
                (
                    StreamEventKind::AllFailed,
                    None,
                    None,
                    "all inputs failed".to_owned(),
                )
            }
            BackupEvent::Stopped { from } => {
                let id = self.input_id(from);
                tracing::error!(stream = %self.id, input = %id, "all inputs failed, output stopped");
                (
                    StreamEventKind::Stopped,
                    None,
                    Some(id),
                    "all inputs failed; output stopped (on_all_failed: stop)".to_owned(),
                )
            }
            BackupEvent::Manual { input } => {
                let id = input.map(|i| self.input_id(i));
                let reason = match &id {
                    Some(id) => format!("manual selection of input {id}"),
                    None => "back to automatic input selection".to_owned(),
                };
                tracing::info!(stream = %self.id, "{reason}");
                (StreamEventKind::Manual, id, None, reason)
            }
        };
        self.backup.events().send(StreamEvent {
            stream: self.id.clone(),
            kind,
            input,
            from,
            reason,
            at_ms: unix_ms(),
            switch: None,
        });
    }

    fn publish(&self, wall: std::time::Instant) {
        let snap = self.ctl.snapshot(wall);
        let inputs = snap
            .inputs
            .iter()
            .enumerate()
            .map(|(i, s)| InputBackupStatus {
                id: self.input_id(i),
                priority: s.priority,
                running: s.running,
                health: s.health,
                // Whole seconds, so the status does not change on every tick.
                since_ms: s.since.map(|d| d.as_secs().saturating_mul(1000)),
                avoided: s.avoided,
            })
            .collect();
        let ext = self.backup.external();
        let preference = snap.preference.as_ref().map(|p| PreferenceStatus {
            source: self
                .applied_pref
                .as_ref()
                .map(|a| a.1.clone())
                .unwrap_or_default(),
            prefer: p.prefer.map(|i| self.input_id(i)),
            avoid: p.avoid.iter().map(|&i| self.input_id(i)).collect(),
            until_ms: ext.preference.as_ref().map_or(0, |s| s.until_ms),
            on_air: p.on_air,
        });
        let timed_override = snap.timed_override.map(|o| OverrideStatus {
            source: self
                .applied_ovr
                .as_ref()
                .map(|a| a.1.clone())
                .unwrap_or_default(),
            input: self.input_id(o.input),
            from_ms: ext.timed_override.as_ref().map_or(0, |s| s.from_ms),
            until_ms: ext.timed_override.as_ref().map_or(0, |s| s.until_ms),
            on_air: o.on_air,
        });
        self.backup.publish(BackupStatus {
            mode: Some(snap.mode),
            preference,
            timed_override,
            manual: snap.manual.map(|i| self.input_id(i)),
            active: snap.active.map(|i| self.input_id(i)),
            on_air: self.on_air.map(|i| self.input_id(i)),
            all_failed: snap.all_failed,
            preparing: snap.preparing,
            maintenance_target: snap.maintenance_target.map(|i| self.input_id(i)),
            inputs,
            last_switch: self.last_switch.clone(),
        });
    }
}

impl Drop for Failover {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Receives from the subscription of the input on air; pends forever without one.
/// The log level of an input's health change. An input that is in use (on air, or being
/// switched to) is news: going unavailable is a warning, coming back is info. A standby input
/// is not on air and nobody depends on it yet, so its health only goes to debug; the API,
/// the dashboard and the metrics still show it.
fn health_log_level(in_use: bool, up: bool) -> tracing::Level {
    match (in_use, up) {
        (true, false) => tracing::Level::WARN,
        (true, true) => tracing::Level::INFO,
        (false, _) => tracing::Level::DEBUG,
    }
}

async fn recv_on_air(sub: &mut Option<SourceSubscription>) -> Result<TsChunk, RecvError> {
    match sub {
        Some(s) => s.rx().recv().await,
        None => std::future::pending().await,
    }
}

/// Receives from the preroll subscription; pends forever without one.
async fn recv_preroll(preroll: &mut Option<Preroll>) -> Result<TsChunk, RecvError> {
    match preroll {
        Some(p) => p.sub.rx().recv().await,
        None => std::future::pending().await,
    }
}

/// Runs a stream until cancelled (`Ok`) or the source registry refuses a subscription (`Err`).
/// A panic in a stage unwinds out of this future; the supervisor catches it via the join
/// handle.
pub(crate) async fn run_stream(ctx: StreamTaskCtx) -> Result<(), StreamError> {
    let StreamTaskCtx {
        id,
        inputs,
        backup,
        pipeline,
        settings,
        registry,
        out,
        stats,
        psi,
        carry,
        cancel,
        mut live,
        align,
    } = ctx;
    stats.active_input.set(NO_INPUT);
    if inputs.is_empty() {
        // A stream without inputs has nothing to do until it is stopped, or until it gets
        // inputs (then it starts again with them).
        tokio::select! {
            () = cancel.cancelled() => {}
            Some(_) = live_changed(&mut live) => ask_restart(live.as_ref(), &id),
        }
        return Ok(());
    }
    let mut policy_rx = backup.subscribe_policy();
    let mut manual_rx = backup.subscribe_manual();
    let mut external_rx = backup.subscribe_external();
    policy_rx.borrow_and_update();
    manual_rx.borrow_and_update();
    external_rx.borrow_and_update();
    let mut failover = Failover::new(id, inputs, backup, registry, &cancel);

    let budget = settings.budget.max(1);
    let mut core = StreamCore::new(pipeline, out, Arc::clone(&stats), settings)
        .with_psi_snapshot(psi)
        .with_carry(carry);
    if let Some(handle) = &align {
        core = core.with_align(handle.run(Instant::now()));
    }
    failover.step(&mut core, Instant::now())?;
    core.align_poll(Instant::now(), failover.on_air_id());

    let timer = tokio::time::sleep_until(Instant::now());
    tokio::pin!(timer);
    // Created once: a new cancellation future per turn registers and removes a waiter under
    // a lock on every chunk.
    let cancelled = cancel.cancelled();
    tokio::pin!(cancelled);
    let mut armed: Option<Instant> = None;
    let mut control = tokio::time::interval(CONTROL_TICK);
    control.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let result = loop {
        // No input on air: no timer-driven stages either (no PSI without an input). The
        // playout buffer of an aligned stream plays on regardless.
        let deadline = match (
            failover.on_air.and(core.next_deadline()),
            core.play_deadline(),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if deadline != armed {
            if let Some(d) = deadline {
                timer.as_mut().reset(d);
            }
            armed = deadline;
        }
        tokio::select! {
            biased;
            () = &mut cancelled => break Ok(()),
            _ = &mut timer, if armed.is_some() => {
                let now = Instant::now();
                core.tick_due(now);
                core.flush_due(now);
                core.play_due(now);
                // Re-arm from the new deadlines even if they equal the old value.
                armed = None;
            }
            _ = control.tick() => {
                if let Err(e) = failover.step(&mut core, Instant::now()) {
                    break Err(e);
                }
                core.align_poll(Instant::now(), failover.on_air_id());
            }
            changed = policy_rx.changed() => {
                if changed.is_ok() {
                    let policy = *policy_rx.borrow_and_update();
                    failover.ctl.set_policy(policy);
                }
            }
            Some(next) = live_changed(&mut live) => {
                if !failover.reconcile_inputs(next.inputs, &mut core) {
                    ask_restart(live.as_ref(), &failover.id);
                    break Ok(());
                }
                if let Some(link) = live.as_mut()
                    && link.processing != next.processing
                {
                    link.processing = next.processing;
                    failover.swap_pipeline(&mut core, next.pipeline.build(), Instant::now());
                }
                if let Err(e) = failover.step(&mut core, Instant::now()) {
                    break Err(e);
                }
            }
            changed = manual_rx.changed() => {
                if changed.is_ok() {
                    let manual = manual_rx.borrow_and_update().clone();
                    failover.set_manual(manual);
                    if let Err(e) = failover.step(&mut core, Instant::now()) {
                        break Err(e);
                    }
                }
            }
            changed = external_rx.changed() => {
                if changed.is_ok() {
                    external_rx.borrow_and_update();
                    failover.apply_external();
                    if let Err(e) = failover.step(&mut core, Instant::now()) {
                        break Err(e);
                    }
                }
            }
            received = recv_on_air(&mut failover.sub) => match received {
                Ok(chunk) => {
                    if failover.outage.is_some() && !chunk.is_empty() {
                        failover.resume_after_outage(&mut core, Instant::now());
                    }
                    core.ingest_gated(&chunk, &mut failover.feed, Instant::now());
                    let Some(sub) = failover.sub.as_mut() else { continue };
                    let burst = core.drain_ready(sub.rx(), budget - 1, &mut failover.feed);
                    if burst.closed {
                        failover.sub = None;
                    }
                    if let Err(e) = failover.on_air_ingested(&mut core, Instant::now()) {
                        break Err(e);
                    }
                    failover.finish_measure(&core);
                    if burst.exhausted {
                        // Fairness: give other tasks on this worker a turn.
                        stats.budget_yields.inc();
                        tokio::task::yield_now().await;
                    }
                }
                Err(RecvError::Lagged(n)) => stats.input_lagged_chunks.add(n),
                // Subscribed again on the next control step.
                Err(RecvError::Closed) => failover.sub = None,
            },
            received = recv_preroll(&mut failover.preroll) => match received {
                Ok(chunk) => {
                    if let Err(e) = failover.on_preroll_chunk(&mut core, chunk, Instant::now()) {
                        break Err(e);
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    if let Some(p) = failover.preroll.as_mut() {
                        let plan = p.buf.plan().clone();
                        p.buf = SpliceBuffer::new(plan);
                        p.armed = None;
                    }
                }
                Err(RecvError::Closed) => failover.preroll = None,
            },
        }
    };
    if result.is_ok() {
        core.flush_pending();
    }
    drop(failover);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::BusTx;
    use crate::mock;
    use std::time::Duration;

    #[test]
    fn only_inputs_in_use_log_their_health_above_debug() {
        use tracing::Level;
        assert_eq!(health_log_level(true, false), Level::WARN);
        assert_eq!(health_log_level(true, true), Level::INFO);
        assert_eq!(health_log_level(false, false), Level::DEBUG);
        assert_eq!(health_log_level(false, true), Level::DEBUG);
    }

    fn core(out: &BusTx) -> (StreamCore, Arc<StreamStats>) {
        let stats = Arc::new(StreamStats::default());
        let core = StreamCore::new(
            Pipeline::passthrough(),
            out.clone(),
            Arc::clone(&stats),
            StreamSettings::default(),
        );
        (core, stats)
    }

    fn sizes(rx: &mut crate::bus::BusRx) -> Vec<usize> {
        let mut v = Vec::new();
        while let Ok(c) = rx.try_recv() {
            v.push(c.packet_count());
        }
        v
    }

    #[test]
    fn flush_rule_full_chunks_immediately_partial_after_flush_ms() {
        let out = BusTx::new(64);
        let mut rx = out.subscribe();
        let (mut core, stats) = core(&out);
        let t0 = Instant::now();

        // 10 packets: one chunk of 7 goes out at once, 3 wait.
        core.ingest(&mock::chunk(0x100, 0, 10), t0);
        assert_eq!(sizes(&mut rx), vec![7]);
        assert_eq!(core.flush_deadline(), Some(t0 + Duration::from_millis(5)));

        // Before the deadline nothing happens.
        assert!(!core.flush_due(t0 + Duration::from_millis(4)));
        assert!(sizes(&mut rx).is_empty());

        // 2 more packets 1 ms later: still partial (5), deadline stays at the oldest packet.
        core.ingest(&mock::chunk(0x100, 10, 2), t0 + Duration::from_millis(1));
        assert!(sizes(&mut rx).is_empty());
        assert_eq!(core.flush_deadline(), Some(t0 + Duration::from_millis(5)));

        // Deadline reached: the partial chunk of 5 goes out.
        assert!(core.flush_due(t0 + Duration::from_millis(5)));
        assert_eq!(sizes(&mut rx), vec![5]);
        assert_eq!(core.flush_deadline(), None);
        assert_eq!(stats.timed_flushes.get(), 1);

        // 16 packets at once: 7 + 7 out, 2 pending with a fresh deadline.
        let t1 = t0 + Duration::from_millis(20);
        core.ingest(&mock::chunk(0x100, 12, 16), t1);
        assert_eq!(sizes(&mut rx), vec![7, 7]);
        assert_eq!(core.flush_deadline(), Some(t1 + Duration::from_millis(5)));
        // Filling up to 7 publishes without waiting for the timer.
        core.ingest(&mock::chunk(0x100, 28, 5), t1 + Duration::from_millis(1));
        assert_eq!(sizes(&mut rx), vec![7]);
        assert_eq!(core.flush_deadline(), None);
        assert_eq!(stats.output_packets.get(), 33);
    }

    #[test]
    fn flush_preserves_packet_order() {
        let out = BusTx::new(64);
        let mut rx = out.subscribe();
        let (mut core, _) = core(&out);
        let t0 = Instant::now();
        for i in 0..10u64 {
            core.ingest(&mock::chunk(0x100, i * 3, 3), t0);
        }
        core.flush_pending();
        let mut seqs = Vec::new();
        while let Ok(c) = rx.try_recv() {
            seqs.extend(c.packets().filter_map(|p| mock::seq(p)));
        }
        assert_eq!(seqs, (0..30).collect::<Vec<u64>>());
    }

    #[test]
    fn fairness_budget_limits_chunks_per_wake_up() {
        let input = BusTx::new(512);
        let mut in_rx = input.subscribe();
        let out = BusTx::new(1024);
        let (mut core, stats) = core(&out);
        for i in 0..100u64 {
            input.send(mock::chunk(0x100, i * 7, 7));
        }
        let first = core.drain_ready(&mut in_rx, 64, &mut Feed::default());
        assert_eq!(
            first,
            BurstOutcome {
                processed: 64,
                exhausted: true,
                closed: false
            }
        );
        let second = core.drain_ready(&mut in_rx, 64, &mut Feed::default());
        assert_eq!(second.processed, 36);
        assert!(!second.exhausted);
        assert_eq!(stats.input_chunks.get(), 100);
        drop(input);
        assert!(
            core.drain_ready(&mut in_rx, 64, &mut Feed::default())
                .closed
        );
    }

    /// One chunk with PAT (program 1 -> PMT 0x1000), PMT (H.264 on 0x100, PCR 0x100) and one
    /// video packet.
    fn psi_chunk() -> TsChunk {
        use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer};
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: 0x1000,
            }],
        )
        .to_section()
        .expect("pat");
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x100,
            program_descriptors: Vec::new(),
            streams: vec![PmtStream {
                stream_type: 0x1B,
                pid: 0x100,
                descriptors: Vec::new(),
            }],
        }
        .to_section()
        .expect("pmt");
        let mut data = Vec::new();
        SectionPacketizer::new(0)
            .expect("pid")
            .packetize(&pat, 0, &mut data);
        SectionPacketizer::new(0x1000)
            .expect("pid")
            .packetize(&pmt, 0, &mut data);
        data.extend_from_slice(&mock::packet(0x100, 0));
        TsChunk::new_unchecked(bytes::Bytes::from(data), std::time::Instant::now())
    }

    fn count_pid(rx: &mut crate::bus::BusRx, pid: u16) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            n += c
                .packets()
                .filter(|p| ((u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])) == pid)
                .count();
        }
        n
    }

    fn processor() -> Pipeline {
        use crate::stream::PipelineFactory;
        crate::ProcessorFactory::new(crate::ProcessingSpec::default()).build()
    }

    #[test]
    fn carousel_ticks_without_input() {
        let out = BusTx::new(256);
        let mut rx = out.subscribe();
        let stats = Arc::new(StreamStats::default());
        let mut core = StreamCore::new(
            processor(),
            out,
            Arc::clone(&stats),
            StreamSettings::default(),
        );
        // No PSI seen yet: nothing to wake up for.
        assert_eq!(core.tick_deadline(), None);
        let t0 = Instant::now();
        core.ingest(&psi_chunk(), t0);
        core.flush_pending();
        assert_eq!(count_pid(&mut rx, 0), 1, "PAT right away");

        // The input stalls for a second: PAT keeps its 100 ms interval from the timer.
        let mut pats = 0;
        for ms in (10..=1000).step_by(10) {
            let now = t0 + Duration::from_millis(ms);
            core.tick_due(now);
            core.flush_due(now);
            pats += count_pid(&mut rx, 0);
        }
        core.flush_pending();
        pats += count_pid(&mut rx, 0);
        assert!((9..=11).contains(&pats), "{pats} PATs in 1 s without input");
        assert!(stats.timer_ticks.get() >= 9);
        // The deadline is at most TICK_GRACE after the next due table.
        let next = core.tick_deadline().expect("deadline");
        assert!(next <= t0 + Duration::from_millis(1100) + TICK_GRACE);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_input_keeps_psi_flowing_in_the_stream_task() {
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let source = mock::MockSourceFactory::new("stall");
        let out = BusTx::new(1024);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let ctx = StreamTaskCtx {
            id: StreamId::new("s"),
            inputs: vec![InputSlotSpec::new(
                "in",
                source.as_factory(),
                crate::Demand::all(),
            )],
            backup: BackupHandle::default(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        assert!(mock::wait_until(Duration::from_secs(1), || source.is_running()).await);
        assert!(source.feed(psi_chunk()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        let first = count_pid(&mut rx, 0);
        assert_eq!(first, 1);
        // One second without any input.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let pats = count_pid(&mut rx, 0);
        assert!(
            (9..=11).contains(&pats),
            "{pats} PATs in 1 s of stalled input"
        );
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_input_goes_off_air_while_psi_keeps_flowing() {
        use crate::stream::PipelineFactory;
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let source = mock::MockSourceFactory::new("stall-onair");
        let out = BusTx::new(1024);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let analyzer = crate::AnalyzerHandle::new();
        let pipeline = crate::ProcessorFactory::new(crate::ProcessingSpec::default())
            .with_output_analyzer(analyzer.clone())
            .build();
        let ctx = StreamTaskCtx {
            id: StreamId::new("s"),
            inputs: vec![InputSlotSpec::new(
                "in",
                source.as_factory(),
                crate::Demand::all(),
            )],
            backup: BackupHandle::default(),
            pipeline,
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        assert!(mock::wait_until(Duration::from_secs(1), || source.is_running()).await);
        // Two seconds of live input: PSI plus video.
        for _ in 0..40 {
            assert!(source.feed(psi_chunk()));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(analyzer.snapshot().onair, "live input is on air");
        count_pid(&mut rx, 0);

        // The input stalls: within two windows the output is off air, PAT keeps coming.
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let snap = analyzer.snapshot();
        assert!(!snap.onair, "stalled input must not be on air");
        assert!(snap.bitrate_bps > 0, "the carousel still sends PSI");
        assert!(count_pid(&mut rx, 0) >= 18, "PAT keeps flowing");
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_without_inputs_emits_no_psi() {
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let out = BusTx::new(64);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let ctx = StreamTaskCtx {
            id: StreamId::new("s"),
            inputs: Vec::new(),
            backup: BackupHandle::default(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry,
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(rx.try_recv().is_err());
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
    }

    #[test]
    fn stages_see_only_new_packets() {
        #[derive(Default)]
        struct Count(Arc<std::sync::atomic::AtomicUsize>);
        impl crate::stream::PacketStage for Count {
            fn process(&mut self, batch: &mut TsBatch, _ctx: &mut StageCtx) {
                self.0
                    .fetch_add(batch.len(), std::sync::atomic::Ordering::Relaxed);
            }
        }
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let out = BusTx::new(64);
        let mut core = StreamCore::new(
            Pipeline {
                selector: Box::new(crate::stream::PassAll),
                stages: vec![Box::new(Count(Arc::clone(&seen)))],
            },
            out,
            Arc::new(StreamStats::default()),
            StreamSettings::default(),
        );
        let t0 = Instant::now();
        core.ingest(&mock::chunk(0x100, 0, 3), t0);
        core.ingest(&mock::chunk(0x100, 3, 3), t0);
        assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 6);
    }

    /// A synthetic live A/V input: 25 fps H.264 on 0x100 (PCR there, keyframe every 25
    /// frames, PTS = DTS + 2 frames, PCR 500 ms behind the DTS), audio on 0x101 every 20 ms,
    /// PAT/PMT every 100 ms. One [`Synth::step`] is 20 ms. Every packet carries an id
    /// (`base` + counter) in its last eight bytes.
    struct Synth {
        base: u64,
        id: u64,
        step: u64,
        /// Clock of this input at step 0 (90 kHz).
        clock0: u64,
        cc: [u8; 3],
        /// Radio: no video, the PCR on the audio PID (the ids still count three per step).
        radio: bool,
    }

    const VIDEO: u16 = 0x100;
    const AUDIO: u16 = 0x101;

    impl Synth {
        fn new(base: u64, clock0: u64) -> Self {
            Self {
                base,
                id: 0,
                step: 0,
                clock0,
                cc: [0; 3],
                radio: false,
            }
        }

        /// The same input as a radio channel.
        fn radio(mut self) -> Self {
            self.radio = true;
            self
        }

        fn psi(&mut self) -> Vec<u8> {
            use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer};
            let pat = Pat::new(
                1,
                0,
                vec![PatEntry {
                    program_number: 1,
                    pid: 0x1000,
                }],
            )
            .to_section()
            .expect("pat");
            let stream = |stream_type, pid| PmtStream {
                stream_type,
                pid,
                descriptors: Vec::new(),
            };
            let pmt = Pmt {
                program_number: 1,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: if self.radio { AUDIO } else { VIDEO },
                program_descriptors: Vec::new(),
                streams: if self.radio {
                    vec![stream(0x0F, AUDIO)]
                } else {
                    vec![stream(0x1B, VIDEO), stream(0x0F, AUDIO)]
                },
            }
            .to_section()
            .expect("pmt");
            let mut data = Vec::new();
            let cc = self.cc[2];
            self.cc[2] = (cc + 1) & 0x0F;
            SectionPacketizer::new(0)
                .expect("pid")
                .packetize(&pat, cc, &mut data);
            SectionPacketizer::new(0x1000)
                .expect("pid")
                .packetize(&pmt, cc, &mut data);
            data
        }

        fn packet(&mut self, pid: u16, pusi: bool, pcr: Option<u64>, header: &[u8]) -> [u8; 188] {
            let k = usize::from(pid == AUDIO);
            let cc = self.cc[k];
            self.cc[k] = (cc + 1) & 0x0F;
            let mut p = [0xFFu8; 188];
            p[0] = 0x47;
            p[1] = (u8::from(pusi) << 6) | (pid >> 8) as u8;
            p[2] = pid as u8;
            let mut at = 4;
            match pcr {
                Some(pcr) => {
                    p[3] = 0x30 | cc;
                    p[4] = 7;
                    p[5] = 0x10;
                    p[6..12].copy_from_slice(&gammity_ts::Pcr::from_27mhz(pcr).to_bytes());
                    at = 12;
                }
                None => p[3] = 0x10 | cc,
            }
            p[at..at + header.len()].copy_from_slice(header);
            p[180..188].copy_from_slice(&(self.base + self.id).to_be_bytes());
            self.id += 1;
            p
        }

        /// The next 20 ms of the input.
        fn step(&mut self) -> TsChunk {
            use gammity_ts::pes::encode_timestamp;
            let mut data = Vec::new();
            if self.step.is_multiple_of(5) {
                data.extend(self.psi());
            }
            let clock = self.clock0 + self.step * 1800;
            if self.radio {
                let mut h = vec![0, 0, 1, 0xC0, 0, 0, 0x80, 0x80, 5];
                h.extend_from_slice(&encode_timestamp(2, clock + 3600));
                h.extend_from_slice(&[0xFF, 0xF1]);
                let pcr = (clock + (1 << 33) - 45_000) % (1 << 33) * 300;
                self.id += 2;
                let p = self.packet(AUDIO, true, Some(pcr), &h);
                data.extend_from_slice(&p);
                self.step += 1;
                return TsChunk::new_unchecked(bytes::Bytes::from(data), std::time::Instant::now());
            }
            if self.step.is_multiple_of(2) {
                let frame = self.step / 2;
                let nal: &[u8] = if frame.is_multiple_of(25) {
                    &[0, 0, 0, 1, 0x65, 0x88]
                } else {
                    &[0, 0, 0, 1, 0x41, 0x9A]
                };
                let mut h = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0xC0, 10];
                h.extend_from_slice(&encode_timestamp(3, clock + 7200));
                h.extend_from_slice(&encode_timestamp(1, clock));
                h.extend_from_slice(nal);
                let pcr = (clock + (1 << 33) - 45_000) % (1 << 33) * 300;
                let p = self.packet(VIDEO, true, Some(pcr), &h);
                data.extend_from_slice(&p);
            } else {
                let p = self.packet(VIDEO, false, None, &[]);
                data.extend_from_slice(&p);
            }
            let p = self.packet(VIDEO, false, None, &[]);
            data.extend_from_slice(&p);
            let mut h = vec![0, 0, 1, 0xC0, 0, 0, 0x80, 0x80, 5];
            h.extend_from_slice(&encode_timestamp(2, clock + 3600));
            h.extend_from_slice(&[0xFF, 0xF1]);
            let p = self.packet(AUDIO, true, None, &h);
            data.extend_from_slice(&p);
            self.step += 1;
            TsChunk::new_unchecked(bytes::Bytes::from(data), std::time::Instant::now())
        }
    }

    /// What came out on the video and audio PIDs.
    #[derive(Default)]
    struct Seen {
        /// (ms, id, cc) of video packets with payload.
        video: Vec<(u64, u64, u8)>,
        /// Video packets per picture, in output order.
        picture_packets: Vec<usize>,
        /// (ms, id, keyframe, pts, dts) of video PES starts.
        frames: Vec<(u64, u64, bool, u64, u64)>,
        /// (ms, id, pts) of audio PES starts.
        audio: Vec<(u64, u64, u64)>,
        discontinuities: usize,
    }

    fn drain_av(rx: &mut crate::bus::BusRx, t_ms: u64, seen: &mut Seen) {
        use gammity_ts::{PesHeader, TsPacket};
        while let Ok(c) = rx.try_recv() {
            for raw in c.packets() {
                let p = TsPacket::new(raw);
                if p.discontinuity() {
                    seen.discontinuities += 1;
                }
                let id = u64::from_be_bytes(raw[180..188].try_into().expect("8 bytes"));
                let header = p
                    .pusi()
                    .then(|| p.payload().and_then(|pl| PesHeader::parse(pl).ok()))
                    .flatten();
                match p.pid() {
                    VIDEO if p.has_payload() => {
                        seen.video.push((t_ms, id, p.cc()));
                        if p.pusi() {
                            seen.picture_packets.push(0);
                        }
                        if let Some(n) = seen.picture_packets.last_mut() {
                            *n += 1;
                        }
                        if let Some(h) = header {
                            let pl = p.payload().unwrap_or_default();
                            let es = &pl[h.payload_offset..];
                            let keyframe = es.get(4).is_some_and(|b| b & 0x1F == 5);
                            seen.frames.push((
                                t_ms,
                                id,
                                keyframe,
                                h.pts.unwrap_or(0),
                                h.dts.unwrap_or(0),
                            ));
                        }
                    }
                    AUDIO => {
                        if let Some(h) = header {
                            seen.audio.push((t_ms, id, h.pts.unwrap_or(0)));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Continuity counters, the timeline and the keyframe alignment over switches.
    fn check_seamless(seen: &Seen, b_base: u64) {
        use crate::stream::splice::pts_diff;
        for w in seen.video.windows(2) {
            assert_eq!(w[1].2, (w[0].2 + 1) & 0x0F, "CC break at {:?}", w[1]);
        }
        assert_eq!(
            seen.discontinuities, 0,
            "continuous timestamps flag nothing"
        );
        // Every picture is complete (4 packets each), also the last one of the old input.
        let n = seen.picture_packets.len();
        for (k, &p) in seen
            .picture_packets
            .iter()
            .enumerate()
            .take(n.saturating_sub(1))
        {
            assert_eq!(p, 4, "picture {k} has {p} packets");
        }
        // Audio runs on without a gap or an overlap: one frame (20 ms) per PES throughout.
        for w in seen.audio.windows(2) {
            assert_eq!(pts_diff(w[1].2, w[0].2), 1800, "audio step between {w:?}");
        }
        for w in seen.frames.windows(2) {
            assert_eq!(
                pts_diff(w[1].4, w[0].4),
                3600,
                "DTS step of one frame between {:?} and {:?}",
                w[0],
                w[1]
            );
            assert_eq!(pts_diff(w[1].3, w[1].4), 7200, "PTS = DTS + 2 frames");
            let switched = (w[0].1 >= b_base) != (w[1].1 >= b_base);
            if switched {
                assert!(w[1].2, "the new input starts at a keyframe: {:?}", w[1]);
            }
        }
    }

    const B_BASE: u64 = 1 << 40;

    #[tokio::test(start_paused = true)]
    async fn failover_to_the_backup_and_back_is_seamless() {
        use crate::stream::backup::BackupPolicy;
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let a = mock::MockSourceFactory::new("mock://primary");
        let b = mock::MockSourceFactory::new("mock://backup");
        let out = BusTx::new(8192);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let backup = BackupHandle::default();
        backup.set_policy(BackupPolicy {
            down_after: Duration::from_secs(2),
            return_after: Duration::from_secs(3),
            start_delay: Duration::from_secs(1),
            initial_delay: Some(Duration::from_secs(1)),
            ..BackupPolicy::default()
        });
        let mut events = backup.events().subscribe();
        let ctx = StreamTaskCtx {
            id: StreamId::new("s"),
            inputs: vec![
                InputSlotSpec::new("a", a.as_factory(), crate::Demand::all()).with_priority(1),
                InputSlotSpec::new("b", b.as_factory(), crate::Demand::all()).with_priority(2),
            ],
            backup: backup.clone(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));

        // The primary stops sending from 5 s to 12 s; the backup (another clock, close to the
        // 33-bit wrap) runs on its own. Inputs are live: their content moves on whether or
        // not anyone listens.
        let (stop, resume) = (5_000u64, 12_000u64);
        let mut sa = Synth::new(0, 900_000);
        let mut sb = Synth::new(B_BASE, (1 << 33) - 90_000);
        let mut seen = Seen::default();
        let mut backup_ran_early = false;
        for step in 0..(20_000 / 20) {
            let t = step * 20;
            let ca = sa.step();
            let cb = sb.step();
            if !(stop..resume).contains(&t) {
                a.feed(ca);
            }
            b.feed(cb);
            if t < stop && b.is_running() {
                backup_ran_early = true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rx, t + 20, &mut seen);
        }
        assert!(
            !backup_ran_early,
            "cold standby must not run while the primary is healthy"
        );
        check_seamless(&seen, B_BASE);

        let first_b = seen
            .video
            .iter()
            .find(|v| v.1 >= B_BASE)
            .expect("the backup went on air");
        assert!(
            first_b.0 <= stop + 2_000 + 500,
            "backup on air at {} ms, primary stopped at {stop} ms",
            first_b.0
        );
        let back = seen
            .video
            .iter()
            .find(|v| v.0 > first_b.0 && v.1 < B_BASE)
            .expect("returned to the primary");
        assert!(
            back.0 >= resume + 3_000 && back.0 <= resume + 3_000 + 1_500,
            "returned at {} ms, primary resumed at {resume} ms",
            back.0
        );
        assert!(seen.video.last().is_some_and(|v| v.1 < B_BASE));

        let status = backup.status();
        assert_eq!(status.on_air.as_deref(), Some("a"));
        let mut switches = Vec::new();
        while let Ok(e) = events.try_recv() {
            if e.kind == crate::StreamEventKind::InputSwitch {
                switches.push((e.input.unwrap_or_default(), e.reason, e.switch));
            }
        }
        assert_eq!(switches.len(), 3, "{switches:?}");
        assert_eq!(switches[1].0, "b");
        assert!(switches[1].1.starts_with("failover"), "{switches:?}");
        let failover = switches[1].2.expect("measured");
        assert_eq!(failover.cause, "failover");
        assert!(failover.keyframe_aligned);
        // The primary went silent at 5 s: the gap is the detection time (down_after).
        assert!(
            failover.gap_us.is_some_and(|g| g < 2_600_000),
            "{failover:?}"
        );
        assert_eq!(switches[2].0, "a");
        let ret = switches[2].2.expect("measured");
        assert_eq!(ret.cause, "return");
        assert!(ret.keyframe_aligned);
        // The backup stayed on air until the primary's keyframe: no gap.
        assert!(ret.gap_us.is_some_and(|g| g <= 20_000), "{ret:?}");
        assert_eq!(
            status.last_switch.as_ref().and_then(|s| s.metrics),
            Some(ret)
        );

        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn manual_switch_and_back_to_automatic_is_seamless() {
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let a = mock::MockSourceFactory::new("mock://m-a");
        let b = mock::MockSourceFactory::new("mock://m-b");
        let out = BusTx::new(8192);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let backup = BackupHandle::default();
        backup.set_policy(crate::stream::backup::BackupPolicy {
            return_after: Duration::from_secs(2),
            initial_delay: Some(Duration::from_secs(1)),
            ..Default::default()
        });
        let mut events = backup.events().subscribe();
        let ctx = StreamTaskCtx {
            id: StreamId::new("m"),
            inputs: vec![
                InputSlotSpec::new("a", a.as_factory(), crate::Demand::all()).with_priority(1),
                InputSlotSpec::new("b", b.as_factory(), crate::Demand::all()).with_priority(2),
            ],
            backup: backup.clone(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        let mut sa = Synth::new(0, 0);
        let mut sb = Synth::new(B_BASE, 5_000_000);
        let mut seen = Seen::default();
        for step in 0..(10_000 / 20) {
            let t = step * 20;
            if t == 2_000 {
                backup.select(Some("b".to_owned()));
            }
            if t == 6_000 {
                backup.select(None);
            }
            a.feed(sa.step());
            b.feed(sb.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rx, t + 20, &mut seen);
        }
        check_seamless(&seen, B_BASE);
        let on_b: Vec<u64> = seen
            .video
            .iter()
            .filter(|v| v.1 >= B_BASE)
            .map(|v| v.0)
            .collect();
        let first = *on_b.first().expect("manual switch to b");
        let last = *on_b.last().expect("b on air");
        // b starts cold: PAT/PMT, the settle time and its next keyframe (1 s GOP) first; a
        // stays on air meanwhile. Automatic mode returns to a after return_after, at a's next
        // keyframe.
        assert!((2_000..=3_800).contains(&first), "b on air at {first} ms");
        assert!(
            (7_900..=9_500).contains(&last),
            "b left the air at {last} ms"
        );
        assert!(seen.video.last().is_some_and(|v| v.1 < B_BASE));
        assert_eq!(backup.status().manual, None);
        let gaps: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|e| e.switch.filter(|_| e.from.is_some()))
            .collect();
        assert_eq!(gaps.len(), 2, "{gaps:?}");
        assert_eq!(gaps[0].cause, "manual");
        for g in &gaps {
            assert!(g.keyframe_aligned, "{g:?}");
            assert!(g.gap_us.is_some_and(|us| us <= 20_000), "{g:?}");
        }
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn maintenance_moves_to_the_next_input_without_a_gap_and_back_after_it() {
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let a = mock::MockSourceFactory::new("mock://mt-a");
        let b = mock::MockSourceFactory::new("mock://mt-b");
        let out = BusTx::new(8192);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let backup = BackupHandle::default();
        backup.set_policy(crate::stream::backup::BackupPolicy {
            return_after: Duration::from_secs(2),
            initial_delay: Some(Duration::from_secs(1)),
            ..Default::default()
        });
        let mut events = backup.events().subscribe();
        let ctx = StreamTaskCtx {
            id: StreamId::new("mt"),
            inputs: vec![
                InputSlotSpec::new("a", a.as_factory(), crate::Demand::all()).with_priority(1),
                InputSlotSpec::new("b", b.as_factory(), crate::Demand::all()).with_priority(2),
            ],
            backup: backup.clone(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        let mut sa = Synth::new(0, 0);
        let mut sb = Synth::new(B_BASE, 5_000_000);
        let mut seen = Seen::default();
        let mut a_stopped_after_switch = false;
        for step in 0..(12_000 / 20) {
            let t = step * 20;
            if t == 2_000 {
                backup.set_avoided(["a".to_owned()].into());
            }
            if t == 7_000 {
                let st = backup.status();
                assert_eq!(st.on_air.as_deref(), Some("b"));
                a_stopped_after_switch = st
                    .inputs
                    .iter()
                    .any(|i| i.id == "a" && !i.running && i.avoided);
                backup.set_avoided(std::collections::BTreeSet::new());
            }
            a.feed(sa.step());
            b.feed(sb.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rx, t + 20, &mut seen);
        }
        check_seamless(&seen, B_BASE);
        assert!(
            a_stopped_after_switch,
            "the avoided input stops after the switch"
        );
        let first_b = seen
            .video
            .iter()
            .find(|v| v.1 >= B_BASE)
            .expect("b went on air")
            .0;
        // b starts cold (1 s grace is not needed: it is healthy at once), settles 2 s, then
        // the cut waits for its keyframe; a stays on air all that time.
        assert!(
            (4_000..=5_500).contains(&first_b),
            "b on air at {first_b} ms"
        );
        assert!(seen.video.last().is_some_and(|v| v.1 < B_BASE), "back on a");
        let gaps: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|e| e.switch.filter(|_| e.from.is_some()))
            .collect();
        assert_eq!(gaps.len(), 2, "{gaps:?}");
        assert_eq!(gaps[0].cause, "maintenance");
        assert_eq!(gaps[1].cause, "return");
        for g in &gaps {
            assert!(g.keyframe_aligned, "{g:?}");
            assert!(g.gap_us.is_some_and(|us| us <= 20_000), "{g:?}");
        }
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn timed_override_and_preference_through_the_handle() {
        use crate::stream::control::{Preference, TimedOverride};
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let a = mock::MockSourceFactory::new("mock://ext-a");
        let b = mock::MockSourceFactory::new("mock://ext-b");
        let out = BusTx::new(8192);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let backup = BackupHandle::default();
        backup.set_policy(crate::stream::backup::BackupPolicy {
            return_after: Duration::from_secs(2),
            initial_delay: Some(Duration::from_secs(1)),
            ..Default::default()
        });
        let mut events = backup.events().subscribe();
        let ctx = StreamTaskCtx {
            id: StreamId::new("ext"),
            inputs: vec![
                InputSlotSpec::new("a", a.as_factory(), crate::Demand::all()).with_priority(1),
                InputSlotSpec::new("b", b.as_factory(), crate::Demand::all()).with_priority(2),
            ],
            backup: backup.clone(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        let mut sa = Synth::new(0, 0);
        let mut sb = Synth::new(B_BASE, 5_000_000);
        let mut seen = Seen::default();
        let ms = Duration::from_millis;
        for step in 0..(16_000 / 20) {
            let t = step * 20;
            let now = Instant::now();
            match t {
                2_000 => {
                    assert!(backup.set_override(TimedOverride {
                        source: "ad break".to_owned(),
                        input: "b".to_owned(),
                        from: now + ms(1_000),
                        until: now + ms(5_000),
                    }));
                }
                5_000 => {
                    let st = backup.status();
                    let o = st.timed_override.as_ref().expect("override in the status");
                    assert!(
                        o.on_air && o.input == "b" && o.source == "ad break",
                        "{o:?}"
                    );
                    assert!(o.until_ms > o.from_ms);
                    assert_eq!(st.active.as_deref(), Some("b"));
                }
                8_000 => {
                    // The override ended and the stream dropped it from the handle.
                    assert_eq!(backup.timed_override(), None);
                    assert_eq!(backup.status().timed_override, None);
                    assert_eq!(backup.status().active.as_deref(), Some("a"));
                    assert!(backup.set_preference(Some(Preference {
                        source: "hook noc".to_owned(),
                        prefer: Some("b".to_owned()),
                        avoid: std::collections::BTreeSet::new(),
                        until: now + ms(4_500),
                    })));
                }
                9_000 => {
                    let st = backup.status();
                    let p = st.preference.as_ref().expect("preference in the status");
                    assert_eq!(p.prefer.as_deref(), Some("b"));
                    assert_eq!(p.source, "hook noc");
                }
                14_000 => {
                    // Lapsed: dropped, and automatic return to a.
                    assert_eq!(backup.preference(), None);
                    assert_eq!(backup.status().preference, None);
                }
                _ => {}
            }
            a.feed(sa.step());
            b.feed(sb.step());
            tokio::time::sleep(ms(20)).await;
            drain_av(&mut rx, t + 20, &mut seen);
        }
        assert!(seen.video.last().is_some_and(|v| v.1 < B_BASE), "back on a");
        let switches: Vec<(String, &'static str)> = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|e| {
                let m = e.switch.filter(|_| e.from.is_some())?;
                Some((e.reason, m.cause))
            })
            .collect();
        let causes: Vec<&str> = switches.iter().map(|s| s.1).collect();
        assert_eq!(
            causes,
            vec!["override", "override_end", "hook", "return"],
            "{switches:?}"
        );
        assert!(switches[0].0.starts_with("ad break;"), "{switches:?}");
        assert!(
            switches[1].0.starts_with("end of ad break;"),
            "{switches:?}"
        );
        assert!(switches[2].0.starts_with("hook noc;"), "{switches:?}");
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn passthrough_timestamps_flag_the_switch() {
        use crate::stream::PipelineFactory;
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let a = mock::MockSourceFactory::new("mock://p-a");
        let b = mock::MockSourceFactory::new("mock://p-b");
        let out = BusTx::new(8192);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let backup = BackupHandle::default();
        let pipeline = crate::ProcessorFactory::new(crate::ProcessingSpec {
            timestamps: crate::Timestamps::Passthrough,
            ..crate::ProcessingSpec::default()
        })
        .build();
        let ctx = StreamTaskCtx {
            id: StreamId::new("p"),
            inputs: vec![
                InputSlotSpec::new("a", a.as_factory(), crate::Demand::all()),
                InputSlotSpec::new("b", b.as_factory(), crate::Demand::all()).with_priority(2),
            ],
            backup: backup.clone(),
            pipeline,
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        let mut sa = Synth::new(0, 0);
        let mut sb = Synth::new(B_BASE, 5_000_000);
        let mut seen = Seen::default();
        for step in 0..(5_000 / 20) {
            let t = step * 20;
            if t == 1_000 {
                backup.select(Some("b".to_owned()));
            }
            a.feed(sa.step());
            b.feed(sb.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rx, t + 20, &mut seen);
        }
        // The adaptation-only packet and the first PCR packet after it carry the indicator.
        assert_eq!(seen.discontinuities, 2, "the switch is flagged");
        let first_b = seen
            .frames
            .iter()
            .find(|f| f.1 >= B_BASE)
            .expect("b on air");
        assert!(first_b.2, "still spliced at a keyframe");
        // b keeps its own clock.
        assert_eq!(first_b.4 % 3600, 5_000_000 % 3600);
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    // --- Alignment: the playout buffer in the stream task (task 3 of the cluster-align plan).

    /// An aligned stream's handle: window `min_ms`..30 s, no stable inputs.
    fn align_handle(min_ms: u64) -> crate::align::AlignHandle {
        align_handle_with(min_ms, false)
    }

    /// The same, alone in its set (`alone`: no plan ever comes).
    fn align_handle_with(min_ms: u64, alone: bool) -> crate::align::AlignHandle {
        crate::align::AlignHandle::new(crate::align::AlignConfig {
            min: Duration::from_millis(min_ms),
            max: Duration::from_secs(30),
            max_bitrate_bps: 20_000_000,
            tolerance: Duration::from_millis(250),
            slew_ppm: 200,
            stable: std::collections::HashMap::new(),
            fed_from: std::collections::HashMap::new(),
            alone,
            budget: None,
            covered: Vec::new(),
        })
    }

    /// Content time (ms) of a packet id of [`Synth`] (three ids per 20 ms step).
    fn content_ms(id: u64) -> u64 {
        (id % B_BASE) / 3 * 20
    }

    struct AlignRig {
        task: tokio::task::JoinHandle<Result<(), StreamError>>,
        rx: crate::bus::BusRx,
        cancel: CancellationToken,
        registry: SourceRegistry,
        backup: BackupHandle,
        stats: Arc<StreamStats>,
        a: mock::MockSourceFactory,
        b: mock::MockSourceFactory,
        events: tokio::sync::broadcast::Receiver<StreamEvent>,
    }

    /// A stream with two inputs `a` and `b` (b second in priority), aligned with `handle`.
    fn align_rig(handle: &crate::align::AlignHandle, pipeline: Pipeline) -> AlignRig {
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker);
        let a = mock::MockSourceFactory::new("mock://align-a");
        let b = mock::MockSourceFactory::new("mock://align-b");
        let out = BusTx::new(16384);
        let rx = out.subscribe();
        let cancel = CancellationToken::new();
        let backup = BackupHandle::default();
        let events = backup.events().subscribe();
        let stats = Arc::new(StreamStats::default());
        let ctx = StreamTaskCtx {
            id: StreamId::new("aligned"),
            inputs: vec![
                InputSlotSpec::new("a", a.as_factory(), crate::Demand::all()).with_priority(1),
                InputSlotSpec::new("b", b.as_factory(), crate::Demand::all()).with_priority(2),
            ],
            backup: backup.clone(),
            pipeline,
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::clone(&stats),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: Some(handle.clone()),
        };
        AlignRig {
            task: tokio::spawn(run_stream(ctx)),
            rx,
            cancel,
            registry,
            backup,
            stats,
            a,
            b,
            events,
        }
    }

    /// Feeds both inputs with the same content, `b` `lag_ms` behind `a`, for `ms`, switching
    /// to the inputs of `switches` (time, input) on the way; returns what came out.
    async fn run_aligned(
        rig: &mut AlignRig,
        lag_ms: u64,
        ms: u64,
        switches: &[(u64, &str)],
    ) -> Seen {
        let sa = Synth::new(0, 900_000);
        let sb = Synth::new(0, 900_000);
        run_aligned_with(rig, (sa, sb), lag_ms, ms, switches).await
    }

    /// [`run_aligned`] with these two inputs.
    async fn run_aligned_with(
        rig: &mut AlignRig,
        (mut sa, mut sb): (Synth, Synth),
        lag_ms: u64,
        ms: u64,
        switches: &[(u64, &str)],
    ) -> Seen {
        let mut seen = Seen::default();
        for step in 0..(ms / 20) {
            let t = step * 20;
            if let Some((_, input)) = switches.iter().find(|(at, _)| *at == t) {
                rig.backup.select(Some((*input).to_owned()));
            }
            rig.a.feed(sa.step());
            if t >= lag_ms {
                rig.b.feed(sb.step());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rig.rx, t + 20, &mut seen);
        }
        seen
    }

    impl AlignRig {
        /// The texts of the `input_switch` events so far.
        fn switch_texts(&mut self) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(e) = self.events.try_recv() {
                if e.kind == StreamEventKind::InputSwitch {
                    out.push(e.reason);
                }
            }
            out
        }

        async fn stop(self) {
            self.cancel.cancel();
            assert_eq!(self.task.await.expect("join"), Ok(()));
            self.registry.shutdown().await;
        }
    }

    /// The plan: the keyframe of content 0 of [`Synth`] (PTS clock0 + 2 frames) goes out at
    /// `t0 + delay_ms`.
    fn synth_plan(t0: Instant, delay_ms: u64) -> crate::align::Schedule {
        crate::align::Schedule::new(
            1,
            crate::align::Anchor {
                pts: 900_000 + 7200,
                at: t0 + Duration::from_millis(delay_ms),
                rate_ppb: 0,
            },
        )
    }

    /// Video went out in content order, never twice, and every packet at its planned moment
    /// (`delay_ms` after its content time, within the spread of packets between two PCRs).
    /// Returns the longest stretch of content missing.
    fn check_on_schedule(seen: &Seen, delay_ms: u64) -> u64 {
        let mut longest = 0;
        for w in seen.video.windows(2) {
            let (a, b) = (w[0].1 % B_BASE, w[1].1 % B_BASE);
            assert!(b > a, "content {b} after {a}: out of order or repeated");
            longest = longest.max(content_ms(b) - content_ms(a));
        }
        for &(t, id, _) in &seen.video {
            let planned = content_ms(id) + delay_ms;
            assert!(
                t.abs_diff(planned) <= 60,
                "content {} ms out at {t} ms, planned {planned} ms",
                content_ms(id)
            );
        }
        // Counters continue and timestamps never go back.
        for w in seen.video.windows(2) {
            assert_eq!(w[1].2, (w[0].2 + 1) & 0x0F, "CC break at {:?}", w[1]);
        }
        for w in seen.frames.windows(2) {
            assert!(
                crate::stream::splice::pts_diff(w[1].4, w[0].4) > 0,
                "DTS back from {:?} to {:?}",
                w[0],
                w[1]
            );
        }
        longest
    }

    #[tokio::test(start_paused = true)]
    async fn an_aligned_stream_alone_plays_with_its_floor() {
        let handle = align_handle_with(2000, true);
        let mut rig = align_rig(&handle, processor());
        let seen = run_aligned(&mut rig, 0, 8_000, &[]).await;
        assert!(!seen.video.is_empty());
        // Nothing before the floor; then every packet 2 s (and one PCR interval, the time the
        // buffer's cutter needs) after it arrived.
        let first = seen.video.first().expect("video");
        assert!(first.0 >= 2_000, "first packet at {} ms", first.0);
        for &(t, id, _) in &seen.video {
            let arrived = content_ms(id);
            assert!(
                t >= arrived + 2_000 && t <= arrived + 2_100,
                "content {arrived} ms out at {t} ms"
            );
        }
        assert!(rig.stats.aligned_packets.get() > 0);
        let status = handle.status();
        assert_eq!(status.facts.state, crate::align::AlignState::Alone);
        assert_eq!(status.input.as_deref(), Some("a"));
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_aligned_stream_without_a_plan_holds_back_then_plays_with_its_floor() {
        let hold = crate::align::stream::START_HOLD.as_millis() as u64;
        let handle = align_handle(2000);
        let mut rig = align_rig(&handle, processor());
        let seen = run_aligned(&mut rig, 0, hold + 6_000, &[]).await;
        // Nothing while the start hold waits for a plan (from the first keyframe on); then
        // every packet 2 s after it arrived, the content that became overdue skipped.
        let first = seen.video.first().expect("video");
        assert!(first.0 >= hold, "first packet at {} ms", first.0);
        for &(t, id, _) in &seen.video {
            let arrived = content_ms(id);
            assert!(
                t >= arrived + 2_000 && t <= arrived + 2_100,
                "content {arrived} ms out at {t} ms"
            );
        }
        assert_eq!(
            handle.status().facts.state,
            crate::align::AlignState::NoPlan
        );
        rig.stop().await;
    }

    /// A plan that comes during the start hold: the first packet that goes out is on it.
    async fn a_plan_during_the_start_hold(plan_at_ms: u64, delay_ms: u64) -> Seen {
        let handle = align_handle(2000);
        let t0 = Instant::now();
        let mut rig = align_rig(&handle, processor());
        let mut sa = Synth::new(0, 900_000);
        let mut seen = Seen::default();
        for step in 0..(14_000 / 20) {
            let t = step * 20;
            if t == plan_at_ms {
                assert!(seen.video.is_empty(), "output before the plan");
                handle.set_schedule(Some(synth_plan(t0, delay_ms)));
            }
            rig.a.feed(sa.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rig.rx, t + 20, &mut seen);
        }
        check_on_schedule(&seen, delay_ms);
        assert_eq!(
            handle.status().facts.state,
            crate::align::AlignState::Aligned
        );
        rig.stop().await;
        seen
    }

    #[tokio::test(start_paused = true)]
    async fn a_plan_during_the_start_hold_above_the_floor_starts_the_output_on_it() {
        // A faster server: the plan holds 6 s, it comes at 3 s; nothing is skipped (the
        // output starts with the same content as with the plan there from the start).
        let late = a_plan_during_the_start_hold(3_000, 6_000).await;
        let early = a_plan_during_the_start_hold(0, 6_000).await;
        let first = |s: &Seen| s.video.first().map(|v| content_ms(v.1 % B_BASE));
        assert_eq!(first(&late), first(&early));
    }

    #[tokio::test(start_paused = true)]
    async fn a_plan_during_the_start_hold_near_the_floor_skips_what_is_overdue() {
        // The slowest server: the plan holds 2.2 s, it comes at 4 s; the content overdue on
        // it is skipped and the output starts at a keyframe on the plan.
        let seen = a_plan_during_the_start_hold(4_000, 2_200).await;
        let first = seen.video.first().expect("video");
        assert!(first.0 >= 4_000, "{first:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_without_align_never_takes_the_playout_path() {
        let tracker = tokio_util::task::TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let a = mock::MockSourceFactory::new("mock://plain");
        let out = BusTx::new(8192);
        let mut rx = out.subscribe();
        let cancel = CancellationToken::new();
        let stats = Arc::new(StreamStats::default());
        let ctx = StreamTaskCtx {
            id: StreamId::new("plain"),
            inputs: vec![InputSlotSpec::new(
                "a",
                a.as_factory(),
                crate::Demand::all(),
            )],
            backup: BackupHandle::default(),
            pipeline: processor(),
            settings: StreamSettings::default(),
            registry: registry.clone(),
            out,
            stats: Arc::clone(&stats),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
            live: None,
            align: None,
        };
        let task = tokio::spawn(run_stream(ctx));
        let mut sa = Synth::new(0, 900_000);
        let mut seen = Seen::default();
        for step in 0..100u64 {
            a.feed(sa.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rx, step * 20 + 20, &mut seen);
        }
        assert!(!seen.video.is_empty());
        assert_eq!(stats.aligned_packets.get(), 0);
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    /// Audio went out in content order without a gap or a repeat: one frame (20 ms of content,
    /// 1800 ticks) after the other.
    fn check_audio_joined(seen: &Seen) {
        for w in seen.audio.windows(2) {
            let (a, b) = (content_ms(w[0].1), content_ms(w[1].1));
            assert_eq!(b, a + 20, "audio content {a} ms then {b} ms");
            assert_eq!(
                crate::stream::splice::pts_diff(w[1].2, w[0].2),
                1800,
                "audio PTS step between {w:?}"
            );
        }
    }

    /// A switch to an input of the same content that lags 1.3 s (not a whole GOP, so a wrong
    /// timeline offset would show): the output stays on the plan, and the content is joined at
    /// a keyframe: nothing repeats and nothing is skipped, video or audio (the plan's 3.5 s
    /// cover the 1.3 s the cut waits for the lagging input).
    async fn switch_to_a_lagging_input_stays_on_schedule(pipeline: Pipeline) {
        let handle = align_handle(2000);
        handle.set_schedule(Some(synth_plan(Instant::now(), 3_500)));
        let mut rig = align_rig(&handle, pipeline);
        let seen = run_aligned(&mut rig, 1_300, 16_000, &[(6_000, "b")]).await;
        let longest = check_on_schedule(&seen, 3_500);
        assert!(longest <= 20, "{longest} ms of content skipped");
        check_audio_joined(&seen);
        assert!(seen.video.iter().any(|v| content_ms(v.1) > 9_000));
        let status = handle.status();
        assert_eq!(status.input.as_deref(), Some("b"));
        assert_eq!(
            status.facts.state,
            crate::align::AlignState::Aligned,
            "{status:?}"
        );
        assert_eq!(status.facts.counters.overlaps, 0, "nothing repeated");
        let switches = rig.switch_texts();
        assert!(
            switches
                .iter()
                .any(|t| t.contains("content joined at a keyframe")),
            "{switches:?}"
        );
        rig.stop().await;
    }

    /// A handle that covers the lag of both inputs of the rig, alone (no plan).
    fn covering_handle() -> crate::align::AlignHandle {
        let handle = align_handle(2000);
        let mut config = handle.config();
        config.alone = true;
        config.covered = vec!["a".to_owned(), "b".to_owned()];
        handle.set_config(config);
        handle
    }

    /// `cover_backups` with inputs that lag 0 and 5 s: a→b at 6 s (the lag of `b` is not known
    /// yet: the output waits for it once), b→a at 18 s, a→b at 30 s. No switch repeats or
    /// skips content, and after the first one the output plays on without a pause.
    #[tokio::test(start_paused = true)]
    async fn covered_backups_join_without_a_pause() {
        let handle = covering_handle();
        let mut rig = align_rig(&handle, processor());
        let switches = [(6_000, "b"), (18_000, "a"), (30_000, "b")];
        let seen = run_aligned(&mut rig, 5_000, 46_000, &switches).await;
        let mut longest = 0;
        for w in seen.video.windows(2) {
            let (a, b) = (w[0].1 % B_BASE, w[1].1 % B_BASE);
            assert!(b > a, "content {b} after {a}: out of order or repeated");
            longest = longest.max(content_ms(b) - content_ms(a));
        }
        assert!(longest <= 20, "{longest} ms of content skipped");
        check_audio_joined(&seen);
        assert!(seen.video.iter().any(|v| content_ms(v.1) > 30_000));
        // Out evenly once the lag is known: no pause after 15 s of output.
        let pause = seen
            .video
            .windows(2)
            .filter(|w| w[0].0 >= 15_000)
            .map(|w| w[1].0 - w[0].0)
            .max()
            .unwrap_or(0);
        assert!(pause <= 100, "output paused {pause} ms");
        let switches = rig.switch_texts();
        assert_eq!(
            switches
                .iter()
                .filter(|t| t.contains("content joined at a keyframe"))
                .count(),
            3,
            "{switches:?}"
        );
        let status = handle.status();
        assert_eq!(status.facts.counters.steps_wait, 1, "{status:?}");
        assert_eq!(status.facts.counters.steps_drop, 0, "{status:?}");
        rig.stop().await;
    }

    /// A radio channel (the PCR on the audio): the switch joins the content at a packet of
    /// the PCR grid, to the lagging input and back to the leading one, without a gap or a
    /// repeat in the audio.
    #[tokio::test(start_paused = true)]
    async fn a_radio_channel_joins_at_the_pcr_grid() {
        let handle = align_handle(2000);
        handle.set_schedule(Some(synth_plan(Instant::now(), 3_500)));
        let mut rig = align_rig(&handle, processor());
        let inputs = (
            Synth::new(0, 900_000).radio(),
            Synth::new(0, 900_000).radio(),
        );
        let switches = [(6_000, "b"), (12_000, "a")];
        let seen = run_aligned_with(&mut rig, inputs, 1_300, 20_000, &switches).await;
        assert!(seen.video.is_empty());
        assert!(seen.audio.iter().any(|a| content_ms(a.1) > 14_000));
        check_audio_joined(&seen);
        let switches = rig.switch_texts();
        assert_eq!(
            switches
                .iter()
                .filter(|t| t.contains("content joined at a PCR packet"))
                .count(),
            2,
            "{switches:?}"
        );
        rig.stop().await;
    }

    /// Inputs further apart than the join window (the maximum) are not joined: the usual cut.
    #[tokio::test(start_paused = true)]
    async fn inputs_further_apart_than_the_window_get_the_usual_cut() {
        let handle = align_handle(2000);
        let mut config = handle.config();
        config.max = Duration::from_secs(3);
        handle.set_config(config);
        let mut rig = align_rig(&handle, processor());
        let seen = run_aligned(&mut rig, 4_000, 14_000, &[(8_000, "b")]).await;
        assert!(
            seen.video
                .iter()
                .any(|v| v.1 >= B_BASE || content_ms(v.1) > 5_000)
        );
        let switches = rig.switch_texts();
        assert!(!switches.is_empty());
        assert!(
            switches.iter().all(|t| !t.contains("content joined")),
            "{switches:?}"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_switch_to_a_lagging_input_stays_on_schedule_with_continuous_timestamps() {
        switch_to_a_lagging_input_stays_on_schedule(processor()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_switch_to_a_lagging_input_stays_on_schedule_with_passthrough_timestamps() {
        use crate::stream::PipelineFactory;
        let pipeline = crate::ProcessorFactory::new(crate::ProcessingSpec {
            timestamps: crate::Timestamps::Passthrough,
            ..crate::ProcessingSpec::default()
        })
        .build();
        switch_to_a_lagging_input_stays_on_schedule(pipeline).await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_source_pts_survives_three_switches() {
        let handle = align_handle(2000);
        handle.set_schedule(Some(synth_plan(Instant::now(), 3_500)));
        let mut rig = align_rig(&handle, processor());
        let mut samples = Vec::new();
        let mut seen = Seen::default();
        let mut sa = Synth::new(0, 900_000);
        let mut sb = Synth::new(0, 900_000);
        let switches = [(5_000u64, "b"), (10_000, "a"), (15_000, "b")];
        for step in 0..(24_000 / 20) {
            let t = step * 20;
            if let Some((_, input)) = switches.iter().find(|(at, _)| *at == t) {
                rig.backup.select(Some((*input).to_owned()));
            }
            rig.a.feed(sa.step());
            if t >= 1_300 {
                rig.b.feed(sb.step());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rig.rx, t + 20, &mut seen);
            samples.extend(handle.status().facts.samples.iter().map(|s| s.pts));
        }
        // Three switches happened; the output timeline was rebased on each.
        let status = rig.backup.status();
        assert_eq!(status.on_air.as_deref(), Some("b"));
        // Every keyframe sample is a keyframe of the input: PTS of content step 50 k.
        samples.sort_unstable();
        samples.dedup();
        assert!(samples.len() >= 15, "{} samples", samples.len());
        for pts in samples {
            let rel = pts - (900_000 + 7200);
            assert_eq!(rel % 90_000, 0, "sample PTS {pts} is not a source keyframe");
        }
        // On the plan throughout, and nothing skipped at any of the switches: to the lagging
        // input the cut waits for it, to the leading one the old input plays on until it
        // reaches what the leading one buffered.
        let longest = check_on_schedule(&seen, 3_500);
        assert!(longest <= 20, "{longest} ms of content skipped");
        check_audio_joined(&seen);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_buffer_survives_a_restart_of_the_stream_task() {
        let handle = align_handle(2000);
        handle.set_schedule(Some(synth_plan(Instant::now(), 3_000)));
        let mut sa = Synth::new(0, 900_000);
        let mut seen = Seen::default();
        let mut rig = align_rig(&handle, processor());
        for step in 0..(4_000 / 20) {
            rig.a.feed(sa.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rig.rx, step * 20 + 20, &mut seen);
        }
        assert!(handle.status().facts.buffer_bytes > 0);
        // The task stops; a new run of it takes the buffer over, and the input goes on where
        // it was.
        rig.stop().await;
        let mut rig = align_rig(&handle, processor());
        for step in (4_000 / 20)..(10_000 / 20) {
            rig.a.feed(sa.step());
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_av(&mut rig.rx, step * 20 + 20, &mut seen);
        }
        // What the buffer held went out after the restart, on the plan, nothing twice, the
        // counters and timestamps continuous across the restart.
        assert!(
            seen.video
                .iter()
                .any(|v| v.0 > 4_020 && content_ms(v.1) < 3_900)
        );
        // The only content missing is what the input sent while the new run was starting it.
        for w in seen.video.windows(2) {
            let (a, b) = (content_ms(w[0].1), content_ms(w[1].1));
            assert!(
                b - a <= 20 || (3_900..=4_000).contains(&a),
                "{a} ms to {b} ms"
            );
        }
        let longest = check_on_schedule(&seen, 3_000);
        assert!(longest <= 200, "{longest} ms of content skipped");
        rig.stop().await;
    }
}
