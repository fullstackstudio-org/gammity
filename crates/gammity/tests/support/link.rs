//! Harness for the gammity link (task 15L.4): starts `gammity run` processes on loopback,
//! each with a generated config, data directory and two listeners (the API with no users,
//! where the loopback client is an administrator, and the `link` listener), and **no
//! `cluster` section**. The processes are killed and the directories removed when the
//! [`LinkRig`] is dropped.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cluster::{Reply, free_port, get, get_within};

/// Test keys only (at least 32 characters).
pub const KEY_A: &str = "link-key-for-peer-a-0123456789abcdef-0001";
pub const KEY_B: &str = "link-key-for-peer-b-0123456789abcdef-0002";
pub const KEY_C: &str = "link-key-for-peer-c-0123456789abcdef-0003";
pub const WRONG_KEY: &str = "not-the-key-of-anybody-0123456789abcdef-99";

/// The two ports of a node.
#[derive(Debug, Clone, Copy)]
pub struct Ports {
    /// The API listener.
    pub api: u16,
    /// The link listener.
    pub link: u16,
}

impl Ports {
    /// Two free loopback ports.
    pub fn new() -> Self {
        Self {
            api: free_port(),
            link: free_port(),
        }
    }

    /// The base URL of the link listener.
    pub fn link_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.link)
    }
}

/// The path of a media fixture.
pub fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// A looping file input.
pub fn file_input(id: &str) -> Value {
    json!({ "type": "file", "id": id, "path": fixture("h264_aac_spts.ts") })
}

/// An upstream entry for a plain-HTTP link to `ports`.
pub fn upstream(id: &str, ports: Ports, peer: &str, key: &str) -> Value {
    json!({
        "id": id, "url": ports.link_url(), "peer": peer, "key": key, "allow_plaintext": true
    })
}

/// A peer entry.
pub fn peer(id: &str, key: &str) -> Value {
    json!({ "id": id, "key": key })
}

/// Merges `extra` into `base`: objects key by key, everything else replaces.
fn merge(base: &mut Value, extra: &Value) {
    match (base, extra) {
        (Value::Object(b), Value::Object(e)) => {
            for (k, v) in e {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, e) => *b = e.clone(),
    }
}

/// One gammity process.
#[derive(Debug)]
pub struct LinkNode {
    /// The name (also its link id).
    pub name: String,
    /// Its ports.
    pub ports: Ports,
    dir: PathBuf,
    child: Option<Child>,
    /// Environment variables of the process (test knobs).
    env: Vec<(String, String)>,
}

impl LinkNode {
    /// Writes `link` and `streams` into a config and starts the process; waits until the
    /// API answers.
    pub fn start(root: &Path, name: &str, ports: Ports, link: Value, streams: Value) -> Self {
        Self::start_with_roles(root, name, ports, link, streams, &json!(["api"]))
    }

    /// Like [`LinkNode::start`], with the roles of the API listener (for example
    /// `["api", "play"]` to serve play paths on it too).
    pub fn start_with_roles(
        root: &Path,
        name: &str,
        ports: Ports,
        link: Value,
        streams: Value,
        api_roles: &Value,
    ) -> Self {
        Self::start_full(root, name, ports, link, streams, api_roles, &json!({}), &[])
    }

    /// Like [`LinkNode::start_with_roles`], with `extra` merged into the top level of the
    /// config (objects are merged key by key, for example `{ "epg": ... }` or
    /// `{ "http": { "playlist": { "enabled": true } } }`) and environment variables for the
    /// process.
    #[allow(clippy::too_many_arguments)]
    pub fn start_full(
        root: &Path,
        name: &str,
        ports: Ports,
        link: Value,
        streams: Value,
        api_roles: &Value,
        extra: &Value,
        env: &[(&str, &str)],
    ) -> Self {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut link = link;
        link["id"] = json!(name);
        let mut config = json!({
            "version": 1,
            "settings": { "data_dir": dir.join("data") },
            "http": { "listeners": [
                { "bind": format!("127.0.0.1:{}", ports.api), "roles": api_roles },
                { "bind": format!("127.0.0.1:{}", ports.link), "roles": ["link"] }
            ] },
            "link": link,
        });
        config["streams"] = streams;
        merge(&mut config, extra);
        // No anonymous access: the test token for the API, and a user so the first start
        // does not write the default account.
        super::test_auth::add_token(&mut config);
        super::test_auth::add_user(&mut config);
        let mut node = Self {
            name: name.to_owned(),
            ports,
            dir,
            child: None,
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        };
        node.write(&config);
        node.spawn();
        node
    }

    /// The data directory of the node.
    pub fn data_dir(&self) -> PathBuf {
        self.dir.join("data")
    }

    /// The config file of the node.
    pub fn config_path(&self) -> PathBuf {
        self.dir.join("gammity.json")
    }

    fn write(&self, config: &Value) {
        std::fs::write(
            self.config_path(),
            serde_json::to_string_pretty(config).unwrap(),
        )
        .unwrap();
    }

    fn spawn(&mut self) {
        // Appended to, so the log of a restarted node keeps its earlier runs.
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("gammity.log"))
            .unwrap();
        let err = log.try_clone().unwrap();
        self.child = Some(
            Command::new(env!("CARGO_BIN_EXE_gammity"))
                .args(["run", "-c"])
                .arg(self.config_path())
                .env("RUST_LOG", "info")
                .envs(self.env.iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(err)
                .spawn()
                .expect("spawn gammity"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if self.get("/api/v1/health").is_some_and(|r| r.status == 200) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("node {} did not start:\n{}", self.name, self.log());
    }

    /// The process id of the running process.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// The API address.
    pub fn api(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.ports.api))
    }

    /// A `GET` on the API.
    pub fn get(&self, path: &str) -> Option<Reply> {
        get(
            self.api(),
            path,
            &[("authorization", super::test_auth::BEARER)],
        )
    }

    /// A `GET` on the API that may take long (the first transcoding capability probe or the
    /// optimisation report on a host with GPUs: ~20 s); waits up to two minutes.
    pub fn get_slow(&self, path: &str) -> Option<Reply> {
        get_within(
            self.api(),
            path,
            &[("authorization", super::test_auth::BEARER)],
            std::time::Duration::from_secs(120),
        )
    }

    /// The `data` of [`Self::get_slow`].
    pub fn data_slow(&self, path: &str) -> Value {
        self.get_slow(path)
            .map(|r| r.json()["data"].clone())
            .unwrap_or(Value::Null)
    }

    /// The `data` of a `GET` on the API.
    pub fn data(&self, path: &str) -> Value {
        self.get(path)
            .map(|r| r.json()["data"].clone())
            .unwrap_or(Value::Null)
    }

    /// The log of the process.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("gammity.log")).unwrap_or_default()
    }

    /// `GET /api/v1/link`.
    pub fn link(&self) -> Value {
        self.data("/api/v1/link")
    }

    /// The upstream `id` of `GET /api/v1/link`.
    pub fn upstream(&self, id: &str) -> Value {
        self.link()["upstreams"]
            .as_array()
            .and_then(|a| a.iter().find(|u| u["id"] == id).cloned())
            .unwrap_or(Value::Null)
    }

    /// The `gammity` input `input` of `stream` in `GET /api/v1/link`.
    pub fn input(&self, stream: &str, input: &str) -> Value {
        self.link()["inputs"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|i| i["stream"] == stream && i["input"] == input)
                    .cloned()
            })
            .unwrap_or(Value::Null)
    }

    /// The row of a stream in `GET /api/v1/streams` (with the parts of streams that are
    /// transcoded inline).
    pub fn row(&self, stream: &str) -> Value {
        self.data("/api/v1/streams?parts=true")
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == stream).cloned())
            .unwrap_or(Value::Null)
    }

    /// Whether the stream is on air.
    pub fn on_air(&self, stream: &str) -> bool {
        self.row(stream)["status"] == "onair"
    }

    /// Edits the config file and makes the process reload it.
    pub fn edit(&self, change: impl FnOnce(&mut Value)) {
        let mut config: Value =
            serde_json::from_str(&std::fs::read_to_string(self.config_path()).unwrap()).unwrap();
        change(&mut config);
        self.write(&config);
        if let Some(child) = &self.child {
            let _ = Command::new("kill")
                .args(["-HUP", &child.id().to_string()])
                .status();
        }
    }

    /// Kills the process (its ports stay free for [`LinkNode::start_again`]).
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Starts the process again with its config.
    pub fn start_again(&mut self) {
        self.spawn();
    }
}

impl Drop for LinkNode {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A directory for a test, removed on drop.
#[derive(Debug)]
pub struct LinkRig {
    root: PathBuf,
}

impl LinkRig {
    /// A fresh directory named after `tag`.
    pub fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("gammity-link-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    /// The directory.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for LinkRig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Polls `f` every 100 ms until it holds; panics with `what` after `timeout`. Returns how long
/// it took.
pub fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) -> Duration {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if f() {
            return started.elapsed();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out after {timeout:?} waiting for {what}");
}
