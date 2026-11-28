//! A log file that rotates by size.
//!
//! The active file is `path`; when a write would take it past `max_bytes` it becomes
//! `path.1`, the former `path.1` becomes `path.2`, and so on up to `path.<keep>`; the oldest
//! one is deleted. With `keep = 0` the active file is simply emptied. Writes never fail the
//! caller: a log line that cannot be written is dropped (logging must not take the process
//! down), but the next write tries again, also reopening the file.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// A size-rotated log file. See the module docs.
#[derive(Debug)]
pub struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    keep: u32,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    file: Option<File>,
    size: u64,
}

impl RotatingFile {
    /// Opens (creating it and its directory when needed) `path` for appending.
    pub fn open(path: impl Into<PathBuf>, max_bytes: u64, keep: u32) -> io::Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let (file, size) = open_append(&path)?;
        Ok(Self {
            path,
            max_bytes: max_bytes.max(1),
            keep,
            state: Mutex::new(State {
                file: Some(file),
                size,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Appends `buf` (one or more whole log lines), rotating first when the file would
    /// exceed its size. A single line larger than the limit is written as it is.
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

    fn rotate(&self, st: &mut State) {
        // Close first: renaming an open file is fine on Linux, but a fresh handle is needed
        // anyway.
        st.file = None;
        if self.keep == 0 {
            let _ = std::fs::remove_file(&self.path);
        } else {
            let _ = std::fs::remove_file(numbered(&self.path, self.keep));
            for n in (1..self.keep).rev() {
                let _ = std::fs::rename(numbered(&self.path, n), numbered(&self.path, n + 1));
            }
            let _ = std::fs::rename(&self.path, numbered(&self.path, 1));
        }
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

fn open_append(path: &Path) -> io::Result<(File, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((file, size))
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
        let log = RotatingFile::open(&path, 100, 2).unwrap();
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
        let log = RotatingFile::open(&path, 50, 0).unwrap();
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
        let log = RotatingFile::open(&path, 1000, 1).unwrap();
        log.write_all(b"after reopen\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "third line of text\nafter reopen\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
