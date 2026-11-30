//! The update request file: written by the API service (unprivileged), read by the root helper
//! `gammity update --from-request <file>` (AD-73).
//!
//! The helper trusts nothing in the file except the version string, which must be `latest` or
//! a strict `vX.Y.Z`. A release older than the installed one is always refused (downgrades are
//! for root on the host: `gammity update --version` or `--rollback`). `allow_prerelease` only
//! counts when the root-read config also has `settings.update.pre` (see [`check_release`]).
//! Everything else (`id`, `actor`) is echoed into the status file as data, after length and
//! character checks.
//!
//! Before the helper parses the file it checks it: a regular file (not a symlink, a single
//! link), owned by root or the service user, not writable by group or others, at most
//! [`MAX_REQUEST_BYTES`] bytes, in a directory that is not world-writable; the checks are made on
//! the opened file descriptor and compared with the path, so the file cannot be swapped between
//! the check and the read.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Result, UpdateError};

/// Version of the request file format.
pub const REQUEST_FORMAT: u32 = 1;

/// Largest accepted request file.
pub const MAX_REQUEST_BYTES: u64 = 4096;

/// Name of the request file inside the update directory.
pub const REQUEST_FILE: &str = "request.json";

/// A request older than this is refused (a request left behind across a reboot never installs
/// anything on its own).
pub const MAX_REQUEST_AGE_MS: u64 = 15 * 60 * 1000;

/// How far in the future a request's time may be (clock steps).
pub const MAX_REQUEST_SKEW_MS: u64 = 60 * 1000;

/// The update directory of a standard installation (the systemd `StateDirectory` of the
/// service, `/var/lib/gammity`, plus `update`).
pub const DEFAULT_UPDATE_DIR: &str = "/var/lib/gammity/update";

/// The request file as it is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateRequest {
    /// [`REQUEST_FORMAT`].
    pub format: u32,
    /// Id of the request (letters, digits, `-`; at most 64).
    pub id: String,
    /// `latest` or `vX.Y.Z`.
    pub version: String,
    /// Allow a release GitHub marks as a pre-release.
    #[serde(default)]
    pub allow_prerelease: bool,
    /// Who asked (a user name or token name; data only).
    pub actor: String,
    /// When it was asked, Unix milliseconds.
    pub requested_at_ms: u64,
}

/// The release a request asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The newest release.
    Latest,
    /// One release, `vX.Y.Z`.
    Tag(String),
}

impl Target {
    /// The text form (`latest` or the tag).
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Latest => "latest",
            Self::Tag(t) => t,
        }
    }
}

/// Parses the version string of a request: `latest` or exactly `v<digits>.<digits>.<digits>`
/// (no pre-release suffix, no build metadata, no leading zeros, no spaces).
///
/// # Errors
///
/// [`UpdateError::Invalid`] for anything else.
pub fn parse_target(version: &str) -> Result<Target> {
    if version == "latest" {
        return Ok(Target::Latest);
    }
    let invalid = || {
        UpdateError::Invalid(format!(
            "the version must be \"latest\" or vX.Y.Z, not '{}'",
            printable(version, 40)
        ))
    };
    let rest = version.strip_prefix('v').ok_or_else(invalid)?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 3 {
        return Err(invalid());
    }
    for part in parts {
        let digits_only = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        let leading_zero = part.len() > 1 && part.starts_with('0');
        if !digits_only || leading_zero || part.len() > 9 {
            return Err(invalid());
        }
    }
    Ok(Target::Tag(version.to_owned()))
}

/// At most `max` characters of `s`, control characters replaced (for messages).
#[must_use]
pub fn printable(s: &str, max: usize) -> String {
    s.chars()
        .take(max)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn valid_actor(actor: &str) -> bool {
    !actor.is_empty() && actor.chars().count() <= 64 && !actor.chars().any(char::is_control)
}

impl UpdateRequest {
    /// Checks every field against `now_ms`; returns the target release.
    ///
    /// # Errors
    ///
    /// [`UpdateError::Invalid`] naming the first problem.
    pub fn validate(&self, now_ms: u64) -> Result<Target> {
        if self.format != REQUEST_FORMAT {
            return Err(UpdateError::Invalid(format!(
                "unsupported request format {} (expected {REQUEST_FORMAT})",
                self.format
            )));
        }
        if !valid_id(&self.id) {
            return Err(UpdateError::Invalid(
                "the request id must be 1-64 letters, digits or '-'".to_owned(),
            ));
        }
        if !valid_actor(&self.actor) {
            return Err(UpdateError::Invalid(
                "the actor must be 1-64 printable characters".to_owned(),
            ));
        }
        if self.requested_at_ms.saturating_add(MAX_REQUEST_AGE_MS) < now_ms {
            return Err(UpdateError::Invalid(
                "the request is older than 15 minutes; ask again".to_owned(),
            ));
        }
        if self.requested_at_ms > now_ms.saturating_add(MAX_REQUEST_SKEW_MS) {
            return Err(UpdateError::Invalid(
                "the request time lies in the future".to_owned(),
            ));
        }
        parse_target(&self.version)
    }

    /// Parses a request from the bytes of a file (no size or field checks beyond JSON; see
    /// [`UpdateRequest::validate`]).
    ///
    /// # Errors
    ///
    /// [`UpdateError::Invalid`] when the bytes are too many or not a request.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > MAX_REQUEST_BYTES {
            return Err(UpdateError::Invalid(format!(
                "the request file is larger than {MAX_REQUEST_BYTES} bytes"
            )));
        }
        serde_json::from_slice(bytes)
            .map_err(|e| UpdateError::Invalid(format!("the request file is not valid: {e}")))
    }
}

/// Whether the helper may install `wanted` over `running`: never the same version, never an
/// older one (whatever the request says), and a pre-release only when the request allows it
/// *and* `pre_setting` (`settings.update.pre`) is on.
///
/// # Errors
///
/// A message for people naming the refusal.
pub fn check_release(
    running: &semver::Version,
    wanted: &semver::Version,
    tag: &str,
    prerelease: bool,
    allow_prerelease: bool,
    pre_setting: bool,
) -> std::result::Result<(), String> {
    if prerelease && !(allow_prerelease && pre_setting) {
        return Err(format!(
            "{tag} is a pre-release; set settings.update.pre to allow pre-releases"
        ));
    }
    match crate::compare(running, wanted) {
        crate::Comparison::Same => Err(format!("gammity {running} is already installed")),
        crate::Comparison::Older => Err(format!(
            "{tag} is older than the installed {running}; downgrades are refused from the API (on the host: `sudo gammity update --version {tag}` or `sudo gammity update --rollback`)"
        )),
        crate::Comparison::Newer => Ok(()),
    }
}

/// What [`check_file_meta`] needs to know about a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFacts {
    /// A regular file (not a symlink, directory or device).
    pub regular: bool,
    /// Owner uid.
    pub uid: u32,
    /// Permission bits.
    pub mode: u32,
    /// Number of hard links.
    pub nlink: u64,
    /// Size in bytes.
    pub size: u64,
}

/// The ownership and mode rules of the request file: regular, a single link, owned by root
/// (`0`) or `service_uid`, not writable by group or others, not too large.
///
/// # Errors
///
/// [`UpdateError::Invalid`] naming the rule that is broken.
pub fn check_file_meta(facts: &FileFacts, service_uid: u32) -> Result<()> {
    if !facts.regular {
        return Err(UpdateError::Invalid(
            "the request is not a regular file (symlinks are refused)".to_owned(),
        ));
    }
    if facts.uid != 0 && facts.uid != service_uid {
        return Err(UpdateError::Invalid(format!(
            "the request file is owned by uid {}, not by root or the service user (uid {service_uid})",
            facts.uid
        )));
    }
    if facts.mode & 0o022 != 0 {
        return Err(UpdateError::Invalid(format!(
            "the request file is writable by group or others (mode {:o})",
            facts.mode & 0o7777
        )));
    }
    if facts.nlink != 1 {
        return Err(UpdateError::Invalid(
            "the request file has more than one hard link".to_owned(),
        ));
    }
    if facts.size > MAX_REQUEST_BYTES {
        return Err(UpdateError::Invalid(format!(
            "the request file is larger than {MAX_REQUEST_BYTES} bytes"
        )));
    }
    Ok(())
}

/// The rules of the directory that holds the request: a directory owned by root or
/// `service_uid`, not writable by others.
///
/// # Errors
///
/// [`UpdateError::Invalid`] naming the rule that is broken.
pub fn check_dir_meta(is_dir: bool, uid: u32, mode: u32, service_uid: u32) -> Result<()> {
    if !is_dir {
        return Err(UpdateError::Invalid(
            "the update directory is not a directory".to_owned(),
        ));
    }
    if uid != 0 && uid != service_uid {
        return Err(UpdateError::Invalid(format!(
            "the update directory is owned by uid {uid}, not by root or the service user"
        )));
    }
    if mode & 0o002 != 0 {
        return Err(UpdateError::Invalid(
            "the update directory is writable by others".to_owned(),
        ));
    }
    Ok(())
}

/// Reads and checks the request at `path` (see the module documentation). The file is read
/// through one descriptor whose device and inode must match the path's `lstat`.
///
/// # Errors
///
/// [`UpdateError::NotFound`] without a file; [`UpdateError::Invalid`] when a rule is broken;
/// [`UpdateError::Io`] otherwise.
#[cfg(unix)]
pub fn read_request_file(path: &Path, service_uid: u32) -> Result<UpdateRequest> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| UpdateError::Invalid(format!("{} has no directory", path.display())))?;
    let dir_meta = fs::symlink_metadata(dir)
        .map_err(|e| UpdateError::Io(format!("cannot read {}: {e}", dir.display())))?;
    check_dir_meta(
        dir_meta.is_dir(),
        dir_meta.uid(),
        dir_meta.permissions().mode(),
        service_uid,
    )?;

    let link = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(UpdateError::NotFound(format!(
                "there is no update request at {}",
                path.display()
            )));
        }
        Err(e) => {
            return Err(UpdateError::Io(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let facts = |m: &fs::Metadata| FileFacts {
        regular: m.file_type().is_file(),
        uid: m.uid(),
        mode: m.permissions().mode(),
        nlink: m.nlink(),
        size: m.len(),
    };
    check_file_meta(&facts(&link), service_uid)?;

    let file = File::open(path)
        .map_err(|e| UpdateError::Io(format!("cannot open {}: {e}", path.display())))?;
    let opened = file
        .metadata()
        .map_err(|e| UpdateError::Io(format!("cannot read {}: {e}", path.display())))?;
    if opened.dev() != link.dev() || opened.ino() != link.ino() {
        return Err(UpdateError::Invalid(
            "the request file changed while it was checked".to_owned(),
        ));
    }
    check_file_meta(&facts(&opened), service_uid)?;

    let mut bytes = Vec::new();
    file.take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| UpdateError::Io(format!("cannot read {}: {e}", path.display())))?;
    UpdateRequest::from_bytes(&bytes)
}

/// Writes `request` to `<dir>/request.json` (mode 0640) through a temporary file and a rename,
/// creating `dir` (mode 0750) when needed. Used by the API service.
///
/// # Errors
///
/// [`UpdateError::Io`] when the directory or file cannot be written.
pub fn write_request_file(dir: &Path, request: &UpdateRequest) -> Result<PathBuf> {
    let bytes = serde_json::to_vec_pretty(request)
        .map_err(|e| UpdateError::Io(format!("cannot encode the request: {e}")))?;
    crate::status::ensure_dir(dir)?;
    let path = dir.join(REQUEST_FILE);
    crate::status::write_atomic(&path, &bytes, 0o640)?;
    Ok(path)
}

/// The uid of `user` from `/etc/passwd` text.
#[must_use]
pub fn uid_from_passwd(passwd: &str, user: &str) -> Option<u32> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        if name != user {
            return None;
        }
        let _password = fields.next()?;
        fields.next()?.trim().parse().ok()
    })
}

/// The uid of the system user `user` (`/etc/passwd`, then `id -u`).
///
/// # Errors
///
/// [`UpdateError::Invalid`] when the user does not exist.
pub fn user_uid(user: &str) -> Result<u32> {
    if let Some(uid) = fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|p| uid_from_passwd(&p, user))
    {
        return Ok(uid);
    }
    let out = std::process::Command::new("id")
        .args(["-u", "--", user])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| UpdateError::Io(format!("cannot run `id`: {e}")))?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .ok()
        .filter(|_| out.status.success())
        .ok_or_else(|| UpdateError::Invalid(format!("the user '{user}' does not exist")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn request(version: &str) -> UpdateRequest {
        UpdateRequest {
            format: REQUEST_FORMAT,
            id: "a1b2-c3".to_owned(),
            version: version.to_owned(),
            allow_prerelease: false,
            actor: "admin".to_owned(),
            requested_at_ms: NOW - 1000,
        }
    }

    #[test]
    fn versions_are_strict() {
        assert_eq!(parse_target("latest").ok(), Some(Target::Latest));
        assert_eq!(
            parse_target("v1.2.3").ok(),
            Some(Target::Tag("v1.2.3".to_owned()))
        );
        assert!(parse_target("v0.10.0").is_ok());
        for bad in [
            "",
            "Latest",
            "1.2.3",
            "v1.2",
            "v1.2.3.4",
            "v1.2.3-rc.1",
            "v1.2.3+build",
            "v01.2.3",
            "v1..3",
            " v1.2.3",
            "v1.2.3 ",
            "v1.2.3\n",
            "v1.2.3;rm -rf /",
            "$(id)",
            "v1.2.x",
            "v1234567890.0.0",
            "../v1.2.3",
        ] {
            assert!(parse_target(bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn request_fields_are_validated() {
        assert_eq!(
            request("v1.2.3").validate(NOW).ok(),
            Some(Target::Tag("v1.2.3".to_owned()))
        );
        assert_eq!(request("latest").validate(NOW).ok(), Some(Target::Latest));

        let mut r = request("v1.2.3");
        r.format = 2;
        assert!(r.validate(NOW).is_err());

        let mut r = request("v1.2.3");
        r.id = "x/../y".to_owned();
        assert!(r.validate(NOW).is_err());
        r.id = "a".repeat(65);
        assert!(r.validate(NOW).is_err());
        r.id = String::new();
        assert!(r.validate(NOW).is_err());

        let mut r = request("v1.2.3");
        r.actor = "evil\nline".to_owned();
        assert!(r.validate(NOW).is_err());
        r.actor = "x".repeat(65);
        assert!(r.validate(NOW).is_err());

        // Too old (left behind) or from the future.
        let mut r = request("v1.2.3");
        r.requested_at_ms = NOW - MAX_REQUEST_AGE_MS - 1;
        assert!(r.validate(NOW).is_err());
        r.requested_at_ms = NOW + MAX_REQUEST_SKEW_MS + 1;
        assert!(r.validate(NOW).is_err());

        let r = request("v1.2.3-beta");
        assert!(r.validate(NOW).is_err());
    }

    #[test]
    fn downgrades_and_prereleases() {
        let v = |s: &str| crate::parse_version(s).expect("version");
        assert!(check_release(&v("1.0.0"), &v("1.1.0"), "v1.1.0", false, false, false).is_ok());
        // Never older or the same, whatever the flags.
        for (a, b) in [(true, true), (false, false)] {
            let e = check_release(&v("1.0.0"), &v("0.9.0"), "v0.9.0", false, a, b)
                .expect_err("downgrade");
            assert!(e.contains("--rollback"), "{e}");
            assert!(check_release(&v("1.0.0"), &v("1.0.0"), "v1.0.0", false, a, b).is_err());
        }
        // A pre-release needs both the request and the setting.
        assert!(check_release(&v("1.0.0"), &v("1.1.0"), "v1.1.0", true, true, true).is_ok());
        assert!(check_release(&v("1.0.0"), &v("1.1.0"), "v1.1.0", true, true, false).is_err());
        assert!(check_release(&v("1.0.0"), &v("1.1.0"), "v1.1.0", true, false, true).is_err());
    }

    #[test]
    fn malformed_and_oversized_files_are_refused() {
        let ok = serde_json::to_vec(&request("v1.2.3")).expect("json");
        assert!(UpdateRequest::from_bytes(&ok).is_ok());
        assert!(UpdateRequest::from_bytes(b"").is_err());
        assert!(UpdateRequest::from_bytes(b"{").is_err());
        assert!(UpdateRequest::from_bytes(b"[]").is_err());
        // Unknown fields (a repository or URL smuggled in, or the removed downgrade flag) are
        // refused.
        for field in ["repo", "allow_downgrade"] {
            let mut v: serde_json::Value = serde_json::from_slice(&ok).expect("json");
            v[field] = serde_json::json!(true);
            assert!(UpdateRequest::from_bytes(&serde_json::to_vec(&v).expect("json")).is_err());
        }
        // A missing version.
        let mut v: serde_json::Value = serde_json::from_slice(&ok).expect("json");
        v.as_object_mut().expect("object").remove("version");
        assert!(UpdateRequest::from_bytes(&serde_json::to_vec(&v).expect("json")).is_err());
        // Oversized.
        let mut big = request("v1.2.3");
        big.actor = "x".repeat(5000);
        let bytes = serde_json::to_vec(&big).expect("json");
        assert!(UpdateRequest::from_bytes(&bytes).is_err());
    }

    #[test]
    fn owner_and_mode_rules() {
        let good = FileFacts {
            regular: true,
            uid: 990,
            mode: 0o100_640,
            nlink: 1,
            size: 200,
        };
        assert!(check_file_meta(&good, 990).is_ok());
        assert!(check_file_meta(&FileFacts { uid: 0, ..good }, 990).is_ok());
        assert!(
            check_file_meta(
                &FileFacts {
                    mode: 0o600,
                    ..good
                },
                990
            )
            .is_ok()
        );
        // Someone else's file.
        assert!(check_file_meta(&FileFacts { uid: 1000, ..good }, 990).is_err());
        // World- or group-writable.
        assert!(
            check_file_meta(
                &FileFacts {
                    mode: 0o646,
                    ..good
                },
                990
            )
            .is_err()
        );
        assert!(
            check_file_meta(
                &FileFacts {
                    mode: 0o660,
                    ..good
                },
                990
            )
            .is_err()
        );
        assert!(
            check_file_meta(
                &FileFacts {
                    mode: 0o666,
                    ..good
                },
                990
            )
            .is_err()
        );
        // Symlink or other non-regular file.
        assert!(
            check_file_meta(
                &FileFacts {
                    regular: false,
                    ..good
                },
                990
            )
            .is_err()
        );
        // Hard link to something else.
        assert!(check_file_meta(&FileFacts { nlink: 2, ..good }, 990).is_err());
        // Oversized.
        assert!(
            check_file_meta(
                &FileFacts {
                    size: MAX_REQUEST_BYTES + 1,
                    ..good
                },
                990
            )
            .is_err()
        );

        assert!(check_dir_meta(true, 990, 0o750, 990).is_ok());
        assert!(check_dir_meta(true, 0, 0o755, 990).is_ok());
        assert!(check_dir_meta(true, 1000, 0o750, 990).is_err());
        assert!(check_dir_meta(true, 990, 0o777, 990).is_err());
        assert!(check_dir_meta(false, 990, 0o750, 990).is_err());
    }

    #[test]
    fn passwd_lookup() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\ngammity:x:990:990::/var/lib/gammity:/usr/sbin/nologin\ngammity2:x:991:991::/:/bin/false\n";
        assert_eq!(uid_from_passwd(passwd, "gammity"), Some(990));
        assert_eq!(uid_from_passwd(passwd, "root"), Some(0));
        assert_eq!(uid_from_passwd(passwd, "gamm"), None);
        assert_eq!(uid_from_passwd("broken", "broken"), None);
    }

    #[cfg(unix)]
    #[test]
    fn reads_files_with_checks() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir =
            std::env::temp_dir().join(format!("gammity-request-{}-{}", std::process::id(), NOW));
        let _ = fs::remove_dir_all(&dir);
        let path = write_request_file(&dir, &request("v1.2.3")).expect("write");
        let me = fs::metadata(&dir).expect("meta").uid();
        assert_eq!(
            fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o640
        );
        let read = read_request_file(&path, me).expect("read");
        assert_eq!(read.version, "v1.2.3");

        // Wrong owner (as seen by the rules: another service uid).
        assert!(read_request_file(&path, me.wrapping_add(1)).is_err() || me == 0);

        // World-writable file.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).expect("chmod");
        assert!(matches!(
            read_request_file(&path, me),
            Err(UpdateError::Invalid(_))
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");

        // A symlink in place of the file.
        let target = dir.join("elsewhere.json");
        fs::rename(&path, &target).expect("rename");
        std::os::unix::fs::symlink(&target, &path).expect("symlink");
        assert!(matches!(
            read_request_file(&path, me),
            Err(UpdateError::Invalid(_))
        ));
        fs::remove_file(&path).expect("rm");

        // No file.
        assert!(matches!(
            read_request_file(&path, me),
            Err(UpdateError::NotFound(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
