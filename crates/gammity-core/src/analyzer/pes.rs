//! PES checks per elementary-stream PID: start code and packet length.
//!
//! Only PIDs the PMT declares as PES streams are checked (not section-carrying stream types
//! such as SCTE-35 or DSM-CC), and only packets that are not scrambled at TS level.
//!
//! - **Start error**: a packet with `payload_unit_start_indicator` whose payload does not
//!   begin with a valid PES header (no `00 00 01` start code, or a malformed optional
//!   header). The rest of that PES is not checked.
//! - **Length error**: a bounded PES (`PES_packet_length` > 0) whose payload, counted over
//!   its TS packets up to the next unit start, is shorter or longer than declared. Unbounded
//!   PES (length 0, allowed for video) are not length-checked.
//!
//! A continuity error on the PID abandons the PES that is being followed (the loss is
//! already counted as a CC error), so a lost packet is not counted twice.

use gammity_ts::TsPacket;
use gammity_ts::pes::stream_id;

const IDLE: u8 = 0;
const BOUNDED: u8 = 1;
const UNBOUNDED: u8 = 2;

/// Outcome of checking one packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PesEvent {
    /// Nothing wrong (or nothing to check).
    Ok,
    /// The unit start does not carry a valid PES header.
    StartError,
    /// The previous or the current PES does not match its declared length.
    LengthError,
}

/// PES state of one PID (8 bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PesState {
    /// Payload bytes still expected for a bounded PES.
    remaining: u32,
    mode: u8,
}

impl PesState {
    /// Stops following the current PES (continuity error, scrambling, reset).
    #[inline]
    pub fn invalidate(&mut self) {
        self.mode = IDLE;
        self.remaining = 0;
    }

    /// Checks one packet of this PID.
    #[inline]
    pub fn push(&mut self, packet: &TsPacket<'_>) -> PesEvent {
        let Some(payload) = packet.payload() else {
            return PesEvent::Ok;
        };
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        if !packet.pusi() {
            if self.mode == BOUNDED {
                if len > self.remaining {
                    self.invalidate();
                    return PesEvent::LengthError;
                }
                self.remaining -= len;
            }
            return PesEvent::Ok;
        }
        // A new PES starts: the previous bounded one must be complete.
        let short = self.mode == BOUNDED && self.remaining != 0;
        self.invalidate();
        if short {
            // Still parse the new header so the next PES is followed.
            self.start(payload, len);
            return PesEvent::LengthError;
        }
        self.start(payload, len)
    }

    /// Follows the PES that starts in `payload`. Checks what `PesHeader::parse` would reject
    /// (start code, optional header marker, `PTS_DTS_flags`, room for the timestamps)
    /// without decoding the timestamps: this runs for every unit start.
    fn start(&mut self, payload: &[u8], len: u32) -> PesEvent {
        let [p0, p1, p2, id, l0, l1, rest @ ..] = payload else {
            // A header that continues in the next packet: legal but rare; not followed.
            return PesEvent::Ok;
        };
        if [*p0, *p1, *p2] != [0, 0, 1] {
            return PesEvent::StartError;
        }
        if stream_id::has_optional_header(*id)
            && let [f0, f1, header_len, ..] = rest
        {
            let needed = match f1 >> 6 {
                0b00 => 0,
                0b10 => 5,
                0b11 => 10,
                _ => return PesEvent::StartError,
            };
            if f0 & 0xC0 != 0x80 {
                return PesEvent::StartError;
            }
            if rest.len() >= 3 + usize::from(*header_len) && usize::from(*header_len) < needed {
                return PesEvent::StartError;
            }
        }
        let length = u16::from_be_bytes([*l0, *l1]);
        if length == 0 {
            self.mode = UNBOUNDED;
            return PesEvent::Ok;
        }
        let total = u32::from(length) + 6;
        if len > total {
            return PesEvent::LengthError;
        }
        self.mode = BOUNDED;
        self.remaining = total - len;
        PesEvent::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};

    /// A packet whose payload is `payload` (padded with an adaptation field).
    fn pkt(pusi: bool, payload: &[u8]) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = if pusi { 0x40 } else { 0 } | 0x01;
        p[2] = 0x00;
        let room = TS_PACKET_SIZE - 4;
        if payload.len() >= room {
            p[3] = 0x10;
            p[4..].copy_from_slice(&payload[..room]);
        } else {
            p[3] = 0x30;
            let af = room - payload.len() - 1;
            p[4] = af as u8;
            if af > 0 {
                p[5] = 0;
            }
            p[TS_PACKET_SIZE - payload.len()..].copy_from_slice(payload);
        }
        p
    }

    fn pes(length: u16, body: usize) -> Vec<u8> {
        let mut v = vec![0, 0, 1, 0xC0, (length >> 8) as u8, length as u8, 0x80, 0, 0];
        v.resize(9 + body, 0xAA);
        v
    }

    fn check(s: &mut PesState, p: &[u8; TS_PACKET_SIZE]) -> PesEvent {
        s.push(&TsPacket::new(p))
    }

    #[test]
    fn bounded_pes_over_two_packets_is_fine() {
        let data = pes(3 + 250, 250);
        let mut s = PesState::default();
        assert_eq!(check(&mut s, &pkt(true, &data[..184])), PesEvent::Ok);
        assert_eq!(check(&mut s, &pkt(false, &data[184..])), PesEvent::Ok);
        assert_eq!(check(&mut s, &pkt(true, &pes(0, 10))), PesEvent::Ok);
    }

    #[test]
    fn short_and_long_pes_are_length_errors() {
        let data = pes(3 + 250, 250);
        let mut s = PesState::default();
        check(&mut s, &pkt(true, &data[..184]));
        // The second packet is missing (without a CC error): the next start finds it short.
        assert_eq!(
            check(&mut s, &pkt(true, &data[..184])),
            PesEvent::LengthError
        );
        check(&mut s, &pkt(false, &data[184..]));
        // One packet too many.
        assert_eq!(
            check(&mut s, &pkt(false, &[0xAA; 20])),
            PesEvent::LengthError
        );
    }

    #[test]
    fn bad_start_code_and_unbounded_pes() {
        let mut s = PesState::default();
        let mut bad = pes(0, 50);
        bad[2] = 0x02;
        assert_eq!(check(&mut s, &pkt(true, &bad)), PesEvent::StartError);
        assert_eq!(check(&mut s, &pkt(false, &[0; 100])), PesEvent::Ok);
        assert_eq!(check(&mut s, &pkt(true, &pes(0, 300)[..184])), PesEvent::Ok);
        assert_eq!(check(&mut s, &pkt(false, &[0; 184])), PesEvent::Ok);
    }

    #[test]
    fn malformed_optional_headers_are_start_errors() {
        let mut s = PesState::default();
        // Marker bits must be '10'.
        let mut bad = pes(0, 50);
        bad[6] = 0x00;
        assert_eq!(check(&mut s, &pkt(true, &bad)), PesEvent::StartError);
        // PTS announced but no room for it in PES_header_data_length.
        let mut bad = pes(0, 50);
        bad[7] = 0x80;
        assert_eq!(check(&mut s, &pkt(true, &bad)), PesEvent::StartError);
        // PTS_DTS_flags '01' is forbidden.
        let mut bad = pes(0, 50);
        bad[7] = 0x40;
        assert_eq!(check(&mut s, &pkt(true, &bad)), PesEvent::StartError);
        // A PTS with room for it is fine.
        let mut good = pes(0, 50);
        good[7] = 0x80;
        good[8] = 5;
        assert_eq!(check(&mut s, &pkt(true, &good)), PesEvent::Ok);
    }
}
