//! H.264 / AVC: SPS parsing (picture size, aspect ratio, profile), the `avcC` decoder
//! configuration record and the `avc1.PPCCLL` codecs string.

use super::nal::{BitReader, unescape};

/// NAL unit types that matter here.
pub mod nal_type {
    /// Coded slice of an IDR picture.
    pub const IDR: u8 = 5;
    /// Sequence parameter set.
    pub const SPS: u8 = 7;
    /// Picture parameter set.
    pub const PPS: u8 = 8;
    /// Access unit delimiter.
    pub const AUD: u8 = 9;
    /// Filler data.
    pub const FILLER: u8 = 12;
}

/// The type of an H.264 NAL unit.
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1F)
}

/// What gammity needs from an SPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvcSps {
    /// `profile_idc`.
    pub profile: u8,
    /// The constraint flags byte.
    pub constraints: u8,
    /// `level_idc`.
    pub level: u8,
    /// `seq_parameter_set_id`.
    pub id: u32,
    /// `chroma_format_idc` (1 = 4:2:0 unless a high profile says otherwise).
    pub chroma_format: u32,
    /// `bit_depth_luma_minus8`.
    pub bit_depth_luma_minus8: u32,
    /// `bit_depth_chroma_minus8`.
    pub bit_depth_chroma_minus8: u32,
    /// Displayed width in pixels.
    pub width: u32,
    /// Displayed height in pixels (whole frames, also for interlaced video).
    pub height: u32,
    /// Sample aspect ratio (1:1 when not signalled).
    pub sar: (u16, u16),
    /// `frame_mbs_only_flag` is 0: field or MBAFF coding (interlaced video).
    pub interlaced: bool,
    /// `max_num_ref_frames`.
    pub num_ref_frames: u32,
}

const HIGH_PROFILES: [u8; 12] = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134];

/// Table E-1 of H.264 (aspect_ratio_idc 1..=16).
const SAR_TABLE: [(u16, u16); 17] = [
    (0, 0),
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

fn skip_scaling_list(r: &mut BitReader<'_>, size: u32) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            next = (last + delta + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// Parses an SPS NAL unit (with its one-byte header). `None` when it is not a valid SPS.
pub fn parse_sps(nal: &[u8]) -> Option<AvcSps> {
    if nal_type(nal) != nal_type::SPS {
        return None;
    }
    let rbsp = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    let profile = r.bits(8)? as u8;
    let constraints = r.bits(8)? as u8;
    let level = r.bits(8)? as u8;
    let id = r.ue()?;
    if id > 31 {
        return None;
    }
    let mut chroma_format = 1;
    let mut bit_depth_luma_minus8 = 0;
    let mut bit_depth_chroma_minus8 = 0;
    let mut separate_colour_plane = false;
    if HIGH_PROFILES.contains(&profile) {
        chroma_format = r.ue()?;
        if chroma_format > 3 {
            return None;
        }
        if chroma_format == 3 {
            separate_colour_plane = r.bit()?;
        }
        bit_depth_luma_minus8 = r.ue()?;
        bit_depth_chroma_minus8 = r.ue()?;
        r.bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.bit()? {
            let lists = if chroma_format == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.bit()? {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            let cycle = r.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                r.se()?;
            }
        }
        _ => {}
    }
    let num_ref_frames = r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.ue()?.checked_add(1)?;
    let height_map_units = r.ue()?.checked_add(1)?;
    let frame_mbs_only = r.bit()?;
    if !frame_mbs_only {
        r.bit()?; // mb_adaptive_frame_field_flag
    }
    r.bit()?; // direct_8x8_inference_flag
    let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0, 0, 0, 0);
    if r.bit()? {
        crop_l = r.ue()?;
        crop_r = r.ue()?;
        crop_t = r.ue()?;
        crop_b = r.ue()?;
    }
    let mut sar = (1, 1);
    // vui_parameters_present_flag and aspect_ratio_info_present_flag (a truncated VUI only
    // loses the aspect ratio).
    if r.bit().unwrap_or(false) && r.bit().unwrap_or(false) {
        let idc = r.bits(8).unwrap_or(0) as usize;
        if idc == 255 {
            let w = r.bits(16).unwrap_or(0) as u16;
            let h = r.bits(16).unwrap_or(0) as u16;
            if w > 0 && h > 0 {
                sar = (w, h);
            }
        } else if let Some(&s) = SAR_TABLE.get(idc).filter(|_| idc > 0) {
            sar = s;
        }
    }
    let (sub_w, sub_h) = match (chroma_format, separate_colour_plane) {
        (1, false) => (2, 2),
        (2, false) => (2, 1),
        _ => (1, 1),
    };
    let crop_unit_x = if chroma_format == 0 || separate_colour_plane {
        1
    } else {
        sub_w
    };
    let frame_factor = if frame_mbs_only { 1 } else { 2 };
    let crop_unit_y = if chroma_format == 0 || separate_colour_plane {
        frame_factor
    } else {
        sub_h * frame_factor
    };
    let width =
        (width_mbs.checked_mul(16)?).checked_sub(crop_unit_x * crop_l.checked_add(crop_r)?)?;
    let height = (height_map_units.checked_mul(16 * frame_factor)?)
        .checked_sub(crop_unit_y * crop_t.checked_add(crop_b)?)?;
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    Some(AvcSps {
        profile,
        constraints,
        level,
        id,
        chroma_format,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        width,
        height,
        sar,
        interlaced: !frame_mbs_only,
        num_ref_frames,
    })
}

/// The decoder configuration of an H.264 track: parameter sets and what the SPS says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvcConfig {
    /// SPS NAL units (with header), ordered by id.
    pub sps: Vec<Vec<u8>>,
    /// PPS NAL units (with header), in arrival order, at most one per id.
    pub pps: Vec<Vec<u8>>,
    /// The first SPS, parsed.
    pub info: AvcSps,
}

impl AvcConfig {
    /// The `avc1.PPCCLL` codecs string.
    pub fn codecs(&self) -> String {
        format!(
            "avc1.{:02x}{:02x}{:02x}",
            self.info.profile, self.info.constraints, self.info.level
        )
    }

    /// The `AVCDecoderConfigurationRecord` (body of the `avcC` box).
    pub fn avcc(&self) -> Vec<u8> {
        let mut v = vec![
            1,
            self.info.profile,
            self.info.constraints,
            self.info.level,
            0xFC | 3,
            0xE0 | (self.sps.len().min(31) as u8),
        ];
        for s in self.sps.iter().take(31) {
            v.extend_from_slice(&(s.len().min(0xFFFF) as u16).to_be_bytes());
            v.extend_from_slice(s);
        }
        v.push(self.pps.len().min(255) as u8);
        for p in self.pps.iter().take(255) {
            v.extend_from_slice(&(p.len().min(0xFFFF) as u16).to_be_bytes());
            v.extend_from_slice(p);
        }
        if HIGH_PROFILES.contains(&self.info.profile) {
            v.push(0xFC | (self.info.chroma_format as u8 & 3));
            v.push(0xF8 | (self.info.bit_depth_luma_minus8 as u8 & 7));
            v.push(0xF8 | (self.info.bit_depth_chroma_minus8 as u8 & 7));
            v.push(0);
        }
        v
    }
}

/// Collects parameter sets seen in the elementary stream and builds an [`AvcConfig`].
#[derive(Debug, Clone, Default)]
pub struct AvcParams {
    sps: Vec<(u32, Vec<u8>)>,
    pps: Vec<(u32, Vec<u8>)>,
    info: Option<AvcSps>,
}

impl AvcParams {
    /// Records an SPS or PPS NAL unit; other NAL units are ignored.
    pub fn push(&mut self, nal: &[u8]) {
        match nal_type(nal) {
            nal_type::SPS => {
                if nal.len() > 0xFFFF {
                    return;
                }
                let Some(sps) = parse_sps(nal) else { return };
                if self.info.is_none_or(|i| i.id == sps.id) {
                    self.info = Some(sps);
                }
                upsert(&mut self.sps, sps.id, nal);
                self.sps.sort_by_key(|(id, _)| *id);
            }
            nal_type::PPS => {
                if nal.len() > 0xFFFF {
                    return;
                }
                let Some(rbsp) = nal.get(1..).map(unescape) else {
                    return;
                };
                let Some(id) = BitReader::new(&rbsp).ue().filter(|id| *id <= 255) else {
                    return;
                };
                upsert(&mut self.pps, id, nal);
            }
            _ => {}
        }
    }

    /// The configuration, once an SPS and a PPS were seen.
    pub fn config(&self) -> Option<AvcConfig> {
        let info = self.info?;
        if self.pps.is_empty() {
            return None;
        }
        Some(AvcConfig {
            sps: self.sps.iter().map(|(_, n)| n.clone()).collect(),
            pps: self.pps.iter().map(|(_, n)| n.clone()).collect(),
            info,
        })
    }
}

fn upsert(list: &mut Vec<(u32, Vec<u8>)>, id: u32, nal: &[u8]) {
    match list.iter_mut().find(|(i, _)| *i == id) {
        Some((_, n)) => {
            if n.as_slice() != nal {
                *n = nal.to_vec();
            }
        }
        None => {
            if list.len() < 32 {
                list.push((id, nal.to_vec()));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// SPS of a 1920x1080 High profile level 4.0 stream (x264), with VUI SAR 1:1.
    pub const SPS_1080P: &[u8] = &[
        0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0x84, 0x00, 0x00, 0x03,
        0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x3c, 0x60, 0xc6, 0x58,
    ];

    #[test]
    fn parses_a_1080p_high_profile_sps() {
        let sps = parse_sps(SPS_1080P).unwrap();
        assert_eq!((sps.profile, sps.level), (100, 40));
        assert_eq!((sps.width, sps.height), (1920, 1080));
        assert!(!sps.interlaced);
        assert_eq!(sps.sar, (1, 1));
    }

    #[test]
    fn config_needs_sps_and_pps() {
        let mut p = AvcParams::default();
        p.push(SPS_1080P);
        assert!(p.config().is_none());
        p.push(&[0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0]);
        let c = p.config().unwrap();
        assert_eq!(c.codecs(), "avc1.640028");
        let avcc = c.avcc();
        assert_eq!(&avcc[..6], &[1, 0x64, 0, 0x28, 0xFF, 0xE1]);
        assert_eq!(avcc.len(), 6 + 2 + SPS_1080P.len() + 1 + 2 + 6 + 4);
    }

    #[test]
    fn garbage_is_not_an_sps() {
        assert!(parse_sps(&[0x67]).is_none());
        assert!(parse_sps(&[0x67, 0x64, 0, 0x28]).is_none());
        assert!(parse_sps(&[0x65, 1, 2, 3]).is_none());
    }
}
