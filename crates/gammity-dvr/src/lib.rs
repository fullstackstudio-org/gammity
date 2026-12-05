//! DVR archive storage engine (AD-16, AD-17, AD-18).
//!
//! One archive per stream holds the outgoing TS of the stream as **immutable 10-minute
//! extents** of raw TS plus an **append-only index** per extent:
//!
//! ```text
//! <root>/<archive>/stream.json              sequence high-water mark
//! <root>/<archive>/<YYYY-MM-DD>/<HHMMSS>.ts  concatenated segments (each starts with PAT+PMT)
//! <root>/<archive>/<YYYY-MM-DD>/<HHMMSS>.idx 32-byte header + one 64-byte record per segment
//! <root>/<archive>/<YYYY-MM-DD>/<HHMMSS>.sum SHA-256 of the sealed data file
//! ```
//!
//! - [`format`]: the on-disk header and record layout (CRC-protected, little endian).
//! - [`extent`]: [`ExtentWriter`], one extent being written (append, sync, seal).
//! - [`writer`]: [`ArchiveWriter`], the synchronous writer of one archive (roll rule, time
//!   base, sequence counter with its high-water mark in `stream.json`).
//! - [`recover`]: crash recovery at start (truncate to the last good record, seal).
//! - [`index`]: the in-memory extent table and the record cache shared by writer and readers.
//! - [`reader`]: [`ArchiveReader`], recorded ranges, segment lookups and positioned reads.
//! - [`retention`]: the retention janitor (per archive time and size, global size and free
//!   space) and the free-space provider.
//! - [`recorder`]: [`DvrRecorder`], the stream output that feeds an archive (needs the
//!   stream bus, so it is the one module that depends on `gammity-core` and `gammity-segment`).
//! - [`timeshift`]: the paced timeshift feed and the unpaced export feed of an archive over
//!   a bounded channel (HTTP-TS catch-up).
//! - [`manager`]: [`DvrManager`], the I/O thread pool, the bounded queue per archive and the
//!   archive states.
//!
//! Disk I/O never runs on the async runtime: writes run on the manager's own threads, and the
//! blocking reader and admin calls have `*_async` variants that use `spawn_blocking`.
#![forbid(unsafe_code)]

use std::fmt;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

pub mod extent;
pub mod format;
pub mod index;
pub mod manager;
pub mod reader;
pub mod recorder;
pub mod recover;
pub mod remux;
pub mod retention;
pub mod sealed;
pub mod sync;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
pub mod timeshift;
pub mod writer;

#[cfg(test)]
#[path = "bench_tests.rs"]
mod bench;

pub use extent::{ExtentWriter, RollPolicy};
pub use index::{ExtentInfo, SegmentData};
pub use manager::{
    ArchiveHandle, ArchiveState, ArchiveStats, DvrConfig, DvrManager, MirrorArchive, OnFull,
    PushOutcome,
};
pub use reader::{ArchiveReader, RangeReader, SegmentMeta, TimeRange};
pub use recorder::{
    DvrHandle, DvrRecorder, DvrRecorderFactory, RecorderConfig, SystemWall, WallClock,
};
pub use remux::{
    ArchiveRemuxer, Mp4ExportOptions, RemuxFailure, RemuxSettings, TempRefusal, TempReservation,
    plan_periods, reserve_temp, run_mp4_export, sweep_temp,
};
pub use retention::{FreeSpace, RetentionConfig, StatvfsFreeSpace};
pub use sealed::{SealedExtent, SealedHub};
pub use timeshift::{End, FeedOptions, SegmentSource, run_export, run_timeshift};
pub use writer::ArchiveWriter;

/// The output id of the recorder of a stream, reserved in the config (`dvr`).
pub const OUTPUT_ID: &str = "dvr";

/// Errors of the DVR engine.
#[derive(Debug, thiserror::Error)]
pub enum DvrError {
    /// A file system operation failed.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    /// The archive name cannot be used as a directory name.
    #[error("invalid archive name {0:?}")]
    InvalidName(String),
    /// The archive already has a recorder attached.
    #[error("archive {0:?} already has a recorder")]
    AlreadyRecording(String),
    /// No archive with that name.
    #[error("archive {0:?} not found")]
    NotFound(String),
    /// An archive with the target name exists already.
    #[error("archive {0:?} already exists")]
    AlreadyExists(String),
    /// The manager is shutting down.
    #[error("the DVR manager is shutting down")]
    ShuttingDown,
}

/// Source of wall-clock time (UTC milliseconds since the Unix epoch). Tests use a fake.
pub trait Clock: Send + Sync + fmt::Debug + 'static {
    /// The current time in Unix milliseconds.
    fn now_ms(&self) -> i64;
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
            Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
        }
    }
}

/// True for errors that mean the disk (or the quota) is full.
#[must_use]
pub fn is_disk_full(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    ) || e.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error())
}
