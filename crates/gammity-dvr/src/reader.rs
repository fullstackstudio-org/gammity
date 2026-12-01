//! [`ArchiveReader`]: recorded ranges, segment lookups and positioned reads of an archive.
//!
//! Readers are safe against concurrent deletion by the janitor: an extent that vanished is a
//! gap, never an error (and a file already open keeps working, Linux keeps the inode). Data are
//! read with positioned reads of the segment (or chunk) asked for; an extent is never loaded
//! whole.
//!
//! The plain methods do blocking I/O (index reads, data reads): call them from a blocking
//! context, or use the `*_async` variants and [`ArchiveReader::stream`] inside a Tokio runtime.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::mpsc;
use tracing::warn;

use crate::extent::{MAX_SEGMENT_LEN, extent_paths};
use crate::format::{HEADER_LEN, RECORD_LEN, Record, extent_name, flags};
use crate::index::{
    ArchiveShared, ExtentDiscontinuities, ExtentInfo, gap_flag, invalid, lock, read,
};
use crate::sync::protocol::{ExtentFile, ExtentList, MAX_LIST, MAX_READ, RemoteExtent};

/// Default chunk size of [`RangeReader`].
pub const DEFAULT_CHUNK: usize = 256 * 1024;
/// Most extents [`ArchiveReader::run_start`] walks back over (about a week of 10-minute
/// extents).
pub const RUN_LOOKBACK: usize = 1024;

/// A recorded time range, Unix ms, end exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    /// Start, Unix ms.
    pub start_ms: i64,
    /// End, Unix ms.
    pub end_ms: i64,
}

/// One recorded segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentMeta {
    /// The extent holding the segment (its name, Unix seconds).
    pub extent: i64,
    /// Archive sequence number.
    pub sequence: u64,
    /// Wall-clock start, Unix ms.
    pub start_ms: i64,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u32,
    /// PTS of the first frame, if known.
    pub start_pts: Option<u64>,
    /// Offset in the data file of the extent.
    pub offset: u64,
    /// Length in bytes.
    pub len: u32,
    /// Starts a new timeline (flagged by the writer, or the sequence jumps).
    pub discontinuity: bool,
    /// Starts with a video keyframe.
    pub keyframe: bool,
    /// Data are missing before this segment (flagged by the writer, a time hole longer than
    /// the gap tolerance, or a removed extent).
    pub gap_before: bool,
}

impl SegmentMeta {
    /// End (start + duration), Unix ms.
    #[must_use]
    pub fn end_ms(&self) -> i64 {
        self.start_ms + i64::from(self.duration_90k) / 90
    }

    /// Duration in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        f64::from(self.duration_90k) / 90_000.0
    }
}

/// Read access to one archive. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ArchiveReader {
    shared: Arc<ArchiveShared>,
    gap_tolerance_ms: i64,
}

impl ArchiveReader {
    pub(crate) fn new(shared: Arc<ArchiveShared>, gap_tolerance_ms: i64) -> Self {
        Self {
            shared,
            gap_tolerance_ms,
        }
    }

    /// The archive name.
    #[must_use]
    pub fn name(&self) -> String {
        self.shared.name()
    }

    /// Neighbouring segments further apart than this are separate ranges (a gap).
    #[must_use]
    pub fn gap_tolerance_ms(&self) -> i64 {
        self.gap_tolerance_ms
    }

    pub(crate) fn shared(&self) -> &Arc<ArchiveShared> {
        &self.shared
    }

    /// The extents, oldest first (the one being written last).
    #[must_use]
    pub fn extents(&self) -> Vec<ExtentInfo> {
        read(&self.shared.index).all().copied().collect()
    }

    /// The recorded ranges, merged: neighbouring segments closer than the gap tolerance and
    /// without a gap flag form one range. Reads the index of extents that contain gaps.
    pub fn ranges(&self) -> io::Result<Vec<TimeRange>> {
        let mut out: Vec<TimeRange> = Vec::new();
        let tol = self.gap_tolerance_ms;
        let mut push = |start: i64, end: i64, gap: bool| match out.last_mut() {
            Some(last) if !gap && start - last.end_ms <= tol && start >= last.start_ms => {
                last.end_ms = last.end_ms.max(end);
            }
            _ => out.push(TimeRange {
                start_ms: start,
                end_ms: end,
            }),
        };
        let mut prev_imported = false;
        for e in self.extents() {
            let after_import = std::mem::replace(&mut prev_imported, e.imported());
            if !e.has_gaps() {
                push(e.start_ms, e.end_ms, false);
                continue;
            }
            match self.shared.records(&e) {
                Ok(Some(recs)) => {
                    for (i, r) in recs.iter().enumerate() {
                        push(
                            r.start_unix_ms,
                            r.end_unix_ms(),
                            gap_flag(r, i == 0 && after_import),
                        );
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    warn!(archive = %self.shared.name(), extent = e.name_secs, error = %err, "reading a DVR index failed");
                    push(e.start_ms, e.end_ms, true);
                }
            }
        }
        Ok(out)
    }

    /// The segments overlapping `[from_ms, to_ms)`, ordered, snapped outward: the segment
    /// containing `from_ms` and the one containing `to_ms` are included. With
    /// `to_ms <= from_ms` it returns the segment containing `from_ms`, if any.
    pub fn segments(&self, from_ms: i64, to_ms: i64) -> io::Result<Vec<SegmentMeta>> {
        let point = to_ms <= from_ms;
        let to_ms = if point { from_ms } else { to_ms };
        let extents = self.extents();
        // Extents are ordered and do not overlap in time (the time base is increasing).
        let first = extents.partition_point(|e| e.end_ms <= from_ms);
        let before = first.checked_sub(1).and_then(|i| extents.get(i));
        let mut prev: Option<(i64, u64)> = before.map(|e| (e.end_ms, e.last_seq));
        let mut prev_imported = before.is_some_and(ExtentInfo::imported);
        let mut force_gap = false;
        let mut out = Vec::new();
        for e in &extents[first..] {
            if e.start_ms > to_ms {
                break;
            }
            let after_import = std::mem::replace(&mut prev_imported, e.imported());
            let Some(recs) = self.shared.records(e)? else {
                // Removed meanwhile: a gap.
                force_gap = true;
                prev = None;
                continue;
            };
            for (i, r) in recs.iter().enumerate() {
                let end = r.end_unix_ms().max(r.start_unix_ms + 1);
                let selected = if point {
                    r.start_unix_ms <= from_ms && from_ms < end
                } else {
                    end > from_ms && r.start_unix_ms < to_ms
                };
                if selected {
                    let gap = force_gap || gap_flag(r, i == 0 && after_import);
                    out.push(self.meta(e.name_secs, r, prev, gap));
                    force_gap = false;
                }
                prev = Some((r.end_unix_ms(), r.sequence));
                if r.start_unix_ms >= to_ms {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// The number of segments that start before `start_ms` and begin a discontinuity (a
    /// segment the playlists mark with `EXT-X-DISCONTINUITY`: [`SegmentMeta::discontinuity`]
    /// or [`SegmentMeta::gap_before`]), counted from the oldest extent still in the archive.
    /// This is the `EXT-X-DISCONTINUITY-SEQUENCE` of a sliding playlist whose first segment
    /// starts at `start_ms`.
    ///
    /// The counts of sealed extents are cached (they never change), so only the extent being
    /// written is read on every call. When retention removes an extent that held
    /// discontinuities, the count drops by those.
    pub fn discontinuities_before(&self, start_ms: i64) -> io::Result<u64> {
        let extents = self.extents();
        let tol = self.gap_tolerance_ms;
        let mut prev: Option<(i64, u64)> = None;
        let mut prev_imported = false;
        let mut force_gap = false;
        let mut count = 0u64;
        let boundary = |prev: Option<(i64, u64)>, start: i64, seq: u64| {
            prev.is_some_and(|(end, last)| start - end > tol || seq != last.wrapping_add(1))
        };
        for e in &extents {
            if e.start_ms >= start_ms {
                break;
            }
            let after_import = std::mem::replace(&mut prev_imported, e.imported());
            // Every record of the extent starts before its end.
            let whole = e.sealed() && e.end_ms <= start_ms;
            if whole {
                let cached = lock(&self.shared.disc_counts).get(&e.name_secs).copied();
                if let Some(c) = cached {
                    let first = c.first_disc || (c.first_gap && !after_import);
                    if first || force_gap || boundary(prev, e.start_ms, e.first_seq) {
                        count += 1;
                    }
                    count += c.internal;
                    prev = Some((e.end_ms, e.last_seq));
                    force_gap = false;
                    continue;
                }
            }
            let Some(recs) = self.shared.records(e)? else {
                // Removed meanwhile: the next segment follows a gap.
                force_gap = true;
                prev = None;
                continue;
            };
            let (mut first_disc, mut first_gap) = (false, false);
            let mut internal = 0u64;
            for (i, r) in recs.iter().enumerate() {
                if r.start_unix_ms >= start_ms {
                    break;
                }
                let disc = r.flags & flags::DISCONTINUITY != 0;
                if i == 0 {
                    first_disc = disc;
                    first_gap = r.flags & flags::GAP_BEFORE != 0;
                    let flagged = disc || gap_flag(r, after_import);
                    if flagged || force_gap || boundary(prev, r.start_unix_ms, r.sequence) {
                        count += 1;
                    }
                } else if disc || gap_flag(r, false) || boundary(prev, r.start_unix_ms, r.sequence)
                {
                    internal += 1;
                    count += 1;
                }
                prev = Some((r.end_unix_ms(), r.sequence));
                force_gap = false;
            }
            if whole {
                let mut cache = lock(&self.shared.disc_counts);
                if cache.len() > extents.len() + 16 {
                    let names: std::collections::HashSet<i64> =
                        extents.iter().map(|x| x.name_secs).collect();
                    cache.retain(|k, _| names.contains(k));
                }
                cache.insert(
                    e.name_secs,
                    ExtentDiscontinuities {
                        first_disc,
                        first_gap,
                        internal,
                    },
                );
            }
        }
        Ok(count)
    }

    /// [`ArchiveReader::discontinuities_before`] on the blocking pool.
    pub async fn discontinuities_before_async(&self, start_ms: i64) -> io::Result<u64> {
        let r = self.clone();
        blocking(move || r.discontinuities_before(start_ms)).await
    }

    /// The segment starting exactly at `start_ms`.
    pub fn segment_at(&self, start_ms: i64) -> io::Result<Option<SegmentMeta>> {
        Ok(self
            .segments(start_ms, start_ms)?
            .into_iter()
            .find(|m| m.start_ms == start_ms))
    }

    /// The segment that directly follows `meta` on the same timeline (the next sequence
    /// number, no discontinuity, no gap before it), if it is recorded.
    pub fn successor(&self, meta: &SegmentMeta) -> io::Result<Option<SegmentMeta>> {
        let to = meta.end_ms().saturating_add(self.gap_tolerance_ms.max(1));
        Ok(self
            .segments(meta.start_ms, to)?
            .into_iter()
            .find(|m| m.start_ms > meta.start_ms)
            .filter(|m| {
                m.sequence == meta.sequence.wrapping_add(1) && !m.discontinuity && !m.gap_before
            }))
    }

    /// The first segment of the run `meta` belongs to: walking back from `meta` to the
    /// nearest segment that starts a new timeline or follows a gap (or the oldest segment of
    /// the archive). Extents without a flagged record and without a break before them are
    /// passed over from the extent table alone; at most [`RUN_LOOKBACK`] extents are looked
    /// at (the result is then the first segment of the last one looked at).
    pub fn run_start(&self, meta: &SegmentMeta) -> io::Result<SegmentMeta> {
        if meta.discontinuity || meta.gap_before {
            return Ok(*meta);
        }
        let extents = self.extents();
        let Some(mut idx) = extents.iter().position(|e| e.name_secs == meta.extent) else {
            return Ok(*meta);
        };
        let tol = self.gap_tolerance_ms;
        let mut upto = meta.start_ms;
        for _ in 0..RUN_LOOKBACK {
            let e = extents[idx];
            if e.has_gaps() || e.has_discontinuities() {
                let segs = self.segments(e.start_ms, upto)?;
                if let Some(m) = segs
                    .iter()
                    .rev()
                    .filter(|m| m.extent == e.name_secs && m.start_ms <= upto)
                    .find(|m| m.discontinuity || m.gap_before)
                {
                    return Ok(*m);
                }
            }
            let boundary = idx.checked_sub(1).map(|i| extents[i]).is_none_or(|p| {
                e.start_ms - p.end_ms > tol
                    || e.first_seq != p.last_seq.wrapping_add(1)
                    || e.imported() != p.imported()
            });
            if boundary {
                break;
            }
            idx -= 1;
            upto = extents[idx].end_ms;
        }
        let first = extents[idx].start_ms;
        Ok(self.segment_at(first)?.unwrap_or(*meta))
    }

    /// [`ArchiveReader::successor`] on the blocking pool.
    pub async fn successor_async(&self, meta: SegmentMeta) -> io::Result<Option<SegmentMeta>> {
        let r = self.clone();
        blocking(move || r.successor(&meta)).await
    }

    /// [`ArchiveReader::run_start`] on the blocking pool.
    pub async fn run_start_async(&self, meta: SegmentMeta) -> io::Result<SegmentMeta> {
        let r = self.clone();
        blocking(move || r.run_start(&meta)).await
    }

    /// Reads one segment. `None` when its extent was removed.
    pub fn read(&self, meta: &SegmentMeta) -> io::Result<Option<Bytes>> {
        self.read_prefix(meta, usize::MAX)
    }

    /// Reads the first `max_len` bytes of one segment (the whole segment when it is
    /// shorter), rounded down to whole TS packets when the segment was cut. For pictures
    /// of the first keyframe, which should not load a whole segment. `None` when its extent
    /// was removed.
    pub fn read_prefix(&self, meta: &SegmentMeta, max_len: usize) -> io::Result<Option<Bytes>> {
        let path = extent_paths(&self.shared.dir(), meta.extent).ts;
        let f = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let file_len = f.metadata()?.len();
        check_bounds(meta, file_len)?;
        let mut len = meta.len as usize;
        if max_len < len {
            len = max_len / TS_PACKET * TS_PACKET;
        }
        let mut buf = vec![0u8; len];
        f.read_exact_at(&mut buf, meta.offset)?;
        Ok(Some(Bytes::from(buf)))
    }

    /// A streaming reader over the segments of `[from_ms, to_ms)` (snapped outward), in chunks
    /// of at most `chunk` bytes.
    pub fn range_reader(&self, from_ms: i64, to_ms: i64, chunk: usize) -> io::Result<RangeReader> {
        Ok(RangeReader {
            shared: Arc::clone(&self.shared),
            metas: self.segments(from_ms, to_ms)?.into(),
            chunk: chunk.max(TS_PACKET),
            file: None,
            skip_extent: None,
            pos: 0,
        })
    }

    /// The extents overlapping `[from_ms, to_ms)` (unbounded where `None`) as the extents
    /// protocol lists them, oldest first, at most [`crate::sync::protocol::MAX_LIST`]: committed
    /// lengths, and the checksum of sealed extents (read from their `.sum` sidecar). Blocking.
    pub fn extent_list(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> io::Result<Vec<RemoteExtent>> {
        self.extent_page(from_ms, to_ms).map(|p| p.extents)
    }

    /// [`ArchiveReader::extent_list`] with the `truncated` flag: more extents than
    /// [`MAX_LIST`] are in the window, and only the newest are listed (page backwards with
    /// `to_ms`). The checksums come from a cache filled once per extent. Blocking.
    pub fn extent_page(&self, from_ms: Option<i64>, to_ms: Option<i64>) -> io::Result<ExtentList> {
        let (sealed, active) = {
            let idx = read(&self.shared.index);
            (
                idx.sealed.clone(),
                idx.active.as_ref().map(|a| (a.info, a.records.len())),
            )
        };
        let dir = self.shared.dir();
        let wanted = |e: &ExtentInfo| {
            from_ms.is_none_or(|f| e.end_ms > f) && to_ms.is_none_or(|t| e.start_ms < t)
        };
        let mut out = Vec::new();
        let all: Vec<&ExtentInfo> = sealed.iter().filter(|e| wanted(e)).collect();
        // The newest ones only: a longer archive is paged with `to=`.
        let skip = all
            .len()
            .saturating_sub(MAX_LIST - usize::from(active.is_some()));
        let truncated = skip > 0;
        for e in &all[skip..] {
            let sha256 = match self.digest(&dir, e.name_secs) {
                Ok(s) => s,
                // Removed meanwhile (retention): not listed.
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            out.push(remote_extent(e, true, e.records, Some(sha256)));
        }
        if let Some((info, records)) = active.filter(|(i, _)| wanted(i)) {
            out.push(remote_extent(
                &info,
                false,
                u32::try_from(records).unwrap_or(u32::MAX),
                None,
            ));
        }
        Ok(ExtentList {
            extents: out,
            truncated,
        })
    }

    /// The checksum of sealed extent `name`, from the cache or its `.sum`.
    fn digest(&self, dir: &std::path::Path, name: i64) -> io::Result<String> {
        if let Some(d) = lock(&self.shared.digests).get(&name) {
            return Ok(d.clone());
        }
        let d = read_sum(&extent_paths(dir, name).sum)?;
        let still = read(&self.shared.index)
            .sealed
            .iter()
            .any(|e| e.name_secs == name);
        if still {
            lock(&self.shared.digests).insert(name, d.clone());
        }
        Ok(d)
    }

    /// The committed length of `file` of extent `name` (see [`crate::sync::protocol`]) and
    /// whether the extent is sealed; `None` when it does not exist.
    #[must_use]
    pub fn committed_len(&self, name: i64, file: ExtentFile) -> Option<(u64, bool)> {
        let idx = read(&self.shared.index);
        if let Some(a) = idx.active.as_ref().filter(|a| a.info.name_secs == name) {
            let len = match file {
                ExtentFile::Index => HEADER_LEN as u64 + a.records.len() as u64 * RECORD_LEN as u64,
                ExtentFile::Data => a.info.data_len,
            };
            return Some((len, false));
        }
        let e = idx.sealed.iter().find(|e| e.name_secs == name)?;
        let len = match file {
            ExtentFile::Index => HEADER_LEN as u64 + (u64::from(e.records) + 1) * RECORD_LEN as u64,
            ExtentFile::Data => e.data_len,
        };
        Some((len, true))
    }

    /// At most `max_len` (capped at [`crate::sync::protocol::MAX_READ`]) committed bytes of
    /// `file` of extent `name` from `offset`, the committed length and whether the extent is
    /// sealed. The bytes are empty when `offset` is at or past the committed length; `None`
    /// when the extent does not exist (any more). Blocking.
    pub fn read_extent(
        &self,
        name: i64,
        file: ExtentFile,
        offset: u64,
        max_len: u64,
    ) -> io::Result<Option<(Bytes, u64, bool)>> {
        let Some((len, sealed)) = self.committed_len(name, file) else {
            return Ok(None);
        };
        let n = len.saturating_sub(offset).min(max_len).min(MAX_READ);
        if n == 0 {
            return Ok(Some((Bytes::new(), len, sealed)));
        }
        let paths = extent_paths(&self.shared.dir(), name);
        let path = match file {
            ExtentFile::Index => paths.idx,
            ExtentFile::Data => paths.ts,
        };
        let f = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if f.metadata()?.len() < offset + n {
            return Err(invalid(format!(
                "{}: shorter than its committed length",
                path.display()
            )));
        }
        let mut buf = vec![0u8; n as usize];
        f.read_exact_at(&mut buf, offset)?;
        Ok(Some((Bytes::from(buf), len, sealed)))
    }

    /// [`ArchiveReader::extent_list`] on the blocking pool.
    pub async fn extent_list_async(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> io::Result<Vec<RemoteExtent>> {
        let r = self.clone();
        blocking(move || r.extent_list(from_ms, to_ms)).await
    }

    /// [`ArchiveReader::extent_page`] on the blocking pool.
    pub async fn extent_page_async(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> io::Result<ExtentList> {
        let r = self.clone();
        blocking(move || r.extent_page(from_ms, to_ms)).await
    }

    /// [`ArchiveReader::read_extent`] on the blocking pool.
    pub async fn read_extent_async(
        &self,
        name: i64,
        file: ExtentFile,
        offset: u64,
        max_len: u64,
    ) -> io::Result<Option<(Bytes, u64, bool)>> {
        let r = self.clone();
        blocking(move || r.read_extent(name, file, offset, max_len)).await
    }

    /// [`ArchiveReader::ranges`] on the blocking pool.
    pub async fn ranges_async(&self) -> io::Result<Vec<TimeRange>> {
        let r = self.clone();
        blocking(move || r.ranges()).await
    }

    /// [`ArchiveReader::segments`] on the blocking pool.
    pub async fn segments_async(&self, from_ms: i64, to_ms: i64) -> io::Result<Vec<SegmentMeta>> {
        let r = self.clone();
        blocking(move || r.segments(from_ms, to_ms)).await
    }

    /// [`ArchiveReader::segment_at`] on the blocking pool.
    pub async fn segment_at_async(&self, start_ms: i64) -> io::Result<Option<SegmentMeta>> {
        let r = self.clone();
        blocking(move || r.segment_at(start_ms)).await
    }

    /// [`ArchiveReader::read_prefix`] on the blocking pool.
    pub async fn read_prefix_async(
        &self,
        meta: SegmentMeta,
        max_len: usize,
    ) -> io::Result<Option<Bytes>> {
        let r = self.clone();
        blocking(move || r.read_prefix(&meta, max_len)).await
    }

    /// [`ArchiveReader::read`] on the blocking pool.
    pub async fn read_async(&self, meta: SegmentMeta) -> io::Result<Option<Bytes>> {
        let r = self.clone();
        blocking(move || r.read(&meta)).await
    }

    /// Streams `[from_ms, to_ms)` through a bounded channel fed by a blocking task (must be
    /// called inside a Tokio runtime). Dropping the receiver stops the reads.
    pub fn stream(
        &self,
        from_ms: i64,
        to_ms: i64,
        chunk: usize,
    ) -> mpsc::Receiver<io::Result<Bytes>> {
        let (tx, rx) = mpsc::channel(4);
        let r = self.clone();
        tokio::task::spawn_blocking(move || {
            let rr = match r.range_reader(from_ms, to_ms, chunk) {
                Ok(rr) => rr,
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            };
            for item in rr {
                if tx.blocking_send(item).is_err() {
                    break;
                }
            }
        });
        rx
    }

    fn meta(
        &self,
        extent: i64,
        r: &Record,
        prev: Option<(i64, u64)>,
        flagged_gap: bool,
    ) -> SegmentMeta {
        let gap = flagged_gap
            || prev.is_some_and(|(end, _)| r.start_unix_ms - end > self.gap_tolerance_ms);
        let disc = r.flags & flags::DISCONTINUITY != 0
            || prev.is_some_and(|(_, seq)| r.sequence != seq.wrapping_add(1));
        SegmentMeta {
            extent,
            sequence: r.sequence,
            start_ms: r.start_unix_ms,
            duration_90k: r.duration_90k,
            start_pts: r.pts(),
            offset: r.offset,
            len: r.len,
            discontinuity: disc,
            keyframe: r.flags & flags::KEYFRAME != 0,
            gap_before: gap,
        }
    }
}

const TS_PACKET: usize = 188;

/// The list entry of an extent with `records` committed records.
fn remote_extent(
    e: &ExtentInfo,
    sealed: bool,
    records: u32,
    sha256: Option<String>,
) -> RemoteExtent {
    let (day, name) = extent_name(e.name_secs);
    RemoteExtent {
        day,
        name,
        start_ms: e.start_ms,
        end_ms: e.end_ms,
        first_seq: e.first_seq,
        last_seq: e.last_seq,
        sealed,
        data_len: e.data_len,
        index_len: HEADER_LEN as u64 + (u64::from(records) + u64::from(sealed)) * RECORD_LEN as u64,
        records,
        sha256,
    }
}

/// The hex digest of a `.sum` sidecar.
pub(crate) fn read_sum(path: &std::path::Path) -> io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    let hex = text.get(..64).unwrap_or_default();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex.to_ascii_lowercase())
    } else {
        Err(invalid(format!("{}: not a checksum", path.display())))
    }
}

fn check_bounds(meta: &SegmentMeta, file_len: u64) -> io::Result<()> {
    let end = meta.offset.checked_add(u64::from(meta.len));
    if meta.len as usize > MAX_SEGMENT_LEN || end.is_none_or(|e| e > file_len) {
        return Err(invalid(format!(
            "segment {} (offset {}, length {}) outside the data file ({file_len} bytes)",
            meta.sequence, meta.offset, meta.len
        )));
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| io::Error::other(format!("blocking task failed: {e}")))?
}

/// Streams the bytes of a list of segments with positioned reads. Segments of a removed extent
/// are skipped (a gap).
#[derive(Debug)]
pub struct RangeReader {
    shared: Arc<ArchiveShared>,
    metas: VecDeque<SegmentMeta>,
    chunk: usize,
    file: Option<(i64, File, u64)>,
    skip_extent: Option<i64>,
    pos: u64,
}

impl RangeReader {
    /// The segments not yet (completely) read.
    #[must_use]
    pub fn remaining(&self) -> &VecDeque<SegmentMeta> {
        &self.metas
    }
}

impl Iterator for RangeReader {
    type Item = io::Result<Bytes>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let meta = *self.metas.front()?;
            if self.skip_extent == Some(meta.extent) {
                self.metas.pop_front();
                self.pos = 0;
                continue;
            }
            if self.file.as_ref().is_none_or(|(e, _, _)| *e != meta.extent) {
                let path = extent_paths(&self.shared.dir(), meta.extent).ts;
                match File::open(&path).and_then(|f| f.metadata().map(|m| (f, m.len()))) {
                    Ok((f, len)) => self.file = Some((meta.extent, f, len)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        self.skip_extent = Some(meta.extent);
                        continue;
                    }
                    Err(e) => {
                        self.metas.clear();
                        return Some(Err(e));
                    }
                }
            }
            let (_, f, file_len) = self.file.as_ref()?;
            if let Err(e) = check_bounds(&meta, *file_len) {
                self.metas.clear();
                return Some(Err(e));
            }
            let remaining = u64::from(meta.len) - self.pos;
            let n = remaining.min(self.chunk as u64) as usize;
            let mut buf = vec![0u8; n];
            if let Err(e) = f.read_exact_at(&mut buf, meta.offset + self.pos) {
                self.metas.clear();
                return Some(Err(e));
            }
            self.pos += n as u64;
            if self.pos >= u64::from(meta.len) {
                self.metas.pop_front();
                self.pos = 0;
            }
            return Some(Ok(Bytes::from(buf)));
        }
    }
}
