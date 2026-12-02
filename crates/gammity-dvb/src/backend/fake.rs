//! A scriptable fake DVB backend: no kernel, no card.
//!
//! A [`Scenario`] describes devices and, per device, the transponders that can be tuned
//! (matched on the configured frequency and polarization). Each transponder has a `.ts` file
//! that is replayed on the DVR at the pace of its PCRs, **through the PID filter plan the
//! adapter applied**: only the PIDs of the plan come out, like a real demux. The script also
//! decides when lock is acquired and lost, which signal values are reported, and when ioctls
//! start to fail or the card vanishes.
//!
//! Everything the adapter does to the device is recorded with a timestamp ([`LogEntry`]); with
//! a [`ManualClock`](crate::ManualClock) as clock and sleeper the timeline is exact and tests
//! need no real waiting.
//!
//! In the binary this backend is only reachable through `GAMMITY_DVB_BACKEND=fake:<scenario>`,
//! never through the config or the API.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use gammity_config::model::{CiTsNode, Polarization};
use gammity_ts::TsPacket;
use serde::Deserialize;

use super::{
    CaDevice, CiTsPipe, DeviceInfo, DeviceRef, FeStatus, FilterOutcome, FilterPlan, FrontendInfo,
    SecStep, SignalReading, TsReader, TsSource, Tuner, TunerBackend, device_gone_error,
};
use crate::{
    params::{DeliverySystem, TuneProps},
    time::{Clock, SystemClock},
};

const PACKET: usize = 188;
/// The bitrate assumed for a stream without PCRs and without `bitrate_bps`.
const DEFAULT_BITRATE_BPS: u64 = 8_000_000;
/// How many packets the DVR pump handles per batch.
const BATCH_PACKETS: usize = 64;

/// Why a scenario could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ScenarioError {
    /// The scenario file could not be read.
    #[error("cannot read scenario {path}: {source}")]
    Read {
        /// The file.
        path: String,
        /// The cause.
        source: io::Error,
    },
    /// The scenario is not valid JSON of the right shape.
    #[error("invalid scenario: {0}")]
    Json(#[from] serde_json::Error),
}

/// The devices of a fake backend.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// The frontends.
    #[serde(default)]
    pub devices: Vec<DeviceScript>,
    /// Fake CAMs: in the CI slot of a tuner card (`/dev/dvb/adapterN/caM`) or on an
    /// external CI card. They need a [`FakeCaFactory`] (the binary installs the one of
    /// `gammity-cas`).
    #[serde(default)]
    pub cams: Vec<CamScript>,
}

/// One fake CAM. The behaviour lives in the [`FakeCaFactory`]; this is its script.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CamScript {
    /// The adapter number N.
    pub adapter: u32,
    /// The CA device number M.
    pub device: u32,
    /// The application name the module reports.
    pub name: String,
    /// The CA system ids it reports in `ca_info`.
    pub caids: Vec<u16>,
    /// Whether the module is in the slot at the start. Default: true.
    pub present: bool,
    /// Ask the host for the date and time every this many seconds (0: once). Default: none.
    pub date_time_s: Option<u8>,
    /// Open an MMI menu after start-up. Default: false.
    pub menu: bool,
    /// Most programs the module descrambles; further ones stay scrambled. Default: no limit.
    pub max_programs: Option<usize>,
}

impl Default for CamScript {
    fn default() -> Self {
        Self {
            adapter: 0,
            device: 0,
            name: "Fake CAM".to_owned(),
            caids: vec![0x0B00],
            present: true,
            date_time_s: None,
            menu: false,
            max_programs: None,
        }
    }
}

/// What makes fake CAMs behave; implemented outside this crate (`gammity-cas`), so the
/// EN 50221 stack stays where conditional access lives.
pub trait FakeCaFactory: Send + Sync + 'static {
    /// The CA device of the CAM of `script`.
    ///
    /// # Errors
    ///
    /// When the CAM cannot be opened.
    fn open_ca(&self, script: &CamScript) -> io::Result<Box<dyn CaDevice>>;

    /// The TS device of the external CI card of `script`.
    ///
    /// # Errors
    ///
    /// When the card cannot be opened.
    fn open_ci_ts(&self, script: &CamScript) -> io::Result<CiTsPipe>;

    /// Descrambles, in place, packets that the tuner on `adapter` delivers (the CAM in the
    /// slot of a tuner card works before the demux).
    fn descramble(&self, adapter: u32, data: &mut [u8]);
}

impl Scenario {
    /// Parses scenario JSON.
    ///
    /// # Errors
    ///
    /// [`ScenarioError::Json`] for text that is not a scenario.
    pub fn from_json(text: &str) -> Result<Self, ScenarioError> {
        Ok(serde_json::from_str(text)?)
    }
}

/// One fake frontend.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DeviceScript {
    /// The adapter number.
    pub adapter: u32,
    /// The frontend number.
    pub frontend: u32,
    /// The name the "driver" reports.
    pub name: String,
    /// The delivery systems it supports. Default: all.
    pub systems: Vec<DeliverySystem>,
    /// Lowest frequency in kHz. Default: 0.
    pub frequency_min_khz: u64,
    /// Highest frequency in kHz. Default: `u32::MAX`.
    pub frequency_max_khz: u64,
    /// The sysfs path of the card, as probe reports it.
    pub device_path: Option<String>,
    /// Whether probe says the device is accessible. Default: true.
    pub accessible: bool,
    /// The reason probe gives when `accessible` is false.
    pub access_error: Option<String>,
    /// Make `open` fail.
    pub open_error: Option<OpenFault>,
    /// Another process that holds the frontend open (`comm (pid)`): `open` fails with
    /// `EBUSY` and the backend names it as a holder.
    pub held_by: Option<String>,
    /// The most PID filters the demux accepts; further PIDs of a plan are rejected.
    pub max_filters: Option<usize>,
    /// The transponders that can be tuned. Tuning anything else never locks.
    pub transponders: Vec<TransponderScript>,
    /// Simulates collisions on a Unicable cable: the first this many Unicable channel change
    /// commands are ignored by the "ODU", so the tune that follows one never locks.
    /// Default: 0.
    pub unicable_collisions: u32,
}

impl Default for DeviceScript {
    fn default() -> Self {
        Self {
            adapter: 0,
            frontend: 0,
            name: "Fake DVB tuner".to_owned(),
            systems: DeliverySystem::ALL.to_vec(),
            frequency_min_khz: 0,
            frequency_max_khz: u64::from(u32::MAX),
            device_path: None,
            accessible: true,
            access_error: None,
            open_error: None,
            held_by: None,
            max_filters: None,
            transponders: Vec::new(),
            unicable_collisions: 0,
        }
    }
}

impl DeviceScript {
    /// A device at `adapter`/`frontend` with the defaults.
    #[must_use]
    pub fn new(adapter: u32, frontend: u32) -> Self {
        Self {
            adapter,
            frontend,
            ..Self::default()
        }
    }

    /// Adds a transponder.
    #[must_use]
    pub fn with_transponder(mut self, transponder: TransponderScript) -> Self {
        self.transponders.push(transponder);
        self
    }

    /// The device reference.
    #[must_use]
    pub fn device(&self) -> DeviceRef {
        DeviceRef {
            adapter: self.adapter,
            frontend: self.frontend,
        }
    }
}

/// How a scripted `open` fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFault {
    /// `ENODEV`: the card is gone.
    Enodev,
    /// `EACCES`: no permission on the device nodes.
    Eacces,
    /// Any other I/O error.
    Io,
}

/// One tunable transponder of a fake device.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransponderScript {
    /// The frequency as configured (`tune.frequency_mhz`; satellite: the downlink).
    pub frequency_mhz: f64,
    /// Only match this polarization (satellite). Default: any.
    #[serde(default)]
    pub polarization: Option<Polarization>,
    /// The `.ts` file to replay, relative to the scenario file.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// The transport stream itself (for tests that build it in code).
    #[serde(skip)]
    pub data: Option<Arc<[u8]>>,
    /// The bitrate to pace at; default: derived from the PCRs of the stream.
    #[serde(default)]
    pub bitrate_bps: Option<u64>,
    /// Whether to start again at the end of the stream. Default: true.
    #[serde(default = "yes", rename = "loop")]
    pub looped: bool,
    /// Milliseconds after the tune until lock. Default: 0.
    #[serde(default)]
    pub lock_after_ms: u64,
    /// Never lock on this transponder.
    #[serde(default)]
    pub no_lock: bool,
    /// Windows in which lock is lost, in milliseconds after the tune.
    #[serde(default)]
    pub lock_lost: Vec<LockLoss>,
    /// The signal values to report.
    #[serde(default)]
    pub signal: Option<SignalScript>,
    /// A failure from some moment after the tune.
    #[serde(default)]
    pub fault: Option<FaultScript>,
}

fn yes() -> bool {
    true
}

impl TransponderScript {
    /// A transponder at `frequency_mhz` that locks at once and has no stream.
    #[must_use]
    pub fn new(frequency_mhz: f64) -> Self {
        Self {
            frequency_mhz,
            polarization: None,
            file: None,
            data: None,
            bitrate_bps: None,
            looped: true,
            lock_after_ms: 0,
            no_lock: false,
            lock_lost: Vec::new(),
            signal: None,
            fault: None,
        }
    }

    /// Replays this transport stream.
    #[must_use]
    pub fn with_data(mut self, data: Vec<u8>) -> Self {
        self.data = Some(data.into());
        self
    }

    /// Only match this polarization.
    #[must_use]
    pub fn with_polarization(mut self, polarization: Polarization) -> Self {
        self.polarization = Some(polarization);
        self
    }

    /// Lock after this many milliseconds.
    #[must_use]
    pub fn with_lock_after_ms(mut self, ms: u64) -> Self {
        self.lock_after_ms = ms;
        self
    }

    /// Lose lock from `at_ms` for `duration_ms` (`None`: for good).
    #[must_use]
    pub fn with_lock_lost(mut self, at_ms: u64, duration_ms: Option<u64>) -> Self {
        self.lock_lost.push(LockLoss { at_ms, duration_ms });
        self
    }

    /// Report these signal values.
    #[must_use]
    pub fn with_signal(mut self, signal: SignalScript) -> Self {
        self.signal = Some(signal);
        self
    }

    /// Fail from `at_ms` after the tune.
    #[must_use]
    pub fn with_fault(mut self, at_ms: u64, kind: FaultKind) -> Self {
        self.fault = Some(FaultScript { at_ms, kind });
        self
    }

    /// Stop at the end of the stream instead of starting again.
    #[must_use]
    pub fn once(mut self) -> Self {
        self.looped = false;
        self
    }

    fn matches(&self, props: &TuneProps) -> bool {
        let khz = (self.frequency_mhz * 1000.0).round();
        (khz - f64::from(props.transponder_khz)).abs() < 0.5
            && self
                .polarization
                .is_none_or(|p| props.polarization == Some(p))
    }
}

/// A period without lock.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockLoss {
    /// Milliseconds after the tune where lock is lost.
    pub at_ms: u64,
    /// How long it stays lost; `None`: for good.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// The signal values a transponder reports. Missing fields are reported as unknown.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalScript {
    /// Signal strength in dBm.
    #[serde(default)]
    pub signal_dbm: Option<f64>,
    /// Signal strength in percent.
    #[serde(default)]
    pub signal_pct: Option<f64>,
    /// Signal-to-noise ratio in dB (only while locked).
    #[serde(default)]
    pub snr_db: Option<f64>,
    /// Signal-to-noise ratio in percent (only while locked).
    #[serde(default)]
    pub snr_pct: Option<f64>,
    /// Bit error rate (only while locked).
    #[serde(default)]
    pub ber: Option<f64>,
    /// Uncorrected blocks (only while locked).
    #[serde(default)]
    pub unc_total: Option<u64>,
}

/// A failure that starts some time after the tune.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultScript {
    /// Milliseconds after the tune.
    pub at_ms: u64,
    /// What fails.
    pub kind: FaultKind,
}

/// The failure a [`FaultScript`] causes in status and signal reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultKind {
    /// A generic ioctl error.
    IoctlError,
    /// `ENODEV`: the card vanished.
    Enodev,
}

impl FaultKind {
    fn error(self) -> io::Error {
        match self {
            Self::IoctlError => io::Error::other("fake ioctl failure"),
            Self::Enodev => device_gone_error(),
        }
    }
}

/// What the adapter did to a fake device.
#[derive(Debug, Clone, PartialEq)]
pub enum FakeEvent {
    /// The frontend was opened.
    Open,
    /// The tuner was dropped (everything closed).
    Close,
    /// A SEC step.
    Sec(SecStep),
    /// A tune.
    Tune(TuneProps),
    /// A filter plan was requested.
    Filters(FilterPlan),
}

/// One recorded event.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    /// When, on the backend's clock.
    pub at: Duration,
    /// On which device.
    pub device: DeviceRef,
    /// What.
    pub event: FakeEvent,
}

/// Runtime overrides, for tests that need to change the world mid-run.
#[derive(Debug, Clone, Copy, Default)]
struct Control {
    gone: bool,
    lock_lost: bool,
}

struct Shared {
    scenario: Scenario,
    base_dir: PathBuf,
    clock: Arc<dyn Clock>,
    log: Mutex<Vec<LogEntry>>,
    controls: Mutex<HashMap<DeviceRef, Control>>,
    ca: Mutex<Option<Arc<dyn FakeCaFactory>>>,
    /// The frontends opened and not yet closed: like the kernel, a second open of one is
    /// refused with `EBUSY`.
    opened: Mutex<std::collections::HashSet<DeviceRef>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn record(&self, device: DeviceRef, event: FakeEvent) {
        let at = self.clock.now();
        lock(&self.log).push(LogEntry { at, device, event });
    }

    fn control(&self, device: DeviceRef) -> Control {
        lock(&self.controls)
            .get(&device)
            .copied()
            .unwrap_or_default()
    }
}

/// The fake backend. Cheap to clone; clones share their log and controls.
#[derive(Clone)]
pub struct FakeBackend {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for FakeBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeBackend")
            .field("devices", &self.shared.scenario.devices.len())
            .finish_non_exhaustive()
    }
}

impl FakeBackend {
    /// A backend on the system clock; relative `file` paths resolve against the working
    /// directory.
    #[must_use]
    pub fn new(scenario: Scenario) -> Self {
        Self::with_clock(scenario, Arc::new(SystemClock::new()))
    }

    /// A backend that reads time from `clock`.
    #[must_use]
    pub fn with_clock(scenario: Scenario, clock: Arc<dyn Clock>) -> Self {
        Self::build(scenario, PathBuf::new(), clock)
    }

    /// Loads a scenario file; relative `file` paths resolve against its directory.
    ///
    /// # Errors
    ///
    /// [`ScenarioError`] when the file cannot be read or parsed.
    pub fn from_file(path: &Path) -> Result<Self, ScenarioError> {
        let text = std::fs::read_to_string(path).map_err(|source| ScenarioError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let scenario = Scenario::from_json(&text)?;
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(Self::build(scenario, dir, Arc::new(SystemClock::new())))
    }

    fn build(scenario: Scenario, base_dir: PathBuf, clock: Arc<dyn Clock>) -> Self {
        Self {
            shared: Arc::new(Shared {
                scenario,
                base_dir,
                clock,
                log: Mutex::new(Vec::new()),
                controls: Mutex::new(HashMap::new()),
                ca: Mutex::new(None),
                opened: Mutex::new(std::collections::HashSet::new()),
            }),
        }
    }

    /// Everything done to the devices so far.
    #[must_use]
    pub fn log(&self) -> Vec<LogEntry> {
        lock(&self.shared.log).clone()
    }

    /// The SEC steps with their times.
    #[must_use]
    pub fn sec_log(&self) -> Vec<(Duration, SecStep)> {
        self.log()
            .into_iter()
            .filter_map(|e| match e.event {
                FakeEvent::Sec(step) => Some((e.at, step)),
                _ => None,
            })
            .collect()
    }

    /// The tunes so far.
    #[must_use]
    pub fn tune_log(&self) -> Vec<TuneProps> {
        self.log()
            .into_iter()
            .filter_map(|e| match e.event {
                FakeEvent::Tune(props) => Some(props),
                _ => None,
            })
            .collect()
    }

    /// The filter plans that were requested.
    #[must_use]
    pub fn filter_log(&self) -> Vec<FilterPlan> {
        self.log()
            .into_iter()
            .filter_map(|e| match e.event {
                FakeEvent::Filters(plan) => Some(plan),
                _ => None,
            })
            .collect()
    }

    /// Forgets the log.
    pub fn clear_log(&self) {
        lock(&self.shared.log).clear();
    }

    /// Makes the card vanish (or come back): every call, and `open`, fails with `ENODEV`.
    pub fn set_device_gone(&self, device: DeviceRef, gone: bool) {
        lock(&self.shared.controls).entry(device).or_default().gone = gone;
    }

    /// Forces lock to be lost (or released again), on top of the scripted windows.
    pub fn force_lock_lost(&self, device: DeviceRef, lost: bool) {
        lock(&self.shared.controls)
            .entry(device)
            .or_default()
            .lock_lost = lost;
    }

    /// Installs what makes the scripted CAMs behave.
    pub fn set_ca_factory(&self, factory: Arc<dyn FakeCaFactory>) {
        *lock(&self.shared.ca) = Some(factory);
    }

    fn cam(&self, adapter: u32, device: u32) -> io::Result<(CamScript, Arc<dyn FakeCaFactory>)> {
        let script = self
            .shared
            .scenario
            .cams
            .iter()
            .find(|c| c.adapter == adapter && c.device == device)
            .cloned()
            .ok_or_else(device_gone_error)?;
        let factory = lock(&self.shared.ca).clone().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "no fake CAM implementation")
        })?;
        Ok((script, factory))
    }

    fn script_index(&self, dev: &DeviceRef) -> Option<usize> {
        self.shared
            .scenario
            .devices
            .iter()
            .position(|d| d.device() == *dev)
    }
}

impl TunerBackend for FakeBackend {
    fn open_ca(&self, adapter: u32, device: u32) -> io::Result<Box<dyn CaDevice>> {
        let (script, factory) = self.cam(adapter, device)?;
        factory.open_ca(&script)
    }

    fn open_ci_ts(&self, adapter: u32, _node: CiTsNode, device: u32) -> io::Result<CiTsPipe> {
        let (script, factory) = self.cam(adapter, device)?;
        factory.open_ci_ts(&script)
    }

    fn probe(&self) -> Vec<DeviceInfo> {
        self.shared
            .scenario
            .devices
            .iter()
            .map(|d| DeviceInfo {
                device: d.device(),
                name: d.name.clone(),
                systems: d.systems.clone(),
                frequency_min_khz: d.frequency_min_khz,
                frequency_max_khz: d.frequency_max_khz,
                device_path: d.device_path.clone(),
                accessible: d.accessible,
                access_error: d.access_error.clone(),
            })
            .collect()
    }

    fn holders(&self) -> Vec<(DeviceRef, String)> {
        self.shared
            .scenario
            .devices
            .iter()
            .filter_map(|d| Some((d.device(), d.held_by.clone()?)))
            .collect()
    }

    fn open(&self, dev: &DeviceRef) -> io::Result<Box<dyn Tuner>> {
        let Some(script) = self.script_index(dev) else {
            return Err(device_gone_error());
        };
        let device = &self.shared.scenario.devices[script];
        match device.open_error {
            Some(OpenFault::Enodev) => return Err(device_gone_error()),
            Some(OpenFault::Eacces) => return Err(io::Error::from_raw_os_error(libc::EACCES)),
            Some(OpenFault::Io) => return Err(io::Error::other("fake open failure")),
            None => {}
        }
        if self.shared.control(*dev).gone {
            return Err(device_gone_error());
        }
        if device.held_by.is_some() || !lock(&self.shared.opened).insert(*dev) {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
        self.shared.record(*dev, FakeEvent::Open);
        let info = FrontendInfo {
            name: device.name.clone(),
            systems: device.systems.clone(),
            frequency_min_khz: device.frequency_min_khz,
            frequency_max_khz: device.frequency_max_khz,
        };
        Ok(Box::new(FakeTuner {
            core: Arc::new(TunerCore {
                shared: Arc::clone(&self.shared),
                dev: *dev,
                script,
                state: Mutex::new(TunerState {
                    tuned: None,
                    filter: FilterPlan::none(),
                    generation: 0,
                    collisions_left: device.unicable_collisions,
                    command_ignored: false,
                }),
            }),
            info,
        }))
    }
}

// -- the tuner ------------------------------------------------------------------------------

struct Tuned {
    /// Index into the device's transponders; `None` when nothing matched the tune.
    transponder: Option<usize>,
    at: Duration,
    stream: Option<Arc<TsFile>>,
}

struct TunerState {
    tuned: Option<Tuned>,
    filter: FilterPlan,
    /// Counts tunes, so the DVR pump notices a retune.
    generation: u64,
    /// Unicable commands still to be ignored (simulated collisions).
    collisions_left: u32,
    /// The last Unicable command was ignored: the next tune does not lock.
    command_ignored: bool,
}

/// Whether `bytes` is a Unicable I or II channel change command.
fn is_unicable_command(bytes: &[u8]) -> bool {
    matches!(bytes, [0xE0, 0x10, 0x5A | 0x5C, ..] | [0x70 | 0x71, ..])
}

/// What the tuner and its DVR share.
struct TunerCore {
    shared: Arc<Shared>,
    dev: DeviceRef,
    script: usize,
    state: Mutex<TunerState>,
}

impl TunerCore {
    fn device(&self) -> &DeviceScript {
        &self.shared.scenario.devices[self.script]
    }

    fn transponder(&self, tuned: &Tuned) -> Option<&TransponderScript> {
        tuned.transponder.map(|i| &self.device().transponders[i])
    }

    fn elapsed(&self, tuned: &Tuned) -> Duration {
        self.shared.clock.now().saturating_sub(tuned.at)
    }

    /// The error a call fails with now, if any (card gone, or a scripted fault).
    fn failure(&self, state: &TunerState) -> Option<io::Error> {
        if self.shared.control(self.dev).gone {
            return Some(device_gone_error());
        }
        let tuned = state.tuned.as_ref()?;
        let fault = self.transponder(tuned)?.fault?;
        (self.elapsed(tuned) >= Duration::from_millis(fault.at_ms)).then(|| fault.kind.error())
    }

    fn locked(&self, state: &TunerState) -> bool {
        let Some(tuned) = &state.tuned else {
            return false;
        };
        let Some(t) = self.transponder(tuned) else {
            return false;
        };
        if t.no_lock || self.shared.control(self.dev).lock_lost {
            return false;
        }
        let elapsed = self.elapsed(tuned);
        if elapsed < Duration::from_millis(t.lock_after_ms) {
            return false;
        }
        !t.lock_lost.iter().any(|w| {
            let start = Duration::from_millis(w.at_ms);
            elapsed >= start
                && w.duration_ms
                    .is_none_or(|d| elapsed < start + Duration::from_millis(d))
        })
    }
}

struct FakeTuner {
    core: Arc<TunerCore>,
    info: FrontendInfo,
}

impl Drop for FakeTuner {
    fn drop(&mut self) {
        lock(&self.core.shared.opened).remove(&self.core.dev);
        self.core.shared.record(self.core.dev, FakeEvent::Close);
    }
}

impl Tuner for FakeTuner {
    fn info(&self) -> &FrontendInfo {
        &self.info
    }

    fn sec(&mut self, step: &SecStep) -> io::Result<()> {
        if matches!(step, SecStep::Wait(_)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "waits belong to the sequencer, not the tuner",
            ));
        }
        if self.core.shared.control(self.core.dev).gone {
            return Err(device_gone_error());
        }
        if let SecStep::Command(cmd) = step
            && is_unicable_command(cmd.as_bytes())
        {
            let mut state = lock(&self.core.state);
            state.command_ignored = state.collisions_left > 0;
            state.collisions_left = state.collisions_left.saturating_sub(1);
        }
        self.core
            .shared
            .record(self.core.dev, FakeEvent::Sec(*step));
        Ok(())
    }

    fn tune(&mut self, props: &TuneProps) -> io::Result<()> {
        if self.core.shared.control(self.core.dev).gone {
            return Err(device_gone_error());
        }
        if !self.info.systems.contains(&props.system) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the frontend does not support {:?}", props.system),
            ));
        }
        let device = self.core.device();
        // A Unicable command the ODU did not hear leaves the user band on whatever it was.
        let ignored = std::mem::take(&mut lock(&self.core.state).command_ignored);
        let transponder = device
            .transponders
            .iter()
            .position(|t| !ignored && t.matches(props));
        let stream = match transponder {
            Some(i) => load_stream(&device.transponders[i], &self.core.shared.base_dir)?,
            None => None,
        };
        let at = self.core.shared.clock.now();
        {
            let mut state = lock(&self.core.state);
            state.tuned = Some(Tuned {
                transponder,
                at,
                stream,
            });
            state.generation += 1;
        }
        self.core
            .shared
            .record(self.core.dev, FakeEvent::Tune(props.clone()));
        Ok(())
    }

    fn status(&mut self) -> io::Result<FeStatus> {
        let state = lock(&self.core.state);
        if let Some(err) = self.core.failure(&state) {
            return Err(err);
        }
        let Some(tuned) = &state.tuned else {
            return Ok(FeStatus::default());
        };
        if self.core.locked(&state) {
            return Ok(FeStatus::locked());
        }
        // Something is on the air when the transponder exists, but nothing is locked.
        let present = self.core.transponder(tuned).is_some_and(|t| !t.no_lock);
        Ok(FeStatus {
            signal: present,
            carrier: present,
            ..FeStatus::default()
        })
    }

    fn signal(&mut self) -> io::Result<SignalReading> {
        let state = lock(&self.core.state);
        if let Some(err) = self.core.failure(&state) {
            return Err(err);
        }
        let locked = self.core.locked(&state);
        let script = state
            .tuned
            .as_ref()
            .and_then(|t| self.core.transponder(t))
            .and_then(|t| t.signal)
            .unwrap_or_default();
        Ok(SignalReading {
            signal_dbm: script.signal_dbm,
            signal_pct: script.signal_pct,
            snr_db: script.snr_db.filter(|_| locked),
            snr_pct: script.snr_pct.filter(|_| locked),
            ber: script.ber.filter(|_| locked),
            unc_total: script.unc_total.filter(|_| locked),
        })
    }

    fn apply_filters(&mut self, plan: &FilterPlan) -> io::Result<FilterOutcome> {
        if self.core.shared.control(self.core.dev).gone {
            return Err(device_gone_error());
        }
        self.core
            .shared
            .record(self.core.dev, FakeEvent::Filters(plan.clone()));
        let max = self.core.device().max_filters;
        let (accepted, rejected) = match (plan, max) {
            (FilterPlan::Pids(set), Some(max)) if set.len() > max => {
                let accepted = set.iter().copied().take(max).collect();
                let rejected = set.iter().copied().skip(max).collect();
                (FilterPlan::Pids(accepted), rejected)
            }
            _ => (plan.clone(), Vec::new()),
        };
        lock(&self.core.state).filter = accepted;
        Ok(FilterOutcome { rejected })
    }

    fn ts_reader(&mut self) -> io::Result<TsReader> {
        if self.core.shared.control(self.core.dev).gone {
            return Err(device_gone_error());
        }
        Ok(TsReader::new(FakeDvr {
            core: Arc::clone(&self.core),
            generation: 0,
            next: 0,
            loops: 0,
            origin: None,
            was_locked: false,
        }))
    }
}

// -- the replayed stream --------------------------------------------------------------------

/// A parsed transport stream: aligned packets and the bitrate to pace them at.
#[derive(Debug)]
struct TsFile {
    data: Arc<[u8]>,
    offset: usize,
    packets: usize,
    bitrate_bps: u64,
    looped: bool,
}

impl TsFile {
    fn parse(data: Arc<[u8]>, bitrate: Option<u64>, looped: bool) -> io::Result<Self> {
        let offset = find_alignment(&data).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "not a transport stream (no sync bytes)",
            )
        })?;
        let packets = (data.len() - offset) / PACKET;
        let mut file = Self {
            data,
            offset,
            packets,
            bitrate_bps: DEFAULT_BITRATE_BPS,
            looped,
        };
        file.bitrate_bps = bitrate
            .filter(|b| *b > 0)
            .or_else(|| file.bitrate_from_pcr())
            .unwrap_or(DEFAULT_BITRATE_BPS);
        Ok(file)
    }

    fn packet(&self, index: usize) -> &[u8] {
        let start = self.offset + index * PACKET;
        &self.data[start..start + PACKET]
    }

    /// The bitrate from the first and last PCR of the first PID that has them.
    fn bitrate_from_pcr(&self) -> Option<u64> {
        let mut pid = None;
        let mut first = None;
        let mut last = None;
        for index in 0..self.packets {
            let Some(packet) = TsPacket::from_slice(self.packet(index)) else {
                continue;
            };
            let Some(pcr) = packet.pcr() else { continue };
            if *pid.get_or_insert(packet.pid()) != packet.pid() {
                continue;
            }
            first.get_or_insert((index, pcr));
            last = Some((index, pcr));
        }
        let ((i0, p0), (i1, p1)) = (first?, last?);
        let ticks = p1.ticks_since(p0);
        if i1 <= i0 || ticks == 0 {
            return None;
        }
        let bits = u128::try_from(i1 - i0).ok()? * (PACKET as u128) * 8;
        u64::try_from(bits * 27_000_000 / u128::from(ticks)).ok()
    }

    /// Seconds from the start of the stream to packet `global` (counting loops).
    fn due(&self, global: u128) -> Duration {
        let bits = global * (PACKET as u128) * 8;
        let nanos = bits * 1_000_000_000 / u128::from(self.bitrate_bps);
        Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
    }
}

/// The first offset where five (or all, for a short file) packets in a row start with `0x47`.
fn find_alignment(data: &[u8]) -> Option<usize> {
    (0..PACKET.min(data.len())).find(|&offset| {
        let available = (data.len() - offset) / PACKET;
        let check = available.min(5);
        check > 0 && (0..check).all(|k| data[offset + k * PACKET] == 0x47)
    })
}

fn load_stream(t: &TransponderScript, base: &Path) -> io::Result<Option<Arc<TsFile>>> {
    let data: Arc<[u8]> = if let Some(data) = &t.data {
        Arc::clone(data)
    } else if let Some(file) = &t.file {
        let path = if file.is_absolute() {
            file.clone()
        } else {
            base.join(file)
        };
        std::fs::read(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?
            .into()
    } else {
        return Ok(None);
    };
    if data.is_empty() {
        return Ok(None);
    }
    Ok(Some(Arc::new(TsFile::parse(
        data,
        t.bitrate_bps,
        t.looped,
    )?)))
}

/// The DVR: replays the stream of the tuned transponder at its own pace, through the filter
/// plan, and only while locked.
struct FakeDvr {
    core: Arc<TunerCore>,
    /// The tune this reader is following.
    generation: u64,
    /// The next packet of the stream.
    next: usize,
    /// How many times the stream wrapped.
    loops: u128,
    /// The instant packet 0 of loop 0 was due.
    origin: Option<tokio::time::Instant>,
    was_locked: bool,
}

/// What the pump needs from the shared state, copied out so no lock is held across an await.
struct Snapshot {
    generation: u64,
    stream: Option<Arc<TsFile>>,
    filter: FilterPlan,
    locked: bool,
    failure: Option<io::Error>,
}

impl FakeDvr {
    fn snapshot(&self) -> Snapshot {
        let state = lock(&self.core.state);
        Snapshot {
            generation: state.generation,
            stream: state.tuned.as_ref().and_then(|t| t.stream.clone()),
            filter: state.filter.clone(),
            locked: self.core.locked(&state),
            failure: self
                .core
                .shared
                .control(self.core.dev)
                .gone
                .then(device_gone_error),
        }
    }
}

#[async_trait]
impl TsSource for FakeDvr {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.len() < PACKET {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the buffer must hold at least one packet",
            ));
        }
        loop {
            let snap = self.snapshot();
            if let Some(err) = snap.failure {
                return Err(err);
            }
            if snap.generation != self.generation {
                // A retune: start the new stream from its beginning.
                self.generation = snap.generation;
                self.next = 0;
                self.loops = 0;
                self.origin = None;
                self.was_locked = false;
            }
            let Some(stream) = snap.stream.filter(|_| snap.locked) else {
                self.was_locked = false;
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            };
            let global = self.loops * stream.packets as u128 + self.next as u128;
            let now = tokio::time::Instant::now();
            if !self.was_locked || self.origin.is_none() {
                // Pace on from where the stream was: no burst after a lock loss.
                self.origin = Some(now.checked_sub(stream.due(global)).unwrap_or(now));
                self.was_locked = true;
            }
            if self.next >= stream.packets {
                if !stream.looped {
                    return Ok(0);
                }
                self.next = 0;
                self.loops += 1;
                continue;
            }
            if let Some(origin) = self.origin {
                tokio::time::sleep_until(origin + stream.due(global)).await;
            }
            let end = (self.next + BATCH_PACKETS).min(stream.packets);
            let mut written = 0;
            let mut index = self.next;
            while index < end {
                let packet = stream.packet(index);
                let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
                if snap.filter.passes(pid) {
                    if written + PACKET > buf.len() {
                        break;
                    }
                    buf[written..written + PACKET].copy_from_slice(packet);
                    written += PACKET;
                }
                index += 1;
            }
            self.next = index;
            if written > 0 {
                let ca = lock(&self.core.shared.ca).clone();
                if let Some(ca) = ca {
                    ca.descramble(self.core.dev.adapter, &mut buf[..written]);
                }
                return Ok(written);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        diseqc::{run_sequence, timeline},
        params::prepare,
        testing::{TsSpec, build_ts, pids_of},
        time::ManualClock,
    };
    use gammity_config::model::Adapter;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    fn adapter(json: &str) -> Adapter {
        serde_json::from_str(json).expect("adapter json")
    }

    fn sat_adapter() -> Adapter {
        adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
                 "polarization": "v", "symbol_rate": 27500 },
                 "diseqc": { "committed": 1, "tone_burst": "a" } }"#,
        )
    }

    fn dev() -> DeviceRef {
        DeviceRef {
            adapter: 0,
            frontend: 0,
        }
    }

    fn backend_with(t: TransponderScript) -> (FakeBackend, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::new());
        let scenario = Scenario {
            cams: Vec::new(),
            devices: vec![DeviceScript::new(0, 0).with_transponder(t)],
        };
        (FakeBackend::with_clock(scenario, clock.clone()), clock)
    }

    fn open(backend: &FakeBackend) -> Box<dyn Tuner> {
        backend.open(&dev()).expect("open")
    }

    fn tune(tuner: &mut dyn Tuner, a: &Adapter) {
        tuner.tune(&prepare(a).unwrap().props).expect("tune");
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    // -- scripted behaviour ----------------------------------------------------------------

    #[test]
    fn lock_arrives_after_the_scripted_time() {
        let (backend, clock) = backend_with(
            TransponderScript::new(11778.0)
                .with_lock_after_ms(300)
                .with_signal(SignalScript {
                    signal_dbm: Some(-42.5),
                    snr_db: Some(13.2),
                    ber: Some(1.2e-7),
                    unc_total: Some(14),
                    ..SignalScript::default()
                }),
        );
        let mut tuner = open(&backend);
        // Nothing before the tune.
        assert!(!tuner.status().unwrap().lock);
        tune(tuner.as_mut(), &sat_adapter());

        let st = tuner.status().unwrap();
        assert!(st.signal && st.carrier && !st.lock);
        // Strength is known without lock; SNR, BER and UNC need lock.
        let s = tuner.signal().unwrap();
        assert_eq!(s.signal_dbm, Some(-42.5));
        assert_eq!((s.snr_db, s.ber, s.unc_total), (None, None, None));

        clock.advance(ms(299));
        assert!(!tuner.status().unwrap().lock);
        clock.advance(ms(1));
        assert_eq!(tuner.status().unwrap(), FeStatus::locked());
        let s = tuner.signal().unwrap();
        assert_eq!(s.snr_db, Some(13.2));
        assert_eq!(s.ber, Some(1.2e-7));
        assert_eq!(s.unc_total, Some(14));
        // What the script does not give stays unknown.
        assert_eq!((s.signal_pct, s.snr_pct), (None, None));
    }

    #[test]
    fn lock_is_lost_in_the_scripted_window_and_returns() {
        let (backend, clock) =
            backend_with(TransponderScript::new(11778.0).with_lock_lost(5000, Some(2000)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        clock.advance(ms(4999));
        assert!(tuner.status().unwrap().lock);
        clock.advance(ms(1));
        assert!(!tuner.status().unwrap().lock);
        clock.advance(ms(1999));
        assert!(!tuner.status().unwrap().lock);
        clock.advance(ms(1));
        assert!(tuner.status().unwrap().lock);

        // A retune restarts the script's timeline.
        clock.advance(ms(10_000));
        tune(tuner.as_mut(), &sat_adapter());
        assert!(tuner.status().unwrap().lock);
    }

    #[test]
    fn lock_lost_for_good() {
        let (backend, clock) =
            backend_with(TransponderScript::new(11778.0).with_lock_lost(1000, None));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        clock.advance(ms(1000));
        assert!(!tuner.status().unwrap().lock);
        clock.advance(ms(3_600_000));
        assert!(!tuner.status().unwrap().lock);
    }

    #[test]
    fn a_transponder_that_never_locks_and_an_unknown_one() {
        let mut t = TransponderScript::new(11778.0);
        t.no_lock = true;
        let (backend, clock) = backend_with(t);
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        clock.advance(ms(60_000));
        assert_eq!(tuner.status().unwrap(), FeStatus::default());

        // Tuning a frequency that is not scripted: empty air.
        let other = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 12012,
                 "polarization": "v", "symbol_rate": 27500 } }"#,
        );
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &other);
        assert_eq!(tuner.status().unwrap(), FeStatus::default());
    }

    #[test]
    fn transponders_match_on_frequency_and_polarization() {
        let clock = Arc::new(ManualClock::new());
        let scenario = Scenario {
            cams: Vec::new(),
            devices: vec![
                DeviceScript::new(0, 0)
                    .with_transponder(
                        TransponderScript::new(11778.0).with_polarization(Polarization::H),
                    )
                    .with_transponder(
                        TransponderScript::new(11778.0).with_polarization(Polarization::V),
                    ),
            ],
        };
        let backend = FakeBackend::with_clock(scenario, clock);
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        // The second entry (V) matched.
        assert!(tuner.status().unwrap().lock);
        let h = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
                 "polarization": "l", "symbol_rate": 27500 } }"#,
        );
        tune(tuner.as_mut(), &h);
        assert!(!tuner.status().unwrap().lock);
    }

    #[test]
    fn scripted_faults_start_after_the_tune() {
        for (kind, gone) in [(FaultKind::IoctlError, false), (FaultKind::Enodev, true)] {
            let (backend, clock) =
                backend_with(TransponderScript::new(11778.0).with_fault(2000, kind));
            let mut tuner = open(&backend);
            tune(tuner.as_mut(), &sat_adapter());
            clock.advance(ms(1999));
            assert!(tuner.status().is_ok());
            clock.advance(ms(1));
            let err = tuner.status().unwrap_err();
            assert_eq!(super::super::is_device_gone(&err), gone, "{kind:?}");
            assert!(tuner.signal().is_err());
        }
    }

    #[test]
    fn the_card_can_vanish_at_runtime() {
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        backend.set_device_gone(dev(), true);
        assert!(super::super::is_device_gone(&tuner.status().unwrap_err()));
        assert!(tuner.sec(&SecStep::Tone(true)).is_err());
        assert!(tuner.apply_filters(&FilterPlan::none()).is_err());
        assert!(super::super::is_device_gone(
            &backend.open(&dev()).err().unwrap()
        ));
        backend.set_device_gone(dev(), false);
        drop(tuner);
        assert!(backend.open(&dev()).is_ok());
    }

    #[test]
    fn a_frontend_opens_once_like_in_the_kernel() {
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0));
        let tuner = open(&backend);
        let busy = backend.open(&dev()).err().unwrap();
        assert_eq!(busy.raw_os_error(), Some(libc::EBUSY));
        drop(tuner);
        assert!(backend.open(&dev()).is_ok());
    }

    #[test]
    fn a_frontend_held_by_another_process_is_busy() {
        let mut device = DeviceScript::new(0, 0);
        device.held_by = Some("tvheadend (4242)".to_owned());
        let backend = FakeBackend::new(Scenario {
            devices: vec![device],
            ..Scenario::default()
        });
        let busy = backend.open(&dev()).err().unwrap();
        assert_eq!(busy.raw_os_error(), Some(libc::EBUSY));
        assert_eq!(
            backend.holders(),
            vec![(dev(), "tvheadend (4242)".to_owned())]
        );
    }

    #[test]
    fn lock_can_be_forced_away() {
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        assert!(tuner.status().unwrap().lock);
        backend.force_lock_lost(dev(), true);
        assert!(!tuner.status().unwrap().lock);
        backend.force_lock_lost(dev(), false);
        assert!(tuner.status().unwrap().lock);
    }

    #[test]
    fn open_failures_and_probe() {
        let clock = Arc::new(ManualClock::new());
        let mut gone = DeviceScript::new(1, 0);
        gone.open_error = Some(OpenFault::Enodev);
        let mut denied = DeviceScript::new(2, 0);
        denied.open_error = Some(OpenFault::Eacces);
        denied.accessible = false;
        denied.access_error = Some("add the service user to the video group".into());
        denied.device_path = Some("/sys/devices/fake/usb1".into());
        let mut broken = DeviceScript::new(3, 0);
        broken.open_error = Some(OpenFault::Io);
        let backend = FakeBackend::with_clock(
            Scenario {
                cams: Vec::new(),
                devices: vec![DeviceScript::new(0, 0), gone, denied, broken],
            },
            clock,
        );

        let devices = backend.probe();
        assert_eq!(devices.len(), 4);
        assert_eq!(devices[2].device.adapter, 2);
        assert!(!devices[2].accessible);
        assert_eq!(
            devices[2].device_path.as_deref(),
            Some("/sys/devices/fake/usb1")
        );
        assert!(
            devices[2]
                .access_error
                .as_deref()
                .unwrap()
                .contains("video group")
        );
        assert_eq!(devices[0].systems, DeliverySystem::ALL);

        let open = |adapter| {
            backend
                .open(&DeviceRef {
                    adapter,
                    frontend: 0,
                })
                .err()
                .map(|e| (e.kind(), super::super::is_device_gone(&e)))
        };
        assert_eq!(open(0), None);
        assert_eq!(open(1).map(|(_, gone)| gone), Some(true));
        assert_eq!(
            open(2).map(|(k, _)| k),
            Some(io::ErrorKind::PermissionDenied)
        );
        assert_eq!(open(3).map(|(_, gone)| gone), Some(false));
        // A device that is not in the scenario does not exist.
        assert_eq!(open(9).map(|(_, gone)| gone), Some(true));
    }

    #[test]
    fn tuning_an_unsupported_system_is_refused() {
        let clock = Arc::new(ManualClock::new());
        let mut device = DeviceScript::new(0, 0);
        device.systems = vec![DeliverySystem::DvbT];
        let backend = FakeBackend::with_clock(
            Scenario {
                cams: Vec::new(),
                devices: vec![device],
            },
            clock,
        );
        let mut tuner = open(&backend);
        let err = tuner
            .tune(&prepare(&sat_adapter()).unwrap().props)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn waits_are_not_a_tuner_business() {
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0));
        let mut tuner = open(&backend);
        let err = tuner.sec(&SecStep::Wait(ms(15))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    // -- Unicable ---------------------------------------------------------------------------

    fn unicable_adapter(unicable: &str) -> Adapter {
        adapter(&format!(
            r#"{{ "id": "u1", "tune": {{ "system": "dvbs2", "frequency_mhz": 10744,
                 "polarization": "h", "symbol_rate": 27500 }},
                 "lnb": {{ "unicable": {unicable} }} }}"#
        ))
    }

    #[test]
    fn unicable_timeline_is_18v_wait_command_wait_13v_then_the_user_band() {
        let (backend, clock) = backend_with(TransponderScript::new(10744.0));
        let a = unicable_adapter(
            r#"{ "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" }"#,
        );
        let prepared = prepare(&a).unwrap();
        let steps = prepared.sec_sequence(true);
        let mut tuner = open(&backend);
        run_sequence(
            tuner.as_mut(),
            &steps,
            clock.as_ref(),
            &AtomicBool::new(false),
        )
        .unwrap();
        tuner.tune(&prepared.props).unwrap();
        let command = crate::backend::DiseqcCommand::new(&[0xE0, 0x10, 0x5A, 0x08, 0xC9]).unwrap();
        assert_eq!(
            backend.sec_log(),
            [
                (ms(0), SecStep::Tone(false)),
                (ms(0), SecStep::Voltage(crate::Voltage::V18)),
                (ms(15), SecStep::Command(command)),
                (ms(65), SecStep::Voltage(crate::Voltage::V13)),
            ]
        );
        // The frontend gets the user band, tone off; the log keeps the transponder.
        let tunes = backend.tune_log();
        assert_eq!(tunes[0].frequency(), Some(1_210_000));
        assert_eq!(tunes[0].transponder_khz, 10_744_000);
        assert!(
            tuner.status().unwrap().lock,
            "the fake matches on the transponder"
        );
    }

    #[test]
    fn unicable_version_2_uses_the_jess_command() {
        let a = unicable_adapter(
            r#"{ "version": 2, "scr": 32, "frequency_mhz": 1210, "position": 64, "pin": 7 }"#,
        );
        let prepared = prepare(&a).unwrap();
        let plan = prepared.unicable.unwrap();
        // 10744 MHz H low band: IF 994, T = 894 = 0x37E; d1 = 31 << 3 | 3; d3 = 63 << 2 | 2.
        assert_eq!(plan.command_hex(), "71 FB 7E FE 07");
        assert_eq!(plan.scr, 32);
    }

    #[test]
    fn a_simulated_collision_ignores_the_command_so_the_tune_does_not_lock() {
        let clock = Arc::new(ManualClock::new());
        let mut device = DeviceScript::new(0, 0).with_transponder(TransponderScript::new(10744.0));
        device.unicable_collisions = 1;
        let backend = FakeBackend::with_clock(
            Scenario {
                cams: Vec::new(),
                devices: vec![device],
            },
            clock.clone(),
        );
        let a = unicable_adapter(
            r#"{ "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" }"#,
        );
        let prepared = prepare(&a).unwrap();
        let mut tuner = open(&backend);
        for expect_lock in [false, true] {
            let steps = prepared.sec_sequence(false);
            run_sequence(
                tuner.as_mut(),
                &steps,
                clock.as_ref(),
                &AtomicBool::new(false),
            )
            .unwrap();
            tuner.tune(&prepared.props).unwrap();
            assert_eq!(tuner.status().unwrap().lock, expect_lock);
        }
    }
    // -- the log ---------------------------------------------------------------------------

    #[test]
    fn the_log_holds_the_sec_timeline_the_tunes_and_the_filters() {
        let (backend, clock) = backend_with(TransponderScript::new(11778.0));
        let a = sat_adapter();
        let prepared = prepare(&a).unwrap();
        {
            let mut tuner = open(&backend);
            let steps = prepared.sec_sequence(true);
            let outcome = run_sequence(
                tuner.as_mut(),
                &steps,
                clock.as_ref(),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(outcome, crate::SecOutcome::Completed);
            tuner.tune(&prepared.props).unwrap();
            tuner
                .apply_filters(&FilterPlan::from_pids([0, 0x11]))
                .unwrap();

            // SEC steps with their times: the exact planned timeline of the first tune.
            assert_eq!(backend.sec_log(), timeline(&steps));
            assert_eq!(backend.tune_log(), std::slice::from_ref(&prepared.props));
            assert_eq!(backend.filter_log(), [FilterPlan::from_pids([0, 0x11])]);
        }
        // Dropping the tuner closed the frontend.
        let events: Vec<_> = backend.log().into_iter().map(|e| e.event).collect();
        assert!(matches!(events.first(), Some(FakeEvent::Open)));
        assert!(matches!(events.last(), Some(FakeEvent::Close)));
        backend.clear_log();
        assert!(backend.log().is_empty());
    }

    // -- the replayed stream -----------------------------------------------------------------

    /// Five PIDs, round-robin, 0x100 carries the PCR; 8 Mbit/s.
    fn stream(packets: usize) -> Vec<u8> {
        build_ts(&TsSpec::new(
            &[0x100, 0x101, 0x102, 0x103, 0x11],
            packets,
            8_000_000,
        ))
    }

    async fn read_n(reader: &mut TsReader, packets: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        while out.len() < packets * PACKET {
            let n = reader.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected end of stream");
            assert_eq!(n % PACKET, 0);
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_planned_pids_come_out() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(500)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        let outcome = tuner
            .apply_filters(&FilterPlan::from_pids([0x100, 0x102, 0x11]))
            .unwrap();
        assert!(outcome.is_complete());
        let mut reader = tuner.ts_reader().unwrap();

        let data = read_n(&mut reader, 60).await;
        let pids = pids_of(&data);
        assert!(
            pids.iter().all(|p| [0x100, 0x102, 0x11].contains(p)),
            "{pids:?}"
        );
        // Order preserved: the 5-PID round robin minus the filtered PIDs.
        assert_eq!(&pids[..6], [0x100, 0x102, 0x11, 0x100, 0x102, 0x11]);
        // Whole packets, in sync.
        assert!(data.as_chunks::<PACKET>().0.iter().all(|p| p[0] == 0x47));
    }

    #[tokio::test(start_paused = true)]
    async fn the_whole_ts_passes_everything() {
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0).with_data(stream(50)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let data = read_n(&mut reader, 50).await;
        assert_eq!(pids_of(&data), pids_of(&stream(50)));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_comes_out_without_a_plan() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(100)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        let mut reader = tuner.ts_reader().unwrap();
        let mut buf = vec![0u8; 4096];
        let got = tokio::time::timeout(Duration::from_secs(2), reader.read(&mut buf)).await;
        assert!(got.is_err(), "no filters, so no data");
    }

    #[tokio::test(start_paused = true)]
    async fn a_filter_change_applies_to_the_running_reader() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(2000)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner
            .apply_filters(&FilterPlan::from_pids([0x100]))
            .unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let before = pids_of(&read_n(&mut reader, 10).await);
        assert!(before.iter().all(|p| *p == 0x100));

        // Open the new filter first, then drop the old one: a PID that stays never has a gap.
        tuner
            .apply_filters(&FilterPlan::from_pids([0x100, 0x103]))
            .unwrap();
        tuner
            .apply_filters(&FilterPlan::from_pids([0x103]))
            .unwrap();
        // The read buffer of the previous batch may still hold the old PID; skip ahead.
        let _ = read_n(&mut reader, 2).await;
        let after = pids_of(&read_n(&mut reader, 20).await);
        assert!(after.iter().all(|p| *p == 0x103), "{after:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_plan_of_three_pids_gives_exactly_three_pids() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(300)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner
            .apply_filters(&FilterPlan::from_pids([0x101, 0x103, 0x11]))
            .unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for p in pids_of(&read_n(&mut reader, 90).await) {
            seen.insert(p);
        }
        assert_eq!(seen, [0x11, 0x101, 0x103].into());
    }

    #[tokio::test(start_paused = true)]
    async fn the_demux_rejects_filters_beyond_its_limit() {
        let clock = Arc::new(ManualClock::new());
        let mut device = DeviceScript::new(0, 0)
            .with_transponder(TransponderScript::new(11778.0).with_data(stream(200)));
        device.max_filters = Some(3);
        let backend = FakeBackend::with_clock(
            Scenario {
                cams: Vec::new(),
                devices: vec![device],
            },
            clock,
        );
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        let outcome = tuner
            .apply_filters(&FilterPlan::from_pids([0x11, 0x100, 0x101, 0x102, 0x103]))
            .unwrap();
        assert_eq!(outcome.rejected, [0x102, 0x103]);
        assert!(!outcome.is_complete());
        let mut reader = tuner.ts_reader().unwrap();
        let pids = pids_of(&read_n(&mut reader, 30).await);
        assert!(
            pids.iter().all(|p| [0x11, 0x100, 0x101].contains(p)),
            "{pids:?}"
        );
        // The whole TS is one filter and always fits.
        assert!(
            tuner
                .apply_filters(&FilterPlan::WholeTs)
                .unwrap()
                .is_complete()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn playback_runs_at_the_pcr_pace() {
        // 400 packets at 8 Mbit/s last 400 * 188 * 8 / 8e6 = 75.2 ms of stream time; looping
        // five times takes ~376 ms of (virtual) wall time.
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(400)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let start = tokio::time::Instant::now();
        let _ = read_n(&mut reader, 2000).await;
        let elapsed = start.elapsed();
        // The last batch is delivered when its first packet is due, so a little less than the
        // full 376 ms.
        assert!(elapsed >= Duration::from_millis(360), "{elapsed:?}");
        assert!(elapsed <= Duration::from_millis(380), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_without_looping_ends() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(30)).once());
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let data = read_n(&mut reader, 30).await;
        assert_eq!(data.len(), 30 * PACKET);
        let mut buf = vec![0u8; 4096];
        assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_retune_switches_to_the_other_stream_from_its_start() {
        let a = build_ts(&TsSpec::new(&[0x100, 0x101], 100, 8_000_000));
        let b = build_ts(&TsSpec::new(&[0x200, 0x201], 100, 8_000_000));
        let clock = Arc::new(ManualClock::new());
        let device = DeviceScript::new(0, 0)
            .with_transponder(TransponderScript::new(11778.0).with_data(a))
            .with_transponder(TransponderScript::new(12012.0).with_data(b));
        let backend = FakeBackend::with_clock(
            Scenario {
                cams: Vec::new(),
                devices: vec![device],
            },
            clock,
        );
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let first = pids_of(&read_n(&mut reader, 10).await);
        assert!(first.iter().all(|p| (0x100..=0x101).contains(p)));

        let second = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 12012,
                 "polarization": "v", "symbol_rate": 27500 } }"#,
        );
        tune(tuner.as_mut(), &second);
        // Drain what the old stream still had in flight, then it is the new one.
        let mut seen_new = false;
        for _ in 0..20 {
            let pids = pids_of(&read_n(&mut reader, 1).await);
            if pids.iter().any(|p| (0x200..=0x201).contains(p)) {
                seen_new = true;
                break;
            }
        }
        assert!(seen_new);
    }

    #[tokio::test(start_paused = true)]
    async fn no_data_while_unlocked_and_playback_resumes_without_a_burst() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(5000)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let _ = read_n(&mut reader, 20).await;

        backend.force_lock_lost(dev(), true);
        let mut buf = vec![0u8; 4096];
        let got = tokio::time::timeout(Duration::from_secs(3), reader.read(&mut buf)).await;
        assert!(got.is_err(), "no data without lock");

        backend.force_lock_lost(dev(), false);
        let resumed = tokio::time::Instant::now();
        let data = read_n(&mut reader, 200).await;
        assert!(!data.is_empty());
        // 200 packets need at least ~37 ms at 8 Mbit/s: no catch-up burst of the lost seconds.
        assert!(
            resumed.elapsed() >= Duration::from_millis(20),
            "{:?}",
            resumed.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_card_fails_the_reader() {
        let (backend, _clock) =
            backend_with(TransponderScript::new(11778.0).with_data(stream(100)));
        let mut tuner = open(&backend);
        tune(tuner.as_mut(), &sat_adapter());
        tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
        let mut reader = tuner.ts_reader().unwrap();
        let _ = read_n(&mut reader, 5).await;
        backend.set_device_gone(dev(), true);
        let mut buf = vec![0u8; 4096];
        let err = reader.read(&mut buf).await.unwrap_err();
        assert!(super::super::is_device_gone(&err));
    }

    #[tokio::test]
    async fn a_buffer_smaller_than_a_packet_is_refused() {
        let (backend, _clock) = backend_with(TransponderScript::new(11778.0).with_data(stream(10)));
        let mut tuner = open(&backend);
        let mut reader = tuner.ts_reader().unwrap();
        let mut buf = [0u8; 100];
        assert_eq!(
            reader.read(&mut buf).await.unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    // -- the stream file -------------------------------------------------------------------

    #[test]
    fn bitrate_comes_from_the_pcrs_unless_stated() {
        let data: Arc<[u8]> = stream(500).into();
        let file = TsFile::parse(Arc::clone(&data), None, true).unwrap();
        // 8 Mbit/s, give or take rounding of the PCR ticks.
        assert!(
            file.bitrate_bps.abs_diff(8_000_000) < 10_000,
            "{}",
            file.bitrate_bps
        );
        let file = TsFile::parse(Arc::clone(&data), Some(4_000_000), true).unwrap();
        assert_eq!(file.bitrate_bps, 4_000_000);
        // No PCR at all: the default.
        let mut spec = TsSpec::new(&[0x100, 0x101], 50, 8_000_000);
        spec.pcr_pid = None;
        let file = TsFile::parse(build_ts(&spec).into(), None, true).unwrap();
        assert_eq!(file.bitrate_bps, DEFAULT_BITRATE_BPS);
    }

    #[test]
    fn misaligned_and_non_ts_files_are_handled() {
        // Garbage in front of the packets is skipped.
        let mut data = vec![0u8; 37];
        data.extend(stream(20));
        let file = TsFile::parse(data.into(), None, true).unwrap();
        assert_eq!(file.offset, 37);
        assert_eq!(file.packets, 20);
        // Not a transport stream.
        let err = TsFile::parse(vec![0x11u8; 5000].into(), None, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn scenarios_parse_from_json() {
        let scenario = Scenario::from_json(
            r#"{ "devices": [{
                 "adapter": 1, "name": "Fake S2", "systems": ["dvbs", "dvbs2"],
                 "frequency_min_khz": 950000, "frequency_max_khz": 2150000,
                 "max_filters": 16,
                 "transponders": [{
                   "frequency_mhz": 11778, "polarization": "v", "file": "a.ts",
                   "lock_after_ms": 250, "loop": false,
                   "lock_lost": [{ "at_ms": 5000, "duration_ms": 1000 }, { "at_ms": 9000 }],
                   "signal": { "signal_dbm": -40.0, "snr_db": 12.5 },
                   "fault": { "at_ms": 20000, "kind": "enodev" }
                 }] }] }"#,
        )
        .unwrap();
        let d = &scenario.devices[0];
        assert_eq!((d.adapter, d.frontend), (1, 0));
        assert_eq!(d.systems, [DeliverySystem::DvbS, DeliverySystem::DvbS2]);
        assert_eq!(d.max_filters, Some(16));
        let t = &d.transponders[0];
        assert_eq!(t.polarization, Some(Polarization::V));
        assert!(!t.looped);
        assert_eq!(t.lock_lost.len(), 2);
        assert_eq!(t.lock_lost[1].duration_ms, None);
        assert_eq!(t.fault.unwrap().kind, FaultKind::Enodev);
        assert_eq!(t.signal.unwrap().snr_db, Some(12.5));
    }

    #[test]
    fn unknown_scenario_keys_are_rejected() {
        assert!(Scenario::from_json(r#"{ "devices": [], "extra": 1 }"#).is_err());
        assert!(Scenario::from_json(r#"{ "devices": [{ "adapters": 1 }] }"#).is_err());
        assert!(Scenario::from_json("not json").is_err());
    }

    #[test]
    fn the_real_clock_works_too() {
        // Smoke test of the default constructor on the system clock.
        let backend = FakeBackend::new(Scenario {
            cams: Vec::new(),
            devices: vec![
                DeviceScript::new(0, 0).with_transponder(TransponderScript::new(11778.0)),
            ],
        });
        let mut tuner = open(&backend);
        let started = Instant::now();
        tune(tuner.as_mut(), &sat_adapter());
        assert!(tuner.status().unwrap().lock);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
