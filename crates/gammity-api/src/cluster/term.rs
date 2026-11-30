//! Terms of the controller election (AD-44, task 15.2): the persisted grant record
//! (`<data_dir>/cluster/term.json`) and the fence that makes receivers refuse orders of a
//! stale controller.
//!
//! The term file is the only state the election keeps across restarts. It holds the highest
//! term this node granted (to itself or to another candidate), whom it granted it to and the
//! lease length of that grant. It is written and synced (file and directory) before a grant
//! is answered, so a restarted node never grants the same term twice.
//!
//! One process owns the file: it holds an exclusive lock on `term.lock` next to it for as
//! long as it runs (the record itself is replaced by renaming, so a lock on it would not
//! survive the first write). A second process with the same data directory, for instance one
//! started by mistake with the same node id, finds the lock taken and takes no part in the
//! election instead of sharing the record.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Largest term file accepted.
const MAX_FILE: u64 = 4096;

/// What a node granted last (the content of `term.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermRecord {
    /// Highest term granted (0: none yet).
    pub term: u64,
    /// The candidate that term was granted to (this node itself when it stood).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_to: Option<String>,
    /// The longest lease, in milliseconds, granted with that term.
    #[serde(default)]
    pub lease_ms: u64,
}

/// The term file of one node.
#[derive(Debug, Clone)]
pub struct TermFile {
    path: PathBuf,
}

impl TermFile {
    /// The term file under `data_dir` (`<data_dir>/cluster/term.json`).
    #[must_use]
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("cluster").join("term.json"),
        }
    }

    /// The path of the file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Takes the exclusive lock of the term file (`term.lock` in the same directory, created
    /// when missing) and returns its handle; the lock lasts while the handle lives. Fails when
    /// another process (or another handle in this one) holds it.
    pub fn lock(&self) -> io::Result<File> {
        let dir = self
            .path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        fs::create_dir_all(&dir)?;
        let path = dir.join("term.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(fs::TryLockError::WouldBlock) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "{} is locked by another process: two gammity processes share this data directory",
                    path.display()
                ),
            )),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Reads the record; a missing file is the empty record. A file that cannot be read or
    /// parsed is an error: the node must then not take part in the election, since it could
    /// grant a term twice.
    pub fn load(&self) -> io::Result<TermRecord> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(TermRecord::default()),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() > MAX_FILE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the term file is too large",
            ));
        }
        let mut text = String::new();
        io::Read::read_to_string(&mut io::Read::take(file, MAX_FILE), &mut text)?;
        serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Replaces the record durably: a temporary file is written and synced, renamed over the
    /// old one, and the directory is synced. Blocking. Only when this returns `Ok` may the
    /// grant it records be answered.
    pub fn store(&self, record: &TermRecord) -> io::Result<()> {
        let dir = self
            .path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        fs::create_dir_all(&dir)?;
        let temp = dir.join(format!("term.json.{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&temp)?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, &self.path)?;
            File::open(&dir)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

/// The highest controller term this node has seen, for fencing (AD-44: "a node ignores
/// orders with a term lower than the highest it has seen"). Only terms in which a controller
/// was established count (this node's own, renewals it accepted, self-claims in peer status
/// documents and orders it accepted), not the terms of failed candidacies.
#[derive(Debug, Default)]
pub struct TermFence {
    highest: AtomicU64,
}

/// An order of a controller whose term is lower than the highest this node has seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaleTerm {
    /// The term of the refused order.
    pub term: u64,
    /// The highest term seen.
    pub highest: u64,
}

impl std::fmt::Display for StaleTerm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "stale controller term {} (term {} has been seen)",
            self.term, self.highest
        )
    }
}

impl TermFence {
    /// The highest term seen (0: none).
    #[must_use]
    pub fn highest(&self) -> u64 {
        self.highest.load(Ordering::Acquire)
    }

    /// Records `term` as seen.
    pub fn observe(&self, term: u64) {
        self.highest.fetch_max(term, Ordering::AcqRel);
    }

    /// Checks the term of a controller order: refused when it is lower than the highest seen,
    /// else accepted and recorded.
    pub fn check(&self, term: u64) -> Result<(), StaleTerm> {
        let before = self.highest.fetch_max(term, Ordering::AcqRel);
        if term < before {
            Err(StaleTerm {
                term,
                highest: before,
            })
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gammity-term-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn missing_file_is_term_zero_and_records_round_trip() {
        let d = dir("rt");
        let file = TermFile::in_data_dir(&d);
        assert_eq!(file.load().unwrap(), TermRecord::default());
        let rec = TermRecord {
            term: 7,
            granted_to: Some("n1".into()),
            lease_ms: 3000,
        };
        file.store(&rec).unwrap();
        assert_eq!(file.load().unwrap(), rec);
        assert!(file.path().ends_with("cluster/term.json"));
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(d.join("cluster"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn only_one_handle_holds_the_lock() {
        let d = dir("lock");
        let file = TermFile::in_data_dir(&d);
        let held = file.lock().unwrap();
        let e = file.lock().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
        assert!(e.to_string().contains("another process"), "{e}");
        // Writes go on while the lock is held, and it is free again once released.
        file.store(&TermRecord::default()).unwrap();
        drop(held);
        let again = file.lock().unwrap();
        drop(again);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_file_is_an_error_not_term_zero() {
        let d = dir("bad");
        let file = TermFile::in_data_dir(&d);
        fs::create_dir_all(d.join("cluster")).unwrap();
        fs::write(file.path(), "{ not json").unwrap();
        assert!(file.load().is_err());
        fs::write(file.path(), vec![b' '; 10_000]).unwrap();
        assert!(file.load().is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_fence_refuses_lower_terms() {
        let fence = TermFence::default();
        assert!(fence.check(3).is_ok());
        assert!(fence.check(3).is_ok());
        fence.observe(5);
        assert_eq!(
            fence.check(4),
            Err(StaleTerm {
                term: 4,
                highest: 5
            })
        );
        assert!(fence.check(6).is_ok());
        assert_eq!(fence.highest(), 6);
        fence.observe(2);
        assert_eq!(fence.highest(), 6);
    }
}
