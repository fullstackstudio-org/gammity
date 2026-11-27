//! RTP framing for the UDP output (RFC 3550, payload type 33 = MPEG-2 TS per RFC 3551).

use std::time::Instant;

/// Size of the fixed RTP header (no CSRC, no extension).
pub(crate) const RTP_HEADER_LEN: usize = 12;
/// Static payload type of MPEG-2 transport streams.
pub(crate) const PT_MP2T: u8 = 33;
/// RTP clock rate of MPEG-2 TS payloads.
const CLOCK_HZ: u128 = 90_000;

/// Sequence number, SSRC and timestamp base of one RTP sender.
#[derive(Debug)]
pub(crate) struct RtpState {
    seq: u16,
    ssrc: u32,
    ts_base: u32,
    start: Instant,
}

impl RtpState {
    /// Random SSRC, sequence start and timestamp base (RFC 3550 section 5.1).
    pub(crate) fn new() -> Self {
        let mut r = [0u8; 10];
        if getrandom::fill(&mut r).is_err() {
            // Falls back to a clock-derived value; uniqueness matters more than secrecy here.
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            r.copy_from_slice(&t.to_le_bytes()[..10]);
        }
        Self {
            seq: u16::from_le_bytes([r[0], r[1]]),
            ssrc: u32::from_le_bytes([r[2], r[3], r[4], r[5]]),
            ts_base: u32::from_le_bytes([r[6], r[7], r[8], r[9]]),
            start: Instant::now(),
        }
    }

    /// The header of the next datagram; `at` is when the payload entered gammity (the 90 kHz
    /// timestamp follows that clock, so it does not depend on send scheduling).
    pub(crate) fn next_header(&mut self, at: Instant) -> [u8; RTP_HEADER_LEN] {
        let ticks = at.saturating_duration_since(self.start).as_nanos() * CLOCK_HZ / 1_000_000_000;
        // Truncation is intended: RTP timestamps wrap at 2^32.
        let ts = self.ts_base.wrapping_add(ticks as u32);
        let mut h = [0u8; RTP_HEADER_LEN];
        h[0] = 0x80; // version 2, no padding, no extension, no CSRC
        h[1] = PT_MP2T; // marker bit 0
        h[2..4].copy_from_slice(&self.seq.to_be_bytes());
        h[4..8].copy_from_slice(&ts.to_be_bytes());
        h[8..12].copy_from_slice(&self.ssrc.to_be_bytes());
        self.seq = self.seq.wrapping_add(1);
        h
    }
}

/// Fields of a parsed RTP header (tests and tooling).
#[cfg(any(test, feature = "test-util"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeader {
    /// Payload type.
    pub payload_type: u8,
    /// Sequence number.
    pub seq: u16,
    /// Timestamp.
    pub timestamp: u32,
    /// Synchronisation source.
    pub ssrc: u32,
}

/// Splits an RTP datagram into its header fields and payload; `None` when it is not a
/// plain version-2 RTP packet.
#[cfg(any(test, feature = "test-util"))]
pub fn parse_rtp(datagram: &[u8]) -> Option<(RtpHeader, &[u8])> {
    let h = datagram.get(..RTP_HEADER_LEN)?;
    if h[0] != 0x80 {
        return None;
    }
    Some((
        RtpHeader {
            payload_type: h[1] & 0x7F,
            seq: u16::from_be_bytes([h[2], h[3]]),
            timestamp: u32::from_be_bytes([h[4], h[5], h[6], h[7]]),
            ssrc: u32::from_be_bytes([h[8], h[9], h[10], h[11]]),
        },
        datagram.get(RTP_HEADER_LEN..)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn header_fields_sequence_and_clock() {
        let mut s = RtpState::new();
        let t0 = s.start;
        let a = s.next_header(t0);
        let b = s.next_header(t0 + Duration::from_millis(100));
        let (ha, _) = parse_rtp(&a).unwrap();
        let (hb, _) = parse_rtp(&b).unwrap();
        assert_eq!(ha.payload_type, 33);
        assert_eq!(hb.seq, ha.seq.wrapping_add(1));
        assert_eq!(hb.ssrc, ha.ssrc);
        // 100 ms is 9000 ticks of the 90 kHz clock.
        assert_eq!(hb.timestamp.wrapping_sub(ha.timestamp), 9000);
    }

    #[test]
    fn sequence_wraps() {
        let mut s = RtpState::new();
        s.seq = u16::MAX;
        let a = s.next_header(s.start);
        let b = s.next_header(s.start);
        assert_eq!(parse_rtp(&a).unwrap().0.seq, u16::MAX);
        assert_eq!(parse_rtp(&b).unwrap().0.seq, 0);
    }

    #[test]
    fn rejects_non_rtp() {
        assert!(parse_rtp(&[0x47; 20]).is_none());
        assert!(parse_rtp(&[0x80; 4]).is_none());
    }
}
