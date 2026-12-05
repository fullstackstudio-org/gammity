//! Gap repair (AD-53 `repair`, task 15L.10): `dvr.sync.mode: "repair"`. The server records the
//! stream itself and fills the holes of its archive from upstreams that recorded the same
//! stream.
//!
//! - **Holes** ([`holes`]): the gaps longer than the gap tolerance *between* two local extents
//!   (an outage of the recorder, and a pause while the stream was off air, always end an extent
//!   and start a new one), above the copy floor (a `DELETE ?before=`) and inside the local
//!   retention. The time before the oldest extent and after the newest one is no hole: there
//!   is nothing on one side to fit into. A hole without a free sequence number between its two
//!   sides is *unfillable* ([`Hole::fillable`]) and is never looked up upstream.
//! - **Clipping** ([`clip_indices`]): only whole upstream segments that fit into the hole are
//!   taken, each overlapping the local data on either side by at most
//!   [`OVERLAP_TOLERANCE_MS`] (the overlap the placement accepts) and starting after the last
//!   local segment before the hole, so the archive's segment starts keep increasing. A hole
//!   that holds no whole upstream segment stays.
//! - **Sequence numbers** ([`number`]): imported segments get local numbers between the last
//!   one before the hole and the first one after it, by time: every run of contiguous segments
//!   starts at the last number before the hole plus one plus the seconds from the end of the
//!   data before the hole (the recorder reserves a number per second of every outage and
//!   pause, AD-17), so a gap that stays inside an import (an upstream that lacked part of the
//!   range) keeps free numbers for a later import. Numbers stay strictly increasing in time,
//!   one is always left free before the data after the hole (so the join is a sequence jump,
//!   which playlists mark as a discontinuity), and the first imported segment carries the
//!   discontinuity flag. A hole with too few free numbers is filled only as far as they go.
//! - **Import**: the segments of one upstream extent become one new local extent, flagged
//!   imported in its header: the data range is downloaded into a resumable part file (named
//!   after the upstream, the range and a hash of the upstream's records, so a part never mixes
//!   two versions), every segment is checked to start with a TS sync byte, the index is built
//!   locally (rebased offsets, local numbers, a seal), and both are verified and moved into
//!   place by the mirror's placement ([`super::mirror`]): data, checksum, index, so a crash
//!   leaves either nothing (recovery removes data without an index) or the whole extent.
//!   Sealed local extents are never touched; a placement that would overlap local data, or
//!   start below the copy floor, is refused. A half-imported hole is a smaller hole at the
//!   next pass: it is finished, never duplicated.
//! - **Schedule**: a pass shortly after the start and then every minute, a sooner retry (with
//!   a doubling pause) after a transient failure; a hole whose import was refused or vanished
//!   upstream waits with a doubling pause (1 min up to 1 h), and so does, from 5 min, a hole
//!   no upstream covers or that ran out of numbers. Parts of a hole that waits are kept. Data
//!   reads pay the shared bandwidth cap and take one of the two transfer slots per upstream
//!   ([`Throttle`]); a busy upstream is asked again inside the pass.
//! - **Archive state**: nothing is written while the archive takes no writes (paused by the
//!   operator, disk pressure, disabled, removed): the same check as the recorder's, made
//!   again under the directory lock at every placement. The recorder's own pause while the
//!   stream is off air does not stop the repair.
//!
//! A range under repair is not in the local ranges until its import is sealed, so the range
//! fallback of the catch-up relay (task 15L.8) keeps proxying it until then.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::mirror::{
    Expected, OVERLAP_TOLERANCE_MS, PART_DIR, PartPaths, is_paused, place_parts, read_floor,
};
use super::protocol::{ExtentFile, ExtentSource, RemoteExtent, SourceError, hex};
use super::throttle::Throttle;
use super::worker::{ProviderSource, blocking, open_part, remove_parts};
use crate::Clock;
use crate::extent::{create_new_private, create_private_dir, extent_paths, sync_file};
use crate::format::{HEADER_FLAG_IMPORTED, HEADER_LEN, Header, MAX_INDEX_LEN, Record, flags};
use crate::index::{ExtentInfo, read, scan_records};
use crate::manager::MirrorArchive;
use crate::reader::ArchiveReader;

/// The prefix of the repair's part files in the part directory.
const PART_PREFIX: &str = "repair-";
/// The first byte of every TS packet.
const TS_SYNC: u8 = 0x47;
/// Above this many upstream segments a hole's selection runs on the blocking pool.
const BLOCKING_SELECT: usize = 4096;

// ---- the pure part -------------------------------------------------------------------------

/// A hole of the local archive: the time between two neighbouring extents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hole {
    /// The extent before the hole.
    pub prev: ExtentInfo,
    /// The extent after the hole.
    pub next: ExtentInfo,
}

impl Hole {
    /// Start of the hole: the end of the data before it, Unix ms.
    #[must_use]
    pub fn from_ms(&self) -> i64 {
        self.prev.end_ms
    }

    /// End of the hole: the start of the data after it, Unix ms.
    #[must_use]
    pub fn to_ms(&self) -> i64 {
        self.next.start_ms
    }

    /// Identifies the hole while its two sides stay (an import makes it a new, smaller one).
    #[must_use]
    pub fn key(&self) -> (i64, i64) {
        (self.prev.name_secs, self.next.name_secs)
    }

    /// Whether a sequence number is free between its two sides (one more must stay free
    /// before the data after it).
    #[must_use]
    pub fn fillable(&self) -> bool {
        self.next.first_seq > self.prev.last_seq.saturating_add(2)
    }
}

/// The holes of the local archive `local` (its extents, oldest first): the gaps longer than
/// `tolerance_ms` between neighbouring extents that end after `lower_ms` (the copy floor and
/// the start of the local retention, when given).
#[must_use]
pub fn holes(local: &[ExtentInfo], lower_ms: Option<i64>, tolerance_ms: i64) -> Vec<Hole> {
    local
        .windows(2)
        .filter_map(|w| {
            let (prev, next) = (w[0], w[1]);
            let hole = Hole { prev, next };
            let long = hole.to_ms() - hole.from_ms() > tolerance_ms;
            let kept = lower_ms.is_none_or(|l| hole.to_ms() > l);
            (long && kept && next.records > 0 && prev.records > 0).then_some(hole)
        })
        .collect()
}

/// What an upstream segment must fit into ([`clip_indices`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// End of the local data before the hole.
    pub prev_end_ms: i64,
    /// Start of the last local segment before the hole.
    pub prev_last_start_ms: i64,
    /// Start of the local data after the hole.
    pub next_start_ms: i64,
    /// End of the local extent after the hole (extent ends keep increasing too).
    pub next_end_ms: i64,
    /// Nothing starting before this is taken (the copy floor, the retention).
    pub lower_ms: Option<i64>,
}

/// The positions in `records` (one upstream archive, ordered by start) of the segments that
/// fit into the hole described by `b`: whole segments, each overlapping the local data on
/// either side by at most [`OVERLAP_TOLERANCE_MS`], starting after the last local segment
/// before the hole and before the first one after it, adding time after the data before the
/// hole, ending before the extent after the hole does, and not before `b.lower_ms`. The
/// positions are increasing and the starts they name strictly increasing. One pass, no
/// allocation per segment.
#[must_use]
pub fn clip_indices(records: &[Record], b: &Bounds) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let mut last_start: Option<i64> = None;
    for (i, r) in records.iter().enumerate() {
        let (start, end) = (r.start_unix_ms, r.end_unix_ms());
        let fits = !r.is_seal()
            && r.len > 0
            && start > b.prev_last_start_ms
            && start >= b.prev_end_ms - OVERLAP_TOLERANCE_MS
            && end > b.prev_end_ms
            && start < b.next_start_ms
            && end <= b.next_start_ms + OVERLAP_TOLERANCE_MS
            && end < b.next_end_ms
            && b.lower_ms.is_none_or(|l| start >= l)
            && last_start.is_none_or(|p| start > p);
        if fits {
            out.push(i);
            last_start = Some(start);
        }
    }
    out
}

/// The segments of `records` that [`clip_indices`] keeps.
#[must_use]
pub fn clip(records: &[Record], b: &Bounds) -> Vec<Record> {
    clip_indices(records, b)
        .into_iter()
        .map(|i| records[i])
        .collect()
}

/// One upstream segment to import, with where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    /// The upstream extent it is in (Unix seconds).
    pub upstream_extent: i64,
    /// The upstream's record.
    pub record: Record,
}

/// The local numbers of the imported segments `pieces` (ordered by start) in a hole after
/// local data ending at `prev_end_ms` with the last number `prev_last_seq`, before local data
/// whose first number is `next_first_seq`. By time: every run of contiguous segments (no time
/// gap above `tolerance_ms`, consecutive upstream numbers) starts at
/// `prev_last_seq + 1 + seconds since prev_end_ms` and counts up; a number is never reused,
/// never above `next_first_seq - 2`, and lowered where needed to leave a number for every
/// segment after it. The answer is shorter than `pieces` when the free numbers run out (and
/// empty when there are none).
#[must_use]
pub fn number(
    pieces: &[Piece],
    prev_last_seq: u64,
    prev_end_ms: i64,
    next_first_seq: u64,
    tolerance_ms: i64,
) -> Vec<u64> {
    let Some(max) = next_first_seq.checked_sub(2) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(pieces.len());
    let mut free = prev_last_seq.saturating_add(1);
    let mut prev: Option<&Record> = None;
    for (i, p) in pieces.iter().enumerate() {
        let r = &p.record;
        let new_run = prev.is_none_or(|q| {
            r.start_unix_ms - q.end_unix_ms() > tolerance_ms
                || r.sequence != q.sequence.wrapping_add(1)
        });
        let mut n = free;
        if new_run {
            let secs = u64::try_from((r.start_unix_ms - prev_end_ms).max(0) / 1000).unwrap_or(0);
            n = n.max(prev_last_seq.saturating_add(1).saturating_add(secs));
        }
        // Room for the segments after this one.
        let after = (pieces.len() - i - 1) as u64;
        if let Some(cap) = max.checked_sub(after) {
            n = n.min(cap);
        }
        n = n.max(free);
        if n > max {
            break;
        }
        out.push(n);
        free = n + 1;
        prev = Some(r);
    }
    out
}

/// The local records of the imported segments `pieces` (in order) with the local `numbers`
/// (as many as there are numbers): the upstream's times, durations, PTS, lengths and flags,
/// except that the first one starts a discontinuity (also when it continues an earlier
/// import: that one may have come from another upstream) and loses its gap flag (the readers
/// check the time to the data before it themselves), and a jump in the upstream's numbers (a
/// restart there) stays a discontinuity. Offsets are the upstream's; they are rebased per
/// extent when it is written.
#[must_use]
pub fn renumber(pieces: &[Piece], numbers: &[u64]) -> Vec<Record> {
    let mut out = Vec::with_capacity(numbers.len());
    let mut prev: Option<&Record> = None;
    for (i, (p, n)) in pieces.iter().zip(numbers).enumerate() {
        let mut r = p.record;
        r.sequence = *n;
        if i == 0 {
            r.flags &= !flags::GAP_BEFORE;
            r.flags |= flags::DISCONTINUITY;
        } else if prev.is_some_and(|q| p.record.sequence != q.sequence.wrapping_add(1)) {
            r.flags |= flags::DISCONTINUITY;
        }
        prev = Some(&p.record);
        out.push(r);
    }
    out
}

/// The index of an imported extent: a header with the imported flag, `records` with their
/// offsets rebased to the first one, and the seal.
pub fn import_index(stream_hash: u64, records: &[Record]) -> io::Result<Vec<u8>> {
    let first = records
        .first()
        .ok_or_else(|| invalid("an import without records"))?;
    let base = first.offset;
    let mut h = Header::new(stream_hash, first.start_unix_ms);
    h.flags = HEADER_FLAG_IMPORTED;
    let mut buf = Vec::with_capacity(HEADER_LEN + (records.len() + 1) * 64);
    buf.extend_from_slice(&h.encode());
    let mut summary = 0u16;
    let mut end = first.end_unix_ms();
    let mut expect = base;
    for r in records {
        if r.offset != expect {
            return Err(invalid("the imported segments are not contiguous"));
        }
        expect = r.data_end();
        summary |= r.flags & (flags::GAP_BEFORE | flags::DISCONTINUITY);
        end = end.max(r.end_unix_ms());
        let rebased = Record {
            offset: r.offset - base,
            ..*r
        };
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
    Ok(buf)
}

// ---- the disk side ---------------------------------------------------------------------------

/// The repair's hold on an archive a recorder writes ([`crate::DvrManager::open_importer`]):
/// places imported extents into holes, nothing else.
#[derive(Debug)]
pub struct Importer {
    archive: MirrorArchive,
    /// Test hook: stop a placement after this many steps (a simulated crash).
    #[cfg(test)]
    pub(crate) place_stop: Option<usize>,
}

impl Importer {
    /// The importer of the archive `archive` holds; creates the part directory.
    pub fn new(archive: MirrorArchive) -> io::Result<Self> {
        create_private_dir(&archive.shared().dir().join(PART_DIR))?;
        Ok(Self {
            archive,
            #[cfg(test)]
            place_stop: None,
        })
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

    /// Whether the archive takes writes now ([`MirrorArchive::may_write`]).
    #[must_use]
    pub fn may_write(&self) -> bool {
        self.archive.may_write()
    }

    /// The directory of the partial downloads (follows a rename).
    #[must_use]
    pub fn part_dir(&self) -> PathBuf {
        self.archive.shared().dir().join(PART_DIR)
    }

    /// The time below which nothing is imported (a `DELETE ?before=` on the archive).
    #[must_use]
    pub fn floor(&self) -> Option<i64> {
        read_floor(&self.archive.shared().dir())
    }

    /// Imports `records` (local numbers, the upstream's offsets) whose data are the whole part
    /// file `parts.ts` into the hole between local extents `prev` and `next`: checks that every
    /// segment starts with a TS sync byte, writes the index part, checks the data (against
    /// `sha256`, the upstream's checksum, when the part is a whole sealed upstream extent) and
    /// places both under a free name between the two. Blocking.
    pub fn import(
        &self,
        parts: &PartPaths,
        records: &[Record],
        prev: i64,
        next: i64,
        sha256: Option<&str>,
    ) -> io::Result<ExtentInfo> {
        let first = records
            .first()
            .ok_or_else(|| invalid("an import without records"))?;
        let last = records.last().unwrap_or(first);
        let data_len = last.data_end() - first.offset;
        check_sync_bytes(&parts.ts, records)?;
        let index = import_index(self.archive.shared().stream_hash, records)?;
        let _ = std::fs::remove_file(&parts.idx);
        let f = create_new_private(&parts.idx)?;
        f.write_all_at(&index, 0)?;
        sync_file(&f, false)?;
        drop(f);
        let digest = hash_file(&parts.ts, data_len)?;
        if let Some(want) = sha256
            && !hex(&digest).eq_ignore_ascii_case(want)
        {
            return Err(invalid(
                "the checksum of the downloaded extent does not match the upstream's",
            ));
        }
        let name = self.free_name(first.start_unix_ms, prev, next)?;
        let expected = Expected {
            name,
            data_len,
            records: u32::try_from(records.len()).map_err(|_| invalid("too many records"))?,
            sha256: None,
        };
        #[cfg(test)]
        let stop = self.place_stop;
        #[cfg(not(test))]
        let stop = None;
        place_parts(&self.archive, parts, &expected, &digest, stop)
    }

    /// A free local extent name for data starting at `start_ms`, after extent `prev` and
    /// before extent `next` (names are start times in seconds, so the order of names stays
    /// the order of time). Data without an index do not count (the placement removes them).
    fn free_name(&self, start_ms: i64, prev: i64, next: i64) -> io::Result<i64> {
        let shared = self.archive.shared();
        let dir = shared.dir();
        let idx = read(&shared.index);
        let mut name = start_ms.div_euclid(1000).max(prev + 1);
        while idx.all().any(|e| e.name_secs == name) || extent_paths(&dir, name).idx.exists() {
            name += 1;
        }
        if name >= next {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "no free extent name inside the hole",
            ));
        }
        Ok(name)
    }
}

/// Every segment of `records` (whose data are the part file at `path`, from the first
/// record's offset) starts with a TS sync byte.
fn check_sync_bytes(path: &Path, records: &[Record]) -> io::Result<()> {
    let Some(base) = records.first().map(|r| r.offset) else {
        return Ok(());
    };
    let f = std::fs::File::open(path)?;
    let mut b = [0u8; 1];
    for r in records {
        f.read_exact_at(&mut b, r.offset - base)?;
        if b[0] != TS_SYNC {
            return Err(invalid(format!(
                "the downloaded segment {} does not start with a TS packet",
                r.start_unix_ms
            )));
        }
    }
    Ok(())
}

/// The SHA-256 of the first `len` bytes of `path`; the file must be exactly that long.
fn hash_file(path: &Path, len: u64) -> io::Result<Vec<u8>> {
    let f = std::fs::File::open(path)?;
    if f.metadata()?.len() != len {
        return Err(invalid("the downloaded data have the wrong length"));
    }
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0u64;
    while pos < len {
        let k = usize::try_from(len - pos)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        f.read_exact_at(&mut buf[..k], pos)?;
        h.update(&buf[..k]);
        pos += k as u64;
    }
    Ok(h.finalize().to_vec())
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

// ---- status ----------------------------------------------------------------------------------

/// What a repair does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepairState {
    /// No pass yet.
    #[default]
    Starting,
    /// A pass is importing.
    Repairing,
    /// No hole an upstream could fill (holes no upstream covers, and unfillable ones, may
    /// remain).
    Complete,
    /// Holes an upstream covers remain (a refused or failed import waits for its retry, or
    /// the free sequence numbers did not reach).
    Pending,
    /// No upstream shares its raw archive with this server (share `dvr_mirror`).
    NotShared,
    /// No upstream could be asked.
    Unavailable,
    /// The archive takes no writes now (paused by the operator, disk pressure, disabled).
    Paused,
    /// Writing an import failed (the disk); retried.
    Error,
}

impl RepairState {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Repairing => "repairing",
            Self::Complete => "complete",
            Self::Pending => "pending",
            Self::NotShared => "not_shared",
            Self::Unavailable => "unavailable",
            Self::Paused => "paused",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for RepairState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The status of one repair.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepairStatus {
    /// What it does.
    pub state: RepairState,
    /// The upstream the last import came from.
    pub provider: Option<String>,
    /// Holes of the local archive after the last pass (all of them: pending, unfillable and
    /// the ones no upstream covers).
    pub holes: u64,
    /// Of those, the ones an upstream covers that are not filled yet.
    pub pending: u64,
    /// Of those, the ones without a free sequence number (never looked up).
    pub unfillable: u64,
    /// Holes filled completely since the repair started.
    pub repaired: u64,
    /// Segments imported since the repair started.
    pub segments: u64,
    /// Bytes copied since the repair started.
    pub bytes_total: u64,
    /// The last problem, for people.
    pub last_error: Option<String>,
}

impl RepairStatus {
    /// Holes that are neither pending nor unfillable (no upstream covers them now).
    #[must_use]
    pub fn open(&self) -> u64 {
        self.holes
            .saturating_sub(self.pending)
            .saturating_sub(self.unfillable)
    }
}

// ---- the worker ------------------------------------------------------------------------------

/// Timing of a [`RepairWorker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairOptions {
    /// The first pass after the start (default 5 s: the recorder writes its first segment
    /// after an outage meanwhile, which makes the outage a hole).
    pub first_pass: Duration,
    /// Passes after that (default 1 min).
    pub every: Duration,
    /// First pause after a pass that failed on something transient (an upstream that could
    /// not be asked, a write error); it doubles up to [`RepairOptions::every`] (default 5 s).
    /// Also how often a paused archive is looked at again.
    pub retry: Duration,
    /// Largest data read (default 4 MiB).
    pub chunk: u64,
    /// Longest an extent list may take (default 30 s).
    pub list_timeout: Duration,
    /// First pause before a hole whose import was refused (or vanished upstream) is tried
    /// again; it doubles up to [`RepairOptions::max_backoff`] (default 1 min).
    pub refused_backoff: Duration,
    /// Longest such pause (default 1 h).
    pub max_backoff: Duration,
    /// First pause before a hole no upstream covered (or that ran out of numbers) is looked
    /// up again (an upstream may fill it later, for example by its own repair); it doubles
    /// up to [`RepairOptions::max_backoff`] (default 5 min).
    pub uncovered_backoff: Duration,
    /// Pause after a busy answer before the same request is repeated (default 1 s); after 10
    /// in a row the pass gives up on that upstream.
    pub busy_retry: Duration,
}

impl Default for RepairOptions {
    fn default() -> Self {
        Self {
            first_pass: Duration::from_secs(5),
            every: Duration::from_secs(60),
            retry: Duration::from_secs(5),
            chunk: 4 << 20,
            list_timeout: Duration::from_secs(30),
            refused_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(3600),
            uncovered_backoff: Duration::from_secs(300),
            busy_retry: Duration::from_secs(1),
        }
    }
}

/// How a pass ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Nothing failed: the next pass in [`RepairOptions::every`].
    Calm,
    /// Something transient failed: retried sooner.
    Transient,
    /// The archive takes no writes now.
    Paused,
    /// The archive is gone (removed, shutting down).
    Closed,
}

/// Why one hole's import stopped.
#[derive(Debug)]
enum Fail {
    Source(SourceError),
    Io(io::Error),
}

impl From<SourceError> for Fail {
    fn from(e: SourceError) -> Self {
        Self::Source(e)
    }
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "writing the import: {e}"),
        }
    }
}

/// One provider's extent list in a pass, and the indexes read from it.
struct Listed {
    source: Arc<dyn ExtentSource>,
    extents: Vec<RemoteExtent>,
    /// Decoded segment records by upstream extent name (read once per pass).
    indexes: HashMap<i64, Arc<Vec<Record>>>,
    /// It failed in this pass: not asked again until the next.
    failed: bool,
}

/// The best import of one hole: the provider and its pieces.
struct Choice {
    provider: usize,
    pieces: Vec<Piece>,
}

/// What one hole's repair did.
#[derive(Debug)]
enum HoleResult {
    /// Every segment an upstream had for it was imported.
    Filled,
    /// No upstream has a whole segment inside it.
    Uncovered,
    /// Imported in part (or not at all): the free numbers ran out.
    Partly(String),
    /// An upstream failed while it was asked: tried again soon.
    Failed(String),
}

/// A pause that doubles: when a key may be tried again, and the pause after that.
type Waits = Mutex<HashMap<(i64, i64), (Instant, Duration)>>;

/// The repair loop of one archive; see the module docs.
pub struct RepairWorker {
    importer: Arc<Importer>,
    reader: ArchiveReader,
    providers: Arc<dyn ProviderSource>,
    throttle: Arc<Throttle>,
    status: Arc<Mutex<RepairStatus>>,
    clock: Arc<dyn Clock>,
    opts: RepairOptions,
    /// Holes whose import was refused.
    backoff: Waits,
    /// Holes no upstream covered, or that ran out of numbers.
    uncovered: Waits,
    /// Why each hole in [`RepairWorker::backoff`] waits.
    reasons: Mutex<HashMap<(i64, i64), String>>,
    /// The part-file prefixes each hole downloaded (kept while the hole waits).
    hole_parts: Mutex<HashMap<(i64, i64), Vec<String>>>,
    bytes_total: AtomicU64,
    tolerance_ms: i64,
}

impl fmt::Debug for RepairWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepairWorker")
            .field("archive", &self.reader.name())
            .finish_non_exhaustive()
    }
}

/// Whether `key` waits in `w` now.
fn waiting(w: &Waits, key: (i64, i64)) -> bool {
    w.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .is_some_and(|(until, _)| *until > Instant::now())
}

/// Makes `key` wait in `w`: `first` the first time, doubling up to `max`. Returns the pause.
fn wait(w: &Waits, key: (i64, i64), first: Duration, max: Duration) -> Duration {
    let mut m = w.lock().unwrap_or_else(PoisonError::into_inner);
    let pause = m.get(&key).map_or(first, |(_, d)| *d);
    m.insert(key, (Instant::now() + pause, (pause * 2).min(max)));
    pause
}

/// Forgets the keys of `w` that are not in `keys`.
fn prune<T>(w: &Mutex<HashMap<(i64, i64), T>>, keys: &[(i64, i64)]) {
    w.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|k, _| keys.contains(k));
}

impl RepairWorker {
    /// A worker importing through `importer` from what `providers` names, paced by
    /// `throttle`, reporting into `status`.
    pub fn new(
        importer: Importer,
        providers: Arc<dyn ProviderSource>,
        throttle: Arc<Throttle>,
        status: Arc<Mutex<RepairStatus>>,
        clock: Arc<dyn Clock>,
        opts: RepairOptions,
    ) -> Self {
        let reader = importer.reader();
        let tolerance_ms = reader.gap_tolerance_ms();
        Self {
            importer: Arc::new(importer),
            reader,
            providers,
            throttle,
            status,
            clock,
            opts,
            backoff: Mutex::new(HashMap::new()),
            uncovered: Mutex::new(HashMap::new()),
            reasons: Mutex::new(HashMap::new()),
            hole_parts: Mutex::new(HashMap::new()),
            bytes_total: AtomicU64::new(0),
            tolerance_ms,
        }
    }

    fn set_status(&self, f: impl FnOnce(&mut RepairStatus)) {
        let mut s = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut s);
        s.bytes_total = self.bytes_total.load(Ordering::Relaxed);
    }

    /// Runs until `cancel` (or until the archive is removed).
    pub async fn run(self, cancel: CancellationToken) {
        let mut pause = self.opts.first_pass;
        let mut streak = 0u32;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(pause) => {}
            }
            let outcome = tokio::select! {
                () = cancel.cancelled() => break,
                o = self.pass() => o,
            };
            pause = match outcome {
                Outcome::Closed => break,
                Outcome::Calm => {
                    streak = 0;
                    self.opts.every
                }
                Outcome::Paused => {
                    streak = 0;
                    self.opts.retry
                }
                Outcome::Transient => {
                    let p = self
                        .opts
                        .retry
                        .saturating_mul(1 << streak.min(16))
                        .min(self.opts.every);
                    streak += 1;
                    p
                }
            };
        }
    }

    /// The time below which nothing is repaired: the copy floor and the start of the local
    /// retention (with a minute of margin, so nothing is imported only to be deleted at once).
    fn lower_bound(&self) -> Option<i64> {
        let retention = *read(&self.reader.shared().retention);
        let keep = retention
            .retention_ms
            .map(|r| self.clock.now_ms().saturating_sub(r).saturating_add(60_000));
        match (keep, self.importer.floor()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    fn current_holes(&self) -> Vec<Hole> {
        holes(
            &self.reader.extents(),
            self.lower_bound(),
            self.tolerance_ms,
        )
    }

    /// One pass over the holes.
    async fn pass(&self) -> Outcome {
        if self.importer.closed() {
            return Outcome::Closed;
        }
        if !self.importer.may_write() {
            self.paused();
            return Outcome::Paused;
        }
        let found = self.current_holes();
        let keys: Vec<(i64, i64)> = found.iter().map(Hole::key).collect();
        prune(&self.backoff, &keys);
        prune(&self.uncovered, &keys);
        prune(&self.hole_parts, &keys);
        prune(&self.reasons, &keys);
        // Without a free number a hole cannot be filled: never looked up.
        let unfillable = found.iter().filter(|h| !h.fillable()).count() as u64;
        let unfillable_text = (unfillable > 0).then(|| {
            format!(
                "{unfillable} hole(s) cannot be filled: no free sequence numbers between their \
                 two sides (the recorder neither restarted nor paused in them)"
            )
        });
        let p = self.providers.providers();
        if p.sources.is_empty() {
            let fillable = found.len() as u64 - unfillable;
            let (state, text) = if p.not_shared {
                (
                    RepairState::NotShared,
                    "the upstream does not give the raw archive to this server (share dvr_mirror missing, or storage_sync is off there)"
                        .to_owned(),
                )
            } else {
                (
                    RepairState::Unavailable,
                    "no upstream offers this archive".to_owned(),
                )
            };
            self.set_status(|s| {
                s.state = if fillable == 0 {
                    RepairState::Complete
                } else {
                    state
                };
                s.holes = found.len() as u64;
                s.pending = 0;
                s.unfillable = unfillable;
                s.last_error = Some(text);
            });
            return if fillable == 0 {
                Outcome::Calm
            } else {
                Outcome::Transient
            };
        }
        // Holes no upstream covered lately, and unfillable ones, are not looked up.
        let due: Vec<Hole> = found
            .iter()
            .filter(|h| h.fillable() && !waiting(&self.uncovered, h.key()))
            .copied()
            .collect();
        if due.is_empty() {
            let left = found.len() as u64;
            self.set_status(|s| {
                s.state = RepairState::Complete;
                s.holes = left;
                s.pending = 0;
                s.unfillable = unfillable;
                s.last_error.clone_from(&unfillable_text);
            });
            self.remove_parts(&[]).await;
            return Outcome::Calm;
        }

        // The upstreams' extents around the holes.
        let from = due.iter().map(Hole::from_ms).min().unwrap_or(0) - OVERLAP_TOLERANCE_MS;
        let to = due.iter().map(Hole::to_ms).max().unwrap_or(0) + OVERLAP_TOLERANCE_MS;
        let mut listed: Vec<Listed> = Vec::new();
        let mut not_shared = p.not_shared;
        let mut last_error: Option<String> = None;
        for s in p.sources {
            match tokio::time::timeout(self.opts.list_timeout, s.list(Some(from), Some(to))).await {
                Ok(Ok(extents)) => listed.push(Listed {
                    source: s,
                    extents,
                    indexes: HashMap::new(),
                    failed: false,
                }),
                Ok(Err(SourceError::NotShared)) => not_shared = true,
                Ok(Err(e)) => last_error = Some(format!("upstream \"{}\": {e}", s.id())),
                Err(_) => last_error = Some(format!("upstream \"{}\": timed out", s.id())),
            }
        }
        if listed.is_empty() {
            let state = if not_shared && last_error.is_none() {
                RepairState::NotShared
            } else {
                RepairState::Unavailable
            };
            let text = last_error.unwrap_or_else(|| {
                "the upstream does not give the raw archive to this server (share dvr_mirror missing, or storage_sync is off there)"
                    .to_owned()
            });
            warn!(archive = %self.reader.name(), "DVR repair: {text}");
            self.set_status(|s| {
                s.state = state;
                s.holes = found.len() as u64;
                s.pending = due.len() as u64;
                s.unfillable = unfillable;
                s.last_error = Some(text);
            });
            return Outcome::Transient;
        }

        self.set_status(|s| {
            s.state = RepairState::Repairing;
            s.holes = found.len() as u64;
            s.unfillable = unfillable;
        });
        let mut pending = 0u64;
        let mut errors: Vec<String> = Vec::new();
        let mut outcome = Outcome::Calm;
        let mut wanted_parts: Vec<String> = Vec::new();
        for hole in &due {
            if self.importer.closed() {
                return Outcome::Closed;
            }
            if waiting(&self.backoff, hole.key()) {
                pending += 1;
                if let Some(why) = self
                    .reasons
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&hole.key())
                {
                    errors.push(why.clone());
                }
                continue;
            }
            match self.repair_hole(hole, &mut listed, &mut wanted_parts).await {
                Ok(HoleResult::Filled) => self.set_status(|s| s.repaired += 1),
                Ok(HoleResult::Uncovered) => {
                    wait(
                        &self.uncovered,
                        hole.key(),
                        self.opts.uncovered_backoff,
                        self.opts.max_backoff,
                    );
                }
                Ok(HoleResult::Partly(why)) => {
                    pending += 1;
                    errors.push(why);
                    wait(
                        &self.uncovered,
                        hole.key(),
                        self.opts.uncovered_backoff,
                        self.opts.max_backoff,
                    );
                }
                Ok(HoleResult::Failed(why)) => {
                    pending += 1;
                    errors.push(why);
                    outcome = Outcome::Transient;
                }
                Err((provider, e)) => {
                    let text = if provider.is_empty() {
                        e.to_string()
                    } else {
                        format!("upstream \"{provider}\": {e}")
                    };
                    match e {
                        Fail::Io(io) if is_paused(&io) => {
                            self.paused();
                            return Outcome::Paused;
                        }
                        Fail::Source(SourceError::NotFound) => {
                            errors.push(self.back_off(hole, "it vanished upstream"));
                            pending += 1;
                        }
                        Fail::Io(io)
                            if matches!(
                                io.kind(),
                                io::ErrorKind::InvalidData | io::ErrorKind::AlreadyExists
                            ) =>
                        {
                            warn!(archive = %self.reader.name(), hole_from = hole.from_ms(), error = %io, "DVR repair: an import was refused");
                            errors.push(self.back_off(hole, &io.to_string()));
                            pending += 1;
                        }
                        Fail::Io(io) => {
                            warn!(archive = %self.reader.name(), error = %io, "DVR repair: writing an import failed");
                            self.set_status(|s| {
                                s.state = RepairState::Error;
                                s.last_error = Some(text);
                            });
                            return Outcome::Transient;
                        }
                        Fail::Source(_) => {
                            warn!(archive = %self.reader.name(), "DVR repair: {text}");
                            errors.push(text);
                            pending += 1;
                            outcome = Outcome::Transient;
                        }
                    }
                }
            }
        }
        // Holes still in a refusal pause count as pending (they were skipped above).
        self.remove_parts(&wanted_parts).await;
        let left = self.current_holes();
        let left_unfillable = left.iter().filter(|h| !h.fillable()).count() as u64;
        let left_n = left.len() as u64;
        self.set_status(|s| {
            s.holes = left_n;
            s.unfillable = left_unfillable;
            s.pending = pending.min(left_n - left_unfillable);
            s.state = if s.pending == 0 {
                RepairState::Complete
            } else {
                RepairState::Pending
            };
            s.last_error = errors.pop().or(if left_unfillable > 0 {
                unfillable_text.clone()
            } else {
                None
            });
        });
        outcome
    }

    fn paused(&self) {
        self.set_status(|s| {
            s.state = RepairState::Paused;
            s.last_error = Some(
                "the archive takes no writes now (paused, disk pressure or disabled)".to_owned(),
            );
        });
    }

    /// Pauses the repair of `hole` after a refusal: 1 min (by default), doubling with every
    /// further refusal up to 1 h. Returns the reason for people.
    fn back_off(&self, hole: &Hole, why: &str) -> String {
        let pause = wait(
            &self.backoff,
            hole.key(),
            self.opts.refused_backoff,
            self.opts.max_backoff,
        );
        let text = format!(
            "the hole from {} ms was not repaired ({why}); tried again in {} s",
            hole.from_ms(),
            pause.as_secs()
        );
        self.reasons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(hole.key(), text.clone());
        text
    }

    /// Removes the repair's part files that no import of this pass wants and that no waiting
    /// hole may resume.
    async fn remove_parts(&self, wanted: &[String]) {
        let mut keep = wanted.to_vec();
        {
            let parts = self
                .hole_parts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (key, prefixes) in parts.iter() {
                if waiting(&self.backoff, *key) || waiting(&self.uncovered, *key) {
                    keep.extend(prefixes.iter().cloned());
                }
            }
        }
        let dir = self.importer.part_dir();
        let _ = blocking(move || {
            remove_parts(&dir, |n| {
                n.starts_with(PART_PREFIX) && !keep.iter().any(|w| n.starts_with(w.as_str()))
            });
            Ok(())
        })
        .await;
    }

    /// Fills `hole` from the best provider.
    async fn repair_hole(
        &self,
        hole: &Hole,
        listed: &mut [Listed],
        wanted_parts: &mut Vec<String>,
    ) -> Result<HoleResult, (String, Fail)> {
        let prev = hole.prev;
        let reader = self.reader.clone();
        let prev_last_start = blocking(move || {
            Ok(reader
                .shared()
                .records(&prev)?
                .and_then(|r| r.last().map(|l| l.start_unix_ms)))
        })
        .await
        .map_err(|e| (String::new(), Fail::Io(e)))?;
        let Some(prev_last_start) = prev_last_start else {
            // Deleted meanwhile (retention): not a hole any more.
            return Ok(HoleResult::Uncovered);
        };
        let bounds = Bounds {
            prev_end_ms: hole.from_ms(),
            prev_last_start_ms: prev_last_start,
            next_start_ms: hole.to_ms(),
            next_end_ms: hole.next.end_ms,
            lower_ms: self.lower_bound(),
        };
        let (choice, failed) = self.choose(hole, &bounds, listed).await;
        let Some(choice) = choice else {
            return Ok(if failed {
                HoleResult::Failed(format!(
                    "the hole from {} ms could not be looked up: an upstream failed",
                    hole.from_ms()
                ))
            } else {
                HoleResult::Uncovered
            });
        };
        let provider = listed[choice.provider].source.id().to_owned();
        let numbers = number(
            &choice.pieces,
            hole.prev.last_seq,
            hole.from_ms(),
            hole.next.first_seq,
            self.tolerance_ms,
        );
        if numbers.is_empty() {
            return Ok(HoleResult::Partly(format!(
                "the hole from {} ms has no free sequence numbers left",
                hole.from_ms()
            )));
        }
        let count = numbers.len();
        let pieces = &choice.pieces[..count];
        let local = renumber(pieces, &numbers);
        self.set_status(|s| s.provider = Some(provider.clone()));
        let tag = provider_tag(&provider);
        // One local extent per upstream extent.
        let mut start = 0;
        while start < pieces.len() {
            let upstream = pieces[start].upstream_extent;
            let end = pieces[start..]
                .iter()
                .position(|p| p.upstream_extent != upstream)
                .map_or(pieces.len(), |k| start + k);
            let recs = &local[start..end];
            let base = recs[0].offset;
            let data_end = recs[recs.len() - 1].data_end();
            let version = records_tag(&pieces[start..end]);
            let prefix = format!("{PART_PREFIX}{tag}-{upstream}-{base}-{data_end}-{version}");
            wanted_parts.push(prefix.clone());
            {
                let mut hp = self
                    .hole_parts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let list = hp.entry(hole.key()).or_default();
                if !list.contains(&prefix) {
                    list.push(prefix.clone());
                }
            }
            let dir = self.importer.part_dir();
            let parts = PartPaths {
                ts: dir.join(format!("{prefix}.ts.part")),
                idx: dir.join(format!("{prefix}.idx.part")),
            };
            let remote = listed[choice.provider]
                .extents
                .iter()
                .find(|e| e.name_secs() == Some(upstream))
                .cloned();
            // A whole sealed upstream extent can be checked against its checksum.
            let sha = remote
                .as_ref()
                .filter(|r| r.sealed && base == 0 && data_end == r.data_len)
                .and_then(|r| r.sha256.clone());
            let source = Arc::clone(&listed[choice.provider].source);
            if let Err(e) = self
                .download(&source, upstream, &parts.ts, base, data_end)
                .await
            {
                if !matches!(e, Fail::Source(SourceError::NotFound)) {
                    listed[choice.provider].failed = true;
                }
                return Err((provider, e));
            }
            let importer = Arc::clone(&self.importer);
            let (prev_name, next_name) = (hole.prev.name_secs, hole.next.name_secs);
            let recs_owned = recs.to_vec();
            let p2 = parts.clone();
            let placed = blocking(move || {
                importer.import(&p2, &recs_owned, prev_name, next_name, sha.as_deref())
            })
            .await;
            match placed {
                Ok(info) => {
                    info!(
                        archive = %self.reader.name(),
                        upstream = %provider,
                        extent = info.name_secs,
                        segments = info.records,
                        "DVR repair imported segments into a hole"
                    );
                    let n = u64::from(info.records);
                    self.set_status(|s| s.segments += n);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&parts.ts);
                    let _ = std::fs::remove_file(&parts.idx);
                    return Err((provider, Fail::Io(e)));
                }
            }
            start = end;
        }
        if count < choice.pieces.len() {
            return Ok(HoleResult::Partly(format!(
                "the hole from {} ms was filled only partly: too few free sequence numbers",
                hole.from_ms()
            )));
        }
        Ok(HoleResult::Filled)
    }

    /// The provider whose segments fill most of `hole`, and those segments; and whether a
    /// provider failed while being asked.
    async fn choose(
        &self,
        hole: &Hole,
        bounds: &Bounds,
        listed: &mut [Listed],
    ) -> (Option<Choice>, bool) {
        let mut best: Option<(i64, Choice)> = None;
        let mut failed = false;
        for (i, l) in listed.iter_mut().enumerate() {
            if l.failed {
                failed = true;
                continue;
            }
            let near: Vec<RemoteExtent> = l
                .extents
                .iter()
                .filter(|e| {
                    e.records > 0
                        && e.end_ms > hole.from_ms() - OVERLAP_TOLERANCE_MS
                        && e.start_ms < hole.to_ms() + OVERLAP_TOLERANCE_MS
                })
                .cloned()
                .collect();
            let mut pieces: Vec<Piece> = Vec::new();
            for e in near {
                let Some(name) = e.name_secs() else { continue };
                let recs = match l.indexes.get(&name) {
                    Some(r) => Arc::clone(r),
                    None => match self.read_index(&l.source, name, &e).await {
                        Ok(Some(r)) => {
                            let r = Arc::new(r);
                            l.indexes.insert(name, Arc::clone(&r));
                            r
                        }
                        Ok(None) => continue,
                        Err(err) => {
                            warn!(archive = %self.reader.name(), upstream = %l.source.id(), error = %err, "DVR repair: reading an upstream index failed");
                            l.failed = true;
                            break;
                        }
                    },
                };
                pieces.extend(recs.iter().map(|r| Piece {
                    upstream_extent: name,
                    record: *r,
                }));
            }
            if l.failed {
                failed = true;
                continue;
            }
            let b = *bounds;
            let chosen = if pieces.len() > BLOCKING_SELECT {
                blocking(move || Ok(select(pieces, &b)))
                    .await
                    .unwrap_or_default()
            } else {
                select(pieces, &b)
            };
            let covered: i64 = chosen
                .iter()
                .map(|p| p.record.end_unix_ms() - p.record.start_unix_ms)
                .sum();
            if covered > 0 && best.as_ref().is_none_or(|(c, _)| covered > *c) {
                best = Some((
                    covered,
                    Choice {
                        provider: i,
                        pieces: chosen,
                    },
                ));
            }
        }
        (best.map(|(_, c)| c), failed)
    }

    /// The segment records of upstream extent `name` (listed as `e`): its committed index,
    /// checked (CRCs, contiguous offsets inside the listed data length, increasing numbers).
    /// `None` when it is gone.
    async fn read_index(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        e: &RemoteExtent,
    ) -> Result<Option<Vec<Record>>, SourceError> {
        let len = e.index_len.min(MAX_INDEX_LEN);
        let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        while (out.len() as u64) < len {
            let want = (len - out.len() as u64).min(self.opts.chunk);
            let b = match self
                .read_paced(s, name, ExtentFile::Index, out.len() as u64, want)
                .await
            {
                Ok(b) => b,
                Err(SourceError::NotFound) => return Ok(None),
                Err(e) => return Err(e),
            };
            if b.is_empty() {
                break;
            }
            out.extend_from_slice(&b);
        }
        if out.len() < HEADER_LEN {
            return Ok(Some(Vec::new()));
        }
        Header::decode(&out).map_err(|err| {
            SourceError::Unavailable(format!("the upstream sent a bad index header: {err}"))
        })?;
        Ok(Some(scan_records(&out[HEADER_LEN..], e.data_len).records))
    }

    /// Downloads data `[from, to)` of upstream extent `name` into `part` (the part holds the
    /// bytes from `from`; an existing part is continued).
    async fn download(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        part: &Path,
        from: u64,
        to: u64,
    ) -> Result<(), Fail> {
        let want = to.saturating_sub(from);
        let path = part.to_path_buf();
        let f = Arc::new(blocking(move || open_part(&path, want)).await?);
        let mut have = {
            let f = Arc::clone(&f);
            blocking(move || Ok(f.metadata()?.len())).await?
        };
        while have < want {
            if !self.importer.may_write() {
                return Err(Fail::Io(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "the archive takes no writes now",
                )));
            }
            let n = (want - have).min(self.opts.chunk);
            let bytes = self
                .read_paced(s, name, ExtentFile::Data, from + have, n)
                .await?;
            if bytes.is_empty() {
                return Err(SourceError::Unavailable(format!(
                    "the upstream's extent {name} is shorter than its index"
                ))
                .into());
            }
            let len = bytes.len() as u64;
            let f2 = Arc::clone(&f);
            let at = have;
            // Synced chunk by chunk: a resumed download only continues after bytes that are
            // on disk.
            blocking(move || {
                f2.write_all_at(&bytes, at)?;
                f2.sync_data()
            })
            .await?;
            have += len;
        }
        Ok(())
    }

    /// A read that waits for a transfer slot and pays the bandwidth cap; a busy upstream is
    /// asked again (10 times at most).
    async fn read_paced(
        &self,
        s: &Arc<dyn ExtentSource>,
        name: i64,
        file: ExtentFile,
        offset: u64,
        len: u64,
    ) -> Result<Bytes, SourceError> {
        let mut busy = 0;
        let b = loop {
            let r = {
                let _slot = self.throttle.transfer(s.id()).await;
                s.read(name, file, offset, len).await
            };
            match r {
                Err(SourceError::Busy) if busy < 10 => {
                    busy += 1;
                    tokio::time::sleep(self.opts.busy_retry).await;
                }
                r => break r?,
            }
        };
        self.throttle.consume(b.len() as u64).await;
        self.bytes_total
            .fetch_add(b.len() as u64, Ordering::Relaxed);
        Ok(b)
    }
}

/// The upstream segments of `pieces` that fit the hole of `b`, ordered by start.
fn select(mut pieces: Vec<Piece>, b: &Bounds) -> Vec<Piece> {
    pieces.sort_by_key(|p| p.record.start_unix_ms);
    let records: Vec<Record> = pieces.iter().map(|p| p.record).collect();
    clip_indices(&records, b)
        .into_iter()
        .map(|i| pieces[i])
        .collect()
}

/// A short, file-name-safe tag of a provider id (part files of different upstreams never mix).
fn provider_tag(id: &str) -> String {
    format!("{:016x}", crate::format::stream_hash(id))
}

/// A short tag of the upstream records of a part (a part of another version of the same
/// range, after an upstream restart, is never continued).
fn records_tag(pieces: &[Piece]) -> String {
    let mut h = Sha256::new();
    for p in pieces {
        h.update(p.record.encode());
    }
    hex(&h.finalize()[..8])
}

#[cfg(test)]
#[path = "repair_tests.rs"]
mod repair_tests;
