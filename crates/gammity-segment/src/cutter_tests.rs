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

// --- Parts (LL-HLS, AD-28) ---

fn part_cutter(target_s: u64, part_ms: u64) -> Cutter {
    Cutter::new(
        CutterConfig::new(Duration::from_secs(target_s)).with_part(Duration::from_millis(part_ms)),
    )
}

fn feed_cuts(c: &mut Cutter, data: &[u8]) -> Vec<Cut> {
    let mut out = Vec::new();
    let now = Instant::now();
    for chunk in chunks(data) {
        c.push_cuts(&chunk, now, &mut out);
    }
    out
}

/// Groups the reported parts by segment and checks what holds for every segment: part
/// indices count from 0, the parts concatenated are the segment's bytes, and their durations
/// add up to the segment's duration. Parts of the segment still in progress are dropped.
fn by_segment(cuts: Vec<Cut>) -> Vec<(Segment, Vec<Part>)> {
    let mut out = Vec::new();
    let mut parts: Vec<Part> = Vec::new();
    for cut in cuts {
        match cut {
            Cut::Part(p) => {
                assert_eq!(p.index as usize, parts.len(), "part indices count up");
                assert_eq!(p.len, p.parts.iter().map(Bytes::len).sum::<usize>());
                assert_eq!(p.len % TS_PACKET_SIZE, 0, "whole packets");
                parts.push(p);
            }
            Cut::Segment(s) => {
                assert!(!parts.is_empty(), "a segment has at least one part");
                let joined: Vec<u8> = parts.iter().flat_map(Part::to_vec).collect();
                assert_eq!(joined, s.to_vec(), "parts concatenated = segment");
                let total: u64 = parts.iter().map(|p| p.duration_90k).sum();
                assert_eq!(total, s.duration_90k, "part durations add up");
                out.push((s, std::mem::take(&mut parts)));
            }
        }
    }
    out
}

fn segments_of(cuts: &[Cut]) -> Vec<Segment> {
    cuts.iter()
        .filter_map(|c| match c {
            Cut::Segment(s) => Some(s.clone()),
            Cut::Part(_) => None,
        })
        .collect()
}

fn part_packets(p: &Part) -> Vec<[u8; TS_PACKET_SIZE]> {
    p.to_vec().as_chunks::<TS_PACKET_SIZE>().0.to_vec()
}

/// The first packet of a part that is not PAT/PMT.
fn first_media_packet(p: &Part) -> [u8; TS_PACKET_SIZE] {
    part_packets(p)
        .into_iter()
        .find(|pk| {
            let pid = TsPacket::new(pk).pid();
            pid != 0 && pid != PMT_PID
        })
        .unwrap()
}

#[test]
fn parts_close_at_video_access_unit_starts_after_the_part_target() {
    // 25 fps (40 ms frames), 1 s GOP, 2 s segments, 500 ms parts: a part closes at the first
    // frame at or after 500 ms, i.e. after 13 frames (520 ms); the last one is the rest.
    let mut synth = Synth::video(25, 25);
    let mut c = part_cutter(2, 500);
    let segs = by_segment(feed_cuts(&mut c, &synth.frames(25 * 9)));
    assert_eq!(segs.len(), 4);
    for (s, parts) in &segs {
        let durations: Vec<u64> = parts.iter().map(|p| p.duration_90k).collect();
        assert_eq!(durations, vec![46_800, 46_800, 46_800, 39_600], "{s:?}");
        for (i, p) in parts.iter().enumerate() {
            let first = first_media_packet(p);
            let t = TsPacket::new(&first);
            assert_eq!(t.pid(), VIDEO_PID, "part {i} starts on the video PID");
            assert!(t.pusi(), "part {i} starts with a PES start");
            if i > 0 {
                // Only part 0 carries the PAT/PMT header.
                assert_eq!(TsPacket::new(&part_packets(p)[0]).pid(), VIDEO_PID);
            }
        }
        assert_eq!(
            parts[0].to_vec()[..s.parts[0].len()],
            s.parts[0][..],
            "PSI first"
        );
    }
}

#[test]
fn parts_are_independent_when_they_start_with_a_keyframe() {
    // Keyframes every 26 frames (1.04 s); parts start at frames 0, 13, 26 and 39.
    let mut synth = Synth::video(25, 26);
    let mut c = part_cutter(2, 500);
    let segs = by_segment(feed_cuts(&mut c, &synth.frames(25 * 9)));
    assert!(segs.len() >= 3);
    for (s, parts) in &segs {
        assert_eq!(s.duration_90k, 187_200, "cut at the keyframe after 2 s");
        let independent: Vec<bool> = parts.iter().map(|p| p.independent).collect();
        assert_eq!(independent, vec![true, false, true, false]);
    }
}

#[test]
fn parts_are_timed_on_the_decode_clock_with_b_frames() {
    // Frames in decode order I P B B P B B ...: the PTS jumps back and forth, the DTS moves
    // one frame at a time. Parts follow the DTS, so they come out as without B-frames.
    let mut synth = Synth::video(25, 25);
    synth.b_frames = true;
    let mut c = part_cutter(2, 500);
    let segs = by_segment(feed_cuts(&mut c, &synth.frames(25 * 9)));
    assert_eq!(segs.len(), 4);
    for (s, parts) in &segs {
        assert_eq!(s.duration_90k, 180_000);
        let durations: Vec<u64> = parts.iter().map(|p| p.duration_90k).collect();
        assert_eq!(durations, vec![46_800, 46_800, 46_800, 39_600], "{s:?}");
        let independent: Vec<bool> = parts.iter().map(|p| p.independent).collect();
        assert_eq!(independent, vec![true, false, false, false]);
    }
    // The segments are the same as without parts.
    let mut synth = Synth::video(25, 25);
    synth.b_frames = true;
    let data = synth.frames(25 * 9);
    let cuts = feed_cuts(&mut part_cutter(2, 500), &data);
    assert_eq!(segments_of(&cuts), feed(&mut cutter(2), &data));
}

#[test]
fn radio_parts_close_on_time_and_are_all_independent() {
    let mut synth = Synth::radio(25);
    let mut c = part_cutter(2, 500);
    let segs = by_segment(feed_cuts(&mut c, &synth.frames(25 * 7)));
    assert_eq!(segs.len(), 3);
    for (_, parts) in &segs {
        assert_eq!(parts.len(), 4);
        assert!(parts.iter().all(|p| p.independent));
        for p in parts {
            assert_eq!(TsPacket::new(&first_media_packet(p)).pid(), AUDIO_PID);
        }
    }
}

#[test]
fn a_discontinuity_mid_part_closes_the_part_with_the_segment() {
    let mut synth = Synth::video(25, 25);
    let mut c = part_cutter(2, 500);
    let mut data = synth.frames(25 * 3 + 5); // 2 s segment, then 1.2 s in progress
    synth.jump(90_000 * 100);
    data.extend(synth.frames(25 * 5));
    let segs = by_segment(feed_cuts(&mut c, &data));
    // The segment cut by the jump: 30 frames = 1.2 s, parts 13 + 13 + 4 frames.
    let (cut, parts) = &segs[1];
    assert_eq!(cut.duration_90k, 108_000);
    let durations: Vec<u64> = parts.iter().map(|p| p.duration_90k).collect();
    assert_eq!(durations, vec![46_800, 46_800, 14_400]);
    // The next segment starts its parts from 0 again, flagged as discontinuous.
    let (next, parts) = &segs[2];
    assert!(next.discontinuity);
    assert!(parts.iter().all(|p| p.discontinuity));
    assert!(segs[1].1.iter().all(|p| !p.discontinuity));
    assert_eq!(parts[0].index, 0);
    assert!(parts[0].independent);
    // An external discontinuity (lost chunks) mid-part does the same.
    let mut c = part_cutter(2, 500);
    let mut synth = Synth::video(25, 25);
    let mut cuts = feed_cuts(&mut c, &synth.frames(25 * 2 + 20));
    c.discontinuity_cuts(&mut cuts);
    cuts.extend(feed_cuts(&mut c, &synth.frames(25 * 4)));
    let segs = by_segment(cuts);
    let durations: Vec<u64> = segs[1].1.iter().map(|p| p.duration_90k).collect();
    assert_eq!(durations, vec![46_800, 25_200], "20 frames: 13 + 7");
    assert!(segs[2].0.discontinuity);
}

#[test]
fn parts_do_not_change_the_segments() {
    let jumped = {
        let mut s = Synth::video(25, 25);
        let mut d = s.frames(25 * 3 + 5);
        s.jump(90_000 * 100);
        d.extend(s.frames(25 * 5));
        d
    };
    let streams: Vec<Vec<u8>> = vec![
        Synth::video(25, 25).frames(25 * 11),
        Synth::video(25, 125).frames(25 * 13), // hard-limit cuts
        Synth::video(25, 30).frames(25 * 12),
        Synth::radio(25).frames(25 * 7),
        jumped,
    ];
    for (i, data) in streams.iter().enumerate() {
        for part_ms in [200, 500, 1000, 2000] {
            let plain = feed(&mut cutter(2), data);
            let cuts = feed_cuts(&mut part_cutter(2, part_ms), data);
            assert_eq!(segments_of(&cuts), plain, "stream {i}, {part_ms} ms parts");
            by_segment(cuts);
        }
    }
    // A cutter fed with `push` reports no parts even with a part target.
    let mut c = part_cutter(2, 500);
    assert_eq!(feed(&mut c, &streams[0]), feed(&mut cutter(2), &streams[0]));
}

#[test]
fn parts_are_the_same_whatever_the_chunking() {
    let data = Synth::video(25, 10).frames(25 * 7);
    let by_chunk = feed_cuts(&mut part_cutter(2, 300), &data);
    let mut c = part_cutter(2, 300);
    let mut by_packet = Vec::new();
    let all = Bytes::copy_from_slice(&data);
    for at in (0..all.len()).step_by(TS_PACKET_SIZE) {
        c.push_cuts(
            &all.slice(at..at + TS_PACKET_SIZE),
            Instant::now(),
            &mut by_packet,
        );
    }
    let flat = |cuts: &[Cut]| -> Vec<(bool, Vec<u8>, u64)> {
        cuts.iter()
            .map(|c| match c {
                Cut::Part(p) => (true, p.to_vec(), p.duration_90k),
                Cut::Segment(s) => (false, s.to_vec(), s.duration_90k),
            })
            .collect()
    };
    assert_eq!(flat(&by_chunk), flat(&by_packet));
}

#[test]
fn parts_share_the_buffers_of_the_segment() {
    let data = Bytes::from(Synth::video(25, 25).frames(25 * 5));
    let mut c = part_cutter(2, 500);
    let mut cuts = Vec::new();
    // One chunk: every part and segment slice points into it, except the PAT/PMT header.
    c.push_cuts(&data, Instant::now(), &mut cuts);
    let range = data.as_ptr() as usize..data.as_ptr() as usize + data.len();
    let mut psi = 0;
    for cut in &cuts {
        let parts = match cut {
            Cut::Part(p) => &p.parts,
            Cut::Segment(s) => &s.parts,
        };
        for b in parts {
            if range.contains(&(b.as_ptr() as usize)) {
                continue;
            }
            psi += 1;
            assert_eq!(
                b.len(),
                2 * TS_PACKET_SIZE,
                "only the PAT/PMT header is separate"
            );
        }
    }
    assert!(psi > 0);
}

/// Cost per packet of the cutter, with and without parts. Run with
/// `cargo test --release -p gammity-segment cutter_throughput -- --ignored --nocapture`.
#[test]
#[ignore = "timing, run in release by hand"]
fn cutter_throughput() {
    let data = Synth::video(25, 50).frames(25 * 600); // 10 minutes
    let chunks = chunks(&data);
    let packets = data.len() / TS_PACKET_SIZE;
    let run = |c: &mut Cutter, parts: bool| {
        let start = Instant::now();
        let now = Instant::now();
        let mut segs = Vec::new();
        let mut cuts = Vec::new();
        for chunk in &chunks {
            if parts {
                c.push_cuts(chunk, now, &mut cuts);
                cuts.clear();
            } else {
                c.push(chunk, now, &mut segs);
                segs.clear();
            }
        }
        start.elapsed().as_secs_f64() * 1e9 / packets as f64
    };
    for round in 0..5 {
        let plain = run(&mut cutter(4), false);
        let parts = run(&mut part_cutter(4, 500), true);
        println!(
            "round {round}: {plain:.1} ns/packet without parts, {parts:.1} ns/packet with 500 ms parts"
        );
    }
}
