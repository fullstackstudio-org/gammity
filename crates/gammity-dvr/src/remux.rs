//! The archive as fMP4 (AD-68): remuxing of recorded segments for DASH and HLS-fMP4 catch-up
//! and the MP4 export.
//!
//! - [`ArchiveRemuxer`]: remuxes one recorded segment at a time with
//!   [`gammity_segment::cmaf::archive::remux_segment`] on the blocking pool, at most
//!   [`RemuxSettings::concurrency`] at a time, with a small LRU of remuxed segments bounded in
//!   bytes and one remux per segment however many requests ask for it at once (a player asks
//!   for the video and the audio fragment of a segment together). It also reads and caches
//!   the decoder configuration of segments ([`ArchiveRemuxer::probes`]) for the manifests.
//!   Nothing else is kept between requests but where the period of the newest sliding
//!   window of each archive starts ([`ArchiveRemuxer::period_start`]): the bytes of a
//!   fragment depend only on its segment, the segment after it and the protection, so every
//!   node and every request produces the same file.
//! - [`plan_periods`]: where a catch-up manifest starts a new period: a flagged
//!   discontinuity or gap, a break of the archive timeline, or another decoder configuration.
//! - [`run_mp4_export`]: a range as one MP4 file, fragmented (streamed as it is made) or
//!   progressive (`moov` first: built through a temporary file, then streamed).

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use gammity_segment::archive_playlist::Fmp4PeriodInfo;
use gammity_segment::cmaf::archive::{
    Probe, Protection, RemuxError, SegmentInput, probe, remux_segment, segment_time,
};
use gammity_segment::cmaf::boxes::{SampleEntry, SampleInfo};
use gammity_segment::cmaf::mp4file::{
    self, FileTrack, MOVIE_TIMESCALE, ProgressiveTrack, mdat_header, read_fragment,
};
use gammity_segment::cmaf::{CmafSegment, TrackKind};
use tokio::sync::{OnceCell, Semaphore, mpsc};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::reader::{ArchiveReader, SegmentMeta};
use crate::timeshift::End;

/// Bytes of a segment read to probe its decoder configuration.
pub const PROBE_BYTES: usize = 64 * 1024;
/// Most bytes of the next segment read to finish the audio PES that straddle a cut.
pub const TAIL_BYTES: usize = 256 * 1024;
/// Neighbouring segments whose places on the archive timeline differ from their indexed
/// durations by more than this (90 kHz) are in different periods.
pub const TIMELINE_TOLERANCE_90K: u64 = 45_000;
/// Bytes of probes kept in the cache (about 100 000 segments of two tracks).
pub const PROBE_CACHE_BYTES: usize = 48 << 20;
/// Bytes of period descriptions kept ([`ArchiveRemuxer::period_info`]).
pub const PERIOD_CACHE_BYTES: usize = 16 << 20;
/// Segments before the first one of a sliding window looked at one by one for the start of
/// its period ([`ArchiveRemuxer::period_start`]).
pub const PERIOD_SCAN: usize = 256;
/// Segments probed per blocking task.
const PROBE_BATCH: usize = 64;

/// Settings of an [`ArchiveRemuxer`].
#[derive(Debug, Clone, Copy)]
pub struct RemuxSettings {
    /// Bytes of remuxed segments kept.
    pub cache_bytes: usize,
    /// Remuxes (and probe reads) running at once.
    pub concurrency: usize,
}

impl Default for RemuxSettings {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
        Self {
            cache_bytes: 64 << 20,
            concurrency: (cpus / 2).clamp(1, 8),
        }
    }
}

/// Why a segment could not be served as fMP4.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemuxFailure {
    /// The segment is not (or no longer) in the archive.
    #[error("no such segment")]
    NotFound,
    /// The remux failed.
    #[error(transparent)]
    Remux(#[from] RemuxError),
    /// Reading the archive failed.
    #[error("archive read failed: {0}")]
    Io(String),
}

impl RemuxFailure {
    fn io(e: &io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    archive: String,
    start_ms: i64,
    /// The next segment finished the last audio PES.
    tail: bool,
    /// The encryptor (its address: one per stream and DRM setting) and the key period.
    protection: Option<(usize, u64)>,
}

type Flight = Arc<OnceCell<Result<Arc<CmafSegment>, RemuxFailure>>>;

#[derive(Debug, Default)]
struct SegmentCache {
    map: HashMap<Key, (Arc<CmafSegment>, u64)>,
    bytes: usize,
    tick: u64,
}

#[derive(Debug, Default)]
struct ProbeCache {
    map: HashMap<(String, i64), (Arc<Probe>, u64)>,
    tick: u64,
    bytes: usize,
}

#[derive(Debug, Default)]
struct PeriodCache {
    map: HashMap<Key, (Arc<Fmp4PeriodInfo>, u64)>,
    tick: u64,
    bytes: usize,
}

/// Remuxes recorded segments; see the module documentation. Shared by all archives.
#[derive(Debug)]
pub struct ArchiveRemuxer {
    settings: RemuxSettings,
    permits: Arc<Semaphore>,
    cache: Mutex<SegmentCache>,
    inflight: Mutex<HashMap<Key, Flight>>,
    probes: Mutex<ProbeCache>,
    periods: Mutex<PeriodCache>,
    /// The last answer of [`ArchiveRemuxer::period_start`] per archive.
    period_starts: Mutex<HashMap<String, PeriodStart>>,
}

/// Where the period of the newest sliding window of an archive starts: `anchor`, which
/// holds for every segment from it up to `upto` in the run starting at `run_ms`.
#[derive(Debug, Clone, Copy)]
struct PeriodStart {
    run_ms: i64,
    anchor: SegmentMeta,
    upto: SegmentMeta,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for ArchiveRemuxer {
    fn default() -> Self {
        Self::new(RemuxSettings::default())
    }
}

impl ArchiveRemuxer {
    /// A remuxer with `settings`.
    #[must_use]
    pub fn new(settings: RemuxSettings) -> Self {
        Self {
            settings,
            permits: Arc::new(Semaphore::new(settings.concurrency.max(1))),
            cache: Mutex::default(),
            inflight: Mutex::default(),
            probes: Mutex::default(),
            periods: Mutex::default(),
            period_starts: Mutex::default(),
        }
    }

    /// Bytes of remuxed segments held in the cache.
    #[must_use]
    pub fn cached_bytes(&self) -> usize {
        lock(&self.cache).bytes
    }

    fn cache_get(&self, key: &Key) -> Option<Arc<CmafSegment>> {
        let mut c = lock(&self.cache);
        c.tick += 1;
        let tick = c.tick;
        let entry = c.map.get_mut(key)?;
        entry.1 = tick;
        Some(Arc::clone(&entry.0))
    }

    fn cache_put(&self, key: Key, seg: Arc<CmafSegment>) {
        let size = seg.memory();
        if size > self.settings.cache_bytes / 4 {
            return;
        }
        let mut c = lock(&self.cache);
        c.tick += 1;
        let tick = c.tick;
        if let Some((old, _)) = c.map.insert(key, (seg, tick)) {
            c.bytes = c.bytes.saturating_sub(old.memory());
        }
        c.bytes += size;
        while c.bytes > self.settings.cache_bytes {
            let Some(oldest) = c
                .map
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((old, _)) = c.map.remove(&oldest) {
                c.bytes = c.bytes.saturating_sub(old.memory());
            }
        }
    }

    /// The remux of `meta` (see the module documentation), from the cache or made now. The
    /// last audio PES is finished from the next segment when that one directly follows.
    ///
    /// # Errors
    ///
    /// See [`RemuxFailure`].
    pub async fn segment(
        &self,
        reader: &ArchiveReader,
        meta: SegmentMeta,
        protection: Option<Protection>,
    ) -> Result<Arc<CmafSegment>, RemuxFailure> {
        self.segment_with_tail(reader, meta, protection)
            .await
            .map(|(s, _)| s)
    }

    /// [`Self::segment`], and whether the next segment directly followed (finished the last
    /// audio PES): without it the remux of a segment at the live edge changes once the next
    /// one is recorded.
    ///
    /// # Errors
    ///
    /// See [`RemuxFailure`].
    pub async fn segment_with_tail(
        &self,
        reader: &ArchiveReader,
        meta: SegmentMeta,
        protection: Option<Protection>,
    ) -> Result<(Arc<CmafSegment>, bool), RemuxFailure> {
        let next = reader
            .successor_async(meta)
            .await
            .map_err(|e| RemuxFailure::io(&e))?;
        let key = Key {
            archive: reader.name(),
            start_ms: meta.start_ms,
            tail: next.is_some(),
            protection: protection
                .as_ref()
                .map(|p| (Arc::as_ptr(&p.encryptor) as usize, p.period)),
        };
        let tail = key.tail;
        if let Some(hit) = self.cache_get(&key) {
            return Ok((hit, tail));
        }
        let flight = Arc::clone(lock(&self.inflight).entry(key.clone()).or_default());
        let result = flight
            .get_or_init(|| async {
                let _permit = Arc::clone(&self.permits).acquire_owned().await;
                let r = reader.clone();
                tokio::task::spawn_blocking(move || {
                    remux_blocking(&r, &meta, next.as_ref(), protection.as_ref())
                })
                .await
                .map_err(|e| RemuxFailure::Io(format!("remux task failed: {e}")))?
                .map(Arc::new)
            })
            .await
            .clone();
        {
            let mut inflight = lock(&self.inflight);
            if inflight.get(&key).is_some_and(|f| Arc::ptr_eq(f, &flight)) {
                inflight.remove(&key);
            }
        }
        if let Ok(seg) = &result {
            self.cache_put(key, Arc::clone(seg));
        }
        result.map(|s| (s, tail))
    }

    /// Bytes held by the probe cache.
    #[must_use]
    pub fn probe_bytes(&self) -> usize {
        lock(&self.probes).bytes
    }

    /// What a manifest needs of the period named after `meta` ([`Fmp4PeriodInfo`]): from a
    /// small cache of its own (bounded in bytes), else from the remux of `meta`. A manifest
    /// request thus remuxes nothing for a period it saw before.
    ///
    /// # Errors
    ///
    /// See [`RemuxFailure`].
    pub async fn period_info(
        &self,
        reader: &ArchiveReader,
        meta: SegmentMeta,
        protection: Option<Protection>,
    ) -> Result<Arc<Fmp4PeriodInfo>, RemuxFailure> {
        let key = Key {
            archive: reader.name(),
            start_ms: meta.start_ms,
            tail: false,
            protection: protection
                .as_ref()
                .map(|p| (Arc::as_ptr(&p.encryptor) as usize, p.period)),
        };
        {
            let mut c = lock(&self.periods);
            c.tick += 1;
            let tick = c.tick;
            if let Some((info, t)) = c.map.get_mut(&key) {
                *t = tick;
                return Ok(Arc::clone(info));
            }
        }
        let seg = self.segment(reader, meta, protection).await?;
        let info = Arc::new(Fmp4PeriodInfo::of(&seg));
        let mut c = lock(&self.periods);
        c.tick += 1;
        let tick = c.tick;
        c.bytes += info.memory();
        if let Some((old, _)) = c.map.insert(key, (Arc::clone(&info), tick)) {
            c.bytes = c.bytes.saturating_sub(old.memory());
        }
        while c.bytes > PERIOD_CACHE_BYTES {
            let Some(oldest) = c
                .map
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((old, _)) = c.map.remove(&oldest) {
                c.bytes = c.bytes.saturating_sub(old.memory());
            }
        }
        Ok(info)
    }

    /// The remux of `meta` made now, past the cache (exports, which read every segment once).
    ///
    /// # Errors
    ///
    /// See [`RemuxFailure`].
    pub async fn segment_uncached(
        &self,
        reader: &ArchiveReader,
        meta: SegmentMeta,
    ) -> Result<CmafSegment, RemuxFailure> {
        let next = reader
            .successor_async(meta)
            .await
            .map_err(|e| RemuxFailure::io(&e))?;
        let _permit = Arc::clone(&self.permits).acquire_owned().await;
        let r = reader.clone();
        tokio::task::spawn_blocking(move || remux_blocking(&r, &meta, next.as_ref(), None))
            .await
            .map_err(|e| RemuxFailure::Io(format!("remux task failed: {e}")))?
    }

    /// The decoder configuration of every segment of `metas` (in order), read from the first
    /// [`PROBE_BYTES`] of each segment that is not cached yet. A segment whose extent was
    /// removed gets an empty probe.
    ///
    /// # Errors
    ///
    /// Reading the archive failed.
    pub async fn probes(
        &self,
        reader: &ArchiveReader,
        metas: &[SegmentMeta],
    ) -> io::Result<Vec<Arc<Probe>>> {
        let archive = reader.name();
        let mut out: Vec<Option<Arc<Probe>>> = vec![None; metas.len()];
        let mut missing = Vec::new();
        {
            let mut c = lock(&self.probes);
            c.tick += 1;
            let tick = c.tick;
            for (i, m) in metas.iter().enumerate() {
                match c.map.get_mut(&(archive.clone(), m.start_ms)) {
                    Some(entry) => {
                        entry.1 = tick;
                        out[i] = Some(Arc::clone(&entry.0));
                    }
                    None => missing.push((i, *m)),
                }
            }
        }
        for batch in missing.chunks(PROBE_BATCH) {
            let batch = batch.to_vec();
            let _permit = Arc::clone(&self.permits).acquire_owned().await;
            let r = reader.clone();
            let read = tokio::task::spawn_blocking(move || {
                batch
                    .into_iter()
                    .map(|(i, m)| {
                        let p = match r.read_prefix(&m, PROBE_BYTES)? {
                            Some(b) => probe(&b),
                            None => Probe::default(),
                        };
                        Ok((i, m.start_ms, Arc::new(p)))
                    })
                    .collect::<io::Result<Vec<_>>>()
            })
            .await
            .map_err(|e| io::Error::other(format!("probe task failed: {e}")))??;
            let mut c = lock(&self.probes);
            let adding: usize = read
                .iter()
                .map(|(_, _, p)| p.memory() + archive.len())
                .sum();
            if c.bytes + adding > PROBE_CACHE_BYTES {
                // Forget the older half.
                let mut ticks: Vec<u64> = c.map.values().map(|(_, t)| *t).collect();
                ticks.sort_unstable();
                let cut = ticks.get(ticks.len() / 2).copied().unwrap_or(0);
                c.map.retain(|_, (_, t)| *t > cut);
                c.bytes = c
                    .map
                    .iter()
                    .map(|((a, _), (p, _))| p.memory() + a.len())
                    .sum();
            }
            c.tick += 1;
            let tick = c.tick;
            for (i, start_ms, p) in read {
                c.bytes += p.memory() + archive.len();
                if let Some((old, _)) = c
                    .map
                    .insert((archive.clone(), start_ms), (Arc::clone(&p), tick))
                {
                    c.bytes = c.bytes.saturating_sub(old.memory() + archive.len());
                }
                out[i] = Some(p);
            }
        }
        Ok(out.into_iter().map(Option::unwrap_or_default).collect())
    }

    /// The first segment of the period `first` belongs to, looking back over its run (see
    /// [`ArchiveReader::run_start`]): where the run starts, or the last place before `first`
    /// where [`plan_periods`] starts a new period (the decoder configuration changes or the
    /// timeline breaks). A sliding window names its first period after it, so the period
    /// (its id, start and init segment) stays the same while the window moves, also when
    /// that segment has left the window.
    ///
    /// The last answer per archive is kept: while the window moves on, only the segments it
    /// gained are looked at, so the answer stays the same until the next break. Without one
    /// (the first request, or a window that fell behind it or jumped more than
    /// [`PERIOD_SCAN`] segments ahead) the last [`PERIOD_SCAN`] segments before `first` are
    /// looked at one by one; further back, the run start is taken when it has the
    /// configuration of those segments, else the place where the configuration changes is
    /// found by halving the time between the run start and them.
    ///
    /// # Errors
    ///
    /// Reading the archive failed.
    pub async fn period_start(
        &self,
        reader: &ArchiveReader,
        first: SegmentMeta,
    ) -> io::Result<SegmentMeta> {
        let run = reader.run_start_async(first).await?;
        if run.start_ms >= first.start_ms {
            return Ok(first);
        }
        let archive = reader.name();
        let known = lock(&self.period_starts)
            .get(&archive)
            .copied()
            .filter(|k| k.run_ms == run.start_ms);
        if let Some(k) = known {
            if k.anchor.start_ms <= first.start_ms && first.start_ms <= k.upto.start_ms {
                return Ok(k.anchor);
            }
            if first.start_ms > k.upto.start_ms
                && let Some(anchor) = self.period_start_after(reader, k, first).await?
            {
                self.remember_period_start(archive, run, anchor, first);
                return Ok(anchor);
            }
        }
        let anchor = self.find_period_start(reader, run, first).await?;
        if known.is_none_or(|k| first.start_ms > k.upto.start_ms) {
            self.remember_period_start(archive, run, anchor, first);
        }
        Ok(anchor)
    }

    fn remember_period_start(
        &self,
        archive: String,
        run: SegmentMeta,
        anchor: SegmentMeta,
        upto: SegmentMeta,
    ) {
        lock(&self.period_starts).insert(
            archive,
            PeriodStart {
                run_ms: run.start_ms,
                anchor,
                upto,
            },
        );
    }

    /// The period start of `first` from the one `known` holds up to an earlier segment: the
    /// last break between the two, else the known anchor. `None` when the segments between
    /// are more than [`PERIOD_SCAN`] or the known last segment is gone.
    async fn period_start_after(
        &self,
        reader: &ArchiveReader,
        known: PeriodStart,
        first: SegmentMeta,
    ) -> io::Result<Option<SegmentMeta>> {
        let metas: Vec<SegmentMeta> = reader
            .segments_async(known.upto.start_ms, first.start_ms.saturating_add(1))
            .await?
            .into_iter()
            .filter(|m| m.start_ms >= known.upto.start_ms && m.start_ms <= first.start_ms)
            .collect();
        if metas.len() > PERIOD_SCAN + 1
            || metas.first().map(|m| (m.start_ms, m.sequence))
                != Some((known.upto.start_ms, known.upto.sequence))
            || metas.last().map(|m| m.start_ms) != Some(first.start_ms)
        {
            return Ok(None);
        }
        let probes = self.probes(reader, &metas).await?;
        let ranges = plan_periods(&metas, &probes);
        Ok(Some(match ranges.last() {
            Some(last) if last.start > 0 => metas[last.start],
            _ => known.anchor,
        }))
    }

    /// [`ArchiveRemuxer::period_start`] from the archive alone.
    async fn find_period_start(
        &self,
        reader: &ArchiveReader,
        run: SegmentMeta,
        first: SegmentMeta,
    ) -> io::Result<SegmentMeta> {
        let step_ms = (i64::from(first.duration_90k) / 90).max(1);
        let chunk_ms = step_ms.saturating_mul(PROBE_BATCH as i64);
        // Walk back one segment at a time, a chunk at a time.
        let mut head = first;
        let mut scanned = 0;
        while scanned < PERIOD_SCAN && head.start_ms > run.start_ms {
            let from = head.start_ms.saturating_sub(chunk_ms).max(run.start_ms);
            let mut metas: Vec<SegmentMeta> = reader
                .segments_async(from, head.start_ms)
                .await?
                .into_iter()
                .filter(|m| m.start_ms >= run.start_ms && m.start_ms < head.start_ms)
                .collect();
            if metas.is_empty() {
                break;
            }
            metas.push(head);
            let probes = self.probes(reader, &metas).await?;
            let ranges = plan_periods(&metas, &probes);
            if let Some(last) = ranges.last()
                && last.start > 0
            {
                return Ok(metas[last.start]);
            }
            scanned += metas.len() - 1;
            head = metas[0];
        }
        if head.start_ms <= run.start_ms {
            return Ok(head);
        }
        let probes = self.probes(reader, &[run, head]).await?;
        let (theirs, ours) = (&probes[0], Arc::clone(&probes[1]));
        if theirs.continues_with(&ours) {
            return Ok(run);
        }
        // The configuration changed between the run start (`lo`, another one) and `hi` (ours).
        let (mut lo, mut hi) = (run, head);
        loop {
            let mid_ms = lo.start_ms + (hi.start_ms - lo.start_ms) / 2;
            let Some(mid) = reader
                .segments_async(mid_ms, mid_ms.saturating_add(chunk_ms).min(hi.start_ms))
                .await?
                .into_iter()
                .find(|m| m.start_ms > lo.start_ms && m.start_ms < hi.start_ms)
            else {
                return Ok(hi);
            };
            let p = self.probes(reader, &[mid]).await?;
            if p[0].continues_with(&ours) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
    }
}

fn remux_blocking(
    reader: &ArchiveReader,
    meta: &SegmentMeta,
    next: Option<&SegmentMeta>,
    protection: Option<&Protection>,
) -> Result<CmafSegment, RemuxFailure> {
    let data = reader
        .read(meta)
        .map_err(|e| RemuxFailure::io(&e))?
        .ok_or(RemuxFailure::NotFound)?;
    let tail = match next {
        Some(n) => reader
            .read_prefix(n, TAIL_BYTES)
            .map_err(|e| RemuxFailure::io(&e))?,
        None => None,
    };
    let input = SegmentInput {
        data: &data,
        next: tail.as_deref(),
        sequence: meta.sequence,
        start_ms: meta.start_ms,
        start_pts: meta.start_pts,
        duration_90k: u64::from(meta.duration_90k),
        keyframe: meta.keyframe,
    };
    Ok(remux_segment(&input, protection)?)
}

/// Whether `b` continues the archive timeline of `a`: both have a PTS and `b` starts where
/// `a` ends within [`TIMELINE_TOLERANCE_90K`].
#[must_use]
pub fn timeline_continues(a: &SegmentMeta, b: &SegmentMeta) -> bool {
    let (Some(_), Some(_)) = (a.start_pts, b.start_pts) else {
        return false;
    };
    let end = segment_time(a.start_pts, a.start_ms) + u64::from(a.duration_90k);
    end.abs_diff(segment_time(b.start_pts, b.start_ms)) <= TIMELINE_TOLERANCE_90K
}

/// The periods of a catch-up manifest over `metas` (ordered), as ranges of indexes: a new
/// period starts at a segment flagged as a discontinuity or after a gap, where the archive
/// timeline breaks ([`timeline_continues`]), and where the decoder configuration of `probes`
/// (one per segment, or empty to skip that check) changes.
#[must_use]
pub fn plan_periods(metas: &[SegmentMeta], probes: &[Arc<Probe>]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..metas.len() {
        let (a, b) = (&metas[i - 1], &metas[i]);
        let same = match (probes.get(i - 1), probes.get(i)) {
            (Some(x), Some(y)) => x.continues_with(y),
            _ => true,
        };
        if b.discontinuity || b.gap_before || !timeline_continues(a, b) || !same {
            out.push(start..i);
            start = i;
        }
    }
    if !metas.is_empty() {
        out.push(start..metas.len());
    }
    out
}

// ---- MP4 export -------------------------------------------------------------------------

/// Settings of an MP4 export.
#[derive(Debug, Clone)]
pub struct Mp4ExportOptions {
    /// Write a progressive file (`moov` first) through a temporary file.
    pub faststart: bool,
    /// Largest progressive file: the export fails when the temporary file grows past this.
    pub max_bytes: u64,
    /// Where the temporary file of a progressive file is made (`settings.dvr.export_tmp_dir`).
    pub temp_dir: PathBuf,
    /// The room reserved for it ([`reserve_temp`]), held until the export ends.
    pub reservation: Option<Arc<TempReservation>>,
    /// A piece that cannot be queued for this long ends the export as a slow consumer.
    pub stall: Duration,
    /// Largest piece handed to the channel.
    pub chunk: usize,
}

impl Default for Mp4ExportOptions {
    fn default() -> Self {
        Self {
            faststart: false,
            max_bytes: 4 << 30,
            temp_dir: std::env::temp_dir(),
            reservation: None,
            stall: Duration::from_secs(5),
            chunk: 256 * 1024,
        }
    }
}

struct Link<'a> {
    tx: &'a mpsc::Sender<Bytes>,
    cancel: &'a CancellationToken,
    stall: Duration,
    chunk: usize,
}

impl Link<'_> {
    async fn send(&self, data: Bytes) -> Result<(), End> {
        let mut at = 0;
        while at < data.len() {
            let to = (at + self.chunk.max(1)).min(data.len());
            let piece = data.slice(at..to);
            at = to;
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(End::Cancelled),
                sent = timeout(self.stall, self.tx.send(piece)) => match sent {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Err(End::ClientGone),
                    Err(_) => return Err(End::SlowConsumer),
                },
            }
        }
        Ok(())
    }
}

/// The tracks of an export, fixed by its first segment.
#[derive(Clone)]
struct ExportTrack {
    name: String,
    entry: SampleEntry,
    timescale: u32,
    language: Option<String>,
    video: bool,
}

fn rescale(v: u64, from: u32, to: u32) -> u64 {
    if from == to || from == 0 {
        return v;
    }
    ((u128::from(v) * u128::from(to) + u128::from(from) / 2) / u128::from(from)) as u64
}

/// Places the segments of an export on one timeline from 0: within a run as the archive
/// timeline says, a new run where the previous one ended.
#[derive(Default)]
struct ExportClock {
    /// Archive time (90 kHz) that is export time 0 of the current run.
    shift_90k: u64,
    /// The export time (90 kHz) where the newest fragment of any track ends.
    end_90k: u64,
    started: bool,
}

impl ExportClock {
    /// Notes segment `seg` (`continues`: it continues the previous one's timeline) and returns
    /// the shift to subtract from its times (90 kHz).
    fn place(&mut self, seg: &CmafSegment, continues: bool) -> u64 {
        let first = seg
            .period
            .tracks
            .iter()
            .zip(&seg.fragments)
            .map(|(t, f)| rescale(f.base_time, t.timescale, 90_000))
            .min()
            .unwrap_or(seg.start_90k);
        if !self.started {
            self.shift_90k = first;
            self.started = true;
        } else if !continues {
            self.shift_90k = first.saturating_sub(self.end_90k);
        }
        for (t, f) in seg.period.tracks.iter().zip(&seg.fragments) {
            let end = rescale(f.end(), t.timescale, 90_000).saturating_sub(self.shift_90k);
            self.end_90k = self.end_90k.max(end);
        }
        self.shift_90k
    }
}

/// The samples of a progressive file being built.
#[derive(Default)]
struct Tables {
    samples: Vec<SampleInfo>,
    chunks: Vec<(u64, u32)>,
    /// Export time where the track's decode timeline starts and where it ends (timescale).
    start: Option<u64>,
    end: u64,
}

/// A temporary file, removed when dropped.
struct TempFile {
    file: File,
    path: PathBuf,
}

/// The name prefix and suffix of the temporary files of progressive exports.
const TEMP_PREFIX: &str = "gammity-export-";
const TEMP_SUFFIX: &str = ".mp4.tmp";
/// Bytes all progressive exports together may hold in temporary files.
pub const MAX_TEMP_TOTAL: u64 = 16 << 30;
/// Space left free on the disk of the temporary files besides an export's estimate.
pub const TEMP_FREE_MARGIN: u64 = 1 << 30;

static TEMP_RESERVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Room for the temporary file of one progressive export, released when dropped.
#[derive(Debug)]
pub struct TempReservation(u64);

impl Drop for TempReservation {
    fn drop(&mut self) {
        TEMP_RESERVED.fetch_sub(self.0, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Why a progressive export cannot start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TempRefusal {
    /// The temporary files of the running exports already hold [`MAX_TEMP_TOTAL`].
    #[error("too many progressive exports are being built")]
    Busy,
    /// The disk of the temporary directory has too little free space.
    #[error("not enough free space for the temporary file")]
    NoSpace,
    /// The temporary directory cannot be used.
    #[error("the temporary directory cannot be used: {0}")]
    Dir(String),
}

/// Reserves `estimate` bytes for the temporary file of a progressive export in `dir`
/// (created when missing): refused when all exports together would hold more than
/// [`MAX_TEMP_TOTAL`] or the disk would keep less than [`TEMP_FREE_MARGIN`] free. Blocking.
///
/// # Errors
///
/// See [`TempRefusal`].
pub fn reserve_temp(
    dir: &std::path::Path,
    estimate: u64,
    free: &dyn crate::retention::FreeSpace,
) -> Result<TempReservation, TempRefusal> {
    std::fs::create_dir_all(dir).map_err(|e| TempRefusal::Dir(e.to_string()))?;
    let available = free
        .free_bytes(dir)
        .map_err(|e| TempRefusal::Dir(e.to_string()))?;
    let reserved = TEMP_RESERVED.fetch_add(estimate, std::sync::atomic::Ordering::AcqRel);
    let held = TempReservation(estimate);
    if reserved.saturating_add(estimate) > MAX_TEMP_TOTAL {
        return Err(TempRefusal::Busy);
    }
    if available
        < reserved
            .saturating_add(estimate)
            .saturating_add(TEMP_FREE_MARGIN)
    {
        return Err(TempRefusal::NoSpace);
    }
    Ok(held)
}

/// Removes the temporary files of progressive exports left in `dir` (by a crash); returns how
/// many. Blocking.
pub fn sweep_temp(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(TEMP_PREFIX)
            && name.ends_with(TEMP_SUFFIX)
            && std::fs::remove_file(e.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

impl TempFile {
    fn create(dir: &std::path::Path) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(dir)?;
        let mut seed = [0u8; 8];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        seed.copy_from_slice(&(nanos as u64 ^ u64::from(std::process::id())).to_le_bytes());
        for attempt in 0u64..16 {
            let name = format!(
                "{TEMP_PREFIX}{:016x}{TEMP_SUFFIX}",
                u64::from_le_bytes(seed).wrapping_add(attempt.wrapping_mul(0x9E37_79B9))
            );
            let path = dir.join(name);
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => return Ok(Self { file, path }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free temporary file name"))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Streams `metas` (the segments of a range, ordered) as one MP4 file through `tx`; see the
/// module documentation. The tracks are those of the first segment that can be remuxed; the
/// export ends at the first segment whose tracks or decoder configurations differ (one
/// `moov` cannot describe them). Segments of a removed extent and segments without media
/// are skipped. A progressive file sends nothing until the whole range is remuxed.
pub async fn run_mp4_export(
    remuxer: &ArchiveRemuxer,
    reader: &ArchiveReader,
    metas: &[SegmentMeta],
    tx: &mpsc::Sender<Bytes>,
    cancel: &CancellationToken,
    opts: &Mp4ExportOptions,
) -> End {
    let link = Link {
        tx,
        cancel,
        stall: opts.stall,
        chunk: opts.chunk,
    };
    let result = if opts.faststart {
        progressive(remuxer, reader, metas, &link, opts).await
    } else {
        fragmented(remuxer, reader, metas, &link).await
    };
    match result {
        Ok(()) => End::Finished,
        Err(end) => end,
    }
}

/// One remuxed segment of an export.
struct Step {
    seg: CmafSegment,
    /// The tracks of the export, with its first segment only.
    tracks: Option<Vec<ExportTrack>>,
    /// It continues the timeline of the segment before (skipped segments break it).
    continues: bool,
}

/// Walks the segments of an export in order, remuxed, until the tracks change.
struct Walk<'a> {
    remuxer: &'a ArchiveRemuxer,
    reader: &'a ArchiveReader,
    metas: &'a [SegmentMeta],
    cancel: &'a CancellationToken,
    next: usize,
    tracks: Option<Vec<ExportTrack>>,
    prev: Option<SegmentMeta>,
}

impl<'a> Walk<'a> {
    fn new(
        remuxer: &'a ArchiveRemuxer,
        reader: &'a ArchiveReader,
        metas: &'a [SegmentMeta],
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            remuxer,
            reader,
            metas,
            cancel,
            next: 0,
            tracks: None,
            prev: None,
        }
    }

    /// The next segment; `None` at the end of the range or where the tracks change.
    async fn step(&mut self) -> Result<Option<Step>, End> {
        while let Some(meta) = self.metas.get(self.next).copied() {
            self.next += 1;
            if self.cancel.is_cancelled() {
                return Err(End::Cancelled);
            }
            let seg = match self.remuxer.segment_uncached(self.reader, meta).await {
                Ok(s) => s,
                Err(RemuxFailure::NotFound | RemuxFailure::Remux(RemuxError::NoMedia)) => {
                    self.prev = None;
                    continue;
                }
                Err(RemuxFailure::Remux(e)) => {
                    if self.tracks.is_some() {
                        tracing::info!(error = %e, "MP4 export ends early: a segment cannot be remuxed");
                        return Ok(None);
                    }
                    return Err(End::Failed(io::Error::other(e.to_string())));
                }
                Err(RemuxFailure::Io(e)) => return Err(End::Failed(io::Error::other(e))),
            };
            let first = self.tracks.is_none();
            let list = self.tracks.get_or_insert_with(|| {
                seg.period
                    .tracks
                    .iter()
                    .map(|t| ExportTrack {
                        name: t.name.clone(),
                        entry: t.entry.clone(),
                        timescale: t.timescale,
                        language: t.language.clone(),
                        video: t.kind == TrackKind::Video,
                    })
                    .collect()
            });
            let same = seg.period.tracks.len() == list.len()
                && seg.period.tracks.iter().zip(list.iter()).all(|(a, b)| {
                    a.name == b.name && a.entry == b.entry && a.timescale == b.timescale
                });
            if !same {
                tracing::info!(
                    at_ms = meta.start_ms,
                    "MP4 export ends early: the decoder configuration changes"
                );
                return Ok(None);
            }
            let continues = self.prev.is_some_and(|p| {
                p.sequence.wrapping_add(1) == meta.sequence
                    && !meta.discontinuity
                    && !meta.gap_before
                    && timeline_continues(&p, &meta)
            });
            self.prev = Some(meta);
            return Ok(Some(Step {
                tracks: first.then(|| list.clone()),
                seg,
                continues,
            }));
        }
        Ok(None)
    }
}

fn file_tracks(tracks: &[ExportTrack]) -> Vec<FileTrack<'_>> {
    tracks
        .iter()
        .map(|t| FileTrack {
            entry: &t.entry,
            timescale: t.timescale,
            language: t.language.as_deref(),
        })
        .collect()
}

async fn fragmented(
    remuxer: &ArchiveRemuxer,
    reader: &ArchiveReader,
    metas: &[SegmentMeta],
    link: &Link<'_>,
) -> Result<(), End> {
    let duration_ms = metas.iter().map(|m| u64::from(m.duration_90k)).sum::<u64>() / 90;
    let mut clock = ExportClock::default();
    let mut sequence: u32 = 0;
    let mut tracks: Vec<ExportTrack> = Vec::new();
    let mut walk = Walk::new(remuxer, reader, metas, link.cancel);
    while let Some(step) = walk.step().await? {
        if let Some(list) = step.tracks {
            tracks = list;
            let init = mp4file::fragmented_init(&file_tracks(&tracks), Some(duration_ms));
            link.send(Bytes::from(init)).await?;
        }
        let seg = &step.seg;
        let shift = clock.place(seg, step.continues);
        for (i, t) in tracks.iter().enumerate() {
            let Some(f) = seg.fragment(&t.name) else {
                continue;
            };
            let Some(read) = read_fragment(&f.data) else {
                continue;
            };
            sequence = sequence.wrapping_add(1);
            let base = read
                .base_time
                .saturating_sub(rescale(shift, 90_000, t.timescale));
            let out = mp4file::fragment(
                u32::try_from(i + 1).unwrap_or(u32::MAX),
                sequence,
                base,
                &read.samples,
                &[&f.data[read.payload.clone()]],
                t.video,
            );
            link.send(Bytes::from(out)).await?;
        }
    }
    Ok(())
}

/// Adds the samples of a fragment starting at `base` (export time, track timescale) to
/// `tab`, at `offset` in the `mdat` payload. The decode timeline stays where the fragments
/// put it: the last sample before a short hole lasts until the next fragment starts, a short
/// overlap shortens it.
fn append(tab: &mut Tables, base: u64, samples: &[SampleInfo], offset: u64, timescale: u32) {
    match tab.start {
        None => tab.start = Some(base),
        Some(_) => {
            if let Some(last) = tab.samples.last_mut() {
                if base > tab.end && base - tab.end < u64::from(timescale) {
                    last.duration = last
                        .duration
                        .saturating_add(u32::try_from(base - tab.end).unwrap_or(0));
                } else if base < tab.end && tab.end - base < u64::from(last.duration) {
                    last.duration -= u32::try_from(tab.end - base).unwrap_or(0);
                }
            }
        }
    }
    tab.chunks
        .push((offset, u32::try_from(samples.len()).unwrap_or(u32::MAX)));
    tab.end = base + samples.iter().map(|s| u64::from(s.duration)).sum::<u64>();
    tab.samples.extend_from_slice(samples);
}

fn blocking_failed(e: &tokio::task::JoinError) -> End {
    End::Failed(io::Error::other(e.to_string()))
}

async fn progressive(
    remuxer: &ArchiveRemuxer,
    reader: &ArchiveReader,
    metas: &[SegmentMeta],
    link: &Link<'_>,
    opts: &Mp4ExportOptions,
) -> Result<(), End> {
    let dir = opts.temp_dir.clone();
    let temp = tokio::task::spawn_blocking(move || TempFile::create(&dir))
        .await
        .map_err(|e| blocking_failed(&e))?
        .map_err(End::Failed)?;
    let temp = Arc::new(Mutex::new(temp));
    let mut written: u64 = 0;
    let mut clock = ExportClock::default();
    let mut tables: Vec<Tables> = Vec::new();
    let mut tracks: Vec<ExportTrack> = Vec::new();
    let mut walk = Walk::new(remuxer, reader, metas, link.cancel);
    while let Some(step) = walk.step().await? {
        if let Some(list) = step.tracks {
            tables = list.iter().map(|_| Tables::default()).collect();
            tracks = list;
        }
        let seg = &step.seg;
        let shift = clock.place(seg, step.continues);
        let mut payload: Vec<Bytes> = Vec::new();
        for (i, t) in tracks.iter().enumerate() {
            let Some(f) = seg.fragment(&t.name) else {
                continue;
            };
            let Some(read) = read_fragment(&f.data) else {
                continue;
            };
            let base = read
                .base_time
                .saturating_sub(rescale(shift, 90_000, t.timescale));
            append(&mut tables[i], base, &read.samples, written, t.timescale);
            written += read.payload.len() as u64;
            payload.push(f.data.slice(read.payload));
        }
        if written > opts.max_bytes {
            return Err(End::Failed(io::Error::other(
                "the progressive MP4 file would be larger than its limit",
            )));
        }
        let temp = Arc::clone(&temp);
        tokio::task::spawn_blocking(move || {
            let mut t = lock(&temp);
            for p in payload {
                t.file.write_all(&p)?;
            }
            Ok::<(), io::Error>(())
        })
        .await
        .map_err(|e| blocking_failed(&e))?
        .map_err(End::Failed)?;
    }
    if tracks.is_empty() {
        return Ok(());
    }
    // Each track is delayed by where its first sample is presented, after the earliest one.
    let first_ms: Vec<u64> = tracks
        .iter()
        .zip(&tables)
        .map(|(t, tab)| {
            let cts = tab
                .samples
                .first()
                .map_or(0, |s| u64::try_from(s.cts_offset.max(0)).unwrap_or(0));
            rescale(tab.start.unwrap_or(0) + cts, t.timescale, MOVIE_TIMESCALE)
        })
        .collect();
    let origin = first_ms.iter().copied().min().unwrap_or(0);
    let specs: Vec<ProgressiveTrack<'_>> = tracks
        .iter()
        .zip(&tables)
        .zip(&first_ms)
        .filter(|((_, tab), _)| !tab.samples.is_empty())
        .map(|((t, tab), ms)| ProgressiveTrack {
            track: FileTrack {
                entry: &t.entry,
                timescale: t.timescale,
                language: t.language.as_deref(),
            },
            samples: &tab.samples,
            chunks: &tab.chunks,
            delay: ms - origin,
        })
        .collect();
    let head_len = mp4file::progressive_moov(&specs, 0).len() as u64;
    let moov = mp4file::progressive_moov(&specs, head_len + 16);
    link.send(Bytes::from(moov)).await?;
    link.send(Bytes::copy_from_slice(&mdat_header(written)))
        .await?;
    // The samples, back from the temporary file.
    let mut at = 0u64;
    while at < written {
        let len = (written - at).min(link.chunk.max(4096) as u64);
        let temp = Arc::clone(&temp);
        let piece = tokio::task::spawn_blocking(move || {
            let mut t = lock(&temp);
            t.file.seek(SeekFrom::Start(at))?;
            let mut buf = vec![0u8; usize::try_from(len).unwrap_or(0)];
            t.file.read_exact(&mut buf)?;
            Ok::<Bytes, io::Error>(Bytes::from(buf))
        })
        .await
        .map_err(|e| blocking_failed(&e))?
        .map_err(End::Failed)?;
        link.send(piece).await?;
        at += len;
    }
    Ok(())
}

#[cfg(test)]
#[path = "remux_tests.rs"]
mod tests;
