//! DVB adapters in the API: [`AdapterHub`] turns what the [`AdapterManager`] knows into the
//! DTOs of the REST routes and the WebSocket topics `adapters` and `adapter:<id>`, and keeps
//! what the manager does not: five minutes of signal history per adapter and the recent
//! events (DVB-AD-3: signal values never go through the stream status; they are read from the
//! manager here).
//!
//! The hub task samples every adapter once per second and relays the manager's events with a
//! sequence number. Everything else (rows, details, services, devices) is computed on request
//! from the manager and the running config, so a REST call never waits for the task.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::ConfigStore;
use gammity_config::model::{Adapter, AdapterType, Config, Input, Polarization, Tune};
use gammity_dvb::{
    AdapterEvent, AdapterManager, AdapterServices, AdapterState, AdapterStatus, FilterMode,
    FilterPlan, ScanError, ScanMode, ScanProgress, ScanRequest, ScanState, SignalStatus,
    TransponderOrigin,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::saved_scans::SavedScanStore;

use crate::dto::{
    AdapterDetail, AdapterDevice, AdapterEs, AdapterEventInfo, AdapterFilterMode, AdapterFilters,
    AdapterHistory, AdapterRow, AdapterRunState, AdapterSample, AdapterScan, AdapterService,
    AdapterServicesInfo, AdapterSignal, AdapterStatusInfo, AdapterUser, AnnouncedTransponderInfo,
    ScanModeName, ScanOrigin, ScanRequestBody, ScanServiceInfo, ScanStateName, ScanTransponderInfo,
};

/// Samples kept per adapter: five minutes at one per second.
pub const HISTORY_SAMPLES: usize = 300;
/// Events kept per adapter.
pub const EVENT_RING: usize = 100;
/// Capacity of the event relay.
const RELAY_CAPACITY: usize = 256;
/// Seconds between samples.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
struct HubState {
    history: HashMap<String, VecDeque<AdapterSample>>,
    events: HashMap<String, VecDeque<Arc<AdapterEventInfo>>>,
    seq: u64,
}

struct Inner {
    manager: AdapterManager,
    config: ConfigStore,
    state: Mutex<HubState>,
    relay: broadcast::Sender<Arc<AdapterEventInfo>>,
}

/// See the [module documentation](self). Cheap to clone.
#[derive(Clone)]
pub struct AdapterHub {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for AdapterHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterHub").finish_non_exhaustive()
    }
}

/// Milliseconds since the Unix epoch.
fn ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn run_state(state: AdapterState) -> AdapterRunState {
    match state {
        AdapterState::Disabled => AdapterRunState::Disabled,
        AdapterState::NoDevice => AdapterRunState::NoDevice,
        AdapterState::Tuning => AdapterRunState::Tuning,
        AdapterState::Locked => AdapterRunState::Locked,
        AdapterState::NoLock => AdapterRunState::NoLock,
        AdapterState::Scanning => AdapterRunState::Scanning,
        AdapterState::Error => AdapterRunState::Error,
    }
}

fn filter_mode(mode: FilterMode) -> AdapterFilterMode {
    match mode {
        FilterMode::None => AdapterFilterMode::None,
        FilterMode::Pids => AdapterFilterMode::Pids,
        FilterMode::WholeTs => AdapterFilterMode::WholeTs,
    }
}

fn signal_info(signal: &SignalStatus) -> AdapterSignal {
    AdapterSignal {
        lock: signal.lock,
        bits: signal.bits.iter().map(|b| (*b).to_owned()).collect(),
        signal_dbm: signal.signal_dbm,
        signal_pct: signal.signal_pct,
        snr_db: signal.snr_db,
        snr_pct: signal.snr_pct,
        ber: signal.ber,
        unc: signal.unc,
        unc_total: signal.unc_total,
    }
}

/// The API form of an adapter status.
#[must_use]
pub fn status_info(status: &AdapterStatus) -> AdapterStatusInfo {
    AdapterStatusInfo {
        state: run_state(status.state),
        since_ms: ms(status.since),
        error: status.error.clone(),
        signal: status.signal.as_ref().map(signal_info),
        bitrate_bps: status.bitrate_bps,
        filter_mode: filter_mode(status.filter_mode),
        filter_count: u32::try_from(status.filter_count).unwrap_or(u32::MAX),
        subscribers: status.subscribers,
        retunes: status.retunes,
        restarts: status.restarts,
        dvr_overflows: status.dvr_overflows,
        ci: status.ci.as_ref().map(ci_info),
        unicable: status
            .unicable
            .as_ref()
            .map(|u| crate::dto::AdapterUnicable {
                version: u.version,
                scr: u.scr,
                user_band_mhz: u.user_band_mhz,
                last_command: u.last_command.clone(),
            }),
        t2mi: status.t2mi.as_ref().map(crate::convert::t2mi_info),
    }
}

fn ci_info(ci: &gammity_dvb::CiStatus) -> crate::dto::AdapterCi {
    use crate::dto::{AdapterCiProgram, CiProgramStateInfo, CiSlotState};
    use gammity_dvb::{CiProgramState, CiState};
    crate::dto::AdapterCi {
        state: match ci.state {
            CiState::NoModule => CiSlotState::NoModule,
            CiState::Resetting => CiSlotState::Resetting,
            CiState::Initialising => CiSlotState::Initialising,
            CiState::Ready => CiSlotState::Ready,
            CiState::Error => CiSlotState::Error,
        },
        error: ci.error.clone(),
        module: ci.module.clone(),
        manufacturer: ci.manufacturer.map(|m| m.0),
        manufacturer_code: ci.manufacturer.map(|m| m.1),
        caids: ci.caids.iter().map(|c| format!("{c:04X}")).collect(),
        programs: ci
            .programs
            .iter()
            .map(|p| AdapterCiProgram {
                pnr: p.pnr,
                state: match p.state {
                    CiProgramState::Waiting => CiProgramStateInfo::Waiting,
                    CiProgramState::Descrambling => CiProgramStateInfo::Descrambling,
                    CiProgramState::Limit => CiProgramStateInfo::CiLimit,
                },
            })
            .collect(),
        resets: ci.resets,
        ca_pmts: ci.ca_pmts,
        date_times: ci.date_times,
        mmi_closed: ci.mmi_closed,
    }
}

/// The status of a configured adapter the manager does not run.
fn idle_status(adapter: &Adapter) -> AdapterStatusInfo {
    let (state, error) = if adapter.enabled {
        (
            AdapterRunState::Error,
            Some("the adapter is not running".to_owned()),
        )
    } else {
        (AdapterRunState::Disabled, None)
    };
    AdapterStatusInfo {
        state,
        since_ms: 0,
        error,
        signal: None,
        bitrate_bps: 0,
        filter_mode: AdapterFilterMode::None,
        filter_count: 0,
        subscribers: 0,
        retunes: 0,
        restarts: 0,
        dvr_overflows: 0,
        ci: None,
        unicable: None,
        t2mi: None,
    }
}

/// A frequency without a pointless `.0`.
fn mhz(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        let text = format!("{value:.3}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// A short description of a tuning: `11778 V 27500` (satellite), `498 MHz` (terrestrial) or
/// `346 MHz 6875` (cable).
#[must_use]
pub fn tune_summary(tune: &Tune) -> String {
    let polarization = |p: Polarization| match p {
        Polarization::H => "H",
        Polarization::V => "V",
        Polarization::L => "L",
        Polarization::R => "R",
    };
    match tune {
        Tune::Dvbs(t) => format!(
            "{} {} {}",
            mhz(t.frequency_mhz),
            polarization(t.polarization),
            t.symbol_rate
        ),
        Tune::Dvbs2(t) => format!(
            "{} {} {}",
            mhz(t.frequency_mhz),
            polarization(t.polarization),
            t.symbol_rate
        ),
        Tune::Dvbt(t) => format!("{} MHz", mhz(t.frequency_mhz)),
        Tune::Dvbt2(t) => format!("{} MHz", mhz(t.frequency_mhz)),
        Tune::Dvbc(t) => format!("{} MHz {}", mhz(t.frequency_mhz), t.symbol_rate),
    }
}

fn row_of(adapter: &Adapter, status: Option<&AdapterStatus>) -> AdapterRow {
    AdapterRow {
        id: adapter.id.clone(),
        name: adapter.name.clone(),
        enabled: adapter.enabled,
        system: adapter.tune.as_ref().map_or("ci", Tune::system).to_owned(),
        tune: adapter.tune.as_ref().map_or_else(
            || format!("multiplex {}", adapter.multiplex.as_deref().unwrap_or("?")),
            tune_summary,
        ),
        adapter: adapter.adapter,
        frontend: adapter.frontend,
        kind: match adapter.kind {
            AdapterType::Linux => "linux",
            AdapterType::Ci => "ci",
            AdapterType::Satip => "satip",
        }
        .to_owned(),
        server: adapter
            .satip
            .as_ref()
            .map(|s| format!("{}:{}", s.host, s.port)),
        status: status.map_or_else(|| idle_status(adapter), status_info),
    }
}

fn sample_of(status: &AdapterStatus, now: SystemTime) -> AdapterSample {
    let signal = status.signal.as_ref();
    AdapterSample {
        time_ms: ms(now),
        lock: signal.is_some_and(|s| s.lock),
        snr_db: signal.and_then(|s| s.snr_db),
        snr_pct: signal.and_then(|s| s.snr_pct),
        signal_dbm: signal.and_then(|s| s.signal_dbm),
        signal_pct: signal.and_then(|s| s.signal_pct),
        ber: signal.and_then(|s| s.ber),
        unc: signal.and_then(|s| s.unc),
        bitrate_bps: status.bitrate_bps,
    }
}

fn services_info(services: &AdapterServices) -> AdapterServicesInfo {
    AdapterServicesInfo {
        transport_stream_id: services.transport_stream_id,
        original_network_id: services.original_network_id,
        services: services
            .services
            .values()
            .map(|s| AdapterService {
                pnr: s.pnr,
                pmt_pid: s.pmt_pid,
                name: s.name.clone(),
                provider: s.provider.clone(),
                service_type: s.service_type,
                scrambled: s.scrambled(),
                ca_system_ids: s.ca_system_ids().into_iter().collect(),
                pcr_pid: s
                    .pmt
                    .as_ref()
                    .map(|p| p.pcr_pid)
                    .filter(|pid| *pid < 0x1FFF),
                streams: s.pmt.as_ref().map_or_else(Vec::new, |p| {
                    p.streams
                        .iter()
                        .map(|es| AdapterEs {
                            pid: es.pid,
                            stream_type: es.stream_type,
                            kind: crate::convert::kind_of(es.kind),
                        })
                        .collect()
                }),
            })
            .collect(),
    }
}

fn u32_of(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The API form of a scan.
#[must_use]
pub fn scan_info(p: &ScanProgress) -> AdapterScan {
    AdapterScan {
        scan_id: p.id,
        adapter: p.adapter.clone(),
        mode: match p.mode {
            ScanMode::Current => ScanModeName::Current,
            ScanMode::Nit => ScanModeName::Nit,
            ScanMode::List => ScanModeName::List,
        },
        state: match p.state {
            ScanState::Running => ScanStateName::Running,
            ScanState::Completed => ScanStateName::Completed,
            ScanState::Cancelled => ScanStateName::Cancelled,
            ScanState::Failed => ScanStateName::Failed,
        },
        started_ms: ms(p.started),
        finished_ms: p.finished.map(ms),
        current: u32_of(p.current),
        total: u32_of(p.total),
        transponder: p.transponder.clone(),
        services_found: u32_of(p.services_found()),
        transponders: p
            .transponders
            .iter()
            .map(|t| ScanTransponderInfo {
                summary: tune_summary(&t.tune),
                tune: t.tune.clone(),
                origin: match t.origin {
                    TransponderOrigin::Configured => ScanOrigin::Configured,
                    TransponderOrigin::Nit => ScanOrigin::Nit,
                    TransponderOrigin::List => ScanOrigin::List,
                },
                configured: t.configured,
                locked: t.locked,
                complete: t.complete,
                error: t.error.clone(),
                signal: t.signal.as_ref().map(signal_info),
                transport_stream_id: t.transport_stream_id,
                original_network_id: t.original_network_id,
                network_id: t.network_id,
                network_name: t.network_name.clone(),
                services: t
                    .services
                    .iter()
                    .map(|s| ScanServiceInfo {
                        pnr: s.pnr,
                        pmt_pid: s.pmt_pid,
                        name: s.name.clone(),
                        provider: s.provider.clone(),
                        service_type: s.service_type,
                        scrambled: s.scrambled,
                        ca_system_ids: s.ca_system_ids.clone(),
                        lcn: s.lcn,
                        video: s.video,
                        audio: s.audio,
                    })
                    .collect(),
            })
            .collect(),
        announced: p
            .announced
            .iter()
            .map(|a| AnnouncedTransponderInfo {
                summary: tune_summary(&a.tune),
                tune: a.tune.clone(),
                original_network_id: a.original_network_id,
                transport_stream_id: a.transport_stream_id,
                network_id: a.network_id,
                network_name: a.network_name.clone(),
                actual: a.actual,
                in_use_by: a.in_use_by.clone(),
            })
            .collect(),
        error: p.error.clone(),
    }
}

/// The scan request of an API body.
#[must_use]
pub fn scan_request(body: &ScanRequestBody) -> ScanRequest {
    ScanRequest {
        mode: match body.mode {
            ScanModeName::Current => ScanMode::Current,
            ScanModeName::Nit => ScanMode::Nit,
            ScanModeName::List => ScanMode::List,
        },
        transponders: body.transponders.clone(),
        band: body.band.map(|b| gammity_dvb::Band {
            from_mhz: b.from_mhz,
            to_mhz: b.to_mhz,
            step_mhz: b.step_mhz,
        }),
        interrupt: body.interrupt,
        timeout_s: body.timeout_s,
    }
}

/// The stream inputs of `config` that read from adapter `id`.
fn users_of(config: &Config, id: &str) -> Vec<AdapterUser> {
    config
        .streams
        .iter()
        .flat_map(|s| {
            s.inputs.iter().filter_map(move |i| match i {
                Input::Dvb(d) if d.adapter == id => Some(AdapterUser {
                    stream: s.id.clone(),
                    input: d.id.clone(),
                    pnr: d.pnr,
                }),
                _ => None,
            })
        })
        .collect()
}

impl AdapterHub {
    /// A hub on `manager`; it reads the configured adapters from `config`.
    #[must_use]
    pub fn new(manager: AdapterManager, config: ConfigStore) -> Self {
        let (relay, _) = broadcast::channel(RELAY_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                manager,
                config,
                state: Mutex::new(HubState::default()),
                relay,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, HubState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The manager.
    #[must_use]
    pub fn manager(&self) -> &AdapterManager {
        &self.inner.manager
    }

    /// Starts the sampling and relay task; it ends when `cancel` fires.
    pub fn spawn(&self, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
        let hub = self.clone();
        let mut events = hub.inner.manager.events();
        let mut scans = hub.inner.manager.scan_updates();
        tokio::spawn(async move {
            // The newest scan saved per adapter, so a result is saved once.
            let mut saved: HashMap<String, u64> = HashMap::new();
            let mut tick = tokio::time::interval(SAMPLE_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => hub.sample(),
                    event = events.recv() => match event {
                        Ok(event) => hub.record_event(&event),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    scan = scans.recv() => match scan {
                        Ok(progress) => hub.keep_scan(&progress, &mut saved),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        })
    }

    /// The saved scans of this server (`<data_dir>/scans`).
    #[must_use]
    pub fn saved_scans(&self) -> SavedScanStore {
        let config = self.inner.config.config();
        SavedScanStore::new(&gammity_config::history::data_dir(
            &config,
            self.inner.config.path(),
        ))
    }

    /// Saves a scan that just ended with services (once per scan).
    fn keep_scan(&self, progress: &ScanProgress, saved: &mut HashMap<String, u64>) {
        if progress.state == ScanState::Running || progress.services_found() == 0 {
            return;
        }
        if saved.get(&progress.adapter) == Some(&progress.id) {
            return;
        }
        saved.insert(progress.adapter.clone(), progress.id);
        let scan = scan_info(progress);
        let config = self.inner.config.config();
        let (name, device) = config
            .adapters
            .iter()
            .find(|a| a.id == progress.adapter)
            .map_or((None, String::new()), |a| {
                (a.name.clone(), crate::saved_scans::device_of(a))
            });
        let store = self.saved_scans();
        let adapter = progress.adapter.clone();
        // A few hundred KB to disk: not on the task that relays events.
        tokio::task::spawn_blocking(move || match store.save(&scan, name, device) {
            Ok(meta) => tracing::info!(
                adapter = %adapter,
                scan = %meta.id,
                services = meta.services,
                "scan saved"
            ),
            Err(e) => tracing::warn!(adapter = %adapter, "cannot save the scan result: {e}"),
        });
    }

    /// Takes one sample of every running adapter; forgets the ones that are gone.
    fn sample(&self) {
        let now = SystemTime::now();
        let statuses = self.inner.manager.statuses();
        let mut state = self.state();
        state
            .history
            .retain(|id, _| statuses.iter().any(|s| &s.id == id));
        for status in &statuses {
            let ring = state.history.entry(status.id.clone()).or_default();
            if ring.len() >= HISTORY_SAMPLES {
                ring.pop_front();
            }
            ring.push_back(sample_of(status, now));
        }
        state
            .events
            .retain(|id, _| statuses.iter().any(|s| &s.id == id));
    }

    fn record_event(&self, event: &AdapterEvent) {
        let info = {
            let mut state = self.state();
            state.seq += 1;
            let info = Arc::new(AdapterEventInfo {
                seq: state.seq,
                adapter: event.adapter.clone(),
                kind: event.kind.as_str().to_owned(),
                reason: event.reason.clone(),
                time_ms: ms(event.at),
            });
            let ring = state.events.entry(event.adapter.clone()).or_default();
            if ring.len() >= EVENT_RING {
                ring.pop_front();
            }
            ring.push_back(Arc::clone(&info));
            info
        };
        // No receivers is the normal case without open dashboards.
        let _ = self.inner.relay.send(info);
    }

    /// Subscribes to the events as they happen.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<AdapterEventInfo>> {
        self.inner.relay.subscribe()
    }

    /// Every configured adapter with its status, in config order.
    #[must_use]
    pub fn rows(&self) -> Vec<AdapterRow> {
        let config = self.inner.config.config();
        let statuses = self.inner.manager.statuses();
        config
            .adapters
            .iter()
            .map(|a| row_of(a, statuses.iter().find(|s| s.id == a.id)))
            .collect()
    }

    /// One adapter row, or `None` when the config has no such adapter.
    #[must_use]
    pub fn row(&self, id: &str) -> Option<AdapterRow> {
        let config = self.inner.config.config();
        let adapter = config.adapters.iter().find(|a| a.id == id)?;
        let status = self.inner.manager.status(id).map(|rx| rx.borrow().clone());
        Some(row_of(adapter, status.as_ref()))
    }

    /// Whether the config has adapter `id`.
    #[must_use]
    pub fn exists(&self, id: &str) -> bool {
        self.inner
            .config
            .config()
            .adapters
            .iter()
            .any(|a| a.id == id)
    }

    /// Everything about one adapter. `since` limits the history and the events to what is
    /// newer than a previous message: `(time_ms of the last sample, seq of the last event)`;
    /// without it the whole rings are returned.
    #[must_use]
    pub fn detail(&self, id: &str, since: Option<(u64, u64)>) -> Option<AdapterDetail> {
        let config = self.inner.config.config();
        let adapter = config.adapters.iter().find(|a| a.id == id)?;
        let status = self.inner.manager.status(id).map(|rx| rx.borrow().clone());
        let row = row_of(adapter, status.as_ref());
        let plan = self.inner.manager.filter_plan(id);
        let filters = match plan {
            Some(FilterPlan::Pids(pids)) => AdapterFilters {
                mode: row.status.filter_mode,
                pids: pids.into_iter().collect(),
            },
            Some(FilterPlan::WholeTs) | None => AdapterFilters {
                mode: row.status.filter_mode,
                pids: Vec::new(),
            },
        };
        let services = self
            .inner
            .manager
            .services(id)
            .map(|rx| services_info(&rx.borrow()))
            .unwrap_or(AdapterServicesInfo {
                transport_stream_id: None,
                original_network_id: None,
                services: Vec::new(),
            });
        let (samples, events) = {
            let state = self.state();
            let (after_ms, after_seq) = since.unwrap_or((0, 0));
            let samples = state.history.get(id).map_or_else(Vec::new, |ring| {
                ring.iter()
                    .filter(|s| since.is_none() || s.time_ms > after_ms)
                    .cloned()
                    .collect()
            });
            let events = state.events.get(id).map_or_else(Vec::new, |ring| {
                ring.iter()
                    .filter(|e| e.seq > after_seq)
                    .map(|e| (**e).clone())
                    .collect()
            });
            (samples, events)
        };
        // The adapter config can hold key material (its default `descramble`); observers
        // read this, so it is redacted like `GET /config` (`PUT` restores the placeholders).
        let mut adapter_config = serde_json::to_value(adapter).unwrap_or_default();
        gammity_config::redact::redact(&mut adapter_config);
        Some(AdapterDetail {
            row,
            config: adapter_config,
            filters,
            services,
            streams: users_of(&config, id),
            history: AdapterHistory {
                interval_s: 1,
                full: since.is_none(),
                samples,
            },
            events,
        })
    }

    /// The services of the transponder adapter `id` is tuned to.
    #[must_use]
    pub fn services(&self, id: &str) -> Option<AdapterServicesInfo> {
        if !self.exists(id) {
            return None;
        }
        Some(
            self.inner
                .manager
                .services(id)
                .map(|rx| services_info(&rx.borrow()))
                .unwrap_or(AdapterServicesInfo {
                    transport_stream_id: None,
                    original_network_id: None,
                    services: Vec::new(),
                }),
        )
    }

    /// The frontends of this machine. Blocking (sysfs and one open per frontend): call it
    /// from `spawn_blocking`.
    #[must_use]
    pub fn devices(&self) -> Vec<AdapterDevice> {
        self.inner
            .manager
            .devices()
            .into_iter()
            .map(|d| AdapterDevice {
                adapter: d.info.device.adapter,
                frontend: d.info.device.frontend,
                name: d.info.name,
                systems: d
                    .info
                    .systems
                    .iter()
                    .filter_map(|s| serde_json::to_value(s).ok())
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
                frequency_min_khz: d.info.frequency_min_khz,
                frequency_max_khz: d.info.frequency_max_khz,
                device_path: d.info.device_path,
                accessible: d.info.accessible,
                access_error: d.info.access_error,
                used_by: d.used_by,
                also_wanted_by: d.also_wanted_by,
                device_index: d.device_index,
                card_adapters: d.card_adapters,
                held_by: d.held_by,
                last_error_ms: d.last_error.as_ref().map(|e| {
                    e.at.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |t| u64::try_from(t.as_millis()).unwrap_or(u64::MAX))
                }),
                last_error: d.last_error.map(|e| e.message),
            })
            .collect()
    }

    /// Restarts adapter `id`; false when it does not run.
    #[must_use]
    pub fn restart(&self, id: &str) -> bool {
        self.inner.manager.restart(id)
    }

    /// Starts a scan of adapter `id`; returns its id.
    ///
    /// # Errors
    ///
    /// See [`AdapterManager::start_scan`].
    pub fn start_scan(&self, id: &str, body: &ScanRequestBody) -> Result<u64, ScanError> {
        self.inner.manager.start_scan(id, scan_request(body))
    }

    /// The running scan of adapter `id`, or the result of its last one.
    #[must_use]
    pub fn scan(&self, id: &str) -> Option<AdapterScan> {
        self.inner.manager.scan(id).map(|p| scan_info(&p))
    }

    /// The running scan or the last result, as the manager keeps it.
    #[must_use]
    pub fn scan_progress(&self, id: &str) -> Option<Arc<ScanProgress>> {
        self.inner.manager.scan(id)
    }

    /// Cancels the running scan of adapter `id`; false when none runs.
    #[must_use]
    pub fn cancel_scan(&self, id: &str) -> bool {
        self.inner.manager.cancel_scan(id)
    }

    /// Every change of every scan, as it happens.
    #[must_use]
    pub fn subscribe_scans(&self) -> broadcast::Receiver<Arc<ScanProgress>> {
        self.inner.manager.scan_updates()
    }
}

// -- WebSocket -------------------------------------------------------------------------------

/// Most `adapter:<id>` topics one connection may hold.
pub const MAX_DETAIL_TOPICS: usize = 4;

/// Why a subscription to an adapter topic was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicError {
    /// The config has no such adapter.
    Unknown,
    /// The connection holds [`MAX_DETAIL_TOPICS`] already.
    TooMany,
}

/// One `adapter:<id>` subscription.
#[derive(Debug)]
struct DetailSub {
    id: String,
    /// The time of the newest sample the client has; `None` before the first detail went out.
    sent_to: Option<u64>,
}

/// The adapter topics of one WebSocket connection: what it subscribed to and what it has been
/// sent. The connection calls [`WsAdapters::tick`] once per second; events are forwarded by
/// the connection itself (see [`WsAdapters::wants`]).
#[derive(Debug, Default)]
pub struct WsAdapters {
    list: bool,
    /// The rows the client has (topic `adapters`).
    sent: HashMap<String, AdapterRow>,
    details: Vec<DetailSub>,
}

/// What a connection gives to send one message; false when its queue is full.
pub type Emit<'a> = &'a mut dyn FnMut(&crate::dto::ServerMessage) -> bool;

impl WsAdapters {
    /// Whether the connection wants the events of `adapter`.
    #[must_use]
    pub fn wants(&self, adapter: &str) -> bool {
        self.list || self.wants_detail(adapter)
    }

    /// Whether the connection holds the topic `adapter:<adapter>` (scan progress goes there).
    #[must_use]
    pub fn wants_detail(&self, adapter: &str) -> bool {
        self.details.iter().any(|d| d.id == adapter)
    }

    /// Subscribes to `adapters` and sends the snapshot.
    pub fn subscribe_list(&mut self, hub: &AdapterHub, send: Emit<'_>) {
        self.list = true;
        let rows = hub.rows();
        let snapshot = crate::dto::AdaptersSnapshot {
            adapters: rows.clone(),
        };
        if send(&crate::dto::ServerMessage::AdaptersSnapshot(snapshot)) {
            self.sent = rows.into_iter().map(|r| (r.id.clone(), r)).collect();
        } else {
            // The next tick sends every row as changed.
            self.sent.clear();
        }
    }

    /// Unsubscribes from `adapters`.
    pub fn unsubscribe_list(&mut self) {
        self.list = false;
        self.sent.clear();
    }

    /// Subscribes to `adapter:<id>` and sends the first detail (the whole history and the
    /// events so far). Subscribing again sends everything again.
    ///
    /// # Errors
    ///
    /// [`TopicError`] when the adapter does not exist or there are too many topics.
    pub fn subscribe_detail(
        &mut self,
        hub: &AdapterHub,
        id: &str,
        send: Emit<'_>,
    ) -> Result<(), TopicError> {
        if !hub.exists(id) {
            return Err(TopicError::Unknown);
        }
        let i = match self.details.iter().position(|d| d.id == id) {
            Some(i) => i,
            None if self.details.len() >= MAX_DETAIL_TOPICS => return Err(TopicError::TooMany),
            None => {
                self.details.push(DetailSub {
                    id: id.to_owned(),
                    sent_to: None,
                });
                self.details.len() - 1
            }
        };
        if let Some(sub) = self.details.get_mut(i) {
            sub.sent_to = None;
        }
        self.send_detail(hub, i, send);
        // A running scan (or the last result) right away, so a dashboard that subscribes
        // late shows it.
        if let Some(scan) = hub.scan(id) {
            send(&crate::dto::ServerMessage::AdapterScan(Box::new(scan)));
        }
        Ok(())
    }

    /// Unsubscribes from `adapter:<id>`.
    pub fn unsubscribe_detail(&mut self, id: &str) {
        self.details.retain(|d| d.id != id);
    }

    /// Sends the detail of subscription `i`; false when the adapter left the config.
    fn send_detail(&mut self, hub: &AdapterHub, i: usize, send: Emit<'_>) -> bool {
        let Some(sub) = self.details.get_mut(i) else {
            return false;
        };
        // The first message carries the backlog; later ones only the new samples and no
        // events (those arrive as `adapter.event`).
        let since = sub.sent_to.map(|t| (t, u64::MAX));
        let Some(detail) = hub.detail(&sub.id, since) else {
            return false;
        };
        let newest = detail.history.samples.last().map(|s| s.time_ms);
        // Latest wins: when the queue is full the cursor stays and the next message carries
        // the samples of both seconds.
        if send(&crate::dto::ServerMessage::AdapterDetail(Box::new(detail)))
            && let Some(sub) = self.details.get_mut(i)
        {
            sub.sent_to = newest.or(sub.sent_to).or(Some(0));
        }
        true
    }

    /// One second passed: sends the rows that changed and the details. Returns the ids of
    /// detail topics whose adapter left the config (they are dropped).
    pub fn tick(&mut self, hub: &AdapterHub, send: Emit<'_>) -> Vec<String> {
        if self.list {
            let rows = hub.rows();
            let changed: Vec<AdapterRow> = rows
                .iter()
                .filter(|r| self.sent.get(&r.id) != Some(*r))
                .cloned()
                .collect();
            let removed: Vec<String> = self
                .sent
                .keys()
                .filter(|id| !rows.iter().any(|r| &r.id == *id))
                .cloned()
                .collect();
            if !changed.is_empty() || !removed.is_empty() {
                let update = crate::dto::AdaptersUpdate {
                    changed,
                    removed: removed.clone(),
                };
                if send(&crate::dto::ServerMessage::AdaptersUpdate(update)) {
                    for id in &removed {
                        self.sent.remove(id);
                    }
                    for row in rows {
                        self.sent.insert(row.id.clone(), row);
                    }
                }
            }
        }
        let mut gone = Vec::new();
        let mut i = 0;
        while i < self.details.len() {
            if self.send_detail(hub, i, send) {
                i += 1;
            } else {
                gone.push(self.details.remove(i).id);
            }
        }
        gone
    }
}
