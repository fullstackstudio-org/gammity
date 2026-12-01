//! The status of a key provider for the API: requests, failures, the last error and when it
//! last answered. Never a key.

use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// The state of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProviderState {
    /// Not asked yet (no output uses it, or keys are in the configuration).
    #[default]
    Idle,
    /// The last request succeeded.
    Ok,
    /// The last request failed.
    Error,
}

impl ProviderState {
    /// The name in the API (`idle`, `ok`, `error`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

/// A copy of a provider's status.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderSnapshot {
    /// The state.
    pub state: ProviderState,
    /// Requests sent.
    pub requests: u64,
    /// Failed requests (after their retries).
    pub failures: u64,
    /// Keys received.
    pub keys: u64,
    /// Key periods that went on with the previous key (provider late, within `max_stale_s`).
    pub stale_uses: u64,
    /// The last success, Unix milliseconds.
    pub last_success_ms: Option<u64>,
    /// The last failure, Unix milliseconds.
    pub last_error_ms: Option<u64>,
    /// The last failure's message.
    pub last_error: Option<String>,
}

/// The live status of one provider, shared by its sources.
#[derive(Debug, Default)]
pub struct ProviderStatus {
    inner: Mutex<ProviderSnapshot>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl ProviderStatus {
    fn with(&self, f: impl FnOnce(&mut ProviderSnapshot)) {
        f(&mut self.inner.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// A request goes out.
    pub fn request(&self) {
        self.with(|s| s.requests += 1);
    }

    /// A request brought `keys` keys.
    pub fn success(&self, keys: usize) {
        self.with(|s| {
            s.state = ProviderState::Ok;
            s.keys += keys as u64;
            s.last_success_ms = Some(now_ms());
        });
    }

    /// A request failed.
    pub fn failure(&self, message: &str) {
        self.with(|s| {
            s.state = ProviderState::Error;
            s.failures += 1;
            s.last_error_ms = Some(now_ms());
            s.last_error = Some(message.to_owned());
        });
    }

    /// A key period went on with the previous key.
    pub fn stale_use(&self) {
        self.with(|s| s.stale_uses += 1);
    }

    /// A copy.
    #[must_use]
    pub fn snapshot(&self) -> ProviderSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
