//! Validation of the subscriber store switch (`subscribers`, AD-30).

use super::Validator;
use crate::model::Config;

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
    }
}
