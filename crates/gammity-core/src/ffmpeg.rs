//! Finding the `ffmpeg` executable: the one place that decides where it is.
//!
//! The preview decoder (`gammity-output`) and the transcoder capability probe
//! (`gammity-transcode`) both call [`detect_ffmpeg`] with `settings.ffmpeg_path`, so they
//! never disagree about whether ffmpeg exists. Detection is a handful of `stat` calls: cheap
//! enough to repeat while ffmpeg is missing (it can be installed while gammity runs).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Whether `path` is a regular file with an execute bit.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Finds an executable called `name` in the directories of `PATH`.
#[must_use]
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    find_in(name, std::env::var_os("PATH")?.as_os_str())
}

/// Finds an executable called `name` in the directories of `path_var` (a `PATH`-style list).
#[must_use]
pub fn find_in(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(name))
        .find(|p| is_executable_file(p))
}

/// An executable: a path that is one (when `name` contains a `/`), or a name found in `PATH`.
#[must_use]
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable_file(&p).then_some(p);
    }
    find_in_path(name)
}

/// Finds `ffmpeg`: the configured path (a file, or a name looked up in `PATH`), else `ffmpeg`
/// in `PATH`.
#[must_use]
pub fn detect_ffmpeg(configured: Option<&str>) -> Option<PathBuf> {
    find_executable(
        configured
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .unwrap_or("ffmpeg"),
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn detects_a_path_a_name_and_the_default() {
        let dir = std::env::temp_dir().join(format!("gammity-core-ffmpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-ffmpeg");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plain = dir.join("plain");
        std::fs::write(&plain, "x").unwrap();

        assert_eq!(
            detect_ffmpeg(Some(script.to_str().unwrap())),
            Some(script.clone())
        );
        assert_eq!(detect_ffmpeg(Some(plain.to_str().unwrap())), None);
        assert_eq!(detect_ffmpeg(Some("/nonexistent/ffmpeg")), None);
        assert_eq!(find_in("fake-ffmpeg", dir.as_os_str()), Some(script));
        assert_eq!(find_in("nothing", dir.as_os_str()), None);
        assert_eq!(find_in("fake-ffmpeg", OsStr::new("")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
