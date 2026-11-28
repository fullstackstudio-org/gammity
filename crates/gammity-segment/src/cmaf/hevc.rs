//! H.265 / HEVC: SPS parsing (profile/tier/level, picture size), the `hvcC` decoder
//! configuration record and the `hvc1.…` codecs string.

use super::nal::{BitReader, unescape};

/// NAL unit types that matter here.
pub mod nal_type {
    /// First IRAP type (BLA_W_LP).
    pub const IRAP_FIRST: u8 = 16;
    /// Last IRAP type (RSV_IRAP_VCL23).
    pub const IRAP_LAST: u8 = 23;
    /// Video parameter set.
    pub const VPS: u8 = 32;
    /// Sequence parameter set.
    pub const SPS: u8 = 33;
    /// Picture parameter set.
    pub const PPS: u8 = 34;
    /// Access unit delimiter.
    pub const AUD: u8 = 35;
    /// Filler data.
    pub const FILLER: u8 = 38;
}

/// The type of an HEVC NAL unit.
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| (b >> 1) & 0x3F)
}

/// What gammity needs from an SPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcSps {
    /// `general_profile_space`.
    pub profile_space: u8,
    /// `general_tier_flag`.
    pub tier: bool,
    /// `general_profile_idc`.
    pub profile_idc: u8,
    /// `general_profile_compatibility_flags`.
    pub compatibility: u32,
    /// The 48 constraint indicator bits.
    pub constraints: [u8; 6],
    /// `general_level_idc`.
    pub level: u8,
    /// `sps_max_sub_layers_minus1`.
    pub max_sub_layers_minus1: u8,
    /// `sps_temporal_id_nesting_flag`.
    pub temporal_id_nesting: bool,
    /// `chroma_format_idc`.
    pub chroma_format: u32,
    /// `bit_depth_luma_minus8`.
    pub bit_depth_luma_minus8: u32,
    /// `bit_depth_chroma_minus8`.
    pub bit_depth_chroma_minus8: u32,
    /// Displayed width.
    pub width: u32,
    /// Displayed height.
    pub height: u32,
}

/// Parses an SPS NAL unit (with its two-byte header).
pub fn parse_sps(nal: &[u8]) -> Option<HevcSps> {
    if nal_type(nal) != nal_type::SPS {
        return None;
    }
    let rbsp = unescape(nal.get(2..)?);
    let mut r = BitReader::new(&rbsp);
    r.bits(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.bits(3)? as u8;
    let temporal_id_nesting = r.bit()?;
    // profile_tier_level(1, max_sub_layers_minus1)
    let profile_space = r.bits(2)? as u8;
    let tier = r.bit()?;
    let profile_idc = r.bits(5)? as u8;
    let compatibility = r.bits(32)?;
    let mut constraints = [0u8; 6];
    for c in &mut constraints {
        *c = r.bits(8)? as u8;
    }
    let level = r.bits(8)? as u8;
    let mut profile_present = [false; 8];
    let mut level_present = [false; 8];
    for i in 0..usize::from(max_sub_layers_minus1) {
        profile_present[i] = r.bit()?;
        level_present[i] = r.bit()?;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.bits(2)?;
        }
    }
    for i in 0..usize::from(max_sub_layers_minus1) {
        if profile_present[i] {
            r.skip(88)?;
        }
        if level_present[i] {
            r.skip(8)?;
        }
    }
    let id = r.ue()?;
    if id > 15 {
        return None;
    }
    let chroma_format = r.ue()?;
    if chroma_format > 3 {
        return None;
    }
    let mut separate_colour_plane = false;
    if chroma_format == 3 {
        separate_colour_plane = r.bit()?;
    }
    let mut width = r.ue()?;
    let mut height = r.ue()?;
    if r.bit()? {
        let (sub_w, sub_h) = match (chroma_format, separate_colour_plane) {
            (1, false) => (2, 2),
            (2, false) => (2, 1),
            _ => (1, 1),
        };
        let l = r.ue()?;
        let rt = r.ue()?;
        let t = r.ue()?;
        let b = r.ue()?;
        width = width.checked_sub(sub_w * l.checked_add(rt)?)?;
        height = height.checked_sub(sub_h * t.checked_add(b)?)?;
    }
    let bit_depth_luma_minus8 = r.ue()?;
    let bit_depth_chroma_minus8 = r.ue()?;
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    Some(HevcSps {
        profile_space,
        tier,
        profile_idc,
        compatibility,
        constraints,
        level,
        max_sub_layers_minus1,
        temporal_id_nesting,
        chroma_format,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        width,
        height,
    })
}

/// The decoder configuration of an HEVC track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HevcConfig {
    /// VPS NAL units (with header).
    pub vps: Vec<Vec<u8>>,
    /// SPS NAL units (with header).
    pub sps: Vec<Vec<u8>>,
    /// PPS NAL units (with header).
    pub pps: Vec<Vec<u8>>,
    /// The first SPS, parsed.
    pub info: HevcSps,
}

impl HevcConfig {
    /// The codecs string, for example `hvc1.1.6.L93.B0`.
    pub fn codecs(&self) -> String {
        let i = &self.info;
        let space = match i.profile_space {
            1 => "A",
            2 => "B",
            3 => "C",
            _ => "",
        };
        let mut s = format!(
            "hvc1.{space}{}.{:X}.{}{}",
            i.profile_idc,
            i.compatibility.reverse_bits(),
            if i.tier { 'H' } else { 'L' },
            i.level
        );
        let used = i
            .constraints
            .iter()
            .rposition(|b| *b != 0)
            .map_or(0, |p| p + 1);
        for b in &i.constraints[..used] {
            s.push_str(&format!(".{b:X}"));
        }
        s
    }

    /// The `HEVCDecoderConfigurationRecord` (body of the `hvcC` box).
    pub fn hvcc(&self) -> Vec<u8> {
        let i = &self.info;
        let mut v = Vec::with_capacity(64);
        v.push(1);
        v.push((i.profile_space << 6) | (u8::from(i.tier) << 5) | (i.profile_idc & 0x1F));
        v.extend_from_slice(&i.compatibility.to_be_bytes());
        v.extend_from_slice(&i.constraints);
        v.push(i.level);
        v.extend_from_slice(&0xF000u16.to_be_bytes()); // min_spatial_segmentation_idc = 0
        v.push(0xFC); // parallelismType = 0
        v.push(0xFC | (i.chroma_format as u8 & 3));
        v.push(0xF8 | (i.bit_depth_luma_minus8 as u8 & 7));
        v.push(0xF8 | (i.bit_depth_chroma_minus8 as u8 & 7));
        v.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate
        // constantFrameRate 0, numTemporalLayers, temporalIdNested, lengthSizeMinusOne 3.
        v.push(((i.max_sub_layers_minus1 + 1) & 7) << 3 | u8::from(i.temporal_id_nesting) << 2 | 3);
        let arrays = [
            (nal_type::VPS, &self.vps),
            (nal_type::SPS, &self.sps),
            (nal_type::PPS, &self.pps),
        ];
        v.push(arrays.len() as u8);
        for (t, nals) in arrays {
            v.push(0x80 | t); // array_completeness = 1
            v.extend_from_slice(&(nals.len().min(0xFFFF) as u16).to_be_bytes());
            for n in nals {
                v.extend_from_slice(&(n.len().min(0xFFFF) as u16).to_be_bytes());
                v.extend_from_slice(n);
            }
        }
        v
    }
}

/// Collects VPS/SPS/PPS seen in the elementary stream.
#[derive(Debug, Clone, Default)]
pub struct HevcParams {
    vps: Vec<(u32, Vec<u8>)>,
    sps: Vec<(u32, Vec<u8>)>,
    pps: Vec<(u32, Vec<u8>)>,
    info: Option<(u32, HevcSps)>,
}

impl HevcParams {
    /// Records a parameter set NAL unit; other NAL units are ignored.
    pub fn push(&mut self, nal: &[u8]) {
        if nal.len() > 0xFFFF || nal.len() < 3 {
            return;
        }
        match nal_type(nal) {
            nal_type::VPS => {
                let id = u32::from(nal[2] >> 4);
                upsert(&mut self.vps, id, nal);
            }
            nal_type::SPS => {
                let Some(sps) = parse_sps(nal) else { return };
                // The first SPS id seen describes the track.
                let id = sps_id(nal).unwrap_or(0);
                if self.info.is_none_or(|(i, _)| i == id) {
                    self.info = Some((id, sps));
                }
                upsert(&mut self.sps, id, nal);
            }
            nal_type::PPS => {
                let Some(rbsp) = nal.get(2..).map(unescape) else {
                    return;
                };
                let Some(id) = BitReader::new(&rbsp).ue().filter(|id| *id < 64) else {
                    return;
                };
                upsert(&mut self.pps, id, nal);
            }
            _ => {}
        }
    }

    /// The configuration, once VPS, SPS and PPS were seen.
    pub fn config(&self) -> Option<HevcConfig> {
        let (_, info) = self.info?;
        if self.vps.is_empty() || self.pps.is_empty() {
            return None;
        }
        let take = |l: &Vec<(u32, Vec<u8>)>| l.iter().map(|(_, n)| n.clone()).collect();
        Some(HevcConfig {
            vps: take(&self.vps),
            sps: take(&self.sps),
            pps: take(&self.pps),
            info,
        })
    }
}

/// The `sps_seq_parameter_set_id` of an SPS.
fn sps_id(nal: &[u8]) -> Option<u32> {
    let rbsp = unescape(nal.get(2..)?);
    let mut r = BitReader::new(&rbsp);
    r.bits(4)?;
    let sub = r.bits(3)? as usize;
    r.bit()?;
    r.skip(88)?;
    let mut pp = [false; 8];
    let mut lp = [false; 8];
    for i in 0..sub {
        pp[i] = r.bit()?;
        lp[i] = r.bit()?;
    }
    if sub > 0 {
        r.skip(2 * (8 - sub))?;
    }
    for i in 0..sub {
        if pp[i] {
            r.skip(88)?;
        }
        if lp[i] {
            r.skip(8)?;
        }
    }
    r.ue()
}

fn upsert(list: &mut Vec<(u32, Vec<u8>)>, id: u32, nal: &[u8]) {
    match list.iter_mut().find(|(i, _)| *i == id) {
        Some((_, n)) => {
            if n.as_slice() != nal {
                *n = nal.to_vec();
            }
        }
        None => {
            if list.len() < 16 {
                list.push((id, nal.to_vec()));
                list.sort_by_key(|(i, _)| *i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_string_follows_the_rfc6381_form() {
        let info = HevcSps {
            profile_space: 0,
            tier: false,
            profile_idc: 1,
            compatibility: 0x6000_0000,
            constraints: [0xB0, 0, 0, 0, 0, 0],
            level: 93,
            max_sub_layers_minus1: 0,
            temporal_id_nesting: true,
            chroma_format: 1,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            width: 1920,
            height: 1080,
        };
        let c = HevcConfig {
            vps: vec![vec![0x40, 1, 0]],
            sps: vec![vec![0x42, 1, 0]],
            pps: vec![vec![0x44, 1, 0]],
            info,
        };
        assert_eq!(c.codecs(), "hvc1.1.6.L93.B0");
        let r = c.hvcc();
        assert_eq!(r[0], 1);
        assert_eq!(r[1], 1);
        assert_eq!(r[12], 93);
        assert_eq!(r[22], 3);
    }

    #[test]
    fn garbage_is_not_an_sps() {
        assert!(parse_sps(&[0x42, 0x01]).is_none());
        assert!(parse_sps(&[0x42, 0x01, 0x01, 0x01, 0x60]).is_none());
    }
}
