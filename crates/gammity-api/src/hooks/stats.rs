//! What a hook did since it was built: counters, the last call and the last error, for
//! `GET /hooks` and `/metrics`. Lives in memory and starts empty.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::Serialize;

/// The result of one call as the status and the metrics name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallResult {
    /// An answer or "no opinion".
    Ok,
    /// An explicit refusal (`4xx`); the hook worked.
    Refused,
    /// A failure other than a timeout.
    Error,
    /// No answer in time (also no free slot in time).
    Timeout,
    /// Not sent: the breaker is open.
    BreakerOpen,
}

impl CallResult {
    /// The label of the metric and the status.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refused => "refused",
            Self::Error => "error",
            Self::Timeout => "timeout",
            Self::BreakerOpen => "breaker_open",
        }
    }
}

/// The last call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastCall {
    /// When it ended, Unix milliseconds.
    pub at_ms: u64,
    /// How long it took.
    pub duration_ms: u64,
    /// How it went.
    pub result: CallResult,
}

/// The last failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastError {
    /// When, Unix milliseconds.
    pub at_ms: u64,
    /// What went wrong, without URLs, bodies or header values (at most 200 characters).
    pub message: String,
}

/// The counters of one hook.
#[derive(Debug, Default)]
pub struct HookStats {
    calls: AtomicU64,
    ok: AtomicU64,
    refused: AtomicU64,
    errors: AtomicU64,
    timeouts: AtomicU64,
    breaker_open: AtomicU64,
    cache_hits: AtomicU64,
    stale_served: AtomicU64,
    in_flight: AtomicU64,
    last: Mutex<Last>,
}

#[derive(Debug, Default)]
struct Last {
    call: Option<LastCall>,
    error: Option<LastError>,
}

/// A copy of the counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StatsSnapshot {
    /// Every call, whatever the result: `ok + refused + errors + timeouts + breaker_open`.
    pub calls: u64,
    pub ok: u64,
    pub refused: u64,
    pub errors: u64,
    pub timeouts: u64,
    pub breaker_open: u64,
    /// Answers taken from the resolver cache instead of a call.
    pub cache_hits: u64,
    /// Old answers used because the hook failed.
    pub stale_served: u64,
    /// Calls holding a slot right now.
    pub in_flight: u64,
    pub last_call: Option<LastCall>,
    pub last_error: Option<LastError>,
}

impl HookStats {
    /// Counts one call that ended.
    pub(crate) fn record(&self, result: CallResult, duration_ms: u64, error: Option<String>) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let counter = match result {
            CallResult::Ok => &self.ok,
            CallResult::Refused => &self.refused,
            CallResult::Error => &self.errors,
            CallResult::Timeout => &self.timeouts,
            CallResult::BreakerOpen => &self.breaker_open,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        let at_ms = super::now_ms();
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.call = Some(LastCall {
            at_ms,
            duration_ms,
            result,
        });
        if let Some(message) = error {
            last.error = Some(LastError { at_ms, message });
        }
    }

    /// An answer came from the resolver cache.
    pub fn note_cache_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// An old answer was used because the hook failed.
    pub fn note_stale(&self) {
        self.stale_served.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn enter(&self) {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn leave(&self) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
    }

    /// The number of calls so far.
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    /// A copy of everything.
    #[must_use]
    pub fn snapshot(&self) -> StatsSnapshot {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        StatsSnapshot {
            calls: self.calls.load(Ordering::Relaxed),
            ok: self.ok.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            timeouts: self.timeouts.load(Ordering::Relaxed),
            breaker_open: self.breaker_open.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            stale_served: self.stale_served.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            last_call: last.call.clone(),
            last_error: last.error.clone(),
        }
    }
}

/// Holds a slot in the `in_flight` gauge while it lives.
pub(crate) struct InFlight<'a>(&'a HookStats);

impl<'a> InFlight<'a> {
    pub(crate) fn new(stats: &'a HookStats) -> Self {
        stats.enter();
        Self(stats)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_add_up_and_keep_the_last_error() {
        let s = HookStats::default();
        s.record(CallResult::Ok, 5, None);
        s.record(CallResult::Timeout, 100, Some("no answer in time".into()));
        s.record(CallResult::Refused, 3, None);
        s.note_cache_hit();
        s.note_stale();
        {
            let _a = InFlight::new(&s);
            assert_eq!(s.snapshot().in_flight, 1);
        }
        let snap = s.snapshot();
        assert_eq!(snap.calls, 3);
        assert_eq!((snap.ok, snap.timeouts, snap.refused), (1, 1, 1));
        assert_eq!(
            (snap.cache_hits, snap.stale_served, snap.in_flight),
            (1, 1, 0)
        );
        assert_eq!(snap.last_call.unwrap().result, CallResult::Refused);
        assert_eq!(snap.last_error.unwrap().message, "no answer in time");
    }
}
