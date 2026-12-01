//! The join codes of this node (node A): kept in `<data_dir>/pairing/codes.json` with only the
//! SHA-256 of each token, single use, revocable, and expired after their time.
//!
//! Redeeming a code ([`CodeStore::redeem`]) checks it and marks it used in one step under one
//! lock, and writes the file before it answers, so a code is never accepted twice, not even
//! across a restart. Three wrong tokens for one code id revoke that code.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::code::CodeKind;
use crate::auth::crypto::{ct_eq, sha256_hex};

/// Writes `bytes` to `path` atomically, readable by the owner only (`0600`), synced to disk
/// before it replaces the old one. Blocking.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Most codes that may be pending at once.
pub const MAX_PENDING: usize = 32;
/// Wrong tokens for one code id after which it is revoked.
pub const MAX_CODE_FAILURES: u32 = 3;
/// How long a used, revoked or expired code stays in the list (for the record).
pub const KEEP_MS: u64 = 24 * 3600 * 1000;

/// The state of a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeState {
    /// Not used yet (it may have expired: see [`CodeEntry::state_at`]).
    Pending,
    /// Redeemed by a joining node.
    Used,
    /// Revoked by an administrator or after too many wrong tokens.
    Revoked,
    /// Its time ran out (only in answers; the file keeps `pending`).
    Expired,
}

/// One join code as A keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeEntry {
    /// The code id (16 hex characters).
    pub id: String,
    /// What it pairs.
    pub kind: CodeKind,
    /// The node id or peer id the joining side gets.
    pub target: String,
    /// SHA-256 of the token, hex. Never shown.
    pub token_hash: String,
    /// Unix ms of creation.
    pub created_ms: u64,
    /// Unix ms of expiry.
    pub expires_ms: u64,
    /// Who made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Plain HTTP pairing was explicitly allowed on this side.
    #[serde(default)]
    pub allow_insecure: bool,
    /// The kind-specific settings the joining side gets (cluster: roles and zone; link: the
    /// grant of the peer).
    #[serde(default)]
    pub scope: serde_json::Value,
    /// The state.
    pub state: CodeState,
    /// Unix ms of use or revocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
    /// Who used it (the joining side's address and its URL), or why it was revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Wrong tokens seen for this id.
    #[serde(default)]
    pub failures: u32,
}

impl CodeEntry {
    /// The state at `now_ms` (a pending code past its expiry is `expired`).
    #[must_use]
    pub fn state_at(&self, now_ms: u64) -> CodeState {
        match self.state {
            CodeState::Pending if now_ms >= self.expires_ms => CodeState::Expired,
            s => s,
        }
    }
}

/// Why a code was not accepted. Every variant is answered the same way to the joining side
/// (`invalid_code`); the precise reason goes to the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedeemError {
    /// No code with that id.
    Unknown,
    /// The token does not match.
    WrongToken,
    /// Already used.
    Used,
    /// Revoked.
    Revoked,
    /// Expired.
    Expired,
    /// Made for the other kind of pairing.
    WrongKind,
    /// The file could not be written, so the code cannot be marked used.
    Io,
}

impl RedeemError {
    /// The reason in the audit log.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown_code",
            Self::WrongToken => "wrong_token",
            Self::Used => "already_used",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
            Self::WrongKind => "wrong_kind",
            Self::Io => "store_unwritable",
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    codes: Vec<CodeEntry>,
}

/// The join codes of this node.
#[derive(Debug)]
pub struct CodeStore {
    path: PathBuf,
    codes: Mutex<Vec<CodeEntry>>,
}

impl CodeStore {
    /// The store in `dir` (`<data_dir>/pairing`); a missing or unreadable file is an empty
    /// store (an unreadable one is logged and replaced on the next write).
    #[must_use]
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("codes.json");
        let codes = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<File>(&bytes) {
                Ok(f) => f.codes,
                Err(e) => {
                    tracing::warn!(file = %path.display(), "cannot read the join codes ({e}); starting with none");
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Self {
            path,
            codes: Mutex::new(codes),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<CodeEntry>> {
        self.codes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, codes: &[CodeEntry]) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_vec_pretty(&File {
            codes: codes.to_vec(),
        })
        .map_err(std::io::Error::other)?;
        write_private(&self.path, &text)
    }

    fn prune(codes: &mut Vec<CodeEntry>, now_ms: u64) {
        codes.retain(|c| {
            let end = match c.state {
                CodeState::Pending | CodeState::Expired => c.expires_ms,
                _ => c.closed_ms.unwrap_or(c.expires_ms),
            };
            now_ms < end.saturating_add(KEEP_MS)
        });
    }

    /// Adds a new pending code. Refused when [`MAX_PENDING`] are pending already.
    pub fn add(&self, entry: CodeEntry, now_ms: u64) -> Result<(), String> {
        let mut codes = self.lock();
        Self::prune(&mut codes, now_ms);
        let pending = codes
            .iter()
            .filter(|c| c.state_at(now_ms) == CodeState::Pending)
            .count();
        if pending >= MAX_PENDING {
            return Err(format!(
                "{MAX_PENDING} join codes are pending already: revoke some or let them expire"
            ));
        }
        // Checked under the same lock as the insert: two codes never give the same id.
        if codes.iter().any(|c| {
            c.kind == entry.kind
                && c.target == entry.target
                && c.state_at(now_ms) == CodeState::Pending
        }) {
            return Err(format!(
                "a pending join code gives the id '{}' already",
                entry.target
            ));
        }
        // Checked under the same lock as the insert: two codes never give the same id.
        if codes.iter().any(|c| {
            c.kind == entry.kind
                && c.target == entry.target
                && c.state_at(now_ms) == CodeState::Pending
        }) {
            return Err(format!(
                "a pending join code gives the id '{}' already",
                entry.target
            ));
        }
        codes.push(entry);
        self.write(&codes)
            .map_err(|e| format!("cannot store the join code: {e}"))
    }

    /// Every code, newest first, with states as of `now_ms`.
    #[must_use]
    pub fn list(&self, now_ms: u64) -> Vec<CodeEntry> {
        let mut codes = self.lock();
        Self::prune(&mut codes, now_ms);
        let mut out: Vec<CodeEntry> = codes
            .iter()
            .map(|c| CodeEntry {
                state: c.state_at(now_ms),
                ..c.clone()
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
        out
    }

    /// Whether `id` names a pending code (cheap; no token is looked at).
    #[must_use]
    pub fn is_pending(&self, id: &str, now_ms: u64) -> bool {
        self.lock()
            .iter()
            .any(|c| c.id == id && c.state_at(now_ms) == CodeState::Pending)
    }

    /// Revokes a pending code; `Ok(false)` when there is no pending code with that id.
    pub fn revoke(&self, id: &str, note: &str, now_ms: u64) -> Result<bool, String> {
        let mut codes = self.lock();
        let Some(c) = codes
            .iter_mut()
            .find(|c| c.id == id && c.state_at(now_ms) == CodeState::Pending)
        else {
            return Ok(false);
        };
        c.state = CodeState::Revoked;
        c.closed_ms = Some(now_ms);
        c.note = Some(note.to_owned());
        self.write(&codes)
            .map(|()| true)
            .map_err(|e| format!("cannot store the join codes: {e}"))
    }

    /// Checks `token` for code `id` of `kind` and marks the code used by `who`, in one step.
    /// The entry is returned as it was before use.
    pub fn redeem(
        &self,
        id: &str,
        token: &[u8],
        kind: CodeKind,
        who: &str,
        now_ms: u64,
    ) -> Result<CodeEntry, RedeemError> {
        let mut codes = self.lock();
        let Some(c) = codes.iter_mut().find(|c| c.id == id) else {
            // The same hashing work as for a known id.
            let _ = sha256_hex(token);
            return Err(RedeemError::Unknown);
        };
        let hash = sha256_hex(token);
        if !ct_eq(hash.as_bytes(), c.token_hash.as_bytes()) {
            if c.state == CodeState::Pending {
                c.failures += 1;
                if c.failures >= MAX_CODE_FAILURES {
                    c.state = CodeState::Revoked;
                    c.closed_ms = Some(now_ms);
                    c.note = Some("too many wrong tokens".to_owned());
                }
                let _ = self.write(&codes);
            }
            return Err(RedeemError::WrongToken);
        }
        match c.state_at(now_ms) {
            CodeState::Pending => {}
            CodeState::Used => return Err(RedeemError::Used),
            CodeState::Revoked => return Err(RedeemError::Revoked),
            CodeState::Expired => return Err(RedeemError::Expired),
        }
        if c.kind != kind {
            return Err(RedeemError::WrongKind);
        }
        let before = c.clone();
        c.state = CodeState::Used;
        c.closed_ms = Some(now_ms);
        c.note = Some(who.chars().take(200).collect());
        if self.write(&codes).is_err() {
            // Not durable, so not used: put it back and refuse.
            if let Some(c) = codes.iter_mut().find(|c| c.id == id) {
                *c = before;
            }
            return Err(RedeemError::Io);
        }
        Ok(before)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn entry(id: &str, token: &[u8], expires_ms: u64) -> CodeEntry {
        CodeEntry {
            id: id.to_owned(),
            kind: CodeKind::Cluster,
            target: format!("node-{id}"),
            token_hash: sha256_hex(token),
            created_ms: 1000,
            expires_ms,
            created_by: Some("admin".to_owned()),
            allow_insecure: false,
            scope: serde_json::Value::Null,
            state: CodeState::Pending,
            closed_ms: None,
            note: None,
            failures: 0,
        }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "gammity-pairing-{name}-{}-{}",
            std::process::id(),
            crate::auth::crypto::random_hex(4).unwrap()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_code_is_used_once_even_after_a_restart() {
        let d = dir("once");
        let store = CodeStore::open(&d);
        store.add(entry("c1", b"tok", 10_000), 1000).unwrap();
        let used = store
            .redeem("c1", b"tok", CodeKind::Cluster, "10.0.0.2", 2000)
            .unwrap();
        assert_eq!(used.target, "node-c1");
        assert_eq!(
            store.redeem("c1", b"tok", CodeKind::Cluster, "x", 2001),
            Err(RedeemError::Used)
        );
        let again = CodeStore::open(&d);
        assert_eq!(
            again.redeem("c1", b"tok", CodeKind::Cluster, "x", 2002),
            Err(RedeemError::Used)
        );
        // Only the hash is on disk.
        let text = std::fs::read_to_string(d.join("codes.json")).unwrap();
        assert!(!text.contains("\"tok\""));
        assert!(text.contains(&sha256_hex(b"tok")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn expired_revoked_and_wrong_kind_codes_are_refused() {
        let d = dir("refused");
        let store = CodeStore::open(&d);
        store.add(entry("old", b"t", 5000), 1000).unwrap();
        assert_eq!(
            store.redeem("old", b"t", CodeKind::Cluster, "x", 5000),
            Err(RedeemError::Expired)
        );
        store.add(entry("r", b"t", 50_000), 1000).unwrap();
        assert!(store.revoke("r", "by admin", 2000).unwrap());
        assert!(!store.revoke("r", "again", 2000).unwrap());
        assert_eq!(
            store.redeem("r", b"t", CodeKind::Cluster, "x", 3000),
            Err(RedeemError::Revoked)
        );
        store.add(entry("k", b"t", 50_000), 1000).unwrap();
        assert_eq!(
            store.redeem("k", b"t", CodeKind::Link, "x", 3000),
            Err(RedeemError::WrongKind)
        );
        assert_eq!(
            store.redeem("nope", b"t", CodeKind::Cluster, "x", 3000),
            Err(RedeemError::Unknown)
        );
        let states: Vec<_> = store
            .list(6000)
            .iter()
            .map(|c| (c.id.clone(), c.state))
            .collect();
        assert!(states.contains(&("old".to_owned(), CodeState::Expired)));
        assert!(states.contains(&("r".to_owned(), CodeState::Revoked)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn wrong_tokens_revoke_the_code() {
        let d = dir("wrong");
        let store = CodeStore::open(&d);
        store.add(entry("c", b"right", 50_000), 1000).unwrap();
        for _ in 0..MAX_CODE_FAILURES {
            assert_eq!(
                store.redeem("c", b"wrong", CodeKind::Cluster, "x", 2000),
                Err(RedeemError::WrongToken)
            );
        }
        // Now even the right token is refused.
        assert_eq!(
            store.redeem("c", b"right", CodeKind::Cluster, "x", 2000),
            Err(RedeemError::Revoked)
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_pending_codes_never_give_the_same_id() {
        let d = dir("unique");
        let store = CodeStore::open(&d);
        store.add(entry("a", b"t", 50_000), 1000).unwrap();
        let mut twin = entry("b", b"t", 50_000);
        twin.target = "node-a".to_owned();
        assert!(store.add(twin, 1000).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pending_codes_are_bounded_and_old_ones_pruned() {
        let d = dir("bounded");
        let store = CodeStore::open(&d);
        for i in 0..MAX_PENDING {
            store
                .add(entry(&format!("c{i}"), b"t", 50_000), 1000)
                .unwrap();
        }
        assert!(store.add(entry("more", b"t", 50_000), 1000).is_err());
        // Long after expiry they are gone.
        assert!(store.list(50_000 + KEEP_MS + 1).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
