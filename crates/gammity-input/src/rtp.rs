//! RTP (RFC 3550) header handling for MPEG-TS over RTP (payload type 33, RFC 2250).

use std::ops::Range;

use gammity_core::stats::Counter;

/// RTP payload type of MPEG-2 transport streams.
const PT_MP2T: u8 = 33;
/// Fixed RTP header length.
const FIXED_HEADER: usize = 12;
/// A forward jump in the sequence number larger than this counts as a resync, not as loss.
const MAX_LOSS_GAP: u16 = 1000;

/// Counters of the RTP layer of a UDP source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct RtpStats {
    /// RTP packets accepted.
    pub packets: Counter,
    /// RTP packets missing according to the sequence numbers.
    pub lost: Counter,
    /// Packets that arrived late or twice (sequence number behind the expected one).
    pub out_of_order: Counter,
    /// Datagrams dropped because the RTP header was invalid.
    pub malformed: Counter,
    /// Large sequence jumps and SSRC changes (the loss counter is not touched by these).
    pub resyncs: Counter,
}

/// A parsed RTP header: what the source needs to strip it and to count loss.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RtpHeader {
    pub seq: u16,
    pub ssrc: u32,
    /// Payload type (7 bits).
    pub pt: u8,
    /// Marker bit.
    pub marker: bool,
    /// RTP timestamp.
    pub timestamp: u32,
    /// Payload position within the datagram (header, CSRC list, extension and padding removed).
    pub payload: Range<usize>,
}

/// Why a datagram is not a usable RTP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RtpError {
    TooShort,
    Version,
    Truncated,
}

/// True when the datagram looks like RTP carrying MPEG-TS: version 2 and payload type 33.
///
/// A plain TS datagram starts with the sync byte 0x47, whose top bits are version 1, so the
/// two can never be confused.
#[inline]
pub(crate) fn looks_like_rtp(datagram: &[u8]) -> bool {
    matches!(datagram, [b0, b1, ..] if b0 >> 6 == 2 && b1 & 0x7F == PT_MP2T)
}

/// Parses an RTP header and locates the payload. Never panics on arbitrary input.
pub(crate) fn parse(d: &[u8]) -> Result<RtpHeader, RtpError> {
    let fixed = d.get(..FIXED_HEADER).ok_or(RtpError::TooShort)?;
    let b0 = fixed[0];
    if b0 >> 6 != 2 {
        return Err(RtpError::Version);
    }
    let padding = b0 & 0x20 != 0;
    let extension = b0 & 0x10 != 0;
    let csrc = usize::from(b0 & 0x0F);
    let seq = u16::from_be_bytes([fixed[2], fixed[3]]);
    let timestamp = u32::from_be_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]);
    let ssrc = u32::from_be_bytes([fixed[8], fixed[9], fixed[10], fixed[11]]);

    let mut start = FIXED_HEADER + csrc * 4;
    if extension {
        let ext = d.get(start..start + 4).ok_or(RtpError::Truncated)?;
        let words = usize::from(u16::from_be_bytes([ext[2], ext[3]]));
        start += 4 + words * 4;
    }
    let mut end = d.len();
    if padding {
        let pad = usize::from(*d.last().ok_or(RtpError::Truncated)?);
        end = end.checked_sub(pad).ok_or(RtpError::Truncated)?;
    }
    if start > end {
        return Err(RtpError::Truncated);
    }
    Ok(RtpHeader {
        seq,
        ssrc,
        pt: fixed[1] & 0x7F,
        marker: fixed[1] & 0x80 != 0,
        timestamp,
        payload: start..end,
    })
}

/// Follows the RTP sequence numbers of one stream and counts loss into [`RtpStats`].
#[derive(Debug, Default)]
pub(crate) struct SeqTracker {
    /// `(ssrc, next expected sequence number)`.
    state: Option<(u32, u16)>,
}

impl SeqTracker {
    pub(crate) fn observe(&mut self, h: &RtpHeader, stats: &RtpStats) {
        stats.packets.inc();
        let next = h.seq.wrapping_add(1);
        match self.state {
            Some((ssrc, expected)) if ssrc == h.ssrc => {
                let delta = h.seq.wrapping_sub(expected);
                if delta == 0 {
                    self.state = Some((ssrc, next));
                } else if delta <= MAX_LOSS_GAP {
                    stats.lost.add(u64::from(delta));
                    self.state = Some((ssrc, next));
                } else if delta >= 0x8000 {
                    // Behind the expected number: late or duplicate, keep expecting the same.
                    stats.out_of_order.inc();
                } else {
                    stats.resyncs.inc();
                    self.state = Some((ssrc, next));
                }
            }
            Some(_) => {
                stats.resyncs.inc();
                self.state = Some((h.ssrc, next));
            }
            None => self.state = Some((h.ssrc, next)),
        }
    }
}

/// Wraps TS data in an RTP packet; used by the tests.
#[cfg(test)]
pub(crate) fn wrap(seq: u16, ssrc: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(FIXED_HEADER + payload.len());
    v.extend_from_slice(&[0x80, PT_MP2T, (seq >> 8) as u8, seq as u8]);
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&ssrc.to_be_bytes());
    v.extend_from_slice(payload);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_header() {
        let d = wrap(7, 1, &[0x47, 0, 0]);
        assert!(looks_like_rtp(&d));
        let h = parse(&d).unwrap();
        assert_eq!((h.seq, h.ssrc, h.payload), (7, 1, 12..15));
    }

    #[test]
    fn ts_is_not_rtp() {
        assert!(!looks_like_rtp(&[0x47, 0x40, 0x00]));
        assert!(!looks_like_rtp(&[0x80, 96, 0]));
        assert!(!looks_like_rtp(&[]));
    }

    #[test]
    fn csrc_extension_and_padding() {
        // 2 CSRCs, extension of 1 word, 3 bytes padding.
        let mut d = vec![
            0x80 | 0x20 | 0x10 | 2,
            PT_MP2T,
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            9,
        ];
        d.extend_from_slice(&[0; 8]); // CSRC list
        d.extend_from_slice(&[0xBE, 0xDE, 0, 1, 1, 2, 3, 4]); // extension
        d.extend_from_slice(&[0x47, 1, 2]); // payload
        d.extend_from_slice(&[0, 0, 3]); // padding
        let h = parse(&d).unwrap();
        assert_eq!(&d[h.payload], &[0x47, 1, 2]);
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert_eq!(parse(&[0x80; 5]), Err(RtpError::TooShort));
        assert_eq!(parse(&[0x40; 12]), Err(RtpError::Version));
        // Extension claims more bytes than present.
        let mut d = vec![0x90, PT_MP2T, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        d.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        assert_eq!(parse(&d), Err(RtpError::Truncated));
        // Padding larger than the packet.
        let mut d = vec![0xA0, PT_MP2T, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        d.push(200);
        assert_eq!(parse(&d), Err(RtpError::Truncated));
    }

    #[test]
    fn counts_loss_reorder_and_wraparound() {
        let stats = RtpStats::default();
        let mut t = SeqTracker::default();
        let h = |seq| RtpHeader {
            seq,
            ssrc: 1,
            pt: PT_MP2T,
            marker: false,
            timestamp: 0,
            payload: 12..12,
        };
        for s in [65534u16, 65535, 0, 1] {
            t.observe(&h(s), &stats);
        }
        assert_eq!(stats.lost.get(), 0);
        t.observe(&h(5), &stats); // 2, 3, 4 missing
        assert_eq!(stats.lost.get(), 3);
        t.observe(&h(3), &stats); // late
        assert_eq!(stats.out_of_order.get(), 1);
        t.observe(&h(6), &stats); // still in order after the late one
        assert_eq!(stats.lost.get(), 3);
        t.observe(&h(20_000), &stats); // sender restarted: resync, not 20k losses
        assert_eq!((stats.lost.get(), stats.resyncs.get()), (3, 1));
    }
}
