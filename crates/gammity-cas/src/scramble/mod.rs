//! Scrambling: BISS on single outputs ([`biss_output`]) and DVB Simulcrypt on a stream or a
//! multiplex service ([`core`] for the timeline, [`stage`] on the packet path of a stream,
//! [`mux`] in the multiplexer, [`service`] for the ECMG and EMMG connections of the process).

pub mod biss_output;
pub mod core;
pub mod mux;
pub mod psi;
mod scs;
pub mod service;
pub mod stage;

pub use biss_output::{BissScrambler, ScrambledOutputFactory, ScrambledOutputStats};
pub use core::{CoreCas, CwSource, EcmParams, OsRandom, ScramblerCore, Scrambling as KeyState};
pub use mux::{MuxCaScramble, MuxEmmCas, MuxServiceScramble};
pub use psi::{CaSignal, PesTracker};
pub use service::{CasStatus, MuxScrambling, MuxServiceScrambling, Scrambling, SimulcryptService};
pub use stage::{
    ScrambleCasSpec, ScrambleFactory, ScrambleSpec, ScrambleStage, ScrambleStats, SimulcryptPmtHook,
};
