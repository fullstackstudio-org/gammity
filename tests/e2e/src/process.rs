//! Building, locating and running the `gammity` binary, plus free-port allocation and
//! cleanup guards for child processes.

use std::collections::HashSet;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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

/// Builds the `gammity` binary once per test process (with the profile of the test run) and
/// returns its path. Parallel tests wait for the first build.
pub fn gammity_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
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
    })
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
        self.0.try_wait().ok().flatten().is_some()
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
            if self.child.exited() {
                panic!("gammity exited during startup:\n{}", self.log());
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
        assert!(
            !self.child.exited(),
            "gammity exited unexpectedly:\n{}",
            self.log()
        );
    }
}

impl Drop for Gammity {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("--- gammity log ---\n{}", self.log());
        }
    }
}
