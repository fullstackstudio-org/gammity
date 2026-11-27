//! [`ConfigStore`]: the single owner of the running configuration.
//!
//! ```text
//! file --(watcher, debounce 500 ms | SIGHUP | POST /config/reload)--> reload()
//!      -> read -> SHA-256 -> parse -> validate -> diff -> swap -> ConfigEvent::Changed
//! ```
//!
//! - The revision is the SHA-256 of the file bytes (hex); the API shows the first 16
//!   characters ([`Revision::short`]).
//! - An unreadable or invalid file never replaces the running config: the store keeps the
//!   last good config, sets its status to [`ConfigStatus::Invalid`] and sends
//!   [`ConfigEvent::Invalid`] with the problems (path and message; line and column for JSON
//!   syntax errors).
//! - Readers get the config lock-free through an `ArcSwap`; reloads are serialised by a mutex
//!   (never on a packet path).
//! - Events go out on a broadcast channel. A receiver that lags should not replay diffs: it
//!   should diff the config it applied last against [`ConfigStore::config`] (the diff is a
//!   pure function, see [`crate::diff`]).
//! - Writing from the API ([`ConfigStore::apply_mutation`]) is a stub until task 3.5; its
//!   signature and conflict semantics (`If-Match` revision, external change not yet loaded)
//!   are final. The store remembers the hash of its own writes so the watcher event they cause
//!   is ignored.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_swap::ArcSwap;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::diff::{self, ConfigDiff};
use crate::load::{ConfigError, finish, load_str};
use crate::model::{Config, Settings};
use crate::validate::Issue;

/// Capacity of the event channel; slow receivers see `Lagged` and resync from the store.
const EVENT_CAPACITY: usize = 64;

/// Identity of a config file version: the SHA-256 of its bytes, as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Revision(Arc<str>);

impl Revision {
    /// The revision of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        let digest = Sha256::digest(bytes);
        let mut hex = String::with_capacity(64);
        for b in digest {
            hex.push(char::from(HEX[usize::from(b >> 4)]));
            hex.push(char::from(HEX[usize::from(b & 0x0F)]));
        }
        Self(Arc::from(hex))
    }

    /// The full hex digest.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first 16 hex characters, as shown by the API.
    #[must_use]
    pub fn short(&self) -> &str {
        self.0.get(..16).unwrap_or(&self.0)
    }

    /// Whether an `If-Match` value names this revision: the full digest or the short form,
    /// optionally quoted (`"abc..."`, `W/"abc..."`), case-insensitive.
    #[must_use]
    pub fn matches(&self, tag: &str) -> bool {
        let tag = tag.trim();
        let tag = tag.strip_prefix("W/").unwrap_or(tag);
        let tag = tag.trim_matches('"');
        tag.len() >= 16
            && self.0.len() >= tag.len()
            && self.0[..tag.len()].eq_ignore_ascii_case(tag)
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short())
    }
}

/// One reason why a config file was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    /// Location in the config (`streams[2].outputs[0].port`); empty for the whole file.
    pub path: String,
    /// What is wrong, for people.
    pub message: String,
    /// 1-based line, for JSON syntax errors.
    pub line: Option<usize>,
    /// 1-based column, for JSON syntax errors.
    pub column: Option<usize>,
}

impl ConfigProblem {
    fn from_issue(issue: &Issue) -> Self {
        Self {
            path: issue.path.clone(),
            message: issue.message.clone(),
            line: None,
            column: None,
        }
    }

    /// The errors of a [`ConfigError`] as problems (warnings are left out).
    #[must_use]
    pub fn from_error(err: &ConfigError) -> Vec<Self> {
        match err {
            ConfigError::Syntax {
                line,
                column,
                message,
            } => vec![Self {
                path: String::new(),
                message: format!("ongeldige JSON op regel {line}, kolom {column}: {message}"),
                line: Some(*line),
                column: Some(*column),
            }],
            other => other
                .issues()
                .iter()
                .filter(|i| i.is_error())
                .map(Self::from_issue)
                .collect(),
        }
    }
}

impl fmt::Display for ConfigProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Whether the file on disk is in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigStatus {
    /// The running config is the file on disk.
    Valid,
    /// The file on disk was rejected; the previous config keeps running.
    Invalid {
        /// Revision of the rejected file (`None` when it could not be read).
        revision: Option<Revision>,
        /// Why it was rejected.
        problems: Arc<[ConfigProblem]>,
    },
}

impl ConfigStatus {
    /// True for [`ConfigStatus::Valid`].
    #[must_use]
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid)
    }
}

/// The running config with its revision.
#[derive(Debug, Clone)]
pub struct ConfigSnapshot {
    /// The config.
    pub config: Arc<Config>,
    /// Revision of the file it was loaded from.
    pub revision: Revision,
    /// Validation warnings of that file.
    pub warnings: Arc<[Issue]>,
}

/// Internal events of the store (forwarded to the API/WebSocket as `config.changed` and
/// `config.invalid`).
#[derive(Debug, Clone)]
pub enum ConfigEvent {
    /// A new config is running (also sent, with an empty diff, when a file returns to the
    /// running revision after having been invalid).
    Changed {
        /// The new revision.
        revision: Revision,
        /// What changed compared to the previous config.
        diff: Arc<ConfigDiff>,
    },
    /// The file on disk was rejected; nothing changed.
    Invalid {
        /// Revision of the rejected file (`None` when it could not be read).
        revision: Option<Revision>,
        /// Why it was rejected.
        problems: Arc<[ConfigProblem]>,
    },
}

/// Result of [`ConfigStore::reload`].
#[derive(Debug, Clone)]
pub enum ReloadOutcome {
    /// The file is the one already processed; nothing happened.
    Unchanged,
    /// The file is the result of the store's own write; nothing happened.
    OwnWrite,
    /// A new config is running.
    Changed {
        /// The new revision.
        revision: Revision,
        /// What changed.
        diff: Arc<ConfigDiff>,
    },
    /// The file was rejected; the previous config keeps running.
    Invalid(Arc<[ConfigProblem]>),
}

/// Why a mutation from the API was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutationError {
    /// Writing back is switched off (`settings.config_writable: false` or
    /// `--read-only-config`): HTTP 403 `config_read_only`.
    ReadOnly,
    /// The `If-Match` revision is not the running one, or the file on disk changed and was not
    /// loaded yet: HTTP 409 with the current revision. Nothing was written.
    Conflict {
        /// The running revision.
        current: Revision,
    },
    /// The mutated config does not validate: HTTP 422 with the problems.
    Invalid(Vec<ConfigProblem>),
    /// Reading or writing the file failed.
    Io(String),
    /// Writing back is not implemented yet (task 3.5).
    NotImplemented,
}

impl fmt::Display for MutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => f.write_str("the config file is read-only"),
            Self::Conflict { current } => {
                write!(f, "the config changed; the current revision is {current}")
            }
            Self::Invalid(problems) => {
                f.write_str("the changed config is invalid")?;
                for p in problems {
                    write!(f, "; {p}")?;
                }
                Ok(())
            }
            Self::Io(e) => write!(f, "cannot access the config file: {e}"),
            Self::NotImplemented => f.write_str("writing the config is not implemented yet"),
        }
    }
}

impl std::error::Error for MutationError {}

/// Owns the running configuration; cheap to clone (clones share state).
#[derive(Debug, Clone)]
pub struct ConfigStore {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    current: ArcSwap<ConfigSnapshot>,
    status: ArcSwap<ConfigStatus>,
    /// Settings the process booted with, for "restart required".
    boot: Settings,
    read_only: bool,
    /// Serialises reloads and mutations; holds the hash of the last processed file and the
    /// hash of the store's own last write.
    state: Mutex<ReloadState>,
    events: broadcast::Sender<ConfigEvent>,
}

#[derive(Debug, Default)]
struct ReloadState {
    last_seen: Option<Revision>,
    own_write: Option<Revision>,
}

impl ConfigStore {
    /// Loads `path`; fails when the file cannot be read or is invalid (there is no previous
    /// config to fall back on).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::open_with(path, false)
    }

    /// Like [`ConfigStore::open`]; `read_only` refuses every mutation (`--read-only-config`).
    pub fn open_with(path: impl AsRef<Path>, read_only: bool) -> Result<Self, ConfigError> {
        let path = path.as_ref().to_path_buf();
        let bytes = std::fs::read(&path).map_err(|e| ConfigError::Read {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        let revision = Revision::of(&bytes);
        let loaded = load_str(&decode(&bytes)?)?;
        let boot = loaded.config.settings.clone();
        let snapshot = ConfigSnapshot {
            config: Arc::new(loaded.config),
            revision: revision.clone(),
            warnings: loaded.warnings.into(),
        };
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Ok(Self {
            inner: Arc::new(Inner {
                path,
                current: ArcSwap::from_pointee(snapshot),
                status: ArcSwap::from_pointee(ConfigStatus::Valid),
                boot,
                read_only,
                state: Mutex::new(ReloadState {
                    last_seen: Some(revision),
                    own_write: None,
                }),
                events,
            }),
        })
    }

    /// The config file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The running config.
    #[must_use]
    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&self.inner.current.load().config)
    }

    /// The running config with revision and warnings.
    #[must_use]
    pub fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.inner.current.load_full()
    }

    /// Revision of the running config.
    #[must_use]
    pub fn revision(&self) -> Revision {
        self.inner.current.load().revision.clone()
    }

    /// Whether the file on disk is in use.
    #[must_use]
    pub fn status(&self) -> Arc<ConfigStatus> {
        self.inner.status.load_full()
    }

    /// Changed settings that only take effect after a process restart (config paths).
    #[must_use]
    pub fn restart_required(&self) -> Vec<String> {
        diff::restart_required(&self.inner.boot, &self.config().settings)
    }

    /// Settings the process booted with.
    #[must_use]
    pub fn boot_settings(&self) -> &Settings {
        &self.inner.boot
    }

    /// Whether mutations may be written back.
    #[must_use]
    pub fn is_writable(&self) -> bool {
        !self.inner.read_only && self.config().settings.config_writable
    }

    /// Subscribes to [`ConfigEvent`]s.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ConfigEvent> {
        self.inner.events.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, ReloadState> {
        // The state is two plain values; recovering from poisoning is safe.
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the file again and applies it when it changed. Blocking (file I/O); call it from
    /// a plain thread or `spawn_blocking`.
    pub fn reload(&self) -> ReloadOutcome {
        let mut state = self.lock();
        let bytes = match std::fs::read(&self.inner.path) {
            Ok(bytes) => bytes,
            Err(e) => {
                state.last_seen = None;
                let problem = ConfigProblem {
                    path: String::new(),
                    message: format!("{}: {e}", self.inner.path.display()),
                    line: None,
                    column: None,
                };
                return self.reject(None, vec![problem]);
            }
        };
        let revision = Revision::of(&bytes);
        if state.own_write.as_ref() == Some(&revision) {
            state.last_seen = Some(revision);
            return ReloadOutcome::OwnWrite;
        }
        if state.last_seen.as_ref() == Some(&revision) {
            return ReloadOutcome::Unchanged;
        }
        state.last_seen = Some(revision.clone());

        let current = self.inner.current.load_full();
        if current.revision == revision {
            // Back to the running file after an invalid version: clear the status.
            self.inner.status.store(Arc::new(ConfigStatus::Valid));
            let diff = Arc::new(ConfigDiff::default());
            let _ = self.inner.events.send(ConfigEvent::Changed {
                revision: revision.clone(),
                diff: Arc::clone(&diff),
            });
            return ReloadOutcome::Changed { revision, diff };
        }
        let loaded = match decode(&bytes).and_then(|text| load_str(&text)) {
            Ok(loaded) => loaded,
            Err(err) => return self.reject(Some(revision), ConfigProblem::from_error(&err)),
        };
        let diff = Arc::new(diff::diff(&current.config, &loaded.config));
        for w in &loaded.warnings {
            tracing::warn!(revision = %revision, "config: {w}");
        }
        self.inner.current.store(Arc::new(ConfigSnapshot {
            config: Arc::new(loaded.config),
            revision: revision.clone(),
            warnings: loaded.warnings.into(),
        }));
        self.inner.status.store(Arc::new(ConfigStatus::Valid));
        tracing::info!(
            revision = %revision,
            changed_streams = diff.changed_streams().count(),
            changed_sections = diff.sections.len(),
            "config reloaded"
        );
        let _ = self.inner.events.send(ConfigEvent::Changed {
            revision: revision.clone(),
            diff: Arc::clone(&diff),
        });
        ReloadOutcome::Changed { revision, diff }
    }

    fn reject(&self, revision: Option<Revision>, problems: Vec<ConfigProblem>) -> ReloadOutcome {
        for p in &problems {
            tracing::error!("config rejected, previous config keeps running: {p}");
        }
        let problems: Arc<[ConfigProblem]> = problems.into();
        self.inner.status.store(Arc::new(ConfigStatus::Invalid {
            revision: revision.clone(),
            problems: Arc::clone(&problems),
        }));
        let _ = self.inner.events.send(ConfigEvent::Invalid {
            revision,
            problems: Arc::clone(&problems),
        });
        ReloadOutcome::Invalid(problems)
    }

    /// Changes the config from the API and writes it back to the file.
    ///
    /// `if_match` is the revision the client based its change on (full or short form). The
    /// mutation is refused with [`MutationError::Conflict`] when it is not the running
    /// revision, or when the file on disk differs from the running revision (an external
    /// change that was not loaded yet); nothing is overwritten then.
    ///
    /// Stub until task 3.5: the checks run, the mutated config is validated, but nothing is
    /// written and the result is [`MutationError::NotImplemented`]. The real implementation
    /// writes atomically (temporary file, `fsync`, `rename`, `fsync` of the directory, keeps
    /// `<name>.bak`), records the new hash as its own write, swaps the config and sends
    /// [`ConfigEvent::Changed`].
    pub fn apply_mutation<F>(&self, if_match: &str, mutate: F) -> Result<Revision, MutationError>
    where
        F: FnOnce(&mut Config) -> Result<(), MutationError>,
    {
        let _state = self.lock();
        if !self.is_writable() {
            return Err(MutationError::ReadOnly);
        }
        let current = self.inner.current.load_full();
        if !current.revision.matches(if_match) {
            return Err(MutationError::Conflict {
                current: current.revision.clone(),
            });
        }
        let on_disk =
            std::fs::read(&self.inner.path).map_err(|e| MutationError::Io(e.to_string()))?;
        if Revision::of(&on_disk) != current.revision {
            return Err(MutationError::Conflict {
                current: current.revision.clone(),
            });
        }
        let mut next = (*current.config).clone();
        mutate(&mut next)?;
        finish(next).map_err(|e| MutationError::Invalid(ConfigProblem::from_error(&e)))?;
        Err(MutationError::NotImplemented)
    }
}

fn decode(bytes: &[u8]) -> Result<String, ConfigError> {
    String::from_utf8(bytes.to_vec()).map_err(|e| ConfigError::Syntax {
        line: 1,
        column: 1,
        message: format!("het bestand is geen geldige UTF-8: {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::StreamChange;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "gammity-store-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("gammity.json")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ONE: &str = r#"{ "version": 1, "streams": [
        { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] }
    ] }"#;
    const TWO: &str = r#"{ "version": 1, "streams": [
        { "id": "a", "name": "A", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] },
        { "id": "b", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] }
    ] }"#;

    #[test]
    fn revision_is_sha256_hex() {
        let r = Revision::of(b"abc");
        assert_eq!(
            r.as_str(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(r.short(), "ba7816bf8f01cfea");
        assert!(r.matches("ba7816bf8f01cfea"));
        assert!(r.matches("\"BA7816BF8F01CFEA414140de5dae2223\""));
        assert!(!r.matches("ba7816bf"));
        assert!(!r.matches("ba7816bf8f01cfeb"));
    }

    #[test]
    fn reload_swaps_and_reports_the_diff() {
        let dir = TempDir::new("swap");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let mut events = store.subscribe();
        let first = store.revision();
        assert!(matches!(store.reload(), ReloadOutcome::Unchanged));

        std::fs::write(dir.file(), TWO).expect("write");
        let ReloadOutcome::Changed { revision, diff } = store.reload() else {
            panic!("expected a change");
        };
        assert_ne!(revision, first);
        assert_eq!(store.revision(), revision);
        assert_eq!(diff.stream("a"), Some(StreamChange::UpdateMeta));
        assert_eq!(diff.stream("b"), Some(StreamChange::Add));
        assert_eq!(store.config().streams.len(), 2);
        assert!(matches!(
            events.try_recv(),
            Ok(ConfigEvent::Changed { revision: r, .. }) if r == revision
        ));
        assert!(matches!(store.reload(), ReloadOutcome::Unchanged));
    }

    #[test]
    fn an_invalid_file_keeps_the_running_config() {
        let dir = TempDir::new("invalid");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let mut events = store.subscribe();
        let good = store.revision();

        // Syntax error on line 2.
        std::fs::write(dir.file(), "{\n  \"version\": 1,,\n}").expect("write");
        let ReloadOutcome::Invalid(problems) = store.reload() else {
            panic!("expected invalid");
        };
        assert_eq!(problems[0].line, Some(2));
        assert!(problems[0].column.is_some());
        assert_eq!(store.revision(), good);
        assert_eq!(store.config().streams.len(), 1);
        assert!(!store.status().is_valid());
        assert!(matches!(events.try_recv(), Ok(ConfigEvent::Invalid { .. })));
        // Same broken file again: no new event.
        assert!(matches!(store.reload(), ReloadOutcome::Unchanged));

        // Semantic error: reported with its path.
        std::fs::write(
            dir.file(),
            r#"{ "version": 1, "streams": [{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }],
                "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 0 }] }] }"#,
        )
        .expect("write");
        let ReloadOutcome::Invalid(problems) = store.reload() else {
            panic!("expected invalid");
        };
        assert!(
            problems
                .iter()
                .any(|p| p.path == "streams[0].outputs[0].port"),
            "{problems:?}"
        );

        // Restoring the running file clears the status without a diff.
        std::fs::write(dir.file(), ONE).expect("write");
        let ReloadOutcome::Changed { revision, diff } = store.reload() else {
            panic!("expected a change");
        };
        assert_eq!(revision, good);
        assert!(diff.is_empty());
        assert!(store.status().is_valid());
    }

    #[test]
    fn a_missing_file_is_reported_and_ignored() {
        let dir = TempDir::new("missing");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        std::fs::remove_file(dir.file()).expect("remove");
        assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
        assert_eq!(store.config().streams.len(), 1);
        std::fs::write(dir.file(), ONE).expect("write");
        assert!(matches!(store.reload(), ReloadOutcome::Changed { .. }));
        assert!(store.status().is_valid());
    }

    #[test]
    fn mutation_stub_checks_revision_and_disk() {
        let dir = TempDir::new("mutate");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let rev = store.revision();
        let ok = |_: &mut Config| Ok(());
        assert_eq!(
            store.apply_mutation("0000000000000000", ok),
            Err(MutationError::Conflict {
                current: rev.clone()
            })
        );
        assert_eq!(
            store.apply_mutation(rev.short(), ok),
            Err(MutationError::NotImplemented)
        );
        let invalid = store.apply_mutation(rev.short(), |c: &mut Config| {
            c.streams[0].id = "Ongeldig Id".to_owned();
            Ok(())
        });
        assert!(matches!(invalid, Err(MutationError::Invalid(_))));
        // An external change that was not loaded yet is a conflict too.
        std::fs::write(dir.file(), TWO).expect("write");
        assert_eq!(
            store.apply_mutation(rev.as_str(), ok),
            Err(MutationError::Conflict { current: rev })
        );
        let ro = ConfigStore::open_with(dir.file(), true).expect("open");
        assert_eq!(
            ro.apply_mutation(ro.revision().short(), ok),
            Err(MutationError::ReadOnly)
        );
    }
}
