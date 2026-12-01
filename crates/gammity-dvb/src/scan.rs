//! Transponder scans (DVB-AD-9): the request and result model, and the pure parts of the
//! scan engine (delivery descriptors to tunings, completeness, results from the SI).
//!
//! | mode | what it does | interrupts streams |
//! |---|---|---|
//! | [`ScanMode::Current`] | no retune: waits until PAT, every PMT, SDT actual and NIT actual of the tuned transponder are complete | no |
//! | [`ScanMode::Nit`] | the configured transponder, then every transponder the NIT (actual and other) points at, one after the other | yes |
//! | [`ScanMode::List`] | the given tunings (and/or a frequency band for terrestrial and cable), one after the other | yes |
//!
//! The interrupting modes take the adapter exclusively: its state is `scanning`, the DVR pump
//! publishes nothing on the bus (the streams see no data and fall back to other inputs), and
//! afterwards (also after a cancel or a failure) the adapter tunes back to its configured
//! transponder. They run on the adapter's control thread, which owns the device; `current`
//! runs as a task beside it and touches neither the device nor the pump.
//!
//! The SI comes from the air and is hostile input: the parsers of `gammity-ts` are bounded and
//! panic-free, a scan visits at most [`MAX_TRANSPONDERS`] transponders and keeps at most
//! [`crate::si::MAX_SERVICES`] services per transponder. Results live in memory until the next
//! scan of the adapter or for [`RESULT_TTL`].

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime},
};

use gammity_config::model::{
    Annex, CableModulation, DvbcTune, Dvbs2Tune, DvbsTune, Dvbt2Tune, DvbtTune, Fec, GuardInterval,
    Hierarchy, Pilot, Polarization, Rolloff, SatModulation, TerrModulation, TransmissionMode, Tune,
};
use gammity_ts::{
    KnownDescriptor, Nit,
    delivery::{CableDelivery, SatelliteDelivery, T2Delivery, TerrestrialDelivery},
    psi::pmt::StreamKind,
};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::{si::AdapterServices, status::SignalStatus};

/// Most transponders one scan visits.
pub const MAX_TRANSPONDERS: usize = 512;
/// Default time, in seconds, to wait for the tables of one transponder.
pub const DEFAULT_TIMEOUT_S: u32 = 15;
/// Largest accepted `timeout_s`.
pub const MAX_TIMEOUT_S: u32 = 300;
/// How long a finished scan result is kept.
pub const RESULT_TTL: Duration = Duration::from_secs(3600);

/// What a scan does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScanMode {
    /// The tuned transponder only, without a retune.
    Current,
    /// The configured transponder and every transponder of its NIT.
    Nit,
    /// The given tunings.
    List,
}

impl ScanMode {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Nit => "nit",
            Self::List => "list",
        }
    }

    /// Whether the mode retunes (and so needs the adapter for itself).
    #[must_use]
    pub fn interrupts(self) -> bool {
        self != Self::Current
    }
}

/// A frequency band stepped through (terrestrial and cable), with the adapter's tuning as the
/// template for everything but the frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    /// First frequency in MHz.
    pub from_mhz: f64,
    /// Last frequency in MHz (included when a step lands on it).
    pub to_mhz: f64,
    /// Step in MHz.
    pub step_mhz: f64,
}

/// A scan request.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanRequest {
    /// The mode.
    pub mode: ScanMode,
    /// `list`: the tunings to visit.
    pub transponders: Vec<Tune>,
    /// `list`: a band to step through (after `transponders`).
    pub band: Option<Band>,
    /// Allow `nit` and `list` while streams read from the adapter.
    pub interrupt: bool,
    /// Seconds to wait for the tables of one transponder.
    pub timeout_s: u32,
}

impl ScanRequest {
    /// A request for `mode` with the defaults.
    #[must_use]
    pub fn new(mode: ScanMode) -> Self {
        Self {
            mode,
            transponders: Vec::new(),
            band: None,
            interrupt: false,
            timeout_s: DEFAULT_TIMEOUT_S,
        }
    }
}

/// Where the state of a scan is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScanState {
    /// Running.
    Running,
    /// Every transponder was visited.
    Completed,
    /// Cancelled (or the adapter stopped).
    Cancelled,
    /// Could not run (see the error).
    Failed,
}

impl ScanState {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// Why a transponder is in a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransponderOrigin {
    /// The adapter's configured transponder.
    Configured,
    /// Announced in a NIT.
    Nit,
    /// From the request.
    List,
}

impl TransponderOrigin {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Configured => "configured",
            Self::Nit => "nit",
            Self::List => "list",
        }
    }
}

/// One service found by a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanService {
    /// `program_number` / `service_id`.
    pub pnr: u16,
    /// The PMT PID.
    pub pmt_pid: u16,
    /// Service name (SDT).
    pub name: Option<String>,
    /// Provider name (SDT).
    pub provider: Option<String>,
    /// `service_type` (SDT).
    pub service_type: Option<u8>,
    /// Scrambled: `free_CA_mode` or CA descriptors in the PMT.
    pub scrambled: bool,
    /// The CA system ids of the PMT.
    pub ca_system_ids: Vec<u16>,
    /// The logical channel number (NIT), if announced.
    pub lcn: Option<u16>,
    /// Video streams in the PMT.
    pub video: u32,
    /// Audio streams in the PMT.
    pub audio: u32,
}

/// One transponder visited by a scan.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanTransponder {
    /// The tuning (the shape of `adapters[].tune`).
    pub tune: Tune,
    /// Why it was visited.
    pub origin: TransponderOrigin,
    /// Whether it is the adapter's configured transponder.
    pub configured: bool,
    /// Whether the frontend locked.
    pub locked: bool,
    /// Whether PAT, every PMT, SDT actual and NIT actual were complete in time.
    pub complete: bool,
    /// Why nothing (or not everything) was found.
    pub error: Option<String>,
    /// The signal at lock.
    pub signal: Option<SignalStatus>,
    /// `transport_stream_id`.
    pub transport_stream_id: Option<u16>,
    /// `original_network_id`.
    pub original_network_id: Option<u16>,
    /// `network_id` of the NIT actual.
    pub network_id: Option<u16>,
    /// The network name of the NIT actual.
    pub network_name: Option<String>,
    /// The services, by program number.
    pub services: Vec<ScanService>,
}

impl ScanTransponder {
    /// A transponder nothing is known about yet.
    #[must_use]
    pub fn new(tune: Tune, origin: TransponderOrigin, configured: bool) -> Self {
        Self {
            tune,
            origin,
            configured,
            locked: false,
            complete: false,
            error: None,
            signal: None,
            transport_stream_id: None,
            original_network_id: None,
            network_id: None,
            network_name: None,
            services: Vec::new(),
        }
    }

    /// Fills in what the SI of the transponder says.
    pub fn fill(&mut self, services: &AdapterServices) {
        self.transport_stream_id = services.transport_stream_id;
        self.original_network_id = services.original_network_id;
        self.network_id = services.nit.as_ref().map(|n| n.network_id);
        self.network_name = services.nit.as_ref().and_then(|n| n.network_name());
        self.complete = is_complete(services);
        self.services = services
            .services
            .values()
            .map(|s| {
                let count = |kind: StreamKind| {
                    s.pmt.as_ref().map_or(0, |p| {
                        u32::try_from(p.streams.iter().filter(|e| e.kind == kind).count())
                            .unwrap_or(u32::MAX)
                    })
                };
                ScanService {
                    pnr: s.pnr,
                    pmt_pid: s.pmt_pid,
                    name: s.name.clone(),
                    provider: s.provider.clone(),
                    service_type: s.service_type,
                    scrambled: s.scrambled(),
                    ca_system_ids: s.ca_system_ids().into_iter().collect(),
                    lcn: None,
                    video: count(StreamKind::Video),
                    audio: count(StreamKind::Audio),
                }
            })
            .collect();
    }

    /// Sets the logical channel numbers from `lcns` (`(onid, tsid, service_id)` -> LCN).
    pub fn apply_lcns(&mut self, lcns: &BTreeMap<(u16, u16, u16), u16>) {
        let (Some(onid), Some(tsid)) = (self.original_network_id, self.transport_stream_id) else {
            return;
        };
        for s in &mut self.services {
            s.lcn = lcns.get(&(onid, tsid, s.pnr)).copied();
        }
    }
}

/// A transponder a NIT announces, as listed by a `current` scan without visiting it.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnouncedTransponder {
    /// The tuning (from the delivery system descriptor).
    pub tune: Tune,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `network_id` of the NIT that announces it.
    pub network_id: u16,
    /// The network name of that NIT.
    pub network_name: Option<String>,
    /// Announced by a NIT actual (else by a NIT other).
    pub actual: bool,
    /// The id of the adapter whose configured tuning is this transponder, if any.
    pub in_use_by: Option<String>,
}

/// A scan as it runs, and its result.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanProgress {
    /// Counts the scans of the manager.
    pub id: u64,
    /// The adapter.
    pub adapter: String,
    /// The mode.
    pub mode: ScanMode,
    /// The state.
    pub state: ScanState,
    /// When it started.
    pub started: SystemTime,
    /// When it ended.
    pub finished: Option<SystemTime>,
    /// The transponder being visited, counting from 1 (`total` when done).
    pub current: usize,
    /// The transponders known so far (visited and queued).
    pub total: usize,
    /// The tuning being visited.
    pub transponder: Option<Tune>,
    /// The transponders visited, in order.
    pub transponders: Vec<ScanTransponder>,
    /// The transponders the NITs of the tuned transponder announce (`current` mode only: it
    /// does not retune, so these are listed, not visited).
    pub announced: Vec<AnnouncedTransponder>,
    /// Why the scan failed.
    pub error: Option<String>,
}

impl ScanProgress {
    /// The number of services found.
    #[must_use]
    pub fn services_found(&self) -> usize {
        self.transponders.iter().map(|t| t.services.len()).sum()
    }

    /// Whether a finished result is older than [`RESULT_TTL`].
    #[must_use]
    pub fn expired(&self, now: SystemTime) -> bool {
        self.finished
            .and_then(|f| now.duration_since(f).ok())
            .is_some_and(|age| age >= RESULT_TTL)
    }
}

/// Why a scan could not be started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    /// No such adapter is running.
    #[error("adapter {0} is not running")]
    Unknown(String),
    /// A scan of this adapter is running.
    #[error("a scan of adapter {0} is running")]
    Running(String),
    /// Streams read from the adapter and the request did not allow interrupting them.
    #[error(
        "{subscribers} subscriber(s) read from adapter {adapter}; set \"interrupt\": true to scan anyway"
    )]
    InUse {
        /// The adapter.
        adapter: String,
        /// The subscribers of its source.
        subscribers: u64,
    },
    /// The request is invalid.
    #[error("{0}")]
    Invalid(String),
}

/// A running scan, shared between the manager and whoever runs it.
#[derive(Debug, Clone)]
pub(crate) struct ScanJob {
    pub request: ScanRequest,
    pub cancel: CancellationToken,
    progress: watch::Sender<Option<Arc<ScanProgress>>>,
    updates: broadcast::Sender<Arc<ScanProgress>>,
    state: Arc<std::sync::Mutex<ScanProgress>>,
    /// `(adapter id, configured tuning)` of every adapter at the start of the scan (this one
    /// included), to mark announced transponders that are in use.
    pub peers: Arc<Vec<(String, Tune)>>,
}

impl ScanJob {
    pub fn new(
        id: u64,
        adapter: &str,
        request: ScanRequest,
        peers: Vec<(String, Tune)>,
        progress: watch::Sender<Option<Arc<ScanProgress>>>,
        updates: broadcast::Sender<Arc<ScanProgress>>,
    ) -> Self {
        let initial = ScanProgress {
            id,
            adapter: adapter.to_owned(),
            mode: request.mode,
            state: ScanState::Running,
            started: SystemTime::now(),
            finished: None,
            current: 0,
            total: 0,
            transponder: None,
            transponders: Vec::new(),
            announced: Vec::new(),
            error: None,
        };
        let job = Self {
            peers: Arc::new(peers),
            request,
            cancel: CancellationToken::new(),
            progress,
            updates,
            state: Arc::new(std::sync::Mutex::new(initial)),
        };
        job.update(|_| {});
        job
    }

    /// Changes the progress and publishes it.
    pub fn update(&self, f: impl FnOnce(&mut ScanProgress)) {
        let snapshot = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            f(&mut state);
            Arc::new(state.clone())
        };
        self.progress.send_replace(Some(Arc::clone(&snapshot)));
        // Nobody listening is the normal case without open dashboards.
        let _ = self.updates.send(snapshot);
    }

    /// Ends the scan.
    pub fn finish(&self, state: ScanState, error: Option<String>) {
        self.update(|p| {
            p.state = state;
            p.error = error;
            p.finished = Some(SystemTime::now());
            p.transponder = None;
            p.current = p.transponders.len();
            p.total = p.transponders.len();
        });
    }
}

// -- pure helpers ---------------------------------------------------------------------------

/// Whether PAT, every PMT, SDT actual and NIT actual of the transponder are complete.
#[must_use]
pub fn is_complete(services: &AdapterServices) -> bool {
    services.all_pmts_known()
        && (services.services.is_empty() || services.sdt_version.is_some())
        && services.nit.is_some()
}

/// The logical channel numbers of the NITs: `(onid, tsid, service_id)` -> LCN (tag 0x83 and
/// NorDig v2 tag 0x87, first wins).
pub fn lcn_map<'a>(nits: impl IntoIterator<Item = &'a Nit>) -> BTreeMap<(u16, u16, u16), u16> {
    let mut out = BTreeMap::new();
    for nit in nits {
        for ts in &nit.transport_streams {
            let key = |sid| (ts.original_network_id, ts.transport_stream_id, sid);
            for e in ts.logical_channels() {
                out.entry(key(e.service_id)).or_insert(e.lcn);
            }
            for d in &ts.descriptors {
                if let Ok(Some(KnownDescriptor::LogicalChannelV2(lists))) = d.known() {
                    for e in lists.iter().flat_map(|l| l.entries.iter()) {
                        out.entry(key(e.service_id)).or_insert(e.lcn);
                    }
                }
            }
        }
    }
    out
}

/// Whether two tunings are the same transponder: same kind of system, frequency within
/// 2 MHz (satellite) or 0.5 MHz, same polarization, same PLP and stream id.
#[must_use]
pub fn same_transponder(a: &Tune, b: &Tune) -> bool {
    let close = |x: f64, y: f64, tolerance: f64| (x - y).abs() < tolerance;
    match (a, b) {
        (Tune::Dvbs(_) | Tune::Dvbs2(_), Tune::Dvbs(_) | Tune::Dvbs2(_)) => {
            let stream = |t: &Tune| match t {
                Tune::Dvbs2(t) => t.stream_id,
                _ => None,
            };
            close(a.frequency_mhz(), b.frequency_mhz(), 2.0)
                && a.polarization() == b.polarization()
                && stream(a).unwrap_or(0) == stream(b).unwrap_or(0)
        }
        (Tune::Dvbt(_) | Tune::Dvbt2(_), Tune::Dvbt(_) | Tune::Dvbt2(_)) => {
            let plp = |t: &Tune| match t {
                Tune::Dvbt2(t) => t.plp_id,
                _ => None,
            };
            close(a.frequency_mhz(), b.frequency_mhz(), 0.5) && plp(a) == plp(b)
        }
        (Tune::Dvbc(_), Tune::Dvbc(_)) => close(a.frequency_mhz(), b.frequency_mhz(), 0.5),
        _ => false,
    }
}

/// The FEC of a delivery descriptor code (`FEC_inner`).
fn fec_of(code: u8) -> Fec {
    match code {
        1 => Fec::R1_2,
        2 => Fec::R2_3,
        3 => Fec::R3_4,
        4 => Fec::R5_6,
        5 => Fec::R7_8,
        6 => Fec::R8_9,
        7 => Fec::R3_5,
        8 => Fec::R4_5,
        9 => Fec::R9_10,
        _ => Fec::Auto,
    }
}

/// The tuning of a satellite delivery descriptor.
#[must_use]
pub fn satellite_tune(d: &SatelliteDelivery) -> Tune {
    let frequency_mhz = f64::from(d.frequency_10khz) / 100.0;
    let polarization = match d.polarization {
        0 => Polarization::H,
        1 => Polarization::V,
        2 => Polarization::L,
        _ => Polarization::R,
    };
    let symbol_rate = d.symbol_rate_kbd();
    let fec = fec_of(d.fec_inner);
    if d.s2 {
        Tune::Dvbs2(Dvbs2Tune {
            frequency_mhz,
            polarization,
            symbol_rate,
            fec,
            modulation: match d.modulation_type {
                1 => SatModulation::Qpsk,
                2 => SatModulation::Psk8,
                3 => SatModulation::Apsk16,
                _ => SatModulation::Auto,
            },
            rolloff: match d.roll_off {
                0 => Rolloff::R35,
                1 => Rolloff::R25,
                2 => Rolloff::R20,
                _ => Rolloff::Auto,
            },
            pilot: Pilot::Auto,
            stream_id: None,
            pls: None,
        })
    } else {
        Tune::Dvbs(DvbsTune {
            frequency_mhz,
            polarization,
            symbol_rate,
            fec: if fec.valid_for("dvbs") {
                fec
            } else {
                Fec::Auto
            },
        })
    }
}

/// The tuning of a cable delivery descriptor; `annex` comes from the adapter.
#[must_use]
pub fn cable_tune(d: &CableDelivery, annex: Annex) -> Tune {
    Tune::Dvbc(DvbcTune {
        frequency_mhz: f64::from(d.frequency_100hz) / 10_000.0,
        symbol_rate: d.symbol_rate_kbd(),
        modulation: match d.modulation {
            1 => CableModulation::Qam16,
            2 => CableModulation::Qam32,
            3 => CableModulation::Qam64,
            4 => CableModulation::Qam128,
            5 => CableModulation::Qam256,
            _ => CableModulation::Auto,
        },
        fec: Fec::Auto,
        annex,
    })
}

/// The tuning of a terrestrial delivery descriptor.
#[must_use]
pub fn terrestrial_tune(d: &TerrestrialDelivery) -> Tune {
    Tune::Dvbt(DvbtTune {
        frequency_mhz: f64::from(d.centre_frequency_10hz) / 100_000.0,
        bandwidth_mhz: match d.bandwidth {
            0 => Some(8.0),
            1 => Some(7.0),
            2 => Some(6.0),
            3 => Some(5.0),
            _ => None,
        },
        modulation: match d.constellation {
            0 => TerrModulation::Qpsk,
            1 => TerrModulation::Qam16,
            2 => TerrModulation::Qam64,
            _ => TerrModulation::Auto,
        },
        fec: match d.code_rate_hp {
            0 => Fec::R1_2,
            1 => Fec::R2_3,
            2 => Fec::R3_4,
            3 => Fec::R5_6,
            4 => Fec::R7_8,
            _ => Fec::Auto,
        },
        transmission_mode: match d.transmission_mode {
            0 => TransmissionMode::K2,
            1 => TransmissionMode::K8,
            2 => TransmissionMode::K4,
            _ => TransmissionMode::Auto,
        },
        guard_interval: match d.guard_interval {
            0 => GuardInterval::G1_32,
            1 => GuardInterval::G1_16,
            2 => GuardInterval::G1_8,
            _ => GuardInterval::G1_4,
        },
        hierarchy: match d.hierarchy & 0x03 {
            0 => Hierarchy::None,
            1 => Hierarchy::A1,
            2 => Hierarchy::A2,
            _ => Hierarchy::A4,
        },
    })
}

/// The tunings of a T2 delivery descriptor: one per cell centre frequency (none without the
/// extended part, which carries the frequencies).
#[must_use]
pub fn t2_tunes(d: &T2Delivery) -> Vec<Tune> {
    let ext = d.extended;
    d.centre_frequencies()
        .into_iter()
        .map(|f| {
            Tune::Dvbt2(Dvbt2Tune {
                frequency_mhz: f64::from(f) / 100_000.0,
                bandwidth_mhz: ext.and_then(|e| match e.bandwidth {
                    0 => Some(8.0),
                    1 => Some(7.0),
                    2 => Some(6.0),
                    3 => Some(5.0),
                    4 => Some(10.0),
                    5 => Some(1.712),
                    _ => None,
                }),
                modulation: TerrModulation::Auto,
                fec: Fec::Auto,
                transmission_mode: match ext.map(|e| e.transmission_mode) {
                    Some(0) => TransmissionMode::K2,
                    Some(1) => TransmissionMode::K8,
                    Some(2) => TransmissionMode::K4,
                    Some(3) => TransmissionMode::K1,
                    Some(4) => TransmissionMode::K16,
                    Some(5) => TransmissionMode::K32,
                    _ => TransmissionMode::Auto,
                },
                guard_interval: match ext.map(|e| e.guard_interval) {
                    Some(0) => GuardInterval::G1_32,
                    Some(1) => GuardInterval::G1_16,
                    Some(2) => GuardInterval::G1_8,
                    Some(3) => GuardInterval::G1_4,
                    Some(4) => GuardInterval::G1_128,
                    Some(5) => GuardInterval::G19_128,
                    Some(6) => GuardInterval::G19_256,
                    _ => GuardInterval::Auto,
                },
                hierarchy: Hierarchy::Auto,
                plp_id: Some(d.plp_id),
            })
        })
        .collect()
}

/// Which family of delivery systems a tuning belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Satellite,
    Terrestrial,
    Cable,
}

fn family(tune: &Tune) -> Family {
    match tune {
        Tune::Dvbs(_) | Tune::Dvbs2(_) => Family::Satellite,
        Tune::Dvbt(_) | Tune::Dvbt2(_) => Family::Terrestrial,
        Tune::Dvbc(_) => Family::Cable,
    }
}

/// One transport stream of a NIT that can be tuned.
#[derive(Debug, Clone, PartialEq)]
pub struct NitTransponder {
    /// `original_network_id`.
    pub original_network_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// The tuning.
    pub tune: Tune,
}

/// The tunings of the transport streams of `nit` that the adapter with tuning `template` can
/// receive: the same family of delivery systems, and for satellite the same orbital position
/// as `orbital` (`(tenths of a degree, east)`, when known). DVB-T2 and DVB-T on the same
/// frequency both count (T2 first).
#[must_use]
pub fn nit_transponders(
    nit: &Nit,
    template: &Tune,
    orbital: Option<(u16, bool)>,
) -> Vec<NitTransponder> {
    let wanted = family(template);
    let annex = match template {
        Tune::Dvbc(t) => t.annex,
        _ => Annex::A,
    };
    let mut out = Vec::new();
    for ts in &nit.transport_streams {
        let mut tunes = Vec::new();
        for d in &ts.descriptors {
            match d.known() {
                Ok(Some(KnownDescriptor::SatelliteDelivery(s))) => {
                    let position = (s.orbital_position_tenths, s.east);
                    if orbital.is_none_or(|o| o == position) {
                        tunes.push(satellite_tune(&s));
                    }
                }
                Ok(Some(KnownDescriptor::CableDelivery(c))) => tunes.push(cable_tune(&c, annex)),
                Ok(Some(KnownDescriptor::TerrestrialDelivery(t))) => {
                    tunes.push(terrestrial_tune(&t));
                }
                Ok(Some(KnownDescriptor::T2Delivery(t2))) => tunes.extend(t2_tunes(&t2)),
                _ => {}
            }
        }
        // T2 before T: a T2 frontend locks on both, the T2 tuning carries the PLP.
        tunes.sort_by_key(|t| u8::from(!matches!(t, Tune::Dvbt2(_))));
        for tune in tunes {
            if family(&tune) == wanted && tune.frequency_mhz() > 0.0 {
                out.push(NitTransponder {
                    original_network_id: ts.original_network_id,
                    transport_stream_id: ts.transport_stream_id,
                    tune,
                });
            }
        }
    }
    out
}

/// The transponders the given NITs (actual first, then other) announce and an adapter with
/// tuning `template` can receive (see [`nit_transponders`]), each `(onid, tsid)` once per
/// network. `peers` marks the ones that equal some adapter's configured tuning.
#[must_use]
pub fn announced_transponders<'a>(
    nits: impl IntoIterator<Item = &'a Nit>,
    template: &Tune,
    orbital: Option<(u16, bool)>,
    peers: &[(String, Tune)],
) -> Vec<AnnouncedTransponder> {
    let mut out: Vec<AnnouncedTransponder> = Vec::new();
    for nit in nits {
        let name = nit.network_name();
        for t in nit_transponders(nit, template, orbital) {
            let duplicate = out.iter().any(|o| {
                o.network_id == nit.network_id
                    && o.original_network_id == t.original_network_id
                    && o.transport_stream_id == t.transport_stream_id
                    && same_transponder(&o.tune, &t.tune)
            });
            if duplicate {
                continue;
            }
            let in_use_by = peers
                .iter()
                .find(|(_, tune)| same_transponder(tune, &t.tune))
                .map(|(id, _)| id.clone());
            out.push(AnnouncedTransponder {
                tune: t.tune,
                original_network_id: t.original_network_id,
                transport_stream_id: t.transport_stream_id,
                network_id: nit.network_id,
                network_name: name.clone(),
                actual: nit.actual,
                in_use_by,
            });
        }
    }
    out
}

/// The orbital position of the transport stream `(onid, tsid)` in `nit`, if it is a
/// satellite one.
#[must_use]
pub fn orbital_position(nit: &Nit, onid: u16, tsid: u16) -> Option<(u16, bool)> {
    nit.transport_streams
        .iter()
        .filter(|ts| ts.original_network_id == onid && ts.transport_stream_id == tsid)
        .flat_map(|ts| ts.descriptors.iter())
        .find_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::SatelliteDelivery(s))) => {
                Some((s.orbital_position_tenths, s.east))
            }
            _ => None,
        })
}

/// The tunings of a band (terrestrial or cable), with `template` for everything but the
/// frequency.
///
/// # Errors
///
/// A readable reason for a satellite template, a bad band, or more than
/// [`MAX_TRANSPONDERS`] steps.
pub fn band_tunes(template: &Tune, band: &Band) -> Result<Vec<Tune>, String> {
    if template.is_satellite() {
        return Err("a band scan is only possible for terrestrial and cable adapters".to_owned());
    }
    let Band {
        from_mhz,
        to_mhz,
        step_mhz,
    } = *band;
    if !(from_mhz.is_finite() && to_mhz.is_finite() && step_mhz.is_finite())
        || from_mhz <= 0.0
        || to_mhz < from_mhz
        || step_mhz <= 0.0
    {
        return Err("band: from_mhz <= to_mhz and step_mhz > 0 are required".to_owned());
    }
    let steps = ((to_mhz - from_mhz) / step_mhz + 1e-6).floor() + 1.0;
    if steps > MAX_TRANSPONDERS as f64 {
        return Err(format!(
            "band: {steps} steps, at most {MAX_TRANSPONDERS} transponders per scan"
        ));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let steps = steps as usize;
    Ok((0..steps)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let f = from_mhz + step_mhz * i as f64;
            // Keep three decimals: kHz.
            let f = (f * 1000.0).round() / 1000.0;
            with_frequency(template, f)
        })
        .collect())
}

/// `tune` with another frequency.
#[must_use]
pub fn with_frequency(tune: &Tune, frequency_mhz: f64) -> Tune {
    let mut t = tune.clone();
    match &mut t {
        Tune::Dvbs(x) => x.frequency_mhz = frequency_mhz,
        Tune::Dvbs2(x) => x.frequency_mhz = frequency_mhz,
        Tune::Dvbt(x) => x.frequency_mhz = frequency_mhz,
        Tune::Dvbt2(x) => x.frequency_mhz = frequency_mhz,
        Tune::Dvbc(x) => x.frequency_mhz = frequency_mhz,
    }
    t
}

/// The transponder queue of an interrupting scan: what was visited or is queued, without
/// repeats, capped at [`MAX_TRANSPONDERS`].
#[derive(Debug, Default)]
pub(crate) struct Queue {
    pending: std::collections::VecDeque<(Tune, TransponderOrigin)>,
    known: Vec<Tune>,
    /// `(onid, tsid)` of transport streams already queued from a NIT.
    streams: BTreeSet<(u16, u16)>,
}

impl Queue {
    /// Queues `tune` unless it is known or the cap is reached; returns whether it was queued.
    pub fn push(&mut self, tune: Tune, origin: TransponderOrigin) -> bool {
        if self.known.len() >= MAX_TRANSPONDERS
            || self.known.iter().any(|k| same_transponder(k, &tune))
        {
            return false;
        }
        self.known.push(tune.clone());
        self.pending.push_back((tune, origin));
        true
    }

    /// Queues the transport streams of a NIT (each `(onid, tsid)` once).
    pub fn push_nit(&mut self, found: Vec<NitTransponder>) {
        let mut queued = BTreeSet::new();
        for t in found {
            let key = (t.original_network_id, t.transport_stream_id);
            if self.streams.contains(&key) {
                continue;
            }
            if self.push(t.tune, TransponderOrigin::Nit) {
                queued.insert(key);
            }
        }
        self.streams.extend(queued);
    }

    /// Marks a transport stream as known (the one just scanned).
    pub fn seen_stream(&mut self, onid: u16, tsid: u16) {
        self.streams.insert((onid, tsid));
    }

    pub fn pop(&mut self) -> Option<(Tune, TransponderOrigin)> {
        self.pending.pop_front()
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use gammity_ts::{
        Descriptor, NitTransportStream,
        delivery::{T2Extended, cable_modulation, fec},
        descriptor::{LcnEntry, LcnLayout, lcn_descriptors},
    };

    use super::*;

    fn nit(streams: Vec<NitTransportStream>) -> Nit {
        Nit {
            actual: true,
            network_id: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            network_descriptors: Vec::new(),
            transport_streams: streams,
        }
    }

    fn ts(tsid: u16, descriptors: Vec<Descriptor>) -> NitTransportStream {
        NitTransportStream {
            transport_stream_id: tsid,
            original_network_id: 1,
            descriptors,
        }
    }

    #[allow(clippy::needless_pass_by_value)]
    fn d(k: KnownDescriptor) -> Descriptor {
        k.to_descriptor().unwrap()
    }

    fn sat(freq_10khz: u32, pol: u8, position: u16, s2: bool) -> SatelliteDelivery {
        SatelliteDelivery {
            frequency_10khz: freq_10khz,
            orbital_position_tenths: position,
            east: true,
            polarization: pol,
            roll_off: 0,
            s2,
            modulation_type: 2,
            symbol_rate_100sps: 275_000,
            fec_inner: fec::R3_4,
        }
    }

    #[test]
    fn delivery_descriptors_become_tunings() {
        // The satellite descriptor from EN 300 468 (11.72725 GHz H, 27.5 MSym/s 3/4, S2).
        let bytes = [
            0x01, 0x17, 0x27, 0x25, 0x01, 0x92, 0x85, 0x02, 0x75, 0x00, 0x03,
        ];
        let s = SatelliteDelivery::parse(&bytes).unwrap();
        let Tune::Dvbs2(t) = satellite_tune(&s) else {
            panic!("dvbs2 expected");
        };
        assert!((t.frequency_mhz - 11_727.25).abs() < 1e-9);
        assert_eq!(t.polarization, Polarization::H);
        assert_eq!(t.symbol_rate, 27_500);
        assert_eq!(t.fec, Fec::R3_4);
        assert_eq!(t.modulation, SatModulation::Qpsk);
        assert_eq!(t.rolloff, Rolloff::R35);

        // DVB-S with an S2-only FEC falls back to auto.
        let mut s1 = sat(1_177_800, 1, 192, false);
        s1.fec_inner = fec::R8_9;
        let Tune::Dvbs(t) = satellite_tune(&s1) else {
            panic!("dvbs expected");
        };
        assert!((t.frequency_mhz - 11_778.0).abs() < 1e-9);
        assert_eq!(t.polarization, Polarization::V);
        assert_eq!(t.fec, Fec::Auto);

        // Cable: 378 MHz, 6900 kSym/s, 256-QAM.
        let c = CableDelivery::parse(&[
            0x03, 0x78, 0x00, 0x00, 0xFF, 0xF2, 0x05, 0x00, 0x69, 0x00, 0x00,
        ])
        .unwrap();
        let Tune::Dvbc(t) = cable_tune(&c, Annex::A) else {
            panic!("dvbc expected");
        };
        assert!((t.frequency_mhz - 378.0).abs() < 1e-9);
        assert_eq!(t.symbol_rate, 6900);
        assert_eq!(t.modulation, CableModulation::Qam256);
        let c2 = CableDelivery::new(346_000, 6875, cable_modulation::QAM64, 0).unwrap();
        let Tune::Dvbc(t) = cable_tune(&c2, Annex::C) else {
            panic!("dvbc expected");
        };
        assert!((t.frequency_mhz - 346.0).abs() < 1e-9);
        assert_eq!(t.symbol_rate, 6875);
        assert_eq!((t.modulation, t.annex), (CableModulation::Qam64, Annex::C));

        // Terrestrial: 474 MHz, 8 MHz, 64-QAM, 2/3, 1/8, 8k.
        let te = TerrestrialDelivery {
            centre_frequency_10hz: 47_400_000,
            bandwidth: 0,
            high_priority: true,
            no_time_slicing: true,
            no_mpe_fec: true,
            constellation: 2,
            hierarchy: 0,
            code_rate_hp: 1,
            code_rate_lp: 0,
            guard_interval: 2,
            transmission_mode: 1,
            other_frequency: false,
        };
        let Tune::Dvbt(t) = terrestrial_tune(&te) else {
            panic!("dvbt expected");
        };
        assert!((t.frequency_mhz - 474.0).abs() < 1e-9);
        assert_eq!(t.bandwidth_mhz, Some(8.0));
        assert_eq!(t.modulation, TerrModulation::Qam64);
        assert_eq!(t.fec, Fec::R2_3);
        assert_eq!(t.guard_interval, GuardInterval::G1_8);
        assert_eq!(t.transmission_mode, TransmissionMode::K8);
        assert_eq!(t.hierarchy, Hierarchy::None);

        // T2: one tuning per cell frequency, with the PLP.
        let mut cells = vec![0, 1];
        cells.extend(49_800_000u32.to_be_bytes());
        cells.push(0);
        let t2 = T2Delivery {
            plp_id: 3,
            t2_system_id: 1,
            extended: Some(T2Extended {
                siso_miso: 0,
                bandwidth: 0,
                guard_interval: 5,
                transmission_mode: 5,
                other_frequency: false,
                tfs: false,
            }),
            cells,
        };
        let tunes = t2_tunes(&t2);
        assert_eq!(tunes.len(), 1);
        let Tune::Dvbt2(t) = &tunes[0] else {
            panic!("dvbt2 expected");
        };
        assert!((t.frequency_mhz - 498.0).abs() < 1e-9);
        assert_eq!(t.plp_id, Some(3));
        assert_eq!(t.transmission_mode, TransmissionMode::K32);
        assert_eq!(t.guard_interval, GuardInterval::G19_128);
        assert!(
            t2_tunes(&T2Delivery {
                extended: None,
                cells: Vec::new(),
                ..t2
            })
            .is_empty()
        );
    }

    #[test]
    fn nit_transponders_follow_the_family_and_orbital_position() {
        let n = nit(vec![
            ts(
                1,
                vec![d(KnownDescriptor::SatelliteDelivery(sat(
                    1_177_800, 1, 192, true,
                )))],
            ),
            ts(
                2,
                vec![d(KnownDescriptor::SatelliteDelivery(sat(
                    1_074_400, 0, 192, false,
                )))],
            ),
            // Another orbital position.
            ts(
                3,
                vec![d(KnownDescriptor::SatelliteDelivery(sat(
                    1_200_000, 0, 130, true,
                )))],
            ),
            // Cable on a satellite adapter.
            ts(
                4,
                vec![d(KnownDescriptor::CableDelivery(
                    CableDelivery::new(346_000, 6875, cable_modulation::QAM64, 0).unwrap(),
                ))],
            ),
        ]);
        let template = satellite_tune(&sat(1_177_800, 1, 192, true));
        assert_eq!(orbital_position(&n, 1, 1), Some((192, true)));
        let found = nit_transponders(&n, &template, Some((192, true)));
        assert_eq!(
            found
                .iter()
                .map(|t| t.transport_stream_id)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(nit_transponders(&n, &template, None).len(), 3);
        let cable = cable_tune(
            &CableDelivery::new(300_000, 6900, cable_modulation::QAM256, 0).unwrap(),
            Annex::A,
        );
        assert_eq!(nit_transponders(&n, &cable, None).len(), 1);
    }

    #[test]
    fn logical_channel_numbers_come_from_the_nit() {
        let mut descriptors = lcn_descriptors(
            LcnLayout::Eacem,
            &[
                LcnEntry {
                    service_id: 101,
                    visible: true,
                    lcn: 1,
                },
                LcnEntry {
                    service_id: 102,
                    visible: true,
                    lcn: 22,
                },
            ],
        )
        .unwrap();
        descriptors.extend(
            lcn_descriptors(
                LcnLayout::NordigV1,
                &[LcnEntry {
                    service_id: 201,
                    visible: false,
                    lcn: 1000,
                }],
            )
            .unwrap(),
        );
        let n = nit(vec![ts(7, descriptors)]);
        let map = lcn_map([&n]);
        assert_eq!(map.get(&(1, 7, 101)), Some(&1));
        assert_eq!(map.get(&(1, 7, 102)), Some(&22));
        assert_eq!(map.get(&(1, 7, 201)), Some(&1000));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn same_transponder_and_the_queue() {
        let a = satellite_tune(&sat(1_177_800, 1, 192, true));
        let b = satellite_tune(&sat(1_177_900, 1, 192, false));
        let c = satellite_tune(&sat(1_177_800, 0, 192, true));
        assert!(same_transponder(&a, &b), "1 MHz apart, S vs S2");
        assert!(!same_transponder(&a, &c), "other polarization");
        let t = Tune::Dvbt(DvbtTune {
            frequency_mhz: 474.0,
            bandwidth_mhz: None,
            modulation: TerrModulation::Auto,
            fec: Fec::Auto,
            transmission_mode: TransmissionMode::Auto,
            guard_interval: GuardInterval::Auto,
            hierarchy: Hierarchy::Auto,
        });
        assert!(!same_transponder(&a, &t));
        assert!(!same_transponder(&t, &with_frequency(&t, 482.0)));

        let mut q = Queue::default();
        assert!(q.push(a, TransponderOrigin::Configured));
        assert!(!q.push(b, TransponderOrigin::Nit));
        assert!(q.push(c, TransponderOrigin::Nit));
        assert_eq!(q.len(), 2);
        for i in 0..1000 {
            q.push(
                with_frequency(&t, 100.0 + f64::from(i)),
                TransponderOrigin::List,
            );
        }
        assert_eq!(q.len(), MAX_TRANSPONDERS);
    }

    #[test]
    fn bands_step_through_the_frequencies() {
        let t = Tune::Dvbc(DvbcTune {
            frequency_mhz: 346.0,
            symbol_rate: 6900,
            modulation: CableModulation::Qam256,
            fec: Fec::Auto,
            annex: Annex::A,
        });
        let tunes = band_tunes(
            &t,
            &Band {
                from_mhz: 306.0,
                to_mhz: 330.0,
                step_mhz: 8.0,
            },
        )
        .unwrap();
        let freqs: Vec<f64> = tunes.iter().map(Tune::frequency_mhz).collect();
        assert_eq!(freqs, [306.0, 314.0, 322.0, 330.0]);
        assert!(matches!(&tunes[0], Tune::Dvbc(c) if c.symbol_rate == 6900));
        let bad = |from_mhz, to_mhz, step_mhz| {
            band_tunes(
                &t,
                &Band {
                    from_mhz,
                    to_mhz,
                    step_mhz,
                },
            )
            .is_err()
        };
        assert!(bad(330.0, 306.0, 8.0));
        assert!(bad(306.0, 330.0, 0.0));
        assert!(bad(1.0, 100_000.0, 1.0), "too many steps");
        assert!(
            band_tunes(
                &satellite_tune(&sat(1_177_800, 1, 192, true)),
                &Band {
                    from_mhz: 1.0,
                    to_mhz: 2.0,
                    step_mhz: 1.0
                }
            )
            .is_err()
        );
    }

    /// Random bytes as delivery descriptors and NIT loops never panic (a light stand-in for
    /// a fuzz target, deterministic so it runs in every test pass).
    #[test]
    fn hostile_descriptors_do_not_panic() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let template = Tune::Dvbt(DvbtTune {
            frequency_mhz: 474.0,
            bandwidth_mhz: None,
            modulation: TerrModulation::Auto,
            fec: Fec::Auto,
            transmission_mode: TransmissionMode::Auto,
            guard_interval: GuardInterval::Auto,
            hierarchy: Hierarchy::Auto,
        });
        for _ in 0..20_000 {
            let len = usize::try_from(next() % 40).unwrap();
            let data: Vec<u8> = (0..len).map(|_| (next() & 0xFF) as u8).collect();
            let tag = [0x43u8, 0x44, 0x5A, 0x7F, 0x83, 0x87][usize::try_from(next() % 6).unwrap()];
            if let Ok(desc) = Descriptor::new(tag, data) {
                let n = nit(vec![ts(1, vec![desc])]);
                let _ = nit_transponders(&n, &template, None);
                let _ = lcn_map([&n]);
            }
        }
    }
    #[test]
    fn announced_transponders_mark_the_ones_in_use() {
        let c = |f: u32, rate: u32| {
            d(KnownDescriptor::CableDelivery(
                CableDelivery::new(f * 1000, rate, cable_modulation::QAM256, 0).unwrap(),
            ))
        };
        let mut actual = nit(vec![
            ts(1, vec![c(346, 6875)]),
            // The same transport stream twice (two sections): once.
            ts(1, vec![c(346, 6875)]),
            ts(2, vec![c(354, 6875)]),
        ]);
        actual.network_id = 7;
        let mut other = nit(vec![ts(3, vec![c(362, 6900)])]);
        other.actual = false;
        other.network_id = 8;
        // A satellite descriptor is not receivable by a cable adapter.
        other.transport_streams.push(ts(
            4,
            vec![d(KnownDescriptor::SatelliteDelivery(sat(
                1_177_800, 1, 192, false,
            )))],
        ));

        let template: Tune = serde_json::from_value(
            serde_json::json!({ "system": "dvbc", "frequency_mhz": 346.0, "symbol_rate": 6875 }),
        )
        .unwrap();
        let peers = vec![
            ("tuner-a".to_owned(), template.clone()),
            ("tuner-b".to_owned(), with_frequency(&template, 354.0)),
        ];
        let found = announced_transponders([&actual, &other], &template, None, &peers);
        let view: Vec<_> = found
            .iter()
            .map(|a| {
                (
                    a.transport_stream_id,
                    a.network_id,
                    a.actual,
                    a.in_use_by.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            view,
            [
                (1, 7, true, Some("tuner-a")),
                (2, 7, true, Some("tuner-b")),
                (3, 8, false, None),
            ]
        );
        let Tune::Dvbc(third) = &found[2].tune else {
            panic!("dvbc expected");
        };
        assert_eq!(
            (third.symbol_rate, third.modulation),
            (6900, CableModulation::Qam256)
        );
    }
}
