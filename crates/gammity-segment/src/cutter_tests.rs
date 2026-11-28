//! Tests of the [`Cutter`] on synthetic streams.

use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{PesHeader, TsPacket};

use super::*;
use crate::testing::{AUDIO_PID, PMT_PID, Synth, VIDEO_PID, chunks};

fn cutter(target_s: u64) -> Cutter {
    Cutter::new(CutterConfig::new(Duration::from_secs(target_s)))
}

fn feed(c: &mut Cutter, data: &[u8]) -> Vec<Segment> {
    let mut out = Vec::new();
    let now = Instant::now();
    for chunk in chunks(data) {
        c.push(&chunk, now, &mut out);
    }
    out
}

fn packets(seg: &Segment) -> Vec<[u8; TS_PACKET_SIZE]> {
    seg.to_vec().as_chunks::<TS_PACKET_SIZE>().0.to_vec()
}

/// The first packet after the PAT/PMT header.
fn first_payload_packet(seg: &Segment) -> [u8; TS_PACKET_SIZE] {
    packets(seg)
        .into_iter()
        .find(|p| {
            let pid = TsPacket::new(p).pid();
            pid != 0 && pid != PMT_PID
        })
        .unwrap()
}

fn pts_of(p: &[u8; TS_PACKET_SIZE]) -> Option<u64> {
    let t = TsPacket::new(p);
    t.pusi()
        .then(|| t.payload().and_then(|pl| PesHeader::parse(pl).ok()))
        .flatten()
        .and_then(|h| h.pts)
}

#[test]
fn video_is_cut_on_keyframes_at_the_target_with_exact_durations() {
    let mut synth = Synth::video(25, 25);
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 11));
    assert_eq!(segs.len(), 5, "11 s of video in 2 s segments: 5 finished");
    let mut expected_start = 900_000;
    for s in &segs {
        assert_eq!(s.duration_90k, 180_000);
        assert!(s.keyframe);
        assert!(!s.discontinuity);
        assert_eq!(s.start_pts, Some(expected_start));
        expected_start += 180_000;
        let p = packets(s);
        assert_eq!(TsPacket::new(&p[0]).pid(), 0, "starts with the PAT");
        assert_eq!(TsPacket::new(&p[1]).pid(), PMT_PID, "then the PMT");
        let first = first_payload_packet(s);
        assert_eq!(TsPacket::new(&first).pid(), VIDEO_PID);
        assert_eq!(pts_of(&first), s.start_pts, "starts with the keyframe PES");
        assert_eq!(first[4 + 1 + first[4] as usize + 14 + 4], 0x65, "IDR NAL");
    }
}

#[test]
fn segments_cover_the_stream_without_gaps_whatever_the_chunking() {
    let data = Synth::video(25, 10).frames(25 * 9);
    let mut a = cutter(2);
    let by_chunk = feed(&mut a, &data);
    // One packet per push gives the same segments.
    let mut b = cutter(2);
    let mut by_packet = Vec::new();
    let all = Bytes::copy_from_slice(&data);
    for at in (0..all.len()).step_by(TS_PACKET_SIZE) {
        b.push(
            &all.slice(at..at + TS_PACKET_SIZE),
            Instant::now(),
            &mut by_packet,
        );
    }
    assert_eq!(by_chunk.len(), by_packet.len());
    for (x, y) in by_chunk.iter().zip(&by_packet) {
        assert_eq!(x.to_vec(), y.to_vec());
        assert_eq!(x.duration_90k, y.duration_90k);
    }
    // Without their PAT/PMT headers the segments are the input from the first keyframe on.
    let header = c_psi_len(&by_chunk[0]);
    let mut joined = Vec::new();
    for s in &by_chunk {
        joined.extend_from_slice(&s.to_vec()[header..]);
    }
    let first_kf = data
        .chunks(TS_PACKET_SIZE)
        .position(|p| TsPacket::new(p.try_into().unwrap()).pid() == VIDEO_PID)
        .unwrap()
        * TS_PACKET_SIZE;
    assert_eq!(&data[first_kf..first_kf + joined.len()], &joined[..]);
}

fn c_psi_len(seg: &Segment) -> usize {
    seg.parts[0].len()
}

#[test]
fn long_gops_are_cut_at_the_hard_limit() {
    // A keyframe every 5 s, target 2 s: cut at the next PES start after 4 s.
    let mut synth = Synth::video(25, 125);
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 13));
    assert!(segs.len() >= 2, "{}", segs.len());
    assert!(segs[0].keyframe);
    assert_eq!(segs[0].duration_90k, 360_000);
    assert!(!segs[1].keyframe, "forced cut");
    // The keyframe at 5 s comes 1 s into the second segment: that one is not cut (only 1 s
    // long by then) but the segment is cut again at the hard limit.
    assert_eq!(segs[1].duration_90k, 360_000);
}

#[test]
fn gop_that_does_not_divide_the_target_gives_longer_segments() {
    let mut synth = Synth::video(25, 30); // 1.2 s
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 12));
    for s in &segs {
        assert_eq!(
            s.duration_90k, 216_000,
            "2.4 s: the second keyframe after 2 s"
        );
    }
}

#[test]
fn radio_is_cut_on_time_at_audio_pes_starts() {
    let mut synth = Synth::radio(25);
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 7));
    assert_eq!(segs.len(), 3);
    for s in &segs {
        assert_eq!(s.duration_90k, 180_000);
        assert!(!s.keyframe);
        let first = first_payload_packet(s);
        assert_eq!(TsPacket::new(&first).pid(), AUDIO_PID);
        assert_eq!(pts_of(&first), s.start_pts);
    }
}

#[test]
fn flagged_discontinuity_closes_the_segment_and_flags_the_next() {
    let mut synth = Synth::video(25, 25);
    let mut c = cutter(2);
    let mut data = synth.frames(25 * 3 + 5); // 3.2 s: one 2 s segment, 1.2 s in progress
    synth.jump(90_000 * 100);
    data.extend(synth.frames(25 * 5));
    let segs = feed(&mut c, &data);
    assert_eq!(segs[0].duration_90k, 180_000);
    assert!(!segs[0].discontinuity);
    // The segment in progress ends with its last frame: 30 frames = 1.2 s.
    assert_eq!(segs[1].duration_90k, 108_000);
    assert!(!segs[1].discontinuity);
    assert!(segs[2].discontinuity, "new timeline");
    // The jump happened 5 frames into a GOP; the new segment waits for the next keyframe.
    let expected = (900_000 + 80 * 3600 + 90_000 * 100 + 20 * 3600) & ((1 << 33) - 1);
    assert_eq!(segs[2].start_pts, Some(expected));
    assert!(segs[2].keyframe);
    assert_eq!(segs[2].duration_90k, 180_000);
    assert!(!segs[3].discontinuity);
}

#[test]
fn unflagged_pcr_jump_is_a_discontinuity_too() {
    let mut synth = Synth::video(25, 25);
    let mut c = cutter(2);
    let mut data = synth.frames(25 * 3);
    synth.pts = 100; // backwards, without a flag
    data.extend(synth.frames(25 * 5));
    let segs = feed(&mut c, &data);
    assert!(segs.iter().any(|s| s.discontinuity), "{segs:?}");
    assert!(segs.iter().all(|s| s.duration_90k <= 180_000));
}

#[test]
fn external_discontinuity_closes_the_segment() {
    let mut synth = Synth::video(25, 25);
    let mut c = cutter(2);
    let mut segs = feed(&mut c, &synth.frames(25 * 3));
    c.discontinuity(&mut segs);
    segs.extend(feed(&mut c, &synth.frames(25 * 4)));
    assert_eq!(
        segs[1].duration_90k, 90_000,
        "1 s in progress when the gap came"
    );
    assert!(segs[2].discontinuity);
}

#[test]
fn no_segment_before_the_pmt_and_nothing_buffered_without_it() {
    let mut synth = Synth::video(25, 25);
    synth.psi_every = u32::MAX;
    synth.frame = 1; // skip the PSI of frame 0
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 6));
    assert!(segs.is_empty());
    assert_eq!(c.pending_bytes(), 0);
}

#[test]
fn continuity_counters_stay_consistent_with_the_psi_header() {
    let mut synth = Synth::video(25, 25);
    synth.psi_every = 7;
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 11));
    // Per segment and over all segments in order: every PID counts up by one, or repeats
    // its previous packet exactly (a legal duplicate).
    let check = |list: &[[u8; TS_PACKET_SIZE]], what: &str| {
        let mut last: std::collections::HashMap<u16, [u8; TS_PACKET_SIZE]> =
            std::collections::HashMap::new();
        for p in list {
            let t = TsPacket::new(p);
            if let Some(prev) = last.get(&t.pid()) {
                let pc = TsPacket::new(prev).cc();
                let ok = t.cc() == (pc + 1) & 0x0F || (t.cc() == pc && prev == p);
                assert!(ok, "{what}: pid {:#x} cc {} after {}", t.pid(), t.cc(), pc);
            }
            last.insert(t.pid(), *p);
        }
    };
    let mut all = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        let p = packets(s);
        check(&p, &format!("segment {i}"));
        all.extend(p);
    }
    check(&all, "all segments");
}

#[test]
fn keyframe_fragment_starts_with_psi_and_the_latest_keyframe() {
    let mut synth = Synth::video(25, 10);
    let mut c = cutter(10);
    feed(&mut c, &synth.frames(25));
    let frag = c.keyframe_fragment(1 << 20).unwrap();
    let data: Vec<u8> = frag.iter().flat_map(|b| b.iter().copied()).collect();
    let pk: Vec<[u8; TS_PACKET_SIZE]> = data.as_chunks::<TS_PACKET_SIZE>().0.to_vec();
    assert_eq!(TsPacket::new(&pk[0]).pid(), 0);
    assert_eq!(TsPacket::new(&pk[1]).pid(), PMT_PID);
    // Frames 0, 10 and 20 are keyframes; the fragment starts at frame 20.
    let first = pk[2..]
        .iter()
        .find(|p| TsPacket::new(p).pid() == VIDEO_PID)
        .unwrap();
    assert_eq!(pts_of(first), Some(900_000 + 20 * 3600));
    // A small budget limits the stream data.
    let small = c.keyframe_fragment(2 * TS_PACKET_SIZE).unwrap();
    let len: usize = small.iter().map(Bytes::len).sum();
    assert_eq!(len, c.psi_packets().len() + 2 * TS_PACKET_SIZE);
}

#[test]
fn pts_wrap_is_not_a_discontinuity() {
    let mut synth = Synth::video(25, 25);
    synth.pts = (1 << 33) - 90_000 * 3;
    let mut c = cutter(2);
    let segs = feed(&mut c, &synth.frames(25 * 9));
    assert!(segs.len() >= 3);
    for s in &segs {
        assert!(!s.discontinuity);
        assert_eq!(s.duration_90k, 180_000);
    }
}

#[test]
fn silent_video_pid_is_cut_by_the_emergency_limit_on_active_wall_time() {
    // Video stops after 1 s (audio and PSI go on, PCR stops with the video): no cut points.
    let mut synth = Synth::video(25, 25);
    let mut c = cutter(1);
    let t0 = Instant::now();
    let mut out = Vec::new();
    for chunk in chunks(&synth.frames(25)) {
        c.push(&chunk, t0, &mut out);
    }
    synth.video = false;
    synth.psi_every = u32::MAX; // the PMT still lists the video
    // Audio only from now on, arriving in real time (40 ms per frame) for 5 s.
    let mut t = t0;
    for _ in 0..125 {
        t += Duration::from_millis(40);
        for chunk in chunks(&synth.next_frame()) {
            c.push(&chunk, t, &mut out);
        }
    }
    assert!(
        !out.is_empty(),
        "the segment in progress must not grow forever"
    );
    assert!(c.pending_bytes() < 200 * TS_PACKET_SIZE);
}

#[test]
fn a_stalled_source_does_not_trigger_the_emergency_cut() {
    let mut synth = Synth::video(25, 25);
    let mut c = cutter(1);
    let t0 = Instant::now();
    let mut out = Vec::new();
    for chunk in chunks(&synth.frames(10)) {
        c.push(&chunk, t0, &mut out);
    }
    // 30 s without data, then the same timeline continues.
    let later = t0 + Duration::from_secs(30);
    for chunk in chunks(&synth.frames(10)) {
        c.push(&chunk, later, &mut out);
    }
    assert!(out.is_empty(), "{out:?}");
}
