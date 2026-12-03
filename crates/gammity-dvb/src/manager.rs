//! [`AdapterManager`]: owns one [`AdapterTask`] per enabled adapter (DVB-AD-2), applies the
//! adapter section of a config diff, and is where the rest of gammity reads adapter status,
//! events and services and gets the [`SourceFactory`] of a `dvb` input.
//!
//! Must be created inside a tokio runtime; its tasks run there, its control threads beside it.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use gammity_config::{
    diff::{AdapterChange, AdapterDiff},
    model::{Adapter, AdapterType, DvbInput},
};
use gammity_core::SourceFactory;
use tokio::sync::{broadcast, watch};

use crate::{
    adapter::{AdapterTask, Shared, TaskEnv},
    backend::{DeviceInfo, DeviceRef, FilterPlan, TunerBackend},
    ci_adapter::MuxFeeds,
    detect::{self, CardRef},
    registry::{DeviceError, DeviceRegistry},
    scan::{
        MAX_TIMEOUT_S, MAX_TRANSPONDERS, ScanError, ScanJob, ScanMode, ScanProgress, ScanRequest,
        ScanState, band_tunes,
    },
    si::{AdapterServices, CaHookFactory, NoCaHook},
    source::DvbSourceFactory,
    status::{AdapterEvent, AdapterStatus},
    time::{Sleeper, SystemClock},
};

/// Capacity of the event broadcast.
const EVENT_CAPACITY: usize = 256;

/// How the manager runs its adapters.
#[derive(Clone)]
pub struct ManagerOptions {
    /// The length of one configured second (and of every fixed timer: polls, backoff). One
    /// second in production; tests shrink it.
    pub time_unit: Duration,
    /// What the DiSEqC waits sleep on.
    pub sleeper: Arc<dyn Sleeper>,
    /// Makes the conditional access hook of each adapter (default: none).
    pub ca_hooks: Arc<dyn CaHookFactory>,
    /// Where `ci` adapters find the bus of their multiplex (default: nowhere).
    pub mux_feeds: Option<Arc<dyn MuxFeeds>>,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            time_unit: Duration::from_secs(1),
            sleeper: Arc::new(SystemClock::new()),
            ca_hooks: Arc::new(NoCaHook),
            mux_feeds: None,
        }
    }
}

impl std::fmt::Debug for ManagerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagerOptions")
            .field("time_unit", &self.time_unit)
            .finish_non_exhaustive()
    }
}

/// Why a manager call was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManagerError {
    /// No such adapter is running.
    #[error("adapter {0} is not running")]
    Unknown(String),
    /// A change that needs the new config came without it.
    #[error("the {0} change of adapter {1} needs its config")]
    MissingConfig(AdapterChange, String),
    /// The control thread could not be started.
    #[error("cannot start adapter {0}: {1}")]
    Spawn(String, String),
}

/// A frontend found by the backend, and the adapter that uses it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceUse {
    /// The device.
    pub info: DeviceInfo,
    /// The id of the running adapter on it, if any: the one that has it open, else the first
    /// whose config names it.
    pub used_by: Option<String>,
    /// Further running adapters whose config names this frontend too (they cannot all have
    /// it: a conflict to fix).
    pub also_wanted_by: Vec<String>,
    /// Which adapter of its card this is (counted from 0 in adapter-number order), for
    /// `device_index`; `None` without a sysfs path.
    pub device_index: Option<u32>,
    /// How many adapters the card has (more than one: a multi-tuner card, which needs
    /// `device_index` next to `device_path`).
    pub card_adapters: u32,
    /// Other processes that hold the frontend open (`comm (pid)`), as far as visible.
    pub held_by: Vec<String>,
    /// The last driver error of the frontend since gammity started.
    pub last_error: Option<DeviceError>,
}

/// What [`AdapterManager::shutdown`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Adapters that stopped.
    pub stopped: usize,
    /// Adapters whose control thread did not end within 1 s (left behind).
    pub hung: Vec<String>,
}

pub(crate) struct ManagerInner {
    env: TaskEnv,
    adapters: Mutex<BTreeMap<String, AdapterTask>>,
    next_scan: AtomicU64,
}

impl ManagerInner {
    fn adapters(&self) -> MutexGuard<'_, BTreeMap<String, AdapterTask>> {
        self.adapters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The shared state of a running adapter.
    pub(crate) fn shared(&self, id: &str) -> Option<Arc<Shared>> {
        self.adapters().get(id).map(|t| Arc::clone(&t.shared))
    }
}

/// See the [module documentation](self). Cheap to clone.
#[derive(Clone)]
pub struct AdapterManager {
    inner: Arc<ManagerInner>,
}

impl std::fmt::Debug for AdapterManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterManager")
            .field("adapters", &self.ids())
            .finish_non_exhaustive()
    }
}

impl AdapterManager {
    /// A manager on `backend`.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    #[must_use]
    pub fn new(backend: Arc<dyn TunerBackend>, options: ManagerOptions) -> Self {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let (scan_updates, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(ManagerInner {
                env: TaskEnv {
                    backend,
                    sleeper: options.sleeper,
                    ca_hooks: options.ca_hooks,
                    mux_feeds: options.mux_feeds,
                    time_unit: options.time_unit,
                    events,
                    scan_updates,
                    runtime: tokio::runtime::Handle::current(),
                    devices: Arc::new(DeviceRegistry::default()),
                },
                adapters: Mutex::new(BTreeMap::new()),
                next_scan: AtomicU64::new(0),
            }),
        }
    }

    /// The backend.
    #[must_use]
    pub fn backend(&self) -> &Arc<dyn TunerBackend> {
        &self.inner.env.backend
    }

    /// Starts every enabled adapter of `adapters` that is not running yet.
    ///
    /// # Errors
    ///
    /// The first adapter whose control thread could not be started (the others still start).
    pub fn start_all(&self, adapters: &[Adapter]) -> Result<(), ManagerError> {
        let mut result = Ok(());
        for adapter in adapters.iter().filter(|a| a.enabled) {
            if let Err(err) = self.start(adapter) {
                tracing::error!("{err}");
                if result.is_ok() {
                    result = Err(err);
                }
            }
        }
        result
    }

    /// Starts one adapter; an adapter that runs already gets the config as a retune.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Spawn`] when the control thread cannot be started.
    pub fn start(&self, adapter: &Adapter) -> Result<(), ManagerError> {
        let mut adapters = self.inner.adapters();
        if let Some(task) = adapters.get(&adapter.id) {
            task.reconfigure(Arc::new(adapter.clone()), AdapterChange::Retune);
            return Ok(());
        }
        let task = AdapterTask::start(Arc::new(adapter.clone()), &self.inner.env)
            .map_err(|e| ManagerError::Spawn(adapter.id.clone(), e.to_string()))?;
        tracing::info!(adapter = %adapter.id, "adapter started");
        adapters.insert(adapter.id.clone(), task);
        Ok(())
    }

    /// Stops one adapter; returns whether it ran.
    pub async fn stop(&self, id: &str) -> bool {
        let task = self.inner.adapters().remove(id);
        match task {
            Some(task) => {
                if !task.stop().await {
                    tracing::warn!(adapter = %id, "adapter stopped, its control thread hangs");
                }
                tracing::info!(adapter = %id, "adapter stopped");
                true
            }
            None => false,
        }
    }

    /// Applies one change of the config diff. `adapter` is the new config (needed for
    /// everything but [`AdapterChange::Removed`]).
    ///
    /// - `Added`: start; `Removed`: stop.
    /// - `Live` (name, `max_filters`, `ci.enabled`/`max_services`/`ca_delay_s`): the new
    ///   config is used for planning and reaches the CA hook, nothing retunes.
    /// - `Retune`: retune in place; the source in the registry keeps running.
    /// - `Restart`: close every descriptor and open again; the source keeps running too.
    ///
    /// # Errors
    ///
    /// [`ManagerError`] for a missing config, an unknown adapter or a failed start.
    pub async fn apply(
        &self,
        id: &str,
        change: AdapterChange,
        adapter: Option<&Adapter>,
    ) -> Result<(), ManagerError> {
        if change == AdapterChange::Removed {
            self.stop(id).await;
            return Ok(());
        }
        let adapter = adapter.ok_or_else(|| ManagerError::MissingConfig(change, id.to_owned()))?;
        if change == AdapterChange::Added {
            return self.start(adapter);
        }
        let adapters = self.inner.adapters();
        let task = adapters
            .get(id)
            .ok_or_else(|| ManagerError::Unknown(id.to_owned()))?;
        tracing::info!(adapter = %id, change = %change, "adapter config changed");
        task.reconfigure(Arc::new(adapter.clone()), change);
        Ok(())
    }

    /// Applies the adapter part of a diff against the new adapter list: removals first, then
    /// additions and changes. (The binary starts new adapters before the streams and stops
    /// removed ones after them; it can call [`Self::apply`] per change for that.)
    pub async fn apply_diff(&self, diffs: &[AdapterDiff], adapters: &[Adapter]) {
        for d in diffs.iter().filter(|d| d.change == AdapterChange::Removed) {
            self.stop(&d.id).await;
        }
        for d in diffs.iter().filter(|d| d.change != AdapterChange::Removed) {
            let config = adapters.iter().find(|a| a.id == d.id);
            if let Err(err) = self.apply(&d.id, d.change, config).await {
                tracing::error!("{err}");
            }
        }
    }

    /// Closes and opens the device of `id` again (API). Returns whether it runs.
    #[must_use]
    pub fn restart(&self, id: &str) -> bool {
        match self.inner.adapters().get(id) {
            Some(task) => {
                task.restart("restart requested");
                true
            }
            None => false,
        }
    }

    /// The ids of the running adapters.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.inner.adapters().keys().cloned().collect()
    }

    /// The status channel of `id`.
    #[must_use]
    pub fn status(&self, id: &str) -> Option<watch::Receiver<AdapterStatus>> {
        self.inner.shared(id).map(|s| s.status.subscribe())
    }

    /// The current status of every running adapter.
    #[must_use]
    pub fn statuses(&self) -> Vec<AdapterStatus> {
        self.inner
            .adapters()
            .values()
            .map(|t| t.shared.status.borrow().clone())
            .collect()
    }

    /// The services channel of `id`.
    #[must_use]
    pub fn services(&self, id: &str) -> Option<watch::Receiver<Arc<AdapterServices>>> {
        self.inner.shared(id).map(|s| s.services.subscribe())
    }

    /// The filter plan applied on the device of `id`.
    #[must_use]
    pub fn filter_plan(&self, id: &str) -> Option<FilterPlan> {
        self.inner.shared(id).map(|s| s.applied.borrow().clone())
    }

    /// The applied filter plans of `id` as they change.
    #[must_use]
    pub fn filter_plans(&self, id: &str) -> Option<watch::Receiver<FilterPlan>> {
        self.inner.shared(id).map(|s| s.applied.subscribe())
    }

    /// The events of every adapter.
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<AdapterEvent> {
        self.inner.env.events.subscribe()
    }

    /// The frontends the backend can see, with the adapter using each. Blocking (sysfs and
    /// one read-only open per frontend): call it off the runtime threads.
    #[must_use]
    pub fn devices(&self) -> Vec<DeviceUse> {
        let configs: Vec<Arc<Adapter>> = self
            .inner
            .adapters()
            .values()
            .map(|t| Arc::clone(&t.shared.config.borrow()))
            .collect();
        let probed = self.inner.env.backend.probe();
        let holders = self.inner.env.backend.holders();
        let registry = &self.inner.env.devices;
        // The frontend each running adapter's config names, resolved the way the adapter
        // itself resolves it (an adapter whose device_path names no single frontend wants
        // none).
        let wanted: Vec<(String, DeviceRef)> = configs
            .iter()
            .filter(|c| c.kind == AdapterType::Linux)
            .filter_map(|c| {
                let dev = match &c.device_path {
                    None => DeviceRef {
                        adapter: c.adapter,
                        frontend: c.frontend,
                    },
                    Some(path) => detect::resolve_card(
                        &probed,
                        CardRef {
                            path,
                            index: c.device_index,
                            adapter: c.adapter,
                            frontend: c.frontend,
                        },
                    )
                    .ok()?,
                };
                Some((c.id.clone(), dev))
            })
            .collect();
        probed
            .iter()
            .map(|info| {
                let dev = info.device;
                let mut wanting: Vec<String> = wanted
                    .iter()
                    .filter(|(_, d)| *d == dev)
                    .map(|(id, _)| id.clone())
                    .collect();
                let used_by = registry.holder(dev).or_else(|| wanting.first().cloned());
                wanting.retain(|id| Some(id) != used_by.as_ref());
                let position = detect::card_position(&probed, dev);
                DeviceUse {
                    info: info.clone(),
                    used_by,
                    also_wanted_by: wanting,
                    device_index: position.as_ref().map(|(_, index, _)| *index),
                    card_adapters: position.map_or(1, |(_, _, count)| count),
                    held_by: holders
                        .iter()
                        .filter(|(d, _)| *d == dev)
                        .map(|(_, who)| who.clone())
                        .collect(),
                    last_error: registry.last_error(dev),
                }
            })
            .collect()
    }

    /// The source factory of a `dvb` input (key `dvb://<adapter>`). The subscriber's demand
    /// (`Demand::programs([pnr])`, or everything without `pnr`) is the caller's business.
    #[must_use]
    pub fn source_factory(&self, input: &DvbInput) -> Arc<dyn SourceFactory> {
        self.source_factory_for(&input.adapter)
    }

    /// The source factory of adapter `id`.
    #[must_use]
    pub fn source_factory_for(&self, id: &str) -> Arc<dyn SourceFactory> {
        Arc::new(DvbSourceFactory::new(Arc::clone(&self.inner), id))
    }

    /// Starts a scan of adapter `id` (DVB-AD-9); returns its id. The progress and the result
    /// are read with [`Self::scan`] and arrive on [`Self::scan_updates`].
    ///
    /// # Errors
    ///
    /// [`ScanError::Unknown`] when the adapter does not run, [`ScanError::Running`] while
    /// another scan of it runs, [`ScanError::InUse`] for an interrupting scan while streams
    /// read from it (without `interrupt`), [`ScanError::Invalid`] for a bad request.
    pub fn start_scan(&self, id: &str, request: ScanRequest) -> Result<u64, ScanError> {
        let adapters = self.inner.adapters();
        let task = adapters
            .get(id)
            .ok_or_else(|| ScanError::Unknown(id.to_owned()))?;
        let shared = &task.shared;
        if shared
            .scan
            .borrow()
            .as_ref()
            .is_some_and(|p| p.state == ScanState::Running)
        {
            return Err(ScanError::Running(id.to_owned()));
        }
        if request.timeout_s == 0 || request.timeout_s > MAX_TIMEOUT_S {
            return Err(ScanError::Invalid(format!(
                "timeout_s must be 1..{MAX_TIMEOUT_S}"
            )));
        }
        match request.mode {
            ScanMode::Current | ScanMode::Nit => {
                if !request.transponders.is_empty() || request.band.is_some() {
                    return Err(ScanError::Invalid(format!(
                        "transponders and band are only valid with mode \"list\" (not \"{}\")",
                        request.mode.as_str()
                    )));
                }
            }
            ScanMode::List => {
                let band = match &request.band {
                    Some(band) => shared
                        .config
                        .borrow()
                        .tune
                        .as_ref()
                        .ok_or_else(|| "the adapter has no tuning".to_owned())
                        .and_then(|t| band_tunes(t, band))
                        .map_err(ScanError::Invalid)?
                        .len(),
                    None => 0,
                };
                let count = request.transponders.len() + band;
                if count == 0 {
                    return Err(ScanError::Invalid(
                        "mode \"list\" needs transponders or a band".to_owned(),
                    ));
                }
                if count > MAX_TRANSPONDERS {
                    return Err(ScanError::Invalid(format!(
                        "{count} transponders; at most {MAX_TRANSPONDERS} per scan"
                    )));
                }
            }
        }
        let subscribers = shared.status.borrow().subscribers;
        if request.mode.interrupts() && subscribers > 0 && !request.interrupt {
            return Err(ScanError::InUse {
                adapter: id.to_owned(),
                subscribers,
            });
        }
        let scan_id = self.inner.next_scan.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::info!(adapter = %id, scan = scan_id, mode = request.mode.as_str(), "scan requested");
        let peers: Vec<(String, gammity_config::model::Tune)> = adapters
            .iter()
            .filter_map(|(peer, t)| {
                t.shared
                    .config
                    .borrow()
                    .tune
                    .clone()
                    .map(|tune| (peer.clone(), tune))
            })
            .collect();
        let job = ScanJob::new(
            scan_id,
            id,
            request,
            peers,
            shared.scan.clone(),
            self.inner.env.scan_updates.clone(),
        );
        task.scan(job, &self.inner.env);
        Ok(scan_id)
    }

    /// The running scan of adapter `id`, or the result of its last one (kept for
    /// [`crate::scan::RESULT_TTL`]).
    #[must_use]
    pub fn scan(&self, id: &str) -> Option<Arc<ScanProgress>> {
        let shared = self.inner.shared(id)?;
        let progress = shared.scan.borrow().clone()?;
        (!progress.expired(SystemTime::now())).then_some(progress)
    }

    /// Cancels the running scan of adapter `id`; false when none runs.
    #[must_use]
    pub fn cancel_scan(&self, id: &str) -> bool {
        let Some(shared) = self.inner.shared(id) else {
            return false;
        };
        let running = shared
            .scan
            .borrow()
            .as_ref()
            .is_some_and(|p| p.state == ScanState::Running);
        if !running {
            return false;
        }
        let token = shared
            .scan_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match token {
            Some(token) => {
                tracing::info!(adapter = %id, "scan cancel requested");
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Every change of every scan, as it happens.
    #[must_use]
    pub fn scan_updates(&self) -> broadcast::Receiver<Arc<ScanProgress>> {
        self.inner.env.scan_updates.subscribe()
    }

    /// Stops every adapter.
    pub async fn shutdown(&self) -> ShutdownReport {
        let tasks: Vec<(String, AdapterTask)> = std::mem::take(&mut *self.inner.adapters())
            .into_iter()
            .collect();
        let mut report = ShutdownReport::default();
        let results = futures_join(tasks).await;
        for (id, ok) in results {
            report.stopped += 1;
            if !ok {
                report.hung.push(id);
            }
        }
        report
    }
}

/// Stops all tasks concurrently, so a hanging driver costs 1 s in total, not per adapter.
async fn futures_join(tasks: Vec<(String, AdapterTask)>) -> Vec<(String, bool)> {
    let handles: Vec<(String, tokio::task::JoinHandle<bool>)> = tasks
        .into_iter()
        .map(|(id, task)| (id, tokio::spawn(task.stop())))
        .collect();
    let mut out = Vec::with_capacity(handles.len());
    for (id, handle) in handles {
        out.push((id, handle.await.unwrap_or(false)));
    }
    out
}
