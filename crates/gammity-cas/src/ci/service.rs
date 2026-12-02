//! [`CiService`]: the DVB-CI side of the process. It is the [`CaHookFactory`] of the adapter
//! manager (DVB-AD-10): every adapter task gets a [`CiHook`], and an adapter with an enabled
//! `ci` section (or a `ci` adapter) gets a [`CiCam`] beside its task. Adapters without `ci`
//! never open their CA device.
//!
//! The engine tells the service which programs streams want descrambled by CI
//! ([`CiService::set_programs`], from the `ci` inputs of the config, with the descrambling
//! counters of each input); the hook tells the CAM which of them are demanded right now, the
//! PMTs and the retunes. The CAM reports the module state into the adapter status and the
//! per-input state (`waiting_key`, `descrambling`, `ci_limit`, `off`) into the counters of the
//! inputs.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gammity_config::model::{Adapter, AdapterType};
use gammity_core::Demand;
use gammity_dvb::{
    CaDevice, CaHook, CaHookContext, CaHookFactory, CiProgramState, CiState, CiStatus,
    detect::{CardRef, resolve_card},
};

use super::host::{CiHost, HostAction, HostConfig, TCID};
use crate::status::{DescrambleState, DescrambleStats};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How often the slot state is read.
const SLOT_POLL: Duration = Duration::from_millis(250);
/// How long to wait before opening a CA device again after it failed.
const REOPEN_AFTER: Duration = Duration::from_secs(5);
/// Longest a new CAM thread waits for the thread of an earlier run on the same adapter to
/// close the CA device before it opens the device itself.
const JOIN_PREVIOUS: Duration = Duration::from_secs(2);

/// A program that an input wants descrambled by the CI of an adapter.
#[derive(Debug, Clone)]
pub struct CiProgramSpec {
    /// `program_number`.
    pub pnr: u16,
    /// The descrambling counters of the input (the CAM writes its state into them).
    pub stats: Arc<DescrambleStats>,
}

#[derive(Debug, Default)]
struct Inner {
    /// Per adapter id: the programs of its `ci` inputs.
    programs: Mutex<HashMap<String, Vec<CiProgramSpec>>>,
    /// Per adapter id: the generation and command channel of the running CAM.
    cams: Mutex<HashMap<String, (u64, mpsc::Sender<Cmd>)>>,
    /// Per adapter id: who owns its status, and the threads of stopped runs. Shared by the
    /// hooks of successive adapter tasks of the same id.
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    /// The last generation handed out (one per CAM thread; 0 means none).
    generation: AtomicU64,
}

/// The CI state of one adapter id across runs.
///
/// A stopped CAM thread ends on its own (within one device call) and must not touch the
/// status after that: a newer run may already have published its own. Every CAM thread gets
/// a generation; only the thread whose generation is the `owner` writes the adapter status
/// and the input states, and it does so while holding the lock, so a stop that takes the
/// ownership away cannot interleave with a write.
#[derive(Debug, Default)]
struct Slot {
    /// Generation of the CAM thread that owns the status; 0: none.
    owner: Mutex<u64>,
    /// Threads of stopped runs that may still hold the CA device; the next CAM thread joins
    /// them (bounded by [`JOIN_PREVIOUS`]) before it opens the device.
    exiting: Mutex<Vec<JoinHandle<()>>>,
}

/// See the [module documentation](self). Cheap to clone. Nothing runs until an adapter with
/// `ci` starts.
#[derive(Debug, Clone, Default)]
pub struct CiService {
    inner: Arc<Inner>,
}

impl CiService {
    /// A service without adapters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The programs of the `ci` inputs, per adapter id (replaces the previous set).
    pub fn set_programs(&self, programs: HashMap<String, Vec<CiProgramSpec>>) {
        let mut all = lock(&self.inner.programs);
        let ids: BTreeSet<String> = all.keys().chain(programs.keys()).cloned().collect();
        *all = programs;
        drop(all);
        let cams = lock(&self.inner.cams);
        for id in ids {
            if let Some((_, tx)) = cams.get(&id) {
                let _ = tx.send(Cmd::Programs);
            }
        }
    }

    fn slot(&self, adapter: &str) -> Arc<Slot> {
        Arc::clone(
            lock(&self.inner.slots)
                .entry(adapter.to_owned())
                .or_default(),
        )
    }

    /// Sets the state of every `ci` input of `adapter` to `off`.
    fn all_off(&self, adapter: &str) {
        for spec in self.programs_of(adapter) {
            spec.stats.set_state(DescrambleState::Off);
        }
    }

    fn programs_of(&self, adapter: &str) -> Vec<CiProgramSpec> {
        lock(&self.inner.programs)
            .get(adapter)
            .cloned()
            .unwrap_or_default()
    }
}

impl CaHookFactory for CiService {
    fn hook(&self, adapter: &Arc<Adapter>, ctx: CaHookContext) -> Arc<dyn CaHook> {
        Arc::new(CiHook {
            id: adapter.id.clone(),
            service: self.clone(),
            ctx,
            cam: Mutex::new(None),
            seen: Mutex::new(Seen::default()),
        })
    }
}

#[derive(Debug)]
enum Cmd {
    Config(Arc<Adapter>),
    Pmt(u16, Arc<[u8]>),
    Tune,
    Demand(Option<Demand>),
    Programs,
    Stop,
}

struct Running {
    tx: mpsc::Sender<Cmd>,
    generation: u64,
    thread: Option<JoinHandle<()>>,
}

/// The [`CaHook`] of one adapter. See the [module documentation](self).
pub struct CiHook {
    id: String,
    service: CiService,
    ctx: CaHookContext,
    /// Lock order: `cam` before `seen`.
    cam: Mutex<Option<Running>>,
    /// What the adapter told the hook so far, replayed to a CAM that starts while the
    /// adapter runs (a reload that enables `ci`): the demand and the PMTs of the transponder
    /// are only reported when they change.
    seen: Mutex<Seen>,
}

#[derive(Debug, Default)]
struct Seen {
    demand: Option<Demand>,
    pmts: BTreeMap<u16, Arc<[u8]>>,
}

impl std::fmt::Debug for CiHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CiHook")
            .field("adapter", &self.id)
            .finish_non_exhaustive()
    }
}

impl CiHook {
    /// Records what `cmd` reports (see [`Seen`]) and hands it to the running CAM.
    fn send(&self, cmd: Cmd) {
        let cam = lock(&self.cam);
        {
            let mut seen = lock(&self.seen);
            match &cmd {
                Cmd::Pmt(pnr, section) => {
                    seen.pmts.insert(*pnr, Arc::clone(section));
                }
                Cmd::Tune => seen.pmts.clear(),
                Cmd::Demand(demand) => seen.demand.clone_from(demand),
                Cmd::Config(_) | Cmd::Programs | Cmd::Stop => {}
            }
        }
        if let Some(running) = cam.as_ref() {
            let _ = running.tx.send(cmd);
        }
    }

    fn stop(&self) {
        let running = lock(&self.cam).take();
        let slot = self.service.slot(&self.id);
        let Some(mut running) = running else {
            // No CAM of this hook; clear the status unless another run owns it.
            if *lock(&slot.owner) == 0 {
                (self.ctx.status)(None);
            }
            return;
        };
        {
            let mut cams = lock(&self.service.inner.cams);
            if cams
                .get(&self.id)
                .is_some_and(|(generation, _)| *generation == running.generation)
            {
                cams.remove(&self.id);
            }
        }
        let _ = running.tx.send(Cmd::Stop);
        {
            // From here on the stopping thread writes nothing: its generation is no longer
            // the owner.
            let mut owner = lock(&slot.owner);
            if *owner == running.generation {
                *owner = 0;
                self.service.all_off(&self.id);
                (self.ctx.status)(None);
            }
        }
        // The thread ends within one device call; do not wait for a hanging driver here. The
        // next CAM thread of this adapter joins it before it opens the CA device.
        if let Some(thread) = running.thread.take() {
            let mut exiting = lock(&slot.exiting);
            exiting.retain(|t| !t.is_finished());
            exiting.push(thread);
        }
    }
}

impl CaHook for CiHook {
    fn on_config(&self, adapter: &Arc<Adapter>) {
        let wanted = match adapter.kind {
            AdapterType::Ci => adapter.ci.as_ref().is_none_or(|c| c.enabled),
            AdapterType::Linux => adapter.ci_enabled().is_some(),
            // The CAM sits in the SAT>IP server, out of reach.
            AdapterType::Satip => false,
        };
        let mut cam = lock(&self.cam);
        match (cam.is_some(), wanted) {
            (true, true) => {
                if let Some(r) = cam.as_ref() {
                    let _ = r.tx.send(Cmd::Config(Arc::clone(adapter)));
                }
            }
            (true, false) => {
                drop(cam);
                self.stop();
            }
            (false, true) => {
                let (tx, rx) = mpsc::channel();
                {
                    // A CAM that starts while the adapter runs learns the current demand and
                    // PMTs first.
                    let seen = lock(&self.seen);
                    let _ = tx.send(Cmd::Demand(seen.demand.clone()));
                    for (pnr, section) in &seen.pmts {
                        let _ = tx.send(Cmd::Pmt(*pnr, Arc::clone(section)));
                    }
                }
                let generation = self
                    .service
                    .inner
                    .generation
                    .fetch_add(1, Ordering::Relaxed)
                    + 1;
                let slot = self.service.slot(&self.id);
                let previous = std::mem::take(&mut *lock(&slot.exiting));
                *lock(&slot.owner) = generation;
                let cam_thread = CiCam {
                    id: self.id.clone(),
                    generation,
                    slot,
                    previous,
                    service: self.service.clone(),
                    ctx: self.ctx.clone(),
                    adapter: Arc::clone(adapter),
                    rx,
                    host: CiHost::new(host_config(adapter, self.ctx.time_unit)),
                    device: None,
                    next_open: Instant::now(),
                    demand: None,
                    last_status: None,
                    last_states: BTreeMap::new(),
                };
                let thread = std::thread::Builder::new()
                    .name(format!("ci-{}", self.id))
                    .spawn(move || cam_thread.run());
                match thread {
                    Ok(thread) => {
                        lock(&self.service.inner.cams)
                            .insert(self.id.clone(), (generation, tx.clone()));
                        *cam = Some(Running {
                            tx,
                            generation,
                            thread: Some(thread),
                        });
                    }
                    Err(e) => {
                        tracing::error!(adapter = %self.id, "cannot start the CI thread: {e}")
                    }
                }
            }
            (false, false) => {}
        }
    }

    fn on_pmt(&self, pnr: u16, section: &[u8]) {
        self.send(Cmd::Pmt(pnr, Arc::from(section)));
    }

    fn on_tune(&self) {
        self.send(Cmd::Tune);
    }

    fn on_demand(&self, demand: Option<&Demand>) {
        self.send(Cmd::Demand(demand.cloned()));
    }

    fn on_stop(&self) {
        self.stop();
    }
}

fn host_config(adapter: &Adapter, unit: Duration) -> HostConfig {
    let ci = adapter.ci.clone().unwrap_or_default();
    HostConfig {
        ca_delay: unit.saturating_mul(ci.ca_delay_s),
        max_services: ci
            .max_services
            .map(|m| usize::try_from(m).unwrap_or(usize::MAX)),
    }
}

/// The CAM of one adapter: owns the CA device and the [`CiHost`] on a thread of its own
/// (every device call blocks).
struct CiCam {
    id: String,
    /// See [`Slot`].
    generation: u64,
    slot: Arc<Slot>,
    /// Threads of earlier runs on this adapter, joined before the device is opened.
    previous: Vec<JoinHandle<()>>,
    service: CiService,
    ctx: CaHookContext,
    adapter: Arc<Adapter>,
    rx: mpsc::Receiver<Cmd>,
    host: CiHost,
    device: Option<Box<dyn CaDevice>>,
    next_open: Instant,
    demand: Option<Demand>,
    last_status: Option<CiStatus>,
    last_states: BTreeMap<u16, DescrambleState>,
}

impl CiCam {
    fn run(mut self) {
        tracing::info!(adapter = %self.id, "CI started");
        self.join_previous();
        self.update_wanted();
        let mut last_slot = Instant::now() - SLOT_POLL;
        let mut buf = Vec::new();
        'run: loop {
            loop {
                match self.rx.try_recv() {
                    Ok(Cmd::Stop) | Err(mpsc::TryRecvError::Disconnected) => break 'run,
                    Ok(cmd) => self.handle(cmd),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            let now = Instant::now();
            if self.device.is_none() && now >= self.next_open {
                self.open();
            }
            if let Some(dev) = self.device.as_mut()
                && now.duration_since(last_slot) >= SLOT_POLL
            {
                last_slot = now;
                match dev.slot_info() {
                    Ok(info) => self.host.slot(now, info),
                    Err(e) => self.failed(&format!("slot state: {e}")),
                }
            }
            self.act(Instant::now());
            match self.device.as_mut() {
                Some(dev) => match dev.receive(&mut buf, self.host.next_wakeup()) {
                    Ok(Some(tcid)) if tcid == TCID => self.host.received(Instant::now(), &buf),
                    Ok(_) => {}
                    Err(e) => self.failed(&format!("read: {e}")),
                },
                None => std::thread::sleep(Duration::from_millis(50)),
            }
            self.publish();
        }
        self.device = None;
        // A stop already took the ownership (and set the inputs off); only a thread that
        // ends while it still owns the status cleans up after itself.
        let owner = lock(&self.slot.owner);
        if *owner == self.generation {
            self.service.all_off(&self.id);
        }
        drop(owner);
        tracing::info!(adapter = %self.id, "CI stopped");
    }

    /// Waits (at most [`JOIN_PREVIOUS`]) until the threads of earlier runs on this adapter
    /// have closed the CA device: a second open of the same device fails with `EBUSY`.
    fn join_previous(&mut self) {
        let deadline = Instant::now() + JOIN_PREVIOUS;
        for thread in std::mem::take(&mut self.previous) {
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                tracing::warn!(
                    adapter = %self.id,
                    "the CI thread of an earlier run still holds the CA device"
                );
            }
        }
    }

    fn act(&mut self, now: Instant) {
        for action in self.host.poll(now) {
            let Some(dev) = self.device.as_mut() else {
                return;
            };
            let result = match action {
                HostAction::Reset => dev.reset(),
                HostAction::Send(tpdu) => dev.send(TCID, &tpdu),
            };
            if let Err(e) = result {
                self.failed(&format!("write: {e}"));
                return;
            }
        }
    }

    fn failed(&mut self, reason: &str) {
        tracing::warn!(adapter = %self.id, "CA device failed: {reason}");
        self.device = None;
        self.host.device_error(reason.to_owned());
        self.next_open = Instant::now() + REOPEN_AFTER.min(self.ctx.time_unit.saturating_mul(5));
    }

    fn open(&mut self) {
        let ci = self.adapter.ci.clone().unwrap_or_default();
        let number = match &self.adapter.device_path {
            Some(path) => resolve_card(
                &self.ctx.backend.probe(),
                CardRef {
                    path,
                    index: self.adapter.device_index,
                    adapter: self.adapter.adapter,
                    frontend: self.adapter.frontend,
                },
            )
            .map(|d| d.adapter)
            .map_err(|e| e.to_string()),
            None => Ok(self.adapter.adapter),
        };
        let opened = match number {
            Ok(n) => self.ctx.backend.open_ca(n, ci.device),
            Err(reason) => Err(std::io::Error::other(reason)),
        };
        match opened {
            Ok(dev) => {
                tracing::info!(adapter = %self.id, device = ci.device, "CA device opened");
                self.device = Some(dev);
                self.host.device_ok();
            }
            Err(e) => {
                let reason = format!("cannot open the CA device: {e}");
                if self.host.status().error.as_deref() != Some(reason.as_str()) {
                    tracing::warn!(adapter = %self.id, "{reason}");
                }
                self.host.device_error(reason);
                self.next_open =
                    Instant::now() + REOPEN_AFTER.min(self.ctx.time_unit.saturating_mul(5));
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        let now = Instant::now();
        match cmd {
            Cmd::Config(adapter) => {
                self.host
                    .set_config(host_config(&adapter, self.ctx.time_unit));
                self.adapter = adapter;
                self.update_wanted();
            }
            Cmd::Pmt(pnr, section) => self.host.set_pmt(pnr, section),
            Cmd::Tune => self.host.retune(now),
            Cmd::Demand(demand) => {
                self.demand = demand;
                self.update_wanted();
            }
            Cmd::Programs => {
                // New inputs may have new counters: write every state again.
                self.last_states.clear();
                self.update_wanted();
            }
            Cmd::Stop => {}
        }
    }

    /// Configured `ci` programs that are demanded now.
    fn update_wanted(&mut self) {
        let configured: BTreeSet<u16> = self
            .service
            .programs_of(&self.id)
            .iter()
            .map(|p| p.pnr)
            .collect();
        let wanted = match &self.demand {
            None => BTreeSet::new(),
            Some(d) => match &d.programs {
                None => configured,
                Some(demanded) => configured.intersection(demanded).copied().collect(),
            },
        };
        self.host.set_wanted(wanted, Instant::now());
    }

    fn publish(&mut self) {
        // Only the owner writes, and it holds the lock while it does (see `Slot`).
        let slot = Arc::clone(&self.slot);
        let owner = lock(&slot.owner);
        if *owner != self.generation {
            return;
        }
        let mut status = self.host.status();
        if self.adapter.kind == AdapterType::Ci && status.state == CiState::NoModule {
            status
                .error
                .get_or_insert_with(|| "no module in the CI card".to_owned());
        }
        if self.last_status.as_ref() != Some(&status) {
            (self.ctx.status)(Some(status.clone()));
            self.last_status = Some(status.clone());
        }
        let mut states = BTreeMap::new();
        for p in &status.programs {
            let state = match p.state {
                CiProgramState::Descrambling => DescrambleState::Descrambling,
                CiProgramState::Waiting => DescrambleState::WaitingKey,
                CiProgramState::Limit => DescrambleState::CiLimit,
            };
            states.insert(p.pnr, state);
        }
        if states != self.last_states {
            for spec in self.service.programs_of(&self.id) {
                spec.stats.set_state(
                    states
                        .get(&spec.pnr)
                        .copied()
                        .unwrap_or(DescrambleState::Off),
                );
            }
            self.last_states = states;
        }
    }
}
