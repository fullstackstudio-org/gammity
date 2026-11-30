//! The shared timeline of the packagers of an ABR ladder ([`TimelineAnchor`], AD-36).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;

use super::*;
use crate::{Cutter, CutterConfig};

/// Two seconds of H.264 + AAC (50 pictures at 25 Hz), looped `passes` times on one
/// continuous timeline starting at `start_90k`.
fn looped(passes: u64, start_90k: u64) -> Vec<u8> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/h264_aac_spts.ts");
    crate::testing::looped(&std::fs::read(path).unwrap(), passes, 180_000, start_90k)
}

/// Cuts `data` in grid mode (2 s) and packages the segments from the `skip`-th on, numbered
/// by their start on the grid; `epoch_from` moves to epoch 1 at that segment number.
fn package(
    data: &[u8],
    skip: usize,
    anchor: &TimelineAnchor,
    wall: SystemTime,
    epoch_from: Option<u64>,
) -> Vec<CmafSegment> {
    let target = Duration::from_secs(2);
    let mut cutter = Cutter::new(CutterConfig::new(target).with_grid());
    let mut packager = Packager::new(PackagerConfig { target }).with_anchor(anchor.clone());
    let mut finished = Vec::new();
    for chunk in data.chunks(1316) {
        cutter.push(
            &Bytes::copy_from_slice(chunk),
            Instant::now(),
            &mut finished,
        );
    }
    finished
        .iter()
        .skip(skip)
        .filter_map(|s| {
            let sequence = s.start_pts.unwrap() / 180_000;
            if epoch_from.is_some_and(|e| sequence >= e) {
                packager.set_epoch(1);
            }
            match packager.push(s, sequence, wall + Duration::from_secs(sequence)) {
                Packaged::Segment(c) => Some(c),
                _ => None,
            }
        })
        .collect()
}

#[test]
fn members_of_a_ladder_share_the_timeline_and_the_availability_start() {
    let data = looped(12, 1_000 * 180_000);
    let anchor = TimelineAnchor::default();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let a = package(&data, 0, &anchor, wall, None);
    // A member that starts four segments later, at another wall-clock time.
    let b = package(&data, 4, &anchor, wall + Duration::from_secs(77), None);
    assert!(b.len() >= 5);
    for s in &b {
        let other = a.iter().find(|x| x.sequence == s.sequence).unwrap();
        assert_eq!(other.start_90k, s.start_90k, "segment {}", s.sequence);
        assert_eq!(other.fragments[0].base_time, s.fragments[0].base_time);
        assert_eq!(other.availability_start, s.availability_start);
    }
    // Without the anchor the late member would start its own timeline.
    let alone = package(&data, 4, &TimelineAnchor::default(), wall, None);
    assert_ne!(alone[0].start_90k, b[0].start_90k);
}

#[test]
fn a_new_epoch_starts_a_new_period_at_the_same_segment_in_every_member() {
    let data = looped(12, 1_000 * 180_000);
    let anchor = TimelineAnchor::default();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let a = package(&data, 0, &anchor, wall, Some(1_006));
    let b = package(&data, 2, &anchor, wall, Some(1_006));
    let period_of =
        |segs: &[CmafSegment], seq: u64| segs.iter().find(|s| s.sequence == seq).unwrap().period.id;
    assert_eq!(period_of(&a, 1_006), 1_006);
    assert_eq!(period_of(&b, 1_006), 1_006);
    assert_eq!(period_of(&a, 1_007), 1_006);
    assert_eq!(period_of(&b, 1_005), period_of(&b, 1_004));
    for s in &b {
        let other = a.iter().find(|x| x.sequence == s.sequence).unwrap();
        assert_eq!(other.start_90k, s.start_90k);
    }
}

#[test]
fn the_shared_timeline_moves_on_over_epochs_longer_than_half_the_clock() {
    let mut points = AnchorPoints::default();
    let start = (1_u64 << 33) - 3_600 * 90_000; // an hour before the wrap
    points.insert(AnchorPoint {
        epoch: 0,
        dts: start,
        at: 900_000,
    });
    // Thirty hours of one epoch, placed every ten minutes by one member and a minute later
    // by another: the timeline only grows, by exactly the elapsed time.
    let mut last = 900_000_i64;
    for step in 1..=180_u64 {
        let elapsed = step * 600 * 90_000;
        let dts = (start + elapsed) % (1 << 33);
        let a = points.follow(0, dts).unwrap();
        assert_eq!(a, 900_000 + i64::try_from(elapsed).unwrap(), "step {step}");
        let lagging = (start + elapsed - 60 * 90_000) % (1 << 33);
        assert_eq!(points.follow(0, lagging).unwrap(), a - 60 * 90_000);
        assert!(a > last);
        last = a;
    }
    assert!(points.follow(1, 0).is_none());
    // Bounded, the lowest epoch goes first.
    for e in 1..20 {
        points.insert(AnchorPoint {
            epoch: e,
            dts: 0,
            at: 0,
        });
    }
    assert_eq!(points.epochs.len(), ANCHOR_EPOCHS);
    assert!(points.epochs.iter().all(|p| p.epoch >= 12));
}
