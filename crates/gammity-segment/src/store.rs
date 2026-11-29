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

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;

use crate::crypto::SegmentCipher;
use crate::cutter::{PTS_HZ, Segment};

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
}

/// The sliding window of segments; see the module documentation. Shared via `Arc`.
#[derive(Debug)]
pub struct SegmentStore {
    cfg: StoreConfig,
    inner: RwLock<Inner>,
    cipher: Option<Arc<SegmentCipher>>,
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
            }),
            cfg,
            cipher: None,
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
        let mut expected = None;
        if let Some(cipher) = &self.cipher {
            let sequence = self.read().next_sequence;
            expected = Some(sequence);
            let end_ms = now
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            let start_s = end_ms.saturating_sub(segment.duration_90k * 1000 / PTS_HZ) / 1000;
            let period = cipher.period_at(start_s);
            let data = cipher.encrypt(period, sequence, &segment.parts);
            // The clear data (slices of the stream bus chunks) is released here.
            segment.len = data.len();
            segment.parts = vec![data];
            key_period = Some(period);
        }
        let mut inner = self.write();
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
        let stored = Arc::new(StoredSegment {
            sequence,
            discontinuities: inner.discontinuities,
            segment,
            added: Instant::now(),
            key_period,
        });
        inner.memory += stored.memory();
        inner.segments.push_back(stored);
        while inner.segments.len() > self.cfg.capacity() {
            if let Some(old) = inner.segments.pop_front() {
                inner.memory -= old.memory();
            }
        }
        sequence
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

    /// Approximate memory held by the kept segments (data plus bookkeeping).
    #[must_use]
    pub fn memory(&self) -> usize {
        self.read().memory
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
            encrypt_segment(&cipher.key(176_430_000), &sequence_iv(100), &parts)
        );
        assert!(store.has_key_period(176_430_001));
        assert!(!store.has_key_period(176_430_002));
        // A store without a cipher never encrypts.
        let plain = SegmentStore::new(StoreConfig::new(3, 0));
        plain.push(seg(188, false));
        assert_eq!(plain.latest().unwrap().key_period, None);
        assert_eq!(plain.latest().unwrap().len(), 188);
    }
}
