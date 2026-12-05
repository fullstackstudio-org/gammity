use std::time::{Duration, Instant};

use super::*;
use crate::reader::{SegmentMeta, TimeRange};
use crate::testing::{FakeClock, FakeDisk, TempDir, segment};

const T0: i64 = 1_796_000_000_000;

fn manager(
    tmp: &TempDir,
    clock: &Arc<FakeClock>,
    disk: &Arc<FakeDisk>,
    f: impl FnOnce(&mut DvrConfig),
) -> DvrManager {
    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    f(&mut cfg);
    let clock: Arc<dyn Clock> = clock.clone();
    let disk: Arc<dyn FreeSpace> = disk.clone();
    DvrManager::with_providers(cfg, clock, disk).expect("manager")
}

fn setup(tag: &str) -> (TempDir, Arc<FakeClock>, Arc<FakeDisk>) {
    (
        TempDir::new(tag),
        FakeClock::new(T0),
        FakeDisk::new(u64::MAX / 2),
    )
}

fn bytes(seg: &SegmentData) -> Vec<u8> {
    let mut v = Vec::new();
    for p in &seg.parts {
        v.extend_from_slice(p);
    }
    v
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Pushes `n` 6-second segments starting at `start`, moving the clock along. Returns them.
fn record(h: &ArchiveHandle, clock: &FakeClock, start: i64, n: u64, seed: u64) -> Vec<SegmentData> {
    let mut out = Vec::new();
    for i in 0..n {
        let t = start + i as i64 * 6000;
        clock.set(t);
        let s = segment(2000 + (i as usize % 5) * 188, seed + i, 6000);
        assert_eq!(h.push(s.clone(), t), PushOutcome::Queued);
        out.push(s);
        if i % 32 == 31 {
            h.flush().expect("flush");
        }
    }
    h.flush().expect("flush");
    out
}

#[test]
fn record_and_read_back() {
    let (tmp, clock, disk) = setup("m-e2e");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("news", RetentionConfig::default())
        .expect("open");
    let segs = record(&h, &clock, T0, 30, 0);
    let r = m.reader("news").expect("reader");

    let all = r.segments(T0, T0 + 180_000).expect("segments");
    assert_eq!(all.len(), 30);
    for (i, (meta, seg)) in all.iter().zip(&segs).enumerate() {
        assert_eq!(meta.sequence, i as u64);
        assert_eq!(meta.start_ms, T0 + i as i64 * 6000);
        assert!(meta.keyframe && !meta.gap_before);
        assert!(!meta.discontinuity);
        assert_eq!(
            r.read(meta).expect("read").expect("present").to_vec(),
            bytes(seg)
        );
    }
    // Snapping outward: the segments containing both ends.
    let s: Vec<u64> = r
        .segments(T0 + 3000, T0 + 9000)
        .expect("s")
        .iter()
        .map(|m| m.sequence)
        .collect();
    assert_eq!(s, vec![0, 1]);
    let s: Vec<u64> = r
        .segments(T0 + 6000, T0 + 12_000)
        .expect("s")
        .iter()
        .map(|m| m.sequence)
        .collect();
    assert_eq!(s, vec![1]);
    let s: Vec<u64> = r
        .segments(T0 + 7000, T0 + 7000)
        .expect("s")
        .iter()
        .map(|m| m.sequence)
        .collect();
    assert_eq!(s, vec![1]);
    assert!(r.segments(T0 - 10_000, T0 - 1).expect("s").is_empty());
    assert!(
        r.segments(T0 + 180_000, T0 + 200_000)
            .expect("s")
            .is_empty()
    );
    assert_eq!(
        r.segment_at(T0 + 6000).expect("at").map(|m| m.sequence),
        Some(1)
    );
    assert_eq!(r.segment_at(T0 + 6001).expect("at"), None);
    assert_eq!(
        r.ranges().expect("ranges"),
        vec![TimeRange {
            start_ms: T0,
            end_ms: T0 + 180_000
        }]
    );

    // Streaming reader: chunked positioned reads of segments 0..=2.
    let rr = r.range_reader(T0, T0 + 18_000, 1000).expect("range reader");
    let mut got = Vec::new();
    for chunk in rr {
        let chunk = chunk.expect("chunk");
        assert!(chunk.len() <= 1000);
        got.extend_from_slice(&chunk);
    }
    let expect: Vec<u8> = segs[..3].iter().flat_map(bytes).collect();
    assert_eq!(got, expect);

    let st = h.stats();
    assert_eq!(st.state, ArchiveState::Recording);
    assert_eq!(
        (st.segments_written, st.dropped_segments, st.extents),
        (30, 0, 1)
    );
    assert!((st.seconds - 180.0).abs() < 1e-9);
    assert_eq!(st.queue_depth, 0);
    assert!(st.recorder_attached);
    assert_eq!(st.first_ms, Some(T0));
}

#[test]
fn full_queue_drops_and_marks_a_gap() {
    let (tmp, clock, disk) = setup("m-overflow");
    let m = manager(&tmp, &clock, &disk, |c| c.queue_capacity = 4);
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    let a = m.archive("a");
    let mut queued = 0u64;
    {
        // Stall the I/O thread on the writer.
        let _stall = lock(&a.slot);
        for i in 0..10u64 {
            let t = T0 + i as i64 * 6000;
            match h.push(segment(1000, i, 6000), t) {
                PushOutcome::Queued => queued += 1,
                PushOutcome::Dropped => {}
                PushOutcome::Ignored => panic!("ignored"),
            }
        }
        // The thread may have taken the first segment before blocking.
        assert!((4..=5).contains(&queued), "{queued}");
    }
    h.flush().expect("flush");
    let dropped = 10 - queued;
    assert_eq!(h.stats().dropped_segments, dropped);
    assert_eq!(h.stats().segments_written, queued);
    clock.set(T0 + 60_000);
    assert_eq!(
        h.push(segment(1000, 99, 6000), T0 + 60_000),
        PushOutcome::Queued
    );
    h.flush().expect("flush");
    let metas = m
        .reader("a")
        .expect("r")
        .segments(T0, T0 + 100_000)
        .expect("segments");
    assert_eq!(metas.len() as u64, queued + 1);
    // A drop can fall between two queued segments when the I/O thread takes the first segment
    // only after the queue was full once, so a gap follows every sequence jump and nothing else.
    assert!(!metas[0].gap_before);
    for w in metas.windows(2) {
        assert_eq!(w[1].gap_before, w[1].sequence != w[0].sequence + 1, "{w:?}");
    }
    let last = metas.last().expect("last");
    assert!(last.gap_before);
    // The sequence moved on by the number of dropped segments.
    assert_eq!(last.sequence, queued + dropped);
}

#[test]
fn write_errors_set_the_error_state_and_retry_every_10_s() {
    let (tmp, clock, disk) = setup("m-error");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    record(&h, &clock, T0, 1, 0);
    // Break the archive directory: the next extent cannot be created.
    let dir = tmp.path().join("dvr").join("a");
    let aside = tmp.path().join("aside");
    fs::rename(&dir, &aside).expect("move");
    fs::write(&dir, b"not a directory").expect("file");
    // 700 s later: the extent rolls and the new one fails.
    let t = T0 + 700_000;
    clock.set(t);
    h.push(segment(1000, 1, 6000), t);
    h.flush().expect("flush");
    assert_eq!(h.state(), ArchiveState::Error);
    assert!(h.stats().last_error.is_some());
    assert_eq!(h.stats().dropped_segments, 1);
    // Within the retry interval segments are dropped without touching the disk.
    clock.set(t + 5000);
    h.push(segment(1000, 2, 6000), t + 5000);
    h.flush().expect("flush");
    assert_eq!(h.stats().dropped_segments, 2);
    assert_eq!(h.state(), ArchiveState::Error);
    // Repaired: the retry after 10 s succeeds.
    fs::remove_file(&dir).expect("rm");
    fs::rename(&aside, &dir).expect("restore");
    clock.set(t + 10_000);
    h.push(segment(1000, 3, 6000), t + 10_000);
    h.flush().expect("flush");
    assert_eq!(h.state(), ArchiveState::Recording);
    let metas = m
        .reader("a")
        .expect("r")
        .segments(T0, t + 20_000)
        .expect("segments");
    assert_eq!(metas.len(), 2);
    assert!(metas[1].gap_before);
    // The extent left unsealed by the failure was repaired and sealed.
    assert!(m.reader("a").expect("r").extents()[0].sealed());
}

#[test]
fn disk_full_classification() {
    assert!(is_disk_full(&io::Error::from_raw_os_error(
        rustix::io::Errno::NOSPC.raw_os_error()
    )));
    assert!(is_disk_full(&io::Error::from(io::ErrorKind::StorageFull)));
    assert!(!is_disk_full(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
}

#[test]
fn disk_pressure_states() {
    for on_full in [OnFull::DeleteOldest, OnFull::Pause] {
        let (tmp, clock, disk) = setup("m-pressure");
        let m = manager(&tmp, &clock, &disk, |c| {
            c.global.min_free_bytes = 1 << 20;
            c.global.on_full = on_full;
        });
        let h = m
            .open_archive("a", RetentionConfig::default())
            .expect("open");
        record(&h, &clock, T0, 3, 0);
        disk.set_capacity(crate::testing::du(m.root()).expect("du") + 1000);
        let report = m.run_janitor();
        assert!(report.pressure);
        let expected = if on_full == OnFull::Pause {
            ArchiveState::Paused
        } else {
            ArchiveState::DiskFull
        };
        assert_eq!(h.state(), expected);
        assert_eq!(m.state("a"), Some(expected));
        record(&h, &clock, T0 + 18_000, 2, 10);
        let dropped = if on_full == OnFull::Pause { 0 } else { 2 };
        assert_eq!(h.stats().dropped_segments, dropped);
        assert_eq!(h.stats().segments_written, 3);
        if on_full == OnFull::DeleteOldest {
            // The open extent was sealed, so a later run may delete it.
            assert!(
                h.reader()
                    .extents()
                    .iter()
                    .all(crate::index::ExtentInfo::sealed)
            );
        }
        // Space is back: recording resumes.
        disk.set_capacity(u64::MAX / 2);
        assert!(!m.run_janitor().pressure);
        assert_eq!(h.state(), ArchiveState::Recording);
        record(&h, &clock, T0 + 60_000, 1, 20);
        assert_eq!(h.stats().segments_written, 4);
        let last = *h
            .reader()
            .segments(T0, T0 + 100_000)
            .expect("s")
            .last()
            .expect("last");
        assert!(last.gap_before);
    }
}

#[test]
fn paused_and_disabled() {
    let (tmp, clock, disk) = setup("m-pause");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    record(&h, &clock, T0, 2, 0);
    m.set_paused("a", true).expect("pause");
    assert_eq!(h.state(), ArchiveState::Paused);
    record(&h, &clock, T0 + 12_000, 2, 10);
    m.set_paused("a", false).expect("resume");
    m.set_enabled("a", false).expect("disable");
    assert_eq!(h.state(), ArchiveState::Disabled);
    record(&h, &clock, T0 + 24_000, 2, 20);
    m.set_enabled("a", true).expect("enable");
    record(&h, &clock, T0 + 36_000, 1, 30);
    let st = h.stats();
    assert_eq!((st.segments_written, st.dropped_segments), (3, 0));
    let metas = h.reader().segments(T0, T0 + 100_000).expect("s");
    assert_eq!(metas.len(), 3);
    assert!(metas[2].gap_before);
    // Pausing sealed the extent; recording resumed in a new one.
    assert_eq!(h.reader().extents().len(), 2);
}

#[test]
fn recorder_restart_starts_a_new_extent() {
    let (tmp, clock, disk) = setup("m-restart");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    assert!(matches!(
        m.open_archive("a", RetentionConfig::default()),
        Err(DvrError::AlreadyRecording(_))
    ));
    record(&h, &clock, T0, 3, 0);
    drop(h);
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("reopen");
    // 18 s recorded, back 60 s after the end.
    record(&h, &clock, T0 + 78_000, 2, 10);
    let r = h.reader();
    let ext = r.extents();
    assert_eq!(ext.len(), 2);
    assert!(ext[0].sealed());
    let metas = r.segments(T0, T0 + 200_000).expect("s");
    let seqs: Vec<u64> = metas.iter().map(|m| m.sequence).collect();
    assert_eq!(seqs, vec![0, 1, 2, 63, 64]);
    assert!(metas[3].discontinuity && metas[3].gap_before);
    assert!(!metas[4].discontinuity);
    assert_eq!(
        r.ranges().expect("ranges"),
        vec![
            TimeRange {
                start_ms: T0,
                end_ms: T0 + 18_000
            },
            TimeRange {
                start_ms: T0 + 78_000,
                end_ms: T0 + 90_000
            }
        ]
    );
}

#[test]
fn names_are_validated() {
    let (tmp, clock, disk) = setup("m-names");
    let m = manager(&tmp, &clock, &disk, |_| {});
    for bad in [
        "",
        ".",
        "..",
        ".hidden",
        "a/b",
        "a b",
        "ä",
        &"x".repeat(129),
    ] {
        assert!(
            matches!(
                m.open_archive(bad, RetentionConfig::default()),
                Err(DvrError::InvalidName(_))
            ),
            "{bad:?}"
        );
    }
    assert!(
        m.open_archive("news-1_HD.v2", RetentionConfig::default())
            .is_ok()
    );
}

#[test]
fn rename_while_recording_and_remove() {
    let (tmp, clock, disk) = setup("m-rename");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    let _other = m
        .open_archive("c", RetentionConfig::default())
        .expect("open");
    record(&h, &clock, T0, 2, 0);
    assert!(matches!(
        m.rename_archive("a", "c"),
        Err(DvrError::AlreadyExists(_))
    ));
    assert!(matches!(
        m.rename_archive("x", "y"),
        Err(DvrError::NotFound(_))
    ));
    m.rename_archive("a", "b").expect("rename");
    record(&h, &clock, T0 + 12_000, 2, 10);
    assert!(m.reader("a").is_none());
    let r = m.reader("b").expect("reader");
    assert_eq!(r.segments(T0, T0 + 100_000).expect("s").len(), 4);
    assert_eq!(r.extents().len(), 2);
    assert!(!m.root().join("a").exists());
    assert!(m.root().join("b").join("stream.json").exists());
    assert_eq!(h.name(), "b");

    m.remove_archive("b").expect("remove");
    assert!(!m.root().join("b").exists());
    assert_eq!(h.push(segment(100, 1, 6000), T0), PushOutcome::Ignored);
    assert!(m.reader("b").is_none());
    assert!(matches!(m.remove_archive("b"), Err(DvrError::NotFound(_))));
}

#[test]
fn readers_survive_concurrent_deletion() {
    let (tmp, clock, disk) = setup("m-delete");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    let segs = record(&h, &clock, T0, 200, 0); // 1200 s: one sealed extent + one open
    let r = h.reader();
    assert_eq!(r.extents().len(), 2);
    let metas = r.segments(T0, T0 + 1_200_000).expect("s");
    assert_eq!(metas.len(), 200);

    // A reader that already has the first extent open keeps reading after the delete.
    let mut rr = r.range_reader(T0, T0 + 12_000, 1 << 20).expect("rr");
    let first = rr.next().expect("some").expect("chunk");
    assert_eq!(first.to_vec(), bytes(&segs[0]));
    let (n, _) = m.delete_before("a", T0 + 600_000).expect("delete");
    assert_eq!(n, 1);
    let second = rr.next().expect("some").expect("chunk");
    assert_eq!(second.to_vec(), bytes(&segs[1]));

    // Metas taken before the delete: reading a removed segment is a gap, not an error.
    assert_eq!(r.read(&metas[0]).expect("read"), None);
    assert!(r.read(&metas[150]).expect("read").is_some());
    // A range reader over the whole old list skips the removed extent.
    let total: usize = r
        .range_reader(T0, T0 + 1_200_000, 1 << 20)
        .expect("rr")
        .map(|c| c.expect("chunk").len())
        .sum();
    let expect: usize = segs[100..].iter().map(|s| s.len).sum();
    assert_eq!(total, expect);
    // The removed time shows as a gap at the start of what is left.
    let now: Vec<SegmentMeta> = r.segments(T0, T0 + 1_200_000).expect("s");
    assert_eq!(now.len(), 100);
    assert_eq!(now[0].sequence, 100);
    assert_eq!(r.ranges().expect("ranges")[0].start_ms, T0 + 600_000);
}

#[test]
fn time_holes_split_ranges() {
    let (tmp, clock, disk) = setup("m-holes");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    record(&h, &clock, T0, 3, 0);
    record(&h, &clock, T0 + 60_000, 3, 10);
    let r = h.reader();
    let metas = r.segments(T0, T0 + 100_000).expect("s");
    let gaps: Vec<bool> = metas.iter().map(|m| m.gap_before).collect();
    assert_eq!(gaps, vec![false, false, false, true, false, false]);
    assert_eq!(r.ranges().expect("ranges").len(), 2);
    // One extent, with the gap summarised for the extent table.
    assert_eq!(r.extents().len(), 1);
    assert!(r.extents()[0].has_gaps());
}

#[test]
fn async_reads_and_stream() {
    let (tmp, clock, disk) = setup("m-async");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    let segs = record(&h, &clock, T0, 5, 0);
    let r = h.reader();
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let metas = r.segments_async(T0, T0 + 30_000).await.expect("segments");
        assert_eq!(metas.len(), 5);
        let d = r
            .read_async(metas[2])
            .await
            .expect("read")
            .expect("present");
        assert_eq!(d.to_vec(), bytes(&segs[2]));
        assert!(r.segment_at_async(T0 + 6000).await.expect("at").is_some());
        assert_eq!(r.ranges_async().await.expect("ranges").len(), 1);
        let mut rx = r.stream(T0, T0 + 30_000, 777);
        let mut got = Vec::new();
        while let Some(c) = rx.recv().await {
            got.extend_from_slice(&c.expect("chunk"));
        }
        let expect: Vec<u8> = segs.iter().flat_map(bytes).collect();
        assert_eq!(got, expect);
    });
}

#[test]
fn shutdown_seals_and_a_new_manager_finds_the_archives() {
    let (tmp, clock, disk) = setup("m-scan");
    let segs = {
        let m = manager(&tmp, &clock, &disk, |_| {});
        let h = m
            .open_archive("x", RetentionConfig::default())
            .expect("open");
        let segs = record(&h, &clock, T0, 4, 0);
        // Shutdown with the recorder still attached.
        std::mem::forget(h);
        m.shutdown();
        segs
    };
    clock.set(T0 + 3_600_000);
    let m = manager(&tmp, &clock, &disk, |_| {});
    assert_eq!(m.scan().expect("scan"), vec!["x".to_owned()]);
    let r = m.reader("x").expect("reader");
    let ext = r.extents();
    assert_eq!(ext.len(), 1);
    assert!(ext[0].sealed());
    let metas = r.segments(T0, T0 + 30_000).expect("s");
    assert_eq!(metas.len(), 4);
    assert_eq!(
        r.read(&metas[3]).expect("read").expect("present").to_vec(),
        bytes(&segs[3])
    );
    // A prefix is a whole-packet part of the segment from its start.
    let whole = r.read(&metas[3]).expect("read").expect("present");
    let head = r
        .read_prefix(&metas[3], 188 * 3 + 50)
        .expect("prefix")
        .expect("present");
    assert_eq!(head.len(), 188 * 3);
    assert_eq!(&whole[..head.len()], &head[..]);
    assert_eq!(
        r.read_prefix(&metas[3], usize::MAX).expect("prefix"),
        Some(whole)
    );
    let st = m.stats("x").expect("stats");
    assert_eq!(st.state, ArchiveState::Recording);
    assert!(!st.recorder_attached);
    assert_eq!(m.all_stats().len(), 1);
}

#[test]
fn maintenance_syncs_the_active_extent() {
    let (tmp, clock, disk) = setup("m-tick");
    let m = manager(&tmp, &clock, &disk, |_| {});
    let h = m
        .open_archive("a", RetentionConfig::default())
        .expect("open");
    // The writer opens at T0; the first segment is written at T0 (no sync yet).
    h.push(segment(1000, 1, 6000), T0);
    let a = m.archive("a");
    let synced = || {
        lock(&a.slot)
            .writer
            .as_ref()
            .and_then(|w| w.active_extent().map(crate::ExtentWriter::is_synced))
    };
    wait_for("the write", || synced().is_some());
    assert_eq!(synced(), Some(false));
    clock.set(T0 + 2500);
    m.run_maintenance();
    wait_for("the sync", || synced() == Some(true));
}

#[test]
fn discontinuities_before_matches_the_segment_flags_across_extents() {
    let (tmp, clock, disk) = setup("m-disc");
    let m = manager(&tmp, &clock, &disk, |c| {
        c.writer.roll.max_duration_ms = 60_000;
    });
    let h = m
        .open_archive("news", RetentionConfig::default())
        .expect("open");
    // 30 segments, a time hole, 30 more, a flagged discontinuity, 20 more.
    record(&h, &clock, T0, 30, 0);
    let t1 = T0 + 30 * 6000 + 60_000;
    record(&h, &clock, t1, 30, 100);
    let t2 = t1 + 30 * 6000;
    clock.set(t2);
    let mut s = segment(2000, 7, 6000);
    s.discontinuity = true;
    assert_eq!(h.push(s, t2), PushOutcome::Queued);
    h.flush().expect("flush");
    record(&h, &clock, t2 + 6000, 20, 200);
    let r = m.reader("news").expect("reader");
    assert!(r.extents().len() > 3, "the roll rule made several extents");

    let all = r.segments(T0, t2 + 200_000).expect("segments");
    let expected = |at: i64| {
        all.iter()
            .filter(|m| m.start_ms < at && (m.discontinuity || m.gap_before))
            .count() as u64
    };
    for _ in 0..2 {
        // The second round uses the cached counts of the sealed extents.
        for m in &all {
            assert_eq!(
                r.discontinuities_before(m.start_ms).expect("count"),
                expected(m.start_ms),
                "before {}",
                m.start_ms
            );
        }
    }
    assert_eq!(expected(t2 + 200_000), 2);
}

/// A shutdown that lands between an I/O thread's check of the shutdown flag and its wait still
/// stops the thread. It used to miss the wake-up: the thread slept forever and the join in
/// `shutdown` (and so every drop of a manager) hung with it.
#[test]
fn a_shutdown_while_an_io_thread_goes_to_sleep_does_not_hang() {
    let (tmp, clock, disk) = setup("m-park");
    let mut cfg = DvrConfig::new(tmp.path().join("dvr"));
    cfg.background = false;
    cfg.io_threads = 1;
    let (parked_tx, parked_rx) = std::sync::mpsc::sync_channel(1);
    let first = AtomicBool::new(true);
    // The first time the thread is about to park, it lingers in the window between the check
    // and the wait long enough for the whole shutdown to happen there.
    let hook = move || {
        if first.swap(false, Ordering::SeqCst) {
            let _ = parked_tx.try_send(());
            std::thread::sleep(Duration::from_millis(300));
        }
    };
    let c: Arc<dyn Clock> = clock;
    let d: Arc<dyn FreeSpace> = disk;
    let m = DvrManager::with_park_hook(cfg, c, d, Arc::new(hook)).expect("manager");
    parked_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the I/O thread parks");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        m.shutdown();
        let _ = done_tx.send(());
    });
    assert!(
        done_rx.recv_timeout(Duration::from_secs(10)).is_ok(),
        "shutdown hung: the I/O thread missed the wake-up"
    );
}

#[test]
fn every_sealed_extent_is_announced_with_the_checksum_of_its_file() {
    use sha2::{Digest, Sha256};

    let (tmp, clock, disk) = setup("m-sealed");
    let m = manager(&tmp, &clock, &disk, |c| {
        c.writer.roll.max_duration_ms = 60_000;
    });
    let mut rx = m.sealed().subscribe(64);
    let h = m
        .open_archive("news", RetentionConfig::default())
        .expect("open");
    // 30 segments of 6 s: three extents of at most a minute; the last one stays open.
    record(&h, &clock, T0, 30, 0);
    let sealed = m
        .reader("news")
        .expect("reader")
        .extents()
        .iter()
        .filter(|e| e.sealed())
        .count();
    assert!(sealed >= 2, "the roll rule sealed extents: {sealed}");
    let mut got = Vec::new();
    while let Ok(e) = rx.try_recv() {
        got.push(e);
    }
    assert_eq!(got.len(), sealed, "one notification per sealed extent");
    for e in &got {
        assert_eq!(e.archive, "news");
        assert!(
            e.path.starts_with("news/") && e.path.ends_with(".ts"),
            "{}",
            e.path
        );
        assert!(e.to_ms > e.from_ms);
        let data = std::fs::read(tmp.path().join("dvr").join(&e.path)).expect("data file");
        assert_eq!(data.len() as u64, e.bytes);
        let digest: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(e.sha256, digest, "the checksum matches the file");
    }
    // Closing the archive seals the last extent too.
    drop(h);
    let t = Instant::now();
    while rx.try_recv().is_err() {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "timed out waiting for the last notification"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(m.sealed().dropped(), 0);
}

#[test]
fn a_full_channel_drops_notifications_without_blocking_the_writer() {
    let (tmp, clock, disk) = setup("m-sealed-full");
    let m = manager(&tmp, &clock, &disk, |c| {
        c.writer.roll.max_duration_ms = 60_000;
    });
    let _rx = m.sealed().subscribe(1);
    let h = m
        .open_archive("news", RetentionConfig::default())
        .expect("open");
    record(&h, &clock, T0, 60, 0);
    assert!(
        m.sealed().dropped() >= 1,
        "the notifications beyond the channel are counted"
    );
    // Recording went on regardless.
    let r = m.reader("news").expect("reader");
    assert_eq!(r.segments(T0, T0 + 400_000).expect("segments").len(), 60);
}
