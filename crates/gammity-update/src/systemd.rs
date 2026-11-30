//! Restarting the systemd service after an update.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{Result, UpdateError};

/// Name of the unit `packaging/gammity.service` installs.
pub const UNIT: &str = "gammity";

/// Whether the unit `unit` is active and runs the executable at `exe` (its `ExecStart` path,
/// with symlinks resolved, is `exe`). Without systemd this is `false`.
#[must_use]
pub fn unit_runs(unit: &str, exe: &Path) -> bool {
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !active {
        return false;
    }
    let Ok(out) = Command::new("systemctl")
        .args(["show", "--property=ExecStart", "--value", unit])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    exec_start_path(&String::from_utf8_lossy(&out.stdout))
        .is_some_and(|p| p == exe || p.canonicalize().is_ok_and(|p| p == exe))
}

/// The `path=` of `systemctl show --property=ExecStart --value` output
/// (`{ path=/usr/local/bin/gammity ; argv[]=... }`).
#[must_use]
pub fn exec_start_path(show: &str) -> Option<PathBuf> {
    let start = show.find("path=")? + "path=".len();
    let rest = &show[start..];
    let end = rest.find(" ;").unwrap_or(rest.len());
    let path = rest[..end].trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// `systemctl restart <unit>`.
///
/// # Errors
///
/// [`UpdateError::Io`] when systemctl fails.
pub fn restart(unit: &str) -> Result<()> {
    let status = Command::new("systemctl")
        .args(["restart", unit])
        .stdin(Stdio::null())
        .status()
        .map_err(|e| UpdateError::Io(format!("cannot run systemctl: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(UpdateError::Io(format!(
            "systemctl restart {unit} failed ({status}); check `journalctl -u {unit}`"
        )))
    }
}

/// `systemctl reset-failed <unit>` (best effort): clears the start limit of a unit that was
/// restarted too often, so the next restart is not refused.
pub fn reset_failed(unit: &str) {
    let _ = Command::new("systemctl")
        .args(["reset-failed", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Whether `unit` is active.
#[must_use]
pub fn is_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The main process id of `unit` (`None` when it has none or systemd cannot be asked).
#[must_use]
pub fn main_pid(unit: &str) -> Option<u32> {
    let out = Command::new("systemctl")
        .args(["show", "--property=MainPID", "--value", unit])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .ok()
        .filter(|pid| *pid != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exec_start() {
        let show = "{ path=/usr/local/bin/gammity ; argv[]=/usr/local/bin/gammity run -c /etc/gammity/gammity.json ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }\n";
        assert_eq!(
            exec_start_path(show),
            Some(PathBuf::from("/usr/local/bin/gammity"))
        );
        assert_eq!(exec_start_path(""), None);
        assert_eq!(exec_start_path("{ path= ; }"), None);
    }
}
