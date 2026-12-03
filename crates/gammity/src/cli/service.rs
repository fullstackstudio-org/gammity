//! `gammity service install | uninstall | status`: turn the running binary into a systemd
//! service (Linux only).
//!
//! The decisions (unit text, what to do with an existing unit, user-creation commands, the
//! dashboard URL, parsing of `systemctl` output) are pure functions with unit tests. The code
//! that touches the machine only runs from `install`, `uninstall` and `status`, and is never
//! exercised by the tests.

use std::{
    fs::{self, OpenOptions},
    io::{BufRead, ErrorKind, IsTerminal, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};

use super::{hash_password, init, print_issues};

/// The unit that is installed (`packaging/gammity.service`).
const UNIT_TEMPLATE: &str = include_str!("../../../../packaging/gammity.service");

/// The update helper (AD-73): the root oneshot service and the path unit that starts it.
const HELPER_SERVICE_TEMPLATE: &str = include_str!("../../../../packaging/gammity-update.service");
const HELPER_PATH_TEMPLATE: &str = include_str!("../../../../packaging/gammity-update.path");
const HELPER_SERVICE_PATH: &str = "/etc/systemd/system/gammity-update.service";
const HELPER_PATH_PATH: &str = "/etc/systemd/system/gammity-update.path";
const HELPER_PATH_UNIT: &str = "gammity-update.path";
const HELPER_SERVICE_UNIT: &str = "gammity-update.service";

pub const DEFAULT_BIN: &str = "/usr/local/bin/gammity";
pub const DEFAULT_CONFIG: &str = "/etc/gammity/gammity.json";
pub const DEFAULT_USER: &str = "gammity";
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8000";

const UNIT_NAME: &str = "gammity";
const UNIT_PATH: &str = "/etc/systemd/system/gammity.service";
const SYSCTL_PATH: &str = "/etc/sysctl.d/90-gammity.conf";
const STATE_DIR: &str = "/var/lib/gammity";
const LOG_DIR: &str = "/var/log/gammity";
const SYSCTL_CONTENT: &str = "net.core.rmem_max = 16777216\nnet.core.wmem_max = 16777216\n";

/// How long to wait for the unit to become active after the (re)start.
const ACTIVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Options of `gammity service install`.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct InstallOptions {
    pub config: PathBuf,
    pub listen: SocketAddr,
    pub bin: PathBuf,
    pub user: String,
    pub no_start: bool,
    pub no_sysctl: bool,
    pub force: bool,
    pub yes: bool,
    /// Do not install the update helper units (and remove them when present).
    pub no_api_update: bool,
}

/// Options of `gammity service uninstall`.
#[derive(Debug, Clone, Copy)]
pub struct UninstallOptions {
    pub purge: bool,
    pub yes: bool,
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// The values substituted into the unit template.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnitParams {
    bin: PathBuf,
    config: PathBuf,
    user: String,
}

/// The unit text for `params`: `ExecStart`, `User`, `Group` and `ReadWritePaths` (the
/// directory of the config file) are set, every other line stays as packaged.
fn render_unit(template: &str, params: &UnitParams) -> String {
    let config_dir = params
        .config
        .parent()
        .map_or_else(|| "/etc/gammity".to_owned(), |p| p.display().to_string());
    let mut out = String::with_capacity(template.len());
    for line in template.lines() {
        if line.starts_with("ExecStart=") {
            out.push_str(&format!(
                "ExecStart={} run -c {}",
                params.bin.display(),
                params.config.display()
            ));
        } else if line.starts_with("User=") {
            out.push_str(&format!("User={}", params.user));
        } else if line.starts_with("Group=") {
            out.push_str(&format!("Group={}", params.user));
        } else if line.starts_with("ReadWritePaths=") {
            out.push_str(&format!("ReadWritePaths={config_dir}"));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// The groups the service user is added to when they exist on the host (`/dev/video*`,
/// `/dev/snd/*`, `/dev/dri/renderD*`).
const WANTED_GROUPS: [&str; 3] = ["video", "audio", "render"];

/// Sets `SupplementaryGroups=` to the wanted groups that are in `existing`. Returns the unit and the
/// groups left out. systemd refuses to start a unit with a group that does not exist, so a
/// missing one must not be written. No group at all removes the line.
fn with_groups(unit: &str, existing: &[String]) -> (String, Vec<&'static str>) {
    let have: Vec<&str> = WANTED_GROUPS
        .iter()
        .copied()
        .filter(|g| existing.iter().any(|e| e == g))
        .collect();
    let left_out: Vec<&'static str> = WANTED_GROUPS
        .iter()
        .copied()
        .filter(|g| !have.contains(g))
        .collect();
    let mut out = String::with_capacity(unit.len());
    for line in unit.lines() {
        if line.starts_with("SupplementaryGroups=") {
            if !have.is_empty() {
                out.push_str(&format!("SupplementaryGroups={}\n", have.join(" ")));
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    (out, left_out)
}

/// The group names of this host: `/etc/group` and, for directory services, `getent group`.
fn host_groups() -> Vec<String> {
    let mut names: Vec<String> = fs::read_to_string("/etc/group")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split(':').next().map(str::to_owned))
        .collect();
    if let Ok(out) = std::process::Command::new("getent").arg("group").output() {
        names.extend(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.split(':').next().map(str::to_owned)),
        );
    }
    names
}

/// The helper service unit for `params`: its `ExecStart` names the binary, the service user
/// (who may own the request file) and the config file (for the health check).
fn render_helper_service(template: &str, params: &UnitParams) -> String {
    let mut out = String::with_capacity(template.len());
    for line in template.lines() {
        if line.starts_with("ExecStart=") {
            out.push_str(&format!(
                "ExecStart={} update --from-request {STATE_DIR}/update/request.json --request-user {} -c {}",
                params.bin.display(),
                params.user,
                params.config.display()
            ));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// What to do with the unit file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnitAction {
    /// There is no unit yet.
    Write,
    /// The installed unit is what we would write.
    AlreadyCurrent,
    /// A different unit exists and `--force` is absent: keep it.
    KeepDifferent,
    /// A different unit exists and `--force` is given: back it up, then replace it.
    ReplaceWithBackup,
}

fn decide_unit(existing: Option<&str>, rendered: &str, force: bool) -> UnitAction {
    match existing {
        None => UnitAction::Write,
        Some(e) if e == rendered => UnitAction::AlreadyCurrent,
        Some(_) if force => UnitAction::ReplaceWithBackup,
        Some(_) => UnitAction::KeepDifferent,
    }
}

/// What an installed unit says about the installation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnitInfo {
    bin: PathBuf,
    config: PathBuf,
    user: String,
}

/// Reads binary, config path and user back from an installed unit; anything that is missing
/// falls back to the defaults.
fn parse_unit(text: &str) -> UnitInfo {
    let mut info = UnitInfo {
        bin: PathBuf::from(DEFAULT_BIN),
        config: PathBuf::from(DEFAULT_CONFIG),
        user: DEFAULT_USER.to_owned(),
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("ExecStart=") {
            let words: Vec<&str> = rest.split_whitespace().collect();
            if let Some(bin) = words.first() {
                info.bin = PathBuf::from(bin);
            }
            if let Some(pos) = words.iter().position(|w| *w == "-c" || *w == "--config")
                && let Some(cfg) = words.get(pos + 1)
            {
                info.config = PathBuf::from(cfg);
            }
        } else if let Some(user) = line.strip_prefix("User=")
            && !user.trim().is_empty()
        {
            info.user = user.trim().to_owned();
        }
    }
    info
}

/// The user name ends up in the unit and in command lines: only the portable subset.
fn validate_user(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
    let rest_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !first_ok || !rest_ok || name.len() > 32 {
        bail!(
            "invalid user name `{name}`: use lowercase letters, digits, `_` and `-`, starting with a letter or `_` (at most 32 characters)"
        );
    }
    Ok(())
}

/// Paths end up in the unit file, where `%`, `$`, quotes and whitespace mean something.
fn validate_path(label: &str, path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    if !path.is_absolute() {
        bail!("{label} must be an absolute path, got `{text}`");
    }
    if !text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+@:,=".contains(c))
    {
        bail!(
            "{label} `{text}` contains characters that are not allowed (use letters, digits and `/._-+@:,=`)"
        );
    }
    Ok(())
}

/// The URL to print for the dashboard. A wildcard listen address becomes the host's address
/// when known.
fn dashboard_url(listen: SocketAddr, host_ip: Option<Ipv4Addr>) -> String {
    let host = match listen.ip() {
        ip if ip.is_unspecified() => {
            host_ip.map_or_else(|| "<server-ip>".to_owned(), |ip| ip.to_string())
        }
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    format!("http://{host}:{}/", listen.port())
}

/// Which tool creates the system user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserTool {
    /// shadow-utils / Debian `useradd`.
    Useradd,
    /// BusyBox (Alpine) `addgroup` + `adduser`.
    Busybox,
}

/// The commands (program followed by arguments) that create the user.
fn user_create_commands(tool: UserTool, user: &str) -> Vec<Vec<String>> {
    let v = |parts: &[&str]| parts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    match tool {
        UserTool::Useradd => vec![v(&[
            "useradd",
            "--system",
            "--user-group",
            "--home-dir",
            STATE_DIR,
            "--shell",
            "/usr/sbin/nologin",
            user,
        ])],
        UserTool::Busybox => vec![
            v(&["addgroup", "-S", user]),
            v(&[
                "adduser",
                "-S",
                "-D",
                "-H",
                "-h",
                STATE_DIR,
                "-s",
                "/sbin/nologin",
                "-G",
                user,
                user,
            ]),
        ],
    }
}

/// The home directory (field 6) of a `getent passwd` line.
fn passwd_home(line: &str) -> Option<&str> {
    line.trim().split(':').nth(5)
}

/// The command line of `ExecStart` as `systemctl show --property=ExecStart --value` prints it
/// (`{ path=... ; argv[]=/usr/local/bin/gammity run -c ... ; ignore_errors=no ; ... }`).
fn exec_start_line(show: &str) -> Option<String> {
    let start = show.find("argv[]=")? + "argv[]=".len();
    let rest = &show[start..];
    let end = rest.find(" ;").unwrap_or(rest.len());
    let line = rest[..end].trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// Whether `--purge` may remove this directory: never a top-level directory such as `/etc`
/// or `/`, only something below one (`/etc/gammity`).
fn safe_to_purge(dir: &Path) -> bool {
    dir.is_absolute()
        && dir
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count()
            >= 2
}

fn parse_uid(text: &str) -> Option<u32> {
    text.trim().parse().ok()
}

// ---------------------------------------------------------------------------------------------
// System access
// ---------------------------------------------------------------------------------------------

fn ensure_linux() -> Result<()> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        bail!(
            "unsupported platform: `gammity service` manages a systemd service and only works on Linux"
        )
    }
}

/// `id -u` (no unsafe `geteuid` call: the workspace denies unsafe code).
fn ensure_root() -> Result<()> {
    let out = Command::new("id")
        .arg("-u")
        .stdin(Stdio::null())
        .output()
        .context("cannot run `id -u` to check for root")?;
    if parse_uid(&String::from_utf8_lossy(&out.stdout)) == Some(0) {
        Ok(())
    } else {
        bail!("this command must run as root (try `sudo gammity service ...`)")
    }
}

/// Looks `name` up in `PATH` plus the sbin directories (not always in a `sudo` PATH).
fn find_command(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for extra in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
        dirs.push(PathBuf::from(extra));
    }
    dirs.into_iter()
        .map(|d| d.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// Runs a command and fails with its stderr when it exits non-zero.
fn run_cmd(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run `{program}`"))?;
    if out.status.success() {
        Ok(())
    } else {
        bail!(
            "`{program} {}` failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

/// Stdout of a command, trimmed, whatever its exit status; `None` when it cannot be run.
fn capture(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn has_systemd() -> bool {
    Path::new("/run/systemd/system").is_dir() && find_command("systemctl").is_some()
}

fn systemctl(args: &[&str]) -> Result<()> {
    run_cmd("systemctl", args)
}

fn user_exists(user: &str) -> bool {
    Command::new("id")
        .args(["-u", user])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn user_ids(user: &str) -> Result<(u32, u32)> {
    let uid = capture("id", &["-u", user]).and_then(|s| parse_uid(&s));
    let gid = capture("id", &["-g", user]).and_then(|s| parse_uid(&s));
    uid.zip(gid)
        .ok_or_else(|| anyhow!("cannot look up user `{user}`"))
}

fn create_user(user: &str) -> Result<()> {
    let tool = if find_command("useradd").is_some() {
        UserTool::Useradd
    } else if find_command("adduser").is_some() {
        UserTool::Busybox
    } else {
        bail!("neither `useradd` nor `adduser` is available; create the user `{user}` yourself");
    };
    for (i, cmd) in user_create_commands(tool, user).iter().enumerate() {
        let program =
            find_command(&cmd[0]).map_or_else(|| cmd[0].clone(), |p| p.display().to_string());
        let args: Vec<&str> = cmd[1..].iter().map(String::as_str).collect();
        let result = run_cmd(&program, &args);
        // BusyBox: a group that already exists is fine.
        if i == 0 && tool == UserTool::Busybox {
            continue;
        }
        result?;
    }
    Ok(())
}

/// The address of this host on its default route (a connected UDP socket sends nothing).
fn host_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn confirm(question: &str) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("standard input is not a terminal; pass --yes to continue without asking");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    stdin.lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}

fn step(n: usize, total: usize, message: &str) {
    println!("[{n}/{total}] {message}");
}

fn warn(message: &str) {
    eprintln!("warning: {message}");
}

/// Copies `src` over `dst` atomically (temp file in the same directory, then rename).
#[derive(Debug, PartialEq, Eq)]
enum BinOutcome {
    SameFile,
    Identical,
    Installed,
}

fn install_binary(src: &Path, dst: &Path) -> Result<BinOutcome> {
    if let Ok(dst_meta) = fs::metadata(dst) {
        let src_meta = fs::metadata(src)?;
        if dst_meta.dev() == src_meta.dev() && dst_meta.ino() == src_meta.ino() {
            return Ok(BinOutcome::SameFile);
        }
        if dst_meta.len() == src_meta.len() && fs::read(src)? == fs::read(dst)? {
            return Ok(BinOutcome::Identical);
        }
    }
    let dir = dst
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", dst.display()))?;
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let name = dst
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", dst.display()))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".install-{}", std::process::id()));
    let tmp = dir.join(tmp_name);
    let _ = fs::remove_file(&tmp);

    let result = (|| -> Result<()> {
        fs::copy(src, &tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        fs::File::open(&tmp)?.sync_all()?;
        fs::rename(&tmp, dst).with_context(|| format!("cannot replace {}", dst.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    Ok(BinOutcome::Installed)
}

/// Creates `dir` (owner `uid:gid`, mode 0750) when it does not exist. An existing directory is
/// never touched. Returns whether it was created.
fn ensure_config_dir(dir: &Path, uid: u32, gid: u32) -> Result<bool> {
    if dir.is_dir() {
        return Ok(false);
    }
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    fs::create_dir(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o750))?;
    std::os::unix::fs::chown(dir, Some(uid), Some(gid))
        .with_context(|| format!("cannot change the owner of {}", dir.display()))?;
    Ok(true)
}

/// Writes a new starter config (mode 0600, owned by `uid:gid`). Returns the admin password.
fn write_starter_config(path: &Path, listen: SocketAddr, uid: u32, gid: u32) -> Result<String> {
    let password = init::generate_password()?;
    let config = init::starter_config(hash_password::hash(&password)?, listen)?;
    let issues = gammity_config::validate(&config);
    if gammity_config::has_errors(&issues) {
        bail!("internal error: the starter configuration is invalid: {issues:?}");
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => anyhow!("{} already exists", path.display()),
            _ => anyhow!(e).context(format!("cannot create {}", path.display())),
        })?;
    file.write_all(config.to_canonical_json().as_bytes())
        .with_context(|| format!("cannot write to {}", path.display()))?;
    file.sync_all()?;
    std::os::unix::fs::chown(path, Some(uid), Some(gid))
        .with_context(|| format!("cannot change the owner of {}", path.display()))?;
    Ok(password)
}

/// Waits until the unit is active and stays so for a second.
fn wait_active() -> bool {
    let deadline = Instant::now() + ACTIVE_TIMEOUT;
    loop {
        match capture("systemctl", &["is-active", UNIT_NAME]).as_deref() {
            Some("active") => {
                thread::sleep(Duration::from_secs(1));
                return capture("systemctl", &["is-active", UNIT_NAME]).as_deref()
                    == Some("active");
            }
            Some("failed" | "inactive") => return false,
            _ => {}
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

// ---------------------------------------------------------------------------------------------
// Subcommands
// ---------------------------------------------------------------------------------------------

/// `gammity service install`.
#[allow(clippy::too_many_lines)]
pub fn install(opts: &InstallOptions) -> Result<()> {
    ensure_linux()?;
    validate_user(&opts.user)?;
    validate_path("--bin", &opts.bin)?;
    validate_path("--config", &opts.config)?;
    ensure_root()?;

    let config_dir = opts
        .config
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("--config must name a file inside a directory"))?
        .to_owned();
    let exe = std::env::current_exe()
        .context("cannot find the running executable")?
        .canonicalize()
        .context("cannot resolve the running executable")?;
    let total = 8;

    println!("Installing gammity as a systemd service:");
    println!("  binary:  {}", opts.bin.display());
    println!("  config:  {}", opts.config.display());
    println!("  user:    {}", opts.user);
    if !opts.yes && !confirm("Continue?")? {
        bail!("cancelled");
    }

    // 1. Binary.
    match install_binary(&exe, &opts.bin)? {
        BinOutcome::SameFile => step(
            1,
            total,
            &format!("binary: already at {}", opts.bin.display()),
        ),
        BinOutcome::Identical => step(
            1,
            total,
            &format!(
                "binary: already installed ({} is identical)",
                opts.bin.display()
            ),
        ),
        BinOutcome::Installed => step(
            1,
            total,
            &format!("binary: installed {}", opts.bin.display()),
        ),
    }

    // 2. User.
    if user_exists(&opts.user) {
        step(2, total, &format!("user: {} already exists", opts.user));
    } else {
        create_user(&opts.user)?;
        step(2, total, &format!("user: created {}", opts.user));
    }
    let (uid, gid) = user_ids(&opts.user)?;

    // 3. Config directory.
    if ensure_config_dir(&config_dir, uid, gid)? {
        step(
            3,
            total,
            &format!("config dir: created {}", config_dir.display()),
        );
    } else {
        step(
            3,
            total,
            &format!("config dir: {} already exists", config_dir.display()),
        );
    }

    // 4. Config file.
    let mut config_ok = true;
    let new_config = !opts.config.exists();
    if !new_config {
        match gammity_config::load_file(&opts.config) {
            Ok(loaded) => {
                print_issues(&loaded.warnings);
                step(
                    4,
                    total,
                    &format!(
                        "config: {} already exists, left untouched (valid)",
                        opts.config.display()
                    ),
                );
            }
            Err(err) => {
                config_ok = false;
                super::print_config_error(&err);
                step(
                    4,
                    total,
                    &format!(
                        "config: {} already exists, left untouched (INVALID)",
                        opts.config.display()
                    ),
                );
            }
        }
    } else {
        let password = write_starter_config(&opts.config, opts.listen, uid, gid)?;
        step(
            4,
            total,
            &format!("config: wrote {}", opts.config.display()),
        );
        println!();
        println!("    Dashboard login");
        println!("    User:     admin");
        println!("    Password: {password}");
        println!("    This password is shown only once; save it now.");
        println!();
    }

    if !has_systemd() {
        bail!(
            "systemd was not found (no systemctl or /run/systemd/system); the binary, user and config are in place, but the service was not installed. Start gammity yourself with `{} run -c {}`",
            opts.bin.display(),
            opts.config.display()
        );
    }

    // 5. Unit file.
    let params = UnitParams {
        bin: opts.bin.clone(),
        config: opts.config.clone(),
        user: opts.user.clone(),
    };
    let (rendered, left_out) = with_groups(&render_unit(UNIT_TEMPLATE, &params), &host_groups());
    if !left_out.is_empty() {
        println!(
            "      groups not on this host, left out of SupplementaryGroups: {}",
            left_out.join(", ")
        );
    }
    let unit_path = Path::new(UNIT_PATH);
    let existing = fs::read_to_string(unit_path).ok();
    match decide_unit(existing.as_deref(), &rendered, opts.force) {
        UnitAction::AlreadyCurrent => {
            step(5, total, &format!("unit: {UNIT_PATH} already up to date"))
        }
        UnitAction::KeepDifferent => step(
            5,
            total,
            &format!("unit: kept the different {UNIT_PATH} (use --force to replace it)"),
        ),
        action @ (UnitAction::Write | UnitAction::ReplaceWithBackup) => {
            if action == UnitAction::ReplaceWithBackup {
                let backup = format!("{UNIT_PATH}.bak");
                fs::copy(unit_path, &backup).with_context(|| format!("cannot write {backup}"))?;
                step(5, total, &format!("unit: previous unit saved as {backup}"));
            }
            fs::write(unit_path, &rendered).with_context(|| format!("cannot write {UNIT_PATH}"))?;
            fs::set_permissions(unit_path, fs::Permissions::from_mode(0o644))?;
            step(5, total, &format!("unit: wrote {UNIT_PATH}"));
        }
    }

    // 6. Socket buffer limits.
    if opts.no_sysctl {
        step(6, total, "sysctl: skipped (--no-sysctl)");
    } else {
        let sysctl_path = Path::new(SYSCTL_PATH);
        if sysctl_path.exists() {
            step(6, total, &format!("sysctl: {SYSCTL_PATH} already exists"));
        } else {
            fs::write(sysctl_path, SYSCTL_CONTENT)
                .with_context(|| format!("cannot write {SYSCTL_PATH}"))?;
            let program = find_command("sysctl")
                .map_or_else(|| "sysctl".to_owned(), |p| p.display().to_string());
            match run_cmd(&program, &["-p", SYSCTL_PATH]) {
                Ok(()) => step(
                    6,
                    total,
                    &format!("sysctl: wrote and applied {SYSCTL_PATH}"),
                ),
                Err(e) => {
                    step(6, total, &format!("sysctl: wrote {SYSCTL_PATH}"));
                    warn(&format!(
                        "could not apply it now (it applies at the next boot): {e:#}"
                    ));
                }
            }
        }
    }

    // 7. The update helper (updates from the API and the dashboard).
    install_helper(opts, &params, 7, total)?;

    // 8. systemd.
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT_NAME])?;
    if !opts.no_api_update && Path::new(HELPER_PATH_PATH).exists() {
        systemctl(&["enable", "--now", HELPER_PATH_UNIT])?;
    }
    if opts.no_start {
        step(8, total, "systemd: enabled, not started (--no-start)");
        return Ok(());
    }
    if !config_ok {
        step(
            8,
            total,
            "systemd: enabled, not started because the config is invalid",
        );
        bail!(
            "fix {} (see `gammity check`), then run `systemctl restart {UNIT_NAME}`",
            opts.config.display()
        );
    }
    systemctl(&["restart", UNIT_NAME])?;
    if wait_active() {
        step(8, total, "systemd: enabled and running");
    } else {
        step(8, total, "systemd: enabled, but the service is not running");
        bail!("{UNIT_NAME} did not stay active; see `journalctl -u {UNIT_NAME} -n 50`");
    }

    println!();
    if new_config {
        println!("Dashboard: {}", dashboard_url(opts.listen, host_ipv4()));
    } else {
        println!(
            "Dashboard: on the `ui` listener in {}",
            opts.config.display()
        );
    }
    println!("Logs:      journalctl -u {UNIT_NAME} -f");
    Ok(())
}

/// Writes (or keeps, or with `--no-api-update` removes) the two update helper units, with the
/// same rules as the main unit: an identical unit is left alone, a different one is kept
/// unless `--force` (then saved as `.bak` and replaced).
fn install_helper(
    opts: &InstallOptions,
    params: &UnitParams,
    n: usize,
    total: usize,
) -> Result<()> {
    if opts.no_api_update {
        let removed = remove_helper_units();
        step(
            n,
            total,
            if removed {
                "update helper: removed (--no-api-update)"
            } else {
                "update helper: skipped (--no-api-update)"
            },
        );
        return Ok(());
    }
    let units = [
        (
            HELPER_SERVICE_PATH,
            render_helper_service(HELPER_SERVICE_TEMPLATE, params),
        ),
        (HELPER_PATH_PATH, HELPER_PATH_TEMPLATE.to_owned()),
    ];
    let mut written = Vec::new();
    let mut kept = Vec::new();
    for (path, rendered) in &units {
        let unit_path = Path::new(path);
        let existing = fs::read_to_string(unit_path).ok();
        match decide_unit(existing.as_deref(), rendered, opts.force) {
            UnitAction::AlreadyCurrent => {}
            UnitAction::KeepDifferent => kept.push(*path),
            action @ (UnitAction::Write | UnitAction::ReplaceWithBackup) => {
                if action == UnitAction::ReplaceWithBackup {
                    let backup = format!("{path}.bak");
                    fs::copy(unit_path, &backup)
                        .with_context(|| format!("cannot write {backup}"))?;
                }
                fs::write(unit_path, rendered).with_context(|| format!("cannot write {path}"))?;
                fs::set_permissions(unit_path, fs::Permissions::from_mode(0o644))?;
                written.push(*path);
            }
        }
    }
    let message = match (written.is_empty(), kept.is_empty()) {
        (true, true) => "update helper: units already up to date".to_owned(),
        (false, true) => format!("update helper: wrote {}", written.join(", ")),
        (true, false) => format!(
            "update helper: kept the different {} (use --force to replace)",
            kept.join(", ")
        ),
        (false, false) => format!(
            "update helper: wrote {}; kept the different {} (use --force to replace)",
            written.join(", "),
            kept.join(", ")
        ),
    };
    step(n, total, &message);
    Ok(())
}

/// Stops, disables and removes the update helper units; whether there was anything to remove.
fn remove_helper_units() -> bool {
    let present = Path::new(HELPER_PATH_PATH).exists() || Path::new(HELPER_SERVICE_PATH).exists();
    if !present {
        return false;
    }
    if has_systemd() {
        for unit in [HELPER_PATH_UNIT, HELPER_SERVICE_UNIT] {
            let _ = systemctl(&["stop", unit]);
        }
        let _ = systemctl(&["disable", HELPER_PATH_UNIT]);
    }
    // Its request and status go too, so the API no longer offers updates from the dashboard.
    let update_dir = Path::new(STATE_DIR).join("update");
    let leftovers = [
        update_dir.join("request.json"),
        update_dir.join("status.json"),
    ];
    for path in leftovers
        .iter()
        .map(|p| p.as_path())
        .chain([Path::new(HELPER_PATH_PATH), Path::new(HELPER_SERVICE_PATH)])
    {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => warn(&format!("cannot remove {}: {e}", path.display())),
        }
    }
    if has_systemd() {
        let _ = systemctl(&["daemon-reload"]);
    }
    true
}

/// `gammity service uninstall`.
pub fn uninstall(opts: UninstallOptions) -> Result<()> {
    ensure_linux()?;
    ensure_root()?;

    let unit_path = Path::new(UNIT_PATH);
    let installed = fs::read_to_string(unit_path).ok();
    let info = installed.as_deref().map_or_else(
        || UnitInfo {
            bin: PathBuf::from(DEFAULT_BIN),
            config: PathBuf::from(DEFAULT_CONFIG),
            user: DEFAULT_USER.to_owned(),
        },
        parse_unit,
    );
    let config_dir = info.config.parent().map(Path::to_path_buf);

    if opts.purge {
        println!("This removes the service and ALL its data:");
        println!(
            "  {}",
            config_dir.as_ref().map_or_else(
                || info.config.display().to_string(),
                |d| d.display().to_string()
            )
        );
        println!("  {STATE_DIR}");
        println!("  {LOG_DIR}");
        println!("  {SYSCTL_PATH}");
        println!("  {}", info.bin.display());
        println!("  the user {}", info.user);
        if !opts.yes && !confirm("Remove all of it?")? {
            bail!("cancelled");
        }
    }

    // The update helper first: it must not start an update of a service that goes away.
    if remove_helper_units() {
        println!(
            "update helper: stopped, disabled and removed {HELPER_PATH_PATH} and {HELPER_SERVICE_PATH}"
        );
    }

    // The unit.
    if installed.is_some() {
        if has_systemd() {
            if let Err(e) = systemctl(&["stop", UNIT_NAME]) {
                warn(&format!("{e:#}"));
            }
            if let Err(e) = systemctl(&["disable", UNIT_NAME]) {
                warn(&format!("{e:#}"));
            }
        }
        fs::remove_file(unit_path).with_context(|| format!("cannot remove {UNIT_PATH}"))?;
        if has_systemd() {
            systemctl(&["daemon-reload"])?;
        }
        println!("service: stopped, disabled and removed {UNIT_PATH}");
    } else {
        println!("service: {UNIT_PATH} not found, nothing to stop");
    }

    if !opts.purge {
        println!("Config, data and the binary were kept; use --purge to remove them.");
        return Ok(());
    }

    // Purge.
    if let Some(dir) = &config_dir {
        remove_dir(dir, "config dir");
    }
    remove_dir(Path::new(STATE_DIR), "state dir");
    remove_dir(Path::new(LOG_DIR), "log dir");
    remove_file(Path::new(SYSCTL_PATH), "sysctl");
    remove_file(&info.bin, "binary");
    remove_user(&info.user);
    Ok(())
}

fn remove_dir(dir: &Path, label: &str) {
    if !safe_to_purge(dir) {
        warn(&format!("{label}: refusing to remove {}", dir.display()));
        return;
    }
    match fs::remove_dir_all(dir) {
        Ok(()) => println!("{label}: removed {}", dir.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            println!("{label}: {} already gone", dir.display())
        }
        Err(e) => warn(&format!("{label}: cannot remove {}: {e}", dir.display())),
    }
}

fn remove_file(path: &Path, label: &str) {
    match fs::remove_file(path) {
        Ok(()) => println!("{label}: removed {}", path.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            println!("{label}: {} already gone", path.display())
        }
        Err(e) => warn(&format!("{label}: cannot remove {}: {e}", path.display())),
    }
}

/// Removes the service user, but only a user whose home is the gammity state directory.
fn remove_user(user: &str) {
    if !user_exists(user) {
        println!("user: {user} already gone");
        return;
    }
    let home_matches = capture("getent", &["passwd", user])
        .as_deref()
        .and_then(passwd_home)
        .is_some_and(|h| h == STATE_DIR);
    if !home_matches {
        warn(&format!(
            "user: {user} does not have {STATE_DIR} as its home; not removing it"
        ));
        return;
    }
    let tool = find_command("userdel")
        .map(|p| (p, vec![user.to_owned()]))
        .or_else(|| find_command("deluser").map(|p| (p, vec![user.to_owned()])));
    match tool {
        Some((program, args)) => {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match run_cmd(&program.display().to_string(), &args) {
                Ok(()) => println!("user: removed {user}"),
                Err(e) => warn(&format!("user: {e:#}")),
            }
        }
        None => warn(&format!(
            "user: neither `userdel` nor `deluser` found; remove {user} yourself"
        )),
    }
}

/// `gammity service status`: exit code 0 when active, 3 when not (like `systemctl`).
pub fn status() -> ExitCode {
    if let Err(e) = ensure_linux() {
        eprintln!("error: {e:#}");
        return ExitCode::FAILURE;
    }
    if !has_systemd() {
        eprintln!("error: systemd was not found");
        return ExitCode::from(3);
    }
    let enabled = capture("systemctl", &["is-enabled", UNIT_NAME]).filter(|s| !s.is_empty());
    let active = capture("systemctl", &["is-active", UNIT_NAME]).filter(|s| !s.is_empty());
    let exec = capture(
        "systemctl",
        &["show", "--property=ExecStart", "--value", UNIT_NAME],
    )
    .as_deref()
    .and_then(exec_start_line);
    println!("enabled:   {}", enabled.as_deref().unwrap_or("not-found"));
    println!("active:    {}", active.as_deref().unwrap_or("unknown"));
    println!("ExecStart: {}", exec.as_deref().unwrap_or("-"));
    if active.as_deref() == Some("active") {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> UnitParams {
        UnitParams {
            bin: PathBuf::from(DEFAULT_BIN),
            config: PathBuf::from(DEFAULT_CONFIG),
            user: DEFAULT_USER.to_owned(),
        }
    }

    #[test]
    fn defaults_render_the_packaged_unit_unchanged() {
        assert_eq!(render_unit(UNIT_TEMPLATE, &defaults()), UNIT_TEMPLATE);
    }

    #[test]
    fn only_the_groups_of_the_host_are_written() {
        let groups = |names: &[&str]| names.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let unit = render_unit(UNIT_TEMPLATE, &defaults());
        let (all, left) = with_groups(&unit, &groups(&["root", "video", "audio", "render"]));
        assert!(all.contains("\nSupplementaryGroups=video audio render\n"));
        assert!(left.is_empty());
        let (some, left) = with_groups(&unit, &groups(&["video", "audio"]));
        assert!(some.contains("\nSupplementaryGroups=video audio\n"));
        assert_eq!(left, ["render"]);
        let (none, left) = with_groups(&unit, &groups(&["root"]));
        assert!(!none.contains("\nSupplementaryGroups="));
        assert_eq!(left, ["video", "audio", "render"]);
        // Nothing else changes.
        assert_eq!(some.lines().count(), unit.lines().count());
        assert_eq!(none.lines().count(), unit.lines().count() - 1);
    }

    #[test]
    fn substitutes_binary_config_and_user() {
        let params = UnitParams {
            bin: PathBuf::from("/opt/gammity/bin/gammity"),
            config: PathBuf::from("/srv/gammity/main.json"),
            user: "tv".to_owned(),
        };
        let unit = render_unit(UNIT_TEMPLATE, &params);
        assert!(
            unit.contains("\nExecStart=/opt/gammity/bin/gammity run -c /srv/gammity/main.json\n")
        );
        assert!(unit.contains("\nUser=tv\n"));
        assert!(unit.contains("\nGroup=tv\n"));
        assert!(unit.contains("\nReadWritePaths=/srv/gammity\n"));
        // Everything else is untouched.
        assert!(unit.contains("\nSupplementaryGroups=video\n"));
        assert!(unit.contains("\nDeviceAllow=char-video4linux rw\n"));
        assert!(unit.contains("\nDeviceAllow=char-alsa rw\n"));
        assert!(unit.contains("\nDeviceAllow=char-drm rw\n"));
        assert!(unit.contains("\nDeviceAllow=char-nvidia-frontend rw\n"));
        assert!(unit.contains("\nStateDirectory=gammity\n"));
        // The log file is on by default under /var/log/gammity: systemd creates the directory.
        assert!(unit.contains("\nLogsDirectory=gammity\n"));
        assert_eq!(unit.lines().count(), UNIT_TEMPLATE.lines().count());
        // And the substitution can be read back.
        let info = parse_unit(&unit);
        assert_eq!(info.bin, params.bin);
        assert_eq!(info.config, params.config);
        assert_eq!(info.user, "tv");
    }

    #[test]
    fn helper_units_render() {
        // The packaged helper names the default paths, so the defaults render it unchanged.
        assert_eq!(
            render_helper_service(HELPER_SERVICE_TEMPLATE, &defaults()),
            HELPER_SERVICE_TEMPLATE
        );
        let params = UnitParams {
            bin: PathBuf::from("/opt/gammity/bin/gammity"),
            config: PathBuf::from("/srv/gammity/main.json"),
            user: "tv".to_owned(),
        };
        let unit = render_helper_service(HELPER_SERVICE_TEMPLATE, &params);
        assert!(unit.contains(
            "\nExecStart=/opt/gammity/bin/gammity update --from-request /var/lib/gammity/update/request.json --request-user tv -c /srv/gammity/main.json\n"
        ));
        assert!(unit.contains("\nType=oneshot\n"));
        // The helper is started by the path unit only, never enabled itself.
        assert!(!unit.contains("[Install]"));
        assert!(
            HELPER_PATH_TEMPLATE.contains("\nPathExists=/var/lib/gammity/update/request.json\n")
        );
        assert!(HELPER_PATH_TEMPLATE.contains("\nUnit=gammity-update.service\n"));
        // The path watched is where the API writes (the StateDirectory of the main unit).
        assert!(UNIT_TEMPLATE.contains("\nStateDirectory=gammity\n"));
        assert_eq!(
            Path::new(STATE_DIR).join("update"),
            Path::new(gammity_update::request::DEFAULT_UPDATE_DIR)
        );
    }

    #[test]
    fn parse_unit_falls_back_to_defaults() {
        let info = parse_unit("[Service]\nRestart=always\n");
        assert_eq!(info.bin, PathBuf::from(DEFAULT_BIN));
        assert_eq!(info.config, PathBuf::from(DEFAULT_CONFIG));
        assert_eq!(info.user, DEFAULT_USER);
    }

    #[test]
    fn unit_decisions() {
        let new = "new";
        assert_eq!(decide_unit(None, new, false), UnitAction::Write);
        assert_eq!(
            decide_unit(Some("new"), new, false),
            UnitAction::AlreadyCurrent
        );
        assert_eq!(
            decide_unit(Some("new"), new, true),
            UnitAction::AlreadyCurrent
        );
        assert_eq!(
            decide_unit(Some("old"), new, false),
            UnitAction::KeepDifferent
        );
        assert_eq!(
            decide_unit(Some("old"), new, true),
            UnitAction::ReplaceWithBackup
        );
    }

    #[test]
    fn user_names_are_validated() {
        assert!(validate_user("gammity").is_ok());
        assert!(validate_user("_svc-1").is_ok());
        for bad in [
            "",
            "Gammity",
            "1abc",
            "a b",
            "a;b",
            "root\n",
            &"a".repeat(33),
        ] {
            assert!(validate_user(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paths_are_validated() {
        assert!(validate_path("x", Path::new("/usr/local/bin/gammity")).is_ok());
        assert!(validate_path("x", Path::new("relative/gammity")).is_err());
        assert!(validate_path("x", Path::new("/opt/my gammity")).is_err());
        assert!(validate_path("x", Path::new("/opt/%h/gammity")).is_err());
        assert!(validate_path("x", Path::new("/opt/$HOME/gammity")).is_err());
    }

    #[test]
    fn dashboard_urls() {
        let any: SocketAddr = "0.0.0.0:8000".parse().unwrap();
        assert_eq!(
            dashboard_url(any, Some(Ipv4Addr::new(192, 0, 2, 10))),
            "http://192.0.2.10:8000/"
        );
        assert_eq!(dashboard_url(any, None), "http://<server-ip>:8000/");
        let v6any: SocketAddr = "[::]:9000".parse().unwrap();
        assert_eq!(dashboard_url(v6any, None), "http://<server-ip>:9000/");
        let lo: SocketAddr = "127.0.0.1:8000".parse().unwrap();
        assert_eq!(
            dashboard_url(lo, Some(Ipv4Addr::new(192, 0, 2, 10))),
            "http://127.0.0.1:8000/"
        );
        let v6: SocketAddr = "[2001:db8::1]:80".parse().unwrap();
        assert_eq!(dashboard_url(v6, None), "http://[2001:db8::1]:80/");
    }

    #[test]
    fn user_creation_commands() {
        let cmds = user_create_commands(UserTool::Useradd, "gammity");
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0][0], "useradd");
        assert!(
            cmds[0]
                .windows(2)
                .any(|w| w == ["--home-dir", "/var/lib/gammity"])
        );
        assert!(
            cmds[0]
                .windows(2)
                .any(|w| w == ["--shell", "/usr/sbin/nologin"])
        );
        assert_eq!(cmds[0].last().unwrap(), "gammity");

        let cmds = user_create_commands(UserTool::Busybox, "gammity");
        assert_eq!(cmds[0], ["addgroup", "-S", "gammity"]);
        assert_eq!(cmds[1][0], "adduser");
        assert!(cmds[1].contains(&"-S".to_owned()));
        assert_eq!(cmds[1].last().unwrap(), "gammity");
    }

    #[test]
    fn systemctl_output_parsing() {
        let show = "{ path=/usr/local/bin/gammity ; argv[]=/usr/local/bin/gammity run -c /etc/gammity/gammity.json ; ignore_errors=no ; start_time=[n/a] }\n";
        assert_eq!(
            exec_start_line(show).as_deref(),
            Some("/usr/local/bin/gammity run -c /etc/gammity/gammity.json")
        );
        assert_eq!(exec_start_line(""), None);
        assert_eq!(
            passwd_home("gammity:x:998:998::/var/lib/gammity:/usr/sbin/nologin\n"),
            Some("/var/lib/gammity")
        );
        assert_eq!(parse_uid("0\n"), Some(0));
        assert_eq!(parse_uid("x"), None);
    }

    #[test]
    fn purge_refuses_top_level_directories() {
        assert!(safe_to_purge(Path::new("/etc/gammity")));
        assert!(safe_to_purge(Path::new("/var/lib/gammity")));
        assert!(!safe_to_purge(Path::new("/")));
        assert!(!safe_to_purge(Path::new("/etc")));
        assert!(!safe_to_purge(Path::new("etc/gammity")));
    }

    #[test]
    fn sysctl_content_sets_both_limits() {
        assert!(SYSCTL_CONTENT.contains("net.core.rmem_max = 16777216"));
        assert!(SYSCTL_CONTENT.contains("net.core.wmem_max = 16777216"));
    }

    #[test]
    fn binary_copy_is_atomic_and_idempotent() {
        let dir = std::env::temp_dir().join(format!("gammity-service-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src");
        fs::write(&src, b"binary-v1").unwrap();
        let dst = dir.join("bin").join("gammity");

        assert_eq!(install_binary(&src, &dst).unwrap(), BinOutcome::Installed);
        assert_eq!(fs::read(&dst).unwrap(), b"binary-v1");
        assert_eq!(
            fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(install_binary(&src, &dst).unwrap(), BinOutcome::Identical);
        assert_eq!(install_binary(&dst, &dst).unwrap(), BinOutcome::SameFile);

        fs::write(&src, b"binary-v2").unwrap();
        assert_eq!(install_binary(&src, &dst).unwrap(), BinOutcome::Installed);
        assert_eq!(fs::read(&dst).unwrap(), b"binary-v2");
        // No temp files are left behind.
        let leftovers = fs::read_dir(dst.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
