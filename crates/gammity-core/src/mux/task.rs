//! The tasks of a running multiplex (MUX-AD-10): one mux task and one ingest task per
//! service.
//!
//! ```text
//! StreamBus --ingest task (per service)--> bounded channel (try_send) --> mux task
//! mux task: every 5 ms drain the channel into MuxCore::push, MuxCore::poll(now),
//!   publish the slots as chunks of 7 packets on the mux bus
//! ```
//!
//! - An ingest task subscribes to the bus of its service's stream (looked up in the
//!   [`SupervisorView`]) and forwards every chunk with its arrival time. It never waits for the
//!   mux task: a full channel counts as lost input, like a `Lagged` of the stream bus (both
//!   reach [`MuxCore::note_lagged`]; the CC jump stays visible). A stream that is not there
//!   (disabled, or still starting) leaves the service `waiting`; the task looks again when the
//!   runtime rebinds (after every config apply) and every half second. A stream that is added
//!   again has a new bus: the task resubscribes.
//! - The mux task owns the [`MuxCore`] with its [`MuxSi`] and [`MuxEit`]. A live spec change
//!   goes through [`MuxCore::apply`] (ingest tasks follow the services); a change that needs
//!   a restart ends the attempt with [`Outcome::Restart`] after saving the [`MuxCarry`], and
//!   the runner starts the next attempt at once from that carry. The carry is also saved
//!   every second, so a panic loses at most a second of continuity state.
//! - A panicking ingest task is restarted by the mux task (with a short delay); only its
//!   service misses input meanwhile.
//!
//! The mux bus also feeds the analyzer of the multiplex and its PSI snapshot (PAT and PMTs
//! for HTTP clients that join late).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwap;
use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::analyzer::{Analyzer, AnalyzerHandle};
use crate::bus::{RecvError, StreamBusTx};
use crate::chunk::TsChunk;
use crate::mux::clock::{Ticks, ticks_from_duration};
use crate::mux::{
    EitFeeds, EitFlags, MuxCarry, MuxCore, MuxEit, MuxSi, MuxSpec, MuxStats, NetworkDirectory,
};
use crate::outputs::supervise_attempt;
use crate::psi_snapshot::{PsiSnapshot, PsiTracker};
use crate::publisher::MuxTaskStats;
use crate::restart::{Backoff, Exit, RestartPolicy, sleep_or_cancel};
use crate::stream::StreamId;
use crate::stream::stages::PsiVersionStore;
use crate::supervisor::SupervisorView;

/// Period of the mux task.
pub const MUX_TICK: Duration = Duration::from_millis(5);

/// Packets per chunk on the mux bus.
pub const CHUNK_PACKETS: usize = 7;

/// Chunks the channel from the ingest tasks holds (shared by all services).
const INGEST_QUEUE: usize = 8192;

/// How often an ingest task without a stream looks again.
const LOOKUP_INTERVAL: Duration = Duration::from_millis(500);

/// Delay before a crashed ingest task is started again.
const INGEST_RESTART_DELAY: Duration = Duration::from_millis(500);

/// The mux clock: 27 MHz ticks since an epoch shared by every attempt of the task, so the
/// grid of a restarted core continues on the same time line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MuxClock {
    epoch: Instant,
}

impl MuxClock {
    pub(crate) fn new() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }

    pub(crate) fn ticks(self, at: Instant) -> Ticks {
        ticks_from_duration(at.saturating_duration_since(self.epoch))
    }
}

/// Everything one multiplex task needs. Cloned into every attempt.
#[derive(Debug, Clone)]
pub(crate) struct MuxTaskCtx {
    pub(crate) id: StreamId,
    pub(crate) spec: watch::Receiver<Arc<MuxSpec>>,
    pub(crate) bus: StreamBusTx,
    pub(crate) psi: Arc<PsiSnapshot>,
    pub(crate) stats: Arc<ArcSwap<MuxStats>>,
    pub(crate) analyzer: AnalyzerHandle,
    pub(crate) task: Arc<MuxTaskStats>,
    pub(crate) carry: Arc<Mutex<Option<MuxCarry>>>,
    pub(crate) view: SupervisorView,
    pub(crate) network: NetworkDirectory,
    pub(crate) versions: PsiVersionStore,
    pub(crate) feeds: EitFeeds,
    pub(crate) rebind: watch::Receiver<u64>,
    pub(crate) clock: MuxClock,
    pub(crate) tracker: TaskTracker,
    pub(crate) restart: RestartPolicy,
    pub(crate) stop_timeout: Duration,
    pub(crate) cancel: CancellationToken,
}

/// How an attempt of the mux task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Cancelled (the multiplex stops or restarts on request).
    Stopped,
    /// The spec needs a new core.
    Restart,
}

/// Keeps the mux task running: restarts it at once for a planned restart and with backoff
/// after a failure or panic.
pub(crate) async fn run_mux_runner(ctx: MuxTaskCtx) {
    let mut backoff = Backoff::new(ctx.restart);
    while !ctx.cancel.is_cancelled() {
        ctx.task.starts.inc();
        let attempt = ctx.clone();
        let started = Instant::now();
        let handle = ctx.tracker.spawn(run_mux(attempt));
        let Some((exit, outcome)) = supervise_attempt(handle, &ctx.cancel, ctx.stop_timeout).await
        else {
            break;
        };
        let reason = match (exit, outcome) {
            (Exit::Ok, Some(Outcome::Restart)) => {
                ctx.task.planned_restarts.inc();
                tracing::info!(mux = %ctx.id, "multiplexer restarts with the new settings");
                continue;
            }
            (Exit::Ok, _) => "multiplexer task ended".to_owned(),
            (Exit::Failed(e), _) => e,
            (Exit::Panicked(p), _) => {
                ctx.task.panics.inc();
                format!("multiplexer task panicked: {p}")
            }
        };
        let delay = backoff.next_delay(started.elapsed());
        tracing::error!(mux = %ctx.id, %reason, retry_in = ?delay, "multiplexer stopped, restarting");
        if !sleep_or_cancel(delay, &ctx.cancel).await {
            break;
        }
        ctx.task.restarts.inc();
    }
}

/// What an ingest task sends.
#[derive(Debug)]
enum Msg {
    Data {
        service: u16,
        generation: u64,
        data: Bytes,
        recv: Instant,
    },
    Lagged {
        service: u16,
        generation: u64,
        packets: u64,
    },
}

#[derive(Debug)]
struct Ingest {
    stream: String,
    generation: u64,
    cancel: CancellationToken,
    join: JoinHandle<()>,
    /// When it was found dead (restarted after [`INGEST_RESTART_DELAY`]).
    dead_since: Option<Instant>,
}

/// The ingest tasks of one attempt.
struct Ingests {
    tasks: HashMap<u16, Ingest>,
    generation: u64,
    tx: mpsc::Sender<Msg>,
    ctx: MuxTaskCtx,
}

impl Ingests {
    fn spawn(&mut self, service: u16, stream: &str) {
        self.generation += 1;
        let cancel = self.ctx.cancel.child_token();
        let task = IngestTask {
            service,
            generation: self.generation,
            stream: StreamId::new(stream),
            view: self.ctx.view.clone(),
            rebind: self.ctx.rebind.clone(),
            tx: self.tx.clone(),
            cancel: cancel.clone(),
        };
        let join = self.ctx.tracker.spawn(task.run());
        if let Some(old) = self.tasks.insert(
            service,
            Ingest {
                stream: stream.to_owned(),
                generation: self.generation,
                cancel,
                join,
                dead_since: None,
            },
        ) {
            old.cancel.cancel();
        }
    }

    /// Follows the services of `spec`: new ones get a task, gone ones and those whose
    /// stream changed lose theirs.
    fn reconcile(&mut self, spec: &MuxSpec) {
        self.tasks.retain(|id, t| {
            let keep = spec
                .services
                .iter()
                .any(|s| s.service_id == *id && s.stream == t.stream);
            if !keep {
                t.cancel.cancel();
            }
            keep
        });
        for s in &spec.services {
            if !self.tasks.contains_key(&s.service_id) {
                self.spawn(s.service_id, &s.stream);
            }
        }
    }

    /// Restarts ingest tasks that died (a panic).
    fn check(&mut self, now: Instant) {
        let mut restart = Vec::new();
        for (id, t) in &mut self.tasks {
            if !t.join.is_finished() {
                continue;
            }
            match t.dead_since {
                None => {
                    self.ctx.task.ingest_panics.inc();
                    tracing::error!(mux = %self.ctx.id, service_id = id, "ingest task ended unexpectedly; restarting it");
                    t.dead_since = Some(now);
                }
                Some(since) if now.saturating_duration_since(since) >= INGEST_RESTART_DELAY => {
                    restart.push((*id, t.stream.clone()));
                }
                Some(_) => {}
            }
        }
        for (id, stream) in restart {
            self.spawn(id, &stream);
        }
    }

    fn current(&self, service: u16, generation: u64) -> bool {
        self.tasks
            .get(&service)
            .is_some_and(|t| t.generation == generation)
    }

    fn stop(&mut self) {
        for (_, t) in self.tasks.drain() {
            t.cancel.cancel();
        }
    }
}

impl Drop for Ingests {
    fn drop(&mut self) {
        self.stop();
    }
}

fn save(ctx: &MuxTaskCtx, core: &MuxCore) {
    let carry = core.suspend();
    *ctx.carry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(carry);
}

/// One attempt of the mux task.
async fn run_mux(ctx: MuxTaskCtx) -> Result<Outcome, String> {
    let mut spec_rx = ctx.spec.clone();
    let spec = (**spec_rx.borrow_and_update()).clone();
    let now = ctx.clock.ticks(Instant::now());
    let carry = ctx
        .carry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let id = spec.id.clone();
    let core = match &carry {
        Some(c) => MuxCore::resume(spec.clone(), now, c),
        None => MuxCore::new(spec.clone(), now),
    };
    let flags = EitFlags::new();
    let si = MuxSi::new(id.clone())
        .with_network(ctx.network.clone())
        .with_version_store(ctx.versions.clone())
        .with_eit_flags(flags.clone());
    let eit = MuxEit::new(id)
        .with_version_store(ctx.versions.clone())
        .with_feeds(ctx.feeds.clone())
        .with_eit_flags(flags)
        .with_stats(Arc::clone(core.stats()));
    let mut core = core.with_si(Box::new(si)).with_eit(Box::new(eit));
    ctx.stats.store(Arc::clone(core.stats()));
    tracing::info!(
        mux = %ctx.id,
        bitrate_bps = spec.bitrate_bps,
        services = spec.services.len(),
        resumed = carry.is_some(),
        "multiplexer running"
    );

    let (tx, mut rx) = mpsc::channel(INGEST_QUEUE);
    let mut ingests = Ingests {
        tasks: HashMap::new(),
        generation: 0,
        tx,
        ctx: ctx.clone(),
    };
    ingests.reconcile(&spec);

    let mut analyzer = Analyzer::new(ctx.analyzer.clone());
    let mut psi = PsiTracker::new(Arc::clone(&ctx.psi));
    let mut tick = tokio::time::interval(MUX_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut house = tokio::time::interval(Duration::from_secs(1));
    house.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let packets_per_tick = usize::try_from(
        spec.bitrate_bps * u64::try_from(MUX_TICK.as_micros()).unwrap_or(5000) / (1_000_000 * 1504),
    )
    .unwrap_or(64);
    let mut out: Vec<u8> = Vec::new();
    let mut rest: Option<Bytes> = None;
    loop {
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => {
                flush(&ctx, &mut rest, &mut analyzer, &mut psi);
                save(&ctx, &core);
                return Ok(Outcome::Stopped);
            }
            changed = spec_rx.changed() => {
                if changed.is_err() {
                    flush(&ctx, &mut rest, &mut analyzer, &mut psi);
                    save(&ctx, &core);
                    return Ok(Outcome::Stopped);
                }
                let next = (**spec_rx.borrow_and_update()).clone();
                if core.spec() == &next {
                    continue;
                }
                if core.spec().needs_restart(&next) || core.apply(next.clone()).is_err() {
                    // The next attempt continues the counters of every packet this one
                    // made, so the short tail must go out too.
                    flush(&ctx, &mut rest, &mut analyzer, &mut psi);
                    save(&ctx, &core);
                    return Ok(Outcome::Restart);
                }
                tracing::info!(mux = %ctx.id, services = next.services.len(), "multiplexer updated live");
                ingests.reconcile(&next);
            }
            _ = house.tick() => {
                save(&ctx, &core);
                ingests.check(Instant::now());
            }
            _ = tick.tick() => {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        Msg::Data { service, generation, data, recv } => {
                            if ingests.current(service, generation) {
                                core.push(service, &data, ctx.clock.ticks(recv));
                            }
                        }
                        Msg::Lagged { service, generation, packets } => {
                            if ingests.current(service, generation) {
                                core.note_lagged(service, packets);
                            }
                        }
                    }
                }
                let now = Instant::now();
                out.reserve(packets_per_tick.saturating_mul(2).max(CHUNK_PACKETS) * TS_PACKET_SIZE);
                core.poll(ctx.clock.ticks(now), &mut out);
                publish(&ctx, &mut out, &mut rest, &mut analyzer, &mut psi, now);
            }
        }
    }
}

/// Publishes the polled packets in chunks of [`CHUNK_PACKETS`]; a short tail waits for the
/// next tick, so every chunk on the bus is full (except the last of an attempt, see
/// [`flush`]).
fn publish(
    ctx: &MuxTaskCtx,
    out: &mut Vec<u8>,
    rest: &mut Option<Bytes>,
    analyzer: &mut Analyzer,
    psi: &mut PsiTracker,
    now: Instant,
) {
    if out.is_empty() {
        return;
    }
    let mut data = Vec::new();
    if let Some(r) = rest.take() {
        data.extend_from_slice(&r);
    }
    let data: Bytes = if data.is_empty() {
        Bytes::from(std::mem::take(out))
    } else {
        data.extend_from_slice(out);
        out.clear();
        Bytes::from(data)
    };
    let size = CHUNK_PACKETS * TS_PACKET_SIZE;
    let full = data.len() / size * size;
    let std_now = now.into_std();
    let mut at = 0;
    while at < full {
        let chunk = TsChunk::new_unchecked(data.slice(at..at + size), std_now);
        psi.observe(&chunk);
        analyzer.feed_chunk(&chunk, now);
        ctx.bus.send(chunk);
        ctx.task.chunks.inc();
        at += size;
    }
    if full < data.len() {
        *rest = Some(data.slice(full..));
    }
}

/// Publishes the short tail [`publish`] keeps for the next tick as one shorter chunk. Called
/// when an attempt ends: its packets were counted by the core (and the carry continues their
/// continuity counters), so dropping them would put a counter jump on the bus.
fn flush(
    ctx: &MuxTaskCtx,
    rest: &mut Option<Bytes>,
    analyzer: &mut Analyzer,
    psi: &mut PsiTracker,
) {
    let Some(data) = rest.take().filter(|d| !d.is_empty()) else {
        return;
    };
    let now = Instant::now();
    let chunk = TsChunk::new_unchecked(data, now.into_std());
    psi.observe(&chunk);
    analyzer.feed_chunk(&chunk, now);
    ctx.bus.send(chunk);
    ctx.task.chunks.inc();
}

/// Forwards the bus of one stream to the mux task.
struct IngestTask {
    service: u16,
    generation: u64,
    stream: StreamId,
    view: SupervisorView,
    rebind: watch::Receiver<u64>,
    tx: mpsc::Sender<Msg>,
    cancel: CancellationToken,
}

impl IngestTask {
    async fn run(mut self) {
        loop {
            let Some(info) = self.view.stream(&self.stream) else {
                tokio::select! {
                    () = self.cancel.cancelled() => return,
                    _ = self.rebind.changed() => {}
                    () = tokio::time::sleep(LOOKUP_INTERVAL) => {}
                }
                continue;
            };
            let bus = info.bus.clone();
            let mut rx = bus.subscribe();
            tracing::debug!(stream = %self.stream, service_id = self.service, "multiplex service subscribed");
            loop {
                tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => return,
                    changed = self.rebind.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let same = self.view.stream(&self.stream).is_some_and(|i| i.bus.same_bus(&bus));
                        if !same {
                            break;
                        }
                    }
                    r = rx.recv() => match r {
                        Ok(chunk) => {
                            let packets = chunk.packet_count() as u64;
                            let msg = Msg::Data {
                                service: self.service,
                                generation: self.generation,
                                data: chunk.into_data(),
                                recv: Instant::now(),
                            };
                            if self.tx.try_send(msg).is_err() {
                                self.lagged(packets);
                            }
                        }
                        Err(RecvError::Lagged(n)) => self.lagged(n * CHUNK_PACKETS as u64),
                        Err(RecvError::Closed) => {
                            tokio::select! {
                                () = self.cancel.cancelled() => return,
                                _ = self.rebind.changed() => {}
                                () = tokio::time::sleep(LOOKUP_INTERVAL) => {}
                            }
                            break;
                        }
                    },
                }
            }
        }
    }

    fn lagged(&self, packets: u64) {
        // Best effort: when even this does not fit, the mux task is far behind anyway.
        let _ = self.tx.try_send(Msg::Lagged {
            service: self.service,
            generation: self.generation,
            packets,
        });
    }
}
