//! The circuit breaker of a hook (AD-H8): five consecutive failures open it for 10 s,
//! doubling up to 60 s; while it is open calls fail at once; after the open time one trial
//! call is let through, which closes it again or opens it for longer. Explicit refusals are
//! not failures.
//!
//! Pure state: every method takes the current time, so the tests need no clock.

use std::time::{Duration, Instant};

/// Consecutive failures that open the breaker.
pub(crate) const FAILURES_TO_OPEN: u32 = 5;
/// How long the breaker stays open the first time.
pub(crate) const BASE_OPEN: Duration = Duration::from_secs(10);
/// The longest it stays open.
pub(crate) const MAX_OPEN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Closed,
    Open {
        until: Instant,
    },
    /// The trial call is in flight; every other call is refused meanwhile.
    Trial,
}

/// What the breaker says about a call that wants to go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    /// Closed: go.
    Go,
    /// The trial call after an open period: go, and report how it went.
    Trial,
    /// Open: fail at once.
    Reject,
}

#[derive(Debug, Clone)]
pub(crate) struct Breaker {
    state: State,
    consecutive: u32,
    open_for: Duration,
    base: Duration,
    max: Duration,
}

impl Default for Breaker {
    fn default() -> Self {
        Self::with_timing(BASE_OPEN, MAX_OPEN)
    }
}

impl Breaker {
    /// A closed breaker with other open times (tests).
    pub(crate) fn with_timing(base: Duration, max: Duration) -> Self {
        Self {
            state: State::Closed,
            consecutive: 0,
            open_for: base,
            base,
            max,
        }
    }

    /// May a call go out at `now`?
    pub(crate) fn admit(&mut self, now: Instant) -> Admit {
        match self.state {
            State::Closed => Admit::Go,
            State::Trial => Admit::Reject,
            State::Open { until } if now < until => Admit::Reject,
            State::Open { .. } => {
                self.state = State::Trial;
                Admit::Trial
            }
        }
    }

    /// A call worked (or was an explicit refusal): the breaker closes.
    pub(crate) fn success(&mut self) {
        self.state = State::Closed;
        self.consecutive = 0;
        self.open_for = self.base;
    }

    /// A call failed. `true` when this opened the breaker.
    pub(crate) fn failure(&mut self, now: Instant) -> bool {
        self.consecutive = self.consecutive.saturating_add(1);
        match self.state {
            State::Closed if self.consecutive >= FAILURES_TO_OPEN => {
                self.state = State::Open {
                    until: now + self.open_for,
                };
                true
            }
            State::Trial => {
                self.open_for = (self.open_for * 2).min(self.max);
                self.state = State::Open {
                    until: now + self.open_for,
                };
                true
            }
            // Still closed, or a call that started before the breaker opened.
            State::Closed | State::Open { .. } => false,
        }
    }

    /// The trial call ended without an outcome (it was cancelled, or never got a slot): the
    /// next call may try again.
    pub(crate) fn abandon_trial(&mut self, now: Instant) {
        if self.state == State::Trial {
            self.state = State::Open { until: now };
        }
    }

    /// Open (calls fail at once) or waiting for its trial call.
    pub(crate) fn is_open(&self, now: Instant) -> bool {
        match self.state {
            State::Closed => false,
            State::Trial => true,
            State::Open { until } => now < until,
        }
    }

    /// Failures since the last call that worked.
    pub(crate) fn consecutive_failures(&self) -> u32 {
        self.consecutive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_breaker(now: Instant) -> Breaker {
        let mut b = Breaker::default();
        for i in 0..FAILURES_TO_OPEN {
            assert_eq!(b.admit(now), Admit::Go);
            assert_eq!(b.failure(now), i + 1 == FAILURES_TO_OPEN);
        }
        b
    }

    #[test]
    fn five_failures_open_it_for_ten_seconds() {
        let t0 = Instant::now();
        let mut b = open_breaker(t0);
        assert!(b.is_open(t0));
        assert_eq!(b.admit(t0 + Duration::from_secs(9)), Admit::Reject);
        // After the open time exactly one trial goes out.
        let t1 = t0 + BASE_OPEN;
        assert_eq!(b.admit(t1), Admit::Trial);
        assert_eq!(b.admit(t1), Admit::Reject);
        assert!(b.is_open(t1));
    }

    #[test]
    fn a_failed_trial_doubles_the_open_time_up_to_a_minute() {
        let t0 = Instant::now();
        let mut b = open_breaker(t0);
        let mut now = t0;
        let mut expected = BASE_OPEN;
        for _ in 0..5 {
            now += expected;
            assert_eq!(b.admit(now), Admit::Trial);
            assert!(b.failure(now));
            expected = (expected * 2).min(MAX_OPEN);
            assert_eq!(
                b.admit(now + expected - Duration::from_millis(1)),
                Admit::Reject
            );
        }
        assert_eq!(expected, MAX_OPEN);
    }

    #[test]
    fn a_successful_trial_closes_it_and_resets_the_open_time() {
        let t0 = Instant::now();
        let mut b = open_breaker(t0);
        let t1 = t0 + BASE_OPEN;
        assert_eq!(b.admit(t1), Admit::Trial);
        assert!(b.failure(t1));
        let t2 = t1 + BASE_OPEN * 2;
        assert_eq!(b.admit(t2), Admit::Trial);
        b.success();
        assert!(!b.is_open(t2));
        assert_eq!(b.admit(t2), Admit::Go);
        assert_eq!(b.consecutive_failures(), 0);
        // Opening again starts from the base time.
        for _ in 0..FAILURES_TO_OPEN {
            b.failure(t2);
        }
        assert_eq!(b.admit(t2 + BASE_OPEN), Admit::Trial);
    }

    #[test]
    fn successes_in_between_keep_it_closed() {
        let now = Instant::now();
        let mut b = Breaker::default();
        for _ in 0..3 {
            for _ in 0..FAILURES_TO_OPEN - 1 {
                assert!(!b.failure(now));
            }
            b.success();
        }
        assert_eq!(b.admit(now), Admit::Go);
    }

    #[test]
    fn an_abandoned_trial_lets_the_next_call_try() {
        let t0 = Instant::now();
        let mut b = open_breaker(t0);
        let t1 = t0 + BASE_OPEN;
        assert_eq!(b.admit(t1), Admit::Trial);
        b.abandon_trial(t1);
        assert_eq!(b.admit(t1), Admit::Trial);
    }
}
