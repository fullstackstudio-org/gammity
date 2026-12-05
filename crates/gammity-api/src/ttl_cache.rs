//! A small bounded cache of answers that expire, shared by the access backends
//! ([`crate::auth`]) and `play.redirect` ([`crate::hooks::redirect`]).

use std::collections::HashMap;
use std::time::Instant;

/// A bounded cache with approximate LRU eviction: two generations of at most half the
/// capacity each. A hit in the old generation moves the entry to the current one; when the
/// current generation is full it becomes the old one and the previous old one is dropped, so
/// entries not used during a whole generation are evicted. Every entry carries the instant it
/// expires at; an expired entry is never returned. O(1) per operation.
///
/// `T` is the clock: [`std::time::Instant`], or `tokio::time::Instant` where tests pause time.
#[derive(Debug)]
pub(crate) struct TtlCache<V, T = Instant> {
    half: usize,
    current: HashMap<String, (V, T)>,
    old: HashMap<String, (V, T)>,
}

impl<V: Clone, T: PartialOrd + Copy> TtlCache<V, T> {
    /// A cache of at most `capacity` entries (at least two).
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            half: (capacity / 2).max(1),
            current: HashMap::new(),
            old: HashMap::new(),
        }
    }

    /// The value of `key` when it has not expired at `now`.
    pub(crate) fn get(&mut self, key: &str, now: T) -> Option<V> {
        if let Some((value, expires)) = self.current.get(key) {
            if *expires > now {
                return Some(value.clone());
            }
            self.current.remove(key);
            return None;
        }
        let (value, expires) = self.old.remove(key)?;
        if expires <= now {
            return None;
        }
        self.insert(key.to_owned(), value.clone(), expires);
        Some(value)
    }

    /// Stores `value` under `key` until `expires`.
    pub(crate) fn insert(&mut self, key: String, value: V, expires: T) {
        if self.current.len() >= self.half && !self.current.contains_key(&key) {
            self.old = std::mem::take(&mut self.current);
        }
        self.old.remove(&key);
        self.current.insert(key, (value, expires));
    }

    /// Forgets `key`.
    pub(crate) fn remove(&mut self, key: &str) {
        self.current.remove(key);
        self.old.remove(key);
    }

    /// The number of entries, expired ones included.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.current.len() + self.old.len()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::TtlCache;

    #[test]
    fn a_used_entry_survives_and_an_unused_one_is_evicted() {
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let mut cache: TtlCache<u32> = TtlCache::new(4);
        for i in 0..10 {
            cache.insert(format!("k{i}"), i, later);
            assert_eq!(cache.get("k0", now), Some(0), "k0 evicted after k{i}");
            assert!(cache.len() <= 4);
        }
        assert_eq!(cache.get("k1", now), None);
        assert_eq!(cache.get("k9", now), Some(9));
        cache.remove("k9");
        assert_eq!(cache.get("k9", now), None);
    }

    #[test]
    fn an_expired_entry_is_never_returned() {
        let now = Instant::now();
        let mut cache: TtlCache<u32> = TtlCache::new(4);
        cache.insert("old".into(), 1, now);
        assert_eq!(cache.get("old", now), None);
        // Also not from the old generation.
        cache.insert("aging".into(), 2, now + Duration::from_secs(1));
        cache.insert("a".into(), 3, now + Duration::from_secs(60));
        cache.insert("b".into(), 4, now + Duration::from_secs(60));
        assert_eq!(cache.get("aging", now + Duration::from_secs(2)), None);
    }
}
