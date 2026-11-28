//! Server-side dashboard sessions, in memory.
//!
//! The cookie carries a random 256-bit token; the store keeps only its SHA-256, so a memory
//! dump or a timing difference in the map lookup reveals nothing usable. Each session has its
//! own CSRF token (sent by the UI in `X-CSRF-Token` on mutating requests). The lifetime is
//! sliding: every authenticated request extends it by `auth.session_ttl_s`.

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
    pub fn create(&self, user: &str, ttl: Duration, now: Instant) -> Option<NewLogin> {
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

    /// Ends every session of `user`.
    pub fn remove_user(&self, user: &str) {
        self.lock().retain(|_, s| s.user != user);
    }

    /// Keeps only live sessions whose user passes `keep`.
    pub fn retain(&self, now: Instant, mut keep: impl FnMut(&str) -> bool) {
        self.lock().retain(|_, s| s.expires > now && keep(&s.user));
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
        let login = store.create("ann", ttl, t0).unwrap();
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

        let login = store.create("bob", ttl, t0).unwrap();
        assert!(store.touch("wrong", ttl, t0).is_none());
        assert!(store.remove(&login.token));
        assert!(store.touch(&login.token, ttl, t0).is_none());
    }

    #[test]
    fn retain_drops_sessions_of_removed_users() {
        let store = SessionStore::default();
        let ttl = Duration::from_secs(10);
        let now = Instant::now();
        let a = store.create("ann", ttl, now).unwrap();
        let b = store.create("bob", ttl, now).unwrap();
        store.retain(now, |u| u == "bob");
        assert!(store.touch(&a.token, ttl, now).is_none());
        assert!(store.touch(&b.token, ttl, now).is_some());
    }
}
