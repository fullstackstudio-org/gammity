//! [`Supervisor`]: starts, stops and restarts streams and outputs from [`ApplyPlan`]s.
//!
//! Per stream the supervisor owns a slot with the stream bus, the stream stats and:
//!
//! - a stream runner task that runs the stream task and restarts it (with backoff) when it
//!   panics or fails; only that stream is affected;
//! - one runner task per output, which subscribes to the stream bus and restarts the output
//!   (with backoff) when it fails or panics.
//!
//! The stream bus lives in the slot, not in the stream task, so outputs keep their
//! subscription while the stream task restarts. Next to it the slot keeps a [`StreamCarry`]:
//! the continuity counters of the last pipeline, so what the outputs receive stays continuous
//! across a restart (the new pipeline resyncs and flags a discontinuity on the PCR PID). Readers (API, stats hub) use a cheap
//! [`SupervisorView`] backed by an `ArcSwap` snapshot that is replaced on every apply.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::bus::StreamBusTx;
use crate::output::{OutputId, OutputSpec, OutputStatus};
use crate::outputs::{OutputEnv, OutputSet, supervise_attempt};
use crate::psi_snapshot::PsiSnapshot;
use crate::publisher::{MuxInfo, Publisher, PublisherDirectory};
use crate::registry::SourceRegistry;
use crate::restart::{Backoff, Exit, RestartPolicy, STOP_TIMEOUT, TaskHandle, sleep_or_cancel};
use crate::stats::{BusStats, OutputStats, StreamStats};
use crate::stream::task::{LiveLink, StreamTaskCtx, run_stream};
use crate::stream::{LiveInputs, StreamCarry, StreamId, StreamMeta, StreamSpec};

/// What to do with one stream; produced by the config diff (task 1.8).
#[derive(Debug, Clone)]
pub enum ApplyPlan {
    /// Nothing changed.
    Unchanged(StreamId),
    /// Only descriptive data changed; the datapath keeps running.
    UpdateMeta(StreamSpec),
    /// Only outputs changed: stop removed or changed outputs (by id and fingerprint), start
    /// new ones. The stream task keeps running.
    ReconcileOutputs(StreamSpec),
    /// Inputs that are not on air were added, removed or changed (maybe outputs as well): the
    /// running stream task takes the new input set without restarting (the input on air, the
    /// pipeline, the stream bus and the continuity counters stay), then outputs are
    /// reconciled. When the input on air itself is affected, the stream task restarts at once
    /// with the new inputs (as with [`ApplyPlan::Restart`]).
    ReconcileInputs(StreamSpec),
    /// The processing changed (maybe inputs not on air and outputs as well): the running
    /// stream task swaps its pipeline for a new one between two input chunks. Inputs keep
    /// running and stay subscribed, the stream bus and the continuity counters stay (the new
    /// stages continue from the old ones' carried state, as after a restart), outputs are
    /// reconciled.
    ReconcileProcessing(StreamSpec),
    /// Inputs or processing changed: restart the stream task (the stream bus and unchanged
    /// outputs stay), then reconcile outputs.
    Restart(StreamSpec),
    /// A new stream.
    Add(StreamSpec),
    /// The stream is gone.
    Remove(StreamId),
}

/// Tunables of the [`Supervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorConfig {
    /// Restart backoff for streams and outputs.
    pub restart: RestartPolicy,
    /// Time a task gets to stop after cancellation before it is aborted.
    pub stop_timeout: Duration,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            restart: RestartPolicy::default(),
            stop_timeout: STOP_TIMEOUT,
        }
    }
}

/// Read-only information about one output.
#[derive(Debug, Clone)]
pub struct OutputInfo {
    /// Output id.
    pub id: OutputId,
    /// Counters.
    pub stats: Arc<OutputStats>,
    /// Current status.
    pub status: watch::Receiver<OutputStatus>,
    /// The send gate the output sends through (task 15.7).
    pub gate: crate::gate::SendGate,
}

/// Read-only information about one stream.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    /// Stream id.
    pub id: StreamId,
    /// Descriptive data.
    pub meta: StreamMeta,
    /// Stream counters.
    pub stats: Arc<StreamStats>,
    /// Stream bus; ad-hoc subscribers (HTTP-TS clients, preview) subscribe here.
    pub bus: StreamBusTx,
    /// Stream bus counters.
    pub bus_stats: Arc<BusStats>,
    /// The latest PAT/PMT packets of the stream (for clients that join late).
    pub psi: Arc<PsiSnapshot>,
    /// Outputs managed by the supervisor.
    pub outputs: Vec<OutputInfo>,
}

/// Cheap, cloneable, lock-free view on the running streams and multiplexes.
#[derive(Debug, Clone)]
pub struct SupervisorView {
    streams: Arc<ArcSwap<HashMap<StreamId, StreamInfo>>>,
    muxes: PublisherDirectory,
}

impl SupervisorView {
    /// Snapshot of all streams.
    pub fn streams(&self) -> Arc<HashMap<StreamId, StreamInfo>> {
        self.streams.load_full()
    }

    /// Snapshot of one stream.
    pub fn stream(&self, id: &StreamId) -> Option<StreamInfo> {
        self.streams.load().get(id).cloned()
    }

    /// Snapshot of all running multiplexes.
    pub fn muxes(&self) -> Arc<HashMap<StreamId, Arc<MuxInfo>>> {
        self.muxes.snapshot()
    }

    /// Snapshot of one multiplex.
    pub fn mux(&self, id: &StreamId) -> Option<Arc<MuxInfo>> {
        self.muxes.get(id)
    }

    /// The publisher (stream or multiplex; they share one id space, MUX-AD-2) with id `id`:
    /// its bus and PSI snapshot, for play routes and other ad-hoc subscribers.
    pub fn publisher(&self, id: &StreamId) -> Option<Publisher> {
        if let Some(s) = self.streams.load().get(id) {
            return Some(Publisher {
                id: id.clone(),
                bus: s.bus.clone(),
                psi: Arc::clone(&s.psi),
                mux: false,
            });
        }
        self.muxes.get(id).map(|m| Publisher {
            id: id.clone(),
            bus: m.bus.clone(),
            psi: Arc::clone(&m.psi),
            mux: true,
        })
    }

    /// The directory the multiplexes publish into.
    pub fn mux_directory(&self) -> &PublisherDirectory {
        &self.muxes
    }
}

#[derive(Debug)]
struct StreamSlot {
    spec: StreamSpec,
    bus: StreamBusTx,
    stats: Arc<StreamStats>,
    psi: Arc<PsiSnapshot>,
    /// Carried over from one run of the stream task to the next (lives as long as `bus`).
    carry: StreamCarry,
    /// The input set the stream task runs with; a new one reaches the running task.
    live: watch::Sender<LiveInputs>,
    /// Set by the stream task when it ends to take a new input set (no backoff, no error).
    reconfigure: Arc<AtomicBool>,
    cancel: CancellationToken,
    runner: Option<TaskHandle>,
    outputs: OutputSet,
}

impl StreamSlot {
    /// Whether the stream task is supposed to run.
    fn started(&self) -> bool {
        self.runner.is_some()
    }

    /// How the outputs of this stream run.
    fn output_env(&self, tracker: &TaskTracker, config: &SupervisorConfig) -> OutputEnv {
        OutputEnv {
            publisher: self.spec.id.clone(),
            bus: self.bus.clone(),
            cancel: self.cancel.clone(),
            tracker: tracker.clone(),
            restart: config.restart,
            stop_timeout: config.stop_timeout,
        }
    }
}

/// Owns all running streams and outputs.
#[derive(Debug)]
pub struct Supervisor {
    registry: SourceRegistry,
    tracker: TaskTracker,
    cancel: CancellationToken,
    config: SupervisorConfig,
    streams: HashMap<StreamId, StreamSlot>,
    view: SupervisorView,
    /// Streams whose task only runs on demand: added (and restarted after a config change)
    /// without a task unless it ran before. See [`Supervisor::start_stream`].
    on_demand: std::collections::HashSet<StreamId>,
}

impl Supervisor {
    /// Creates a supervisor that runs its tasks on the registry's task tracker.
    pub fn new(registry: SourceRegistry, config: SupervisorConfig) -> Self {
        Self {
            tracker: registry.tracker().clone(),
            registry,
            cancel: CancellationToken::new(),
            config,
            streams: HashMap::new(),
            view: SupervisorView {
                streams: Arc::new(ArcSwap::from_pointee(HashMap::new())),
                muxes: PublisherDirectory::new(),
            },
            on_demand: std::collections::HashSet::new(),
        }
    }

    /// Sets which streams run on demand. For them a new slot starts without its stream task
    /// (outputs and the stream bus exist, so play paths resolve) and a restart keeps a stopped
    /// task stopped; [`Supervisor::start_stream`] and [`Supervisor::stop_stream`] switch the
    /// task. A stream that is no longer on demand starts now when it was stopped.
    pub fn set_on_demand(&mut self, ids: std::collections::HashSet<StreamId>) {
        self.on_demand = ids;
        let stopped: Vec<StreamId> = self
            .streams
            .iter()
            .filter(|(id, slot)| !self.on_demand.contains(*id) && !slot.started())
            .map(|(id, _)| id.clone())
            .collect();
        for id in stopped {
            self.start_stream(&id);
        }
    }

    /// Whether the stream task of `id` is running (or restarting).
    pub fn is_started(&self, id: &StreamId) -> bool {
        self.streams.get(id).is_some_and(StreamSlot::started)
    }

    /// Starts the stream task of a stream whose task is stopped. False when the stream does
    /// not exist or already runs.
    pub fn start_stream(&mut self, id: &StreamId) -> bool {
        let Some(slot) = self.streams.get(id) else {
            return false;
        };
        if slot.started() {
            return false;
        }
        tracing::info!(stream = %id, "starting stream task");
        let runner = self.spawn_stream_runner(slot);
        if let Some(slot) = self.streams.get_mut(id) {
            slot.runner = Some(runner);
        }
        true
    }

    /// Stops the stream task of `id`, keeping the stream bus and the outputs (they idle until
    /// the task starts again). False when the stream does not exist or is stopped already.
    pub async fn stop_stream(&mut self, id: &StreamId) -> bool {
        let timeout = self.config.stop_timeout;
        let Some(slot) = self.streams.get_mut(id) else {
            return false;
        };
        let Some(runner) = slot.runner.take() else {
            return false;
        };
        tracing::info!(stream = %id, "stopping stream task (no viewers)");
        runner.stop(timeout).await;
        true
    }

    /// A lock-free view for readers (API, stats hub).
    pub fn view(&self) -> SupervisorView {
        self.view.clone()
    }

    /// The source registry.
    pub fn registry(&self) -> &SourceRegistry {
        &self.registry
    }

    /// Ids of the running streams.
    pub fn stream_ids(&self) -> Vec<StreamId> {
        self.streams.keys().cloned().collect()
    }

    /// Applies several plans in order; the removals first and all at once (their streams
    /// and outputs are cancelled together and given one stop timeout in all).
    pub async fn apply_all(&mut self, plans: impl IntoIterator<Item = ApplyPlan>) {
        let (removals, rest): (Vec<ApplyPlan>, Vec<ApplyPlan>) = plans
            .into_iter()
            .partition(|p| matches!(p, ApplyPlan::Remove(_)));
        let ids: Vec<StreamId> = removals
            .into_iter()
            .filter_map(|p| match p {
                ApplyPlan::Remove(id) => Some(id),
                _ => None,
            })
            .collect();
        self.remove_many(&ids).await;
        for plan in rest {
            self.apply_inner(plan).await;
        }
        self.publish_view();
    }

    /// Applies one plan.
    pub async fn apply(&mut self, plan: ApplyPlan) {
        self.apply_inner(plan).await;
        self.publish_view();
    }

    /// Stops every stream and output; returns when all their tasks ended.
    pub async fn shutdown(&mut self) {
        let ids: Vec<StreamId> = self.streams.keys().cloned().collect();
        self.remove_many(&ids).await;
        self.cancel.cancel();
        self.publish_view();
    }

    async fn apply_inner(&mut self, plan: ApplyPlan) {
        match plan {
            ApplyPlan::Unchanged(_) => {}
            ApplyPlan::Remove(id) => self.remove(&id).await,
            ApplyPlan::Add(spec) | ApplyPlan::Restart(spec) => {
                match self.streams.get(&spec.id) {
                    // A restart keeps the stream bus, so a new bus capacity needs a new slot.
                    Some(slot) if slot.spec.settings.bus_capacity != spec.settings.bus_capacity => {
                        self.remove(&spec.id).await;
                        self.add(spec);
                    }
                    Some(_) => self.restart(spec).await,
                    None => self.add(spec),
                }
            }
            ApplyPlan::ReconcileInputs(spec) => self.reconcile_live(spec, false).await,
            ApplyPlan::ReconcileProcessing(spec) => self.reconcile_live(spec, true).await,
            ApplyPlan::ReconcileOutputs(spec) => match self.streams.get_mut(&spec.id) {
                Some(slot) => {
                    slot.spec.meta = spec.meta.clone();
                    Self::reconcile_outputs(&self.tracker, &self.config, slot, &spec.outputs).await;
                    slot.spec = spec;
                }
                None => self.add(spec),
            },
            ApplyPlan::UpdateMeta(spec) => match self.streams.get_mut(&spec.id) {
                Some(slot) => slot.spec.meta = spec.meta,
                None => self.add(spec),
            },
        }
    }

    /// Hands a new input set (and with `processing` a new pipeline) to the running stream; see
    /// [`ApplyPlan::ReconcileInputs`] and [`ApplyPlan::ReconcileProcessing`].
    async fn reconcile_live(&mut self, spec: StreamSpec, processing: bool) {
        match self.streams.get_mut(&spec.id) {
            Some(slot) if slot.spec.settings.bus_capacity == spec.settings.bus_capacity => {
                if processing {
                    tracing::info!(stream = %spec.id, "updating the processing of the running stream");
                } else {
                    tracing::info!(stream = %spec.id, "updating the inputs of the running stream");
                }
                slot.spec.meta = spec.meta.clone();
                Self::reconcile_outputs(&self.tracker, &self.config, slot, &spec.outputs).await;
                let generation = slot.live.borrow().processing + u64::from(processing);
                slot.live.send_replace(LiveInputs::of(&spec, generation));
                slot.spec = spec;
            }
            // A new bus capacity needs a new slot.
            Some(_) => {
                self.remove(&spec.id).await;
                self.add(spec);
            }
            None => self.add(spec),
        }
    }

    fn add(&mut self, spec: StreamSpec) {
        tracing::info!(stream = %spec.id, "starting stream");
        let bus = StreamBusTx::new(spec.settings.bus_capacity);
        let cancel = self.cancel.child_token();
        let mut slot = StreamSlot {
            live: watch::Sender::new(LiveInputs::of(&spec, 0)),
            reconfigure: Arc::new(AtomicBool::new(false)),
            bus,
            stats: Arc::new(StreamStats::default()),
            psi: Arc::new(PsiSnapshot::new()),
            carry: StreamCarry::new(),
            cancel,
            runner: None,
            outputs: OutputSet::new(),
            spec,
        };
        if !self.on_demand.contains(&slot.spec.id) {
            slot.runner = Some(self.spawn_stream_runner(&slot));
        }
        let env = slot.output_env(&self.tracker, &self.config);
        slot.outputs.start(&env, &slot.spec.outputs);
        self.streams.insert(slot.spec.id.clone(), slot);
    }

    async fn restart(&mut self, spec: StreamSpec) {
        tracing::info!(stream = %spec.id, "restarting stream");
        let timeout = self.config.stop_timeout;
        let Some(mut slot) = self.streams.remove(&spec.id) else {
            return;
        };
        let was_started = slot.started();
        if let Some(runner) = slot.runner.take() {
            runner.stop(timeout).await;
        }
        Self::reconcile_outputs(&self.tracker, &self.config, &mut slot, &spec.outputs).await;
        let generation = slot.live.borrow().processing;
        slot.live.send_replace(LiveInputs::of(&spec, generation));
        slot.spec = spec;
        // A stopped on-demand stream stays stopped; it starts with its next viewer.
        if was_started || !self.on_demand.contains(&slot.spec.id) {
            slot.runner = Some(self.spawn_stream_runner(&slot));
        }
        self.streams.insert(slot.spec.id.clone(), slot);
    }

    async fn remove(&mut self, id: &StreamId) {
        self.remove_many(std::slice::from_ref(id)).await;
    }

    /// Stops the streams `ids` together: every stream task and output is cancelled at once,
    /// then all of them get one stop timeout in all (aborted after it). So removing many
    /// streams (the jobs of a node whose fence ended) takes about one stop timeout, not two
    /// per stream.
    async fn remove_many(&mut self, ids: &[StreamId]) {
        let mut handles = Vec::new();
        for id in ids {
            let Some(mut slot) = self.streams.remove(id) else {
                continue;
            };
            tracing::info!(stream = %id, "stopping stream");
            slot.cancel.cancel();
            handles.extend(slot.outputs.take_handles());
            handles.extend(slot.runner.take());
        }
        if !handles.is_empty() {
            crate::restart::stop_all(handles, self.config.stop_timeout).await;
        }
    }

    async fn reconcile_outputs(
        tracker: &TaskTracker,
        config: &SupervisorConfig,
        slot: &mut StreamSlot,
        wanted: &[OutputSpec],
    ) {
        let env = slot.output_env(tracker, config);
        slot.outputs.reconcile(&env, wanted).await;
    }

    fn spawn_stream_runner(&self, slot: &StreamSlot) -> TaskHandle {
        let cancel = slot.cancel.child_token();
        let runner = StreamRunner {
            spec: slot.spec.clone(),
            registry: self.registry.clone(),
            tracker: self.tracker.clone(),
            bus: slot.bus.clone(),
            stats: Arc::clone(&slot.stats),
            psi: Arc::clone(&slot.psi),
            carry: slot.carry.clone(),
            live: slot.live.subscribe(),
            reconfigure: Arc::clone(&slot.reconfigure),
            restart: self.config.restart,
            stop_timeout: self.config.stop_timeout,
            cancel: cancel.clone(),
        };
        TaskHandle {
            cancel,
            join: self.tracker.spawn(runner.run()),
        }
    }

    fn publish_view(&self) {
        let map: HashMap<StreamId, StreamInfo> = self
            .streams
            .iter()
            .map(|(id, slot)| {
                let outputs = slot.outputs.infos();
                let info = StreamInfo {
                    id: id.clone(),
                    meta: slot.spec.meta.clone(),
                    stats: Arc::clone(&slot.stats),
                    bus: slot.bus.clone(),
                    bus_stats: Arc::clone(slot.bus.stats()),
                    psi: Arc::clone(&slot.psi),
                    outputs,
                };
                (id.clone(), info)
            })
            .collect();
        self.view.streams.store(Arc::new(map));
    }
}

/// Background task that keeps one stream task running.
struct StreamRunner {
    spec: StreamSpec,
    registry: SourceRegistry,
    tracker: TaskTracker,
    bus: StreamBusTx,
    stats: Arc<StreamStats>,
    psi: Arc<PsiSnapshot>,
    carry: StreamCarry,
    live: watch::Receiver<LiveInputs>,
    reconfigure: Arc<AtomicBool>,
    restart: RestartPolicy,
    stop_timeout: Duration,
    cancel: CancellationToken,
}

impl StreamRunner {
    async fn run(mut self) {
        let mut backoff = Backoff::new(self.restart);
        while !self.cancel.is_cancelled() {
            self.stats.starts.inc();
            // The input set in force now (it may have changed since the stream was planned).
            let current = self.live.borrow_and_update().clone();
            self.reconfigure.store(false, Ordering::Release);
            let ctx = StreamTaskCtx {
                id: self.spec.id.clone(),
                inputs: current.inputs,
                backup: self.spec.backup.clone(),
                pipeline: current.pipeline.build(),
                settings: self.spec.settings,
                registry: self.registry.clone(),
                out: self.bus.clone(),
                stats: Arc::clone(&self.stats),
                psi: Arc::clone(&self.psi),
                carry: self.carry.clone(),
                cancel: self.cancel.child_token(),
                live: Some(LiveLink {
                    rx: self.live.clone(),
                    reconfigure: Arc::clone(&self.reconfigure),
                    processing: current.processing,
                }),
                align: self.spec.align.clone(),
            };
            let started = Instant::now();
            let handle = self.tracker.spawn(run_stream(ctx));
            let Some((exit, _)) = supervise_attempt(handle, &self.cancel, self.stop_timeout).await
            else {
                break;
            };
            if matches!(exit, Exit::Ok) && self.reconfigure.swap(false, Ordering::AcqRel) {
                // Ended to take new inputs: start again at once.
                self.stats.restarts.inc();
                continue;
            }
            let reason = match exit {
                Exit::Ok => "stream task ended".to_owned(),
                Exit::Failed(e) => e,
                Exit::Panicked(p) => {
                    self.stats.panics.inc();
                    format!("stream task panicked: {p}")
                }
            };
            let delay = backoff.next_delay(started.elapsed());
            tracing::error!(stream = %self.spec.id, %reason, retry_in = ?delay, "stream stopped, restarting");
            if !sleep_or_cancel(delay, &self.cancel).await {
                break;
            }
            self.stats.restarts.inc();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::mock::{self, MockOutputFactory, MockOutputMode, MockPipeline, MockSourceFactory};
    use crate::stream::backup::{BackupMode, BackupPolicy};
    use crate::stream::{BackupHandle, InputSlotSpec, StreamSettings};
    use crate::{Demand, OutputId};

    const PID: u16 = 0x100;
    const WAIT: Duration = Duration::from_secs(20);

    fn input(id: &str, source: &MockSourceFactory, priority: u32) -> InputSlotSpec {
        InputSlotSpec::new(id, source.as_factory(), Demand::all()).with_priority(priority)
    }

    fn spec(
        inputs: Vec<InputSlotSpec>,
        backup: &BackupHandle,
        pipeline: &MockPipeline,
        out: &MockOutputFactory,
    ) -> StreamSpec {
        StreamSpec {
            id: StreamId::new("s"),
            meta: StreamMeta {
                name: "s".to_owned(),
            },
            inputs,
            backup: backup.clone(),
            pipeline: pipeline.as_factory(),
            outputs: vec![OutputSpec {
                id: OutputId::new("out"),
                fingerprint: 1,
                factory: out.as_factory(),
                gate: crate::gate::SendGate::open(),
            }],
            settings: StreamSettings::default(),
            align: None,
        }
    }

    /// Feeds `a` until the output received `more` new packets.
    async fn flows(a: &MockSourceFactory, out: &MockOutputFactory, n: &mut u64, more: usize) {
        let before = out.seqs().len();
        assert!(
            mock::wait_until(WAIT, || {
                a.feed(mock::chunk(PID, *n * 7, 7));
                *n += 1;
                out.seqs().len() >= before + more
            })
            .await,
            "the input on air keeps reaching the output"
        );
    }

    fn assert_continuous(seqs: &[u64]) {
        let first = seqs.iter().position(|&s| s % 7 == 0).unwrap_or(0);
        for w in seqs[first..].windows(2) {
            assert_eq!(w[1], w[0] + 1, "a packet was lost or repeated");
        }
    }

    #[tokio::test]
    async fn backup_inputs_change_without_restarting_the_stream() {
        let tracker = TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let mut sup = Supervisor::new(registry, SupervisorConfig::default());
        let backup = BackupHandle::default();
        // No automatic switching (the mock inputs carry no PSI); every input runs.
        backup.set_policy(BackupPolicy {
            mode: BackupMode::Disabled,
            warm_standby: true,
            ..BackupPolicy::default()
        });
        let pipeline = MockPipeline::new();
        let out = MockOutputFactory::new(MockOutputMode::Reading);
        let a = MockSourceFactory::new("mock://a");
        let b = MockSourceFactory::new("mock://b");
        let fallback = MockSourceFactory::new("mock://fallback");
        sup.apply(ApplyPlan::Add(spec(
            vec![input("a", &a, 1)],
            &backup,
            &pipeline,
            &out,
        )))
        .await;
        let id = StreamId::new("s");
        let stats = sup.view().stream(&id).unwrap().stats;
        let bus = sup.view().stream(&id).unwrap().bus;
        let mut n = 0;
        flows(&a, &out, &mut n, 70).await;

        // A backup and a fallback are added: they start, the stream keeps running.
        sup.apply(ApplyPlan::ReconcileInputs(spec(
            vec![
                input("a", &a, 1),
                input("b", &b, 2),
                input("fb", &fallback, 3),
            ],
            &backup,
            &pipeline,
            &out,
        )))
        .await;
        assert!(mock::wait_until(WAIT, || b.is_running() && fallback.is_running()).await);
        assert!(
            mock::wait_until(WAIT, || backup.status().inputs.len() == 3).await,
            "the controller knows the new inputs"
        );
        assert_eq!(backup.status().on_air.as_deref(), Some("a"));
        flows(&a, &out, &mut n, 70).await;

        // The fallback changes (another source, same id), a backup goes in front of `a`, `b` is
        // removed: still no restart, `a` stays on air at its new index.
        let fallback2 = MockSourceFactory::new("mock://fallback2");
        let c = MockSourceFactory::new("mock://c");
        sup.apply(ApplyPlan::ReconcileInputs(spec(
            vec![
                input("c", &c, 2),
                input("a", &a, 1),
                input("fb", &fallback2, 3),
            ],
            &backup,
            &pipeline,
            &out,
        )))
        .await;
        assert!(mock::wait_until(WAIT, || fallback2.is_running() && c.is_running()).await);
        assert!(
            mock::wait_until(WAIT, || {
                let s = backup.status();
                s.inputs.iter().map(|i| i.id.as_str()).collect::<Vec<_>>() == ["c", "a", "fb"]
            })
            .await
        );
        assert_eq!(backup.status().on_air.as_deref(), Some("a"));
        flows(&a, &out, &mut n, 70).await;
        assert_eq!(stats.active_input.get(), 1);

        // Back to the single input.
        sup.apply(ApplyPlan::ReconcileInputs(spec(
            vec![input("a", &a, 1)],
            &backup,
            &pipeline,
            &out,
        )))
        .await;
        assert!(mock::wait_until(WAIT, || backup.status().inputs.len() == 1).await);
        flows(&a, &out, &mut n, 70).await;

        assert_eq!(pipeline.builds(), 1, "the pipeline was never rebuilt");
        assert_eq!(stats.starts.get(), 1);
        assert_eq!(stats.restarts.get(), 0);
        assert_eq!(a.starts(), 1, "the source on air was never restarted");
        assert_eq!(out.starts(), 1, "the output kept running");
        let view = sup.view().stream(&id).unwrap();
        assert!(view.bus.same_bus(&bus), "the stream bus stayed");
        assert_continuous(&out.seqs());

        // New processing: the pipeline is swapped in the running task.
        sup.apply(ApplyPlan::ReconcileProcessing(spec(
            vec![input("a", &a, 1)],
            &backup,
            &pipeline,
            &out,
        )))
        .await;
        assert!(mock::wait_until(WAIT, || pipeline.builds() == 2).await);
        flows(&a, &out, &mut n, 70).await;
        assert_eq!(stats.starts.get(), 1, "the stream task kept running");
        assert_eq!(stats.restarts.get(), 0);
        assert_eq!(a.starts(), 1, "the input stayed subscribed");
        assert_continuous(&out.seqs());

        // The input on air itself changes: now the stream task restarts (once, at once).
        let a2 = MockSourceFactory::new("mock://a2");
        sup.apply(ApplyPlan::ReconcileInputs(spec(
            vec![input("a", &a2, 1)],
            &backup,
            &pipeline,
            &out,
        )))
        .await;
        assert!(mock::wait_until(WAIT, || pipeline.builds() == 3).await);
        assert!(mock::wait_until(WAIT, || a2.is_running()).await);
        flows(&a2, &out, &mut 0, 70).await;
        assert_eq!(stats.restarts.get(), 1);
        sup.shutdown().await;
    }
}
