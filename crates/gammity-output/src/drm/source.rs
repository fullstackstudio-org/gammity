//! The keys of a key provider for one content id, fetched ahead and cached in memory
//! (AD-67): a [`KeySource`] for the packager.
//!
//! - A background task fetches the key of the current key period and, with rotation, the
//!   next ones ahead, so the packager never waits on the network.
//! - [`KeySource::key`] answers from memory. A period without a fetched key gets the newest
//!   key the provider gave, but only while that answer is at most `max_stale_s` old; after
//!   that it is an error and the packager publishes nothing (fail closed). An answer is
//!   remembered per period, so every output of the source uses the same key for a period.
//! - Failures and recoveries go into the provider status and the log (never a key).
//! - The task stops when the last encryptor that uses the source is gone.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use gammity_segment::cmaf::encrypt::{DrmSystem, KeyMissing, KeySource, PeriodKey, Scheme};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use super::http::FetchError;
use super::status::ProviderStatus;

/// What a key provider is asked for: the keys of `periods` of one content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRequest {
    /// The content id (the provider's template with the stream and output filled in).
    pub content_id: String,
    /// The key periods, ascending, each with the key id gammity derived for it (providers
    /// that make their own key ids ignore it).
    pub periods: Vec<(u64, [u8; 16])>,
    /// Whether the output rotates keys (the request names key periods).
    pub rotating: bool,
    /// The protection scheme.
    pub scheme: Scheme,
    /// The DRM systems whose signalling data is wanted.
    pub systems: Vec<DrmSystem>,
}

/// A key provider that answers over the network (or derives keys locally).
#[async_trait::async_trait]
pub trait KeyFetcher: Send + Sync + fmt::Debug {
    /// The keys of every period of `req`, in any order.
    ///
    /// # Errors
    ///
    /// The provider failed or answered something unusable.
    async fn fetch(&self, req: &KeyRequest) -> Result<Vec<(u64, PeriodKey)>, FetchError>;
}

/// The key id of `period` of `content_id` at provider `provider` for an output with
/// `scheme` and `rotate_s`: the first 16 bytes of
/// `SHA-256("gammity-drm-kid\0" provider "\0" content_id "\0" scheme "\0" rotate_s_be period_be)`.
/// Deterministic, so a restart, another output with the same settings or another node asks
/// for the same key ids; a `cenc` and a `cbcs` output (or two rotation lengths) of one content
/// never share a key id (and so never a key).
#[must_use]
pub fn derive_kid(
    provider: &str,
    content_id: &str,
    scheme: Scheme,
    rotate_s: u32,
    period: u64,
) -> [u8; 16] {
    let mut h = Sha256::new();
    h.update(b"gammity-drm-kid\0");
    h.update(provider.as_bytes());
    h.update([0]);
    h.update(content_id.as_bytes());
    h.update([0]);
    h.update(scheme.as_str().as_bytes());
    h.update([0]);
    h.update(rotate_s.to_be_bytes());
    h.update(period.to_be_bytes());
    let d = h.finalize();
    let mut kid = [0u8; 16];
    kid.copy_from_slice(&d[..16]);
    kid
}

/// The key period of now (AD-67: keys of a key provider follow the wall clock): UTC seconds
/// divided by `rotate_s`, or 0 without rotation.
#[must_use]
pub fn wall_period(rotate_s: u32) -> u64 {
    if rotate_s == 0 {
        return 0;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        / u64::from(rotate_s)
}

/// The settings of a source.
#[derive(Debug, Clone)]
pub struct SourceConfig {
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
    /// The stale limit.
    pub max_stale: Duration,
    /// Key periods fetched ahead of the current one (with rotation).
    pub ahead: u64,
    /// Longest pause between attempts while the provider fails.
    pub max_backoff: Duration,
}

#[derive(Debug, Default)]
struct State {
    /// The keys per period (fetched, or a stale stand-in once handed out).
    keys: BTreeMap<u64, Arc<PeriodKey>>,
    /// The newest fetched key and when the provider gave it.
    newest: Option<(u64, Arc<PeriodKey>, Instant)>,
    /// The period the packager asked for last.
    wanted: Option<u64>,
    /// The last failure.
    last_error: Option<String>,
}

/// The keys of one provider for one content id; see the module documentation.
pub struct ProviderSource {
    cfg: SourceConfig,
    fetcher: Arc<dyn KeyFetcher>,
    status: Arc<ProviderStatus>,
    state: Mutex<State>,
    wake: Arc<Notify>,
}

impl fmt::Debug for ProviderSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderSource")
            .field("provider", &self.cfg.provider)
            .field("content_id", &self.cfg.content_id)
            .field("rotate_s", &self.cfg.rotate_s)
            .finish_non_exhaustive()
    }
}

/// Most periods a source remembers.
const MAX_KEYS: usize = 256;

impl ProviderSource {
    /// A source; [`Self::start`] runs its fetch task.
    #[must_use]
    pub fn new(
        cfg: SourceConfig,
        fetcher: Arc<dyn KeyFetcher>,
        status: Arc<ProviderStatus>,
    ) -> Arc<Self> {
        let first = wall_period(cfg.rotate_s);
        Arc::new(Self {
            cfg,
            fetcher,
            status,
            state: Mutex::new(State {
                wanted: Some(first),
                ..State::default()
            }),
            wake: Arc::new(Notify::new()),
        })
    }

    /// Starts the fetch task on the current tokio runtime.
    ///
    /// # Errors
    ///
    /// There is no runtime.
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| "DRM key providers need the async runtime".to_owned())?;
        let weak = Arc::downgrade(self);
        handle.spawn(run(weak));
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The periods that should be in memory now and are not.
    fn missing(&self) -> Vec<u64> {
        let s = self.lock();
        let Some(wanted) = s.wanted else {
            return Vec::new();
        };
        let range = if self.cfg.rotate_s > 0 {
            wanted..=wanted.saturating_add(self.cfg.ahead)
        } else {
            0..=0
        };
        range.filter(|p| !s.keys.contains_key(p)).collect()
    }

    /// One fetch of `periods`.
    async fn fetch(&self, periods: &[u64]) -> Result<(), FetchError> {
        let req = KeyRequest {
            content_id: self.cfg.content_id.clone(),
            periods: periods
                .iter()
                .map(|&p| {
                    (
                        p,
                        derive_kid(
                            &self.cfg.provider,
                            &self.cfg.content_id,
                            self.cfg.scheme,
                            self.cfg.rotate_s,
                            p,
                        ),
                    )
                })
                .collect(),
            rotating: self.cfg.rotate_s > 0,
            scheme: self.cfg.scheme,
            systems: self.cfg.systems.clone(),
        };
        self.status.request();
        let keys = self.fetcher.fetch(&req).await?;
        let now = Instant::now();
        let mut s = self.lock();
        for (period, key) in keys {
            if !periods.contains(&period) {
                continue;
            }
            let key = Arc::new(key);
            if s.newest.as_ref().is_none_or(|(p, _, _)| period >= *p) {
                s.newest = Some((period, Arc::clone(&key), now));
            }
            s.keys.entry(period).or_insert(key);
        }
        // Every requested period must be answered.
        if let Some(p) = periods.iter().find(|p| !s.keys.contains_key(p)) {
            return Err(FetchError::fatal(format!(
                "the key provider answered without the key of key period {p}"
            )));
        }
        // The provider answered: the newest key is fresh again.
        if let Some(newest) = s.newest.as_mut() {
            newest.2 = now;
        }
        while s.keys.len() > MAX_KEYS {
            let Some(&oldest) = s.keys.keys().next() else {
                break;
            };
            s.keys.remove(&oldest);
        }
        let recovered = s.last_error.take().is_some();
        drop(s);
        self.status.success(periods.len());
        if recovered {
            tracing::info!(
                provider = %self.cfg.provider,
                content = %self.cfg.content_id,
                "DRM key provider answers again"
            );
        }
        Ok(())
    }

    fn failed(&self, e: &FetchError) {
        let mut s = self.lock();
        let first = s.last_error.as_deref() != Some(e.message.as_str());
        s.last_error = Some(e.message.clone());
        drop(s);
        self.status.failure(&e.message);
        if first {
            tracing::warn!(
                provider = %self.cfg.provider,
                content = %self.cfg.content_id,
                error = %e.message,
                "DRM key provider failed"
            );
        }
    }
}

impl KeySource for ProviderSource {
    fn key(&self, period: u64) -> Result<Arc<PeriodKey>, KeyMissing> {
        let mut s = self.lock();
        if s.wanted.is_none_or(|w| period > w) || !s.keys.contains_key(&period) {
            s.wanted = Some(period);
            self.wake.notify_one();
        }
        if let Some(k) = s.keys.get(&period) {
            return Ok(Arc::clone(k));
        }
        // A stand-in: the newest key, while the provider's last answer is recent enough.
        if let Some((_, key, at)) = &s.newest
            && at.elapsed() <= self.cfg.max_stale
        {
            let key = Arc::clone(key);
            s.keys.insert(period, Arc::clone(&key));
            drop(s);
            self.status.stale_use();
            tracing::warn!(
                provider = %self.cfg.provider,
                content = %self.cfg.content_id,
                period,
                "DRM: no key for the new key period yet; the previous key goes on (within max_stale_s)"
            );
            return Ok(key);
        }
        let pending = s.last_error.is_none();
        let reason = match (&s.last_error, &s.newest) {
            (Some(e), Some(_)) => format!(
                "DRM key provider {:?} gave no key for {} s (max_stale_s): {e}",
                self.cfg.provider,
                self.cfg.max_stale.as_secs()
            ),
            (Some(e), None) => format!("DRM key provider {:?}: {e}", self.cfg.provider),
            (None, _) => format!(
                "waiting for the key of key period {period} from DRM key provider {:?}",
                self.cfg.provider
            ),
        };
        Err(KeyMissing { reason, pending })
    }
}

/// The fetch task: keeps the wanted periods in memory, with a growing pause after failures.
async fn run(weak: Weak<ProviderSource>) {
    let mut failures = 0u32;
    loop {
        let Some(src) = weak.upgrade() else {
            return;
        };
        let missing = src.missing();
        let pause = if missing.is_empty() {
            failures = 0;
            Duration::from_secs(5)
        } else {
            match src.fetch(&missing).await {
                Ok(()) => {
                    failures = 0;
                    Duration::ZERO
                }
                Err(e) => {
                    src.failed(&e);
                    failures = failures.saturating_add(1);
                    let base = if e.auth {
                        Duration::from_secs(30)
                    } else {
                        Duration::from_millis(500)
                    };
                    base.saturating_mul(1 << failures.min(6))
                        .min(src.cfg.max_backoff)
                }
            }
        };
        if pause.is_zero() {
            drop(src);
            continue;
        }
        // Wait for the pause or a new wanted period, without keeping the source alive.
        let wake = Arc::clone(&src.wake);
        drop(src);
        let _ = tokio::time::timeout(pause, wake.notified()).await;
    }
}
