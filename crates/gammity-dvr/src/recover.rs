//! Crash recovery of an archive at start (AD-17).
//!
//! - The newest extent is scanned completely: trailing records with a bad CRC, records that
//!   break the sequence of offsets or point past the end of the data file are dropped, both
//!   files are truncated to the last good record, and the extent is sealed. The writer always
//!   starts a new extent afterwards.
//! - Older extents are trusted: only the header, the first record and the seal record are
//!   checked (and the data length against the seal). An older extent without a valid seal is
//!   repaired like the newest one.
//! - An extent without a single good record (or with a broken header) is removed: its data
//!   cannot be located without an index.
//! - Extents written by a newer format version are left alone and skipped.
//!
//! Recovery does blocking I/O: run it off the async runtime.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::extent::{drop_files, extent_paths, sync_file, write_sum};
use crate::format::{
    FormatError, HEADER_LEN, Header, MAX_INDEX_LEN, RECORD_LEN, Record, parse_day, parse_hms,
};
use crate::index::{ExtentInfo, scan_records};

/// What recovery of an archive did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    /// The extents of the archive, oldest first, all sealed.
    pub extents: Vec<ExtentInfo>,
    /// Index records dropped (torn, corrupt or pointing outside the data file).
    pub dropped_records: usize,
    /// Data bytes cut off (written without a record).
    pub dropped_bytes: u64,
    /// Extents sealed by recovery.
    pub sealed: usize,
    /// Extents removed (no usable record).
    pub removed: usize,
    /// Extents skipped (unsupported format version).
    pub skipped: usize,
}

/// Recovers all extents of the archive in `dir` (see the module docs).
pub fn recover_archive(dir: &Path) -> io::Result<RecoveryReport> {
    let names = list_extents(dir)?;
    let mut report = RecoveryReport::default();
    let newest = names.last().copied();
    for name in names {
        let quick = if Some(name) == newest {
            Quick::Repair
        } else {
            quick_check(dir, name)?
        };
        let info = match quick {
            Quick::Ok(info) => Some(info),
            Quick::Foreign => {
                report.skipped += 1;
                continue;
            }
            Quick::Repair => match repair_extent(dir, name) {
                Ok(r) => {
                    report.dropped_records += r.dropped_records;
                    report.dropped_bytes += r.dropped_bytes;
                    report.sealed += usize::from(r.sealed_now);
                    report.removed += usize::from(r.info.is_none());
                    r.info
                }
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                    report.skipped += 1;
                    continue;
                }
                Err(e) => return Err(e),
            },
        };
        if let Some(i) = info {
            report.extents.push(i);
        }
    }
    remove_empty_day_dirs(dir);
    if report.dropped_records > 0 || report.dropped_bytes > 0 || report.removed > 0 {
        info!(
            dir = %dir.display(),
            dropped_records = report.dropped_records,
            dropped_bytes = report.dropped_bytes,
            sealed = report.sealed,
            removed = report.removed,
            "DVR archive recovered"
        );
    }
    Ok(report)
}

/// Repairs and seals one extent (see the module docs). `None` when it had no usable record and
/// was removed.
pub fn recover_extent(dir: &Path, name_secs: i64) -> io::Result<Option<ExtentInfo>> {
    repair_extent(dir, name_secs).map(|r| r.info)
}

/// Extent names (Unix seconds) found in an archive directory, oldest first. Leftover temporary
/// files and orphaned checksum files are removed on the way.
pub(crate) fn list_extents(dir: &Path) -> io::Result<Vec<i64>> {
    let mut names = BTreeSet::new();
    let mut orphan_sums = Vec::new();
    for day in fs::read_dir(dir)? {
        let day = day?;
        let Some(days) = day.file_name().to_str().and_then(parse_day) else {
            continue;
        };
        if !day.file_type()?.is_dir() {
            continue;
        }
        for f in fs::read_dir(day.path())? {
            let f = f?;
            let file_name = f.file_name();
            let Some(fname) = file_name.to_str() else {
                continue;
            };
            if fname.ends_with(".tmp") {
                let _ = fs::remove_file(f.path());
                continue;
            }
            let Some((stem, ext)) = fname.split_once('.') else {
                continue;
            };
            let Some(secs) = parse_hms(stem) else {
                continue;
            };
            let name = days * 86_400 + secs;
            match ext {
                "ts" | "idx" => {
                    names.insert(name);
                }
                "sum" => orphan_sums.push(name),
                _ => {}
            }
        }
    }
    for name in orphan_sums {
        if !names.contains(&name) {
            let _ = fs::remove_file(extent_paths(dir, name).sum);
        }
    }
    Ok(names.into_iter().collect())
}

enum Quick {
    Ok(ExtentInfo),
    Repair,
    Foreign,
}

/// Cheap check of an older extent: header, first record, seal record, data length.
fn quick_check(dir: &Path, name: i64) -> io::Result<Quick> {
    let paths = extent_paths(dir, name);
    let idx = match File::open(&paths.idx) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Quick::Repair),
        Err(e) => return Err(e),
    };
    let idx_len = idx.metadata()?.len();
    let min = (HEADER_LEN + 2 * RECORD_LEN) as u64;
    if idx_len < min
        || idx_len > MAX_INDEX_LEN
        || !(idx_len - HEADER_LEN as u64).is_multiple_of(RECORD_LEN as u64)
    {
        return Ok(Quick::Repair);
    }
    let mut head = [0u8; HEADER_LEN + RECORD_LEN];
    idx.read_exact_at(&mut head, 0)?;
    let header = match Header::decode(&head) {
        Ok(h) => h,
        Err(FormatError::UnsupportedVersion(v)) => {
            warn!(path = %paths.idx.display(), version = v, "DVR extent of an unsupported format version skipped");
            return Ok(Quick::Foreign);
        }
        Err(_) => return Ok(Quick::Repair),
    };
    let mut tail = [0u8; RECORD_LEN];
    idx.read_exact_at(&mut tail, idx_len - RECORD_LEN as u64)?;
    let (Ok(first), Ok(seal)) = (Record::decode(&head[HEADER_LEN..]), Record::decode(&tail)) else {
        return Ok(Quick::Repair);
    };
    let count = (idx_len - HEADER_LEN as u64) / RECORD_LEN as u64 - 1;
    let ts_len = match fs::metadata(&paths.ts) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Quick::Repair),
        Err(e) => return Err(e),
    };
    let ok = seal.is_seal()
        && !first.is_seal()
        && first.offset == 0
        && first.len > 0
        && u64::from(seal.len) == count
        && seal.offset == ts_len
        && first.data_end() <= ts_len
        && seal.sequence >= first.sequence
        && seal.start_unix_ms >= first.start_unix_ms;
    if !ok {
        return Ok(Quick::Repair);
    }
    if !paths.sum.exists() {
        write_sum(&paths, &hash_file(&paths.ts, ts_len)?)?;
    }
    Ok(Quick::Ok(ExtentInfo::from_seal(
        name, &header, &first, &seal,
    )))
}

struct Repair {
    info: Option<ExtentInfo>,
    dropped_records: usize,
    dropped_bytes: u64,
    sealed_now: bool,
}

fn repair_extent(dir: &Path, name: i64) -> io::Result<Repair> {
    let paths = extent_paths(dir, name);
    let removed = |dropped_bytes| Repair {
        info: None,
        dropped_records: 0,
        dropped_bytes,
        sealed_now: false,
    };
    let ts_len = match fs::metadata(&paths.ts) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let buf = match File::open(&paths.idx) {
        Ok(f) => {
            let mut b = Vec::new();
            f.take(MAX_INDEX_LEN).read_to_end(&mut b)?;
            b
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            drop_files(&paths);
            return Ok(removed(ts_len));
        }
        Err(e) => return Err(e),
    };
    match Header::decode(&buf) {
        Ok(_) => {}
        Err(FormatError::UnsupportedVersion(v)) => {
            warn!(path = %paths.idx.display(), version = v, "DVR extent of an unsupported format version skipped");
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported format version",
            ));
        }
        Err(e) => {
            warn!(path = %paths.idx.display(), error = %e, "DVR extent with a broken index header removed");
            drop_files(&paths);
            return Ok(removed(ts_len));
        }
    }
    let header = Header::decode(&buf)?;
    let scan = scan_records(&buf[HEADER_LEN..], ts_len);
    let Some(first) = scan.records.first() else {
        drop_files(&paths);
        return Ok(removed(ts_len));
    };
    let mut info = ExtentInfo::new(name, &header, first);
    for r in &scan.records[1..] {
        info.push(r);
    }
    let data_len = scan.data_len();
    let idx_file_len = buf.len() as u64;
    truncate(&paths.ts, ts_len, data_len)?;
    truncate(&paths.idx, idx_file_len, scan.idx_len())?;

    let sealed_now = scan.seal.is_none();
    if sealed_now {
        let seal = Record::seal(
            info.records,
            data_len,
            info.last_seq,
            info.end_ms,
            info.summary_flags(),
        );
        let f = OpenOptions::new().write(true).open(&paths.idx)?;
        f.write_all_at(&seal.encode(), scan.idx_len())?;
        sync_file(&f, false)?;
        write_sum(&paths, &hash_file(&paths.ts, data_len)?)?;
    } else if !paths.sum.exists() || ts_len != data_len {
        write_sum(&paths, &hash_file(&paths.ts, data_len)?)?;
    }
    info.set_sealed();
    Ok(Repair {
        info: Some(info),
        dropped_records: scan.dropped,
        dropped_bytes: ts_len - data_len,
        sealed_now,
    })
}

fn truncate(path: &Path, current: u64, len: u64) -> io::Result<()> {
    if current == len {
        return Ok(());
    }
    let f = OpenOptions::new().write(true).open(path)?;
    f.set_len(len)?;
    sync_file(&f, false)
}

/// SHA-256 of the first `len` bytes of a file.
fn hash_file(path: &Path, len: u64) -> io::Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0u64;
    while pos < len {
        let n = ((len - pos) as usize).min(buf.len());
        f.read_exact_at(&mut buf[..n], pos)?;
        h.update(&buf[..n]);
        pos += n as u64;
    }
    Ok(h.finalize().to_vec())
}

/// Removes empty day directories (best effort).
pub(crate) fn remove_empty_day_dirs(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if e.file_name().to_str().and_then(parse_day).is_some() {
            // Fails (and is ignored) unless the directory is empty.
            let _ = fs::remove_dir(e.path());
        }
    }
}

#[cfg(test)]
#[path = "recover_tests.rs"]
mod tests;
