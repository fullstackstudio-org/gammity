//! The store of the shared config on a controller candidate (AD-55, task 15.3): the pure
//! [`Voter`] rules and their files under `<data_dir>/cluster/`.
//!
//! A shared revision is `(term, seq)`: the controller's term and a counter within it. The
//! controller writes a new revision in two steps, each acknowledged by a majority of the
//! candidates before the next:
//!
//! 1. **put**: the candidate stores the state (`shared-<term>-<seq>.json`, `0600`, synced)
//!    without making it current;
//! 2. **commit**: sent only to the candidates that acknowledged the put, it makes that
//!    revision the candidate's committed one (`shared.json`, synced).
//!
//! The change is acknowledged to the operator only after a majority committed it. A new
//! controller starts with **adopt**: every candidate it asks promises to refuse puts and
//! commits of older terms and answers with its committed revision; the highest committed
//! revision among a majority is the newest acknowledged one (any two majorities share a
//! candidate, and commits only move forward), and the new controller writes it again in its
//! own term before it accepts changes. A put that never reached a majority is never committed
//! and never adopted.
//!
//! The rules are a pure state machine (the [`Voter`]), so the simulation in
//! [`super::shared_sim`] runs exactly the code the routes run; [`SharedStore`] adds the files.
//! Every change of the voter is on disk before it is answered.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use gammity_config::shared::{Docs, Manifest};
use serde::{Deserialize, Serialize};

pub use crate::dto::SharedRev;

impl Ord for SharedRev {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.term, self.seq).cmp(&(other.term, other.seq))
    }
}

impl PartialOrd for SharedRev {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SharedRev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.term, self.seq)
    }
}

impl SharedRev {
    /// The generation a sealed payload of this revision is bound to.
    #[must_use]
    pub fn generation(self) -> u64 {
        self.seq
    }

    /// The kind a sealed payload of this revision is sealed as (binds the term).
    #[must_use]
    pub fn seal_kind(self) -> String {
        format!("shared-config/{}", self.term)
    }
}

/// One revision of the shared config: what the controller distributes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedState {
    /// The revision.
    pub rev: SharedRev,
    /// The controller that wrote it.
    pub controller: String,
    /// Who made the change on the controller (a user or token name), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// What is shared and by whom.
    #[serde(default)]
    pub manifest: Manifest,
    /// The documents.
    #[serde(default)]
    pub docs: Docs,
}

/// Why a candidate refused a put, commit or adopt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The term is older than one the candidate promised or saw.
    StaleTerm,
    /// The revision is not newer than the candidate's committed one.
    Stale,
    /// A commit of a revision the candidate does not hold.
    Unknown,
    /// The candidate could not write its files.
    Storage,
}

impl Refusal {
    /// The name on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StaleTerm => "stale_term",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
            Self::Storage => "storage",
        }
    }
}

/// What a candidate keeps besides the states themselves (`shared.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoterRecord {
    /// The highest term promised (by an adopt) or written in (by a put or commit).
    pub promised: u64,
    /// The committed revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<SharedRev>,
}

/// The rules of a candidate. Pure: the caller persists [`Voter::record`] (and, for a put, the
/// state) before it answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Voter {
    record: VoterRecord,
    /// The revisions whose state the candidate holds.
    held: BTreeSet<SharedRev>,
}

impl Voter {
    /// A voter with its persisted record and the revisions it holds.
    #[must_use]
    pub fn new(record: VoterRecord, held: BTreeSet<SharedRev>) -> Self {
        Self { record, held }
    }

    /// The record to persist.
    #[must_use]
    pub fn record(&self) -> &VoterRecord {
        &self.record
    }

    /// The committed revision.
    #[must_use]
    pub fn committed(&self) -> Option<SharedRev> {
        self.record.committed
    }

    /// Whether the voter holds the state of `rev`.
    #[must_use]
    pub fn holds(&self, rev: SharedRev) -> bool {
        self.held.contains(&rev)
    }

    /// A put of `rev`: accepted when its term is not older than the promise and it is newer
    /// than the committed revision.
    pub fn on_put(&mut self, rev: SharedRev) -> Result<(), Refusal> {
        if rev.term < self.record.promised {
            return Err(Refusal::StaleTerm);
        }
        if self.record.committed.is_some_and(|c| rev <= c) {
            return Err(Refusal::Stale);
        }
        self.record.promised = rev.term;
        self.held.insert(rev);
        Ok(())
    }

    /// A commit of `rev`: accepted when its term is not older than the promise and the voter
    /// holds it. A commit of an older revision than the committed one is acknowledged without
    /// effect (commits only move forward).
    pub fn on_commit(&mut self, rev: SharedRev) -> Result<(), Refusal> {
        if rev.term < self.record.promised {
            return Err(Refusal::StaleTerm);
        }
        if !self.held.contains(&rev) {
            return Err(Refusal::Unknown);
        }
        self.record.promised = rev.term;
        if self.record.committed.is_none_or(|c| rev > c) {
            self.record.committed = Some(rev);
        }
        Ok(())
    }

    /// An adopt by the controller of `term`: the voter promises to refuse older terms and
    /// answers with its committed revision.
    pub fn on_adopt(&mut self, term: u64) -> Result<Option<SharedRev>, Refusal> {
        if term < self.record.promised {
            return Err(Refusal::StaleTerm);
        }
        self.record.promised = term;
        Ok(self.record.committed)
    }

    /// Forgets the states older than the committed revision (their files can go).
    pub fn prune(&mut self) -> Vec<SharedRev> {
        let Some(committed) = self.record.committed else {
            return Vec::new();
        };
        let old: Vec<SharedRev> = self.held.range(..committed).copied().collect();
        for rev in &old {
            self.held.remove(rev);
        }
        old
    }
}

/// Whether `n` answers of `of` candidates are a majority.
#[must_use]
pub fn is_majority(n: usize, of: usize) -> bool {
    n * 2 > of
}

/// The files of the voter in `<data_dir>/cluster/`. Blocking I/O.
#[derive(Debug, Clone)]
pub struct SharedFiles {
    dir: PathBuf,
}

/// Largest state file read.
const MAX_STATE: u64 = 64 * 1024 * 1024;

impl SharedFiles {
    /// The files under `data_dir`.
    #[must_use]
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("cluster"),
        }
    }

    fn record_path(&self) -> PathBuf {
        self.dir.join("shared.json")
    }

    fn state_path(&self, rev: SharedRev) -> PathBuf {
        self.dir
            .join(format!("shared-{}-{}.json", rev.term, rev.seq))
    }

    /// Reads the record and lists the states held. A missing directory is an empty voter; a
    /// damaged record is an error (the voter must not forget a promise).
    pub fn load(&self) -> io::Result<Voter> {
        let record = match fs::read(self.record_path()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => VoterRecord::default(),
            Err(e) => return Err(e),
        };
        let mut held = BTreeSet::new();
        match fs::read_dir(&self.dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(rev) = name.to_str().and_then(parse_state_name) else {
                        continue;
                    };
                    held.insert(rev);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Voter::new(record, held))
    }

    /// Writes the record durably.
    pub fn store_record(&self, record: &VoterRecord) -> io::Result<()> {
        let bytes = serde_json::to_vec(record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_durable(&self.dir, &self.record_path(), &bytes)
    }

    /// Writes a state durably (`0600`).
    pub fn store_state(&self, state: &SharedState) -> io::Result<()> {
        let bytes =
            serde_json::to_vec(state).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_durable(&self.dir, &self.state_path(state.rev), &bytes)
    }

    /// Reads a state.
    pub fn read_state(&self, rev: SharedRev) -> io::Result<SharedState> {
        let file = File::open(self.state_path(rev))?;
        if file.metadata()?.len() > MAX_STATE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the shared state file is too large",
            ));
        }
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut io::Read::take(file, MAX_STATE), &mut bytes)?;
        let state: SharedState = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if state.rev != rev {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the shared state file names another revision",
            ));
        }
        Ok(state)
    }

    /// Removes the files of states that are no longer needed.
    pub fn remove_states(&self, revs: &[SharedRev]) {
        for rev in revs {
            let _ = fs::remove_file(self.state_path(*rev));
        }
    }
}

fn parse_state_name(name: &str) -> Option<SharedRev> {
    let rest = name.strip_prefix("shared-")?.strip_suffix(".json")?;
    let (term, seq) = rest.split_once('-')?;
    Some(SharedRev {
        term: term.parse().ok()?,
        seq: seq.parse().ok()?,
    })
}

/// Writes `bytes` to `path` (temporary file, synced, renamed, directory synced); the file is
/// readable by its owner only.
fn write_durable(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    create_private_dir(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("shared");
    let temp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rev(term: u64, seq: u64) -> SharedRev {
        SharedRev { term, seq }
    }

    #[test]
    fn the_voter_moves_forward_only() {
        let mut v = Voter::default();
        assert_eq!(v.on_commit(rev(1, 1)), Err(Refusal::Unknown));
        v.on_put(rev(1, 1)).unwrap();
        v.on_commit(rev(1, 1)).unwrap();
        assert_eq!(v.committed(), Some(rev(1, 1)));
        assert_eq!(v.on_put(rev(1, 1)), Err(Refusal::Stale));
        // A newer term fences the older one.
        assert_eq!(v.on_adopt(2), Ok(Some(rev(1, 1))));
        assert_eq!(v.on_put(rev(1, 2)), Err(Refusal::StaleTerm));
        assert_eq!(v.on_adopt(1), Err(Refusal::StaleTerm));
        v.on_put(rev(2, 1)).unwrap();
        v.on_put(rev(2, 2)).unwrap();
        v.on_commit(rev(2, 2)).unwrap();
        // A late commit of an older revision of the same term changes nothing.
        v.on_commit(rev(2, 1)).unwrap();
        assert_eq!(v.committed(), Some(rev(2, 2)));
        assert_eq!(v.prune(), vec![rev(1, 1), rev(2, 1)]);
        assert!(v.holds(rev(2, 2)));
    }

    #[test]
    fn files_round_trip_and_are_private() {
        let dir = std::env::temp_dir().join(format!("gammity-shared-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let files = SharedFiles::in_data_dir(&dir);
        let state = SharedState {
            rev: rev(3, 4),
            controller: "n1".to_owned(),
            actor: Some("ann".to_owned()),
            manifest: Manifest::default(),
            docs: Docs::new(),
        };
        files.store_state(&state).unwrap();
        files
            .store_record(&VoterRecord {
                promised: 3,
                committed: Some(rev(3, 4)),
            })
            .unwrap();
        let voter = files.load().unwrap();
        assert_eq!(voter.committed(), Some(rev(3, 4)));
        assert!(voter.holds(rev(3, 4)));
        assert_eq!(files.read_state(rev(3, 4)).unwrap(), state);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.join("cluster/shared-3-4.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        files.remove_states(&[rev(3, 4)]);
        assert!(!files.load().unwrap().holds(rev(3, 4)));
        let _ = fs::remove_dir_all(&dir);
    }
}
