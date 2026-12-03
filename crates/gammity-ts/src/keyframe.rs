//! Keyframe detection for H.264, HEVC, MPEG-1/2 video and AV1, working packet by packet.
//!
//! [`KeyframeScanner`] is fed the TS packets of one video PID. At every PES start
//! (`payload_unit_start_indicator`) it skips the PES header and scans the elementary stream
//! for start codes (`00 00 01`), also when a start code or the bytes after it are split over
//! packets. The first picture of the PES decides the verdict:
//!
//! - H.264: an IDR slice (NAL type 5) is a keyframe. Sequence parameter sets (NAL 7) and a
//!   recovery point SEI (payload type 6 as the first SEI message) are reported as hints.
//! - HEVC: an IRAP picture (NAL types 16..=23: BLA, IDR, CRA) is a keyframe. VPS/SPS/PPS
//!   (NAL 32..=34) and a recovery point SEI are hints.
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
}

impl FrameInfo {
    /// Whether decoding can start here: a keyframe, or a recovery point with parameter sets.
    #[must_use]
    pub fn is_random_access_point(&self) -> bool {
        self.keyframe || (self.recovery_point && self.parameter_sets)
    }
}

/// Start code window value after `00 00 01`.
const START_CODE: u32 = 0x00_0001;
/// Window value that cannot be (part of) a start code.
const WINDOW_RESET: u32 = 0x00FF_FFFF;
/// Most bytes after a start code the scanner looks at: an AV1 OBU header with its extension,
/// an `obu_size` of up to eight bytes and the first payload byte.
const UNIT_MAX: usize = 11;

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
            current: FrameInfo {
                pes_start_packet: 0,
                pts: None,
                keyframe: false,
                parameter_sets: false,
                recovery_point: false,
                random_access_indicator: false,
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
        self.current = FrameInfo {
            pes_start_packet: index,
            pts: None,
            keyframe: false,
            parameter_sets: false,
            recovery_point: false,
            random_access_indicator: rai,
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
            }
            self.window = ((self.window << 8) | u32::from(b)) & 0x00FF_FFFF;
        }
        false
    }

    /// How many bytes after the start code are needed to judge a unit that begins with `b`.
    fn bytes_needed(&self, b: u8) -> u8 {
        match self.codec {
            // NAL header, plus the first SEI payload type.
            VideoCodec::H264 if b & 0x1F == 6 => 2,
            VideoCodec::H264 => 1,
            // Two-byte NAL header, plus the first SEI payload type.
            VideoCodec::Hevc if (b >> 1) & 0x3F == 39 => 3,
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
                7 | 8 => self.current.parameter_sets = true,
                6 if b1 == 6 => self.current.recovery_point = true,
                t @ 1..=5 => {
                    self.current.keyframe = t == 5;
                    return true;
                }
                _ => {}
            },
            VideoCodec::Hevc => match (b0 >> 1) & 0x3F {
                32..=34 => self.current.parameter_sets = true,
                39 if b2 == 6 => self.current.recovery_point = true,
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
