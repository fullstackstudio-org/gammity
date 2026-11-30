//! Validation of the subscriber store switch (`subscribers`, AD-30).

use super::Validator;
use crate::model::{AuthBackend, Config};

/// Longest re-check interval in seconds.
const MAX_RECHECK_S: u64 = 3600;
/// Longest default trial in hours (one year).
const MAX_TRIAL_HOURS: u64 = 8760;

impl Validator {
    pub(super) fn subscribers(&mut self, c: &Config) {
        let s = &c.subscribers;
        self.range(
            "subscribers.recheck_s",
            s.recheck_s.into(),
            1,
            MAX_RECHECK_S,
        );
        self.range(
            "subscribers.trial_hours",
            s.trial_hours.into(),
            1,
            MAX_TRIAL_HOURS,
        );
        if !s.enabled {
            for (i, b) in c.auth.backends.iter().enumerate() {
                if matches!(b, AuthBackend::Subscribers(_)) {
                    self.warn(
                        &format!("auth.backends[{i}]"),
                        "the subscriber store is off (subscribers.enabled): every client of a policy that uses this backend is refused",
                    );
                }
            }
        }
    }
}
