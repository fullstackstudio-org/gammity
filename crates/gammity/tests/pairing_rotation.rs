//! The automatic rotation of the cluster key (task 18.6, reworked), end to end with the
//! cluster harness: "Rotate now" on a node that is not the controller is forwarded to it, the
//! rotated key lives in each node's state (never in the config, never in a log), a node that was
//! down catches up during the grace period, the old key is refused once the grace period is
//! over, and a node locked out by a rotation that dropped the old key at once joins again with
//! a re-join code.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use gammity_api::peer::auth::{CLUSTER, RequestFacts, SigningKeys, body_hash, new_nonce, now_ms};
use serde_json::{Value, json};
use support::cluster::{Options, SECRET, TestCluster, get, send};

/// The grace period of the test (the default is 7 days).
const GRACE_MS: &str = "20000";

/// A signed `GET /cluster/v1/status` from `from` to `to` with `secret`: its HTTP status.
fn status_with(cluster: &TestCluster, from: usize, to: usize, secret: &str) -> u16 {
    let keys = SigningKeys::single(CLUSTER, secret.as_bytes());
    let path = "/cluster/v1/status";
    let nonce = new_nonce().unwrap();
    let hash = body_hash(b"");
    let h = keys.sign_request(
        &format!("n{from}"),
        &RequestFacts {
            method: "GET",
            path_and_query: path,
            body_hash: &hash,
            audience: &format!("n{to}"),
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    get(
        cluster.nodes[to].cluster_addr(),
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

fn view(cluster: &TestCluster, i: usize) -> Value {
    get(
        cluster.nodes[i].api(),
        "/api/v1/cluster/secret/rotation",
        &[],
    )
    .map(|r| r.json()["data"].clone())
    .unwrap_or(Value::Null)
}

fn post(cluster: &TestCluster, i: usize, path: &str, body: &Value) -> (u16, Value) {
    let Some(r) = send(cluster.nodes[i].api(), "POST", path, Some(body), &[]) else {
        let log = cluster.nodes[i].log();
        let tail: Vec<&str> = log.lines().rev().take(40).collect();
        panic!("no answer from n{i} to {path}: {}", tail.join("\n"));
    };
    (r.status, r.json())
}

fn epoch(cluster: &TestCluster, i: usize) -> u64 {
    view(cluster, i)["epoch"].as_u64().unwrap_or(0)
}

fn data(cluster: &TestCluster, i: usize, file: &str) -> std::path::PathBuf {
    cluster.nodes[i]
        .config_path()
        .parent()
        .unwrap()
        .join("data/cluster")
        .join(file)
}

/// The key node `i` signs with, read from its key ring (the test's view of the state file).
fn current_key(cluster: &TestCluster, i: usize) -> String {
    let ring: Value =
        serde_json::from_str(&std::fs::read_to_string(data(cluster, i, "keyring.json")).unwrap())
            .unwrap();
    ring["current"]["secret"].as_str().unwrap().to_owned()
}

#[test]
fn the_cluster_key_rotates_by_itself_and_nodes_catch_up() {
    let options = Options {
        env: (0..3)
            .map(|i| {
                (
                    i,
                    "GAMMITY_TEST_KEY_GRACE_MS".to_owned(),
                    GRACE_MS.to_owned(),
                )
            })
            .collect(),
        ..Options::default()
    };
    let mut cluster = TestCluster::start("keyrot", 3, &options);
    cluster.wait_until("all up", Duration::from_secs(15), |c| c.all_see("up"));
    let c = cluster.stable_controller();
    let others: Vec<usize> = (0..3).filter(|i| *i != c).collect();
    let (o, d) = (others[0], others[1]);
    let v = view(&cluster, o);
    assert_eq!(v["automatic"], true, "{v}");
    assert_eq!(v["epoch"], 0, "{v}");
    assert_eq!(v["rotator"], format!("n{c}"), "{v}");

    // "Rotate now" on a node that is not the controller is forwarded; a node that is down
    // does not hold the rotation up.
    cluster.stop(d);
    cluster.wait_until("d is down", Duration::from_secs(15), |cl| {
        cl.state(c, d).as_deref() == Some("down")
    });
    let (status, body) = post(&cluster, o, "/api/v1/cluster/secret/rotate", &json!({}));
    assert_eq!(status, 200, "{body}");
    cluster.wait_until("the rotation is done", Duration::from_secs(60), |cl| {
        view(cl, c)["rotation"]["phase"] == "done"
    });
    let rotated = epoch(&cluster, c);
    assert!(rotated > 0);
    cluster.wait_until("o signs with the new key", Duration::from_secs(10), |cl| {
        epoch(cl, o) == rotated
    });
    let v = view(&cluster, c);
    assert_eq!(
        v["rotation"]["catching_up"],
        json!([format!("n{d}")]),
        "{v}"
    );
    assert_eq!(v["rotation"]["reason"], "manual", "{v}");
    let key = current_key(&cluster, c);
    assert_ne!(key, SECRET);
    assert_eq!(current_key(&cluster, o), key);
    // The config keeps the bootstrap secret; the state files are private.
    for i in [c, o] {
        let cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(cluster.nodes[i].config_path()).unwrap())
                .unwrap();
        assert_eq!(cfg["cluster"]["secret"], SECRET, "n{i}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(data(&cluster, i, "keyring.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "n{i}");
        }
    }
    let record = std::fs::read_to_string(data(&cluster, c, "key-rotation.json")).unwrap();
    assert!(!record.contains(&key), "the rotation record holds no key");
    // Both keys work during the grace period.
    assert_eq!(status_with(&cluster, o, c, &key), 200);
    assert_eq!(status_with(&cluster, o, c, SECRET), 200);

    // The node that was down signs with the old key, is accepted during the grace period and
    // fetches the current key by itself.
    cluster.restart(d);
    cluster.wait_until("d caught up", Duration::from_secs(20), |cl| {
        epoch(cl, d) == rotated
    });
    cluster.wait_until("all up on the new key", Duration::from_secs(15), |cl| {
        cl.all_see("up")
    });
    assert_eq!(current_key(&cluster, d), key);

    // After the grace period the old key is refused.
    cluster.wait_until("the old key expires", Duration::from_secs(40), |cl| {
        status_with(cl, o, c, SECRET) == 401
    });
    assert_eq!(status_with(&cluster, o, c, &key), 200);

    // A rotation that drops the old key at once (it may have leaked) locks out a node that
    // is down; it joins again with a re-join code, in one step on each side.
    cluster.stop(d);
    cluster.wait_until("d is down again", Duration::from_secs(15), |cl| {
        cl.state(c, d).as_deref() == Some("down")
    });
    let (status, body) = post(
        &cluster,
        c,
        "/api/v1/cluster/secret/rotate",
        &json!({ "revoke_previous": true }),
    );
    assert_eq!(status, 200, "{body}");
    cluster.wait_until(
        "the revoking rotation is done",
        Duration::from_secs(60),
        |cl| view(cl, c)["rotation"]["phase"] == "done" && epoch(cl, c) > rotated,
    );
    let newest = current_key(&cluster, c);
    assert_eq!(
        status_with(&cluster, o, c, &key),
        401,
        "the old key is dropped at once"
    );
    cluster.restart(d);
    cluster.wait_until("d is locked out", Duration::from_secs(20), |cl| {
        view(cl, d)["locked_out"] == true
    });
    cluster.wait_until("c lists d to join again", Duration::from_secs(20), |cl| {
        view(cl, c)["needs_rejoin"] == json!([format!("n{d}")])
    });
    let (status, body) = post(
        &cluster,
        c,
        "/api/v1/cluster/join-codes",
        &json!({ "node_id": format!("n{d}"), "rejoin": true, "allow_insecure": true }),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["data"]["code"].as_str().unwrap().to_owned();
    let url = format!("http://{}", cluster.nodes[d].cluster_addr());
    let (status, body) = post(
        &cluster,
        d,
        "/api/v1/cluster/join",
        &json!({ "code": code, "url": url, "allow_insecure": true, "rejoin": true }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["restart_required"], false, "{body}");
    cluster.wait_until("all up after the re-join", Duration::from_secs(20), |cl| {
        cl.all_see("up")
    });
    // d starts a fresh epoch from its new configured secret (the key in use) and fetches
    // the epoch from the others; either way it signs with the newest key.
    cluster.wait_until(
        "d signs with the newest key",
        Duration::from_secs(20),
        |cl| status_with(cl, d, c, &newest) == 200 && view(cl, d)["locked_out"] == false,
    );

    for node in &cluster.nodes {
        let log = node.log();
        assert!(
            !log.contains(&key) && !log.contains(&newest),
            "{} logs a key",
            node.id
        );
    }
}
