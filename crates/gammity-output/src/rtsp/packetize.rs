//! RTP packetisers (RFC 3550 headers) for the payload formats of RTSP play:
//!
//! - **H.264** (RFC 6184, packetization-mode 1): a NAL unit that fits goes as a single NAL
//!   unit packet, a larger one as FU-A fragments.
//! - **H.265** (RFC 7798): single NAL unit packets and FU fragments (type 49).
//! - **AAC** (RFC 3640, `mpeg4-generic`, AAC-hbr): one access unit per packet with a
//!   16-bit AU header (13-bit size, 3-bit index); an access unit larger than a packet is
//!   fragmented, every fragment carrying the header of the whole unit.
//! - **Opus** (RFC 7587) and **G.711** (RFC 3551, PCMU/PCMA): one frame per packet, no
//!   payload header ([`Packetizer::frame`]).
//!
//! The marker bit is set on the last packet of a video access unit and of an AAC access unit
//! (RFC 3640); Opus and G.711 never set it.

/// Largest RTP payload (fits a 1500-byte MTU with IP, UDP and RTP headers, and the 4-byte
/// interleaved header over TCP).
pub(crate) const MAX_PAYLOAD: usize = 1400;
/// Size of the RTP header without CSRCs or extensions.
pub(crate) const RTP_HEADER: usize = 12;

/// The RTP state of one track of one player: payload type, SSRC and sequence number.
#[derive(Debug, Clone)]
pub(crate) struct Packetizer {
    pub(crate) payload_type: u8,
    pub(crate) ssrc: u32,
    pub(crate) seq: u16,
    /// Packets written.
    pub(crate) packets: u32,
    /// Payload bytes written (for RTCP sender reports).
    pub(crate) octets: u32,
    /// The packet being built (kept, so building a packet does not allocate).
    buf: Vec<u8>,
}

impl Packetizer {
    pub(crate) fn new(payload_type: u8, ssrc: u32, seq: u16) -> Self {
        Self {
            payload_type,
            ssrc,
            seq,
            packets: 0,
            octets: 0,
            buf: Vec::with_capacity(RTP_HEADER + MAX_PAYLOAD + 4),
        }
    }

    /// Writes one RTP packet (header and the payload parts) through `emit`.
    fn packet(
        &mut self,
        marker: bool,
        timestamp: u32,
        parts: &[&[u8]],
        emit: &mut dyn FnMut(&[u8]),
    ) {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let buf = &mut self.buf;
        buf.clear();
        buf.push(0x80);
        buf.push((u8::from(marker) << 7) | (self.payload_type & 0x7f));
        buf.extend_from_slice(&self.seq.to_be_bytes());
        buf.extend_from_slice(&timestamp.to_be_bytes());
        buf.extend_from_slice(&self.ssrc.to_be_bytes());
        for p in parts {
            buf.extend_from_slice(p);
        }
        self.seq = self.seq.wrapping_add(1);
        self.packets = self.packets.wrapping_add(1);
        self.octets = self
            .octets
            .wrapping_add(u32::try_from(len).unwrap_or(u32::MAX));
        emit(&self.buf);
    }

    /// An H.264 access unit (its NAL units, without start codes or lengths).
    pub(crate) fn h264<'a>(
        &mut self,
        timestamp: u32,
        nals: impl Iterator<Item = &'a [u8]>,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        let nals: Vec<&[u8]> = nals.filter(|n| !n.is_empty()).collect();
        for (i, nal) in nals.iter().enumerate() {
            let last = i + 1 == nals.len();
            if nal.len() <= MAX_PAYLOAD {
                self.packet(last, timestamp, &[nal], emit);
                continue;
            }
            let header = nal[0];
            let indicator = (header & 0xE0) | 28;
            let kind = header & 0x1F;
            let body = &nal[1..];
            let chunks = body.chunks(MAX_PAYLOAD - 2);
            let count = chunks.len();
            for (k, chunk) in chunks.enumerate() {
                let start = if k == 0 { 0x80 } else { 0 };
                let end = if k + 1 == count { 0x40 } else { 0 };
                let fu = [indicator, start | end | kind];
                self.packet(last && k + 1 == count, timestamp, &[&fu, chunk], emit);
            }
        }
    }

    /// An H.265 access unit (its NAL units, without start codes or lengths).
    pub(crate) fn h265<'a>(
        &mut self,
        timestamp: u32,
        nals: impl Iterator<Item = &'a [u8]>,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        let nals: Vec<&[u8]> = nals.filter(|n| n.len() >= 2).collect();
        for (i, nal) in nals.iter().enumerate() {
            let last = i + 1 == nals.len();
            if nal.len() <= MAX_PAYLOAD {
                self.packet(last, timestamp, &[nal], emit);
                continue;
            }
            let kind = (nal[0] >> 1) & 0x3F;
            // Payload header: F and LayerId high bit from the NAL header, type 49, then the
            // rest of the NAL header (LayerId low bits and TID).
            let payload_header = [(nal[0] & 0x81) | (49 << 1), nal[1]];
            let body = &nal[2..];
            let chunks = body.chunks(MAX_PAYLOAD - 3);
            let count = chunks.len();
            for (k, chunk) in chunks.enumerate() {
                let start = if k == 0 { 0x80 } else { 0 };
                let end = if k + 1 == count { 0x40 } else { 0 };
                let fu = [payload_header[0], payload_header[1], start | end | kind];
                self.packet(last && k + 1 == count, timestamp, &[&fu, chunk], emit);
            }
        }
    }

    /// One AAC access unit (raw, without ADTS header). Units of 8 KiB and more cannot be
    /// described by a 13-bit size and are dropped.
    pub(crate) fn aac(&mut self, timestamp: u32, au: &[u8], emit: &mut dyn FnMut(&[u8])) {
        let Ok(size) = u16::try_from(au.len()) else {
            return;
        };
        if au.is_empty() || size >= 1 << 13 {
            return;
        }
        // AU-headers-length (16 bits) and one AU header: size (13 bits), index 0 (3 bits).
        let headers = [0x00, 0x10, (size >> 5) as u8, ((size & 0x1F) << 3) as u8];
        let chunks = au.chunks(MAX_PAYLOAD - headers.len());
        let count = chunks.len();
        for (k, chunk) in chunks.enumerate() {
            self.packet(k + 1 == count, timestamp, &[&headers, chunk], emit);
        }
    }

    /// One frame as one packet without payload header (Opus, G.711). Frames larger than a
    /// packet are dropped (neither format fragments).
    pub(crate) fn frame(&mut self, timestamp: u32, frame: &[u8], emit: &mut dyn FnMut(&[u8])) {
        if frame.is_empty() || frame.len() > MAX_PAYLOAD {
            return;
        }
        self.packet(false, timestamp, &[frame], emit);
    }
}

/// An RTP packet's header fields (for tests).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RtpHeader {
    pub(crate) marker: bool,
    pub(crate) payload_type: u8,
    pub(crate) seq: u16,
    pub(crate) timestamp: u32,
    pub(crate) ssrc: u32,
}

/// Parses the fixed RTP header (`None` when it is not RTP version 2 or too short).
#[cfg(test)]
pub(crate) fn parse_rtp(packet: &[u8]) -> Option<(RtpHeader, &[u8])> {
    let h = packet.get(..RTP_HEADER)?;
    if h[0] >> 6 != 2 {
        return None;
    }
    let csrc = usize::from(h[0] & 0x0F) * 4;
    let payload = packet.get(RTP_HEADER + csrc..)?;
    Some((
        RtpHeader {
            marker: h[1] & 0x80 != 0,
            payload_type: h[1] & 0x7F,
            seq: u16::from_be_bytes([h[2], h[3]]),
            timestamp: u32::from_be_bytes([h[4], h[5], h[6], h[7]]),
            ssrc: u32::from_be_bytes([h[8], h[9], h[10], h[11]]),
        },
        payload,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(f: impl FnOnce(&mut Packetizer, &mut dyn FnMut(&[u8]))) -> Vec<Vec<u8>> {
        let mut p = Packetizer::new(96, 0x1122_3344, 0xFFFE);
        let mut out = Vec::new();
        f(&mut p, &mut |pkt: &[u8]| out.push(pkt.to_vec()));
        out
    }

    /// Reassembles H.264 NAL units from single NAL and FU-A packets (RFC 6184 5.6, 5.8).
    fn depacketize_h264(packets: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut nals = Vec::new();
        let mut fu: Option<Vec<u8>> = None;
        for p in packets {
            let (_, payload) = parse_rtp(p).unwrap();
            match payload[0] & 0x1F {
                28 => {
                    let (ind, hdr) = (payload[0], payload[1]);
                    if hdr & 0x80 != 0 {
                        fu = Some(vec![(ind & 0xE0) | (hdr & 0x1F)]);
                    }
                    fu.as_mut().unwrap().extend_from_slice(&payload[2..]);
                    if hdr & 0x40 != 0 {
                        nals.push(fu.take().unwrap());
                    }
                }
                1..=23 => nals.push(payload.to_vec()),
                t => panic!("unexpected type {t}"),
            }
        }
        nals
    }

    #[test]
    fn h264_single_nal_units_and_fu_a() {
        let sps = vec![0x67, 0x64, 0x00, 0x1F, 0xAC];
        let mut idr = vec![0x65];
        idr.extend((0..4000u32).map(|i| i as u8));
        let nals = [sps.clone(), idr.clone()];
        let packets = collect(|p, emit| p.h264(9000, nals.iter().map(Vec::as_slice), emit));
        // SPS alone, then the IDR in three fragments.
        assert_eq!(packets.len(), 4);
        let headers: Vec<RtpHeader> = packets.iter().map(|p| parse_rtp(p).unwrap().0).collect();
        assert_eq!(
            headers.iter().map(|h| h.seq).collect::<Vec<_>>(),
            vec![0xFFFE, 0xFFFF, 0, 1]
        );
        assert!(
            headers
                .iter()
                .all(|h| h.timestamp == 9000 && h.ssrc == 0x1122_3344)
        );
        assert_eq!(
            headers.iter().map(|h| h.marker).collect::<Vec<_>>(),
            vec![false, false, false, true]
        );
        // RFC 6184 5.8: FU indicator keeps F and NRI, type 28; the FU header has S on the
        // first, E on the last fragment and the original type.
        let first = parse_rtp(&packets[1]).unwrap().1;
        assert_eq!((first[0], first[1]), (0x60 | 28, 0x80 | 5));
        let last = parse_rtp(&packets[3]).unwrap().1;
        assert_eq!(last[1], 0x40 | 5);
        assert!(packets.iter().all(|p| p.len() <= RTP_HEADER + MAX_PAYLOAD));
        assert_eq!(depacketize_h264(&packets), vec![sps, idr]);
    }

    #[test]
    fn h265_fragmentation_units() {
        // An IDR_W_RADL (type 19) NAL unit: header 0x26 0x01.
        let mut idr = vec![0x26, 0x01];
        idr.extend((0..3000u32).map(|i| (i * 7) as u8));
        let packets = collect(|p, emit| p.h265(1, std::iter::once(idr.as_slice()), emit));
        assert_eq!(packets.len(), 3);
        let mut rebuilt = Vec::new();
        for (k, p) in packets.iter().enumerate() {
            let (h, payload) = parse_rtp(p).unwrap();
            // RFC 7798 4.4.3: payload header type 49, FU header S/E and type 19.
            assert_eq!((payload[0] >> 1) & 0x3F, 49);
            assert_eq!(payload[1], 0x01);
            assert_eq!(payload[2] & 0x3F, 19);
            assert_eq!(payload[2] & 0x80 != 0, k == 0);
            assert_eq!(payload[2] & 0x40 != 0, k == 2);
            assert_eq!(h.marker, k == 2);
            if k == 0 {
                rebuilt.extend_from_slice(&[(payload[0] & 0x81) | (19 << 1), payload[1]]);
            }
            rebuilt.extend_from_slice(&payload[3..]);
        }
        assert_eq!(rebuilt, idr);
        // A small NAL unit is one packet, as it is.
        let small = [0x40, 0x01, 0x0C];
        let p = collect(|p, emit| p.h265(1, std::iter::once(&small[..]), emit));
        assert_eq!(parse_rtp(&p[0]).unwrap().1, &small);
    }

    #[test]
    fn aac_hbr_headers_and_fragments() {
        let au = vec![0x21; 300];
        let packets = collect(|p, emit| p.aac(1024, &au, emit));
        assert_eq!(packets.len(), 1);
        let (h, payload) = parse_rtp(&packets[0]).unwrap();
        assert!(h.marker);
        // AU-headers-length 16 bits; size 300 << 3 | index 0.
        assert_eq!(
            &payload[..4],
            &[0x00, 0x10, (300 >> 5) as u8, ((300 & 0x1F) << 3) as u8]
        );
        assert_eq!(&payload[4..], &au[..]);
        // A large unit is fragmented; each fragment carries the header of the whole unit
        // and only the last has the marker.
        let big = vec![0x42; 3000];
        let packets = collect(|p, emit| p.aac(2048, &big, emit));
        assert_eq!(packets.len(), 3);
        let mut rebuilt = Vec::new();
        for (k, p) in packets.iter().enumerate() {
            let (h, payload) = parse_rtp(p).unwrap();
            assert_eq!(h.marker, k == 2);
            let size = (u16::from(payload[2]) << 5) | u16::from(payload[3] >> 3);
            assert_eq!(size, 3000);
            rebuilt.extend_from_slice(&payload[4..]);
        }
        assert_eq!(rebuilt, big);
        assert!(collect(|p, emit| p.aac(0, &vec![0; 8192], emit)).is_empty());
        assert!(collect(|p, emit| p.aac(0, &[], emit)).is_empty());
    }

    #[test]
    fn opus_and_g711_frames_are_one_packet_each() {
        let opus = [0xFC, 0xFF, 0xFE];
        let packets = collect(|p, emit| {
            p.frame(960, &opus, emit);
            p.frame(1920, &[0xD5; 160], emit);
            p.frame(0, &[0; MAX_PAYLOAD + 1], emit);
        });
        assert_eq!(packets.len(), 2);
        let (h, payload) = parse_rtp(&packets[0]).unwrap();
        assert!(!h.marker);
        assert_eq!((h.timestamp, payload), (960, &opus[..]));
        assert_eq!(parse_rtp(&packets[1]).unwrap().1.len(), 160);
    }

    #[test]
    fn counters_follow_the_packets() {
        let mut p = Packetizer::new(97, 1, 0);
        p.frame(0, &[1, 2, 3], &mut |_| {});
        p.aac(0, &[9; 10], &mut |_| {});
        assert_eq!((p.packets, p.octets, p.seq), (2, 3 + 14, 2));
    }

    #[test]
    fn rtp_parse_rejects_garbage() {
        assert!(parse_rtp(&[0x80; 11]).is_none());
        assert!(parse_rtp(&[0x40; 12]).is_none());
        let mut csrc = vec![0x8F; 12];
        csrc[0] = 0x8F;
        assert!(parse_rtp(&csrc).is_none());
    }
}
