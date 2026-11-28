//! The CBR slot grid (MUX-AD-3).
//!
//! Slot `k` of a multiplex of `bitrate` bit/s starts at
//! `t0 + floor(k * 1504 * 27_000_000 / bitrate)` (1504 = 188 * 8 bits per packet). The grid is
//! computed from the index every time, in 128-bit integers, so it never drifts and the
//! number of slots in any span is exact. Every slot carries exactly one packet; the
//! scheduler only decides which.

use crate::mux::clock::{TICKS_PER_SECOND, Ticks};

/// Bits per TS packet.
const PACKET_BITS: u128 = 188 * 8;

/// The slot grid of one multiplex. See the module docs.
#[derive(Debug, Clone)]
pub struct SlotGrid {
    t0: Ticks,
    bitrate: u64,
    index: u64,
    next: Ticks,
}

impl SlotGrid {
    /// A grid of `bitrate_bps` (at least 1) whose slot 0 starts at `t0`.
    #[must_use]
    pub fn new(t0: Ticks, bitrate_bps: u64) -> Self {
        Self {
            t0,
            bitrate: bitrate_bps.max(1),
            index: 0,
            next: t0,
        }
    }

    /// The bitrate in bit/s.
    #[must_use]
    pub fn bitrate(&self) -> u64 {
        self.bitrate
    }

    /// Start of the grid.
    #[must_use]
    pub fn t0(&self) -> Ticks {
        self.t0
    }

    /// Start time of slot `k`.
    #[must_use]
    pub fn slot_time(&self, k: u64) -> Ticks {
        let offset =
            u128::from(k) * PACKET_BITS * u128::from(TICKS_PER_SECOND) / u128::from(self.bitrate);
        self.t0
            .saturating_add(u64::try_from(offset).unwrap_or(u64::MAX))
    }

    /// Index of the next slot to fill.
    #[must_use]
    pub fn index(&self) -> u64 {
        self.index
    }

    /// Start time of the next slot to fill.
    #[must_use]
    pub fn next_time(&self) -> Ticks {
        self.next
    }

    /// Moves on to the next slot.
    pub fn advance(&mut self) {
        self.index += 1;
        self.next = self.slot_time(self.index);
    }

    /// The first slot index whose start is at or after `t`.
    #[must_use]
    pub fn first_slot_at(&self, t: Ticks) -> u64 {
        let span = u128::from(t.saturating_sub(self.t0));
        let unit = PACKET_BITS * u128::from(TICKS_PER_SECOND);
        // Smallest k with floor(k * unit / bitrate) >= span, i.e. k * unit >= span * bitrate.
        let k = (span * u128::from(self.bitrate)).div_ceil(unit);
        u64::try_from(k).unwrap_or(u64::MAX)
    }

    /// Skips the slots that start before `t` (the mux fell too far behind).
    pub fn skip_to(&mut self, t: Ticks) {
        let k = self.first_slot_at(t);
        if k > self.index {
            self.index = k;
            self.next = self.slot_time(k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn exact_count() {
        // 38 Mbit/s over 1504 s is exactly 38e6 slots.
        let g = SlotGrid::new(1000, 38_000_000);
        assert_eq!(g.first_slot_at(1000 + 1504 * TICKS_PER_SECOND), 38_000_000);
        assert_eq!(g.slot_time(38_000_000), 1000 + 1504 * TICKS_PER_SECOND);
    }

    proptest! {
        #[test]
        fn grid_is_monotonic_and_exact(bitrate in 1_000_000u64..1_000_000_000, k in 0u64..1u64 << 40) {
            let g = SlotGrid::new(7, bitrate);
            let a = g.slot_time(k);
            let b = g.slot_time(k + 1);
            prop_assert!(b > a);
            // The slot starting at `a` is the first one at or after `a`.
            prop_assert_eq!(g.first_slot_at(a), k);
            prop_assert_eq!(g.first_slot_at(a + 1), k + 1);
        }
    }
}
