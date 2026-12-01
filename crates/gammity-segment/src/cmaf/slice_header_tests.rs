use super::*;
use crate::cmaf::nal::split_annex_b;

fn fixture(name: &str) -> (Vec<u8>, Vec<usize>) {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/slice_headers");
    let data = std::fs::read(dir.join(name)).unwrap();
    let ends = std::fs::read_to_string(dir.join(format!("{name}.headers")))
        .unwrap()
        .lines()
        .map(|l| l.trim().parse().unwrap())
        .collect();
    (data, ends)
}

/// Every slice header of an ffmpeg/x264/x265 fixture measures as ffmpeg's `trace_headers`
/// says (the end of its last element, in RBSP bits from the NAL start; HEVC adds the
/// alignment bit), mapped back to the raw NAL unit.
fn check_fixture(name: &str, hevc: bool) {
    let (data, ends) = fixture(name);
    let nals = split_annex_b(&data);
    let header = if hevc { 2 } else { 1 };
    let kind = |n: &[u8]| {
        if hevc {
            (n[0] >> 1) & 0x3F
        } else {
            n[0] & 0x1F
        }
    };
    let (sps_type, pps_type) = if hevc { (33, 34) } else { (7, 8) };
    let sps: Vec<Vec<u8>> = nals
        .iter()
        .filter(|n| kind(n) == sps_type)
        .map(|n| n.to_vec())
        .collect();
    let pps: Vec<Vec<u8>> = nals
        .iter()
        .filter(|n| kind(n) == pps_type)
        .map(|n| n.to_vec())
        .collect();
    let params = if hevc {
        SliceParams::hevc(&sps, &pps)
    } else {
        SliceParams::avc(&sps, &pps)
    };
    let vcl: Vec<&[u8]> = nals
        .iter()
        .copied()
        .filter(|n| {
            if hevc {
                kind(n) < 32
            } else {
                (1..=5).contains(&kind(n))
            }
        })
        .collect();
    assert_eq!(vcl.len(), ends.len(), "{name}: slices");
    for (k, (nal, end)) in vcl.iter().zip(&ends).enumerate() {
        let bits = if hevc { end + 1 } else { *end };
        let rbsp = bits.div_ceil(8);
        let want = header + raw_len(&nal[header..], rbsp - header);
        let got = if hevc {
            params.hevc_header_len(nal)
        } else {
            params.avc_header_len(nal)
        };
        assert_eq!(got, Some(want), "{name} slice {k} (end at bit {end})");
    }
}

#[test]
fn avc_weighted_prediction_mmco_and_list_modification_match_ffmpeg() {
    check_fixture("avc_weighted.h264", false);
}

#[test]
fn avc_interlaced_cavlc_matches_ffmpeg() {
    check_fixture("avc_interlaced_cavlc.h264", false);
}

#[test]
fn hevc_wpp_entry_points_and_weighted_prediction_match_ffmpeg() {
    check_fixture("hevc_wpp.hevc", true);
}

/// MSB-first bit writer for synthetic parameter sets and slice headers.
#[derive(Default)]
struct W {
    bits: Vec<bool>,
}

impl W {
    fn u(&mut self, v: u64, n: usize) -> &mut Self {
        for i in (0..n).rev() {
            self.bits.push((v >> i) & 1 == 1);
        }
        self
    }

    fn ue(&mut self, v: u64) -> &mut Self {
        let x = v + 1;
        let n = 64 - x.leading_zeros() as usize;
        self.u(0, n - 1).u(x, n)
    }

    fn se(&mut self, v: i64) -> &mut Self {
        let k = if v > 0 { 2 * v - 1 } else { -2 * v };
        self.ue(k as u64)
    }

    fn len(&self) -> usize {
        self.bits.len()
    }

    /// The RBSP: the bits, then `rbsp_trailing_bits`.
    fn rbsp(&self) -> Vec<u8> {
        let mut bits = self.bits.clone();
        bits.push(true);
        while !bits.len().is_multiple_of(8) {
            bits.push(false);
        }
        bits.chunks(8)
            .map(|c| c.iter().fold(0u8, |a, b| (a << 1) | u8::from(*b)))
            .collect()
    }
}

/// Inserts emulation prevention bytes.
fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn nal(header: &[u8], w: &W) -> Vec<u8> {
    let mut v = header.to_vec();
    v.extend(escape(&w.rbsp()));
    v
}

#[test]
fn raw_length_counts_emulation_prevention_bytes() {
    // RBSP 00 00 01 00 00 00 05 is raw 00 00 03 01 00 00 03 00 05.
    let raw = [0, 0, 3, 1, 0, 0, 3, 0, 5];
    assert_eq!(raw_len(&raw, 2), 2);
    assert_eq!(raw_len(&raw, 3), 4);
    assert_eq!(raw_len(&raw, 6), 8);
    assert_eq!(raw_len(&raw, 7), 9);
}

/// An H.264 High profile SPS and a PPS with weighted prediction, then a P slice with list
/// modification (short- and long-term), a weight table with chroma weights and every
/// memory management control operation (long-term marking included). Its first field
/// makes the RBSP need emulation prevention bytes.
#[test]
fn avc_long_term_references_and_every_mmco_measure_exactly() {
    let mut sps = W::default();
    sps.u(100, 8)
        .u(0, 8)
        .u(40, 8)
        .ue(0)
        .ue(1)
        .ue(0)
        .ue(0)
        .u(0, 1)
        .u(0, 1);
    sps.ue(0)
        .ue(0)
        .ue(2)
        .ue(4)
        .u(0, 1)
        .ue(19)
        .ue(14)
        .u(1, 1)
        .u(1, 1)
        .u(0, 1)
        .u(0, 1);
    let mut pps = W::default();
    pps.ue(0)
        .ue(0)
        .u(1, 1)
        .u(0, 1)
        .ue(0)
        .ue(2)
        .ue(0)
        .u(1, 1)
        .u(0, 2);
    pps.se(0).se(0).se(0).u(1, 1).u(0, 1).u(0, 1);
    let params = SliceParams::avc(&[nal(&[0x67], &sps)], &[nal(&[0x68], &pps)]);

    let mut s = W::default();
    s.ue((1 << 23) - 1); // first_mb_in_slice: 23 zero bits, so the RBSP starts 00 00 01.
    s.ue(0).ue(0).u(3, 4).u(10, 6);
    s.u(1, 1).ue(1); // two references
    s.u(1, 1).ue(0).ue(5).ue(2).ue(1).ue(3); // list modification
    s.ue(5).ue(3); // weight denominators
    s.u(1, 1).se(-3).se(7).u(1, 1).se(1).se(-1).se(2).se(0);
    s.u(0, 1).u(0, 1);
    s.u(1, 1); // adaptive_ref_pic_marking_mode_flag
    s.ue(1)
        .ue(4)
        .ue(3)
        .ue(0)
        .ue(1)
        .ue(2)
        .ue(2)
        .ue(6)
        .ue(0)
        .ue(4)
        .ue(2)
        .ue(5)
        .ue(0);
    s.ue(1).se(-2).ue(0).se(1).se(-1);
    let end = s.len();
    s.u(0x5A5A, 16); // slice data
    let slice = nal(&[0x41], &s);
    assert!(slice[1..4] == [0, 0, 3], "the header is escaped");
    let want = 1 + raw_len(&slice[1..], end.div_ceil(8));
    assert_eq!(params.avc_header_len(&slice), Some(want));
    // Without the PPS: unknown.
    assert_eq!(SliceParams::default().avc_header_len(&slice), None);
}

/// An HEVC SPS with two sub-layers, scaling lists, inter-predicted reference picture sets
/// and long-term pictures; a PPS with dependent slices, extra header bits, tiles and WPP,
/// list modification, a header extension and the range extension (chroma QP offset lists).
fn hevc_params() -> SliceParams {
    let mut sps = W::default();
    sps.u(0, 4).u(1, 3).u(1, 1);
    sps.u(0x0123_4567_89ab_cdef, 64).u(0x1234_5678, 32); // general profile and level
    sps.u(1, 1)
        .u(1, 1)
        .u(0, 14)
        .u(0xAB, 64)
        .u(0x12_3456, 24)
        .u(90, 8); // sub-layer
    sps.ue(0)
        .ue(1)
        .ue(1920)
        .ue(1080)
        .u(1, 1)
        .ue(0)
        .ue(0)
        .ue(0)
        .ue(4);
    sps.ue(2).ue(2).ue(4).u(1, 1);
    for _ in 0..2 {
        sps.ue(4).ue(0).ue(0);
    }
    sps.ue(0).ue(3).ue(0).ue(3).ue(1).ue(1);
    sps.u(1, 1).u(1, 1); // scaling lists with data
    for size_id in 0..4u32 {
        let step = if size_id == 3 { 3 } else { 1 };
        for m in (0..6).step_by(step) {
            if size_id == 2 && m == 0 {
                sps.u(1, 1).se(4);
                for _ in 0..64 {
                    sps.se(1);
                }
            } else {
                sps.u(0, 1).ue(0);
            }
        }
    }
    sps.u(1, 1).u(1, 1).u(0, 1); // amp, sao, pcm
    sps.ue(3);
    sps.ue(2).ue(1).ue(0).u(1, 1).ue(1).u(1, 1).ue(0).u(0, 1); // set 0: -1, -3 | 1
    sps.u(1, 1)
        .u(1, 1)
        .ue(0)
        .u(1, 1)
        .u(1, 1)
        .u(0, 1)
        .u(1, 1)
        .u(1, 1); // set 1: predicted
    sps.u(0, 1).ue(1).ue(0).ue(3).u(1, 1); // set 2: -4
    sps.u(1, 1).ue(2).u(5, 8).u(1, 1).u(9, 8).u(0, 1); // long-term pictures
    sps.u(1, 1).u(1, 1).u(0, 1).u(0, 1);
    let mut pps = W::default();
    pps.ue(0)
        .ue(0)
        .u(1, 1)
        .u(1, 1)
        .u(2, 3)
        .u(0, 1)
        .u(1, 1)
        .ue(1)
        .ue(0)
        .se(0);
    pps.u(0, 1)
        .u(1, 1)
        .u(1, 1)
        .ue(1)
        .se(0)
        .se(0)
        .u(1, 1)
        .u(1, 1)
        .u(1, 1)
        .u(0, 1);
    pps.u(1, 1).u(1, 1); // tiles, WPP
    pps.ue(1).ue(1).u(0, 1).ue(14).ue(7).u(1, 1);
    pps.u(1, 1); // loop filter across slices
    pps.u(1, 1).u(1, 1).u(0, 1).se(1).se(0); // deblocking control
    pps.u(0, 1).u(1, 1).ue(0).u(1, 1); // lists modification, header extension
    pps.u(1, 1).u(1, 1).u(0, 3).u(0, 4); // range extension only
    pps.ue(0)
        .u(0, 1)
        .u(1, 1)
        .ue(0)
        .ue(1)
        .se(1)
        .se(-1)
        .se(2)
        .se(-2)
        .ue(0)
        .ue(0);
    SliceParams::hevc(&[nal(&[0x42, 0x01], &sps)], &[nal(&[0x44, 0x01], &pps)])
}

#[test]
fn hevc_parameter_sets_parse_with_predicted_sets_and_long_term_pictures() {
    let p = hevc_params();
    let sps = &p.hevc_sps[&0];
    assert_eq!(sps.ctb_address_bits, 9, "30 x 17 CTBs of 64");
    assert_eq!(sps.rps.len(), 3);
    assert_eq!(sps.rps[0].s0, vec![(-1, true), (-3, true)]);
    assert_eq!(sps.rps[0].s1, vec![(1, false)]);
    assert_eq!(sps.rps[1].s0, vec![(-1, true), (-2, true), (-4, true)]);
    assert!(sps.rps[1].s1.is_empty());
    assert_eq!(sps.rps[2].s0, vec![(-4, true)]);
    assert_eq!(sps.lt_used, vec![true, false]);
    let pps = &p.hevc_pps[&0];
    assert!(pps.entry_points && pps.header_extension && pps.chroma_qp_offset_list);
    assert_eq!(pps.extra_bits, 2);
}

/// A B slice segment with everything optional: a predicted reference picture set in the
/// slice, long-term pictures from the SPS and the slice, list modification, collocated
/// reference, a weight table, chroma QP offsets, deblocking override, tile and wavefront
/// entry points and a header extension.
#[test]
fn hevc_slice_with_every_optional_field_measures_exactly() {
    let params = hevc_params();
    let mut s = W::default();
    s.u(0, 1)
        .ue(0)
        .u(0, 1)
        .u(30, 9)
        .u(0b10, 2)
        .ue(0)
        .u(1, 1)
        .u(33, 8);
    s.u(0, 1)
        .u(1, 1)
        .ue(1)
        .u(0, 1)
        .ue(1)
        .u(1, 1)
        .u(0, 1)
        .u(1, 1)
        .u(1, 1)
        .u(1, 1);
    s.ue(1).ue(1).u(0, 1).u(1, 1).ue(2).u(7, 8).u(1, 1).u(0, 1); // long-term
    s.u(1, 1).u(1, 1).u(0, 1); // temporal MVP, SAO luma, SAO chroma
    s.u(1, 1).ue(2).ue(1); // 3 and 2 references
    // NumPicTotalCurr 5 (3 short-term, 2 long-term): 3-bit list entries.
    s.u(1, 1).u(1, 3).u(2, 3).u(4, 3).u(1, 1).u(0, 3).u(3, 3);
    s.u(0, 1).u(1, 1).u(0, 1).ue(1); // mvd_l1_zero, cabac_init, collocated from L1, idx
    s.ue(6).se(-1);
    s.u(1, 1).u(0, 1).u(1, 1).u(0, 1).u(1, 1).u(0, 1);
    s.se(2).se(-3).se(1).se(1).se(1).se(1).se(0).se(1);
    s.u(0, 1).u(0, 1).u(1, 1).u(0, 1).se(1).se(2).se(3).se(4);
    s.ue(2)
        .se(3)
        .se(-1)
        .se(1)
        .u(1, 1)
        .u(1, 1)
        .u(0, 1)
        .se(-2)
        .se(1)
        .u(1, 1);
    s.ue(3).ue(15).u(1000, 16).u(2000, 16).u(3000, 16);
    s.ue(2).u(0xBEEF, 16);
    s.u(1, 1);
    while !s.len().is_multiple_of(8) {
        s.u(0, 1);
    }
    let end = s.len();
    s.u(0xC0DE, 16); // slice data
    let slice = nal(&[0x02, 0x01], &s);
    let want = 2 + raw_len(&slice[2..], end / 8);
    assert_eq!(params.hevc_header_len(&slice), Some(want));

    // A dependent slice segment: straight to the entry points.
    let mut d = W::default();
    d.u(0, 1)
        .ue(0)
        .u(1, 1)
        .u(100, 9)
        .ue(1)
        .ue(7)
        .u(200, 8)
        .ue(0)
        .u(1, 1);
    while !d.len().is_multiple_of(8) {
        d.u(0, 1);
    }
    let end = d.len();
    d.u(0xAA, 8);
    let dep = nal(&[0x02, 0x01], &d);
    assert_eq!(
        params.hevc_header_len(&dep),
        Some(2 + raw_len(&dep[2..], end / 8))
    );
    // A missing alignment bit is not a header.
    let mut bad = W::default();
    bad.u(0, 1).ue(0).u(1, 1).u(100, 9).ue(0).ue(0).u(0, 1);
    assert_eq!(params.hevc_header_len(&nal(&[0x02, 0x01], &bad)), None);
}
