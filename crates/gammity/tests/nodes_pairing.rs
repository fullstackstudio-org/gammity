//! Pairing writes `nodes[]` (Nodes, task 5), end to end with real `gammity run` processes on
//! loopback: `POST /nodes/codes`, `POST /nodes/join` and `POST /nodes/cluster` write new
//! entries in `nodes[]` on every side, key rotations change an entry where it is written, and
//! servers whose entries are still in the older spelling pair alongside.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{free_port, get, send};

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
    let r = std::env::temp_dir().join(format!(
        "gammity-nodes-pairing-{tag}-{}",
        std::process::id()
    ));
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

/// The entries of `nodes[]` of `relation` in a config file.
fn nodes_of(config: &Value, relation: &str) -> Vec<Value> {
    config["nodes"]
        .as_array()
        .map(|n| {
            n.iter()
                .filter(|n| n["relation"] == relation)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn ids(entries: &[Value]) -> Vec<String> {
    let mut ids: Vec<String> = entries
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

fn upstream_state(b: &Proc, id: &str) -> Value {
    b.get("/api/v1/link")["data"]["upstreams"]
        .as_array()
        .and_then(|u| u.iter().find(|u| u["id"] == id).cloned())
        .map_or(Value::Null, |u| u["state"].clone())
}

/// A downstream code made with `POST /nodes/codes` and used with `POST /nodes/join`: the
/// publisher writes a `downstream` node, the subscriber an `upstream` node with its `mirror`
/// ceiling, and a rotation of the key changes both entries where they are written.
#[test]
fn link_pairing_writes_nodes_on_both_sides() {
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
    // A grant belongs to a downstream, a policy to a neighbor.
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "downstream", "policy": { "roles": ["deliver"] } }),
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = a.post("/api/v1/nodes/codes", &json!({ "relation": "upstream" }));
    assert_eq!(status, 400, "{body}");
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "downstream", "id": "edge",
                 "url": format!("https://127.0.0.1:{lp}"), "grant": { "streams": "all" } }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["kind"], "link");
    assert_eq!(body["data"]["target"], "edge");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    // A link code takes no cluster address.
    let (status, body) = b.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "url": "http://127.0.0.1:1" }),
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = b.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "mirror": { "dvr": "proxy" } }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["kind"], "link");
    assert_eq!(body["data"]["relation"], "upstream");
    assert_eq!(body["data"]["id"], "origin");
    assert_eq!(body["data"]["upstream_id"], "origin");
    assert_eq!(body["data"]["peer_id"], "edge");
    assert_eq!(body["data"]["pinned"], true);

    let (ca, cb) = (a.config(), b.config());
    assert!(ca["link"]["peers"].is_null(), "{ca}");
    assert!(cb["link"]["upstreams"].is_null(), "{cb}");
    let down = nodes_of(&ca, "downstream");
    let up = nodes_of(&cb, "upstream");
    assert_eq!(down.len(), 1, "{ca}");
    assert_eq!(up.len(), 1, "{cb}");
    assert_eq!(down[0]["id"], "edge");
    assert_eq!(down[0]["streams"], "all");
    assert_eq!(up[0]["id"], "origin");
    assert_eq!(up[0]["peer"], "edge");
    assert_eq!(up[0]["mirror"]["dvr"], "proxy");
    assert!(up[0]["fingerprint"].is_string());
    let first = down[0]["key"].as_str().unwrap().to_owned();
    assert_eq!(up[0]["key"], first.as_str(), "both sides hold the key");
    wait("the upstream is up", Duration::from_secs(20), || {
        upstream_state(&b, "origin") == "up"
    });

    // The publisher rotates: both `nodes[]` entries end on the new key.
    let (status, body) = a.post("/api/v1/nodes/edge/rotate?relation=downstream", &json!({}));
    assert_eq!(status, 200, "{body}");
    wait("the rotation finishes", Duration::from_secs(45), || {
        let (ca, cb) = (a.config(), b.config());
        let (down, up) = (&ca["nodes"][0], &cb["nodes"][0]);
        down["key"] != first.as_str()
            && up["key"] == down["key"]
            && down["previous_key"].is_null()
            && up["previous_key"].is_null()
    });
    let (ca, cb) = (a.config(), b.config());
    assert!(ca["link"]["peers"].is_null() && cb["link"]["upstreams"].is_null());
    wait("the upstream is up again", Duration::from_secs(20), || {
        upstream_state(&b, "origin") == "up"
    });
    let audit = a.get("/api/v1/audit?limit=200").to_string();
    assert!(audit.contains("pairing.code_create"), "{audit}");
    assert!(audit.contains("link.peer_join"), "{audit}");
    let _ = std::fs::remove_dir_all(&root);
}

/// "Start a cluster here", then two joins with `POST /nodes/codes` and `POST /nodes/join`:
/// every member lists every member as a `neighbor` node, also the one only told about the
/// newest member, and a policy bound to a code reaches every member.
#[test]
fn cluster_join_writes_neighbors_on_every_member() {
    let root = root("cluster");
    let (cpa, cpb, cpc) = (free_port(), free_port(), free_port());
    let listeners = |p: u16| json!({ "listeners": [{ "bind": format!("127.0.0.1:{p}"), "roles": ["cluster"] }] });
    let mut a = Proc::start(&root, "a", json!({ "http": listeners(cpa) }));
    let mut b = Proc::start(&root, "b", json!({ "http": listeners(cpb) }));
    let mut c = Proc::start(&root, "c", json!({ "http": listeners(cpc) }));

    // Plain HTTP between the nodes is refused unless asked for.
    let start = json!({ "id": "a", "url": format!("http://127.0.0.1:{cpa}") });
    let (status, body) = a.post("/api/v1/nodes/cluster", &start);
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "plaintext_refused");
    let mut start = start;
    start["allow_plaintext"] = json!(true);
    let (status, body) = a.post("/api/v1/nodes/cluster", &start);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["kind"], "cluster");
    assert_eq!(body["data"]["relation"], "neighbor");
    assert_eq!(body["data"]["node_id"], "a");
    assert_eq!(body["data"]["restart_required"], true);
    let ca = a.config();
    let secret = ca["cluster"]["secret"].as_str().unwrap().to_owned();
    assert!(secret.len() >= 32, "a generated secret");
    assert_eq!(ca["cluster"]["id"], "a");
    assert_eq!(
        ca["cluster"]["sync"]["share"],
        json!(["epg.sources", "transcode_profiles"])
    );
    assert!(ca["cluster"]["nodes"].is_null(), "{ca}");
    let own = nodes_of(&ca, "neighbor");
    assert_eq!(ids(&own), ["a"]);
    assert!(
        own[0]["roles"]
            .as_array()
            .unwrap()
            .contains(&json!("controller"))
    );
    let (status, _) = a.post("/api/v1/nodes/cluster", &start);
    assert_eq!(status, 409, "a member starts no second cluster");
    wait("the start is recorded", Duration::from_secs(10), || {
        a.get("/api/v1/audit?limit=50")
            .to_string()
            .contains("cluster.start")
    });
    let audit = a.get("/api/v1/audit?limit=50").to_string();
    assert!(
        !audit.contains(&secret),
        "the secret is not in the audit log"
    );
    a.restart();
    wait(
        "a is the controller of its cluster",
        Duration::from_secs(30),
        || a.get("/api/v1/cluster/controller")["data"]["id"] == "a",
    );

    // C joins.
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "neighbor", "id": "c", "allow_insecure": true,
                 "policy": { "roles": ["deliver"] } }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["kind"], "cluster");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = c.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "allow_insecure": true }),
    );
    assert_eq!(
        status, 400,
        "a cluster code needs this server's address: {body}"
    );
    let (status, body) = c.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "url": format!("http://127.0.0.1:{cpc}"), "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["relation"], "neighbor");
    assert_eq!(body["data"]["id"], "c");
    assert_eq!(body["data"]["nodes"], 2);
    let cc = c.config();
    assert_eq!(cc["cluster"]["id"], "c");
    assert_eq!(cc["cluster"]["secret"], secret.as_str());
    assert!(cc["cluster"]["nodes"].is_null(), "{cc}");
    assert_eq!(ids(&nodes_of(&cc, "neighbor")), ["a", "c"]);
    assert_eq!(ids(&nodes_of(&a.config(), "neighbor")), ["a", "c"]);
    c.restart();
    wait("a and c see each other", Duration::from_secs(20), || {
        node_state(&a, "c").as_deref() == Some("up") && node_state(&c, "a").as_deref() == Some("up")
    });

    // A policy is bound on the controller: C is not the controller.
    let (status, body) = c.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "neighbor", "allow_insecure": true,
                 "policy": { "sync": { "local": ["transcode_profiles"] } } }),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "not_controller");
    // An unknown policy key is refused.
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "neighbor", "allow_insecure": true, "policy": { "fingerprint": "x" } }),
    );
    assert_eq!(status, 400, "{body}");

    // B joins with a code that carries a policy.
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "neighbor", "id": "b", "allow_insecure": true,
                 "policy": { "roles": ["deliver"], "sync": { "local": ["transcode_profiles"] } } }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = b.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "url": format!("http://127.0.0.1:{cpb}"), "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["nodes"], 3);
    let cb = b.config();
    assert!(cb["cluster"]["nodes"].is_null(), "{cb}");
    let members = nodes_of(&cb, "neighbor");
    assert_eq!(ids(&members), ["a", "b", "c"]);
    let own = members.iter().find(|n| n["id"] == "b").unwrap();
    assert_eq!(own["sync"]["local"], json!(["transcode_profiles"]), "{cb}");
    let on_a = nodes_of(&a.config(), "neighbor");
    assert_eq!(ids(&on_a), ["a", "b", "c"]);
    assert_eq!(
        on_a.iter().find(|n| n["id"] == "b").unwrap()["sync"]["local"],
        json!(["transcode_profiles"])
    );
    // C is told about B, writes it in `nodes[]`, and takes its policy from the manifest.
    wait("c lists b with its policy", Duration::from_secs(30), || {
        let cc = c.config();
        cc["cluster"]["nodes"].is_null()
            && nodes_of(&cc, "neighbor")
                .iter()
                .any(|n| n["id"] == "b" && n["sync"]["local"] == json!(["transcode_profiles"]))
    });
    b.restart();
    wait("every member sees b up", Duration::from_secs(30), || {
        node_state(&a, "b").as_deref() == Some("up")
            && node_state(&c, "b").as_deref() == Some("up")
            && node_state(&b, "a").as_deref() == Some("up")
            && node_state(&b, "c").as_deref() == Some("up")
    });
    let audit = a.get("/api/v1/audit?limit=200").to_string();
    assert!(audit.contains("cluster.node_join"), "{audit}");
    for p in [&mut a, &mut b, &mut c] {
        p.stop();
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The subscriber proposed a key and was stopped before writing it: the publisher has the new
/// key in its `downstream` node, the subscriber the old one in its `upstream` node. After the
/// restart the subscriber fetches the new key with the old one and both sides finish, in
/// `nodes[]`.
#[test]
fn a_rotation_interrupted_by_a_restart_completes_for_a_nodes_entry() {
    use gammity_api::peer::auth::{LINK, Secrets, SigningKeys};
    use gammity_api::peer::client::{Call, PeerClient};
    use gammity_api::peer::seal::Sealer;

    let root = root("restart");
    let lp = free_port();
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"] }] },
            "link": { "id": "origin" }
        }),
    );
    let mut b = Proc::start(&root, "b", json!({ "http": { "listeners": [] } }));
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "downstream", "id": "edge", "allow_insecure": true,
                 "url": format!("http://127.0.0.1:{lp}") }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = b.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let old = nodes_of(&b.config(), "upstream")[0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    b.stop();
    let new = gammity_api::secrets::generate().unwrap().to_string();
    // The proposal, as the subscriber sends it, without the subscriber writing the key.
    let sealed = Sealer::new(
        LINK,
        Secrets {
            current: old.as_bytes(),
            previous: None,
            next: None,
        },
    )
    .unwrap()
    .seal(new.as_bytes(), "link-key/edge", 0)
    .unwrap();
    let body = gammity_api::link::rotation::RotateBody {
        propose: Some(gammity_api::secrets::base64url(&sealed)),
        confirm: false,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let answer: gammity_api::link::rotation::RotateAnswer = runtime.block_on(async {
        let client = PeerClient::new(LINK, "edge", None).unwrap();
        let base = format!("http://127.0.0.1:{lp}");
        let call = Call {
            keys: std::sync::Arc::new(SigningKeys::single(LINK, old.as_bytes())),
            peer: "origin",
            base_url: &base,
            path: "/link/v1/rotate",
            limit: 16 * 1024,
            timeout: Duration::from_secs(5),
        };
        client.post_json(&call, &body).await.unwrap().0
    });
    assert!(answer.ok, "{answer:?}");
    let down = nodes_of(&a.config(), "downstream")[0].clone();
    assert_eq!(down["key"], new.as_str());
    assert_eq!(down["previous_key"], old.as_str());
    assert!(a.config()["link"]["peers"].is_null());
    b.spawn();
    wait(
        "the subscriber adopts the key after its restart and both finish",
        Duration::from_secs(60),
        || {
            let (pa, pb) = (a.config(), b.config());
            let (down, up) = (
                nodes_of(&pa, "downstream")[0].clone(),
                nodes_of(&pb, "upstream")[0].clone(),
            );
            up["key"] == new.as_str()
                && up["previous_key"].is_null()
                && down["previous_key"].is_null()
        },
    );
    let (pa, pb) = (a.config(), b.config());
    assert!(pa["link"]["peers"].is_null() && pb["link"]["upstreams"].is_null());
    let _ = std::fs::remove_dir_all(&root);
}

/// A publisher whose peers are still written in `link.peers`: a hand-written peer and one
/// paired with the older routes stay there, a peer paired with `POST /nodes/codes` goes to
/// `nodes[]` next to them, and a rotation of a peer in the older spelling finishes there.
#[test]
fn pairing_against_peers_in_the_older_spelling_works() {
    let root = root("older");
    let lp = free_port();
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"] }] },
            "link": { "id": "origin",
                      "peers": [{ "id": "manual", "key": "manual-peer-key-0123456789abcdefghijkl" }] }
        }),
    );
    let b = Proc::start(&root, "b", json!({ "http": { "listeners": [] } }));
    let url = format!("http://127.0.0.1:{lp}");
    // The older routes write the older spelling.
    let (status, body) = a.post(
        "/api/v1/link/join-codes",
        &json!({ "url": url, "peer_id": "edge-old", "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = b.post(
        "/api/v1/link/join",
        &json!({ "code": code, "upstream_id": "origin-old", "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["upstream_id"], "origin-old");
    // The Nodes routes write `nodes[]` beside them.
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "downstream", "id": "edge", "url": url, "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    // The id is taken by a peer in the older spelling.
    let (status, body) = a.post(
        "/api/v1/nodes/codes",
        &json!({ "relation": "downstream", "id": "manual", "url": url, "allow_insecure": true }),
    );
    assert_eq!(status, 409, "{body}");
    let (status, body) = b.post(
        "/api/v1/nodes/join",
        &json!({ "code": code, "id": "origin", "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");

    let (ca, cb) = (a.config(), b.config());
    let peers: Vec<&str> = ca["link"]["peers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(peers, ["manual", "edge-old"], "{ca}");
    assert_eq!(ids(&nodes_of(&ca, "downstream")), ["edge"]);
    assert_eq!(cb["link"]["upstreams"][0]["id"], "origin-old");
    assert_eq!(cb["link"]["upstreams"].as_array().unwrap().len(), 1);
    assert_eq!(ids(&nodes_of(&cb, "upstream")), ["origin"]);
    wait("both upstreams are up", Duration::from_secs(20), || {
        upstream_state(&b, "origin") == "up" && upstream_state(&b, "origin-old") == "up"
    });
    let listed = a.get("/api/v1/nodes").to_string();
    assert!(listed.contains("\"spelling\":\"link.peers\""), "{listed}");
    assert!(listed.contains("\"spelling\":\"nodes\""), "{listed}");

    // A rotation of the peer in the older spelling, started on the publisher.
    let before = ca["link"]["peers"][1]["key"].as_str().unwrap().to_owned();
    let (status, body) = a.post("/api/v1/nodes/edge-old/rotate", &json!({}));
    assert_eq!(status, 200, "{body}");
    wait(
        "the older-spelling rotation finishes",
        Duration::from_secs(45),
        || {
            let (ca, cb) = (a.config(), b.config());
            let peer = &ca["link"]["peers"][1];
            let up = &cb["link"]["upstreams"][0];
            peer["key"] != before.as_str()
                && up["key"] == peer["key"]
                && peer["previous_key"].is_null()
                && up["previous_key"].is_null()
        },
    );
    let ca = a.config();
    assert_eq!(ids(&nodes_of(&ca, "downstream")), ["edge"], "nothing moved");
    assert_eq!(ca["link"]["peers"].as_array().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&root);
}
