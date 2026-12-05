//! Building, locating and running the `gammity` binary, plus free-port allocation and
//! cleanup guards for child processes.

use std::collections::HashSet;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Root of the workspace.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

/// Path of a fixture in `tests/fixtures`.
pub fn fixture_path(name: &str) -> PathBuf {
    workspace_root().join("tests/fixtures").join(name)
}

/// The bytes of a fixture.
pub fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

/// The `gammity` binary the tests start: the one the nextest setup script built (a debug build,
/// in `GAMMITY_E2E_BIN`), or else built once per test process with the profile of the test run.
///
/// The returned file is never written again (see [`snapshot`]). `cargo build` deletes and
/// re-copies `target/<profile>/gammity` on every run, even when nothing changed, and on macOS
/// Gatekeeper scans every new executable by path during its first `exec` (2 s or more under
/// load). When each test process ran `cargo build` itself, a build in one test made the scan of
/// another test's gammity fail to read the file, and Gatekeeper killed that gammity with SIGKILL
/// before it logged a line ("Terminating process due to Gatekeeper rejection").
pub fn gammity_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(bin) = std::env::var_os("GAMMITY_E2E_BIN").filter(|_| cfg!(debug_assertions)) {
            return PathBuf::from(bin);
        }
        let built = build_gammity();
        snapshot(&built).unwrap_or_else(|e| panic!("snapshot of {}: {e}", built.display()))
    })
}

/// Runs `cargo build -p gammity` (with the profile of the test run) and returns the executable
/// cargo reports.
fn build_gammity() -> PathBuf {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(workspace_root()).args([
        "build",
        "-p",
        "gammity",
        "--message-format=json-render-diagnostics",
    ]);
    if !cfg!(debug_assertions) {
        cmd.arg("--release");
    }
    let out = cmd
        .stderr(Stdio::inherit())
        .output()
        .expect("run cargo build -p gammity");
    assert!(out.status.success(), "cargo build -p gammity failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["reason"] == "compiler-artifact" && v["target"]["name"] == "gammity")
        .filter(|v| {
            v["target"]["kind"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "bin"))
        })
        .find_map(|v| v["executable"].as_str().map(PathBuf::from))
        .expect("cargo did not report the gammity executable")
}

/// A copy of `exe` next to it that is created once and never replaced: its name carries the
/// size and modification time of `exe`, and an existing snapshot is reused as it is.
///
/// The copy is written under a temporary name and hard-linked into place, which fails instead of
/// replacing when another process got there first, so a snapshot that is running (or still being
/// scanned) is never deleted or rewritten under a test (`.config/nextest-e2e-bin.sh` does the
/// same for the nextest runs).
pub fn snapshot(exe: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(exe)?;
    let file_name = exe
        .file_name()
        .map_or_else(|| "bin".into(), |n| n.to_string_lossy());
    let name = format!(
        "{file_name}-e2e-{}-{}.{:09}",
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec()
    );
    let target = exe.with_file_name(&name);
    if target.exists() {
        return Ok(target);
    }
    let tmp = exe.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::copy(exe, &tmp)?;
    let linked = std::fs::hard_link(&tmp, &target);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(target),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(target),
        Err(e) => Err(e),
    }
}

/// Hands out loopback ports that no other test of this process got before.
///
/// The OS is asked for a free port (bind to :0, release); the set of handed-out ports makes
/// sure two parallel tests never get the same one, even if the OS recycles it quickly.
fn pick_port(bind: impl Fn() -> Option<u16>) -> u16 {
    static USED: Mutex<Option<HashSet<u16>>> = Mutex::new(None);
    for _ in 0..1000 {
        let port = bind().expect("bind a loopback port");
        let mut used = USED.lock().expect("port registry");
        if used.get_or_insert_with(HashSet::new).insert(port) {
            return port;
        }
    }
    panic!("no free loopback port found");
}

/// A free TCP port on 127.0.0.1.
pub fn tcp_port() -> u16 {
    pick_port(|| {
        TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port())
    })
}

/// A free UDP port on 127.0.0.1 (also used for SRT).
pub fn udp_port() -> u16 {
    pick_port(|| {
        UdpSocket::bind("127.0.0.1:0")
            .ok()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
    })
}

/// A temporary directory, removed on drop.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    /// Creates a unique directory below the system temp dir.
    pub fn new(label: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("gammity-e2e-{}-{n}-{label}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A child process that is killed (and reaped) when dropped, also when a test panics.
#[derive(Debug)]
pub struct ChildGuard(pub Child);

impl ChildGuard {
    /// Whether the process already exited.
    pub fn exited(&mut self) -> bool {
        self.exit_status().is_some()
    }

    /// The exit status if the process already exited (reaping it), `None` while it runs.
    pub fn exit_status(&mut self) -> Option<ExitStatus> {
        self.0.try_wait().ok().flatten()
    }
}

/// How a process ended, in words: the exit code, or the signal that killed it (a process killed
/// by a signal writes nothing, so an empty log alone does not say what happened).
pub fn describe_exit(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(signal)) => format!(
            "killed by signal {signal}{}{}",
            match signal {
                6 => " (SIGABRT)",
                9 => " (SIGKILL)",
                11 => " (SIGSEGV)",
                15 => " (SIGTERM)",
                _ => "",
            },
            if status.core_dumped() {
                ", core dumped"
            } else {
                ""
            }
        ),
        (None, None) => format!("{status:?}"),
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Extras for [`Gammity::start_with`].
#[derive(Debug, Default)]
pub struct StartOptions {
    /// The `settings` section of the config.
    pub settings: Option<serde_json::Value>,
    /// Environment variables of the process (`PATH` included), on top of the inherited ones.
    pub env: Vec<(String, std::ffi::OsString)>,
    /// More top-level config sections, merged into the config (for example `{"epg": {...}}`).
    pub extra: Option<serde_json::Value>,
}

/// A running `gammity run` process with a temporary config.
#[derive(Debug)]
pub struct Gammity {
    child: ChildGuard,
    dir: TempDir,
    /// Port of the HTTP listener (`/play/{id}`, `/health`).
    pub http_port: u16,
}

impl Gammity {
    /// Starts gammity with the given `streams` (a JSON array) and an HTTP listener on a free
    /// loopback port, and waits until that listener accepts connections.
    pub fn start(streams: serde_json::Value) -> Self {
        Self::start_with(streams, StartOptions::default())
    }

    /// Like [`Gammity::start`], with a `settings` section and environment variables.
    pub fn start_with(streams: serde_json::Value, options: StartOptions) -> Self {
        let dir = TempDir::new("run");
        let http_port = tcp_port();
        let mut config = serde_json::json!({
            "version": 1,
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{http_port}") }] },
            "streams": streams,
        });
        if let Some(settings) = options.settings {
            config["settings"] = settings;
        }
        if let (Some(config), Some(extra)) = (
            config.as_object_mut(),
            options.extra.as_ref().and_then(|e| e.as_object()),
        ) {
            for (k, v) in extra {
                config.insert(k.clone(), v.clone());
            }
        }
        crate::auth::add_credentials(&mut config);
        let config_path = dir.path().join("gammity.json");
        std::fs::write(
            &config_path,
            serde_json::to_vec_pretty(&config).expect("json"),
        )
        .expect("write config");
        let log = std::fs::File::create(dir.path().join("gammity.log")).expect("log file");
        let mut command = Command::new(gammity_binary());
        command
            .arg("run")
            .arg("-c")
            .arg(&config_path)
            .current_dir(workspace_root())
            .env("NO_COLOR", "1");
        for (name, value) in &options.env {
            command.env(name, value);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().expect("clone log")))
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn gammity");
        let mut this = Self {
            child: ChildGuard(child),
            dir,
            http_port,
        };
        this.wait_listening();
        this
    }

    fn wait_listening(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Some(status) = self.child.exit_status() {
                panic!(
                    "gammity ({}) exited during startup: {}{}\n{}",
                    gammity_binary().display(),
                    describe_exit(status),
                    // A SIGKILL before the first log line on macOS is usually Gatekeeper.
                    if cfg!(target_os = "macos") && status.code().is_none() {
                        " (macOS: `log show --last 1h --predicate 'eventMessage CONTAINS \"Gatekeeper rejection\"'`)"
                    } else {
                        ""
                    },
                    self.log()
                );
            }
            if std::net::TcpStream::connect(("127.0.0.1", self.http_port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("gammity did not start listening:\n{}", self.log());
    }

    /// Replaces the `streams` of the running config file; the config watcher picks the change
    /// up and applies it as a hot reload.
    pub fn rewrite_streams(&self, streams: serde_json::Value) {
        self.rewrite_section("streams", streams);
    }

    /// Replaces one top-level section (`epg`, `streams`, ...) of the running config file; the
    /// config watcher picks the change up and applies it as a hot reload.
    pub fn rewrite_section(&self, section: &str, value: serde_json::Value) {
        let path = self.dir.path().join("gammity.json");
        let text = std::fs::read(&path).expect("read config");
        let mut config: serde_json::Value = serde_json::from_slice(&text).expect("config json");
        config[section] = value;
        // Write next to it and rename, so the watcher never sees a half-written file.
        let tmp = self.dir.path().join("gammity.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&config).expect("json")).expect("write");
        std::fs::rename(&tmp, &path).expect("replace config");
    }

    /// Everything gammity logged so far.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("gammity.log")).unwrap_or_default()
    }

    /// Fails with the gammity log attached if the process died.
    pub fn assert_alive(&mut self) {
        if let Some(status) = self.child.exit_status() {
            panic!(
                "gammity exited unexpectedly: {}\n{}",
                describe_exit(status),
                self.log()
            );
        }
    }
}

impl Drop for Gammity {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("--- gammity log ---\n{}", self.log());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_snapshot_is_made_once_and_never_replaced() {
        let dir = TempDir::new("snapshot");
        let exe = dir.path().join("tool");
        std::fs::write(&exe, b"first build").unwrap();
        let first = snapshot(&exe).unwrap();
        assert_ne!(first, exe);
        assert_eq!(std::fs::read(&first).unwrap(), b"first build");
        let inode = std::fs::metadata(&first).unwrap().ino();

        // What `cargo build` does on every run: delete the output and copy it in again, with
        // the same contents and modification time. The snapshot stays the same file.
        let mtime = std::fs::metadata(&exe).unwrap().modified().unwrap();
        std::fs::remove_file(&exe).unwrap();
        std::fs::write(&exe, b"first build").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&exe)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let again = snapshot(&exe).unwrap();
        assert_eq!(again, first);
        assert_eq!(std::fs::metadata(&again).unwrap().ino(), inode);

        // A real rebuild gets a snapshot of its own; the old one is left alone.
        std::fs::write(&exe, b"second build, longer").unwrap();
        let rebuilt = snapshot(&exe).unwrap();
        assert_ne!(rebuilt, first);
        assert_eq!(std::fs::read(&rebuilt).unwrap(), b"second build, longer");
        assert_eq!(std::fs::read(&first).unwrap(), b"first build");
        assert_eq!(std::fs::metadata(&first).unwrap().ino(), inode);
    }

    #[test]
    fn the_exit_code_or_the_killing_signal_is_named() {
        assert_eq!(describe_exit(ExitStatus::from_raw(3 << 8)), "exit code 3");
        assert_eq!(
            describe_exit(ExitStatus::from_raw(9)),
            "killed by signal 9 (SIGKILL)"
        );
    }
}
