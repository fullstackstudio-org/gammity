//! Rate limiting and lockout of the unauthenticated pairing routes.
//!
//! A token has 160 random bits, so guessing is hopeless; the limits keep the routes from
//! being used as a cheap way to load the server or fill the audit log, without letting
//! anybody block a valid code:
//!
//! - **Per address**: an address (the real client, after `http.trusted_proxies`) with
//!   [`IP_FAILURES`] refused attempts inside [`WINDOW`] is locked out for [`LOCKOUT`].
//! - **Globally, unknown codes only**: requests that name no pending code share one token
//!   bucket ([`UNKNOWN_BURST`], refilled every [`UNKNOWN_REFILL`]); an empty bucket answers
//!   `429` to such requests, never locks anything. A request that names a pending code is
//!   never limited globally: three wrong tokens for that code revoke it (see the store), so
//!   junk from anywhere cannot keep its rightful owner out.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The window failures of one address are counted in.
pub const WINDOW: Duration = Duration::from_secs(600);
/// Refused attempts of one address inside the window before it is locked out.
pub const IP_FAILURES: u32 = 5;
/// How long a lockout of an address lasts.
pub const LOCKOUT: Duration = Duration::from_secs(900);
/// Requests naming no pending code, in a burst, from all addresses together.
pub const UNKNOWN_BURST: u32 = 30;
/// One more such request is allowed every this long.
pub const UNKNOWN_REFILL: Duration = Duration::from_secs(2);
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

    fn fail(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.since) > WINDOW {
            self.failures = 0;
            self.since = now;
        }
        self.failures += 1;
        if self.failures >= IP_FAILURES {
            self.locked_until = Some(now + LOCKOUT);
            self.failures = 0;
            self.since = now;
            return true;
        }
        false
    }
}

#[derive(Debug)]
struct State {
    addresses: HashMap<IpAddr, Counter>,
    /// Tokens of the bucket of unknown codes, and when it was last refilled.
    bucket: (f64, Instant),
}

/// The limits of the pairing routes.
#[derive(Debug)]
pub struct Lockout {
    state: Mutex<State>,
}

impl Lockout {
    /// A fresh state.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            state: Mutex::new(State {
                addresses: HashMap::new(),
                bucket: (f64::from(UNKNOWN_BURST), now),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Err(retry after)` while `ip` is locked out.
    pub fn check(&self, ip: Option<IpAddr>, now: Instant) -> Result<(), Duration> {
        let state = self.lock();
        match ip
            .and_then(|ip| state.addresses.get(&ip))
            .and_then(|c| c.locked(now))
        {
            Some(d) => Err(d),
            None => Ok(()),
        }
    }

    /// Takes a token for a request that names no pending code; `Err(retry after)` when the
    /// bucket is empty.
    pub fn take_unknown(&self, now: Instant) -> Result<(), Duration> {
        let mut state = self.lock();
        let (tokens, at) = &mut state.bucket;
        let refill =
            now.saturating_duration_since(*at).as_secs_f64() / UNKNOWN_REFILL.as_secs_f64();
        *tokens = (*tokens + refill).min(f64::from(UNKNOWN_BURST));
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(UNKNOWN_REFILL)
        }
    }

    /// Counts a refused attempt of `ip`; true when it started a lockout of the address.
    pub fn fail(&self, ip: Option<IpAddr>, now: Instant) -> bool {
        let Some(ip) = ip else {
            return false;
        };
        let mut state = self.lock();
        if state.addresses.len() >= CAPACITY && !state.addresses.contains_key(&ip) {
            state.addresses.retain(|_, c| {
                c.locked(now).is_some() || now.saturating_duration_since(c.since) <= WINDOW
            });
            if state.addresses.len() >= CAPACITY {
                state.addresses.clear();
            }
        }
        state
            .addresses
            .entry(ip)
            .or_insert_with(|| Counter::new(now))
            .fail(now)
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
    fn many_addresses_never_lock_everyone_out() {
        let t0 = Instant::now();
        let l = Lockout::new(t0);
        for i in 0..1000u32 {
            let ip: IpAddr = [10, 1, (i / 200) as u8, (i % 200) as u8].into();
            l.fail(Some(ip), t0);
        }
        assert!(l.check(Some([192, 168, 0, 1].into()), t0).is_ok());
    }

    #[test]
    fn unknown_codes_are_rate_limited_not_locked() {
        let t0 = Instant::now();
        let l = Lockout::new(t0);
        for i in 0..UNKNOWN_BURST {
            assert!(l.take_unknown(t0).is_ok(), "{i}");
        }
        assert!(l.take_unknown(t0).is_err());
        // It refills.
        assert!(l.take_unknown(t0 + UNKNOWN_REFILL).is_ok());
        assert!(l.take_unknown(t0 + UNKNOWN_REFILL).is_err());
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
