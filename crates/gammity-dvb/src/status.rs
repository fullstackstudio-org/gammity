//! What the outside world sees of an adapter: [`AdapterStatus`] (a `watch` per adapter,
//! DVB-AD-3: signal values never go through `SourceStatus`) and [`AdapterEvent`]s (a
//! broadcast of the manager).

use std::time::SystemTime;

use crate::backend::{FeStatus, FilterPlan, SignalReading};
pub use crate::tune::AdapterState;

/// The signal of a frontend at the last reading.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SignalStatus {
    /// `FE_HAS_LOCK`.
    pub lock: bool,
    /// The names of the set status bits.
    pub bits: Vec<&'static str>,
    /// Signal strength in dBm, if the driver reports it so.
    pub signal_dbm: Option<f64>,
    /// Signal strength in percent, if the driver reports it so.
    pub signal_pct: Option<f64>,
    /// SNR in dB.
    pub snr_db: Option<f64>,
    /// SNR in percent.
    pub snr_pct: Option<f64>,
    /// Bit error rate over the last interval.
    pub ber: Option<f64>,
    /// Uncorrected blocks in the last interval.
    pub unc: Option<u64>,
    /// Uncorrected blocks since the adapter started (over retunes).
    pub unc_total: Option<u64>,
}

impl SignalStatus {
    /// The status bits without values (while tuning).
    #[must_use]
    pub fn from_status(status: FeStatus) -> Self {
        Self {
            lock: status.lock,
            bits: status.bits(),
            ..Self::default()
        }
    }

    /// The status bits with a reading.
    #[must_use]
    pub fn from_reading(
        status: FeStatus,
        reading: &SignalReading,
        unc: Option<u64>,
        unc_total: Option<u64>,
    ) -> Self {
        Self {
            lock: status.lock,
            bits: status.bits(),
            signal_dbm: reading.signal_dbm,
            signal_pct: reading.signal_pct,
            snr_db: reading.snr_db,
            snr_pct: reading.snr_pct,
            ber: reading.ber,
            unc,
            unc_total,
        }
    }
}

/// How the demux is filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterMode {
    /// Nothing is filtered (the device is closed).
    #[default]
    None,
    /// One filter per PID.
    Pids,
    /// The whole transport stream.
    WholeTs,
}

impl FilterMode {
    /// The mode of a plan.
    #[must_use]
    pub fn of(plan: &FilterPlan) -> Self {
        match plan {
            FilterPlan::WholeTs => Self::WholeTs,
            FilterPlan::Pids(set) if set.is_empty() => Self::None,
            FilterPlan::Pids(_) => Self::Pids,
        }
    }

    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pids => "pids",
            Self::WholeTs => "whole_ts",
        }
    }
}

/// The status of one adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct AdapterStatus {
    /// The adapter id.
    pub id: String,
    /// The state.
    pub state: AdapterState,
    /// When the state was entered.
    pub since: SystemTime,
    /// Why, for `error`, `no_device` and `no_lock`.
    pub error: Option<String>,
    /// The signal at the last reading; `None` while the device is closed.
    pub signal: Option<SignalStatus>,
    /// The DVR bitrate over the last second.
    pub bitrate_bps: u64,
    /// How the demux filters.
    pub filter_mode: FilterMode,
    /// The number of demux filters.
    pub filter_count: usize,
    /// Subscribers of the source of this adapter.
    pub subscribers: u64,
    /// Retunes (the first tune after an open is not one).
    pub retunes: u64,
    /// Restarts (close everything and open again).
    pub restarts: u64,
    /// Times the kernel DVR buffer overflowed.
    pub dvr_overflows: u64,
    /// The CI module, for adapters with an enabled `ci` section.
    pub ci: Option<CiStatus>,
    /// The T2-MI decapsulation, for adapters with a `t2mi` setting.
    pub t2mi: Option<gammity_core::T2miReport>,
    /// The Unicable setup, for adapters behind a Unicable LNB or multiswitch.
    pub unicable: Option<UnicableStatus>,
}

/// What an adapter behind a Unicable LNB or multiswitch is doing.
#[derive(Debug, Clone, PartialEq)]
pub struct UnicableStatus {
    /// Protocol version, 1 (EN 50494) or 2 (EN 50607).
    pub version: u8,
    /// The user band (SCR) number, one-based.
    pub scr: u8,
    /// The user band frequency in MHz.
    pub user_band_mhz: f64,
    /// The last channel change command sent, as hex bytes; `None` before the first one.
    pub last_command: Option<String>,
}

/// The state of the CI slot of an adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CiState {
    /// No module in the slot.
    #[default]
    NoModule,
    /// The slot is being reset, or the module starts up.
    Resetting,
    /// Transport connection and sessions are being set up.
    Initialising,
    /// The module answered `ca_info`: it takes `ca_pmt`.
    Ready,
    /// The CA device cannot be used.
    Error,
}

impl CiState {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoModule => "no_module",
            Self::Resetting => "resetting",
            Self::Initialising => "initialising",
            Self::Ready => "ready",
            Self::Error => "error",
        }
    }
}

/// What happens to one wanted program in the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiProgramState {
    /// Waiting for the module, its PMT or `ca_delay_s`.
    Waiting,
    /// In the module's `ca_pmt` list with `ok_descrambling`.
    Descrambling,
    /// Beyond `max_services`: not sent to the module.
    Limit,
}

impl CiProgramState {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Descrambling => "descrambling",
            Self::Limit => "ci_limit",
        }
    }
}

/// One program that a stream wants descrambled by the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CiProgram {
    /// `program_number`.
    pub pnr: u16,
    /// What happens to it.
    pub state: CiProgramState,
}

/// The CI module of an adapter. Only names, ids and counters (CAS-AD-10).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CiStatus {
    /// The slot state.
    pub state: CiState,
    /// Why, for `error` (and the last problem otherwise).
    pub error: Option<String>,
    /// The application name of the module (`application_info`), printable ASCII only.
    pub module: Option<String>,
    /// `application_manufacturer` and `manufacturer_code`.
    pub manufacturer: Option<(u16, u16)>,
    /// The CA system ids of `ca_info`.
    pub caids: Vec<u16>,
    /// The wanted programs.
    pub programs: Vec<CiProgram>,
    /// Slot resets (module reset, removal and reinsertion, timeouts).
    pub resets: u64,
    /// `ca_pmt` objects sent.
    pub ca_pmts: u64,
    /// Date-time answers sent.
    pub date_times: u64,
    /// MMI menus and messages that were closed.
    pub mmi_closed: u64,
}

impl AdapterStatus {
    /// The status of an adapter that is starting.
    #[must_use]
    pub fn starting(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            state: AdapterState::Tuning,
            since: SystemTime::now(),
            error: None,
            signal: None,
            bitrate_bps: 0,
            filter_mode: FilterMode::None,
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
}

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdapterEventKind {
    /// Lock acquired.
    Lock,
    /// Lock lost.
    LockLost,
    /// A retune (full SEC sequence and tune).
    Retune,
    /// The adapter closed everything and opens again.
    Restart,
    /// The card vanished.
    DeviceLost,
    /// The filters fell back to the whole transport stream.
    FilterFallback,
}

impl AdapterEventKind {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::LockLost => "lock_lost",
            Self::Retune => "retune",
            Self::Restart => "restart",
            Self::DeviceLost => "device_lost",
            Self::FilterFallback => "filter_fallback",
        }
    }
}

impl std::fmt::Display for AdapterEventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One event of one adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterEvent {
    /// The adapter id.
    pub adapter: String,
    /// What happened.
    pub kind: AdapterEventKind,
    /// Why, when there is a reason.
    pub reason: Option<String>,
    /// When.
    pub at: SystemTime,
}
