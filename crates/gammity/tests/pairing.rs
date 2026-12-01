//! Pairing with join codes, generated secrets and rotations (task 18.6), end to end with real
//! `gammity run` processes on loopback.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use gammity_api::peer::auth::{CLUSTER, RequestFacts, SigningKeys, body_hash, new_nonce, now_ms};
use serde_json::{Value, json};
use support::cluster::{Options, SECRET, TestCluster, free_port, get, send};

/// One gammity process with a config of its own.
struct Proc {
    dir: PathBuf,
    api: SocketAddr,
    child: Option<Child>,
}

impl Proc {
    fn start(root: &Path, name: &str, mut config: Value) -> Self {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let api_port = free_port();
        config["version"] = json!(1);
        config["settings"] = json!({ "data_dir": dir.join("data") });
        let listeners = config["http"]["listeners"].as_array_mut().unwrap();
        listeners.insert(
            0,
            json!({ "bind": format!("127.0.0.1:{api_port}"), "roles": ["api"] }),
        );
        support::test_auth::add_token(&mut config);
        support::test_auth::add_user(&mut config);
        std::fs::write(
            dir.join("gammity.json"),
            serde_json::to_string_pretty(&config).unwrap(),
        )
        .unwrap();
        let mut p = Self {
            dir,
            api: SocketAddr::from(([127, 0, 0, 1], api_port)),
            child: None,
        };
        p.spawn();
        p
    }

    fn spawn(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("gammity.log"))
            .unwrap();
        let err = log.try_clone().unwrap();
        self.child = Some(
            Command::new(env!("CARGO_BIN_EXE_gammity"))
                .args(["run", "-c"])
                .arg(self.dir.join("gammity.json"))
                .env("RUST_LOG", "info")
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(err)
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if get(self.api, "/api/v1/health", &[]).is_some_and(|r| r.status == 200) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("gammity did not start: {}", self.log());
    }

    fn restart(&mut self) {
        self.stop();
        self.spawn();
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("gammity.log")).unwrap_or_default()
    }

    fn config(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join("gammity.json")).unwrap())
            .unwrap()
    }

    fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let r = send(self.api, "POST", path, Some(body), &[]).expect("answer");
        (r.status, r.json())
    }

    fn get(&self, path: &str) -> Value {
        get(self.api, path, &[]).expect("answer").json()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.stop();
    }
}

fn root(tag: &str) -> PathBuf {
    let r = std::env::temp_dir().join(format!("gammity-pairing-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&r);
    std::fs::create_dir_all(&r).unwrap();
    r
}

/// A self-signed certificate for 127.0.0.1, written as `<name>.pem` and `<name>.key`.
fn self_signed(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let c = dir.join(format!("{name}.pem"));
    let k = dir.join(format!("{name}.key"));
    std::fs::write(&c, cert.pem()).unwrap();
    std::fs::write(&k, key.serialize_pem()).unwrap();
    (c, k)
}

fn wait(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out: {what}");
}

fn node_state(p: &Proc, id: &str) -> Option<String> {
    p.get("/api/v1/cluster/nodes")["data"]
        .as_array()?
        .iter()
        .find(|n| n["id"] == id)
        .and_then(|n| n["state"].as_str().map(str::to_owned))
}

#[test]
fn two_nodes_pair_into_a_cluster_with_a_code() {
    let root = root("cluster");
    let (cpa, cpb) = (free_port(), free_port());
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{cpa}"), "roles": ["cluster"] }] },
            "cluster": {
                "id": "a", "secret": SECRET, "allow_plaintext": true, "dead_after_ms": 2000,
                "nodes": [{ "id": "a", "url": format!("http://127.0.0.1:{cpa}"), "roles": ["controller", "ingest"] }]
            }
        }),
    );
    let mut b = Proc::start(
        &root,
        "b",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{cpb}"), "roles": ["cluster"] }] } }),
    );
    // A plain HTTP cluster listener: refused unless explicitly allowed.
    let (status, body) = a.post("/api/v1/cluster/join-codes", &json!({ "node_id": "b" }));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "plaintext_listener");
    let (status, body) = a.post(
        "/api/v1/cluster/join-codes",
        &json!({ "node_id": "b", "roles": ["ingest"], "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    assert!(code.starts_with("gmj1-"));
    assert!(body["data"]["fingerprint"].is_null());
    let codes = a.get("/api/v1/pairing/codes");
    assert_eq!(codes["data"][0]["state"], "pending");
    assert!(
        !codes.to_string().contains(&code),
        "the list never shows a code"
    );

    // B also has to allow plain HTTP.
    let join = json!({ "code": code, "url": format!("http://127.0.0.1:{cpb}") });
    let (status, body) = b.post("/api/v1/cluster/join", &join);
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "insecure_refused");
    let mut join = join;
    join["allow_insecure"] = json!(true);
    let (status, body) = b.post("/api/v1/cluster/join", &join);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["node_id"], "b");
    assert_eq!(body["data"]["restart_required"], true);
    let cfg = b.config();
    assert_eq!(cfg["cluster"]["id"], "b");
    assert_eq!(cfg["cluster"]["secret"], SECRET);
    assert_eq!(cfg["cluster"]["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(a.config()["cluster"]["nodes"][1]["id"], "b");
    assert_eq!(
        a.config()["cluster"]["nodes"][1]["roles"],
        json!(["ingest"])
    );
    assert_eq!(a.get("/api/v1/pairing/codes")["data"][0]["state"], "used");

    // The code is single use: the same token again is refused, the same way as a wrong one.
    let decoded = code;
    let (status, body) = b.post("/api/v1/cluster/join", &join);
    assert_eq!(status, 409, "B is a member now: {body}");
    let raw = send(
        SocketAddr::from(([127, 0, 0, 1], cpa)),
        "POST",
        "/pair/v1/cluster",
        Some(&json!({ "code": "0000000000000000", "token": "AAAA", "node_id": "x", "url": "http://127.0.0.1:1" })),
        &[],
    )
    .unwrap();
    assert_eq!(raw.status, 403, "{}", raw.body);
    assert_eq!(raw.json()["error"]["code"], "invalid_code");

    // After a restart B is a member, and both see each other.
    b.restart();
    wait("a and b see each other up", Duration::from_secs(15), || {
        node_state(&a, "b").as_deref() == Some("up") && node_state(&b, "a").as_deref() == Some("up")
    });
    for p in [&a, &b] {
        assert!(!p.log().contains(&decoded), "a log holds the join code");
    }
    let audit = a.get("/api/v1/audit?limit=200").to_string();
    assert!(audit.contains("pairing.code_create"), "{audit}");
    assert!(audit.contains("pairing.code_used"), "{audit}");
    assert!(audit.contains("cluster.node_join"), "{audit}");
    assert!(!audit.contains(&decoded));
    let _ = std::fs::remove_dir_all(&root);
}

/// A link listener with TLS: the code carries the fingerprint, a changed certificate is
/// refused before anything is sent, the code stays pending.
#[test]
fn a_wrong_fingerprint_is_refused_and_nothing_is_sent() {
    let root = root("fp");
    let lp = free_port();
    let (cert, key) = self_signed(&root, "a");
    let a = Proc::start(
        &root,
        "a",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"],
            "tls": { "cert": cert, "key": key } }] } }),
    );
    let b = Proc::start(&root, "b", json!({ "http": { "listeners": [] } }));
    let (status, body) = a.post(
        "/api/v1/link/join-codes",
        &json!({ "url": format!("https://127.0.0.1:{lp}") }),
    );
    assert_eq!(status, 200, "{body}");
    assert!(body["data"]["fingerprint"].as_str().unwrap().contains(':'));
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    // Another certificate on the same listener (renewed or an impostor).
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let (c2, k2) = self_signed(&other, "b");
    std::fs::copy(&k2, &key).unwrap();
    std::fs::copy(&c2, &cert).unwrap();
    std::thread::sleep(Duration::from_secs(7));
    let (status, body) = b.post("/api/v1/link/join", &json!({ "code": code }));
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["error"]["code"], "fingerprint_mismatch");
    assert_eq!(
        a.get("/api/v1/pairing/codes")["data"][0]["state"],
        "pending"
    );
    assert!(b.config()["link"]["upstreams"].is_null());
    let _ = std::fs::remove_dir_all(&root);
}

fn upstream(b: &Proc) -> Value {
    b.get("/api/v1/link")["data"]["upstreams"][0].clone()
}

fn peer(a: &Proc) -> Value {
    a.get("/api/v1/link")["data"]["peers"][0].clone()
}

#[test]
fn two_servers_peer_over_the_link_with_a_code_and_rotate_the_key() {
    let root = root("link");
    let lp = free_port();
    let (cert, key) = self_signed(&root, "a");
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"],
                "tls": { "cert": cert, "key": key } }] },
            "link": { "id": "origin" }
        }),
    );
    let b = Proc::start(&root, "b", json!({ "http": { "listeners": [] } }));
    let (status, body) = a.post(
        "/api/v1/link/join-codes",
        &json!({ "url": format!("https://127.0.0.1:{lp}"), "peer_id": "edge", "streams": "all" }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    // A code is for its own kind of pairing.
    let (status, body) = b.post(
        "/api/v1/cluster/join",
        &json!({ "code": code, "url": "http://127.0.0.1:1" }),
    );
    assert!(status == 400, "{body}");
    let (status, body) = b.post("/api/v1/link/join", &json!({ "code": code }));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["upstream_id"], "origin");
    assert_eq!(body["data"]["peer_id"], "edge");
    assert_eq!(
        body["data"]["pinned"], true,
        "a self-signed certificate is pinned"
    );
    let a_key = a.config()["link"]["peers"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_up = b.config()["link"]["upstreams"][0].clone();
    assert_eq!(
        b_up["key"],
        a_key.as_str(),
        "both sides hold the generated key"
    );
    assert!(a_key.len() >= 43);
    assert!(b_up["fingerprint"].as_str().is_some());
    assert_eq!(a.config()["link"]["peers"][0]["streams"], "all");
    wait("the upstream is up", Duration::from_secs(20), || {
        upstream(&b)["state"] == "up"
    });
    // A second use of the code is refused.
    let (status, body) = b.post(
        "/api/v1/link/join",
        &json!({ "code": code, "upstream_id": "again" }),
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"]["code"], "invalid_code");

    // The publisher rotates: the subscriber picks the key up over the link and both drop the
    // old one.
    let (status, body) = a.post("/api/v1/link/peers/edge/rotate", &json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(peer(&a)["rotating"], true);
    wait(
        "the publisher's rotation finishes",
        Duration::from_secs(60),
        || peer(&a)["rotating"] == false && upstream(&b)["rotating"] == false,
    );
    let new_key = a.config()["link"]["peers"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(new_key, a_key);
    assert_eq!(b.config()["link"]["upstreams"][0]["key"], new_key.as_str());
    assert!(b.config()["link"]["upstreams"][0]["previous_key"].is_null());
    wait("still up with the new key", Duration::from_secs(20), || {
        upstream(&b)["state"] == "up"
    });

    // The subscriber rotates.
    let (status, body) = b.post("/api/v1/link/upstreams/origin/rotate", &json!({}));
    assert_eq!(status, 200, "{body}");
    wait(
        "the subscriber's rotation finishes",
        Duration::from_secs(40),
        || peer(&a)["rotating"] == false && upstream(&b)["rotating"] == false,
    );
    let third = a.config()["link"]["peers"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(third, new_key);
    assert_eq!(b.config()["link"]["upstreams"][0]["key"], third.as_str());
    for p in [&a, &b] {
        let log = p.log();
        for k in [&a_key, &new_key, &third, &code] {
            assert!(!log.contains(k.as_str()), "a log holds a key or the code");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A signed `GET /cluster/v1/status` from `n1` to `n0` with `secret`: its status.
fn status_with(cluster: &TestCluster, secret: &str) -> u16 {
    let keys = SigningKeys::single(CLUSTER, secret.as_bytes());
    let path = "/cluster/v1/status";
    let nonce = new_nonce().unwrap();
    let hash = body_hash(b"");
    let h = keys.sign_request(
        "n1",
        &RequestFacts {
            method: "GET",
            path_and_query: path,
            body_hash: &hash,
            audience: "n0",
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    get(
        cluster.nodes[0].cluster_addr(),
        path,
        &[
            ("x-gammity-node", &h.node),
            ("x-gammity-timestamp", &h.timestamp),
            ("x-gammity-nonce", &h.nonce),
            ("x-gammity-signature", &h.signature),
        ],
    )
    .unwrap()
    .status
}

fn rotation(cluster: &TestCluster, i: usize) -> Value {
    get(
        cluster.nodes[i].api(),
        "/api/v1/cluster/secret/rotation",
        &[],
    )
    .unwrap()
    .json()["data"]
        .clone()
}

fn cluster_config(cluster: &TestCluster, i: usize) -> Value {
    serde_json::from_str(&std::fs::read_to_string(cluster.nodes[i].config_path()).unwrap()).unwrap()
}

#[test]
fn the_cluster_secret_rotates_by_itself_with_a_node_restarted_midway() {
    let mut cluster = TestCluster::start("rotate18", 3, &Options::default());
    cluster.wait_until("all up", Duration::from_secs(10), |c| c.all_see("up"));
    // n2 is down when the rotation starts: the accept phase waits for it.
    cluster.stop(2);
    let r = send(
        cluster.nodes[0].api(),
        "POST",
        "/api/v1/cluster/secret/rotate",
        Some(&json!({})),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["data"]["rotation"]["phase"], "accept");
    std::thread::sleep(Duration::from_secs(5));
    let view = rotation(&cluster, 0);
    assert_eq!(view["rotation"]["phase"], "accept", "{view}");
    assert_ne!(view["rotation"]["nodes"]["n2"]["state"], "done", "{view}");
    assert_eq!(view["rotation"]["nodes"]["n1"]["state"], "done", "{view}");
    // A second start is refused while one runs.
    let again = send(
        cluster.nodes[1].api(),
        "POST",
        "/api/v1/cluster/secret/rotate",
        Some(&json!({})),
        &[],
    )
    .unwrap();
    assert_eq!(again.status, 409, "{}", again.body);
    // n2 comes back with its old config; the rotation goes on.
    cluster.restart(2);
    cluster.wait_until("the rotation is done", Duration::from_secs(60), |c| {
        rotation(c, 0)["rotation"]["phase"] == "done"
    });
    cluster.wait_until("all up on the new secret", Duration::from_secs(15), |c| {
        c.all_see("up")
    });
    let new = cluster_config(&cluster, 0)["cluster"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(new, SECRET);
    for i in 0..3 {
        let c = cluster_config(&cluster, i);
        assert_eq!(c["cluster"]["secret"], new.as_str(), "n{i}");
        assert!(c["cluster"]["previous_secret"].is_null(), "n{i}");
        assert!(c["cluster"]["next_secret"].is_null(), "n{i}");
    }
    assert_eq!(
        status_with(&cluster, SECRET),
        401,
        "the old secret is refused"
    );
    assert_eq!(status_with(&cluster, &new), 200, "the new secret works");
    for node in &cluster.nodes {
        assert!(
            !node.log().contains(&new),
            "{} logs the new secret",
            node.id
        );
    }
    // The state on the orchestrator holds no secret.
    let state = std::fs::read_to_string(
        cluster.nodes[0]
            .config_path()
            .parent()
            .unwrap()
            .join("data")
            .join("cluster")
            .join("rotation.json"),
    )
    .unwrap();
    assert!(!state.contains(&new));
}

#[test]
fn generated_secrets_and_tokens_are_returned_once() {
    let root = root("secrets");
    let a = Proc::start(&root, "a", json!({ "http": { "listeners": [] } }));
    let (status, body) = a.post("/api/v1/secrets/generate", &json!({}));
    assert_eq!(status, 200, "{body}");
    let s1 = body["data"]["secret"].as_str().unwrap().to_owned();
    assert_eq!(s1.len(), 43);
    let (_, body) = a.post("/api/v1/secrets/generate", &json!({ "format": "hex16" }));
    assert_eq!(body["data"]["secret"].as_str().unwrap().len(), 32);
    assert_ne!(
        a.post("/api/v1/secrets/generate", &json!({})).1["data"]["secret"],
        s1.as_str()
    );

    let revision = a.get("/api/v1/config")["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, body) = a.post(
        "/api/v1/tokens",
        &json!({ "role": "observer", "revision": revision }),
    );
    assert_eq!(status, 200, "{body}");
    let token = body["data"]["token"].as_str().unwrap().to_owned();
    let name = body["data"]["name"].as_str().unwrap().to_owned();
    assert_eq!(name, "token-1");
    // Only the hash is stored, and GET never shows it again.
    let cfg = a.config();
    let entry = cfg["api_tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name.as_str())
        .unwrap()
        .clone();
    assert!(!entry.to_string().contains(&token));
    assert!(!a.get("/api/v1/config").to_string().contains(&token));
    // The token works with its role.
    let bearer = format!("Bearer {token}");
    let r = get(a.api, "/api/v1/system", &[("Authorization", &bearer)]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    let r = send(
        a.api,
        "POST",
        "/api/v1/secrets/generate",
        Some(&json!({})),
        &[("Authorization", &bearer)],
    )
    .unwrap();
    assert_eq!(r.status, 403, "an observer cannot generate secrets");

    // A new link peer without a key gets a generated one, shown in the answer only.
    let current = a.get("/api/v1/config");
    let mut config = current["data"]["config"].clone();
    config["link"] = json!({ "peers": [{ "id": "edge" }] });
    let r = send(
        a.api,
        "PUT",
        "/api/v1/config",
        Some(&json!({ "config": config, "revision": current["revision"] })),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    let generated = r.json()["data"]["generated"].clone();
    assert_eq!(generated[0]["path"], "link.peers[0].key", "{generated}");
    let key = generated[0]["secret"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 43);
    assert_eq!(a.config()["link"]["peers"][0]["key"], key.as_str());
    let shown = a.get("/api/v1/config");
    assert_eq!(shown["data"]["config"]["link"]["peers"][0]["key"], "***");
    assert!(!a.log().contains(&key));
    let _ = std::fs::remove_dir_all(&root);
}
