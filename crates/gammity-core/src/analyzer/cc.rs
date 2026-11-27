//! Continuity-counter checking per PID.

use gammity_ts::TsPacket;

/// Outcome of checking one packet's continuity counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CcEvent {
    /// In sequence, the first packet seen, a packet without payload or a signalled
    /// discontinuity.
    Ok,
    /// The same counter as the previous packet: an allowed duplicate (once).
    Duplicate,
    /// Out of sequence (a lost, reordered or twice-repeated packet).
    Error,
}

/// Continuity state of one PID (one byte).
///
/// Follows ISO/IEC 13818-1 2.4.3.3: only packets with payload advance the counter; a packet may
/// be repeated once with the same counter; `discontinuity_indicator` resets the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CcState(u8);

const UNKNOWN: u8 = 0xFF;
const DUP_SEEN: u8 = 0x10;

impl Default for CcState {
    fn default() -> Self {
        Self(UNKNOWN)
    }
}

impl CcState {
    /// Forgets the last counter; the next packet is accepted as is.
    pub fn reset(&mut self) {
        self.0 = UNKNOWN;
    }

    /// The last counter seen on a packet with payload.
    pub fn last(self) -> Option<u8> {
        (self.0 != UNKNOWN).then_some(self.0 & 0x0F)
    }

    /// Checks `packet` (which must be on this state's PID) and advances the state.
    pub fn check(&mut self, packet: &TsPacket<'_>) -> CcEvent {
        if !packet.has_payload() {
            return CcEvent::Ok;
        }
        let cc = packet.cc();
        let prev = self.0;
        self.0 = cc;
        if prev == UNKNOWN || packet.discontinuity() {
            return CcEvent::Ok;
        }
        let last = prev & 0x0F;
        if cc == last {
            self.0 = cc | DUP_SEEN;
            return if prev & DUP_SEEN != 0 {
                CcEvent::Error
            } else {
                CcEvent::Duplicate
            };
        }
        if cc == (last + 1) & 0x0F {
            CcEvent::Ok
        } else {
            CcEvent::Error
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::{TS_PACKET_SIZE, discontinuity_packet};

    fn pkt(cc: u8, payload: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x01;
        p[2] = 0x00;
        p[3] = if payload { 0x10 } else { 0x20 } | (cc & 0x0F);
        if !payload {
            p[4] = 183;
            p[5] = 0;
        }
        p
    }

    fn run(s: &mut CcState, cc: u8, payload: bool) -> CcEvent {
        let p = pkt(cc, payload);
        s.check(&TsPacket::new(&p))
    }

    #[test]
    fn sequence_duplicates_and_errors() {
        let mut s = CcState::default();
        assert_eq!(run(&mut s, 14, true), CcEvent::Ok);
        assert_eq!(run(&mut s, 15, true), CcEvent::Ok);
        assert_eq!(run(&mut s, 0, true), CcEvent::Ok);
        assert_eq!(run(&mut s, 0, true), CcEvent::Duplicate);
        assert_eq!(run(&mut s, 0, true), CcEvent::Error);
        assert_eq!(run(&mut s, 1, true), CcEvent::Ok);
        // Adaptation-only packets do not advance the counter.
        assert_eq!(run(&mut s, 7, false), CcEvent::Ok);
        assert_eq!(run(&mut s, 2, true), CcEvent::Ok);
        assert_eq!(run(&mut s, 5, true), CcEvent::Error);
        assert_eq!(s.last(), Some(5));
        // A discontinuity indicator resets the check.
        let d = discontinuity_packet(0x100, 5).expect("pid");
        assert_eq!(s.check(&TsPacket::new(&d)), CcEvent::Ok);
    }
}
