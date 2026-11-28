//! `filter_remap`: drop, remap and PCR-only rewriting of packets, in place.
//!
//! The work is driven by a [`PidTable`] (8192 entries of `u16`, 16 KiB) built once per PSI
//! change: [`PidTable::passthrough`] for `psi.mode = "passthrough"` and
//! [`build_output`](super::psi_builder::build_output) for regenerate mode, which also produces
//! the regenerated PAT/PMT so that table and PSI always agree.
//!
//! [`PidAction::PcrOnly`] keeps the clock of a program whose PCR PID is dropped: packets that
//! carry a PCR are rewritten to adaptation-field-only packets that keep just the PCR (and the
//! discontinuity flag), all other packets of the PID are dropped. This is what broadcast
//! muxers do with a separate PCR PID, and decoders handle it.

use std::fmt;

use gammity_ts::packet::TS_PACKET_SIZE;

use crate::batch::TsBatch;
use crate::stream::stages::layout::matched_pids;
use crate::stream::stages::{InputProgram, ProcessingSpec, plan};
use crate::stream::{PacketStage, StageCtx};

/// What happens to the packets of one input PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidAction {
    /// Removed.
    Drop,
    /// Forwarded on this output PID.
    Forward(u16),
    /// Only PCR-carrying packets are forwarded, reduced to their adaptation field, on this
    /// output PID.
    PcrOnly(u16),
}

const DROP: u16 = 0xFFFF;
const PCR_ONLY: u16 = 0x8000;

/// Per input PID action, 16 KiB. See [`PidAction`].
#[derive(Clone, PartialEq, Eq)]
pub struct PidTable(Box<[u16; 0x2000]>);

impl fmt::Debug for PidTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut m = f.debug_map();
        for pid in 0u16..0x2000 {
            match self.get(pid) {
                PidAction::Forward(o) if o == pid => {}
                PidAction::Drop => {}
                action => {
                    m.entry(&pid, &action);
                }
            }
        }
        m.finish()
    }
}

impl PidTable {
    /// A table that drops everything.
    pub fn drop_all() -> Self {
        Self(Box::new([DROP; 0x2000]))
    }

    /// A table that forwards every PID unchanged.
    pub fn identity() -> Self {
        let mut t = [0u16; 0x2000];
        for (pid, slot) in (0u16..).zip(t.iter_mut()) {
            *slot = pid;
        }
        Self(Box::new(t))
    }

    /// Passthrough mode: everything forwarded unchanged except `drop_pids`. Selectors in
    /// `drop_pids` are resolved against `input` once its PMT is known.
    pub fn passthrough(spec: &ProcessingSpec, input: Option<&InputProgram>) -> Self {
        let mut t = Self::identity();
        for pid in matched_pids(&spec.drop_pids, input).iter() {
            t.set(pid, PidAction::Drop);
        }
        t
    }

    /// The action for `pid`.
    #[inline]
    pub fn get(&self, pid: u16) -> PidAction {
        match self
            .0
            .get(usize::from(pid & 0x1FFF))
            .copied()
            .unwrap_or(DROP)
        {
            DROP => PidAction::Drop,
            v if v & PCR_ONLY != 0 => PidAction::PcrOnly(v & 0x1FFF),
            v => PidAction::Forward(v),
        }
    }

    /// Whether any packet of `pid` can pass (cheap check for the selector).
    #[inline]
    pub fn passes(&self, pid: u16) -> bool {
        self.0
            .get(usize::from(pid & 0x1FFF))
            .is_some_and(|&v| v != DROP)
    }

    /// Sets the action for `pid`.
    pub fn set(&mut self, pid: u16, action: PidAction) {
        let v = match action {
            PidAction::Drop => DROP,
            PidAction::Forward(o) => o & 0x1FFF,
            PidAction::PcrOnly(o) => PCR_ONLY | (o & 0x1FFF),
        };
        if let Some(slot) = self.0.get_mut(usize::from(pid & 0x1FFF)) {
            *slot = v;
        }
    }
}

/// Reduces a packet to an adaptation-field-only packet that keeps its PCR and discontinuity
/// flag. Returns false (packet unchanged) when it carries no PCR.
pub fn make_pcr_only(p: &mut [u8]) -> bool {
    let Some(p) = p.get_mut(..TS_PACKET_SIZE) else {
        return false;
    };
    let has_af = p[3] & 0x20 != 0;
    // AF length >= 7 (flags + 6 PCR bytes) and the PCR_flag set.
    if !has_af || p[4] < 7 || p[4] > 183 || p[5] & 0x10 == 0 {
        return false;
    }
    let mut pcr = [0u8; 6];
    pcr.copy_from_slice(&p[6..12]);
    let disc = p[5] & 0x80;
    p[1] &= !0x40; // no payload, so no payload_unit_start
    p[3] = 0x20 | (p[3] & 0x0F); // not scrambled, adaptation only, keep the CC
    p[4] = 183;
    p[5] = disc | 0x10;
    p[6..12].copy_from_slice(&pcr);
    p[12..].fill(0xFF);
    true
}

/// The `filter_remap` stage. Without a plan in the context it leaves the batch untouched.
#[derive(Debug, Default)]
pub struct FilterRemap;

impl FilterRemap {
    /// Creates the stage.
    pub fn new() -> Self {
        Self
    }
}

impl PacketStage for FilterRemap {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let Some(plan) = plan(ctx) else {
            return;
        };
        let table = &plan.table;
        batch.retain(|p| {
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            match table.get(pid) {
                PidAction::Drop => false,
                PidAction::Forward(out) => {
                    if out != pid {
                        // Cannot fail: `p` is a whole packet and `out` a valid PID.
                        let _ = gammity_ts::packet::set_pid(p, out);
                    }
                    true
                }
                PidAction::PcrOnly(out) => {
                    if !make_pcr_only(p) {
                        return false;
                    }
                    let _ = gammity_ts::packet::set_pid(p, out);
                    true
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::TsPacket;

    #[test]
    fn pcr_only_rewrite_keeps_pcr() {
        let mut p = [0xAAu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x41;
        p[2] = 0x00;
        p[3] = 0x37; // AF + payload, cc 7
        p[4] = 7;
        p[5] = 0x10 | 0x40; // PCR + random access
        p[6..12].copy_from_slice(&[1, 2, 3, 4, 0x7E, 6]);
        assert!(make_pcr_only(&mut p));
        let pk = TsPacket::new(&p);
        assert!(!pk.has_payload() && !pk.pusi());
        assert_eq!(pk.cc(), 7);
        assert!(pk.pcr().is_some());
        assert_eq!(&p[6..12], &[1, 2, 3, 4, 0x7E, 6]);
        let mut no_pcr = [0u8; TS_PACKET_SIZE];
        no_pcr[0] = 0x47;
        no_pcr[3] = 0x10;
        assert!(!make_pcr_only(&mut no_pcr));
    }
}
