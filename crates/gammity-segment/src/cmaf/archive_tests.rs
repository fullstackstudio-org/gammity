//! Tests of the stateless archive remux (AD-68) with the ffmpeg fixtures.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bytes::Bytes;

use super::*;
use crate::cmaf::encrypt::{CencConfig, ContentKey, DrmSystem, Scheme, decrypt_sample};
use crate::cmaf::{boxes, mp4file};
use crate::mp4check::{
    check_fragment, check_fragment_protection, check_init, check_init_protection,
};
use crate::testing::looped;
use crate::{Cutter, CutterConfig, Segment};

const PASS_90K: u64 = 50 * 3600;
/// 2026-11-30T12:00:00Z.
const T0: i64 = 1_796_040_000_000;

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The fixture looped `passes` times, cut in segments of about one second.
fn cut(name: &str, passes: u64, start_90k: u64) -> Vec<Segment> {
    let data = looped(&fixture(name), passes, PASS_90K, start_90k);
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(1)));
    let start = Instant::now();
    let mut out = Vec::new();
    for (i, chunk) in data.chunks(1316).enumerate() {
        cutter.push(
            &Bytes::copy_from_slice(chunk),
            start + Duration::from_millis(i as u64),
            &mut out,
        );
    }
    out
}

/// Recorded segments: wall-clock starts that follow the durations with some arrival jitter.
fn recorded(segs: &[Segment]) -> Vec<(Vec<u8>, i64)> {
    let mut at = T0;
    segs.iter()
        .enumerate()
        .map(|(i, s)| {
            let jitter = [0, 37, -21, 64, 5][i % 5];
            let r = (s.to_vec(), at + jitter);
            at += i64::try_from(s.duration_90k / 90).unwrap();
            r
        })
        .collect()
}

fn input<'a>(
    segs: &'a [Segment],
    rec: &'a [(Vec<u8>, i64)],
    i: usize,
    tail: bool,
) -> SegmentInput<'a> {
    SegmentInput {
        data: &rec[i].0,
        next: tail
            .then(|| rec.get(i + 1).map(|r| r.0.as_slice()))
            .flatten(),
        sequence: 1000 + i as u64,
        start_ms: rec[i].1,
        start_pts: segs[i].start_pts,
        duration_90k: segs[i].duration_90k,
        keyframe: segs[i].keyframe,
    }
}

#[test]
fn archive_time_is_congruent_and_near_the_wall_clock() {
    let wall = T0 as u64 * 90;
    for pts in [0u64, 1, WRAP / 2 - 1, WRAP / 2, WRAP - 1, wall % WRAP] {
        let t = archive_time(pts, T0);
        assert_eq!(t % WRAP, pts, "congruent for {pts}");
        assert!(
            t.abs_diff(wall) <= WRAP / 2,
            "near the wall clock for {pts}"
        );
    }
    // Consecutive segments of one run keep their PTS distance, whatever the arrival jitter.
    let pts = (wall + 12_345) % WRAP;
    let a = archive_time(pts, T0);
    let b = archive_time((pts + 540_000) % WRAP, T0 + 6_000 + 250);
    assert_eq!(b - a, 540_000);
    assert_eq!(segment_time(None, T0), wall);
}

#[test]
fn track_names_round_trip() {
    for (name, i) in [("video", 0), ("audio0", 1), ("audio7", 8)] {
        assert_eq!(track_index(name), Some(i));
        assert_eq!(track_name(i), name);
    }
    for bad in ["audio8", "audio", "audio01", "Video", "sub0", ""] {
        assert_eq!(track_index(bad), None, "{bad}");
    }
}

#[test]
fn a_segment_remuxes_to_the_same_bytes_every_time() {
    let segs = cut("h264_aac_spts.ts", 6, 0);
    assert!(segs.len() >= 8, "{} segments", segs.len());
    let rec = recorded(&segs);
    for i in 1..segs.len() - 1 {
        let a = remux_segment(&input(&segs, &rec, i, true), None).unwrap();
        let b = remux_segment(&input(&segs, &rec, i, true), None).unwrap();
        assert_eq!(a, b, "segment {i}");
        for (t, f) in a.period.tracks.iter().zip(&a.fragments) {
            assert_eq!(check_init(&t.init).unwrap().timescale, t.timescale);
            let info = check_fragment(&f.data).unwrap();
            assert_eq!(info.base_time, f.base_time);
            assert_eq!(info.sequence, 1000 + i as u32);
            assert_eq!(t.key, t.name);
        }
        assert_eq!(a.period.id, u64::try_from(rec[i].1).unwrap());
        assert_eq!(a.start_90k, segment_time(segs[i].start_pts, rec[i].1));
        let names: Vec<&str> = a.period.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["video", "audio0"]);
    }
}

#[test]
fn consecutive_remuxes_continue_one_timeline() {
    let segs = cut("h264_aac_spts.ts", 8, 0);
    let rec = recorded(&segs);
    let remuxed: Vec<CmafSegment> = (0..segs.len() - 1)
        .map(|i| remux_segment(&input(&segs, &rec, i, true), None).unwrap())
        .collect();
    for w in remuxed.windows(2) {
        // Video: exactly back to back.
        let (a, b) = (&w[0].fragments[0], &w[1].fragments[0]);
        assert_eq!(a.end(), b.base_time, "video at {}", w[1].sequence);
        // Audio: back to back within two frames (1024 samples at 48 kHz): the fixture's audio
        // is a little longer than its video, so the looped source overlaps at every seam.
        let (a, b) = (&w[0].fragments[1], &w[1].fragments[1]);
        assert!(
            a.end().abs_diff(b.base_time) < 2048,
            "audio {} vs {}",
            a.end(),
            b.base_time
        );
        // The manifest start of the next segment is where this one ends.
        assert_eq!(w[0].start_90k + w[0].duration_90k, w[1].start_90k);
    }
}

/// Moves the packets after the start of the last PES of `pid` in `a` (the rest of that PES)
/// to the front of `b`, behind its PSI: the PES then straddles the cut, as broadcast
/// multiplexers interleave them.
fn straddle(a: &mut Vec<u8>, b: &mut Vec<u8>, pid: u16) -> bool {
    let pid_of = |p: &[u8]| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
    let packets: Vec<Vec<u8>> = a.chunks(188).map(<[u8]>::to_vec).collect();
    let Some(start) = packets
        .iter()
        .rposition(|p| pid_of(p) == pid && p[1] & 0x40 != 0)
    else {
        return false;
    };
    let (mut keep, mut moved) = (Vec::new(), Vec::new());
    for (i, p) in packets.into_iter().enumerate() {
        if i > start && pid_of(&p) == pid {
            moved.extend_from_slice(&p);
        } else {
            keep.extend_from_slice(&p);
        }
    }
    if moved.is_empty() {
        // The last PES fits one packet.
        return false;
    }
    // Behind PAT and PMT (the first two packets of a segment).
    let mut joined = b[..2 * 188].to_vec();
    joined.extend_from_slice(&moved);
    joined.extend_from_slice(&b[2 * 188..]);
    *a = keep;
    *b = joined;
    true
}

#[test]
fn the_next_segment_finishes_the_last_audio_pes() {
    // AC-3 frames take several packets each.
    let segs = cut("hevc_ac3_spts.ts", 6, 0);
    let mut rec = recorded(&segs);
    // The first segment whose last audio PES has more than one packet.
    let i = (1..segs.len() - 2)
        .find(|&i| {
            let (head, tail) = rec.split_at_mut(i + 1);
            straddle(&mut head[i].0, &mut tail[0].0, 0xFB1)
        })
        .expect("a PES of more than one packet");
    let with = remux_segment(&input(&segs, &rec, i, true), None).unwrap();
    let without = remux_segment(&input(&segs, &rec, i, false), None).unwrap();
    assert!(
        with.fragments[1].samples > without.fragments[1].samples,
        "{} vs {}",
        with.fragments[1].samples,
        without.fragments[1].samples
    );
    assert_eq!(
        with.fragments[0], without.fragments[0],
        "video does not change"
    );
    // The next segment leaves the moved packets out: its audio starts at its own first PES,
    // right where this segment's audio ends.
    let next = remux_segment(&input(&segs, &rec, i + 1, true), None).unwrap();
    assert!(
        with.fragments[1]
            .end()
            .abs_diff(next.fragments[1].base_time)
            < 2 * 1536
    );
}

#[test]
fn a_wrap_of_the_33_bit_clock_keeps_the_timeline() {
    let segs = cut("h264_aac_spts.ts", 6, WRAP - 3 * PASS_90K);
    let rec = recorded(&segs);
    let remuxed: Vec<CmafSegment> = (0..segs.len() - 1)
        .map(|i| remux_segment(&input(&segs, &rec, i, true), None).unwrap())
        .collect();
    for w in remuxed.windows(2) {
        assert_eq!(w[0].fragments[0].end(), w[1].fragments[0].base_time);
    }
}

#[test]
fn mpeg2_video_is_unsupported() {
    let segs = cut("mpeg2_mp2_spts.ts", 3, 0);
    let rec = recorded(&segs);
    let err = remux_segment(&input(&segs, &rec, 0, true), None).unwrap_err();
    assert!(
        matches!(err, RemuxError::Unsupported(ref r) if r.contains("MPEG-2 video")),
        "{err:?}"
    );
    let p = probe(&rec[0].0);
    assert!(p.unsupported.is_some());
}

#[test]
fn probes_see_the_configuration_and_its_changes() {
    let segs = cut("h264_aac_spts.ts", 4, 0);
    let rec = recorded(&segs);
    let a = probe(&rec[1].0[..rec[1].0.len().min(64 * 1024)]);
    let b = probe(&rec[2].0);
    assert_eq!(a.tracks.len(), 2);
    assert!(matches!(a.tracks[0].entry, Some(SampleEntry::Avc(_))));
    assert!(a.continues_with(&b));
    // Another SPS level: another decoder configuration.
    let mut changed = rec[2].0.clone();
    let at = changed
        .windows(4)
        .position(|w| w == [0, 0, 1, 0x67])
        .expect("an SPS in the segment");
    changed[at + 6] ^= 0x01;
    let c = probe(&changed);
    assert!(!a.continues_with(&c));
    // A segment with other tracks.
    let hevc = cut("hevc_ac3_spts.ts", 2, 0);
    assert!(!a.continues_with(&probe(&hevc[0].to_vec())));
}

#[test]
fn hevc_with_two_audio_tracks_remuxes() {
    let segs = cut("hevc_ac3_spts.ts", 4, 0);
    let rec = recorded(&segs);
    let s = remux_segment(&input(&segs, &rec, 1, true), None).unwrap();
    let names: Vec<&str> = s.period.tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["video", "audio0", "audio1"]);
    assert_eq!(
        check_init(&s.period.tracks[0].init).unwrap().sample_entry,
        "hvc1"
    );
}

fn encryptor(scheme: Scheme) -> Arc<Encryptor> {
    Arc::new(
        Encryptor::with_constant_iv(
            CencConfig {
                scheme,
                keys: vec![ContentKey::new([1; 16], [2; 16])],
                rotate_s: 0,
                systems: vec![DrmSystem::ClearKey],
                pssh_data: Vec::new(),
                source: None,
            },
            [7; 16],
        )
        .unwrap()
        .with_derived_ivs(),
    )
}

fn prot(enc: &Arc<Encryptor>, stream: &str) -> Protection {
    Protection {
        encryptor: Arc::clone(enc),
        period: 0,
        salt: iv_salt(stream, "dash"),
    }
}

/// Every `cenc` IV of every track of `s`, with the clear sample it encrypts.
fn ivs_of(s: &CmafSegment, clear: &CmafSegment) -> Vec<([u8; 16], Vec<u8>)> {
    let mut out = Vec::new();
    for (f, c) in s.fragments.iter().zip(&clear.fragments) {
        let p = check_fragment_protection(&f.data, 16).unwrap();
        let read = mp4file::read_fragment(&c.data).unwrap();
        let mut at = read.payload.start;
        for ((iv, _), info) in p[0].samples.iter().zip(&read.samples) {
            let len = info.size as usize;
            out.push((
                iv.as_slice().try_into().unwrap(),
                c.data[at..at + len].to_vec(),
            ));
            at += len;
        }
    }
    out
}

#[test]
fn encrypted_remuxes_are_deterministic_protected_and_decrypt() {
    let segs = cut("h264_aac_spts.ts", 4, 0);
    let rec = recorded(&segs);
    for scheme in [Scheme::Cenc, Scheme::Cbcs] {
        let enc = encryptor(scheme);
        let pr = prot(&enc, "news");
        let a = remux_segment(&input(&segs, &rec, 1, true), Some(&pr)).unwrap();
        let b = remux_segment(&input(&segs, &rec, 1, true), Some(&pr)).unwrap();
        assert_eq!(a.fragments, b.fragments, "{scheme:?}");
        assert_eq!(a.drm_period, Some(0));
        let clear = remux_segment(&input(&segs, &rec, 1, true), None).unwrap();
        let iv_size = if scheme == Scheme::Cenc { 16 } else { 0 };
        for (i, t) in a.period.tracks.iter().enumerate() {
            let p = check_init_protection(&t.init)
                .unwrap()
                .expect("a protected init");
            assert_eq!(p.kid, [1; 16]);
            assert_eq!(p.iv_size, iv_size);
            // Round trip: every sample decrypts to the clear remux.
            let chunks = check_fragment_protection(&a.fragments[i].data, iv_size).unwrap();
            let read = mp4file::read_fragment(&clear.fragments[i].data).unwrap();
            let mut at = read.payload.start;
            for (((iv, subs), data), info) in chunks[0]
                .samples
                .iter()
                .zip(&chunks[0].data)
                .zip(&read.samples)
            {
                let aux = boxes::SampleAux {
                    iv: iv.clone(),
                    subsamples: subs
                        .iter()
                        .map(|&(clear, protected)| boxes::Subsample { clear, protected })
                        .collect(),
                };
                let plain = decrypt_sample(
                    scheme,
                    &[2; 16],
                    &[7; 16],
                    &aux,
                    data,
                    t.kind == TrackKind::Video,
                );
                let len = info.size as usize;
                assert_eq!(plain, &clear.fragments[i].data[at..at + len], "{scheme:?}");
                at += len;
            }
        }
    }
}

#[test]
fn cenc_ivs_never_repeat_over_different_content() {
    let segs = cut("h264_aac_spts.ts", 4, 0);
    let rec = recorded(&segs);
    let enc = encryptor(Scheme::Cenc);
    let clear = |i: usize, tail: bool| remux_segment(&input(&segs, &rec, i, tail), None).unwrap();
    let a = remux_segment(&input(&segs, &rec, 1, true), Some(&prot(&enc, "news"))).unwrap();
    // Another stream with the same key and the same segment start: disjoint IVs.
    let b = remux_segment(&input(&segs, &rec, 1, true), Some(&prot(&enc, "sport"))).unwrap();
    let ia = ivs_of(&a, &clear(1, true));
    let ib = ivs_of(&b, &clear(1, true));
    for (iv, _) in &ia {
        assert!(ib.iter().all(|(o, _)| o != iv), "two streams share an IV");
        assert_eq!(&iv[12..], &[0; 4], "the block counter starts at zero");
    }
    // Within a segment and over its tracks: one IV per sample.
    let mut all: Vec<[u8; 16]> = ia.iter().map(|(iv, _)| *iv).collect();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), ia.len());
    // The same segment remuxed without its tail (other audio samples): an IV that appears in
    // both only ever encrypts the same bytes.
    let c = remux_segment(&input(&segs, &rec, 1, false), Some(&prot(&enc, "news"))).unwrap();
    let ic = ivs_of(&c, &clear(1, false));
    for (iv, data) in &ic {
        if let Some((_, other)) = ia.iter().find(|(o, _)| o == iv) {
            assert_eq!(data, other, "one IV over two different samples");
        }
    }
}

#[test]
fn counter_ivs_are_refused_for_the_archive() {
    let segs = cut("h264_aac_spts.ts", 3, 0);
    let rec = recorded(&segs);
    let plain = Arc::new(
        Encryptor::with_constant_iv(
            CencConfig {
                scheme: Scheme::Cenc,
                keys: vec![ContentKey::new([1; 16], [2; 16])],
                rotate_s: 0,
                systems: vec![DrmSystem::ClearKey],
                pssh_data: Vec::new(),
                source: None,
            },
            [7; 16],
        )
        .unwrap(),
    );
    let err = remux_segment(&input(&segs, &rec, 1, true), Some(&prot(&plain, "news"))).unwrap_err();
    assert!(matches!(err, RemuxError::KeyUnavailable(_)), "{err:?}");
}
