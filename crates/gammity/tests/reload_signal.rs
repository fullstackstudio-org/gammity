//! `SIGHUP` reloads, end to end with the real binary:
//!
//! - A `SIGHUP` that arrives as soon as the API answers reloads the config; it never ends the
//!   process. (The handler used to be installed only after the listeners and the file watcher
//!   had started, and the default action of `SIGHUP` is to terminate: a cluster test that
//!   reloaded a node right after it came up lost that node.)
//! - Bursts of file writes, each followed by a `SIGHUP`, while the engine applies configs of
//!   very different sizes: the node always ends up running the last file, and the log says
//!   what each reload did.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "test_auth/mod.rs"]
mod test_auth;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use gammity_config::Revision;
use serde_json::{Value, json};

/// `GET path` with the test token; the status and the JSON body.
fn get(addr: SocketAddr, path: &str) -> Option<(u16, Value)> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: {}\r\n\r\n",
        test_auth::BEARER
    );
    stream.write_all(head.as_bytes()).ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let text = String::from_utf8_lossy(&response);
    let status = text.split(' ').nth(1)?.parse().ok()?;
    let json = text
        .split_once("\r\n\r\n")
        .and_then(|(_, b)| serde_json::from_str(b).ok())
        .unwrap_or(Value::Null);
    Some((status, json))
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A config with `streams` (disabled) streams, so an apply has real work to do.
fn config(port: u16, streams: usize, tag: &str) -> String {
    let streams: Vec<Value> = (0..streams)
        .map(|i| {
            json!({
                "id": format!("s{i}"),
                "enabled": false,
                "description": format!("{tag} {i}"),
                "inputs": [{ "type": "file", "id": "f", "path": format!("/nonexistent/{i}.ts") }]
            })
        })
        .collect();
    let mut config = json!({
        "version": 1,
        "logging": { "file": null },
        "http": { "listeners": [{ "bind": format!("127.0.0.1:{port}") }] },
        "streams": streams,
    });
    test_auth::add_token(&mut config);
    test_auth::add_user(&mut config);
    serde_json::to_string_pretty(&config).unwrap()
}

struct Node {
    dir: PathBuf,
    child: Child,
    addr: SocketAddr,
}

impl Node {
    fn start(tag: &str, streams: usize) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let port = free_port();
        std::fs::write(dir.join("gammity.json"), config(port, streams, "start")).unwrap();
        let log = std::fs::File::create(dir.join("gammity.log")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_gammity"))
            .args(["run", "-c"])
            .arg(dir.join("gammity.json"))
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("spawn gammity");
        Self {
            dir,
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("gammity.json")
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("gammity.log")).unwrap_or_default()
    }

    /// Panics (with the log) when the process is gone.
    fn assert_alive(&mut self, what: &str) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("gammity exited {what}: {status}\n{}", self.log());
        }
    }

    fn hup(&self) {
        let _ = Command::new("kill")
            .args(["-HUP", &self.child.id().to_string()])
            .status();
    }

    fn running_revision(&self) -> Option<String> {
        get(self.addr, "/api/v1/config")
            .and_then(|(_, b)| b["revision"].as_str().map(str::to_owned))
    }

    fn write(&self, text: &str) {
        std::fs::write(self.path(), text).unwrap();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Waits until the node runs the revision of the bytes in its config file.
fn wait_running_file(node: &mut Node, path: &Path, timeout: Duration) {
    let want = Revision::of(&std::fs::read(path).unwrap());
    let started = Instant::now();
    loop {
        node.assert_alive("while reloading");
        let running = node.running_revision();
        if running.as_deref().is_some_and(|r| want.matches(r)) {
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "the node does not run the last file after {timeout:?}: running {running:?}, file {}\n{}",
            want.as_str(),
            node.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_sighup_right_after_the_api_answers_reloads_and_never_kills() {
    let mut node = Node::start("hup-early", 50);
    // Connect as fast as possible: the first accepted connection means the listeners run.
    let deadline = Instant::now() + Duration::from_secs(30);
    while TcpStream::connect(node.addr).is_err() {
        node.assert_alive("before its API answered");
        assert!(Instant::now() < deadline, "the API never answered");
        std::thread::sleep(Duration::from_millis(1));
    }
    // A SIGHUP every few milliseconds over the first moments of the node's life: before the
    // fix the first ones landed before the handler existed and ended the process.
    let port = node.addr.port();
    node.write(&config(port, 60, "early"));
    let until = Instant::now() + Duration::from_millis(400);
    while Instant::now() < until {
        node.hup();
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(300));
    node.assert_alive("after an early SIGHUP");
    let path = node.path();
    wait_running_file(&mut node, &path, Duration::from_secs(30));
}

#[test]
fn bursts_of_writes_and_sighups_always_end_on_the_last_file() {
    let mut node = Node::start("hup-burst", 10);
    let deadline = Instant::now() + Duration::from_secs(30);
    while get(node.addr, "/api/v1/health").is_none_or(|(s, _)| s != 200) {
        node.assert_alive("before it became healthy");
        assert!(Instant::now() < deadline, "the node never became healthy");
        std::thread::sleep(Duration::from_millis(20));
    }
    let port = node.addr.port();
    let path = node.path();
    // Sizes that make some applies long (many streams added or removed at once) and some
    // short, so writes and signals land while an apply is in progress.
    let sizes = [400, 0, 250, 3, 500, 1, 120];
    for round in 0..6 {
        for (k, &n) in sizes.iter().enumerate() {
            node.write(&config(port, n, &format!("round {round} step {k}")));
            node.hup();
            // Sometimes back to back, sometimes a little apart.
            if k % 3 == round % 3 {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        // The last file of the round, without a pause.
        node.write(&config(port, 7 + round, &format!("round {round} last")));
        node.hup();
        wait_running_file(&mut node, &path, Duration::from_secs(60));
        // The stream list follows the applied config (it is refreshed on its own tick).
        let want = format!("round {round} last 0");
        let started = Instant::now();
        loop {
            let streams = get(node.addr, "/api/v1/streams").map_or(Value::Null, |(_, b)| b);
            let rows = streams["data"].as_array().cloned().unwrap_or_default();
            if rows.len() == 7 + round && rows[0]["description"] == want.as_str() {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "round {round}: the stream list does not follow the last file: {streams}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    // Every reload decision is in the log: what the runtime applied, and a SIGHUP that finds
    // nothing new (so a reload that ran is told apart from one that never did).
    assert!(
        node.log().contains("config applied to the runtime"),
        "{}",
        node.log()
    );
    node.hup();
    let started = Instant::now();
    while !node.log().contains("SIGHUP: the config file is unchanged") {
        node.assert_alive("after a SIGHUP without a change");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "no log line for a SIGHUP without a change\n{}",
            node.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
