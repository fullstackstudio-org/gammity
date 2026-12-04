//! [`CmafStore`]: the sliding window of remuxed segments, in memory.
//!
//! Like the TS [`SegmentStore`](crate::SegmentStore) it keeps `window + margin` segments:
//! the manifest lists the newest `window`, the older ones stay fetchable for a while. A
//! period (and its init segments) lives as long as one of its segments is kept.
//!
//! A store made with [`CmafStore::encrypted`] (HLS with AES-128, AD-25) encrypts the media
//! segment of every track once, when it is pushed, and keeps only the ciphertext; the init
//! segments stay clear.
//!
//! Low-latency HLS (AD-28): the output task also pushes the packaged parts of the segment in
//! progress ([`CmafStore::push_part`]): one CMAF chunk per track. The store keeps the chunks
//! of that open segment and of the newest [`PART_SEGMENTS`] complete segments. Once a
//! segment is complete its media segments are exactly the concatenation of its chunks, and
//! the kept chunks become slices of them, so only the open segment's chunks take memory of
//! their own. A generation counter ([`CmafStore::subscribe`]) moves on with every part,
//! segment and clear, as in the TS store; requests that wait for a part wait on it. An
//! encrypting store ignores parts (low latency and encryption do not go together, AD-25).
//!
//! Every segment pushed gets a program time (the wall-clock time of its start, for
//! `EXT-X-PROGRAM-DATE-TIME`), dated like the TS store dates its segments: from the moment
//! its first part (or the segment) arrived, following on from the previous segment of the
//! same period exactly, but never later than the arrival says.

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tokio::sync::watch;

use super::{CmafPart, CmafSegment, Period};
use crate::crypto::SegmentCipher;
use crate::cutter::PTS_HZ;
use crate::store::{DEFAULT_MARGIN, LiveEdge, PART_SEGMENTS, program_time};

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

/// A CMAF chunk in the store (LL-HLS): part `index` of track `{key}` of segment `sequence`,
/// served as `{key}/{sequence}.{index}.m4s`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmafChunk {
    /// Sequence number of the segment.
    pub sequence: u64,
    /// Index of the part among the track's parts of the segment.
    pub index: u32,
    /// The bytes (the first part of a segment starts with `styp`).
    pub data: Bytes,
    /// `tfdt` in timescale units.
    pub base_time: u64,
    /// Duration in timescale units.
    pub duration: u64,
    /// The part starts with a sync sample.
    pub independent: bool,
}

/// The chunks of one segment, per track of its period.
#[derive(Debug, Clone)]
pub struct CmafSegmentParts {
    /// Sequence number of the segment.
    pub sequence: u64,
    /// Its period.
    pub period: Arc<Period>,
    /// The chunks so far (complete segment: all of them), per track of the period.
    pub tracks: Vec<Vec<Arc<CmafChunk>>>,
    /// Wall-clock time of the start of the segment (the anchor track's start).
    pub program_time: SystemTime,
    /// Start of the segment on the 90 kHz timeline (the anchor track's).
    pub start_90k: u64,
    /// The key period of the common encryption of the segment (AD-67), if it encrypts.
    pub drm_period: Option<u64>,
}

impl CmafSegmentParts {
    /// The chunks of the track with this logical name, if the period has it.
    pub fn track(&self, name: &str) -> Option<&[Arc<CmafChunk>]> {
        let (i, _) = self.period.track_named(name)?;
        self.tracks.get(i).map(Vec::as_slice)
    }

    fn len(&self) -> usize {
        self.tracks.iter().flatten().map(|c| c.data.len()).sum()
    }

    /// Bookkeeping of the chunks (their data belong to the segment once it is complete).
    fn bookkeeping(&self) -> usize {
        self.tracks
            .iter()
            .map(|t| t.capacity() * std::mem::size_of::<Arc<CmafChunk>>())
            .sum::<usize>()
            + self.tracks.iter().flatten().count() * std::mem::size_of::<CmafChunk>()
    }
}

/// What a low-latency media playlist of one track lists, taken at one moment.
#[derive(Debug, Clone)]
pub struct CmafPartWindow {
    /// The newest `window` segments, oldest first.
    pub segments: Vec<Arc<CmafSegment>>,
    /// The program time of each of them.
    pub program_times: Vec<SystemTime>,
    /// The chunks of the newest complete segments of the window that have them, oldest first.
    pub complete: Vec<CmafSegmentParts>,
    /// The segment in progress, once its first part is in.
    pub open: Option<CmafSegmentParts>,
    /// Sequence number of the segment in progress.
    pub open_sequence: u64,
}

impl CmafPartWindow {
    /// The chunks of complete segment `sequence`, if kept.
    pub fn parts_of(&self, sequence: u64) -> Option<&CmafSegmentParts> {
        self.complete.iter().find(|p| p.sequence == sequence)
    }
}

#[derive(Debug, Default)]
struct Inner {
    segments: VecDeque<Arc<CmafSegment>>,
    /// The program time of every kept segment, in the same order.
    times: VecDeque<SystemTime>,
    memory: usize,
    /// The chunks of the segment in progress.
    open: Option<CmafSegmentParts>,
    /// Parts of the open segment so far (the next part's index).
    open_parts: u32,
    /// The segment numbered so got its parts out of order: none are offered for it.
    broken: Option<u64>,
    /// The chunks of the newest complete segments, oldest first.
    complete: VecDeque<CmafSegmentParts>,
    /// Sequence number of the next segment, once one was pushed.
    next_sequence: Option<u64>,
    /// The program time the next segment gets ([`CmafStore::set_program_time`]).
    pinned_time: Option<SystemTime>,
}

impl Inner {
    /// The end of the newest segment, when the segment numbered `sequence` follows on from
    /// it in the same period.
    fn follows(&self, sequence: u64, period: &Arc<Period>) -> Option<SystemTime> {
        let prev = self.segments.back()?;
        let time = self.times.back()?;
        (prev.sequence + 1 == sequence && Arc::ptr_eq(&prev.period, period))
            .then(|| *time + Duration::from_micros(prev.duration_90k * 1_000_000 / PTS_HZ))
    }

    fn parts_memory(&self) -> usize {
        self.complete
            .iter()
            .map(CmafSegmentParts::bookkeeping)
            .sum::<usize>()
            + self.open.as_ref().map_or(0, |o| o.bookkeeping() + o.len())
    }

    fn open_sequence(&self) -> u64 {
        self.open
            .as_ref()
            .map(|o| o.sequence)
            .or(self.next_sequence)
            .unwrap_or(0)
    }
}

/// The sliding window of remuxed segments; see the module documentation.
#[derive(Debug)]
pub struct CmafStore {
    cfg: CmafStoreConfig,
    inner: RwLock<Inner>,
    cipher: Option<Arc<SegmentCipher>>,
    /// Why the last segment could not be encrypted (no key from the external key server).
    key_problem: std::sync::Mutex<Option<super::encrypt::KeyMissing>>,
    /// Moves on with every part and segment pushed and every clear.
    generation: watch::Sender<u64>,
}

impl CmafStore {
    /// An empty store.
    pub fn new(cfg: CmafStoreConfig) -> Self {
        Self {
            cfg,
            inner: RwLock::new(Inner::default()),
            cipher: None,
            key_problem: std::sync::Mutex::new(None),
            generation: watch::Sender::new(0),
        }
    }

    /// An empty store that encrypts the media segments pushed with `cipher` (AES-128-CBC,
    /// the IV is the sequence number) and keeps only the ciphertext.
    pub fn encrypted(cfg: CmafStoreConfig, cipher: Arc<SegmentCipher>) -> Self {
        Self {
            cipher: Some(cipher),
            ..Self::new(cfg)
        }
    }

    /// The cipher of an encrypting store.
    pub fn cipher(&self) -> Option<&Arc<SegmentCipher>> {
        self.cipher.as_ref()
    }

    /// Why the last pushed segment was dropped for want of a key (external key server), or
    /// `None` when it was stored.
    pub fn key_problem(&self) -> Option<super::encrypt::KeyMissing> {
        self.key_problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_key_problem(&self, problem: Option<super::encrypt::KeyMissing>) {
        *self
            .key_problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = problem;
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

    fn bump(&self) {
        self.generation.send_modify(|g| *g += 1);
    }

    /// Sets the program time of the next segment (the one whose parts are about to be
    /// pushed), instead of the one the store would derive: the members of an ABR ladder date
    /// equal segments alike (AD-36).
    pub fn set_program_time(&self, time: SystemTime) {
        self.write().pinned_time = Some(time);
    }

    /// Adds a segment (sequence numbers must increase) and drops the oldest beyond the
    /// capacity.
    pub fn push(&self, segment: CmafSegment) {
        self.push_at(segment, SystemTime::now());
    }

    /// [`Self::push`] for a segment that finished at `now` (its program time, unless its
    /// first part dated it already). The parts collected for it become the parts of a
    /// complete segment when they add up to its media segments.
    pub fn push_at(&self, mut segment: CmafSegment, now: SystemTime) {
        if let Some(cipher) = &self.cipher {
            if self.stale(segment.sequence) {
                return;
            }
            // Encrypted outside the lock: readers are not blocked meanwhile.
            let start = segment.availability_start
                + Duration::from_micros(segment.start_90k.saturating_mul(1_000_000) / PTS_HZ);
            let start_s = start.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let period = cipher.period_at(start_s);
            // No key (external key server): dropped, the window cleared (fail closed).
            if let Err(missing) = cipher.prepare(period) {
                self.set_key_problem(Some(missing));
                self.clear();
                return;
            }
            self.set_key_problem(None);
            for f in &mut segment.fragments {
                let Some(data) =
                    cipher.encrypt(period, segment.sequence, std::slice::from_ref(&f.data))
                else {
                    self.clear();
                    return;
                };
                f.data = data;
            }
            segment.key_period = Some(period);
            segment.key_uri = cipher.key_uri(period).map(Arc::from);
        }
        let mut inner = self.write();
        if inner
            .segments
            .back()
            .is_some_and(|last| last.sequence >= segment.sequence)
        {
            return;
        }
        let open = inner
            .open
            .take()
            .filter(|o| o.sequence == segment.sequence && Arc::ptr_eq(&o.period, &segment.period));
        inner.open_parts = 0;
        let pinned = inner.pinned_time.take();
        let time = match &open {
            Some(o) => o.program_time,
            None => pinned.unwrap_or_else(|| {
                program_time(
                    now,
                    segment.duration_90k,
                    inner.follows(segment.sequence, &segment.period),
                )
            }),
        };
        if let Some(parts) = open.and_then(|o| complete_parts(o, &segment)) {
            inner.complete.push_back(parts);
            while inner.complete.len() > PART_SEGMENTS {
                inner.complete.pop_front();
            }
        }
        inner.next_sequence = Some(segment.sequence + 1);
        inner.memory += segment.memory();
        inner.segments.push_back(Arc::new(segment));
        inner.times.push_back(time);
        while inner.segments.len() > self.cfg.capacity() {
            if let Some(old) = inner.segments.pop_front() {
                inner.memory -= old.memory();
            }
            inner.times.pop_front();
        }
        drop(inner);
        self.bump();
    }

    /// Adds a packaged part of the segment in progress (LL-HLS, AD-28), in order: the first
    /// part of a segment opens it, the segment itself ([`Self::push`]) closes it. Returns
    /// whether the part is kept: an encrypting store keeps no parts, and a part that does
    /// not follow on from the previous one leaves its segment without parts.
    pub fn push_part(&self, part: CmafPart) -> bool {
        self.push_part_at(part, SystemTime::now())
    }

    /// [`Self::push_part`] for a part that closed at `now` (the program time of a segment
    /// comes from its first part).
    pub fn push_part_at(&self, part: CmafPart, now: SystemTime) -> bool {
        if self.cipher.is_some() {
            return false;
        }
        let mut inner = self.write();
        if part.index == 0 {
            let follows = inner.follows(part.sequence, &part.period);
            inner.open = Some(CmafSegmentParts {
                sequence: part.sequence,
                period: Arc::clone(&part.period),
                tracks: vec![Vec::new(); part.period.tracks.len()],
                program_time: inner
                    .pinned_time
                    .unwrap_or_else(|| program_time(now, part.duration_90k, follows)),
                start_90k: part.segment_start_90k,
                drm_period: part.drm_period,
            });
            inner.open_parts = 0;
            inner.broken = None;
        }
        let expected = inner.open_parts;
        let fits = inner.broken != Some(part.sequence)
            && inner.open.as_ref().is_some_and(|o| {
                o.sequence == part.sequence
                    && Arc::ptr_eq(&o.period, &part.period)
                    && part.index == expected
                    && o.tracks.len() == part.chunks.len()
                    && o.tracks
                        .iter()
                        .zip(&part.chunks)
                        .all(|(list, c)| c.as_ref().is_none_or(|c| c.index as usize == list.len()))
            });
        if !fits {
            inner.open = None;
            inner.broken = Some(part.sequence);
            return false;
        }
        if let Some(open) = &mut inner.open {
            for (list, chunk) in open.tracks.iter_mut().zip(part.chunks) {
                if let Some(c) = chunk {
                    list.push(Arc::new(CmafChunk {
                        sequence: part.sequence,
                        index: c.index,
                        data: c.data,
                        base_time: c.base_time,
                        duration: c.duration,
                        independent: c.independent,
                    }));
                }
            }
        }
        inner.open_parts += 1;
        drop(inner);
        self.bump();
        true
    }

    fn stale(&self, sequence: u64) -> bool {
        self.read()
            .segments
            .back()
            .is_some_and(|last| last.sequence >= sequence)
    }

    /// Whether a kept segment uses the key of `period` (always false without encryption).
    pub fn has_key_period(&self, period: u64) -> bool {
        self.read()
            .segments
            .iter()
            .any(|s| s.key_period == Some(period))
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

    /// Part `index` of track `key` of segment `sequence`, while it is kept (open segment or
    /// one of the newest [`PART_SEGMENTS`] complete segments).
    pub fn part(&self, key: &str, sequence: u64, index: u32) -> Option<Arc<CmafChunk>> {
        let inner = self.read();
        let parts = match &inner.open {
            Some(o) if o.sequence == sequence => o,
            _ => inner.complete.iter().find(|p| p.sequence == sequence)?,
        };
        let (i, _) = parts.period.track(key)?;
        parts.tracks.get(i)?.get(index as usize).cloned()
    }

    /// The init segment of track `key`, while a segment of its period is kept.
    pub fn init(&self, key: &str) -> Option<Bytes> {
        self.period_of(key)
            .and_then(|p| p.track(key).map(|(_, t)| t.init.clone()))
    }

    /// The init segment of track `key` for common encryption key period `drm_period` (AD-67,
    /// rotating keys): the period's init segment with the key of that key period in its
    /// `tenc` and `pssh`, so a player that takes the key id from the init segment (HLS
    /// `identity`) follows a key change. `None` unless a kept segment (or the open one) of the
    /// track uses that key period.
    pub fn init_for_key(&self, key: &str, drm_period: u64) -> Option<Bytes> {
        let used = {
            let inner = self.read();
            inner
                .segments
                .iter()
                .any(|s| s.drm_period == Some(drm_period) && s.period.track(key).is_some())
                || inner.open.as_ref().is_some_and(|o| {
                    o.drm_period == Some(drm_period) && o.period.track(key).is_some()
                })
        };
        if !used {
            return None;
        }
        let period = self.period_of(key)?;
        let enc = period.drm.as_ref()?;
        let (_, t) = period.track(key)?;
        let codec = match &t.entry {
            super::boxes::SampleEntry::Avc(_) => super::encrypt::SampleCodec::Avc,
            super::boxes::SampleEntry::Hevc(_) => super::encrypt::SampleCodec::Hevc,
            // A protected packager refuses AV1: it has no protected init segment.
            super::boxes::SampleEntry::Av1(_) => return None,
            super::boxes::SampleEntry::Audio { .. } => super::encrypt::SampleCodec::Audio,
        };
        // A key period whose key is not known has no init segment (never a clear one).
        let protection = enc.init_protection(codec, drm_period)?;
        Some(Bytes::from(super::boxes::init_segment_protected(
            &t.entry,
            t.timescale,
            t.language.as_deref(),
            Some(&protection),
        )))
    }

    /// The period that has a track with this key (also the period of the open segment).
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
        inner
            .open
            .as_ref()
            .filter(|o| o.period.track(key).is_some())
            .map(|o| Arc::clone(&o.period))
    }

    /// The newest `window` segments, oldest first: what the manifest lists.
    pub fn playlist_segments(&self) -> Vec<Arc<CmafSegment>> {
        let inner = self.read();
        let skip = inner.segments.len().saturating_sub(self.cfg.window);
        inner.segments.iter().skip(skip).cloned().collect()
    }

    /// The playlist window with the kept chunks and the program times, taken under one lock
    /// (what a low-latency media playlist lists).
    pub fn part_window(&self) -> CmafPartWindow {
        let inner = self.read();
        let skip = inner.segments.len().saturating_sub(self.cfg.window);
        let segments: Vec<_> = inner.segments.iter().skip(skip).cloned().collect();
        let first = segments.first().map_or(u64::MAX, |s| s.sequence);
        CmafPartWindow {
            program_times: inner.times.iter().skip(skip).copied().collect(),
            complete: inner
                .complete
                .iter()
                .filter(|p| p.sequence >= first)
                .cloned()
                .collect(),
            open: inner.open.clone(),
            open_sequence: inner.open_sequence(),
            segments,
        }
    }

    /// The live edge of the track with logical name `track` (`video`, `audio0`, ...), in
    /// numbers: its parts are counted per track.
    pub fn live_edge(&self, track: &str) -> LiveEdge {
        let inner = self.read();
        let latest = inner.segments.back().map(|s| s.sequence);
        let count = |p: &CmafSegmentParts| {
            p.track(track)
                .map(|c| u32::try_from(c.len()).unwrap_or(u32::MAX))
        };
        LiveEdge {
            latest,
            latest_parts: inner
                .complete
                .back()
                .filter(|p| Some(p.sequence) == latest)
                .and_then(count),
            open_sequence: inner.open_sequence(),
            open_parts: inner.open.as_ref().and_then(count).unwrap_or(0),
        }
    }

    /// The generation: moves on with every part and segment pushed and every clear.
    pub fn generation(&self) -> u64 {
        *self.generation.borrow()
    }

    /// A receiver that sees the generation move on (requests waiting for a part or segment).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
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

    /// Approximate memory held by the kept segments (init segments not included), with the
    /// chunks of the open segment and the bookkeeping of the kept chunks.
    pub fn memory(&self) -> usize {
        let inner = self.read();
        inner.memory + inner.parts_memory()
    }

    /// Drops every segment and part (the program became unsupported, or the output idles).
    pub fn clear(&self) {
        let mut inner = self.write();
        inner.segments.clear();
        inner.times.clear();
        inner.memory = 0;
        inner.open = None;
        inner.open_parts = 0;
        inner.complete.clear();
        inner.pinned_time = None;
        drop(inner);
        self.bump();
    }
}

/// The chunks of the open segment as parts of the complete `segment`: slices of its media
/// segments, which are the chunks one after the other. `None` when they do not add up.
fn complete_parts(mut open: CmafSegmentParts, segment: &CmafSegment) -> Option<CmafSegmentParts> {
    if open.tracks.len() != segment.fragments.len() || open.tracks.iter().all(Vec::is_empty) {
        return None;
    }
    for (list, fragment) in open.tracks.iter_mut().zip(&segment.fragments) {
        let total: usize = list.iter().map(|c| c.data.len()).sum();
        if total != fragment.data.len() {
            return None;
        }
        let mut at = 0;
        for chunk in list.iter_mut() {
            let len = chunk.data.len();
            if fragment.data.get(at..at + len) != Some(chunk.data.as_ref()) {
                return None;
            }
            let mut sliced = CmafChunk::clone(chunk);
            sliced.data = fragment.data.slice(at..at + len);
            *chunk = Arc::new(sliced);
            at += len;
        }
    }
    Some(open)
}
