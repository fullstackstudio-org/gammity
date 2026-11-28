//! Scrambling hooks of a multiplex (gammity-cas.md task 8.12/8.13, MUX-AD-5).
//!
//! The core knows nothing of conditional access; it calls two kinds of objects that the
//! binary builds from the config (`gammity-cas` implements them):
//!
//! - a [`ServiceCa`] per scrambled service (from [`MuxServiceSpec::scramble`]): it sees the
//!   output PMT of its service, scrambles the service's packets as they leave their slot and
//!   offers its ECM packets with SI priority;
//! - one [`MuxCa`] per multiplex (from [`MuxSpec::ca`]): the CAT and the EMMs, which a
//!   multiplex carries once for all its services. The CAT goes with SI priority, EMMs only in
//!   slots that would otherwise carry a null packet.
//!
//! Both are built by a factory behind a [`CaHandle`], which compares by a fingerprint of the
//! settings, not by pointer: rebuilding the run spec from an unchanged config changes nothing.
//! A changed handle on a service takes that service off and puts it back (MUX-AD-11); a
//! changed mux handle rebuilds the [`MuxCa`] only. The PMT hook of a service adds its CA
//! descriptors to its output PMT.
//!
//! [`MuxServiceSpec::scramble`]: crate::mux::MuxServiceSpec::scramble
//! [`MuxSpec::ca`]: crate::mux::MuxSpec::ca

use std::fmt;
use std::sync::Arc;

use gammity_ts::Pmt;
use gammity_ts::packet::TS_PACKET_SIZE;

use crate::mux::clock::Ticks;
use crate::stream::stages::psi_builder::PmtHook;

/// The scrambling of one service in a multiplex. Called by the mux task only: no locks, and
/// nothing here may block.
pub trait ServiceCa: Send + fmt::Debug {
    /// The output PMT of the service changed (`None`: the service has no plan).
    fn set_pmt(&mut self, pmt: Option<&Pmt>);
    /// Once per [`MuxCore::poll`](crate::mux::MuxCore::poll), before its slots: advance the
    /// timeline (ECMs received, control words provisioned, key changes) and queue the ECM
    /// packets that are due.
    fn tick(&mut self, now: Ticks);
    /// Scrambles one packet of the service in place as it leaves its slot (PCR and
    /// continuity counter are final).
    fn scramble(&mut self, packet: &mut [u8; TS_PACKET_SIZE]);
    /// The next queued ECM packet, if any (SI priority).
    fn next_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool;
}

/// Builds the [`ServiceCa`] of a service (again on every start of the mux task).
pub trait ServiceCaFactory: Send + Sync + fmt::Debug {
    /// A fresh scrambler.
    fn build(&self) -> Box<dyn ServiceCa>;
    /// The hook that puts the CA descriptors into the service's PMT.
    fn pmt_hook(&self) -> Arc<dyn PmtHook>;
}

/// The mux-wide part of conditional access: CAT and EMMs.
pub trait MuxCa: Send + fmt::Debug {
    /// Once per poll, before its slots.
    fn tick(&mut self, now: Ticks);
    /// The next CAT packet that is due (SI priority).
    fn next_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool;
    /// The next EMM packet within the bitrate cap (only in slots that would carry a null).
    fn next_free_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool;
}

/// Builds the [`MuxCa`] of a multiplex.
pub trait MuxCaFactory: Send + Sync + fmt::Debug {
    /// A fresh CAT and EMM source.
    fn build(&self) -> Box<dyn MuxCa>;
}

/// A factory with the fingerprint of its settings. Equal fingerprints are equal handles.
pub struct CaHandle<F: ?Sized> {
    /// Hash of everything that went into the factory.
    pub fingerprint: u64,
    /// The factory.
    pub factory: Arc<F>,
}

impl<F: ?Sized> CaHandle<F> {
    /// A handle for `factory` built from settings with `fingerprint`.
    #[must_use]
    pub fn new(fingerprint: u64, factory: Arc<F>) -> Self {
        Self {
            fingerprint,
            factory,
        }
    }
}

impl<F: ?Sized> Clone for CaHandle<F> {
    fn clone(&self) -> Self {
        Self {
            fingerprint: self.fingerprint,
            factory: Arc::clone(&self.factory),
        }
    }
}

impl<F: ?Sized> PartialEq for CaHandle<F> {
    fn eq(&self, other: &Self) -> bool {
        self.fingerprint == other.fingerprint
    }
}

impl<F: ?Sized> Eq for CaHandle<F> {}

impl<F: ?Sized> fmt::Debug for CaHandle<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaHandle")
            .field("fingerprint", &format_args!("{:016x}", self.fingerprint))
            .finish_non_exhaustive()
    }
}

/// The scrambling of a service.
pub type ServiceCaHandle = CaHandle<dyn ServiceCaFactory>;
/// The CAT and EMMs of a multiplex.
pub type MuxCaHandle = CaHandle<dyn MuxCaFactory>;
