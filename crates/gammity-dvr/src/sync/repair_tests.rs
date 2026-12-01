//! The gap repair: hole computation, clipping and numbering (pure), and the worker against a
//! fake [`ExtentSource`] over a real upstream archive: a recording archive with a hole gets it
//! filled byte for byte, a restart finishes a half-done repair, an upstream missing (part of)
//! the range, a refused share, a paused archive, the copy floor, a refused import backing
//! off; crash tests of the import at every step of its placement (the cut-point method of
//! task 10.1); and a property test of the sequence numbers over random outage patterns.

use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use proptest::prelude::*;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::format::flags;
use crate::index::ArchiveShared;
use crate::sync::mirror_tests::segment;
use crate::sync::mirror_tests::{FakeSource, Fixed, SEG_MS, T0, Upstream, wait_for};
use crate::testing::{FakeClock, TempDir, load_shared};
use crate::writer::{ArchiveWriter, WriterConfig};
use crate::{ArchiveHandle, DvrConfig, DvrManager, RetentionConfig, StatvfsFreeSpace};

const SEG_LEN: usize = 1500;

fn info(name: i64, start: i64, end: i64, first: u64, last: u64) -> ExtentInfo {
    let mut h = Header::new(1, start);
    h.flags = 0;
    let r = Record {
        sequence: first,
        start_unix_ms: start,
        start_pts: 0,
        duration_90k: u32::try_from((end - start) * 90).unwrap_or(u32::MAX),
        offset: 0,
        len: 10,
        flags: 0,
    };
    let seal = Record::seal(2, 20, last, end, 0);
    let mut i = ExtentInfo::from_seal(name, &h, &r, &seal);
    i.records = 2;
    i
}

fn rec(seq: u64, start: i64, dur_ms: i64, offset: u64) -> Record {
    Record {
        sequence: seq,
        start_unix_ms: start,
        start_pts: 0,
        duration_90k: u32::try_from(dur_ms * 90).unwrap_or(0),
        offset,
        len: 100,
        flags: 0,
    }
}

// ---- the pure part ---------------------------------------------------------------------------

#[test]
fn holes_are_the_long_gaps_between_extents_above_the_lower_bound() {
    let a = info(100, 100_000, 120_000, 1, 10);
    let b = info(121, 121_500, 140_000, 11, 20); // 1.5 s apart: within the tolerance
    let c = info(200, 200_000, 220_000, 10_100, 10_110); // a 60 s outage
    let d = info(300, 300_000, 320_000, 20_200, 20_210);
    let local = [a, b, c, d];
    let h = holes(&local, None, 2000);
    assert_eq!(h.len(), 2);
    assert_eq!((h[0].from_ms(), h[0].to_ms()), (140_000, 200_000));
    assert_eq!(h[0].key(), (121, 200));
    assert_eq!((h[1].from_ms(), h[1].to_ms()), (220_000, 300_000));
    // Before the oldest and after the newest extent there is nothing to fill.
    assert!(holes(&local[..1], None, 2000).is_empty());
    assert!(holes(&[], None, 2000).is_empty());
    // Below the floor or outside the retention: only holes ending after it count.
    assert_eq!(holes(&local, Some(200_000), 2000).len(), 1);
    assert_eq!(holes(&local, Some(199_999), 2000).len(), 2);
    assert!(holes(&local, Some(300_000), 2000).is_empty());
    // A longer tolerance swallows short gaps.
    assert!(holes(&local, None, 100_000).is_empty());
}

#[test]
fn clipping_keeps_whole_segments_inside_the_hole() {
    let b = Bounds {
        prev_end_ms: 10_000,
        prev_last_start_ms: 8_000,
        next_start_ms: 20_000,
        next_end_ms: 30_000,
        lower_ms: None,
    };
    // Upstream segments of 2 s every 2 s, starting at 7.5 s.
    let up: Vec<Record> = (0..8)
        .map(|i| rec(100 + i, 7_500 + i as i64 * 2000, 2000, i * 100))
        .collect();
    let kept = clip(&up, &b);
    let starts: Vec<i64> = kept.iter().map(|r| r.start_unix_ms).collect();
    // 7.5 starts before the last local segment; 9.5 overlaps 0.5 s (fine); 19.5 ends at
    // 21.5, 1.5 s into the data after the hole (too much).
    assert_eq!(starts, vec![9_500, 11_500, 13_500, 15_500, 17_500]);
    // Overlap of exactly the tolerance on both sides is accepted.
    let edge = [rec(1, 9_000, 2000, 0), rec(2, 19_000, 2000, 100)];
    assert_eq!(clip(&edge, &b).len(), 2);
    // More than that is not.
    let over = [rec(1, 8_999, 2000, 0), rec(2, 19_001, 2000, 100)];
    assert!(clip(&over, &b).is_empty());
    // A segment wholly inside the data before the hole adds nothing.
    let inside = [rec(1, 8_500, 1000, 0)];
    assert!(clip(&inside, &b).is_empty());
    // The floor (or the retention) cuts the front.
    let floored = Bounds {
        lower_ms: Some(12_000),
        ..b
    };
    let starts: Vec<i64> = clip(&up, &floored)
        .iter()
        .map(|r| r.start_unix_ms)
        .collect();
    assert_eq!(starts, vec![13_500, 15_500, 17_500]);
    // Seal records and empty segments are never taken.
    let mut seal = Record::seal(1, 100, 1, 12_000, 0);
    seal.start_unix_ms = 11_000;
    assert!(clip(&[seal], &b).is_empty());
}

fn pieces_of(recs: &[Record]) -> Vec<Piece> {
    recs.iter()
        .map(|r| Piece {
            upstream_extent: 10,
            record: *r,
        })
        .collect()
}

#[test]
fn numbers_follow_time_and_leave_one_free() {
    // Our data before the hole end at 10 s with number 50; after a 60 s outage the recorder
    // went on at 50 + 1 + 60 = 111. Upstream segments of 2 s from 10 s on, two runs with a
    // 10 s gap of the upstream's own between them.
    let mut recs: Vec<Record> = (0..5)
        .map(|i| rec(500 + i, 10_000 + i as i64 * 2000, 2000, 0))
        .collect();
    recs.extend((0..5).map(|i| rec(600 + i, 30_000 + i as i64 * 2000, 2000, 0)));
    let n = number(&pieces_of(&recs), 50, 10_000, 111, 2000);
    // Each run starts at 51 + its seconds after 10 s: 51 and 71.
    assert_eq!(n, vec![51, 52, 53, 54, 55, 71, 72, 73, 74, 75]);
    // The gap between the runs keeps free numbers (56..70) for a later import.
    // Near the end the numbers are lowered so that every segment gets one and one stays free.
    let late: Vec<Record> = (0..5)
        .map(|i| rec(700 + i, 66_000 + i as i64 * 2000, 2000, 0))
        .collect();
    let n = number(&pieces_of(&late), 50, 10_000, 111, 2000);
    assert_eq!(n, vec![105, 106, 107, 108, 109]);
    assert!(n.iter().all(|x| *x <= 109));
    // A run that continues an earlier import right away follows its last number.
    let n = number(&pieces_of(&recs[..2]), 50, 9_900, 111, 2000);
    assert_eq!(n, vec![51, 52]);
    // Too few numbers: as far as they go, still one free before the next.
    assert_eq!(
        number(&pieces_of(&recs), 50, 10_000, 55, 2000),
        vec![51, 52, 53]
    );
    // Nothing free (no restart or pause in the hole: the numbers are consecutive).
    assert!(number(&pieces_of(&recs), 50, 10_000, 51, 2000).is_empty());
    assert!(number(&pieces_of(&recs), 50, 10_000, 52, 2000).is_empty());
    assert!(number(&pieces_of(&recs), 60, 10_000, 50, 2000).is_empty());
    assert!(number(&[], 50, 10_000, 111, 2000).is_empty());
    // A hole knows whether it has room.
    let a = info(100, 0, 10_000, 1, 50);
    assert!(
        Hole {
            prev: a,
            next: info(200, 70_000, 80_000, 111, 120)
        }
        .fillable()
    );
    assert!(
        !Hole {
            prev: a,
            next: info(200, 70_000, 80_000, 52, 60)
        }
        .fillable()
    );
}

#[test]
fn renumbering_marks_the_joins_and_upstream_restarts() {
    let mut first = rec(500, 10_000, 2000, 0);
    first.flags = flags::GAP_BEFORE | flags::KEYFRAME;
    let pieces: Vec<Piece> = [
        first,
        rec(501, 12_000, 2000, 100),
        rec(9000, 14_000, 2000, 200),
    ]
    .iter()
    .map(|r| Piece {
        upstream_extent: 10,
        record: *r,
    })
    .collect();
    let out = renumber(&pieces, &[70, 71, 72]);
    assert_eq!(
        out.iter().map(|r| r.sequence).collect::<Vec<_>>(),
        vec![70, 71, 72]
    );
    assert_eq!(out[0].flags, flags::DISCONTINUITY | flags::KEYFRAME);
    assert_eq!(out[1].flags, 0);
    assert_eq!(out[2].flags, flags::DISCONTINUITY);
    assert_eq!(out[1].start_unix_ms, 12_000);
    // Also a continuation of an earlier import starts a discontinuity (that one may have come
    // from another upstream).
    let out = renumber(&pieces[1..2], &[70]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].flags, flags::DISCONTINUITY);
}

#[test]
fn an_import_index_is_rebased_flagged_and_sealed() {
    let recs = [rec(70, 10_000, 2000, 300), rec(71, 12_000, 2000, 400)];
    let buf = import_index(7, &recs).expect("index");
    let h = Header::decode(&buf).expect("header");
    assert!(h.imported());
    assert_eq!(h.stream_hash, 7);
    let scan = scan_records(&buf[HEADER_LEN..], 200);
    assert_eq!(scan.records.len(), 2);
    assert_eq!(scan.records[0].offset, 0);
    assert_eq!(scan.records[1].offset, 100);
    let seal = scan.seal.expect("sealed");
    assert_eq!((seal.len, seal.offset, seal.sequence), (2, 200, 71));
    // A hole in the data is refused.
    let broken = [rec(70, 10_000, 2000, 300), rec(71, 12_000, 2000, 450)];
    assert!(import_index(7, &broken).is_err());
}

// ---- the worker ------------------------------------------------------------------------------

fn opts() -> RepairOptions {
    RepairOptions {
        first_pass: Duration::from_millis(10),
        every: Duration::from_millis(300),
        retry: Duration::from_millis(50),
        chunk: 64 * 1024,
        list_timeout: Duration::from_secs(5),
        refused_backoff: Duration::from_secs(30),
        max_backoff: Duration::from_secs(60),
        uncovered_backoff: Duration::ZERO,
        busy_retry: Duration::from_millis(20),
    }
}

fn manager_at(root: &Path, clock: &Arc<FakeClock>) -> Arc<DvrManager> {
    let mut cfg = DvrConfig::new(root);
    cfg.background = false;
    cfg.io_threads = 1;
    cfg.global.min_free_bytes = 0;
    Arc::new(
        DvrManager::with_providers(
            cfg,
            Arc::clone(clock) as Arc<dyn crate::Clock>,
            Arc::new(StatvfsFreeSpace),
        )
        .expect("manager"),
    )
}

/// The wall time of slot `i` (the upstream writes slot `i` at `T0 + (i + 1) * SEG_MS`).
fn wall(i: u64, offset_ms: i64) -> i64 {
    T0 + (i as i64 + 1) * SEG_MS + offset_ms
}

fn seg(i: u64) -> crate::SegmentData {
    segment(SEG_LEN + (i as usize % 7) * 188, i, SEG_MS as u64)
}

/// A recorder of archive `m` driven by hand.
struct Recorder {
    m: Arc<DvrManager>,
    clock: Arc<FakeClock>,
    handle: Option<ArchiveHandle>,
    offset_ms: i64,
}

impl Recorder {
    fn new(m: &Arc<DvrManager>, clock: &Arc<FakeClock>, offset_ms: i64) -> Self {
        Self {
            m: Arc::clone(m),
            clock: Arc::clone(clock),
            handle: None,
            offset_ms,
        }
    }

    /// Records slots `range`, starting the recorder when it is off.
    fn record(&mut self, range: std::ops::Range<u64>) {
        for i in range {
            let w = wall(i, self.offset_ms);
            self.clock.set(w);
            if self.handle.is_none() {
                self.handle = Some(
                    self.m
                        .open_archive("m", RetentionConfig::default())
                        .expect("open"),
                );
            }
            let h = self.handle.as_ref().expect("handle");
            h.push(seg(i), w);
            h.flush().expect("flush");
        }
    }

    /// The recorder stops (an outage begins).
    fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.flush().expect("flush");
            drop(h);
        }
    }
}

struct Run {
    worker: RepairWorker,
    status: Arc<Mutex<RepairStatus>>,
    reader: ArchiveReader,
}

impl Run {
    fn status(&self) -> RepairStatus {
        self.status.lock().expect("lock").clone()
    }
}

fn worker(
    m: &Arc<DvrManager>,
    sources: Vec<Arc<FakeSource>>,
    clock: &Arc<FakeClock>,
    place_stop: Option<usize>,
) -> Run {
    worker_with(m, sources, clock, place_stop, opts())
}

fn worker_with(
    m: &Arc<DvrManager>,
    sources: Vec<Arc<FakeSource>>,
    clock: &Arc<FakeClock>,
    place_stop: Option<usize>,
    o: RepairOptions,
) -> Run {
    let archive = m
        .open_importer("m", RetentionConfig::default())
        .expect("importer");
    let mut importer = Importer::new(archive).expect("importer");
    importer.place_stop = place_stop;
    let reader = importer.reader();
    let status = Arc::new(Mutex::new(RepairStatus::default()));
    let worker = RepairWorker::new(
        importer,
        Arc::new(Fixed(sources)),
        Arc::new(Throttle::default()),
        Arc::clone(&status),
        Arc::clone(clock) as Arc<dyn crate::Clock>,
        o,
    );
    Run {
        worker,
        status,
        reader,
    }
}

/// Every segment of an archive with its data and whether its extent was imported.
fn all_segments(r: &ArchiveReader) -> Vec<(crate::SegmentMeta, Bytes, bool)> {
    let imported: Vec<i64> = r
        .extents()
        .iter()
        .filter(|e| e.imported())
        .map(|e| e.name_secs)
        .collect();
    r.segments(0, i64::MAX / 2)
        .expect("segments")
        .into_iter()
        .map(|m| {
            let d = r.read(&m).expect("read").expect("data");
            let imp = imported.contains(&m.extent);
            (m, d, imp)
        })
        .collect()
}

/// The archive invariants: starts and sequences strictly increasing, extents in time order
/// without overlapping by more than the tolerance, and every imported segment the upstream's
/// segment of the same start, byte for byte.
fn check_archive(local: &ArchiveReader, up: &ArchiveReader) {
    let segs = all_segments(local);
    for w in segs.windows(2) {
        assert!(
            w[1].0.start_ms > w[0].0.start_ms,
            "starts go back: {:?} {:?}",
            w[0].0,
            w[1].0
        );
        assert!(
            w[1].0.sequence > w[0].0.sequence,
            "sequences go back: {:?} {:?}",
            w[0].0,
            w[1].0
        );
    }
    let ext = local.extents();
    for w in ext.windows(2) {
        assert!(w[1].name_secs > w[0].name_secs);
        assert!(w[1].start_ms > w[0].start_ms);
        assert!(
            w[0].end_ms - w[1].start_ms <= OVERLAP_TOLERANCE_MS,
            "extents overlap: {:?} {:?}",
            w[0],
            w[1]
        );
        assert!(w[1].first_seq > w[0].last_seq);
    }
    for (m, data, imported) in &segs {
        if !imported {
            continue;
        }
        let theirs = up
            .segment_at(m.start_ms)
            .expect("lookup")
            .unwrap_or_else(|| panic!("no upstream segment at {}", m.start_ms));
        assert_eq!(theirs.duration_90k, m.duration_90k);
        let bytes = up.read(&theirs).expect("read").expect("data");
        assert_eq!(&bytes, data, "segment at {}", m.start_ms);
    }
}

/// The upstream's archive of slots `0..n` with outages: slot `i` is missing when `down(i)`.
fn upstream_with(
    tmp: &TempDir,
    n: u64,
    offset_ms: i64,
    down: impl Fn(u64) -> bool,
) -> Arc<Upstream> {
    let up = Upstream::new_at(tmp, SEG_LEN, "up", T0 + offset_ms);
    let mut i = 0;
    while i < n {
        if down(i) {
            let mut k = 0;
            while i < n && down(i) {
                k += 1;
                i += 1;
            }
            up.crash_and_restart(0, k as i64 * SEG_MS);
        } else {
            up.write(1);
            i += 1;
        }
    }
    up
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_archive_gets_its_hole_filled_from_the_upstream() {
    let tmp = TempDir::new("repair-fill");
    let up = upstream_with(&tmp, 40, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    // The local recorder cuts 700 ms later than the upstream (another server, the same
    // source) and is down for slots 10..25.
    let mut rec = Recorder::new(&m, &clock, 700);
    rec.record(0..10);
    rec.stop();
    rec.record(25..32);
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    let before: Vec<(u64, i64)> = all_segments(&r.reader)
        .iter()
        .map(|(m, _, _)| (m.sequence, m.start_ms))
        .collect();
    assert_eq!(r.reader.ranges().expect("ranges").len(), 2);

    assert_eq!(r.worker.pass().await, Outcome::Calm);
    let s = r.status();
    assert_eq!(s.state, RepairState::Complete, "{s:?}");
    assert_eq!((s.holes, s.pending, s.repaired), (0, 0, 1), "{s:?}");
    assert_eq!(s.provider.as_deref(), Some("a"));
    assert!(s.bytes_total > 0);
    // The hole is gone: one range.
    let ranges = r.reader.ranges().expect("ranges");
    assert_eq!(ranges.len(), 1, "{ranges:?}");
    check_archive(&r.reader, &up.reader());
    // The local segments are untouched; the imports came in between.
    let after = all_segments(&r.reader);
    let own: Vec<(u64, i64)> = after
        .iter()
        .filter(|(_, _, imp)| !imp)
        .map(|(m, _, _)| (m.sequence, m.start_ms))
        .collect();
    assert_eq!(own, before);
    let imported: Vec<&crate::SegmentMeta> = after
        .iter()
        .filter(|(_, _, imp)| *imp)
        .map(|(m, _, _)| m)
        .collect();
    // The upstream's segments start 700 ms before ours: its slot 10 overlaps our last
    // segment before the hole by 0.7 s (accepted), its slot 25 would end 1.3 s into our first
    // one after it (refused).
    assert_eq!(imported.len(), 15, "{imported:?}");
    assert_eq!(imported[0].start_ms, wall(10, 0));
    assert_eq!(imported[14].start_ms, wall(24, 0));
    assert_eq!(s.segments, 15);
    // The joins are discontinuities; inside the import none.
    let segs: Vec<crate::SegmentMeta> = after.iter().map(|(m, _, _)| *m).collect();
    let k = segs
        .iter()
        .position(|m| m.start_ms == imported[0].start_ms)
        .expect("first import");
    assert!(segs[k].discontinuity, "{:?}", segs[k]);
    assert!(!segs[k].gap_before, "{:?}", segs[k]);
    assert!(segs[k + 1..k + 15].iter().all(|m| !m.discontinuity));
    assert!(segs[k + 15].discontinuity && !segs[k + 15].gap_before);
    // The imported extents are flagged and lie under the numbers the recorder skipped.
    assert!(r.reader.extents().iter().any(ExtentInfo::imported));
    assert!(imported[0].sequence > before[9].0 && imported[14].sequence + 1 < before[10].0);
    // By time: the first one 0 s after our data before the hole (it overlaps them), then one
    // number per segment.
    assert_eq!(imported[0].sequence, before[9].0 + 1);
    assert_eq!(imported[14].sequence, before[9].0 + 15);
    // A second pass finds nothing to do.
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(r.status().segments, 15);
    // No part files are left.
    let parts: Vec<_> = fs::read_dir(r.reader.shared().dir().join(PART_DIR))
        .expect("parts")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
        .collect();
    assert!(parts.is_empty(), "{parts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_recorder_keeps_writing_while_the_repair_runs() {
    let tmp = TempDir::new("repair-live");
    let up = upstream_with(&tmp, 80, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 300);
    rec.record(0..10);
    rec.stop();
    rec.record(30..32);
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    let status = Arc::clone(&r.status);
    let reader = r.reader.clone();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(r.worker.run(cancel.clone()));
    // The recorder goes on meanwhile (the hole is in the past).
    let recording = tokio::task::spawn_blocking(move || {
        rec.record(32..60);
        rec
    });
    wait_for("the repair", Duration::from_secs(20), || {
        status.lock().expect("lock").repaired >= 1
    })
    .await;
    let mut rec = recording.await.expect("recorder");
    rec.stop();
    cancel.cancel();
    task.await.expect("worker");
    check_archive(&reader, &up.reader());
    assert_eq!(reader.ranges().expect("ranges").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_finishes_a_half_done_repair_without_duplicates() {
    let tmp = TempDir::new("repair-restart");
    // The upstream rolls its extents (one local import per upstream extent).
    let up = Upstream::new_at(&tmp, SEG_LEN, "up", T0);
    for _ in 0..8 {
        up.write(5);
        up.roll();
    }
    let clock = FakeClock::new(T0);
    let root = tmp.path().join("local");
    {
        let m = manager_at(&root, &clock);
        let mut rec = Recorder::new(&m, &clock, 0);
        rec.record(0..5);
        rec.stop();
        rec.record(30..36);
        rec.stop();
        // The upstream fails after two of its extents were read: the repair stops halfway.
        let src = FakeSource::new(&up, "a");
        let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let c = Arc::clone(&calls);
        *src.hook.lock().expect("lock") = Some(Box::new(move |_, file| {
            (file == ExtentFile::Data && c.fetch_add(1, Ordering::SeqCst) >= 2)
                .then(|| SourceError::Unavailable("connection reset".into()))
        }));
        let r = worker(&m, vec![src], &clock, None);
        assert_eq!(r.worker.pass().await, Outcome::Transient);
        let s = r.status();
        assert_eq!(s.state, RepairState::Pending, "{s:?}");
        assert!(s.segments > 0 && s.pending == 1, "{s:?}");
        check_archive(&r.reader, &up.reader());
        // stopped here (process ends)
    }
    let m = manager_at(&root, &clock);
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    let s = r.status();
    assert_eq!(
        (s.state, s.holes, s.pending),
        (RepairState::Complete, 0, 0),
        "{s:?}"
    );
    check_archive(&r.reader, &up.reader());
    // Every upstream segment of the hole is in exactly once.
    let imported = all_segments(&r.reader)
        .iter()
        .filter(|(_, _, imp)| *imp)
        .count();
    assert_eq!(imported, 25);
    assert_eq!(r.reader.ranges().expect("ranges").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upstream_missing_part_of_the_range_fills_what_it_has() {
    let tmp = TempDir::new("repair-partial");
    // The upstream was down for slots 15..20 as well.
    let up = upstream_with(&tmp, 40, 0, |i| (15..20).contains(&i));
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..10);
    rec.stop();
    rec.record(25..30);
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    let s = r.status();
    // What the upstream lacks stays a hole; nobody can fill it, so nothing is pending.
    assert_eq!(
        (s.state, s.holes, s.pending),
        (RepairState::Complete, 1, 0),
        "{s:?}"
    );
    check_archive(&r.reader, &up.reader());
    let ranges = r.reader.ranges().expect("ranges");
    assert_eq!(ranges.len(), 2, "{ranges:?}");
    assert_eq!(ranges[0].end_ms, wall(15, 0));
    assert_eq!(ranges[1].start_ms, wall(20, 0));
    // The second import continues where the hole is now: the upstream's restart in it is a
    // discontinuity of its own.
    let segs = all_segments(&r.reader);
    let after = segs
        .iter()
        .find(|(m, _, _)| m.start_ms == wall(20, 0))
        .expect("after the upstream's outage");
    assert!(after.2 && after.0.discontinuity && after.0.gap_before);
    // Again: nothing more.
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(r.status().segments, s.segments);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upstream_without_the_range_imports_nothing() {
    let tmp = TempDir::new("repair-none");
    let up = upstream_with(&tmp, 40, 0, |i| (8..27).contains(&i));
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..10);
    rec.stop();
    rec.record(25..30);
    let src = FakeSource::new(&up, "a");
    let lists = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let c = Arc::clone(&lists);
    *src.list_hook.lock().expect("lock") = Some(Box::new(move |_| {
        c.fetch_add(1, Ordering::SeqCst);
    }));
    let o = RepairOptions {
        uncovered_backoff: Duration::from_secs(60),
        ..opts()
    };
    let r = worker_with(&m, vec![Arc::clone(&src)], &clock, None, o);
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    let s = r.status();
    assert_eq!(
        (s.state, s.holes, s.pending, s.segments),
        (RepairState::Complete, 1, 0, 0)
    );
    assert!(!r.reader.extents().iter().any(ExtentInfo::imported));
    // The hole is not looked up again at every pass.
    assert_eq!(lists.load(Ordering::SeqCst), 1);
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(lists.load(Ordering::SeqCst), 1);
    let s = r.status();
    assert_eq!((s.state, s.holes, s.pending), (RepairState::Complete, 1, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_share_or_an_upstream_nothing_is_imported_and_the_state_says_so() {
    let tmp = TempDir::new("repair-share");
    let up = upstream_with(&tmp, 30, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..5);
    rec.stop();
    rec.record(20..25);
    let src = FakeSource::new(&up, "a");
    src.not_shared.store(true, Ordering::SeqCst);
    let r = worker(&m, vec![Arc::clone(&src)], &clock, None);
    assert_eq!(r.worker.pass().await, Outcome::Transient);
    assert_eq!(r.status().state, RepairState::NotShared);
    // The upstream is down: unavailable, retried.
    src.not_shared.store(false, Ordering::SeqCst);
    src.down.store(true, Ordering::SeqCst);
    assert_eq!(r.worker.pass().await, Outcome::Transient);
    let s = r.status();
    assert_eq!(s.state, RepairState::Unavailable);
    assert!(
        s.last_error
            .is_some_and(|e| e.contains("connection refused"))
    );
    assert!(!r.reader.extents().iter().any(ExtentInfo::imported));
    // Back: repaired.
    src.down.store(false, Ordering::SeqCst);
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(r.status().repaired, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_archive_imports_nothing_until_it_is_resumed() {
    let tmp = TempDir::new("repair-paused");
    let up = upstream_with(&tmp, 30, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..5);
    rec.stop();
    rec.record(20..25);
    rec.stop();
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    m.set_paused("m", true).expect("pause");
    assert_eq!(r.worker.pass().await, Outcome::Paused);
    assert_eq!(r.status().state, RepairState::Paused);
    assert!(!r.reader.extents().iter().any(ExtentInfo::imported));
    m.set_paused("m", false).expect("resume");
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(r.status().repaired, 1);
    // The archive is removed: the worker stops.
    m.remove_archive("m").expect("remove");
    assert_eq!(r.worker.pass().await, Outcome::Closed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_range_deleted_locally_is_not_imported_again() {
    let tmp = TempDir::new("repair-floor");
    let up = upstream_with(&tmp, 60, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..5);
    rec.stop();
    rec.record(10..15);
    rec.stop();
    rec.record(20..25);
    rec.stop();
    // The operator deletes the oldest extent: the hole after it (5..10) is no hole any more
    // (nothing before it), and stays empty; the next one (15..20) is repaired.
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    m.delete_before("m", wall(5, 0)).expect("delete");
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    check_archive(&r.reader, &up.reader());
    let first = r.reader.extents()[0];
    assert_eq!(first.start_ms, wall(10, 0), "{first:?}");
    assert!(
        all_segments(&r.reader)
            .iter()
            .all(|(m, _, imp)| !imp || m.start_ms >= wall(15, 0))
    );
    let s = r.status();
    assert_eq!((s.repaired, s.holes), (1, 0), "{s:?}");
    assert_eq!(r.worker.importer.floor(), Some(wall(5, 0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_import_backs_off_instead_of_looping() {
    let tmp = TempDir::new("repair-backoff");
    let up = upstream_with(&tmp, 30, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..5);
    rec.stop();
    rec.record(20..25);
    rec.stop();
    // The upstream lists the extent but its data vanished (its retention).
    let src = FakeSource::new(&up, "a");
    let data_reads = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let c = Arc::clone(&data_reads);
    *src.hook.lock().expect("lock") = Some(Box::new(move |_, file| {
        (file == ExtentFile::Data).then(|| {
            c.fetch_add(1, Ordering::SeqCst);
            SourceError::NotFound
        })
    }));
    let r = worker(&m, vec![Arc::clone(&src)], &clock, None);
    let status = Arc::clone(&r.status);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(r.worker.run(cancel.clone()));
    wait_for("the refusal", Duration::from_secs(10), || {
        status.lock().expect("lock").state == RepairState::Pending
    })
    .await;
    // Many passes later (every 300 ms) the hole has not been asked for again.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(data_reads.load(Ordering::SeqCst), 1);
    let s = status.lock().expect("lock").clone();
    assert_eq!(s.pending, 1, "{s:?}");
    assert!(
        s.last_error
            .as_deref()
            .is_some_and(|e| e.contains("tried again in 30 s")),
        "{s:?}"
    );
    cancel.cancel();
    task.await.expect("worker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_upstream_is_asked_again_inside_the_pass() {
    let tmp = TempDir::new("repair-busy");
    let up = upstream_with(&tmp, 30, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..5);
    rec.stop();
    rec.record(20..25);
    rec.stop();
    let src = FakeSource::new(&up, "a");
    let n = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let c = Arc::clone(&n);
    *src.hook.lock().expect("lock") = Some(Box::new(move |_, _| {
        c.fetch_add(1, Ordering::SeqCst)
            .is_multiple_of(2)
            .then_some(SourceError::Busy)
    }));
    let r = worker(&m, vec![src], &clock, None);
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(r.status().repaired, 1);
    check_archive(&r.reader, &up.reader());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_at_every_step_of_an_import_leaves_nothing_or_the_whole_extent() {
    let tmp = TempDir::new("repair-crash");
    let up = upstream_with(&tmp, 30, 0, |_| false);
    for stop in 0..=3usize {
        let clock = FakeClock::new(T0);
        let root = tmp.path().join(format!("local-{stop}"));
        {
            let m = manager_at(&root, &clock);
            let mut rec = Recorder::new(&m, &clock, 0);
            rec.record(0..5);
            rec.stop();
            rec.record(20..25);
            rec.stop();
            let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, Some(stop));
            assert_eq!(r.worker.pass().await, Outcome::Transient, "stop {stop}");
            assert_eq!(r.status().state, RepairState::Error, "stop {stop}");
            // crash
        }
        let report = crate::recover::recover_archive(&root.join("m")).expect("recover");
        let imported = report.extents.iter().filter(|e| e.imported()).count();
        assert_eq!(imported, usize::from(stop == 3), "stop {stop}");
        // No data without an index is left.
        for day in fs::read_dir(root.join("m")).expect("dir").flatten() {
            if !day.path().is_dir() || day.file_name() == PART_DIR {
                continue;
            }
            for f in fs::read_dir(day.path()).expect("day").flatten() {
                let p = f.path();
                if p.extension().is_some_and(|e| e == "ts") {
                    assert!(
                        p.with_extension("idx").exists(),
                        "stop {stop}: {}",
                        p.display()
                    );
                }
            }
        }
        // Started again, the hole is filled exactly once.
        let m = manager_at(&root, &clock);
        let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
        assert_eq!(r.worker.pass().await, Outcome::Calm, "stop {stop}");
        let s = r.status();
        assert_eq!(
            (s.state, s.holes),
            (RepairState::Complete, 0),
            "stop {stop}: {s:?}"
        );
        check_archive(&r.reader, &up.reader());
        let n = all_segments(&r.reader)
            .iter()
            .filter(|(_, _, imp)| *imp)
            .count();
        assert_eq!(n, 15, "stop {stop}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hole_while_the_stream_was_off_air_is_repaired() {
    let tmp = TempDir::new("repair-offair");
    let up = upstream_with(&tmp, 40, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..10);
    // The stream goes off air: the recorder pauses the archive and stays attached.
    m.set_idle("m", true).expect("idle");
    rec.handle.as_ref().expect("handle").flush().expect("flush");
    let r = worker(&m, vec![FakeSource::new(&up, "a")], &clock, None);
    // The repair keeps working while the archive is idle (nothing to fill yet).
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    assert_eq!(r.status().state, RepairState::Complete);
    m.set_idle("m", false).expect("resume");
    rec.record(25..30);
    rec.stop();
    let ext = r.reader.extents();
    assert!(
        ext.len() >= 2 && ext[1].first_seq > ext[0].last_seq + 2,
        "{ext:?}"
    );
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    let s = r.status();
    assert_eq!(
        (s.state, s.holes, s.repaired),
        (RepairState::Complete, 0, 1),
        "{s:?}"
    );
    check_archive(&r.reader, &up.reader());
    assert_eq!(r.reader.ranges().expect("ranges").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfillable_hole_is_never_looked_up() {
    let tmp = TempDir::new("repair-unfillable");
    let up = upstream_with(&tmp, 40, 0, |_| false);
    let root = tmp.path().join("local");
    // Written by an old writer that did not reserve numbers for a pause: consecutive numbers
    // on both sides of the hole.
    {
        let shared = load_shared(&root.join("m"), "m");
        let mut w = ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), wall(0, 0))
            .expect("open");
        for i in 0..5 {
            w.write(&seg(i), wall(i, 0), wall(i, 0)).expect("write");
        }
        w.close().expect("close");
        let mut w = ArchiveWriter::open(Arc::clone(&shared), WriterConfig::default(), wall(5, 0))
            .expect("open");
        for i in 20..25 {
            w.write(&seg(i), wall(i, 0), wall(i, 0)).expect("write");
        }
        w.close().expect("close");
    }
    let clock = FakeClock::new(wall(30, 0));
    let m = manager_at(&root, &clock);
    let src = FakeSource::new(&up, "a");
    let lists = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let c = Arc::clone(&lists);
    *src.list_hook.lock().expect("lock") = Some(Box::new(move |_| {
        c.fetch_add(1, Ordering::SeqCst);
    }));
    let r = worker(&m, vec![src], &clock, None);
    assert!(!holes(&r.reader.extents(), None, 2000)[0].fillable());
    assert_eq!(r.worker.pass().await, Outcome::Calm);
    let s = r.status();
    assert_eq!(
        (s.state, s.holes, s.unfillable, s.pending),
        (RepairState::Complete, 1, 1, 0),
        "{s:?}"
    );
    assert_eq!(s.open(), 0);
    assert!(s.last_error.is_some_and(|e| e.contains("cannot be filled")));
    assert_eq!(lists.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_range_deleted_during_an_import_is_refused_at_the_placement() {
    let tmp = TempDir::new("repair-floor-race");
    let up = upstream_with(&tmp, 40, 0, |_| false);
    let clock = FakeClock::new(T0);
    let m = manager_at(&tmp.path().join("local"), &clock);
    let mut rec = Recorder::new(&m, &clock, 0);
    rec.record(0..5);
    rec.stop();
    rec.record(10..15);
    rec.stop();
    rec.record(25..30);
    rec.stop();
    let src = FakeSource::new(&up, "a");
    // While the data of the first import are downloaded, the operator deletes everything
    // before slot 12.
    let m2 = Arc::clone(&m);
    let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    *src.hook.lock().expect("lock") = Some(Box::new(move |_, file| {
        if file == ExtentFile::Data && !once.swap(true, Ordering::SeqCst) {
            m2.delete_before("m", wall(12, 0)).expect("delete");
        }
        None
    }));
    let r = worker(&m, vec![src], &clock, None);
    r.worker.pass().await;
    // Nothing below the floor came in.
    assert!(
        all_segments(&r.reader)
            .iter()
            .all(|(m, _, imp)| !imp || m.start_ms >= wall(12, 0)),
        "{:?}",
        r.reader.extents()
    );
    check_archive(&r.reader, &up.reader());
}

// ---- the property test -----------------------------------------------------------------------

/// What the local recorder does in a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Records it.
    Up,
    /// Is down (the outage ends with a restart).
    Restart,
    /// Is paused because the stream is off air (the writer stays open; the extent is closed).
    Pause,
}

/// Writes archive `m` below `root` directly with [`ArchiveWriter`]s, slot by slot. Extents
/// roll every `roll_s` seconds.
fn write_local(root: &Path, slots: &[Slot], offset_ms: i64, roll_s: i64) {
    let dir = root.join("m");
    let shared: Arc<ArchiveShared> = load_shared(&dir, "m");
    let cfg = WriterConfig {
        roll: crate::extent::RollPolicy {
            max_duration_ms: roll_s * 1000,
            max_bytes: u64::MAX,
        },
        ..WriterConfig::default()
    };
    let mut w: Option<ArchiveWriter> = None;
    for (i, s) in slots.iter().enumerate() {
        let i = i as u64;
        let at = wall(i, offset_ms);
        match s {
            Slot::Restart => {
                if let Some(x) = w.take() {
                    x.close().expect("close");
                }
            }
            Slot::Pause => {
                if let Some(x) = w.as_mut() {
                    x.close_extent().expect("close extent");
                }
            }
            Slot::Up => {
                if w.is_none() {
                    w = Some(ArchiveWriter::open(Arc::clone(&shared), cfg, at).expect("open"));
                }
                w.as_mut()
                    .expect("writer")
                    .write(&seg(i), at, at)
                    .expect("write");
            }
        }
    }
    if let Some(x) = w.take() {
        x.close().expect("close");
    }
}

/// The local records of an archive, oldest first.
fn local_records(r: &ArchiveReader) -> Vec<(ExtentInfo, Vec<Record>)> {
    r.extents()
        .iter()
        .map(|e| {
            let recs = r.shared().records(e).expect("records").expect("extent");
            (*e, recs.to_vec())
        })
        .collect()
}

/// Runs of slots up and down (of either kind), always starting and ending with data.
fn slots(n: usize) -> impl Strategy<Value = Vec<Slot>> {
    proptest::collection::vec((1usize..12, 1usize..12, any::<bool>()), 1..5).prop_map(move |runs| {
        let mut v = Vec::new();
        for (on, off, pause) in runs {
            v.extend(std::iter::repeat_n(Slot::Up, on));
            let kind = if pause { Slot::Pause } else { Slot::Restart };
            v.extend(std::iter::repeat_n(kind, off));
        }
        v.extend(std::iter::repeat_n(Slot::Up, 3));
        v.truncate(n);
        v
    })
}

/// Outage patterns of an upstream.
fn outages(n: usize) -> impl Strategy<Value = Vec<bool>> {
    slots(n).prop_map(|v| v.into_iter().map(|s| s != Slot::Up).collect())
}

/// The cases of the property test (`PROPTEST_CASES` raises them).
fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24)
}

/// After the passes: no remaining hole that an upstream could fill.
fn assert_nothing_fillable(after: &[(ExtentInfo, Vec<Record>)], ups: &[Vec<Record>]) {
    let ext: Vec<ExtentInfo> = after.iter().map(|(e, _)| *e).collect();
    for h in holes(&ext, None, 2000) {
        let prev = after.iter().find(|(e, _)| *e == h.prev).expect("prev");
        let b = Bounds {
            prev_end_ms: h.from_ms(),
            prev_last_start_ms: prev.1.last().expect("record").start_unix_ms,
            next_start_ms: h.to_ms(),
            next_end_ms: h.next.end_ms,
            lower_ms: None,
        };
        for up in ups {
            let fits: Vec<Piece> = clip(up, &b)
                .into_iter()
                .map(|r| Piece {
                    upstream_extent: 0,
                    record: r,
                })
                .collect();
            let n = number(&fits, h.prev.last_seq, h.from_ms(), h.next.first_seq, 2000);
            assert!(
                n.is_empty(),
                "an unrepaired hole {h:?}: {} upstream segments fit, {} numbers free",
                fits.len(),
                n.len()
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), ..ProptestConfig::default() })]

    #[test]
    fn sequences_stay_increasing_over_random_outages(
        local in slots(60),
        up_down in outages(60),
        up2_down in outages(60),
        offset in 0i64..2000,
        roll_s in 6i64..30,
    ) {
        let tmp = TempDir::new("repair-prop");
        let n = local.len() as u64;
        // Two upstreams with outages of their own; the second one only comes up after the
        // first passes (an upstream that filled its own gap meanwhile, or a new one).
        let up = upstream_with(&tmp, n + 5, 0, |i| up_down.get(i as usize).copied().unwrap_or(false));
        let up2 = Upstream::new_at(&tmp, SEG_LEN, "up2", T0 + 333);
        {
            let mut i = 0;
            while i < n + 5 {
                if up2_down.get(i as usize).copied().unwrap_or(false) {
                    let mut k = 0;
                    while i < n + 5 && up2_down.get(i as usize).copied().unwrap_or(false) {
                        k += 1;
                        i += 1;
                    }
                    up2.crash_and_restart(0, k as i64 * SEG_MS);
                } else {
                    up2.write(1);
                    i += 1;
                }
            }
        }
        let root = tmp.path().join("local");
        write_local(&root, &local, offset, roll_s);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let clock = FakeClock::new(wall(n + 10, 0));
            let m = manager_at(&root, &clock);
            let s1 = FakeSource::new(&up, "a");
            let s2 = FakeSource::new(&up2, "b");
            s2.down.store(true, Ordering::SeqCst);
            let r = worker(&m, vec![Arc::clone(&s1), Arc::clone(&s2)], &clock, None);
            let own_before = local_records(&r.reader);
            r.worker.pass().await;
            r.worker.pass().await;
            check_archive(&r.reader, &up.reader());
            let up_recs: Vec<Record> = local_records(&up.reader())
                .into_iter()
                .flat_map(|(_, r)| r)
                .collect();
            assert_nothing_fillable(&local_records(&r.reader), std::slice::from_ref(&up_recs));
            // The second upstream comes up: what it has goes into the gaps the first one left.
            s2.down.store(false, Ordering::SeqCst);
            for _ in 0..4 {
                r.worker.pass().await;
            }
            let after = local_records(&r.reader);
            // Every import is one of the two upstreams' segments, byte for byte.
            let segs = all_segments(&r.reader);
            for w in segs.windows(2) {
                assert!(w[1].0.start_ms > w[0].0.start_ms && w[1].0.sequence > w[0].0.sequence);
            }
            for (meta, data, imported) in &segs {
                if !imported {
                    continue;
                }
                let from = [up.reader(), up2.reader()].into_iter().find_map(|u| {
                    let m = u.segment_at(meta.start_ms).expect("lookup")?;
                    Some(u.read(&m).expect("read").expect("data"))
                });
                assert_eq!(from.as_ref(), Some(data), "segment at {}", meta.start_ms);
            }
            // Our own extents are all there, unchanged.
            let own_after: Vec<_> = after.iter().filter(|(e, _)| !e.imported()).cloned().collect();
            assert_eq!(own_after, own_before);
            let up2_recs: Vec<Record> = local_records(&up2.reader())
                .into_iter()
                .flat_map(|(_, r)| r)
                .collect();
            assert_nothing_fillable(&after, &[up_recs, up2_recs]);
        });
    }
}
