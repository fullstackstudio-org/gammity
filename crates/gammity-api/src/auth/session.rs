//! Server-side dashboard sessions, in memory.
//!
//! The cookie carries a random 256-bit token; the store keeps only its SHA-256, so a memory
//! dump or a timing difference in the map lookup reveals nothing usable. Each session has its
//! own CSRF token (sent by the UI in `X-CSRF-Token` on mutating requests). The lifetime is
//! sliding: every authenticated request extends it by `auth.session_ttl_s`.
//!
//! Each session also remembers the credential fingerprint of its user at login (see
//! [`super::credential_fingerprint`]): once the password, the second factor or the forced
//! password change of the user changed (by whoever: the user, an admin, the CLI, an edit of
//! the file, a restore), the session no longer counts. The session that made the change itself
//! keeps going: before the change is written its session accepts the fingerprint the change
//! will produce as well ([`SessionStore::set_next`], computed from the changed user inside the
//! mutation), and once the write succeeded the session is replaced by a new one (new cookie and
//! CSRF token) with that fingerprint ([`SessionStore::rotate`]); a failed write drops the
//! candidate again ([`SessionStore::clear_next`]). A fingerprint read after the write is never
//! adopted, so a change somebody else made in between still ends the session.
//!
//! A session made by a login with "Keep me signed in", or by exchanging a remember cookie, is
//! linked to that remembered login ([`LoginSession::remember`], its selector, see
//! [`super::remember`]): signing out the device ends the session too, and an own change
//! rotates the remembered login along with the session.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::crypto::{random_hex, sha256};

/// Upper bound of live sessions; beyond it the oldest is evicted.
const MAX_SESSIONS: usize = 10_000;

/// One logged-in browser.
#[derive(Debug, Clone)]
pub struct LoginSession {
    /// User name (looked up in the current config on every request).
    pub user: String,
    /// CSRF token of this session.
    pub csrf: String,
    /// Credential fingerprint of the user when the session started (or last re-issued).
    pub fingerprint: [u8; 32],
    /// The fingerprint an own change of the session's user is about to produce: accepted as
    /// well until the change is done.
    pub next_fingerprint: Option<[u8; 32]>,
    /// The selector of the remembered login this session belongs to.
    pub remember: Option<String>,
    expires: Instant,
    created: Instant,
}

/// A new session: the cookie value (shown to the client once) and its CSRF token.
#[derive(Debug)]
pub struct NewLogin {
    /// Cookie value.
    pub token: String,
    /// CSRF token.
    pub csrf: String,
}

/// All live sessions.
#[derive(Debug, Default)]
pub struct SessionStore {
    map: Mutex<HashMap<[u8; 32], LoginSession>>,
}

impl SessionStore {
    fn lock(&self) -> MutexGuard<'_, HashMap<[u8; 32], LoginSession>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Creates a session for `user`. `None` when the OS has no randomness.
    pub fn create(
        &self,
        user: &str,
        fingerprint: [u8; 32],
        ttl: Duration,
        now: Instant,
    ) -> Option<NewLogin> {
        self.create_linked(user, fingerprint, ttl, now, None)
    }

    /// Creates a session for `user` that belongs to the remembered login `remember` (its
    /// selector). `None` when the OS has no randomness.
    pub fn create_linked(
        &self,
        user: &str,
        fingerprint: [u8; 32],
        ttl: Duration,
        now: Instant,
        remember: Option<String>,
    ) -> Option<NewLogin> {
        let token = random_hex(32)?;
        let csrf = random_hex(32)?;
        let mut map = self.lock();
        if map.len() >= MAX_SESSIONS {
            map.retain(|_, s| s.expires > now);
            if map.len() >= MAX_SESSIONS
                && let Some(oldest) = map.iter().min_by_key(|(_, s)| s.created).map(|(k, _)| *k)
            {
                map.remove(&oldest);
            }
        }
        map.insert(
            sha256(token.as_bytes()),
            LoginSession {
                user: user.to_owned(),
                csrf: csrf.clone(),
                fingerprint,
                next_fingerprint: None,
                remember,
                expires: now + ttl,
                created: now,
            },
        );
        Some(NewLogin { token, csrf })
    }

    /// The live session of `token`, extending its lifetime to `now + ttl`. An expired session
    /// is removed.
    pub fn touch(&self, token: &str, ttl: Duration, now: Instant) -> Option<LoginSession> {
        let key = sha256(token.as_bytes());
        let mut map = self.lock();
        match map.get_mut(&key) {
            Some(s) if s.expires > now => {
                s.expires = now + ttl;
                Some(s.clone())
            }
            Some(_) => {
                map.remove(&key);
                None
            }
            None => None,
        }
    }

    /// The live session of `token` without extending it.
    pub fn peek(&self, token: &str, now: Instant) -> Option<LoginSession> {
        self.lock()
            .get(&sha256(token.as_bytes()))
            .filter(|s| s.expires > now)
            .cloned()
    }

    /// Ends the session of `token`; true when there was one.
    pub fn remove(&self, token: &str) -> bool {
        self.lock().remove(&sha256(token.as_bytes())).is_some()
    }

    /// Lets the session of `token` accept `fingerprint` too, while an own change of its user is
    /// written.
    pub fn set_next(&self, token: &str, fingerprint: [u8; 32]) {
        if let Some(s) = self.lock().get_mut(&sha256(token.as_bytes())) {
            s.next_fingerprint = Some(fingerprint);
        }
    }

    /// The own change was not written: the session accepts only its fingerprint again.
    pub fn clear_next(&self, token: &str) {
        if let Some(s) = self.lock().get_mut(&sha256(token.as_bytes())) {
            s.next_fingerprint = None;
        }
    }

    /// The own change was written: the session of `token` is replaced by a new one (new
    /// cookie value and CSRF token) for the same user with the candidate fingerprint. `None`
    /// when the session is gone, has no candidate, or no randomness is available (then the
    /// old session ends).
    pub fn rotate(&self, token: &str, ttl: Duration, now: Instant) -> Option<NewLogin> {
        let old = self.lock().remove(&sha256(token.as_bytes()))?;
        let next = old.next_fingerprint?;
        if old.expires <= now {
            return None;
        }
        self.create_linked(&old.user, next, ttl, now, old.remember)
    }

    /// Ends every session of `user`.
    pub fn remove_user(&self, user: &str) {
        self.lock().retain(|_, s| s.user != user);
    }

    /// The selector of the remembered login the session of `token` belongs to.
    pub fn remember_of(&self, token: &str) -> Option<String> {
        self.lock()
            .get(&sha256(token.as_bytes()))
            .and_then(|s| s.remember.clone())
    }

    /// The session of `token` no longer belongs to a remembered login.
    pub fn unlink(&self, token: &str) {
        if let Some(s) = self.lock().get_mut(&sha256(token.as_bytes())) {
            s.remember = None;
        }
    }

    /// Ends the sessions that belong to the remembered login `selector`.
    pub fn remove_linked(&self, selector: &str) {
        self.lock()
            .retain(|_, s| s.remember.as_deref() != Some(selector));
    }

    /// Keeps only live sessions whose user and fingerprint pass `keep`.
    pub fn retain(&self, now: Instant, mut keep: impl FnMut(&str, &[u8; 32]) -> bool) {
        self.lock().retain(|_, s| {
            s.expires > now
                && (keep(&s.user, &s.fingerprint)
                    || s.next_fingerprint.is_some_and(|n| keep(&s.user, &n)))
        });
    }

    /// Number of stored sessions (including expired ones not yet purged).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().len()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sliding_expiry_and_removal() {
        let store = SessionStore::default();
        let ttl = Duration::from_secs(10);
        let t0 = Instant::now();
        let login = store.create("ann", [0; 32], ttl, t0).unwrap();
        assert_eq!(login.token.len(), 64);
        let s = store
            .touch(&login.token, ttl, t0 + Duration::from_secs(8))
            .unwrap();
        assert_eq!(s.user, "ann");
        assert_eq!(s.csrf, login.csrf);
        // Extended at 8 s, so still alive at 16 s.
        assert!(
            store
                .touch(&login.token, ttl, t0 + Duration::from_secs(16))
                .is_some()
        );
        // Not touched for longer than the ttl.
        assert!(
            store
                .touch(&login.token, ttl, t0 + Duration::from_secs(40))
                .is_none()
        );
        assert_eq!(store.len(), 0);

        let login = store.create("bob", [0; 32], ttl, t0).unwrap();
        assert!(store.touch("wrong", ttl, t0).is_none());
        assert!(store.remove(&login.token));
        assert!(store.touch(&login.token, ttl, t0).is_none());
    }

    #[test]
    fn an_own_change_keeps_the_session_through_a_prune_and_rotates_it() {
        let store = SessionStore::default();
        let ttl = Duration::from_secs(10);
        let now = Instant::now();
        let login = store.create("ann", [1; 32], ttl, now).unwrap();
        store.set_next(&login.token, [2; 32]);
        // A prune right after the write (the user has the new fingerprint now) keeps it.
        store.retain(now, |_, fp| *fp == [2; 32]);
        let rotated = store.rotate(&login.token, ttl, now).unwrap();
        assert_ne!(rotated.token, login.token);
        assert_ne!(rotated.csrf, login.csrf);
        assert!(store.touch(&login.token, ttl, now).is_none());
        let s = store.touch(&rotated.token, ttl, now).unwrap();
        assert_eq!(s.fingerprint, [2; 32]);
        assert_eq!(s.next_fingerprint, None);
        // A failed write drops the candidate: a prune with it ends the session.
        store.set_next(&rotated.token, [3; 32]);
        store.clear_next(&rotated.token);
        store.retain(now, |_, fp| *fp == [3; 32]);
        assert!(store.touch(&rotated.token, ttl, now).is_none());
    }

    #[test]
    fn linked_sessions_keep_their_link_through_a_rotation_and_end_with_it() {
        let store = SessionStore::default();
        let ttl = Duration::from_secs(10);
        let now = Instant::now();
        let a = store
            .create_linked("ann", [1; 32], ttl, now, Some("sel".to_owned()))
            .unwrap();
        let b = store.create("ann", [1; 32], ttl, now).unwrap();
        assert_eq!(store.remember_of(&a.token).as_deref(), Some("sel"));
        assert_eq!(store.remember_of(&b.token), None);
        store.set_next(&a.token, [2; 32]);
        let a = store.rotate(&a.token, ttl, now).unwrap();
        assert_eq!(store.remember_of(&a.token).as_deref(), Some("sel"));
        store.remove_linked("sel");
        assert!(store.touch(&a.token, ttl, now).is_none());
        assert!(store.touch(&b.token, ttl, now).is_some());
    }

    #[test]
    fn retain_drops_sessions_of_removed_users() {
        let store = SessionStore::default();
        let ttl = Duration::from_secs(10);
        let now = Instant::now();
        let a = store.create("ann", [0; 32], ttl, now).unwrap();
        let b = store.create("bob", [0; 32], ttl, now).unwrap();
        store.retain(now, |u, _| u == "bob");
        assert!(store.touch(&a.token, ttl, now).is_none());
        assert!(store.touch(&b.token, ttl, now).is_some());
    }
}
