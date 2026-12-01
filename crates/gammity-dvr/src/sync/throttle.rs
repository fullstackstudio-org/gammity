//! The limits of archive replication (AD-53): a bandwidth cap over all mirrors of the process
//! (`settings.dvr.sync_mbps`) and at most [`TRANSFERS_PER_UPSTREAM`] data transfers at a time
//! per upstream.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// Data transfers that may run at the same time against one upstream.
pub const TRANSFERS_PER_UPSTREAM: usize = 2;

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

/// The shared limits; see the module docs. Cheap to share behind an [`Arc`].
#[derive(Debug)]
pub struct Throttle {
    /// Bytes per second; 0 is no cap.
    rate: AtomicU64,
    bucket: Mutex<Bucket>,
    upstreams: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl Throttle {
    /// Limits with a cap of `mbps` megabits per second (`None`: no cap).
    #[must_use]
    pub fn new(mbps: Option<u32>) -> Self {
        let t = Self {
            rate: AtomicU64::new(0),
            bucket: Mutex::new(Bucket {
                tokens: 0.0,
                at: Instant::now(),
            }),
            upstreams: Mutex::new(HashMap::new()),
        };
        t.set_mbps(mbps);
        t
    }

    /// Changes the cap (takes effect with the next transfer).
    pub fn set_mbps(&self, mbps: Option<u32>) {
        let rate = mbps.map_or(0, |m| u64::from(m) * 1_000_000 / 8);
        if self.rate.swap(rate, Ordering::Relaxed) != rate {
            let mut b = self.bucket.lock().unwrap_or_else(PoisonError::into_inner);
            b.tokens = rate as f64;
            b.at = Instant::now();
        }
    }

    /// The cap in bytes per second (0: none).
    #[must_use]
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// A transfer slot against `upstream`; waits while [`TRANSFERS_PER_UPSTREAM`] are taken.
    pub async fn transfer(&self, upstream: &str) -> OwnedSemaphorePermit {
        let sem = {
            let mut map = self
                .upstreams
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(
                map.entry(upstream.to_owned())
                    .or_insert_with(|| Arc::new(Semaphore::new(TRANSFERS_PER_UPSTREAM))),
            )
        };
        loop {
            // The semaphore is never closed; a failed acquire only retries.
            if let Ok(p) = Arc::clone(&sem).acquire_owned().await {
                return p;
            }
        }
    }

    /// Pays for `bytes` about to be transferred: waits as long as the cap demands (a token
    /// bucket with one second of burst).
    pub async fn consume(&self, bytes: u64) {
        let rate = self.rate();
        if rate == 0 || bytes == 0 {
            return;
        }
        let wait = {
            let mut b = self.bucket.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let cap = rate as f64;
            b.tokens = (b.tokens + now.duration_since(b.at).as_secs_f64() * cap).min(cap);
            b.at = now;
            b.tokens -= bytes as f64;
            if b.tokens < 0.0 {
                Duration::from_secs_f64(-b.tokens / cap)
            } else {
                Duration::ZERO
            }
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

impl Default for Throttle {
    fn default() -> Self {
        Self::new(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_cap_paces_the_bytes() {
        // 8 Mbit/s = 1 MB/s; the first second is the burst.
        let t = Throttle::new(Some(8));
        let start = Instant::now();
        for _ in 0..5 {
            t.consume(1_000_000).await;
        }
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(3900) && took <= Duration::from_millis(4100),
            "{took:?}"
        );
        // No cap: no waiting.
        t.set_mbps(None);
        let start = Instant::now();
        t.consume(100_000_000).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn two_transfers_per_upstream() {
        let t = Arc::new(Throttle::default());
        let a = t.transfer("a").await;
        let _b = t.transfer("a").await;
        // Another upstream is not affected.
        let _c = t.transfer("b").await;
        let t2 = Arc::clone(&t);
        let third = tokio::spawn(async move { t2.transfer("a").await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!third.is_finished());
        drop(a);
        let _slot = tokio::time::timeout(Duration::from_secs(2), third)
            .await
            .expect("a slot became free")
            .expect("task");
    }
}
