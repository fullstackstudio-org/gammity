//! A log file that rotates by size or by day.
//!
//! The active file is `path`, in both modes.
//!
//! - **Size** ([`Policy::Size`]): when a write would take it past `max_bytes` it becomes
//!   `path.1`, the former `path.1` becomes `path.2`, and so on up to `path.<keep>`; the oldest
//!   one is deleted. With `keep = 0` the active file is simply emptied.
//! - **Daily** ([`Policy::Daily`]): the first write of a new day (UTC) renames the file to
//!   `path.YYYY-MM-DD` (the day it holds) and starts a fresh one; archives that are
//!   `max_age_days` or more days old are deleted (so today plus the `max_age_days - 1` days
//!   before it are kept). A day that grows past `max_bytes` is split first, into
//!   `path.YYYY-MM-DD.1`, `.2`, ... in order, so a runaway log cannot fill the disk within a day.
//!
//! Writes never fail the caller: a log line that cannot be written is dropped (logging must not
//! take the process down), but the next write tries again, also reopening the file.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// When the active file is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// By size only, keeping this many numbered files.
    Size {
        /// Rotated files to keep.
        keep: u32,
    },
    /// By day (UTC), deleting archives at this age in days, and by size within a day.
    Daily {
        /// Days an archive lives.
        max_age_days: u32,
    },
}

/// The current UTC day as days since 1970-01-01.
type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// A rotated log file. See the module docs.
pub struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    policy: Policy,
    clock: Clock,
    state: Mutex<State>,
}

impl std::fmt::Debug for RotatingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotatingFile")
            .field("path", &self.path)
            .field("max_bytes", &self.max_bytes)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct State {
    file: Option<File>,
    size: u64,
    /// The day the active file holds (daily mode).
    day: i64,
}

impl RotatingFile {
    /// Opens (creating it and its directory when needed) `path` for appending.
    pub fn open(path: impl Into<PathBuf>, max_bytes: u64, policy: Policy) -> io::Result<Self> {
        Self::open_with_clock(path, max_bytes, policy, Box::new(utc_day))
    }

    /// [`open`](Self::open) with the day taken from `clock` (for tests).
    pub fn open_with_clock(
        path: impl Into<PathBuf>,
        max_bytes: u64,
        policy: Policy,
        clock: Clock,
    ) -> io::Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let (file, size) = open_append(&path)?;
        let today = clock();
        // A file left from an earlier day is archived by the first write.
        let day = if size > 0 {
            file.metadata()
                .and_then(|m| m.modified())
                .map_or(today, |t| day_of(t).min(today))
        } else {
            today
        };
        let this = Self {
            path,
            max_bytes: max_bytes.max(1),
            policy,
            clock,
            state: Mutex::new(State {
                file: Some(file),
                size,
                day,
            }),
        };
        if let Policy::Daily { max_age_days } = policy {
            prune(&this.path, today, max_age_days);
        }
        Ok(this)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Appends `buf` (one or more whole log lines), rotating first when the day changed or the
    /// file would exceed its size. A single line larger than the limit is written as it is.
    pub fn write_all(&self, buf: &[u8]) {
        let mut st = self.lock();
        if st.file.is_none() {
            match open_append(&self.path) {
                Ok((file, size)) => {
                    st.file = Some(file);
                    st.size = size;
                }
                Err(_) => return,
            }
        }
        if let Policy::Daily { max_age_days } = self.policy {
            let today = (self.clock)();
            if today > st.day {
                if st.size > 0 {
                    self.archive(&mut st, true);
                }
                st.day = today;
                prune(&self.path, today, max_age_days);
            }
        }
        if st.size > 0 && st.size + buf.len() as u64 > self.max_bytes {
            self.rotate(&mut st);
        }
        let Some(file) = st.file.as_mut() else {
            return;
        };
        match file.write_all(buf) {
            Ok(()) => st.size += buf.len() as u64,
            // Reopen on the next write (the file may have been removed or the disk was full).
            Err(_) => st.file = None,
        }
    }

    /// Replaces the active file because it is full.
    fn rotate(&self, st: &mut State) {
        match self.policy {
            Policy::Daily { .. } => self.archive(st, false),
            Policy::Size { keep } => {
                // Close first: renaming an open file is fine on Linux, but a fresh handle is
                // needed anyway.
                st.file = None;
                if keep == 0 {
                    let _ = std::fs::remove_file(&self.path);
                } else {
                    let _ = std::fs::remove_file(numbered(&self.path, keep));
                    for n in (1..keep).rev() {
                        let _ =
                            std::fs::rename(numbered(&self.path, n), numbered(&self.path, n + 1));
                    }
                    let _ = std::fs::rename(&self.path, numbered(&self.path, 1));
                }
                self.reopen(st);
            }
        }
    }

    /// Moves the active file to the archive of the day it holds and opens a fresh one. `last`
    /// is the end of that day: the archive gets the plain date name unless the day was split.
    fn archive(&self, st: &mut State, last: bool) {
        st.file = None;
        let target = archive_name(&self.path, st.day, last);
        let _ = std::fs::rename(&self.path, target);
        self.reopen(st);
    }

    fn reopen(&self, st: &mut State) {
        match open_append(&self.path) {
            Ok((file, size)) => {
                st.file = Some(file);
                st.size = size;
            }
            Err(_) => st.size = 0,
        }
    }
}

fn numbered(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// `path.YYYY-MM-DD` for the end of a day that was not split, else `path.YYYY-MM-DD.<n>` with
/// the first `n` (from 1) that is free.
fn archive_name(path: &Path, day: i64, last: bool) -> PathBuf {
    let mut base = path.as_os_str().to_owned();
    base.push(format!(".{}", date_text(day)));
    let plain = PathBuf::from(&base);
    let piece = |n: u32| {
        let mut name = base.clone();
        name.push(format!(".{n}"));
        PathBuf::from(name)
    };
    if last && !plain.exists() && !piece(1).exists() {
        return plain;
    }
    (1..)
        .map(piece)
        .find(|p| !p.exists())
        .unwrap_or_else(|| piece(u32::MAX))
}

/// Deletes the archives of `path` that are `max_age_days` or more days old at `today`.
fn prune(path: &Path, today: i64, max_age_days: u32) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        if archive_expired(file, name, today, max_age_days) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether `file` is an archive of the log `name` (`name.YYYY-MM-DD` or `name.YYYY-MM-DD.<n>`)
/// that is `max_age_days` or more days old at `today`.
fn archive_expired(file: &str, name: &str, today: i64, max_age_days: u32) -> bool {
    let Some(rest) = file.strip_prefix(name).and_then(|r| r.strip_prefix('.')) else {
        return false;
    };
    let (date, piece) = match rest.split_once('.') {
        Some((date, piece)) => (date, Some(piece)),
        None => (rest, None),
    };
    if piece.is_some_and(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let Some(day) = parse_date(date) else {
        return false;
    };
    today - day >= i64::from(max_age_days)
}

fn open_append(path: &Path) -> io::Result<(File, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((file, size))
}

/// Days since 1970-01-01 (UTC) of `time`.
fn day_of(time: SystemTime) -> i64 {
    let secs = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX),
    };
    secs.div_euclid(86_400)
}

fn utc_day() -> i64 {
    day_of(SystemTime::now())
}

/// `YYYY-MM-DD` of a day number (proleptic Gregorian calendar).
fn date_text(day: i64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The day number of `YYYY-MM-DD`.
fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.split('-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gammity-rotate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rotates_by_size_and_keeps_a_limited_number_of_files() {
        let d = dir("size");
        let path = d.join("app.log");
        let log = RotatingFile::open(&path, 100, Policy::Size { keep: 2 }).unwrap();
        for i in 0..10 {
            // 40 bytes per line: two lines fit in a file.
            log.write_all(format!("line {i:02} {}\n", "x".repeat(31)).as_bytes());
        }
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        // 10 lines of 40 bytes, two per file: the active file holds the last two lines, `.1`
        // the two before them, `.2` the two before that; older files are gone.
        assert!(read(&path).contains("line 09") && read(&path).contains("line 08"));
        assert!(read(&numbered(&path, 1)).contains("line 07"));
        assert!(read(&numbered(&path, 2)).contains("line 05"));
        assert!(!numbered(&path, 3).exists(), "keep = 2");
        for p in [path.clone(), numbered(&path, 1), numbered(&path, 2)] {
            assert!(std::fs::metadata(&p).unwrap().len() <= 100, "{p:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn appends_to_an_existing_file_and_keep_zero_truncates() {
        let d = dir("zero");
        let path = d.join("a/b/app.log");
        let log = RotatingFile::open(&path, 50, Policy::Size { keep: 0 }).unwrap();
        log.write_all(b"first line of text\n");
        log.write_all(b"second line of text\n");
        log.write_all(b"third line of text\n");
        // The third line no longer fit next to the second: the file was emptied.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "third line of text\n"
        );
        assert!(!numbered(&path, 1).exists());
        drop(log);
        // A new handle appends.
        let log = RotatingFile::open(&path, 1000, Policy::Size { keep: 1 }).unwrap();
        log.write_all(b"after reopen\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "third line of text\nafter reopen\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn fake_clock(day: &Arc<AtomicI64>) -> Clock {
        let day = Arc::clone(day);
        Box::new(move || day.load(Ordering::Relaxed))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn dates_round_trip() {
        assert_eq!(date_text(0), "1970-01-01");
        assert_eq!(date_text(19_723), "2024-01-01");
        assert_eq!(date_text(19_782), "2024-02-29");
        for day in [-800, 0, 1, 59, 60, 365, 11_016, 19_782, 25_000] {
            assert_eq!(parse_date(&date_text(day)), Some(day), "{day}");
        }
        assert_eq!(parse_date("2024-13-01"), None);
        assert_eq!(parse_date("2024-1-01"), None);
        assert_eq!(parse_date("2024-01-01-01"), None);
        assert_eq!(parse_date("abcd-ef-gh"), None);
    }

    #[test]
    fn only_old_archives_of_this_log_are_expired() {
        let today = parse_date("2026-12-14").unwrap();
        let old = |f: &str| archive_expired(f, "gammity.log", today, 14);
        // 14 days old or more: gone. 13 days old: kept.
        assert!(old("gammity.log.2026-11-30"));
        assert!(old("gammity.log.2026-11-30.3"));
        assert!(!old("gammity.log.2026-12-01"));
        assert!(!old("gammity.log.2026-12-13"));
        // The active file, size-rotated files, other logs and junk are never touched.
        for keep in [
            "gammity.log",
            "gammity.log.1",
            "gammity.log.2026-11-30.x",
            "gammity.log.2026-11-30.",
            "gammity.log.old",
            "other.log.2020-01-01",
            "gammity.log.20261130",
        ] {
            assert!(!old(keep), "{keep}");
        }
    }

    #[test]
    fn a_new_day_archives_the_file_and_deletes_what_is_too_old() {
        let d = dir("daily");
        let path = d.join("gammity.log");
        let day = Arc::new(AtomicI64::new(parse_date("2026-12-01").unwrap()));
        // Leftovers: a 15-day-old and a 3-day-old archive, a split piece, and an unrelated file.
        for f in [
            "gammity.log.2026-11-16",
            "gammity.log.2026-11-16.1",
            "gammity.log.2026-11-28",
            "notes.txt",
        ] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        let policy = Policy::Daily { max_age_days: 14 };
        let log = RotatingFile::open_with_clock(&path, 10_000, policy, fake_clock(&day)).unwrap();
        // Opening already pruned.
        assert_eq!(
            names(&d),
            ["gammity.log", "gammity.log.2026-11-28", "notes.txt"]
        );
        log.write_all(b"first day\n");
        log.write_all(b"still first day\n");
        assert_eq!(names(&d).len(), 3, "no rotation within the day");

        day.store(parse_date("2026-12-02").unwrap(), Ordering::Relaxed);
        log.write_all(b"second day\n");
        assert_eq!(
            std::fs::read_to_string(d.join("gammity.log.2026-12-01")).unwrap(),
            "first day\nstill first day\n"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second day\n");

        // Thirteen days later the first archive is 14 days old and goes; 2026-12-02 is 13.
        day.store(parse_date("2026-12-15").unwrap(), Ordering::Relaxed);
        log.write_all(b"much later\n");
        let found = names(&d);
        assert!(
            !found.contains(&"gammity.log.2026-12-01".to_owned()),
            "{found:?}"
        );
        assert!(
            found.contains(&"gammity.log.2026-12-02".to_owned()),
            "{found:?}"
        );
        assert!(
            !found.contains(&"gammity.log.2026-11-28".to_owned()),
            "{found:?}"
        );
        assert!(found.contains(&"notes.txt".to_owned()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_day_that_outgrows_the_size_cap_is_split_in_order() {
        let d = dir("split");
        let path = d.join("app.log");
        let day = Arc::new(AtomicI64::new(parse_date("2026-12-01").unwrap()));
        let policy = Policy::Daily { max_age_days: 14 };
        let log = RotatingFile::open_with_clock(&path, 100, policy, fake_clock(&day)).unwrap();
        for i in 0..6 {
            // Two 40-byte lines fit in a file.
            log.write_all(format!("line {i:02} {}\n", "x".repeat(31)).as_bytes());
        }
        let read = |f: &str| std::fs::read_to_string(d.join(f)).unwrap();
        assert!(read("app.log.2026-12-01.1").contains("line 00"));
        assert!(read("app.log.2026-12-01.2").contains("line 02"));
        assert!(read("app.log").contains("line 04") && read("app.log").contains("line 05"));
        // The end of the day takes the next free piece number, so order stays chronological.
        day.store(day.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        log.write_all(b"next day\n");
        assert!(read("app.log.2026-12-01.3").contains("line 05"));
        assert!(!d.join("app.log.2026-12-01").exists());
        assert_eq!(read("app.log"), "next day\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_from_an_earlier_day_is_archived_on_the_first_write() {
        let d = dir("restart");
        let path = d.join("app.log");
        std::fs::write(&path, "written before the restart\n").unwrap();
        // The file was last written "today" in real time; the fake clock says days later.
        let now = utc_day();
        let day = Arc::new(AtomicI64::new(now + 3));
        let policy = Policy::Daily { max_age_days: 14 };
        let log = RotatingFile::open_with_clock(&path, 10_000, policy, fake_clock(&day)).unwrap();
        log.write_all(b"after the restart\n");
        assert_eq!(
            std::fs::read_to_string(d.join(format!("app.log.{}", date_text(now)))).unwrap(),
            "written before the restart\n"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "after the restart\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
