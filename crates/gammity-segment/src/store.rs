//! [`SegmentStore`]: the sliding window of finished segments, in memory.
//!
//! The store keeps the last `window + margin` segments. The playlist lists the newest
//! `window`; the `margin` older ones stay fetchable for a while, so a player that read the
//! playlist just before a segment left it can still download that segment. Older segments
//! are dropped (and their memory freed once no HTTP response still sends them).
//!
//! Readers (HTTP handlers) take a short read lock and clone `Arc`s; the writer (the output
//! task) takes the write lock once per finished segment.
//!
//! A store made with [`SegmentStore::encrypted`] encrypts every segment once, on the output
//! task, before it enters the window (AES-128, AD-25): it keeps only the ciphertext, so
//! memory and per-request work stay what they are without encryption.
//!
//! Low-latency HLS (AD-28): the output task also pushes the [`Part`]s of the segment in
//! progress ([`SegmentStore::push_part`]). The store keeps the parts of that open segment
//! and of the newest [`PART_SEGMENTS`] complete segments (zero-copy slices of the same
//! buffers as the segments, so only the bookkeeping costs memory). A generation counter
//! ([`SegmentStore::subscribe`]) moves on with every part and segment, for requests that
//! wait for the next one. An encrypting store ignores parts (low latency and encryption do
//! not go together, AD-25).

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tokio::sync::watch;

use crate::crypto::SegmentCipher;
use crate::cutter::{PTS_HZ, Part, Segment};

/// Complete segments whose parts are kept (besides those of the open segment).
pub const PART_SEGMENTS: usize = 3;

/// A wall-clock start this far before the end of the previous segment is taken as is;
/// closer starts follow on from the previous segment exactly (`EXT-X-PROGRAM-DATE-TIME`).
const PROGRAM_TIME_SLACK: Duration = Duration::from_secs(1);

fn duration_of(duration_90k: u64) -> Duration {
    Duration::from_micros(duration_90k * 1_000_000 / PTS_HZ)
}

/// The program time of something that ended at `end` after `duration_90k`: exactly the end
/// of the previous segment (`follows`) when that is at most [`PROGRAM_TIME_SLACK`] before
/// the wall-clock estimate, else the estimate.
///
/// The chain is never allowed to run ahead of the estimate: the estimate comes from the
/// moment the data arrived, so a later start would date media after it was received. A
/// source clock that runs fast against the wall clock (durations that add up to more than
/// the time that passed) would otherwise push the chained times further ahead with every
/// segment, until the slack is used up: with LL-HLS the newest part was dated about 300 ms
/// in the future. Re-anchoring on the estimate whenever the chain gets ahead keeps the
/// error within the arrival jitter, and only ever moves the dates back by that much.
pub(crate) fn program_time(
    end: SystemTime,
    duration_90k: u64,
    follows: Option<SystemTime>,
) -> SystemTime {
    let wall = end.checked_sub(duration_of(duration_90k)).unwrap_or(end);
    match follows {
        Some(chained)
            if chained <= wall
                && wall.duration_since(chained).unwrap_or_default() <= PROGRAM_TIME_SLACK =>
        {
            chained
        }
        _ => wall,
    }
}

/// Extra segments kept behind the playlist window.
pub const DEFAULT_MARGIN: usize = 2;

/// Settings of a [`SegmentStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreConfig {
    /// Segments listed in the playlist (at least 1).
    pub window: usize,
    /// Segments kept fetchable after they left the playlist.
    pub margin: usize,
    /// Sequence number of the first segment.
    pub first_sequence: u64,
}

impl StoreConfig {
    /// A window of `window` segments with the default margin, numbered from `first_sequence`.
    #[must_use]
    pub fn new(window: usize, first_sequence: u64) -> Self {
        Self {
            window: window.max(1),
            margin: DEFAULT_MARGIN,
            first_sequence,
        }
    }

    /// Total number of segments kept.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.window.max(1) + self.margin
    }
}

/// A segment in the store.
#[derive(Debug)]
pub struct StoredSegment {
    /// Sequence number (the segment's name).
    pub sequence: u64,
    /// Number of segments flagged as discontinuous up to and including this one, counted
    /// from the start of the store (feeds `EXT-X-DISCONTINUITY-SEQUENCE`).
    pub discontinuities: u64,
    /// The segment.
    pub segment: Segment,
    /// When it was added.
    pub added: Instant,
    /// The key period of an encrypted segment (its data is then the ciphertext); `None` when
    /// the store does not encrypt.
    pub key_period: Option<u64>,
    /// The URI of its key when an external key server serves it (`encryption.keyserver`);
    /// `None`: gammity's own key route.
    pub key_uri: Option<Arc<str>>,
    /// Wall-clock time of the start of the segment: its end (when it was pushed) minus its
    /// duration, or exactly the end of the previous segment when that is up to a second
    /// earlier (never later) and no discontinuity lies between (`EXT-X-PROGRAM-DATE-TIME`).
    pub program_time: SystemTime,
}

impl StoredSegment {
    /// Wall-clock time of the end of the segment.
    #[must_use]
    pub fn program_end(&self) -> SystemTime {
        self.program_time + duration_of(self.segment.duration_90k)
    }
}

/// A part in the store (LL-HLS): `{sequence}.{index}.ts`.
#[derive(Debug)]
pub struct StoredPart {
    /// Sequence number of the segment the part belongs to.
    pub sequence: u64,
    /// The part (its index, data, duration and independent flag).
    pub part: Part,
}

impl StoredPart {
    /// Index of the part within its segment.
    #[must_use]
    pub fn index(&self) -> u32 {
        self.part.index
    }

    /// The data, as zero-copy slices.
    #[must_use]
    pub fn parts(&self) -> &[Bytes] {
        &self.part.parts
    }

    /// Length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.part.len
    }

    /// True for a part without data (never stored in practice).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.part.len == 0
    }

    /// Bookkeeping held for the part (its data belong to the segment buffers).
    fn memory(&self) -> usize {
        self.part.parts.capacity() * std::mem::size_of::<Bytes>() + std::mem::size_of::<Self>()
    }
}

/// The parts of one segment.
#[derive(Debug, Clone)]
pub struct SegmentParts {
    /// Sequence number of the segment.
    pub sequence: u64,
    /// Its parts so far (complete segment: all of them), in order.
    pub parts: Vec<Arc<StoredPart>>,
    /// The segment starts a new timeline.
    pub discontinuity: bool,
    /// Wall-clock time of the start of the segment, once its first part is in.
    pub program_time: Option<SystemTime>,
}

impl SegmentParts {
    fn empty(sequence: u64) -> Self {
        Self {
            sequence,
            parts: Vec::new(),
            discontinuity: false,
            program_time: None,
        }
    }

    /// Bytes in the parts.
    fn len(&self) -> usize {
        self.parts.iter().map(|p| p.len()).sum()
    }
}

/// What a low-latency playlist lists, taken at one moment: the playlist window, the parts
/// of its newest complete segments and the open segment.
#[derive(Debug, Clone)]
pub struct PartWindow {
    /// The newest `window` segments, oldest first.
    pub segments: Vec<Arc<StoredSegment>>,
    /// The parts of the newest complete segments of the window that have them, oldest first.
    pub complete: Vec<SegmentParts>,
    /// The segment in progress: its sequence number and the parts it has so far.
    pub open: SegmentParts,
}

impl PartWindow {
    /// The parts of complete segment `sequence`, if kept.
    #[must_use]
    pub fn parts_of(&self, sequence: u64) -> Option<&SegmentParts> {
        self.complete.iter().find(|p| p.sequence == sequence)
    }
}

/// Where the live edge of a store is, in numbers only (no segment data): what a blocking
/// playlist request (`_HLS_msn`, `_HLS_part`) or a request for the hinted part waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveEdge {
    /// Sequence number of the newest complete segment, if any is kept.
    pub latest: Option<u64>,
    /// Number of parts of that segment, when its parts are kept.
    pub latest_parts: Option<u32>,
    /// Sequence number of the segment in progress.
    pub open_sequence: u64,
    /// Parts of the segment in progress so far.
    pub open_parts: u32,
}

impl LiveEdge {
    /// Whether segment `msn` (or a later one) is complete.
    #[must_use]
    pub fn has_segment(&self, msn: u64) -> bool {
        self.latest.is_some_and(|l| l >= msn)
    }

    /// Whether part `part` of segment `msn`, or a later part, exists: a part index beyond
    /// the last part of a complete segment stands for the first part of the next one.
    #[must_use]
    pub fn has_part(&self, msn: u64, part: u32) -> bool {
        if self.latest.is_some_and(|l| l > msn) {
            return true;
        }
        if self.latest == Some(msn) && self.latest_parts.is_none_or(|n| part < n) {
            return true;
        }
        self.open_parts > 0
            && (self.open_sequence > msn || (self.open_sequence == msn && self.open_parts > part))
    }
}

impl StoredSegment {
    /// The data, as zero-copy parts.
    #[must_use]
    pub fn parts(&self) -> &[Bytes] {
        &self.segment.parts
    }

    /// Length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.segment.len
    }

    /// True for a segment without data (never stored in practice).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segment.len == 0
    }

    /// Approximate memory held: the data plus the part list.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.segment.len
            + self.segment.parts.capacity() * std::mem::size_of::<Bytes>()
            + std::mem::size_of::<Self>()
    }
}

#[derive(Debug)]
struct Inner {
    segments: VecDeque<Arc<StoredSegment>>,
    next_sequence: u64,
    discontinuities: u64,
    memory: usize,
    /// The next pushed segment starts a new timeline (the store was cleared).
    pending_discontinuity: bool,
    /// The parts of the segment in progress (its sequence is `next_sequence`).
    open: SegmentParts,
    /// The parts of the open segment did not arrive in order: none are offered for it.
    open_broken: bool,
    /// The parts of the newest complete segments, oldest first.
    complete: VecDeque<SegmentParts>,
    /// The program time the next segment gets ([`SegmentStore::set_program_time`]).
    pinned_time: Option<SystemTime>,
}

impl Inner {
    fn parts_memory(&self) -> usize {
        self.complete
            .iter()
            .chain(std::iter::once(&self.open))
            .flat_map(|p| &p.parts)
            .map(|p| p.memory())
            .sum()
    }

    /// The end of the newest segment, when the segment numbered `sequence` follows on
    /// from it without a break in the timeline.
    fn follows(&self, sequence: u64, discontinuity: bool) -> Option<SystemTime> {
        let prev = self.segments.back()?;
        (!discontinuity && !self.pending_discontinuity && prev.sequence + 1 == sequence)
            .then(|| prev.program_end())
    }
}

/// The sliding window of segments; see the module documentation. Shared via `Arc`.
#[derive(Debug)]
pub struct SegmentStore {
    cfg: StoreConfig,
    inner: RwLock<Inner>,
    cipher: Option<Arc<SegmentCipher>>,
    /// Why the last segment could not be encrypted (no key from the external key server):
    /// it was not stored (fail closed).
    key_problem: std::sync::Mutex<Option<crate::cmaf::encrypt::KeyMissing>>,
    /// Moves on with every part and segment pushed and every clear.
    generation: watch::Sender<u64>,
}

impl SegmentStore {
    /// An empty store.
    #[must_use]
    pub fn new(cfg: StoreConfig) -> Self {
        Self {
            inner: RwLock::new(Inner {
                segments: VecDeque::with_capacity(cfg.capacity() + 1),
                next_sequence: cfg.first_sequence,
                discontinuities: 0,
                memory: 0,
                pending_discontinuity: false,
                open: SegmentParts::empty(cfg.first_sequence),
                open_broken: false,
                complete: VecDeque::with_capacity(PART_SEGMENTS + 1),
                pinned_time: None,
            }),
            cfg,
            cipher: None,
            key_problem: std::sync::Mutex::new(None),
            generation: watch::Sender::new(0),
        }
    }

    /// An empty store that encrypts every segment pushed with `cipher` (AES-128-CBC, the IV
    /// is the sequence number) and keeps only the ciphertext.
    #[must_use]
    pub fn encrypted(cfg: StoreConfig, cipher: Arc<SegmentCipher>) -> Self {
        Self {
            cipher: Some(cipher),
            ..Self::new(cfg)
        }
    }

    /// The cipher of an encrypting store.
    #[must_use]
    pub fn cipher(&self) -> Option<&Arc<SegmentCipher>> {
        self.cipher.as_ref()
    }

    /// Why the last pushed segment was dropped for want of a key (external key server), or
    /// `None` when it was stored.
    #[must_use]
    pub fn key_problem(&self) -> Option<crate::cmaf::encrypt::KeyMissing> {
        self.key_problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_key_problem(&self, problem: Option<crate::cmaf::encrypt::KeyMissing>) {
        *self
            .key_problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = problem;
    }

    /// The settings.
    #[must_use]
    pub fn config(&self) -> &StoreConfig {
        &self.cfg
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a finished segment and drops the oldest beyond the capacity. Returns its sequence
    /// number. An encrypting store encrypts it first (see [`Self::push_at`]).
    pub fn push(&self, segment: Segment) -> u64 {
        self.push_at(segment, SystemTime::now())
    }

    /// [`Self::push`] for a segment that finished at `now`: an encrypting store uses the key
    /// period of its start (`now` minus its duration). The store has a single writer (the
    /// output task), so the sequence number read before the encryption is the one the
    /// segment gets; readers are not blocked while it is encrypted.
    pub fn push_at(&self, mut segment: Segment, now: SystemTime) -> u64 {
        let mut key_period = None;
        let mut key_uri = None;
        let mut expected = None;
        if let Some(cipher) = &self.cipher {
            let sequence = self.read().next_sequence;
            expected = Some(sequence);
            let end_ms = now
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            let start_s = end_ms.saturating_sub(segment.duration_90k * 1000 / PTS_HZ) / 1000;
            let period = cipher.period_at(start_s);
            // No key (external key server): the segment is dropped and the window cleared,
            // nothing goes out in the clear or with a wrong key (fail closed).
            let data = match cipher.prepare(period) {
                Ok(()) => cipher.encrypt(period, sequence, &segment.parts),
                Err(missing) => {
                    self.set_key_problem(Some(missing));
                    None
                }
            };
            let Some(data) = data else {
                self.clear();
                return sequence;
            };
            self.set_key_problem(None);
            // The clear data (slices of the stream bus chunks) is released here.
            segment.len = data.len();
            segment.parts = vec![data];
            key_period = Some(period);
            key_uri = cipher.key_uri(period).map(Arc::from);
        }
        let mut inner = self.write();
        let computed = program_time(
            now,
            segment.duration_90k,
            inner.follows(inner.next_sequence, segment.discontinuity),
        );
        let program_time = inner.pinned_time.take().unwrap_or(computed);
        if std::mem::take(&mut inner.pending_discontinuity) {
            segment.discontinuity = true;
        }
        let sequence = inner.next_sequence;
        debug_assert!(
            expected.is_none_or(|e| e == sequence),
            "a SegmentStore has a single writer"
        );
        inner.next_sequence += 1;
        if segment.discontinuity {
            inner.discontinuities += 1;
        }
        // The parts collected for this segment become the parts of a complete segment, if
        // they arrived in order and add up to it.
        let mut parts = std::mem::replace(&mut inner.open, SegmentParts::empty(sequence + 1));
        let broken = std::mem::take(&mut inner.open_broken);
        if !parts.parts.is_empty() && !broken && parts.len() == segment.len {
            parts.discontinuity = segment.discontinuity;
            parts.program_time = Some(program_time);
            inner.complete.push_back(parts);
            while inner.complete.len() > PART_SEGMENTS {
                inner.complete.pop_front();
            }
        }
        let stored = Arc::new(StoredSegment {
            sequence,
            discontinuities: inner.discontinuities,
            segment,
            added: Instant::now(),
            key_period,
            key_uri,
            program_time,
        });
        inner.memory += stored.memory();
        inner.segments.push_back(stored);
        while inner.segments.len() > self.cfg.capacity() {
            if let Some(old) = inner.segments.pop_front() {
                inner.memory -= old.memory();
            }
        }
        drop(inner);
        self.bump();
        sequence
    }

    fn bump(&self) {
        self.generation.send_modify(|g| *g += 1);
    }

    /// Adds a part of the segment in progress (LL-HLS, AD-28), as the cutter reports it: in
    /// order, the last one right before [`Self::push`] of its segment. Returns the
    /// sequence number of that segment, or `None` when the part is not kept: an encrypting
    /// store keeps no parts, and a part that does not follow on from the previous one
    /// (index out of order) leaves the whole segment without parts.
    pub fn push_part(&self, part: Part) -> Option<u64> {
        self.push_part_at(part, SystemTime::now())
    }

    /// [`Self::push_part`] for a part that closed at `now` (the program time of the open
    /// segment comes from its first part).
    pub fn push_part_at(&self, part: Part, now: SystemTime) -> Option<u64> {
        if self.cipher.is_some() {
            return None;
        }
        let mut inner = self.write();
        if inner.open_broken || part.index as usize != inner.open.parts.len() {
            inner.open_broken = true;
            inner.open.parts.clear();
            return None;
        }
        let sequence = inner.open.sequence;
        if part.index == 0 {
            let follows = inner.follows(sequence, part.discontinuity);
            let computed = program_time(now, part.duration_90k, follows);
            inner.open.program_time = Some(inner.pinned_time.unwrap_or(computed));
            inner.open.discontinuity = part.discontinuity || inner.pending_discontinuity;
        }
        inner
            .open
            .parts
            .push(Arc::new(StoredPart { sequence, part }));
        drop(inner);
        self.bump();
        Some(sequence)
    }

    /// Drops every segment and frees their memory. Sequence numbers keep increasing and the
    /// next segment pushed is flagged as a discontinuity, so a player that kept polling sees
    /// a media sequence that moved on and a break in the timeline.
    pub fn clear(&self) {
        let mut inner = self.write();
        if !inner.segments.is_empty() {
            inner.pending_discontinuity = true;
        }
        inner.segments.clear();
        inner.segments.shrink_to(self.cfg.capacity() + 1);
        inner.memory = 0;
        let next = inner.next_sequence;
        inner.open = SegmentParts::empty(next);
        inner.open_broken = false;
        inner.complete.clear();
        inner.pinned_time = None;
        drop(inner);
        self.bump();
    }

    /// Flags the next segment pushed as a discontinuity (the output left media out).
    pub fn mark_discontinuity(&self) {
        self.write().pending_discontinuity = true;
    }

    /// Sets the program time of the next segment (the one whose parts are about to be
    /// pushed), instead of the one the store would derive: the members of an ABR ladder date
    /// equal segments alike (AD-36).
    pub fn set_program_time(&self, time: SystemTime) {
        self.write().pinned_time = Some(time);
    }

    /// The sequence number the next segment pushed gets.
    #[must_use]
    pub fn next_sequence(&self) -> u64 {
        self.read().next_sequence
    }

    /// Makes the next segment (the one whose parts are about to be pushed) number
    /// `sequence`, for outputs whose numbering is shared with other renditions of a ladder
    /// (AD-36). An empty store simply starts there (also below its own next number: it
    /// never served those numbers for other media, they come from the same numbering). A
    /// store that holds segments never goes back (a lower `sequence` changes nothing) and is
    /// cleared before it moves forward (the media sequence moves on with a discontinuity,
    /// as after [`Self::clear`]), because a media playlist cannot skip numbers. Returns
    /// true when it cleared.
    pub fn align(&self, sequence: u64) -> bool {
        let mut inner = self.write();
        let empty = inner.segments.is_empty() && inner.open.parts.is_empty();
        if sequence == inner.next_sequence || (!empty && sequence < inner.next_sequence) {
            return false;
        }
        inner.pinned_time = None;
        let cleared = !empty;
        if !inner.segments.is_empty() {
            inner.pending_discontinuity = true;
        }
        inner.segments.clear();
        inner.memory = 0;
        inner.next_sequence = sequence;
        inner.open = SegmentParts::empty(sequence);
        inner.open_broken = false;
        inner.complete.clear();
        drop(inner);
        self.bump();
        cleared
    }

    /// The segment with this sequence number, while it is kept.
    #[must_use]
    pub fn get(&self, sequence: u64) -> Option<Arc<StoredSegment>> {
        let inner = self.read();
        let first = inner.segments.front()?.sequence;
        let index = usize::try_from(sequence.checked_sub(first)?).ok()?;
        inner.segments.get(index).cloned()
    }

    /// The newest `window` segments, oldest first: what the playlist lists.
    #[must_use]
    pub fn playlist_segments(&self) -> Vec<Arc<StoredSegment>> {
        let inner = self.read();
        let skip = inner.segments.len().saturating_sub(self.cfg.window);
        inner.segments.iter().skip(skip).cloned().collect()
    }

    /// Every kept segment, oldest first.
    #[must_use]
    pub fn segments(&self) -> Vec<Arc<StoredSegment>> {
        self.read().segments.iter().cloned().collect()
    }

    /// The newest segment.
    #[must_use]
    pub fn latest(&self) -> Option<Arc<StoredSegment>> {
        self.read().segments.back().cloned()
    }

    /// Number of kept segments.
    #[must_use]
    pub fn len(&self) -> usize {
        self.read().segments.len()
    }

    /// True when no segment is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.read().segments.is_empty()
    }

    /// Whether a kept segment (playlist window or margin) uses the key of `period`. Always
    /// false for a store that does not encrypt.
    #[must_use]
    pub fn has_key_period(&self, period: u64) -> bool {
        self.read()
            .segments
            .iter()
            .any(|s| s.key_period == Some(period))
    }

    /// Approximate memory held by the kept segments (data plus bookkeeping, including the
    /// bookkeeping of the kept parts, whose data are the segments' buffers).
    #[must_use]
    pub fn memory(&self) -> usize {
        let inner = self.read();
        inner.memory + inner.parts_memory()
    }

    /// The segment in progress: its sequence number and the parts pushed for it so far.
    #[must_use]
    pub fn open_segment(&self) -> SegmentParts {
        self.read().open.clone()
    }

    /// Part `index` of segment `sequence`, while it is kept (open segment or one of the
    /// newest [`PART_SEGMENTS`] complete segments).
    #[must_use]
    pub fn part(&self, sequence: u64, index: u32) -> Option<Arc<StoredPart>> {
        let inner = self.read();
        let list = if inner.open.sequence == sequence {
            &inner.open
        } else {
            inner.complete.iter().find(|p| p.sequence == sequence)?
        };
        list.parts.get(index as usize).cloned()
    }

    /// The playlist window with the kept parts, taken under one lock (what a low-latency
    /// playlist lists).
    #[must_use]
    pub fn part_window(&self) -> PartWindow {
        let inner = self.read();
        let skip = inner.segments.len().saturating_sub(self.cfg.window);
        let segments: Vec<_> = inner.segments.iter().skip(skip).cloned().collect();
        let first = segments.first().map_or(u64::MAX, |s| s.sequence);
        PartWindow {
            complete: inner
                .complete
                .iter()
                .filter(|p| p.sequence >= first)
                .cloned()
                .collect(),
            open: inner.open.clone(),
            segments,
        }
    }

    /// The live edge, in numbers (no segment data is held by the answer).
    #[must_use]
    pub fn live_edge(&self) -> LiveEdge {
        let inner = self.read();
        let latest = inner.segments.back().map(|s| s.sequence);
        LiveEdge {
            latest,
            latest_parts: inner
                .complete
                .back()
                .filter(|p| Some(p.sequence) == latest)
                .map(|p| u32::try_from(p.parts.len()).unwrap_or(u32::MAX)),
            open_sequence: inner.open.sequence,
            open_parts: u32::try_from(inner.open.parts.len()).unwrap_or(u32::MAX),
        }
    }

    /// The generation: moves on with every part and segment pushed and every clear.
    #[must_use]
    pub fn generation(&self) -> u64 {
        *self.generation.borrow()
    }

    /// A receiver that sees the generation move on (requests waiting for a part or segment).
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(len: usize, discontinuity: bool) -> Segment {
        Segment {
            parts: vec![Bytes::from(vec![0x47u8; len])],
            len,
            duration_90k: 360_000,
            start_pts: None,
            discontinuity,
            keyframe: true,
        }
    }

    #[test]
    fn keeps_window_plus_margin_and_numbers_from_the_first_sequence() {
        let store = SegmentStore::new(StoreConfig::new(3, 100));
        for _ in 0..10 {
            store.push(seg(188, false));
        }
        assert_eq!(store.len(), 5);
        let listed: Vec<u64> = store
            .playlist_segments()
            .iter()
            .map(|s| s.sequence)
            .collect();
        assert_eq!(listed, vec![107, 108, 109]);
        assert!(store.get(104).is_none(), "dropped");
        assert_eq!(store.get(105).unwrap().sequence, 105, "margin");
        assert!(store.get(110).is_none(), "not yet");
        assert!(store.memory() >= 5 * 188);
    }

    #[test]
    fn align_starts_an_empty_store_anywhere_and_clears_a_full_one_forward_only() {
        let store = SegmentStore::new(StoreConfig::new(3, 100));
        assert!(!store.align(500), "empty: nothing to clear");
        assert_eq!(store.push(seg(188, false)), 500);
        assert_eq!(store.push(seg(188, false)), 501);
        assert!(!store.align(502), "already next");
        assert!(!store.align(10), "never back");
        assert_eq!(store.next_sequence(), 502);
        assert!(store.align(510));
        assert!(store.is_empty());
        let s = store.push(seg(188, false));
        assert_eq!(s, 510);
        assert!(store.get(510).unwrap().segment.discontinuity);
        // Emptied, it starts anywhere, also lower; a pinned date does not outlive a clear.
        store.set_program_time(std::time::UNIX_EPOCH);
        store.clear();
        assert!(!store.align(400));
        assert_eq!(store.push(seg(188, false)), 400);
        assert_ne!(store.get(400).unwrap().program_time, std::time::UNIX_EPOCH);
    }

    #[test]
    fn counts_discontinuities() {
        let store = SegmentStore::new(StoreConfig::new(2, 0));
        store.push(seg(188, false));
        store.push(seg(188, true));
        store.push(seg(188, false));
        store.push(seg(188, true));
        let all = store.segments();
        let d: Vec<u64> = all.iter().map(|s| s.discontinuities).collect();
        assert_eq!(d, vec![0, 1, 1, 2]);
    }

    #[test]
    fn clear_frees_memory_and_continues_the_numbering_with_a_discontinuity() {
        let store = SegmentStore::new(StoreConfig::new(2, 100));
        store.push(seg(1000, false));
        store.push(seg(1000, false));
        store.clear();
        assert!(store.is_empty());
        assert_eq!(store.memory(), 0);
        assert!(store.get(100).is_none());
        // Clearing an empty store flags nothing.
        store.clear();
        let first = store.push(seg(1000, false));
        assert_eq!(first, 102, "numbering continues");
        store.push(seg(1000, false));
        let all = store.segments();
        assert!(all[0].segment.discontinuity);
        assert!(!all[1].segment.discontinuity);
        assert_eq!(all[0].discontinuities, 1);
    }

    #[test]
    fn memory_follows_the_window() {
        let store = SegmentStore::new(StoreConfig::new(1, 0));
        store.push(seg(1000, false));
        let one = store.memory();
        for _ in 0..20 {
            store.push(seg(1000, false));
        }
        assert_eq!(store.memory(), one * 3);
    }

    #[test]
    fn encrypted_store_keeps_only_ciphertext_with_rotating_periods() {
        use crate::crypto::{KeyDeriver, SegmentCipher, encrypt_segment, sequence_iv};
        use std::time::Duration;

        let cipher = Arc::new(SegmentCipher::new(
            Arc::new(KeyDeriver::from_secret([7; 32])),
            "tv1",
            "hls",
            10,
        ));
        let store = SegmentStore::encrypted(StoreConfig::new(3, 100), Arc::clone(&cipher));
        let t0 = UNIX_EPOCH + Duration::from_secs(1_764_300_004);
        let clear = seg(188 * 7, false); // 4 s long: starts at ...000, period 176430000
        let parts = clear.parts.clone();
        store.push_at(clear, t0);
        store.push_at(seg(188, false), t0 + Duration::from_secs(8)); // starts at ...008
        store.push_at(seg(188, false), t0 + Duration::from_secs(12)); // starts at ...012
        let all = store.segments();
        let periods: Vec<_> = all.iter().map(|s| s.key_period).collect();
        assert_eq!(
            periods,
            vec![Some(176_430_000), Some(176_430_000), Some(176_430_001)]
        );
        let first = &all[0];
        assert_eq!(first.parts().len(), 1);
        assert_eq!(first.len(), 1328, "PKCS#7 pads 1316 bytes to 83 blocks");
        assert_eq!(
            first.parts()[0],
            encrypt_segment(&cipher.key(176_430_000).unwrap(), &sequence_iv(100), &parts)
        );
        assert!(store.has_key_period(176_430_001));
        assert!(!store.has_key_period(176_430_002));
        // A store without a cipher never encrypts.
        let plain = SegmentStore::new(StoreConfig::new(3, 0));
        plain.push(seg(188, false));
        assert_eq!(plain.latest().unwrap().key_period, None);
        assert_eq!(plain.latest().unwrap().len(), 188);
    }

    /// A part of `packets` TS packets.
    pub(crate) fn part(index: u32, packets: usize, duration_90k: u64) -> Part {
        Part {
            index,
            parts: vec![Bytes::from(vec![0x47u8; packets * 188])],
            len: packets * 188,
            duration_90k,
            independent: index == 0,
            discontinuity: false,
            segment_start_pts: None,
        }
    }

    /// Pushes the parts of a segment of `n` one-packet parts of 0.5 s, then the segment.
    fn push_with_parts(store: &SegmentStore, n: u32) -> u64 {
        for i in 0..n {
            store.push_part(part(i, 1, 45_000));
        }
        let mut s = seg(188 * n as usize, false);
        s.duration_90k = 45_000 * u64::from(n);
        store.push(s)
    }

    #[test]
    fn open_segment_collects_parts_that_become_the_parts_of_the_segment() {
        let store = SegmentStore::new(StoreConfig::new(3, 100));
        let open = store.open_segment();
        assert_eq!(open.sequence, 100);
        assert!(open.parts.is_empty());
        assert_eq!(store.push_part(part(0, 1, 45_000)), Some(100));
        assert_eq!(store.push_part(part(1, 1, 45_000)), Some(100));
        let open = store.open_segment();
        assert_eq!(open.parts.len(), 2);
        assert_eq!(store.part(100, 1).unwrap().index(), 1);
        assert!(store.part(100, 2).is_none(), "not yet");
        let mut s = seg(376, false);
        s.duration_90k = 90_000;
        assert_eq!(store.push(s), 100);
        // The parts stay addressable as parts of the complete segment.
        assert_eq!(store.part(100, 0).unwrap().sequence, 100);
        assert_eq!(store.part(100, 1).unwrap().len(), 188);
        let open = store.open_segment();
        assert_eq!(open.sequence, 101);
        assert!(open.parts.is_empty());
        let window = store.part_window();
        assert_eq!(window.parts_of(100).unwrap().parts.len(), 2);
        assert_eq!(window.open.sequence, 101);
    }

    #[test]
    fn parts_of_the_newest_three_segments_are_kept() {
        let store = SegmentStore::new(StoreConfig::new(5, 0));
        for _ in 0..6 {
            push_with_parts(&store, 2);
        }
        assert_eq!(store.len(), 6, "segments are kept as before");
        for sequence in 0..3 {
            assert!(
                store.part(sequence, 0).is_none(),
                "{sequence}: parts dropped"
            );
            assert!(store.get(sequence).is_some(), "{sequence}: segment kept");
        }
        for sequence in 3..6 {
            assert!(store.part(sequence, 1).is_some(), "{sequence}");
        }
        let window = store.part_window();
        let with_parts: Vec<u64> = window.complete.iter().map(|p| p.sequence).collect();
        assert_eq!(with_parts, vec![3, 4, 5]);
        // A window smaller than three segments lists only the parts of listed segments.
        let small = SegmentStore::new(StoreConfig::new(1, 0));
        for _ in 0..4 {
            push_with_parts(&small, 2);
        }
        let with_parts: Vec<u64> = small
            .part_window()
            .complete
            .iter()
            .map(|p| p.sequence)
            .collect();
        assert_eq!(with_parts, vec![3]);
    }

    #[test]
    fn parts_out_of_order_or_not_adding_up_leave_the_segment_without_parts() {
        let store = SegmentStore::new(StoreConfig::new(3, 0));
        store.push_part(part(0, 1, 45_000));
        assert_eq!(store.push_part(part(2, 1, 45_000)), None, "index 1 missing");
        assert!(store.open_segment().parts.is_empty());
        assert_eq!(store.push_part(part(3, 1, 45_000)), None, "still broken");
        store.push(seg(4 * 188, false));
        assert!(store.part(0, 0).is_none());
        // The next segment is fine again.
        assert_eq!(store.push_part(part(0, 1, 45_000)), Some(1));
        // Parts that do not add up to the segment are not offered either.
        store.push(seg(5 * 188, false));
        assert!(store.part(1, 0).is_none());
        assert!(store.part_window().complete.is_empty());
    }

    #[test]
    fn generation_moves_on_with_every_part_segment_and_clear() {
        let store = SegmentStore::new(StoreConfig::new(3, 0));
        let mut rx = store.subscribe();
        assert_eq!(store.generation(), 0);
        store.push_part(part(0, 1, 45_000));
        assert_eq!(store.generation(), 1);
        assert!(rx.has_changed().unwrap());
        rx.mark_unchanged();
        store.push(seg(188, false));
        assert_eq!(store.generation(), 2);
        assert!(rx.has_changed().unwrap());
        store.push(seg(188, false)); // a segment without parts counts as well
        assert_eq!(store.generation(), 3);
        store.clear();
        assert_eq!(store.generation(), 4);
        // A part that is not kept does not move it.
        store.push_part(part(5, 1, 45_000));
        assert_eq!(store.generation(), 4);
    }

    #[test]
    fn clear_drops_the_parts_and_flags_the_next_open_segment() {
        let store = SegmentStore::new(StoreConfig::new(3, 0));
        push_with_parts(&store, 2);
        store.push_part(part(0, 1, 45_000));
        let before = store.memory();
        store.clear();
        assert!(store.part(0, 0).is_none());
        assert!(store.part(1, 0).is_none());
        assert_eq!(store.memory(), 0);
        assert!(before > 0);
        let open = store.open_segment();
        assert_eq!(open.sequence, 1, "numbering continues");
        store.push_part(part(0, 1, 45_000));
        assert!(store.open_segment().discontinuity, "a new timeline");
    }

    #[test]
    fn parts_add_only_bookkeeping_to_the_memory() {
        let plain = SegmentStore::new(StoreConfig::new(3, 0));
        let ll = SegmentStore::new(StoreConfig::new(3, 0));
        for _ in 0..10 {
            let mut s = seg(4 * 188, false);
            s.duration_90k = 180_000;
            plain.push(s);
            push_with_parts(&ll, 4);
        }
        let extra = ll.memory() - plain.memory();
        // 12 kept parts of a few dozen bytes each, against 5 segments of data.
        assert!(extra < 12 * 128, "{extra}");
    }

    #[test]
    fn encrypted_store_ignores_parts() {
        use crate::crypto::{KeyDeriver, SegmentCipher};
        let cipher = Arc::new(SegmentCipher::new(
            Arc::new(KeyDeriver::from_secret([7; 32])),
            "tv1",
            "hls",
            10,
        ));
        let store = SegmentStore::encrypted(StoreConfig::new(3, 0), cipher);
        assert_eq!(store.push_part(part(0, 1, 45_000)), None);
        assert!(store.open_segment().parts.is_empty());
        assert_eq!(store.generation(), 0);
    }

    #[test]
    fn program_time_follows_on_unless_far_off_or_discontinuous() {
        use std::time::Duration;
        let store = SegmentStore::new(StoreConfig::new(5, 0));
        let t0 = UNIX_EPOCH + Duration::from_secs(1_764_300_004);
        store.push_at(seg(188, false), t0); // 4 s: starts at ...000
        // Pushed 30 ms late: still follows on exactly.
        store.push_at(seg(188, false), t0 + Duration::from_millis(4_030));
        // Pushed 3 s late: taken from the wall clock.
        store.push_at(seg(188, false), t0 + Duration::from_secs(11));
        // A discontinuity always starts from the wall clock.
        store.push_at(seg(188, true), t0 + Duration::from_millis(15_020));
        let starts: Vec<u64> = store
            .segments()
            .iter()
            .map(|s| {
                s.program_time
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64
                    - 1_764_300_000_000
            })
            .collect();
        assert_eq!(starts, vec![0, 4_000, 11_000, 15_020]);
        // The open segment's first part follows on from the newest segment the same way.
        let mut first = part(0, 1, 45_000);
        first.duration_90k = 45_000;
        store.push_part_at(first, t0 + Duration::from_millis(15_530));
        let open = store.open_segment();
        assert_eq!(
            open.program_time.unwrap(),
            store.latest().unwrap().program_end()
        );
    }

    #[test]
    fn program_time_never_runs_ahead_of_the_wall_clock() {
        use std::time::Duration;
        // A source whose clock runs 1 % fast against the wall clock: every 2 s segment (by
        // its timestamps) arrives after 1.98 s. Chaining the durations alone would put the
        // program time of the newest segment 20 ms further ahead with every segment.
        let store = SegmentStore::new(StoreConfig::new(60, 0));
        let t0 = UNIX_EPOCH + Duration::from_secs(1_764_300_000);
        let mut end = t0;
        for _ in 0..60 {
            end += Duration::from_millis(1_980);
            let mut s = seg(188, false);
            s.duration_90k = 180_000;
            store.push_at(s, end);
            let latest = store.latest().unwrap();
            // The segment ended (was pushed) at `end`: its program end may not be later.
            assert!(
                latest.program_end() <= end,
                "segment {} ends {:?} after it arrived",
                latest.sequence,
                latest.program_end().duration_since(end).unwrap()
            );
        }
        // The open segment's first part is dated the same way.
        store.push_part_at(part(0, 1, 45_000), end + Duration::from_millis(480));
        let open = store.open_segment().program_time.unwrap();
        assert!(open + Duration::from_millis(500) <= end + Duration::from_millis(480));
        // A source that runs slow stays chained exactly (no jumps), up to the slack.
        let slow = SegmentStore::new(StoreConfig::new(5, 0));
        let mut end = t0;
        for _ in 0..5 {
            end += Duration::from_millis(2_020);
            let mut s = seg(188, false);
            s.duration_90k = 180_000;
            slow.push_at(s, end);
        }
        let all = slow.segments();
        for w in all.windows(2) {
            assert_eq!(w[1].program_time, w[0].program_end());
        }
    }

    #[test]
    fn live_edge_answers_what_blocking_requests_wait_for() {
        let store = SegmentStore::new(StoreConfig::new(3, 100));
        let edge = store.live_edge();
        assert_eq!(
            edge,
            LiveEdge {
                latest: None,
                latest_parts: None,
                open_sequence: 100,
                open_parts: 0
            }
        );
        assert!(!edge.has_segment(100));
        assert!(!edge.has_part(100, 0));
        store.push_part(part(0, 1, 45_000));
        let edge = store.live_edge();
        assert!(edge.has_part(100, 0));
        assert!(!edge.has_part(100, 1));
        assert!(!edge.has_segment(100));
        store.push_part(part(1, 1, 45_000));
        let mut s = seg(376, false);
        s.duration_90k = 90_000;
        store.push(s);
        let edge = store.live_edge();
        assert_eq!(edge.latest, Some(100));
        assert_eq!(edge.latest_parts, Some(2));
        assert!(edge.has_segment(100));
        assert!(!edge.has_segment(101));
        assert!(edge.has_part(100, 1));
        // Part 2 of a segment that closed with two parts is part 0 of the next one.
        assert!(!edge.has_part(100, 2));
        assert!(!edge.has_part(101, 0));
        store.push_part(part(0, 1, 45_000));
        let edge = store.live_edge();
        assert!(edge.has_part(100, 2));
        assert!(edge.has_part(101, 0));
        assert!(edge.has_part(99, 7), "older segments are complete");
        // After a clear the numbering moves on; old positions count as reached once new
        // parts arrive.
        store.clear();
        assert!(!store.live_edge().has_part(101, 0));
        store.push_part(part(0, 1, 45_000));
        let edge = store.live_edge();
        assert_eq!(edge.open_sequence, 101);
        assert!(edge.has_part(101, 0));
    }
}
