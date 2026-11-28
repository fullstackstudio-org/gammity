//! [`MuxManager`]: the running multiplexes (task 6.2f, MUX-AD-10 and MUX-AD-11).
//!
//! Per multiplex the manager keeps a slot with the mux bus, the PSI snapshot, the analyzer,
//! the carry (continuity counters, PID blocks, table versions) and:
//!
//! - a runner that keeps the mux task running (see [`task`](crate::mux::task));
//! - the outputs, in an [`OutputSet`] (the same runners as the outputs of a stream).
//!
//! [`MuxManager::apply`] takes the complete wanted set of multiplexes (the config mapping in
//! the binary builds a [`MuxRunSpec`] per enabled multiplex) and reconciles: multiplexes that
//! are gone stop, new ones start, and for the others
//!
//! | What differs | Action |
//! |---|---|
//! | `name` | live (meta) |
//! | outputs | per output by id and fingerprint; the mux keeps running |
//! | services, SI, network, EIT budget | live through [`MuxCore::apply`](crate::mux::MuxCore::apply) |
//! | bitrate, delay, PID settings | the mux task restarts from its carry; bus and outputs stay |
//! | generator feeds | live (the EIT source follows [`EitFeeds`]) |
//!
//! After every apply the ingest tasks look up their stream's bus again (a stream that was
//! removed and added has a new bus). The mux bus lives in the slot, so outputs and HTTP
//! clients keep their subscription across a restart of the mux task. The manager publishes
//! every multiplex as a [`MuxInfo`] in the [`PublisherDirectory`] of the supervisor view, so
//! `/play/{mux-id}` and the API find it like a stream. A multiplex that stops leaves the
//! [`NetworkDirectory`], so the NIT of the others drops it.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::analyzer::AnalyzerHandle;
use crate::bus::StreamBusTx;
use crate::mux::task::{MuxClock, MuxTaskCtx, run_mux_runner};
use crate::mux::{EitFeeds, MuxCarry, MuxSpec, MuxStats, NetworkDirectory};
use crate::output::OutputSpec;
use crate::outputs::{OutputEnv, OutputSet};
use crate::psi_snapshot::PsiSnapshot;
use crate::publisher::{MuxInfo, MuxTaskStats, PublisherDirectory};
use crate::restart::{RestartPolicy, STOP_TIMEOUT, TaskHandle};
use crate::runtime::OutputProblem;
use crate::stream::StreamId;
use crate::stream::stages::{LiveEit, PsiVersionStore};
use crate::supervisor::SupervisorView;

/// Smallest mux bus, in chunks.
pub const MIN_MUX_BUS_CHUNKS: usize = 1024;

/// What one multiplex runs with (built from the config by the binary).
#[derive(Debug, Clone)]
pub struct MuxRunSpec {
    /// The core spec (id, ids, bitrate, services, SI).
    pub spec: MuxSpec,
    /// Display name.
    pub name: String,
    /// The outputs (`udp` paced pre-shaped, `http_ts`, `srt`).
    pub outputs: Vec<OutputSpec>,
    /// The EIT generator feeds of the streams of its services, by stream id.
    pub feeds: BTreeMap<String, LiveEit>,
    /// Outputs that could not be built.
    pub output_problems: Vec<OutputProblem>,
    /// Problems found while building the multiplex.
    pub warnings: Vec<String>,
}

impl MuxRunSpec {
    /// The id as a publisher id.
    #[must_use]
    pub fn id(&self) -> StreamId {
        StreamId::new(&self.spec.id)
    }
}

/// Tunables of the [`MuxManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxManagerConfig {
    /// Restart backoff of mux tasks and outputs.
    pub restart: RestartPolicy,
    /// Time a task gets to stop after cancellation.
    pub stop_timeout: Duration,
}

impl Default for MuxManagerConfig {
    fn default() -> Self {
        Self {
            restart: RestartPolicy::default(),
            stop_timeout: STOP_TIMEOUT,
        }
    }
}

/// Mux bus capacity: 500 ms of chunks, at least [`MIN_MUX_BUS_CHUNKS`] (MUX-AD-10).
fn bus_capacity(bitrate_bps: u64) -> usize {
    let chunks_per_second = bitrate_bps / (1504 * 7);
    usize::try_from(chunks_per_second / 2)
        .unwrap_or(usize::MAX)
        .max(MIN_MUX_BUS_CHUNKS)
}

#[derive(Debug)]
struct MuxSlot {
    run: MuxRunSpec,
    spec_tx: watch::Sender<Arc<MuxSpec>>,
    feeds: EitFeeds,
    bus: StreamBusTx,
    psi: Arc<PsiSnapshot>,
    stats: Arc<ArcSwap<MuxStats>>,
    analyzer: AnalyzerHandle,
    task: Arc<MuxTaskStats>,
    carry: Arc<Mutex<Option<MuxCarry>>>,
    cancel: CancellationToken,
    runner: Option<TaskHandle>,
    outputs: OutputSet,
}

/// The running multiplexes. See the module docs.
#[derive(Debug)]
pub struct MuxManager {
    tracker: TaskTracker,
    cancel: CancellationToken,
    config: MuxManagerConfig,
    view: SupervisorView,
    directory: PublisherDirectory,
    network: NetworkDirectory,
    versions: PsiVersionStore,
    rebind: watch::Sender<u64>,
    clock: MuxClock,
    slots: HashMap<StreamId, MuxSlot>,
}

impl MuxManager {
    /// A manager whose ingest tasks find stream buses in `view` and whose multiplexes are
    /// published into `view`'s directory. Tasks run on `tracker`; table versions are kept in
    /// `versions` (process-wide, so a multiplex that is added again continues its versions).
    #[must_use]
    pub fn new(
        view: SupervisorView,
        tracker: TaskTracker,
        versions: PsiVersionStore,
        config: MuxManagerConfig,
    ) -> Self {
        Self {
            tracker,
            cancel: CancellationToken::new(),
            config,
            directory: view.mux_directory().clone(),
            view,
            network: NetworkDirectory::new(),
            versions,
            rebind: watch::channel(0).0,
            clock: MuxClock::new(),
            slots: HashMap::new(),
        }
    }

    /// The network directory shared by the multiplexes (for tests and the API).
    #[must_use]
    pub fn network(&self) -> &NetworkDirectory {
        &self.network
    }

    /// Ids of the running multiplexes.
    #[must_use]
    pub fn ids(&self) -> Vec<StreamId> {
        self.slots.keys().cloned().collect()
    }

    /// Brings the running multiplexes in line with `wanted` (every enabled multiplex). Returns
    /// the ids of the multiplexes that stopped.
    pub async fn apply(&mut self, wanted: Vec<MuxRunSpec>) -> Vec<StreamId> {
        let gone: Vec<StreamId> = self
            .slots
            .keys()
            .filter(|id| wanted.iter().all(|w| &w.id() != *id))
            .cloned()
            .collect();
        for id in &gone {
            self.remove(id).await;
        }
        for run in wanted {
            let id = run.id();
            match self.slots.get_mut(&id) {
                None => self.add(run),
                Some(slot) => {
                    slot.feeds.set(run.feeds.clone());
                    let env = output_env(&id, slot, &self.tracker, &self.config);
                    slot.outputs.reconcile(&env, &run.outputs).await;
                    let spec = Arc::new(run.spec.clone());
                    slot.spec_tx.send_if_modified(|cur| {
                        if **cur == *spec {
                            false
                        } else {
                            *cur = Arc::clone(&spec);
                            true
                        }
                    });
                    slot.run = run;
                }
            }
        }
        self.rebind.send_modify(|n| *n = n.wrapping_add(1));
        self.publish();
        gone
    }

    /// Restarts the mux task of `id` from its carry (bus and outputs stay). False when the
    /// multiplex does not run.
    pub async fn restart(&mut self, id: &StreamId) -> bool {
        let timeout = self.config.stop_timeout;
        let Some(slot) = self.slots.get_mut(id) else {
            return false;
        };
        tracing::info!(mux = %id, "restarting multiplexer");
        if let Some(runner) = slot.runner.take() {
            runner.stop(timeout).await;
        }
        slot.task.planned_restarts.inc();
        let runner = spawn_runner(
            id,
            slot,
            &self.view,
            &self.network,
            &self.versions,
            &self.rebind,
            self.clock,
            &self.tracker,
            &self.config,
        );
        slot.runner = Some(runner);
        true
    }

    /// Stops every multiplex.
    pub async fn shutdown(&mut self) {
        let ids: Vec<StreamId> = self.slots.keys().cloned().collect();
        for id in ids {
            self.remove(&id).await;
        }
        self.cancel.cancel();
        self.publish();
    }

    fn add(&mut self, run: MuxRunSpec) {
        let id = run.id();
        tracing::info!(mux = %id, "starting multiplexer");
        let feeds = EitFeeds::new();
        feeds.set(run.feeds.clone());
        let mut slot = MuxSlot {
            spec_tx: watch::channel(Arc::new(run.spec.clone())).0,
            feeds,
            bus: StreamBusTx::new(bus_capacity(run.spec.bitrate_bps)),
            psi: Arc::new(PsiSnapshot::new()),
            stats: Arc::new(ArcSwap::from_pointee(MuxStats::default())),
            analyzer: AnalyzerHandle::new(),
            task: Arc::new(MuxTaskStats::default()),
            carry: Arc::new(Mutex::new(None)),
            cancel: self.cancel.child_token(),
            runner: None,
            outputs: OutputSet::new(),
            run,
        };
        let runner = spawn_runner(
            &id,
            &slot,
            &self.view,
            &self.network,
            &self.versions,
            &self.rebind,
            self.clock,
            &self.tracker,
            &self.config,
        );
        slot.runner = Some(runner);
        let env = output_env(&id, &slot, &self.tracker, &self.config);
        slot.outputs.start(&env, &slot.run.outputs);
        self.slots.insert(id, slot);
    }

    async fn remove(&mut self, id: &StreamId) {
        let Some(mut slot) = self.slots.remove(id) else {
            return;
        };
        tracing::info!(mux = %id, "stopping multiplexer");
        let timeout = self.config.stop_timeout;
        slot.cancel.cancel();
        slot.outputs.stop_all(timeout).await;
        if let Some(runner) = slot.runner.take() {
            runner.stop(timeout).await;
        }
        self.network.remove(id.as_str());
    }

    fn publish(&self) {
        let map = self
            .slots
            .iter()
            .map(|(id, slot)| {
                let info = MuxInfo {
                    id: id.clone(),
                    name: slot.run.name.clone(),
                    spec: Arc::new(slot.run.spec.clone()),
                    bus: slot.bus.clone(),
                    psi: Arc::clone(&slot.psi),
                    stats: Arc::clone(&slot.stats),
                    analyzer: slot.analyzer.clone(),
                    task: Arc::clone(&slot.task),
                    outputs: slot.outputs.infos(),
                    output_problems: slot.run.output_problems.clone(),
                    warnings: slot.run.warnings.clone(),
                };
                (id.clone(), Arc::new(info))
            })
            .collect();
        self.directory.store(map);
    }
}

fn output_env(
    id: &StreamId,
    slot: &MuxSlot,
    tracker: &TaskTracker,
    config: &MuxManagerConfig,
) -> OutputEnv {
    OutputEnv {
        publisher: id.clone(),
        bus: slot.bus.clone(),
        cancel: slot.cancel.clone(),
        tracker: tracker.clone(),
        restart: config.restart,
        stop_timeout: config.stop_timeout,
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_runner(
    id: &StreamId,
    slot: &MuxSlot,
    view: &SupervisorView,
    network: &NetworkDirectory,
    versions: &PsiVersionStore,
    rebind: &watch::Sender<u64>,
    clock: MuxClock,
    tracker: &TaskTracker,
    config: &MuxManagerConfig,
) -> TaskHandle {
    let cancel = slot.cancel.child_token();
    let ctx = MuxTaskCtx {
        id: id.clone(),
        spec: slot.spec_tx.subscribe(),
        bus: slot.bus.clone(),
        psi: Arc::clone(&slot.psi),
        stats: Arc::clone(&slot.stats),
        analyzer: slot.analyzer.clone(),
        task: Arc::clone(&slot.task),
        carry: Arc::clone(&slot.carry),
        view: view.clone(),
        network: network.clone(),
        versions: versions.clone(),
        feeds: slot.feeds.clone(),
        rebind: rebind.subscribe(),
        clock,
        tracker: tracker.clone(),
        restart: config.restart,
        stop_timeout: config.stop_timeout,
        cancel: cancel.clone(),
    };
    TaskHandle {
        cancel,
        join: tracker.spawn(run_mux_runner(ctx)),
    }
}
