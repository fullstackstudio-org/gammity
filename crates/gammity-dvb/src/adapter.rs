//! The [`AdapterTask`]: everything that runs for one enabled adapter, with or without
//! subscribers (DVB-AD-2).
//!
//! ```text
//! control thread "dvb-<id>"  frontend + demux ioctls, DiSEqC waits, the tune state machine
//!        | DVR reader                ^ filter plans, no-data, read failures
//!        v                           |
//! DVR pump (tokio, AsyncFd) --chunks--> attached source bus (if any)
//!        | SI packets (try_send)     |
//!        v                           |
//! SI task: SiMonitor --services--> planner: Demand + PAT/PMT -> FilterPlan
//! ```
//!
//! The control thread owns the device: all blocking calls happen there (DVB-AD-4); commands
//! reach it over a `std::sync::mpsc` channel, which also wakes it out of its timed waits. The
//! pump is a tokio task in the shape of the other sources. The packet path takes no lock and
//! allocates no more than one slab per 64 KiB: the attachment is a local copy, SI PIDs are an
//! atomic bitset, and the SI copy is a refcounted chunk sent with `try_send`.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

use bytes::{Bytes, BytesMut};
use gammity_config::{
    diff::AdapterChange,
    model::{Adapter, AdapterType, PidFilterMode, Tune},
};
use gammity_core::{Demand, SourceBusTx, T2miSlot, T2miStage, TsChunk, stats::SourceStats};
use gammity_ts::aligner::{Aligned, TsAligner};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    backend::{
        DeviceRef, FeStatus, FilterPlan, TsReader, Tuner, TunerBackend, satip::SatipBackend,
    },
    ci_adapter::{CI_QUEUE, CiControl, MuxFeeds, feeder},
    detect,
    diseqc::{SecOutcome, run_sequence},
    params::{ParamError, Prepared, prepare},
    pidplan::{PlanInput, Planned, plan},
    registry::DeviceRegistry,
    scan::{
        Queue, ScanJob, ScanMode, ScanProgress, ScanState, ScanTransponder, TransponderOrigin,
        announced_transponders, band_tunes, is_complete, lcn_map, nit_transponders,
        orbital_position, same_transponder,
    },
    si::{AdapterServices, CaHook, CaHookContext, CaHookFactory, SiMonitor},
    status::{
        AdapterEvent, AdapterEventKind, AdapterStatus, FilterMode, SignalStatus, UnicableStatus,
    },
    time::Sleeper,
    tune::{Action, AdapterState, Failure, Machine, MachineEvent, Timing},
};

/// Largest single DVR read.
const READ_MAX: usize = 32 * 1024;
/// Size of a fresh slab for DVR reads.
const SLAB_SIZE: usize = 64 * 1024;
/// Chunks queued for the SI monitor before copies are dropped.
const SI_QUEUE: usize = 256;
/// How long a stop waits for the control thread before leaving it behind.
pub(crate) const STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// What the adapter runs with, shared by the manager for all adapters.
#[derive(Clone)]
pub(crate) struct TaskEnv {
    pub backend: Arc<dyn TunerBackend>,
    pub sleeper: Arc<dyn Sleeper>,
    pub ca_hooks: Arc<dyn CaHookFactory>,
    pub mux_feeds: Option<Arc<dyn MuxFeeds>>,
    pub time_unit: Duration,
    pub events: broadcast::Sender<AdapterEvent>,
    pub scan_updates: broadcast::Sender<Arc<ScanProgress>>,
    pub runtime: tokio::runtime::Handle,
    /// Which adapter holds which frontend, and the last error of each.
    pub devices: Arc<DeviceRegistry>,
}

/// A source attached to the adapter: where the pump publishes, and what it wants.
#[derive(Debug)]
pub(crate) struct Attachment {
    pub id: u64,
    pub bus: SourceBusTx,
    pub demand: watch::Receiver<Demand>,
    pub stats: Arc<SourceStats>,
}

/// A set of PIDs readable without a lock.
#[derive(Debug)]
pub(crate) struct PidSet([AtomicU64; 128]);

impl PidSet {
    fn new() -> Self {
        Self(std::array::from_fn(|_| AtomicU64::new(0)))
    }

    #[inline]
    fn contains(&self, pid: u16) -> bool {
        let pid = usize::from(pid & 0x1FFF);
        self.0[pid / 64].load(Ordering::Relaxed) & (1 << (pid % 64)) != 0
    }

    fn set(&self, pids: impl IntoIterator<Item = u16>) {
        let mut words = [0u64; 128];
        for pid in pids {
            let pid = usize::from(pid & 0x1FFF);
            words[pid / 64] |= 1 << (pid % 64);
        }
        for (slot, word) in self.0.iter().zip(words) {
            slot.store(word, Ordering::Relaxed);
        }
    }
}

/// State shared by the control thread, the tasks and the manager.
pub(crate) struct Shared {
    pub id: String,
    pub status: watch::Sender<AdapterStatus>,
    pub services: watch::Sender<Arc<AdapterServices>>,
    pub applied: watch::Sender<FilterPlan>,
    pub config: watch::Sender<Arc<Adapter>>,
    pub attachment: watch::Sender<Option<Arc<Attachment>>>,
    /// Counts tunes; the pump tags SI copies with it.
    pub generation: AtomicU64,
    pub generation_tx: watch::Sender<u64>,
    pub si_pids: PidSet,
    pub events: broadcast::Sender<AdapterEvent>,
    /// The running scan, or the result of the last one.
    pub scan: watch::Sender<Option<Arc<ScanProgress>>>,
    /// The cancel token of the running scan.
    pub scan_cancel: std::sync::Mutex<Option<CancellationToken>>,
    /// Set while an interrupting scan has the device: the pump publishes nothing on the bus.
    pub scanning: AtomicBool,
    /// Cancelled when the adapter stops for good.
    pub stopped: CancellationToken,
    /// The T2-MI decapsulator of the pump, for the status.
    pub t2mi: Arc<T2miSlot>,
    next_attachment: AtomicU64,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Shared {
    pub(crate) fn emit(&self, kind: AdapterEventKind, reason: Option<String>) {
        match kind {
            AdapterEventKind::Lock => tracing::info!(adapter = %self.id, "lock"),
            AdapterEventKind::LockLost => tracing::warn!(adapter = %self.id, "lock lost"),
            AdapterEventKind::Retune => {
                tracing::info!(adapter = %self.id, reason = reason.as_deref(), "retune");
            }
            AdapterEventKind::Restart => {
                tracing::warn!(adapter = %self.id, reason = reason.as_deref(), "restart");
            }
            AdapterEventKind::DeviceLost => tracing::warn!(adapter = %self.id, "device lost"),
            AdapterEventKind::FilterFallback => {}
        }
        let _ = self.events.send(AdapterEvent {
            adapter: self.id.clone(),
            kind,
            reason,
            at: SystemTime::now(),
        });
    }

    pub(crate) fn update(&self, f: impl FnOnce(&mut AdapterStatus) -> bool) {
        self.status.send_if_modified(f);
    }

    /// Attaches a source; returns its id for [`Self::detach`]. A newer attachment replaces an
    /// older one (the registry runs one source per key).
    pub fn attach(
        &self,
        bus: SourceBusTx,
        demand: watch::Receiver<Demand>,
        stats: Arc<SourceStats>,
    ) -> u64 {
        let id = self.next_attachment.fetch_add(1, Ordering::Relaxed) + 1;
        self.attachment.send_replace(Some(Arc::new(Attachment {
            id,
            bus,
            demand,
            stats,
        })));
        id
    }

    /// Detaches the source `id` (if it is still the attached one).
    pub fn detach(&self, id: u64) {
        self.attachment.send_if_modified(|a| {
            if a.as_ref().is_some_and(|a| a.id == id) {
                *a = None;
                true
            } else {
                false
            }
        });
    }
}

/// A command for the control thread.
#[derive(Debug)]
pub(crate) enum ControlCmd {
    /// New config; `change` says what to do about it.
    Config(Arc<Adapter>, AdapterChange),
    /// Apply this plan.
    Filters(FilterPlan),
    /// The watchdog saw no data.
    NoData,
    /// The DVR failed.
    ReadFailed(Failure),
    /// Close and open again now.
    Restart(String),
    /// Run an interrupting scan (the control thread has the device for it).
    Scan(ScanJob),
    /// Stop for good.
    Stop,
}

/// A message for the pump.
pub(crate) enum PumpMsg {
    Reader(TsReader),
    Drop,
}

/// One running adapter.
#[derive(Debug)]
pub(crate) struct AdapterTask {
    pub shared: Arc<Shared>,
    control: std_mpsc::Sender<ControlCmd>,
    abort: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    hook: HookHandle,
}

/// The CA hook of a task (opaque in `Debug`).
struct HookHandle(Arc<dyn CaHook>);

impl std::fmt::Debug for HookHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CaHook")
    }
}

impl AdapterTask {
    /// Starts the control thread and the tasks of `adapter`.
    ///
    /// # Errors
    ///
    /// When the control thread cannot be spawned.
    pub fn start(adapter: Arc<Adapter>, env: &TaskEnv) -> io::Result<Self> {
        let id = adapter.id.clone();
        let shared = Arc::new(Shared {
            id: id.clone(),
            status: watch::Sender::new(AdapterStatus::starting(&id)),
            services: watch::Sender::new(Arc::new(AdapterServices::default())),
            applied: watch::Sender::new(FilterPlan::none()),
            config: watch::Sender::new(Arc::clone(&adapter)),
            attachment: watch::Sender::new(None),
            generation: AtomicU64::new(0),
            generation_tx: watch::Sender::new(0),
            si_pids: PidSet::new(),
            events: env.events.clone(),
            scan: watch::Sender::new(None),
            scan_cancel: std::sync::Mutex::new(None),
            scanning: AtomicBool::new(false),
            stopped: CancellationToken::new(),
            t2mi: T2miSlot::new(),
            next_attachment: AtomicU64::new(0),
        });
        let (control_tx, control_rx) = std_mpsc::channel();
        let (pump_tx, pump_rx) = mpsc::unbounded_channel();
        let (si_tx, si_rx) = mpsc::channel(SI_QUEUE);
        let abort = Arc::new(AtomicBool::new(false));

        let sink_shared = Arc::clone(&shared);
        let hook = env.ca_hooks.hook(
            &adapter,
            CaHookContext {
                backend: Arc::clone(&env.backend),
                status: Arc::new(move |ci| {
                    sink_shared.update(|s| {
                        if s.ci == ci {
                            false
                        } else {
                            s.ci = ci;
                            true
                        }
                    });
                }),
                time_unit: env.time_unit,
            },
        );
        hook.on_config(&adapter);

        let mut extra = Vec::new();
        let builder = std::thread::Builder::new().name(format!("dvb-{id}"));
        let thread = if adapter.kind == AdapterType::Ci {
            let (chunk_tx, chunk_rx) = std_mpsc::sync_channel(CI_QUEUE);
            let mux_ok = Arc::new(AtomicBool::new(false));
            extra.push(env.runtime.spawn(feeder(
                Arc::clone(&shared),
                env.mux_feeds.clone(),
                chunk_tx,
                Arc::clone(&mux_ok),
                env.time_unit,
            )));
            let control = CiControl::new(
                Arc::clone(&shared),
                adapter,
                env,
                control_rx,
                pump_tx,
                Arc::clone(&abort),
                chunk_rx,
                mux_ok,
            );
            builder.spawn(move || control.run())?
        } else {
            let control = Control::new(
                Arc::clone(&shared),
                adapter,
                env,
                control_rx,
                pump_tx,
                Arc::clone(&abort),
            );
            builder.spawn(move || control.run())?
        };

        let pump = Pump {
            shared: Arc::clone(&shared),
            control: control_tx.clone(),
            si: si_tx,
            unit: env.time_unit,
        };
        let tasks = vec![
            env.runtime.spawn(pump.run(pump_rx)),
            env.runtime
                .spawn(si_task(Arc::clone(&shared), si_rx, Arc::clone(&hook))),
            env.runtime.spawn(planner(
                Arc::clone(&shared),
                control_tx.clone(),
                env.time_unit,
                Arc::clone(&hook),
            )),
        ];
        let mut tasks = tasks;
        tasks.extend(extra);
        Ok(Self {
            shared,
            control: control_tx,
            abort,
            thread: Some(thread),
            tasks,
            hook: HookHandle(hook),
        })
    }

    /// Hands a new config to the adapter.
    pub fn reconfigure(&self, adapter: Arc<Adapter>, change: AdapterChange) {
        self.hook.0.on_config(&adapter);
        self.shared.config.send_replace(Arc::clone(&adapter));
        let _ = self.control.send(ControlCmd::Config(adapter, change));
    }

    /// Closes and opens the device again.
    pub fn restart(&self, reason: &str) {
        let _ = self.control.send(ControlCmd::Restart(reason.to_owned()));
    }

    /// Starts a scan: `current` as a task beside the adapter, the others on the control
    /// thread.
    pub fn scan(&self, job: ScanJob, env: &TaskEnv) {
        *self
            .shared
            .scan_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(job.cancel.clone());
        if job.request.mode == ScanMode::Current {
            env.runtime
                .spawn(scan_current(Arc::clone(&self.shared), job, env.time_unit));
        } else if let Err(std_mpsc::SendError(ControlCmd::Scan(job))) =
            self.control.send(ControlCmd::Scan(job))
        {
            job.finish(ScanState::Failed, Some("the adapter stopped".to_owned()));
        }
    }

    /// Stops everything; returns whether the control thread ended within [`STOP_TIMEOUT`]
    /// (if not, it is left behind: a driver hangs in an ioctl).
    pub async fn stop(mut self) -> bool {
        self.hook.0.on_stop();
        self.abort.store(true, Ordering::SeqCst);
        let _ = self.control.send(ControlCmd::Stop);
        self.shared.stopped.cancel();
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
        let Some(thread) = self.thread.take() else {
            return true;
        };
        let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
        while !thread.is_finished() {
            if tokio::time::Instant::now() >= deadline {
                tracing::error!(
                    adapter = %self.shared.id,
                    "the control thread did not stop within 1 s (a driver call hangs); leaving it behind"
                );
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = thread.join();
        true
    }
}

impl Drop for AdapterTask {
    fn drop(&mut self) {
        // A task dropped without `stop` (manager dropped): stop what can be stopped.
        self.hook.0.on_stop();
        self.abort.store(true, Ordering::SeqCst);
        let _ = self.control.send(ControlCmd::Stop);
        self.shared.stopped.cancel();
        for task in &self.tasks {
            task.abort();
        }
    }
}

// -- control thread -------------------------------------------------------------------------

/// Uncorrected blocks over retunes: the driver counts from each tune.
#[derive(Debug, Default)]
struct UncCounter {
    last: Option<u64>,
    total: u64,
}

impl UncCounter {
    /// Feeds the driver's counter; returns (blocks in this interval, total).
    fn update(&mut self, reading: Option<u64>) -> (Option<u64>, Option<u64>) {
        let Some(value) = reading else {
            return (None, (self.total > 0).then_some(self.total));
        };
        let delta = match self.last {
            Some(last) if value >= last => value - last,
            // First reading after a tune, or the counter was reset.
            Some(_) | None => value,
        };
        self.last = Some(value);
        self.total = self.total.saturating_add(delta);
        (Some(delta), Some(self.total))
    }

    fn retuned(&mut self) {
        self.last = None;
    }
}

struct Control {
    shared: Arc<Shared>,
    backend: Arc<dyn TunerBackend>,
    runtime: tokio::runtime::Handle,
    sleeper: Arc<dyn Sleeper>,
    unit: Duration,
    adapter: Arc<Adapter>,
    prepared: Result<Prepared, ParamError>,
    machine: Machine,
    origin: Instant,
    tuner: Option<Box<dyn Tuner>>,
    rx: std_mpsc::Receiver<ControlCmd>,
    pump: mpsc::UnboundedSender<PumpMsg>,
    abort: Arc<AtomicBool>,
    wanted: FilterPlan,
    forced_whole: bool,
    last_status: FeStatus,
    unc: UncCounter,
    stop: bool,
    /// Who holds which frontend (shared by all adapters of the manager).
    devices: Arc<DeviceRegistry>,
    /// The frontend this adapter claimed in [`Self::devices`] (and has open, or is opening).
    claimed: Option<DeviceRef>,
    /// The reason of the last failed open, so a retry that fails the same way is not logged
    /// again.
    open_error: Option<String>,
}

impl Control {
    fn new(
        shared: Arc<Shared>,
        adapter: Arc<Adapter>,
        env: &TaskEnv,
        rx: std_mpsc::Receiver<ControlCmd>,
        pump: mpsc::UnboundedSender<PumpMsg>,
        abort: Arc<AtomicBool>,
    ) -> Self {
        let timing = Timing::from_adapter(&adapter, env.time_unit);
        let mut machine = Machine::new(timing, Duration::ZERO);
        // Two Unicable tuners on one cable must not retry in step.
        machine.seed(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(0)),
        );
        Self {
            shared,
            backend: Arc::clone(&env.backend),
            runtime: env.runtime.clone(),
            sleeper: Arc::clone(&env.sleeper),
            unit: env.time_unit,
            prepared: prepare(&adapter),
            adapter,
            machine,
            origin: Instant::now(),
            tuner: None,
            rx,
            pump,
            abort,
            wanted: FilterPlan::none(),
            forced_whole: false,
            last_status: FeStatus::default(),
            unc: UncCounter::default(),
            stop: false,
            devices: Arc::clone(&env.devices),
            claimed: None,
            open_error: None,
        }
    }

    /// Gives the claimed frontend back (the device is closed or never opened).
    fn release_device(&mut self) {
        if let Some(dev) = self.claimed.take() {
            self.devices.release(dev, &self.shared.id);
        }
    }

    /// Remembers a driver error of the frontend in use, for the devices listing.
    fn record_error(&self, message: String) {
        if let Some(dev) = self.claimed {
            self.devices.record_error(dev, &self.shared.id, message);
        }
    }

    /// A failed device call while open: remembered for the devices listing, then handed to
    /// the machine.
    fn failed(&mut self, what: &str, err: &io::Error) {
        let failure = Failure::of(err);
        self.record_error(format!("{what}: {err}"));
        self.machine.on_failure(self.origin.elapsed(), &failure);
    }

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn run(mut self) {
        tracing::debug!(adapter = %self.shared.id, "control thread started");
        while !self.stop && !self.abort.load(Ordering::SeqCst) {
            while let Ok(cmd) = self.rx.try_recv() {
                self.handle(cmd);
            }
            if self.stop {
                break;
            }
            self.publish();
            let now = self.now();
            match self.machine.next(now) {
                Action::Open => self.open(),
                Action::Tune { first_tune } => self.tune(first_tune),
                Action::ReadStatus { signal } => self.read_status(signal),
                Action::Close => self.close(),
                Action::Wait(until) => match self.rx.recv_timeout(until.saturating_sub(now)) {
                    Ok(cmd) => self.handle(cmd),
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                },
            }
        }
        if self.tuner.is_some() {
            let _ = self.pump.send(PumpMsg::Drop);
            self.tuner = None;
        }
        self.release_device();
        tracing::debug!(adapter = %self.shared.id, "control thread stopped");
    }

    fn handle(&mut self, cmd: ControlCmd) {
        let now = self.now();
        match cmd {
            ControlCmd::Config(adapter, change) => {
                self.prepared = prepare(&adapter);
                self.machine
                    .set_timing(Timing::from_adapter(&adapter, self.unit));
                self.adapter = adapter;
                self.publish_unicable(false);
                match change {
                    AdapterChange::Retune => self.machine.retune(now, "config changed"),
                    AdapterChange::Restart => self.machine.restart(now, "config changed"),
                    AdapterChange::Added | AdapterChange::Removed | AdapterChange::Live => {}
                }
            }
            ControlCmd::Filters(plan) => {
                self.wanted = plan;
                if self.tuner.is_some() {
                    self.apply_filters();
                }
            }
            ControlCmd::NoData => self.machine.no_data(now),
            ControlCmd::ReadFailed(failure) => self.machine.on_failure(now, &failure),
            ControlCmd::Restart(reason) => self.machine.restart(now, &reason),
            ControlCmd::Scan(job) => self.run_scan(&job),
            ControlCmd::Stop => self.stop = true,
        }
    }

    /// Hands the machine's state and events to the status and the event stream.
    fn publish(&mut self) {
        for event in self.machine.take_events() {
            let (kind, reason) = match event {
                MachineEvent::Lock => (AdapterEventKind::Lock, None),
                MachineEvent::LockLost => (AdapterEventKind::LockLost, None),
                MachineEvent::Retune { reason } => (AdapterEventKind::Retune, Some(reason)),
                MachineEvent::Restart { reason } => (AdapterEventKind::Restart, Some(reason)),
                MachineEvent::DeviceLost => (AdapterEventKind::DeviceLost, None),
            };
            self.shared.emit(kind, reason);
        }
        if self.machine.take_changed() {
            let state = self.machine.state();
            let error = self.machine.error().map(str::to_owned);
            let (retunes, restarts) = (self.machine.retunes(), self.machine.restarts());
            self.shared.update(|s| {
                let mut changed = false;
                if s.state != state || s.error != error {
                    if s.state != state {
                        s.since = SystemTime::now();
                    }
                    s.state = state;
                    s.error = error;
                    changed = true;
                }
                if s.retunes != retunes || s.restarts != restarts {
                    s.retunes = retunes;
                    s.restarts = restarts;
                    changed = true;
                }
                changed
            });
        }
    }

    fn device(&self) -> Result<DeviceRef, Failure> {
        if self.adapter.kind == AdapterType::Satip {
            return Ok(crate::backend::satip::device());
        }
        let configured = DeviceRef {
            adapter: self.adapter.adapter,
            frontend: self.adapter.frontend,
        };
        let Some(path) = &self.adapter.device_path else {
            return Ok(configured);
        };
        let card = detect::CardRef {
            path,
            index: self.adapter.device_index,
            adapter: self.adapter.adapter,
            frontend: self.adapter.frontend,
        };
        detect::resolve_card(&self.backend.probe(), card).map_err(|err| match err {
            // An unplugged USB card: wait for it like for any missing device.
            detect::ResolveError::NotPresent { .. } => Failure::DeviceGone,
            other => Failure::Config(other.to_string()),
        })
    }

    /// Refines an `EBUSY` from the kernel with who holds the frontend, when that is known.
    fn busy_reason(&self, dev: DeviceRef) -> String {
        let node = format!("adapter{}/frontend{}", dev.adapter, dev.frontend);
        let holders: Vec<String> = self
            .backend
            .holders()
            .into_iter()
            .filter(|(d, _)| *d == dev)
            .map(|(_, who)| who)
            .collect();
        if holders.is_empty() {
            format!("{node} is in use by another process (EBUSY); stop it or pick another tuner")
        } else {
            format!(
                "{node} is in use by another process: {} (EBUSY)",
                holders.join(", ")
            )
        }
    }

    /// Logs a failed open once per distinct reason (a retry that fails the same way is quiet).
    fn open_failed(&mut self, now: Duration, failure: &Failure) {
        let reason = match failure {
            Failure::DeviceGone => "device not found".to_owned(),
            Failure::Unsupported(m) | Failure::Busy(m) | Failure::Config(m) | Failure::Other(m) => {
                m.clone()
            }
        };
        if self.open_error.as_deref() != Some(reason.as_str()) {
            if *failure == Failure::DeviceGone {
                tracing::info!(adapter = %self.shared.id, "cannot open the device: {reason}");
            } else {
                tracing::warn!(adapter = %self.shared.id, "cannot open the device: {reason}");
            }
            self.open_error = Some(reason);
        }
        self.machine.on_open_failed(now, failure);
    }

    fn open(&mut self) {
        let now = self.now();
        let satip = self.adapter.kind == AdapterType::Satip;
        let dev = match self.device() {
            Ok(dev) => dev,
            Err(failure) => {
                self.open_failed(now, &failure);
                return;
            }
        };
        if !satip {
            // Another adapter of this config on the same frontend: say which, and leave the
            // device alone (the kernel would only answer EBUSY).
            if let Err(holder) = self.devices.claim(dev, &self.shared.id) {
                let failure = Failure::Busy(format!(
                    "adapter{}/frontend{} is in use by adapter {holder}",
                    dev.adapter, dev.frontend
                ));
                self.open_failed(now, &failure);
                return;
            }
            self.claimed = Some(dev);
        }
        let opening = if satip {
            // The server of a SAT>IP adapter comes from its own settings, not from the
            // device list of the backend.
            SatipBackend::for_adapter(&self.adapter, self.runtime.clone(), Arc::clone(&self.abort))
                .and_then(|backend| backend.open(&dev))
        } else {
            self.backend.open(&dev)
        };
        let opened = opening.and_then(|mut tuner| {
            let kb = usize::try_from(self.adapter.dvr_buffer_kb).unwrap_or(4096);
            tuner.set_dvr_buffer(kb.saturating_mul(1024));
            let reader = tuner.ts_reader()?;
            Ok((tuner, reader))
        });
        match opened {
            Ok((tuner, reader)) => {
                tracing::info!(
                    adapter = %self.shared.id,
                    device = %format!("adapter{}/frontend{}", dev.adapter, dev.frontend),
                    name = %tuner.info().name,
                    "device opened"
                );
                self.tuner = Some(tuner);
                self.open_error = None;
                let _ = self.pump.send(PumpMsg::Reader(reader));
                self.machine.on_opened(now);
                self.forced_whole = false;
                self.apply_filters();
            }
            Err(err) => {
                let failure = match Failure::of(&err) {
                    Failure::Busy(_) => Failure::Busy(self.busy_reason(dev)),
                    Failure::Other(m) => {
                        self.record_error(format!("open failed: {m}"));
                        Failure::Other(m)
                    }
                    other => other,
                };
                self.release_device();
                self.open_failed(now, &failure);
            }
        }
    }

    /// Starts a new generation of the tables (a retune), returning it.
    fn bump_generation(&self) -> u64 {
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.shared.generation_tx.send_replace(generation);
        generation
    }

    fn tune(&mut self, first_tune: bool) {
        self.machine.on_retune_started();
        self.publish();
        self.bump_generation();
        let Some(tuner) = self.tuner.as_mut() else {
            return;
        };
        let prepared = match &self.prepared {
            Ok(p) => p,
            Err(err) => {
                let failure = Failure::Other(err.to_string());
                self.machine.on_failure(self.origin.elapsed(), &failure);
                return;
            }
        };
        let steps = prepared.sec_sequence(first_tune);
        let result = run_sequence(tuner.as_mut(), &steps, self.sleeper.as_ref(), &self.abort)
            .and_then(|outcome| match outcome {
                SecOutcome::Completed => tuner.tune(&prepared.props).map(|()| true),
                SecOutcome::Cancelled => Ok(false),
            });
        let now = self.origin.elapsed();
        match result {
            Ok(true) => {
                self.publish_unicable(true);
                // Data of the previous tune still in flight in the pump does not count for this
                // one, and after a scan the streams get the bus back only now that the device
                // is on the configured transponder again (the flag is cleared after the
                // generation, see the pump).
                self.bump_generation();
                self.shared.scanning.store(false, Ordering::SeqCst);
                self.unc.retuned();
                self.machine.on_tuned(now);
                self.last_status = FeStatus::default();
                self.shared.update(|s| {
                    let signal = Some(SignalStatus::from_status(FeStatus::default()));
                    let changed = s.signal != signal;
                    s.signal = signal;
                    changed
                });
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(adapter = %self.shared.id, "tune failed: {err}");
                self.record_error(format!("tune failed: {err}"));
                self.machine.on_failure(now, &Failure::of(&err));
            }
        }
    }

    /// Shows the Unicable setup in the status: the user band always, the last command once it
    /// was sent (`sent`) and as long as the setup did not change.
    fn publish_unicable(&self, sent: bool) {
        let plan = self.prepared.as_ref().ok().and_then(|p| p.unicable);
        self.shared.update(|s| {
            let next = plan.map(|p| {
                let last_command = if sent {
                    Some(p.command_hex())
                } else {
                    s.unicable
                        .as_ref()
                        .filter(|u| u.scr == p.scr && u.version == p.version)
                        .and_then(|u| u.last_command.clone())
                };
                UnicableStatus {
                    version: p.version,
                    scr: p.scr,
                    user_band_mhz: f64::from(p.user_band_khz) / 1000.0,
                    last_command,
                }
            });
            let changed = s.unicable != next;
            s.unicable = next;
            changed
        });
    }

    fn read_status(&mut self, with_signal: bool) {
        let Some(tuner) = self.tuner.as_mut() else {
            return;
        };
        let status = match tuner.status() {
            Ok(s) => s,
            Err(err) => {
                self.failed("reading the status failed", &err);
                return;
            }
        };
        let signal = if with_signal || status.lock {
            match tuner.signal() {
                Ok(reading) => {
                    let (unc, total) = self.unc.update(reading.unc_total);
                    Some(SignalStatus::from_reading(status, &reading, unc, total))
                }
                Err(err) => {
                    self.failed("reading the signal failed", &err);
                    return;
                }
            }
        } else {
            None
        };
        self.machine.on_status(self.origin.elapsed(), status.lock);
        let bits_changed = status != self.last_status;
        self.last_status = status;
        if signal.is_some() || bits_changed {
            let new = signal.unwrap_or_else(|| SignalStatus::from_status(status));
            self.shared.update(|s| {
                let changed = s.signal.as_ref() != Some(&new);
                s.signal = Some(new);
                changed
            });
        }
    }

    fn close(&mut self) {
        let _ = self.pump.send(PumpMsg::Drop);
        self.tuner = None;
        self.release_device();
        self.machine.on_closed(self.now());
        self.shared.applied.send_replace(FilterPlan::none());
        self.shared.update(|s| {
            s.signal = None;
            s.filter_mode = FilterMode::None;
            s.filter_count = 0;
            true
        });
    }

    fn apply_filters(&mut self) {
        let Some(tuner) = self.tuner.as_mut() else {
            return;
        };
        let target = if self.forced_whole && !self.wanted.is_empty() {
            FilterPlan::WholeTs
        } else {
            self.wanted.clone()
        };
        let outcome = match tuner.apply_filters(&target) {
            Ok(o) => o,
            Err(err) => {
                self.machine
                    .on_failure(self.origin.elapsed(), &Failure::of(&err));
                return;
            }
        };
        if !outcome.is_complete() && target != FilterPlan::WholeTs {
            let reason = format!(
                "the driver refused filters for {} PIDs; taking the whole TS",
                outcome.rejected.len()
            );
            log_fallback(&self.shared.id, self.adapter.pid_filter, &reason);
            self.shared
                .emit(AdapterEventKind::FilterFallback, Some(reason));
            self.forced_whole = true;
            let retry = tuner.apply_filters(&FilterPlan::WholeTs);
            match retry {
                Ok(o) if o.is_complete() => self.applied(FilterPlan::WholeTs),
                Ok(_) => {
                    tracing::error!(adapter = %self.shared.id, "the driver refused the whole-TS filter");
                }
                Err(err) => self
                    .machine
                    .on_failure(self.origin.elapsed(), &Failure::of(&err)),
            }
            return;
        }
        if !outcome.is_complete() {
            tracing::error!(adapter = %self.shared.id, "the driver refused the whole-TS filter");
            return;
        }
        self.applied(target);
    }

    fn applied(&self, plan: FilterPlan) {
        let mode = FilterMode::of(&plan);
        let count = plan.len();
        self.shared.applied.send_replace(plan);
        self.shared.update(|s| {
            let changed = s.filter_mode != mode || s.filter_count != count;
            s.filter_mode = mode;
            s.filter_count = count;
            changed
        });
    }
}

// -- interrupting scans --------------------------------------------------------------------

/// What happened to the adapter while a scan had it, to be acted on afterwards.
#[derive(Debug, Default)]
struct Deferred {
    restart: Option<String>,
    failure: Option<Failure>,
}

/// How a wait inside a scan ended.
enum ScanWait {
    /// The time passed.
    Elapsed,
    /// Cancelled, or the adapter stops.
    Abort,
}

impl Control {
    /// Runs an interrupting scan (`nit` or `list`) on the device, then tunes back to the
    /// configured transponder. Blocks the control thread for the duration: commands that
    /// arrive meanwhile are kept (filters, config) or acted on afterwards (restart).
    fn run_scan(&mut self, job: &ScanJob) {
        if self.tuner.is_none() {
            let state = self.machine.state();
            job.finish(
                ScanState::Failed,
                Some(format!("the device is not open (adapter state {state})")),
            );
            return;
        }
        tracing::info!(adapter = %self.shared.id, mode = job.request.mode.as_str(), "scan started");
        self.shared.scanning.store(true, Ordering::SeqCst);
        self.shared.update(|s| {
            s.state = AdapterState::Scanning;
            s.since = SystemTime::now();
            s.error = None;
            true
        });
        // The whole TS while scanning: every table of every transponder.
        if let Some(tuner) = self.tuner.as_mut()
            && let Err(err) = tuner.apply_filters(&FilterPlan::WholeTs)
        {
            tracing::warn!(adapter = %self.shared.id, "scan: the whole-TS filter failed: {err}");
        }

        let mut queue = Queue::default();
        let mut failed = None;
        let configured = self.adapter.tune.clone();
        match job.request.mode {
            ScanMode::Nit => match &configured {
                Some(tune) => {
                    queue.push(tune.clone(), TransponderOrigin::Configured);
                }
                None => failed = Some("the adapter has no tuning".to_owned()),
            },
            ScanMode::List | ScanMode::Current => {
                for tune in &job.request.transponders {
                    queue.push(tune.clone(), TransponderOrigin::List);
                }
                if let Some(band) = &job.request.band {
                    let tunes = configured
                        .as_ref()
                        .ok_or_else(|| "the adapter has no tuning".to_owned())
                        .and_then(|t| band_tunes(t, band));
                    match tunes {
                        Ok(tunes) => {
                            for tune in tunes {
                                queue.push(tune, TransponderOrigin::List);
                            }
                        }
                        Err(e) => failed = Some(e),
                    }
                }
            }
        }

        let mut deferred = Deferred::default();
        let mut results: Vec<ScanTransponder> = Vec::new();
        let mut nits: Vec<Arc<gammity_ts::Nit>> = Vec::new();
        let mut orbital = None;
        let outcome = loop {
            if failed.is_some() {
                break ScanState::Failed;
            }
            if job.cancel.is_cancelled() || self.stop || self.abort.load(Ordering::SeqCst) {
                break ScanState::Cancelled;
            }
            let Some((tune, origin)) = queue.pop() else {
                break ScanState::Completed;
            };
            let done = results.len();
            let total = done + 1 + queue.len();
            job.update(|p| {
                p.current = done + 1;
                p.total = total;
                p.transponder = Some(tune.clone());
            });
            let Some((mut result, services)) =
                self.scan_transponder(job, &tune, origin, &mut deferred)
            else {
                break ScanState::Cancelled;
            };
            if let Some(services) = services {
                if let (Some(onid), Some(tsid)) =
                    (services.original_network_id, services.transport_stream_id)
                {
                    queue.seen_stream(onid, tsid);
                    if orbital.is_none() {
                        orbital = services
                            .nit
                            .as_ref()
                            .and_then(|n| orbital_position(n, onid, tsid));
                    }
                }
                let tables: Vec<Arc<gammity_ts::Nit>> = services
                    .nit
                    .iter()
                    .chain(services.nit_other.values())
                    .cloned()
                    .collect();
                if job.request.mode == ScanMode::Nit {
                    for nit in &tables {
                        if let Some(tune) = &configured {
                            queue.push_nit(nit_transponders(nit, tune, orbital));
                        }
                    }
                }
                nits.extend(tables);
            }
            let lcns = lcn_map(nits.iter().map(AsRef::as_ref));
            result.apply_lcns(&lcns);
            results.push(result);
            let snapshot: Vec<ScanTransponder> = results
                .iter()
                .cloned()
                .map(|mut t| {
                    t.apply_lcns(&lcns);
                    t
                })
                .collect();
            job.update(|p| p.transponders = snapshot);
        };

        // `scanning` stays set until the tune back has happened (see `tune`).
        tracing::info!(
            adapter = %self.shared.id,
            state = outcome.as_str(),
            transponders = results.len(),
            "scan ended; tuning back"
        );
        job.finish(outcome, failed);

        // Back to the configured transponder (with the full SEC sequence).
        let now = self.now();
        if let Some(failure) = deferred.failure {
            self.machine.on_failure(now, &failure);
        }
        match deferred.restart {
            Some(reason) => self.machine.restart(now, &reason),
            None => self.machine.retune(now, "scan finished"),
        }
        self.forced_whole = false;
        self.apply_filters();
        // The status says `scanning` until the machine's state is written again.
        let (state, error) = (
            self.machine.state(),
            self.machine.error().map(str::to_owned),
        );
        self.shared.update(|s| {
            s.state = state;
            s.error = error;
            s.since = SystemTime::now();
            true
        });
    }

    /// Visits one transponder: tune, wait for lock, wait for the tables. `None` when the scan
    /// was cancelled (or the adapter stops) meanwhile.
    fn scan_transponder(
        &mut self,
        job: &ScanJob,
        tune: &Tune,
        origin: TransponderOrigin,
        deferred: &mut Deferred,
    ) -> Option<(ScanTransponder, Option<Arc<AdapterServices>>)> {
        let configured = self
            .adapter
            .tune
            .as_ref()
            .is_some_and(|t| same_transponder(tune, t));
        let mut result = ScanTransponder::new(tune.clone(), origin, configured);
        let adapter = Adapter {
            tune: Some(tune.clone()),
            ..(*self.adapter).clone()
        };
        let prepared = match prepare(&adapter) {
            Ok(p) => p,
            Err(err) => {
                result.error = Some(err.to_string());
                return Some((result, None));
            }
        };
        self.bump_generation();
        let poll = self
            .machine
            .timing()
            .tuning_poll
            .max(Duration::from_millis(1));
        let lock_timeout = self.machine.timing().lock_timeout;

        if let Err(error) = self.scan_tune(&prepared, deferred) {
            result.error = error;
            return if result.error.is_some() {
                Some((result, None))
            } else {
                None
            };
        }

        // Tables seen before the tune took effect (in flight in the pump) are not of this
        // transponder: a second generation starts here, once the device really is tuned.
        let generation = self.bump_generation();

        // Lock.
        let started = Instant::now();
        loop {
            let Some(tuner) = self.tuner.as_mut() else {
                result.error = Some("the device was closed".to_owned());
                return Some((result, None));
            };
            match tuner.status() {
                Ok(status) if status.lock => {
                    result.locked = true;
                    result.signal = tuner
                        .signal()
                        .ok()
                        .map(|r| SignalStatus::from_reading(status, &r, None, None));
                    break;
                }
                Ok(status) => {
                    if started.elapsed() >= lock_timeout {
                        result.error = Some("no lock".to_owned());
                        result.signal = Some(SignalStatus::from_status(status));
                        return Some((result, None));
                    }
                }
                Err(err) => {
                    result.error = Some(format!("status read failed: {err}"));
                    if crate::backend::is_device_gone(&err) {
                        deferred.failure = Some(Failure::DeviceGone);
                    }
                    return Some((result, None));
                }
            }
            if let ScanWait::Abort = self.scan_wait(job, poll, deferred) {
                return None;
            }
        }

        // The tables.
        let timeout = self.unit.saturating_mul(job.request.timeout_s);
        let started = Instant::now();
        let services = loop {
            let services = Arc::clone(&self.shared.services.borrow());
            let current = services.generation == generation;
            if current && is_complete(&services) {
                break Some(services);
            }
            if started.elapsed() >= timeout {
                break current.then_some(services);
            }
            if let ScanWait::Abort = self.scan_wait(job, poll, deferred) {
                return None;
            }
        };
        match &services {
            Some(s) => {
                result.fill(s);
                if !result.complete {
                    result.error = Some(incomplete_reason(s));
                }
            }
            None => result.error = Some("no tables received".to_owned()),
        }
        Some((result, services))
    }

    /// Runs the SEC sequence and the tune of a scan step. `Err(None)`: cancelled;
    /// `Err(Some(reason))`: failed.
    fn scan_tune(
        &mut self,
        prepared: &Prepared,
        deferred: &mut Deferred,
    ) -> Result<(), Option<String>> {
        let Some(tuner) = self.tuner.as_mut() else {
            return Err(Some("the device was closed".to_owned()));
        };
        let steps = prepared.sec_sequence(false);
        let tuned = run_sequence(tuner.as_mut(), &steps, self.sleeper.as_ref(), &self.abort)
            .and_then(|outcome| match outcome {
                SecOutcome::Completed => tuner.tune(&prepared.props).map(|()| true),
                SecOutcome::Cancelled => Ok(false),
            });
        match tuned {
            Ok(true) => Ok(()),
            Ok(false) => Err(None),
            Err(err) => {
                if crate::backend::is_device_gone(&err) {
                    deferred.failure = Some(Failure::DeviceGone);
                }
                Err(Some(format!("tune failed: {err}")))
            }
        }
    }

    /// Waits `duration` inside a scan, handling the commands that arrive.
    fn scan_wait(
        &mut self,
        job: &ScanJob,
        duration: Duration,
        deferred: &mut Deferred,
    ) -> ScanWait {
        let until = Instant::now() + duration;
        loop {
            if job.cancel.is_cancelled() || self.stop || self.abort.load(Ordering::SeqCst) {
                return ScanWait::Abort;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return ScanWait::Elapsed;
            }
            match self.rx.recv_timeout(left) {
                Ok(cmd) => match cmd {
                    ControlCmd::Stop => {
                        self.stop = true;
                        return ScanWait::Abort;
                    }
                    ControlCmd::Config(adapter, change) => {
                        self.prepared = prepare(&adapter);
                        self.machine
                            .set_timing(Timing::from_adapter(&adapter, self.unit));
                        self.adapter = adapter;
                        if change == AdapterChange::Restart {
                            deferred.restart = Some("config changed".to_owned());
                        }
                    }
                    ControlCmd::Filters(plan) => self.wanted = plan,
                    ControlCmd::NoData => {}
                    ControlCmd::ReadFailed(failure) => deferred.failure = Some(failure),
                    ControlCmd::Restart(reason) => deferred.restart = Some(reason),
                    ControlCmd::Scan(other) => {
                        other.finish(
                            ScanState::Failed,
                            Some("another scan is running".to_owned()),
                        );
                    }
                },
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    self.stop = true;
                    return ScanWait::Abort;
                }
            }
        }
    }
}

/// What is missing from the tables of a transponder.
fn incomplete_reason(s: &AdapterServices) -> String {
    let mut missing = Vec::new();
    if s.pat_version.is_none() {
        missing.push("PAT");
    } else if !s.all_pmts_known() {
        missing.push("PMT");
    }
    if s.sdt_version.is_none() && !s.services.is_empty() {
        missing.push("SDT");
    }
    if s.nit.is_none() {
        missing.push("NIT");
    }
    format!("incomplete tables (missing {})", missing.join(", "))
}

/// A `current` scan: waits until the tables of the tuned transponder are complete (or the
/// timeout passes), without touching the device or the pump.
async fn scan_current(shared: Arc<Shared>, job: ScanJob, unit: Duration) {
    let timeout = unit.saturating_mul(job.request.timeout_s);
    let deadline = tokio::time::Instant::now() + timeout;
    let mut services_rx = shared.services.subscribe();
    let Some(tune) = shared.config.borrow().tune.clone() else {
        job.finish(
            ScanState::Failed,
            Some("the adapter has no tuning".to_owned()),
        );
        return;
    };
    job.update(|p| {
        p.current = 1;
        p.total = 1;
        p.transponder = Some(tune.clone());
    });
    let cancelled = loop {
        let services = Arc::clone(&services_rx.borrow_and_update());
        if is_complete(&services) {
            break false;
        }
        tokio::select! {
            () = job.cancel.cancelled() => break true,
            () = shared.stopped.cancelled() => break true,
            () = tokio::time::sleep_until(deadline) => break false,
            changed = services_rx.changed() => if changed.is_err() { break true },
        }
    };
    if cancelled {
        job.finish(ScanState::Cancelled, None);
        return;
    }
    let services = Arc::clone(&shared.services.borrow());
    let status = shared.status.borrow().clone();
    let mut result = ScanTransponder::new(tune, TransponderOrigin::Configured, true);
    result.locked = status.state == AdapterState::Locked;
    result.signal.clone_from(&status.signal);
    result.fill(&services);
    if !result.complete {
        result.error = Some(if result.locked || !services.services.is_empty() {
            incomplete_reason(&services)
        } else {
            format!("no lock (adapter state {})", status.state)
        });
    }
    let lcns = lcn_map(
        services
            .nit
            .iter()
            .chain(services.nit_other.values())
            .map(AsRef::as_ref),
    );
    result.apply_lcns(&lcns);
    let orbital = services
        .original_network_id
        .zip(services.transport_stream_id)
        .and_then(|(onid, tsid)| {
            services
                .nit
                .as_ref()
                .and_then(|n| orbital_position(n, onid, tsid))
        });
    let announced = announced_transponders(
        services
            .nit
            .iter()
            .chain(services.nit_other.values())
            .map(AsRef::as_ref),
        &result.tune,
        orbital,
        &job.peers,
    );
    job.update(|p| {
        p.transponders = vec![result];
        p.announced = announced;
    });
    job.finish(ScanState::Completed, None);
}

/// Logs a fallback to the whole TS: a warning with `pid_filter: on`, else for information.
fn log_fallback(id: &str, mode: PidFilterMode, reason: &str) {
    if mode == PidFilterMode::On {
        tracing::warn!(adapter = %id, "filter fallback: {reason}");
    } else {
        tracing::info!(adapter = %id, "filter fallback: {reason}");
    }
}

// -- DVR pump -------------------------------------------------------------------------------

pub(crate) struct Pump {
    shared: Arc<Shared>,
    control: std_mpsc::Sender<ControlCmd>,
    si: mpsc::Sender<(u64, TsChunk)>,
    unit: Duration,
}

/// The T2-MI stage of the pump: present while the adapter config has a `t2mi` setting.
#[derive(Default)]
struct T2miState {
    stage: Option<T2miStage>,
    /// The setting the stage was built for.
    setting: Option<gammity_config::model::T2mi>,
}

impl T2miState {
    /// Builds, replaces or drops the stage to match the current config.
    fn follow(&mut self, shared: &Shared) {
        let wanted = shared.config.borrow().t2mi;
        if wanted == self.setting {
            return;
        }
        self.setting = wanted;
        self.stage = wanted.map(|t| T2miStage::new(t.pid, t.plp, Arc::clone(&shared.t2mi)));
    }

    /// The report for the status: nothing without a stage.
    fn report(&self, shared: &Shared) -> Option<gammity_core::T2miReport> {
        self.stage.as_ref().and_then(|_| shared.t2mi.get())
    }
}

enum PumpEvent {
    Stop,
    Msg(Option<PumpMsg>),
    Attachment(bool),
    Tick,
    Read(io::Result<usize>),
}

async fn read_into(reader: &mut Option<TsReader>, buf: &mut [u8]) -> io::Result<usize> {
    match reader {
        Some(r) => r.read(buf).await,
        None => std::future::pending().await,
    }
}

fn is_overflow(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EOVERFLOW)
}

impl Pump {
    async fn run(self, mut rx: mpsc::UnboundedReceiver<PumpMsg>) {
        let mut reader: Option<TsReader> = None;
        let mut aligner = TsAligner::new();
        let mut slab = BytesMut::with_capacity(SLAB_SIZE);
        let mut attach_rx = self.shared.attachment.subscribe();
        let mut attachment = attach_rx.borrow_and_update().clone();
        let mut tick = tokio::time::interval(self.unit.max(Duration::from_millis(1)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_tick = Instant::now();
        let mut bytes: u64 = 0;
        let mut overflows: u64 = 0;
        let mut last_data = Instant::now();
        let mut mark = Instant::now();
        // T2-MI: the stage that turns the outer stream of the device into the inner one.
        let mut t2mi = T2miState::default();
        t2mi.follow(&self.shared);
        let mut t2mi_generation = self.shared.generation.load(Ordering::SeqCst);

        loop {
            if slab.capacity() < READ_MAX {
                slab = BytesMut::with_capacity(SLAB_SIZE);
            }
            slab.resize(READ_MAX, 0);
            // What a chunk read from here on belongs to is decided when the read starts, not when
            // it ends: data that was in flight across a retune (or the end of a scan) must not
            // count for the new tune. `scanning` is loaded first: the control thread stores the
            // generation before it clears the flag, so a cleared flag implies the new generation.
            let scanning = self.shared.scanning.load(Ordering::SeqCst);
            let generation = self.shared.generation.load(Ordering::SeqCst);
            let event = tokio::select! {
                biased;
                () = self.shared.stopped.cancelled() => PumpEvent::Stop,
                msg = rx.recv() => PumpEvent::Msg(msg),
                changed = attach_rx.changed() => PumpEvent::Attachment(changed.is_ok()),
                _ = tick.tick() => PumpEvent::Tick,
                res = read_into(&mut reader, &mut slab[..]) => PumpEvent::Read(res),
            };
            match event {
                PumpEvent::Stop | PumpEvent::Msg(None) | PumpEvent::Attachment(false) => break,
                PumpEvent::Msg(Some(PumpMsg::Reader(r))) => {
                    reader = Some(r);
                    aligner.reset();
                    t2mi.follow(&self.shared);
                    if let Some(stage) = t2mi.stage.as_mut() {
                        stage.reset();
                    }
                    mark = Instant::now();
                }
                PumpEvent::Msg(Some(PumpMsg::Drop)) => reader = None,
                PumpEvent::Attachment(true) => {
                    attachment = attach_rx.borrow_and_update().clone();
                }
                PumpEvent::Tick => {
                    let now = Instant::now();
                    self.watchdog(now, last_data, &mut mark);
                    t2mi.follow(&self.shared);
                    let elapsed = now.duration_since(last_tick).as_secs_f64();
                    if elapsed >= self.unit.as_secs_f64() * 0.5 {
                        #[allow(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            clippy::cast_precision_loss
                        )]
                        let bps = (bytes as f64 * 8.0 / elapsed.max(1e-6)) as u64;
                        bytes = 0;
                        last_tick = now;
                        let report = t2mi.report(&self.shared);
                        self.shared.update(|s| {
                            let changed = s.bitrate_bps != bps
                                || s.dvr_overflows != overflows
                                || s.t2mi != report;
                            s.bitrate_bps = bps;
                            s.dvr_overflows = overflows;
                            s.t2mi = report;
                            changed
                        });
                    }
                }
                PumpEvent::Read(Ok(0)) => {
                    // End of the stream (a replayed file that does not loop).
                    reader = None;
                }
                PumpEvent::Read(Ok(n)) => {
                    slab.truncate(n);
                    let data = slab.split().freeze();
                    last_data = Instant::now();
                    bytes += n as u64;
                    if generation != t2mi_generation {
                        // A retune: the T2-MI stream of the new transponder starts afresh.
                        t2mi_generation = generation;
                        if let Some(stage) = t2mi.stage.as_mut() {
                            stage.reset();
                        }
                    }
                    self.publish(
                        &mut aligner,
                        t2mi.stage.as_mut(),
                        &data,
                        attachment.as_deref(),
                        (generation, scanning),
                    );
                }
                PumpEvent::Read(Err(err)) if is_overflow(&err) => {
                    overflows += 1;
                    tracing::warn!(adapter = %self.shared.id, "DVR buffer overflow");
                }
                PumpEvent::Read(Err(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                PumpEvent::Read(Err(err)) => {
                    tracing::warn!(adapter = %self.shared.id, "DVR read failed: {err}");
                    reader = None;
                    let _ = self.control.send(ControlCmd::ReadFailed(Failure::of(&err)));
                }
            }
            slab.clear();
        }
    }

    /// Restarts a locked adapter that delivers nothing for `no_data_restart_s`.
    fn watchdog(&self, now: Instant, last_data: Instant, mark: &mut Instant) {
        let locked = self.shared.status.borrow().state == AdapterState::Locked;
        if !locked {
            *mark = now;
            return;
        }
        let limit = self
            .unit
            .saturating_mul(self.shared.config.borrow().no_data_restart_s);
        let since = last_data.max(*mark);
        if now.duration_since(since) >= limit {
            tracing::warn!(adapter = %self.shared.id, "no data from the DVR while locked");
            let _ = self.control.send(ControlCmd::NoData);
            *mark = now;
        }
    }

    fn publish(
        &self,
        aligner: &mut TsAligner,
        mut t2mi: Option<&mut T2miStage>,
        data: &Bytes,
        attachment: Option<&Attachment>,
        (generation, scanning): (u64, bool),
    ) {
        let recv = Instant::now();
        // An interrupting scan has the device: what comes out is not the configured
        // transponder, so the streams get nothing. A read can span the start or the end of a
        // scan, so the chunk is dropped if a scan was active when the read started (end of a
        // scan: the device may not be back yet) or is active now (start of a scan: the read may
        // have blocked across the scan's tune).
        let scanning = scanning || self.shared.scanning.load(Ordering::SeqCst);
        let attachment = attachment.filter(|_| !scanning);
        // Likewise for the tables: data read across a retune may belong to either tune, so it
        // only counts when the generation did not change during the read.
        let same_generation = self.shared.generation.load(Ordering::SeqCst) == generation;
        // What the SI monitor and the bus get: the stream of the transponder, or with T2-MI
        // the inner stream that came out of it.
        let mut deliver = |bytes: Bytes| {
            let chunk = TsChunk::new_unchecked(bytes, recv);
            let si = chunk.packets().any(|p| {
                self.shared
                    .si_pids
                    .contains((u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]))
            });
            if si && same_generation {
                // Full queue: the monitor misses a repetition, never the stream.
                let _ = self.si.try_send((generation, chunk.clone()));
            }
            if let Some(a) = attachment {
                a.stats.record_chunk(chunk.packet_count());
                a.bus.send(chunk);
            }
        };
        aligner.push(data, |run| {
            if let Some(stage) = t2mi.as_deref_mut() {
                stage.push_chunks(run.packets(), &mut deliver);
                return;
            }
            let bytes = match run {
                Aligned::Input { offset, packets } => data.slice(offset..offset + packets.len()),
                Aligned::Carried(packets) => Bytes::copy_from_slice(packets),
            };
            deliver(bytes);
        });
    }
}

// -- SI task --------------------------------------------------------------------------------

async fn si_task(
    shared: Arc<Shared>,
    mut rx: mpsc::Receiver<(u64, TsChunk)>,
    hook: Arc<dyn CaHook>,
) {
    let mut monitor = SiMonitor::new(hook);
    let mut generation_rx = shared.generation_tx.subscribe();
    let mut generation = *generation_rx.borrow_and_update();
    monitor.reset(generation);
    loop {
        if monitor.take_pids_changed() {
            shared.si_pids.set(monitor.pids());
        }
        if let Some(update) = monitor.take_update() {
            shared.services.send_replace(update);
        }
        tokio::select! {
            biased;
            () = shared.stopped.cancelled() => break,
            changed = generation_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                generation = *generation_rx.borrow_and_update();
                monitor.reset(generation);
            }
            item = rx.recv() => {
                let Some((g, chunk)) = item else { break };
                if g == generation {
                    monitor.push_chunk(chunk.data());
                }
            }
        }
    }
}

// -- planner --------------------------------------------------------------------------------

async fn planner(
    shared: Arc<Shared>,
    control: std_mpsc::Sender<ControlCmd>,
    unit: Duration,
    hook: Arc<dyn CaHook>,
) {
    let mut last_demand: Option<Option<Demand>> = None;
    let mut services_rx = shared.services.subscribe();
    let mut attach_rx = shared.attachment.subscribe();
    let mut config_rx = shared.config.subscribe();
    let mut demand_rx: Option<(u64, watch::Receiver<Demand>)> = None;
    let mut last: Option<Planned> = None;
    let mut tick = tokio::time::interval(unit.max(Duration::from_millis(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let attachment = attach_rx.borrow_and_update().clone();
        if demand_rx.as_ref().map(|(id, _)| *id) != attachment.as_ref().map(|a| a.id) {
            demand_rx = attachment.as_ref().map(|a| (a.id, a.demand.clone()));
        }
        let subscribers = attachment.as_ref().map_or(0, |a| a.stats.subscribers.get());
        let demand = match &mut demand_rx {
            Some((_, rx)) if subscribers > 0 => Some(rx.borrow_and_update().clone()),
            _ => None,
        };
        if last_demand.as_ref() != Some(&demand) {
            hook.on_demand(demand.as_ref());
            last_demand = Some(demand.clone());
        }
        let services = Arc::clone(&services_rx.borrow_and_update());
        let config = Arc::clone(&config_rx.borrow_and_update());
        let planned = plan(&PlanInput {
            demand: demand.as_ref(),
            services: &services,
            mode: config.pid_filter,
            max_filters: usize::try_from(config.max_filters).unwrap_or(64),
            t2mi_pid: config.t2mi.map(|t| t.pid),
        });
        if last.as_ref() != Some(&planned) {
            if planned.reason.is_fallback()
                && !last.as_ref().is_some_and(|l| l.reason.is_fallback())
            {
                let reason = match planned.reason {
                    crate::pidplan::PlanReason::TooManyPids { count, max } => {
                        format!("{count} PIDs needed, {max} filters allowed; taking the whole TS")
                    }
                    _ => "taking the whole TS".to_owned(),
                };
                log_fallback(&shared.id, config.pid_filter, &reason);
                shared.emit(AdapterEventKind::FilterFallback, Some(reason));
            }
            if control
                .send(ControlCmd::Filters(planned.plan.clone()))
                .is_err()
            {
                break;
            }
            last = Some(planned);
        }
        shared.update(|s| {
            let changed = s.subscribers != subscribers;
            s.subscribers = subscribers;
            changed
        });

        let demand_changed = async {
            match &mut demand_rx {
                Some((_, rx)) => rx.changed().await.is_ok(),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = shared.stopped.cancelled() => break,
            r = services_rx.changed() => if r.is_err() { break },
            r = attach_rx.changed() => if r.is_err() { break },
            r = config_rx.changed() => if r.is_err() { break },
            ok = demand_changed => if !ok { demand_rx = None },
            _ = tick.tick() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_sets() {
        let set = PidSet::new();
        set.set([0, 0x11, 0x1FFF, 0x100]);
        assert!(set.contains(0) && set.contains(0x11) && set.contains(0x1FFF));
        assert!(!set.contains(0x12));
        set.set([0x12]);
        assert!(set.contains(0x12) && !set.contains(0));
    }

    #[test]
    fn uncorrected_blocks_add_up_over_retunes() {
        let mut unc = UncCounter::default();
        assert_eq!(unc.update(None), (None, None));
        assert_eq!(unc.update(Some(5)), (Some(5), Some(5)));
        assert_eq!(unc.update(Some(8)), (Some(3), Some(8)));
        unc.retuned();
        assert_eq!(unc.update(Some(2)), (Some(2), Some(10)));
        assert_eq!(unc.update(Some(1)), (Some(1), Some(11)), "counter reset");
        assert_eq!(unc.update(None), (None, Some(11)));
    }
}
