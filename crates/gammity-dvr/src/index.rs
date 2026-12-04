//! The in-memory extent table of an archive and the cache of decoded extent indexes.
//!
//! Only the extent table (about 64 bytes per extent) and the records of the extent being
//! written stay in memory; the records of sealed extents are read on demand and kept in a small
//! LRU per archive.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use bytes::Bytes;

use crate::extent::extent_paths;
use crate::format::{self, FormatError, HEADER_LEN, Header, MAX_INDEX_LEN, RECORD_LEN, Record};
use crate::retention::RetentionConfig;

/// One segment handed to the archive (built by the recorder from a cutter segment).
#[derive(Debug, Clone, Default)]
pub struct SegmentData {
    /// The data: whole TS packets, PAT+PMT first.
    pub parts: Vec<Bytes>,
    /// Total length of `parts`.
    pub len: usize,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u64,
    /// PTS of the first frame, if known.
    pub start_pts: Option<u64>,
    /// The segment starts a new timeline.
    pub discontinuity: bool,
    /// The segment starts with a video keyframe.
    pub keyframe: bool,
}

impl SegmentData {
    /// A segment made of `parts` lasting `duration_90k` ticks.
    #[must_use]
    pub fn new(parts: Vec<Bytes>, duration_90k: u64) -> Self {
        let len = parts.iter().map(Bytes::len).sum();
        Self {
            parts,
            len,
            duration_90k,
            ..Self::default()
        }
    }
}

/// Size of a `.sum` sidecar: 64 hex digits, two spaces, `HHMMSS.ts`, newline.
const SUM_LEN: u64 = 64 + 2 + 9 + 1;

const EXT_SEALED: u16 = 1;
const EXT_GAPS: u16 = 2;
const EXT_DISCONTINUITY: u16 = 4;
const EXT_IMPORTED: u16 = 8;

/// One extent in the extent table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtentInfo {
    /// The name of the extent (Unix seconds; day directory + `HHMMSS`).
    pub name_secs: i64,
    /// Start of the first segment, Unix ms.
    pub start_ms: i64,
    /// End of the last segment, Unix ms.
    pub end_ms: i64,
    /// Sequence of the first segment.
    pub first_seq: u64,
    /// Sequence of the last segment.
    pub last_seq: u64,
    /// Length of the data file.
    pub data_len: u64,
    /// Number of segment records.
    pub records: u32,
    flags: u16,
}

impl ExtentInfo {
    pub(crate) fn new(name_secs: i64, header: &Header, first: &Record) -> Self {
        let mut flags = 0;
        if header.imported() {
            flags |= EXT_IMPORTED;
        }
        let mut info = Self {
            name_secs,
            start_ms: first.start_unix_ms,
            end_ms: first.end_unix_ms(),
            first_seq: first.sequence,
            last_seq: first.sequence,
            data_len: first.data_end(),
            records: 1,
            flags,
        };
        info.note_flags(first.flags);
        info
    }

    /// The info of a sealed extent from its header, first record and seal record.
    pub(crate) fn from_seal(
        name_secs: i64,
        header: &Header,
        first: &Record,
        seal: &Record,
    ) -> Self {
        let mut info = Self::new(name_secs, header, first);
        info.end_ms = seal.start_unix_ms.max(info.end_ms);
        info.last_seq = seal.sequence;
        info.data_len = seal.offset;
        info.records = seal.len;
        info.note_flags(seal.flags);
        info.set_sealed();
        info
    }

    /// Extends the info with the next record of the extent.
    pub(crate) fn push(&mut self, r: &Record) {
        self.end_ms = self.end_ms.max(r.end_unix_ms());
        self.last_seq = r.sequence;
        self.data_len = r.data_end();
        self.records += 1;
        self.note_flags(r.flags);
    }

    fn note_flags(&mut self, f: u16) {
        if f & format::flags::GAP_BEFORE != 0 {
            self.flags |= EXT_GAPS;
        }
        if f & format::flags::DISCONTINUITY != 0 {
            self.flags |= EXT_DISCONTINUITY;
        }
    }

    pub(crate) fn set_sealed(&mut self) {
        self.flags |= EXT_SEALED;
    }

    /// The summary bits for the seal record.
    pub(crate) fn summary_flags(&self) -> u16 {
        let mut f = 0;
        if self.has_gaps() {
            f |= format::flags::GAP_BEFORE;
        }
        if self.flags & EXT_DISCONTINUITY != 0 {
            f |= format::flags::DISCONTINUITY;
        }
        f
    }

    /// The extent is sealed (immutable).
    #[must_use]
    pub fn sealed(&self) -> bool {
        self.flags & EXT_SEALED != 0
    }

    /// Some record of the extent has the gap flag.
    #[must_use]
    pub fn has_gaps(&self) -> bool {
        self.flags & EXT_GAPS != 0
    }

    /// Some record of the extent starts a new timeline (the discontinuity flag).
    #[must_use]
    pub fn has_discontinuities(&self) -> bool {
        self.flags & EXT_DISCONTINUITY != 0
    }

    /// The extent was imported.
    #[must_use]
    pub fn imported(&self) -> bool {
        self.flags & EXT_IMPORTED != 0
    }

    /// Bytes on disk (data, index and checksum sidecar).
    #[must_use]
    pub fn disk_bytes(&self) -> u64 {
        let idx = HEADER_LEN as u64
            + (u64::from(self.records) + u64::from(self.sealed())) * RECORD_LEN as u64;
        self.data_len + idx + if self.sealed() { SUM_LEN } else { 0 }
    }

    /// Recorded duration (end - start) in milliseconds.
    #[must_use]
    pub fn duration_ms(&self) -> i64 {
        (self.end_ms - self.start_ms).max(0)
    }
}

/// The extent being written, with its records in memory.
#[derive(Debug, Clone)]
pub(crate) struct ActiveExtent {
    pub(crate) info: ExtentInfo,
    pub(crate) records: Vec<Record>,
}

/// The extent table of one archive.
#[derive(Debug, Default)]
pub(crate) struct ArchiveIndex {
    /// Sealed extents, ordered by name (and time).
    pub(crate) sealed: Vec<ExtentInfo>,
    /// The extent being written, newer than all sealed extents.
    pub(crate) active: Option<ActiveExtent>,
}

impl ArchiveIndex {
    pub(crate) fn from_sealed(mut sealed: Vec<ExtentInfo>) -> Self {
        sealed.sort_by_key(|e| e.name_secs);
        Self {
            sealed,
            active: None,
        }
    }

    /// All extents, oldest first (the active one last).
    pub(crate) fn all(&self) -> impl Iterator<Item = &ExtentInfo> {
        self.sealed
            .iter()
            .chain(self.active.as_ref().map(|a| &a.info))
    }

    pub(crate) fn last(&self) -> Option<&ExtentInfo> {
        self.active
            .as_ref()
            .map(|a| &a.info)
            .or_else(|| self.sealed.last())
    }

    pub(crate) fn total_bytes(&self) -> u64 {
        self.all().map(ExtentInfo::disk_bytes).sum()
    }
}

/// A tiny LRU keyed by extent name.
#[derive(Debug)]
pub(crate) struct Lru {
    cap: usize,
    entries: Vec<(i64, Arc<[Record]>)>,
}

impl Lru {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: Vec::new(),
        }
    }

    pub(crate) fn get(&mut self, key: i64) -> Option<Arc<[Record]>> {
        let pos = self.entries.iter().position(|(k, _)| *k == key)?;
        let e = self.entries.remove(pos);
        let v = Arc::clone(&e.1);
        self.entries.push(e);
        Some(v)
    }

    pub(crate) fn insert(&mut self, key: i64, v: Arc<[Record]>) {
        self.remove(key);
        if self.entries.len() >= self.cap {
            self.entries.remove(0);
        }
        self.entries.push((key, v));
    }

    pub(crate) fn remove(&mut self, key: i64) {
        self.entries.retain(|(k, _)| *k != key);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// State of one archive shared by its writer, its readers and the janitor.
///
/// Lock order: `dir` before `index` before `cache`.
#[derive(Debug)]
pub(crate) struct ArchiveShared {
    pub(crate) name: RwLock<String>,
    pub(crate) dir: RwLock<PathBuf>,
    pub(crate) stream_hash: u64,
    pub(crate) index: RwLock<ArchiveIndex>,
    pub(crate) cache: Mutex<Lru>,
    pub(crate) retention: RwLock<RetentionConfig>,
    /// Discontinuity counts of sealed extents (by extent name), for the discontinuity
    /// sequence of sliding playlists. Sealed extents never change, so an entry stays valid.
    pub(crate) disc_counts: Mutex<std::collections::HashMap<i64, ExtentDiscontinuities>>,
    /// The SHA-256 (hex) of sealed extents by name, read from their `.sum` once (the extent
    /// list of the mirror protocol). Removed with the extent.
    pub(crate) digests: Mutex<std::collections::HashMap<i64, String>>,
    /// Where the extents this archive's writer seals are announced (set by the manager).
    pub(crate) sealed: std::sync::OnceLock<Arc<crate::sealed::SealedHub>>,
}

/// The discontinuities of a sealed extent: the flags of its first record (discontinuity, and
/// the gap flag, which an imported extent right before it cancels: [`gap_flag`]), and how many
/// of the other records start a discontinuity (flag, sequence jump or time hole).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtentDiscontinuities {
    pub(crate) first_disc: bool,
    pub(crate) first_gap: bool,
    pub(crate) internal: u64,
}

/// Whether record `r` says data are missing before it. The gap flag of the first record of an
/// extent is about what preceded it when it was written: when an extent imported by the gap
/// repair (task 15L.10) now lies right before it, the hole it marked was filled, and only the
/// time between the two (checked by the callers) can still be a gap.
pub(crate) fn gap_flag(r: &Record, first_after_import: bool) -> bool {
    r.flags & format::flags::GAP_BEFORE != 0 && !first_after_import
}

impl ArchiveShared {
    pub(crate) fn new(
        name: &str,
        dir: PathBuf,
        index: ArchiveIndex,
        retention: RetentionConfig,
        cache_extents: usize,
    ) -> Self {
        Self {
            name: RwLock::new(name.to_owned()),
            dir: RwLock::new(dir),
            stream_hash: format::stream_hash(name),
            index: RwLock::new(index),
            cache: Mutex::new(Lru::new(cache_extents)),
            retention: RwLock::new(retention),
            disc_counts: Mutex::default(),
            digests: Mutex::default(),
            sealed: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn dir(&self) -> PathBuf {
        read(&self.dir).clone()
    }

    pub(crate) fn name(&self) -> String {
        read(&self.name).clone()
    }

    /// The records of an extent: from memory for the active extent, else from the cache or
    /// the index file. `None` when the extent vanished (deleted concurrently).
    pub(crate) fn records(&self, info: &ExtentInfo) -> io::Result<Option<Arc<[Record]>>> {
        {
            let idx = read(&self.index);
            if let Some(a) = &idx.active
                && a.info.name_secs == info.name_secs
            {
                return Ok(Some(Arc::from(a.records.as_slice())));
            }
            if !idx.sealed.iter().any(|e| e.name_secs == info.name_secs) {
                return Ok(None);
            }
        }
        if let Some(r) = lock(&self.cache).get(info.name_secs) {
            return Ok(Some(r));
        }
        let path = extent_paths(&self.dir(), info.name_secs).idx;
        let recs = match read_index(&path) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let recs: Arc<[Record]> = Arc::from(recs);
        // Only cache it if the extent still exists (the janitor may have removed it meanwhile).
        let still = read(&self.index)
            .sealed
            .iter()
            .any(|e| e.name_secs == info.name_secs);
        if still {
            lock(&self.cache).insert(info.name_secs, Arc::clone(&recs));
        }
        Ok(Some(recs))
    }
}

/// Result of scanning the records of an index.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// The valid segment records (a consistent prefix).
    pub(crate) records: Vec<Record>,
    /// The seal record, if the prefix ends with a valid one.
    pub(crate) seal: Option<Record>,
    /// Records (or partial records) after the valid prefix.
    pub(crate) dropped: usize,
}

impl Scan {
    /// Length of the index file covering the valid prefix (header included).
    pub(crate) fn idx_len(&self) -> u64 {
        (HEADER_LEN + (self.records.len() + usize::from(self.seal.is_some())) * RECORD_LEN) as u64
    }

    /// Length of the data file covered by the valid prefix.
    pub(crate) fn data_len(&self) -> u64 {
        self.records.last().map_or(0, Record::data_end)
    }
}

/// Scans the records after the header (`body`), keeping the longest consistent prefix: valid
/// CRC, contiguous offsets starting at 0, non-empty segments inside `data_len`, increasing
/// sequence, non-decreasing start time, and at most one seal record (the last).
pub(crate) fn scan_records(body: &[u8], data_len: u64) -> Scan {
    let mut scan = Scan::default();
    let mut expected_offset = 0u64;
    let mut chunks = body.chunks(RECORD_LEN);
    let total = body.len().div_ceil(RECORD_LEN);
    for (i, chunk) in chunks.by_ref().enumerate() {
        let Ok(r) = Record::decode(chunk) else {
            scan.dropped = total - i;
            return scan;
        };
        if r.is_seal() {
            let ok = u64::from(r.len) == scan.records.len() as u64
                && r.offset == expected_offset
                && r.offset <= data_len
                && !scan.records.is_empty();
            if ok {
                scan.seal = Some(r);
                scan.dropped = total - i - 1;
            } else {
                scan.dropped = total - i;
            }
            return scan;
        }
        let ok = r.offset == expected_offset
            && r.len > 0
            && r.data_end() <= data_len
            && scan
                .records
                .last()
                .is_none_or(|p| r.sequence > p.sequence && r.start_unix_ms >= p.start_unix_ms);
        if !ok {
            scan.dropped = total - i;
            return scan;
        }
        expected_offset = r.data_end();
        scan.records.push(r);
    }
    scan
}

/// Reads the index of a sealed extent and returns its segment records.
pub(crate) fn read_index(path: &Path) -> io::Result<Vec<Record>> {
    let f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len > MAX_INDEX_LEN {
        return Err(invalid(format!(
            "{}: index too large ({len} bytes)",
            path.display()
        )));
    }
    let mut buf = Vec::with_capacity(len as usize);
    f.take(MAX_INDEX_LEN).read_to_end(&mut buf)?;
    Header::decode(&buf).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    let scan = scan_records(&buf[HEADER_LEN..], u64::MAX);
    Ok(scan.records)
}

pub(crate) fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl From<FormatError> for io::Error {
    fn from(e: FormatError) -> Self {
        invalid(e.to_string())
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn read<T>(m: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn write<T>(m: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::flags;

    fn rec(seq: u64, start: i64, offset: u64, len: u32) -> Record {
        Record {
            sequence: seq,
            start_unix_ms: start,
            start_pts: 0,
            duration_90k: 90_000,
            offset,
            len,
            flags: 0,
        }
    }

    #[test]
    fn scan_keeps_the_consistent_prefix() {
        let mut body = Vec::new();
        body.extend_from_slice(&rec(1, 0, 0, 10).encode());
        body.extend_from_slice(&rec(2, 1000, 10, 10).encode());
        body.extend_from_slice(&rec(3, 2000, 25, 10).encode()); // offset hole
        let s = scan_records(&body, 100);
        assert_eq!(s.records.len(), 2);
        assert_eq!(s.dropped, 1);
        assert_eq!(s.data_len(), 20);

        // Outside the data file.
        let s = scan_records(&body[..128], 15);
        assert_eq!(s.records.len(), 1);

        // Sequence must increase.
        let mut body = Vec::new();
        body.extend_from_slice(&rec(5, 0, 0, 10).encode());
        body.extend_from_slice(&rec(5, 0, 10, 10).encode());
        assert_eq!(scan_records(&body, 100).records.len(), 1);

        // Seal ends the scan; anything after it is dropped.
        let mut body = Vec::new();
        body.extend_from_slice(&rec(1, 0, 0, 10).encode());
        body.extend_from_slice(&Record::seal(1, 10, 1, 1000, 0).encode());
        body.extend_from_slice(&rec(2, 1000, 10, 10).encode());
        let s = scan_records(&body, 100);
        assert!(s.seal.is_some());
        assert_eq!(s.dropped, 1);
        assert_eq!(s.idx_len(), (HEADER_LEN + 128) as u64);

        // A seal with the wrong count is not a seal.
        let mut body = Vec::new();
        body.extend_from_slice(&rec(1, 0, 0, 10).encode());
        body.extend_from_slice(&Record::seal(2, 10, 1, 1000, flags::GAP_BEFORE).encode());
        let s = scan_records(&body, 100);
        assert!(s.seal.is_none());
        assert_eq!(s.records.len(), 1);

        // Partial trailing record.
        let mut body = rec(1, 0, 0, 10).encode().to_vec();
        body.extend_from_slice(&[1, 2, 3]);
        let s = scan_records(&body, 100);
        assert_eq!((s.records.len(), s.dropped), (1, 1));
    }

    #[test]
    fn lru_evicts_the_least_recent() {
        let mut l = Lru::new(2);
        let v: Arc<[Record]> = Arc::from(Vec::new());
        l.insert(1, Arc::clone(&v));
        l.insert(2, Arc::clone(&v));
        assert!(l.get(1).is_some());
        l.insert(3, v);
        assert!(l.get(2).is_none());
        assert!(l.get(1).is_some());
        assert!(l.get(3).is_some());
    }
}
