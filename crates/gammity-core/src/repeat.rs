//! Keeps reconnect loops from repeating the same warning forever.
//!
//! A source or output that stays unreachable fails the same way on every retry. The first
//! failure (and every change of reason) is worth a warning; the identical ones after it are not
//! news and go to debug. A successful session clears the memory, so the next outage warns again.
//!
//! [`RetryLog`] is the stricter version the input drivers use: it also knows whether the source
//! is on air. A standby never logs above debug; an input on air warns about the first loss and
//! then sums up at most once per [`SUMMARY_EVERY`] while it keeps failing.

use std::time::{Duration, Instant};

/// How often an input on air that keeps failing repeats itself in the log.
pub const SUMMARY_EVERY: Duration = Duration::from_secs(60);

/// What a reconnect loop should log for one failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryNote {
    /// The first loss of an input on air: log it as a warning.
    Lost,
    /// Still failing: one warning per [`SUMMARY_EVERY`], with the number of failed attempts
    /// since the previous line.
    Summary {
        /// Failed attempts since the last warning.
        attempts: u32,
    },
    /// Not news (a standby, or a repeat inside the summary interval): log at debug level.
    Quiet,
}

/// Decides how loudly a reconnect loop logs its failures.
#[derive(Debug, Default)]
pub struct RetryLog {
    /// A warning for the current outage has been logged.
    announced: bool,
    last_line: Option<Instant>,
    attempts: u32,
}

impl RetryLog {
    /// Creates a log with no outage in progress.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one failed attempt at `now` and says what to log. `on_air` is whether anything
    /// uses the source right now ([`crate::SourceCtx::on_air`]).
    pub fn failed(&mut self, on_air: bool, now: Instant) -> RetryNote {
        if !on_air {
            // A standby is not news. Forget the outage, so that an input that goes on air in
            // the middle of it announces itself.
            self.announced = false;
            self.attempts = 0;
            self.last_line = None;
            return RetryNote::Quiet;
        }
        if !self.announced {
            self.announced = true;
            self.attempts = 0;
            self.last_line = Some(now);
            return RetryNote::Lost;
        }
        self.attempts = self.attempts.saturating_add(1);
        let due = self
            .last_line
            .is_none_or(|at| now.saturating_duration_since(at) >= SUMMARY_EVERY);
        if due {
            let attempts = std::mem::take(&mut self.attempts);
            self.last_line = Some(now);
            RetryNote::Summary { attempts }
        } else {
            RetryNote::Quiet
        }
    }

    /// The connection worked: the next failure is a new outage.
    pub fn recovered(&mut self) {
        *self = Self::default();
    }
}

/// Remembers the last failure reason that was logged as a warning.
#[derive(Debug, Default)]
pub struct RepeatedFailure {
    last: Option<String>,
}

impl RepeatedFailure {
    /// Creates an empty memory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True when `reason` should be logged as a warning: the first failure, or a new reason.
    pub fn is_new(&mut self, reason: &str) -> bool {
        if self.last.as_deref() == Some(reason) {
            return false;
        }
        self.last = Some(reason.to_owned());
        true
    }

    /// Forgets the last reason (the connection worked in between).
    pub fn clear(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_standby_never_logs_above_debug() {
        let mut log = RetryLog::new();
        let t0 = Instant::now();
        for k in 0..500u64 {
            assert_eq!(
                log.failed(false, t0 + Duration::from_secs(k * 30)),
                RetryNote::Quiet
            );
        }
    }

    #[test]
    fn an_input_on_air_warns_once_then_sums_up_every_minute() {
        let mut log = RetryLog::new();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(log.failed(true, at(0)), RetryNote::Lost);
        // Retries every 10 s: quiet for a minute, then one summary with the attempts since.
        for s in [10, 20, 30, 40, 50] {
            assert_eq!(log.failed(true, at(s)), RetryNote::Quiet, "at {s} s");
        }
        assert_eq!(log.failed(true, at(60)), RetryNote::Summary { attempts: 6 });
        assert_eq!(log.failed(true, at(70)), RetryNote::Quiet);
        assert_eq!(
            log.failed(true, at(125)),
            RetryNote::Summary { attempts: 2 }
        );
    }

    #[test]
    fn a_new_outage_warns_again_after_recovery() {
        let mut log = RetryLog::new();
        let t0 = Instant::now();
        assert_eq!(log.failed(true, t0), RetryNote::Lost);
        assert_eq!(
            log.failed(true, t0 + Duration::from_secs(1)),
            RetryNote::Quiet
        );
        log.recovered();
        assert_eq!(
            log.failed(true, t0 + Duration::from_secs(2)),
            RetryNote::Lost
        );
    }

    #[test]
    fn going_on_air_during_an_outage_announces_it() {
        let mut log = RetryLog::new();
        let t0 = Instant::now();
        assert_eq!(log.failed(false, t0), RetryNote::Quiet);
        assert_eq!(
            log.failed(true, t0 + Duration::from_secs(5)),
            RetryNote::Lost
        );
        // Back to standby and on air again: it is announced again.
        assert_eq!(
            log.failed(false, t0 + Duration::from_secs(6)),
            RetryNote::Quiet
        );
        assert_eq!(
            log.failed(true, t0 + Duration::from_secs(7)),
            RetryNote::Lost
        );
    }

    #[test]
    fn warns_once_per_reason_until_cleared() {
        let mut r = RepeatedFailure::new();
        assert!(r.is_new("refused"));
        assert!(!r.is_new("refused"));
        assert!(r.is_new("timeout"));
        assert!(!r.is_new("timeout"));
        r.clear();
        assert!(r.is_new("timeout"));
    }
}
