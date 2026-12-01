#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use gammity_segment::cmaf::archive::{Probe, ProbeTrack};

use super::*;
use crate::reader::ArchiveReader;
use crate::testing::{TempDir, load_shared, segment};
use crate::writer::{ArchiveWriter, WriterConfig};

const T0: i64 = 1_796_040_000_000;

fn meta(i: u64, start_ms: i64, pts: Option<u64>) -> SegmentMeta {
    SegmentMeta {
        extent: T0 / 1000,
        sequence: i,
        start_ms,
        duration_90k: 540_000,
        start_pts: pts,
        offset: 0,
        len: 188,
        discontinuity: false,
        keyframe: true,
        gap_before: false,
    }
}

/// Six-second segments on one timeline from `pts0`, with some arrival jitter.
fn run(first: u64, n: u64, t0: i64, pts0: u64) -> Vec<SegmentMeta> {
    (0..n)
        .map(|k| {
            let jitter = [0, 40, -25][(k % 3) as usize];
            meta(
                first + k,
                t0 + i64::try_from(k).unwrap() * 6000 + jitter,
                Some((pts0 + k * 540_000) % (1 << 33)),
            )
        })
        .collect()
}

fn probe_with(level: u8) -> Arc<Probe> {
    use gammity_segment::cmaf::audio::AudioConfig;
    use gammity_segment::cmaf::boxes::SampleEntry;
    Arc::new(Probe {
        unsupported: None,
        tracks: vec![ProbeTrack {
            name: "audio0".into(),
            pid: 0x101,
            entry: Some(SampleEntry::Audio {
                config: AudioConfig::Mpeg { oti: level },
                sample_rate: 48_000,
                channels: 2,
            }),
        }],
    })
}

#[test]
fn periods_start_at_breaks_of_any_kind() {
    let mut metas = run(0, 4, T0, 1_000);
    // A gap (flagged), the timestamps go on.
    let mut after_gap = run(4, 3, T0 + 60_000, 1_000 + 4 * 540_000);
    after_gap[0].gap_before = true;
    metas.extend(after_gap);
    // A jump of the timestamps without a flag.
    metas.extend(run(7, 3, T0 + 78_000, 9_000_000));
    // A flagged discontinuity.
    let mut disc = run(10, 2, T0 + 96_000, 9_000_000 + 3 * 540_000);
    disc[0].discontinuity = true;
    metas.extend(disc);
    // Over the 33-bit wrap: still one timeline.
    let wrap = run(12, 4, T0 + 108_000, (1 << 33) - 2 * 540_000);
    metas.extend(wrap);
    let mut probes = vec![probe_with(0x6B); metas.len()];
    // Another decoder configuration from segment 14 on (inside the wrap run).
    for p in &mut probes[14..] {
        *p = probe_with(0x69);
    }
    let periods = plan_periods(&metas, &probes);
    assert_eq!(
        periods,
        vec![0..4, 4..7, 7..10, 10..12, 12..14, 14..16],
        "gap, jump, discontinuity, timestamp break before the wrap run, configuration"
    );
    // Without probes only the index decides.
    assert_eq!(plan_periods(&metas, &[]).len(), 5);
    assert!(plan_periods(&[], &[]).is_empty());
    // A segment without a PTS stands alone.
    let mut lone = run(0, 3, T0, 0);
    lone[1].start_pts = None;
    assert_eq!(plan_periods(&lone, &[]), vec![0..1, 1..2, 2..3]);
}

#[test]
fn a_timeline_continues_over_the_wrap_and_arrival_jitter() {
    let a = meta(1, T0, Some((1 << 33) - 100));
    let b = meta(2, T0 + 6_250, Some(540_000 - 100));
    assert!(timeline_continues(&a, &b));
    let c = meta(2, T0 + 6_000, Some(540_000 - 100 + 50_000));
    assert!(!timeline_continues(&a, &c), "more than half a second off");
}

#[test]
fn successors_and_run_starts_come_from_the_index() {
    let tmp = TempDir::new("remux-runs");
    let shared = load_shared(tmp.path(), "news");
    let mut w = ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).unwrap();
    let mut t = T0;
    for i in 0..12u64 {
        if i == 6 {
            // A hole: the next segment follows a gap.
            t += 30_000;
        }
        w.write(&segment(376, i, 6000), t, t).unwrap();
        t += 6000;
    }
    let r = ArchiveReader::new(Arc::clone(&shared), 2000);
    let all = r.segments(T0, t).unwrap();
    assert_eq!(all.len(), 12);
    assert_eq!(r.successor(&all[2]).unwrap(), Some(all[3]));
    assert_eq!(r.successor(&all[5]).unwrap(), None, "a gap follows");
    assert_eq!(r.successor(&all[11]).unwrap(), None, "the live edge");
    assert_eq!(r.run_start(&all[4]).unwrap(), all[0]);
    assert_eq!(r.run_start(&all[9]).unwrap(), all[6]);
    assert_eq!(r.run_start(&all[6]).unwrap(), all[6]);
}
