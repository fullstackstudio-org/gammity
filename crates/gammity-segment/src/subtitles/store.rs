//! [`SubtitleStore`]: the tracks of an output and the sliding window of its subtitle
//! segments, shared between the output task and the HTTP handlers.

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::srt::{SRT_HISTORY, SrtCue};
use super::{Source, SubtitleSegment, SubtitleTrack, label};
use crate::store::DEFAULT_MARGIN;

/// Most cues kept in the history of one track (a bound besides [`SRT_HISTORY`]).
const MAX_HISTORY_CUES: usize = 20_000;
/// A segment that starts this far (90 kHz) before the end of the previous one starts a new
/// stretch of the history timeline (the output timeline jumped back).
const BACKWARDS_TOLERANCE: u64 = 90_000;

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

/// The rolling cue history behind the SRT downloads: per track the cues of the last
/// [`SRT_HISTORY`] on one continuous timeline (90 kHz).
#[derive(Debug, Default)]
struct History {
    /// Cues per track (index as in `tracks`), oldest first.
    cues: Vec<VecDeque<SrtCue>>,
    /// Where the history starts on its timeline (the start of the first segment).
    origin: u64,
    /// End of the newest segment on the history timeline; `None` while empty.
    end: Option<u64>,
    /// History time = segment `local_start` + `offset`: zero until the output timeline
    /// jumps back or is discontinuous, when it is shifted to continue where the history
    /// ended.
    offset: i64,
}

impl History {
    fn add(&mut self, segment: &SubtitleSegment) {
        let local = i64::try_from(segment.local_start).unwrap_or(i64::MAX);
        let start = match self.end {
            Some(end)
                if segment.discontinuity
                    || u64::try_from(local + self.offset)
                        .is_ok_and(|s| s + BACKWARDS_TOLERANCE < end) =>
            {
                self.offset = i64::try_from(end).unwrap_or(i64::MAX) - local;
                end
            }
            Some(_) => u64::try_from(local + self.offset).unwrap_or(0),
            None => {
                self.origin = segment.local_start;
                segment.local_start
            }
        };
        let end = start + segment.duration_90k;
        for (t, cues) in segment.cues.iter().enumerate() {
            if self.cues.len() <= t {
                self.cues.resize_with(t + 1, VecDeque::new);
            }
            let list = &mut self.cues[t];
            for c in cues.iter().filter(|c| c.end > c.start) {
                let (a, b) = (start + c.start, start + c.end);
                // A cue that spans segments arrives in pieces: join them again.
                match list.back_mut() {
                    Some(last) if last.end == a && last.screen == c.screen => last.end = b,
                    _ => list.push_back(SrtCue {
                        start: a,
                        end: b,
                        screen: c.screen.clone(),
                    }),
                }
            }
        }
        self.end = Some(end);
        let keep_from = end.saturating_sub(SRT_HISTORY);
        self.origin = self.origin.max(keep_from);
        for list in &mut self.cues {
            while list
                .front()
                .is_some_and(|c| c.end <= keep_from || list.len() > MAX_HISTORY_CUES)
            {
                list.pop_front();
            }
        }
    }

    /// The cues of track `track` of the last `window` ticks, with times relative to the
    /// window start (cues that start before it are cut to it).
    fn window(&self, track: usize, window: u64) -> Vec<SrtCue> {
        let (Some(end), Some(list)) = (self.end, self.cues.get(track)) else {
            return Vec::new();
        };
        let from = end.saturating_sub(window).max(self.origin);
        list.iter()
            .filter(|c| c.end > from)
            .map(|c| SrtCue {
                start: c.start.saturating_sub(from),
                end: c.end - from,
                screen: c.screen.clone(),
            })
            .collect()
    }
}

#[derive(Debug, Default)]
struct Inner {
    tracks: Vec<SubtitleTrack>,
    segments: VecDeque<Arc<SubtitleSegment>>,
    discontinuities: u64,
    history: History,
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
        inner.history.add(&segment);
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

    /// The cues of track `track` for the last `minutes` minutes (at most 30, see
    /// [`SRT_HISTORY`]) up to the end of the newest segment, with times in 90 kHz relative
    /// to the start of that window: a self-contained list for an SRT file. The window
    /// never starts before the history does. Empty without history.
    #[must_use]
    pub fn srt_cues(&self, track: usize, minutes: u32) -> Vec<SrtCue> {
        let window = u64::from(minutes.max(1)) * 60 * 90_000;
        self.read().history.window(track, window.min(SRT_HISTORY))
    }

    /// Number of cues in the history of track `track` (for tests).
    #[cfg(test)]
    pub(super) fn history_len(&self, track: usize) -> usize {
        self.read().history.cues.get(track).map_or(0, VecDeque::len)
    }

    /// Drops the segments and the cue history (the media went away); tracks stay.
    pub fn clear(&self) {
        let mut inner = self.write();
        inner.segments.clear();
        inner.history = History::default();
    }
}
