//! The files of the subscriber store (AD-30): `snapshot.json` and `log.jsonl`.
//!
//! `snapshot.json` holds the whole state at sequence number `seq`; it is written to
//! `snapshot.json.tmp`, synced and renamed over the old one, so it is always complete.
//! `log.jsonl` holds the mutations after the snapshot, one per line:
//!
//! ```text
//! <crc32 of the JSON, 8 hex digits> <JSON>\n
//! {"v":1,"seq":42,"end":true,"op":{"put":{...subscriber...}}}
//! {"v":1,"seq":43,"end":true,"op":{"delete":7}}
//! ```
//!
//! A committed batch is a run of lines whose last one has `"end": true`; it is synced with one
//! `fdatasync`. Loading reads the snapshot, then applies the complete batches of the log with
//! a sequence number above the snapshot's. Reading stops at the first line that is cut off,
//! fails its CRC or does not parse: that is the tail of a write that never completed, and it
//! never held an acknowledged mutation. A snapshot or line with a newer format version is
//! refused instead of being misread.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use super::model::Subscriber;

/// The format version of the snapshot and of the log lines this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;
/// The snapshot file name.
pub const SNAPSHOT_FILE: &str = "snapshot.json";
/// The temporary snapshot file name, renamed over [`SNAPSHOT_FILE`].
pub const SNAPSHOT_TMP_FILE: &str = "snapshot.json.tmp";
/// The log file name.
pub const LOG_FILE: &str = "log.jsonl";

/// Why the store files cannot be loaded.
#[derive(Debug)]
pub enum OpenError {
    /// Reading or creating a file failed.
    Io(io::Error),
    /// The snapshot is unreadable.
    Corrupt(String),
    /// A file was written by a newer gammity.
    NewerVersion {
        /// Which file.
        file: &'static str,
        /// Its version.
        found: u32,
    },
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Corrupt(why) => write!(f, "{SNAPSHOT_FILE} is unreadable: {why}"),
            Self::NewerVersion { file, found } => write!(
                f,
                "{file} has format version {found}, this gammity reads up to {FORMAT_VERSION}: \
                 it was written by a newer release"
            ),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<io::Error> for OpenError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// One mutation in the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LogOp {
    /// Insert or replace this record.
    Put(Subscriber),
    /// Remove the record with this id.
    Delete(u64),
}

#[derive(Serialize)]
struct LineOut<'a> {
    v: u32,
    seq: u64,
    end: bool,
    op: &'a LogOp,
}

#[derive(Deserialize)]
struct LineVersion {
    v: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LineIn {
    #[allow(dead_code)]
    v: u32,
    seq: u64,
    end: bool,
    op: LogOp,
}

/// The snapshot file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotFile {
    /// [`FORMAT_VERSION`].
    pub version: u32,
    /// Sequence number of the last log line the snapshot contains.
    pub seq: u64,
    /// The next id to allocate.
    pub next_id: u64,
    /// Every subscriber, by id.
    pub subscribers: Vec<Subscriber>,
    /// Last time each subscriber was seen (Unix seconds); only written here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_seen: BTreeMap<u64, u64>,
}

#[derive(Deserialize)]
struct SnapshotVersion {
    version: u32,
}

/// All records, with the username index.
#[derive(Debug, Default, Clone)]
pub struct Records {
    /// By id.
    pub by_id: HashMap<u64, Arc<Subscriber>>,
    /// Username to id.
    pub by_username: HashMap<String, u64>,
}

impl Records {
    /// Applies one log operation.
    pub fn apply(&mut self, op: LogOp) {
        match op {
            LogOp::Put(s) => {
                let s = Arc::new(s);
                if let Some(old) = self.by_id.insert(s.id, Arc::clone(&s))
                    && old.username != s.username
                    && self.by_username.get(&old.username) == Some(&old.id)
                {
                    self.by_username.remove(&old.username);
                }
                self.by_username.insert(s.username.clone(), s.id);
            }
            LogOp::Delete(id) => {
                if let Some(old) = self.by_id.remove(&id)
                    && self.by_username.get(&old.username) == Some(&id)
                {
                    self.by_username.remove(&old.username);
                }
            }
        }
    }
}

/// What [`load`] found.
#[derive(Debug, Default)]
pub struct Loaded {
    /// The records.
    pub records: Records,
    /// The last-seen times of the snapshot.
    pub last_seen: HashMap<u64, u64>,
    /// The next id to allocate.
    pub next_id: u64,
    /// The sequence number of the last applied mutation.
    pub seq: u64,
    /// Length of the log up to the end of its last complete batch.
    pub log_len: u64,
    /// Lines in the log up to `log_len`.
    pub log_lines: u64,
    /// Bytes after `log_len` that were dropped (an incomplete tail).
    pub dropped: u64,
}

/// Loads the store in `dir` (an empty state when the files do not exist yet). Removes a
/// left-over temporary snapshot; does not change the log (see [`open_log`]).
pub fn load(dir: &Path) -> Result<Loaded, OpenError> {
    let mut loaded = Loaded {
        next_id: 1,
        ..Loaded::default()
    };
    match fs::remove_file(dir.join(SNAPSHOT_TMP_FILE)) {
        Ok(()) => tracing::warn!(
            dir = %dir.display(),
            "removed an incomplete subscriber snapshot (a compaction was interrupted)"
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    match fs::read(dir.join(SNAPSHOT_FILE)) {
        Ok(bytes) => {
            let version: SnapshotVersion =
                serde_json::from_slice(&bytes).map_err(|e| OpenError::Corrupt(e.to_string()))?;
            if version.version > FORMAT_VERSION {
                return Err(OpenError::NewerVersion {
                    file: SNAPSHOT_FILE,
                    found: version.version,
                });
            }
            let snapshot: SnapshotFile =
                serde_json::from_slice(&bytes).map_err(|e| OpenError::Corrupt(e.to_string()))?;
            loaded.seq = snapshot.seq;
            loaded.next_id = snapshot.next_id.max(1);
            for s in snapshot.subscribers {
                loaded.next_id = loaded.next_id.max(s.id.saturating_add(1));
                loaded.records.apply(LogOp::Put(s));
            }
            loaded.last_seen = snapshot.last_seen.into_iter().collect();
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let bytes = match fs::read(dir.join(LOG_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    replay(&bytes, &mut loaded)?;
    loaded
        .last_seen
        .retain(|id, _| loaded.records.by_id.contains_key(id));
    Ok(loaded)
}

/// Applies the complete batches of `bytes` above `loaded.seq`.
fn replay(bytes: &[u8], loaded: &mut Loaded) -> Result<(), OpenError> {
    let snapshot_seq = loaded.seq;
    let mut pos = 0usize;
    let mut lines = 0u64;
    let mut last_seq = snapshot_seq;
    let mut prev_line_seq = 0u64;
    let mut pending: Vec<LogOp> = Vec::new();
    let mut pending_lines = 0u64;
    while pos < bytes.len() {
        let Some(len) = bytes[pos..].iter().position(|&b| b == b'\n') else {
            break; // cut off
        };
        let Some(line) = parse_line(&bytes[pos..pos + len])? else {
            break; // damaged
        };
        if line.seq <= prev_line_seq {
            break; // out of order: not something this writer produces
        }
        prev_line_seq = line.seq;
        pos += len + 1;
        pending_lines += 1;
        if line.seq > snapshot_seq {
            pending.push(line.op);
        }
        if line.end {
            for op in pending.drain(..) {
                if let LogOp::Put(s) = &op {
                    loaded.next_id = loaded.next_id.max(s.id.saturating_add(1));
                }
                loaded.records.apply(op);
            }
            last_seq = last_seq.max(line.seq);
            lines += pending_lines;
            pending_lines = 0;
            loaded.log_len = pos as u64;
        }
    }
    loaded.seq = last_seq;
    loaded.log_lines = lines;
    loaded.dropped = bytes.len() as u64 - loaded.log_len;
    Ok(())
}

/// One line without its newline: `Ok(None)` when it is damaged, an error when it is intact
/// but newer than this build.
fn parse_line(line: &[u8]) -> Result<Option<LineIn>, OpenError> {
    if line.len() < 10 || line[8] != b' ' {
        return Ok(None);
    }
    let Some(crc) = std::str::from_utf8(&line[..8])
        .ok()
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
    else {
        return Ok(None);
    };
    let json = &line[9..];
    if gammity_ts::crc::crc32_mpeg2(json) != crc {
        return Ok(None);
    }
    let Ok(version) = serde_json::from_slice::<LineVersion>(json) else {
        return Ok(None);
    };
    if version.v > FORMAT_VERSION {
        return Err(OpenError::NewerVersion {
            file: LOG_FILE,
            found: version.v,
        });
    }
    Ok(serde_json::from_slice::<LineIn>(json).ok())
}

/// The lines of one batch, numbered from `first_seq`.
pub fn encode_batch(ops: &[LogOp], first_seq: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(ops.len() * 320);
    for (i, op) in ops.iter().enumerate() {
        let line = LineOut {
            v: FORMAT_VERSION,
            seq: first_seq + i as u64,
            end: i + 1 == ops.len(),
            op,
        };
        // Plain data always serializes.
        let json = serde_json::to_vec(&line).unwrap_or_default();
        let crc = gammity_ts::crc::crc32_mpeg2(&json);
        out.extend_from_slice(format!("{crc:08x} ").as_bytes());
        out.extend_from_slice(&json);
        out.push(b'\n');
    }
    out
}

/// Creates `dir` (mode 0700) if needed.
pub fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Options to create a file with mode 0600.
fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// Opens the log for appending, cut back to `valid_len` (dropping an incomplete tail).
pub fn open_log(dir: &Path, valid_len: u64) -> io::Result<File> {
    let path = dir.join(LOG_FILE);
    let file = private(OpenOptions::new().read(true).append(true).create(true)).open(&path)?;
    if file.metadata()?.len() != valid_len {
        file.set_len(valid_len)?;
        file.sync_data()?;
    }
    sync_dir(dir);
    Ok(file)
}

/// Writes `bytes` at the end of the log and syncs. On failure the log is cut back to
/// `len_before`; the error says whether that worked (`Err((e, true))`) or the file may now
/// end in garbage (`Err((e, false))`).
pub fn append(file: &mut File, bytes: &[u8], len_before: u64) -> Result<(), (io::Error, bool)> {
    let result = file.write_all(bytes).and_then(|()| file.sync_data());
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            let restored = file
                .set_len(len_before)
                .and_then(|()| file.sync_data())
                .is_ok();
            Err((e, restored))
        }
    }
}

/// Writes a new snapshot atomically: a temporary file, synced, renamed over the old one.
pub fn write_snapshot(dir: &Path, snapshot: &SnapshotFile) -> io::Result<()> {
    let tmp = dir.join(SNAPSHOT_TMP_FILE);
    let result = (|| {
        let mut file =
            private(OpenOptions::new().write(true).create(true).truncate(true)).open(&tmp)?;
        let mut out = io::BufWriter::with_capacity(1 << 20, &mut file);
        serde_json::to_writer(&mut out, snapshot)?;
        out.write_all(b"\n")?;
        out.flush()?;
        drop(out);
        file.sync_all()?;
        fs::rename(&tmp, dir.join(SNAPSHOT_FILE))?;
        sync_dir(dir);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Empties the log after a snapshot took over its contents.
pub fn truncate_log(file: &File) -> io::Result<()> {
    file.set_len(0)?;
    file.sync_data()
}

/// Makes a rename or a new file in `dir` durable. Best effort: not every filesystem allows
/// syncing a directory.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// The path of the store directory below the data directory.
#[must_use]
pub fn store_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("subscribers")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscribers::model::NewSubscriber;

    fn put(id: u64, name: &str) -> LogOp {
        LogOp::Put(NewSubscriber::new(name, "pw").into_subscriber(id, 1))
    }

    fn replayed(bytes: &[u8]) -> Loaded {
        let mut loaded = Loaded {
            next_id: 1,
            ..Loaded::default()
        };
        replay(bytes, &mut loaded).unwrap();
        loaded
    }

    #[test]
    fn complete_batches_are_applied_and_tails_dropped() {
        let mut log = encode_batch(&[put(1, "a")], 1);
        let first = log.len() as u64;
        log.extend(encode_batch(&[put(2, "b"), put(3, "c")], 2));
        let full = log.len();
        let loaded = replayed(&log);
        assert_eq!(loaded.records.by_id.len(), 3);
        assert_eq!(loaded.seq, 3);
        assert_eq!(loaded.next_id, 4);
        assert_eq!(loaded.log_lines, 3);
        assert_eq!(loaded.dropped, 0);
        // Any cut inside the second batch keeps exactly the first.
        for cut in first as usize..full {
            let loaded = replayed(&log[..cut]);
            assert_eq!(loaded.records.by_id.len(), 1, "cut at {cut}");
            assert_eq!(loaded.log_len, first);
            assert_eq!(loaded.dropped, cut as u64 - first);
        }
    }

    #[test]
    fn a_flipped_byte_ends_the_replay() {
        let mut log = encode_batch(&[put(1, "a")], 1);
        let first = log.len();
        log.extend(encode_batch(&[put(2, "b")], 2));
        log[first + 20] ^= 0x01;
        let loaded = replayed(&log);
        assert_eq!(loaded.records.by_id.len(), 1);
    }

    #[test]
    fn a_newer_line_is_refused() {
        let json = br#"{"v":2,"seq":1,"end":true,"op":{"delete":1}}"#;
        let mut line = format!("{:08x} ", gammity_ts::crc::crc32_mpeg2(json)).into_bytes();
        line.extend_from_slice(json);
        line.push(b'\n');
        let mut loaded = Loaded::default();
        assert!(matches!(
            replay(&line, &mut loaded),
            Err(OpenError::NewerVersion {
                file: LOG_FILE,
                found: 2
            })
        ));
    }

    #[test]
    fn lines_at_or_below_the_snapshot_are_skipped() {
        let log = encode_batch(&[put(1, "a"), LogOp::Delete(1)], 1);
        let mut loaded = Loaded {
            seq: 2,
            next_id: 1,
            ..Loaded::default()
        };
        loaded.records.apply(put(5, "e"));
        replay(&log, &mut loaded).unwrap();
        assert_eq!(loaded.records.by_id.len(), 1);
        assert!(loaded.records.by_id.contains_key(&5));
        assert_eq!(loaded.seq, 2);
        assert_eq!(loaded.log_len, log.len() as u64);
    }

    #[test]
    fn renames_and_deletes_keep_the_username_index() {
        let mut r = Records::default();
        r.apply(put(1, "a"));
        r.apply(put(1, "b"));
        assert_eq!(r.by_username.get("b"), Some(&1));
        assert!(!r.by_username.contains_key("a"));
        r.apply(LogOp::Delete(1));
        assert!(r.by_username.is_empty());
        assert!(r.by_id.is_empty());
    }
}
