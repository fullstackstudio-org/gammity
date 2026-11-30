//! The status file of an update started from the API (AD-73): written by the API service
//! (`requested`) and by the root helper (every later state), read by `GET /system/update`.
//!
//! Files are always replaced through a fresh temporary file (`create_new`, so an existing file
//! or symlink of that name is never followed) and a rename, so a reader sees either the old or
//! the new content.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Result, UpdateError};

/// Version of the status file format.
pub const STATUS_FORMAT: u32 = 1;

/// Name of the status file inside the update directory.
pub const STATUS_FILE: &str = "status.json";

/// Largest status file that is read.
pub const MAX_STATUS_BYTES: u64 = 64 * 1024;

/// At most this many log lines are kept in the status file.
pub const MAX_LOG_LINES: usize = 50;

/// A non-final state older than this counts as abandoned (the helper died or never ran).
pub const STALE_AFTER_MS: u64 = 20 * 60 * 1000;

/// Where an update started from the API stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// Nothing was requested yet.
    Idle,
    /// The API wrote a request; the helper has not picked it up yet.
    Requested,
    /// The helper is downloading the release.
    Downloading,
    /// The helper is checking the signature and the checksum.
    Verifying,
    /// The helper is replacing the binary.
    Installing,
    /// The helper restarted the service and waits for it to become healthy.
    Restarting,
    /// The new version runs and is healthy.
    Done,
    /// The new version did not become healthy; the previous binary was put back.
    RolledBack,
    /// The update failed before the binary was replaced (or the rollback failed too).
    Failed,
}

impl UpdateState {
    /// Whether the state ends an update.
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::Idle | Self::Done | Self::RolledBack | Self::Failed
        )
    }

    /// Whether `self` may be followed by `next`.
    #[must_use]
    pub fn can_become(self, next: Self) -> bool {
        use UpdateState::{
            Done, Downloading, Failed, Installing, Requested, Restarting, RolledBack, Verifying,
        };
        if self.is_final() {
            // A new update starts with a request (written by the API, or by the helper when the
            // API's own status write was lost), or fails at once when the request is invalid.
            return matches!(next, Requested | Failed);
        }
        matches!(
            (self, next),
            (_, Failed)
                | (Requested, Downloading)
                | (Downloading, Verifying)
                | (Verifying, Installing)
                | (Installing, Restarting)
                | (Restarting, Done | RolledBack)
        )
    }
}

/// The status file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateStatusFile {
    /// [`STATUS_FORMAT`].
    pub format: u32,
    /// Where the update stands.
    pub state: UpdateState,
    /// Id of the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Who asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The version that ran when the update started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The version asked for (`latest` until it is resolved, then the tag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Why it failed or was rolled back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When it was asked, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at_ms: Option<u64>,
    /// When the helper started, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    /// When it reached a final state, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    /// Last change, Unix milliseconds.
    pub updated_at_ms: u64,
    /// What the helper did, oldest first (at most [`MAX_LOG_LINES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<String>,
}

impl UpdateStatusFile {
    /// A status in `state` at `now_ms` with nothing else known.
    #[must_use]
    pub fn new(state: UpdateState, now_ms: u64) -> Self {
        Self {
            format: STATUS_FORMAT,
            state,
            id: None,
            actor: None,
            from: None,
            to: None,
            error: None,
            requested_at_ms: None,
            started_at_ms: None,
            finished_at_ms: None,
            updated_at_ms: now_ms,
            log: Vec::new(),
        }
    }

    /// Moves to `next` (when the transition is allowed) and appends `line` to the log.
    ///
    /// # Errors
    ///
    /// [`UpdateError::Invalid`] for a transition [`UpdateState::can_become`] refuses; the status
    /// is unchanged then.
    pub fn advance(&mut self, next: UpdateState, line: &str, now_ms: u64) -> Result<()> {
        if !self.state.can_become(next) {
            return Err(UpdateError::Invalid(format!(
                "an update cannot go from {:?} to {next:?}",
                self.state
            )));
        }
        self.state = next;
        self.updated_at_ms = now_ms;
        if next.is_final() {
            self.finished_at_ms = Some(now_ms);
        }
        self.push_log(line);
        Ok(())
    }

    /// Appends a line to the log (dropping the oldest beyond [`MAX_LOG_LINES`]).
    pub fn push_log(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        self.log.push(crate::request::printable(line, 300));
        if self.log.len() > MAX_LOG_LINES {
            let excess = self.log.len() - MAX_LOG_LINES;
            self.log.drain(..excess);
        }
    }

    /// Whether an update is under way at `now_ms`: a non-final state that changed within
    /// [`STALE_AFTER_MS`].
    #[must_use]
    pub fn in_progress(&self, now_ms: u64) -> bool {
        !self.state.is_final() && self.updated_at_ms.saturating_add(STALE_AFTER_MS) >= now_ms
    }
}

/// What the helper does once the new binary was installed and the service restarted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterRestart {
    /// The new version is healthy: the update is done.
    Done,
    /// The new version is not healthy and the previous binary is there: put it back.
    RollBack,
    /// The new version is not healthy and there is nothing to go back to.
    Fail,
}

/// The rollback decision after the health wait.
#[must_use]
pub fn after_restart(healthy: bool, backup_exists: bool) -> AfterRestart {
    match (healthy, backup_exists) {
        (true, _) => AfterRestart::Done,
        (false, true) => AfterRestart::RollBack,
        (false, false) => AfterRestart::Fail,
    }
}

/// The final state after a rollback: `rolled_back` when the previous binary was restored
/// (whether or not it came up healthy, which the log says), `failed` when even restoring it
/// failed.
#[must_use]
pub fn after_rollback(restored: bool) -> UpdateState {
    if restored {
        UpdateState::RolledBack
    } else {
        UpdateState::Failed
    }
}

/// Creates `dir` (mode 0750) when it does not exist.
///
/// # Errors
///
/// [`UpdateError::Io`] when it cannot be created or is not a directory.
pub fn ensure_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(UpdateError::Io(format!(
                "{} exists but is not a directory",
                dir.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(UpdateError::Io(format!(
                "cannot read {}: {e}",
                dir.display()
            )));
        }
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o750);
    }
    builder
        .create(dir)
        .map_err(|e| UpdateError::Io(format!("cannot create {}: {e}", dir.display())))
}

/// Replaces `path` with `bytes` (file mode `mode`) through a new temporary file in the same
/// directory and a rename.
///
/// # Errors
///
/// [`UpdateError::Io`] when the directory is not writable.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| UpdateError::Io(format!("{} has no directory", path.display())))?;
    let name = path
        .file_name()
        .ok_or_else(|| UpdateError::Io(format!("{} has no file name", path.display())))?
        .to_string_lossy()
        .into_owned();
    let mut last_err = None;
    for attempt in 0..8u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let tmp = dir.join(format!(
            ".{name}.tmp-{}-{nanos}-{attempt}",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = match options.open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => {
                return Err(UpdateError::Io(format!(
                    "cannot create {}: {e}",
                    tmp.display()
                )));
            }
        };
        let result = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            #[cfg(unix)]
            {
                // The umask may have removed bits from `mode`.
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)
        })();
        return result.map_err(|e| {
            let _ = fs::remove_file(&tmp);
            UpdateError::Io(format!("cannot write {}: {e}", path.display()))
        });
    }
    Err(UpdateError::Io(format!(
        "cannot create a temporary file next to {}: {}",
        path.display(),
        last_err.map_or_else(String::new, |e| e.to_string())
    )))
}

/// Writes `status` to `<dir>/status.json` (mode 0644).
///
/// # Errors
///
/// [`UpdateError::Io`] when it cannot be written.
pub fn write_status(dir: &Path, status: &UpdateStatusFile) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(status)
        .map_err(|e| UpdateError::Io(format!("cannot encode the status: {e}")))?;
    write_atomic(&dir.join(STATUS_FILE), &bytes, 0o644)
}

/// Reads `<dir>/status.json`; `None` when there is none.
///
/// # Errors
///
/// [`UpdateError::Invalid`] when it is too large or not a status file; [`UpdateError::Io`]
/// when it cannot be read.
pub fn read_status(dir: &Path) -> Result<Option<UpdateStatusFile>> {
    let path = dir.join(STATUS_FILE);
    let file = match fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(UpdateError::Io(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATUS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| UpdateError::Io(format!("cannot read {}: {e}", path.display())))?;
    if bytes.len() as u64 > MAX_STATUS_BYTES {
        return Err(UpdateError::Invalid(format!(
            "{} is larger than {MAX_STATUS_BYTES} bytes",
            path.display()
        )));
    }
    let status: UpdateStatusFile = serde_json::from_slice(&bytes)
        .map_err(|e| UpdateError::Invalid(format!("{} is not valid: {e}", path.display())))?;
    if status.format != STATUS_FORMAT {
        return Err(UpdateError::Invalid(format!(
            "{} has the unsupported format {}",
            path.display(),
            status.format
        )));
    }
    Ok(Some(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use UpdateState::*;

    #[test]
    fn transitions() {
        let path = [
            Requested,
            Downloading,
            Verifying,
            Installing,
            Restarting,
            Done,
        ];
        for pair in path.windows(2) {
            assert!(
                pair[0].can_become(pair[1]),
                "{:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(Restarting.can_become(RolledBack));
        for s in [Requested, Downloading, Verifying, Installing, Restarting] {
            assert!(s.can_become(Failed), "{s:?} -> Failed");
            assert!(!s.can_become(Requested), "{s:?} -> Requested");
            assert!(!s.can_become(Idle), "{s:?} -> Idle");
        }
        // No skipping the verification, no rollback before the restart.
        assert!(!Downloading.can_become(Installing));
        assert!(!Requested.can_become(Done));
        assert!(!Installing.can_become(RolledBack));
        assert!(!Verifying.can_become(Done));
        // Final states start over with a request only.
        for s in [Idle, Done, RolledBack, Failed] {
            assert!(s.is_final());
            assert!(s.can_become(Requested));
            assert!(s.can_become(Failed));
            assert!(!s.can_become(Downloading));
            assert!(!s.can_become(Done));
        }
    }

    #[test]
    fn advance_keeps_the_log_and_times() {
        let mut s = UpdateStatusFile::new(Requested, 10);
        s.advance(Downloading, "downloading v1.2.3", 20)
            .expect("allowed");
        assert_eq!(s.state, Downloading);
        assert_eq!(s.updated_at_ms, 20);
        assert!(s.finished_at_ms.is_none());
        assert!(s.advance(Done, "skip", 30).is_err());
        assert_eq!(s.state, Downloading);
        s.advance(Failed, "network down", 40).expect("allowed");
        assert_eq!(s.finished_at_ms, Some(40));
        assert_eq!(s.log, vec!["downloading v1.2.3", "network down"]);

        for i in 0..(MAX_LOG_LINES + 10) {
            s.push_log(&format!("line {i}"));
        }
        assert_eq!(s.log.len(), MAX_LOG_LINES);
        assert_eq!(
            s.log.last().map(String::as_str),
            Some(format!("line {}", MAX_LOG_LINES + 9).as_str())
        );
        s.push_log("bad\u{1b}[31m");
        assert_eq!(s.log.last().map(String::as_str), Some("bad?[31m"));
    }

    #[test]
    fn in_progress_and_stale() {
        let s = UpdateStatusFile::new(Downloading, 1_000);
        assert!(s.in_progress(1_000 + STALE_AFTER_MS));
        assert!(!s.in_progress(1_001 + STALE_AFTER_MS));
        assert!(!UpdateStatusFile::new(Done, 1_000).in_progress(1_000));
    }

    #[test]
    fn rollback_decision() {
        assert_eq!(after_restart(true, true), AfterRestart::Done);
        assert_eq!(after_restart(true, false), AfterRestart::Done);
        assert_eq!(after_restart(false, true), AfterRestart::RollBack);
        assert_eq!(after_restart(false, false), AfterRestart::Fail);
        assert_eq!(after_rollback(true), RolledBack);
        assert_eq!(after_rollback(false), Failed);
    }

    #[test]
    fn files_roundtrip() {
        let dir = std::env::temp_dir().join(format!("gammity-status-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(read_status(&dir).expect("no dir").is_none());
        ensure_dir(&dir).expect("dir");
        let mut s = UpdateStatusFile::new(Requested, 5);
        s.to = Some("v1.2.3".to_owned());
        write_status(&dir, &s).expect("write");
        assert_eq!(read_status(&dir).expect("read"), Some(s.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(STATUS_FILE))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o644);
            // A symlink planted where the status goes is replaced, not followed.
            let victim = dir.join("victim");
            fs::write(&victim, b"keep").expect("write");
            fs::remove_file(dir.join(STATUS_FILE)).expect("rm");
            std::os::unix::fs::symlink(&victim, dir.join(STATUS_FILE)).expect("symlink");
            write_status(&dir, &s).expect("write");
            assert_eq!(fs::read(&victim).expect("read"), b"keep");
            assert!(
                !fs::symlink_metadata(dir.join(STATUS_FILE))
                    .expect("meta")
                    .file_type()
                    .is_symlink()
            );
        }
        fs::write(dir.join(STATUS_FILE), b"not json").expect("write");
        assert!(read_status(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
