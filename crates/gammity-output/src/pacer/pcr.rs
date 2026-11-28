//! PCR restamping at the transmit position of a constant-bitrate stream.
//!
//! In a CBR stream every packet has a fixed position `n`, and the PCR of a packet must match
//! that position: two PCRs `n1 < n2` of one PID differ by exactly
//! `(n2 - n1) * 188 * 8 * 27 MHz / bitrate` ticks. That is what a decoder (and TSDuck
//! `pcrverify`) checks. Pacing moves packets to new positions (null packets go in between,
//! bursts wait in the queue), so the PCRs of the source no longer fit and are rewritten:
//!
//! - Each PCR PID has an anchor `(n_a, pcr_a)`: the position and source PCR of the first PCR
//!   seen on it. The restamped PCR of a later packet at position `n` is
//!   `pcr_a + ticks(n - n_a)` (computed from `n`, not accumulated, so there is no rounding
//!   drift; the error is below one 27 MHz tick).
//! - `e = restamped - source` is how far the output clock is ahead of the source clock for
//!   that packet: the queueing delay plus clock drift. For the *reference* PID it drives the
//!   pacer's steering loop (see `super::flow`), which adjusts the wall-clock speed of the
//!   departure schedule so that `e` stays around zero. PCR and PTS/DTS therefore keep their
//!   relation: the PCRs follow the source clock up to the (small, bounded) queueing delay.
//! - Other PCR PIDs (and every PID in [`ClockMode::Free`](super::ClockMode::Free)) are
//!   slewed instead: each PCR moves their anchor by at most [`MAX_SLEW_TICKS`] towards the
//!   source, so the PCR accuracy stays within 500 ns while slow drift is absorbed.
//! - A source discontinuity (indicator set, or `|e|` above a threshold) re-anchors the PID
//!   at the source value, and the packet gets the `discontinuity_indicator`.

use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket, set_discontinuity, set_pcr};
use gammity_ts::pcr::{PCR_HZ, Pcr};

/// Largest correction applied to the anchor of a slewed PID per PCR: 10 ticks = 370 ns.
pub(crate) const MAX_SLEW_TICKS: i64 = 10;
/// Fraction of the error removed per PCR on a slewed PID (1/64).
const SLEW_SHIFT: i64 = 64;
/// A reference PID not seen for this long (in packet slots, as seconds) hands the reference
/// over to the next PCR PID.
const REFERENCE_TIMEOUT_S: u64 = 2;

/// What [`PcrRestamper::restamp`] did with a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PcrEvent {
    /// The packet carries no PCR.
    None,
    /// A PCR was rewritten. `reference` tells whether it is the steering PID; `error` is
    /// `restamped - source` in 27 MHz ticks.
    Restamped { reference: bool, error: i64 },
    /// The PID was (re-)anchored at the source value: first PCR, or a discontinuity.
    Anchored { reference: bool },
}

#[derive(Debug, Clone, Copy)]
struct PcrPid {
    pid: u16,
    anchor_n: u64,
    anchor: Pcr,
    last_n: u64,
}

/// Rewrites the PCRs of a CBR packet sequence; see the module docs.
#[derive(Debug)]
pub(crate) struct PcrRestamper {
    bitrate: u64,
    /// Whether the reference PID steers the clock (`false`: every PID is slewed).
    steered: bool,
    /// `|e|` above this re-anchors (ticks).
    discontinuity_ticks: i64,
    pids: Vec<PcrPid>,
    reference: Option<u16>,
}

impl PcrRestamper {
    /// `bitrate` in bit/s of 188-byte packets; `max_delay_s` is the longest queueing delay,
    /// so `e` up to that is not a discontinuity.
    pub(crate) fn new(bitrate: u64, steered: bool, max_delay_s: f64) -> Self {
        #[allow(clippy::cast_possible_truncation)]
        let discontinuity_ticks = ((max_delay_s + 1.0) * PCR_HZ as f64) as i64;
        Self {
            bitrate: bitrate.max(1),
            steered,
            discontinuity_ticks,
            pids: Vec::new(),
            reference: None,
        }
    }

    /// 27 MHz ticks between packet positions `from` and `to` (`to >= from`).
    pub(crate) fn ticks_between(&self, from: u64, to: u64) -> i64 {
        let packets = u128::from(to.saturating_sub(from));
        let ticks =
            packets * (TS_PACKET_SIZE as u128 * 8) * u128::from(PCR_HZ) / u128::from(self.bitrate);
        i64::try_from(ticks).unwrap_or(i64::MAX)
    }

    /// Restamps `packet` (one 188-byte TS packet) placed at position `n`.
    pub(crate) fn restamp(&mut self, packet: &mut [u8], n: u64) -> PcrEvent {
        let Some(parsed) = TsPacket::from_slice(packet) else {
            return PcrEvent::None;
        };
        let Some(source) = parsed.pcr() else {
            return PcrEvent::None;
        };
        let pid = parsed.pid();
        let flagged = parsed.discontinuity();
        self.update_reference(pid, n);
        let reference = self.reference == Some(pid);

        let Some(index) = self.pids.iter().position(|p| p.pid == pid) else {
            self.pids.push(PcrPid {
                pid,
                anchor_n: n,
                anchor: source,
                last_n: n,
            });
            return PcrEvent::Anchored { reference };
        };
        let ticks = self.ticks_between(self.pids[index].anchor_n, n);
        let entry = &mut self.pids[index];
        entry.last_n = n;
        let mut restamped = entry.anchor.wrapping_add(ticks);
        let error = restamped.signed_ticks_since(source);
        if flagged || error.abs() > self.discontinuity_ticks {
            entry.anchor_n = n;
            entry.anchor = source;
            if !flagged {
                // The packet has an adaptation field (it carries a PCR), so this succeeds.
                let _ = set_discontinuity(packet, true);
            }
            return PcrEvent::Anchored { reference };
        }
        if !(reference && self.steered) {
            let step = (-error / SLEW_SHIFT).clamp(-MAX_SLEW_TICKS, MAX_SLEW_TICKS);
            entry.anchor = entry.anchor.wrapping_add(step);
            restamped = restamped.wrapping_add(step);
        }
        let _ = set_pcr(packet, restamped);
        PcrEvent::Restamped { reference, error }
    }

    /// Picks the first PCR PID as reference, and moves on when it disappears.
    fn update_reference(&mut self, pid: u16, n: u64) {
        let timeout = self.bitrate * REFERENCE_TIMEOUT_S / (TS_PACKET_SIZE as u64 * 8);
        let stale = match self.reference {
            None => true,
            Some(r) if r == pid => false,
            Some(r) => self
                .pids
                .iter()
                .find(|p| p.pid == r)
                .is_none_or(|p| n.saturating_sub(p.last_n) > timeout),
        };
        if stale {
            self.reference = Some(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::SYNC_BYTE;

    fn pcr_packet(pid: u16, pcr: Pcr, discontinuity: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = (pid >> 8) as u8 & 0x1F;
        p[2] = pid as u8;
        p[3] = 0x20;
        p[4] = 183;
        p[5] = 0x10 | if discontinuity { 0x80 } else { 0 };
        p[6..12].copy_from_slice(&pcr.to_bytes());
        p
    }

    fn pcr_of(p: &[u8]) -> Pcr {
        TsPacket::from_slice(p).unwrap().pcr().unwrap()
    }

    #[test]
    fn restamped_pcr_follows_the_position_exactly() {
        // 1 packet = 1504 bits; at 1.504 Mbit/s one packet lasts 1 ms = 27_000 ticks.
        let mut r = PcrRestamper::new(1_504_000, true, 0.2);
        let start = Pcr::from_27mhz(1_000_000);
        let mut p = pcr_packet(0x100, start, false);
        assert_eq!(
            r.restamp(&mut p, 10),
            PcrEvent::Anchored { reference: true }
        );
        assert_eq!(pcr_of(&p), start);
        // The source says +40 ms but the packet goes out 50 slots (50 ms) later.
        let mut p = pcr_packet(0x100, start.wrapping_add(40 * 27_000), false);
        assert_eq!(
            r.restamp(&mut p, 60),
            PcrEvent::Restamped {
                reference: true,
                error: 10 * 27_000
            }
        );
        assert_eq!(pcr_of(&p), start.wrapping_add(50 * 27_000));
    }

    #[test]
    fn fractional_ticks_do_not_accumulate() {
        // 7 Mbit/s: 5801.142857... ticks per packet.
        let r = PcrRestamper::new(7_000_000, true, 0.2);
        assert_eq!(r.ticks_between(0, 7), 40_608);
        assert_eq!(r.ticks_between(0, 7_000_000), 40_608_000_000);
        assert_eq!(r.ticks_between(5, 5), 0);
    }

    #[test]
    fn discontinuities_reanchor_and_are_flagged() {
        let mut r = PcrRestamper::new(1_504_000, true, 0.2);
        let mut p = pcr_packet(0x100, Pcr::from_27mhz(0), false);
        r.restamp(&mut p, 0);
        // A jump of 10 s without indicator: anchored at the source, indicator added.
        let jump = Pcr::from_27mhz(270_000_000);
        let mut p = pcr_packet(0x100, jump, false);
        assert_eq!(
            r.restamp(&mut p, 40),
            PcrEvent::Anchored { reference: true }
        );
        assert_eq!(pcr_of(&p), jump);
        assert!(TsPacket::from_slice(&p).unwrap().discontinuity());
        // Continues from the new anchor.
        let mut p = pcr_packet(0x100, jump.wrapping_add(27_000), false);
        r.restamp(&mut p, 41);
        assert_eq!(pcr_of(&p), jump.wrapping_add(27_000));
    }

    #[test]
    fn second_pid_is_slewed_by_at_most_ten_ticks() {
        let mut r = PcrRestamper::new(1_504_000, true, 0.2);
        let mut p = pcr_packet(0x100, Pcr::from_27mhz(0), false);
        r.restamp(&mut p, 0);
        let mut q = pcr_packet(0x200, Pcr::from_27mhz(5_000_000), false);
        assert_eq!(
            r.restamp(&mut q, 1),
            PcrEvent::Anchored { reference: false }
        );
        // The second PID's source runs 1 ms slow: the anchor moves 10 ticks towards it.
        let mut q = pcr_packet(0x200, Pcr::from_27mhz(5_000_000 + 99 * 27_000), false);
        let ev = r.restamp(&mut q, 101);
        assert_eq!(
            ev,
            PcrEvent::Restamped {
                reference: false,
                error: 27_000
            }
        );
        assert_eq!(pcr_of(&q), Pcr::from_27mhz(5_000_000 + 100 * 27_000 - 10));
    }

    #[test]
    fn packets_without_pcr_are_untouched() {
        let mut r = PcrRestamper::new(1_504_000, true, 0.2);
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[..4].copy_from_slice(&[SYNC_BYTE, 0x01, 0x00, 0x10]);
        let before = p;
        assert_eq!(r.restamp(&mut p, 3), PcrEvent::None);
        assert_eq!(p, before);
    }
}
