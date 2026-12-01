//! The keys of a key provider for the archive (AD-68): exact keys of past key periods.
//!
//! A live output asks its [`ProviderSource`](super::source::ProviderSource) for the current
//! key period and the source prefetches ahead of it, handing out the previous key for a short
//! while when the provider is late. Catch-up asks for any period of the recording, and must
//! get exactly that period's key or nothing. [`ArchiveSource`] is a source of its own with the
//! same fetcher (same provider, content id and key ids):
//!
//! - a period's key is fetched on demand, once (concurrent asks wait for the same fetch), at
//!   most [`MAX_FETCHES`] fetches at a time, and kept in a cache of [`MAX_KEYS`] periods (least
//!   recently used out first);
//! - while a fetch runs the answer is a pending [`KeyMissing`] (the HTTP side answers 503 with
//!   `Retry-After`);
//! - when the provider cannot give the period's key the answer is a failed [`KeyMissing`] for
//!   [`FAILED_FOR`] (a retryable failure for [`RETRY_AFTER`]); never another period's key;
//! - the live source is never touched: its wanted period and prefetch stay where live put them.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use gammity_segment::cmaf::encrypt::{DrmSystem, KeyMissing, KeySource, PeriodKey, Scheme};
use tokio::sync::Semaphore;

use super::source::{KeyFetcher, KeyRequest, derive_kid};

/// Key periods kept in memory.
pub const MAX_KEYS: usize = 1024;
/// Fetches running at once per source.
pub const MAX_FETCHES: usize = 4;
/// How long a period the provider refused stays refused.
pub const FAILED_FOR: Duration = Duration::from_secs(60);
/// How long a period whose fetch failed in a retryable way waits before the next attempt.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

/// What an [`ArchiveSource`] fetches.
#[derive(Debug, Clone)]
pub struct ArchiveSourceConfig {
    /// The provider id (key id derivation, logs).
    pub provider: String,
    /// The content id.
    pub content_id: String,
    /// Seconds per key period; 0: one key.
    pub rotate_s: u32,
    /// The scheme.
    pub scheme: Scheme,
    /// The systems to ask signalling data for.
    pub systems: Vec<DrmSystem>,
}

#[derive(Debug, Default)]
struct State {
    keys: HashMap<u64, (Arc<PeriodKey>, u64)>,
    tick: u64,
    pending: HashSet<u64>,
    /// Refused periods: when, why, and whether a retry may help.
    failed: HashMap<u64, (Instant, String, bool)>,
}

/// Exact keys of any key period; see the module documentation.
pub struct ArchiveSource {
    cfg: ArchiveSourceConfig,
    fetcher: Arc<dyn KeyFetcher>,
    state: Mutex<State>,
    permits: Arc<Semaphore>,
    /// Itself, for the fetch tasks.
    me: Weak<Self>,
}

impl fmt::Debug for ArchiveSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArchiveSource")
            .field("provider", &self.cfg.provider)
            .field("content_id", &self.cfg.content_id)
            .finish_non_exhaustive()
    }
}

impl ArchiveSource {
    /// A source with `fetcher`.
    #[must_use]
    pub fn new(cfg: ArchiveSourceConfig, fetcher: Arc<dyn KeyFetcher>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            cfg,
            fetcher,
            state: Mutex::default(),
            permits: Arc::new(Semaphore::new(MAX_FETCHES)),
            me: me.clone(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn request(&self, period: u64) -> KeyRequest {
        KeyRequest {
            content_id: self.cfg.content_id.clone(),
            periods: vec![(
                period,
                derive_kid(
                    &self.cfg.provider,
                    &self.cfg.content_id,
                    self.cfg.scheme,
                    self.cfg.rotate_s,
                    period,
                ),
            )],
            rotating: self.cfg.rotate_s > 0,
            scheme: self.cfg.scheme,
            systems: self.cfg.systems.clone(),
        }
    }

    async fn fetch(self: Arc<Self>, period: u64) {
        let _permit = Arc::clone(&self.permits).acquire_owned().await;
        let answer = self.fetcher.fetch(&self.request(period)).await;
        let mut s = self.lock();
        s.pending.remove(&period);
        match answer.map(|keys| keys.into_iter().find(|(p, _)| *p == period)) {
            Ok(Some((_, key))) => {
                s.tick += 1;
                let tick = s.tick;
                s.keys.insert(period, (Arc::new(key), tick));
                s.failed.remove(&period);
                while s.keys.len() > MAX_KEYS {
                    let Some(oldest) = s.keys.iter().min_by_key(|(_, (_, t))| *t).map(|(p, _)| *p)
                    else {
                        break;
                    };
                    s.keys.remove(&oldest);
                }
            }
            Ok(None) => {
                s.failed.insert(
                    period,
                    (
                        Instant::now(),
                        format!("the key provider has no key for key period {period}"),
                        false,
                    ),
                );
            }
            Err(e) => {
                tracing::warn!(provider = %self.cfg.provider, period, error = %e.message, "DRM: the key of a recorded key period could not be fetched");
                s.failed
                    .insert(period, (Instant::now(), e.message.clone(), e.retryable));
            }
        }
        if s.failed.len() > MAX_KEYS {
            s.failed.retain(|_, (at, _, _)| at.elapsed() < FAILED_FOR);
        }
    }
}

impl KeySource for ArchiveSource {
    fn key(&self, period: u64) -> Result<Arc<PeriodKey>, KeyMissing> {
        let mut s = self.lock();
        s.tick += 1;
        let tick = s.tick;
        if let Some((key, t)) = s.keys.get_mut(&period) {
            *t = tick;
            return Ok(Arc::clone(key));
        }
        if let Some((at, reason, retryable)) = s.failed.get(&period) {
            let wait = if *retryable { RETRY_AFTER } else { FAILED_FOR };
            if at.elapsed() < wait {
                return Err(KeyMissing {
                    reason: format!(
                        "DRM key provider {:?}, key period {period}: {reason}",
                        self.cfg.provider
                    ),
                    pending: *retryable,
                });
            }
        }
        if s.pending.insert(period) {
            let Ok(rt) = tokio::runtime::Handle::try_current() else {
                s.pending.remove(&period);
                return Err(KeyMissing::failed(
                    "DRM key providers need the async runtime",
                ));
            };
            drop(s);
            // The task holds the source for one fetch.
            match self.me.upgrade() {
                Some(this) => {
                    rt.spawn(this.fetch(period));
                }
                None => {
                    self.lock().pending.remove(&period);
                    return Err(KeyMissing::failed("the archive key source is gone"));
                }
            }
        }
        Err(KeyMissing {
            reason: format!(
                "waiting for the key of key period {period} from DRM key provider {:?}",
                self.cfg.provider
            ),
            pending: true,
        })
    }
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
