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
//! one.) The last comparison reads the file through a handle it keeps open, and that handle is
//! read once more after the rename: an editor that writes the file in place (into the same
//! inode) between the comparison and the rename wrote into the file that was just replaced.
//! Then the replaced file is put back under the config name (renamed back from a hard link
//! kept for this, so an editor still writing keeps writing into the named file; where links
//! are not possible, its content is written back) and the write is refused like any other
//! conflict (the API answers `409 revision_conflict`, the watcher then loads the edit). The
//! backup then already holds the edited file. Should putting it back fail, the new file stays
//! in place and the edit is saved next to it as `<name>.conflict-<unix ms>` (logged as an
//! error), so neither change is lost silently.
//!
//! What remains: an editor that replaces the file by a rename of its own (`sed -i`) in the
//! moment between the comparison and our rename cannot be told apart afterwards, and an editor
//! that still holds the old file open and writes into it after the check that follows the
//! rename writes into the file now kept as `<name>.bak` (where the backup is a hard link).
//!
//! A symlinked config path is resolved first, so the link survives and its target is
//! replaced. Any failure before the rename removes the temporary files and leaves the old
//! file untouched; a crash at any point leaves either the old or the new complete file under
//! the config name (at worst with a stale temporary file next to it, which the watcher
//! ignores). A failing `fsync` of the directory after the rename is only logged: the new
//! file is already in place and is what a reload would read.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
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
/// directory untouched when it does not (or when it is gone). An edit written into the file
/// in place at the very moment of the rename is put back under the config name and also
/// answers `Ok(false)`; the backup then holds that edit too. Should putting it back fail, the
/// answer is `Ok(true)` (the file holds `bytes`) and the edit is saved as
/// `<name>.conflict-<unix ms>` next to it, with an error in the log. Blocking.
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
    write_guarded_with(path, bytes, expected, || {}, put_back)
}

/// How a late in-place edit is put back ([`put_back`]; tests make it fail).
type PutBack = fn(&Path, Option<&Path>, &File, &[u8], Option<&fs::Metadata>) -> io::Result<()>;

/// [`write_guarded`]; `before_rename` runs between the last comparison and the rename (tests
/// put an edit into that moment), `put_back` restores such an edit.
fn write_guarded_with(
    path: &Path,
    bytes: &[u8],
    expected: Option<&[u8]>,
    before_rename: impl FnOnce(),
    put_back: PutBack,
) -> io::Result<bool> {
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
    // A guarded write keeps a hard link to the file it replaces under a temporary name, so a
    // late conflict can put that very file back (see the module docs). Removed on every path.
    let mut kept = TempGuard(None);
    if expected.is_some() && previous.is_some() {
        let link = temp_path(&target, "old");
        if fs::hard_link(&target, &link).is_ok() {
            kept.0 = Some(link);
        }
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
    // Checked again as late as possible (the backup and the temporary file took time), through
    // a handle that still reads the replaced file after the rename.
    let watched = match expected {
        Some(expected) => {
            let mut current = match File::open(&target) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(e),
            };
            if read_from_start(&mut current)? != expected {
                return Ok(false);
            }
            Some((current, expected))
        }
        None => None,
    };
    before_rename();
    fs::rename(&temp, &target)?;
    guard.disarm();
    if let Some((mut replaced, expected)) = watched {
        let now = read_from_start(&mut replaced)?;
        if now != expected {
            // Written in place between the comparison and the rename: put it back. Should
            // that fail, the new file stays in place and the write counts as done (that is
            // what the file holds); the edit is saved next to it, and the log says so.
            match put_back(
                &target,
                kept.0.as_deref(),
                &replaced,
                &now,
                previous.as_ref(),
            ) {
                Ok(()) => {
                    sync_directory(&target);
                    return Ok(false);
                }
                Err(e) => match save_conflict_copy(&target, &now, previous.as_ref()) {
                    Ok(copy) => tracing::error!(
                        path = %target.display(),
                        copy = %copy.display(),
                        "the config was edited in place while it was being replaced, and putting \
                         the edit back failed ({e}); the edit was saved as {}, merge it by hand",
                        copy.display()
                    ),
                    Err(e2) => tracing::error!(
                        path = %target.display(),
                        "the config was edited in place while it was being replaced; putting \
                         the edit back failed ({e}) and saving it failed too ({e2}); look for \
                         it in the backup"
                    ),
                },
            }
        }
    }
    sync_directory(&target);
    Ok(true)
}

/// The whole content of `file`, read from its start.
fn read_from_start(file: &mut File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut out = Vec::new();
    file.read_to_end(&mut out)?;
    Ok(out)
}

/// Puts the file a guarded write replaced (`replaced`, now holding `content`) back under
/// `target`: by renaming the hard link `kept` to it back when that is the same file, else by
/// writing `content` atomically.
fn put_back(
    target: &Path,
    kept: Option<&Path>,
    replaced: &File,
    content: &[u8],
    previous: Option<&fs::Metadata>,
) -> io::Result<()> {
    if let Some(kept) = kept
        && same_file(&replaced.metadata()?, &fs::metadata(kept)?)
    {
        fs::rename(kept, target)?;
    } else {
        let temp = temp_path(target, "tmp");
        let mut guard = TempGuard(Some(temp.clone()));
        let mut file = create_private(&temp)?;
        if let Some(meta) = previous {
            copy_ownership(&file, meta)?;
        }
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, target)?;
        guard.disarm();
    }
    tracing::warn!(
        path = %target.display(),
        "the config was edited in place while it was being replaced; the edit was put back"
    );
    Ok(())
}

/// Saves `content` (an edit that could not be put back) as `<name>.conflict-<unix ms>` next to
/// `target`, with the permissions of the replaced file, durably. Returns its path.
fn save_conflict_copy(
    target: &Path,
    content: &[u8],
    previous: Option<&fs::Metadata>,
) -> io::Result<PathBuf> {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for n in 0..100u32 {
        let candidate = if n == 0 {
            target.with_file_name(format!("{name}.conflict-{ms}"))
        } else {
            target.with_file_name(format!("{name}.conflict-{ms}-{n}"))
        };
        let mut file = match create_private(&candidate) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        // A half-written copy is removed again.
        let mut guard = TempGuard(Some(candidate.clone()));
        if let Some(meta) = previous {
            copy_ownership(&file, meta)?;
        }
        file.write_all(content)?;
        file.sync_all()?;
        guard.disarm();
        sync_directory(target);
        return Ok(candidate);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for a conflict copy",
    ))
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

/// `fsync`s the directory of `target` so a rename in it is durable; a failure is only logged.
fn sync_directory(target: &Path) {
    if let Err(e) = File::open(directory_of(target)).and_then(|d| d.sync_all()) {
        tracing::warn!(
            path = %target.display(),
            "config written, but syncing its directory failed: {e}"
        );
    }
}

/// Makes `<name>.bak` a complete copy of the current file (hard link, or copy as fallback).
fn backup(target: &Path) -> io::Result<()> {
    let temp = temp_path(target, "bak");
    // Not disarmed: when the backup already is a hard link to the current file (a guarded
    // write refused after its backup), `rename` of two links to one file does nothing and
    // leaves the temporary name behind; the guard removes it. After a real rename there is
    // nothing left to remove.
    let _guard = TempGuard(Some(temp.clone()));
    if fs::hard_link(target, &temp).is_err() {
        fs::copy(target, &temp)?;
        File::open(&temp)?.sync_all()?;
    }
    fs::rename(&temp, backup_path(target))?;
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
    fn an_edit_in_place_at_the_moment_of_the_rename_is_put_back_and_refused() {
        let dir = Dir::new("inplace");
        let path = dir.0.join("gammity.json");
        fs::write(&path, b"old").expect("write");
        let mut editor = None;
        // An editor that rewrites the same inode (truncate and write) after the last
        // comparison: without the check after the rename its edit would be lost.
        let written = write_guarded_with(
            &path,
            b"mine",
            Some(b"old"),
            || {
                let mut f = OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&path)
                    .expect("open in place");
                f.write_all(b"edited").expect("edit");
                editor = Some(f);
            },
            put_back,
        )
        .expect("write");
        assert!(!written, "refused as a conflict");
        assert_eq!(fs::read(&path).expect("read"), b"edited");
        // The very file is back under the name: the editor, still writing, writes into it.
        editor
            .expect("the editor ran")
            .write_all(b" more")
            .expect("write on");
        assert_eq!(fs::read(&path).expect("read"), b"edited more");
        assert_eq!(entries(&dir.0), ["gammity.json", "gammity.json.bak"]);
        // Without an edit the guarded write goes through and leaves no temporary link.
        assert!(write_atomic_if_unchanged(&path, b"mine", b"edited more").expect("write"));
        assert_eq!(fs::read(&path).expect("read"), b"mine");
        assert_eq!(fs::read(backup_path(&path)).expect("bak"), b"edited more");
        assert_eq!(entries(&dir.0), ["gammity.json", "gammity.json.bak"]);
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_in_place_that_cannot_be_put_back_is_saved_as_a_conflict_copy() {
        use std::os::unix::fs::PermissionsExt;
        fn fail(
            _: &Path,
            _: Option<&Path>,
            _: &File,
            _: &[u8],
            _: Option<&fs::Metadata>,
        ) -> io::Result<()> {
            Err(io::Error::other("put back fails"))
        }
        let dir = Dir::new("conflictcopy");
        let path = dir.0.join("gammity.json");
        fs::write(&path, b"old").expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
        // An in-place edit between the last comparison and the rename, and putting it back
        // fails: the new file stays (the write counts as done), the edit is saved next to it.
        let written = write_guarded_with(
            &path,
            b"mine",
            Some(b"old"),
            || {
                OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&path)
                    .expect("open in place")
                    .write_all(b"edited")
                    .expect("edit");
            },
            fail,
        )
        .expect("write");
        assert!(written, "the file holds the new content");
        assert_eq!(fs::read(&path).expect("read"), b"mine");
        let names = entries(&dir.0);
        assert_eq!(names.len(), 3, "{names:?}");
        assert_eq!(&names[..2], ["gammity.json", "gammity.json.bak"]);
        assert!(names[2].starts_with("gammity.json.conflict-"), "{names:?}");
        let copy = dir.0.join(&names[2]);
        assert_eq!(fs::read(&copy).expect("copy"), b"edited");
        let mode = fs::metadata(&copy).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "the copy keeps the permissions of the config");
        // A second copy in the same millisecond gets a name of its own.
        let meta = fs::metadata(&path).expect("meta");
        let a = save_conflict_copy(&path, b"one", Some(&meta)).expect("copy");
        let b = save_conflict_copy(&path, b"two", Some(&meta)).expect("copy");
        assert_ne!(a, b);
        assert_eq!(fs::read(&a).expect("a"), b"one");
        assert_eq!(fs::read(&b).expect("b"), b"two");
    }

    #[test]
    fn without_a_link_the_edited_content_is_written_back() {
        let dir = Dir::new("putback");
        let path = dir.0.join("gammity.json");
        let replaced_path = dir.0.join("replaced");
        fs::write(&replaced_path, b"edited").expect("write");
        fs::write(&path, b"mine").expect("write");
        let replaced = File::open(&replaced_path).expect("open");
        put_back(&path, None, &replaced, b"edited", None).expect("put back");
        assert_eq!(fs::read(&path).expect("read"), b"edited");
        assert_eq!(entries(&dir.0), ["gammity.json", "replaced"]);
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
