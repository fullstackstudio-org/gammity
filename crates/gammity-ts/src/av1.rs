//! AV1 helpers for carrying AV1 in MPEG-TS and converting to and from other containers.
//!
//! AV1 in a transport stream follows the AOM specification "Carriage of AV1 in MPEG-2 TS":
//! stream type 0x06 (private PES, `stream_id` 0xBD), a registration descriptor `AV01` and an
//! AV1 video descriptor (tag 0x80) in the PMT, and one temporal unit per PES in the
//! start-code format: every OBU is preceded by the start code `0x000001` and carries
//! emulation prevention bytes, so `0x000000`, `0x000001` and `0x000002` never occur inside
//! it. gammity keeps the `obu_size` field in every OBU (the specification recommends it),
//! leaves temporal delimiters out (allowed) and appends `0x03` to an OBU whose last byte is
//! zero, so the next start code can never be mistaken for part of it.
//!
//! Other containers (FLV/enhanced RTMP, ISOBMFF) carry the low-overhead format of section 5
//! of the AV1 specification: OBUs with `obu_size`, no start codes, and an
//! `AV1CodecConfigurationRecord` (`av1C`) with the sequence header.
//!
//! - [`parse_obus`] / [`write_obu`]: section 5 OBUs.
//! - [`to_start_code`] / [`from_start_code`]: the TS format and back.
//! - [`SequenceHeader`]: the fields of a sequence header OBU that `av1C` and the TS
//!   descriptor need (profile, level, tier, bit depth, chroma format) and the maximum frame
//!   size.
//! - [`av1c`], [`parse_av1c`], [`ts_descriptor`]: the configuration record and the TS
//!   descriptor.
//!
//! Everything is bounded and returns `None` on malformed input; nothing panics.

/// OBU type: sequence header.
pub const OBU_SEQUENCE_HEADER: u8 = 1;
/// OBU type: temporal delimiter.
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
/// OBU type: frame header.
pub const OBU_FRAME_HEADER: u8 = 3;
/// OBU type: tile group.
pub const OBU_TILE_GROUP: u8 = 4;
/// OBU type: metadata.
pub const OBU_METADATA: u8 = 5;
/// OBU type: frame (frame header and tile group).
pub const OBU_FRAME: u8 = 6;
/// OBU type: redundant frame header.
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
/// OBU type: tile list (not allowed in a transport stream).
pub const OBU_TILE_LIST: u8 = 8;
/// OBU type: padding.
pub const OBU_PADDING: u8 = 15;

/// The registration descriptor `format_identifier` of AV1.
pub const REGISTRATION: [u8; 4] = *b"AV01";
/// The tag of the AV1 video descriptor.
pub const VIDEO_DESCRIPTOR_TAG: u8 = 0x80;
/// The PES `stream_id` of AV1 (`private_stream_1`).
pub const STREAM_ID: u8 = 0xBD;

/// One OBU in section 5 layout, borrowed from its buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obu<'a> {
    /// `obu_type`.
    pub obu_type: u8,
    /// The header bytes without the size field: one byte, two with the extension.
    pub header: &'a [u8],
    /// The payload (`obu_size` bytes).
    pub payload: &'a [u8],
}

impl Obu<'_> {
    /// The OBU in section 5 layout with its size field.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.header.len() + 8 + self.payload.len());
        write_obu(self.header, self.payload, &mut out);
        out
    }
}

/// Reads an unsigned LEB128 value (at most 8 bytes, as the AV1 specification allows) at
/// `*pos`, advancing it.
fn read_leb128(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for i in 0..8 {
        let b = *data.get(*pos)?;
        *pos += 1;
        value |= u64::from(b & 0x7F) << (7 * i);
        if b & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Appends `value` as unsigned LEB128.
fn write_leb128(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Parses one OBU at the start of `data`; returns it and the bytes it took. An OBU without
/// a size field takes the rest of `data`.
fn parse_one(data: &[u8]) -> Option<(Obu<'_>, usize)> {
    let b0 = *data.first()?;
    if b0 & 0x80 != 0 {
        // obu_forbidden_bit
        return None;
    }
    let obu_type = (b0 >> 3) & 0x0F;
    let extension = b0 & 0x04 != 0;
    let has_size = b0 & 0x02 != 0;
    let header_len = if extension { 2 } else { 1 };
    let header = data.get(..header_len)?;
    let mut pos = header_len;
    let size = if has_size {
        usize::try_from(read_leb128(data, &mut pos)?).ok()?
    } else {
        data.len() - header_len
    };
    let end = pos.checked_add(size).filter(|&e| e <= data.len())?;
    Some((
        Obu {
            obu_type,
            header,
            payload: &data[pos..end],
        },
        end,
    ))
}

/// Splits a temporal unit in section 5 layout into its OBUs. `None` when an OBU is
/// malformed or runs past the end.
#[must_use]
pub fn parse_obus(data: &[u8]) -> Option<Vec<Obu<'_>>> {
    let mut obus = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let (obu, used) = parse_one(rest)?;
        obus.push(obu);
        rest = &rest[used..];
    }
    Some(obus)
}

/// Appends an OBU in section 5 layout: `header` (one or two bytes, its size flag is set
/// here), the LEB128 size and the payload.
pub fn write_obu(header: &[u8], payload: &[u8], out: &mut Vec<u8>) {
    let Some((&b0, ext)) = header.split_first() else {
        return;
    };
    out.push(b0 | 0x02);
    out.extend_from_slice(&ext[..ext.len().min(1)]);
    write_leb128(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

/// Appends `obu` (its bytes in section 5 layout) to `out` in the TS start-code format: the
/// start code, the bytes with emulation prevention, and `0x03` after a final zero byte.
fn push_start_code_unit(obu: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&[0, 0, 1]);
    let mut zeros = 0usize;
    for &b in obu {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    if obu.last() == Some(&0) {
        out.push(3);
    }
}

/// Writes the OBUs of one temporal unit in the TS start-code format (see the module docs).
/// Temporal delimiters and tile lists are left out; every OBU gets its size field.
pub fn to_start_code(obus: &[Obu<'_>], out: &mut Vec<u8>) {
    let mut unit = Vec::new();
    for obu in obus {
        if matches!(obu.obu_type, OBU_TEMPORAL_DELIMITER | OBU_TILE_LIST) {
            continue;
        }
        unit.clear();
        write_obu(obu.header, obu.payload, &mut unit);
        push_start_code_unit(&unit, out);
    }
}

/// Converts the payload of an AV1 PES (start-code format) back to section 5 OBUs, each with
/// its size field, appended to `out`. Temporal delimiters are left out. `false` when a unit
/// is not a valid OBU.
pub fn from_start_code(data: &[u8], out: &mut Vec<u8>) -> bool {
    let mut raw = Vec::new();
    for unit in split_start_codes(data) {
        // Zero bytes in front of the next start code belong to that start code.
        let mut end = unit.len();
        while end > 0 && unit[end - 1] == 0 {
            end -= 1;
        }
        let unit = &unit[..end];
        if unit.is_empty() {
            continue;
        }
        raw.clear();
        let mut zeros = 0usize;
        for &b in unit {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            raw.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        // The size field (when present) says where the OBU ends; a byte after it (the `0x03`
        // behind a final zero byte) is not part of it.
        let Some((obu, _)) = parse_one(&raw) else {
            return false;
        };
        if obu.obu_type == OBU_TEMPORAL_DELIMITER {
            continue;
        }
        write_obu(obu.header, obu.payload, out);
    }
    true
}

/// Whether `data` starts with a start code (TS format) rather than an OBU header.
#[must_use]
pub fn is_start_code_format(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// The units between start codes `0x000001`.
fn split_start_codes(data: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start {
                units.push(&data[s..i]);
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        units.push(&data[s..]);
    }
    units
}

/// Reads bits MSB first; `None` past the end.
#[derive(Debug)]
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn f(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - (self.pos % 8))) & 1);
            self.pos += 1;
        }
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        self.f(1).map(|v| v == 1)
    }

    /// `uvlc()` of the AV1 specification.
    fn uvlc(&mut self) -> Option<u32> {
        let mut leading = 0u32;
        while !self.flag()? {
            leading += 1;
            if leading >= 32 {
                return Some(u32::MAX);
            }
        }
        let value = self.f(leading)?;
        Some(value.saturating_add((1u32 << leading) - 1))
    }
}

/// The fields of a sequence header OBU that gammity needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceHeader {
    /// `seq_profile` (0 main, 1 high, 2 professional).
    pub profile: u8,
    /// `reduced_still_picture_header`.
    pub reduced_still_picture_header: bool,
    /// `seq_level_idx[0]`.
    pub level_idx0: u8,
    /// `seq_tier[0]`.
    pub tier0: bool,
    /// `high_bitdepth`.
    pub high_bitdepth: bool,
    /// `twelve_bit`.
    pub twelve_bit: bool,
    /// `mono_chrome`.
    pub monochrome: bool,
    /// `subsampling_x`.
    pub subsampling_x: bool,
    /// `subsampling_y`.
    pub subsampling_y: bool,
    /// `chroma_sample_position`.
    pub chroma_sample_position: u8,
    /// `max_frame_width_minus_1 + 1`.
    pub max_width: u32,
    /// `max_frame_height_minus_1 + 1`.
    pub max_height: u32,
}

impl SequenceHeader {
    /// Parses the payload of a sequence header OBU (up to and including the color config).
    #[must_use]
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut r = Bits::new(payload);
        let profile = r.f(3)? as u8;
        if profile > 2 {
            return None;
        }
        let _still_picture = r.flag()?;
        let reduced = r.flag()?;
        let (level_idx0, tier0) = if reduced {
            (r.f(5)? as u8, false)
        } else {
            let timing_info_present = r.flag()?;
            let mut decoder_model_info_present = false;
            let mut buffer_delay_length = 0;
            if timing_info_present {
                r.f(32)?; // num_units_in_display_tick
                r.f(32)?; // time_scale
                if r.flag()? {
                    // equal_picture_interval
                    r.uvlc()?;
                }
                decoder_model_info_present = r.flag()?;
                if decoder_model_info_present {
                    buffer_delay_length = r.f(5)? + 1;
                    r.f(32)?; // num_units_in_decoding_tick
                    r.f(5)?; // buffer_removal_time_length_minus_1
                    r.f(5)?; // frame_presentation_time_length_minus_1
                }
            }
            let initial_display_delay_present = r.flag()?;
            let operating_points = r.f(5)? + 1;
            let mut first = None;
            for _ in 0..operating_points {
                r.f(12)?; // operating_point_idc
                let level = r.f(5)? as u8;
                let tier = if level > 7 { r.flag()? } else { false };
                if decoder_model_info_present && r.flag()? {
                    r.f(buffer_delay_length)?; // decoder_buffer_delay
                    r.f(buffer_delay_length)?; // encoder_buffer_delay
                    r.f(1)?; // low_delay_mode_flag
                }
                if initial_display_delay_present && r.flag()? {
                    r.f(4)?; // initial_display_delay_minus_1
                }
                first.get_or_insert((level, tier));
            }
            first?
        };
        let width_bits = r.f(4)? + 1;
        let height_bits = r.f(4)? + 1;
        let max_width = r.f(width_bits)?.checked_add(1)?;
        let max_height = r.f(height_bits)?.checked_add(1)?;
        let frame_id_numbers_present = if reduced { false } else { r.flag()? };
        if frame_id_numbers_present {
            r.f(4)?; // delta_frame_id_length_minus_2
            r.f(3)?; // additional_frame_id_length_minus_1
        }
        r.f(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
        if !reduced {
            r.f(4)?; // interintra, masked compound, warped motion, dual filter
            let enable_order_hint = r.flag()?;
            if enable_order_hint {
                r.f(2)?; // enable_jnt_comp, enable_ref_frame_mvs
            }
            let seq_force_screen_content_tools = if r.flag()? {
                // seq_choose_screen_content_tools
                2
            } else {
                r.f(1)?
            };
            if seq_force_screen_content_tools > 0 && !r.flag()? {
                // seq_choose_integer_mv == 0
                r.f(1)?; // seq_force_integer_mv
            }
            if enable_order_hint {
                r.f(3)?; // order_hint_bits_minus_1
            }
        }
        r.f(3)?; // enable_superres, enable_cdef, enable_restoration
        // color_config()
        let high_bitdepth = r.flag()?;
        let twelve_bit = if profile == 2 && high_bitdepth {
            r.flag()?
        } else {
            false
        };
        let monochrome = if profile == 1 { false } else { r.flag()? };
        let (mut cp, mut tc, mut mc) = (2, 2, 2);
        if r.flag()? {
            // color_description_present_flag
            cp = r.f(8)?;
            tc = r.f(8)?;
            mc = r.f(8)?;
        }
        let (subsampling_x, subsampling_y, chroma_sample_position) = if monochrome {
            r.f(1)?; // color_range
            (true, true, 0)
        } else if cp == 1 && tc == 13 && mc == 0 {
            // sRGB: 4:4:4, full range.
            (false, false, 0)
        } else {
            r.f(1)?; // color_range
            let (sx, sy) = match profile {
                0 => (true, true),
                1 => (false, false),
                _ => {
                    if twelve_bit {
                        let sx = r.flag()?;
                        let sy = if sx { r.flag()? } else { false };
                        (sx, sy)
                    } else {
                        (true, false)
                    }
                }
            };
            let csp = if sx && sy { r.f(2)? as u8 } else { 0 };
            (sx, sy, csp)
        };
        Some(Self {
            profile,
            reduced_still_picture_header: reduced,
            level_idx0,
            tier0,
            high_bitdepth,
            twelve_bit,
            monochrome,
            subsampling_x,
            subsampling_y,
            chroma_sample_position,
            max_width,
            max_height,
        })
    }

    /// Bytes 1 and 2 of `av1C` and of the TS descriptor (they are the same).
    fn config_bytes(&self) -> [u8; 2] {
        [
            (self.profile << 5) | (self.level_idx0 & 0x1F),
            (u8::from(self.tier0) << 7)
                | (u8::from(self.high_bitdepth) << 6)
                | (u8::from(self.twelve_bit) << 5)
                | (u8::from(self.monochrome) << 4)
                | (u8::from(self.subsampling_x) << 3)
                | (u8::from(self.subsampling_y) << 2)
                | (self.chroma_sample_position & 0x03),
        ]
    }

    /// The AV1 video descriptor payload (4 bytes) for this sequence: no HDR/WCG indication,
    /// no initial presentation delay.
    #[must_use]
    pub fn ts_descriptor(&self) -> [u8; 4] {
        let [b1, b2] = self.config_bytes();
        [0x81, b1, b2, 0xC0]
    }
}

/// The first sequence header OBU (section 5 layout, with size field) and its parsed fields
/// in `obus`.
#[must_use]
pub fn find_sequence_header(obus: &[Obu<'_>]) -> Option<(Vec<u8>, SequenceHeader)> {
    obus.iter()
        .filter(|o| o.obu_type == OBU_SEQUENCE_HEADER)
        .find_map(|o| SequenceHeader::parse(o.payload).map(|s| (o.to_vec(), s)))
}

/// Builds an `AV1CodecConfigurationRecord` from a sequence header OBU (section 5 layout, as
/// returned by [`find_sequence_header`]): the four fixed bytes and the OBU as `configOBUs`.
#[must_use]
pub fn av1c(sequence_header_obu: &[u8], seq: &SequenceHeader) -> Vec<u8> {
    let [b1, b2] = seq.config_bytes();
    let mut out = Vec::with_capacity(4 + sequence_header_obu.len());
    out.extend_from_slice(&[0x81, b1, b2, 0x00]);
    out.extend_from_slice(sequence_header_obu);
    out
}

/// Splits an `AV1CodecConfigurationRecord` into its four fixed bytes and its `configOBUs`.
#[must_use]
pub fn parse_av1c(record: &[u8]) -> Option<([u8; 4], &[u8])> {
    let head: [u8; 4] = record.get(..4)?.try_into().ok()?;
    // marker 1, version 1
    if head[0] != 0x81 {
        return None;
    }
    Some((head, &record[4..]))
}

/// The AV1 video descriptor payload derived from the fixed bytes of `av1C`: the same
/// profile, level, tier and chroma fields, "no HDR/WCG indication" and the initial
/// presentation delay of the record.
#[must_use]
pub fn ts_descriptor(av1c_head: [u8; 4]) -> [u8; 4] {
    [
        0x81,
        av1c_head[1],
        av1c_head[2],
        0xC0 | (av1c_head[3] & 0x1F),
    ]
}

/// Whether a temporal unit holds a key frame: a frame (header) OBU with
/// `show_existing_frame` 0 and `frame_type` KEY_FRAME, or any frame of a reduced still
/// picture header sequence.
#[must_use]
pub fn is_key_frame(obus: &[Obu<'_>], reduced_still_picture_header: bool) -> bool {
    obus.iter()
        .filter(|o| matches!(o.obu_type, OBU_FRAME | OBU_FRAME_HEADER))
        .any(|o| {
            if reduced_still_picture_header {
                return true;
            }
            // show_existing_frame (1 bit) = 0, frame_type (2 bits) = 0 (KEY_FRAME).
            o.payload.first().is_some_and(|&b| b & 0xE0 == 0)
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The sequence header ffmpeg's libsvtav1 writes for 160x90 main profile 8-bit 4:2:0.
    const SEQ: [u8; 13] = [
        0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
    ];

    #[test]
    fn leb128_round_trips() {
        for v in [0u64, 1, 127, 128, 300, 16_383, 16_384, 1 << 40] {
            let mut out = Vec::new();
            write_leb128(v, &mut out);
            let mut pos = 0;
            assert_eq!(read_leb128(&out, &mut pos), Some(v));
            assert_eq!(pos, out.len());
        }
        let mut pos = 0;
        assert_eq!(read_leb128(&[0x80; 9], &mut pos), None);
    }

    #[test]
    fn parses_a_real_sequence_header() {
        let obus = parse_obus(&SEQ).unwrap();
        assert_eq!(obus.len(), 1);
        assert_eq!(obus[0].obu_type, OBU_SEQUENCE_HEADER);
        let (obu, seq) = find_sequence_header(&obus).unwrap();
        assert_eq!(obu, SEQ);
        assert_eq!(seq.profile, 0);
        assert!(!seq.high_bitdepth && !seq.monochrome);
        assert!(seq.subsampling_x && seq.subsampling_y);
        assert_eq!((seq.max_width, seq.max_height), (160, 90));
        // The same fixed bytes ffmpeg writes into av1C (81 00 0c 00).
        let record = av1c(&obu, &seq);
        assert_eq!(&record[..4], &[0x81, 0x00, 0x0c, 0x00]);
        assert_eq!(&record[4..], &SEQ);
        let (head, config) = parse_av1c(&record).unwrap();
        assert_eq!(config, &SEQ);
        assert_eq!(ts_descriptor(head), [0x81, 0x00, 0x0c, 0xC0]);
        assert_eq!(seq.ts_descriptor(), ts_descriptor(head));
        assert!(parse_av1c(&[0x80, 0, 0, 0]).is_none());
    }

    #[test]
    fn start_code_format_round_trips_with_emulation_prevention() {
        // A temporal delimiter, the sequence header and a key frame whose payload contains
        // start-code-like sequences and ends with a zero byte.
        let mut tu = vec![0x12, 0x00];
        tu.extend_from_slice(&SEQ);
        let frame_payload = [0x10, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00];
        write_obu(&[OBU_FRAME << 3], &frame_payload, &mut tu);
        let obus = parse_obus(&tu).unwrap();
        assert!(is_key_frame(&obus, false));
        let mut ts = Vec::new();
        to_start_code(&obus, &mut ts);
        assert!(is_start_code_format(&ts));
        // Two units (the delimiter is left out), no start code or zero run inside.
        assert_eq!(split_start_codes(&ts).len(), 2);
        for unit in split_start_codes(&ts) {
            assert!(!unit.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] <= 2));
        }
        let mut back = Vec::new();
        assert!(from_start_code(&ts, &mut back));
        let mut expected = SEQ.to_vec();
        write_obu(&[OBU_FRAME << 3], &frame_payload, &mut expected);
        assert_eq!(back, expected);
    }

    #[test]
    fn obus_without_size_field_get_one() {
        // A frame OBU without obu_size (has_size_field 0) in the TS format.
        let ts = [0, 0, 1, OBU_FRAME << 3, 0x40, 0x55];
        let mut back = Vec::new();
        assert!(from_start_code(&ts, &mut back));
        let obus = parse_obus(&back).unwrap();
        assert_eq!(obus.len(), 1);
        assert_eq!(obus[0].payload, &[0x40, 0x55]);
        assert!(!is_key_frame(&obus, false));
    }

    #[test]
    fn malformed_input_is_refused_without_panic() {
        assert!(parse_obus(&[0x0a, 0x05, 1]).is_none());
        assert!(parse_obus(&[0x80]).is_none());
        assert!(SequenceHeader::parse(&[0xff]).is_none());
        let mut out = Vec::new();
        assert!(!from_start_code(&[0, 0, 1, 0x80, 1], &mut out));
        for len in 0..SEQ.len() {
            let _ = parse_obus(&SEQ[..len]);
            let _ = SequenceHeader::parse(&SEQ[2..2 + len.min(SEQ.len() - 2)]);
        }
    }
}
