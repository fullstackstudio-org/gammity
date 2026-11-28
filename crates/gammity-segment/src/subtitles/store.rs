//! [`SubtitleStore`]: the tracks of an output and the sliding window of its subtitle
//! segments, shared between the output task and the HTTP handlers.

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::{Source, SubtitleSegment, SubtitleTrack, label};
use crate::store::DEFAULT_MARGIN;

/// Settings of a [`SubtitleStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleStoreConfig {
    /// Segments listed in playlists and manifests (at least 1).
    pub window: usize,
    /// Segments kept fetchable after they left the listing.
    pub margin: usize,
}

impl SubtitleStoreConfig {
    /// A window of `window` segments with the default margin.
    #[must_use]
    pub fn new(window: usize) -> Self {
        Self {
            window: window.max(1),
            margin: DEFAULT_MARGIN,
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    tracks: Vec<SubtitleTrack>,
    segments: VecDeque<Arc<SubtitleSegment>>,
    discontinuities: u64,
}

/// The subtitle tracks and segments of one output.
#[derive(Debug)]
pub struct SubtitleStore {
    cfg: SubtitleStoreConfig,
    inner: RwLock<Inner>,
}

impl SubtitleStore {
    /// An empty store.
    #[must_use]
    pub fn new(cfg: SubtitleStoreConfig) -> Self {
        Self {
            cfg,
            inner: RwLock::default(),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tracks, in the order they were added. A track stays for the output's lifetime
    /// (when its source disappears its segments are empty), so names never change meaning.
    #[must_use]
    pub fn tracks(&self) -> Vec<SubtitleTrack> {
        self.read().tracks.clone()
    }

    /// The index of the track with this logical name (`sub0`).
    #[must_use]
    pub fn track_index(&self, name: &str) -> Option<usize> {
        self.read().tracks.iter().position(|t| t.name == name)
    }

    /// Adds the tracks not yet known (by source).
    pub fn add_tracks(&self, wanted: &[(Source, Option<String>, bool)]) {
        if wanted.is_empty() {
            return;
        }
        let mut inner = self.write();
        for (source, language, hearing_impaired) in wanted {
            if inner.tracks.iter().any(|t| t.source == *source) {
                continue;
            }
            let label = label(
                source,
                language.as_deref(),
                *hearing_impaired,
                &inner.tracks,
            );
            let name = format!("sub{}", inner.tracks.len());
            inner.tracks.push(SubtitleTrack {
                name,
                source: *source,
                language: language.clone(),
                label,
                hearing_impaired: *hearing_impaired,
            });
        }
    }

    /// Adds a segment and drops the oldest beyond the capacity.
    pub fn push(&self, mut segment: SubtitleSegment) {
        let mut inner = self.write();
        if inner
            .segments
            .back()
            .is_some_and(|b| b.sequence >= segment.sequence)
        {
            return;
        }
        inner.discontinuities += u64::from(segment.discontinuity);
        segment.discontinuities = inner.discontinuities;
        inner.segments.push_back(Arc::new(segment));
        while inner.segments.len() > self.cfg.window + self.cfg.margin {
            inner.segments.pop_front();
        }
    }

    /// The segment with this sequence number.
    #[must_use]
    pub fn get(&self, sequence: u64) -> Option<Arc<SubtitleSegment>> {
        let inner = self.read();
        let first = inner.segments.front()?.sequence;
        let i = usize::try_from(sequence.checked_sub(first)?).ok()?;
        inner
            .segments
            .get(i)
            .filter(|s| s.sequence == sequence)
            .cloned()
            .or_else(|| {
                inner
                    .segments
                    .iter()
                    .find(|s| s.sequence == sequence)
                    .cloned()
            })
    }

    /// The newest `window` segments, oldest first.
    #[must_use]
    pub fn playlist_segments(&self) -> Vec<Arc<SubtitleSegment>> {
        let inner = self.read();
        let skip = inner.segments.len().saturating_sub(self.cfg.window);
        inner.segments.iter().skip(skip).cloned().collect()
    }

    /// Every kept segment, oldest first.
    #[must_use]
    pub fn segments(&self) -> Vec<Arc<SubtitleSegment>> {
        self.read().segments.iter().cloned().collect()
    }

    /// Drops the segments (the media went away); tracks stay.
    pub fn clear(&self) {
        self.write().segments.clear();
    }
}
