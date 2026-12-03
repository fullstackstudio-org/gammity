//! When the built-in ACME client asks for a certificate: pure functions of the time, the
//! certificate on disk and the history of attempts, so the rules are tested without a CA.
//!
//! - No certificate yet (missing, the placeholder, or one for other names): now.
//! - A certificate: from [`RENEW_BEFORE`] before it expires.
//! - After a failure: not before the backoff of that many failures in a row ([`backoff`],
//!   10 minutes doubling up to a day), and not before the time the CA named when it
//!   answered with a rate limit. Two attempts for the same names are always at least
//!   [`BACKOFF_FIRST`] apart (unless an administrator asks for one). Let's Encrypt allows 5 failed validations per hostname and
//!   hour; the backoff stays well below that.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Renew from this long before the certificate expires.
pub const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 3600);
/// The first wait after a failure.
pub const BACKOFF_FIRST: Duration = Duration::from_secs(10 * 60);
/// The longest wait after failures.
pub const BACKOFF_MAX: Duration = Duration::from_secs(24 * 3600);
/// How long to wait after a rate-limit answer that names no time.
pub const RATE_LIMIT_WAIT: Duration = Duration::from_secs(3 * 3600);
/// The regular look at all certificates: twice a day ...
pub const CHECK_EVERY: Duration = Duration::from_secs(12 * 3600);
/// ... give or take up to this much, so many servers do not ask the CA at the same moment.
pub const CHECK_JITTER: Duration = Duration::from_secs(3600);

/// What is on disk for a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnDisk {
    /// No usable files.
    Missing,
    /// The self-signed stand-in gammity writes until the first certificate arrives.
    Placeholder,
    /// A certificate.
    Issued {
        /// Its names.
        names: Vec<String>,
        /// End of validity, Unix milliseconds.
        not_after_ms: u64,
    },
}

/// The attempts so far (kept next to the certificate in `acme-status.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    /// The last attempt began (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_ms: Option<u64>,
    /// The last certificate was installed (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<u64>,
    /// Failed attempts in a row (0 after a success).
    pub failures: u32,
    /// Why the last attempt failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The CA asked not to come back before this time (a rate limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_not_before_ms: Option<u64>,
    /// The domains of the last attempt: a change of domains starts over without backoff.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<String>,
}

/// The wait after `failures` failures in a row.
#[must_use]
pub fn backoff(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let factor = 1u64 << failures.saturating_sub(1).min(16);
    BACKOFF_FIRST
        .saturating_mul(u32::try_from(factor).unwrap_or(u32::MAX))
        .min(BACKOFF_MAX)
}

/// Whether the certificate on disk must be replaced now (whatever the backoff says).
#[must_use]
pub fn needs_certificate(disk: &OnDisk, domains: &[String], now_ms: u64) -> bool {
    match disk {
        OnDisk::Missing | OnDisk::Placeholder => true,
        OnDisk::Issued {
            names,
            not_after_ms,
        } => !same_names(names, domains) || not_after_ms.saturating_sub(now_ms) < ms(RENEW_BEFORE),
    }
}

/// When to ask the CA next (Unix ms; at or before `now_ms` means now).
#[must_use]
pub fn next_attempt_ms(disk: &OnDisk, domains: &[String], history: &History, now_ms: u64) -> u64 {
    let base = match disk {
        OnDisk::Issued {
            names,
            not_after_ms,
        } if same_names(names, domains) => not_after_ms.saturating_sub(ms(RENEW_BEFORE)),
        _ => now_ms,
    };
    // A failure with other domains says nothing about these.
    let same_request = history.domains.is_empty() || same_names(&history.domains, domains);
    let mut earliest = base;
    if same_request && let Some(last) = history.last_attempt_ms {
        // At least BACKOFF_FIRST between two attempts for the same names, also after a
        // success that did not give what was asked for.
        let wait = backoff(history.failures).max(BACKOFF_FIRST);
        earliest = earliest.max(last.saturating_add(ms(wait)));
    }
    if let Some(not_before) = history.retry_not_before_ms {
        earliest = earliest.max(not_before);
    }
    earliest
}

/// The time of the next regular look, `jitter` in `0..=1` spreading it over
/// [`CHECK_EVERY`] +- [`CHECK_JITTER`].
#[must_use]
pub fn regular_check(now_ms: u64, jitter: f64) -> u64 {
    let spread = ms(CHECK_JITTER) as f64 * (jitter.clamp(0.0, 1.0) * 2.0 - 1.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a jitter of at most an hour around twelve hours, never negative"
    )]
    let wait = (ms(CHECK_EVERY) as f64 + spread) as u64;
    now_ms.saturating_add(wait)
}

/// The same set of names, ignoring order and case.
#[must_use]
pub fn same_names(a: &[String], b: &[String]) -> bool {
    let norm = |v: &[String]| {
        let mut v: Vec<String> = v.iter().map(|s| s.to_ascii_lowercase()).collect();
        v.sort();
        v.dedup();
        v
    };
    norm(a) == norm(b)
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600 * 1000;
    const NOW: u64 = 1_800_000_000_000;

    fn d(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn backoff_doubles_from_ten_minutes_up_to_a_day() {
        assert_eq!(backoff(0), Duration::ZERO);
        assert_eq!(backoff(1), Duration::from_secs(600));
        assert_eq!(backoff(2), Duration::from_secs(1200));
        assert_eq!(backoff(4), Duration::from_secs(4800));
        assert_eq!(backoff(8), Duration::from_secs(76_800));
        assert_eq!(backoff(9), BACKOFF_MAX);
        assert_eq!(backoff(40), BACKOFF_MAX);
    }

    #[test]
    fn a_missing_or_placeholder_certificate_is_asked_for_at_once() {
        let h = History::default();
        let names = d(&["tv.example.com"]);
        assert_eq!(next_attempt_ms(&OnDisk::Missing, &names, &h, NOW), NOW);
        assert_eq!(next_attempt_ms(&OnDisk::Placeholder, &names, &h, NOW), NOW);
        assert!(needs_certificate(&OnDisk::Placeholder, &names, NOW));
    }

    #[test]
    fn a_certificate_is_renewed_thirty_days_before_it_expires() {
        let names = d(&["tv.example.com", "www.example.com"]);
        let disk = OnDisk::Issued {
            names: d(&["www.example.com", "TV.example.com"]),
            not_after_ms: NOW + 60 * DAY,
        };
        let h = History::default();
        assert!(!needs_certificate(&disk, &names, NOW));
        assert_eq!(next_attempt_ms(&disk, &names, &h, NOW), NOW + 30 * DAY);
        let late = OnDisk::Issued {
            names: names.clone(),
            not_after_ms: NOW + 29 * DAY,
        };
        assert!(needs_certificate(&late, &names, NOW));
        assert!(next_attempt_ms(&late, &names, &h, NOW) <= NOW);
        // Other names: a new certificate now.
        let other = d(&["tv.example.com"]);
        assert!(needs_certificate(&disk, &other, NOW));
        assert_eq!(next_attempt_ms(&disk, &other, &h, NOW), NOW);
    }

    #[test]
    fn failures_back_off_and_a_rate_limit_is_respected() {
        let names = d(&["tv.example.com"]);
        let h = History {
            last_attempt_ms: Some(NOW - 60_000),
            failures: 3,
            last_error: Some("boom".into()),
            domains: names.clone(),
            ..History::default()
        };
        // 3 failures: 40 minutes after the last attempt.
        assert_eq!(
            next_attempt_ms(&OnDisk::Missing, &names, &h, NOW),
            NOW - 60_000 + 40 * 60_000
        );
        let limited = History {
            retry_not_before_ms: Some(NOW + DAY),
            ..h.clone()
        };
        assert_eq!(
            next_attempt_ms(&OnDisk::Missing, &names, &limited, NOW),
            NOW + DAY
        );
        // Other domains than the failed attempt: no backoff.
        let other = d(&["other.example.com"]);
        assert_eq!(next_attempt_ms(&OnDisk::Missing, &other, &h, NOW), NOW);
    }

    #[test]
    fn the_regular_check_is_twelve_hours_give_or_take_one() {
        assert_eq!(regular_check(NOW, 0.5), NOW + 12 * 3600 * 1000);
        assert_eq!(regular_check(NOW, 0.0), NOW + 11 * 3600 * 1000);
        assert_eq!(regular_check(NOW, 1.0), NOW + 13 * 3600 * 1000);
        assert_eq!(regular_check(NOW, 7.0), NOW + 13 * 3600 * 1000);
    }
}
