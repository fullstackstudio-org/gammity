//! RTP depacketizers: H.264 (RFC 6184), H.265 (RFC 7798) and AAC (RFC 3640, AAC-hbr).
//!
//! Each one takes the payload of RTP packets in sequence order (with the marker bit, the
//! timestamp and whether packets were lost before this one) and yields access units. They are
//! bounded ([`MAX_AU_BYTES`], [`MAX_NALS`]) and never panic: malformed payloads are dropped
//! and counted.

use gammity_ts::es_mux::NalCodec;

/// Largest video access unit (a 4K IDR picture stays well below).
pub(crate) const MAX_AU_BYTES: usize = 16 * 1024 * 1024;
/// Most NAL units in one access unit.
pub(crate) const MAX_NALS: usize = 1024;
/// Largest AAC access unit (it must fit an ADTS frame).
const MAX_AAC_AU: usize = gammity_ts::es_mux::ADTS_MAX_PAYLOAD;

/// One RTP packet as the depacketizers see it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RtpIn<'a> {
    pub timestamp: u32,
    pub marker: bool,
    /// Packets were lost between the previous packet and this one.
    pub loss: bool,
    pub payload: &'a [u8],
}

/// A complete video access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VideoAu {
    pub timestamp: u32,
    pub nals: Vec<Vec<u8>>,
    /// Parts of the access unit were lost.
    pub damaged: bool,
}

/// Depacketizes H.264 or H.265.
#[derive(Debug)]
pub(crate) struct VideoDepack {
    codec: NalCodec,
    donl: bool,
    timestamp: Option<u32>,
    nals: Vec<Vec<u8>>,
    bytes: usize,
    damaged: bool,
    /// A fragmented NAL unit being put together.
    fragment: Option<Vec<u8>>,
    /// Payloads that could not be used.
    pub malformed: u64,
}

impl VideoDepack {
    pub(crate) fn new(codec: NalCodec, donl: bool) -> Self {
        Self {
            codec,
            donl,
            timestamp: None,
            nals: Vec::new(),
            bytes: 0,
            damaged: false,
            fragment: None,
            malformed: 0,
        }
    }

    /// Feeds one packet; returns the access units it completes (a timestamp change completes
    /// the previous one even when its marker was lost).
    pub(crate) fn push(&mut self, p: &RtpIn<'_>, out: &mut Vec<VideoAu>) {
        if self.timestamp.is_some_and(|t| t != p.timestamp) {
            self.flush(out);
        }
        if p.loss && (self.fragment.take().is_some() || !self.nals.is_empty()) {
            self.damaged = true;
        }
        self.timestamp = Some(p.timestamp);
        let ok = match self.codec {
            NalCodec::H264 => self.h264(p.payload),
            NalCodec::H265 => self.h265(p.payload),
        };
        if !ok {
            self.malformed += 1;
            self.damaged = true;
        }
        if p.marker {
            self.flush(out);
        }
    }

    /// Emits the access unit collected so far.
    pub(crate) fn flush(&mut self, out: &mut Vec<VideoAu>) {
        self.fragment = None;
        let nals = std::mem::take(&mut self.nals);
        let damaged = std::mem::take(&mut self.damaged);
        self.bytes = 0;
        if let Some(timestamp) = self.timestamp.take()
            && !nals.is_empty()
        {
            out.push(VideoAu {
                timestamp,
                nals,
                damaged,
            });
        }
    }

    fn add(&mut self, nal: Vec<u8>) -> bool {
        if nal.is_empty() || self.nals.len() >= MAX_NALS || self.bytes + nal.len() > MAX_AU_BYTES {
            return false;
        }
        self.bytes += nal.len();
        self.nals.push(nal);
        true
    }

    fn h264(&mut self, payload: &[u8]) -> bool {
        let Some(&b0) = payload.first() else {
            return false;
        };
        match b0 & 0x1F {
            1..=23 => self.add(payload.to_vec()),
            24 => self.aggregate(&payload[1..], false),
            28 => {
                let Some(&fu) = payload.get(1) else {
                    return false;
                };
                let header = [(b0 & 0xE0) | (fu & 0x1F)];
                self.fragment_part(fu & 0x80 != 0, fu & 0x40 != 0, &header, &payload[2..])
            }
            // STAP-B, MTAP and FU-B only exist in interleaved mode, which cameras do not use.
            _ => false,
        }
    }

    fn h265(&mut self, payload: &[u8]) -> bool {
        let [b0, b1, ..] = *payload else {
            return false;
        };
        match (b0 >> 1) & 0x3F {
            0..=47 => self.add(payload.to_vec()),
            48 => self.aggregate(&payload[2..], self.donl),
            49 => {
                let Some(&fu) = payload.get(2) else {
                    return false;
                };
                let start = fu & 0x80 != 0;
                let mut data = &payload[3..];
                if self.donl && start {
                    let Some(rest) = data.get(2..) else {
                        return false;
                    };
                    data = rest;
                }
                let header = [(b0 & 0x81) | ((fu & 0x3F) << 1), b1];
                self.fragment_part(start, fu & 0x40 != 0, &header, data)
            }
            _ => false,
        }
    }

    /// STAP-A (H.264) / AP (H.265): 16-bit sizes, each followed by a NAL unit; H.265 with
    /// DONL has a 16-bit DONL before the first and an 8-bit DOND before the others.
    fn aggregate(&mut self, mut data: &[u8], donl: bool) -> bool {
        let mut first = true;
        while !data.is_empty() {
            if donl {
                let skip = if first { 2 } else { 1 };
                let Some(rest) = data.get(skip..) else {
                    return false;
                };
                data = rest;
            }
            first = false;
            let Some((size, rest)) = data.split_at_checked(2) else {
                return false;
            };
            let size = usize::from(u16::from_be_bytes([size[0], size[1]]));
            let Some((nal, rest)) = rest.split_at_checked(size) else {
                return false;
            };
            if !self.add(nal.to_vec()) {
                return false;
            }
            data = rest;
        }
        true
    }

    fn fragment_part(&mut self, start: bool, end: bool, header: &[u8], data: &[u8]) -> bool {
        if start {
            if self.fragment.is_some() {
                // The end of the previous fragment never came.
                self.damaged = true;
            }
            let mut f = Vec::with_capacity(header.len() + data.len() * 4);
            f.extend_from_slice(header);
            f.extend_from_slice(data);
            self.fragment = Some(f);
        } else {
            let Some(f) = self.fragment.as_mut() else {
                // A middle or end piece without its start (lost): ignore it.
                return true;
            };
            if f.len() + data.len() > MAX_AU_BYTES {
                self.fragment = None;
                return false;
            }
            f.extend_from_slice(data);
        }
        if end && let Some(f) = self.fragment.take() {
            return self.add(f);
        }
        true
    }
}

/// One AAC access unit and its RTP timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AudioAu {
    pub timestamp: u32,
    pub data: Vec<u8>,
}

/// Depacketizes RFC 3640 (`mpeg4-generic`, AAC-hbr/lbr): AU headers with sizes, then the
/// access units; an access unit larger than one packet comes in fragments with the same
/// timestamp.
#[derive(Debug)]
pub(crate) struct AacDepack {
    size_length: u32,
    index_length: u32,
    index_delta_length: u32,
    frame_samples: u32,
    /// A fragmented access unit: timestamp, expected size, data so far.
    fragment: Option<(u32, usize, Vec<u8>)>,
    pub malformed: u64,
}

impl AacDepack {
    pub(crate) fn new(
        size_length: u32,
        index_length: u32,
        index_delta_length: u32,
        frame_samples: u32,
    ) -> Self {
        Self {
            size_length,
            index_length,
            index_delta_length,
            frame_samples,
            fragment: None,
            malformed: 0,
        }
    }

    pub(crate) fn push(&mut self, p: &RtpIn<'_>, out: &mut Vec<AudioAu>) {
        if p.loss {
            self.fragment = None;
        }
        if !self.parse(p, out) {
            self.malformed += 1;
            self.fragment = None;
        }
    }

    fn parse(&mut self, p: &RtpIn<'_>, out: &mut Vec<AudioAu>) -> bool {
        let Some((len, rest)) = p.payload.split_at_checked(2) else {
            return false;
        };
        let header_bits = usize::from(u16::from_be_bytes([len[0], len[1]]));
        let header_bytes = header_bits.div_ceil(8);
        let Some((headers, mut data)) = rest.split_at_checked(header_bytes) else {
            return false;
        };
        let mut bits = Bits::new(headers);
        let mut sizes = Vec::new();
        let mut used = 0usize;
        while used < header_bits {
            let index_bits = if sizes.is_empty() {
                self.index_length
            } else {
                self.index_delta_length
            };
            let Some(size) = bits.read(self.size_length) else {
                return false;
            };
            if bits.read(index_bits).is_none() {
                return false;
            }
            used += (self.size_length + index_bits) as usize;
            sizes.push(size as usize);
            if sizes.len() > 64 {
                return false;
            }
        }

        // The continuation of a fragmented access unit (anything else means it is lost).
        if let Some((ts, size, mut buf)) = self.fragment.take()
            && ts == p.timestamp
            && sizes.len() == 1
        {
            buf.extend_from_slice(data);
            if buf.len() >= size || p.marker {
                buf.truncate(size);
                if buf.len() == size {
                    out.push(AudioAu {
                        timestamp: ts,
                        data: buf,
                    });
                }
            } else if buf.len() <= MAX_AAC_AU {
                self.fragment = Some((ts, size, buf));
            }
            return true;
        }

        let mut ts = p.timestamp;
        for (i, &size) in sizes.iter().enumerate() {
            if size == 0 || size > MAX_AAC_AU {
                return false;
            }
            if size > data.len() {
                // Only a single access unit may be fragmented.
                if i != 0 || sizes.len() != 1 {
                    return false;
                }
                self.fragment = Some((ts, size, data.to_vec()));
                return true;
            }
            let (au, rest) = data.split_at(size);
            out.push(AudioAu {
                timestamp: ts,
                data: au.to_vec(),
            });
            data = rest;
            ts = ts.wrapping_add(self.frame_samples);
        }
        true
    }
}

/// MSB-first bit reader over AU headers.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(ts: u32, marker: bool, payload: &[u8]) -> RtpIn<'_> {
        RtpIn {
            timestamp: ts,
            marker,
            loss: false,
            payload,
        }
    }

    #[test]
    fn h264_single_stap_a_and_fu_a() {
        let mut d = VideoDepack::new(NalCodec::H264, false);
        let mut out = Vec::new();
        // STAP-A with SPS and PPS.
        d.push(
            &pkt(1000, false, &[0x18, 0, 2, 0x67, 0x42, 0, 1, 0x68]),
            &mut out,
        );
        // FU-A carrying an IDR (type 5, NRI 3) in three pieces.
        d.push(&pkt(1000, false, &[0x7C, 0x85, 1, 2]), &mut out);
        d.push(&pkt(1000, false, &[0x7C, 0x05, 3]), &mut out);
        d.push(&pkt(1000, true, &[0x7C, 0x45, 4]), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].nals,
            vec![vec![0x67, 0x42], vec![0x68], vec![0x65, 1, 2, 3, 4]]
        );
        assert!(!out[0].damaged);
        // Single NAL units; the marker of the first is lost: the timestamp change ends it.
        d.push(&pkt(4600, false, &[0x41, 9]), &mut out);
        d.push(&pkt(8200, true, &[0x41, 8]), &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(
            (out[1].timestamp, &out[1].nals[0][..]),
            (4600, &[0x41, 9][..])
        );
    }

    #[test]
    fn h264_loss_marks_damage_and_drops_the_fragment() {
        let mut d = VideoDepack::new(NalCodec::H264, false);
        let mut out = Vec::new();
        d.push(&pkt(0, false, &[0x41, 1]), &mut out);
        d.push(&pkt(0, false, &[0x7C, 0x81, 1]), &mut out);
        // The end piece arrives after a loss: the fragment is gone.
        d.push(
            &RtpIn {
                loss: true,
                ..pkt(0, true, &[0x7C, 0x41, 2])
            },
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].nals, vec![vec![0x41, 1]]);
        assert!(out[0].damaged);
    }

    #[test]
    fn h265_ap_and_fu() {
        let mut d = VideoDepack::new(NalCodec::H265, false);
        let mut out = Vec::new();
        // AP (type 48) with VPS (32) and SPS (33).
        d.push(
            &pkt(7, false, &[48 << 1, 1, 0, 3, 64, 1, 0xAA, 0, 2, 66, 1]),
            &mut out,
        );
        // FU (type 49) of an IDR_W_RADL (19).
        d.push(&pkt(7, false, &[49 << 1, 1, 0x80 | 19, 1, 2]), &mut out);
        d.push(&pkt(7, true, &[49 << 1, 1, 0x40 | 19, 3]), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].nals,
            vec![vec![64, 1, 0xAA], vec![66, 1], vec![19 << 1, 1, 1, 2, 3]]
        );
        // With DONL: 2 bytes after the FU header of the start piece.
        let mut d = VideoDepack::new(NalCodec::H265, true);
        d.push(&pkt(9, true, &[49 << 1, 1, 0xC0 | 1, 0, 5, 0xEE]), &mut out);
        assert_eq!(out[1].nals, vec![vec![1 << 1, 1, 0xEE]]);
    }

    #[test]
    fn video_garbage_does_not_panic() {
        for codec in [NalCodec::H264, NalCodec::H265] {
            let mut d = VideoDepack::new(codec, true);
            let mut out = Vec::new();
            for p in [
                &[][..],
                &[0x18],
                &[0x18, 0xFF, 0xFF, 1],
                &[0x1C],
                &[0x1C, 0x40, 1],
                &[0x60, 1],
                &[48 << 1, 1, 0],
                &[49 << 1, 1],
                &[0xFF, 0xFF, 0xFF],
            ] {
                d.push(&pkt(1, true, p), &mut out);
            }
            assert!(d.malformed > 0);
        }
    }

    #[test]
    fn aac_hbr_multiple_and_fragmented_access_units() {
        // sizeLength 13, indexLength 3, indexDeltaLength 3.
        let mut d = AacDepack::new(13, 3, 3, 1024);
        let mut out = Vec::new();
        // Two AUs of 3 and 2 bytes: header length 32 bits.
        let h1 = (3u16 << 3).to_be_bytes();
        let h2 = (2u16 << 3).to_be_bytes();
        let p = [0, 32, h1[0], h1[1], h2[0], h2[1], 1, 2, 3, 4, 5];
        d.push(&pkt(48_000, true, &p), &mut out);
        assert_eq!(
            out,
            vec![
                AudioAu {
                    timestamp: 48_000,
                    data: vec![1, 2, 3]
                },
                AudioAu {
                    timestamp: 49_024,
                    data: vec![4, 5]
                }
            ]
        );
        // One AU of 5 bytes in two fragments.
        let h = (5u16 << 3).to_be_bytes();
        d.push(&pkt(50_000, false, &[0, 16, h[0], h[1], 9, 8, 7]), &mut out);
        assert_eq!(out.len(), 2);
        d.push(&pkt(50_000, true, &[0, 16, h[0], h[1], 6, 5]), &mut out);
        assert_eq!(out[2].data, vec![9, 8, 7, 6, 5]);

        // Hostile: sizes beyond the data, truncated headers.
        for p in [
            &[][..],
            &[0],
            &[0, 200, 1],
            &[0, 16, 0xFF, 0xFF, 1],
            &[0, 32, 0, 8],
        ] {
            d.push(&pkt(1, true, p), &mut out);
        }
        assert!(d.malformed >= 3);
    }
}
