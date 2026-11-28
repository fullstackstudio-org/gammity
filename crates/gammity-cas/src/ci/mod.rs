//! DVB-CI: descrambling by a CAM in the common interface slot of a DVB adapter, or in an
//! external CI card (EN 50221, no CI Plus).
//!
//! The CAM descrambles in hardware; gammity only steers it (CAS-AD-12): no packet stage is
//! involved. [`CiService`] is the hook factory of the adapter manager; per adapter with `ci`
//! a [`CiCam`](service) thread owns the CA device and runs the host state machine
//! [`CiHost`](host::CiHost) on the wire formats of [`codec`]: transport connection, sessions,
//! resource manager, application information, conditional access support with the `ca_pmt`
//! list, date-time and a minimal MMI that logs and closes every menu.
//!
//! [`fake::FakeCam`] plays the module side for tests and for the fake DVB backend.
//!
//! The stack is our own (see `docs/cas-ci-evaluation.md`), written from ETSI EN 50221 and the
//! kernel UAPI `linux/dvb/ca.h`.

pub mod codec;
pub mod fake;
pub mod host;
mod service;

pub use fake::{FakeCam, FakeCamFactory, FakeCamHandle, fake_descramble, fake_scramble};
pub use host::{CiHost, HostAction, HostConfig};
pub use service::{CiHook, CiProgramSpec, CiService};
