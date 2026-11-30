//! Subscribers (Xtream "lines", AD-30/AD-31): the store, the numeric Xtream ids and the
//! connection limiter.
//!
//! - [`SubscriberStore`]: every subscriber in memory, durable through `snapshot.json` plus
//!   `log.jsonl` in `<data_dir>/subscribers/` ([`log`] has the format);
//! - [`XtreamIds`]: `xtream-ids.json`, stream ids and category names to numbers;
//! - [`ConnectionLimiter`]: distinct client sessions per subscriber.
//!
//! The config only switches the feature on (`subscribers.enabled`); [`SubscriberSlot`] holds
//! the open store while it is on.

pub mod ids;
pub mod limiter;
pub mod log;
pub mod model;
pub mod store;

use std::{path::Path, sync::Arc};

use arc_swap::ArcSwapOption;

pub use ids::XtreamIds;
pub use limiter::{Admission, ConnectionLimiter, RESERVATION_TTL};
pub use log::{OpenError, store_dir};
pub use model::{NewSubscriber, Subscriber, SubscriberPatch, SubscriberState};
pub use store::{
    ListPage, ListQuery, Op, SortKey, StateCounts, StoreError, StoreOptions, SubscriberChange,
    SubscriberStore,
};

/// The open store while `subscribers.enabled` is on; shared by the engine (which opens and
/// closes it) and the parts of the API that read it.
#[derive(Debug, Clone, Default)]
pub struct SubscriberSlot(Arc<ArcSwapOption<SubscriberStore>>);

impl SubscriberSlot {
    /// An empty slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The open store, if any.
    #[must_use]
    pub fn get(&self) -> Option<Arc<SubscriberStore>> {
        self.0.load_full()
    }

    /// Puts `store` in (or empties the slot); returns the previous store.
    pub fn set(&self, store: Option<SubscriberStore>) -> Option<Arc<SubscriberStore>> {
        self.0.swap(store.map(Arc::new))
    }

    /// Whether the slot holds a store in `dir`.
    #[must_use]
    pub fn is_open_in(&self, dir: &Path) -> bool {
        self.0.load().as_ref().is_some_and(|s| s.dir() == dir)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
    };

    static N: AtomicU32 = AtomicU32::new(0);

    /// A fresh empty directory.
    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gammity-subscribers-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod store_tests;
