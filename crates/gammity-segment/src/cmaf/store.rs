//! [`CmafStore`]: the sliding window of remuxed segments, in memory.
//!
//! Like the TS [`SegmentStore`](crate::SegmentStore) it keeps `window + margin` segments:
//! the manifest lists the newest `window`, the older ones stay fetchable for a while. A
//! period (and its init segments) lives as long as one of its segments is kept.

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use bytes::Bytes;

use super::{CmafSegment, Period};
use crate::store::DEFAULT_MARGIN;

/// Settings of a [`CmafStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CmafStoreConfig {
    /// Segments listed in the manifest (at least 1).
    pub window: usize,
    /// Segments kept fetchable after they left the manifest.
    pub margin: usize,
}

impl CmafStoreConfig {
    /// A window of `window` segments with the default margin.
    pub fn new(window: usize) -> Self {
        Self {
            window: window.max(1),
            margin: DEFAULT_MARGIN,
        }
    }

    /// Total number of segments kept.
    pub fn capacity(&self) -> usize {
        self.window.max(1) + self.margin
    }
}

#[derive(Debug, Default)]
struct Inner {
    segments: VecDeque<Arc<CmafSegment>>,
    memory: usize,
}

/// The sliding window of remuxed segments; see the module documentation.
#[derive(Debug)]
pub struct CmafStore {
    cfg: CmafStoreConfig,
    inner: RwLock<Inner>,
}

impl CmafStore {
    /// An empty store.
    pub fn new(cfg: CmafStoreConfig) -> Self {
        Self {
            cfg,
            inner: RwLock::new(Inner::default()),
        }
    }

    /// The settings.
    pub fn config(&self) -> &CmafStoreConfig {
        &self.cfg
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a segment (sequence numbers must increase) and drops the oldest beyond the
    /// capacity.
    pub fn push(&self, segment: CmafSegment) {
        let mut inner = self.write();
        if inner
            .segments
            .back()
            .is_some_and(|last| last.sequence >= segment.sequence)
        {
            return;
        }
        inner.memory += segment.memory();
        inner.segments.push_back(Arc::new(segment));
        while inner.segments.len() > self.cfg.capacity() {
            if let Some(old) = inner.segments.pop_front() {
                inner.memory -= old.memory();
            }
        }
    }

    /// The segment with this sequence number, while it is kept.
    pub fn get(&self, sequence: u64) -> Option<Arc<CmafSegment>> {
        let inner = self.read();
        let first = inner.segments.front()?.sequence;
        // Sequence numbers are consecutive unless segments were skipped; search from the
        // expected position.
        let guess = usize::try_from(sequence.checked_sub(first)?).ok()?;
        if let Some(s) = inner.segments.get(guess)
            && s.sequence == sequence
        {
            return Some(Arc::clone(s));
        }
        inner
            .segments
            .iter()
            .find(|s| s.sequence == sequence)
            .cloned()
    }

    /// The media segment of track `key` with this sequence number.
    pub fn fragment(&self, key: &str, sequence: u64) -> Option<Bytes> {
        self.get(sequence)?.fragment(key).map(|f| f.data.clone())
    }

    /// The init segment of track `key`, while a segment of its period is kept.
    pub fn init(&self, key: &str) -> Option<Bytes> {
        self.period_of(key)
            .and_then(|p| p.track(key).map(|(_, t)| t.init.clone()))
    }

    /// The period that has a track with this key.
    pub fn period_of(&self, key: &str) -> Option<Arc<Period>> {
        let inner = self.read();
        let mut last: Option<&Arc<Period>> = None;
        for s in inner.segments.iter().rev() {
            if last.is_some_and(|p| Arc::ptr_eq(p, &s.period)) {
                continue;
            }
            if s.period.track(key).is_some() {
                return Some(Arc::clone(&s.period));
            }
            last = Some(&s.period);
        }
        None
    }

    /// The newest `window` segments, oldest first: what the manifest lists.
    pub fn playlist_segments(&self) -> Vec<Arc<CmafSegment>> {
        let inner = self.read();
        let skip = inner.segments.len().saturating_sub(self.cfg.window);
        inner.segments.iter().skip(skip).cloned().collect()
    }

    /// Every kept segment, oldest first.
    pub fn segments(&self) -> Vec<Arc<CmafSegment>> {
        self.read().segments.iter().cloned().collect()
    }

    /// The newest segment.
    pub fn latest(&self) -> Option<Arc<CmafSegment>> {
        self.read().segments.back().cloned()
    }

    /// Number of kept segments.
    pub fn len(&self) -> usize {
        self.read().segments.len()
    }

    /// True when no segment is kept.
    pub fn is_empty(&self) -> bool {
        self.read().segments.is_empty()
    }

    /// Approximate memory held by the kept segments (init segments not included).
    pub fn memory(&self) -> usize {
        self.read().memory
    }

    /// Drops every segment (the program became unsupported).
    pub fn clear(&self) {
        let mut inner = self.write();
        inner.segments.clear();
        inner.memory = 0;
    }
}
