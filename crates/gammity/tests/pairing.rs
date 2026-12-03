//! Pairing with join codes, generated secrets and rotations (task 18.6), end to end with real
//! `gammity run` processes on loopback.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

/// The address in a code: `link.advertise` when the request names none, and a `url` of the
/// request for a cluster code, wherever it differs from the configured one.
#[test]
fn a_code_carries_the_advertised_address() {
    let root = root("advertise");
    let lp = free_port();
    let (cert, key) = self_signed(&root, "a");
    let advertise = format!("https://127.0.0.1:{lp}");
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"],
                "tls": { "cert": cert, "key": key } }] },
            "link": { "id": "origin", "advertise": advertise }
        }),
    );
    let url_of = |body: &Value| {
        gammity_api::pairing::code::JoinCode::decode(body["data"]["code"].as_str().unwrap())
            .unwrap()
            .url
    };
    // No url in the request: the one of the config. One in the request wins.
    let (status, body) = a.post("/api/v1/link/join-codes", &json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(url_of(&body), advertise);
    assert_eq!(body["data"]["url"], advertise.as_str());
    let other = format!("https://localhost:{lp}/");
    let (status, body) = a.post("/api/v1/link/join-codes", &json!({ "url": other }));
    assert_eq!(status, 200, "{body}");
    assert_eq!(url_of(&body), format!("https://localhost:{lp}"));
    // Without either, a link code cannot be made.
    let b = Proc::start(
        &root,
        "b",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{}", free_port()), "roles": ["link"] }] } }),
    );
    let (status, body) = b.post("/api/v1/link/join-codes", &json!({}));
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "url_required");

    // A cluster code: the url of the request replaces the configured one in the code.
    let cp = free_port();
    let c = Proc::start(
        &root,
        "c",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{cp}"), "roles": ["cluster"] }] },
            "cluster": {
                "id": "c", "secret": SECRET, "allow_plaintext": true,
                "nodes": [{ "id": "c", "url": format!("http://127.0.0.1:{cp}"), "roles": ["controller", "ingest"] }]
            }
        }),
    );
    let (status, body) = c.post(
        "/api/v1/cluster/join-codes",
        &json!({ "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(url_of(&body), format!("http://127.0.0.1:{cp}"));
    let (status, body) = c.post(
        "/api/v1/cluster/join-codes",
        &json!({ "allow_insecure": true, "url": format!("http://localhost:{cp}/") }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(url_of(&body), format!("http://localhost:{cp}"));
    let (status, body) = c.post(
        "/api/v1/cluster/join-codes",
        &json!({ "allow_insecure": true, "url": "10.0.0.1:8443" }),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "bad_url");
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

/// Sends a raw pairing request to `addr` with extra headers.
fn pair(addr: SocketAddr, route: &str, body: &Value, headers: &[(&str, &str)]) -> (u16, Value) {
    let r = send(
        addr,
        "POST",
        &format!("/pair/v1/{route}"),
        Some(body),
        headers,
    )
    .unwrap();
    (r.status, r.json())
}

/// Junk from many addresses is rate limited and an address sending wrong codes is locked out,
/// but neither keeps the owner of a pending code out.
#[test]
fn junk_codes_are_limited_but_never_block_a_valid_code() {
    let root = root("dos");
    let (cpa, cpb) = (free_port(), free_port());
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": {
                "trusted_proxies": ["127.0.0.1/32"],
                "listeners": [{ "bind": format!("127.0.0.1:{cpa}"), "roles": ["cluster"] }]
            },
            "cluster": {
                "id": "a", "secret": SECRET, "allow_plaintext": true,
                "nodes": [{ "id": "a", "url": format!("http://127.0.0.1:{cpa}"), "roles": ["controller"] }]
            }
        }),
    );
    let b = Proc::start(
        &root,
        "b",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{cpb}"), "roles": ["cluster"] }] } }),
    );
    let (_, body) = a.post(
        "/api/v1/cluster/join-codes",
        &json!({ "node_id": "b", "allow_insecure": true }),
    );
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let decoded = gammity_api::pairing::code::JoinCode::decode(&code).unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], cpa));
    let junk = |i: u32| json!({ "code": format!("{i:016x}"), "token": "AAAAAAAA", "node_id": "b", "url": "http://127.0.0.1:1" });
    // One address with wrong codes is locked out (the real client, from X-Forwarded-For).
    let mut statuses = Vec::new();
    for i in 0..6 {
        statuses.push(
            pair(
                addr,
                "cluster",
                &junk(i),
                &[("X-Forwarded-For", "203.0.113.7")],
            )
            .0,
        );
    }
    assert_eq!(&statuses[..5], &[403; 5], "{statuses:?}");
    let (status, body) = pair(
        addr,
        "cluster",
        &junk(9),
        &[("X-Forwarded-For", "203.0.113.7")],
    );
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["code"], "locked_out");
    // Junk from many addresses empties the global bucket of unknown codes.
    let mut limited = 0;
    for i in 0..40u32 {
        let ip = format!("198.51.100.{}", i + 1);
        let (status, body) = pair(addr, "cluster", &junk(100 + i), &[("X-Forwarded-For", &ip)]);
        if status == 429 {
            assert_eq!(body["error"]["code"], "rate_limited", "{body}");
            limited += 1;
        }
    }
    assert!(limited > 0, "the bucket of unknown codes ran empty");
    // Two wrong tokens for the pending code (from junk addresses) do not revoke it ...
    for ip in ["192.0.2.1", "192.0.2.2"] {
        let (status, _) = pair(
            addr,
            "cluster",
            &json!({ "code": decoded.id_hex(), "token": "AAAAAAAAAAAA", "node_id": "b", "url": "http://127.0.0.1:1" }),
            &[("X-Forwarded-For", ip)],
        );
        assert_eq!(status, 403);
    }
    // ... and the owner joins while the bucket is still empty.
    let (status, body) = b.post(
        "/api/v1/cluster/join",
        &json!({ "code": code, "url": format!("http://127.0.0.1:{cpb}"), "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Several redemptions of one code at the same moment: exactly one wins.
#[test]
fn a_code_redeemed_in_parallel_is_used_once() {
    let root = root("parallel");
    let lp = free_port();
    let a = Proc::start(
        &root,
        "a",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"] }] } }),
    );
    let (status, body) = a.post(
        "/api/v1/link/join-codes",
        &json!({ "url": format!("http://127.0.0.1:{lp}"), "peer_id": "edge", "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let decoded =
        gammity_api::pairing::code::JoinCode::decode(body["data"]["code"].as_str().unwrap())
            .unwrap();
    let request = json!({
        "code": decoded.id_hex(),
        "token": gammity_api::secrets::base64url(&decoded.token),
        "peer_id": "edge",
    });
    let addr = SocketAddr::from(([127, 0, 0, 1], lp));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let request = request.clone();
            std::thread::spawn(move || pair(addr, "link", &request, &[]).0)
        })
        .collect();
    let statuses: Vec<u16> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        statuses.iter().filter(|s| **s == 200).count(),
        1,
        "{statuses:?}"
    );
    // The losers are refused as an invalid (already used) code; once five refusals from this
    // address have been counted, the address lockout answers 429 instead. Both are refusals.
    assert!(
        statuses.iter().all(|s| matches!(*s, 200 | 403 | 429)),
        "{statuses:?}"
    );
    assert_eq!(a.config()["link"]["peers"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// A code made for a TLS listener and presented on a plain HTTP one is refused.
#[test]
fn a_tls_code_on_a_plaintext_listener_is_refused() {
    let root = root("plain");
    let (tls_port, plain_port) = (free_port(), free_port());
    let (cert, key) = self_signed(&root, "a");
    let a = Proc::start(
        &root,
        "a",
        json!({ "http": { "listeners": [
            { "bind": format!("127.0.0.1:{tls_port}"), "roles": ["link"], "tls": { "cert": cert, "key": key } },
            { "bind": format!("127.0.0.1:{plain_port}"), "roles": ["link"] }
        ] } }),
    );
    let (status, body) = a.post(
        "/api/v1/link/join-codes",
        &json!({ "url": format!("https://127.0.0.1:{tls_port}"), "peer_id": "edge" }),
    );
    assert_eq!(status, 200, "{body}");
    let decoded =
        gammity_api::pairing::code::JoinCode::decode(body["data"]["code"].as_str().unwrap())
            .unwrap();
    let (status, body) = pair(
        SocketAddr::from(([127, 0, 0, 1], plain_port)),
        "link",
        &json!({
            "code": decoded.id_hex(),
            "token": gammity_api::secrets::base64url(&decoded.token),
            "peer_id": "edge",
        }),
        &[],
    );
    assert_eq!(status, 403, "{body}");
    assert!(a.config()["link"]["peers"].is_null(), "no peer was added");
    let _ = std::fs::remove_dir_all(&root);
}

/// Two nodes with self-signed certificates join over TLS: each pins the other's certificate,
/// and after the restart they talk over TLS.
#[test]
fn a_cluster_joins_over_self_signed_tls_and_talks_after_the_restart() {
    let root = root("tls-cluster");
    let (cpa, cpb) = (free_port(), free_port());
    let (ca_cert, ca_key) = self_signed(&root, "a");
    let (cb_cert, cb_key) = self_signed(&root, "b");
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{cpa}"), "roles": ["cluster"],
                "tls": { "cert": ca_cert, "key": ca_key } }] },
            "cluster": {
                "id": "a", "secret": SECRET, "dead_after_ms": 2000,
                "nodes": [{ "id": "a", "url": format!("https://127.0.0.1:{cpa}"), "roles": ["controller", "ingest"] }]
            }
        }),
    );
    let mut b = Proc::start(
        &root,
        "b",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{cpb}"), "roles": ["cluster"],
            "tls": { "cert": cb_cert, "key": cb_key } }] } }),
    );
    let (status, body) = a.post("/api/v1/cluster/join-codes", &json!({ "node_id": "b" }));
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = b.post(
        "/api/v1/cluster/join",
        &json!({ "code": code, "url": format!("https://127.0.0.1:{cpb}") }),
    );
    assert_eq!(status, 200, "{body}");
    let a_nodes = a.config()["cluster"]["nodes"].clone();
    let b_nodes = b.config()["cluster"]["nodes"].clone();
    assert!(a_nodes[1]["fingerprint"].as_str().is_some(), "{a_nodes}");
    assert!(b_nodes[0]["fingerprint"].as_str().is_some(), "{b_nodes}");
    b.restart();
    wait(
        "a and b see each other up over TLS",
        Duration::from_secs(20),
        || {
            node_state(&a, "b").as_deref() == Some("up")
                && node_state(&b, "a").as_deref() == Some("up")
        },
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A member of a three-node cluster adds a node: the other member learns it by itself.
#[test]
fn a_new_member_is_told_to_the_other_nodes() {
    let cluster = TestCluster::start("join3", 2, &Options::default());
    cluster.wait_until("all up", Duration::from_secs(10), |c| c.all_see("up"));
    let root = root("join3-b");
    let cpb = free_port();
    let mut b = Proc::start(
        &root,
        "b",
        json!({ "http": { "listeners": [{ "bind": format!("127.0.0.1:{cpb}"), "roles": ["cluster"] }] } }),
    );
    let r = send(
        cluster.nodes[0].api(),
        "POST",
        "/api/v1/cluster/join-codes",
        Some(&json!({ "node_id": "nb", "roles": ["ingest"], "allow_insecure": true })),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    let code = r.json()["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = b.post(
        "/api/v1/cluster/join",
        &json!({ "code": code, "url": format!("http://127.0.0.1:{cpb}"), "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    wait("n1 lists the new node", Duration::from_secs(15), || {
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(cluster.nodes[1].config_path()).unwrap())
                .unwrap();
        cfg["cluster"]["nodes"]
            .as_array()
            .is_some_and(|n| n.iter().any(|n| n["id"] == "nb"))
    });
    b.restart();
    wait(
        "every node sees the new one up",
        Duration::from_secs(20),
        || {
            let sees = |i: usize| {
                cluster
                    .nodes_view(i)
                    .as_array()
                    .is_some_and(|n| n.iter().any(|n| n["id"] == "nb" && n["state"] == "up"))
            };
            sees(0)
                && sees(1)
                && node_state(&b, "n0").as_deref() == Some("up")
                && node_state(&b, "n1").as_deref() == Some("up")
        },
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The subscriber proposed a key and crashed before writing it: the publisher has the new
/// key, the subscriber the old one. The subscriber fetches the new key with the old one and
/// both sides finish.
#[test]
fn a_subscriber_rotation_interrupted_after_the_proposal_finishes() {
    use gammity_api::peer::auth::{LINK, Secrets, SigningKeys};
    use gammity_api::peer::client::{Call, PeerClient};
    use gammity_api::peer::seal::Sealer;

    let root = root("link-crash");
    let lp = free_port();
    let a = Proc::start(
        &root,
        "a",
        json!({
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{lp}"), "roles": ["link"] }] },
            "link": { "id": "origin" }
        }),
    );
    let b = Proc::start(&root, "b", json!({ "http": { "listeners": [] } }));
    let (_, body) = a.post(
        "/api/v1/link/join-codes",
        &json!({ "url": format!("http://127.0.0.1:{lp}"), "peer_id": "edge", "allow_insecure": true }),
    );
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let (status, body) = b.post(
        "/api/v1/link/join",
        &json!({ "code": code, "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let old = b.config()["link"]["upstreams"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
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
    assert_eq!(a.config()["link"]["peers"][0]["key"], new.as_str());
    assert_eq!(b.config()["link"]["upstreams"][0]["key"], old.as_str());
    wait(
        "the subscriber adopts the key and both finish",
        Duration::from_secs(45),
        || {
            let (pa, pb) = (a.config(), b.config());
            pb["link"]["upstreams"][0]["key"] == new.as_str()
                && pb["link"]["upstreams"][0]["previous_key"].is_null()
                && pa["link"]["peers"][0]["previous_key"].is_null()
        },
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A server-made token is a change of `api_tokens`; where that list is shared, only the
/// controller writes it. Link pairing (peers and upstreams are never shared) works on any node.
#[test]
fn new_writes_go_through_the_shared_config_gate() {
    let options = Options {
        cluster_extra: (0..3)
            .map(|i| (i, json!({ "sync": { "share": ["api_tokens"] } })))
            .collect(),
        ..Options::default()
    };
    let cluster = TestCluster::start("gate18", 3, &options);
    cluster.wait_until("all up", Duration::from_secs(10), |c| c.all_see("up"));
    let c = cluster.stable_controller();
    let o = (0..3).find(|i| *i != c).unwrap();
    let token = |i: usize| {
        let revision = get(cluster.nodes[i].api(), "/api/v1/config", &[])
            .unwrap()
            .json()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        send(
            cluster.nodes[i].api(),
            "POST",
            "/api/v1/tokens",
            Some(&json!({ "name": "ci", "role": "observer", "revision": revision })),
            &[],
        )
        .unwrap()
    };
    let r = token(o);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "not_controller", "{}", r.body);
    let r = token(c);
    assert_eq!(r.status, 200, "{}", r.body);
    cluster.wait_until(
        "the token reaches the other node",
        Duration::from_secs(10),
        |cl| {
            let cfg: Value =
                serde_json::from_str(&std::fs::read_to_string(cl.nodes[o].config_path()).unwrap())
                    .unwrap();
            cfg["api_tokens"]
                .as_array()
                .is_some_and(|t| t.iter().any(|t| t["name"] == "ci"))
        },
    );
}
