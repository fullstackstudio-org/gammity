use super::*;
use crate::format::flags;
use crate::index::read;
use crate::reader::ArchiveReader;
use crate::testing::{TempDir, load_shared, segment};

const T0: i64 = 1_796_000_000_000;

fn hwm_on_disk(dir: &Path) -> u64 {
    load_stream_file(dir).expect("stream.json")
}

fn extents(shared: &ArchiveShared) -> Vec<ExtentInfo> {
    read(&shared.index).all().copied().collect()
}

#[test]
fn sequence_survives_close_and_jumps_by_downtime() {
    let tmp = TempDir::new("w-seq");
    let shared = load_shared(tmp.path(), "news");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    assert_eq!(w.next_sequence(), 0);
    assert_eq!(hwm_on_disk(tmp.path()), HWM_STEP);
    for i in 0..3 {
        let r = w
            .write(&segment(1000, i, 6000), T0 + i as i64 * 6000, T0)
            .expect("write");
        assert_eq!(r.sequence, i);
        assert_eq!(r.flags & flags::DISCONTINUITY, 0);
    }
    w.close().expect("close");
    // Clean close: the exact next sequence.
    assert_eq!(hwm_on_disk(tmp.path()), 3);
    let ext = extents(&shared);
    assert_eq!(ext.len(), 1);
    assert!(ext[0].sealed());
    assert_eq!(ext[0].end_ms, T0 + 18_000);

    // Restart 30 s after the end of the last segment.
    let now = T0 + 18_000 + 30_000;
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), now).expect("open");
    assert_eq!(w.next_sequence(), 3 + 30);
    let r = w.write(&segment(1000, 9, 6000), now, now).expect("write");
    assert_eq!(r.sequence, 33);
    assert_ne!(
        r.flags & flags::DISCONTINUITY,
        0,
        "first segment after a restart"
    );
    assert_ne!(r.flags & flags::GAP_BEFORE, 0, "the recorder was down");
    // A restart always opens a new extent.
    assert_eq!(extents(&shared).len(), 2);
}

#[test]
fn crash_never_reuses_a_sequence() {
    let tmp = TempDir::new("w-crash-seq");
    let shared = load_shared(tmp.path(), "news");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    for i in 0..5 {
        w.write(&segment(500, i, 6000), T0 + i as i64 * 6000, T0)
            .expect("write");
    }
    // Crash: no close, nothing synced.
    drop(w);
    let shared = load_shared(tmp.path(), "news");
    let w = ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0 + 30_000)
        .expect("open");
    assert!(w.next_sequence() >= HWM_STEP, "{}", w.next_sequence());
}

#[test]
fn high_water_mark_is_bumped_before_use() {
    let tmp = TempDir::new("w-hwm");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    w.note_gap(HWM_STEP + 5);
    let r = w.write(&segment(500, 1, 6000), T0, T0).expect("write");
    assert_eq!(r.sequence, HWM_STEP + 5);
    assert_ne!(r.flags & flags::GAP_BEFORE, 0);
    assert_eq!(hwm_on_disk(tmp.path()), 2 * HWM_STEP + 5);
}

#[test]
fn clock_steps_back_are_clamped() {
    let tmp = TempDir::new("w-clamp");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    let a = w
        .write(&segment(500, 1, 6000), T0 + 10_000, T0)
        .expect("write");
    let b = w
        .write(&segment(500, 2, 6000), T0 + 5_000, T0)
        .expect("write");
    let c = w
        .write(&segment(500, 3, 6000), T0 + 10_000, T0)
        .expect("write");
    assert_eq!(a.start_unix_ms, T0 + 10_000);
    assert_eq!(b.start_unix_ms, T0 + 10_001);
    assert_eq!(c.start_unix_ms, T0 + 10_002);
    w.close().expect("close");
    // After a restart the time base continues after the archive.
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    let d = w.write(&segment(500, 4, 6000), T0, T0).expect("write");
    assert!(d.start_unix_ms > c.start_unix_ms);
    let ext = extents(&shared);
    assert!(ext[1].name_secs > ext[0].name_secs);
}

#[test]
fn rolls_after_600_seconds_and_on_size() {
    let tmp = TempDir::new("w-roll");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    for i in 0..=100 {
        w.write(&segment(400, i, 6000), T0 + i as i64 * 6000, T0)
            .expect("write");
    }
    // Segments 0..=99 cover 600 s; segment 100 starts at +600 s, the first boundary after it.
    let ext = extents(&shared);
    assert_eq!(ext.len(), 2);
    assert_eq!(ext[0].records, 100);
    assert!(ext[0].sealed());
    assert_eq!(ext[1].first_seq, 100);

    let tmp = TempDir::new("w-roll-size");
    let shared = load_shared(tmp.path(), "a");
    let cfg = WriterConfig {
        roll: RollPolicy {
            max_duration_ms: 600_000,
            max_bytes: 2500,
        },
        ..WriterConfig::default()
    };
    let mut w = ArchiveWriter::open(Arc::clone(&shared), cfg, T0).expect("open");
    for i in 0..7 {
        w.write(&segment(1000, i, 6000), T0 + i as i64 * 6000, T0)
            .expect("write");
    }
    let recs: Vec<u32> = extents(&shared).iter().map(|e| e.records).collect();
    assert_eq!(recs, vec![3, 3, 1]);
}

#[test]
fn time_holes_are_flagged_as_gaps() {
    let tmp = TempDir::new("w-gap");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    let a = w.write(&segment(500, 1, 6000), T0, T0).expect("write");
    let b = w
        .write(&segment(500, 2, 6000), T0 + 7_500, T0)
        .expect("write");
    let c = w
        .write(&segment(500, 3, 6000), T0 + 20_000, T0)
        .expect("write");
    assert_eq!(a.flags & flags::GAP_BEFORE, 0);
    assert_eq!(b.flags & flags::GAP_BEFORE, 0, "within the 2 s tolerance");
    assert_ne!(c.flags & flags::GAP_BEFORE, 0);
    assert!(extents(&shared)[0].has_gaps());
    // A hole while the writer stays open reserves its seconds of numbers, as a restart does:
    // b ended at T0 + 13.5 s, c starts 6.5 s later.
    assert_eq!(b.sequence, a.sequence + 1);
    assert_eq!(c.sequence, b.sequence + 1 + 6);
}

#[test]
fn periodic_sync() {
    let tmp = TempDir::new("w-sync");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    w.write(&segment(500, 1, 6000), T0, T0).expect("write");
    assert!(!w.active_extent().expect("active").is_synced());
    w.write(&segment(500, 2, 6000), T0 + 6000, T0 + 1999)
        .expect("write");
    assert!(!w.active_extent().expect("active").is_synced());
    w.write(&segment(500, 3, 6000), T0 + 12_000, T0 + 2000)
        .expect("write");
    assert!(w.active_extent().expect("active").is_synced());
    w.write(&segment(500, 4, 6000), T0 + 18_000, T0 + 2500)
        .expect("write");
    w.maybe_sync(T0 + 3999).expect("sync");
    assert!(!w.active_extent().expect("active").is_synced());
    w.maybe_sync(T0 + 4000).expect("sync");
    assert!(w.active_extent().expect("active").is_synced());
}

#[test]
fn readers_see_the_active_extent() {
    let tmp = TempDir::new("w-active");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    let seg = segment(3000, 1, 6000);
    w.write(&seg, T0, T0).expect("write");
    let r = ArchiveReader::new(Arc::clone(&shared), 2000);
    let metas = r.segments(T0, T0 + 1).expect("segments");
    assert_eq!(metas.len(), 1);
    let data = r.read(&metas[0]).expect("read").expect("present");
    let mut expect = Vec::new();
    for p in &seg.parts {
        expect.extend_from_slice(p);
    }
    assert_eq!(&data[..], &expect[..]);
}

#[test]
fn invalid_segments_are_rejected_without_failing_the_extent() {
    let tmp = TempDir::new("w-invalid");
    let shared = load_shared(tmp.path(), "a");
    let mut w =
        ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), T0).expect("open");
    let empty = SegmentData::new(Vec::new(), 540_000);
    let e = w.write(&empty, T0, T0).expect_err("empty");
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    let r = w
        .write(&segment(500, 1, 6000), T0 + 6000, T0)
        .expect("write");
    assert_ne!(r.flags & flags::GAP_BEFORE, 0);
    assert_eq!(r.offset, 0);
}
