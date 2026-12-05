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
//! - Writing from the API ([`ConfigStore::apply_mutation`]) runs under the same mutex as
//!   reloads, so mutations are serialised: check the `If-Match` revision and the file on disk
//!   (an external change that was not loaded yet is a conflict), mutate a clone, validate,
//!   apply the change to the file's document (values written down stay, see
//!   [`crate::document`]), write atomically ([`crate::write`], keeps `<name>.bak`), then swap and send the same
//!   [`ConfigEvent::Changed`] a reload sends (with [`ChangeSource::Api`]). The store remembers
//!   the hash of its own write so the watcher event it causes is ignored. When writing fails
//!   nothing changes: the running config and the old file stay as they were.
//! - With every swap (mutation, reload) and at start the store saves the file bytes as a
//!   version ([`crate::history`], AD-42), *before* the new config becomes visible, so a reader
//!   that sees a revision (`GET /config`, a hook, the audit, the cluster sync) finds its
//!   version in the history. Saving never fails or refuses the change: the file is already
//!   written (mutation) or edited (reload) at that point, so an error is a log line and the
//!   running config still follows the file; that revision then simply has no version.
//! - Besides the file config the store holds the *effective* config
//!   ([`ConfigStore::effective`], [`crate::effective`]): the file config merged with an overlay
//!   of derived config that the gammity link (and later the cluster) sets with
//!   [`ConfigStore::set_overlay`]. Every swap of the file config recomputes it before its
//!   event goes out; a change of the overlay moves [`ConfigStore::overlay_changes`]. The
//!   overlay never reaches the file, the versions or the audit log. Without an overlay the
//!   effective config is the file config itself.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_swap::ArcSwap;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};

use crate::diff::{self, ConfigDiff};
use crate::document::{self, Draft};
use crate::effective::{self, Effective, Overlay};
use crate::history::{ConfigHistory, NewVersion, VersionSource, VersionSummary};
use crate::load::{ConfigError, Loaded, finish, load_str, load_value};
use crate::model::{Config, Settings};
use crate::validate::Issue;
use crate::{redact, write};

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

/// The path of the script switch of the hooks.
pub const HOOK_SCRIPTS_PATH: &str = "settings.hook_scripts";
/// Why a change of the script switch through the API, an import, a restore or the cluster is
/// refused.
pub const HOOK_SCRIPTS_FILE_ONLY: &str =
    "this setting can only be changed in the config file; restart gammity afterwards";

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
    pub(crate) fn from_issue(issue: &Issue) -> Self {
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
                message: format!("invalid JSON at line {line}, column {column}: {message}"),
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
    /// The file as a JSON document, as the operator wrote it: explicit values (also those
    /// equal to their default) and the key order are kept ([`crate::document`]).
    pub document: Arc<Value>,
    /// Set when the last write had to fall back to the canonical form (values written down that
    /// equal their default were lost): the warning for the operator. Cleared by the next write
    /// or reload that keeps the document.
    pub rewritten: Option<Arc<str>>,
}

/// Where a config change came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeSource {
    /// The file was (re)loaded: watcher, `SIGHUP` or `POST /config/reload`.
    File,
    /// A mutation from the API was written back.
    Api,
}

impl ChangeSource {
    /// The name used by the API (`file`, `api`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Api => "api",
        }
    }
}

/// Internal events of the store (forwarded to the API/WebSocket as `config.changed` and
/// `config.invalid`).
#[derive(Debug, Clone)]
pub enum ConfigEvent {
    /// A new config is running (also sent, with an empty diff, when a file returns to the
    /// running revision after having been invalid, or when a mutation only normalised the
    /// file).
    Changed {
        /// The new revision.
        revision: Revision,
        /// What changed compared to the previous config.
        diff: Arc<ConfigDiff>,
        /// What caused the change.
        source: ChangeSource,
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
    /// The request itself is wrong (unknown stream, duplicate id, ...): HTTP 4xx with the
    /// given code. Produced by mutation closures; nothing was written.
    Rejected {
        /// HTTP status code (400, 404, 409, ...).
        status: u16,
        /// Machine-readable error code.
        code: String,
        /// For people.
        message: String,
    },
    /// Reading or writing the file failed; nothing changed.
    Io(String),
}

impl MutationError {
    /// A [`MutationError::Rejected`].
    #[must_use]
    pub fn rejected(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self::Rejected {
            status,
            code: code.to_owned(),
            message: message.into(),
        }
    }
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
            Self::Rejected { message, .. } => f.write_str(message),
            Self::Io(e) => write!(f, "cannot write the config file: {e}"),
        }
    }
}

impl std::error::Error for MutationError {}

/// Who made a mutation and why, for the version that is saved with it.
#[derive(Debug, Clone, Default)]
pub struct MutationMeta {
    /// Who: a user or token name, `loopback`, ... (`system` when not given).
    pub actor: Option<String>,
    /// What caused it (default [`VersionSource::Api`]; a restore says
    /// [`VersionSource::Restore`]).
    pub source: VersionSource,
    /// The revision of the shared cluster config the change carries (`<term>.<seq>`); it can
    /// be set while the change is made.
    pub shared: SharedTag,
}

/// The revision of the shared cluster config a change carries (AD-55). Set while the change
/// is made: on the controller the mutation itself writes the shared revision, so it is only
/// known once the mutation ran. Clones share the value.
#[derive(Debug, Clone, Default)]
pub struct SharedTag(Arc<Mutex<Option<String>>>);

impl SharedTag {
    /// A tag with a value.
    #[must_use]
    pub fn of(value: impl Into<String>) -> Self {
        let tag = Self::default();
        tag.set(value);
        tag
    }

    /// Sets the value.
    pub fn set(&self, value: impl Into<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(value.into());
    }

    /// The value.
    #[must_use]
    pub fn get(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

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
    /// The effective config: the running file config merged with `overlay`
    /// ([`crate::effective`]). The file config itself while the overlay is empty.
    effective: ArcSwap<Effective>,
    /// The derived overlay; also serialises every recomputation of `effective`.
    overlay: Mutex<Arc<Overlay>>,
    /// Moves on every change of the overlay (not on changes of the file).
    overlay_changes: watch::Sender<u64>,
    /// See [`ConfigStore::set_extra_check`].
    extra: ExtraChecks,
    /// Test-only observer, called right after a new snapshot became visible.
    #[cfg(test)]
    on_publish: PublishProbe,
}

/// Called with the store right after [`ConfigStore::publish`] made a new snapshot visible.
#[cfg(test)]
type PublishFn = dyn Fn(&ConfigStore) + Send + Sync;

#[cfg(test)]
#[derive(Default)]
struct PublishProbe(std::sync::OnceLock<Box<PublishFn>>);

#[cfg(test)]
impl std::fmt::Debug for PublishProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishProbe")
            .field("installed", &self.0.get().is_some())
            .finish()
    }
}

/// A check of a new config that needs more than the config itself (files it names), run on
/// every reload and mutation after validation: `(running, next)`; `running` is `None` when
/// there is no running config. Errors refuse the new config, warnings are kept with it.
pub type ExtraCheck = dyn Fn(Option<&Config>, &Config) -> Vec<Issue> + Send + Sync;

/// The installed [`ExtraCheck`].
struct ExtraChecks(std::sync::OnceLock<Arc<ExtraCheck>>);

impl std::fmt::Debug for ExtraChecks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtraChecks")
            .field("installed", &self.0.get().is_some())
            .finish()
    }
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
        let (loaded, document) = load_document(&bytes)?;
        let boot = loaded.config.settings.clone();
        let snapshot = ConfigSnapshot {
            config: Arc::new(loaded.config),
            revision: revision.clone(),
            warnings: loaded.warnings.into(),
            document: Arc::new(document),
            rewritten: None,
        };
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        // Merged with the empty overlay, not the file itself: in a cluster a placed stream or
        // multiplex never runs from the first apply, before the stage derivation ran (when this
        // node runs nothing placed, that derivation equals the empty overlay and is no change).
        let effective = effective::merge(&snapshot.config, &Overlay::default());
        let store = Self {
            inner: Arc::new(Inner {
                effective: ArcSwap::from_pointee(effective),
                overlay: Mutex::new(Arc::new(Overlay::default())),
                overlay_changes: watch::channel(0).0,
                extra: ExtraChecks(std::sync::OnceLock::new()),
                #[cfg(test)]
                on_publish: PublishProbe::default(),
                path,
                current: ArcSwap::from_pointee(snapshot),
                status: ArcSwap::from_pointee(ConfigStatus::Valid),
                boot,
                read_only,
                state: Mutex::new(ReloadState {
                    last_seen: Some(revision.clone()),
                    own_write: None,
                }),
                events,
            }),
        };
        // The config that runs from the start is a version too (unless it already is the
        // newest one: a restart without a change).
        store.save_version(
            &store.inner.current.load().config,
            &bytes,
            &revision,
            NewVersion {
                source: VersionSource::Start,
                actor: Some("system".to_owned()),
                summary: None,
                shared: None,
            },
        );
        Ok(store)
    }

    /// The versions of the config that were saved (AD-42), below the current
    /// `settings.data_dir`.
    #[must_use]
    pub fn history(&self) -> ConfigHistory {
        ConfigHistory::for_config(&self.config(), &self.inner.path)
    }

    /// Saves `bytes` as a version according to `settings.config_history`. Called before the
    /// config it belongs to is published. Never fails: a problem is logged and the change that
    /// caused the version still goes ahead (the file holds it already), without a version.
    fn save_version(&self, config: &Config, bytes: &[u8], revision: &Revision, new: NewVersion) {
        let keep = config.settings.config_history.keep;
        if keep == 0 {
            return;
        }
        let history = ConfigHistory::for_config(config, &self.inner.path);
        if let Err(e) = history.save(bytes, revision, new, keep) {
            tracing::warn!(
                dir = %history.dir().display(),
                revision = %revision,
                "cannot save the config version: {e}"
            );
        }
    }

    /// Makes `snapshot` the running config for every reader. Callers save its version
    /// ([`ConfigStore::save_version`]) first, so a reader that sees the new revision can find
    /// it in the history.
    fn publish(&self, snapshot: ConfigSnapshot) {
        self.inner.current.store(Arc::new(snapshot));
        #[cfg(test)]
        if let Some(probe) = self.inner.on_publish.0.get() {
            probe(self);
        }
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

    /// The config file as a JSON document, as the operator wrote it (explicit values and key
    /// order kept, see [`crate::document`]).
    #[must_use]
    pub fn document(&self) -> Arc<Value> {
        Arc::clone(&self.inner.current.load().document)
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

    /// The effective config: the running config merged with the derived overlay
    /// ([`crate::effective`]). This is what the runtime applies and what lists streams; the
    /// file config ([`ConfigStore::config`]) is what is edited, written and versioned. The
    /// same `Arc` as [`ConfigStore::config`] while nothing is derived.
    #[must_use]
    pub fn effective(&self) -> Arc<Config> {
        Arc::clone(&self.inner.effective.load().config)
    }

    /// The effective config with what is derived in it (the markers of the API).
    #[must_use]
    pub fn effective_state(&self) -> Arc<Effective> {
        self.inner.effective.load_full()
    }

    /// The overlay in use.
    #[must_use]
    pub fn overlay(&self) -> Arc<Overlay> {
        Arc::clone(&self.lock_overlay())
    }

    /// `file` merged with the overlay in use (for plans of a change: what the change does at
    /// runtime). `file` itself while nothing is derived.
    #[must_use]
    pub fn effective_of(&self, file: &Arc<Config>) -> Arc<Config> {
        let overlay = self.overlay();
        effective::merge(file, &overlay).config
    }

    /// A counter that moves whenever the overlay changes (a change of the file is a
    /// [`ConfigEvent`] instead; it also recomputes the effective config).
    #[must_use]
    pub fn overlay_changes(&self) -> watch::Receiver<u64> {
        self.inner.overlay_changes.subscribe()
    }

    /// Replaces the derived overlay and recomputes the effective config. Returns false (and
    /// changes nothing) when it equals the overlay in use. Never touches the file, the
    /// history or the audit log.
    pub fn set_overlay(&self, overlay: Overlay) -> bool {
        let file = Arc::clone(&self.inner.current.load().config);
        self.set_overlay_for(&file, overlay).unwrap_or(false)
    }

    /// Like [`ConfigStore::set_overlay`] for an overlay derived from `base`: refused (`None`)
    /// when the running file config is no longer `base` (it changed while the overlay was
    /// derived; derive again).
    pub fn set_overlay_for(&self, base: &Arc<Config>, overlay: Overlay) -> Option<bool> {
        let mut current = self.lock_overlay();
        if !Arc::ptr_eq(&self.inner.current.load().config, base) {
            return None;
        }
        if **current == overlay {
            return Some(false);
        }
        *current = Arc::new(overlay);
        let file = Arc::clone(&self.inner.current.load().config);
        self.inner
            .effective
            .store(Arc::new(effective::merge(&file, &current)));
        drop(current);
        self.inner.overlay_changes.send_modify(|n| *n += 1);
        Some(true)
    }

    /// Merges the running file config with the overlay in use (after every swap of the
    /// file config, before its event goes out).
    fn refresh_effective(&self) {
        let overlay = self.lock_overlay();
        let file = Arc::clone(&self.inner.current.load().config);
        self.inner
            .effective
            .store(Arc::new(effective::merge(&file, &overlay)));
    }

    fn lock_overlay(&self) -> MutexGuard<'_, Arc<Overlay>> {
        self.inner
            .overlay
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) -> MutexGuard<'_, ReloadState> {
        // The state is two plain values; recovering from poisoning is safe.
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Installs a check that every reload and mutation runs after validation (the TLS files
    /// of the listeners): a new config with errors is refused like an invalid one and the
    /// running config stays. Only the first call takes effect.
    pub fn set_extra_check(&self, check: Arc<ExtraCheck>) {
        let _ = self.inner.extra.0.set(check);
    }

    /// The findings of the installed [`ExtraCheck`] for `next` (none without one).
    fn extra_findings(&self, running: Option<&Config>, next: &Config) -> Vec<Issue> {
        self.inner
            .extra
            .0
            .get()
            .map(|check| check(running, next))
            .unwrap_or_default()
    }

    /// Reads the file again and applies it when it changed. Blocking (file I/O); call it from
    /// a plain thread or `spawn_blocking`.
    pub fn reload(&self) -> ReloadOutcome {
        self.reload_as(None)
    }

    /// [`ConfigStore::reload`] for a reload somebody asked for (`POST /config/reload`): `actor`
    /// is named in the version it saves (`file` when `None`).
    pub fn reload_as(&self, actor: Option<&str>) -> ReloadOutcome {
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
        let current = self.inner.current.load_full();
        // The store's own last write, still running: the watcher event it caused. (Once
        // another version ran, the same bytes are an ordinary change again.)
        if state.own_write.as_ref() == Some(&revision) && current.revision == revision {
            tracing::debug!(revision = %revision.short(), "config reload: the file is the store's own write");
            state.last_seen = Some(revision);
            return ReloadOutcome::OwnWrite;
        }
        if state.last_seen.as_ref() == Some(&revision) {
            tracing::debug!(
                revision = %revision.short(),
                running = %current.revision.short(),
                "config reload: the file is unchanged since the last reload"
            );
            return ReloadOutcome::Unchanged;
        }
        state.last_seen = Some(revision.clone());
        state.own_write = None;

        if current.revision == revision {
            // Back to the running file after an invalid version: clear the status.
            self.inner.status.store(Arc::new(ConfigStatus::Valid));
            let diff = Arc::new(ConfigDiff::default());
            let _ = self.inner.events.send(ConfigEvent::Changed {
                revision: revision.clone(),
                diff: Arc::clone(&diff),
                source: ChangeSource::File,
            });
            return ReloadOutcome::Changed { revision, diff };
        }
        let (mut loaded, document) = match load_document(&bytes) {
            Ok(loaded) => loaded,
            Err(err) => return self.reject(Some(revision), ConfigProblem::from_error(&err)),
        };
        let extra = self.extra_findings(Some(&current.config), &loaded.config);
        if crate::validate::has_errors(&extra) {
            return self.reject(
                Some(revision),
                ConfigProblem::from_error(&ConfigError::Invalid(extra)),
            );
        }
        loaded.warnings.extend(extra);
        let diff = Arc::new(diff::diff(&current.config, &loaded.config));
        for w in &loaded.warnings {
            tracing::warn!(revision = %revision, "config: {w}");
        }
        let config = Arc::new(loaded.config);
        // The version first, then the swap: a reader that sees the new revision finds it in
        // the history (see `publish`).
        self.save_version(
            &config,
            &bytes,
            &revision,
            NewVersion {
                source: VersionSource::File,
                actor: Some(actor.unwrap_or("file").to_owned()),
                summary: Some(VersionSummary::of(&diff)),
                shared: None,
            },
        );
        self.publish(ConfigSnapshot {
            config: Arc::clone(&config),
            revision: revision.clone(),
            warnings: loaded.warnings.into(),
            document: Arc::new(document),
            rewritten: None,
        });
        self.refresh_effective();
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
            source: ChangeSource::File,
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

    /// Changes the config from the API and writes it back to the file. Blocking (file I/O
    /// and validation); call it from `spawn_blocking`.
    ///
    /// Mutations and reloads are serialised by one mutex, so at most one runs at a time.
    /// `if_match` is the revision the client based its change on (full or short form, see
    /// [`Revision::matches`]). In this order:
    ///
    /// 1. writing back is switched off: [`MutationError::ReadOnly`];
    /// 2. `if_match` is not the running revision, or the file on disk differs from the
    ///    running revision (an external change that was not loaded yet, or an invalid file):
    ///    [`MutationError::Conflict`] with the running revision;
    /// 3. `mutate` runs on a clone of the running config (its error is returned as is);
    /// 4. the result is validated ([`MutationError::Invalid`] with paths), and a config that
    ///    still holds a secret placeholder ([`redact::REDACTED`]) is refused;
    /// 5. the file's document with the change applied as a structural patch
    ///    ([`crate::document`]: explicit values and key order stay) is written atomically
    ///    ([`write::write_atomic_if_unchanged`], keeps `<name>.bak`); a file edited by someone
    ///    else in the meantime is not overwritten but answered with
    ///    [`MutationError::Conflict`]. That includes an edit written into the file in place at
    ///    the moment of the rename: it is put back under the config name (the watcher then
    ///    loads it); should that fail, the change stays written and the edit is saved as
    ///    `<name>.conflict-<unix ms>` with an error in the log. When the document did not
    ///    change, or its text equals the file on disk byte for byte, nothing is written and the running
    ///    revision is returned;
    /// 6. the store records the new hash as its own write, saves the new version
    ///    ([`crate::history`]), then swaps the config and sends [`ConfigEvent::Changed`] with
    ///    the diff and [`ChangeSource::Api`]. A version that cannot be saved is logged and does
    ///    not stop the swap: the file holds the change already.
    ///
    /// Any error leaves the running config and the file unchanged.
    pub fn apply_mutation<F>(&self, if_match: &str, mutate: F) -> Result<Revision, MutationError>
    where
        F: FnOnce(&mut Config) -> Result<(), MutationError>,
    {
        self.apply_mutation_detailed(if_match, mutate)
            .map(|applied| applied.revision)
    }

    /// Like [`ConfigStore::apply_mutation`], and also returns the config before and after the
    /// change (the same `Arc` twice when nothing changed), so the caller can describe what was
    /// applied.
    pub fn apply_mutation_detailed<F>(
        &self,
        if_match: &str,
        mutate: F,
    ) -> Result<AppliedMutation, MutationError>
    where
        F: FnOnce(&mut Config) -> Result<(), MutationError>,
    {
        self.apply_mutation_as(&MutationMeta::default(), if_match, mutate)
    }

    /// Like [`ConfigStore::apply_mutation_detailed`], and names who made the change and why
    /// in the version it saves ([`MutationMeta`]).
    pub fn apply_mutation_as<F>(
        &self,
        meta: &MutationMeta,
        if_match: &str,
        mutate: F,
    ) -> Result<AppliedMutation, MutationError>
    where
        F: FnOnce(&mut Config) -> Result<(), MutationError>,
    {
        self.apply_draft_as(meta, if_match, |draft: &mut Draft| mutate(draft))
    }

    /// Like [`ConfigStore::apply_mutation_as`] for a change that may edit the document itself
    /// ([`Draft::edit_document`]), so values it writes stay written even when they equal the
    /// default. Changes made on the typed config reach the document as a structural patch.
    ///
    /// What is written is the document ([`crate::document`]): explicit values and key order
    /// of the file stay as they were wherever the change did not touch them. It must load
    /// back to exactly the changed config; should it not, the canonical JSON is written
    /// instead (with a warning in the log). A change that leaves the document as it was
    /// (key order included) writes nothing.
    pub fn apply_draft_as<F>(
        &self,
        meta: &MutationMeta,
        if_match: &str,
        mutate: F,
    ) -> Result<AppliedMutation, MutationError>
    where
        F: FnOnce(&mut Draft) -> Result<(), MutationError>,
    {
        let mut state = self.lock();
        if !self.is_writable() {
            return Err(MutationError::ReadOnly);
        }
        let current = self.inner.current.load_full();
        let conflict = || MutationError::Conflict {
            current: current.revision.clone(),
        };
        if !current.revision.matches(if_match) {
            return Err(conflict());
        }
        let on_disk =
            std::fs::read(&self.inner.path).map_err(|e| MutationError::Io(e.to_string()))?;
        if Revision::of(&on_disk) != current.revision {
            return Err(conflict());
        }

        let mut draft = Draft::new((*current.config).clone(), (*current.document).clone());
        mutate(&mut draft)?;
        let (next, next_document) = draft.into_parts();
        debug_assert!(
            next.is_resolved(),
            "a typed change left entries of nodes[] unresolved"
        );
        let loaded =
            finish(next).map_err(|e| MutationError::Invalid(ConfigProblem::from_error(&e)))?;
        // The script switch is the line between "administrator of gammity" and "runs code on
        // the host" (AD-H2 of the hooks plan): only the config file can move it.
        if loaded.config.settings.hook_scripts != current.config.settings.hook_scripts {
            return Err(MutationError::Invalid(vec![ConfigProblem {
                path: HOOK_SCRIPTS_PATH.to_owned(),
                message: HOOK_SCRIPTS_FILE_ONLY.to_owned(),
                line: None,
                column: None,
            }]));
        }
        let extra = self.extra_findings(Some(&current.config), &loaded.config);
        if crate::validate::has_errors(&extra) {
            return Err(MutationError::Invalid(ConfigProblem::from_error(
                &ConfigError::Invalid(extra),
            )));
        }
        if document::same_order(&next_document, &current.document) {
            return Ok(AppliedMutation {
                base: current.revision.clone(),
                revision: current.revision.clone(),
                before: Arc::clone(&current.config),
                after: Arc::clone(&current.config),
                rewritten: None,
            });
        }
        let mut written = writable_text(&loaded.config, next_document)?;
        written.warnings.extend(extra);
        if written.text.as_bytes() == on_disk.as_slice() {
            return Ok(AppliedMutation {
                base: current.revision.clone(),
                revision: current.revision.clone(),
                before: Arc::clone(&current.config),
                after: Arc::clone(&current.config),
                rewritten: None,
            });
        }

        // Someone may have edited the file while the change was prepared (it is only read
        // under the store's lock, an editor does not take it): refuse instead of overwriting.
        // The watcher loads that edit, and the client retries on the new revision.
        let replaced =
            write::write_atomic_if_unchanged(&self.inner.path, written.text.as_bytes(), &on_disk)
                .map_err(|e| MutationError::Io(e.to_string()))?;
        if !replaced {
            tracing::warn!(
                path = %self.inner.path.display(),
                "config changed on disk while a change was being applied; the change was refused"
            );
            return Err(conflict());
        }
        let revision = Revision::of(written.text.as_bytes());
        state.own_write = Some(revision.clone());
        state.last_seen = Some(revision.clone());
        let diff = Arc::new(diff::diff(&current.config, &loaded.config));
        let after = Arc::new(loaded.config);
        // The version first, then the swap: a reader that sees the new revision finds it in
        // the history (see `publish`). The file is already written, so a version that cannot
        // be saved does not hold the change back: the running config follows the file.
        self.save_version(
            &after,
            written.text.as_bytes(),
            &revision,
            NewVersion {
                source: meta.source,
                actor: Some(meta.actor.clone().unwrap_or_else(|| "system".to_owned())),
                summary: Some(VersionSummary::of(&diff)),
                shared: meta.shared.get(),
            },
        );
        self.publish(ConfigSnapshot {
            config: Arc::clone(&after),
            revision: revision.clone(),
            warnings: written.warnings.into(),
            document: Arc::new(written.document),
            rewritten: written.rewritten.clone().map(Arc::from),
        });
        self.refresh_effective();
        self.inner.status.store(Arc::new(ConfigStatus::Valid));
        tracing::info!(
            revision = %revision,
            changed_streams = diff.changed_streams().count(),
            changed_sections = diff.sections.len(),
            "config changed through the API and written back"
        );
        let _ = self.inner.events.send(ConfigEvent::Changed {
            revision: revision.clone(),
            diff,
            source: ChangeSource::Api,
        });
        Ok(AppliedMutation {
            base: current.revision.clone(),
            revision,
            before: Arc::clone(&current.config),
            after,
            rewritten: written.rewritten,
        })
    }

    /// A draft of the running config and its document, for a dry run of a change.
    #[must_use]
    pub fn draft(&self) -> Draft {
        let current = self.inner.current.load();
        Draft::new((*current.config).clone(), (*current.document).clone())
    }
}

/// What a mutation writes: the text, the document it is, and the warnings it loads with.
struct Written {
    text: String,
    document: Value,
    warnings: Vec<Issue>,
    /// Set when the canonical form was written instead of the document: what to tell the
    /// operator (also among `warnings`).
    rewritten: Option<String>,
}

/// The text to write for `config` (validated), whose document is `document`: the document
/// when it loads back to exactly `config`, else the canonical JSON, with a warning that says
/// so (values written down that equal their default are lost then). Refuses secret
/// placeholders, and a canonical form that would not load back either.
fn writable_text(config: &Config, document: Value) -> Result<Written, MutationError> {
    let text = document::to_text(&document);
    refuse_placeholders(&text)?;
    let why = match load_str(&text) {
        Ok(reloaded) if reloaded.config == *config => {
            return Ok(Written {
                text,
                document,
                warnings: reloaded.warnings,
                rewritten: None,
            });
        }
        Ok(_) => "the changed document would not load back to the changed config".to_owned(),
        Err(e) => format!("the changed document would not load back ({e})"),
    };
    let message = format!(
        "the config was rewritten in canonical form; written-down defaults and the key order \
         were lost because {why}"
    );
    tracing::warn!("{message}");
    let text = config.to_canonical_json();
    refuse_placeholders(&text)?;
    let reloaded = load_str(&text)
        .map_err(|e| MutationError::Io(format!("the written config would not load back: {e}")))?;
    if reloaded.config != *config {
        return Err(MutationError::Io(
            "the written config would not load back unchanged".to_owned(),
        ));
    }
    let mut warnings = reloaded.warnings;
    warnings.push(Issue::warning("", message.clone()));
    Ok(Written {
        document: document::canonical(config),
        text,
        warnings,
        rewritten: Some(message),
    })
}

/// Loads file bytes: the validated config and the parsed document.
fn load_document(bytes: &[u8]) -> Result<(Loaded, Value), ConfigError> {
    let text = decode(bytes)?;
    let document: Value = serde_json::from_str(&text).map_err(|e| ConfigError::Syntax {
        line: e.line(),
        column: e.column(),
        message: e.to_string(),
    })?;
    Ok((load_value(&document)?, document))
}

/// The result of [`ConfigStore::apply_mutation_detailed`].
#[derive(Debug, Clone)]
pub struct AppliedMutation {
    /// The revision the change was based on.
    pub base: Revision,
    /// The new running revision (equal to `base` when nothing changed).
    pub revision: Revision,
    /// The config before the change.
    pub before: Arc<Config>,
    /// The config after the change.
    pub after: Arc<Config>,
    /// Set when the file had to be rewritten in canonical form (see
    /// [`ConfigSnapshot::rewritten`]): the warning for the operator.
    pub rewritten: Option<String>,
}

/// The checks [`ConfigStore::apply_mutation`] makes before it writes, for a config that has
/// already been validated: no secret placeholder in it, and its canonical JSON loads back to
/// exactly this config. A change that has to succeed elsewhere first (the shared config of a
/// cluster, stored on a majority before the controller writes it) runs these before that.
pub fn check_writable(config: &Config) -> Result<(), MutationError> {
    let text = config.to_canonical_json();
    refuse_placeholders(&text)?;
    let reloaded = load_str(&text)
        .map_err(|e| MutationError::Io(format!("the written config would not load back: {e}")))?;
    if reloaded.config != *config {
        return Err(MutationError::Io(
            "the written config would not load back unchanged".to_owned(),
        ));
    }
    Ok(())
}

/// Refuses a serialized config that still holds a secret placeholder.
fn refuse_placeholders(text: &str) -> Result<(), MutationError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| MutationError::Io(e.to_string()))?;
    let found = redact::placeholders(&value);
    if found.is_empty() {
        return Ok(());
    }
    Err(MutationError::Invalid(
        found
            .into_iter()
            .map(|path| ConfigProblem {
                path,
                message: format!(
                    "\"{}\" is the placeholder of a redacted secret and cannot be stored; \
                     enter the value",
                    redact::REDACTED
                ),
                line: None,
                column: None,
            })
            .collect(),
    ))
}

fn decode(bytes: &[u8]) -> Result<String, ConfigError> {
    String::from_utf8(bytes.to_vec()).map_err(|e| ConfigError::Syntax {
        line: 1,
        column: 1,
        message: format!("the file is not valid UTF-8: {e}"),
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

    /// In a cluster the config that runs from the start already has placed streams and
    /// multiplexes disabled: a node that runs nothing placed derives the empty overlay, which
    /// is no change, so the first apply must not run them (they would never stop).
    #[test]
    fn placed_streams_and_multiplexes_do_not_run_before_the_first_derivation() {
        let dir = TempDir::new("placed");
        std::fs::write(
            dir.file(),
            r#"{ "version": 1,
              "http": { "listeners": [ { "bind": "127.0.0.1:18000" }, { "bind": "127.0.0.1:18001", "roles": ["cluster"] } ] },
              "streams": [ { "id": "tv", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }],
                             "placement": { "ingest": "g" } },
                           { "id": "local", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] } ],
              "multiplexes": [ { "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000,
                  "network_id": 1, "network_name": "n",
                  "services": [ { "stream": "local", "service_id": 1 } ],
                  "placement": { "group": "g" } } ],
              "cluster": { "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
                "nodes": [ { "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller", "ingest"] } ],
                "groups": [ { "id": "g", "nodes": ["a"], "roles": ["ingest"] } ] } }"#,
        )
        .expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let state = store.effective_state();
        assert!(!state.config.stream("tv").expect("tv").enabled);
        assert!(state.config.stream("local").expect("local").enabled);
        assert!(!state.config.multiplex("m").expect("m").enabled);
        // The derivation of a node that runs nothing placed changes nothing.
        assert!(!store.set_overlay(Overlay::default()));
    }

    #[test]
    fn the_script_switch_is_refused_through_a_mutation_but_loads_from_the_file() {
        let dir = TempDir::new("hook-scripts");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let before = std::fs::read(dir.file()).expect("read");
        for change in [
            (|c: &mut Config| c.settings.hook_scripts.enabled = true) as fn(&mut Config),
            |c: &mut Config| c.settings.hook_scripts.dir = "/srv/hooks".to_owned(),
            |c: &mut Config| {
                c.settings.hook_scripts.uid = Some(990);
                c.settings.hook_scripts.gid = Some(990);
            },
        ] {
            let rev = store.revision();
            let refused = store.apply_mutation(rev.short(), |c: &mut Config| {
                change(c);
                Ok(())
            });
            let Err(MutationError::Invalid(problems)) = refused else {
                panic!("expected a refusal, got {refused:?}");
            };
            assert_eq!(problems[0].path, HOOK_SCRIPTS_PATH);
            assert_eq!(problems[0].message, HOOK_SCRIPTS_FILE_ONLY);
            assert_eq!(std::fs::read(dir.file()).expect("read"), before);
        }
        // The file may switch it; the change is restart-required, and further API changes
        // that leave it alone are fine.
        let text = String::from_utf8(before).expect("utf8").replacen(
            "\"version\": 1",
            "\"version\": 1, \"settings\": { \"hook_scripts\": { \"enabled\": true } }",
            1,
        );
        std::fs::write(dir.file(), text).expect("write");
        assert!(matches!(store.reload(), ReloadOutcome::Changed { .. }));
        assert!(store.config().settings.hook_scripts.enabled);
        assert!(!store.boot_settings().hook_scripts.enabled);
        assert!(
            store
                .restart_required()
                .iter()
                .any(|p| p.contains("hook_scripts"))
        );
        let rev = store.revision();
        store
            .apply_mutation(rev.short(), |c: &mut Config| {
                c.settings.hook_scripts.enabled = true;
                Ok(())
            })
            .expect("an unchanged switch is no refusal");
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
    fn the_extra_check_refuses_reloads_and_mutations_and_keeps_its_warnings() {
        let dir = TempDir::new("extra");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        // A stand-in for the TLS check: a stream named "bad" is an error, "warn" a warning.
        store.set_extra_check(Arc::new(|running: Option<&Config>, next: &Config| {
            assert!(running.is_some());
            next.streams
                .iter()
                .filter_map(|s| match s.name.as_deref() {
                    Some("bad") => Some(Issue::error("streams[0].name", "refused by the check")),
                    Some("warn") => Some(Issue::warning("streams[0].name", "noted by the check")),
                    _ => None,
                })
                .collect()
        }));
        let rev = store.revision();
        let refused = store.apply_mutation(rev.short(), |c: &mut Config| {
            c.streams[0].name = Some("bad".to_owned());
            Ok(())
        });
        let Err(MutationError::Invalid(problems)) = refused else {
            panic!("expected a refused mutation, got {refused:?}");
        };
        assert_eq!(problems[0].message, "refused by the check");
        assert_eq!(store.revision(), rev);
        let rev = store
            .apply_mutation(rev.short(), |c: &mut Config| {
                c.streams[0].name = Some("warn".to_owned());
                Ok(())
            })
            .expect("a warning does not refuse");
        assert!(
            store
                .snapshot()
                .warnings
                .iter()
                .any(|w| w.message == "noted by the check")
        );
        std::fs::write(
            dir.file(),
            ONE.replace(r#""id": "a","#, r#""id": "a", "name": "bad","#),
        )
        .expect("write");
        assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
        assert_eq!(store.revision(), rev, "the running config stays");
    }

    fn rename_a(c: &mut Config) -> Result<(), MutationError> {
        c.streams[0].name = Some("Renamed".to_owned());
        Ok(())
    }

    #[test]
    fn mutation_checks_revision_validates_and_writes_back() {
        let dir = TempDir::new("mutate");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let mut events = store.subscribe();
        let rev = store.revision();
        assert_eq!(
            store.apply_mutation("0000000000000000", rename_a),
            Err(MutationError::Conflict {
                current: rev.clone()
            })
        );
        let invalid = store.apply_mutation(rev.short(), |c: &mut Config| {
            c.streams[0].id = "Invalid Id".to_owned();
            Ok(())
        });
        assert!(matches!(invalid, Err(MutationError::Invalid(_))));
        let rejected = store.apply_mutation(rev.short(), |_: &mut Config| {
            Err(MutationError::rejected(404, "stream_not_found", "nope"))
        });
        assert!(matches!(
            rejected,
            Err(MutationError::Rejected { status: 404, .. })
        ));
        assert_eq!(std::fs::read_to_string(dir.file()).expect("read"), ONE);

        let new = store
            .apply_mutation(rev.short(), rename_a)
            .expect("mutation");
        assert_ne!(new, rev);
        assert_eq!(store.revision(), new);
        assert_eq!(store.config().streams[0].name.as_deref(), Some("Renamed"));
        let on_disk = std::fs::read(dir.file()).expect("read");
        assert_eq!(Revision::of(&on_disk), new);
        assert_eq!(
            std::fs::read_to_string(crate::write::backup_path(&dir.file())).expect("bak"),
            ONE
        );
        let Ok(ConfigEvent::Changed {
            revision,
            diff,
            source,
        }) = events.try_recv()
        else {
            panic!("expected config.changed");
        };
        assert_eq!((revision, source), (new.clone(), ChangeSource::Api));
        assert_eq!(diff.stream("a"), Some(StreamChange::UpdateMeta));
        // The watcher event of the own write is ignored.
        assert!(matches!(store.reload(), ReloadOutcome::OwnWrite));
        assert!(events.try_recv().is_err());
        // The old revision is stale now.
        assert!(matches!(
            store.apply_mutation(rev.short(), rename_a),
            Err(MutationError::Conflict { current }) if current == new
        ));
    }

    /// A reader that sees a new config (API `GET /config`, a hook, the audit, the cluster
    /// sync) must find its version in the history (`GET /config/history`): the version is
    /// saved before the config becomes visible, for mutations and reloads alike.
    #[test]
    fn a_new_config_is_visible_only_after_its_version_is_saved() {
        let dir = TempDir::new("publish-order");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let seen = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let record = Arc::clone(&seen);
        store
            .inner
            .on_publish
            .0
            .set(Box::new(move |s: &ConfigStore| {
                let revision = s.revision();
                let found = s
                    .history()
                    .find(revision.as_str())
                    .expect("history")
                    .is_some();
                record
                    .lock()
                    .expect("probe")
                    .push((revision.short().to_owned(), found));
            }))
            .unwrap_or_else(|_| panic!("probe set twice"));

        let mutated = store
            .apply_mutation(store.revision().short(), rename_a)
            .expect("mutation");
        std::fs::write(dir.file(), TWO).expect("write");
        let ReloadOutcome::Changed {
            revision: reloaded, ..
        } = store.reload()
        else {
            panic!("expected a reload");
        };

        let seen = seen.lock().expect("probe").clone();
        assert_eq!(
            seen,
            vec![
                (mutated.short().to_owned(), true),
                (reloaded.short().to_owned(), true),
            ],
            "every published revision must already have its version"
        );
    }

    /// A version that cannot be saved does not hold a change back: the file is written, so
    /// the running config follows it (the revision just has no version).
    #[test]
    fn a_version_that_cannot_be_saved_still_applies_the_change() {
        let dir = TempDir::new("history-fails");
        // `data_dir` is a regular file, so the history directory below it cannot be created.
        let blocker = dir.0.join("not-a-dir");
        std::fs::write(&blocker, b"").expect("blocker");
        let text = ONE.replacen(
            "\"version\": 1",
            &format!(
                "\"version\": 1, \"settings\": {{ \"data_dir\": {} }}",
                serde_json::to_string(&blocker.display().to_string()).expect("json")
            ),
            1,
        );
        std::fs::write(dir.file(), text).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let new = store
            .apply_mutation(store.revision().short(), rename_a)
            .expect("mutation");
        assert_eq!(store.revision(), new);
        assert_eq!(Revision::of(&std::fs::read(dir.file()).expect("read")), new);
        assert!(store.history().list().is_err());
    }

    #[test]
    fn an_external_change_not_yet_loaded_is_a_conflict() {
        let dir = TempDir::new("external");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let rev = store.revision();
        std::fs::write(dir.file(), TWO).expect("write");
        assert_eq!(
            store.apply_mutation(rev.as_str(), rename_a),
            Err(MutationError::Conflict {
                current: rev.clone()
            })
        );
        // Nothing was overwritten.
        assert_eq!(std::fs::read_to_string(dir.file()).expect("read"), TWO);
        assert_eq!(store.revision(), rev);
    }

    #[test]
    fn an_external_edit_during_a_mutation_is_a_conflict_and_survives() {
        let dir = TempDir::new("external-during");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let rev = store.revision();
        let file = dir.file();
        // The edit lands after the store compared the file with the running revision and
        // before it replaces the file: the window between read and rename.
        let result = store.apply_mutation(rev.as_str(), |c: &mut Config| {
            std::fs::write(&file, TWO).expect("external write");
            rename_a(c)
        });
        assert_eq!(
            result,
            Err(MutationError::Conflict {
                current: rev.clone()
            })
        );
        assert_eq!(std::fs::read_to_string(dir.file()).expect("read"), TWO);
        assert_eq!(store.revision(), rev);
        // No temporary file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir.0)
            .expect("dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn concurrent_mutations_with_one_revision_let_exactly_one_win() {
        let dir = TempDir::new("race");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let rev = store.revision().short().to_owned();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let store = store.clone();
                let rev = rev.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    store.apply_mutation(&rev, move |c: &mut Config| {
                        c.streams[0].name = Some(format!("writer {n}"));
                        Ok(())
                    })
                })
            })
            .collect();
        let results: Vec<_> = threads
            .into_iter()
            .map(|t| t.join().expect("thread"))
            .collect();
        let won: Vec<_> = results.iter().filter(|r| r.is_ok()).collect();
        assert_eq!(won.len(), 1, "{results:?}");
        let winner = won[0].clone().expect("ok");
        for r in &results {
            if let Err(e) = r {
                assert_eq!(
                    e,
                    &MutationError::Conflict {
                        current: winner.clone()
                    }
                );
            }
        }
        assert_eq!(
            Revision::of(&std::fs::read(dir.file()).expect("read")),
            winner
        );
    }

    #[test]
    fn writing_back_an_unchanged_config_keeps_the_file_byte_identical() {
        let dir = TempDir::new("identical");
        // Even a hand-written file stays as it is when nothing changes ...
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let mut events = store.subscribe();
        let base = store.revision();
        let same = store
            .apply_mutation(base.short(), |_: &mut Config| Ok(()))
            .expect("unchanged");
        assert_eq!(same, base);
        assert_eq!(std::fs::read(dir.file()).expect("read"), ONE.as_bytes());
        assert!(events.try_recv().is_err());
        // ... a change writes the document in the usual style ...
        let first = store
            .apply_mutation(base.short(), rename_a)
            .expect("change");
        let written = std::fs::read(dir.file()).expect("read");
        let mtime = std::fs::metadata(dir.file())
            .and_then(|m| m.modified())
            .ok();
        assert_eq!(
            written,
            crate::document::to_text(&store.document()).as_bytes()
        );
        let _ = events.try_recv();
        // ... after which an unchanged write-back changes nothing at all.
        let second = store
            .apply_mutation(first.short(), |_: &mut Config| Ok(()))
            .expect("unchanged");
        assert_eq!(second, first);
        assert_eq!(std::fs::read(dir.file()).expect("read"), written);
        assert_eq!(
            std::fs::metadata(dir.file())
                .and_then(|m| m.modified())
                .ok(),
            mtime
        );
        assert!(events.try_recv().is_err());
    }

    /// A file that writes two defaults down (`flush_ms`, `warm_on_degraded`), keys not in the
    /// model's order.
    const PINNED: &str = r#"{
  "streams": [
    { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] }
  ],
  "settings": {
    "udp_flush_ms": 4,
    "flush_ms": 5,
    "failover": { "warm_on_degraded": false }
  },
  "version": 1
}
"#;

    fn keys_of(v: &Value) -> Vec<String> {
        v.as_object().expect("object").keys().cloned().collect()
    }

    #[test]
    fn explicit_defaults_and_key_order_survive_a_typed_change() {
        let dir = TempDir::new("pinned-typed");
        std::fs::write(dir.file(), PINNED).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        store
            .apply_mutation(store.revision().short(), rename_a)
            .expect("change");
        let doc: Value =
            serde_json::from_slice(&std::fs::read(dir.file()).expect("read")).expect("json");
        assert_eq!(keys_of(&doc), ["streams", "settings", "version"]);
        assert_eq!(doc["settings"]["flush_ms"], 5);
        assert_eq!(doc["settings"]["udp_flush_ms"], 4);
        assert_eq!(doc["settings"]["failover"]["warm_on_degraded"], false);
        assert_eq!(doc["streams"][0]["name"], "Renamed");
        assert_eq!(*store.document(), doc);
    }

    #[test]
    fn a_document_that_does_not_load_back_is_written_canonical_with_a_warning() {
        let dir = TempDir::new("fallback");
        std::fs::write(dir.file(), PINNED).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let meta = MutationMeta::default();
        let applied = store
            .apply_draft_as(&meta, store.revision().short(), |d: &mut Draft| {
                rename_a(d)?;
                // A document that would load to another config than the change made.
                d.document_mut()["settings"]["flush_ms"] = Value::from(7);
                Ok(())
            })
            .expect("written");
        let message = applied.rewritten.expect("a warning");
        assert!(message.contains("rewritten in canonical form"), "{message}");
        assert_eq!(
            std::fs::read_to_string(dir.file()).expect("read"),
            store.config().to_canonical_json()
        );
        assert_eq!(store.config().settings.flush_ms, 5);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.rewritten.as_deref(), Some(message.as_str()));
        assert!(snapshot.warnings.iter().any(|w| w.message == message));
        // The next write that keeps the document clears it.
        store
            .apply_mutation(store.revision().short(), |c: &mut Config| {
                c.streams[0].name = Some("Again".to_owned());
                Ok(())
            })
            .expect("change");
        assert!(store.snapshot().rewritten.is_none());
    }

    #[test]
    fn a_document_edit_pins_a_default_and_a_removal_removes_it() {
        let dir = TempDir::new("pinned-doc");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let meta = MutationMeta::default();
        let pinned = store
            .apply_draft_as(&meta, store.revision().short(), |d: &mut Draft| {
                d.edit_document(&[], |next, _| {
                    next["settings"] = serde_json::json!({ "flush_ms": 5, "udp_flush_ms": 4 });
                    Ok(())
                })
            })
            .expect("pin");
        assert_ne!(pinned.revision, pinned.base, "pinning defaults is a change");
        assert_eq!(pinned.before, pinned.after, "the typed config is the same");
        assert_eq!(store.document()["settings"]["flush_ms"], 5);
        // A later typed change keeps the pins.
        store
            .apply_mutation(store.revision().short(), rename_a)
            .expect("change");
        assert_eq!(store.document()["settings"]["udp_flush_ms"], 4);
        // Removing the key removes it from the file.
        store
            .apply_draft_as(&meta, store.revision().short(), |d: &mut Draft| {
                d.edit_document(&[], |next, _| {
                    next["settings"]
                        .as_object_mut()
                        .expect("settings")
                        .shift_remove("flush_ms");
                    Ok(())
                })
            })
            .expect("unpin");
        let text = std::fs::read_to_string(dir.file()).expect("read");
        assert!(!text.contains("\"flush_ms\""), "{text}");
        assert!(text.contains("\"udp_flush_ms\": 4"), "{text}");
    }

    #[test]
    fn read_only_refuses_mutations() {
        let dir = TempDir::new("readonly");
        std::fs::write(dir.file(), ONE).expect("write");
        let ro = ConfigStore::open_with(dir.file(), true).expect("open");
        assert_eq!(
            ro.apply_mutation(ro.revision().short(), rename_a),
            Err(MutationError::ReadOnly)
        );
        let text = ONE.replace(
            r#""version": 1,"#,
            r#""version": 1, "settings": { "config_writable": false },"#,
        );
        std::fs::write(dir.file(), text).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        assert!(!store.is_writable());
        assert_eq!(
            store.apply_mutation(store.revision().short(), rename_a),
            Err(MutationError::ReadOnly)
        );
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = TempDir::new("writefail");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let rev = store.revision();
        let mut events = store.subscribe();
        // A non-empty directory in place of the backup makes the write fail (even as root).
        let bak = crate::write::backup_path(&dir.file());
        std::fs::create_dir(&bak).expect("dir");
        std::fs::write(bak.join("x"), b"x").expect("write");
        assert!(matches!(
            store.apply_mutation(rev.short(), rename_a),
            Err(MutationError::Io(_))
        ));
        assert_eq!(store.revision(), rev);
        assert_eq!(store.config().streams[0].name, None);
        assert_eq!(std::fs::read_to_string(dir.file()).expect("read"), ONE);
        assert!(events.try_recv().is_err());
        // Once the obstacle is gone the same revision still works.
        std::fs::remove_dir_all(&bak).expect("rm");
        assert!(store.apply_mutation(rev.short(), rename_a).is_ok());
    }

    #[test]
    fn placeholders_never_reach_the_file() {
        let dir = TempDir::new("placeholder");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let result = store.apply_mutation(store.revision().short(), |c: &mut Config| {
            c.auth.backends.push(crate::model::AuthBackend::Static(
                crate::model::StaticAuthBackend {
                    id: "l".into(),
                    tokens: vec![crate::model::StaticToken {
                        token: crate::Secret::new(crate::redact::REDACTED),
                        user: None,
                        streams: Vec::new(),
                        expires: None,
                    }],
                    users: Vec::new(),
                    recheck_s: 0,
                },
            ));
            Ok(())
        });
        let Err(MutationError::Invalid(problems)) = result else {
            panic!("expected invalid, got {result:?}");
        };
        assert_eq!(problems[0].path, "auth.backends[0].tokens[0].token");
        assert_eq!(std::fs::read_to_string(dir.file()).expect("read"), ONE);
    }

    #[test]
    fn own_write_bytes_from_outside_later_are_a_normal_change() {
        let dir = TempDir::new("ownlater");
        std::fs::write(dir.file(), ONE).expect("write");
        let store = ConfigStore::open(dir.file()).expect("open");
        let written = store
            .apply_mutation(store.revision().short(), rename_a)
            .expect("mutation");
        let own = std::fs::read(dir.file()).expect("read");
        std::fs::write(dir.file(), TWO).expect("write");
        assert!(matches!(store.reload(), ReloadOutcome::Changed { .. }));
        // Restoring the bytes of the earlier own write must be applied, not ignored.
        std::fs::write(dir.file(), own).expect("write");
        assert!(matches!(
            store.reload(),
            ReloadOutcome::Changed { revision, .. } if revision == written
        ));
    }
}
