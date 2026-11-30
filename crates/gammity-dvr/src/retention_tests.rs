use std::sync::Arc;

use super::*;
use crate::extent::SKIP_SYNC;
use crate::index::ExtentInfo;
use crate::testing::{FakeDisk, TempDir, du, load_shared, segment};
use crate::writer::{ArchiveWriter, WriterConfig};

const T0: i64 = 1_796_000_000_000;
const MIN: i64 = 60_000;
const SEG: usize = 1000;

/// Writes `minutes` one-minute segments starting at `start_ms` (extents roll every 10 min) and
/// leaves the last extent open. Returns the writer.
fn fill(shared: &Arc<ArchiveShared>, start_ms: i64, minutes: i64) -> ArchiveWriter {
    SKIP_SYNC.with(|s| s.set(true));
    let mut w =
        ArchiveWriter::open(Arc::clone(shared), WriterConfig::default(), start_ms).expect("open");
    for i in 0..minutes {
        let t = start_ms + i * MIN;
        w.write(&segment(SEG, i as u64, 60_000), t, t)
            .expect("write");
    }
    w
}

fn extents(a: &ArchiveShared) -> Vec<ExtentInfo> {
    read(&a.index).all().copied().collect()
}

fn global(min_free: u64, max: Option<u64>, on_full: OnFull) -> GlobalRetention {
    GlobalRetention {
        min_free_bytes: min_free,
        max_size_bytes: max,
        on_full,
    }
}

#[test]
fn time_retention_deletes_whole_old_extents() {
    let tmp = TempDir::new("ret-time");
    let a = load_shared(&tmp.path().join("a"), "a");
    *write(&a.retention) = RetentionConfig {
        retention_ms: Some(60 * MIN),
        max_size_bytes: None,
    };
    let _w = fill(&a, T0, 180); // 3 hours: 17 sealed extents + 1 open
    assert_eq!(extents(&a).len(), 18);
    let now = T0 + 180 * MIN;
    let disk = FakeDisk::new(u64::MAX / 2);
    let report = run_janitor(
        &[Arc::clone(&a)],
        now,
        &global(0, None, OnFull::DeleteOldest),
        disk.as_ref(),
        tmp.path(),
    );
    let left = extents(&a);
    // Extents ending at or before now - 1 h are gone; the one spanning the cut-off stays.
    assert!(left.iter().all(|e| e.end_ms > now - 60 * MIN));
    assert!(left[0].start_ms <= now - 60 * MIN);
    assert_eq!(report.deleted, 18 - left.len());
    assert!(!report.pressure);
    // Their files are gone too.
    assert_eq!(
        du(&tmp.path().join("a")).expect("du"),
        left.iter().map(ExtentInfo::disk_bytes).sum::<u64>() + du_stream_file(&tmp)
    );
}

fn du_stream_file(tmp: &TempDir) -> u64 {
    std::fs::metadata(tmp.path().join("a").join("stream.json")).map_or(0, |m| m.len())
}

#[test]
fn size_retention_keeps_the_newest() {
    let tmp = TempDir::new("ret-size");
    let a = load_shared(&tmp.path().join("a"), "a");
    let _w = fill(&a, T0, 60); // 5 sealed + 1 open, ~10 KB each
    let one = extents(&a)[0].disk_bytes();
    *write(&a.retention) = RetentionConfig {
        retention_ms: None,
        max_size_bytes: Some(3 * one + one / 2),
    };
    let (n, _) = trim_archive(&a, T0 + 60 * MIN);
    let left = extents(&a);
    assert_eq!(n, 3);
    assert_eq!(left.len(), 3);
    assert!(read(&a.index).total_bytes() <= 3 * one + one / 2);
    // The open extent is never deleted, even when it alone is over the limit.
    *write(&a.retention) = RetentionConfig {
        retention_ms: None,
        max_size_bytes: Some(1),
    };
    trim_archive(&a, T0 + 60 * MIN);
    let left = extents(&a);
    assert_eq!(left.len(), 1);
    assert!(!left[0].sealed());
}

#[test]
fn global_pressure_deletes_the_globally_oldest_first() {
    let tmp = TempDir::new("ret-global");
    let a = load_shared(&tmp.path().join("a"), "a");
    let b = load_shared(&tmp.path().join("b"), "b");
    let _wa = fill(&a, T0, 60);
    let _wb = fill(&b, T0 + 25 * MIN, 60);
    let used = du(tmp.path()).expect("du");
    let one = extents(&a)[0].disk_bytes();
    // Need room for three more extents' worth of data.
    let disk = FakeDisk::new(used + one / 2);
    let report = run_janitor(
        &[Arc::clone(&a), Arc::clone(&b)],
        T0 + 90 * MIN,
        &global(3 * one, None, OnFull::DeleteOldest),
        disk.as_ref(),
        tmp.path(),
    );
    assert!(!report.pressure);
    assert_eq!(report.deleted, 3);
    // a's extents start at T0, T0+10, T0+20, T0+30...; b's at T0+25, T0+35...:
    // the oldest three are a@0, a@10, a@20.
    assert_eq!(extents(&a)[0].start_ms, T0 + 30 * MIN);
    assert_eq!(extents(&b)[0].start_ms, T0 + 25 * MIN);
    assert!(report.free_bytes.expect("free") >= 3 * one);
}

#[test]
fn global_size_limit() {
    let tmp = TempDir::new("ret-global-size");
    let a = load_shared(&tmp.path().join("a"), "a");
    let b = load_shared(&tmp.path().join("b"), "b");
    let _wa = fill(&a, T0, 60);
    let _wb = fill(&b, T0 + 5 * MIN, 60);
    let one = extents(&a)[0].disk_bytes();
    let limit = 8 * one;
    let disk = FakeDisk::new(u64::MAX / 2);
    let report = run_janitor(
        &[Arc::clone(&a), Arc::clone(&b)],
        T0,
        &global(0, Some(limit), OnFull::DeleteOldest),
        disk.as_ref(),
        tmp.path(),
    );
    assert!(!report.pressure);
    assert!(report.total_bytes <= limit);
    // Alternating oldest-first: a and b lose the same number of extents (±1).
    let (na, nb) = (extents(&a).len() as i64, extents(&b).len() as i64);
    assert!((na - nb).abs() <= 1, "{na} {nb}");
}

#[test]
fn pressure_with_nothing_left_to_delete() {
    let tmp = TempDir::new("ret-full");
    let a = load_shared(&tmp.path().join("a"), "a");
    let _w = fill(&a, T0, 25);
    let disk = FakeDisk::new(u64::MAX / 2);
    disk.set_capacity(du(tmp.path()).expect("du") + 10);
    let report = run_janitor(
        &[Arc::clone(&a)],
        T0,
        &global(1 << 20, None, OnFull::DeleteOldest),
        disk.as_ref(),
        tmp.path(),
    );
    assert!(report.pressure);
    // Everything sealed is gone, the open extent stays.
    let left = extents(&a);
    assert_eq!(left.len(), 1);
    assert!(!left[0].sealed());
}

#[test]
fn pause_mode_never_deletes_inside_the_retention() {
    let tmp = TempDir::new("ret-pause");
    let a = load_shared(&tmp.path().join("a"), "a");
    let b = load_shared(&tmp.path().join("b"), "b");
    *write(&a.retention) = RetentionConfig {
        retention_ms: Some(24 * 60 * MIN),
        max_size_bytes: None,
    };
    let _wa = fill(&a, T0, 60);
    let _wb = fill(&b, T0, 60); // b: no retention at all
    let before = (extents(&a).len(), extents(&b).len());
    let disk = FakeDisk::new(u64::MAX / 2);
    disk.set_capacity(du(tmp.path()).expect("du"));
    let report = run_janitor(
        &[Arc::clone(&a), Arc::clone(&b)],
        T0 + 60 * MIN,
        &global(1 << 20, None, OnFull::Pause),
        disk.as_ref(),
        tmp.path(),
    );
    assert!(report.pressure);
    assert_eq!(report.deleted, 0);
    assert_eq!((extents(&a).len(), extents(&b).len()), before);

    // The same situation with delete_oldest trims both archives.
    let report = run_janitor(
        &[Arc::clone(&a), Arc::clone(&b)],
        T0 + 60 * MIN,
        &global(1 << 20, None, OnFull::DeleteOldest),
        disk.as_ref(),
        tmp.path(),
    );
    assert!(report.deleted > 0);
}

#[test]
fn delete_before_and_vanished_files() {
    let tmp = TempDir::new("ret-before");
    let a = load_shared(&tmp.path().join("a"), "a");
    let _w = fill(&a, T0, 35);
    let (n, bytes) = delete_before(&a, T0 + 20 * MIN);
    assert_eq!(n, 2);
    assert!(bytes > 0);
    assert_eq!(extents(&a)[0].start_ms, T0 + 20 * MIN);
    // An extent whose files vanished behind our back is removed from the table quietly.
    let e = extents(&a)[0];
    let p = crate::extent::extent_paths(&tmp.path().join("a"), e.name_secs);
    std::fs::remove_file(&p.ts).expect("rm");
    std::fs::remove_file(&p.idx).expect("rm");
    assert!(delete_extent(&a, e.name_secs).is_ok());
    assert_eq!(delete_extent(&a, e.name_secs).expect("again"), 0);
}
