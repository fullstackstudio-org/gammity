//! Keeps reconnect loops from repeating the same warning forever.
//!
//! A source or output that stays unreachable fails the same way on every retry. The first
//! failure (and every change of reason) is worth a warning; the identical ones after it are not
//! news and go to debug. A successful session clears the memory, so the next outage warns again.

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
