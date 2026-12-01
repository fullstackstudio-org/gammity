//! The exact length of the slice header of an H.264 or HEVC VCL NAL unit, for subsample
//! encryption (AD-67): the NAL unit header and the slice header stay clear, so a decoder (or
//! a secure decoder path) can parse them before the slice data is decrypted.
//!
//! The header is parsed bit-exact with the SPS and PPS of the track (ITU-T H.264 7.3.3,
//! ITU-T H.265 7.3.6) on the RBSP (emulation prevention bytes removed); its length in bits
//! is rounded up to a whole RBSP byte and mapped back to the raw NAL unit, so the clear part
//! covers every header bit (an emulation prevention byte right after it falls in the
//! protected part, which decryption restores).
//!
//! Covered: H.264 with weighted prediction, reference list modification, memory management
//! control operations and long-term references, field coding, all picture order count
//! types and CABAC/CAVLC; HEVC with short-term reference picture sets in the SPS or the
//! slice (inter RPS prediction too), long-term pictures, reference list modification,
//! weighted prediction, tiles and wavefront entry points, the PPS range extension and the
//! slice segment header extension. Not covered (the caller falls back to a safe margin):
//! H.264 slice groups (FMO) and data partitioning, HEVC multi-layer, 3D and screen content
//! extensions, and anything that does not parse.

use std::collections::HashMap;

use super::nal::{BitReader, unescape};

/// At most this much of a NAL unit is unescaped to find its header (an HEVC slice with
/// thousands of entry points still fits).
const PREFIX: usize = 16 * 1024;

fn ceil_log2(v: u32) -> u32 {
    if v <= 1 {
        0
    } else {
        32 - (v - 1).leading_zeros()
    }
}

/// The raw length of the first `rbsp_len` RBSP bytes of `payload` (emulation prevention
/// bytes in between counted).
fn raw_len(payload: &[u8], rbsp_len: usize) -> usize {
    let mut out = 0;
    let mut zeros = 0;
    for (i, &b) in payload.iter().enumerate() {
        if out == rbsp_len {
            return i;
        }
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out += 1;
    }
    payload.len()
}

fn skip_avc_scaling_list(r: &mut BitReader<'_>, size: u32) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            next = (last + r.se()? + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// What an H.264 slice header needs from its SPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AvcSps {
    separate_colour_plane: bool,
    chroma_array_type: u32,
    log2_max_frame_num: u32,
    poc_type: u32,
    log2_max_poc_lsb: u32,
    delta_pic_order_always_zero: bool,
    frame_mbs_only: bool,
}

fn avc_sps(nal: &[u8]) -> Option<(u32, AvcSps)> {
    let rbsp = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    let profile = r.bits(8)?;
    r.skip(16)?;
    let id = r.ue()?;
    let mut chroma_format = 1;
    let mut separate_colour_plane = false;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format = r.ue()?;
        if chroma_format == 3 {
            separate_colour_plane = r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.bit()? {
            let lists = if chroma_format == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.bit()? {
                    skip_avc_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let log2_max_frame_num = r.ue()?.checked_add(4).filter(|v| *v <= 16)?;
    let poc_type = r.ue()?;
    let mut log2_max_poc_lsb = 0;
    let mut delta_pic_order_always_zero = false;
    match poc_type {
        0 => log2_max_poc_lsb = r.ue()?.checked_add(4).filter(|v| *v <= 16)?,
        1 => {
            delta_pic_order_always_zero = r.bit()?;
            r.se()?;
            r.se()?;
            let n = r.ue()?;
            if n > 255 {
                return None;
            }
            for _ in 0..n {
                r.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    r.ue()?;
    r.bit()?;
    r.ue()?;
    r.ue()?;
    let frame_mbs_only = r.bit()?;
    Some((
        id,
        AvcSps {
            separate_colour_plane,
            chroma_array_type: if separate_colour_plane {
                0
            } else {
                chroma_format
            },
            log2_max_frame_num,
            poc_type,
            log2_max_poc_lsb,
            delta_pic_order_always_zero,
            frame_mbs_only,
        },
    ))
}

/// What an H.264 slice header needs from its PPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AvcPps {
    sps: u32,
    cabac: bool,
    bottom_field_pic_order: bool,
    num_ref_idx_l0: u32,
    num_ref_idx_l1: u32,
    weighted_pred: bool,
    weighted_bipred_idc: u32,
    deblocking_control: bool,
    redundant_pic_cnt: bool,
}

fn avc_pps(nal: &[u8]) -> Option<(u32, AvcPps)> {
    let rbsp = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    let id = r.ue()?;
    let sps = r.ue()?;
    let cabac = r.bit()?;
    let bottom_field_pic_order = r.bit()?;
    if r.ue()? != 0 {
        // Slice groups (FMO): the slice header then needs the map; not covered.
        return None;
    }
    let num_ref_idx_l0 = r.ue()?.checked_add(1).filter(|v| *v <= 32)?;
    let num_ref_idx_l1 = r.ue()?.checked_add(1).filter(|v| *v <= 32)?;
    let weighted_pred = r.bit()?;
    let weighted_bipred_idc = r.bits(2)?;
    r.se()?;
    r.se()?;
    r.se()?;
    let deblocking_control = r.bit()?;
    r.bit()?;
    let redundant_pic_cnt = r.bit()?;
    Some((
        id,
        AvcPps {
            sps,
            cabac,
            bottom_field_pic_order,
            num_ref_idx_l0,
            num_ref_idx_l1,
            weighted_pred,
            weighted_bipred_idc,
            deblocking_control,
            redundant_pic_cnt,
        },
    ))
}

/// One short-term reference picture set: the delta POCs and used flags of S0 and S1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Rps {
    s0: Vec<(i32, bool)>,
    s1: Vec<(i32, bool)>,
}

impl Rps {
    fn deltas(&self) -> usize {
        self.s0.len() + self.s1.len()
    }

    fn used(&self) -> u32 {
        self.s0.iter().chain(&self.s1).filter(|(_, u)| *u).count() as u32
    }
}

/// `st_ref_pic_set(idx)` (H.265 7.3.7) with the sets `sets` before it; `count` is
/// `num_short_term_ref_pic_sets` (`idx == count` in a slice header).
fn st_ref_pic_set(r: &mut BitReader<'_>, idx: usize, count: usize, sets: &[Rps]) -> Option<Rps> {
    let predicted = idx != 0 && r.bit()?;
    if predicted {
        let delta_idx = if idx == count {
            r.ue()? as usize + 1
        } else {
            1
        };
        let reference = sets.get(idx.checked_sub(delta_idx)?)?;
        let sign = r.bit()?;
        let abs = i32::try_from(r.ue()?).ok()?.checked_add(1)?;
        let delta_rps = if sign { -abs } else { abs };
        let n = reference.deltas();
        let mut used = Vec::with_capacity(n + 1);
        let mut use_delta = Vec::with_capacity(n + 1);
        for _ in 0..=n {
            let u = r.bit()?;
            used.push(u);
            use_delta.push(if u { true } else { r.bit()? });
        }
        let neg = reference.s0.len();
        let mut out = Rps::default();
        for j in (0..reference.s1.len()).rev() {
            let d = reference.s1[j].0 + delta_rps;
            if d < 0 && use_delta[neg + j] {
                out.s0.push((d, used[neg + j]));
            }
        }
        if delta_rps < 0 && use_delta[n] {
            out.s0.push((delta_rps, used[n]));
        }
        for j in 0..neg {
            let d = reference.s0[j].0 + delta_rps;
            if d < 0 && use_delta[j] {
                out.s0.push((d, used[j]));
            }
        }
        for j in (0..neg).rev() {
            let d = reference.s0[j].0 + delta_rps;
            if d > 0 && use_delta[j] {
                out.s1.push((d, used[j]));
            }
        }
        if delta_rps > 0 && use_delta[n] {
            out.s1.push((delta_rps, used[n]));
        }
        for j in 0..reference.s1.len() {
            let d = reference.s1[j].0 + delta_rps;
            if d > 0 && use_delta[neg + j] {
                out.s1.push((d, used[neg + j]));
            }
        }
        if out.s0.len() > 16 || out.s1.len() > 16 {
            return None;
        }
        return Some(out);
    }
    let neg = r.ue()?;
    let pos = r.ue()?;
    if neg > 16 || pos > 16 {
        return None;
    }
    let mut out = Rps::default();
    let mut poc = 0i32;
    for _ in 0..neg {
        poc = poc.checked_sub(i32::try_from(r.ue()?).ok()?.checked_add(1)?)?;
        out.s0.push((poc, r.bit()?));
    }
    poc = 0;
    for _ in 0..pos {
        poc = poc.checked_add(i32::try_from(r.ue()?).ok()?.checked_add(1)?)?;
        out.s1.push((poc, r.bit()?));
    }
    Some(out)
}

fn hevc_scaling_list_data(r: &mut BitReader<'_>) -> Option<()> {
    for size_id in 0..4u32 {
        let step = if size_id == 3 { 3 } else { 1 };
        for _ in (0..6).step_by(step) {
            if !r.bit()? {
                r.ue()?;
            } else {
                let coefs = 64.min(1u32 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?;
                }
                for _ in 0..coefs {
                    r.se()?;
                }
            }
        }
    }
    Some(())
}

fn hevc_profile_tier_level(r: &mut BitReader<'_>, max_sub_layers_minus1: u32) -> Option<()> {
    r.skip(96)?;
    let mut flags = Vec::new();
    for _ in 0..max_sub_layers_minus1 {
        flags.push((r.bit()?, r.bit()?));
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    for (profile, level) in flags {
        if profile {
            r.skip(88)?;
        }
        if level {
            r.skip(8)?;
        }
    }
    Some(())
}

/// What an HEVC slice segment header needs from its SPS.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HevcSps {
    separate_colour_plane: bool,
    chroma_array_type: u32,
    ctb_address_bits: u32,
    log2_max_poc_lsb: u32,
    sao: bool,
    rps: Vec<Rps>,
    long_term: bool,
    /// `used_by_curr_pic_lt_sps_flag` of every long-term picture of the SPS.
    lt_used: Vec<bool>,
    temporal_mvp: bool,
}

fn hevc_sps(nal: &[u8]) -> Option<(u32, HevcSps)> {
    let rbsp = unescape(nal.get(2..)?);
    let mut r = BitReader::new(&rbsp);
    r.skip(4)?;
    let max_sub_layers_minus1 = r.bits(3)?;
    if max_sub_layers_minus1 > 6 {
        return None;
    }
    r.bit()?;
    hevc_profile_tier_level(&mut r, max_sub_layers_minus1)?;
    let id = r.ue()?;
    let chroma_format = r.ue()?;
    let separate_colour_plane = chroma_format == 3 && r.bit()?;
    let width = r.ue()?;
    let height = r.ue()?;
    if r.bit()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    r.ue()?;
    r.ue()?;
    let log2_max_poc_lsb = r.ue()?.checked_add(4).filter(|v| *v <= 16)?;
    let all = r.bit()?;
    for _ in (if all { 0 } else { max_sub_layers_minus1 })..=max_sub_layers_minus1 {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    let min_cb = r.ue()?.checked_add(3)?;
    let ctb_log2 = min_cb.checked_add(r.ue()?).filter(|v| *v <= 6)?;
    r.ue()?;
    r.ue()?;
    r.ue()?;
    r.ue()?;
    if r.bit()? && r.bit()? {
        hevc_scaling_list_data(&mut r)?;
    }
    r.bit()?; // amp
    let sao = r.bit()?;
    if r.bit()? {
        r.skip(8)?;
        r.ue()?;
        r.ue()?;
        r.bit()?;
    }
    let count = r.ue()? as usize;
    if count > 64 {
        return None;
    }
    let mut rps: Vec<Rps> = Vec::with_capacity(count);
    for i in 0..count {
        let set = st_ref_pic_set(&mut r, i, count, &rps)?;
        rps.push(set);
    }
    let long_term = r.bit()?;
    let mut lt_used = Vec::new();
    if long_term {
        let n = r.ue()?;
        if n > 32 {
            return None;
        }
        for _ in 0..n {
            r.skip(log2_max_poc_lsb as usize)?;
            lt_used.push(r.bit()?);
        }
    }
    let temporal_mvp = r.bit()?;
    let ctb = 1u32 << ctb_log2;
    let pic_ctbs = width.div_ceil(ctb).checked_mul(height.div_ceil(ctb))?;
    Some((
        id,
        HevcSps {
            separate_colour_plane,
            chroma_array_type: if separate_colour_plane {
                0
            } else {
                chroma_format
            },
            ctb_address_bits: ceil_log2(pic_ctbs),
            log2_max_poc_lsb,
            sao,
            rps,
            long_term,
            lt_used,
            temporal_mvp,
        },
    ))
}

/// What an HEVC slice segment header needs from its PPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HevcPps {
    sps: u32,
    dependent_slices: bool,
    output_flag: bool,
    extra_bits: u32,
    cabac_init: bool,
    num_ref_idx_l0: u32,
    num_ref_idx_l1: u32,
    slice_chroma_qp_offsets: bool,
    weighted_pred: bool,
    weighted_bipred: bool,
    entry_points: bool,
    loop_filter_across_slices: bool,
    deblocking_override: bool,
    deblocking_disabled: bool,
    lists_modification: bool,
    header_extension: bool,
    chroma_qp_offset_list: bool,
}

fn hevc_pps(nal: &[u8]) -> Option<(u32, HevcPps)> {
    let rbsp = unescape(nal.get(2..)?);
    let mut r = BitReader::new(&rbsp);
    let id = r.ue()?;
    let sps = r.ue()?;
    let dependent_slices = r.bit()?;
    let output_flag = r.bit()?;
    let extra_bits = r.bits(3)?;
    r.bit()?;
    let cabac_init = r.bit()?;
    let num_ref_idx_l0 = r.ue()?.checked_add(1).filter(|v| *v <= 15)?;
    let num_ref_idx_l1 = r.ue()?.checked_add(1).filter(|v| *v <= 15)?;
    r.se()?;
    r.bit()?;
    let transform_skip = r.bit()?;
    if r.bit()? {
        r.ue()?;
    }
    r.se()?;
    r.se()?;
    let slice_chroma_qp_offsets = r.bit()?;
    let weighted_pred = r.bit()?;
    let weighted_bipred = r.bit()?;
    r.bit()?;
    let tiles = r.bit()?;
    let wpp = r.bit()?;
    if tiles {
        let cols = r.ue()?;
        let rows = r.ue()?;
        if cols > 64 || rows > 64 {
            return None;
        }
        if !r.bit()? {
            for _ in 0..cols + rows {
                r.ue()?;
            }
        }
        r.bit()?;
    }
    let loop_filter_across_slices = r.bit()?;
    let mut deblocking_override = false;
    let mut deblocking_disabled = false;
    if r.bit()? {
        deblocking_override = r.bit()?;
        deblocking_disabled = r.bit()?;
        if !deblocking_disabled {
            r.se()?;
            r.se()?;
        }
    }
    if r.bit()? {
        hevc_scaling_list_data(&mut r)?;
    }
    let lists_modification = r.bit()?;
    r.ue()?;
    let header_extension = r.bit()?;
    let mut chroma_qp_offset_list = false;
    if r.bit()? {
        let range = r.bit()?;
        let multilayer = r.bit()?;
        let three_d = r.bit()?;
        let scc = r.bit()?;
        r.bits(4)?;
        if multilayer || three_d || scc {
            // These extensions add slice header fields that are not covered.
            return None;
        }
        if range {
            if transform_skip {
                r.ue()?;
            }
            r.bit()?;
            chroma_qp_offset_list = r.bit()?;
            if chroma_qp_offset_list {
                r.ue()?;
                let n = r.ue()?;
                if n > 5 {
                    return None;
                }
                for _ in 0..=n {
                    r.se()?;
                    r.se()?;
                }
            }
        }
    }
    Some((
        id,
        HevcPps {
            sps,
            dependent_slices,
            output_flag,
            extra_bits,
            cabac_init,
            num_ref_idx_l0,
            num_ref_idx_l1,
            slice_chroma_qp_offsets,
            weighted_pred,
            weighted_bipred,
            entry_points: tiles || wpp,
            loop_filter_across_slices,
            deblocking_override,
            deblocking_disabled,
            lists_modification,
            header_extension,
            chroma_qp_offset_list,
        },
    ))
}

/// The parameter sets of one track, ready to measure slice headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SliceParams {
    avc_sps: HashMap<u32, AvcSps>,
    avc_pps: HashMap<u32, AvcPps>,
    hevc_sps: HashMap<u32, HevcSps>,
    hevc_pps: HashMap<u32, HevcPps>,
}

impl SliceParams {
    /// The parameter sets of an H.264 track (SPS and PPS NAL units with their header).
    #[must_use]
    pub fn avc(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Self {
        Self {
            avc_sps: sps.iter().filter_map(|n| avc_sps(n)).collect(),
            avc_pps: pps.iter().filter_map(|n| avc_pps(n)).collect(),
            ..Self::default()
        }
    }

    /// The parameter sets of an HEVC track.
    #[must_use]
    pub fn hevc(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Self {
        Self {
            hevc_sps: sps.iter().filter_map(|n| hevc_sps(n)).collect(),
            hevc_pps: pps.iter().filter_map(|n| hevc_pps(n)).collect(),
            ..Self::default()
        }
    }

    /// The bytes of `nal` (an H.264 VCL NAL unit, header included) up to the end of its slice
    /// header, rounded up to a byte. `None` when it cannot be measured.
    #[must_use]
    pub fn avc_header_len(&self, nal: &[u8]) -> Option<usize> {
        let first = *nal.first()?;
        let nal_type = first & 0x1F;
        if nal_type != 1 && nal_type != 5 {
            return None;
        }
        let ref_idc = (first >> 5) & 3;
        let idr = nal_type == 5;
        let payload = &nal[1..];
        let rbsp = unescape(&payload[..payload.len().min(PREFIX)]);
        let mut r = BitReader::new(&rbsp);
        r.ue()?; // first_mb_in_slice
        let slice_type = r.ue()? % 5;
        let (p, b, i_or_si, sp) = (
            slice_type == 0 || slice_type == 3,
            slice_type == 1,
            slice_type == 2 || slice_type == 4,
            slice_type == 3,
        );
        let pps = self.avc_pps.get(&r.ue()?)?;
        let sps = self.avc_sps.get(&pps.sps)?;
        if sps.separate_colour_plane {
            r.skip(2)?;
        }
        r.skip(sps.log2_max_frame_num as usize)?;
        let mut field = false;
        if !sps.frame_mbs_only {
            field = r.bit()?;
            if field {
                r.bit()?;
            }
        }
        if idr {
            r.ue()?;
        }
        if sps.poc_type == 0 {
            r.skip(sps.log2_max_poc_lsb as usize)?;
            if pps.bottom_field_pic_order && !field {
                r.se()?;
            }
        }
        if sps.poc_type == 1 && !sps.delta_pic_order_always_zero {
            r.se()?;
            if pps.bottom_field_pic_order && !field {
                r.se()?;
            }
        }
        if pps.redundant_pic_cnt {
            r.ue()?;
        }
        if b {
            r.bit()?;
        }
        let (mut l0, mut l1) = (pps.num_ref_idx_l0, pps.num_ref_idx_l1);
        if (p || b) && r.bit()? {
            l0 = r.ue()?.checked_add(1).filter(|v| *v <= 32)?;
            if b {
                l1 = r.ue()?.checked_add(1).filter(|v| *v <= 32)?;
            }
        }
        // ref_pic_list_modification()
        let lists = if b {
            2
        } else if i_or_si {
            0
        } else {
            1
        };
        for _ in 0..lists {
            if r.bit()? {
                loop {
                    match r.ue()? {
                        0..=2 => {
                            r.ue()?;
                        }
                        3 => break,
                        _ => return None,
                    }
                }
            }
        }
        if (pps.weighted_pred && p) || (pps.weighted_bipred_idc == 1 && b) {
            r.ue()?;
            if sps.chroma_array_type != 0 {
                r.ue()?;
            }
            for (list, n) in [(0, l0), (1, l1)] {
                if list == 1 && !b {
                    break;
                }
                for _ in 0..n {
                    if r.bit()? {
                        r.se()?;
                        r.se()?;
                    }
                    if sps.chroma_array_type != 0 && r.bit()? {
                        for _ in 0..4 {
                            r.se()?;
                        }
                    }
                }
            }
        }
        if ref_idc != 0 {
            // dec_ref_pic_marking()
            if idr {
                r.skip(2)?;
            } else if r.bit()? {
                loop {
                    match r.ue()? {
                        0 => break,
                        1 | 2 | 4 | 6 => {
                            r.ue()?;
                        }
                        3 => {
                            r.ue()?;
                            r.ue()?;
                        }
                        5 => {}
                        _ => return None,
                    }
                }
            }
        }
        if pps.cabac && !i_or_si {
            r.ue()?;
        }
        r.se()?; // slice_qp_delta
        if sp || slice_type == 4 {
            if sp {
                r.bit()?;
            }
            r.se()?;
        }
        if pps.deblocking_control && r.ue()? != 1 {
            r.se()?;
            r.se()?;
        }
        let bytes = r.position().div_ceil(8);
        if bytes >= rbsp.len() && payload.len() > PREFIX {
            return None;
        }
        Some(1 + raw_len(payload, bytes))
    }

    /// The bytes of `nal` (an HEVC VCL NAL unit, header included) up to the end of its slice
    /// segment header (which ends byte-aligned). `None` when it cannot be measured.
    #[must_use]
    pub fn hevc_header_len(&self, nal: &[u8]) -> Option<usize> {
        let nal_type = (*nal.first()? >> 1) & 0x3F;
        if nal_type > 21 || (10..=15).contains(&nal_type) {
            return None;
        }
        let payload = nal.get(2..)?;
        let rbsp = unescape(&payload[..payload.len().min(PREFIX)]);
        let mut r = BitReader::new(&rbsp);
        let first = r.bit()?;
        if (16..=23).contains(&nal_type) {
            r.bit()?;
        }
        let pps = self.hevc_pps.get(&r.ue()?)?;
        let sps = self.hevc_sps.get(&pps.sps)?;
        let mut dependent = false;
        if !first {
            if pps.dependent_slices {
                dependent = r.bit()?;
            }
            r.skip(sps.ctb_address_bits as usize)?;
        }
        if !dependent {
            r.skip(pps.extra_bits as usize)?;
            let slice_type = r.ue()?;
            if slice_type > 2 {
                return None;
            }
            let (b, p) = (slice_type == 0, slice_type == 1);
            if pps.output_flag {
                r.bit()?;
            }
            if sps.separate_colour_plane {
                r.skip(2)?;
            }
            let mut temporal_mvp = false;
            let mut curr_used = 0u32;
            if nal_type != 19 && nal_type != 20 {
                r.skip(sps.log2_max_poc_lsb as usize)?;
                let count = sps.rps.len();
                let rps = if !r.bit()? {
                    st_ref_pic_set(&mut r, count, count, &sps.rps)?
                } else {
                    let idx = if count > 1 {
                        r.bits(ceil_log2(count as u32))? as usize
                    } else {
                        0
                    };
                    sps.rps.get(idx)?.clone()
                };
                curr_used = rps.used();
                if sps.long_term {
                    let lt_sps = sps.lt_used.len() as u32;
                    let from_sps = if lt_sps > 0 { r.ue()? } else { 0 };
                    let pics = r.ue()?;
                    if from_sps > lt_sps || from_sps + pics > 32 {
                        return None;
                    }
                    for i in 0..from_sps + pics {
                        if i < from_sps {
                            let idx = if lt_sps > 1 {
                                r.bits(ceil_log2(lt_sps))? as usize
                            } else {
                                0
                            };
                            curr_used += u32::from(*sps.lt_used.get(idx)?);
                        } else {
                            r.skip(sps.log2_max_poc_lsb as usize)?;
                            curr_used += u32::from(r.bit()?);
                        }
                        if r.bit()? {
                            r.ue()?;
                        }
                    }
                }
                if sps.temporal_mvp {
                    temporal_mvp = r.bit()?;
                }
            }
            let mut sao = false;
            if sps.sao {
                sao |= r.bit()?;
                if sps.chroma_array_type != 0 {
                    sao |= r.bit()?;
                }
            }
            if p || b {
                let (mut l0, mut l1) = (pps.num_ref_idx_l0, pps.num_ref_idx_l1);
                if r.bit()? {
                    l0 = r.ue()?.checked_add(1).filter(|v| *v <= 15)?;
                    if b {
                        l1 = r.ue()?.checked_add(1).filter(|v| *v <= 15)?;
                    }
                }
                if pps.lists_modification && curr_used > 1 {
                    let bits = ceil_log2(curr_used) as usize;
                    if r.bit()? {
                        r.skip(bits * l0 as usize)?;
                    }
                    if b && r.bit()? {
                        r.skip(bits * l1 as usize)?;
                    }
                }
                if b {
                    r.bit()?;
                }
                if pps.cabac_init {
                    r.bit()?;
                }
                if temporal_mvp {
                    let from_l0 = if b { r.bit()? } else { true };
                    if (from_l0 && l0 > 1) || (!from_l0 && l1 > 1) {
                        r.ue()?;
                    }
                }
                if (pps.weighted_pred && p) || (pps.weighted_bipred && b) {
                    r.ue()?;
                    if sps.chroma_array_type != 0 {
                        r.se()?;
                    }
                    for (list, n) in [(0, l0), (1, l1)] {
                        if list == 1 && !b {
                            break;
                        }
                        let mut luma = Vec::with_capacity(n as usize);
                        for _ in 0..n {
                            luma.push(r.bit()?);
                        }
                        let mut chroma = vec![false; n as usize];
                        if sps.chroma_array_type != 0 {
                            for c in &mut chroma {
                                *c = r.bit()?;
                            }
                        }
                        for (l, c) in luma.into_iter().zip(chroma) {
                            if l {
                                r.se()?;
                                r.se()?;
                            }
                            if c {
                                for _ in 0..4 {
                                    r.se()?;
                                }
                            }
                        }
                    }
                }
                r.ue()?; // five_minus_max_num_merge_cand
            }
            r.se()?; // slice_qp_delta
            if pps.slice_chroma_qp_offsets {
                r.se()?;
                r.se()?;
            }
            if pps.chroma_qp_offset_list {
                r.bit()?;
            }
            let override_flag = pps.deblocking_override && r.bit()?;
            let mut disabled = pps.deblocking_disabled;
            if override_flag {
                disabled = r.bit()?;
                if !disabled {
                    r.se()?;
                    r.se()?;
                }
            }
            if pps.loop_filter_across_slices && (sao || !disabled) {
                r.bit()?;
            }
        }
        if pps.entry_points {
            let n = r.ue()? as usize;
            if n > 0 {
                let len = r.ue()? as usize + 1;
                if len > 32 {
                    return None;
                }
                r.skip(n.checked_mul(len)?)?;
            }
        }
        if pps.header_extension {
            let len = r.ue()? as usize;
            if len > 256 {
                return None;
            }
            r.skip(len * 8)?;
        }
        // byte_alignment(): a one bit, then zeros up to the byte boundary.
        if !r.bit()? {
            return None;
        }
        let bytes = r.position().div_ceil(8);
        if bytes > rbsp.len() || (bytes == rbsp.len() && payload.len() > PREFIX) {
            return None;
        }
        Some(2 + raw_len(payload, bytes))
    }
}

#[cfg(test)]
#[path = "slice_header_tests.rs"]
mod tests;
