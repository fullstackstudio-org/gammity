//! The stream task: input slot -> selector -> stages -> stream bus.
//!
//! The synchronous part ([`StreamCore`]) holds the pipeline, the batch and the flush rule,
//! and takes the current time as a parameter so it can be unit tested without a runtime.
//! [`run_stream`] is the async shell: it subscribes the active input slot, applies the
//! fairness budget and the flush timer, and stops on cancellation.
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
use crate::stream::{InputSlotSpec, Pipeline, StageCtx, StreamCarry, StreamSettings};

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

/// An input slot of a running stream task.
#[derive(Debug)]
struct InputSlot {
    spec: InputSlotSpec,
    sub: Option<SourceSubscription>,
}

/// Everything the stream task needs; built by the supervisor on every (re)start.
#[derive(Debug)]
pub(crate) struct StreamTaskCtx {
    pub inputs: Vec<InputSlotSpec>,
    pub pipeline: Pipeline,
    pub settings: StreamSettings,
    pub registry: SourceRegistry,
    pub out: StreamBusTx,
    pub stats: Arc<StreamStats>,
    pub psi: Arc<PsiSnapshot>,
    pub carry: StreamCarry,
    pub cancel: CancellationToken,
}

/// Runs a stream until cancelled (`Ok`) or its input fails (`Err`). A panic in a stage
/// unwinds out of this future; the supervisor catches it via the join handle.
pub(crate) async fn run_stream(ctx: StreamTaskCtx) -> Result<(), StreamError> {
    let StreamTaskCtx {
        inputs,
        pipeline,
        settings,
        registry,
        out,
        stats,
        psi,
        carry,
        cancel,
    } = ctx;
    let mut slots: Vec<InputSlot> = inputs
        .into_iter()
        .map(|spec| InputSlot { spec, sub: None })
        .collect();
    let active = 0usize;
    stats.active_input.set(active as u64);
    let Some(slot) = slots.get_mut(active) else {
        // A stream without inputs has nothing to do until it is stopped.
        cancel.cancelled().await;
        return Ok(());
    };
    let sub = slot
        .sub
        .insert(registry.subscribe(&slot.spec.source, slot.spec.demand.clone())?);

    let budget = settings.budget.max(1);
    let mut core = StreamCore::new(pipeline, out, Arc::clone(&stats), settings)
        .with_psi_snapshot(psi)
        .with_carry(carry);
    let timer = tokio::time::sleep_until(Instant::now());
    tokio::pin!(timer);
    let mut armed: Option<Instant> = None;

    let result = loop {
        let deadline = core.next_deadline();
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
            received = sub.rx().recv() => match received {
                Ok(chunk) => {
                    core.ingest(&chunk, Instant::now());
                    let burst = core.drain_ready(sub.rx(), budget - 1);
                    if burst.closed {
                        break Err(StreamError::InputClosed);
                    }
                    if burst.exhausted {
                        // Fairness: give other tasks on this worker a turn.
                        stats.budget_yields.inc();
                        tokio::task::yield_now().await;
                    }
                }
                Err(RecvError::Lagged(n)) => stats.input_lagged_chunks.add(n),
                Err(RecvError::Closed) => break Err(StreamError::InputClosed),
            },
        }
    };
    if result.is_ok() {
        core.flush_pending();
    }
    drop(slots);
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
            inputs: vec![InputSlotSpec {
                source: source.as_factory(),
                demand: crate::Demand::all(),
            }],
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
            inputs: vec![InputSlotSpec {
                source: source.as_factory(),
                demand: crate::Demand::all(),
            }],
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
            inputs: Vec::new(),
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
}
