//! Multi-node test harness (task 15.1): starts N `gammity run` processes on loopback, each
//! with a generated config, data directory and ports (18000 to 32000, see [`free_port`]),
//! and can partition them through the test-only fault hook of the cluster client
//! (`GAMMITY_CLUSTER_FAULTS`): every node gets a fault file, and the node drops its traffic
//! to the node ids listed there.
//!
//! Every node has an API listener (role `api`, loopback; the test token of [`super::test_auth`]
//! is the administrator, sent by [`get`] when a request names no headers) and a cluster
//! listener (role `cluster`). The processes are killed and the directories removed when the
//! [`TestCluster`] is dropped.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The cluster secret of the generated configs (test value only).
pub const SECRET: &str = "test-cluster-secret-0123456789abcdef";

/// Lowest port the harness uses.
const PORT_BASE: u16 = 18_000;
/// Highest port the harness uses: below the ephemeral range of Linux (32768 and up), from
/// which the kernel picks the ports of outgoing connections and of `bind(:0)`, so a port of a
/// node that is down for a while is not handed to somebody else's connection meanwhile.
const PORT_LAST: u16 = 32_000;
/// The next port to try, shared by all clusters of one test binary.
static NEXT_PORT: AtomicU16 = AtomicU16::new(0);
/// The ports this process holds: a lock file per port, locked as long as the process lives.
static HELD: std::sync::Mutex<Vec<std::fs::File>> = std::sync::Mutex::new(Vec::new());

/// A free loopback port in `PORT_BASE..=PORT_LAST`, reserved for this test process.
///
/// nextest runs every test in a process of its own and many at once, and a test that restarts
/// a node needs the node's ports to stay its own while the node is down. Each port is
/// therefore reserved across processes by an exclusive lock on a file named after it (in
/// `$TMPDIR/gammity-test-ports`), held until this process exits (the system releases it
/// even after a crash); other processes skip a locked port.
pub fn free_port() -> u16 {
    if NEXT_PORT.load(Ordering::Relaxed) == 0 {
        // Spread concurrent test binaries over the range.
        let offset = u16::try_from(std::process::id() % 280).unwrap_or(0) * 50;
        let _ =
            NEXT_PORT.compare_exchange(0, PORT_BASE + offset, Ordering::Relaxed, Ordering::Relaxed);
    }
    let dir = std::env::temp_dir().join("gammity-test-ports");
    let _ = std::fs::create_dir_all(&dir);
    for _ in 0..=(PORT_LAST - PORT_BASE) {
        let mut port = NEXT_PORT.fetch_add(1, Ordering::Relaxed);
        if !(PORT_BASE..=PORT_LAST).contains(&port) {
            NEXT_PORT.store(PORT_BASE + 1, Ordering::Relaxed);
            port = PORT_BASE;
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(port.to_string()))
        else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            HELD.lock().unwrap().push(file);
            return port;
        }
    }
    panic!("no free loopback port in {PORT_BASE}..={PORT_LAST}");
}

/// Mutual TLS material for the whole cluster, as PEM files in a directory.
#[derive(Debug, Clone)]
pub struct TlsFiles {
    /// The CA certificate.
    pub ca: PathBuf,
    /// Per node: certificate and key.
    pub nodes: Vec<(PathBuf, PathBuf)>,
}

impl TlsFiles {
    /// A CA and one certificate per node (SANs `localhost`, `127.0.0.1` and the node id
    /// `n<i>`, server and client use), written under `dir`.
    pub fn generate(dir: &Path, nodes: usize, without_id: Option<usize>) -> Self {
        use rcgen::{
            BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa,
            KeyPair, KeyUsagePurpose,
        };
        std::fs::create_dir_all(dir).unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::CrlSign,
        ];
        let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
        let ca_path = dir.join("ca.pem");
        std::fs::write(&ca_path, ca.pem()).unwrap();
        let mut out = Vec::new();
        for i in 0..nodes {
            let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
            if without_id != Some(i) {
                names.push(format!("n{i}"));
            }
            let mut params = CertificateParams::new(names).unwrap();
            params.extended_key_usages = vec![
                ExtendedKeyUsagePurpose::ServerAuth,
                ExtendedKeyUsagePurpose::ClientAuth,
            ];
            let key = KeyPair::generate().unwrap();
            let cert = params.signed_by(&key, &ca).unwrap();
            let cert_path = dir.join(format!("n{i}.pem"));
            let key_path = dir.join(format!("n{i}.key"));
            std::fs::write(&cert_path, cert.pem()).unwrap();
            std::fs::write(&key_path, key.serialize_pem()).unwrap();
            out.push((cert_path, key_path));
        }
        Self {
            ca: ca_path,
            nodes: out,
        }
    }
}

/// How to build a cluster.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Per node index: a secret other than [`SECRET`].
    pub secrets: Vec<(usize, String)>,
    /// Mutual TLS for the cluster links.
    pub tls: bool,
    /// With `tls`: the node whose certificate does not name its node id.
    pub tls_without_id: Option<usize>,
    /// `cluster.dead_after_ms` (default 2000 in the harness).
    pub dead_after_ms: Option<u32>,
    /// The `roles` of node `i` in `cluster.nodes` (default: controller and ingest).
    pub roles: Vec<(usize, Value)>,
    /// Extra top-level config keys per node (merged into the generated config).
    pub extra: Vec<(usize, Value)>,
    /// Extra keys of the `cluster` section per node (merged into it).
    pub cluster_extra: Vec<(usize, Value)>,
    /// Extra environment variables per node (name, value).
    pub env: Vec<(usize, String, String)>,
    /// The nodes whose API listener also has the `play` role (HLS, HTTP-TS and the like are
    /// served on the API port).
    pub play: Vec<usize>,
    /// Give the nodes in `play` a `play_url` (their API address), as redirects of the cluster
    /// need one.
    pub play_urls: bool,
    /// Extra keys of the `http` section per node (merged into it, next to the listeners).
    pub http_extra: Vec<(usize, Value)>,
    /// Extra keys of the entry of node `i` in `cluster.nodes` (merged into it, in the config
    /// of every node).
    pub node_extra: Vec<(usize, Value)>,
}

/// One gammity process.
#[derive(Debug)]
pub struct Node {
    /// Node id (`n0`, `n1`, ...).
    pub id: String,
    /// Port of the API listener.
    pub api_port: u16,
    /// Port of the cluster listener.
    pub cluster_port: u16,
    /// Directory of the config, data and fault file.
    pub dir: PathBuf,
    /// The fault file of the node.
    pub faults: PathBuf,
    /// Extra environment variables of the process.
    pub env: Vec<(String, String)>,
    child: Option<Child>,
}

impl Node {
    /// Address of the API listener.
    pub fn api(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.api_port))
    }

    /// Address of the cluster listener.
    pub fn cluster_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.cluster_port))
    }

    /// The config file.
    pub fn config_path(&self) -> PathBuf {
        self.dir.join("gammity.json")
    }

    /// The log of the process (stderr and stdout).
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("gammity.log")).unwrap_or_default()
    }
}

/// N gammity processes that form a cluster.
#[derive(Debug)]
pub struct TestCluster {
    /// The nodes, by index.
    pub nodes: Vec<Node>,
    root: PathBuf,
}

/// A small HTTP/1.1 answer.
#[derive(Debug, Clone)]
pub struct Reply {
    /// Status code.
    pub status: u16,
    /// Header lines, lowercase names.
    pub headers: Vec<(String, String)>,
    /// Body text.
    pub body: String,
}

impl Reply {
    /// The body as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    /// A header value.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A plain-HTTP GET with extra headers.
pub fn get(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> Option<Reply> {
    get_within(addr, path, headers, Duration::from_secs(10))
}

/// Like [`get`] with its own read timeout, for the few endpoints whose first answer is slow
/// (the transcoding capability probe starts ffmpeg per encoder and per GPU: ~20 s on a GPU host).
pub fn get_within(
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
    read_timeout: Duration,
) -> Option<Reply> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(read_timeout)).ok()?;
    let mut head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (n, v) in headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    // The test token, for API requests that bring no headers of their own.
    if headers.is_empty() && (path.starts_with("/api/") || path.starts_with("/metrics")) {
        head.push_str(&format!("Authorization: {}\r\n", super::test_auth::BEARER));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.lines();
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    Some(Reply {
        status,
        headers,
        body: body.to_owned(),
    })
}

/// Connects to `addr`, retrying for up to 10 s. A connection that was refused or timed out has
/// carried no request, so retrying it is safe for any method; under heavy host load a loopback
/// connect can take longer than one short attempt.
fn connect_patiently(addr: SocketAddr) -> Result<TcpStream, String> {
    let started = Instant::now();
    loop {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(stream) => return Ok(stream),
            Err(e) if started.elapsed() > Duration::from_secs(10) => {
                return Err(format!("connect to {addr} failed after 10 s: {e}"));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// A plain-HTTP request with a JSON body (`None`: no body) and extra headers. `None` when it
/// failed; [`try_send`] says why.
pub fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Option<Reply> {
    try_send(addr, method, path, body, headers).ok()
}

/// Like [`send`], with the reason of a failure. Only the connect is retried: once the request
/// is written it is never repeated, since it may not be idempotent.
pub fn try_send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Result<Reply, String> {
    let ctx = format!("{method} {path} on {addr}");
    let mut stream = connect_patiently(addr).map_err(|e| format!("{ctx}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| format!("{ctx}: {e}"))?;
    let bytes = body
        .map(|b| serde_json::to_vec(b).unwrap())
        .unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        bytes.len()
    );
    if body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (n, v) in headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    // The test token, for API requests that bring no credentials of their own.
    let own_auth = headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("authorization") || n.eq_ignore_ascii_case("cookie"));
    if !own_auth && path.starts_with("/api/") {
        head.push_str(&format!("Authorization: {}\r\n", super::test_auth::BEARER));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(&bytes))
        .map_err(|e| format!("{ctx}: writing the request failed: {e}"))?;
    let mut response = Vec::new();
    if let Err(e) = stream.read_to_end(&mut response) {
        return Err(format!(
            "{ctx}: reading the response failed after {} bytes: {e}",
            response.len()
        ));
    }
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("{ctx}: no complete response head ({} bytes)", text.len()))?;
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{ctx}: unreadable status line in {head:?}"))?;
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    Ok(Reply {
        status,
        headers,
        body: body.to_owned(),
    })
}

impl TestCluster {
    /// Starts `n` nodes (`n0`..) that all have the controller role and wait until every API
    /// answers. `tag` names the directory.
    pub fn start(tag: &str, n: usize, options: &Options) -> Self {
        let root =
            std::env::temp_dir().join(format!("gammity-cluster-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let tls = options
            .tls
            .then(|| TlsFiles::generate(&root.join("tls"), n, options.tls_without_id));
        let ports: Vec<(u16, u16)> = (0..n).map(|_| (free_port(), free_port())).collect();
        let scheme = if options.tls { "https" } else { "http" };
        let nodes_json: Vec<Value> = ports
            .iter()
            .enumerate()
            .map(|(i, (ap, cp))| {
                json!({
                    "id": format!("n{i}"),
                    "url": format!("{scheme}://127.0.0.1:{cp}"),
                    "api_url": format!("http://127.0.0.1:{ap}"),
                    "play_url": (options.play_urls && options.play.contains(&i))
                        .then(|| format!("http://127.0.0.1:{ap}")),
                    "roles": options.roles.iter().find(|(k, _)| *k == i).map_or_else(
                        || if n % 2 == 1 || i + 1 < n { json!(["controller", "ingest"]) } else { json!(["ingest"]) },
                        |(_, r)| r.clone(),
                    ),
                })
            })
            .collect();
        let mut nodes_json = nodes_json;
        for (i, extra) in &options.node_extra {
            for (k, v) in extra.as_object().into_iter().flatten() {
                nodes_json[*i][k] = v.clone();
            }
        }
        let mut nodes = Vec::new();
        for (i, (api_port, cluster_port)) in ports.iter().copied().enumerate() {
            let id = format!("n{i}");
            let dir = root.join(&id);
            std::fs::create_dir_all(&dir).unwrap();
            let faults = dir.join("faults");
            std::fs::write(&faults, "").unwrap();
            let secret = options
                .secrets
                .iter()
                .find(|(k, _)| *k == i)
                .map_or_else(|| SECRET.to_owned(), |(_, s)| s.clone());
            let mut cluster = json!({
                "id": id,
                "secret": secret,
                "dead_after_ms": options.dead_after_ms.unwrap_or(2000),
                "nodes": nodes_json,
            });
            for (k, extra) in &options.cluster_extra {
                if *k == i
                    && let (Some(obj), Some(more)) = (cluster.as_object_mut(), extra.as_object())
                {
                    for (key, value) in more {
                        obj.insert(key.clone(), value.clone());
                    }
                }
            }
            if let Some(tls) = &tls {
                cluster["tls"] = json!({
                    "ca": tls.ca,
                    "cert": tls.nodes[i].0,
                    "key": tls.nodes[i].1,
                });
            } else {
                cluster["allow_plaintext"] = json!(true);
            }
            let mut config = json!({
                "version": 1,
                "settings": { "data_dir": dir.join("data") },
                "http": { "listeners": [
                    { "bind": format!("127.0.0.1:{api_port}"),
                      "roles": if options.play.contains(&i) { json!(["api", "play"]) } else { json!(["api"]) } },
                    { "bind": format!("127.0.0.1:{cluster_port}"), "roles": ["cluster"] }
                ] },
                "cluster": cluster,
            });
            for (k, extra) in &options.http_extra {
                if *k == i
                    && let (Some(obj), Some(more)) =
                        (config["http"].as_object_mut(), extra.as_object())
                {
                    for (key, value) in more {
                        obj.insert(key.clone(), value.clone());
                    }
                }
            }
            super::test_auth::add_token(&mut config);
            super::test_auth::add_user(&mut config);
            for (k, extra) in &options.extra {
                if *k == i
                    && let (Some(obj), Some(more)) = (config.as_object_mut(), extra.as_object())
                {
                    for (key, value) in more {
                        obj.insert(key.clone(), value.clone());
                    }
                }
            }
            std::fs::write(
                dir.join("gammity.json"),
                serde_json::to_string_pretty(&config).unwrap(),
            )
            .unwrap();
            let env = options
                .env
                .iter()
                .filter(|(k, _, _)| *k == i)
                .map(|(_, n, v)| (n.clone(), v.clone()))
                .collect();
            let mut node = Node {
                id,
                api_port,
                cluster_port,
                dir,
                faults,
                env,
                child: None,
            };
            node.child = Some(spawn(&node));
            nodes.push(node);
        }
        let cluster = Self { nodes, root };
        for node in &cluster.nodes {
            cluster.wait_healthy(node);
        }
        cluster
    }

    fn wait_healthy(&self, node: &Node) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if get(node.api(), "/api/v1/health", &[]).is_some_and(|r| r.status == 200) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("node {} did not start:\n{}", node.id, node.log());
    }

    /// `GET /api/v1/cluster/nodes` of node `i`.
    pub fn nodes_view(&self, i: usize) -> Value {
        get(self.nodes[i].api(), "/api/v1/cluster/nodes", &[])
            .map(|r| r.json()["data"].clone())
            .unwrap_or(Value::Null)
    }

    /// The index of the controller, once every node names the same one twice in a row a
    /// second apart (right after the start an election may still change it).
    pub fn stable_controller(&self) -> usize {
        let agreed = |c: &Self| -> Option<String> {
            let ids: Vec<Option<String>> = (0..c.nodes.len())
                .map(|i| {
                    get(c.nodes[i].api(), "/api/v1/cluster/controller", &[])
                        .and_then(|r| r.json()["data"]["id"].as_str().map(str::to_owned))
                })
                .collect();
            let first = ids.first().cloned().flatten()?;
            ids.iter()
                .all(|i| i.as_deref() == Some(first.as_str()))
                .then_some(first)
        };
        let found = std::sync::Mutex::new(None);
        self.wait_until("a stable controller", Duration::from_secs(30), |c| {
            let Some(id) = agreed(c) else {
                return false;
            };
            std::thread::sleep(Duration::from_secs(1));
            let stable = agreed(c).as_deref() == Some(id.as_str());
            *found.lock().unwrap() = Some(id);
            stable
        });
        let id = found.into_inner().unwrap().unwrap();
        self.nodes.iter().position(|n| n.id == id).unwrap()
    }

    /// The state node `observer` sees for node `target`.
    pub fn state(&self, observer: usize, target: usize) -> Option<String> {
        let id = format!("n{target}");
        self.nodes_view(observer)
            .as_array()?
            .iter()
            .find(|n| n["id"] == id.as_str())?["state"]
            .as_str()
            .map(str::to_owned)
    }

    /// Waits until `f` holds, polling every 100 ms; panics with the views after `timeout`.
    pub fn wait_until(&self, what: &str, timeout: Duration, f: impl Fn(&Self) -> bool) -> Duration {
        let started = Instant::now();
        while started.elapsed() < timeout {
            if f(self) {
                return started.elapsed();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let views: Vec<String> = (0..self.nodes.len())
            .map(|i| {
                let view = self.nodes_view(i);
                if !view.is_null() {
                    return format!("n{i}: {view}");
                }
                // A node that does not answer: the end of its log says whether it is gone.
                let log = self.nodes[i].log();
                let lines: Vec<&str> = log.lines().collect();
                let tail = lines[lines.len().saturating_sub(5)..].join("\n    ");
                format!("n{i}: does not answer; the end of its log:\n    {tail}")
            })
            .collect();
        panic!("timed out waiting for {what}:\n{}", views.join("\n"));
    }

    /// Like [`TestCluster::wait_until`], and returns the value `f` found: a condition and the
    /// value read in the same sweep (reading it again afterwards races with the cluster).
    pub fn wait_for_value<T>(
        &self,
        what: &str,
        timeout: Duration,
        f: impl Fn(&Self) -> Option<T>,
    ) -> T {
        let found = std::cell::RefCell::new(None);
        self.wait_until(what, timeout, |c| {
            let v = f(c);
            let hit = v.is_some();
            if hit {
                *found.borrow_mut() = v;
            }
            hit
        });
        found
            .into_inner()
            .expect("wait_until returned without a value")
    }

    /// Whether every node sees every other node in `state`.
    pub fn all_see(&self, state: &str) -> bool {
        let n = self.nodes.len();
        (0..n).all(|o| {
            (0..n)
                .filter(|&t| t != o)
                .all(|t| self.state(o, t).as_deref() == Some(state))
        })
    }

    /// Cuts the network between the nodes of `a` and those of `b` (both directions).
    pub fn partition(&self, a: &[usize], b: &[usize]) {
        let ids = |set: &[usize]| -> String { set.iter().map(|i| format!("n{i}\n")).collect() };
        for &i in a {
            std::fs::write(&self.nodes[i].faults, ids(b)).unwrap();
        }
        for &i in b {
            std::fs::write(&self.nodes[i].faults, ids(a)).unwrap();
        }
    }

    /// Ends every partition.
    pub fn heal(&self) {
        for node in &self.nodes {
            std::fs::write(&node.faults, "").unwrap();
        }
    }

    /// The directory of the cluster (configs, data, TLS material).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Changes the `cluster` section of node `i`'s config file: `set` keys are set, `remove`
    /// keys removed. Takes effect at the next [`TestCluster::restart`].
    pub fn edit_cluster(&self, i: usize, set: &Value, remove: &[&str]) {
        let path = self.nodes[i].config_path();
        let mut config: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let cluster = config["cluster"].as_object_mut().unwrap();
        for key in remove {
            cluster.remove(*key);
        }
        if let Some(set) = set.as_object() {
            for (k, v) in set {
                cluster.insert(k.clone(), v.clone());
            }
        }
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    }

    /// Sets the top-level keys of `set` in node `i`'s config file and makes the node read it
    /// again (SIGHUP, see [`TestCluster::reload`]).
    pub fn apply_config(&self, i: usize, set: &Value) {
        let path = self.nodes[i].config_path();
        let mut config: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        if let (Some(obj), Some(set)) = (config.as_object_mut(), set.as_object()) {
            for (k, v) in set {
                obj.insert(k.clone(), v.clone());
            }
        }
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        self.reload(i);
    }

    /// The status document of node `target` as node `observer` has it (`Null` when unknown).
    pub fn status_of(&self, observer: usize, target: usize) -> Value {
        let id = format!("n{target}");
        self.nodes_view(observer)
            .as_array()
            .and_then(|l| l.iter().find(|n| n["id"] == id.as_str()))
            .map(|n| n["status"].clone())
            .unwrap_or(Value::Null)
    }

    /// Waits until node `observer` (the controller) sees every other node `up` and the nodes
    /// `transcode` have reported their transcoding capabilities (`capacity.transcode`).
    ///
    /// A ladder is placed once and kept where it runs (a better fit appearing later does not
    /// move it, see "Transcode ladders" in `docs/cluster.md`), so a test that expects a ladder
    /// on a particular node configures it only after this: on a busy host a node can join a
    /// second after the others, and the controller would place the ladder without it.
    pub fn wait_ready_for_ladders(&self, observer: usize, transcode: &[usize]) {
        let n = self.nodes.len();
        self.wait_until(
            "every node up with its capabilities",
            Duration::from_secs(30),
            |c| {
                (0..n)
                    .filter(|&t| t != observer)
                    .all(|t| c.state(observer, t).as_deref() == Some("up"))
                    && transcode
                        .iter()
                        .all(|&t| c.status_of(observer, t)["capacity"]["transcode"].is_object())
            },
        );
    }

    /// Makes node `i` read its (possibly edited) config file again without restarting it
    /// (SIGHUP), as [`TestCluster::edit_cluster`] changes it.
    pub fn reload(&self, i: usize) {
        if let Some(child) = &self.nodes[i].child {
            let _ = Command::new("kill")
                .args(["-HUP", &child.id().to_string()])
                .status();
        }
    }

    /// Restarts node `i` with its (possibly edited) config and waits until its API answers.
    pub fn restart(&mut self, i: usize) {
        self.stop(i);
        let child = spawn(&self.nodes[i]);
        self.nodes[i].child = Some(child);
        self.wait_healthy(&self.nodes[i]);
    }

    /// Stops node `i` (kills the process).
    pub fn stop(&mut self, i: usize) {
        if let Some(mut child) = self.nodes[i].child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn(node: &Node) -> Child {
    // Appended to, so the log of a restarted node keeps its earlier runs.
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(node.dir.join("gammity.log"))
        .unwrap();
    let err = log.try_clone().unwrap();
    Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["run", "-c"])
        .arg(node.config_path())
        .envs(node.env.iter().map(|(n, v)| (n.as_str(), v.as_str())))
        .env("GAMMITY_CLUSTER_FAULTS", &node.faults)
        // `GAMMITY_TEST_RUST_LOG` raises the log level of the nodes when chasing a flaky run.
        .env(
            "RUST_LOG",
            std::env::var("GAMMITY_TEST_RUST_LOG").unwrap_or_else(|_| "info".to_owned()),
        )
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err)
        .spawn()
        .expect("spawn gammity")
}

impl Drop for TestCluster {
    fn drop(&mut self) {
        for i in 0..self.nodes.len() {
            self.stop(i);
        }
        // A failed test keeps the directory (configs and the log of every node) for the
        // post-mortem; so does every test with `GAMMITY_TEST_KEEP` set.
        if std::thread::panicking() || std::env::var_os("GAMMITY_TEST_KEEP").is_some() {
            eprintln!("cluster directory kept: {}", self.root.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
