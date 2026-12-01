//! [`MirrorWriter`]: the disk side of a mirrored archive (AD-53 `mirror`, task 15L.9).
//!
//! A mirror never records; it copies the extents of an upstream archive and keeps them in
//! the same layout, so recovery, retention and the readers treat it exactly like a recorded
//! archive. Two ways in:
//!
//! - **Placement** of a whole sealed extent (or of the missing tail end of one, see
//!   [`MirrorWriter::write_suffix_index`]): the files are downloaded into `.mirror/*.part`
//!   (resumable), verified (header, every record's CRC and offset, the seal, the lengths and
//!   the SHA-256 of the data) and then moved into place in this order: data, checksum
//!   sidecar, index. A crash before the index is in place leaves files without an index,
//!   which recovery removes; after it, a complete extent. Nothing that is already in place
//!   is ever replaced: a name that exists, or a time range that overlaps local data, refuses
//!   the placement.
//! - **The live tail** of the upstream's open extent: records are appended in the
//!   recorder's order through an [`ExtentWriter`] (data, `fdatasync` of the data, then the
//!   record; both files synced every 2 s), so a crash of the mirror leaves the state a crash
//!   of a recorder leaves, and recovery at the next start (unchanged, [`crate::recover`])
//!   cuts it to the last good record and seals it. The tail starts either as the same extent
//!   byte for byte (the upstream's name and header, from its first record) or, when part of
//!   the upstream extent is already here (a restart of the mirror, whose last extent recovery
//!   has sealed), as a *continuation*: a new local extent with the remaining records, named
//!   after the first of them. A sealed local extent is never reopened.
//!
//! All methods do blocking I/O: the worker ([`super::worker`]) calls them on the blocking
//! pool.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::extent::{
    ExtentWriter, RecordInput, create_new_private, create_private_dir, extent_paths, sync_dir,
    sync_file, write_sum,
};
use crate::format::{HEADER_LEN, Header, MAX_INDEX_LEN, RECORD_LEN, Record, flags};
use crate::index::{ActiveExtent, ArchiveShared, ExtentInfo, lock, read, scan_records, write};
use crate::manager::MirrorArchive;
use crate::reader::ArchiveReader;
use crate::recover::recover_extent;
use crate::sync::protocol::hex;

/// The directory of the partial downloads, inside the archive directory (recovery and the
/// readers only look at day directories).
pub const PART_DIR: &str = ".mirror";

/// What a placed extent must be, from the upstream's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    /// The local name of the extent (Unix seconds).
    pub name: i64,
    /// Data length.
    pub data_len: u64,
    /// Segment records.
    pub records: u32,
    /// SHA-256 of the data (hex), when known.
    pub sha256: Option<String>,
}

/// The two part files of one download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartPaths {
    /// The data.
    pub ts: PathBuf,
    /// The index.
    pub idx: PathBuf,
}

/// The part files in `dir` of a download of upstream extent `upstream_name` from data offset
/// `base` (0 for a whole extent).
#[must_use]
pub fn part_paths(dir: &Path, upstream_name: i64, base: u64) -> PartPaths {
    PartPaths {
        ts: dir.join(format!("{upstream_name}-{base}.ts.part")),
        idx: dir.join(format!("{upstream_name}-{base}.idx.part")),
    }
}

/// The live tail being written.
#[derive(Debug)]
struct Tail {
    /// The upstream extent it copies.
    upstream_name: i64,
    /// The local extent is the upstream's byte for byte.
    identical: bool,
    /// Upstream records consumed (copied, or skipped before a continuation).
    consumed: u32,
    /// Upstream data offset of the next record.
    next_offset: u64,
    /// The archive directory the extent was created in (a rename moves it).
    dir: PathBuf,
    w: ExtentWriter,
}

/// The tail state the worker needs between calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailPosition {
    /// The upstream extent being copied.
    pub upstream_name: i64,
    /// The local extent it is copied into.
    pub local_name: i64,
    /// Upstream index offset of the next record.
    pub next_index_offset: u64,
    /// Upstream data offset of the next record.
    pub next_data_offset: u64,
    /// The local extent is the upstream's byte for byte.
    pub identical: bool,
}

/// Writes a mirrored archive; see the module docs.
#[derive(Debug)]
pub struct MirrorWriter {
    archive: MirrorArchive,
    tail: Option<Tail>,
    scratch: Vec<u8>,
    last_sync: Instant,
    sync_interval_ms: u64,
    /// Test hook: stop a placement after this many steps (a simulated crash).
    #[cfg(test)]
    pub(crate) place_stop: Option<usize>,
}

impl MirrorWriter {
    /// The writer of the archive `archive` holds. An extent a previous writer left open (it
    /// was dropped without [`MirrorWriter::close`]) is repaired and sealed first, as recovery
    /// would.
    pub fn new(archive: MirrorArchive) -> io::Result<Self> {
        if !archive.exclusive() {
            return Err(io::Error::other(
                "a mirror needs the archive to itself (open_mirror)",
            ));
        }
        let shared = Arc::clone(archive.shared());
        let leftover = write(&shared.index).active.take();
        if let Some(a) = leftover {
            let sealed = recover_extent(&shared.dir(), a.info.name_secs)?;
            let mut idx = write(&shared.index);
            idx.sealed.retain(|e| e.name_secs != a.info.name_secs);
            if let Some(info) = sealed {
                idx.sealed.push(info);
                idx.sealed.sort_by_key(|e| e.name_secs);
            }
        }
        create_private_dir(&shared.dir().join(PART_DIR))?;
        let interval = archive.writer_config().sync_interval_ms;
        Ok(Self {
            archive,
            tail: None,
            scratch: Vec::new(),
            last_sync: Instant::now(),
            sync_interval_ms: u64::try_from(interval).unwrap_or(2000),
            #[cfg(test)]
            place_stop: None,
        })
    }

    fn shared(&self) -> &Arc<ArchiveShared> {
        self.archive.shared()
    }

    /// A reader of the archive.
    #[must_use]
    pub fn reader(&self) -> ArchiveReader {
        self.archive.reader()
    }

    /// The archive was removed or the manager is shutting down.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.archive.closed()
    }

    /// The directory of the partial downloads.
    #[must_use]
    pub fn part_dir(&self) -> PathBuf {
        self.shared().dir().join(PART_DIR)
    }

    /// The part files of a download of upstream extent `upstream_name` from data offset
    /// `base` (0 for a whole extent).
    #[must_use]
    pub fn part_paths(&self, upstream_name: i64, base: u64) -> PartPaths {
        part_paths(&self.part_dir(), upstream_name, base)
    }

    /// Records a write problem as the archive's last error (or clears it).
    pub fn set_error(&self, error: Option<String>) {
        self.archive.set_error(error);
    }

    // ---- the live tail ---------------------------------------------------------------------

    /// Where the tail stands, if one is being written.
    #[must_use]
    pub fn tail(&self) -> Option<TailPosition> {
        self.tail.as_ref().map(|t| TailPosition {
            upstream_name: t.upstream_name,
            local_name: t.w.name_secs(),
            next_index_offset: HEADER_LEN as u64 + u64::from(t.consumed) * RECORD_LEN as u64,
            next_data_offset: t.next_offset,
            identical: t.identical,
        })
    }

    /// Starts the tail of upstream extent `upstream_name`, whose index header is `header`,
    /// at its record number `first_index` (`first`). From the first record of an extent this
    /// archive does not have yet, the local extent is the upstream's byte for byte; otherwise
    /// it is a continuation named after `first`.
    pub fn begin_tail(
        &mut self,
        upstream_name: i64,
        header: &[u8],
        first_index: u32,
        first: &Record,
    ) -> io::Result<TailPosition> {
        if self.tail.is_some() {
            return Err(io::Error::other("a tail is being written already"));
        }
        let up = Header::decode(header)?;
        // Under the directory lock: a removal or rename waits, and a removed archive is
        // never created again.
        let dir_guard = read(&self.shared().dir);
        self.writable()?;
        if first.is_seal() || first.len == 0 {
            return Err(invalid("the first record of the tail is not a segment"));
        }
        self.check_order(first, None)?;
        let dir = dir_guard.clone();
        let taken = |name: i64| {
            read(&self.shared().index)
                .all()
                .any(|e| e.name_secs == name)
                || extent_paths(&dir, name).idx.exists()
                || extent_paths(&dir, name).ts.exists()
        };
        let identical =
            first_index == 0 && first.offset == 0 && !taken(upstream_name) && up.encode() == header;
        let (name, local_header) = if identical {
            (upstream_name, up)
        } else {
            let mut name = first.start_unix_ms.div_euclid(1000);
            if let Some(last) = read(&self.shared().index).last() {
                name = name.max(last.name_secs + 1);
            }
            while taken(name) {
                name += 1;
            }
            let mut h = Header::new(up.stream_hash, first.start_unix_ms);
            h.flags = up.flags;
            (name, h)
        };
        let mut w = ExtentWriter::create(&dir, name, local_header)?;
        drop(dir_guard);
        w.set_data_first(true);
        if !identical {
            info!(
                archive = %self.archive.name(),
                upstream_extent = upstream_name,
                extent = name,
                from_record = first_index,
                "DVR mirror continues an upstream extent in a new local extent"
            );
        }
        self.tail = Some(Tail {
            upstream_name,
            identical,
            consumed: first_index,
            next_offset: first.offset,
            dir,
            w,
        });
        self.tail()
            .ok_or_else(|| io::Error::other("the tail vanished"))
    }

    /// The record must follow the archive's newest data: a higher sequence and no earlier
    /// start (the recorder only keeps starts increasing, so a segment may begin a few
    /// milliseconds before the previous one ends).
    fn check_order(&self, rec: &Record, prev: Option<&Record>) -> io::Result<()> {
        let (seq, start) = match prev {
            Some(p) => (Some(p.sequence), p.start_unix_ms),
            None => match read(&self.shared().index).last() {
                Some(e) => (Some(e.last_seq), e.start_ms),
                None => (None, i64::MIN),
            },
        };
        if seq.is_some_and(|s| rec.sequence <= s) || rec.start_unix_ms < start {
            return Err(invalid(format!(
                "the upstream record {} does not follow the local archive (sequence or time goes back)",
                rec.sequence
            )));
        }
        Ok(())
    }

    /// Appends the next upstream record of the tail and its data (`parts`, exactly
    /// `rec.len` bytes): data, sync, record. Returns the local record.
    pub fn append(&mut self, rec: &Record, parts: &[Bytes]) -> io::Result<Record> {
        self.check_renamed()?;
        self.writable()?;
        let Some(tail) = self.tail.as_ref() else {
            return Err(io::Error::other("no tail is being written"));
        };
        if rec.is_seal() {
            return Err(invalid("a seal record is not a segment"));
        }
        if rec.offset != tail.next_offset {
            return Err(invalid(format!(
                "the upstream record {} is at offset {}, {} was expected",
                rec.sequence, rec.offset, tail.next_offset
            )));
        }
        let len: usize = parts.iter().map(Bytes::len).sum();
        if len as u64 != u64::from(rec.len) {
            return Err(invalid(format!(
                "{len} bytes of data for a record of {}",
                rec.len
            )));
        }
        let prev = {
            let idx = read(&self.shared().index);
            idx.active
                .as_ref()
                .filter(|a| a.info.name_secs == tail.w.name_secs())
                .and_then(|a| a.records.last().copied())
        };
        self.check_order(rec, prev.as_ref())?;
        let input = RecordInput {
            sequence: rec.sequence,
            start_unix_ms: rec.start_unix_ms,
            start_pts: rec.pts(),
            duration_90k: rec.duration_90k,
            flags: rec.flags,
        };
        let Some(tail) = self.tail.as_mut() else {
            return Err(io::Error::other("no tail is being written"));
        };
        let local = match tail.w.append_segment(parts, input, &mut self.scratch) {
            Ok(r) => r,
            Err(e) => {
                // Cut back to what was committed and seal that; the worker starts over.
                let t = self.tail.take();
                if let Some(t) = t {
                    let name = t.w.name_secs();
                    match t.w.abandon() {
                        Ok(sealed) => finish(self.archive.shared(), name, sealed),
                        Err(e2) => {
                            warn!(archive = %self.archive.name(), error = %e2, "sealing a failed mirror extent failed");
                        }
                    }
                }
                return Err(e);
            }
        };
        if tail.identical && local != *rec {
            // Same name, same header, same offsets: a difference means a bug, not bad data.
            warn!(archive = %self.archive.name(), "the mirrored record differs from the upstream's");
        }
        tail.consumed += 1;
        tail.next_offset = rec.data_end();
        if let Some(info) = tail.w.info() {
            let mut idx = write(&self.archive.shared().index);
            match &mut idx.active {
                Some(a) if a.info.name_secs == info.name_secs => {
                    a.info = info;
                    a.records.push(local);
                }
                _ => {
                    idx.active = Some(ActiveExtent {
                        info,
                        records: vec![local],
                    });
                }
            }
        }
        self.archive.count_written(1);
        self.maybe_sync()?;
        Ok(local)
    }

    /// Skips upstream record `rec` without copying it (it is before the continuation point).
    pub fn skip(&mut self, rec: &Record) -> io::Result<()> {
        let Some(tail) = self.tail.as_mut() else {
            return Err(io::Error::other("no tail is being written"));
        };
        if rec.offset != tail.next_offset || tail.w.records() > 0 {
            return Err(invalid("records can only be skipped before the first copy"));
        }
        tail.consumed += 1;
        tail.next_offset = rec.data_end();
        Ok(())
    }

    /// Syncs the tail if the last sync is older than the sync interval.
    pub fn maybe_sync(&mut self) -> io::Result<()> {
        if self.last_sync.elapsed().as_millis() >= u128::from(self.sync_interval_ms) {
            self.sync_now()?;
        }
        Ok(())
    }

    /// Syncs the tail now.
    pub fn sync_now(&mut self) -> io::Result<()> {
        self.check_renamed()?;
        if let Some(t) = self.tail.as_mut() {
            t.w.sync()?;
        }
        self.last_sync = Instant::now();
        Ok(())
    }

    /// Seals the tail. `upstream_seal` is the upstream's seal record when it sealed the
    /// extent: for a byte-identical copy it must be the seal this copy computes (it is, unless
    /// the upstream cut its extent shorter after a crash; the copy keeps what it has then).
    /// Returns the sealed extent (`None` for a tail without records, which is removed).
    pub fn seal_tail(&mut self, upstream_seal: Option<&Record>) -> io::Result<Option<ExtentInfo>> {
        if self.check_renamed().is_err() {
            // Sealed by recovery in its new place.
            return Ok(None);
        }
        let Some(t) = self.tail.take() else {
            return Ok(None);
        };
        let name = t.w.name_secs();
        if let (Some(up), Some(info)) = (upstream_seal, t.w.info()) {
            let ours = Record::seal(
                t.w.records(),
                t.w.data_len(),
                info.last_seq,
                info.end_ms,
                info.summary_flags(),
            );
            if t.identical && ours != *up {
                warn!(
                    archive = %self.archive.name(),
                    extent = name,
                    upstream_records = up.len,
                    local_records = t.w.records(),
                    "the upstream sealed its extent differently from the copy (it was cut after a crash there); the copy keeps its own records"
                );
            }
        }
        let sealed = t.w.seal()?;
        finish(self.archive.shared(), name, sealed);
        Ok(sealed)
    }

    /// Seals the tail (the mirror stops). Dropping the writer without this leaves the tail as
    /// a crash would, for recovery (or the next writer) to seal.
    pub fn close(&mut self) -> io::Result<()> {
        self.seal_tail(None).map(|_| ())
    }

    /// The archive takes writes now ([`MirrorArchive::may_write`]); else a
    /// [`io::ErrorKind::WouldBlock`] error ([`is_paused`]).
    pub fn writable(&self) -> io::Result<()> {
        if self.archive.may_write() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the archive takes no writes now (paused, disk pressure, disabled or removed)",
            ))
        }
    }

    /// Whether the archive may take writes again later (it is not removed and the manager
    /// does not shut down).
    #[must_use]
    pub fn may_resume(&self) -> bool {
        !self.archive.closed()
    }

    /// The archive was renamed under the tail: the tail's files moved with it, so they are
    /// sealed where they are now (by recovery, as after a crash) and the tail restarts as a
    /// continuation. Errs with [`io::ErrorKind::Interrupted`] when that happened.
    fn check_renamed(&mut self) -> io::Result<()> {
        let now = self.shared().dir();
        if !self.tail.as_ref().is_some_and(|t| t.dir != now) {
            return Ok(());
        }
        let Some(t) = self.tail.take() else {
            return Ok(());
        };
        let name = t.w.name_secs();
        drop(t);
        let sealed = recover_extent(&now, name)?;
        finish(self.archive.shared(), name, sealed);
        info!(archive = %self.archive.name(), extent = name, "DVR archive renamed under the mirror's tail: sealed in its new place");
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "the archive was renamed; the tail starts again",
        ))
    }

    /// The time below which nothing is copied (a `DELETE ?before=` on the archive).
    #[must_use]
    pub fn floor(&self) -> Option<i64> {
        read_floor(&self.shared().dir())
    }

    // ---- placement -------------------------------------------------------------------------

    /// Writes the index part of a *suffix* download: the records `records` of an upstream
    /// extent (whose data start at `records[0].offset`) as a sealed extent of their own, with
    /// the upstream header's hash and flags, offsets rebased to 0.
    pub fn write_suffix_index(
        part: &Path,
        upstream_header: &[u8],
        records: &[Record],
    ) -> io::Result<()> {
        let up = Header::decode(upstream_header)?;
        let first = records
            .first()
            .ok_or_else(|| invalid("a suffix without records"))?;
        let base = first.offset;
        let mut h = Header::new(up.stream_hash, first.start_unix_ms);
        h.flags = up.flags;
        let mut buf = Vec::with_capacity(HEADER_LEN + (records.len() + 1) * RECORD_LEN);
        buf.extend_from_slice(&h.encode());
        let mut summary = 0u16;
        let mut end = first.end_unix_ms();
        for r in records {
            let rebased = Record {
                offset: r
                    .offset
                    .checked_sub(base)
                    .ok_or_else(|| invalid("records out of order"))?,
                ..*r
            };
            summary |= r.flags & (flags::GAP_BEFORE | flags::DISCONTINUITY);
            end = end.max(r.end_unix_ms());
            buf.extend_from_slice(&rebased.encode());
        }
        let last = records.last().unwrap_or(first);
        let seal = Record::seal(
            u32::try_from(records.len()).map_err(|_| invalid("too many records"))?,
            last.data_end() - base,
            last.sequence,
            end,
            summary,
        );
        buf.extend_from_slice(&seal.encode());
        let _ = fs::remove_file(part);
        let f = create_new_private(part)?;
        f.write_all_at(&buf, 0)?;
        sync_file(&f, false)
    }

    /// Verifies the part files of a sealed extent against `expected` and moves them into
    /// place (see the module docs). `prefix` is a local extent whose data the part's data
    /// continue, when the part is a suffix: the checksum is then checked over both.
    pub fn place(
        &mut self,
        parts: &PartPaths,
        expected: &Expected,
        prefix: Option<i64>,
    ) -> io::Result<ExtentInfo> {
        let digest = checksum(self.shared(), parts, expected, prefix)?;
        self.place_checked(parts, expected, &digest)
    }

    /// [`MirrorWriter::place`] after [`checksum`] (which reads the whole data and so runs
    /// without the writer): `digest` is the SHA-256 of the part's data.
    pub fn place_checked(
        &mut self,
        parts: &PartPaths,
        expected: &Expected,
        digest: &[u8],
    ) -> io::Result<ExtentInfo> {
        #[cfg(test)]
        let stop = self.place_stop;
        #[cfg(not(test))]
        let stop = None;
        place_parts(&self.archive, parts, expected, digest, stop)
    }

    /// A free local extent name at or after `start_ms` (in seconds), after the newest local
    /// extent that starts before it.
    #[must_use]
    pub fn free_name(&self, start_ms: i64) -> i64 {
        let dir = self.shared().dir();
        let idx = read(&self.shared().index);
        let mut name = start_ms.div_euclid(1000);
        if let Some(prev) = idx.all().filter(|e| e.start_ms <= start_ms).last() {
            name = name.max(prev.name_secs + 1);
        }
        while idx.all().any(|e| e.name_secs == name)
            || extent_paths(&dir, name).idx.exists()
            || extent_paths(&dir, name).ts.exists()
        {
            name += 1;
        }
        name
    }
}

/// Verifies the part files of a sealed extent against `expected` and moves them into place
/// in `archive` (see the module docs): `digest` is the SHA-256 of the part's data. Shared by
/// the mirror and the gap repair ([`super::repair`]); nothing in place is ever replaced, and a
/// name or a time range that is taken refuses the placement ([`io::ErrorKind::AlreadyExists`]).
/// `stop` is a test hook: the placement fails after that many steps (a simulated crash).
pub(crate) fn place_parts(
    archive: &MirrorArchive,
    parts: &PartPaths,
    expected: &Expected,
    digest: &[u8],
    stop: Option<usize>,
) -> io::Result<ExtentInfo> {
    let step = |n: usize| {
        if stop.is_some_and(|s| n > s) {
            Err(io::Error::other("simulated crash"))
        } else {
            Ok(())
        }
    };
    let (header, first, seal) = verify_parts(parts, expected)?;
    let name = expected.name;
    // Under the directory lock: a removal or rename waits for the placement.
    let shared = Arc::clone(archive.shared());
    let dir_guard = read(&shared.dir);
    if !archive.may_write() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "the archive takes no writes now (paused, disk pressure, disabled or removed)",
        ));
    }
    let dir = dir_guard.clone();
    // Checked here, under the lock, not only when the work was planned: a `DELETE ?before=`
    // meanwhile must not be undone.
    if let Some(floor) = read_floor(&dir)
        && first.start_unix_ms < floor
    {
        return Err(invalid(format!(
            "extent {name} starts before the copy floor (a range deleted here)"
        )));
    }
    let paths = extent_paths(&dir, name);
    {
        let idx = read(&shared.index);
        // Data or a checksum without an index (a placement that crashed before its index
        // was in place, which recovery has not seen yet) are no extent: removed.
        if !paths.idx.exists() && !idx.all().any(|e| e.name_secs == name) {
            for p in [&paths.ts, &paths.sum] {
                match fs::remove_file(p) {
                    Ok(()) => {
                        info!(file = %p.display(), "DVR removed a file without an index before a placement");
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
        if idx.all().any(|e| e.name_secs == name) || paths.idx.exists() || paths.ts.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("an extent named {name} exists already"),
            ));
        }
        let end = seal.start_unix_ms.max(first.end_unix_ms());
        if let Some(e) = idx
            .all()
            .find(|e| conflicts(e, first.start_unix_ms, end, first.sequence, seal.sequence))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "extent {name} overlaps the local extent {} in time",
                    e.name_secs
                ),
            ));
        }
    }
    // Durable parts first, then data, checksum and index (the index makes it an extent).
    for p in [&parts.ts, &parts.idx] {
        sync_file(&File::open(p)?, true)?;
    }
    // Never recursively: the archive directory itself must exist (not be re-created).
    let new_day = match std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&paths.day_dir)
    {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
        Err(e) => return Err(e),
    };
    if new_day {
        sync_dir(&dir)?;
    }
    step(1)?;
    fs::rename(&parts.ts, &paths.ts)?;
    step(2)?;
    write_sum(&paths, digest)?;
    step(3)?;
    fs::rename(&parts.idx, &paths.idx)?;
    // From here on the extent is on disk: it goes into the table even when the directory
    // sync fails, so nothing is ever placed beside it (it would overlap after the next
    // start, when recovery finds both).
    let synced = sync_dir(&paths.day_dir);
    let info = ExtentInfo::from_seal(name, &header, &first, &seal);
    {
        let mut idx = write(&shared.index);
        idx.sealed.push(info);
        idx.sealed.sort_by_key(|e| e.name_secs);
    }
    drop(dir_guard);
    archive.count_written(u64::from(info.records));
    synced?;
    step(4)?;
    Ok(info)
}

/// The SHA-256 of the data part of a download, after checking the upstream's checksum
/// (`expected.sha256`, when given): over the part alone, or over the data of local extent
/// `prefix` followed by the part when the part continues it. Reads everything: runs without
/// the writer.
pub(crate) fn checksum(
    shared: &ArchiveShared,
    parts: &PartPaths,
    expected: &Expected,
    prefix: Option<i64>,
) -> io::Result<Vec<u8>> {
    let mut whole = Sha256::new();
    if let Some(p) = prefix.filter(|_| expected.sha256.is_some()) {
        let len = read(&shared.index)
            .sealed
            .iter()
            .find(|e| e.name_secs == p)
            .map(|e| e.data_len)
            .ok_or_else(|| invalid("the extent the download continues is gone"))?;
        hash_into(&extent_paths(&shared.dir(), p).ts, len, &mut [&mut whole])?;
    }
    let mut own = Sha256::new();
    hash_into(&parts.ts, expected.data_len, &mut [&mut own, &mut whole])?;
    if let Some(want) = &expected.sha256
        && !hex(&whole.finalize()).eq_ignore_ascii_case(want)
    {
        return Err(invalid(format!(
            "the checksum of extent {} does not match the upstream's",
            expected.name
        )));
    }
    Ok(own.finalize().to_vec())
}

/// Feeds the first `len` bytes of `path` into every hasher of `into`.
fn hash_into(path: &Path, len: u64, into: &mut [&mut Sha256]) -> io::Result<()> {
    let f = File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0u64;
    while pos < len {
        let k = ((len - pos) as usize).min(buf.len());
        f.read_exact_at(&mut buf[..k], pos)?;
        for h in into.iter_mut() {
            h.update(&buf[..k]);
        }
        pos += k as u64;
    }
    Ok(())
}

/// Time two extents may overlap without conflicting: a recorder keeps segment starts
/// increasing, not ends, so neighbouring extents can overlap by a little.
pub const OVERLAP_TOLERANCE_MS: i64 = 1000;

/// Whether local extent `e` conflicts with data covering `[start, end)` and the sequences
/// `first_seq..=last_seq`: the sequences overlap, or the times overlap by more than
/// [`OVERLAP_TOLERANCE_MS`].
#[must_use]
pub fn conflicts(e: &ExtentInfo, start: i64, end: i64, first_seq: u64, last_seq: u64) -> bool {
    let seq = e.first_seq <= last_seq && first_seq <= e.last_seq;
    let time = e.end_ms.min(end) - e.start_ms.max(start);
    seq || time > OVERLAP_TOLERANCE_MS
}

/// Moves extent `name` from the active slot to the sealed list (or drops it).
fn finish(shared: &ArchiveShared, name: i64, sealed: Option<ExtentInfo>) {
    lock(&shared.digests).remove(&name);
    let mut idx = write(&shared.index);
    if idx
        .active
        .as_ref()
        .is_some_and(|a| a.info.name_secs == name)
    {
        idx.active = None;
    }
    idx.sealed.retain(|e| e.name_secs != name);
    if let Some(info) = sealed {
        idx.sealed.push(info);
        idx.sealed.sort_by_key(|e| e.name_secs);
    }
}

/// Checks the part files of a sealed extent: the index decodes, every record is valid and
/// contiguous, the seal closes exactly `expected.records` records and `expected.data_len`
/// bytes, and the data file has that length. Returns the header, the first record and the
/// seal.
pub fn verify_parts(
    parts: &PartPaths,
    expected: &Expected,
) -> io::Result<(Header, Record, Record)> {
    let ts_len = fs::metadata(&parts.ts)?.len();
    if ts_len != expected.data_len {
        return Err(invalid(format!(
            "the data of extent {} are {ts_len} bytes, {} were expected",
            expected.name, expected.data_len
        )));
    }
    let mut buf = Vec::new();
    File::open(&parts.idx)?
        .take(MAX_INDEX_LEN)
        .read_to_end(&mut buf)?;
    let header = Header::decode(&buf)?;
    let scan = scan_records(buf.get(HEADER_LEN..).unwrap_or_default(), ts_len);
    let Some(seal) = scan.seal else {
        return Err(invalid(format!(
            "the index of extent {} is not sealed or holds a bad record",
            expected.name
        )));
    };
    let first = *scan
        .records
        .first()
        .ok_or_else(|| invalid("an extent without records"))?;
    if scan.dropped > 0
        || scan.idx_len() != buf.len() as u64
        || seal.len != expected.records
        || seal.offset != expected.data_len
    {
        return Err(invalid(format!(
            "the index of extent {} does not match its list entry",
            expected.name
        )));
    }
    Ok((header, first, seal))
}

/// Whether `e` says the archive takes no writes now ([`MirrorWriter::writable`]).
#[must_use]
pub fn is_paused(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock
}

/// The file of the copy floor, in the part directory.
const FLOOR_FILE: &str = "floor";

/// Raises the copy floor of the archive in `dir` to `before_ms` (Unix ms): the mirror never
/// copies data that ends at or before it again.
pub(crate) fn store_floor(dir: &Path, before_ms: i64) -> io::Result<()> {
    let floor = read_floor(dir).map_or(before_ms, |f| f.max(before_ms));
    crate::extent::write_file_atomic(
        &dir.join(PART_DIR).join(FLOOR_FILE),
        format!("{floor}\n").as_bytes(),
    )
}

/// The copy floor of the archive in `dir`.
pub(crate) fn read_floor(dir: &Path) -> Option<i64> {
    fs::read_to_string(dir.join(PART_DIR).join(FLOOR_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
