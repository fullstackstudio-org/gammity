//! The stream task: input slot -> selector -> stages -> stream bus.
//!
//! The synchronous part ([`StreamCore`]) holds the pipeline, the batch and the flush rule,
//! and takes the current time as a parameter so it can be unit tested without a runtime.
//! [`run_stream`] is the async shell: it subscribes the active input slot, applies the
//! fairness budget and the flush timer, and stops on cancellation.

use std::sync::Arc;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::batch::TsBatch;
use crate::bus::{RecvError, SourceBusRx, StreamBusTx, TryRecvError};
use crate::chunk::TsChunk;
use crate::psi_snapshot::{PsiSnapshot, PsiTracker};
use crate::registry::{RegistryError, SourceRegistry, SourceSubscription};
use crate::stats::StreamStats;
use crate::stream::{InputSlotSpec, Pipeline, StageCtx, StreamSettings};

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
        }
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
        let ctx = &mut self.ctx;
        ctx.now = now;
        self.pipeline.selector.select(chunk, &mut self.batch, ctx);
        for stage in &mut self.pipeline.stages {
            stage.process(&mut self.batch, ctx);
        }
        self.batch.commit();
        if self.batch.committed_len() > 0 && self.pending_recv.is_none() {
            self.pending_recv = Some(chunk.recv());
        }

        let mut emitted = false;
        while self.batch.committed_len() >= self.settings.chunk_packets {
            let recv = self.pending_recv.take().unwrap_or(chunk.recv());
            self.publish(self.settings.chunk_packets, recv);
            emitted = true;
        }
        if self.batch.committed_len() == 0 {
            self.pending_since = None;
            self.pending_recv = None;
        } else if emitted {
            // The remainder came from this chunk.
            self.pending_since = Some(now);
            self.pending_recv = Some(chunk.recv());
        } else {
            self.pending_since.get_or_insert(now);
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
    let mut core =
        StreamCore::new(pipeline, out, Arc::clone(&stats), settings).with_psi_snapshot(psi);
    let flush_timer = tokio::time::sleep_until(Instant::now());
    tokio::pin!(flush_timer);
    let mut armed: Option<Instant> = None;

    let result = loop {
        let deadline = core.flush_deadline();
        if deadline != armed {
            if let Some(d) = deadline {
                flush_timer.as_mut().reset(d);
            }
            armed = deadline;
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break Ok(()),
            _ = &mut flush_timer, if armed.is_some() => {
                core.flush_due(Instant::now());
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
