//! The files of the session records: one JSON Lines file per UTC day under
//! `<data_dir>/sessions/` (`YYYY-MM-DD.jsonl`, `YYYY-MM-DD.jsonl.gz` once the day is over).
//!
//! The day of a file is the day the record was *written*, which is at most a minute after the
//! session ended (an HLS session is closed after its idle timeout), so a reader that wants the
//! sessions that ended on days A..=B also looks into the file of day B+1.
//!
//! Crash safety: every batch is one `write` of whole lines, files are synced when the day
//! changes, every few seconds and at shutdown. A crash can leave a half line at the end of a
//! file; readers skip lines that do not parse, and the writer starts a new line when it opens
//! a file that does not end in one, so a half line never swallows the next record.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use super::query::Filter;
use super::record::{day_name, day_of, parse_day, parse_rfc3339};
use crate::dto::SessionRecord;

/// The directory below `data_dir` that holds the files.
pub const SUBDIR: &str = "sessions";
/// Longest line a reader accepts; longer ones are corrupt (a record is a few hundred bytes).
const MAX_LINE: u64 = 64 * 1024;

/// One file of one day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayFile {
    /// Day number (days since 1970-01-01, UTC).
    pub day: i64,
    /// Where the file is.
    pub path: PathBuf,
    /// Whether it is gzipped.
    pub gz: bool,
}

/// The day files in `dir`, oldest first (a missing directory has none).
#[must_use]
pub fn list_days(dir: &Path) -> Vec<DayFile> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<DayFile> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (stem, gz) = match name.strip_suffix(".jsonl.gz") {
                Some(stem) => (stem, true),
                None => (name.strip_suffix(".jsonl")?, false),
            };
            Some(DayFile {
                day: parse_day(stem)?,
                path: e.path(),
                gz,
            })
        })
        .collect();
    files.sort_by_key(|a| (a.day, !a.gz));
    files
}

fn plain_path(dir: &Path, day: i64) -> PathBuf {
    dir.join(format!("{}.jsonl", day_name(day)))
}

fn gz_path(dir: &Path, day: i64) -> PathBuf {
    dir.join(format!("{}.jsonl.gz", day_name(day)))
}

/// Best effort: makes a created, renamed or removed directory entry durable.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Appends to the file of the current day and moves on to the next one at midnight.
#[derive(Debug, Default)]
pub struct Appender {
    current: Option<Open>,
    dirty: bool,
}

#[derive(Debug)]
struct Open {
    dir: PathBuf,
    day: i64,
    file: File,
}

impl Appender {
    /// A writer with no file open yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The day of the file that is open.
    #[must_use]
    pub fn open_day(&self) -> Option<i64> {
        self.current.as_ref().map(|o| o.day)
    }

    /// Appends `data` (whole lines) to the file of `day` in `dir`, opening it (and syncing and
    /// closing the previous one) when the day or the directory changed.
    pub fn append(&mut self, dir: &Path, day: i64, data: &[u8]) -> io::Result<()> {
        let same = self
            .current
            .as_ref()
            .is_some_and(|o| o.day == day && o.dir == dir);
        if !same {
            self.close()?;
            self.current = Some(Self::open(dir, day)?);
        }
        if let Some(o) = &mut self.current {
            o.file.write_all(data)?;
            self.dirty = true;
        }
        Ok(())
    }

    fn open(dir: &Path, day: i64) -> io::Result<Open> {
        fs::create_dir_all(dir)?;
        let path = plain_path(dir, day);
        let created = !path.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        let len = file.metadata()?.len();
        if len > 0 {
            // A crash can leave a half line: end it, so the next record starts on its own line.
            let mut last = [0u8; 1];
            file.read_exact_at(&mut last, len - 1)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        if created {
            sync_dir(dir);
        }
        Ok(Open {
            dir: dir.to_owned(),
            day,
            file,
        })
    }

    /// Flushes what was written to disk.
    pub fn sync(&mut self) -> io::Result<()> {
        if self.dirty {
            if let Some(o) = &self.current {
                o.file.sync_data()?;
            }
            self.dirty = false;
        }
        Ok(())
    }

    /// Syncs and closes the file that is open.
    pub fn close(&mut self) -> io::Result<()> {
        if let Some(o) = self.current.take() {
            o.file.sync_all()?;
        }
        self.dirty = false;
        Ok(())
    }
}

/// What [`maintain`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Maintenance {
    /// Day files compressed.
    pub gzipped: usize,
    /// Day files removed because they are past the retention.
    pub deleted: usize,
}

/// Compresses the files of days before `today` and removes the ones older than
/// `retention_days` (`0` keeps everything). Never touches the file of `today`.
pub fn maintain(dir: &Path, today: i64, retention_days: u32) -> io::Result<Maintenance> {
    let mut done = Maintenance::default();
    let files = list_days(dir);
    // A crash between writing the compressed file and removing the plain one leaves both:
    // the compressed one is complete (it is renamed into place only when finished).
    for f in &files {
        if !f.gz
            && f.day < today
            && files.iter().any(|g| g.gz && g.day == f.day)
            && fs::remove_file(&f.path).is_ok()
        {
            tracing::debug!(file = %f.path.display(), "removed a session file that was already compressed");
        }
    }
    for f in list_days(dir) {
        if retention_days > 0 && f.day < today - i64::from(retention_days) {
            fs::remove_file(&f.path)?;
            done.deleted += 1;
        } else if !f.gz && f.day < today {
            gzip_day(dir, f.day, &f.path)?;
            done.gzipped += 1;
        }
    }
    if done != Maintenance::default() {
        sync_dir(dir);
    }
    // Leftovers of a compression that crashed.
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.filter_map(Result::ok) {
            if e.file_name().to_string_lossy().ends_with(".gz.tmp") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    Ok(done)
}

fn gzip_day(dir: &Path, day: i64, plain: &Path) -> io::Result<()> {
    let target = gz_path(dir, day);
    let tmp = dir.join(format!(".{}.jsonl.gz.tmp", day_name(day)));
    let mut input = File::open(plain)?;
    let mut encoder = GzEncoder::new(File::create(&tmp)?, Compression::default());
    io::copy(&mut input, &mut encoder)?;
    let file = encoder.finish()?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &target)?;
    fs::remove_file(plain)
}

/// Where a page of records ended: the day and the byte offset (in the uncompressed text) of
/// the last record returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
    /// Day number of the file.
    pub day: i64,
    /// Offset of the line in the uncompressed file.
    pub offset: u64,
}

impl Cursor {
    /// `YYYY-MM-DD:offset`, what the API hands out as `next_cursor`.
    #[must_use]
    pub fn encode(self) -> String {
        format!("{}:{}", day_name(self.day), self.offset)
    }

    /// The cursor an API client sends back.
    #[must_use]
    pub fn decode(text: &str) -> Option<Self> {
        let (day, offset) = text.split_once(':')?;
        Some(Self {
            day: parse_day(day)?,
            offset: offset.parse().ok()?,
        })
    }
}

/// The order records are read in: by the day files, then by the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Oldest first.
    Asc,
    /// Newest first.
    Desc,
}

/// A record read from a file, with the times of its ends parsed.
#[derive(Debug, Clone)]
pub struct Located {
    /// The record.
    pub record: SessionRecord,
    /// Start, milliseconds since the epoch.
    pub start_ms: i64,
    /// End, milliseconds since the epoch.
    pub end_ms: i64,
    /// Where it was found.
    pub cursor: Cursor,
}

/// Which records to read: the ones that ended in `[from_ms, to_ms)` and match the filter.
#[derive(Debug, Clone)]
pub struct Select {
    /// Start of the range (inclusive), milliseconds since the epoch.
    pub from_ms: i64,
    /// End of the range (exclusive).
    pub to_ms: i64,
    /// More conditions.
    pub filter: Filter,
}

/// What a scan saw besides records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Lines that were not a record (a half line after a crash, damage) and were skipped.
    pub corrupt_lines: u64,
}

/// Reads the lines of one file, calling `f(offset, line)` for each; returns the number of
/// lines that could not be read (too long, or the file ends in the middle of a compressed block).
fn read_lines(file: &DayFile, f: &mut dyn FnMut(u64, &[u8]) -> ControlFlow<()>) -> io::Result<u64> {
    let raw = File::open(&file.path)?;
    let reader: Box<dyn Read> = if file.gz {
        Box::new(GzDecoder::new(raw))
    } else {
        Box::new(raw)
    };
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    let mut offset = 0u64;
    let mut damaged = 0u64;
    loop {
        buf.clear();
        let n = match (&mut reader).take(MAX_LINE + 1).read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(n) => n as u64,
            Err(e) => {
                // A truncated compressed file: what was readable is kept.
                tracing::debug!(file = %file.path.display(), "session file ends early: {e}");
                damaged += 1;
                break;
            }
        };
        if n > MAX_LINE {
            // Not a record: skip the rest of the line.
            damaged += 1;
            if buf.last() == Some(&b'\n') {
                offset += n;
                continue;
            }
            let mut skipped = 0u64;
            loop {
                buf.clear();
                match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(m) => {
                        skipped += m as u64;
                        if buf.last() == Some(&b'\n') {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            offset += n + skipped;
            continue;
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.iter().all(u8::is_ascii_whitespace) && f(offset, line).is_break() {
            return Ok(damaged);
        }
        offset += n;
    }
    Ok(damaged)
}

fn parse_line(day: i64, offset: u64, line: &[u8]) -> Option<Located> {
    let record: SessionRecord = serde_json::from_slice(line).ok()?;
    let start_ms = parse_rfc3339(&record.started_at)?;
    let end_ms = parse_rfc3339(&record.ended_at)?;
    Some(Located {
        record,
        start_ms,
        end_ms,
        cursor: Cursor { day, offset },
    })
}

/// Calls `f` with the records of `select` in `order`, after `after` when given, until it
/// breaks. Only the files of the days that can hold the range are opened; ascending order
/// streams line by line, descending order holds one day at a time.
pub fn scan(
    dir: &Path,
    select: &Select,
    order: Order,
    after: Option<Cursor>,
    f: &mut dyn FnMut(Located) -> ControlFlow<()>,
) -> io::Result<ScanReport> {
    let first = day_of(select.from_ms);
    let last = day_of(select.to_ms.saturating_sub(1)) + 1;
    let mut files: Vec<DayFile> = list_days(dir)
        .into_iter()
        .filter(|d| d.day >= first && d.day <= last)
        .collect();
    if order == Order::Desc {
        files.reverse();
    }
    let wanted = |l: &Located| {
        l.end_ms >= select.from_ms && l.end_ms < select.to_ms && select.filter.matches(&l.record)
    };
    let past = |c: Cursor| match (order, after) {
        (_, None) => true,
        (Order::Asc, Some(a)) => c > a,
        (Order::Desc, Some(a)) => c < a,
    };
    let mut report = ScanReport::default();
    for file in &files {
        // Everything of a day on the wrong side of the cursor can be skipped unread.
        if let Some(a) = after
            && ((order == Order::Asc && file.day < a.day)
                || (order == Order::Desc && file.day > a.day))
        {
            continue;
        }
        let mut corrupt = 0u64;
        match order {
            Order::Asc => {
                let mut stop = false;
                let damaged = read_lines(file, &mut |offset, line| {
                    let Some(l) = parse_line(file.day, offset, line) else {
                        corrupt += 1;
                        return ControlFlow::Continue(());
                    };
                    if wanted(&l) && past(l.cursor) && f(l).is_break() {
                        stop = true;
                        return ControlFlow::Break(());
                    }
                    ControlFlow::Continue(())
                })?;
                report.corrupt_lines += corrupt + damaged;
                if stop {
                    return Ok(report);
                }
            }
            Order::Desc => {
                let mut day: Vec<Located> = Vec::new();
                let damaged = read_lines(file, &mut |offset, line| {
                    match parse_line(file.day, offset, line) {
                        Some(l) => {
                            if wanted(&l) && past(l.cursor) {
                                day.push(l);
                            }
                        }
                        None => corrupt += 1,
                    }
                    ControlFlow::Continue(())
                })?;
                report.corrupt_lines += corrupt + damaged;
                // Within a day the records are in write order; newest first is the reverse.
                for l in day.into_iter().rev() {
                    if f(l).is_break() {
                        return Ok(report);
                    }
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::session_stats::testutil::{DAY, line, record, temp_dir};

    fn select(from: i64, to: i64) -> Select {
        Select {
            from_ms: from,
            to_ms: to,
            filter: Filter::default(),
        }
    }

    fn collect(dir: &Path, sel: &Select, order: Order, after: Option<Cursor>) -> Vec<String> {
        let mut out = Vec::new();
        scan(dir, sel, order, after, &mut |l| {
            out.push(l.record.id);
            ControlFlow::Continue(())
        })
        .unwrap();
        out
    }

    #[test]
    fn day_files_rotate_and_old_ones_are_gzipped_and_still_readable() {
        let dir = temp_dir("rotate");
        let base = 20_400 * DAY; // some day, 00:00 UTC
        let mut app = Appender::new();
        for (d, s) in [(0, "a"), (1, "b"), (2, "c")] {
            let r = record(s, "", base + d * DAY + 3_600_000, 60);
            app.append(&dir, day_of(base) + d, &line(&r)).unwrap();
        }
        assert_eq!(app.open_day(), Some(day_of(base) + 2));
        app.close().unwrap();
        assert_eq!(list_days(&dir).len(), 3);

        let done = maintain(&dir, day_of(base) + 2, 0).unwrap();
        assert_eq!(
            done,
            Maintenance {
                gzipped: 2,
                deleted: 0
            }
        );
        let names: Vec<(bool, i64)> = list_days(&dir)
            .iter()
            .map(|f| (f.gz, f.day - day_of(base)))
            .collect();
        assert_eq!(names, [(true, 0), (true, 1), (false, 2)]);
        // Compressed days read like plain ones.
        let ids = collect(&dir, &select(base, base + 3 * DAY), Order::Asc, None);
        assert_eq!(ids.len(), 3);
        // Running it again changes nothing.
        assert_eq!(
            maintain(&dir, day_of(base) + 2, 0).unwrap(),
            Maintenance::default()
        );
    }

    #[test]
    fn retention_removes_old_days_and_zero_keeps_all() {
        let dir = temp_dir("retention");
        let today = 20_400;
        for back in [0, 1, 5, 6, 30] {
            let day = today - back;
            fs::write(plain_path(&dir, day), b"").unwrap();
        }
        // 5 days of retention keep today and the 5 days before it.
        let done = maintain(&dir, today, 5).unwrap();
        assert_eq!(done.deleted, 2);
        let left: Vec<i64> = list_days(&dir).iter().map(|f| today - f.day).collect();
        assert_eq!(left, [5, 1, 0]);
        assert_eq!(maintain(&dir, today + 1000, 0).unwrap().deleted, 0);
        assert_eq!(list_days(&dir).len(), 3);
    }

    #[test]
    fn a_half_line_is_skipped_and_does_not_swallow_the_next_record() {
        let dir = temp_dir("corrupt");
        let base = 20_400 * DAY;
        let day = day_of(base);
        let ok1 = record("one", "", base + 1000, 1);
        let ok2 = record("two", "", base + 2000, 1);
        let mut content = line(&ok1);
        // A crash in the middle of a line.
        content.extend_from_slice(br#"{"id":"x","stream":"half"#);
        fs::write(plain_path(&dir, day), &content).unwrap();
        // The writer ends the half line before it appends.
        let mut app = Appender::new();
        app.append(&dir, day, &line(&ok2)).unwrap();
        app.close().unwrap();

        let mut seen = Vec::new();
        let report = scan(
            &dir,
            &select(base, base + DAY),
            Order::Asc,
            None,
            &mut |l| {
                seen.push(l.record.stream);
                ControlFlow::Continue(())
            },
        )
        .unwrap();
        assert_eq!(seen, ["one", "two"]);
        assert_eq!(report.corrupt_lines, 1);

        // Garbage and over-long lines are skipped too.
        let mut more = fs::read(plain_path(&dir, day)).unwrap();
        more.extend_from_slice(b"not json at all\n\n");
        more.extend_from_slice(&vec![b'x'; 70_000]);
        more.push(b'\n');
        more.extend_from_slice(&line(&record("three", "", base + 3000, 1)));
        fs::write(plain_path(&dir, day), more).unwrap();
        let ids = collect(&dir, &select(base, base + DAY), Order::Asc, None);
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn a_truncated_gzip_file_still_gives_what_it_holds() {
        let dir = temp_dir("truncgz");
        let base = 20_400 * DAY;
        let day = day_of(base);
        let mut data = Vec::new();
        for i in 0..200 {
            data.extend(line(&record("s", "u", base + 1000 + i, 1)));
        }
        fs::write(plain_path(&dir, day), &data).unwrap();
        maintain(&dir, day + 1, 0).unwrap();
        let gz = gz_path(&dir, day);
        let mut bytes = fs::read(&gz).unwrap();
        bytes.truncate(bytes.len() - 20);
        fs::write(&gz, bytes).unwrap();
        let mut n = 0;
        let report = scan(
            &dir,
            &select(base, base + DAY),
            Order::Asc,
            None,
            &mut |_| {
                n += 1;
                ControlFlow::Continue(())
            },
        )
        .unwrap();
        assert!(n > 0 && n <= 200, "{n}");
        assert!(report.corrupt_lines >= 1);
    }

    #[test]
    fn scan_selects_by_end_time_and_pages_in_both_orders() {
        let dir = temp_dir("pages");
        let base = 20_400 * DAY;
        let day = day_of(base);
        let mut app = Appender::new();
        // Seven records across two days; the last of day 0 ended just before midnight but
        // was written just after, into the file of day 1.
        let mut ends = Vec::new();
        for i in 0..4 {
            ends.push((day, base + (i + 1) * 60_000));
        }
        ends.push((day + 1, base + DAY - 5_000));
        ends.push((day + 1, base + DAY + 60_000));
        ends.push((day + 1, base + DAY + 120_000));
        for (d, e) in &ends {
            let r = record("s", "", *e, 10);
            app.append(&dir, *d, &line(&r)).unwrap();
        }
        app.close().unwrap();

        // Day 0 alone: its four records and the one that ended before midnight.
        let day0 = collect(&dir, &select(base, base + DAY), Order::Asc, None);
        assert_eq!(day0.len(), 5);
        let all = collect(&dir, &select(base, base + 2 * DAY), Order::Asc, None);
        assert_eq!(all.len(), 7);
        let desc = collect(&dir, &select(base, base + 2 * DAY), Order::Desc, None);
        assert_eq!(desc, all.iter().rev().cloned().collect::<Vec<_>>());

        // Pages of three, following the cursor, give every record once.
        for order in [Order::Asc, Order::Desc] {
            let mut cursor = None;
            let mut got = Vec::new();
            loop {
                let mut page = Vec::new();
                let mut last = None;
                scan(
                    &dir,
                    &select(base, base + 2 * DAY),
                    order,
                    cursor,
                    &mut |l| {
                        last = Some(l.cursor);
                        page.push(l.record.id);
                        if page.len() == 3 {
                            ControlFlow::Break(())
                        } else {
                            ControlFlow::Continue(())
                        }
                    },
                )
                .unwrap();
                let full = page.len() == 3;
                got.extend(page);
                if !full {
                    break;
                }
                cursor = last.map(|c| Cursor::decode(&c.encode()).unwrap());
            }
            let mut expected = all.clone();
            if order == Order::Desc {
                expected.reverse();
            }
            assert_eq!(got, expected, "{order:?}");
        }
    }

    #[test]
    fn cursors_round_trip_and_reject_junk() {
        let c = Cursor {
            day: 20_400,
            offset: 1234,
        };
        assert_eq!(Cursor::decode(&c.encode()), Some(c));
        assert_eq!(Cursor::decode("nonsense"), None);
        assert_eq!(Cursor::decode("2026-11-28:x"), None);
    }
}
