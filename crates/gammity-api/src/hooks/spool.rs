//! The on-disk spool of a notify hook: `<data_dir>/hooks/<endpoint id>/` (JSON Lines segments
//! and the acknowledged position), bounded by size and age (AD-H20 of the hooks plan).
//!
//! Layout of the directory (owner-only, created on demand):
//!
//! - `<first seq, 20 digits>.jsonl`: append-only segments of at most 8 MiB (smaller for a small
//!   spool, so the size bound can always drop whole segments). One line per event:
//!   `{"seq":N,"t":<unix ms>,"e":<event>}`.
//! - `position`: the highest `seq` that is done (acknowledged by the receiver, refused, or
//!   dropped by a bound), written atomically (temporary file and rename).
//! - `epoch`: a random id made with the spool. `seq` counts within it: when `seq` starts at 1
//!   again (the spool was removed and made anew, or an in-memory spool after a restart) the
//!   epoch is a new one, so a receiver dedupes by (`epoch`, `seq`).
//!
//! `seq` is assigned at append and survives restarts: the next one follows the larger of the
//! last line on disk and `position`. Events are only handed out for sending once they are
//! synced, so a `seq` that reached a receiver is never reused after a crash. At start the last
//! segment is checked line by line and a torn tail is cut off.
//!
//! When the directory cannot be used the spool keeps its segments in memory (same bounds), and
//! says why in [`Spool::degraded`]; it never stops a stream. Every method does blocking I/O:
//! call it on the blocking pool. Nothing here knows what the events are.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read as _, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Largest segment.
pub const SEGMENT_MAX: u64 = 8 * 1024 * 1024;
/// Smallest segment (a spool of 1 MiB has segments of 256 KiB).
const SEGMENT_MIN: u64 = 64 * 1024;
/// The acknowledged position.
const POSITION: &str = "position";
const POSITION_TMP: &str = "position.tmp";
/// The epoch of the spool.
const EPOCH: &str = "epoch";
const EPOCH_TMP: &str = "epoch.tmp";
/// Longest epoch accepted from disk.
const EPOCH_MAX_LEN: usize = 64;
const SEGMENT_EXT: &str = "jsonl";

/// The bounds of a spool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// Most bytes kept (`spool_mb`).
    pub max_bytes: u64,
    /// Oldest event kept, in milliseconds (`max_age_s`).
    pub max_age_ms: u64,
}

impl Bounds {
    /// The segment size for these bounds: a quarter of the spool, between 64 KiB and 8 MiB.
    fn segment_max(self) -> u64 {
        (self.max_bytes / 4).clamp(SEGMENT_MIN, SEGMENT_MAX)
    }
}

/// Events the spool dropped, by reason.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Drops {
    /// Oldest events dropped to stay within `spool_mb`.
    pub spool_full: u64,
    /// Events older than `max_age_s`.
    pub expired: u64,
    /// Events lost to a failing disk (a write that failed, a segment that cannot be read).
    pub disk_error: u64,
}

impl Drops {
    /// Whether nothing was dropped.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A batch read from the spool: the events after the done position, in `seq` order, each
/// with its `seq` added.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub events: Vec<Value>,
    /// `seq` of the first and of the last event.
    pub first: u64,
    pub last: u64,
    /// Append time (Unix ms) of the last event.
    pub last_t: u64,
}

/// What a read gave.
#[derive(Debug, Default)]
pub struct Read {
    /// `None`: nothing to send (yet).
    pub batch: Option<Batch>,
    pub drops: Drops,
    /// Events are waiting but cannot be handed out now (syncing them failed): the caller
    /// should pause before it reads again.
    pub stalled: bool,
}

/// One segment.
#[derive(Debug, Clone)]
struct Segment {
    first: u64,
    last: u64,
    /// Append times (Unix ms) of the first and the last event.
    first_t: u64,
    last_t: u64,
    bytes: u64,
    /// The lines of a segment of an in-memory spool.
    data: Vec<u8>,
}

impl Segment {
    fn empty(first: u64) -> Self {
        Self {
            first,
            last: first.saturating_sub(1),
            first_t: 0,
            last_t: 0,
            bytes: 0,
            data: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.bytes == 0
    }
}

/// Where a line starts: the line with `seq` begins `offset` bytes into segment `segment`
/// (named by its first `seq`). Saves scanning a segment from its start for every batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    seq: u64,
    segment: u64,
    offset: u64,
}

/// The spool of one notify hook.
#[derive(Debug)]
pub struct Spool {
    /// `None`: in memory.
    dir: Option<PathBuf>,
    segments: VecDeque<Segment>,
    /// The last segment, open for appending (disk only).
    active: Option<File>,
    /// Highest `seq` that is done (acknowledged, refused or dropped).
    done: u64,
    /// Highest `seq` assigned.
    last: u64,
    /// Highest `seq` known to be on stable storage.
    synced: u64,
    /// Append time of the last event (times never go backwards within a spool).
    last_t: u64,
    /// Bytes of all segments.
    bytes: u64,
    /// Read marks: the start of the batch last read and the line after it.
    marks: [Option<Mark>; 2],
    /// `seq` and append time of the first event not done, when known.
    head_t: Option<(u64, u64)>,
    /// `seq` and append time of the last event of the batch last read.
    read_last: Option<(u64, u64)>,
    /// The id within which `seq` counts.
    epoch: String,
    degraded: Option<String>,
}

impl Spool {
    /// Opens the spool in `dir` (creating it, owner-only) and recovers what is there. When
    /// `dir` is `None` or cannot be used, the spool lives in memory and [`Spool::degraded`]
    /// says why.
    #[must_use]
    pub fn open(dir: Option<&Path>) -> Self {
        let Some(dir) = dir else {
            return Self::memory(Some(
                "no data directory: events are queued in memory only".to_owned(),
            ));
        };
        match Self::open_disk(dir) {
            Ok(spool) => spool,
            Err(e) => Self::memory(Some(format!(
                "the spool directory cannot be used ({e}): events are queued in memory only and are lost on restart"
            ))),
        }
    }

    /// An in-memory spool.
    #[must_use]
    pub fn memory(degraded: Option<String>) -> Self {
        Self {
            dir: None,
            segments: VecDeque::new(),
            active: None,
            done: 0,
            last: 0,
            synced: 0,
            last_t: 0,
            bytes: 0,
            marks: [None; 2],
            head_t: None,
            read_last: None,
            epoch: new_epoch(),
            degraded,
        }
    }

    fn open_disk(dir: &Path) -> io::Result<Self> {
        create_private_dir(dir)?;
        let done = match fs::read_to_string(dir.join(POSITION)) {
            Ok(s) => s.trim().parse::<u64>().unwrap_or(0),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let mut firsts: Vec<u64> = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some(SEGMENT_EXT) {
                continue;
            }
            if let Some(first) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok())
            {
                firsts.push(first);
            }
        }
        firsts.sort_unstable();
        let mut spool = Self::memory(None);
        spool.dir = Some(dir.to_path_buf());
        spool.epoch = open_epoch(dir)?;
        spool.done = done;
        let count = firsts.len();
        for (i, first) in firsts.into_iter().enumerate() {
            let path = segment_path(dir, first);
            let Some(segment) = recover_segment(&path, first, i + 1 == count)? else {
                fs::remove_file(&path)?;
                continue;
            };
            spool.last = spool.last.max(segment.last);
            spool.last_t = spool.last_t.max(segment.last_t);
            spool.bytes += segment.bytes;
            spool.segments.push_back(segment);
        }
        spool.last = spool.last.max(spool.done);
        spool.synced = spool.last;
        // Proves the directory is writable and drops what is done already.
        spool.write_position()?;
        spool.remove_done()?;
        Ok(spool)
    }

    /// Why the spool is not on disk, if it is not (or why the disk failed last).
    #[must_use]
    pub fn degraded(&self) -> Option<&str> {
        self.degraded.as_deref()
    }

    /// The id within which `seq` counts: stable for the life of the spool (on disk: across
    /// restarts), new whenever `seq` starts over.
    #[must_use]
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Whether the spool is on disk.
    #[must_use]
    pub fn on_disk(&self) -> bool {
        self.dir.is_some()
    }

    /// Highest `seq` assigned.
    #[must_use]
    pub fn last_seq(&self) -> u64 {
        self.last
    }

    /// Highest `seq` that is done.
    #[must_use]
    pub fn done(&self) -> u64 {
        self.done
    }

    /// Events not done yet.
    #[must_use]
    pub fn pending(&self) -> u64 {
        self.last.saturating_sub(self.done)
    }

    /// Bytes of the segments.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Append time (Unix ms) of the oldest event not done (an estimate when that event was not
    /// read yet: never younger than the event).
    #[must_use]
    pub fn oldest_t(&self) -> Option<u64> {
        if self.pending() == 0 {
            return None;
        }
        if let Some((seq, t)) = self.head_t
            && seq == self.done + 1
        {
            return Some(t);
        }
        self.segments
            .iter()
            .find(|s| s.last > self.done)
            .map(|s| s.first_t)
    }

    /// Appends `events` (JSON objects; anything else is skipped), assigning each the next
    /// `seq`, then keeps the spool within `bounds.max_bytes` by dropping the oldest segments.
    /// A write that fails drops the events it was writing (counted as `disk_error`).
    pub fn append(&mut self, events: Vec<Value>, now_ms: u64, bounds: Bounds) -> Drops {
        let mut drops = Drops::default();
        let t = now_ms.max(self.last_t);
        let segment_max = bounds.segment_max();
        let mut events = events.into_iter().filter(Value::is_object).peekable();
        let mut line = Vec::new();
        let mut chunk = Vec::new();
        while events.peek().is_some() {
            let rotate = self
                .segments
                .back()
                .is_none_or(|s| !s.is_empty() && s.bytes >= segment_max);
            if rotate && let Err(e) = self.start_segment() {
                drops.disk_error += u64::try_from(events.count()).unwrap_or(u64::MAX);
                self.disk_failed("writing the spool failed", &e);
                break;
            }
            let room = segment_max.saturating_sub(self.segments.back().map_or(0, |s| s.bytes));
            chunk.clear();
            let mut count = 0u64;
            while let Some(event) = events.peek() {
                line.clear();
                encode_line(&mut line, self.last + count + 1, t, event);
                if count > 0 && (chunk.len() + line.len()) as u64 > room {
                    break;
                }
                chunk.extend_from_slice(&line);
                count += 1;
                events.next();
            }
            if let Err(e) = self.write_chunk(&chunk) {
                drops.disk_error += count + u64::try_from(events.count()).unwrap_or(u64::MAX);
                self.disk_failed("writing the spool failed", &e);
                break;
            }
            let bytes = chunk.len() as u64;
            let first = self.last + 1;
            self.last += count;
            self.last_t = t;
            self.bytes += bytes;
            if let Some(segment) = self.segments.back_mut() {
                if segment.is_empty() {
                    segment.first = first;
                    segment.first_t = t;
                }
                segment.last = self.last;
                segment.last_t = t;
                segment.bytes += bytes;
                if self.dir.is_none() {
                    segment.data.extend_from_slice(&chunk);
                }
            }
            if self.dir.is_none() {
                self.synced = self.last;
            }
        }
        drops.spool_full += self.enforce_size(bounds.max_bytes);
        drops
    }

    /// Opens a new last segment (the old one is synced and closed first).
    fn start_segment(&mut self) -> io::Result<()> {
        self.sync()?;
        self.active = None;
        // An empty last segment (its file was never created) is reused.
        if self.segments.back().is_some_and(Segment::is_empty) {
            return Ok(());
        }
        self.segments.push_back(Segment::empty(self.last + 1));
        Ok(())
    }

    /// Writes `chunk` to the end of the last segment; on failure nothing of it stays.
    fn write_chunk(&mut self, chunk: &[u8]) -> io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let Some(segment) = self.segments.back() else {
            return Err(io::Error::other("no segment"));
        };
        let path = segment_path(dir, segment.first);
        let before = segment.bytes;
        if self.active.is_none() {
            self.active = Some(open_append(&path, before == 0)?);
        }
        let Some(file) = self.active.as_mut() else {
            return Err(io::Error::other("no segment"));
        };
        if let Err(e) = file.write_all(chunk) {
            // Cut what made it, so no half line stays behind.
            let _ = file.set_len(before);
            self.active = None;
            if before == 0 {
                let _ = fs::remove_file(&path);
            }
            return Err(e);
        }
        Ok(())
    }

    /// Drops the oldest segments while the spool is larger than `max_bytes` (the last one
    /// stays). Returns the events dropped that were not done.
    fn enforce_size(&mut self, max_bytes: u64) -> u64 {
        let mut dropped = 0;
        while self.bytes > max_bytes && self.segments.len() > 1 {
            dropped += self.drop_front();
        }
        if dropped > 0 {
            self.position_changed();
        }
        dropped
    }

    /// Drops the oldest segment; returns how many of its events were not done.
    fn drop_front(&mut self) -> u64 {
        let Some(segment) = self.segments.pop_front() else {
            return 0;
        };
        let undone = segment
            .last
            .saturating_sub(self.done.max(segment.first.saturating_sub(1)));
        self.done = self.done.max(segment.last);
        self.bytes = self.bytes.saturating_sub(segment.bytes);
        if self.segments.is_empty() {
            self.active = None;
        }
        if let Some(dir) = &self.dir
            && !segment.is_empty()
        {
            let _ = fs::remove_file(segment_path(dir, segment.first));
        }
        undone
    }

    /// Drops whole segments whose newest event is older than `max_age_ms` (also the last
    /// one). Events of a segment that is only partly too old are skipped when read.
    pub fn expire(&mut self, now_ms: u64, max_age_ms: u64) -> Drops {
        let cutoff = now_ms.saturating_sub(max_age_ms);
        let mut drops = Drops::default();
        while self
            .segments
            .front()
            .is_some_and(|s| !s.is_empty() && s.last_t < cutoff)
        {
            drops.expired += self.drop_front();
        }
        if !drops.is_empty() {
            self.position_changed();
        }
        drops
    }

    /// Makes what was appended durable.
    ///
    /// # Errors
    ///
    /// The error of `fdatasync`.
    pub fn sync(&mut self) -> io::Result<()> {
        if self.synced < self.last {
            if let Some(file) = &self.active {
                #[cfg(test)]
                if self.dir.as_deref().is_some_and(fail_sync::is_set) {
                    return Err(io::Error::other("injected fdatasync failure"));
                }
                file.sync_data()?;
            }
            self.synced = self.last;
        }
        Ok(())
    }

    /// Reads the next batch: at most `max_events` events and (unless the first event alone is
    /// larger) `max_bytes` bytes of events after the done position. Events older than
    /// `max_age_ms` are dropped on the way, and so is what is left of a segment that cannot be
    /// read. What is handed out is synced first.
    pub fn read(
        &mut self,
        max_events: usize,
        max_bytes: usize,
        now_ms: u64,
        max_age_ms: u64,
    ) -> Read {
        let mut out = Read {
            drops: self.expire(now_ms, max_age_ms),
            batch: None,
            stalled: false,
        };
        if self.pending() == 0 {
            return out;
        }
        if let Err(e) = self.sync() {
            self.disk_failed("syncing the spool failed", &e);
            out.stalled = true;
            return out;
        }
        let cutoff = now_ms.saturating_sub(max_age_ms);
        let max_events = max_events.max(1);
        let mut events: Vec<Value> = Vec::new();
        let mut bytes = 0usize;
        let (mut first, mut first_t, mut last, mut last_t) = (0, 0, 0, 0);
        // Everything up to here is dropped (too old, or in a segment that cannot be read).
        let mut skip_through = self.done;
        let mut start: Option<Mark> = None;
        let mut end: Option<Mark> = None;
        let mut read_error: Option<String> = None;
        'segments: for segment in &self.segments {
            if segment.last <= self.done || segment.is_empty() {
                continue;
            }
            let want = (self.done + 1).max(segment.first);
            let offset = self
                .marks
                .iter()
                .flatten()
                .find(|m| m.seq == want && m.segment == segment.first)
                .map_or(0, |m| m.offset);
            let mut broken = false;
            match self.lines(segment, offset) {
                Err(e) => {
                    read_error = Some(e.to_string());
                    broken = true;
                }
                Ok(mut lines) => {
                    let mut pos = offset;
                    loop {
                        let line = match lines.next_line() {
                            Ok(Some(line)) => line,
                            Ok(None) => break,
                            Err(e) => {
                                read_error = Some(e.to_string());
                                broken = true;
                                break;
                            }
                        };
                        let here = pos;
                        pos += line.len() as u64;
                        let Some((seq, t, raw)) = parse_line(&line) else {
                            broken = true;
                            break;
                        };
                        if seq <= self.done {
                            continue;
                        }
                        if events.is_empty() && t < cutoff {
                            skip_through = seq;
                            out.drops.expired += 1;
                            continue;
                        }
                        if !events.is_empty()
                            && (events.len() >= max_events || bytes + raw.len() > max_bytes)
                        {
                            end = Some(Mark {
                                seq,
                                segment: segment.first,
                                offset: here,
                            });
                            break 'segments;
                        }
                        let Ok(mut event) = serde_json::from_slice::<Value>(raw) else {
                            broken = true;
                            break;
                        };
                        if let Some(map) = event.as_object_mut() {
                            map.insert("seq".to_owned(), Value::from(seq));
                        }
                        if events.is_empty() {
                            first = seq;
                            first_t = t;
                            start = Some(Mark {
                                seq,
                                segment: segment.first,
                                offset: here,
                            });
                        }
                        events.push(event);
                        bytes += raw.len();
                        last = seq;
                        last_t = t;
                    }
                }
            }
            if broken {
                if !events.is_empty() {
                    // Deliver what was read; the next read drops the rest of this segment.
                    break;
                }
                out.drops.disk_error += segment.last.saturating_sub(skip_through);
                skip_through = segment.last;
            }
        }
        if let Some(e) = read_error {
            self.degraded = Some(format!("reading the spool failed ({e})"));
        }
        if skip_through > self.done {
            self.done = skip_through;
            self.position_changed();
        }
        self.marks = [start, end];
        if !events.is_empty() {
            self.head_t = Some((first, first_t));
            self.read_last = Some((last, last_t));
            out.batch = Some(Batch {
                events,
                first,
                last,
                last_t,
            });
        }
        out
    }

    /// The lines of `segment` from `offset`.
    fn lines<'a>(&self, segment: &'a Segment, offset: u64) -> io::Result<Lines<'a>> {
        match &self.dir {
            None => Ok(Lines::Memory {
                data: &segment.data,
                pos: usize::try_from(offset).unwrap_or(usize::MAX),
            }),
            Some(dir) => {
                let mut file = File::open(segment_path(dir, segment.first))?;
                file.seek(SeekFrom::Start(offset))?;
                Ok(Lines::Disk {
                    reader: BufReader::new(file),
                    // Only what was written by now (a concurrent append is not seen half).
                    left: segment.bytes.saturating_sub(offset),
                })
            }
        }
    }

    /// Everything up to `seq` is done: the position is written and segments that are done
    /// are removed.
    ///
    /// # Errors
    ///
    /// Writing the position failed (it is kept in memory and written with the next one).
    pub fn ack(&mut self, seq: u64) -> io::Result<()> {
        if seq > self.done {
            self.done = seq.min(self.last);
        }
        // The next event is no older than the last one of the batch just done.
        if let Some((read, t)) = self.read_last
            && read == self.done
        {
            self.head_t = Some((self.done + 1, t));
        }
        self.write_position()?;
        self.remove_done()
    }

    fn position_changed(&mut self) {
        if let Err(e) = self.write_position() {
            self.disk_failed("writing the spool position failed", &e);
        }
        let _ = self.remove_done();
    }

    /// Removes segments that are done (also the last one; the position keeps the `seq`).
    fn remove_done(&mut self) -> io::Result<()> {
        while self.segments.front().is_some_and(|s| s.last <= self.done) {
            let Some(segment) = self.segments.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(segment.bytes);
            if self.segments.is_empty() {
                self.active = None;
            }
            if let Some(dir) = &self.dir
                && !segment.is_empty()
            {
                fs::remove_file(segment_path(dir, segment.first))?;
            }
        }
        Ok(())
    }

    fn write_position(&self) -> io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let tmp = dir.join(POSITION_TMP);
        {
            let mut file = create_private_file(&tmp)?;
            file.write_all(format!("{}\n", self.done).as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, dir.join(POSITION))
    }

    fn disk_failed(&mut self, what: &str, e: &io::Error) {
        self.degraded = Some(format!("{what} ({e})"));
    }

    /// Removes the spool in `dir` (when its endpoint left the config).
    ///
    /// # Errors
    ///
    /// The error of the removal (a directory that is not there is fine).
    pub fn remove(dir: &Path) -> io::Result<()> {
        match fs::remove_dir_all(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Whether `dir` looks like a spool (so a sweep removes nothing else).
    #[must_use]
    pub fn is_spool_dir(dir: &Path) -> bool {
        dir.join(POSITION).is_file()
    }
}

/// A new epoch: 64 random bits as hex (the time and the process id when the system has no
/// randomness, which still differs per start).
fn new_epoch() -> String {
    let mut buf = [0u8; 8];
    if getrandom::fill(&mut buf).is_ok() {
        return buf.iter().map(|b| format!("{b:02x}")).collect();
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{nanos:x}-{:x}", std::process::id())
}

/// Whether `s` is an epoch this module could have written.
fn valid_epoch(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= EPOCH_MAX_LEN
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The epoch of the spool in `dir`; a new one is written (durably) when there is none.
fn open_epoch(dir: &Path) -> io::Result<String> {
    match fs::read_to_string(dir.join(EPOCH)) {
        Ok(s) if valid_epoch(s.trim()) => return Ok(s.trim().to_owned()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let epoch = new_epoch();
    let tmp = dir.join(EPOCH_TMP);
    {
        let mut file = create_private_file(&tmp)?;
        file.write_all(format!("{epoch}\n").as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, dir.join(EPOCH))?;
    // The new name must be durable before a `seq` of this epoch leaves (best effort).
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(epoch)
}

/// The lines of a segment.
enum Lines<'a> {
    Memory { data: &'a [u8], pos: usize },
    Disk { reader: BufReader<File>, left: u64 },
}

impl Lines<'_> {
    /// The next line with its `\n`; `None` at the end. A last line without `\n` is not
    /// returned.
    fn next_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Memory { data, pos } => {
                let rest = data.get(*pos..).unwrap_or_default();
                match rest.iter().position(|b| *b == b'\n') {
                    Some(i) => {
                        *pos += i + 1;
                        Ok(Some(rest[..=i].to_vec()))
                    }
                    None => Ok(None),
                }
            }
            Self::Disk { reader, left } => {
                if *left == 0 {
                    return Ok(None);
                }
                let mut line = Vec::new();
                let mut limited = reader.by_ref().take(*left);
                limited.read_until(b'\n', &mut line)?;
                *left = left.saturating_sub(line.len() as u64);
                if line.last() == Some(&b'\n') {
                    Ok(Some(line))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

/// One spool line: `{"seq":N,"t":T,"e":<event>}` and `\n`.
fn encode_line(buf: &mut Vec<u8>, seq: u64, t: u64, event: &Value) {
    let _ = write!(buf, "{{\"seq\":{seq},\"t\":{t},\"e\":");
    let _ = serde_json::to_writer(&mut *buf, event);
    buf.extend_from_slice(b"}\n");
}

/// `seq`, append time and the raw event of a line (with or without its `\n`).
fn parse_line(line: &[u8]) -> Option<(u64, u64, &[u8])> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let rest = line.strip_prefix(b"{\"seq\":")?;
    let (seq, rest) = leading_number(rest)?;
    let rest = rest.strip_prefix(b",\"t\":")?;
    let (t, rest) = leading_number(rest)?;
    let rest = rest.strip_prefix(b",\"e\":")?;
    let raw = rest.strip_suffix(b"}")?;
    (!raw.is_empty()).then_some((seq, t, raw))
}

fn leading_number(s: &[u8]) -> Option<(u64, &[u8])> {
    let digits = s.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 20 {
        return None;
    }
    let n = std::str::from_utf8(&s[..digits]).ok()?.parse().ok()?;
    Some((n, &s[digits..]))
}

/// Reads a segment at start. The last segment is checked line by line (the event must be
/// valid JSON) and cut after its last good line; the others were synced when they were closed
/// and are only checked for the line frame. `None`: nothing usable in it.
fn recover_segment(path: &Path, first: u64, last_segment: bool) -> io::Result<Option<Segment>> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    let mut reader = BufReader::new(&file);
    let mut segment = Segment::empty(first);
    let mut good = 0u64;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let Some((seq, t, raw)) = parse_line(&line) else {
            break;
        };
        if line.last() != Some(&b'\n')
            || (segment.bytes > 0 && seq != segment.last + 1)
            || (last_segment && serde_json::from_slice::<serde::de::IgnoredAny>(raw).is_err())
        {
            break;
        }
        if segment.bytes == 0 {
            segment.first = seq;
            segment.first_t = t;
        }
        segment.last = seq;
        segment.last_t = t;
        good += line.len() as u64;
        segment.bytes = good;
    }
    drop(reader);
    if good < len {
        tracing::warn!(
            target: "gammity_api::hooks",
            "spool: cut {} bytes of an incomplete write at the end of a segment",
            len - good
        );
        file.set_len(good)?;
        file.sync_all()?;
    }
    if segment.is_empty() {
        return Ok(None);
    }
    if segment.first != first {
        // The name says where the segment starts; trust the lines.
        tracing::debug!(target: "gammity_api::hooks", "spool: a segment name does not match its first line");
    }
    Ok(Some(segment))
}

fn segment_path(dir: &Path, first: u64) -> PathBuf {
    dir.join(format!("{first:020}.{SEGMENT_EXT}"))
}

fn open_append(path: &Path, new: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true);
    if new {
        options.create(true);
    }
    private_mode(&mut options);
    options.open(path)
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    private_mode(&mut options);
    options.open(path)
}

#[cfg(unix)]
fn private_mode(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn private_mode(_: &mut OpenOptions) {}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    builder.create(dir)?;
    Ok(())
}

/// Spool directories whose `fdatasync` fails (tests).
#[cfg(test)]
pub(crate) mod fail_sync {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    static DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Makes syncing the spool in `dir` fail (`on`) or work again.
    pub(crate) fn set(dir: &Path, on: bool) {
        let mut dirs = DIRS.lock().unwrap_or_else(PoisonError::into_inner);
        dirs.retain(|d| d != dir);
        if on {
            dirs.push(dir.to_path_buf());
        }
    }

    pub(super) fn is_set(dir: &Path) -> bool {
        DIRS.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|d| d == dir)
    }
}
