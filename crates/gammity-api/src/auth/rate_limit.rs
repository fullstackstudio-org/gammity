//! Login rate limit: after `auth.login_rate_limit` failed attempts within a minute from one
//! IP address, every attempt from it is answered with 429 for the next 60 seconds.
//!
//! An attempt is counted when it starts ([`LoginLimiter::reserve`]), before the password is
//! checked: otherwise parallel requests would all pass the check while the slow password hash
//! runs and only be counted afterwards. A successful login clears the record; a failed one
//! keeps its reservation as a failure ([`LoginLimiter::failure`]); a request that turned out
//! not to be an attempt (a malformed body) gives it back ([`LoginLimiter::release`]).
//!
//! Addresses are counted per [`bucket`]: an IPv6 client controls a whole /64 and could rotate
//! through it, so all addresses of a /64 share one record. The same limiter type, keyed on a
//! user and an address, limits the password checks inside a session (own password change,
//! turning two-factor authentication off).

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The window in which failures are counted.
pub const WINDOW: Duration = Duration::from_secs(60);
/// How long an address is blocked once it reached the limit.
pub const BLOCK: Duration = Duration::from_secs(60);
/// Above this many tracked addresses, stale entries are purged.
const MAX_TRACKED: usize = 10_000;

#[derive(Debug, Default)]
struct Entry {
    failures: VecDeque<Instant>,
    blocked_until: Option<Instant>,
}

impl Entry {
    fn stale(&self, now: Instant) -> bool {
        self.blocked_until.is_none_or(|t| t <= now)
            && self
                .failures
                .back()
                .is_none_or(|t| now.duration_since(*t) >= WINDOW)
    }
}

/// The address a client is counted under: IPv4 as is, IPv6 by its /64 network.
#[must_use]
pub fn bucket(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let bits = u128::from(v6) & !((1u128 << 64) - 1);
            IpAddr::V6(Ipv6Addr::from(bits))
        }
        v4 => v4,
    }
}

/// Failed attempts per key (by default a client address, see [`bucket`]).
#[derive(Debug)]
pub struct LoginLimiter<K = IpAddr> {
    map: Mutex<HashMap<K, Entry>>,
}

impl<K> Default for LoginLimiter<K> {
    fn default() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Hash + Eq + Clone> LoginLimiter<K> {
    fn lock(&self) -> MutexGuard<'_, HashMap<K, Entry>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Err(retry_after)` while `ip` is blocked.
    pub fn check(&self, ip: &K, now: Instant) -> Result<(), Duration> {
        match self.lock().get(ip).and_then(|e| e.blocked_until) {
            Some(until) if until > now => Err(until - now),
            _ => Ok(()),
        }
    }

    /// Starts an attempt of `ip`: counts it as a failure up front and returns the instant it
    /// was recorded at (hand it to [`Self::failure`] or [`Self::release`]).
    /// `Err(retry_after)` while `ip` is blocked, or when its failed and running attempts
    /// together already reach `limit`.
    pub fn reserve(&self, ip: K, limit: u32, now: Instant) -> Result<Instant, Duration> {
        let mut map = self.lock();
        if map.len() >= MAX_TRACKED {
            map.retain(|_, e| !e.stale(now));
        }
        let entry = map.entry(ip).or_default();
        if let Some(until) = entry.blocked_until.filter(|until| *until > now) {
            return Err(until - now);
        }
        prune(entry, now);
        if entry.failures.len() >= max_failures(limit) {
            // Attempts that are still running fill the quota: wait until the oldest expires.
            let oldest = entry.failures.front().copied().unwrap_or(now);
            return Err((oldest + WINDOW)
                .saturating_duration_since(now)
                .max(Duration::from_secs(1)));
        }
        entry.failures.push_back(now);
        Ok(now)
    }

    /// The attempt reserved at `reserved` failed: it stays counted, and `ip` is blocked when
    /// it reached `limit` failures in the window. (When a parallel success cleared the record
    /// meanwhile, the failure is counted anew.)
    pub fn failure(&self, ip: K, limit: u32, reserved: Instant, now: Instant) {
        let mut map = self.lock();
        let entry = map.entry(ip).or_default();
        prune(entry, now);
        if !entry.failures.contains(&reserved) {
            entry.failures.push_back(now);
        }
        if entry.failures.len() >= max_failures(limit) {
            entry.blocked_until = Some(now + BLOCK);
            entry.failures.clear();
        }
    }

    /// The request reserved at `reserved` was no login attempt after all: forget it.
    pub fn release(&self, ip: &K, reserved: Instant) {
        let mut map = self.lock();
        if let Some(entry) = map.get_mut(ip)
            && let Some(i) = entry.failures.iter().position(|t| *t == reserved)
        {
            entry.failures.remove(i);
        }
    }

    /// A successful login clears the record of `ip`.
    pub fn success(&self, ip: &K) {
        self.lock().remove(ip);
    }
}

fn max_failures(limit: u32) -> usize {
    usize::try_from(limit.max(1)).unwrap_or(usize::MAX)
}

/// Drops the failures that left the window.
fn prune(entry: &mut Entry, now: Instant) {
    while entry
        .failures
        .front()
        .is_some_and(|t| now.duration_since(*t) >= WINDOW)
    {
        entry.failures.pop_front();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_addresses_of_one_slash_64_share_a_bucket() {
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(bucket(a), bucket(b));
        assert_ne!(bucket(a), bucket(c));
        let v4: IpAddr = "192.0.2.1".parse().unwrap();
        assert_eq!(bucket(v4), v4);
        let mapped: IpAddr = "::ffff:192.0.2.1".parse().unwrap();
        assert_eq!(bucket(mapped), v4);
        // Rotating through a /64 does not escape the limit.
        let limiter = LoginLimiter::default();
        let t0 = Instant::now();
        for i in 0..3u16 {
            let ip: IpAddr = format!("2001:db8:1:2::{i:x}").parse().unwrap();
            let r = limiter.reserve(bucket(ip), 3, t0).unwrap();
            limiter.failure(bucket(ip), 3, r, t0);
        }
        assert!(limiter.check(&bucket(b), t0).is_err());
    }

    #[test]
    fn fifth_failure_blocks_for_a_minute() {
        let limiter = LoginLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let other: IpAddr = "192.0.2.2".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..4 {
            let at = t0 + Duration::from_secs(i);
            let reserved = limiter.reserve(ip, 5, at).unwrap();
            limiter.failure(ip, 5, reserved, at);
        }
        assert!(limiter.check(&ip, t0 + Duration::from_secs(5)).is_ok());
        let at = t0 + Duration::from_secs(5);
        let reserved = limiter.reserve(ip, 5, at).unwrap();
        limiter.failure(ip, 5, reserved, at);
        let retry = limiter.check(&ip, t0 + Duration::from_secs(6)).unwrap_err();
        assert_eq!(retry, Duration::from_secs(59));
        assert!(limiter.check(&other, t0 + Duration::from_secs(6)).is_ok());
        assert!(limiter.check(&ip, t0 + Duration::from_secs(65)).is_ok());
    }

    #[test]
    fn failures_outside_the_window_do_not_count() {
        let limiter = LoginLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..10 {
            let at = t0 + Duration::from_secs(i * 20);
            let reserved = limiter.reserve(ip, 5, at).unwrap();
            limiter.failure(ip, 5, reserved, at);
        }
        assert!(limiter.check(&ip, t0 + Duration::from_secs(181)).is_ok());
    }

    #[test]
    fn running_attempts_count_before_they_finish() {
        let limiter = LoginLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t0 = Instant::now();
        // Five attempts start at once (the password checks still run): a sixth is refused.
        let reserved: Vec<Instant> = (0..5)
            .map(|_| limiter.reserve(ip, 5, t0).unwrap())
            .collect();
        assert!(limiter.reserve(ip, 5, t0).is_err());
        // A malformed request gives its slot back.
        limiter.release(&ip, reserved[4]);
        let again = limiter.reserve(ip, 5, t0).unwrap();
        // All fail: the address is blocked.
        for r in reserved.iter().take(4).chain([&again]) {
            limiter.failure(ip, 5, *r, t0);
        }
        assert!(limiter.check(&ip, t0).is_err());
    }

    #[test]
    fn a_success_clears_the_reservations() {
        let limiter = LoginLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t0 = Instant::now();
        let a = limiter.reserve(ip, 2, t0).unwrap();
        let b = limiter.reserve(ip, 2, t0).unwrap();
        limiter.success(&ip);
        // The other attempt fails after the success: it counts once, nothing is blocked.
        limiter.failure(ip, 2, a, t0);
        assert!(limiter.check(&ip, t0).is_ok());
        let _ = b;
        assert!(limiter.reserve(ip, 2, t0).is_ok());
    }
}
