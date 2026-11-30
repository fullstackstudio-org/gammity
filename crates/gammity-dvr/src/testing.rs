//! Test helpers: temporary directories, a fake clock, fake free-space providers and synthetic
//! segments.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};

use bytes::Bytes;

use crate::Clock;
use crate::index::{ArchiveIndex, ArchiveShared, SegmentData};
use crate::recover::recover_archive;
use crate::retention::{FreeSpace, RetentionConfig};

/// A temporary directory, removed on drop.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    /// Creates a fresh directory named after `tag`.
    #[must_use]
    pub fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let p = std::env::temp_dir().join(format!(
            "gammity-dvr-{tag}-{}-{n}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }

    /// A directory at an explicit location (removed on drop).
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create dir");
        Self(path)
    }

    /// The path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A clock the test moves by hand.
#[derive(Debug)]
pub struct FakeClock(AtomicI64);

impl FakeClock {
    /// A clock at `ms`.
    #[must_use]
    pub fn new(ms: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(ms)))
    }

    /// Sets the time.
    pub fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    /// Moves the time forward (or back) by `ms`.
    pub fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// A disk of a given capacity: free space = capacity - bytes of all files under the path
/// (plus `other_bytes`, data that is not ours).
#[derive(Debug)]
pub struct FakeDisk {
    capacity: AtomicU64,
    other: AtomicU64,
}

impl FakeDisk {
    /// A disk of `capacity` bytes.
    #[must_use]
    pub fn new(capacity: u64) -> Arc<Self> {
        Arc::new(Self {
            capacity: AtomicU64::new(capacity),
            other: AtomicU64::new(0),
        })
    }

    /// Sets the bytes used by others.
    pub fn set_other_bytes(&self, b: u64) {
        self.other.store(b, Ordering::SeqCst);
    }

    /// Sets the capacity.
    pub fn set_capacity(&self, b: u64) {
        self.capacity.store(b, Ordering::SeqCst);
    }
}

impl FreeSpace for FakeDisk {
    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        let used = du(path)? + self.other.load(Ordering::SeqCst);
        Ok(self.capacity.load(Ordering::SeqCst).saturating_sub(used))
    }
}

/// Total size of the files under `path`.
pub fn du(path: &Path) -> io::Result<u64> {
    let mut total = 0;
    let rd = match fs::read_dir(path) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    for e in rd {
        let e = e?;
        let ft = e.file_type()?;
        if ft.is_dir() {
            total += du(&e.path())?;
        } else if ft.is_file() {
            total += e.metadata()?.len();
        }
    }
    Ok(total)
}

/// Deterministic test bytes.
#[must_use]
pub fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// A synthetic segment of `len` bytes (in parts of up to 7 TS packets) lasting `duration_ms`.
#[must_use]
pub fn segment(len: usize, seed: u64, duration_ms: u64) -> SegmentData {
    let data = Bytes::from(pattern(len, seed));
    let parts = (0..len)
        .step_by(1316)
        .map(|o| data.slice(o..(o + 1316).min(len)))
        .collect();
    let mut s = SegmentData::new(parts, duration_ms * 90);
    s.keyframe = true;
    s.start_pts = Some(seed * 90);
    s
}

/// Loads (and recovers) an archive directory into shared state, as the manager does. Used by
/// the crate's own tests only (unused when another crate enables `test-util`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn load_shared(dir: &Path, name: &str) -> Arc<ArchiveShared> {
    fs::create_dir_all(dir).expect("dir");
    let report = recover_archive(dir).expect("recover");
    Arc::new(ArchiveShared::new(
        name,
        dir.to_path_buf(),
        ArchiveIndex::from_sealed(report.extents),
        RetentionConfig::default(),
        8,
    ))
}
