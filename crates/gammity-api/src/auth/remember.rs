//! "Keep me signed in": remembered dashboard logins that survive a restart of gammity.
//!
//! A login with `remember` gets, besides the session cookie, a long-lived `gammity_remember`
//! cookie (`HttpOnly; SameSite=Lax; Path=/`; over HTTPS `__Host-gammity_remember` with
//! `Secure`) holding a
//! split token `<selector>.<verifier>`: 16 random bytes that name the remembered login and 32
//! random bytes that prove it, both as hex. The server keeps the remembered logins in
//! `<data_dir>/auth/remember.json` (mode 0600, replaced atomically by a writer thread of its
//! own): per login the selector,
//! the SHA-256 of the verifier (never the verifier itself), the user, when it was created and
//! last used, when it expires, a label from the browser's `User-Agent`, and the credential
//! fingerprint of the user at that moment ([`super::credential_fingerprint`]).
//!
//! A request without a valid session but with a remember cookie is *exchanged* by the guard
//! (only same-origin `GET`/`HEAD`, see the router; never with an API token): when the
//! fingerprint of the
//! user still matches, a fresh session (with its own CSRF token) is created and the remember
//! token is rotated: a new verifier replaces the old one (refresh-token rotation). Presenting
//! an old verifier again after [`GRACE`] is a *reuse*: somebody copied the cookie, so every
//! remembered login of that user is revoked and the reuse is recorded in the audit log.
//! Within the grace period the answer of the first exchange is repeated to the same client
//! (address bucket and `User-Agent`; parallel requests of one browser), from memory only;
//! another client gets no answer and revokes nothing.
//!
//! A remembered login ends when it expires (`auth.remember_days` after its last use; `0` ends
//! all), at logout, when the user signs it out (one device, or everywhere), when an admin signs
//! out all devices of the user, and when the user's fingerprint changes: a new password, a
//! change of the second factor, of the role, of `enabled` or `allow`, `must_change_password`,
//! or the user being removed, by whoever (the dashboard, the CLI, an edit of the file, a
//! restore, the shared config of a cluster). An own change keeps only the caller's own device
//! (its token is rotated to the new fingerprint, like the session).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::crypto::{ct_eq, hex, random_hex, sha256, sha256_hex};
use super::session::NewLogin;

/// Name of the remember cookie on plain HTTP.
pub const REMEMBER_COOKIE: &str = "gammity_remember";
/// Name of the remember cookie when it is `Secure`: the `__Host-` prefix makes the browser
/// refuse it unless it is `Secure`, has `Path=/` and no `Domain` (no sibling host can plant or
/// widen it).
pub const REMEMBER_COOKIE_SECURE: &str = "__Host-gammity_remember";
/// How long after a rotation the previous verifier is answered with the result of that
/// rotation instead of counting as a reuse.
pub const GRACE: Duration = Duration::from_secs(30);
/// Upper bound of remembered logins; beyond it the least recently used one is dropped.
const MAX_TOKENS: usize = 10_000;
/// Upper bound of remembered logins per user; beyond it the user's least recently used one is
/// dropped.
const MAX_PER_USER: usize = 100;
/// Largest file that is read.
const MAX_FILE: u64 = 16 * 1024 * 1024;
/// Version of the file format.
const FILE_VERSION: u32 = 1;
/// Longest stored label.
const MAX_LABEL: usize = 80;
/// Hex characters of the selector and the verifier.
const SELECTOR_HEX: usize = 32;
const VERIFIER_HEX: usize = 64;

/// Distinguishes temporary files of one process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The current time in Unix milliseconds.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// One remembered login, as stored in the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Public id (shown in the device list, used to sign it out); not part of the cookie.
    pub id: String,
    /// The first half of the cookie value; names the login.
    selector: String,
    /// SHA-256 (hex) of the current verifier.
    hash: String,
    /// SHA-256 (hex) of the verifier before the last rotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_hash: Option<String>,
    /// When the last rotation happened (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rotated_ms: Option<u64>,
    /// User name.
    pub user: String,
    /// When the login was made (Unix milliseconds).
    pub created_ms: u64,
    /// When it was last exchanged for a session (Unix milliseconds).
    pub last_used_ms: u64,
    /// When it expires unless used before (Unix milliseconds).
    pub expires_ms: u64,
    /// The browser and system, from the `User-Agent` of the login.
    pub label: String,
    /// The credential fingerprint of the user (hex), see [`super::credential_fingerprint`].
    fingerprint: String,
    /// The user had two-factor authentication when the token was issued (or last rotated by
    /// an own change): the token stands for a login with the second factor.
    pub two_factor: bool,
    /// `auth.require_2fa` applied to the user when the token was issued; a change of that
    /// forces a new login.
    pub required_2fa: bool,
}

impl Record {
    /// The selector (the part of the cookie value before the dot).
    #[must_use]
    pub fn selector(&self) -> &str {
        &self.selector
    }

    /// Whether the record was issued for credential fingerprint `fingerprint`.
    #[must_use]
    pub fn has_fingerprint(&self, fingerprint: &[u8; 32]) -> bool {
        ct_eq(self.fingerprint.as_bytes(), hex(fingerprint).as_bytes())
    }

    fn live(&self, now_ms: u64, lifetime_ms: u64) -> bool {
        lifetime_ms > 0
            && now_ms < self.expires_ms
            && now_ms < self.last_used_ms.saturating_add(lifetime_ms)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    #[serde(default)]
    tokens: Vec<Record>,
}

/// What a new remembered login is issued for.
#[derive(Debug, Clone)]
pub struct Issue<'a> {
    /// User name.
    pub user: &'a str,
    /// The user's credential fingerprint.
    pub fingerprint: [u8; 32],
    /// The user has two-factor authentication (and gave the second factor at this login).
    pub two_factor: bool,
    /// `auth.require_2fa` applies to the user.
    pub required_2fa: bool,
    /// Label of the browser.
    pub label: String,
}

/// A newly issued (or rotated) token.
#[derive(Debug, Clone)]
pub struct Issued {
    /// The cookie value; shown to the client once.
    pub token: String,
    /// The public id of the remembered login.
    pub id: String,
    /// Its selector.
    pub selector: String,
}

/// What the validation of an exchange decided.
#[derive(Debug)]
pub enum Admit {
    /// Valid: the session created for it.
    Session(NewLogin),
    /// No longer valid (credentials changed, user gone): the remembered login is deleted.
    Invalid(&'static str),
    /// Not now (not allowed from this address, no randomness): kept as it is.
    Refused,
}

/// The outcome of [`RememberStore::exchange`].
#[derive(Debug)]
pub enum Exchange {
    /// Not a remember token, or none that is stored.
    Unknown,
    /// Valid: a session was created and the token rotated.
    Rotated {
        /// The record after the rotation.
        record: Record,
        /// The new session.
        login: NewLogin,
        /// The new cookie value.
        token: String,
    },
    /// The previous verifier within [`GRACE`]: the same answer again.
    Replay {
        /// The record.
        record: Record,
        /// The session created by the rotation.
        login: NewLogin,
        /// The cookie value the rotation issued.
        token: String,
    },
    /// The previous verifier within [`GRACE`], but the answer is not known (any more): ignored.
    Stale,
    /// Expired or no longer valid: deleted.
    Invalid {
        /// The deleted record.
        record: Record,
        /// Why.
        reason: &'static str,
    },
    /// Valid but refused for now; kept.
    Refused,
    /// An old verifier was presented again: every remembered login of the user was revoked.
    Reuse {
        /// The user.
        user: String,
        /// The revoked records.
        revoked: Vec<Record>,
    },
}

/// The fingerprint an own change in progress is about to produce for a remembered login.
#[derive(Debug, Clone, Copy)]
pub struct Next {
    /// The new credential fingerprint.
    pub fingerprint: [u8; 32],
    /// Whether the user has two-factor authentication after the change.
    pub two_factor: bool,
}

/// The answer of a rotation, kept for [`GRACE`] (in memory only) for a repeated exchange.
#[derive(Debug)]
struct Replay {
    selector: String,
    /// SHA-256 over the address bucket and the `User-Agent` of the client that rotated: only
    /// the same client gets the answer again.
    client: [u8; 32],
    session: Zeroizing<String>,
    csrf: Zeroizing<String>,
    token: Zeroizing<String>,
    at_ms: u64,
}

#[derive(Debug, Default)]
struct State {
    records: Vec<Record>,
    /// Own changes in progress, per selector.
    next: HashMap<String, Next>,
    /// Answers of recent rotations, by the SHA-256 of the token they replaced.
    replays: HashMap<[u8; 32], Replay>,
}

/// What waits for the writer thread.
#[derive(Debug, Default)]
struct Queue {
    /// The newest snapshot not written yet (an older one is replaced: only the last counts).
    next: Option<(u64, Vec<Record>)>,
    /// Sequence number of the last queued snapshot.
    queued: u64,
    /// Sequence number of the last written (or failed) snapshot.
    written: u64,
    /// The store is gone: write what is queued and stop.
    closed: bool,
}

#[derive(Debug, Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    /// The last write failed.
    failed: AtomicBool,
}

/// The remembered logins of this server. Changes are written to the file by a thread of its
/// own (never on the async workers, never under the lock of the records).
#[derive(Debug)]
pub struct RememberStore {
    state: Mutex<State>,
    /// The writer; `None` keeps everything in memory (tests).
    shared: Option<Arc<Shared>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    /// See [`GRACE`]; adjustable for tests.
    grace_ms: AtomicU64,
}

impl Drop for RememberStore {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            lock_queue(shared).closed = true;
            shared.wake.notify_all();
        }
        let handle = self
            .writer
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

fn lock_queue(shared: &Shared) -> MutexGuard<'_, Queue> {
    shared.queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The writer thread: writes the newest queued snapshot until the store is dropped.
fn write_loop(path: &Path, shared: &Shared) {
    loop {
        let (seq, records) = {
            let mut queue = lock_queue(shared);
            loop {
                if let Some(next) = queue.next.take() {
                    break next;
                }
                if queue.closed {
                    return;
                }
                queue = shared
                    .wake
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let was_failed = shared.failed.load(Ordering::Relaxed);
        match store(path, &records) {
            Ok(()) => {
                if was_failed {
                    tracing::info!(path = %path.display(), "remembered logins are written again");
                }
                shared.failed.store(false, Ordering::Relaxed);
            }
            Err(e) => {
                if !was_failed {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "cannot write the remembered logins: they work until gammity restarts,                          and are not exchanged meanwhile"
                    );
                }
                shared.failed.store(true, Ordering::Relaxed);
            }
        }
        lock_queue(shared).written = seq;
        shared.wake.notify_all();
    }
}

/// A token split into selector and verifier, when it has the right shape.
fn split(token: &str) -> Option<(&str, &str)> {
    let (selector, verifier) = token.split_once('.')?;
    let hex_of = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
    (hex_of(selector, SELECTOR_HEX) && hex_of(verifier, VERIFIER_HEX))
        .then_some((selector, verifier))
}

/// The index of the record with `selector`. Every record is compared (in constant time per
/// selector).
fn find(records: &[Record], selector: &str) -> Option<usize> {
    let mut found = None;
    for (i, r) in records.iter().enumerate() {
        if ct_eq(r.selector.as_bytes(), selector.as_bytes()) && found.is_none() {
            found = Some(i);
        }
    }
    found
}

impl RememberStore {
    /// The remembered logins of `path` (read now; a missing file is empty, an unreadable one
    /// is logged and replaced at the next change). `None` keeps them in memory only.
    #[must_use]
    pub fn open(path: Option<PathBuf>) -> Self {
        let records = path.as_deref().map(load).unwrap_or_default();
        let (shared, writer) = match path {
            Some(path) => {
                let shared = Arc::new(Shared::default());
                let thread_shared = Arc::clone(&shared);
                let handle = std::thread::Builder::new()
                    .name("remember-writer".to_owned())
                    .spawn(move || write_loop(&path, &thread_shared))
                    .map_err(|e| {
                        tracing::warn!(error = %e, "cannot start the writer of the remembered logins");
                    })
                    .ok();
                (handle.is_some().then_some(shared), handle)
            }
            None => (None, None),
        };
        Self {
            state: Mutex::new(State {
                records,
                ..State::default()
            }),
            shared,
            writer: Mutex::new(writer),
            grace_ms: AtomicU64::new(u64::try_from(GRACE.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a snapshot of the records for the writer (called under the lock of the records,
    /// so snapshots are queued in the order of the changes; the write itself happens later, on
    /// the writer thread).
    fn save(&self, state: &mut State) {
        let Some(shared) = &self.shared else {
            return;
        };
        let snapshot = state.records.clone();
        let mut queue = lock_queue(shared);
        queue.queued += 1;
        let seq = queue.queued;
        queue.next = Some((seq, snapshot));
        drop(queue);
        shared.wake.notify_all();
    }

    /// Waits until every change made so far is in the file (or its write failed). Blocking.
    pub fn flush(&self) {
        let Some(shared) = &self.shared else {
            return;
        };
        let mut queue = lock_queue(shared);
        let target = queue.queued;
        while queue.written < target {
            queue = shared
                .wake
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whether the last write of the file failed. While it does, no token is exchanged: a
    /// rotation that never reached the file would make the old cookie a "reuse" after a
    /// restart.
    #[must_use]
    pub fn write_failed(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|s| s.failed.load(Ordering::Relaxed))
    }

    /// Changes [`GRACE`] (tests).
    #[doc(hidden)]
    pub fn set_grace(&self, grace: Duration) {
        self.grace_ms.store(
            u64::try_from(grace.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// Deletes the records whose user `exists` denies (at start: users removed while gammity
    /// was not running). Returns how many.
    pub fn drop_users(&self, mut exists: impl FnMut(&str) -> bool) -> usize {
        let mut state = self.lock();
        let before = state.records.len();
        state.records.retain(|r| exists(&r.user));
        let removed = before - state.records.len();
        if removed > 0 {
            self.save(&mut state);
        }
        removed
    }

    /// Issues a new remembered login that lives `lifetime_ms` from `now_ms`. `None` when the OS
    /// has no randomness.
    pub fn issue(&self, new: &Issue<'_>, lifetime_ms: u64, now_ms: u64) -> Option<Issued> {
        let id = random_hex(16)?;
        let selector = random_hex(16)?;
        let verifier = Zeroizing::new(random_hex(32)?);
        let mut label: String = new.label.chars().filter(|c| !c.is_control()).collect();
        if label.chars().count() > MAX_LABEL {
            label = label.chars().take(MAX_LABEL).collect();
        }
        let record = Record {
            id: id.clone(),
            selector: selector.clone(),
            hash: sha256_hex(verifier.as_bytes()),
            previous_hash: None,
            rotated_ms: None,
            user: new.user.to_owned(),
            created_ms: now_ms,
            last_used_ms: now_ms,
            expires_ms: now_ms.saturating_add(lifetime_ms),
            label,
            fingerprint: hex(&new.fingerprint),
            two_factor: new.two_factor,
            required_2fa: new.required_2fa,
        };
        let mut state = self.lock();
        state.records.retain(|r| r.live(now_ms, lifetime_ms));
        let own = state.records.iter().filter(|r| r.user == new.user).count();
        if own >= MAX_PER_USER
            && let Some(oldest) = state
                .records
                .iter()
                .enumerate()
                .filter(|(_, r)| r.user == new.user)
                .min_by_key(|(_, r)| r.last_used_ms)
                .map(|(i, _)| i)
        {
            state.records.remove(oldest);
        }
        if state.records.len() >= MAX_TOKENS
            && let Some(oldest) = state
                .records
                .iter()
                .enumerate()
                .min_by_key(|(_, r)| r.last_used_ms)
                .map(|(i, _)| i)
        {
            state.records.remove(oldest);
        }
        state.records.push(record);
        self.save(&mut state);
        Some(Issued {
            token: format!("{selector}.{}", verifier.as_str()),
            id,
            selector,
        })
    }

    /// Exchanges `token` for a session: `admit` validates the stored record against the current
    /// config and creates the session; on success the token is rotated (valid for
    /// `lifetime_ms` from `now_ms`). Everything happens under the store's lock, so two parallel
    /// exchanges of one token cannot both rotate it. `client` identifies the requesting client
    /// (address bucket and `User-Agent`, hashed): a repeated answer within [`GRACE`] only goes
    /// to the client that rotated. Nothing is exchanged while the file cannot be written.
    pub fn exchange(
        &self,
        token: &str,
        client: &[u8; 32],
        now_ms: u64,
        lifetime_ms: u64,
        admit: impl FnOnce(&Record) -> Admit,
    ) -> Exchange {
        let Some((selector, verifier)) = split(token) else {
            return Exchange::Unknown;
        };
        if self.write_failed() {
            return Exchange::Refused;
        }
        let presented = sha256_hex(verifier.as_bytes());
        let mut state = self.lock();
        let grace_ms = self.grace_ms.load(Ordering::Relaxed);
        state
            .replays
            .retain(|_, r| now_ms.saturating_sub(r.at_ms) < grace_ms);
        let Some(index) = find(&state.records, selector) else {
            return Exchange::Unknown;
        };
        let record = &state.records[index];
        if !ct_eq(record.hash.as_bytes(), presented.as_bytes()) {
            let previous = record
                .previous_hash
                .as_deref()
                .is_some_and(|p| ct_eq(p.as_bytes(), presented.as_bytes()));
            let recent = record
                .rotated_ms
                .is_some_and(|t| now_ms.saturating_sub(t) < grace_ms);
            if previous && recent {
                let key = sha256(token.as_bytes());
                return match state.replays.get(&key) {
                    Some(r)
                        if ct_eq(r.selector.as_bytes(), selector.as_bytes())
                            && ct_eq(&r.client, client) =>
                    {
                        Exchange::Replay {
                            record: record.clone(),
                            login: NewLogin {
                                token: r.session.to_string(),
                                csrf: r.csrf.to_string(),
                            },
                            token: r.token.to_string(),
                        }
                    }
                    _ => Exchange::Stale,
                };
            }
            // An old (or forged) verifier of a known login: the cookie was copied.
            let user = record.user.clone();
            let (revoked, kept): (Vec<Record>, Vec<Record>) = std::mem::take(&mut state.records)
                .into_iter()
                .partition(|r| r.user == user);
            state.records = kept;
            state
                .replays
                .retain(|_, r| revoked.iter().all(|x| x.selector != r.selector));
            self.save(&mut state);
            return Exchange::Reuse { user, revoked };
        }
        if !record.live(now_ms, lifetime_ms) {
            let record = state.records.remove(index);
            self.save(&mut state);
            return Exchange::Invalid {
                record,
                reason: if lifetime_ms == 0 {
                    "disabled"
                } else {
                    "expired"
                },
            };
        }
        match admit(record) {
            Admit::Refused => Exchange::Refused,
            Admit::Invalid(reason) => {
                let record = state.records.remove(index);
                self.save(&mut state);
                Exchange::Invalid { record, reason }
            }
            Admit::Session(login) => {
                let Some(verifier) = random_hex(32).map(Zeroizing::new) else {
                    return Exchange::Refused;
                };
                let new_token = format!("{selector}.{}", verifier.as_str());
                let entry = &mut state.records[index];
                entry.previous_hash = Some(std::mem::replace(
                    &mut entry.hash,
                    sha256_hex(verifier.as_bytes()),
                ));
                entry.rotated_ms = Some(now_ms);
                entry.last_used_ms = now_ms;
                entry.expires_ms = now_ms.saturating_add(lifetime_ms);
                let record = entry.clone();
                state.replays.insert(
                    sha256(token.as_bytes()),
                    Replay {
                        selector: selector.to_owned(),
                        client: *client,
                        session: Zeroizing::new(login.token.clone()),
                        csrf: Zeroizing::new(login.csrf.clone()),
                        token: Zeroizing::new(new_token.clone()),
                        at_ms: now_ms,
                    },
                );
                self.save(&mut state);
                Exchange::Rotated {
                    record,
                    login,
                    token: new_token,
                }
            }
        }
    }

    /// The record of `token` when it is its current verifier.
    #[must_use]
    pub fn lookup(&self, token: &str) -> Option<Record> {
        let (selector, verifier) = split(token)?;
        let presented = sha256_hex(verifier.as_bytes());
        let state = self.lock();
        let record = &state.records[find(&state.records, selector)?];
        ct_eq(record.hash.as_bytes(), presented.as_bytes()).then(|| record.clone())
    }

    /// Deletes the remembered login of `token` (its current or previous verifier), for a
    /// logout or a new login in the same browser.
    pub fn revoke_token(&self, token: &str) -> Option<Record> {
        let (selector, verifier) = split(token)?;
        let presented = sha256_hex(verifier.as_bytes());
        let mut state = self.lock();
        let index = find(&state.records, selector)?;
        let record = &state.records[index];
        let matches = ct_eq(record.hash.as_bytes(), presented.as_bytes())
            || record
                .previous_hash
                .as_deref()
                .is_some_and(|p| ct_eq(p.as_bytes(), presented.as_bytes()));
        if !matches {
            return None;
        }
        let record = state.records.remove(index);
        state.next.remove(&record.selector);
        self.save(&mut state);
        Some(record)
    }

    /// Deletes the remembered login with public id `id`, when it belongs to `user` (any user
    /// for `None`).
    pub fn revoke_id(&self, user: Option<&str>, id: &str) -> Option<Record> {
        let mut state = self.lock();
        let index = state.records.iter().position(|r| {
            ct_eq(r.id.as_bytes(), id.as_bytes()) && user.is_none_or(|u| r.user == u)
        })?;
        let record = state.records.remove(index);
        state.next.remove(&record.selector);
        self.save(&mut state);
        Some(record)
    }

    /// Deletes every remembered login of `user`.
    pub fn revoke_user(&self, user: &str) -> Vec<Record> {
        let mut state = self.lock();
        let (revoked, kept): (Vec<Record>, Vec<Record>) = std::mem::take(&mut state.records)
            .into_iter()
            .partition(|r| r.user == user);
        state.records = kept;
        if !revoked.is_empty() {
            for r in &revoked {
                state.next.remove(&r.selector);
            }
            self.save(&mut state);
        }
        revoked
    }

    /// The live remembered logins of `user`, most recently used first.
    #[must_use]
    pub fn list(&self, user: &str, now_ms: u64, lifetime_ms: u64) -> Vec<Record> {
        let mut list: Vec<Record> = self
            .lock()
            .records
            .iter()
            .filter(|r| r.user == user && r.live(now_ms, lifetime_ms))
            .cloned()
            .collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.last_used_ms));
        list
    }

    /// Keeps only live records that pass `keep` (given the fingerprint an own change in
    /// progress is about to produce, if any); returns the deleted ones.
    pub fn retain(
        &self,
        now_ms: u64,
        lifetime_ms: u64,
        mut keep: impl FnMut(&Record, Option<&Next>) -> bool,
    ) -> Vec<Record> {
        let mut state = self.lock();
        let next = std::mem::take(&mut state.next);
        let (kept, removed): (Vec<Record>, Vec<Record>) = std::mem::take(&mut state.records)
            .into_iter()
            .partition(|r| r.live(now_ms, lifetime_ms) && keep(r, next.get(&r.selector)));
        state.records = kept;
        state.next = next;
        if !removed.is_empty() {
            for r in &removed {
                state.next.remove(&r.selector);
            }
            self.save(&mut state);
        }
        removed
    }

    /// An own change of the user of `selector` is about to be written: the remembered login
    /// also counts with `next` until the change is done.
    pub fn set_next(&self, selector: &str, next: Next) {
        let mut state = self.lock();
        if find(&state.records, selector).is_some() {
            state.next.insert(selector.to_owned(), next);
        }
    }

    /// The own change was not written.
    pub fn clear_next(&self, selector: &str) {
        self.lock().next.remove(selector);
    }

    /// The own change was written: the remembered login of `selector` takes the expected
    /// fingerprint and gets a new verifier (returned as the new cookie value). `None` when it
    /// is gone, had no expectation or no randomness is available (then it is deleted).
    pub fn rotate_own(
        &self,
        selector: &str,
        required_2fa: bool,
        lifetime_ms: u64,
        now_ms: u64,
    ) -> Option<Issued> {
        let mut state = self.lock();
        let next = state.next.remove(selector);
        let index = find(&state.records, selector)?;
        let verifier = random_hex(32).map(Zeroizing::new);
        let (Some(next), Some(verifier)) = (next, verifier) else {
            state.records.remove(index);
            self.save(&mut state);
            return None;
        };
        if !state.records[index].live(now_ms, lifetime_ms) {
            state.records.remove(index);
            self.save(&mut state);
            return None;
        }
        let entry = &mut state.records[index];
        entry.hash = sha256_hex(verifier.as_bytes());
        // An old cookie of before the change must not be replayed nor count as a reuse
        // within the grace period: the change replaced it.
        entry.previous_hash = None;
        entry.rotated_ms = None;
        entry.fingerprint = hex(&next.fingerprint);
        entry.two_factor = next.two_factor;
        entry.required_2fa = required_2fa;
        entry.last_used_ms = now_ms;
        entry.expires_ms = now_ms.saturating_add(lifetime_ms);
        let issued = Issued {
            token: format!("{selector}.{}", verifier.as_str()),
            id: entry.id.clone(),
            selector: selector.to_owned(),
        };
        state.replays.retain(|_, r| r.selector != selector);
        self.save(&mut state);
        Some(issued)
    }

    /// Number of stored records (live or not).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().records.len()
    }
}

/// Reads the records of `path`.
fn load(path: &Path) -> Vec<Record> {
    let read = || -> io::Result<Vec<Record>> {
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut text = String::new();
        file.take(MAX_FILE).read_to_string(&mut text)?;
        let parsed: FileFormat = serde_json::from_str(&text)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if parsed.version != FILE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown version {}", parsed.version),
            ));
        }
        Ok(parsed.tokens)
    };
    read().unwrap_or_else(|e| {
        tracing::warn!(
            path = %path.display(),
            error = %e,
            "cannot read the remembered logins: everyone signs in again"
        );
        Vec::new()
    })
}

/// Replaces the file durably: a temporary file (mode 0600) is written and synced, renamed
/// over the old one, and the directory is synced. The directory is created with mode 0700.
fn store(path: &Path, records: &[Record]) -> io::Result<()> {
    let dir = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    create_private_dir(&dir)?;
    let bytes = serde_json::to_vec_pretty(&FileFormat {
        version: FILE_VERSION,
        tokens: records.to_vec(),
    })
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let temp = dir.join(format!(
        "remember.json.{}.{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        File::open(&dir)?.sync_all()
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
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// A short label of the browser and system of a `User-Agent`, such as "Firefox on Linux".
#[must_use]
pub fn device_label(user_agent: Option<&str>) -> String {
    let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Unknown browser".to_owned();
    };
    let has = |needle: &str| ua.contains(needle);
    let browser = if has("Edg/") || has("Edge/") {
        "Edge"
    } else if has("OPR/") || has("Opera") {
        "Opera"
    } else if has("Firefox/") || has("FxiOS/") {
        "Firefox"
    } else if has("Chrome/") || has("CriOS/") || has("Chromium/") {
        "Chrome"
    } else if has("Safari/") {
        "Safari"
    } else if has("curl/") {
        "curl"
    } else {
        "Browser"
    };
    let system = if has("iPhone") || has("iPad") || has("iPod") {
        "iOS"
    } else if has("Android") {
        "Android"
    } else if has("Windows") {
        "Windows"
    } else if has("Mac OS X") || has("Macintosh") {
        "macOS"
    } else if has("CrOS") {
        "ChromeOS"
    } else if has("Linux") || has("X11") {
        "Linux"
    } else {
        ""
    };
    if system.is_empty() {
        browser.to_owned()
    } else {
        format!("{browser} on {system}")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400_000;
    /// The client of the tests (address bucket and User-Agent, hashed).
    const C: [u8; 32] = [7; 32];

    fn issue(store: &RememberStore, user: &str, fp: u8, now: u64) -> Issued {
        store
            .issue(
                &Issue {
                    user,
                    fingerprint: [fp; 32],
                    two_factor: false,
                    required_2fa: false,
                    label: "Firefox on Linux".to_owned(),
                },
                30 * DAY,
                now,
            )
            .unwrap()
    }

    fn login() -> NewLogin {
        NewLogin {
            token: random_hex(32).unwrap(),
            csrf: random_hex(32).unwrap(),
        }
    }

    fn rotated(e: Exchange) -> (Record, NewLogin, String) {
        match e {
            Exchange::Rotated {
                record,
                login,
                token,
            } => (record, login, token),
            other => panic!("expected a rotation, got {other:?}"),
        }
    }

    #[test]
    fn tokens_have_the_split_shape_and_only_a_hash_is_kept() {
        let store = RememberStore::open(None);
        let issued = issue(&store, "ann", 1, 1_000);
        let (selector, verifier) = split(&issued.token).unwrap();
        assert_eq!(selector, issued.selector);
        assert_eq!(verifier.len(), 64);
        let record = store.lookup(&issued.token).unwrap();
        assert_eq!(record.user, "ann");
        assert_eq!(record.hash, sha256_hex(verifier.as_bytes()));
        assert!(!format!("{record:?}").contains(verifier));
        assert!(record.has_fingerprint(&[1; 32]));
        assert!(!record.has_fingerprint(&[2; 32]));
        // Malformed and unknown tokens.
        assert!(store.lookup("nonsense").is_none());
        assert!(
            store
                .lookup(&format!("{selector}.{}", "0".repeat(64)))
                .is_none()
        );
        assert!(matches!(
            store.exchange("x.y", &C, 1_000, 30 * DAY, |_| Admit::Refused),
            Exchange::Unknown
        ));
    }

    #[test]
    fn an_exchange_rotates_and_the_old_token_is_replayed_then_a_reuse() {
        let store = RememberStore::open(None);
        let t0 = 1_000_000;
        let first = issue(&store, "ann", 1, t0);
        let other = issue(&store, "ann", 1, t0);
        let bob = issue(&store, "bob", 1, t0);
        let (record, session, second) =
            rotated(store.exchange(&first.token, &C, t0 + 10, 30 * DAY, |_| {
                Admit::Session(login())
            }));
        assert_ne!(second, first.token);
        assert_eq!(record.last_used_ms, t0 + 10);
        assert_eq!(record.expires_ms, t0 + 10 + 30 * DAY);
        assert!(store.lookup(&first.token).is_none());
        assert!(store.lookup(&second).is_some());
        // Within the grace period the same answer comes back.
        match store.exchange(&first.token, &C, t0 + 1_000, 30 * DAY, |_| unreachable!()) {
            Exchange::Replay { login, token, .. } => {
                assert_eq!(login.token, session.token);
                assert_eq!(login.csrf, session.csrf);
                assert_eq!(token, second);
            }
            other => panic!("expected a replay, got {other:?}"),
        }
        // After it, the old token is a reuse: every token of ann goes, bob keeps his.
        let late = t0 + 10 + u64::try_from(GRACE.as_millis()).unwrap();
        match store.exchange(&first.token, &C, late, 30 * DAY, |_| unreachable!()) {
            Exchange::Reuse { user, revoked } => {
                assert_eq!(user, "ann");
                assert_eq!(revoked.len(), 2);
            }
            other => panic!("expected a reuse, got {other:?}"),
        }
        assert!(store.lookup(&second).is_none());
        assert!(store.lookup(&other.token).is_none());
        assert!(store.lookup(&bob.token).is_some());
    }

    #[test]
    fn the_repeated_answer_only_goes_to_the_client_that_rotated() {
        let store = RememberStore::open(None);
        let issued = issue(&store, "ann", 1, 0);
        let (_, _, token) =
            rotated(store.exchange(&issued.token, &C, 10, 30 * DAY, |_| Admit::Session(login())));
        // Another address or browser within the grace period: no answer, and no revocation.
        assert!(matches!(
            store.exchange(&issued.token, &[8; 32], 20, 30 * DAY, |_| unreachable!()),
            Exchange::Stale
        ));
        assert!(store.lookup(&token).is_some());
        assert!(matches!(
            store.exchange(&issued.token, &C, 30, 30 * DAY, |_| unreachable!()),
            Exchange::Replay { .. }
        ));
        // A shorter grace period (tests) makes it a reuse sooner.
        store.set_grace(Duration::from_millis(5));
        assert!(matches!(
            store.exchange(&issued.token, &C, 40, 30 * DAY, |_| unreachable!()),
            Exchange::Reuse { .. }
        ));
    }

    #[test]
    fn nothing_is_exchanged_while_the_file_cannot_be_written() {
        let dir = std::env::temp_dir().join(format!("gammity-remember-ro-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // The "directory" of the file is a regular file: every write fails.
        let blocker = dir.join("auth");
        fs::write(&blocker, "x").unwrap();
        let store = RememberStore::open(Some(blocker.join("remember.json")));
        let issued = issue(&store, "ann", 1, now_ms());
        store.flush();
        assert!(store.write_failed());
        assert!(matches!(
            store.exchange(&issued.token, &C, now_ms(), 30 * DAY, |_| unreachable!()),
            Exchange::Refused
        ));
        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_forged_verifier_of_a_known_selector_counts_as_a_reuse() {
        let store = RememberStore::open(None);
        let issued = issue(&store, "ann", 1, 0);
        let forged = format!("{}.{}", issued.selector, "a".repeat(64));
        assert!(matches!(
            store.exchange(&forged, &C, 5, 30 * DAY, |_| unreachable!()),
            Exchange::Reuse { .. }
        ));
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn expiry_is_sliding_and_zero_days_turns_it_off() {
        let store = RememberStore::open(None);
        let t0 = 0;
        let issued = issue(&store, "ann", 1, t0);
        // Used after 20 days: valid for another 30.
        let (_, _, token) = rotated(store.exchange(&issued.token, &C, 20 * DAY, 30 * DAY, |_| {
            Admit::Session(login())
        }));
        let (_, _, token) =
            rotated(store.exchange(&token, &C, 45 * DAY, 30 * DAY, |_| Admit::Session(login())));
        // Not used for longer than the lifetime.
        assert!(matches!(
            store.exchange(&token, &C, 76 * DAY, 30 * DAY, |_| unreachable!()),
            Exchange::Invalid {
                reason: "expired",
                ..
            }
        ));
        assert_eq!(store.len(), 0);
        // A shorter lifetime in the config counts from the last use.
        let issued = issue(&store, "ann", 1, t0);
        assert!(matches!(
            store.exchange(&issued.token, &C, 2 * DAY, DAY, |_| unreachable!()),
            Exchange::Invalid { .. }
        ));
        let issued = issue(&store, "ann", 1, t0);
        assert!(matches!(
            store.exchange(&issued.token, &C, 1, 0, |_| unreachable!()),
            Exchange::Invalid {
                reason: "disabled",
                ..
            }
        ));
    }

    #[test]
    fn an_invalid_record_is_deleted_and_a_refusal_keeps_it() {
        let store = RememberStore::open(None);
        let issued = issue(&store, "ann", 1, 0);
        assert!(matches!(
            store.exchange(&issued.token, &C, 1, 30 * DAY, |_| Admit::Refused),
            Exchange::Refused
        ));
        assert!(store.lookup(&issued.token).is_some());
        assert!(matches!(
            store.exchange(&issued.token, &C, 1, 30 * DAY, |r| {
                if r.has_fingerprint(&[2; 32]) {
                    Admit::Session(login())
                } else {
                    Admit::Invalid("credentials changed")
                }
            }),
            Exchange::Invalid {
                reason: "credentials changed",
                ..
            }
        ));
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn an_own_change_keeps_the_device_through_a_prune_and_rotates_it() {
        let store = RememberStore::open(None);
        let mine = issue(&store, "ann", 1, 0);
        let other = issue(&store, "ann", 1, 0);
        store.set_next(
            &mine.selector,
            Next {
                fingerprint: [2; 32],
                two_factor: true,
            },
        );
        // The prune after the write: ann has fingerprint 2 now.
        let removed = store.retain(5, 30 * DAY, |r, next| {
            r.has_fingerprint(&[2; 32]) || next.is_some_and(|n| n.fingerprint == [2; 32])
        });
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].id, other.id);
        let rotated = store
            .rotate_own(&mine.selector, false, 30 * DAY, 6)
            .unwrap();
        assert_ne!(rotated.token, mine.token);
        assert!(store.lookup(&mine.token).is_none());
        let record = store.lookup(&rotated.token).unwrap();
        assert!(record.has_fingerprint(&[2; 32]));
        assert!(record.two_factor);
        // The token from before the change is not replayed: presenting it is a reuse
        // (somebody kept a copy from before the change).
        assert!(matches!(
            store.exchange(&mine.token, &C, 7, 30 * DAY, |_| unreachable!()),
            Exchange::Reuse { .. }
        ));
        // Without an expectation (a failed write) there is nothing to rotate.
        let third = issue(&store, "ann", 2, 10);
        store.set_next(
            &third.selector,
            Next {
                fingerprint: [3; 32],
                two_factor: false,
            },
        );
        store.clear_next(&third.selector);
        assert!(
            store
                .rotate_own(&third.selector, false, 30 * DAY, 11)
                .is_none()
        );
        assert!(store.lookup(&third.token).is_none());
    }

    #[test]
    fn revocations_by_token_id_and_user() {
        let store = RememberStore::open(None);
        let a = issue(&store, "ann", 1, 0);
        let b = issue(&store, "ann", 1, 0);
        let c = issue(&store, "bob", 1, 0);
        assert_eq!(store.list("ann", 1, 30 * DAY).len(), 2);
        // Somebody else's id is not found.
        assert!(store.revoke_id(Some("bob"), &a.id).is_none());
        assert_eq!(store.revoke_id(Some("ann"), &a.id).unwrap().id, a.id);
        assert!(
            store
                .revoke_token(&format!("{}.{}", b.selector, "0".repeat(64)))
                .is_none()
        );
        assert_eq!(store.revoke_token(&b.token).unwrap().id, b.id);
        assert!(store.list("ann", 1, 30 * DAY).is_empty());
        assert_eq!(store.revoke_user("bob").len(), 1);
        assert!(store.lookup(&c.token).is_none());
    }

    #[test]
    fn the_file_survives_a_reopen_with_private_permissions() {
        let dir = std::env::temp_dir().join(format!("gammity-remember-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("auth").join("remember.json");
        let store = RememberStore::open(Some(path.clone()));
        let issued = issue(&store, "ann", 1, now_ms());
        drop(store);
        let text = fs::read_to_string(&path).unwrap();
        let (_, verifier) = split(&issued.token).unwrap();
        assert!(!text.contains(verifier), "the verifier must not be stored");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        let reopened = RememberStore::open(Some(path.clone()));
        assert_eq!(reopened.lookup(&issued.token).unwrap().user, "ann");
        // A broken file is ignored (everyone signs in again).
        fs::write(&path, "{ not json").unwrap();
        assert!(
            RememberStore::open(Some(path))
                .lookup(&issued.token)
                .is_none()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn labels_name_browser_and_system() {
        let firefox = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";
        assert_eq!(device_label(Some(firefox)), "Firefox on Linux");
        let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
        assert_eq!(device_label(Some(chrome)), "Chrome on Windows");
        let edge =
            "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 Chrome/126.0 Safari/537.36 Edg/126.0";
        assert_eq!(device_label(Some(edge)), "Edge on Windows");
        let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 Version/17.5 Mobile/15E148 Safari/604.1";
        assert_eq!(device_label(Some(safari)), "Safari on iOS");
        assert_eq!(device_label(None), "Unknown browser");
        assert_eq!(device_label(Some("curl/8.0")), "curl");
    }
}
