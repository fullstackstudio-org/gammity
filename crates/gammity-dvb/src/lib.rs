//! DVB adapters for gammity.
//!
//! - [`params`]: the config tuning ([`gammity_config::model::Tune`]) turned into DVB API v5
//!   properties ([`params::TuneProps`]), the LNB arithmetic and the PLS root-to-gold
//!   conversion;
//! - [`diseqc`]: DiSEqC command bytes and the exact [`backend::SecStep`] sequence (voltage,
//!   tone, commands, burst, waits) that precedes every satellite tune, plus the sequencer that
//!   runs it;
//! - [`backend`]: the [`backend::TunerBackend`] and [`backend::Tuner`] traits, the Linux DVB
//!   API backend (`backend::linux`, Linux only) and the scriptable
//!   [`backend::fake::FakeBackend`] that replays a `.ts` file and applies the PID filter plan,
//!   so everything above the kernel is testable without a DVB card;
//! - [`uapi`]: the kernel ABI as data (ioctl numbers, structures, constants), and `sys`: the
//!   only `unsafe` code, thin wrappers around the ioctls (Linux only);
//! - [`detect`]: hardware detection through sysfs;
//! - [`tune`]: the tune state machine (pure, on a caller-supplied clock);
//! - [`si`]: the [`si::SiMonitor`] and the [`si::AdapterServices`] snapshot, with the hooks
//!   for conditional access;
//! - [`pidplan`]: demand plus PAT/PMT to a filter plan;
//! - [`manager`]: the [`AdapterManager`] with one adapter task per enabled adapter (control
//!   thread, DVR pump, SI monitor, planner), and [`source`]: the registry source of an
//!   adapter;
//! - [`scan`]: transponder scans (current, NIT-driven, list or band) and their results;
//! - [`modulator`]: DVB modulator cards as output devices: the [`modulator::ModulatorBackend`]
//!   trait and the Digital Devices driver (experimental, never run on hardware);
//! - [`time`]: the injectable [`time::Sleeper`] and [`time::Clock`].

mod adapter;
pub mod backend;
mod ci_adapter;
pub mod detect;
pub mod diseqc;
pub mod manager;
pub mod modulator;
pub mod params;
pub mod pidplan;
mod registry;
pub mod scan;
pub mod si;
pub mod source;
pub mod status;
#[cfg(target_os = "linux")]
mod sys;
pub mod testing;
pub mod time;
pub mod tune;
pub mod uapi;
pub mod unicable;

pub use backend::{
    CaDevice, CaSlotInfo, CiTsPipe, DeviceInfo, DeviceRef, FeStatus, FilterOutcome, FilterPlan,
    FrontendInfo, SecStep, SignalReading, TsReader, TsSink, TsSource, Tuner, TunerBackend, Voltage,
    WHOLE_TS_PID, backend_from_spec, backend_from_spec_with, system_backend,
};
pub use ci_adapter::MuxFeeds;
pub use diseqc::{SecOutcome, sec_sequence, timeline};
pub use manager::{AdapterManager, DeviceUse, ManagerError, ManagerOptions, ShutdownReport};
pub use params::{DeliverySystem, DtvProp, ParamError, Prepared, SatSetup, TuneProps, prepare};
pub use registry::DeviceError;
pub use scan::{
    AnnouncedTransponder, Band, ScanError, ScanMode, ScanProgress, ScanRequest, ScanService,
    ScanState, ScanTransponder, TransponderOrigin,
};
pub use si::{
    AdapterServices, CaHook, CaHookContext, CaHookFactory, CiStatusSink, NoCaHook, ServiceInfo,
};
pub use source::{DvbSource, DvbSourceFactory, source_key, source_status};
pub use status::{
    AdapterEvent, AdapterEventKind, AdapterState, AdapterStatus, CiProgram, CiProgramState,
    CiState, CiStatus, FilterMode, SignalStatus, UnicableStatus,
};
pub use time::{Clock, ManualClock, Sleeper, SystemClock};
