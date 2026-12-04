//! Replacing the running executable atomically, and rolling back.
//!
//! The new binary is written next to the current one (same file system), flushed to disk,
//! smoke-tested (`<new> version`), then the current binary is hard-linked to `<path>.old` and
//! the new one renamed over `<path>`. The path never disappears: a service restarting at any
//! moment starts either the old or the new binary.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use semver::Version;

use crate::{Result, UpdateError};

/// How long `<binary> version` may take.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(15);

/// The executable of this process, with symlinks resolved.
///
/// # Errors
///
/// [`UpdateError::Io`] when it cannot be found (or was deleted).
pub fn current_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| UpdateError::Io(format!("cannot find the running executable: {e}")))?;
    if exe.to_string_lossy().ends_with(" (deleted)") {
        return Err(UpdateError::Io(format!(
            "the running executable {} was deleted or replaced; run the update from the installed binary",
            exe.display()
        )));
    }
    exe.canonicalize()
        .map_err(|e| UpdateError::Io(format!("cannot resolve {}: {e}", exe.display())))
}

/// Where the previous binary is kept: `<path>.old`.
#[must_use]
pub fn backup_path(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// What [`install`] did.
#[derive(Debug, Clone)]
pub struct Installed {
    /// The replaced executable.
    pub path: PathBuf,
    /// The previous binary.
    pub backup: PathBuf,
    /// What the new binary printed for `version`.
    pub reported: String,
}

fn dir_of(exe: &Path) -> Result<&Path> {
    exe.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| UpdateError::Io(format!("{} has no parent directory", exe.display())))
}

fn io_err(what: &str, path: &Path, e: &io::Error) -> UpdateError {
    UpdateError::Io(format!("{what} {}: {e}", path.display()))
}

fn not_writable(dir: &Path, e: &io::Error) -> Option<UpdateError> {
    matches!(
        e.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
    .then(|| UpdateError::NotWritable {
        dir: dir.to_owned(),
        reason: e.to_string(),
    })
}

/// Flushes the directory entry changes of `dir` (best effort).
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Checks up front (before anything is downloaded) that the directory of `exe` is writable.
///
/// # Errors
///
/// [`UpdateError::NotWritable`] when it is not.
pub fn check_writable(exe: &Path) -> Result<()> {
    let dir = dir_of(exe)?;
    let probe = dir.join(format!(".gammity-update-probe-{}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(not_writable(dir, &e).unwrap_or_else(|| io_err("cannot write to", dir, &e))),
    }
}

/// Removes a temporary file when dropped, unless disarmed.
struct TempGuard(Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Replaces `exe` with `binary`, after checking that it answers `version` with
/// `gammity <expected>`. The previous binary is kept at [`backup_path`].
///
/// # Errors
///
/// [`UpdateError::NotWritable`] without write access to the directory; [`UpdateError::Verification`]
/// when the smoke test fails (nothing is replaced then); [`UpdateError::Io`] otherwise.
pub fn install(exe: &Path, binary: &[u8], expected: &Version) -> Result<Installed> {
    let dir = dir_of(exe)?;
    let file_name = exe
        .file_name()
        .ok_or_else(|| UpdateError::Io(format!("{} has no file name", exe.display())))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(format!(".update-{}", std::process::id()));
    let tmp = dir.join(tmp_name);
    let _ = fs::remove_file(&tmp);

    let mode = file_mode(exe);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o700);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| not_writable(dir, &e).unwrap_or_else(|| io_err("cannot create", &tmp, &e)))?;
    let mut guard = TempGuard(Some(tmp.clone()));
    file.write_all(binary)
        .map_err(|e| io_err("cannot write", &tmp, &e))?;
    set_mode(&file, mode).map_err(|e| io_err("cannot set the mode of", &tmp, &e))?;
    file.sync_all()
        .map_err(|e| io_err("cannot flush", &tmp, &e))?;
    drop(file);

    let reported = smoke_test(&tmp, Some(expected))?;

    let backup = backup_path(exe);
    match fs::remove_file(&backup) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(not_writable(dir, &e)
                .unwrap_or_else(|| io_err("cannot remove the old backup", &backup, &e)));
        }
    }
    if fs::hard_link(exe, &backup).is_err() {
        fs::copy(exe, &backup).map_err(|e| {
            not_writable(dir, &e).unwrap_or_else(|| io_err("cannot back up to", &backup, &e))
        })?;
    }
    fs::rename(&tmp, exe)
        .map_err(|e| not_writable(dir, &e).unwrap_or_else(|| io_err("cannot replace", exe, &e)))?;
    guard.0 = None;
    sync_dir(dir);
    Ok(Installed {
        path: exe.to_owned(),
        backup,
        reported,
    })
}

/// Puts [`backup_path`] back in place of `exe`. Returns what the restored binary reports for
/// `version`.
///
/// # Errors
///
/// [`UpdateError::NotFound`] without a backup; [`UpdateError::Verification`] when the backup
/// does not run; [`UpdateError::NotWritable`] / [`UpdateError::Io`] otherwise.
pub fn rollback(exe: &Path) -> Result<String> {
    let dir = dir_of(exe)?;
    let backup = backup_path(exe);
    if !backup.is_file() {
        return Err(UpdateError::NotFound(format!(
            "there is no previous version to roll back to ({} does not exist)",
            backup.display()
        )));
    }
    let reported = smoke_test(&backup, None)?;
    fs::rename(&backup, exe)
        .map_err(|e| not_writable(dir, &e).unwrap_or_else(|| io_err("cannot restore", exe, &e)))?;
    sync_dir(dir);
    Ok(reported)
}

/// `ETXTBSY` ("Text file busy"), the same number on Linux and macOS.
const ETXTBSY: i32 = 26;

/// Runs `<binary> version` and checks that it prints `gammity <expected>` (or any
/// `gammity <version>` when `expected` is `None`). Returns the printed line.
///
/// # Errors
///
/// [`UpdateError::Verification`] when it does not run, times out or prints something else.
pub fn smoke_test(binary: &Path, expected: Option<&Version>) -> Result<String> {
    let fail = |what: String| {
        UpdateError::Verification(format!(
            "the new binary failed its smoke test ({} version): {what}",
            binary.display()
        ))
    };
    // A freshly written executable can briefly be "busy" (ETXTBSY) when another thread of this
    // process forks while the write handle is still open in the child, until that child execs.
    // That clears within milliseconds, so retry a few times before giving up.
    let mut attempt = 0;
    let mut child = loop {
        match Command::new(binary)
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => break child,
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && attempt < 20 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(fail(format!("cannot start it: {e}"))),
        }
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > SMOKE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail("it did not finish in time".to_owned()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(fail(e.to_string())),
        }
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        use std::io::Read;
        let _ = stdout.by_ref().take(4096).read_to_string(&mut out);
    }
    if !status.success() {
        return Err(fail(format!("it exited with {status}")));
    }
    // Only the first line counts: a terminal gets the commit, build date and target under it,
    // and later releases may add more.
    let line = out.lines().next().unwrap_or_default().trim().to_owned();
    let Some(printed) = line.strip_prefix("gammity ") else {
        return Err(fail(format!("unexpected output '{line}'")));
    };
    if let Some(expected) = expected {
        let matches =
            crate::parse_version(printed).is_ok_and(|v| v.cmp_precedence(expected).is_eq());
        if !matches {
            return Err(fail(format!(
                "it reports '{line}', expected gammity {expected}"
            )));
        }
    }
    Ok(line)
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).map_or(0o755, |m| m.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn file_mode(_path: &Path) -> u32 {
    0o755
}

#[cfg(unix)]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // Always executable by its owner, whatever the old mode was.
    file.set_permissions(fs::Permissions::from_mode(mode | 0o700))
}

#[cfg(not(unix))]
fn set_mode(_file: &File, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "gammity-update-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A shell script that behaves like `gammity version`.
    fn fake_binary(version: &str) -> Vec<u8> {
        format!("#!/bin/sh\n[ \"$1\" = version ] && echo \"gammity {version}\"\n").into_bytes()
    }

    fn write_exe(path: &Path, content: &[u8]) {
        fs::write(path, content).expect("write");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn v(s: &str) -> Version {
        Version::parse(s).expect("version")
    }

    #[test]
    fn the_smoke_test_reads_the_first_line_of_a_longer_version_text() {
        let tmp = TempDir::new("multiline");
        let exe = tmp.0.join("gammity");
        let script = "#!/bin/sh\n[ \"$1\" = version ] && printf 'gammity 0.3.0\\n  commit  0123456789ab\\n  built   2026-12-04\\n'\n";
        write_exe(&exe, script.as_bytes());
        assert_eq!(
            smoke_test(&exe, Some(&v("0.3.0"))).expect("runs"),
            "gammity 0.3.0"
        );
        assert!(smoke_test(&exe, Some(&v("0.3.1"))).is_err());
    }

    #[test]
    fn install_replaces_atomically_and_rollback_restores() {
        let tmp = TempDir::new("install");
        let exe = tmp.0.join("gammity");
        write_exe(&exe, &fake_binary("0.1.0"));

        let done = install(&exe, &fake_binary("0.2.0"), &v("0.2.0")).expect("install");
        assert_eq!(done.reported, "gammity 0.2.0");
        assert_eq!(done.backup, tmp.0.join("gammity.old"));
        assert_eq!(smoke_test(&exe, None).expect("runs"), "gammity 0.2.0");
        assert_eq!(
            smoke_test(&done.backup, None).expect("runs"),
            "gammity 0.1.0"
        );
        let mode = fs::metadata(&exe).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(&tmp.0)
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");

        // A second update replaces the backup with the then-current binary.
        install(&exe, &fake_binary("0.3.0"), &v("0.3.0")).expect("install");
        assert_eq!(
            smoke_test(&backup_path(&exe), None).expect("runs"),
            "gammity 0.2.0"
        );

        assert_eq!(rollback(&exe).expect("rollback"), "gammity 0.2.0");
        assert_eq!(smoke_test(&exe, None).expect("runs"), "gammity 0.2.0");
        assert!(!backup_path(&exe).exists());
        // Nothing left to roll back to.
        assert!(matches!(rollback(&exe), Err(UpdateError::NotFound(_))));
    }

    #[test]
    fn failed_smoke_test_changes_nothing() {
        let tmp = TempDir::new("smoke");
        let exe = tmp.0.join("gammity");
        write_exe(&exe, &fake_binary("0.1.0"));
        // Reports a different version than the release.
        let err = install(&exe, &fake_binary("0.2.1"), &v("0.2.0")).expect_err("refused");
        assert!(matches!(err, UpdateError::Verification(_)), "{err}");
        // Not a program at all.
        let err = install(&exe, b"\x7fELF garbage", &v("0.2.0")).expect_err("refused");
        assert!(matches!(err, UpdateError::Verification(_)), "{err}");
        // Exits with an error.
        let err = install(&exe, b"#!/bin/sh\nexit 3\n", &v("0.2.0")).expect_err("refused");
        assert!(matches!(err, UpdateError::Verification(_)), "{err}");

        assert_eq!(smoke_test(&exe, None).expect("runs"), "gammity 0.1.0");
        let names: Vec<_> = fs::read_dir(&tmp.0)
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }

    #[test]
    fn read_only_directory_is_a_clear_error() {
        // Root ignores directory permissions; nothing to check then.
        if is_root() {
            return;
        }
        let tmp = TempDir::new("ro");
        let exe = tmp.0.join("gammity");
        write_exe(&exe, &fake_binary("0.1.0"));
        fs::set_permissions(&tmp.0, fs::Permissions::from_mode(0o555)).expect("chmod");
        let result = install(&exe, &fake_binary("0.2.0"), &v("0.2.0"));
        fs::set_permissions(&tmp.0, fs::Permissions::from_mode(0o755)).expect("chmod");
        let err = result.expect_err("refused");
        assert!(matches!(err, UpdateError::NotWritable { .. }), "{err}");
        assert!(err.to_string().contains("run the update as root"));
    }

    fn is_root() -> bool {
        // Without libc: a root process can create files in a 0555 directory.
        let probe = TempDir::new("rootprobe");
        fs::set_permissions(&probe.0, fs::Permissions::from_mode(0o555)).expect("chmod");
        let root = fs::write(probe.0.join("x"), b"x").is_ok();
        fs::set_permissions(&probe.0, fs::Permissions::from_mode(0o755)).expect("chmod");
        root
    }

    #[test]
    fn backup_path_appends_old() {
        assert_eq!(
            backup_path(Path::new("/usr/local/bin/gammity")),
            PathBuf::from("/usr/local/bin/gammity.old")
        );
    }
}
