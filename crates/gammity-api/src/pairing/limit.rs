//! Rate limiting and lockout of the unauthenticated pairing routes.
//!
//! A token has 160 random bits, so guessing is hopeless; the limits keep the routes from
//! being used as a cheap way to load the server or fill the audit log. An address with
//! [`IP_FAILURES`] refused attempts inside [`WINDOW`] is locked out for [`LOCKOUT`]; with
//! [`GLOBAL_FAILURES`] refused attempts from anywhere inside the window, every address is.
//! Locked-out requests are answered `429` before any code is looked at.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The window failures are counted in.
pub const WINDOW: Duration = Duration::from_secs(600);
/// Refused attempts of one address inside the window before it is locked out.
pub const IP_FAILURES: u32 = 5;
/// Refused attempts of all addresses inside the window before everyone is locked out.
pub const GLOBAL_FAILURES: u32 = 30;
/// How long a lockout lasts.
pub const LOCKOUT: Duration = Duration::from_secs(900);
/// Most addresses remembered.
const CAPACITY: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct Counter {
    failures: u32,
    since: Instant,
    locked_until: Option<Instant>,
}

impl Counter {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            since: now,
            locked_until: None,
        }
    }

    fn locked(&self, now: Instant) -> Option<Duration> {
        self.locked_until
            .filter(|u| *u > now)
            .map(|u| u.saturating_duration_since(now))
    }

    fn fail(&mut self, now: Instant, limit: u32) -> bool {
        if now.saturating_duration_since(self.since) > WINDOW {
            self.failures = 0;
            self.since = now;
        }
        self.failures += 1;
        if self.failures >= limit {
            self.locked_until = Some(now + LOCKOUT);
            self.failures = 0;
            self.since = now;
            return true;
        }
        false
    }
}

/// The lockout state of the pairing routes.
#[derive(Debug)]
pub struct Lockout {
    state: Mutex<(HashMap<IpAddr, Counter>, Counter)>,
}

impl Lockout {
    /// A fresh state.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            state: Mutex::new((HashMap::new(), Counter::new(now))),
        }
    }

    /// `Err(retry after)` while `ip` (or everyone) is locked out.
    pub fn check(&self, ip: Option<IpAddr>, now: Instant) -> Result<(), Duration> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(d) = state.1.locked(now) {
            return Err(d);
        }
        if let Some(d) = ip
            .and_then(|ip| state.0.get(&ip))
            .and_then(|c| c.locked(now))
        {
            return Err(d);
        }
        Ok(())
    }

    /// Counts a refused attempt of `ip`; true when it started a lockout (of the address or
    /// of everyone).
    pub fn fail(&self, ip: Option<IpAddr>, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut started = state.1.fail(now, GLOBAL_FAILURES);
        if let Some(ip) = ip {
            if state.0.len() >= CAPACITY && !state.0.contains_key(&ip) {
                state.0.retain(|_, c| {
                    c.locked(now).is_some() || now.saturating_duration_since(c.since) <= WINDOW
                });
                if state.0.len() >= CAPACITY {
                    state.0.clear();
                }
            }
            started |= state
                .0
                .entry(ip)
                .or_insert_with(|| Counter::new(now))
                .fail(now, IP_FAILURES);
        }
        started
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_locked_out_after_wrong_codes() {
        let t0 = Instant::now();
        let l = Lockout::new(t0);
        let a: IpAddr = [10, 0, 0, 1].into();
        let b: IpAddr = [10, 0, 0, 2].into();
        for i in 1..IP_FAILURES {
            assert!(!l.fail(Some(a), t0), "{i}");
            assert!(l.check(Some(a), t0).is_ok());
        }
        assert!(l.fail(Some(a), t0));
        assert!(l.check(Some(a), t0).is_err());
        // Another address is not affected, and the lockout ends.
        assert!(l.check(Some(b), t0).is_ok());
        assert!(
            l.check(Some(a), t0 + LOCKOUT + Duration::from_secs(1))
                .is_ok()
        );
    }

    #[test]
    fn many_addresses_lock_everyone_out() {
        let t0 = Instant::now();
        let l = Lockout::new(t0);
        for i in 0..GLOBAL_FAILURES {
            let ip: IpAddr = [10, 1, (i / 200) as u8, (i % 200) as u8].into();
            l.fail(Some(ip), t0);
        }
        assert!(l.check(Some([192, 168, 0, 1].into()), t0).is_err());
    }

    #[test]
    fn failures_outside_the_window_do_not_add_up() {
        let t0 = Instant::now();
        let l = Lockout::new(t0);
        let a: IpAddr = [10, 0, 0, 1].into();
        for i in 0..IP_FAILURES * 3 {
            let t = t0 + (WINDOW + Duration::from_secs(1)) * (i / (IP_FAILURES - 1));
            l.fail(Some(a), t);
            assert!(l.check(Some(a), t).is_ok(), "{i}");
        }
    }
}
