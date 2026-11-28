//! [`CwCache`]: control words per (CAID, ECM hash), kept for a while.
//!
//! Two streams with the same service, a stream that restarts and an input that comes back all
//! find the answer to an ECM they saw before, without a new request. Owned by the service task
//! (no locks).

use std::collections::HashMap;
use std::time::Duration;

use tokio::time::Instant;

/// How long an answer stays usable.
pub const CACHE_TTL: Duration = Duration::from_secs(60);

/// Largest number of entries; the oldest go first when it is full.
pub const CACHE_MAX: usize = 4096;

/// Key of an ECM: its CAID and a 64-bit hash of the section, and the scope it is shared in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EcmKey {
    /// CA system id.
    pub caid: u16,
    /// FNV-1a over the section.
    pub hash: u64,
    /// 0: shared by every input; otherwise private to one input (an input on a `split_cam`
    /// softcam asks over its own connection, so it does not share requests or answers).
    pub scope: u64,
}

impl EcmKey {
    /// The key of `section` with `caid`.
    pub fn of(caid: u16, section: &[u8]) -> Self {
        let hash = section.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        Self {
            caid,
            hash,
            scope: 0,
        }
    }

    /// The same key, private to `scope`.
    pub fn scoped(self, scope: u64) -> Self {
        Self { scope, ..self }
    }

    /// A short form for logs (never the ECM content).
    pub fn short(&self) -> String {
        format!("{:04X}:{:08x}", self.caid, self.hash >> 32)
    }
}

struct Entry {
    cw: [u8; 16],
    at: Instant,
}

/// See the [module docs](self).
pub struct CwCache {
    ttl: Duration,
    map: HashMap<EcmKey, Entry>,
    hits: u64,
    misses: u64,
}

impl std::fmt::Debug for CwCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CwCache")
            .field("entries", &self.map.len())
            .field("hits", &self.hits)
            .field("misses", &self.misses)
            .finish()
    }
}

impl Default for CwCache {
    fn default() -> Self {
        Self::new(CACHE_TTL)
    }
}

impl CwCache {
    /// An empty cache whose entries live `ttl`.
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            map: HashMap::new(),
            hits: 0,
            misses: 0,
        }
    }

    /// The control words of `key`, if known and not expired.
    pub fn get(&mut self, key: &EcmKey, now: Instant) -> Option<[u8; 16]> {
        let fresh = self
            .map
            .get(key)
            .filter(|e| now.saturating_duration_since(e.at) < self.ttl)
            .map(|e| e.cw);
        if fresh.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
            self.map.remove(key);
        }
        fresh
    }

    /// Stores an answer.
    pub fn insert(&mut self, key: EcmKey, cw: [u8; 16], now: Instant) {
        if self.map.len() >= CACHE_MAX && !self.map.contains_key(&key) {
            self.purge(now);
            if self.map.len() >= CACHE_MAX
                && let Some(oldest) = self.map.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| *k)
            {
                self.map.remove(&oldest);
            }
        }
        self.map.insert(key, Entry { cw, at: now });
    }

    /// Forgets `key` (its control words turned out wrong).
    pub fn remove(&mut self, key: &EcmKey) {
        self.map.remove(key);
    }

    /// Drops expired entries.
    pub fn purge(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.map
            .retain(|_, e| now.saturating_duration_since(e.at) < ttl);
    }

    /// Entries held.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether it is empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// (hits, misses) so far.
    pub fn counts(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_expire_remove_and_bound() {
        let t0 = Instant::now();
        let mut c = CwCache::new(Duration::from_secs(60));
        let a = EcmKey::of(0x7F01, &[0x80, 0x70, 1, 2]);
        let b = EcmKey::of(0x7F01, &[0x81, 0x70, 1, 2]);
        assert_ne!(a, b);
        assert_ne!(a, EcmKey::of(0x7F02, &[0x80, 0x70, 1, 2]));
        assert_eq!(c.get(&a, t0), None);
        c.insert(a, [1; 16], t0);
        assert_eq!(c.get(&a, t0 + Duration::from_secs(59)), Some([1; 16]));
        assert_eq!(c.get(&a, t0 + Duration::from_secs(60)), None, "expired");
        assert!(c.is_empty(), "an expired entry is dropped on lookup");
        c.insert(b, [2; 16], t0);
        c.remove(&b);
        assert_eq!(c.get(&b, t0), None);
        assert_eq!(c.counts(), (1, 3));

        for i in 0..(CACHE_MAX as u64 + 10) {
            let k = EcmKey {
                caid: 1,
                hash: i,
                scope: 0,
            };
            c.insert(k, [0; 16], t0 + Duration::from_millis(i));
        }
        assert_eq!(c.len(), CACHE_MAX);
        assert_eq!(
            c.get(
                &EcmKey {
                    caid: 1,
                    hash: 0,
                    scope: 0
                },
                t0
            ),
            None,
            "oldest went first"
        );
        c.purge(t0 + Duration::from_secs(3600));
        assert!(c.is_empty());
        assert!(!a.short().is_empty());
    }
}
