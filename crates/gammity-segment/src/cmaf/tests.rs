//! Tests of the CMAF packager with the ffmpeg fixtures: MP4 structure (independent box
//! parser), timeline continuity, A/V sync over ten minutes, PTS wrap, periods and broken
//! input.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use gammity_ts::pes::encode_timestamp;

use super::*;
use crate::mp4check::{
    FragmentInfo, check_chunked, check_fragment, check_init, check_length_prefixed,
};
use crate::{Cut, Cutter, CutterConfig};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Plays a TS file in a loop: every pass is shifted by `period_90k` (PTS, DTS and PCR) and
/// the continuity counters continue, so the result is one continuous stream. A `wrap_at`
/// start value lets the timestamps cross 2^33.
struct Looper {
    data: Vec<u8>,
    period_90k: u64,
    start_90k: u64,
    cc: HashMap<u16, u8>,
    /// From this pass on, the H.264 SPS gets this `level_idc` (another decoder
    /// configuration, the timestamps go on).
    sps_level: Option<(u64, u8)>,
}

impl Looper {
    fn new(data: Vec<u8>, period_90k: u64, start_90k: u64) -> Self {
        Self {
            data,
            period_90k,
            start_90k,
            cc: HashMap::new(),
            sps_level: None,
        }
    }

    fn pass(&mut self, n: u64) -> Vec<u8> {
        let shift = self.start_90k + n * self.period_90k;
        let mut out = self.data.clone();
        for p in out.chunks_mut(188) {
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            let afc = (p[3] >> 4) & 3;
            if afc & 1 != 0 && pid != 0x1FFF {
                let cc = self.cc.entry(pid).or_insert(p[3] & 0x0F);
                if n > 0 || *cc != p[3] & 0x0F {
                    *cc = (*cc + 1) & 0x0F;
                }
                p[3] = (p[3] & 0xF0) | *cc;
            }
            let mut payload = 4;
            if afc & 2 != 0 {
                let len = usize::from(p[4]);
                if len >= 7 && p[5] & 0x10 != 0 {
                    let base = (u64::from(p[6]) << 25)
                        | (u64::from(p[7]) << 17)
                        | (u64::from(p[8]) << 9)
                        | (u64::from(p[9]) << 1)
                        | u64::from(p[10] >> 7);
                    let base = (base + shift) & ((1 << 33) - 1);
                    p[6] = (base >> 25) as u8;
                    p[7] = (base >> 17) as u8;
                    p[8] = (base >> 9) as u8;
                    p[9] = (base >> 1) as u8;
                    p[10] = (p[10] & 0x7F) | (((base & 1) as u8) << 7);
                }
                payload = 5 + len;
            }
            if p[1] & 0x40 != 0 && afc & 1 != 0 && payload + 14 <= 188 {
                let pes = &mut p[payload..];
                if pes[..3] == [0, 0, 1] && pes[3] >= 0xBD && pes[6] & 0xC0 == 0x80 {
                    let flags = pes[7] >> 6;
                    let read = |b: &[u8]| {
                        (u64::from(b[0] >> 1 & 7) << 30)
                            | (u64::from(b[1]) << 22)
                            | (u64::from(b[2] >> 1) << 15)
                            | (u64::from(b[3]) << 7)
                            | u64::from(b[4] >> 1)
                    };
                    if flags & 2 != 0 {
                        let pts = (read(&pes[9..14]) + shift) & ((1 << 33) - 1);
                        let prefix = if flags == 3 { 3 } else { 2 };
                        pes[9..14].copy_from_slice(&encode_timestamp(prefix, pts));
                    }
                    if flags == 3 {
                        let dts = (read(&pes[14..19]) + shift) & ((1 << 33) - 1);
                        pes[14..19].copy_from_slice(&encode_timestamp(1, dts));
                    }
                }
            }
        }
        if let Some((from, level)) = self.sps_level
            && n >= from
        {
            // `00 00 01 67 profile constraints level`: the SPS sits whole in one packet.
            let mut at = 0;
            while let Some(i) = out[at..].windows(4).position(|w| w == [0, 0, 1, 0x67]) {
                let level_at = at + i + 6;
                out[level_at] = level;
                at = level_at;
            }
        }
        out
    }
}

/// Feeds `passes` of the looper (each `pass_secs` of wall-clock time) through a cutter and
/// a packager, as if in real time.
fn run_timed(looper: Looper, passes: u64, target_s: u64, pass_secs: f64) -> Vec<Packaged> {
    run_with_outage(looper, passes, target_s, pass_secs, None)
}

/// [`run_timed`] with the source away for `outage.1` seconds before pass `outage.0`.
fn run_with_outage(
    looper: Looper,
    passes: u64,
    target_s: u64,
    pass_secs: f64,
    outage: Option<(u64, f64)>,
) -> Vec<Packaged> {
    run_encrypted(looper, passes, target_s, pass_secs, outage, None)
}

/// [`run_with_outage`] with common encryption (AD-67) when `drm` is set.
fn run_encrypted(
    looper: Looper,
    passes: u64,
    target_s: u64,
    pass_secs: f64,
    outage: Option<(u64, f64)>,
    drm: Option<Arc<encrypt::Encryptor>>,
) -> Vec<Packaged> {
    run_encrypted_at(
        looper,
        passes,
        target_s,
        pass_secs,
        outage,
        drm,
        1_800_000_000,
    )
}

/// [`run_encrypted`] starting at wall-clock time `wall_s` (UTC seconds).
fn run_encrypted_at(
    mut looper: Looper,
    passes: u64,
    target_s: u64,
    pass_secs: f64,
    outage: Option<(u64, f64)>,
    drm: Option<Arc<encrypt::Encryptor>>,
    wall_s: u64,
) -> Vec<Packaged> {
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(target_s)));
    let mut packager = Packager::new(PackagerConfig {
        target: Duration::from_secs(target_s),
    })
    .with_encryption(drm);
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(wall_s);
    let mut out = Vec::new();
    let mut finished = Vec::new();
    let mut sequence = 1000;
    let mut elapsed = 0.0;
    for n in 0..passes {
        if let Some((at, secs)) = outage
            && at == n
        {
            elapsed += secs;
        }
        let data = looper.pass(n);
        let chunks = data.len().div_ceil(1316);
        for chunk in data.chunks(1316) {
            elapsed += pass_secs / chunks as f64;
            let offset = Duration::from_secs_f64(elapsed);
            cutter.push(
                &Bytes::copy_from_slice(chunk),
                start + offset,
                &mut finished,
            );
            for segment in finished.drain(..) {
                out.push(packager.push(&segment, sequence, wall + offset));
                sequence += 1;
            }
        }
    }
    out
}

fn segments(results: Vec<Packaged>) -> Vec<CmafSegment> {
    results
        .into_iter()
        .filter_map(|r| match r {
            Packaged::Segment(s) => Some(s),
            _ => None,
        })
        .collect()
}

/// Validates every init and media segment and the timeline of every track.
fn validate(segs: &[CmafSegment]) {
    validate_with(segs, false);
}

/// [`validate`]; `chunked`: the segments are made of CMAF chunks (low latency), whose
/// `mfhd` numbers count chunks rather than segments.
fn validate_with(segs: &[CmafSegment], chunked: bool) {
    assert!(!segs.is_empty());
    let mut checked_inits = std::collections::HashSet::new();
    let mut ends: HashMap<String, (u64, u32, u64)> = HashMap::new();
    for s in segs {
        assert_eq!(s.fragments.len(), s.period.tracks.len());
        for (t, f) in s.period.tracks.iter().zip(&s.fragments) {
            if checked_inits.insert(t.key.clone()) {
                let init = check_init(&t.init).unwrap_or_else(|e| panic!("{}: {e}", t.key));
                assert_eq!(init.timescale, t.timescale);
                assert_eq!(
                    init.handler,
                    if t.kind == TrackKind::Video {
                        "vide"
                    } else {
                        "soun"
                    }
                );
            }
            let chunks =
                check_chunked(&f.data).unwrap_or_else(|e| panic!("{} {}: {e}", t.key, s.sequence));
            if chunked {
                assert!(u64::from(chunks[0].sequence) >= s.sequence & 0xFFFF_FFFF);
            } else {
                // A one-piece segment is exactly what `check_fragment` accepts.
                assert_eq!(chunks.len(), 1);
                check_fragment(&f.data).unwrap();
                assert_eq!(u64::from(chunks[0].sequence), s.sequence & 0xFFFF_FFFF);
            }
            let info = merged(&chunks);
            assert_eq!(info.base_time, f.base_time);
            assert_eq!(info.duration(), f.duration);
            assert_eq!(info.durations.len(), f.samples as usize);
            assert!(
                info.durations.iter().all(|d| *d > 0),
                "zero duration in {}",
                t.key
            );
            if t.kind == TrackKind::Video {
                assert_eq!(
                    info.flags[0],
                    boxes::FLAGS_SYNC,
                    "video segment must start with a sync sample"
                );
                assert!(
                    info.cts.iter().all(|c| *c >= 0),
                    "composition offsets are not negative"
                );
                // Every sample is a sequence of complete NAL units.
                let boxes = crate::mp4check::parse_boxes(&f.data, 0).unwrap();
                let payload: Vec<u8> = boxes
                    .iter()
                    .filter(|b| b.kind == "mdat")
                    .flat_map(|b| b.payload.iter().copied())
                    .collect();
                let mut at = 0;
                let av1 = matches!(t.entry, boxes::SampleEntry::Av1(_));
                for size in &info.sizes {
                    let sample = &payload[at..at + *size as usize];
                    // AV1 samples are section 5 OBUs instead.
                    if av1 {
                        assert!(gammity_ts::av1::parse_obus(sample).is_some());
                    } else {
                        check_length_prefixed(sample).unwrap();
                    }
                    at += *size as usize;
                }
            }
            // Continuity: each fragment starts where the previous one of the same logical
            // track ended (audio may skip less than one frame).
            // A new period may start with a gap (the first audio frame of another encoder need
            // not start with its first picture, or the timeline jumped to the wall clock).
            if let Some((end, ts, period)) = ends.get(&t.name)
                && *ts == t.timescale
            {
                let gap = f.base_time as i64 - *end as i64;
                let frame = i64::from(info.durations[0]);
                let allowed = if *period == s.period.id {
                    frame
                } else {
                    i64::MAX
                };
                assert!(gap >= 0, "{} seq {}: overlap of {gap}", t.name, s.sequence);
                assert!(
                    gap <= allowed,
                    "{} seq {}: gap of {gap} (frame {frame})",
                    t.name,
                    s.sequence
                );
            }
            ends.insert(t.name.clone(), (f.end(), t.timescale, s.period.id));
        }
    }
}

/// The chunks of a segment as one fragment (the samples one after the other).
fn merged(chunks: &[FragmentInfo]) -> FragmentInfo {
    let mut all = chunks[0].clone();
    for c in &chunks[1..] {
        all.durations.extend(&c.durations);
        all.sizes.extend(&c.sizes);
        all.flags.extend(&c.flags);
        all.cts.extend(&c.cts);
    }
    all
}

const PASS_90K: u64 = 50 * 3600; // the fixtures are 50 pictures at 25 Hz

#[test]
fn h264_aac_remux_is_valid_and_continuous() {
    let results = run_timed(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        8,
        1,
        2.0,
    );
    let segs = segments(results);
    assert!(segs.len() >= 12, "{} segments", segs.len());
    validate(&segs);
    let p = &segs[0].period;
    assert!(segs.iter().all(|s| Arc::ptr_eq(&s.period, p)), "one period");
    let names: Vec<&str> = p.tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["video", "audio0"]);
    assert!(
        p.tracks[0].codecs.starts_with("avc1.42"),
        "{}",
        p.tracks[0].codecs
    );
    assert_eq!(p.tracks[1].codecs, "mp4a.40.2");
    assert_eq!(p.tracks[0].entry.dimensions(), Some((160, 90)));
    assert_eq!(p.tracks[1].timescale, 48000);
    assert_eq!(check_init(&p.tracks[0].init).unwrap().sample_entry, "avc1");
    assert_eq!(check_init(&p.tracks[1].init).unwrap().sample_entry, "mp4a");
    assert_eq!(p.tracks[0].frame_duration, 3600);
    // Segments of one second (25 pictures).
    for s in &segs {
        assert_eq!(s.fragments[0].samples, 25, "seq {}", s.sequence);
        assert_eq!(s.fragments[0].duration, 90_000);
    }
}

#[test]
fn hevc_ac3_eac3_remux_has_two_audio_tracks_and_composition_offsets() {
    let segs = segments(run_timed(
        Looper::new(fixture("hevc_ac3_spts.ts"), PASS_90K, 0),
        6,
        1,
        2.0,
    ));
    validate(&segs);
    let p = &segs[0].period;
    let summary: Vec<(&str, &str, Option<&str>)> = p
        .tracks
        .iter()
        .map(|t| (t.name.as_str(), t.codecs.as_str(), t.language.as_deref()))
        .collect();
    assert_eq!(summary[1], ("audio0", "ac-3", Some("eng")));
    assert_eq!(summary[2], ("audio1", "ec-3", Some("deu")));
    assert!(summary[0].1.starts_with("hvc1.1."), "{}", summary[0].1);
    assert_eq!(check_init(&p.tracks[0].init).unwrap().sample_entry, "hvc1");
    assert_eq!(check_init(&p.tracks[1].init).unwrap().sample_entry, "ac-3");
    assert_eq!(check_init(&p.tracks[2].init).unwrap().sample_entry, "ec-3");
    // B-frames: some composition offsets are not zero.
    let info = check_fragment(&segs[1].fragments[0].data).unwrap();
    assert!(info.cts.iter().any(|c| *c != 0), "{:?}", info.cts);
}

#[test]
fn opus_audio_gets_an_opus_sample_entry_with_dops() {
    let segs = segments(run_timed(
        Looper::new(fixture("h264_opus_spts.ts"), PASS_90K, 0),
        6,
        1,
        2.0,
    ));
    validate(&segs);
    let p = &segs[0].period;
    assert_eq!(p.tracks.len(), 2);
    let audio = &p.tracks[1];
    assert_eq!(audio.codecs, "opus");
    assert_eq!(audio.language.as_deref(), Some("eng"));
    assert_eq!(audio.timescale, 48_000);
    assert_eq!(check_init(&audio.init).unwrap().sample_entry, "Opus");
    // The `dOps` box: version 0, two channels, pre-skip 312, 48000 Hz, gain 0, family 0.
    let at = audio
        .init
        .windows(4)
        .position(|w| w == b"dOps")
        .expect("dOps box");
    assert_eq!(
        audio.init[at + 4..at + 15],
        [0, 2, 0x01, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0]
    );
    // Every sample is one Opus packet of 20 ms without the TS control header: the TOC byte of
    // the first one says CELT full band stereo (libopus), so no `0x7F` prefix is left.
    let frag = check_fragment(&segs[1].fragments[1].data).unwrap();
    assert!(
        frag.durations.iter().all(|d| *d == 960),
        "{:?}",
        frag.durations
    );
    assert!(frag.flags.iter().all(|f| *f == boxes::FLAGS_SYNC));
}

#[test]
fn mpeg2_video_is_unsupported() {
    let results = run_timed(
        Looper::new(fixture("mpeg2_mp2_spts.ts"), PASS_90K, 0),
        3,
        1,
        2.0,
    );
    assert!(!results.is_empty());
    for r in &results {
        match r {
            Packaged::Unsupported(reason) => assert!(reason.contains("MPEG-2 video"), "{reason}"),
            other => panic!("expected unsupported, got {other:?}"),
        }
    }
}

/// 50 AV1 pictures at 25 Hz (two seconds, key frames at 0 and 25) in the AOM transport
/// stream format, as gammity's muxer writes them: a sequence header in front of every key
/// frame, frame OBUs with made-up tile data (the packager does not decode).
fn av1_fixture() -> Vec<u8> {
    use gammity_ts::av1;
    use gammity_ts::es_mux::{EsCodec, EsFrame, EsMuxer};
    // The sequence header ffmpeg's libsvtav1 writes for 160x90 main profile 8-bit 4:2:0.
    const SEQ: [u8; 13] = [
        0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
    ];
    let seq = av1::SequenceHeader::parse(&SEQ[2..]).unwrap();
    let mut mux = EsMuxer::new(&[EsCodec::Av1 {
        descriptor: seq.ts_descriptor(),
    }])
    .unwrap();
    let mut out = Vec::new();
    for i in 0..50_u64 {
        let key = i % 25 == 0;
        let mut tu = Vec::new();
        if key {
            tu.extend_from_slice(&SEQ);
        }
        let mut frame = vec![if key { 0x10 } else { 0x30 }];
        frame.resize(if key { 3000 } else { 400 }, (i % 200) as u8 + 1);
        av1::write_obu(&[av1::OBU_FRAME << 3], &frame, &mut tu);
        let obus = av1::parse_obus(&tu).unwrap();
        let mut payload = Vec::new();
        av1::to_start_code(&obus, &mut payload);
        let ts = 90_000 + i * 3600;
        assert!(mux.write(
            &EsFrame {
                track: 0,
                pts: ts,
                dts: ts,
                keyframe: key,
                data: &payload,
            },
            ts,
            &mut out,
        ));
    }
    out
}

#[test]
fn av1_remux_has_an_av01_sample_entry_and_sync_samples_at_key_frames() {
    let segs = segments(run_timed(
        Looper::new(av1_fixture(), PASS_90K, 0),
        6,
        1,
        2.0,
    ));
    validate(&segs);
    let p = &segs[0].period;
    assert_eq!(p.tracks.len(), 1);
    let codecs = &p.tracks[0].codecs;
    assert!(
        codecs.starts_with("av01.0.") && codecs.ends_with("M.08"),
        "{codecs}"
    );
    let init = check_init(&p.tracks[0].init).unwrap();
    assert_eq!(init.sample_entry, "av01");
    assert_eq!(p.tracks[0].entry.dimensions(), Some((160, 90)));
    // Every segment starts with a key frame (cut on the AV1 keyframe scanner) and the samples
    // are section 5 OBUs without temporal delimiters, the sequence header kept in the key
    // frames.
    for s in &segs {
        let info = check_fragment(&s.fragments[0].data).unwrap();
        assert!(!info.sizes.is_empty());
        assert_eq!(info.flags.first(), Some(&boxes::FLAGS_SYNC));
        let mdat = &s.fragments[0].data;
        let start = mdat.len() - info.sizes.iter().map(|n| *n as usize).sum::<usize>();
        let first = &mdat[start..start + info.sizes[0] as usize];
        let obus = gammity_ts::av1::parse_obus(first).unwrap();
        assert_eq!(obus[0].obu_type, gammity_ts::av1::OBU_SEQUENCE_HEADER);
        assert!(gammity_ts::av1::is_key_frame(&obus, false));
    }
}

#[test]
fn av1_is_refused_when_encrypted() {
    let results = run_encrypted(
        Looper::new(av1_fixture(), PASS_90K, 0),
        3,
        1,
        2.0,
        None,
        Some(test_encryptor(encrypt::Scheme::Cenc, 1, 0)),
    );
    assert!(!results.is_empty());
    for r in &results {
        match r {
            Packaged::Unsupported(reason) => assert!(reason.contains("AV1"), "{reason}"),
            other => panic!("expected unsupported, got {other:?}"),
        }
    }
}

/// Maximum A/V error of the remuxed timeline against the source: for every segment the
/// distance between the first audio and the first video sample must be what it was in
/// the source.
fn av_error_ms(segs: &[CmafSegment]) -> f64 {
    let mut worst: f64 = 0.0;
    for s in segs {
        let v = &s.fragments[0];
        let vt = &s.period.tracks[0];
        for (t, a) in s.period.tracks.iter().zip(&s.fragments).skip(1) {
            let out = a.base_time as f64 / f64::from(t.timescale)
                - v.base_time as f64 / f64::from(vt.timescale);
            let d = a.source_dts.wrapping_sub(v.source_dts) & ((1 << 33) - 1);
            let d = if d >= 1 << 32 {
                d as i64 - (1 << 33)
            } else {
                d as i64
            };
            let src = d as f64 / 90_000.0;
            worst = worst.max((out - src).abs() * 1000.0);
        }
    }
    worst
}

#[test]
fn av_sync_stays_within_20ms_over_ten_minutes() {
    // 300 passes of 2 s, continuous timestamps (the audio of a pass overlaps the next pass
    // by a frame, which the packager drops).
    let segs = segments(run_timed(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        300,
        2,
        2.0,
    ));
    assert!(segs.len() >= 290, "{}", segs.len());
    validate(&segs);
    let err = av_error_ms(&segs);
    assert!(err <= 20.0, "A/V error {err:.1} ms");
    // Ten minutes of media, no drift between the tracks at the end.
    let last = segs.last().unwrap();
    let v_end = last.fragments[0].end() as f64 / 90_000.0;
    let a_end = last.fragments[1].end() as f64 / 48_000.0;
    assert!(v_end - segs[0].fragments[0].base_time as f64 / 90_000.0 >= 590.0);
    assert!(
        (v_end - a_end).abs() < 0.05,
        "video ends {v_end}, audio {a_end}"
    );
}

#[test]
fn av_sync_over_discontinuities_of_a_looping_file() {
    // The plain file repeated: every pass is a discontinuity (timestamps jump back).
    for (name, passes) in [("h264_aac_spts.ts", 60), ("hevc_ac3_spts.ts", 30)] {
        let data = fixture(name);
        let segs = segments(run_timed(Looper::new(data, 0, 0), passes, 1, 2.0));
        validate(&segs);
        let periods: std::collections::HashSet<u64> = segs.iter().map(|s| s.period.id).collect();
        assert_eq!(
            periods.len(),
            1,
            "{name}: discontinuities without codec change keep the period"
        );
        let err = av_error_ms(&segs);
        assert!(err <= 20.0, "{name}: A/V error {err:.1} ms");
    }
}

#[test]
fn timeline_is_continuous_across_the_pts_wrap() {
    // Start 3 s before the 33-bit wrap.
    let start = (1u64 << 33) - 3 * 90_000;
    let segs = segments(run_timed(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, start),
        5,
        1,
        2.0,
    ));
    validate(&segs);
    assert!(segs.iter().all(|s| s.period.id == segs[0].period.id));
    let first = segs[0].fragments[0].base_time;
    let last = segs.last().unwrap().fragments[0].end();
    assert!(last - first >= 8 * 90_000, "{first} -> {last}");
}

#[test]
fn codec_change_starts_a_new_period() {
    let mut data = fixture("h264_aac_spts.ts");
    data.extend(fixture("h264_aac_spts.ts"));
    data.extend(fixture("hevc_ac3_spts.ts"));
    data.extend(fixture("hevc_ac3_spts.ts"));
    let segs = segments(run_timed(Looper::new(data, 0, 0), 1, 1, 8.0));
    validate(&segs);
    let mut periods: Vec<&Arc<Period>> = Vec::new();
    for s in &segs {
        if periods.last().is_none_or(|p| !Arc::ptr_eq(p, &s.period)) {
            periods.push(&s.period);
        }
    }
    assert_eq!(periods.len(), 2, "{periods:?}");
    assert!(periods[1].tracks[0].codecs.starts_with("hvc1"));
    assert!(periods[1].start_90k >= periods[0].start_90k + 3 * 90_000);
    assert_eq!(periods[1].ordinal, 1);
    assert!(
        periods[1].tracks[0]
            .key
            .ends_with(&format!("_{}", periods[1].id))
    );
}

#[test]
fn long_outage_jumps_to_the_wall_clock_in_a_new_period() {
    // The plain file repeated (a discontinuity per pass), with the source away for 30 s
    // before the fourth pass: the timeline follows the wall clock again.
    let segs = segments(run_with_outage(
        Looper::new(fixture("h264_aac_spts.ts"), 0, 0),
        6,
        1,
        2.0,
        Some((3, 30.0)),
    ));
    validate(&segs);
    let ids: Vec<u64> = segs.iter().map(|s| s.period.id).collect();
    let periods: std::collections::BTreeSet<u64> = ids.iter().copied().collect();
    assert_eq!(periods.len(), 2, "{ids:?}");
    let second = segs
        .iter()
        .find(|s| s.period.id != segs[0].period.id)
        .unwrap();
    let before = segs
        .iter()
        .rfind(|s| s.period.id == segs[0].period.id)
        .unwrap();
    let jump = second.start_90k as f64 - (before.start_90k + before.duration_90k) as f64;
    assert!(jump >= 25.0 * 90_000.0, "jump of {} s", jump / 90_000.0);
    // The last segment ends about when it was made (wall clock since the first one).
    let last = segs.last().unwrap();
    let media = (last.start_90k + last.duration_90k) as f64 / 90_000.0;
    let wall = 6.0 * 2.0 + 30.0 + 10.0; // passes + outage + timeline start
    assert!((media - wall).abs() < 3.0, "media {media} s, wall {wall} s");
}

#[test]
fn broken_input_never_panics() {
    let mut data = fixture("hevc_ac3_spts.ts");
    data.extend(fixture("h264_aac_spts.ts"));
    let mut seed = 0x9E37_79B9u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    // Flip bytes everywhere except the sync bytes, drop and duplicate packets.
    for round in 0..4 {
        let mut broken = Vec::with_capacity(data.len());
        for p in data.chunks(188) {
            let r = next();
            if r % 50 == 0 {
                continue;
            }
            let mut p = p.to_vec();
            for _ in 0..(r % (3 + round)) {
                let at = 1 + (next() as usize % 187);
                p[at] = next() as u8;
            }
            broken.extend_from_slice(&p);
            if r % 97 == 0 {
                broken.extend_from_slice(&p);
            }
        }
        let _ = run_timed(Looper::new(broken, 0, 0), 2, 1, 4.0);
    }
}

#[test]
#[ignore = "writes files for manual inspection (CMAF_DUMP=<dir>, optional CMAF_INPUT=<ts file>)"]
fn dump_for_inspection() {
    let dir = std::env::var("CMAF_DUMP").unwrap();
    // A recording of a real source (validated like the fixtures), or the fixtures.
    let inputs: Vec<(Vec<u8>, String, u64, u64)> = match std::env::var("CMAF_INPUT") {
        Ok(path) => vec![(std::fs::read(path).unwrap(), "input".into(), 0, 1)],
        Err(_) => vec![
            (fixture("h264_aac_spts.ts"), "h264".into(), PASS_90K, 5),
            (fixture("hevc_ac3_spts.ts"), "hevc".into(), PASS_90K, 5),
        ],
    };
    for (data, label, period, passes) in inputs {
        // About 8 Mbit/s for a recording; the fixtures last 2 s.
        let secs = if period == 0 {
            data.len() as f64 * 8.0 / 8e6
        } else {
            2.0
        };
        let segs = segments(run_timed(Looper::new(data, period, 0), passes, 4, secs));
        validate(&segs);
        println!(
            "{label}: {} segments, A/V error {:.2} ms, tracks {:?}",
            segs.len(),
            av_error_ms(&segs),
            segs[0]
                .period
                .tracks
                .iter()
                .map(|t| (&t.name, &t.codecs))
                .collect::<Vec<_>>()
        );
        for (i, t) in segs[0].period.tracks.iter().enumerate() {
            let mut file = t.init.to_vec();
            for s in segs.iter().filter(|s| s.period.id == segs[0].period.id) {
                file.extend_from_slice(&s.fragments[i].data);
            }
            std::fs::write(format!("{dir}/{label}_{}.mp4", t.name), file).unwrap();
        }
    }
}

// --- Low latency: CMAF chunks per part (AD-28) ---

/// What a low-latency run produced: the segments and the parts, in order.
struct LlRun {
    segments: Vec<CmafSegment>,
    parts: Vec<CmafPart>,
    /// Per part: the cutter's part (index, duration, independent).
    cut: Vec<(u32, u64, bool)>,
}

/// [`run_timed`] with parts of `part_ms`: the cutter reports parts and the packager makes
/// chunks of them ([`Packager::push_part`], [`Packager::finish_segment`]).
fn run_ll(looper: Looper, passes: u64, target_s: u64, part_ms: u64, pass_secs: f64) -> LlRun {
    run_ll_with(looper, passes, target_s, part_ms, pass_secs, None)
}

/// [`run_ll`] with common encryption (AD-67) when `drm` is set.
fn run_ll_with(
    mut looper: Looper,
    passes: u64,
    target_s: u64,
    part_ms: u64,
    pass_secs: f64,
    drm: Option<Arc<encrypt::Encryptor>>,
) -> LlRun {
    let target = Duration::from_secs(target_s);
    let mut cutter =
        Cutter::new(CutterConfig::new(target).with_part(Duration::from_millis(part_ms)));
    let mut packager = Packager::new(PackagerConfig { target }).with_encryption(drm);
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let mut run = LlRun {
        segments: Vec::new(),
        parts: Vec::new(),
        cut: Vec::new(),
    };
    let mut cuts = Vec::new();
    let mut sequence = 1000;
    let mut elapsed = 0.0;
    for n in 0..passes {
        let data = looper.pass(n);
        let chunks = data.len().div_ceil(1316);
        for chunk in data.chunks(1316) {
            elapsed += pass_secs / chunks as f64;
            let offset = Duration::from_secs_f64(elapsed);
            cutter.push_cuts(&Bytes::copy_from_slice(chunk), start + offset, &mut cuts);
            for cut in cuts.drain(..) {
                match cut {
                    Cut::Part(part) => {
                        let r = packager.push_part(&part, sequence, wall + offset);
                        if let Some(tail) = r.tail {
                            assert_eq!(tail.sequence, sequence);
                            let v = tail.chunks[0].as_ref().unwrap();
                            run.cut.push((tail.index, v.duration, v.independent));
                            run.parts.push(tail);
                        }
                        if let Some(closed) = r.closed {
                            assert_eq!(closed.sequence, sequence);
                            run.segments.push(closed);
                            sequence += 1;
                        }
                        if let PartOutcome::Part(p) = r.outcome {
                            assert_eq!(p.sequence, sequence);
                            run.cut
                                .push((part.index, part.duration_90k, part.independent));
                            run.parts.push(p);
                        }
                    }
                    Cut::Segment(_) => {
                        if let Packaged::Segment(s) =
                            packager.finish_segment(sequence, wall + offset)
                        {
                            run.segments.push(s);
                        }
                        sequence += 1;
                    }
                }
            }
        }
    }
    run
}

/// The chunks of segment `sequence`, per track of its period.
fn chunks_of(run: &LlRun, s: &CmafSegment) -> Vec<Vec<TrackChunk>> {
    let mut out = vec![Vec::new(); s.period.tracks.len()];
    for p in run.parts.iter().filter(|p| p.sequence == s.sequence) {
        assert!(Arc::ptr_eq(&p.period, &s.period));
        for (list, c) in out.iter_mut().zip(&p.chunks) {
            list.extend(c.clone());
        }
    }
    out
}

/// Every segment of a low-latency run is its chunks one after the other, every chunk is a
/// valid CMAF chunk, and the chunk metadata matches the boxes.
fn validate_ll(run: &LlRun) {
    validate_with(&run.segments, true);
    let complete: Vec<&CmafSegment> = run
        .segments
        .iter()
        .filter(|s| {
            run.parts
                .iter()
                .any(|p| p.sequence == s.sequence && p.index == 0)
        })
        .collect();
    assert!(
        complete.len() + 1 >= run.segments.len(),
        "segments without parts"
    );
    for s in complete {
        let per_track = chunks_of(run, s);
        for ((t, f), chunks) in s.period.tracks.iter().zip(&s.fragments).zip(&per_track) {
            let what = format!("{} {}", t.key, s.sequence);
            assert!(!chunks.is_empty(), "{what}: no chunk");
            let joined: Vec<u8> = chunks.iter().flat_map(|c| c.data.iter().copied()).collect();
            assert_eq!(joined, f.data.as_ref(), "{what}: segment != its chunks");
            let infos = check_chunked(&f.data).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(infos.len(), chunks.len(), "{what}");
            for (k, (c, info)) in chunks.iter().zip(&infos).enumerate() {
                assert_eq!(c.index as usize, k, "{what}");
                let kind = &c.data[4..8];
                assert_eq!(
                    kind,
                    if k == 0 { b"styp" } else { b"moof" },
                    "{what} chunk {k}"
                );
                assert_eq!(c.base_time, info.base_time, "{what} chunk {k}");
                assert_eq!(c.duration, info.duration(), "{what} chunk {k}");
                assert_eq!(c.samples as usize, info.durations.len());
                assert_eq!(
                    c.independent,
                    info.flags[0] == boxes::FLAGS_SYNC,
                    "{what} chunk {k}"
                );
                // Every chunk alone is a valid fragment.
                check_fragment(&c.data).unwrap_or_else(|e| panic!("{what} chunk {k}: {e}"));
            }
        }
    }
}

#[test]
fn low_latency_chunks_concatenate_to_valid_segments() {
    for name in ["h264_aac_spts.ts", "hevc_ac3_spts.ts"] {
        let run = run_ll(Looper::new(fixture(name), PASS_90K, 0), 8, 2, 500, 2.0);
        assert!(
            run.segments.len() >= 6,
            "{name}: {} segments",
            run.segments.len()
        );
        validate_ll(&run);
        // 2 s segments of 0.52 s parts (13 pictures, the first frame at or after 500 ms):
        // four parts, the last one shorter.
        let video: Vec<usize> = run
            .segments
            .iter()
            .skip(1)
            .map(|s| chunks_of(&run, s)[0].len())
            .collect();
        assert!(video.iter().all(|n| *n == 4), "{name}: {video:?}");
        // The video chunk of a part lasts what the cutter measured.
        for (p, (_, duration_90k, independent)) in run.parts.iter().zip(&run.cut) {
            if let Some(v) = &p.chunks[0] {
                assert_eq!(v.duration, *duration_90k, "{name}: part {}", p.index);
                // Parts that start with a keyframe start with a sync sample.
                if *independent {
                    assert!(v.independent);
                }
            }
        }
        // The first part of every segment is independent (the segment starts at a keyframe).
        assert!(
            run.parts
                .iter()
                .filter(|p| p.index == 0)
                .all(|p| p.chunks[0].as_ref().is_some_and(|c| c.independent))
        );
    }
}

#[test]
fn low_latency_video_samples_are_those_of_plain_segments() {
    // The same input without parts: the same cut points, the same video samples with the
    // same durations; only the boxes around them differ.
    let looper = || Looper::new(fixture("hevc_ac3_spts.ts"), PASS_90K, 0);
    let plain = segments(run_timed(looper(), 6, 2, 2.0));
    let ll = run_ll(looper(), 6, 2, 500, 2.0);
    let plain_video: Vec<(u64, FragmentInfo)> = plain
        .iter()
        .map(|s| {
            (
                s.fragments[0].base_time,
                check_fragment(&s.fragments[0].data).unwrap(),
            )
        })
        .collect();
    let ll_video: Vec<(u64, FragmentInfo)> = ll
        .segments
        .iter()
        .map(|s| {
            (
                s.fragments[0].base_time,
                merged(&check_chunked(&s.fragments[0].data).unwrap()),
            )
        })
        .collect();
    assert_eq!(plain_video.len(), ll_video.len());
    for ((pb, p), (lb, l)) in plain_video.iter().zip(&ll_video) {
        assert_eq!(pb, lb);
        assert_eq!(p.durations, l.durations);
        assert_eq!(p.sizes, l.sizes);
        assert_eq!(p.flags, l.flags);
        assert_eq!(p.cts, l.cts);
    }
}

#[test]
fn low_latency_audio_parts_line_up_with_the_video_parts() {
    let run = run_ll(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        8,
        2,
        500,
        2.0,
    );
    let period = &run.segments[0].period;
    let audio_ts = u64::from(period.tracks[1].timescale);
    let frame = 1024 * 90_000 / audio_ts; // an AAC frame in 90 kHz ticks
    let mut checked = 0;
    for p in run.parts.iter().skip(2) {
        let (Some(v), Some(a)) = (&p.chunks[0], &p.chunks[1]) else {
            continue;
        };
        // An audio chunk ends within one frame of where its video part ends: frames that
        // start before the end are in it, later ones wait.
        let v_end = v.base_time + v.duration;
        let a_end = (a.base_time + a.duration) * 90_000 / audio_ts;
        assert!(
            a_end.abs_diff(v_end) <= frame,
            "part {}.{}: video ends {v_end}, audio {a_end}",
            p.sequence,
            p.index
        );
        checked += 1;
    }
    assert!(checked >= 20, "{checked}");
}

#[test]
fn low_latency_mfhd_sequence_numbers_increase_over_segments() {
    let run = run_ll(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        6,
        2,
        500,
        2.0,
    );
    for track in 0..2 {
        let numbers: Vec<u32> = run
            .parts
            .iter()
            .filter_map(|p| p.chunks[track].as_ref())
            .map(|c| check_fragment(&c.data).unwrap().sequence)
            .collect();
        assert!(numbers.windows(2).all(|w| w[1] > w[0]), "{numbers:?}");
    }
}

#[test]
fn low_latency_codec_change_closes_the_segment_and_starts_a_period() {
    // The SPS changes at the keyframe of 4 s, in the middle of the segment from 3 s to 6 s:
    // that segment is closed early and the part with the new configuration starts the next
    // segment in a new period. The timeline goes on.
    let mut looper = Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0);
    looper.sps_level = Some((2, 0x0c));
    let run = run_ll(looper, 6, 3, 500, 2.0);
    validate_ll(&run);
    let mut periods: Vec<&Arc<Period>> = Vec::new();
    for s in &run.segments {
        if periods.last().is_none_or(|p| !Arc::ptr_eq(p, &s.period)) {
            periods.push(&s.period);
        }
    }
    assert_eq!(periods.len(), 2, "{periods:?}");
    assert!(
        periods[0].tracks[0].codecs.ends_with("0b"),
        "{}",
        periods[0].tracks[0].codecs
    );
    assert!(
        periods[1].tracks[0].codecs.ends_with("0c"),
        "{}",
        periods[1].tracks[0].codecs
    );
    let closed = run
        .segments
        .iter()
        .rev()
        .find(|s| Arc::ptr_eq(&s.period, periods[0]))
        .unwrap();
    let next = run
        .segments
        .iter()
        .find(|s| Arc::ptr_eq(&s.period, periods[1]))
        .unwrap();
    assert_eq!(next.sequence, closed.sequence + 1, "numbered on");
    // Closed at the keyframe of 4 s exactly, within a part: its last part is the pictures
    // of that part before the keyframe, and the new segment starts with the keyframe
    // (`validate` checks every video segment starts with a sync sample).
    assert_eq!(closed.duration_90k, 90_000, "from 3 s to 4 s");
    let tail = run
        .parts
        .iter()
        .rfind(|p| p.sequence == closed.sequence)
        .unwrap();
    assert!(!tail.chunks[0].as_ref().unwrap().independent);
    // In a store the closed segment keeps its parts, the tail included.
    let store = CmafStore::new(CmafStoreConfig::new(5));
    for s in run
        .segments
        .iter()
        .take_while(|s| s.sequence <= closed.sequence)
    {
        for p in run.parts.iter().filter(|p| p.sequence == s.sequence) {
            assert!(store.push_part(p.clone()));
        }
        store.push(s.clone());
    }
    let parts = run
        .parts
        .iter()
        .filter(|p| p.sequence == closed.sequence)
        .count();
    assert_eq!(
        store.live_edge("video").latest_parts,
        Some(u32::try_from(parts).unwrap())
    );
    assert_eq!(
        next.start_90k,
        closed.start_90k + closed.duration_90k,
        "the timeline goes on"
    );
    assert_eq!(periods[1].id, next.sequence);
    // The new segment's parts are numbered from 0 and start with `styp`.
    let first = run
        .parts
        .iter()
        .find(|p| p.sequence == next.sequence)
        .unwrap();
    assert_eq!(first.index, 0);
    assert_eq!(&first.chunks[0].as_ref().unwrap().data[4..8], b"styp");
}

#[test]
fn chunks_of_complete_segments_become_slices_of_them() {
    let run = run_ll(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        6,
        2,
        500,
        2.0,
    );
    let store = CmafStore::new(CmafStoreConfig::new(3));
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let mut generation = store.generation();
    let mut parts = run.parts.iter().peekable();
    for s in &run.segments {
        while let Some(p) = parts.next_if(|p| p.sequence == s.sequence) {
            assert!(store.push_part_at(p.clone(), wall));
            assert!(
                store.generation() > generation,
                "a part moves the generation"
            );
            generation = store.generation();
            // The open segment's chunks are served while it is open.
            let edge = store.live_edge("video");
            assert_eq!(edge.open_sequence, s.sequence);
            let key = &s.period.tracks[0].key;
            if let Some(c) = &p.chunks[0] {
                let got = store.part(key, s.sequence, c.index).unwrap();
                assert_eq!(got.data, c.data);
            }
        }
        let open_parts = store.live_edge("video").open_parts;
        store.push_at(s.clone(), wall);
        let edge = store.live_edge("video");
        assert_eq!(edge.latest, Some(s.sequence));
        assert_eq!(edge.open_parts, 0);
        assert_eq!(edge.open_sequence, s.sequence + 1);
        if open_parts > 0 {
            assert_eq!(edge.latest_parts, Some(open_parts));
        }
    }
    let window = store.part_window();
    assert_eq!(window.complete.len(), crate::PART_SEGMENTS);
    for parts in &window.complete {
        let segment = store.get(parts.sequence).unwrap();
        for (chunks, fragment) in parts.tracks.iter().zip(&segment.fragments) {
            let range = fragment.data.as_ptr() as usize
                ..fragment.data.as_ptr() as usize + fragment.data.len();
            for c in chunks {
                assert!(
                    range.contains(&(c.data.as_ptr() as usize)),
                    "{}: chunk {} is not a slice of the segment",
                    parts.sequence,
                    c.index
                );
            }
        }
    }
    // Only the newest three complete segments keep parts.
    let oldest = window.complete[0].sequence;
    assert!(
        store
            .part(&run.segments[0].period.tracks[0].key, oldest - 1, 0)
            .is_none()
    );
    // Chunks of different tracks are counted per track.
    let audio = store.live_edge("audio0");
    assert_eq!(audio.latest, Some(run.segments.last().unwrap().sequence));
    assert!(audio.latest_parts.is_some());
    // Program times follow on (never ahead of the arrival, which is the same instant here).
    assert_eq!(window.program_times.len(), window.segments.len());
    store.clear();
    assert!(store.part_window().complete.is_empty());
    assert!(store.generation() > generation);
}

#[test]
fn encrypting_store_and_parts_out_of_order_keep_no_parts() {
    use crate::crypto::{KeyDeriver, SegmentCipher};
    let run = run_ll(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        3,
        2,
        500,
        2.0,
    );
    let cipher = Arc::new(SegmentCipher::new(
        Arc::new(KeyDeriver::from_secret([7; 32])),
        "s",
        "hls",
        0,
    ));
    let encrypted = CmafStore::encrypted(CmafStoreConfig::new(3), cipher);
    assert!(!encrypted.push_part(run.parts[0].clone()));
    assert_eq!(encrypted.generation(), 0);
    // A part that skips one leaves its segment without parts.
    let store = CmafStore::new(CmafStoreConfig::new(3));
    let s = &run.segments[1];
    let parts: Vec<&CmafPart> = run
        .parts
        .iter()
        .filter(|p| p.sequence == s.sequence)
        .collect();
    assert!(store.push_part(parts[0].clone()));
    assert!(!store.push_part(parts[2].clone()));
    assert!(!store.push_part(parts[3].clone()), "still broken");
    store.push(s.clone());
    assert!(store.part_window().complete.is_empty());
    assert_eq!(store.live_edge("video").latest_parts, None);
}

// --- Common encryption (AD-67) ---

const KEY_A: [u8; 16] = [0x3a; 16];
const KEY_B: [u8; 16] = [0x5b; 16];

fn test_encryptor(scheme: encrypt::Scheme, keys: usize, rotate_s: u32) -> Arc<encrypt::Encryptor> {
    let all = [([0xa1; 16], KEY_A), ([0xb2; 16], KEY_B)];
    Arc::new(
        encrypt::Encryptor::with_constant_iv(
            encrypt::CencConfig {
                scheme,
                keys: all[..keys]
                    .iter()
                    .map(|(kid, key)| encrypt::ContentKey::new(*kid, *key))
                    .collect(),
                rotate_s,
                systems: vec![encrypt::DrmSystem::ClearKey],
                pssh_data: Vec::new(),
                source: None,
            },
            [0x77; 16],
        )
        .unwrap(),
    )
}

fn key_of(kid: &[u8; 16]) -> [u8; 16] {
    if *kid == [0xb2; 16] { KEY_B } else { KEY_A }
}

/// The samples of every chunk of a clear media segment, in order.
fn clear_samples(data: &[u8]) -> Vec<Vec<u8>> {
    let boxes = crate::mp4check::parse_boxes(data, 0).unwrap();
    let mut out = Vec::new();
    for (i, b) in boxes.iter().enumerate().filter(|(_, b)| b.kind == "moof") {
        let mdat = &boxes[i + 1];
        let info = check_fragment(&data[b.offset..mdat.offset + mdat.size]).unwrap();
        let mut at = 0;
        for size in info.sizes {
            out.push(mdat.payload[at..at + size as usize].to_vec());
            at += size as usize;
        }
    }
    out
}

/// Checks the protection boxes of the encrypted segments, decrypts them and compares them
/// with the segments of the same input packaged in the clear.
fn assert_decrypts_to(enc: &[CmafSegment], clear: &[CmafSegment], scheme: encrypt::Scheme) {
    assert_eq!(enc.len(), clear.len());
    let mut changed = 0;
    for (e, c) in enc.iter().zip(clear) {
        assert_eq!(e.sequence, c.sequence);
        assert!(e.drm_period.is_some() && c.drm_period.is_none());
        assert!(e.period.drm.is_some() && c.period.drm.is_none());
        for ((t, ef), (ct, cf)) in e
            .period
            .tracks
            .iter()
            .zip(&e.fragments)
            .zip(c.period.tracks.iter().zip(&c.fragments))
        {
            let what = format!("{} {} {scheme:?}", t.key, e.sequence);
            let p = crate::mp4check::check_init_protection(&t.init)
                .unwrap_or_else(|err| panic!("{what}: {err}"))
                .unwrap_or_else(|| panic!("{what}: clear init"));
            assert!(
                crate::mp4check::check_init_protection(&ct.init)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(p.scheme, scheme.as_str());
            assert_eq!(
                p.original_format,
                check_init(&ct.init).unwrap().sample_entry,
                "{what}"
            );
            let video = t.kind == TrackKind::Video;
            assert_eq!(p.sample_entry, if video { "encv" } else { "enca" });
            assert_eq!(p.pssh_systems, vec![encrypt::COMMON_SYSTEM_ID]);
            match scheme {
                encrypt::Scheme::Cenc => assert_eq!((p.iv_size, p.pattern), (8, (0, 0))),
                encrypt::Scheme::Cbcs => {
                    assert_eq!(p.iv_size, 0);
                    assert_eq!(p.constant_iv, Some([0x77; 16]));
                    assert_eq!(p.pattern, if video { (1, 9) } else { (1, 0) });
                }
            }
            // Same timing, same sizes.
            let ei = merged(&check_chunked(&ef.data).unwrap());
            let ci = merged(&check_chunked(&cf.data).unwrap());
            assert_eq!(ei, ci, "{what}");
            let chunks = crate::mp4check::check_fragment_protection(&ef.data, p.iv_size)
                .unwrap_or_else(|err| panic!("{what}: {err}"));
            let plain = clear_samples(&cf.data);
            let mut k = 0;
            for chunk in &chunks {
                let kid = chunk.seig_kid.unwrap_or(p.kid);
                for ((iv, subs), data) in chunk.samples.iter().zip(&chunk.data) {
                    let aux = boxes::SampleAux {
                        iv: iv.clone(),
                        subsamples: subs
                            .iter()
                            .map(|(clear, protected)| boxes::Subsample {
                                clear: *clear,
                                protected: *protected,
                            })
                            .collect(),
                    };
                    assert_eq!(video, !aux.subsamples.is_empty(), "{what}");
                    let back = encrypt::decrypt_sample(
                        scheme,
                        &key_of(&kid),
                        &[0x77; 16],
                        &aux,
                        data,
                        video,
                    );
                    assert_eq!(back, plain[k], "{what} sample {k}");
                    if *data != plain[k] {
                        changed += 1;
                    }
                    k += 1;
                }
            }
            assert_eq!(k, plain.len(), "{what}");
        }
    }
    assert!(changed > 0, "nothing was encrypted");
}

#[test]
fn encrypted_segments_decrypt_to_the_clear_ones() {
    for name in ["h264_aac_spts.ts", "hevc_ac3_spts.ts"] {
        let clear = segments(run_timed(
            Looper::new(fixture(name), PASS_90K, 0),
            4,
            1,
            2.0,
        ));
        for scheme in [encrypt::Scheme::Cenc, encrypt::Scheme::Cbcs] {
            let e = test_encryptor(scheme, 1, 0);
            let enc = segments(run_encrypted(
                Looper::new(fixture(name), PASS_90K, 0),
                4,
                1,
                2.0,
                None,
                Some(Arc::clone(&e)),
            ));
            validate(&enc);
            assert_decrypts_to(&enc, &clear, scheme);
            // Every slice header of the fixtures was measured (no fallback margin).
            assert_eq!(e.stats(), encrypt::EncryptionStats::default(), "{name}");
            // cbcs audio (constant IV, whole samples) has no auxiliary information boxes.
            let audio = &enc[0].fragments[1].data;
            let has = |b: &[u8; 4]| audio.windows(4).any(|w| w == b);
            assert_eq!(
                has(b"senc") || has(b"saiz") || has(b"saio"),
                scheme == encrypt::Scheme::Cenc,
                "{name} {scheme:?}"
            );
            // Without rotation the fragments name no key and carry no pssh.
            let iv_size = if scheme == encrypt::Scheme::Cenc {
                8
            } else {
                0
            };
            let p = crate::mp4check::check_fragment_protection(&enc[0].fragments[0].data, iv_size)
                .unwrap();
            assert!(p[0].seig_kid.is_none() && p[0].pssh_systems.is_empty());
        }
    }
}

/// The decoded frames of a track file as `ffmpeg -f framemd5` lists them (with
/// `-decryption_key` when `key` is set); `None` when ffmpeg is not installed.
fn ffmpeg_frames(file: &std::path::Path, key: Option<&[u8; 16]>) -> Option<String> {
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args(["-v", "error", "-xerror"]);
    if let Some(key) = key {
        cmd.args(["-decryption_key", &encrypt::hex(key)]);
    }
    let out = cmd
        .arg("-i")
        .arg(file)
        .args(["-map", "0", "-f", "framemd5", "-"])
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "ffmpeg failed on {}: {}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // Only the frame lines (the header names the input).
    Some(
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// An independent decryptor: ffmpeg (`-decryption_key`, when installed) decodes every track
/// of `cenc` and `cbcs` output to the same frames as the clear output.
#[test]
fn ffmpeg_decrypts_and_decodes_the_encrypted_tracks() {
    let dir = std::env::temp_dir().join(format!("gammity-cenc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |segs: &[CmafSegment], i: usize, name: &str| {
        let mut data = segs[0].period.tracks[i].init.to_vec();
        for s in segs {
            data.extend_from_slice(&s.fragments[i].data);
        }
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        path
    };
    'outer: for name in ["h264_aac_spts.ts", "hevc_ac3_spts.ts"] {
        let clear = segments(run_timed(
            Looper::new(fixture(name), PASS_90K, 0),
            3,
            1,
            2.0,
        ));
        for scheme in [encrypt::Scheme::Cenc, encrypt::Scheme::Cbcs] {
            let enc = segments(run_encrypted(
                Looper::new(fixture(name), PASS_90K, 0),
                3,
                1,
                2.0,
                None,
                Some(test_encryptor(scheme, 1, 0)),
            ));
            for (i, t) in clear[0].period.tracks.iter().enumerate() {
                let what = format!("{name} {} {scheme:?}", t.name);
                let c = file(&clear, i, "clear.mp4");
                let e = file(&enc, i, "enc.mp4");
                let Some(want) = ffmpeg_frames(&c, None) else {
                    eprintln!("ffmpeg not installed, skipping");
                    break 'outer;
                };
                assert!(want.lines().count() >= 20, "{what}: {want}");
                let got = ffmpeg_frames(&e, Some(&KEY_A)).unwrap();
                assert_eq!(got, want, "{what}");
                // The wrong key does not give the same frames (the test is not vacuous).
                let wrong = std::process::Command::new("ffmpeg")
                    .args([
                        "-v",
                        "quiet",
                        "-decryption_key",
                        &encrypt::hex(&KEY_B),
                        "-i",
                    ])
                    .arg(&e)
                    .args(["-map", "0", "-f", "framemd5", "-"])
                    .output()
                    .unwrap();
                let wrong = String::from_utf8_lossy(&wrong.stdout);
                let wrong: Vec<&str> = wrong.lines().filter(|l| !l.starts_with('#')).collect();
                assert_ne!(
                    wrong.join("\n"),
                    want,
                    "{what}: decrypts with the wrong key"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encrypted_low_latency_chunks_decrypt_and_concatenate() {
    let clear = run_ll(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        6,
        2,
        500,
        2.0,
    );
    for scheme in [encrypt::Scheme::Cenc, encrypt::Scheme::Cbcs] {
        let run = run_ll_with(
            Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
            6,
            2,
            500,
            2.0,
            Some(test_encryptor(scheme, 1, 0)),
        );
        validate_ll(&run);
        assert!(run.parts.iter().all(|p| p.drm_period == Some(0)));
        assert_decrypts_to(&run.segments, &clear.segments, scheme);
    }
}

#[test]
fn key_rotation_names_the_key_of_every_fragment() {
    // Two keys, a new key period every 2 s of media (1 s segments).
    let clear = segments(run_timed(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        5,
        1,
        2.0,
    ));
    let enc = segments(run_encrypted(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        5,
        1,
        2.0,
        None,
        Some(test_encryptor(encrypt::Scheme::Cbcs, 2, 2)),
    ));
    validate(&enc);
    assert_decrypts_to(&enc, &clear, encrypt::Scheme::Cbcs);
    let mut kids = std::collections::HashSet::new();
    for s in &enc {
        let period = s.drm_period.unwrap();
        assert_eq!(period, s.start_90k / PTS_HZ / 2);
        let want = if period % 2 == 0 {
            [0xa1; 16]
        } else {
            [0xb2; 16]
        };
        for f in &s.fragments {
            let chunks = crate::mp4check::check_fragment_protection(&f.data, 0).unwrap();
            assert_eq!(chunks[0].seig_kid, Some(want), "seq {}", s.sequence);
            assert_eq!(chunks[0].pssh_systems, vec![encrypt::COMMON_SYSTEM_ID]);
        }
        kids.insert(want);
    }
    assert_eq!(kids.len(), 2, "both keys used");
}

/// Keys from a key provider that has no key for some key periods (AD-67, fail closed): the
/// packager publishes nothing for the segments of those periods (no clear segment, ever),
/// and the segments it publishes decrypt with the provider's keys. The same holds for the
/// parts of low-latency HLS.
#[test]
fn segments_without_a_provider_key_are_not_published() {
    let key = |p: u64| {
        let (kid, k) = if p.is_multiple_of(2) {
            ([0xa1; 16], KEY_A)
        } else {
            ([0xb2; 16], KEY_B)
        };
        encrypt::PeriodKey::new(
            encrypt::ContentKey::new(kid, k),
            Vec::new(),
            Vec::new(),
            None,
        )
    };
    // 2 s key periods; every third period has no key.
    let source = || {
        encrypt::MapSource::new(
            (899_999_990..900_000_100)
                .filter(|p| p % 3 != 2)
                .map(|p| (p, key(p)))
                .collect(),
        )
    };
    let enc = |src: Arc<encrypt::MapSource>| {
        Arc::new(encrypt::source_encryptor(
            encrypt::Scheme::Cbcs,
            2,
            vec![encrypt::DrmSystem::ClearKey],
            src,
            [0x77; 16],
        ))
    };
    let clear = segments(run_timed(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        6,
        1,
        2.0,
    ));
    let results = run_encrypted(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        6,
        1,
        2.0,
        None,
        Some(enc(source())),
    );
    let missing = results
        .iter()
        .filter(|r| matches!(r, Packaged::KeyUnavailable(m) if m.reason.contains("no key")))
        .count();
    assert!(missing > 0, "some periods have no key");
    let enc_segs = segments(results);
    assert!(!enc_segs.is_empty());
    for s in &enc_segs {
        assert_ne!(s.drm_period.unwrap() % 3, 2, "seq {}", s.sequence);
    }
    let matching: Vec<CmafSegment> = clear
        .into_iter()
        .filter(|c| enc_segs.iter().any(|e| e.sequence == c.sequence))
        .collect();
    assert_decrypts_to(&enc_segs, &matching, encrypt::Scheme::Cbcs);

    let run = run_ll_with(
        Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
        6,
        2,
        500,
        2.0,
        Some(enc(source())),
    );
    assert!(!run.parts.is_empty());
    for p in &run.parts {
        assert_ne!(p.drm_period.unwrap() % 3, 2);
    }
    for s in &run.segments {
        assert_ne!(s.drm_period.unwrap() % 3, 2);
    }
}

/// Keys of a key provider follow the wall clock (AD-67): the key period of a segment is its
/// program time in UTC seconds divided by `rotate_s`, so a restart later (the media timeline
/// starts again at the same place) gets new key periods instead of reusing the first ones.
#[test]
fn provider_key_periods_follow_the_wall_clock_across_restarts() {
    let key = |p: u64| {
        let kid = if p.is_multiple_of(2) {
            [0xa1; 16]
        } else {
            [0xb2; 16]
        };
        let k = if p.is_multiple_of(2) { KEY_A } else { KEY_B };
        encrypt::PeriodKey::new(
            encrypt::ContentKey::new(kid, k),
            Vec::new(),
            Vec::new(),
            None,
        )
    };
    let run = |wall_s: u64| {
        let base = wall_s / 2;
        let src = encrypt::MapSource::new((base - 2..base + 40).map(|p| (p, key(p))).collect());
        let enc = Arc::new(encrypt::source_encryptor(
            encrypt::Scheme::Cbcs,
            2,
            vec![encrypt::DrmSystem::ClearKey],
            src,
            [0x77; 16],
        ));
        segments(run_encrypted_at(
            Looper::new(fixture("h264_aac_spts.ts"), PASS_90K, 0),
            4,
            1,
            2.0,
            None,
            Some(enc),
            wall_s,
        ))
    };
    let first = run(1_800_000_000);
    let restarted = run(1_800_003_600);
    assert!(!first.is_empty() && !restarted.is_empty());
    for (segs, wall_s) in [(&first, 1_800_000_000u64), (&restarted, 1_800_003_600)] {
        for s in segs {
            let program = s
                .availability_start
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + s.start_90k / PTS_HZ;
            let p = s.drm_period.unwrap();
            assert!(
                p == program / 2 || p + 1 == program / 2 || p == program / 2 + 1,
                "period {p} for program time {program}"
            );
            assert!(p >= wall_s / 2 - 2 && p < wall_s / 2 + 40, "{p}");
        }
    }
    // The same media timeline, an hour later: no key period of the first run comes back.
    assert_eq!(first[0].start_90k, restarted[0].start_90k);
    let a: std::collections::HashSet<_> = first.iter().map(|s| s.drm_period).collect();
    assert!(restarted.iter().all(|s| !a.contains(&s.drm_period)));
}
