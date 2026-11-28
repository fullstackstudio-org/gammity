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
//! When the controller picks another input, the pipeline moves only once the PAT/PMT of the
//! new input are known from its monitor (or after [`SWITCH_GATE`]); until then the old input
//! stays on air. On the move the stages are told through [`Pipeline::input_switch`]: the
//! selector takes the new program plan from the known PSI (the PMT gets a new version only if
//! the composition differs), `cc_fix` continues every continuity counter and flags a
//! discontinuity on the PCR PID.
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

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::batch::TsBatch;
use crate::bus::{RecvError, SourceBusRx, StreamBusTx, TryRecvError};
use crate::chunk::TsChunk;
use crate::psi_snapshot::{PsiSnapshot, PsiTracker};
use crate::registry::{RegistryError, SourceRegistry, SourceSubscription};
use crate::stats::StreamStats;
use crate::stream::backup::{BackupController, BackupEvent, InputDesc, SwitchReason};
use crate::stream::control::{
    BackupHandle, BackupStatus, InputBackupStatus, StreamEvent, StreamEventKind, SwitchRecord,
    unix_ms,
};
use crate::stream::health::{self, HealthProbe, HealthSample, InputMonitor};
use crate::stream::{InputSlotSpec, Pipeline, StageCtx, StreamCarry, StreamId, StreamSettings};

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
        }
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

    /// Tells the pipeline that input `input` is on air from now on; `psi` is what is already
    /// known of its PAT/PMT.
    pub(crate) fn switch_input(
        &mut self,
        input: usize,
        psi: Option<Arc<crate::analyzer::PsiSnapshot>>,
        now: Instant,
    ) {
        self.ctx.now = now;
        self.ctx.input = input;
        self.ctx.input_psi = psi;
        self.pipeline.input_switch(&mut self.ctx);
        self.ctx.input_psi = None;
    }

    /// Runs one input chunk through the pipeline and publishes every full output chunk.
    pub(crate) fn ingest(&mut self, chunk: &TsChunk, now: Instant) {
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
            let chunk = TsChunk::new_unchecked(data, recv);
            self.stats.output_chunks.inc();
            self.stats.output_packets.add(chunk.packet_count() as u64);
            self.psi.observe(&chunk);
            self.out.send(chunk);
        }
    }

    /// Processes the input chunks that are ready right now, at most `budget` of them.
    pub(crate) fn drain_ready(&mut self, rx: &mut SourceBusRx, budget: usize) -> BurstOutcome {
        let mut out = BurstOutcome {
            processed: 0,
            exhausted: false,
            closed: false,
        };
        while out.processed < budget {
            match rx.try_recv() {
                Ok(chunk) => {
                    self.ingest(&chunk, Instant::now());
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

/// How long a switch waits for the PAT/PMT of the new input before it happens anyway.
pub(crate) const SWITCH_GATE: Duration = Duration::from_secs(3);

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
    /// The pipeline has been fed from an input before (a later activation is a switch).
    had_input: bool,
    /// A switch waiting for the PAT/PMT of its target, since when.
    pending: Option<(usize, Instant)>,
    last_switch: Option<SwitchRecord>,
    /// Control steps until the status is published again without news.
    publish_in: u32,
    /// Cancels the input monitors when the stream task ends.
    cancel: CancellationToken,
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
        Self {
            id,
            inputs,
            backup,
            registry,
            ctl,
            monitors: (0..n).map(|_| None).collect(),
            probes: vec![None; n],
            on_air: None,
            sub: None,
            had_input: false,
            pending: None,
            last_switch: None,
            publish_in: 0,
            cancel: cancel.child_token(),
        }
    }

    fn input_id(&self, i: usize) -> String {
        self.inputs.get(i).map(|s| s.id.clone()).unwrap_or_default()
    }

    fn set_manual(&mut self, manual: Option<String>) {
        let index = manual.and_then(|m| self.inputs.iter().position(|s| s.id == m));
        self.ctl.set_manual(index);
    }

    /// One control step: measure, decide, start/stop inputs, move the pipeline.
    fn step(&mut self, core: &mut StreamCore, now: Instant) -> Result<(), StreamError> {
        let wall = now.into_std();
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
                let cond = probe.update(sample, wall);
                let since = probe.no_data_since(wall).filter(|_| cond.no_data);
                self.ctl.report_since(i, cond, since.unwrap_or(wall), wall);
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

    /// Moves the pipeline to the controller's active input once that input's PAT/PMT are
    /// known (or [`SWITCH_GATE`] passed).
    fn move_pipeline(&mut self, core: &mut StreamCore, now: Instant) -> Result<(), StreamError> {
        let target = self.ctl.active();
        if target == self.on_air {
            self.pending = None;
            if self.sub.is_none()
                && let Some(i) = self.on_air
            {
                // The source bus of the input on air closed: subscribe again.
                let slot = &self.inputs[i];
                self.sub = Some(self.registry.subscribe(&slot.source, slot.demand.clone())?);
            }
            return Ok(());
        }
        let Some(t) = target else {
            // Every input failed and the policy says stop.
            core.flush_pending();
            self.sub = None;
            self.on_air = None;
            self.pending = None;
            core.set_active_input(NO_INPUT);
            return Ok(());
        };
        let slot = &self.inputs[t];
        let psi = slot
            .analyzer
            .psi()
            .filter(|psi| health::program_known(psi, slot.pnr));
        let since = match self.pending {
            Some((p, since)) if p == t => since,
            _ => {
                self.pending = Some((t, now));
                now
            }
        };
        let gate_open =
            !self.had_input || psi.is_some() || now.saturating_duration_since(since) >= SWITCH_GATE;
        if !gate_open {
            return Ok(());
        }
        let sub = self.registry.subscribe(&slot.source, slot.demand.clone())?;
        core.set_input_pnr(slot.pnr);
        if self.had_input {
            core.flush_pending();
            core.switch_input(t, psi, now);
        } else {
            // The first input on air is not a switch, but the stages must know which slot it
            // is (per-input settings such as descrambling).
            core.set_first_input(t);
        }
        let from = self.on_air.map(|i| self.input_id(i));
        let to = self.input_id(t);
        if self.ctl.all_failed() {
            // Trying the inputs one by one while none delivers: not news every time.
            tracing::debug!(stream = %self.id, from = from.as_deref().unwrap_or("-"), to = %to, "input selected");
        } else {
            tracing::info!(stream = %self.id, from = from.as_deref().unwrap_or("-"), to = %to, "input on air");
        }
        self.sub = Some(sub);
        self.on_air = Some(t);
        self.had_input = true;
        self.pending = None;
        core.set_active_input(t as u64);
        Ok(())
    }

    fn on_event(&mut self, event: BackupEvent) {
        // While every input has failed, the controller keeps cycling through them; each try is
        // a switch and an input-down event. Keep the state (last switch) but log at debug and
        // send no stream events, so an outage is one "all inputs failed" and not a flood.
        if self.ctl.all_failed() {
            match event {
                BackupEvent::Switch { from, to, reason }
                    if matches!(reason, SwitchReason::Failover(_)) =>
                {
                    let from_id = from.map(|i| self.input_id(i));
                    let to_id = self.input_id(to);
                    tracing::debug!(stream = %self.id, from = from_id.as_deref().unwrap_or("-"), to = %to_id, reason = %reason, "trying input");
                    self.last_switch = Some(SwitchRecord {
                        from: from_id,
                        to: to_id,
                        reason: reason.to_string(),
                        at_ms: unix_ms(),
                    });
                    return;
                }
                BackupEvent::InputDown { input, cause } => {
                    tracing::debug!(stream = %self.id, input = %self.input_id(input), %cause, "input unavailable");
                    return;
                }
                _ => {}
            }
        }
        let (kind, input, from, reason) = match event {
            BackupEvent::Switch { from, to, reason } => {
                let from_id = from.map(|i| self.input_id(i));
                let to_id = self.input_id(to);
                let text = reason.to_string();
                if matches!(reason, SwitchReason::Failover(_)) {
                    tracing::warn!(stream = %self.id, from = from_id.as_deref().unwrap_or("-"), to = %to_id, reason = %text, "input switch");
                } else {
                    tracing::info!(stream = %self.id, from = from_id.as_deref().unwrap_or("-"), to = %to_id, reason = %text, "input switch");
                }
                self.last_switch = Some(SwitchRecord {
                    from: from_id.clone(),
                    to: to_id.clone(),
                    reason: text.clone(),
                    at_ms: unix_ms(),
                });
                (StreamEventKind::InputSwitch, Some(to_id), from_id, text)
            }
            BackupEvent::InputDown { input, cause } => {
                let id = self.input_id(input);
                tracing::warn!(stream = %self.id, input = %id, %cause, "input unavailable");
                (
                    StreamEventKind::InputDown,
                    Some(id),
                    None,
                    format!("input unavailable ({cause})"),
                )
            }
            BackupEvent::InputUp { input } => {
                let id = self.input_id(input);
                tracing::info!(stream = %self.id, input = %id, "input available");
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
            })
            .collect();
        self.backup.publish(BackupStatus {
            mode: Some(snap.mode),
            manual: snap.manual.map(|i| self.input_id(i)),
            active: snap.active.map(|i| self.input_id(i)),
            on_air: self.on_air.map(|i| self.input_id(i)),
            all_failed: snap.all_failed,
            preparing: snap.preparing,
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
async fn recv_on_air(sub: &mut Option<SourceSubscription>) -> Result<TsChunk, RecvError> {
    match sub {
        Some(s) => s.rx().recv().await,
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
    } = ctx;
    stats.active_input.set(NO_INPUT);
    if inputs.is_empty() {
        // A stream without inputs has nothing to do until it is stopped.
        cancel.cancelled().await;
        return Ok(());
    }
    let mut policy_rx = backup.subscribe_policy();
    let mut manual_rx = backup.subscribe_manual();
    policy_rx.borrow_and_update();
    manual_rx.borrow_and_update();
    let mut failover = Failover::new(id, inputs, backup, registry, &cancel);

    let budget = settings.budget.max(1);
    let mut core = StreamCore::new(pipeline, out, Arc::clone(&stats), settings)
        .with_psi_snapshot(psi)
        .with_carry(carry);
    failover.step(&mut core, Instant::now())?;

    let timer = tokio::time::sleep_until(Instant::now());
    tokio::pin!(timer);
    let mut armed: Option<Instant> = None;
    let mut control = tokio::time::interval(CONTROL_TICK);
    control.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let result = loop {
        // No input on air: no timer-driven stages either (no PSI without an input).
        let deadline = failover.on_air.and(core.next_deadline());
        if deadline != armed {
            if let Some(d) = deadline {
                timer.as_mut().reset(d);
            }
            armed = deadline;
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break Ok(()),
            _ = &mut timer, if armed.is_some() => {
                let now = Instant::now();
                core.tick_due(now);
                core.flush_due(now);
                // Re-arm from the new deadlines even if they equal the old value.
                armed = None;
            }
            _ = control.tick() => {
                if let Err(e) = failover.step(&mut core, Instant::now()) {
                    break Err(e);
                }
            }
            changed = policy_rx.changed() => {
                if changed.is_ok() {
                    let policy = *policy_rx.borrow_and_update();
                    failover.ctl.set_policy(policy);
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
            received = recv_on_air(&mut failover.sub) => match received {
                Ok(chunk) => {
                    core.ingest(&chunk, Instant::now());
                    let Some(sub) = failover.sub.as_mut() else { continue };
                    let burst = core.drain_ready(sub.rx(), budget - 1);
                    if burst.closed {
                        failover.sub = None;
                    }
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
        let first = core.drain_ready(&mut in_rx, 64);
        assert_eq!(
            first,
            BurstOutcome {
                processed: 64,
                exhausted: true,
                closed: false
            }
        );
        let second = core.drain_ready(&mut in_rx, 64);
        assert_eq!(second.processed, 36);
        assert!(!second.exhausted);
        assert_eq!(stats.input_chunks.get(), 100);
        drop(input);
        assert!(core.drain_ready(&mut in_rx, 64).closed);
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

    /// PAT/PMT (optionally) and `n` video packets on 0x100 with sequence numbers from `seq`
    /// (their continuity counter is `seq & 0xF`).
    fn av_chunk(seq: u64, n: usize, psi: bool) -> TsChunk {
        let mut data = Vec::new();
        if psi {
            let p = psi_chunk();
            data.extend_from_slice(&p.data()[..2 * 188]);
        }
        for k in 0..n as u64 {
            data.extend_from_slice(&mock::packet(0x100, seq + k));
        }
        TsChunk::new_unchecked(bytes::Bytes::from(data), std::time::Instant::now())
    }

    /// Output video packets: (ms since start, sequence number, continuity counter).
    #[derive(Default)]
    struct Seen {
        video: Vec<(u64, u64, u8)>,
        discontinuities: usize,
    }

    fn drain_video(rx: &mut crate::bus::BusRx, t_ms: u64, seen: &mut Seen) {
        while let Ok(c) = rx.try_recv() {
            for p in c.packets() {
                let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
                if pid != 0x100 {
                    continue;
                }
                let has_payload = p[3] & 0x10 != 0;
                let has_af = p[3] & 0x20 != 0;
                if has_payload {
                    if let Some(seq) = mock::seq(p) {
                        seen.video.push((t_ms, seq, p[3] & 0x0F));
                    }
                } else if has_af && p[4] > 0 && p[5] & 0x80 != 0 {
                    seen.discontinuities += 1;
                }
            }
        }
    }

    const B_BASE: u64 = 1_000_007;

    #[tokio::test(start_paused = true)]
    async fn failover_to_the_backup_and_back_keeps_continuity() {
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
        let stats = Arc::new(StreamStats::default());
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
            stats: Arc::clone(&stats),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::default(),
            cancel: cancel.clone(),
        };
        let task = tokio::spawn(run_stream(ctx));

        // The primary stops sending from 5 s to 12 s; the backup sends all the time it runs.
        let (stop, resume) = (5_000u64, 12_000u64);
        let mut seq_a = 0u64;
        let mut seq_b = B_BASE;
        let mut seen = Seen::default();
        let mut backup_ran_early = false;
        for step in 0..(20_000 / 20) {
            let t = step * 20;
            let psi = step % 5 == 0;
            if !(stop..resume).contains(&t) && a.feed(av_chunk(seq_a, 3, psi)) {
                seq_a += 3;
            }
            if b.feed(av_chunk(seq_b, 3, psi)) {
                seq_b += 3;
            }
            if t < stop && b.is_running() {
                backup_ran_early = true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_video(&mut rx, t + 20, &mut seen);
        }
        assert!(
            !backup_ran_early,
            "cold standby must not run while the primary is healthy"
        );

        // Continuity counters run on without a break over both switches.
        for w in seen.video.windows(2) {
            assert_eq!(
                w[1].2,
                (w[0].2 + 1) & 0x0F,
                "CC break between {:?} and {:?}",
                w[0],
                w[1]
            );
        }
        assert!(seen.discontinuities >= 2, "a discontinuity per switch");

        let first_b = seen
            .video
            .iter()
            .find(|v| v.1 >= B_BASE)
            .expect("the backup went on air");
        assert!(
            first_b.0 <= stop + 2_000 + 1_000,
            "backup on air at {} ms, primary stopped at {stop} ms",
            first_b.0
        );
        let back = seen
            .video
            .iter()
            .find(|v| v.0 > first_b.0 && v.1 < B_BASE)
            .expect("returned to the primary");
        assert!(
            back.0 >= resume + 3_000 && back.0 <= resume + 3_000 + 1_000,
            "returned at {} ms, primary resumed at {resume} ms",
            back.0
        );
        assert!(seen.video.last().is_some_and(|v| v.1 < B_BASE));

        let status = backup.status();
        assert_eq!(status.on_air.as_deref(), Some("a"));
        assert_eq!(status.active.as_deref(), Some("a"));
        assert_eq!(status.inputs[0].priority, 1);
        assert_eq!(
            status.last_switch.as_ref().map(|s| s.to.as_str()),
            Some("a")
        );
        let mut switches = Vec::new();
        while let Ok(e) = events.try_recv() {
            if e.kind == crate::StreamEventKind::InputSwitch {
                switches.push((e.input.unwrap_or_default(), e.reason));
            }
        }
        assert_eq!(switches.len(), 3, "{switches:?}");
        assert_eq!(switches[1].0, "b");
        assert!(switches[1].1.starts_with("failover"), "{switches:?}");
        assert_eq!(switches[2].0, "a");
        assert!(switches[2].1.starts_with("return"), "{switches:?}");

        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn manual_switch_and_back_to_automatic() {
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
        };
        let task = tokio::spawn(run_stream(ctx));
        let mut seq_a = 0u64;
        let mut seq_b = B_BASE;
        let mut seen = Seen::default();
        for step in 0..(10_000 / 20) {
            let t = step * 20;
            if t == 2_000 {
                backup.select(Some("b".to_owned()));
            }
            if t == 6_000 {
                backup.select(None);
            }
            let psi = step % 5 == 0;
            if a.feed(av_chunk(seq_a, 3, psi)) {
                seq_a += 3;
            }
            if b.feed(av_chunk(seq_b, 3, psi)) {
                seq_b += 3;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_video(&mut rx, t + 20, &mut seen);
        }
        let on_b: Vec<u64> = seen
            .video
            .iter()
            .filter(|v| v.1 >= B_BASE)
            .map(|v| v.0)
            .collect();
        let first = *on_b.first().expect("manual switch to b");
        let last = *on_b.last().expect("b on air");
        // The switch waits for b's PAT/PMT (it starts cold), then holds until automatic mode
        // returns to the healthy higher priority input after return_after.
        assert!((2_000..=2_600).contains(&first), "b on air at {first} ms");
        assert!(
            (7_900..=9_200).contains(&last),
            "b left the air at {last} ms"
        );
        assert!(seen.video.last().is_some_and(|v| v.1 < B_BASE));
        for w in seen.video.windows(2) {
            assert_eq!(w[1].2, (w[0].2 + 1) & 0x0F, "CC break at {:?}", w[1]);
        }
        assert_eq!(backup.status().manual, None);
        cancel.cancel();
        assert_eq!(task.await.expect("join"), Ok(()));
        registry.shutdown().await;
    }
}
