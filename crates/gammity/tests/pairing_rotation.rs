//! The rotation of the cluster secret run by the controller (task 18.6), end to end: only the
//! controller starts one, a node in another rotation blocks the start, a node restarted midway
//! catches up, an abort, and skipping nodes (refused while a skipped node holds a foreign
//! `next_secret`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use gammity_api::peer::auth::{CLUSTER, RequestFacts, SigningKeys, body_hash, new_nonce, now_ms};
use serde_json::{Value, json};
use support::cluster::{Options, SECRET, TestCluster, get, send};

/// A secret of another rotation (test value only).
const FOREIGN: &str = "a-foreign-next-secret-0123456789abcdef";

/// A signed `GET /cluster/v1/status` from `from` to `to` with `secret`: its status.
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
    .unwrap()
    .json()["data"]
        .clone()
}

fn post(cluster: &TestCluster, i: usize, path: &str) -> (u16, Value) {
    let Some(r) = send(cluster.nodes[i].api(), "POST", path, Some(&json!({})), &[]) else {
        let log = cluster.nodes[i].log();
        let tail: Vec<&str> = log.lines().rev().take(40).collect();
        panic!("no answer from n{i} to {path}: {}", tail.join("\n"));
    };
    (r.status, r.json())
}

fn config(cluster: &TestCluster, i: usize) -> Value {
    serde_json::from_str(&std::fs::read_to_string(cluster.nodes[i].config_path()).unwrap()).unwrap()
}

fn phase(cluster: &TestCluster, c: usize) -> String {
    view(cluster, c)["rotation"]["phase"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn controller(cluster: &TestCluster) -> usize {
    cluster.stable_controller()
}

#[test]
fn the_controller_rotates_the_secret_and_nodes_catch_up() {
    let options = Options {
        env: (0..3)
            .map(|i| {
                (
                    i,
                    "GAMMITY_TEST_ROTATION_FORCE_AFTER_MS".to_owned(),
                    "3000".to_owned(),
                )
            })
            .collect(),
        ..Options::default()
    };
    let mut cluster = TestCluster::start("rotate18", 3, &options);
    cluster.wait_until("all up", Duration::from_secs(10), |c| c.all_see("up"));
    let c = controller(&cluster);
    let others: Vec<usize> = (0..3).filter(|i| *i != c).collect();
    let (o, d) = (others[0], others[1]);

    // Only the controller starts a rotation.
    let (status, body) = post(&cluster, o, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 409, "{body}");
    assert!(body.to_string().contains("controller"), "{body}");
    assert_eq!(view(&cluster, o)["can_start"], false);

    // A node in another rotation (a foreign next_secret) blocks the start until it is reset.
    cluster.edit_cluster(d, &json!({ "next_secret": FOREIGN }), &[]);
    cluster.restart(d);
    cluster.wait_until("up with a next secret", Duration::from_secs(10), |c| {
        c.all_see("up")
    });
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 409, "{body}");
    assert!(
        body.to_string().contains("another secret rotation"),
        "{body}"
    );
    assert_eq!(view(&cluster, d)["can_reset"], true);
    let (status, body) = post(&cluster, d, "/api/v1/cluster/secret/rotation/reset");
    assert_eq!(status, 200, "{body}");
    assert!(config(&cluster, d)["cluster"]["next_secret"].is_null());

    // A node that is down when the rotation starts catches up after a restart.
    cluster.stop(d);
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["rotation"]["phase"], "accept");
    std::thread::sleep(Duration::from_secs(5));
    let v = view(&cluster, c);
    assert_eq!(v["rotation"]["phase"], "accept", "{v}");
    assert_ne!(
        v["rotation"]["nodes"][&format!("n{d}")]["state"],
        "done",
        "{v}"
    );
    assert_eq!(
        v["rotation"]["nodes"][&format!("n{o}")]["state"],
        "done",
        "{v}"
    );
    let (status, _) = post(&cluster, c, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 409, "a second start is refused while one runs");
    cluster.restart(d);
    cluster.wait_until("the rotation is done", Duration::from_secs(60), |cl| {
        phase(cl, c) == "done"
    });
    cluster.wait_until("all up on the new secret", Duration::from_secs(15), |cl| {
        cl.all_see("up")
    });
    let new = config(&cluster, c)["cluster"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(new, SECRET);
    for i in 0..3 {
        let cfg = config(&cluster, i);
        assert_eq!(cfg["cluster"]["secret"], new.as_str(), "n{i}");
        assert!(cfg["cluster"]["previous_secret"].is_null(), "n{i}");
        assert!(cfg["cluster"]["next_secret"].is_null(), "n{i}");
    }
    assert_eq!(
        status_with(&cluster, o, c, SECRET),
        401,
        "the old secret is refused"
    );
    assert_eq!(
        status_with(&cluster, o, c, &new),
        200,
        "the new secret works"
    );
    let state = std::fs::read_to_string(
        cluster.nodes[c]
            .config_path()
            .parent()
            .unwrap()
            .join("data/cluster/rotation.json"),
    )
    .unwrap();
    assert!(!state.contains(&new), "the state file holds no secret");

    // An abort during the accept phase: every node drops the next secret again, the node that
    // was down too once it is back.
    cluster.stop(d);
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 200, "{body}");
    std::thread::sleep(Duration::from_secs(3));
    let r = send(
        cluster.nodes[c].api(),
        "DELETE",
        "/api/v1/cluster/secret/rotation",
        None,
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    cluster.restart(d);
    cluster.wait_until("the rotation is aborted", Duration::from_secs(30), |cl| {
        phase(cl, c) == "aborted"
    });
    for i in 0..3 {
        let cfg = config(&cluster, i);
        assert!(cfg["cluster"]["next_secret"].is_null(), "n{i}");
        assert_eq!(cfg["cluster"]["secret"], new.as_str(), "n{i}");
    }
    cluster.wait_until("all up after the abort", Duration::from_secs(15), |cl| {
        cl.all_see("up")
    });

    // A node that holds another rotation's secret is not skipped; after a reset it catches up.
    cluster.stop(d);
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 200, "{body}");
    cluster.edit_cluster(d, &json!({ "next_secret": FOREIGN }), &[]);
    cluster.restart(d);
    cluster.wait_until(
        "the node refuses the accept",
        Duration::from_secs(15),
        |cl| view(cl, c)["rotation"]["nodes"][&format!("n{d}")]["state"] == "failed",
    );
    std::thread::sleep(Duration::from_secs(3));
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotation/force");
    assert_eq!(status, 409, "{body}");
    assert!(body.to_string().contains("another rotation"), "{body}");
    let (status, body) = post(&cluster, d, "/api/v1/cluster/secret/rotation/reset");
    assert_eq!(status, 200, "{body}");
    cluster.wait_until("done after the reset", Duration::from_secs(60), |cl| {
        phase(cl, c) == "done"
    });
    let newer = config(&cluster, c)["cluster"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(newer, new);
    assert_eq!(config(&cluster, d)["cluster"]["secret"], newer.as_str());

    // Skipping a node that is down: the rotation finishes without it.
    cluster.stop(d);
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotate");
    assert_eq!(status, 200, "{body}");
    std::thread::sleep(Duration::from_secs(4));
    let (status, body) = post(&cluster, c, "/api/v1/cluster/secret/rotation/force");
    assert_eq!(status, 200, "{body}");
    cluster.wait_until(
        "done without the skipped node",
        Duration::from_secs(60),
        |cl| phase(cl, c) == "done",
    );
    let v = view(&cluster, c);
    assert_eq!(v["rotation"]["skipped"], json!([format!("n{d}")]), "{v}");
    for node in &cluster.nodes {
        let log = node.log();
        assert!(
            !log.contains(&new) && !log.contains(&newer),
            "{} logs a secret",
            node.id
        );
    }
}
