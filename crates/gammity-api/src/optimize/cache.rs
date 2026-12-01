//! The last report, kept for a few seconds so a page that polls does not read `/proc` again and
//! again, and the baseline of the UDP counters, kept for longer so a counter that rises can be
//! told from one that is only old.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Report, UdpCounters};

/// How long a report is served again without reading the host.
pub const TTL: Duration = Duration::from_secs(5);
/// A baseline older than this is dropped: a drop counter compared with last night says little.
const BASELINE_MAX_AGE_MS: u64 = 60 * 60 * 1000;
/// The baseline moves forward when it is older than this, so the window stays a few minutes.
const BASELINE_RENEW_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, Default)]
struct State {
    report: Option<(Instant, Report)>,
    baseline: Option<UdpCounters>,
}

/// Shared by every clone of the API state.
#[derive(Debug, Clone, Default)]
pub struct Cache {
    inner: Arc<Mutex<State>>,
}

impl Cache {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The report from the last few seconds, if there is one.
    #[must_use]
    pub fn fresh(&self) -> Option<Report> {
        let state = self.state();
        let (at, report) = state.report.as_ref()?;
        (at.elapsed() < TTL).then(|| report.clone())
    }

    /// The UDP counters to compare the next report with.
    #[must_use]
    pub fn previous_udp(&self, now_ms: u64) -> Option<UdpCounters> {
        self.state()
            .baseline
            .filter(|b| now_ms.saturating_sub(b.at_ms) <= BASELINE_MAX_AGE_MS)
    }

    /// Keeps a report and, when the baseline is missing or old, the counters it was made with.
    pub fn store(&self, report: &Report, counters: Option<UdpCounters>) {
        let mut state = self.state();
        state.report = Some((Instant::now(), report.clone()));
        if let Some(c) = counters {
            let renew = state.baseline.is_none_or(|b| {
                c.at_ms.saturating_sub(b.at_ms) > BASELINE_RENEW_MS
                    || c.rcvbuf_errors < b.rcvbuf_errors
            });
            if renew {
                state.baseline = Some(c);
            }
        }
    }

    /// Forgets the report so the next call reads the host (the Refresh button).
    pub fn invalidate(&self) {
        self.state().report = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counters(at_ms: u64, rcvbuf: u64) -> UdpCounters {
        UdpCounters {
            at_ms,
            rcvbuf_errors: rcvbuf,
            in_errors: 0,
        }
    }

    fn report() -> Report {
        Report::new("linux", 1, Vec::new())
    }

    #[test]
    fn a_report_is_served_until_it_is_invalidated() {
        let cache = Cache::default();
        assert!(cache.fresh().is_none());
        cache.store(&report(), None);
        assert!(cache.fresh().is_some());
        cache.invalidate();
        assert!(cache.fresh().is_none());
    }

    #[test]
    fn the_baseline_stays_while_it_is_young_and_moves_when_it_is_old() {
        let cache = Cache::default();
        cache.store(&report(), Some(counters(1_000, 10)));
        // A second report a minute later compares with the first one.
        cache.store(&report(), Some(counters(61_000, 20)));
        assert_eq!(cache.previous_udp(62_000).unwrap().rcvbuf_errors, 10);
        // After the renew age it moves forward.
        cache.store(&report(), Some(counters(1_000 + BASELINE_RENEW_MS + 1, 30)));
        assert_eq!(cache.previous_udp(2_000_000).unwrap().rcvbuf_errors, 30);
        // A baseline older than an hour is not used.
        assert!(
            cache
                .previous_udp(2_000_000 + BASELINE_MAX_AGE_MS + 1)
                .is_none()
        );
    }

    #[test]
    fn a_counter_that_went_back_starts_a_new_baseline() {
        let cache = Cache::default();
        cache.store(&report(), Some(counters(1_000, 500)));
        // Rebooted host: the counter restarted.
        cache.store(&report(), Some(counters(2_000, 3)));
        assert_eq!(cache.previous_udp(3_000).unwrap().rcvbuf_errors, 3);
    }
}
