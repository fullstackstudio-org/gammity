//! Conditional access for gammity.
//!
//! This build descrambles any input with BISS (mode 1, and mode E: not verified against
//! hardware) or with control words from newcamd softcams: [`descramble::DescrambleStage`]
//! plugs into the stream pipeline through the stage slot of `gammity-core` and gets its keys
//! from a [`key::KeyProvider`] through lock-free [`key::KeySlot`]s. The softcam side is the
//! [`cam::CamService`] (one per process) on top of the [`newcamd`] client.
//!
//! On the head-end side it scrambles: BISS on single `udp`/`srt` outputs
//! ([`scramble::ScrambledOutputFactory`]) and DVB Simulcrypt on a stream
//! ([`scramble::ScrambleStage`], timeline in [`scramble::ScramblerCore`]) or on a multiplex
//! service ([`scramble::mux`]), with the ECMG client
//! and EMMG server of [`simulcrypt`] owned by the [`scramble::SimulcryptService`]. DVB-CI
//! ([`ci`]) steers a CAM in the CI slot of an adapter or in an external CI card through the
//! CA hook of the adapter manager.
//!
//! Control words, keys and ECM content never appear in logs, `Debug` output or status types
//! (CAS-AD-10); only counters, states, PIDs and CAIDs do.
//!
//! # Legal note
//!
//! Descrambling is only lawful for content you hold the rights to or have the provider's
//! permission for; sharing control words or cards is prohibited in many countries. gammity
//! ships no keys, card data or server addresses, and whoever runs it is responsible for lawful
//! use (see `docs/cas.md`).
#![forbid(unsafe_code)]

pub mod cam;
pub mod ci;
pub mod descramble;
pub mod key;
pub mod newcamd;
pub mod registry;
pub mod scramble;
pub mod simulcrypt;
pub mod status;
#[cfg(feature = "test-util")]
pub mod testing;

pub use cam::{CamInputSpec, CamOptions, CamProvider, CamService, LoginTest, test_login};

pub use descramble::{BuiltDescramble, DescrambleFactory, DescrambleStage, InputDescramble};
pub use key::{FixedKey, KeyProvider, KeyRouting, KeySlot, KeyState};
pub use registry::{CasRegistry, InputCas, MuxEmm, MuxScramble, StreamScramble};
pub use status::{DescrambleMode, DescrambleSnapshot, DescrambleState, DescrambleStats, KeyStatus};
