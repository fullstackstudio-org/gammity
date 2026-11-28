//! DVB adapters for gammity.
//!
//! This crate holds everything about receiving from DVB hardware that does not need a kernel:
//!
//! - [`params`]: the config tuning ([`gammity_config::model::Tune`]) turned into DVB API v5
//!   properties ([`params::TuneProps`]), the LNB arithmetic and the PLS root-to-gold
//!   conversion;
//! - [`diseqc`]: DiSEqC command bytes and the exact [`backend::SecStep`] sequence (voltage,
//!   tone, commands, burst, waits) that precedes every satellite tune, plus the sequencer that
//!   runs it;
//! - [`backend`]: the [`backend::TunerBackend`] and [`backend::Tuner`] traits, and the
//!   scriptable [`backend::fake::FakeBackend`] that replays a `.ts` file and applies the PID
//!   filter plan, so everything above the kernel is testable without a DVB card;
//! - [`time`]: the injectable [`time::Sleeper`] and [`time::Clock`].
//!
//! The Linux backend, the adapter task and the manager build on these in later phases.

pub mod backend;
pub mod diseqc;
pub mod params;
pub mod testing;
pub mod time;

pub use backend::{
    DeviceInfo, DeviceRef, FeStatus, FilterOutcome, FilterPlan, FrontendInfo, SecStep,
    SignalReading, TsReader, TsSource, Tuner, TunerBackend, Voltage, WHOLE_TS_PID,
};
pub use diseqc::{SecOutcome, sec_sequence, timeline};
pub use params::{DeliverySystem, DtvProp, ParamError, Prepared, SatSetup, TuneProps, prepare};
pub use time::{Clock, ManualClock, Sleeper, SystemClock};
