//! Tests of the grid mode of the [`Cutter`] (ABR ladders, AD-36).

use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;

use super::*;
use crate::testing::{Synth, chunks};

fn cutter(target_s: u64) -> Cutter {
    Cutter::new(CutterConfig::new(Duration::from_secs(target_s)))
}

fn grid_cutter(target_s: u64) -> Cutter {
    Cutter::new(CutterConfig::new(Duration::from_secs(target_s)).with_grid())
}

fn feed(c: &mut Cutter, data: &[u8]) -> Vec<Segment> {
    let mut out = Vec::new();
    let now = Instant::now();
    for chunk in chunks(data) {
        c.push(&chunk, now, &mut out);
    }
    out
}

/// Feeds `data` one packet per push (another interleaving than [`feed`]).
fn feed_by_packet(c: &mut Cutter, data: &[u8]) -> Vec<Segment> {
    let all = Bytes::copy_from_slice(data);
    let mut out = Vec::new();
    for at in (0..all.len()).step_by(TS_PACKET_SIZE) {
        c.push(
            &all.slice(at..at + TS_PACKET_SIZE),
            Instant::now(),
            &mut out,
        );
    }
    out
}

fn starts(segs: &[Segment]) -> Vec<u64> {
    segs.iter().map(|s| s.start_pts.unwrap()).collect()
}

#[test]
fn grid_cuts_are_the_same_in_every_rendition_whatever_the_start_rate_and_chunking() {
    // Keyframes every second on the same timeline (forced keyframes of one ffmpeg process).
    let a_data = Synth::video(25, 25).frames(25 * 30);
    let mut late = Synth::video(50, 50);
    let _ = late.frames(50 * 3 + 17); // joins 3.34 s later, mid-GOP
    let b_data = late.frames(50 * 27);

    let mut a = grid_cutter(4);
    let mut b = grid_cutter(4);
    let sa = feed(&mut a, &a_data);
    let sb = feed_by_packet(&mut b, &b_data);
    // Every cut is at the first keyframe of a 4 s cell of the PTS timeline.
    for s in sa.iter().skip(1).chain(sb.iter().skip(1)) {
        assert_eq!(s.start_pts.unwrap() % 360_000, 0, "{:?}", s.start_pts);
        assert!(s.keyframe);
    }
    // The late rendition starts at its first keyframe (4 s after the start, in the cell
    // that ends at 16 s: a short first segment), then has exactly the cuts of the other.
    assert_eq!(sb[0].start_pts, Some(900_000 + 4 * 90_000));
    assert_eq!(sb[0].duration_90k, 1_440_000 - 1_260_000);
    let a_starts = starts(&sa);
    let b_starts = starts(&sb[1..]);
    assert!(b_starts.len() >= 4);
    let a_last = *a_starts.last().unwrap();
    for pts in b_starts.iter().filter(|p| **p <= a_last) {
        assert!(
            a_starts.contains(pts),
            "{pts} not cut in the other rendition"
        );
    }
    // Same durations for the same segments.
    for s in sb[1..].iter().filter(|s| s.start_pts.unwrap() < a_last) {
        let other = sa.iter().find(|x| x.start_pts == s.start_pts).unwrap();
        assert_eq!(other.duration_90k, s.duration_90k);
    }
    // The classic mode cuts the target after the first keyframe instead: 14 s, 18 s, ...
    let classic = feed(&mut cutter(4), &a_data);
    assert_eq!(classic[1].start_pts, Some(900_000 + 360_000));
    assert_eq!(sa[1].start_pts, Some(1_080_000));
}

#[test]
fn grid_cuts_follow_the_wrap_of_the_pts() {
    // Starts 5 s before the 33-bit wrap, keyframes every second, 2 s cells.
    let mut synth = Synth::video(25, 25);
    let wrap = 1_u64 << 33;
    synth.pts = wrap - 5 * 90_000;
    let segs = feed(&mut grid_cutter(2), &synth.frames(25 * 12));
    let cell = |p: u64| p / 180_000;
    for w in segs.windows(2) {
        let (x, y) = (w[0].start_pts.unwrap(), w[1].start_pts.unwrap());
        assert_ne!(cell(x), cell(y), "{x} {y}");
        assert!(!w[1].discontinuity, "a wrap is no discontinuity");
    }
    // The segment over the wrap ends at the first keyframe after it.
    let after = segs
        .iter()
        .position(|s| s.start_pts.unwrap() < 10 * 90_000)
        .unwrap();
    let over = &segs[after - 1];
    assert!(over.start_pts.unwrap() > wrap - 3 * 90_000);
    let first_after = segs[after].start_pts.unwrap();
    assert_eq!(
        (first_after + wrap - over.start_pts.unwrap()) % wrap,
        over.duration_90k
    );
    // After the wrap the grid of the new cycle applies again.
    for s in &segs[after + 1..] {
        assert_eq!(s.start_pts.unwrap() % 180_000, 0);
    }
}

#[test]
fn grid_cuts_restart_on_the_new_timeline_after_a_discontinuity() {
    let mut synth = Synth::video(25, 25);
    let mut data = synth.frames(25 * 9);
    synth.jump(123_456); // off the old grid by 1.37 s
    data.extend(synth.frames(25 * 12));
    let segs = feed(&mut grid_cutter(3), &data);
    let disc = segs.iter().position(|s| s.discontinuity).unwrap();
    assert!(segs[disc].keyframe);
    // Cuts are again at the first keyframe of each 3 s cell of the new timeline.
    let cell = |p: u64| p / 270_000;
    for w in segs[disc..].windows(2) {
        let (x, y) = (w[0].start_pts.unwrap(), w[1].start_pts.unwrap());
        assert_eq!(cell(y), cell(x) + 1, "{x} {y}");
        assert!(y - x <= 270_000 + 90_000);
    }
    assert!(segs.len() - disc >= 3);
}

#[test]
fn parts_carry_the_start_of_their_segment() {
    let data = Synth::video(25, 25).frames(25 * 9);
    let mut c = Cutter::new(
        CutterConfig::new(Duration::from_secs(2))
            .with_grid()
            .with_part(Duration::from_millis(500)),
    );
    let mut cuts = Vec::new();
    for chunk in chunks(&data) {
        c.push_cuts(&chunk, Instant::now(), &mut cuts);
    }
    let mut parts = Vec::new();
    for cut in cuts {
        match cut {
            Cut::Part(p) => parts.push(p),
            Cut::Segment(s) => {
                assert!(!parts.is_empty());
                for p in parts.drain(..) {
                    assert_eq!(p.segment_start_pts, s.start_pts);
                }
            }
        }
    }
}

#[test]
fn grid_mode_keeps_the_split_at_a_cue_and_the_grid_after_it() {
    // Keyframes every second from 10 s, 4 s cells (lines at 12 s, 16 s, ...); a cue on the
    // keyframe at 13 s.
    let data = Synth::video(25, 25).frames(25 * 12);
    let mut c = grid_cutter(4);
    c.add_split_point(13 * 90_000);
    let segs = feed(&mut c, &data);
    let s = starts(&segs);
    assert_eq!(
        &s[..4],
        &[900_000, 1_080_000, 1_170_000, 1_440_000],
        "{s:?}"
    );
    for w in segs.windows(2) {
        assert_eq!(
            w[0].start_pts.unwrap() + w[0].duration_90k,
            w[1].start_pts.unwrap()
        );
    }
}
