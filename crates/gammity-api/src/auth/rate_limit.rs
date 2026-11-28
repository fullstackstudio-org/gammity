//! Login rate limit: after `auth.login_rate_limit` failed attempts within a minute from one
//! IP address, every attempt from it is answered with 429 for the next 60 seconds.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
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

/// Failed logins per client address.
#[derive(Debug, Default)]
pub struct LoginLimiter {
    map: Mutex<HashMap<IpAddr, Entry>>,
}

impl LoginLimiter {
    fn lock(&self) -> MutexGuard<'_, HashMap<IpAddr, Entry>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Err(retry_after)` while `ip` is blocked.
    pub fn check(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        match self.lock().get(&ip).and_then(|e| e.blocked_until) {
            Some(until) if until > now => Err(until - now),
            _ => Ok(()),
        }
    }

    /// Records a failed attempt; blocks `ip` when it reached `limit` failures in the window.
    pub fn failure(&self, ip: IpAddr, limit: u32, now: Instant) {
        let mut map = self.lock();
        if map.len() >= MAX_TRACKED {
            map.retain(|_, e| !e.stale(now));
        }
        let entry = map.entry(ip).or_default();
        while entry
            .failures
            .front()
            .is_some_and(|t| now.duration_since(*t) >= WINDOW)
        {
            entry.failures.pop_front();
        }
        entry.failures.push_back(now);
        if entry.failures.len() >= usize::try_from(limit.max(1)).unwrap_or(usize::MAX) {
            entry.blocked_until = Some(now + BLOCK);
            entry.failures.clear();
        }
    }

    /// A successful login clears the record of `ip`.
    pub fn success(&self, ip: IpAddr) {
        self.lock().remove(&ip);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fifth_failure_blocks_for_a_minute() {
        let limiter = LoginLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let other: IpAddr = "192.0.2.2".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..4 {
            assert!(limiter.check(ip, t0).is_ok());
            limiter.failure(ip, 5, t0 + Duration::from_secs(i));
        }
        assert!(limiter.check(ip, t0 + Duration::from_secs(5)).is_ok());
        limiter.failure(ip, 5, t0 + Duration::from_secs(5));
        let retry = limiter.check(ip, t0 + Duration::from_secs(6)).unwrap_err();
        assert_eq!(retry, Duration::from_secs(59));
        assert!(limiter.check(other, t0 + Duration::from_secs(6)).is_ok());
        assert!(limiter.check(ip, t0 + Duration::from_secs(65)).is_ok());
    }

    #[test]
    fn failures_outside_the_window_do_not_count() {
        let limiter = LoginLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..10 {
            limiter.failure(ip, 5, t0 + Duration::from_secs(i * 20));
        }
        assert!(limiter.check(ip, t0 + Duration::from_secs(181)).is_ok());
    }
}
