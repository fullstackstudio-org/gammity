//! Atomic replacement of the config file (AD-11).
//!
//! 1. The previous version is preserved as `<name>.bak`: a hard link to the current file
//!    (or a copy where links are not possible) is created under a temporary name and renamed
//!    over the old backup, so the backup is never a torn file either.
//! 2. The new content goes to a temporary file in the same directory (`.<name>.tmp-<pid>-<n>`,
//!    created exclusively with mode 0600), gets the permissions (and, best effort, the owner)
//!    of the file it replaces, and is `fsync`ed.
//! 3. `rename` puts it in place, then the directory is `fsync`ed so the rename is durable.
//!
//! [`write_atomic_if_unchanged`] also compares the file with the content the caller based
//! its change on, once before the backup and once more right before the rename, and writes
//! nothing when it differs: an edit made by someone else while the change was being prepared
//! is not overwritten. (An advisory lock would not help here: editors and `sed -i` do not take
//! one. What remains is the moment between the last comparison and the rename.)
//!
//! A symlinked config path is resolved first, so the link survives and its target is
//! replaced. Any failure before the rename removes the temporary files and leaves the old
//! file untouched; a crash at any point leaves either the old or the new complete file under
//! the config name (at worst with a stale temporary file next to it, which the watcher
//! ignores). A failing `fsync` of the directory after the rename is only logged: the new
//! file is already in place and is what a reload would read.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Distinguishes temporary files of one process.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The backup path of a config file: `<name>.bak` next to it.
#[must_use]
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".bak");
    path.with_file_name(name)
}

fn temp_path(target: &Path, kind: &str) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{name}.{kind}-{}-{n}", std::process::id()))
}

fn directory_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Removes a temporary file on drop unless it was renamed into place.
struct TempGuard(Option<PathBuf>);

impl TempGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Replaces the file at `path` with `bytes` atomically and durably, keeping the previous
/// version as `<name>.bak`. Blocking.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_guarded(path, bytes, None).map(|_| ())
}

/// Like [`write_atomic`], but only while the file still holds exactly `expected` (the content
/// the change was based on). Returns `Ok(false)` and leaves the file, its backup and the
/// directory untouched when it does not (or when it is gone). Blocking.
pub fn write_atomic_if_unchanged(path: &Path, bytes: &[u8], expected: &[u8]) -> io::Result<bool> {
    write_guarded(path, bytes, Some(expected))
}

/// Whether the file at `target` holds exactly `expected`.
fn still_holds(target: &Path, expected: &[u8]) -> io::Result<bool> {
    match fs::read(target) {
        Ok(current) => Ok(current == expected),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn write_guarded(path: &Path, bytes: &[u8], expected: Option<&[u8]>) -> io::Result<bool> {
    // Write through a symlink instead of replacing it.
    let target = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == io::ErrorKind::NotFound => path.to_path_buf(),
        Err(e) => return Err(e),
    };
    let previous = match fs::metadata(&target) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(expected) = expected
        && !still_holds(&target, expected)?
    {
        return Ok(false);
    }
    if previous.is_some() {
        backup(&target)?;
    }

    let temp = temp_path(&target, "tmp");
    let mut guard = TempGuard(Some(temp.clone()));
    let mut file = create_private(&temp)?;
    if let Some(meta) = &previous {
        copy_ownership(&file, meta)?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    // Checked again as late as possible: the backup and the temporary file took time.
    if let Some(expected) = expected
        && !still_holds(&target, expected)?
    {
        return Ok(false);
    }
    fs::rename(&temp, &target)?;
    guard.disarm();
    if let Err(e) = File::open(directory_of(&target)).and_then(|d| d.sync_all()) {
        tracing::warn!(
            path = %target.display(),
            "config written, but syncing its directory failed: {e}"
        );
    }
    Ok(true)
}

/// Makes `<name>.bak` a complete copy of the current file (hard link, or copy as fallback).
fn backup(target: &Path) -> io::Result<()> {
    let temp = temp_path(target, "bak");
    let mut guard = TempGuard(Some(temp.clone()));
    if fs::hard_link(target, &temp).is_err() {
        fs::copy(target, &temp)?;
        File::open(&temp)?.sync_all()?;
    }
    fs::rename(&temp, backup_path(target))?;
    guard.disarm();
    Ok(())
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Gives the new file the mode of the old one, and its owner when the process may (root).
#[cfg(unix)]
fn copy_ownership(file: &File, previous: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    file.set_permissions(previous.permissions())?;
    // Only root may give a file away; for everybody else this is a no-op or fails harmlessly.
    let _ = std::os::unix::fs::fchown(file, Some(previous.uid()), Some(previous.gid()));
    Ok(())
}

#[cfg(not(unix))]
fn copy_ownership(file: &File, previous: &fs::Metadata) -> io::Result<()> {
    file.set_permissions(previous.permissions())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("gammity-write-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn replaces_and_keeps_a_backup() {
        let dir = Dir::new("replace");
        let path = dir.0.join("gammity.json");
        fs::write(&path, b"old").expect("write");
        write_atomic(&path, b"new").expect("atomic write");
        assert_eq!(fs::read(&path).expect("read"), b"new");
        assert_eq!(fs::read(backup_path(&path)).expect("bak"), b"old");
        write_atomic(&path, b"newer").expect("atomic write");
        assert_eq!(fs::read(backup_path(&path)).expect("bak"), b"new");
        assert_eq!(entries(&dir.0), ["gammity.json", "gammity.json.bak"]);
    }

    #[test]
    fn a_guarded_write_leaves_a_changed_file_alone() {
        let dir = Dir::new("guarded");
        let path = dir.0.join("gammity.json");
        fs::write(&path, b"old").expect("write");
        // Still the expected content: written, with a backup.
        assert!(write_atomic_if_unchanged(&path, b"new", b"old").expect("write"));
        assert_eq!(fs::read(&path).expect("read"), b"new");
        // Edited by someone else: nothing written, the backup untouched, no leftovers.
        fs::write(&path, b"edited").expect("edit");
        assert!(!write_atomic_if_unchanged(&path, b"mine", b"new").expect("write"));
        assert_eq!(fs::read(&path).expect("read"), b"edited");
        assert_eq!(fs::read(backup_path(&path)).expect("bak"), b"old");
        assert_eq!(entries(&dir.0), ["gammity.json", "gammity.json.bak"]);
        // Gone: nothing written either.
        fs::remove_file(&path).expect("remove");
        assert!(!write_atomic_if_unchanged(&path, b"mine", b"edited").expect("write"));
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_creates_new_files_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new("perms");
        let path = dir.0.join("gammity.json");
        write_atomic(&path, b"first").expect("create");
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
        write_atomic(&path, b"second").expect("replace");
        assert_eq!(mode(&path), 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn writes_through_a_symlink() {
        let dir = Dir::new("symlink");
        let real = dir.0.join("real.json");
        let link = dir.0.join("gammity.json");
        fs::write(&real, b"old").expect("write");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        write_atomic(&link, b"new").expect("write");
        assert!(
            fs::symlink_metadata(&link)
                .expect("meta")
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&real).expect("read"), b"new");
    }

    #[test]
    fn a_failure_leaves_the_old_file_and_no_temporaries() {
        let dir = Dir::new("fail");
        let path = dir.0.join("gammity.json");
        fs::write(&path, b"old").expect("write");
        // A non-empty directory where the backup goes makes the backup rename fail, even
        // for root.
        let bak = backup_path(&path);
        fs::create_dir(&bak).expect("dir");
        fs::write(bak.join("keep"), b"x").expect("write");
        assert!(write_atomic(&path, b"new").is_err());
        assert_eq!(fs::read(&path).expect("read"), b"old");
        assert_eq!(entries(&dir.0), ["gammity.json", "gammity.json.bak"]);
    }
}
