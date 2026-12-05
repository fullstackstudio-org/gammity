//! Keyframe detection for H.264, HEVC, MPEG-1/2 video and AV1, working packet by packet.
//!
//! [`KeyframeScanner`] is fed the TS packets of one video PID. At every PES start
//! (`payload_unit_start_indicator`) it skips the PES header and scans the elementary stream
//! for start codes (`00 00 01`), also when a start code or the bytes after it are split over
//! packets. The first picture of the PES decides the verdict:
//!
//! - H.264: an IDR slice (NAL type 5) is a keyframe. Parameter sets (NAL 7, 8), a recovery
//!   point SEI and a non-IDR I picture after both an SPS and a PPS are reported as hints.
//! - HEVC: an IRAP picture (NAL types 16..=23: BLA, IDR, CRA) is a keyframe. VPS/SPS/PPS
//!   (NAL 32..=34) and a recovery point SEI are hints. CRA and BLA pictures are NAL types,
//!   so HEVC needs no slice header rule.
//!
//! A recovery point SEI (payload type 6) may be any message of an SEI NAL unit: broadcast
//! encoders often send it after a buffering period. The scanner walks every `sei_message()`
//! of the SEI NAL units before the first picture (payload type and size with their `0xFF`
//! continuation bytes, emulation prevention bytes removed, across packet boundaries) and
//! skips the payloads by count, so the walk needs no buffer.
//! - MPEG-1/2 video: a picture header (start code `00 00 01 00`) with `picture_coding_type`
//!   I is a keyframe; a sequence header (`0xB3`) is the parameter set hint.
//! - AV1 (the start-code format of the AOM "Carriage of AV1 in MPEG-2 TS", [`crate::av1`]):
//!   the first frame or frame header OBU decides; `show_existing_frame` 0 and `frame_type`
//!   `KEY_FRAME` is a keyframe. A sequence header OBU is the parameter set hint.
//!
//! The adaptation field's `random_access_indicator` of the packets before the verdict is
//! passed on as a hint too. The scanner keeps only fixed-size state and never allocates.
//! It assumes a PES starts a new access unit (true for broadcast and ffmpeg output); a PES
//! that carries several pictures is judged by its first one.

use crate::packet::TsPacket;
use crate::pes::{PES_FIXED_HEADER_LEN, PesHeader, stream_id};
use crate::psi::pmt::Codec;

/// Video coding understood by the scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
    /// MPEG-1 or MPEG-2 video.
    Mpeg2,
    /// AV1 in the AOM start-code format.
    Av1,
}

impl VideoCodec {
    /// The scanner codec of a PMT stream: [`VideoCodec::from_codec`], and AV1 (which
    /// [`Codec`] does not name, see [`crate::psi::pmt::PmtStream::is_av1`]).
    #[must_use]
    pub fn from_stream(stream: &crate::psi::pmt::PmtStream) -> Option<Self> {
        if stream.is_av1() {
            return Some(Self::Av1);
        }
        Self::from_codec(stream.codec())
    }

    /// The scanner codec for a PMT codec, if it is supported.
    #[must_use]
    pub fn from_codec(codec: Codec) -> Option<Self> {
        match codec {
            Codec::H264 => Some(Self::H264),
            Codec::Hevc => Some(Self::Hevc),
            Codec::Mpeg1Video | Codec::Mpeg2Video => Some(Self::Mpeg2),
            _ => None,
        }
    }
}

/// The verdict for the first picture of one PES packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// Index (counting from 0, in the order fed to the scanner) of the TS packet that
    /// started the PES.
    pub pes_start_packet: u64,
    /// PTS of the PES, if its header was complete in the first packet.
    pub pts: Option<u64>,
    /// The picture is an IDR (H.264), IRAP (HEVC) or I picture (MPEG-2).
    pub keyframe: bool,
    /// Parameter sets (SPS/VPS/PPS, MPEG-2 sequence header) came before the picture.
    pub parameter_sets: bool,
    /// A recovery point SEI came before the picture (H.264/HEVC).
    pub recovery_point: bool,
    /// A packet of the PES (up to the picture) had `random_access_indicator` set.
    pub random_access_indicator: bool,
    /// H.264: the picture is a non-IDR I picture (its first slice has `first_mb_in_slice` 0
    /// and `slice_type` 2 or 7) that came after both an SPS and a PPS in the PES.
    pub intra: bool,
}

impl FrameInfo {
    /// Whether decoding can start here: a keyframe, a recovery point with parameter sets, or
    /// an H.264 I picture with its SPS and PPS that the muxer marked with
    /// `random_access_indicator`.
    ///
    /// The last rule is for streams that start their GOPs with I pictures instead of IDR
    /// pictures. An I picture alone is not enough: later pictures may still reference
    /// pictures before it (more reference frames, an open GOP), and encoders send plain I
    /// pictures inside a GOP too. The SPS and PPS repeated in front of it and the muxer's
    /// random access indicator are the two signals that encoder and muxer meant it as an
    /// entry point (ETSI TS 101 154 asks muxers to set the indicator only at random access
    /// points); the leading pictures of an open GOP are what a splice drops anyway.
    #[must_use]
    pub fn is_random_access_point(&self) -> bool {
        self.keyframe
            || (self.recovery_point && self.parameter_sets)
            || (self.intra && self.random_access_indicator)
    }
}

/// Start code window value after `00 00 01`.
const START_CODE: u32 = 0x00_0001;
/// Window value that cannot be (part of) a start code.
const WINDOW_RESET: u32 = 0x00FF_FFFF;
/// Most bytes after a start code the scanner looks at: an AV1 OBU header with its extension,
/// an `obu_size` of up to eight bytes and the first payload byte.
const UNIT_MAX: usize = 11;
/// SEI payload type of a recovery point (H.264 and HEVC).
const SEI_RECOVERY_POINT: u32 = 6;

/// Where a [`SeiWalker`] is in a `sei_message()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeiField {
    /// `payload_type`; `0xFF` bytes add 255.
    Type,
    /// `payload_size`; `0xFF` bytes add 255.
    Size,
    /// Payload bytes still to skip.
    Payload,
}

/// Walks the `sei_message()`s of one SEI NAL unit byte by byte (the bytes after the NAL
/// header), with fixed-size state. It works on the RBSP: an emulation prevention byte (`03`
/// after `00 00`) is dropped and not counted in a payload size.
///
/// The `00 00 01` of the next start code is fed in too before the scanner sees it; those
/// bytes cannot complete a recovery point type (a type is 255 * n plus its last byte), and
/// neither can the RBSP trailing bits (`0x80`).
#[derive(Debug, Clone, Copy)]
struct SeiWalker {
    field: SeiField,
    /// The payload type or size read so far, or the payload bytes left to skip.
    value: u32,
    /// Zero bytes in a row just before this byte (for emulation prevention).
    zeros: u8,
}

impl SeiWalker {
    const fn new() -> Self {
        Self {
            field: SeiField::Type,
            value: 0,
            zeros: 0,
        }
    }

    /// Feeds the next byte of the NAL unit; returns `true` when it ends the `payload_type`
    /// of a recovery point.
    fn push(&mut self, b: u8) -> bool {
        if self.zeros >= 2 && b == 0x03 {
            self.zeros = 0;
            return false;
        }
        self.zeros = if b == 0 {
            self.zeros.saturating_add(1)
        } else {
            0
        };
        match self.field {
            SeiField::Type | SeiField::Size => {
                self.value = self.value.saturating_add(u32::from(b));
                if b == 0xFF {
                    return false;
                }
                if self.field == SeiField::Type {
                    if self.value == SEI_RECOVERY_POINT {
                        return true;
                    }
                    self.field = SeiField::Size;
                    self.value = 0;
                } else {
                    self.field = if self.value == 0 {
                        SeiField::Type
                    } else {
                        SeiField::Payload
                    };
                }
            }
            SeiField::Payload => {
                self.value -= 1;
                if self.value == 0 {
                    self.field = SeiField::Type;
                }
            }
        }
        false
    }
}

/// The `slice_type` of an H.264 slice whose first slice header byte (after the NAL header)
/// is `b`, if its `first_mb_in_slice` is 0. Both are `ue(v)`: `first_mb_in_slice` 0 is the
/// single bit `1`, and every valid `slice_type` (0..=9, at most seven bits) fits in the rest
/// of the byte. The first byte of a NAL payload is never an emulation prevention byte.
fn h264_first_slice_type(b: u8) -> Option<u8> {
    if b & 0x80 == 0 {
        return None;
    }
    let bits = b << 1;
    let zeros = bits.leading_zeros();
    // The code is 2 * zeros + 1 bits long and must fit in the seven bits.
    if zeros > 3 {
        return None;
    }
    Some((bits >> (7 - 2 * zeros)) - 1)
}

/// Incremental keyframe scanner for one video PID (see the module documentation).
#[derive(Debug, Clone)]
pub struct KeyframeScanner {
    codec: VideoCodec,
    packets: u64,
    /// Whether the current PES is being scanned (a PES start was seen, no verdict yet).
    active: bool,
    /// Last three bytes of elementary stream data.
    window: u32,
    /// Bytes after the current start code, collected so far.
    unit: [u8; UNIT_MAX],
    /// Number of valid bytes in `unit`.
    unit_len: u8,
    /// Number of bytes `unit` needs before it can be judged (0: not collecting).
    unit_need: u8,
    /// PES header bytes seen so far (the first nine are kept in `header`).
    header_seen: u16,
    /// Total PES header length once known (0: not known yet).
    header_total: u16,
    header: [u8; PES_FIXED_HEADER_LEN],
    /// The walk over the current SEI NAL unit (H.264/HEVC), if one is being read.
    sei: Option<SeiWalker>,
    /// An H.264 SPS came before the picture in the current PES.
    sps: bool,
    /// An H.264 PPS came before the picture in the current PES.
    pps: bool,
    current: FrameInfo,
}

impl KeyframeScanner {
    /// Creates a scanner for `codec`.
    #[must_use]
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            packets: 0,
            active: false,
            window: WINDOW_RESET,
            unit: [0; UNIT_MAX],
            unit_len: 0,
            unit_need: 0,
            header_seen: 0,
            header_total: 0,
            header: [0; PES_FIXED_HEADER_LEN],
            sei: None,
            sps: false,
            pps: false,
            current: FrameInfo {
                pes_start_packet: 0,
                pts: None,
                keyframe: false,
                parameter_sets: false,
                recovery_point: false,
                random_access_indicator: false,
                intra: false,
            },
        }
    }

    /// The codec this scanner looks for.
    #[must_use]
    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// Number of packets fed so far.
    #[must_use]
    pub fn packets(&self) -> u64 {
        self.packets
    }

    /// Feeds the next packet of the video PID. Returns the verdict for the current PES as
    /// soon as its first picture has been seen (at most once per PES).
    ///
    /// Scrambled packets end scanning of the current PES without a verdict.
    pub fn push(&mut self, packet: &TsPacket<'_>) -> Option<FrameInfo> {
        let index = self.packets;
        self.packets += 1;
        let rai = packet
            .adaptation_field()
            .is_some_and(|af| af.random_access());
        if packet.pusi() {
            self.start_pes(index, rai);
        } else if !self.active {
            return None;
        } else {
            self.current.random_access_indicator |= rai;
        }
        if packet.is_scrambled() {
            self.active = false;
            return None;
        }
        let payload = packet.payload()?;
        if packet.pusi() {
            self.current.pts = PesHeader::parse(payload).ok().and_then(|h| h.pts);
        }
        let es = self.skip_header(payload)?;
        if self.scan(es) {
            self.active = false;
            return Some(self.current);
        }
        None
    }

    fn start_pes(&mut self, index: u64, rai: bool) {
        self.active = true;
        self.window = WINDOW_RESET;
        self.unit_need = 0;
        self.unit_len = 0;
        self.header_seen = 0;
        self.header_total = 0;
        self.sei = None;
        self.sps = false;
        self.pps = false;
        self.current = FrameInfo {
            pes_start_packet: index,
            pts: None,
            keyframe: false,
            parameter_sets: false,
            recovery_point: false,
            random_access_indicator: rai,
            intra: false,
        };
    }

    /// Consumes PES header bytes from `payload` and returns the elementary stream bytes
    /// that follow, or `None` if the whole payload belongs to the header (or the PES is
    /// not valid).
    fn skip_header<'p>(&mut self, payload: &'p [u8]) -> Option<&'p [u8]> {
        let mut data = payload;
        while self.header_total == 0 || self.header_seen < self.header_total {
            if self.header_total != 0 {
                let left = usize::from(self.header_total - self.header_seen);
                let n = left.min(data.len());
                self.header_seen += n as u16;
                data = data.get(n..).unwrap_or_default();
                if self.header_seen < self.header_total {
                    return None;
                }
                break;
            }
            let (&b, rest) = data.split_first()?;
            data = rest;
            if let Some(slot) = self.header.get_mut(usize::from(self.header_seen)) {
                *slot = b;
            }
            self.header_seen += 1;
            match self.header_seen {
                3 if self.header[..3] != [0, 0, 1] => {
                    self.active = false;
                    return None;
                }
                6 if !stream_id::has_optional_header(self.header[3]) => {
                    self.header_total = 6;
                }
                9 => {
                    self.header_total = PES_FIXED_HEADER_LEN as u16 + u16::from(self.header[8]);
                }
                _ => {}
            }
        }
        (!data.is_empty()).then_some(data)
    }

    /// Scans elementary stream bytes; returns `true` once the verdict is known.
    fn scan(&mut self, data: &[u8]) -> bool {
        for &b in data {
            if self.unit_need > 0 {
                if let Some(slot) = self.unit.get_mut(usize::from(self.unit_len)) {
                    *slot = b;
                }
                self.unit_len += 1;
                if self.unit_len >= self.unit_need {
                    self.unit_need = 0;
                    if self.judge() {
                        return true;
                    }
                }
            } else if self.window == START_CODE {
                // A new NAL unit ends the SEI walk.
                self.sei = None;
                self.unit = [0; UNIT_MAX];
                self.unit[0] = b;
                self.unit_len = 1;
                self.unit_need = self.bytes_needed(b);
                if self.unit_need <= 1 {
                    self.unit_need = 0;
                    if self.judge() {
                        return true;
                    }
                }
            } else if let Some(sei) = &mut self.sei
                && sei.push(b)
            {
                self.current.recovery_point = true;
                self.sei = None;
            }
            self.window = ((self.window << 8) | u32::from(b)) & 0x00FF_FFFF;
        }
        false
    }

    /// How many bytes after the start code are needed to judge a unit that begins with `b`.
    fn bytes_needed(&self, b: u8) -> u8 {
        match self.codec {
            // NAL header, plus the first slice header byte of a non-IDR slice.
            VideoCodec::H264 if b & 0x1F == 1 => 2,
            VideoCodec::H264 => 1,
            // Two-byte NAL header (the SEI messages are walked after it).
            VideoCodec::Hevc if (b >> 1) & 0x3F == 39 => 2,
            VideoCodec::Hevc => 1,
            // Picture start code value plus temporal_reference / picture_coding_type.
            VideoCodec::Mpeg2 if b == 0x00 => 3,
            VideoCodec::Mpeg2 => 1,
            // A frame or frame header OBU: up to the first payload byte.
            VideoCodec::Av1 if matches!((b >> 3) & 0x0F, 3 | 6) => UNIT_MAX as u8,
            VideoCodec::Av1 => 1,
        }
    }

    /// The first payload byte of the AV1 OBU in `unit` (header, optional extension, optional
    /// `obu_size`).
    fn av1_payload_byte(&self) -> Option<u8> {
        let header = self.unit[0];
        let mut pos = 1 + usize::from(header & 0x04 != 0);
        if header & 0x02 != 0 {
            // obu_size: LEB128, at most eight bytes.
            let mut ended = false;
            for _ in 0..8 {
                let byte = *self.unit.get(pos)?;
                pos += 1;
                if byte & 0x80 == 0 {
                    ended = true;
                    break;
                }
            }
            if !ended {
                return None;
            }
        }
        self.unit.get(pos).copied()
    }

    /// Judges the collected unit; returns `true` if it was the first picture.
    fn judge(&mut self) -> bool {
        let [b0, b1, b2, ..] = self.unit;
        match self.codec {
            VideoCodec::H264 => match b0 & 0x1F {
                7 => {
                    self.current.parameter_sets = true;
                    self.sps = true;
                }
                8 => {
                    self.current.parameter_sets = true;
                    self.pps = true;
                }
                6 if !self.current.recovery_point => self.sei = Some(SeiWalker::new()),
                t @ 1..=5 => {
                    self.current.keyframe = t == 5;
                    self.current.intra = t == 1
                        && self.sps
                        && self.pps
                        && matches!(h264_first_slice_type(b1), Some(2 | 7));
                    return true;
                }
                _ => {}
            },
            VideoCodec::Hevc => match (b0 >> 1) & 0x3F {
                32..=34 => self.current.parameter_sets = true,
                39 if !self.current.recovery_point => self.sei = Some(SeiWalker::new()),
                t @ 0..=31 => {
                    self.current.keyframe = (16..=23).contains(&t);
                    return true;
                }
                _ => {}
            },
            VideoCodec::Mpeg2 => match b0 {
                0xB3 => self.current.parameter_sets = true,
                0x00 => {
                    self.current.keyframe = (b2 >> 3) & 0x07 == 1;
                    return true;
                }
                _ => {}
            },
            VideoCodec::Av1 => match (b0 >> 3) & 0x0F {
                crate::av1::OBU_SEQUENCE_HEADER => self.current.parameter_sets = true,
                crate::av1::OBU_FRAME_HEADER | crate::av1::OBU_FRAME => {
                    // show_existing_frame 0 and frame_type KEY_FRAME (0).
                    self.current.keyframe = self.av1_payload_byte().is_some_and(|p| p & 0xE0 == 0);
                    return true;
                }
                _ => {}
            },
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{SYNC_BYTE, TS_PACKET_SIZE};

    /// Packetizes one PES (header + `es`) into TS packets of PID 0x100, with stuffing in an
    /// adaptation field of the last packet. `first_payload` limits the payload of the first
    /// packet so that headers and start codes can be split at chosen places.
    fn pes_packets(es: &[u8], first_payload: usize, rai: bool) -> Vec<[u8; TS_PACKET_SIZE]> {
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
        pes.extend_from_slice(&crate::pes::encode_timestamp(2, 3600));
        pes.extend_from_slice(es);
        let mut out = Vec::new();
        let mut rest = &pes[..];
        let mut first = true;
        while !rest.is_empty() {
            let room = if first { first_payload.min(184) } else { 184 };
            let n = room.min(rest.len());
            let mut p = [0xFFu8; TS_PACKET_SIZE];
            p[0] = SYNC_BYTE;
            p[1] = if first { 0x41 } else { 0x01 };
            p[2] = 0x00;
            let cc = (out.len() & 0x0F) as u8;
            let af_len = 184 - n;
            if af_len == 0 {
                p[3] = 0x10 | cc;
            } else {
                p[3] = 0x30 | cc;
                p[4] = (af_len - 1) as u8;
                if af_len > 1 {
                    p[5] = if first && rai { 0x40 } else { 0x00 };
                }
            }
            p[4 + af_len..].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            out.push(p);
            first = false;
        }
        out
    }

    fn run(codec: VideoCodec, packets: &[[u8; TS_PACKET_SIZE]]) -> Vec<FrameInfo> {
        let mut s = KeyframeScanner::new(codec);
        packets
            .iter()
            .filter_map(|p| s.push(&TsPacket::new(p)))
            .collect()
    }

    #[test]
    fn h264_idr_with_sps_and_split_start_codes() {
        let es = [
            &[0, 0, 0, 1, 0x09, 0xF0][..],
            &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F],
            &[0, 0, 1, 0x06, 0x06, 0x01, 0x80],
            &[0, 0, 1, 0x65, 0x88, 0x84],
        ]
        .concat();
        // Split the PES at every possible point of the first packet.
        for cut in 1..(14 + es.len()) {
            let frames = run(VideoCodec::H264, &pes_packets(&es, cut, true));
            assert_eq!(frames.len(), 1, "cut {cut}");
            let f = frames[0];
            assert!(
                f.keyframe && f.parameter_sets && f.recovery_point,
                "cut {cut}"
            );
            assert!(f.random_access_indicator);
            assert!(f.is_random_access_point());
            assert_eq!(f.pes_start_packet, 0);
            if cut >= 14 {
                assert_eq!(f.pts, Some(3600));
            }
        }
        let p_frame = [0, 0, 0, 1, 0x09, 0x30, 0, 0, 1, 0x41, 0x9A];
        let frames = run(VideoCodec::H264, &pes_packets(&p_frame, 184, false));
        assert!(!frames[0].keyframe && !frames[0].parameter_sets);
        assert!(!frames[0].is_random_access_point());
    }

    /// An H.264 SEI NAL unit (with start code) holding `messages` as `(payload type, RBSP
    /// payload)`, with emulation prevention bytes inserted and the RBSP trailing bits.
    fn h264_sei(messages: &[(u32, &[u8])]) -> Vec<u8> {
        let mut rbsp = Vec::new();
        for &(kind, payload) in messages {
            for value in [kind, payload.len() as u32] {
                let mut v = value;
                while v >= 255 {
                    rbsp.push(0xFF);
                    v -= 255;
                }
                rbsp.push(v as u8);
            }
            rbsp.extend_from_slice(payload);
        }
        rbsp.push(0x80);
        let mut out = vec![0, 0, 1, 0x06];
        let mut zeros = 0;
        for b in rbsp {
            if zeros >= 2 && b <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            out.push(b);
        }
        out
    }

    /// AUD, SPS, PPS, then `sei` and a non-IDR slice NAL with first slice byte `slice`.
    fn h264_au(sei: &[u8], slice: u8) -> Vec<u8> {
        [
            &[0, 0, 0, 1, 0x09, 0x10][..],
            &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28],
            &[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80],
            sei,
            &[0, 0, 1, 0x41, slice, 0x84, 0x21],
        ]
        .concat()
    }

    /// The SEI of the field stream: buffering_period first, recovery_point second.
    const BUFFERING_PERIOD: (u32, &[u8]) = (0, &[0x81, 0x2D, 0x5A, 0x40]);
    const RECOVERY_POINT: (u32, &[u8]) = (6, &[0x84]);
    const P_SLICE: u8 = 0x9A;
    const I_SLICE: u8 = 0x88;

    #[test]
    fn h264_recovery_point_after_buffering_period() {
        let es = h264_au(&h264_sei(&[BUFFERING_PERIOD, RECOVERY_POINT]), P_SLICE);
        // Split the PES at every possible point of the first packet.
        for cut in 1..(14 + es.len()) {
            let frames = run(VideoCodec::H264, &pes_packets(&es, cut, false));
            assert_eq!(frames.len(), 1, "cut {cut}");
            let f = frames[0];
            assert!(!f.keyframe && f.parameter_sets, "cut {cut}");
            assert!(f.recovery_point, "cut {cut}");
            assert!(f.is_random_access_point(), "cut {cut}");
        }
        // Without the recovery point there is no random access point.
        let es = h264_au(&h264_sei(&[BUFFERING_PERIOD]), P_SLICE);
        let f = run(VideoCodec::H264, &pes_packets(&es, 184, false))[0];
        assert!(!f.recovery_point && !f.is_random_access_point());
    }

    #[test]
    fn h264_recovery_point_after_emulation_prevention_bytes() {
        // A buffering period whose payload holds 00 00 01 (sent as 00 00 03 01): counted
        // without the emulation prevention byte, the recovery point comes right after it;
        // counted with it, the walker would lose the message boundaries.
        let sei = h264_sei(&[(0, &[0x00, 0x00, 0x01, 0x00]), RECOVERY_POINT]);
        assert_eq!(&sei[4..11], &[0x00, 0x04, 0x00, 0x00, 0x03, 0x01, 0x00]);
        let es = h264_au(&sei, P_SLICE);
        for cut in 1..(14 + es.len()) {
            let f = run(VideoCodec::H264, &pes_packets(&es, cut, false))[0];
            assert!(f.recovery_point, "cut {cut}");
        }
    }

    #[test]
    fn h264_recovery_point_after_long_user_data() {
        // Payload bytes that look like a recovery point type must not count: user data of
        // 300 bytes (size coded as FF 2D) full of 0x06, so the message spans two packets,
        // and a payload type above 255 (FF 07).
        let user_data = [0x06u8; 300];
        let only_user_data = h264_sei(&[(5, &user_data), (262, &[0x06, 0x06])]);
        let es = h264_au(&only_user_data, P_SLICE);
        let f = run(VideoCodec::H264, &pes_packets(&es, 184, false))[0];
        assert!(!f.recovery_point);
        // A first SEI NAL with only user data, then one with user data and the recovery point.
        let sei = [
            only_user_data,
            h264_sei(&[(5, &user_data), BUFFERING_PERIOD, RECOVERY_POINT]),
        ]
        .concat();
        let es = h264_au(&sei, P_SLICE);
        for cut in [1, 20, 60, 100, 184] {
            let frames = run(VideoCodec::H264, &pes_packets(&es, cut, false));
            assert_eq!(frames.len(), 1, "cut {cut}");
            assert!(frames[0].recovery_point, "cut {cut}");
            assert!(frames[0].is_random_access_point(), "cut {cut}");
        }
    }

    #[test]
    fn h264_first_slice_types() {
        // first_mb_in_slice 0, then slice_type 0 (1), 2 (011), 5 (00110), 7 (0001000),
        // 9 (0001010).
        assert_eq!(h264_first_slice_type(0b1100_0000), Some(0));
        assert_eq!(h264_first_slice_type(0b1011_0000), Some(2));
        assert_eq!(h264_first_slice_type(0b1001_1010), Some(5));
        assert_eq!(h264_first_slice_type(0b1000_1000), Some(7));
        assert_eq!(h264_first_slice_type(0b1000_1010), Some(9));
        // first_mb_in_slice not 0, and a slice_type code longer than seven bits.
        assert_eq!(h264_first_slice_type(0b0100_0000), None);
        assert_eq!(h264_first_slice_type(0b1000_0001), None);
    }

    #[test]
    fn h264_i_picture_with_parameter_sets_and_random_access_indicator() {
        // The field stream without its SEI: an I picture (slice_type 7, and 2) right after
        // SPS and PPS, marked by the muxer.
        for slice in [I_SLICE, 0xB0] {
            let es = h264_au(&[], slice);
            for cut in 1..(14 + es.len()) {
                let f = run(VideoCodec::H264, &pes_packets(&es, cut, true))[0];
                assert!(!f.keyframe && f.intra && !f.recovery_point, "cut {cut}");
                assert!(f.is_random_access_point(), "cut {cut}");
            }
            // Without the random access indicator it is not an entry point.
            let f = run(VideoCodec::H264, &pes_packets(&es, 184, false))[0];
            assert!(f.intra && !f.is_random_access_point());
        }
        // A P picture with parameter sets and the indicator is not one either.
        let f = run(
            VideoCodec::H264,
            &pes_packets(&h264_au(&[], P_SLICE), 184, true),
        )[0];
        assert!(!f.intra && !f.is_random_access_point());
        // Nor is an I picture without both parameter sets (here only a PPS).
        let es = [
            &[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80][..],
            &[0, 0, 1, 0x41, I_SLICE],
        ]
        .concat();
        let f = run(VideoCodec::H264, &pes_packets(&es, 184, true))[0];
        assert!(!f.intra && !f.is_random_access_point());
    }

    #[test]
    fn hevc_recovery_point_after_buffering_period() {
        // Prefix SEI (type 39, two-byte header) with buffering_period then recovery_point,
        // and a TRAIL_R picture.
        let mut sei = h264_sei(&[BUFFERING_PERIOD, RECOVERY_POINT]);
        sei.splice(3..4, [0x4E, 0x01]);
        let es = [
            &[0, 0, 0, 1, 0x42, 0x01, 0x01][..],
            &[0, 0, 0, 1, 0x44, 0x01, 0xC1],
            &sei,
            &[0, 0, 1, 0x02, 0x01, 0xD0],
        ]
        .concat();
        for cut in 1..(14 + es.len()) {
            let f = run(VideoCodec::Hevc, &pes_packets(&es, cut, false))[0];
            assert!(!f.keyframe && f.recovery_point, "cut {cut}");
            assert!(f.is_random_access_point(), "cut {cut}");
        }
    }

    #[test]
    fn hevc_irap() {
        // AUD, VPS, SPS, PPS, IDR_W_RADL (type 19).
        let es = [
            &[0, 0, 0, 1, 0x46, 0x01, 0x10][..],
            &[0, 0, 0, 1, 0x40, 0x01, 0x0C],
            &[0, 0, 0, 1, 0x42, 0x01, 0x01],
            &[0, 0, 0, 1, 0x44, 0x01, 0xC1],
            &[0, 0, 0, 1, 0x26, 0x01, 0xAF],
        ]
        .concat();
        for cut in 1..(14 + es.len()) {
            let f = run(VideoCodec::Hevc, &pes_packets(&es, cut, false))[0];
            assert!(f.keyframe && f.parameter_sets, "cut {cut}");
        }
        // TRAIL_R (type 1).
        let f = run(
            VideoCodec::Hevc,
            &pes_packets(&[0, 0, 1, 0x02, 0x01, 0xD0], 184, false),
        )[0];
        assert!(!f.keyframe);
    }

    #[test]
    fn mpeg2_picture_coding_type() {
        // Sequence header, GOP, I picture (coding type 1).
        let es = [
            &[0, 0, 1, 0xB3, 0x0B, 0x00, 0x90][..],
            &[0, 0, 1, 0xB8, 0x00, 0x08, 0x00, 0x00],
            &[0, 0, 1, 0x00, 0x00, 0x0F, 0xFF, 0xF8],
            &[0, 0, 1, 0x01, 0x12],
        ]
        .concat();
        for cut in 1..(14 + es.len()) {
            let f = run(VideoCodec::Mpeg2, &pes_packets(&es, cut, false))[0];
            assert!(f.keyframe && f.parameter_sets, "cut {cut}");
        }
        // P picture: temporal_reference 3, coding type 2.
        let f = run(
            VideoCodec::Mpeg2,
            &pes_packets(&[0, 0, 1, 0x00, 0x00, 0xD0, 0, 0], 184, false),
        )[0];
        assert!(!f.keyframe);
    }

    #[test]
    fn packets_before_the_first_pes_and_scrambled_packets_are_ignored() {
        let es = [0, 0, 1, 0x65, 0x88];
        let mut packets = pes_packets(&es, 184, false);
        // A continuation packet first: no PES start seen yet.
        let mut cont = packets[0];
        cont[1] = 0x01;
        packets.insert(0, cont);
        let frames = run(VideoCodec::H264, &packets);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].pes_start_packet, 1);

        let mut scrambled = pes_packets(&es, 184, false);
        scrambled[0][3] |= 0x80;
        assert!(run(VideoCodec::H264, &scrambled).is_empty());
    }

    /// A temporal unit in the TS start-code format: a sequence header (when `seq`) and a frame
    /// OBU of 200 bytes (two-byte `obu_size`) whose payload starts with `first`.
    fn av1_tu(seq: bool, first: u8) -> Vec<u8> {
        let mut section5 = Vec::new();
        if seq {
            section5.extend_from_slice(&[
                0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
            ]);
        }
        let mut payload = vec![first];
        payload.resize(200, 0x55);
        crate::av1::write_obu(&[0x32], &payload, &mut section5);
        let obus = crate::av1::parse_obus(&section5).unwrap();
        let mut out = Vec::new();
        crate::av1::to_start_code(&obus, &mut out);
        out
    }

    #[test]
    fn av1_key_frame_with_sequence_header_and_split_start_codes() {
        let es = av1_tu(true, 0x10);
        for cut in 1..(14 + 40) {
            let frames = run(VideoCodec::Av1, &pes_packets(&es, cut, false));
            assert_eq!(frames.len(), 1, "cut {cut}");
            assert!(frames[0].keyframe && frames[0].parameter_sets, "cut {cut}");
        }
        // An inter frame (frame_type 1), and a shown existing frame.
        let f = run(
            VideoCodec::Av1,
            &pes_packets(&av1_tu(false, 0x20), 184, false),
        )[0];
        assert!(!f.keyframe && !f.parameter_sets);
        let f = run(
            VideoCodec::Av1,
            &pes_packets(&av1_tu(false, 0x80), 184, false),
        )[0];
        assert!(!f.keyframe);
        // A key frame without a sequence header in the same PES.
        let f = run(
            VideoCodec::Av1,
            &pes_packets(&av1_tu(false, 0x10), 184, false),
        )[0];
        assert!(f.keyframe && !f.parameter_sets);
    }

    #[test]
    fn av1_streams_map_by_their_registration() {
        use crate::descriptor::Descriptor;
        let mut stream = crate::psi::pmt::PmtStream {
            stream_type: 0x06,
            pid: 0x100,
            descriptors: vec![Descriptor {
                tag: 0x05,
                data: b"AV01".to_vec(),
            }],
        };
        assert_eq!(VideoCodec::from_stream(&stream), Some(VideoCodec::Av1));
        stream.descriptors.clear();
        assert_eq!(VideoCodec::from_stream(&stream), None);
        stream.stream_type = 0x1B;
        assert_eq!(VideoCodec::from_stream(&stream), Some(VideoCodec::H264));
    }

    #[test]
    fn codec_mapping() {
        assert_eq!(VideoCodec::from_codec(Codec::H264), Some(VideoCodec::H264));
        assert_eq!(
            VideoCodec::from_codec(Codec::Mpeg1Video),
            Some(VideoCodec::Mpeg2)
        );
        assert_eq!(VideoCodec::from_codec(Codec::AacAdts), None);
    }
}
