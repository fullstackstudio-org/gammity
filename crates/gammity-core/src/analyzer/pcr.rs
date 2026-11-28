//! PCR measurements per PCR-carrying PID: interval, unflagged discontinuities and jitter.
//!
//! # Method
//!
//! - **Interval**: the distance between two consecutive PCR values of one PID, in PCR time
//!   (27 MHz ticks converted to nanoseconds, wrap-around handled). Published per window as
//!   maximum and average. An interval above [`PCR_REPETITION_NS`] (40 ms, ETSI TR 101 290
//!   `PCR_repetition_error`) is counted as a repetition error.
//! - **Discontinuity**: a jump of more than [`PCR_MAX_GAP_NS`] (100 ms) forward, or any jump
//!   backward, between two consecutive PCRs while the packet does not carry the
//!   `discontinuity_indicator` (TR 101 290 `PCR_discontinuity_indicator_error`). A flagged
//!   discontinuity is legal and only restarts the measurement. Such jumps are not counted
//!   as intervals.
//! - **Jitter** (accuracy estimate against arrival time): for every PCR the offset
//!   `(arrival - arrival_at_base) - (pcr - pcr_at_base)` is computed, where the base is the
//!   last PCR of the previous window (or the PCR after a discontinuity). The published
//!   jitter is the largest peak-to-peak spread of that offset within the window. It
//!   therefore includes network and buffering jitter, the granularity of the arrival
//!   timestamps (all packets of one received chunk share one timestamp) and clock drift
//!   between sender and receiver within one window (100 ppm drift adds at most 0.1 ms per
//!   second). On the outgoing TS the "arrival" is the moment the stream task processed the
//!   batch, so there it shows the jitter the restreamer adds on top of its input.

use gammity_ts::pcr::PCR_WRAP;

/// Most PCR-carrying PIDs measured per analyzer; further PIDs are counted in the PID table
/// but get no PCR statistics.
pub const MAX_PCR_PIDS: usize = 32;
/// Largest legal forward step between two PCRs without `discontinuity_indicator`.
pub const PCR_MAX_GAP_NS: u64 = 100_000_000;
/// Largest PCR interval TR 101 290 accepts (`PCR_repetition_error` above it).
pub const PCR_REPETITION_NS: u64 = 40_000_000;

/// 27 MHz ticks to nanoseconds.
#[inline]
fn ticks_to_ns(ticks: u64) -> u64 {
    // ticks < PCR_WRAP (2.3e14), so ticks * 1000 fits easily in u64.
    ticks.saturating_mul(1000) / 27
}

/// What one PCR did to the measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcrEvent {
    /// The first PCR of this PID (or after a reset).
    First,
    /// A normal interval.
    Ok,
    /// A normal interval above 40 ms.
    Repetition,
    /// An unflagged jump (more than 100 ms forward, or backward).
    Discontinuity,
    /// A jump the packet announced with `discontinuity_indicator`.
    Signalled,
}

/// PCR numbers of one PID as published once per window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PcrSnapshot {
    /// PCRs in the last closed window.
    pub window_pcrs: u32,
    /// Largest interval in the last closed window, nanoseconds (0 without intervals).
    pub interval_max_ns: u64,
    /// Average interval in the last closed window, nanoseconds (0 without intervals).
    pub interval_avg_ns: u64,
    /// Jitter estimate of the last closed window, nanoseconds (see the module docs).
    pub jitter_ns: u64,
    /// PCRs since the analyzer started.
    pub pcrs: u64,
    /// Unflagged discontinuities since the analyzer started.
    pub discontinuities: u64,
    /// Intervals above 40 ms since the analyzer started.
    pub repetition_errors: u64,
}

/// PCR state of one PID (fixed size, no allocation).
#[derive(Debug, Clone, Copy)]
pub struct PcrTracker {
    pid: u16,
    /// Last PCR in 27 MHz ticks, if any.
    last: Option<u64>,
    /// Arrival time of the jitter base, nanoseconds since the analyzer started.
    base_arrival_ns: u64,
    /// PCR time elapsed since the jitter base.
    pcr_since_base_ns: u64,
    /// Offset range of the current segment (since the last base).
    seg_min: i64,
    seg_max: i64,
    /// Arrival time of the last PCR (the base of the next window).
    last_arrival_ns: u64,
    win_pcrs: u32,
    win_intervals: u32,
    win_sum_ns: u64,
    win_max_ns: u64,
    win_jitter_ns: u64,
    pcrs: u64,
    discontinuities: u64,
    repetition_errors: u64,
    published: PcrSnapshot,
}

impl PcrTracker {
    /// A tracker for `pid` without history.
    pub fn new(pid: u16) -> Self {
        Self {
            pid,
            last: None,
            base_arrival_ns: 0,
            pcr_since_base_ns: 0,
            seg_min: 0,
            seg_max: 0,
            last_arrival_ns: 0,
            win_pcrs: 0,
            win_intervals: 0,
            win_sum_ns: 0,
            win_max_ns: 0,
            win_jitter_ns: 0,
            pcrs: 0,
            discontinuities: 0,
            repetition_errors: 0,
            published: PcrSnapshot::default(),
        }
    }

    /// The PID this tracker measures.
    pub fn pid(&self) -> u16 {
        self.pid
    }

    /// Feeds one PCR (27 MHz ticks) that arrived at `arrival_ns`; `signalled` is the
    /// packet's `discontinuity_indicator`.
    #[inline]
    pub fn push(&mut self, pcr: u64, arrival_ns: u64, signalled: bool) -> PcrEvent {
        self.pcrs += 1;
        self.win_pcrs = self.win_pcrs.saturating_add(1);
        self.last_arrival_ns = arrival_ns;
        let pcr = pcr % PCR_WRAP;
        let Some(prev) = self.last.replace(pcr) else {
            self.rebase(arrival_ns);
            return PcrEvent::First;
        };
        if signalled {
            self.rebase(arrival_ns);
            return PcrEvent::Signalled;
        }
        // A backward step shows up as a forward distance of almost the whole wrap.
        let delta_ns = ticks_to_ns((pcr + PCR_WRAP - prev) % PCR_WRAP);
        if delta_ns > PCR_MAX_GAP_NS {
            self.discontinuities += 1;
            self.rebase(arrival_ns);
            return PcrEvent::Discontinuity;
        }
        self.win_intervals = self.win_intervals.saturating_add(1);
        self.win_sum_ns = self.win_sum_ns.saturating_add(delta_ns);
        self.win_max_ns = self.win_max_ns.max(delta_ns);
        self.pcr_since_base_ns = self.pcr_since_base_ns.saturating_add(delta_ns);
        let arrived = arrival_ns.saturating_sub(self.base_arrival_ns);
        let offset = i64::try_from(arrived)
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(self.pcr_since_base_ns).unwrap_or(i64::MAX));
        self.seg_min = self.seg_min.min(offset);
        self.seg_max = self.seg_max.max(offset);
        self.win_jitter_ns = self.win_jitter_ns.max(self.seg_max.abs_diff(self.seg_min));
        if delta_ns > PCR_REPETITION_NS {
            self.repetition_errors += 1;
            PcrEvent::Repetition
        } else {
            PcrEvent::Ok
        }
    }

    /// Starts a new jitter segment at the current PCR.
    fn rebase(&mut self, arrival_ns: u64) {
        self.base_arrival_ns = arrival_ns;
        self.pcr_since_base_ns = 0;
        self.seg_min = 0;
        self.seg_max = 0;
    }

    /// Closes the window: publishes its numbers and starts the next one at the last PCR.
    pub fn roll(&mut self) -> PcrSnapshot {
        self.published = PcrSnapshot {
            window_pcrs: self.win_pcrs,
            interval_max_ns: self.win_max_ns,
            interval_avg_ns: if self.win_intervals == 0 {
                0
            } else {
                self.win_sum_ns / u64::from(self.win_intervals)
            },
            jitter_ns: self.win_jitter_ns,
            pcrs: self.pcrs,
            discontinuities: self.discontinuities,
            repetition_errors: self.repetition_errors,
        };
        self.win_pcrs = 0;
        self.win_intervals = 0;
        self.win_sum_ns = 0;
        self.win_max_ns = 0;
        self.win_jitter_ns = 0;
        self.rebase(self.last_arrival_ns);
        self.published
    }

    /// The numbers of the last closed window.
    pub fn published(&self) -> PcrSnapshot {
        self.published
    }

    /// Forgets the last PCR (input restart); totals stay.
    pub fn reset(&mut self) {
        self.last = None;
        self.rebase(self.last_arrival_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    /// 27 MHz ticks per millisecond.
    const TPM: u64 = 27_000;

    #[test]
    fn intervals_and_repetition() {
        let mut t = PcrTracker::new(0x100);
        assert_eq!(t.push(0, 0, false), PcrEvent::First);
        assert_eq!(t.push(20 * TPM, 20 * MS, false), PcrEvent::Ok);
        assert_eq!(t.push(70 * TPM, 70 * MS, false), PcrEvent::Repetition);
        let s = t.roll();
        assert_eq!(s.window_pcrs, 3);
        assert_eq!(s.interval_max_ns, 50 * MS);
        assert_eq!(s.interval_avg_ns, 35 * MS);
        assert_eq!(s.jitter_ns, 0);
        assert_eq!((s.discontinuities, s.repetition_errors), (0, 1));
    }

    #[test]
    fn unflagged_jumps_are_discontinuities_flagged_are_not() {
        let mut t = PcrTracker::new(0x100);
        t.push(0, 0, false);
        assert_eq!(
            t.push(500 * TPM, 20 * MS, false),
            PcrEvent::Discontinuity,
            "forward"
        );
        assert_eq!(t.push(520 * TPM, 40 * MS, false), PcrEvent::Ok);
        assert_eq!(
            t.push(100 * TPM, 60 * MS, false),
            PcrEvent::Discontinuity,
            "backward"
        );
        assert_eq!(t.push(9_000 * TPM, 80 * MS, true), PcrEvent::Signalled);
        assert_eq!(t.push(9_020 * TPM, 100 * MS, false), PcrEvent::Ok);
        assert_eq!(t.roll().discontinuities, 2);
    }

    #[test]
    fn wrap_is_not_a_discontinuity() {
        let mut t = PcrTracker::new(0x100);
        t.push(PCR_WRAP - 10 * TPM, 0, false);
        assert_eq!(t.push(10 * TPM, 20 * MS, false), PcrEvent::Ok);
        assert_eq!(t.roll().interval_max_ns, 20 * MS);
    }

    #[test]
    fn jitter_is_the_spread_of_arrival_against_pcr() {
        let mut t = PcrTracker::new(0x100);
        t.push(0, 0, false);
        // PCRs every 20 ms; arrivals 3 ms late, then 2 ms early.
        t.push(20 * TPM, 23 * MS, false);
        t.push(40 * TPM, 38 * MS, false);
        t.push(60 * TPM, 60 * MS, false);
        assert_eq!(t.roll().jitter_ns, 5 * MS);
        // The next window starts at the last PCR: steady arrivals give no jitter.
        t.push(80 * TPM, 80 * MS, false);
        t.push(100 * TPM, 100 * MS, false);
        assert_eq!(t.roll().jitter_ns, 0);
    }
}
