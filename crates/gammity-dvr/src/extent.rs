//! [`ExtentWriter`]: one extent being written.
//!
//! Write order per segment: the segment bytes to `.ts`, then the record to `.idx` (positioned
//! writes at the committed lengths, so a failed write never shifts later offsets). Both files
//! are `fdatasync`ed by [`ExtentWriter::sync`] (every 2 s by the archive writer) and when the
//! extent is sealed. Sealing appends the seal record and writes the SHA-256 of the data file to
//! the `.sum` sidecar; a sealed extent never changes again.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use sha2::{Digest, Sha256};

use crate::format::{HEADER_LEN, Header, NO_PTS, RECORD_LEN, Record, extent_name, flags};
use crate::index::ExtentInfo;

/// Largest single segment accepted (the record stores the length as `u32`).
pub const MAX_SEGMENT_LEN: usize = 1 << 30;
/// Writes are coalesced into chunks of at most this size.
const WRITE_CHUNK: usize = 1 << 20;

/// When an extent is closed and a new one started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RollPolicy {
    /// Maximum extent duration (default 600 s).
    pub max_duration_ms: i64,
    /// Maximum data size (default 1 GiB).
    pub max_bytes: u64,
}

impl Default for RollPolicy {
    fn default() -> Self {
        Self {
            max_duration_ms: 600_000,
            max_bytes: 1 << 30,
        }
    }
}

/// Paths of the files of one extent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtentPaths {
    /// The day directory.
    pub day_dir: PathBuf,
    /// The data file.
    pub ts: PathBuf,
    /// The index file.
    pub idx: PathBuf,
    /// The checksum sidecar.
    pub sum: PathBuf,
}

/// Paths of the extent named `name_secs` in the archive directory `archive_dir`.
#[must_use]
pub fn extent_paths(archive_dir: &Path, name_secs: i64) -> ExtentPaths {
    let (day, stem) = extent_name(name_secs);
    let day_dir = archive_dir.join(day);
    ExtentPaths {
        ts: day_dir.join(format!("{stem}.ts")),
        idx: day_dir.join(format!("{stem}.idx")),
        sum: day_dir.join(format!("{stem}.sum")),
        day_dir,
    }
}

/// Fields of a segment record supplied by the archive writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordInput {
    /// Archive sequence number.
    pub sequence: u64,
    /// Wall-clock start (already clamped), Unix ms.
    pub start_unix_ms: i64,
    /// PTS of the first frame.
    pub start_pts: Option<u64>,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u32,
    /// Record flags.
    pub flags: u16,
}

/// One extent being written.
#[derive(Debug)]
pub struct ExtentWriter {
    paths: ExtentPaths,
    name_secs: i64,
    header: Header,
    ts: File,
    idx: File,
    info: Option<ExtentInfo>,
    data_len: u64,
    records: u32,
    hasher: Sha256,
    /// Lengths covered by the last successful sync.
    synced: (u64, u64),
    /// A write failed half-way: the files may hold bytes past the committed lengths.
    poisoned: bool,
    /// `fdatasync` the data file before every record is written (the mirror's order).
    data_first: bool,
}

impl ExtentWriter {
    /// Creates the files of a new extent (they must not exist) and writes the header.
    pub fn create(archive_dir: &Path, name_secs: i64, header: Header) -> io::Result<Self> {
        let paths = extent_paths(archive_dir, name_secs);
        let new_day = !paths.day_dir.exists();
        create_private_dir(&paths.day_dir)?;
        let ts = create_new_private(&paths.ts)?;
        let idx = match create_new_private(&paths.idx) {
            Ok(f) => f,
            Err(e) => {
                let _ = fs::remove_file(&paths.ts);
                return Err(e);
            }
        };
        if let Err(e) = idx.write_all_at(&header.encode(), 0) {
            let _ = fs::remove_file(&paths.ts);
            let _ = fs::remove_file(&paths.idx);
            return Err(e);
        }
        // Make the new directory entries durable.
        if new_day {
            sync_dir(archive_dir)?;
        }
        sync_dir(&paths.day_dir)?;
        Ok(Self {
            paths,
            name_secs,
            header,
            ts,
            idx,
            info: None,
            data_len: 0,
            records: 0,
            hasher: Sha256::new(),
            synced: (0, 0),
            poisoned: false,
            data_first: false,
        })
    }

    /// Makes every append `fdatasync` the segment's data before its record is written, so the
    /// index never names data that a power loss could take back (the mirror copies at the
    /// pace of the source, so one sync per segment is cheap there).
    pub fn set_data_first(&mut self, on: bool) {
        self.data_first = on;
    }

    /// The extent name (Unix seconds).
    #[must_use]
    pub fn name_secs(&self) -> i64 {
        self.name_secs
    }

    /// The file paths.
    #[must_use]
    pub fn paths(&self) -> &ExtentPaths {
        &self.paths
    }

    /// Committed length of the data file.
    #[must_use]
    pub fn data_len(&self) -> u64 {
        self.data_len
    }

    /// Committed length of the index file.
    #[must_use]
    pub fn idx_len(&self) -> u64 {
        HEADER_LEN as u64 + u64::from(self.records) * RECORD_LEN as u64
    }

    /// Number of segment records.
    #[must_use]
    pub fn records(&self) -> u32 {
        self.records
    }

    /// Lengths of the data and index files covered by the last sync.
    #[must_use]
    pub fn synced_lens(&self) -> (u64, u64) {
        self.synced
    }

    /// Everything written is synced.
    #[must_use]
    pub fn is_synced(&self) -> bool {
        self.synced == (self.data_len, self.idx_len())
    }

    /// The extent table entry, once a segment was written.
    #[must_use]
    pub fn info(&self) -> Option<ExtentInfo> {
        self.info
    }

    /// True when a segment starting at `next_start_ms` must go to a new extent.
    #[must_use]
    pub fn should_roll(&self, next_start_ms: i64, policy: &RollPolicy) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        next_start_ms.saturating_sub(info.start_ms) >= policy.max_duration_ms
            || self.data_len >= policy.max_bytes
    }

    /// Appends a segment: its bytes to the data file, then its record to the index.
    /// `scratch` is a reusable buffer that coalesces small parts into larger writes.
    pub fn append_segment(
        &mut self,
        parts: &[Bytes],
        input: RecordInput,
        scratch: &mut Vec<u8>,
    ) -> io::Result<Record> {
        if self.poisoned {
            return Err(io::Error::other("extent writer failed earlier"));
        }
        let len: usize = parts.iter().map(Bytes::len).sum();
        if len == 0 || len > MAX_SEGMENT_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("segment length {len} out of range"),
            ));
        }
        let rec = Record {
            sequence: input.sequence,
            start_unix_ms: input.start_unix_ms,
            start_pts: input.start_pts.unwrap_or(NO_PTS),
            duration_90k: input.duration_90k,
            offset: self.data_len,
            len: len as u32,
            flags: input.flags & !flags::SEAL,
        };
        self.poisoned = true;
        write_parts_at(&self.ts, parts, self.data_len, scratch)?;
        if self.data_first {
            sync_file(&self.ts, false)?;
        }
        self.idx.write_all_at(&rec.encode(), self.idx_len())?;
        self.poisoned = false;
        for p in parts {
            self.hasher.update(p);
        }
        self.data_len += len as u64;
        self.records += 1;
        match &mut self.info {
            Some(i) => i.push(&rec),
            None => self.info = Some(ExtentInfo::new(self.name_secs, &self.header, &rec)),
        }
        Ok(rec)
    }

    /// `fdatasync`s both files.
    pub fn sync(&mut self) -> io::Result<()> {
        if self.is_synced() {
            return Ok(());
        }
        sync_file(&self.ts, false)?;
        sync_file(&self.idx, false)?;
        self.synced = (self.data_len, self.idx_len());
        Ok(())
    }

    /// Seals the extent: appends the seal record, syncs and writes the `.sum` sidecar.
    /// Returns `None` (and removes the files) for an extent without segments.
    pub fn seal(self) -> io::Result<Option<ExtentInfo>> {
        if self.poisoned {
            return self.abandon();
        }
        let Some(mut info) = self.info else {
            drop_files(&self.paths);
            return Ok(None);
        };
        let seal = Record::seal(
            self.records,
            self.data_len,
            info.last_seq,
            info.end_ms,
            info.summary_flags(),
        );
        self.idx.write_all_at(&seal.encode(), self.idx_len())?;
        sync_file(&self.ts, false)?;
        sync_file(&self.idx, false)?;
        let digest = self.hasher.finalize();
        write_sum(&self.paths, &digest)?;
        info.set_sealed();
        Ok(Some(info))
    }

    /// Closes an extent after a failed write: cuts both files back to the committed lengths
    /// and seals what was committed (recomputing the checksum from the file).
    pub fn abandon(self) -> io::Result<Option<ExtentInfo>> {
        let (ts_len, idx_len) = (self.data_len, self.idx_len());
        let paths = self.paths.clone();
        let name = self.name_secs;
        drop(self);
        let ts = OpenOptions::new().write(true).open(&paths.ts)?;
        ts.set_len(ts_len)?;
        let idx = OpenOptions::new().write(true).open(&paths.idx)?;
        idx.set_len(idx_len)?;
        drop((ts, idx));
        let dir = paths
            .day_dir
            .parent()
            .ok_or_else(|| io::Error::other("extent without archive directory"))?
            .to_path_buf();
        crate::recover::recover_extent(&dir, name)
    }
}

/// Writes `parts` contiguously at `offset`, coalescing small parts through `scratch`.
fn write_parts_at(
    f: &File,
    parts: &[Bytes],
    mut offset: u64,
    scratch: &mut Vec<u8>,
) -> io::Result<()> {
    scratch.clear();
    for p in parts {
        if p.len() >= WRITE_CHUNK {
            if !scratch.is_empty() {
                f.write_all_at(scratch, offset)?;
                offset += scratch.len() as u64;
                scratch.clear();
            }
            f.write_all_at(p, offset)?;
            offset += p.len() as u64;
            continue;
        }
        if scratch.len() + p.len() > WRITE_CHUNK {
            f.write_all_at(scratch, offset)?;
            offset += scratch.len() as u64;
            scratch.clear();
        }
        scratch.extend_from_slice(p);
    }
    if !scratch.is_empty() {
        f.write_all_at(scratch, offset)?;
        scratch.clear();
    }
    Ok(())
}

/// Writes the `.sum` sidecar (`sha256sum` format) through a temporary file and a rename.
pub(crate) fn write_sum(paths: &ExtentPaths, digest: &[u8]) -> io::Result<()> {
    let mut line = String::with_capacity(100);
    for b in digest {
        line.push_str(&format!("{b:02x}"));
    }
    line.push_str("  ");
    line.push_str(
        &paths
            .ts
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    line.push('\n');
    write_file_atomic(&paths.sum, line.as_bytes())
}

/// Writes a small file atomically: temporary file (0600), `fsync`, rename, directory `fsync`.
pub(crate) fn write_file_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    {
        let mut f = create_new_private(&tmp)?;
        f.write_all(data)?;
        sync_file(&f, true)?;
    }
    fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        sync_dir(dir)?;
    }
    Ok(())
}

/// Creates a directory (and missing parents) with mode 0700.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Creates a new file with mode 0600, failing if it exists.
pub(crate) fn create_new_private(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// `fsync`s a directory so new or renamed entries in it are durable.
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    sync_file(&File::open(path)?, true)
}

#[cfg(test)]
thread_local! {
    /// Tests that simulate crashes skip the (slow, irrelevant there) syncs on their thread.
    pub(crate) static SKIP_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `fdatasync` (or `fsync` with `all`).
pub(crate) fn sync_file(f: &File, all: bool) -> io::Result<()> {
    #[cfg(test)]
    if SKIP_SYNC.with(std::cell::Cell::get) {
        return Ok(());
    }
    if all { f.sync_all() } else { f.sync_data() }
}

/// Removes the files of an extent (best effort, missing files are fine).
pub(crate) fn drop_files(paths: &ExtentPaths) {
    for p in [&paths.ts, &paths.idx, &paths.sum] {
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::stream_hash;
    use crate::index::read_index;
    use crate::testing::TempDir;

    fn input(seq: u64, start: i64) -> RecordInput {
        RecordInput {
            sequence: seq,
            start_unix_ms: start,
            start_pts: Some(seq * 540_000),
            duration_90k: 540_000,
            flags: flags::KEYFRAME,
        }
    }

    #[test]
    fn append_seal_and_read_back() {
        let tmp = TempDir::new("extent");
        let mut scratch = Vec::new();
        let h = Header::new(stream_hash("s"), 1_000_000);
        let mut w = ExtentWriter::create(tmp.path(), 1000, h).expect("create");
        let parts = vec![Bytes::from(vec![1u8; 188]), Bytes::from(vec![2u8; 376])];
        let r1 = w
            .append_segment(&parts, input(7, 1_000_000), &mut scratch)
            .expect("append");
        let r2 = w
            .append_segment(&parts, input(8, 1_006_000), &mut scratch)
            .expect("append");
        assert_eq!((r1.offset, r2.offset, r2.len), (0, 564, 564));
        assert!(!w.is_synced());
        w.sync().expect("sync");
        assert!(w.is_synced());
        assert!(w.should_roll(1_600_000, &RollPolicy::default()));
        assert!(!w.should_roll(1_599_999, &RollPolicy::default()));
        let paths = w.paths().clone();
        let info = w.seal().expect("seal").expect("info");
        assert!(info.sealed());
        assert_eq!((info.first_seq, info.last_seq, info.records), (7, 8, 2));
        assert_eq!(
            (info.start_ms, info.end_ms, info.data_len),
            (1_000_000, 1_012_000, 1128)
        );

        let recs = read_index(&paths.idx).expect("index");
        assert_eq!(recs, vec![r1, r2]);
        let data = fs::read(&paths.ts).expect("ts");
        assert_eq!(data.len(), 1128);
        let sum = fs::read_to_string(&paths.sum).expect("sum");
        let hex: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(sum, format!("{hex}  001640.ts\n"));
        assert_eq!(
            fs::metadata(&paths.idx).expect("meta").len(),
            (HEADER_LEN + 3 * RECORD_LEN) as u64
        );

        use std::os::unix::fs::PermissionsExt;
        for p in [&paths.ts, &paths.idx, &paths.sum] {
            assert_eq!(
                fs::metadata(p).expect("meta").permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            fs::metadata(&paths.day_dir)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[test]
    fn empty_extent_is_removed_on_seal() {
        let tmp = TempDir::new("extent-empty");
        let w = ExtentWriter::create(tmp.path(), 5, Header::new(1, 5000)).expect("create");
        let paths = w.paths().clone();
        assert_eq!(w.seal().expect("seal"), None);
        assert!(!paths.ts.exists() && !paths.idx.exists());
    }

    #[test]
    fn create_refuses_existing_files() {
        let tmp = TempDir::new("extent-exists");
        let _w = ExtentWriter::create(tmp.path(), 5, Header::new(1, 5000)).expect("create");
        assert!(ExtentWriter::create(tmp.path(), 5, Header::new(1, 5000)).is_err());
    }

    #[test]
    fn size_roll() {
        let tmp = TempDir::new("extent-roll");
        let mut scratch = Vec::new();
        let mut w = ExtentWriter::create(tmp.path(), 5, Header::new(1, 5000)).expect("create");
        let policy = RollPolicy {
            max_duration_ms: 600_000,
            max_bytes: 1000,
        };
        let parts = vec![Bytes::from(vec![0u8; 940])];
        w.append_segment(&parts, input(1, 5000), &mut scratch)
            .expect("append");
        assert!(!w.should_roll(6000, &policy));
        w.append_segment(&parts, input(2, 6000), &mut scratch)
            .expect("append");
        assert!(w.should_roll(7000, &policy));
    }

    #[test]
    fn coalesced_writes_are_contiguous() {
        let tmp = TempDir::new("extent-chunks");
        let f = create_new_private(&tmp.path().join("f")).expect("file");
        let mut scratch = Vec::new();
        let mut parts = Vec::new();
        let mut expect = Vec::new();
        for i in 0..50u32 {
            let len = if i % 7 == 0 {
                WRITE_CHUNK + 13
            } else {
                1000 + i as usize * 3000
            };
            let p: Vec<u8> = (0..len).map(|j| (j as u32 ^ i) as u8).collect();
            expect.extend_from_slice(&p);
            parts.push(Bytes::from(p));
        }
        write_parts_at(&f, &parts, 0, &mut scratch).expect("write");
        assert_eq!(fs::read(tmp.path().join("f")).expect("read"), expect);
    }
}
