//! Conditional access for gammity.
//!
//! This build has descrambling with BISS (mode 1, and mode E: not verified against
//! hardware) on any input: [`descramble::DescrambleStage`] plugs into the stream pipeline
//! through the stage slot of `gammity-core` and gets its keys from a [`key::KeyProvider`]
//! through lock-free [`key::KeySlot`]s. Softcam (newcamd), DVB-CI and Simulcrypt build on the
//! same pieces later.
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

pub mod descramble;
pub mod key;
pub mod status;

pub use descramble::{BuiltDescramble, DescrambleFactory, DescrambleStage, InputDescramble};
pub use key::{FixedKey, KeyProvider, KeyRouting, KeySlot, KeyState};
pub use status::{DescrambleMode, DescrambleSnapshot, DescrambleState, DescrambleStats};
