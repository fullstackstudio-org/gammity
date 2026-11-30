//! The files of the audit log: one JSON Lines file per UTC month under `<data_dir>/audit/`
//! (`YYYY-MM.jsonl`).
//!
//! Same crash discipline as the session statistics files: every batch is one `write` of
//! whole lines, the file is synced every few seconds and at shutdown, and the writer starts a
//! new line when it opens a file that does not end in one, so a half line left by a crash
//! never swallows the next record. Readers skip lines that do not parse.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use super::record::{AuditRecord, month_name, month_start_ms, parse_month};
use crate::session_stats::record::parse_rfc3339;

/// The directory below `data_dir` that holds the files.
pub const SUBDIR: &str = "audit";
/// Longest line a reader accepts; a record holds at most 64 KiB of changes.
const MAX_LINE: u64 = 256 * 1024;

/// One file of one month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthFile {
    /// Month number (see [`super::record::month_of`]).
    pub month: i64,
    /// Where the file is.
    pub path: PathBuf,
}

/// The month files in `dir`, oldest first (a missing directory has none).
#[must_use]
pub fn list_months(dir: &Path) -> Vec<MonthFile> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<MonthFile> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".jsonl")?;
            Some(MonthFile {
                month: parse_month(stem)?,
                path: e.path(),
            })
        })
        .collect();
    files.sort_by_key(|f| f.month);
    files
}

fn path_of(dir: &Path, month: i64) -> PathBuf {
    dir.join(format!("{}.jsonl", month_name(month)))
}

/// Best effort: makes a created or removed directory entry durable.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Appends to the file of the current month and moves on to the next one when the month
/// changes.
#[derive(Debug, Default)]
pub struct Appender {
    current: Option<Open>,
    dirty: bool,
}

#[derive(Debug)]
struct Open {
    dir: PathBuf,
    month: i64,
    file: File,
}

impl Appender {
    /// A writer with no file open yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The month of the file that is open.
    #[must_use]
    pub fn open_month(&self) -> Option<i64> {
        self.current.as_ref().map(|o| o.month)
    }

    /// Appends `data` (whole lines) to the file of `month` in `dir`, opening it (and syncing
    /// and closing the previous one) when the month or the directory changed. When the write
    /// fails the file is closed, so the next attempt opens it afresh.
    pub fn append(&mut self, dir: &Path, month: i64, data: &[u8]) -> io::Result<()> {
        let same = self
            .current
            .as_ref()
            .is_some_and(|o| o.month == month && o.dir == dir);
        if !same {
            self.close()?;
            self.current = Some(Self::open(dir, month)?);
        }
        if let Some(o) = &mut self.current {
            if let Err(e) = o.file.write_all(data) {
                self.current = None;
                return Err(e);
            }
            self.dirty = true;
        }
        Ok(())
    }

    fn open(dir: &Path, month: i64) -> io::Result<Open> {
        fs::create_dir_all(dir)?;
        let path = path_of(dir, month);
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
            month,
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

/// Removes the files of months that ended more than `retention_days` before `now_ms`
/// (`0` keeps everything). Never touches the file of the current month. Returns how many
/// files were removed.
pub fn maintain(dir: &Path, now_ms: i64, retention_days: u32) -> io::Result<usize> {
    if retention_days == 0 {
        return Ok(0);
    }
    let cutoff = now_ms - i64::from(retention_days) * 86_400_000;
    let current = super::record::month_of(now_ms);
    let mut removed = 0;
    for f in list_months(dir) {
        // A month is kept while any of its days is within the retention.
        if f.month < current && month_start_ms(f.month + 1) <= cutoff {
            fs::remove_file(&f.path)?;
            removed += 1;
        }
    }
    if removed > 0 {
        sync_dir(dir);
    }
    Ok(removed)
}

/// Where a page of records ended: the month and the byte offset of the last record returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
    /// Month number of the file.
    pub month: i64,
    /// Offset of the line in the file.
    pub offset: u64,
}

impl Cursor {
    /// `YYYY-MM:offset`, what the API hands out as `next_cursor`.
    #[must_use]
    pub fn encode(self) -> String {
        format!("{}:{}", month_name(self.month), self.offset)
    }

    /// The cursor an API client sends back.
    #[must_use]
    pub fn decode(text: &str) -> Option<Self> {
        let (month, offset) = text.split_once(':')?;
        Some(Self {
            month: parse_month(month)?,
            offset: offset.parse().ok()?,
        })
    }
}

/// Which records to read.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Not before this moment (milliseconds since the epoch, inclusive).
    pub from_ms: Option<i64>,
    /// Before this moment (exclusive).
    pub to_ms: Option<i64>,
    /// Any of these actors (`user`, `token`, ...); empty: all.
    pub actors: Vec<String>,
    /// Any of these actions: equal, or the part before a dot (`stream` matches
    /// `stream.update`); empty: all.
    pub actions: Vec<String>,
    /// The target contains this text (case-insensitive).
    pub target: Option<String>,
}

impl Filter {
    /// Whether `record`, written at `time_ms`, passes the filter.
    #[must_use]
    pub fn matches(&self, record: &AuditRecord, time_ms: i64) -> bool {
        if self.from_ms.is_some_and(|f| time_ms < f) || self.to_ms.is_some_and(|t| time_ms >= t) {
            return false;
        }
        if !self.actors.is_empty() && !self.actors.iter().any(|a| a == record.actor.as_str()) {
            return false;
        }
        if !self.actions.is_empty()
            && !self.actions.iter().any(|a| {
                record.action == *a
                    || record
                        .action
                        .strip_prefix(a.as_str())
                        .is_some_and(|rest| rest.starts_with('.'))
            })
        {
            return false;
        }
        if let Some(needle) = &self.target {
            let needle = needle.to_lowercase();
            if !record
                .target
                .as_deref()
                .is_some_and(|t| t.to_lowercase().contains(&needle))
            {
                return false;
            }
        }
        true
    }
}

/// A record read from a file.
#[derive(Debug, Clone)]
pub struct Located {
    /// The record.
    pub record: AuditRecord,
    /// Where it was found.
    pub cursor: Cursor,
}

/// What a scan saw besides records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Lines that were not a record (a half line after a crash, damage) and were skipped.
    pub corrupt_lines: u64,
}

/// Reads the lines of one file, calling `f(offset, line)` for each; returns the number of
/// lines that were too long to be a record.
fn read_lines(path: &Path, f: &mut dyn FnMut(u64, &[u8])) -> io::Result<u64> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut buf = Vec::new();
    let mut offset = 0u64;
    let mut damaged = 0u64;
    loop {
        buf.clear();
        let n = (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)? as u64;
        if n == 0 {
            break;
        }
        if n > MAX_LINE {
            // Not a record: skip the rest of the line.
            damaged += 1;
            let mut skipped = 0u64;
            if buf.last() != Some(&b'\n') {
                loop {
                    buf.clear();
                    let m = (&mut reader).take(MAX_LINE).read_until(b'\n', &mut buf)? as u64;
                    skipped += m;
                    if m == 0 || buf.last() == Some(&b'\n') {
                        break;
                    }
                }
            }
            offset += n + skipped;
            continue;
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.iter().all(u8::is_ascii_whitespace) {
            f(offset, line);
        }
        offset += n;
    }
    Ok(damaged)
}

/// Calls `f` with the records that pass `filter`, newest first, after `after` when given,
/// until it breaks. Only the files of the months that can hold the range are opened, one at
/// a time.
pub fn scan(
    dir: &Path,
    filter: &Filter,
    after: Option<Cursor>,
    f: &mut dyn FnMut(Located) -> ControlFlow<()>,
) -> io::Result<ScanReport> {
    let mut files = list_months(dir);
    files.retain(|m| {
        filter
            .from_ms
            .is_none_or(|from| month_start_ms(m.month + 1) > from)
            && filter.to_ms.is_none_or(|to| month_start_ms(m.month) < to)
            && after.is_none_or(|a| m.month <= a.month)
    });
    files.reverse();
    let mut report = ScanReport::default();
    for file in &files {
        let mut found: Vec<Located> = Vec::new();
        let mut corrupt = 0u64;
        let damaged = read_lines(&file.path, &mut |offset, line| {
            let parsed = serde_json::from_slice::<AuditRecord>(line)
                .ok()
                .and_then(|r| parse_rfc3339(&r.time).map(|t| (r, t)));
            let Some((record, time_ms)) = parsed else {
                corrupt += 1;
                return;
            };
            let cursor = Cursor {
                month: file.month,
                offset,
            };
            if filter.matches(&record, time_ms) && after.is_none_or(|a| cursor < a) {
                found.push(Located { record, cursor });
            }
        })?;
        report.corrupt_lines += corrupt + damaged;
        // Within a file the records are in write order; newest first is the reverse.
        for l in found.into_iter().rev() {
            if f(l).is_break() {
                return Ok(report);
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::audit::record::{AuditActor, Who, month_of};

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gammity-audit-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn record(action: &str, target: &str, time_ms: i64) -> AuditRecord {
        let who = Who {
            actor: AuditActor::User,
            name: Some("alice".to_owned()),
            role: Some("admin".to_owned()),
            ip: None,
        };
        let mut r = AuditRecord::new(&who, action, time_ms);
        r.target = Some(target.to_owned());
        r
    }

    pub(crate) fn line(r: &AuditRecord) -> Vec<u8> {
        let mut s = serde_json::to_string(r).unwrap();
        s.push('\n');
        s.into_bytes()
    }

    /// 2026-10-15 12:00 UTC and 2026-11-15 12:00 UTC.
    const OCT: i64 = 1_792_065_600_000;
    const NOV: i64 = OCT + 31 * 86_400_000;

    fn ids(dir: &Path, filter: &Filter, after: Option<Cursor>) -> Vec<String> {
        let mut out = Vec::new();
        scan(dir, filter, after, &mut |l| {
            out.push(l.record.target.unwrap());
            ControlFlow::Continue(())
        })
        .unwrap();
        out
    }

    #[test]
    fn months_rotate_and_are_read_newest_first() {
        let dir = temp_dir("rotate");
        let mut app = Appender::new();
        for (t, ms) in [("a", OCT), ("b", OCT + 1000), ("c", NOV)] {
            let r = record("stream.update", t, ms);
            app.append(&dir, month_of(ms), &line(&r)).unwrap();
        }
        app.close().unwrap();
        assert_eq!(list_months(&dir).len(), 2);
        assert_eq!(
            ids(&dir, &Filter::default(), None),
            ["c".to_owned(), "b".to_owned(), "a".to_owned()]
        );
    }

    #[test]
    fn a_cursor_continues_where_the_page_ended() {
        let dir = temp_dir("cursor");
        let mut app = Appender::new();
        for (i, ms) in [OCT, OCT + 1, NOV, NOV + 1, NOV + 2]
            .into_iter()
            .enumerate()
        {
            let r = record("stream.update", &format!("t{i}"), ms);
            app.append(&dir, month_of(ms), &line(&r)).unwrap();
        }
        app.close().unwrap();
        let mut first = Vec::new();
        let mut last = None;
        scan(&dir, &Filter::default(), None, &mut |l| {
            first.push(l.record.target.unwrap());
            last = Some(l.cursor);
            if first.len() == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
        assert_eq!(first, ["t4", "t3"]);
        let cursor = Cursor::decode(&last.unwrap().encode()).unwrap();
        assert_eq!(
            ids(&dir, &Filter::default(), Some(cursor)),
            ["t2", "t1", "t0"]
        );
    }

    #[test]
    fn a_half_line_after_a_crash_is_skipped_and_the_next_record_survives() {
        let dir = temp_dir("torn");
        let month = month_of(OCT);
        let good = line(&record("stream.update", "before", OCT));
        let second = line(&record("stream.update", "after", OCT + 5));
        // A crash in the middle of the second record.
        let mut torn = good;
        torn.extend_from_slice(&second[..second.len() / 2]);
        fs::write(path_of(&dir, month), &torn).unwrap();

        let mut app = Appender::new();
        app.append(
            &dir,
            month,
            &line(&record("stream.update", "next", OCT + 9)),
        )
        .unwrap();
        app.close().unwrap();

        let mut report = ScanReport::default();
        let mut seen = Vec::new();
        report.corrupt_lines = scan(&dir, &Filter::default(), None, &mut |l| {
            seen.push(l.record.target.unwrap());
            ControlFlow::Continue(())
        })
        .unwrap()
        .corrupt_lines;
        assert_eq!(seen, ["next", "before"]);
        assert_eq!(report.corrupt_lines, 1);
    }

    #[test]
    fn filters_select_actor_action_target_and_range() {
        let dir = temp_dir("filter");
        let mut app = Appender::new();
        let mut token = record("user.create", "bob", OCT + 10);
        token.actor = AuditActor::Token;
        for r in [
            record("stream.update", "News", OCT),
            record("stream.delete", "Sport", OCT + 5),
            token,
            record("config.put", "", OCT + 20),
        ] {
            app.append(&dir, month_of(OCT), &line(&r)).unwrap();
        }
        app.close().unwrap();
        let f = |f: Filter| ids(&dir, &f, None);
        assert_eq!(
            f(Filter {
                actions: vec!["stream".into()],
                ..Filter::default()
            }),
            ["Sport", "News"]
        );
        assert_eq!(
            f(Filter {
                actions: vec!["stream.update".into(), "config.put".into()],
                ..Filter::default()
            }),
            ["", "News"]
        );
        assert_eq!(
            f(Filter {
                actors: vec!["token".into()],
                ..Filter::default()
            }),
            ["bob"]
        );
        assert_eq!(
            f(Filter {
                target: Some("SPO".into()),
                ..Filter::default()
            }),
            ["Sport"]
        );
        assert_eq!(
            f(Filter {
                from_ms: Some(OCT + 5),
                to_ms: Some(OCT + 20),
                ..Filter::default()
            }),
            ["bob", "Sport"]
        );
        // An action that only starts with the same letters does not match.
        assert!(
            f(Filter {
                actions: vec!["stre".into()],
                ..Filter::default()
            })
            .is_empty()
        );
    }

    #[test]
    fn retention_removes_months_that_are_over_and_zero_keeps_all() {
        let dir = temp_dir("retention");
        let mut app = Appender::new();
        // 2026-08, 2026-09, 2026-10 and 2026-11 (OCT is mid October).
        for back in [3, 2, 1, 0] {
            let ms = NOV - back * 31 * 86_400_000;
            app.append(&dir, month_of(ms), &line(&record("config.put", "x", ms)))
                .unwrap();
        }
        app.close().unwrap();
        let months = || {
            list_months(&dir)
                .iter()
                .map(|f| month_name(f.month))
                .collect::<Vec<_>>()
        };
        assert_eq!(months().len(), 4);
        assert_eq!(maintain(&dir, NOV, 0).unwrap(), 0);
        // 60 days back from mid November is mid September: August (over since Sept 1) goes,
        // September (still has days within the retention) stays.
        assert_eq!(maintain(&dir, NOV, 60).unwrap(), 1);
        assert_eq!(months(), ["2026-09", "2026-10", "2026-11"]);
        // The file of the current month is never removed.
        assert_eq!(maintain(&dir, NOV, 1).unwrap(), 2);
        assert_eq!(months(), ["2026-11"]);
        assert_eq!(maintain(&dir, NOV, 1).unwrap(), 0);
    }

    #[test]
    fn a_missing_directory_has_no_records() {
        let dir = temp_dir("missing").join("nope");
        assert!(ids(&dir, &Filter::default(), None).is_empty());
        assert_eq!(maintain(&dir, NOV, 30).unwrap(), 0);
    }

    #[test]
    fn a_cursor_text_must_parse() {
        assert!(Cursor::decode("2026-10:42").is_some());
        assert!(Cursor::decode("2026-10").is_none());
        assert!(Cursor::decode("2026-13:1").is_none());
        assert!(Cursor::decode("x:1").is_none());
    }
}
