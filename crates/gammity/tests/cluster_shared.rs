//! Shared configuration through the controller (task 15.3) end to end: real `gammity run`
//! processes on loopback (`support/cluster.rs`). A change of shared config on the controller
//! reaches every node within 3 s with one config version and one audit record each; a node
//! that is not the controller refuses it with the controller's URL and still takes local
//! changes; a document that does not validate on one node leaves that node on its old config
//! with `config_out_of_sync`; a restore on the controller propagates; and an acknowledged
//! change survives the loss of the controller.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};

/// `GET path` of node `i` as JSON (`Null` when it does not answer).
fn api(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json())
        .unwrap_or(Value::Null)
}

fn controller(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/controller")["data"].clone()
}

/// The controller every node of `among` agrees on (and that says so itself).
fn agreed(c: &TestCluster, among: &[usize]) -> Option<usize> {
    let ids: BTreeSet<String> = among
        .iter()
        .map(|&i| controller(c, i)["id"].as_str().unwrap_or("").to_owned())
        .collect();
    if ids.len() != 1 {
        return None;
    }
    let id = ids.into_iter().next()?;
    let index: usize = id.strip_prefix('n')?.parse().ok()?;
    (among.contains(&index) && controller(c, index)["self"] == true).then_some(index)
}

/// The shared sync state node `i` reports.
fn shared(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/shared")["data"]["status"].clone()
}

/// The ids of the streams of node `i`'s running config.
fn streams(c: &TestCluster, i: usize) -> Vec<String> {
    api(c, i, "/api/v1/config")["data"]["config"]["streams"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|s| s["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn revision(c: &TestCluster, i: usize) -> String {
    api(c, i, "/api/v1/config")["revision"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

fn versions(c: &TestCluster, i: usize) -> Vec<Value> {
    api(c, i, "/api/v1/config/history")["data"]["versions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn audit(c: &TestCluster, i: usize) -> Vec<Value> {
    api(c, i, "/api/v1/audit?limit=200")["data"]["records"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn stream(id: &str, extra: Value) -> Value {
    let mut s = json!({
        "id": id,
        "tags": ["news"],
        "inputs": [{ "type": "file", "id": "f", "path": format!("/nonexistent/{id}.ts") }]
    });
    for (k, v) in extra.as_object().unwrap() {
        s[k] = v.clone();
    }
    s
}

/// `POST /api/v1/streams` on node `i`.
fn create_stream(c: &TestCluster, i: usize, body: &Value) -> support::cluster::Reply {
    let rev = revision(c, i);
    send(
        c.nodes[i].api(),
        "POST",
        "/api/v1/streams",
        Some(body),
        &[("If-Match", rev.as_str())],
    )
    .expect("the node answers")
}

/// Every node applied the controller's committed revision.
fn in_sync(c: &TestCluster, ctrl: usize) -> bool {
    let committed = shared(c, ctrl)["committed"].clone();
    !committed.is_null() && (0..c.nodes.len()).all(|i| shared(c, i)["applied"] == committed)
}

fn options(sync: Value, extra: &[(usize, Value)]) -> Options {
    Options {
        cluster_extra: (0..3).map(|i| (i, json!({ "sync": sync }))).collect(),
        extra: extra.to_vec(),
        ..Options::default()
    }
}

fn wait_for(c: &TestCluster, what: &str, timeout: Duration, f: impl Fn(&TestCluster) -> bool) {
    c.wait_until(what, timeout, f);
}

#[test]
fn a_shared_change_reaches_every_node_and_followers_refuse_shared_edits() {
    let c = TestCluster::start(
        "shared-basic",
        3,
        &options(json!({ "share": ["streams:tag=news"] }), &[]),
    );
    let all = [0, 1, 2];
    wait_for(&c, "a controller", Duration::from_secs(20), |c| {
        agreed(c, &all).is_some()
    });
    let ctrl = agreed(&c, &all).unwrap();
    let followers: Vec<usize> = all.iter().copied().filter(|&i| i != ctrl).collect();
    wait_for(
        &c,
        "the first shared revision everywhere",
        Duration::from_secs(15),
        |c| in_sync(c, ctrl),
    );
    let versions_before: Vec<usize> = all.iter().map(|&i| versions(&c, i).len()).collect();
    let audit_before: Vec<usize> = all.iter().map(|&i| audit(&c, i).len()).collect();

    // A shared stream created on the controller reaches every node within 3 s.
    let r = create_stream(&c, ctrl, &stream("news1", json!({})));
    assert_eq!(r.status, 200, "{}", r.body);
    let started = Instant::now();
    wait_for(
        &c,
        "the stream on every node",
        Duration::from_secs(3),
        |c| {
            all.iter()
                .all(|&i| streams(c, i).contains(&"news1".to_owned()))
        },
    );
    eprintln!("applied everywhere after {:?}", started.elapsed());
    wait_for(&c, "in sync", Duration::from_secs(3), |c| in_sync(c, ctrl));

    // One config version and one audit record each.
    std::thread::sleep(Duration::from_millis(500));
    for &i in &all {
        let v = versions(&c, i);
        assert_eq!(v.len(), versions_before[i] + 1, "node {i}: {v:#?}");
        let newest = &v[0];
        let a = audit(&c, i);
        assert_eq!(a.len(), audit_before[i] + 1, "node {i}: {a:#?}");
        if i == ctrl {
            assert_eq!(newest["source"], "api");
            assert_eq!(a[0]["actor"], "loopback");
        } else {
            assert_eq!(newest["source"], "cluster", "node {i}: {newest}");
            assert_eq!(newest["actor"], format!("cluster:n{ctrl}"));
            assert_eq!(a[0]["actor"], "cluster");
            assert_eq!(a[0]["actor_name"], format!("cluster:n{ctrl}"));
            assert_eq!(a[0]["detail"]["original_actor"], "loopback");
        }
    }

    // A follower refuses a shared edit and names the controller.
    let f = followers[0];
    let r = create_stream(&c, f, &stream("news2", json!({})));
    assert_eq!(r.status, 409, "{}", r.body);
    let body = r.json();
    assert_eq!(body["error"]["code"], "not_controller", "{body}");
    assert_eq!(body["controller"]["id"], format!("n{ctrl}"));
    assert_eq!(
        body["controller"]["api_url"],
        format!("http://127.0.0.1:{}", c.nodes[ctrl].api_port)
    );
    // A local stream (no news tag) is fine on the follower and stays there.
    let r = create_stream(&c, f, &stream("local1", json!({ "tags": [] })));
    assert_eq!(r.status, 200, "{}", r.body);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(streams(&c, f).contains(&"local1".to_owned()));
    assert!(!streams(&c, ctrl).contains(&"local1".to_owned()));

    // Restoring the controller's version from before the stream removes it everywhere.
    // Newest first: the write of news1, then the version before it.
    let before_stream = versions(&c, ctrl)[1].clone();
    let rev = revision(&c, ctrl);
    let path = format!(
        "/api/v1/config/history/{}/restore",
        before_stream["revision"].as_str().unwrap()
    );
    let r = send(
        c.nodes[ctrl].api(),
        "POST",
        &path,
        None,
        &[("If-Match", rev.as_str())],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.json()["plan"]["cluster"]["scope"],
        "cluster",
        "{}",
        r.body
    );
    wait_for(
        &c,
        "the restore on every node",
        Duration::from_secs(3),
        |c| {
            all.iter()
                .all(|&i| !streams(c, i).contains(&"news1".to_owned()))
        },
    );
    // The follower's own stream survives the restore of shared keys.
    assert!(streams(&c, f).contains(&"local1".to_owned()));
}

#[test]
fn a_document_that_does_not_validate_on_one_node_leaves_it_on_its_old_config() {
    // Streams are shared, EPG sources are local. Every node starts with the source "guide";
    // one follower then removes it (a local change), so a shared stream that names it does
    // not validate there.
    let source = json!({ "epg": { "sources": [{ "id": "guide", "type": "xmltv", "path": "/nonexistent/guide.xml" }] } });
    let c = TestCluster::start(
        "shared-invalid",
        3,
        &options(
            json!({ "share": ["streams"] }),
            &[
                (0, source.clone()),
                (1, source.clone()),
                (2, source.clone()),
            ],
        ),
    );
    let all = [0, 1, 2];
    wait_for(&c, "a controller", Duration::from_secs(20), |c| {
        agreed(c, &all).is_some()
    });
    let ctrl = agreed(&c, &all).unwrap();
    wait_for(&c, "in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    let followers: Vec<usize> = all.iter().copied().filter(|&i| i != ctrl).collect();
    let (odd, other) = (followers[0], followers[1]);

    // The local change on the odd node: no EPG source.
    let view = api(&c, odd, "/api/v1/config");
    let mut config = view["data"]["config"].clone();
    config.as_object_mut().unwrap().remove("epg");
    config["revision"] = view["revision"].clone();
    let r = send(
        c.nodes[odd].api(),
        "PUT",
        "/api/v1/config",
        Some(&config),
        &[],
    )
    .unwrap();
    assert_eq!(
        r.status, 200,
        "a local change works on a follower: {}",
        r.body
    );
    let versions_before = versions(&c, odd).len();
    let config_before = api(&c, odd, "/api/v1/config")["data"]["config"].clone();

    let r = create_stream(
        &c,
        ctrl,
        &stream(
            "guided",
            json!({ "epg": { "source": "guide", "channel": "c1" } }),
        ),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(
        &c,
        "the stream on the other follower",
        Duration::from_secs(3),
        |c| streams(c, other).contains(&"guided".to_owned()),
    );
    wait_for(
        &c,
        "the odd node out of sync",
        Duration::from_secs(5),
        |c| shared(c, odd)["out_of_sync"] == true,
    );
    // Nothing of the refused document was applied.
    assert_eq!(
        api(&c, odd, "/api/v1/config")["data"]["config"],
        config_before
    );
    assert_eq!(versions(&c, odd).len(), versions_before);
    let status = shared(&c, odd);
    assert!(status["problems"].to_string().contains("guide"), "{status}");
    // The controller sees the flag in the odd node's status.
    wait_for(
        &c,
        "the flag at the controller",
        Duration::from_secs(3),
        |c| {
            api(c, ctrl, "/api/v1/cluster/nodes")["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| {
                    n["id"] == format!("n{odd}") && n["status"]["shared"]["out_of_sync"] == true
                })
        },
    );
    // A local change that makes the document valid brings the node in sync.
    let view = api(&c, odd, "/api/v1/config");
    let mut config = view["data"]["config"].clone();
    config["epg"] = source["epg"].clone();
    config["revision"] = view["revision"].clone();
    let r = send(
        c.nodes[odd].api(),
        "PUT",
        "/api/v1/config",
        Some(&config),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(
        &c,
        "the odd node in sync again",
        Duration::from_secs(5),
        |c| {
            shared(c, odd)["out_of_sync"] == false && streams(c, odd).contains(&"guided".to_owned())
        },
    );
}

#[test]
fn an_acknowledged_change_survives_the_loss_of_the_controller() {
    let mut c = TestCluster::start(
        "shared-failover",
        3,
        &options(json!({ "share": ["streams"] }), &[]),
    );
    let all = [0, 1, 2];
    wait_for(&c, "a controller", Duration::from_secs(20), |c| {
        agreed(c, &all).is_some()
    });
    let ctrl = agreed(&c, &all).unwrap();
    wait_for(&c, "in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    let r = create_stream(&c, ctrl, &stream("kept", json!({})));
    assert_eq!(r.status, 200, "{}", r.body);
    // Kill the controller right after the acknowledgement.
    c.stop(ctrl);
    let rest: Vec<usize> = all.iter().copied().filter(|&i| i != ctrl).collect();
    wait_for(&c, "a new controller", Duration::from_secs(20), |c| {
        agreed(c, &rest).is_some()
    });
    let next = agreed(&c, &rest).unwrap();
    wait_for(
        &c,
        "the acknowledged stream on the survivors",
        Duration::from_secs(10),
        |c| {
            rest.iter()
                .all(|&i| streams(c, i).contains(&"kept".to_owned()))
        },
    );
    // The new controller takes changes; the old one catches up when it returns.
    let r = loop {
        let r = create_stream(&c, next, &stream("after", json!({})));
        if r.status != 503 {
            break r;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(r.status, 200, "{}", r.body);
    c.restart(ctrl);
    wait_for(
        &c,
        "every node with both streams",
        Duration::from_secs(15),
        |c| {
            all.iter().all(|&i| {
                let s = streams(c, i);
                s.contains(&"kept".to_owned()) && s.contains(&"after".to_owned())
            })
        },
    );
}
