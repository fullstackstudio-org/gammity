//! Retention: the janitor that deletes whole extents, oldest first (AD-18).
//!
//! Every run (every 60 s by default):
//!
//! 1. Per archive: extents that ended before `now - retention`, then the oldest extents while
//!    the archive is larger than its `max_size`.
//! 2. Global pressure: while the free space is below `min_free` or all archives together are
//!    larger than the global `max_size`, delete the globally oldest extent. With
//!    [`OnFull::Pause`] nothing younger than the archive's own retention is deleted (an
//!    archive without retention is never trimmed by pressure); the recorders pause instead.
//!
//! The extent being written is never deleted. An extent a reader has open is deleted normally
//! (Linux keeps the inode until the reader closes it).

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use tracing::{info, warn};

use crate::extent::extent_paths;
use crate::index::{ArchiveShared, ExtentInfo, lock, read, write};

/// Free space of the file system holding a path. Tests use a fake.
pub trait FreeSpace: Send + Sync + fmt::Debug + 'static {
    /// Bytes available to unprivileged users.
    fn free_bytes(&self, path: &Path) -> io::Result<u64>;
}

/// [`FreeSpace`] through `statvfs` (the safe `rustix` wrapper).
#[derive(Debug, Clone, Copy, Default)]
pub struct StatvfsFreeSpace;

impl FreeSpace for StatvfsFreeSpace {
    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        let s = rustix::fs::statvfs(path)?;
        Ok(s.f_bavail.saturating_mul(s.f_frsize))
    }
}

/// Retention of one archive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionConfig {
    /// Keep this long (`None`: until global pressure).
    pub retention_ms: Option<i64>,
    /// Keep at most this many bytes (`None`: no limit).
    pub max_size_bytes: Option<u64>,
}

/// What happens when the disk runs full and nothing old enough is left.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OnFull {
    /// Delete the globally oldest extents, even inside the archives' retention.
    #[default]
    DeleteOldest,
    /// Never delete inside an archive's retention: pause the recorders instead.
    Pause,
}

/// Global limits of the janitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalRetention {
    /// Free space to keep on the archive file system.
    pub min_free_bytes: u64,
    /// All archives together at most this large (`None`: no limit).
    pub max_size_bytes: Option<u64>,
    /// Behaviour under pressure.
    pub on_full: OnFull,
}

/// What a janitor run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JanitorReport {
    /// Extents deleted.
    pub deleted: usize,
    /// Bytes freed.
    pub freed_bytes: u64,
    /// Pressure remained after deleting everything allowed.
    pub pressure: bool,
    /// Free space at the end of the run, if known.
    pub free_bytes: Option<u64>,
    /// Total size of all archives at the end of the run.
    pub total_bytes: u64,
}

/// One janitor run over `archives` (see the module docs). Blocking I/O.
pub(crate) fn run_janitor(
    archives: &[Arc<ArchiveShared>],
    now_ms: i64,
    global: &GlobalRetention,
    free: &dyn FreeSpace,
    root: &Path,
) -> JanitorReport {
    let mut report = JanitorReport::default();
    for a in archives {
        let (n, bytes) = trim_archive(a, now_ms);
        report.deleted += n;
        report.freed_bytes += bytes;
    }
    loop {
        let total: u64 = archives.iter().map(|a| read(&a.index).total_bytes()).sum();
        report.total_bytes = total;
        let free_now = match free.free_bytes(root) {
            Ok(f) => Some(f),
            Err(e) => {
                warn!(root = %root.display(), error = %e, "reading the free space of the DVR disk failed");
                None
            }
        };
        report.free_bytes = free_now;
        let over_size = global.max_size_bytes.is_some_and(|m| total > m);
        let low_free = free_now.is_some_and(|f| f < global.min_free_bytes);
        if !over_size && !low_free {
            report.pressure = false;
            break;
        }
        let Some((a, ext)) = oldest_deletable(archives, now_ms, global.on_full) else {
            report.pressure = true;
            break;
        };
        match delete_extent(a, ext.name_secs) {
            Ok(bytes) => {
                report.deleted += 1;
                report.freed_bytes += bytes;
            }
            Err(e) => {
                warn!(archive = %a.name(), extent = ext.name_secs, error = %e, "deleting a DVR extent failed");
            }
        }
    }
    if report.deleted > 0 {
        info!(
            deleted = report.deleted,
            freed_bytes = report.freed_bytes,
            pressure = report.pressure,
            "DVR retention"
        );
    }
    report
}

/// Per-archive retention: time, then size. Returns (extents, bytes) deleted.
pub(crate) fn trim_archive(a: &ArchiveShared, now_ms: i64) -> (usize, u64) {
    let cfg = *read(&a.retention);
    let mut deleted = (0, 0);
    if let Some(ret) = cfg.retention_ms {
        let (n, b) = delete_before(a, now_ms.saturating_sub(ret));
        deleted = (n, b);
    }
    if let Some(max) = cfg.max_size_bytes {
        loop {
            let (total, oldest) = {
                let idx = read(&a.index);
                (idx.total_bytes(), idx.sealed.first().copied())
            };
            let Some(oldest) = oldest else { break };
            if total <= max {
                break;
            }
            match delete_extent(a, oldest.name_secs) {
                Ok(b) => {
                    deleted.0 += 1;
                    deleted.1 += b;
                }
                Err(e) => {
                    warn!(archive = %a.name(), error = %e, "deleting a DVR extent failed");
                    break;
                }
            }
        }
    }
    deleted
}

/// Deletes the closed extents that ended at or before `before_ms`. Returns (extents, bytes).
pub(crate) fn delete_before(a: &ArchiveShared, before_ms: i64) -> (usize, u64) {
    let victims: Vec<i64> = read(&a.index)
        .sealed
        .iter()
        .filter(|e| e.end_ms <= before_ms)
        .map(|e| e.name_secs)
        .collect();
    let mut out = (0, 0);
    for name in victims {
        match delete_extent(a, name) {
            Ok(b) => {
                out.0 += 1;
                out.1 += b;
            }
            Err(e) => {
                warn!(archive = %a.name(), extent = name, error = %e, "deleting a DVR extent failed")
            }
        }
    }
    out
}

fn oldest_deletable(
    archives: &[Arc<ArchiveShared>],
    now_ms: i64,
    on_full: OnFull,
) -> Option<(&Arc<ArchiveShared>, ExtentInfo)> {
    let mut best: Option<(&Arc<ArchiveShared>, ExtentInfo)> = None;
    for a in archives {
        let Some(first) = read(&a.index).sealed.first().copied() else {
            continue;
        };
        if on_full == OnFull::Pause {
            let ret = read(&a.retention).retention_ms;
            let expired = ret.is_some_and(|r| first.end_ms <= now_ms.saturating_sub(r));
            if !expired {
                continue;
            }
        }
        if best
            .as_ref()
            .is_none_or(|(_, b)| first.start_ms < b.start_ms)
        {
            best = Some((a, first));
        }
    }
    best
}

/// Deletes one closed extent: out of the table first (readers then see a gap), then the files.
/// Returns the bytes freed (0 when it was already gone).
pub(crate) fn delete_extent(a: &ArchiveShared, name_secs: i64) -> io::Result<u64> {
    // Holding the directory lock keeps a rename from moving the files away under us.
    let dir = read(&a.dir);
    let (info, newest) = {
        let mut idx = write(&a.index);
        let Some(pos) = idx.sealed.iter().position(|e| e.name_secs == name_secs) else {
            return Ok(0);
        };
        let info = idx.sealed.remove(pos);
        (info, idx.last().map(|e| e.name_secs))
    };
    lock(&a.cache).remove(name_secs);
    lock(&a.digests).remove(&name_secs);
    let paths = extent_paths(&dir, name_secs);
    let mut first_err = None;
    for p in [&paths.ts, &paths.idx, &paths.sum] {
        match fs::remove_file(p) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    // Remove the day directory once empty, unless the writer may still create files in it.
    if newest.is_some_and(|n| n.div_euclid(86_400) > name_secs.div_euclid(86_400)) {
        let _ = fs::remove_dir(&paths.day_dir);
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(info.disk_bytes()),
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
