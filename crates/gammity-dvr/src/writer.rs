//! [`ArchiveWriter`]: the synchronous writer of one archive.
//!
//! - Extents roll at the first segment boundary after 600 s or 1 GiB ([`RollPolicy`]); a new
//!   writer (recorder start) always starts a new extent.
//! - Time base: the wall clock of the first packet of each segment, forced strictly
//!   increasing (a clock stepping backwards is clamped).
//! - `sequence` is an archive counter that never restarts: `stream.json` holds a high-water
//!   mark, bumped in steps of [`HWM_STEP`] before any sequence at or above it is used, so a
//!   crash never reuses a number. At every start, and after every hole while the writer stays
//!   open (off air, paused), the counter also jumps by the downtime in seconds (numbers a
//!   gap repair can fill in later).
//! - A segment gets the gap flag when segments were dropped before it, the recorder was down,
//!   or its start is more than the gap tolerance after the end of the previous one.
//!
//! The writer does blocking I/O; the manager runs it on its I/O threads.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::extent::{ExtentWriter, RecordInput, RollPolicy, extent_paths, write_file_atomic};
use crate::format::{Header, Record, flags};
use crate::index::{ActiveExtent, ArchiveShared, ExtentInfo, SegmentData, write};
use crate::reader::read_sum;
use crate::recover::recover_extent;
use crate::sealed::SealedExtent;

/// The sequence high-water mark is bumped in steps of this size.
pub const HWM_STEP: u64 = 10_000;
/// Name of the per-archive state file.
pub const STREAM_FILE: &str = "stream.json";

/// Settings of an [`ArchiveWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriterConfig {
    /// When extents roll.
    pub roll: RollPolicy,
    /// Both files of the active extent are synced at least this often (default 2 s).
    pub sync_interval_ms: i64,
    /// A segment starting more than this after the end of the previous one gets the gap
    /// flag (default 2 s).
    pub gap_tolerance_ms: i64,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self {
            roll: RollPolicy::default(),
            sync_interval_ms: 2000,
            gap_tolerance_ms: 2000,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StreamFile {
    version: u32,
    stream: String,
    /// Sequences below this may have been used.
    sequence_high_water: u64,
}

/// The writer of one archive.
#[derive(Debug)]
pub struct ArchiveWriter {
    shared: Arc<ArchiveShared>,
    cfg: WriterConfig,
    active: Option<ExtentWriter>,
    next_seq: u64,
    hwm: u64,
    last_start_ms: Option<i64>,
    last_end_ms: Option<i64>,
    last_name_secs: Option<i64>,
    pending_gap: bool,
    first_after_open: bool,
    last_sync_ms: i64,
    scratch: Vec<u8>,
    pending_repair: Vec<i64>,
}

impl ArchiveWriter {
    /// Opens the writer of an archive (recorder start): loads the sequence high-water mark,
    /// jumps the counter by the downtime and reserves the next block of sequences.
    pub(crate) fn open(
        shared: Arc<ArchiveShared>,
        cfg: WriterConfig,
        now_ms: i64,
    ) -> io::Result<Self> {
        let dir = shared.dir();
        let stored = load_stream_file(&dir);
        let mut pending_repair = Vec::new();
        let (last, had_data) = {
            let mut idx = write(&shared.index);
            // A writer that was dropped without closing leaves its extent unsealed.
            if let Some(a) = idx.active.take() {
                pending_repair.push(a.info.name_secs);
                idx.sealed.push(a.info);
            }
            (idx.last().copied(), idx.last().is_some())
        };
        let base = stored
            .unwrap_or(0)
            .max(last.map_or(0, |e| e.last_seq.saturating_add(1)));
        let downtime_s = last.map_or(0, |e| (now_ms.saturating_sub(e.end_ms)).max(0) / 1000) as u64;
        let mut w = Self {
            shared,
            cfg,
            active: None,
            next_seq: base.saturating_add(downtime_s),
            hwm: 0,
            last_start_ms: last.map(|e| e.end_ms.max(e.start_ms)),
            last_end_ms: last.map(|e| e.end_ms),
            last_name_secs: last.map(|e| e.name_secs),
            pending_gap: false,
            first_after_open: had_data,
            last_sync_ms: now_ms,
            scratch: Vec::new(),
            pending_repair,
        };
        w.retry_repairs();
        w.store_hwm(w.next_seq.saturating_add(HWM_STEP))?;
        Ok(w)
    }

    /// The sequence the next segment gets (without drops in between).
    #[must_use]
    pub fn next_sequence(&self) -> u64 {
        self.next_seq
    }

    /// The extent being written.
    #[must_use]
    pub fn active_extent(&self) -> Option<&ExtentWriter> {
        self.active.as_ref()
    }

    /// Notes `skipped` segments that were not recorded (dropped): the next record gets the gap
    /// flag and the sequence moves on by `skipped`.
    pub fn note_gap(&mut self, skipped: u64) {
        self.pending_gap = true;
        self.next_seq = self.next_seq.saturating_add(skipped);
    }

    /// Writes one segment whose first packet arrived at `wall_ms`.
    pub fn write(&mut self, seg: &SegmentData, wall_ms: i64, now_ms: i64) -> io::Result<Record> {
        let start = match self.last_start_ms {
            Some(prev) => wall_ms.max(prev.saturating_add(1)),
            None => wall_ms,
        };
        let mut f = 0u16;
        if seg.discontinuity || self.first_after_open {
            f |= flags::DISCONTINUITY;
        }
        if seg.keyframe {
            f |= flags::KEYFRAME;
        }
        let time_gap = self
            .last_end_ms
            .is_some_and(|end| start.saturating_sub(end) > self.cfg.gap_tolerance_ms);
        if self.pending_gap || time_gap {
            f |= flags::GAP_BEFORE;
        }
        if time_gap
            && !self.first_after_open
            && !self.pending_gap
            && let Some(end) = self.last_end_ms
        {
            // A hole while the writer stayed open (the stream went off air, the archive was
            // paused): numbers are reserved for it as at a restart (AD-17), so a repair can
            // fill it later. (Dropped segments have their numbers skipped already.)
            let secs = u64::try_from(start.saturating_sub(end) / 1000).unwrap_or(0);
            self.next_seq = self.next_seq.saturating_add(secs);
        }

        if self
            .active
            .as_ref()
            .is_some_and(|a| a.should_roll(start, &self.cfg.roll))
        {
            self.close_extent()?;
        }
        if self.active.is_none() {
            self.retry_repairs();
            self.active = Some(self.create_extent(start)?);
        }
        let seq = self.next_seq;
        if seq >= self.hwm {
            self.store_hwm(seq.saturating_add(HWM_STEP))?;
        }
        let input = RecordInput {
            sequence: seq,
            start_unix_ms: start,
            start_pts: seg.start_pts,
            duration_90k: u32::try_from(seg.duration_90k).unwrap_or(u32::MAX),
            flags: f,
        };
        let Some(active) = self.active.as_mut() else {
            return Err(io::Error::other("no active extent"));
        };
        let rec = match active.append_segment(&seg.parts, input, &mut self.scratch) {
            Ok(r) => r,
            Err(e) => {
                if e.kind() != io::ErrorKind::InvalidInput {
                    self.fail_extent();
                }
                self.pending_gap = true;
                return Err(e);
            }
        };
        self.next_seq = seq + 1;
        self.last_start_ms = Some(start);
        self.last_end_ms = Some(rec.end_unix_ms());
        self.pending_gap = false;
        self.first_after_open = false;
        if let Some(info) = active.info() {
            let mut idx = write(&self.shared.index);
            match &mut idx.active {
                Some(a) if a.info.name_secs == info.name_secs => {
                    a.info = info;
                    a.records.push(rec);
                }
                _ => {
                    idx.active = Some(ActiveExtent {
                        info,
                        records: vec![rec],
                    });
                }
            }
        }
        self.maybe_sync(now_ms)?;
        Ok(rec)
    }

    /// Syncs the active extent if the last sync is older than the sync interval.
    pub fn maybe_sync(&mut self, now_ms: i64) -> io::Result<()> {
        if now_ms.saturating_sub(self.last_sync_ms) >= self.cfg.sync_interval_ms {
            self.sync()?;
            self.last_sync_ms = now_ms;
        }
        Ok(())
    }

    /// Syncs the active extent now.
    pub fn sync(&mut self) -> io::Result<()> {
        if let Some(a) = self.active.as_mut()
            && let Err(e) = a.sync()
        {
            self.fail_extent();
            return Err(e);
        }
        Ok(())
    }

    /// Seals the active extent; the next segment starts a new one.
    pub fn close_extent(&mut self) -> io::Result<()> {
        let Some(w) = self.active.take() else {
            return Ok(());
        };
        let name = w.name_secs();
        let info = w.info();
        match w.seal() {
            Ok(sealed) => {
                self.finish_extent(name, sealed);
                Ok(())
            }
            Err(e) => {
                self.park_unsealed(name, info);
                Err(e)
            }
        }
    }

    /// Closes the writer (recorder stop): seals the active extent and stores the exact next
    /// sequence as the high-water mark.
    pub fn close(mut self) -> io::Result<()> {
        self.close_extent()?;
        self.retry_repairs();
        if self.pending_repair.is_empty() {
            self.store_hwm(self.next_seq)?;
        }
        Ok(())
    }

    fn create_extent(&mut self, start_ms: i64) -> io::Result<ExtentWriter> {
        let dir = self.shared.dir();
        let mut name = start_ms.div_euclid(1000);
        if let Some(last) = self.last_name_secs {
            name = name.max(last + 1);
        }
        let header = Header::new(self.shared.stream_hash, start_ms);
        let mut attempts = 0;
        loop {
            match ExtentWriter::create(&dir, name, header) {
                Ok(w) => {
                    self.last_name_secs = Some(name);
                    return Ok(w);
                }
                // Files of that name exist (e.g. an extent of a newer format that recovery
                // skipped): take the next second.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 100 => {
                    attempts += 1;
                    name += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The active extent failed: cut it back to what was committed and seal that.
    fn fail_extent(&mut self) {
        let Some(w) = self.active.take() else {
            return;
        };
        let name = w.name_secs();
        let info = w.info();
        match w.abandon() {
            Ok(sealed) => self.finish_extent(name, sealed),
            Err(e) => {
                warn!(archive = %self.shared.name(), error = %e, "sealing a failed DVR extent failed, retrying later");
                self.park_unsealed(name, info);
            }
        }
    }

    fn finish_extent(&mut self, name: i64, sealed: Option<ExtentInfo>) {
        let mut idx = write(&self.shared.index);
        if idx
            .active
            .as_ref()
            .is_some_and(|a| a.info.name_secs == name)
        {
            idx.active = None;
        }
        idx.sealed.retain(|e| e.name_secs != name);
        let announce = sealed;
        if let Some(info) = sealed {
            idx.sealed.push(info);
            idx.sealed.sort_by_key(|e| e.name_secs);
        }
        drop(idx);
        if let Some(info) = announce {
            self.announce(&info);
        }
    }

    /// Tells the subscriber (the `record.done` hook) that `info` is sealed. Runs on the I/O
    /// thread: reads the small `.sum` sidecar, never waits for the receiver.
    fn announce(&self, info: &ExtentInfo) {
        let Some(hub) = self.shared.sealed.get() else {
            return;
        };
        if !info.sealed() || !hub.wanted() {
            return;
        }
        let dir = self.shared.dir();
        let paths = extent_paths(&dir, info.name_secs);
        let sha256 = match read_sum(&paths.sum) {
            Ok(d) => d,
            Err(e) => {
                warn!(archive = %self.shared.name(), error = %e, "reading the checksum of a sealed extent failed, not announced");
                return;
            }
        };
        let name = self.shared.name();
        let relative = paths.ts.strip_prefix(&dir).map_or_else(
            |_| paths.ts.to_string_lossy().into_owned(),
            |p| format!("{name}/{}", p.to_string_lossy()),
        );
        hub.publish(SealedExtent {
            archive: name,
            path: relative,
            from_ms: info.start_ms,
            to_ms: info.end_ms,
            bytes: info.data_len,
            sha256,
        });
    }

    /// Keeps an extent that could not be sealed visible (unsealed) and repairs it later.
    fn park_unsealed(&mut self, name: i64, info: Option<ExtentInfo>) {
        let mut idx = write(&self.shared.index);
        if idx
            .active
            .as_ref()
            .is_some_and(|a| a.info.name_secs == name)
        {
            idx.active = None;
        }
        if let Some(info) = info
            && !idx.sealed.iter().any(|e| e.name_secs == name)
        {
            idx.sealed.push(info);
            idx.sealed.sort_by_key(|e| e.name_secs);
        }
        drop(idx);
        if !self.pending_repair.contains(&name) {
            self.pending_repair.push(name);
        }
    }

    fn retry_repairs(&mut self) {
        if self.pending_repair.is_empty() {
            return;
        }
        let dir = self.shared.dir();
        let pending = std::mem::take(&mut self.pending_repair);
        for name in pending {
            match recover_extent(&dir, name) {
                Ok(sealed) => self.finish_extent(name, sealed),
                Err(_) => self.pending_repair.push(name),
            }
        }
        // Repairs may have dropped records: the index changed under the readers.
        let mut cache = crate::index::lock(&self.shared.cache);
        cache.clear();
    }

    fn store_hwm(&mut self, hwm: u64) -> io::Result<()> {
        let dir = self.shared.dir();
        let file = StreamFile {
            version: 1,
            stream: self.shared.name(),
            sequence_high_water: hwm,
        };
        let data = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
        write_file_atomic(&dir.join(STREAM_FILE), &data)?;
        self.hwm = hwm;
        Ok(())
    }
}

/// The stored sequence high-water mark (`None` when missing or unreadable).
fn load_stream_file(dir: &Path) -> Option<u64> {
    let data = match fs::read(dir.join(STREAM_FILE)) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => {
            warn!(dir = %dir.display(), error = %e, "reading the DVR stream file failed");
            return None;
        }
    };
    if data.len() > 64 * 1024 {
        warn!(dir = %dir.display(), "DVR stream file too large, ignored");
        return None;
    }
    match serde_json::from_slice::<StreamFile>(&data) {
        Ok(f) => Some(f.sequence_high_water),
        Err(e) => {
            warn!(dir = %dir.display(), error = %e, "DVR stream file unreadable, ignored");
            None
        }
    }
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;
