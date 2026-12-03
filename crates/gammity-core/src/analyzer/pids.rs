//! The per-PID table of the analyzer: fixed-size state per PID seen, and what is published
//! once per window.
//!
//! Lookup is a 16 KiB PID-to-slot array; the slots themselves are a `Vec` that grows only
//! when a new PID shows up. With 200 PIDs the table costs about 16 KiB + 200 x 56 bytes.

use super::cc::CcState;
use super::pcr::PcrSnapshot;
use super::pes::PesState;

/// Per-PID statistics as published once per window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidSnapshot {
    /// The PID.
    pub pid: u16,
    /// Packets since the analyzer started.
    pub packets: u64,
    /// Continuity errors since the analyzer started.
    pub cc_errors: u64,
    /// Bitrate over the last closed window, in bits per second.
    pub bitrate_bps: u64,
    /// Whether a scrambled packet was seen in the last closed window.
    pub scrambled: bool,
    /// PES unit starts without a valid PES header, since the analyzer started.
    pub pes_start_errors: u64,
    /// PES packets whose payload did not match `PES_packet_length`, since the start.
    pub pes_length_errors: u64,
    /// PCR statistics when this PID carries PCRs.
    pub pcr: Option<PcrSnapshot>,
    /// Closed captions carried in this (video) PID, seen in the last ten windows: bit 0..=3
    /// CC1..CC4, bit 4 CEA-708 ([`gammity_ts::cea608::PROBE_DTVCC`]).
    pub captions: u8,
}

/// No PCR tracker for this PID.
pub(crate) const NO_PCR: u8 = u8::MAX;
/// No slot for this PID yet.
const NO_SLOT: u16 = u16::MAX;

/// State of one PID seen by the analyzer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PidState {
    pub(crate) pid: u16,
    pub(crate) cc: CcState,
    /// Index into the analyzer's PCR trackers, or [`NO_PCR`].
    pub(crate) pcr: u8,
    pub(crate) window_scrambled: bool,
    pub(crate) scrambled: bool,
    pub(crate) pes: PesState,
    pub(crate) window_packets: u32,
    pub(crate) pes_start_errors: u32,
    pub(crate) pes_length_errors: u32,
    pub(crate) packets: u64,
    pub(crate) cc_errors: u64,
    pub(crate) bitrate_bps: u64,
}

impl PidState {
    fn new(pid: u16) -> Self {
        Self {
            pid,
            cc: CcState::default(),
            pcr: NO_PCR,
            window_scrambled: false,
            scrambled: false,
            pes: PesState::default(),
            window_packets: 0,
            pes_start_errors: 0,
            pes_length_errors: 0,
            packets: 0,
            cc_errors: 0,
            bitrate_bps: 0,
        }
    }
}

/// PID -> state slot.
pub(crate) struct PidTable {
    slots: Box<[u16; 0x2000]>,
    pub(crate) pids: Vec<PidState>,
}

impl std::fmt::Debug for PidTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PidTable")
            .field("pids", &self.pids.len())
            .finish_non_exhaustive()
    }
}

impl PidTable {
    pub(crate) fn new() -> Self {
        Self {
            slots: Box::new([NO_SLOT; 0x2000]),
            pids: Vec::new(),
        }
    }

    /// The slot index of `pid`, creating the slot on first sight.
    #[inline]
    pub(crate) fn index(&mut self, pid: u16) -> usize {
        let idx = usize::from(pid & 0x1FFF);
        let slot = self.slots.get(idx).copied().unwrap_or(NO_SLOT);
        if slot != NO_SLOT {
            return usize::from(slot);
        }
        // At most 8192 PIDs exist, so the index always fits.
        let new = u16::try_from(self.pids.len()).unwrap_or(NO_SLOT - 1);
        self.pids.push(PidState::new(pid & 0x1FFF));
        if let Some(s) = self.slots.get_mut(idx) {
            *s = new;
        }
        usize::from(new)
    }

    /// The state of `pid`, if it was seen.
    #[inline]
    pub(crate) fn get(&self, pid: u16) -> Option<&PidState> {
        let slot = self.slots.get(usize::from(pid & 0x1FFF)).copied()?;
        if slot == NO_SLOT {
            return None;
        }
        self.pids.get(usize::from(slot))
    }

    /// Bytes of state this table holds (slot array plus the reserved slot capacity).
    pub(crate) fn state_bytes(&self) -> usize {
        std::mem::size_of::<[u16; 0x2000]>()
            + self.pids.capacity() * std::mem::size_of::<PidState>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_state_stays_small() {
        assert!(std::mem::size_of::<PidState>() <= 56);
    }

    #[test]
    fn slots_are_stable() {
        let mut t = PidTable::new();
        let a = t.index(0x100);
        let b = t.index(0x1FFF);
        assert_eq!(t.index(0x100), a);
        assert_ne!(a, b);
        assert_eq!(t.pids[b].pid, 0x1FFF);
    }
}
