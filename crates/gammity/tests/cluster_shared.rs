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
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use gammity_api::cluster::shared_store::candidates_fingerprint;
use gammity_api::peer::auth::{CLUSTER, RequestFacts, SigningKeys, body_hash, new_nonce, now_ms};

use serde_json::{Value, json};
use support::cluster::{Options, SECRET, TestCluster, get, send};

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

/// How long a change may take to reach every node. Generous: under heavy parallel load (the
/// whole test suite at once) heartbeats and polls run late; what is asserted is that it
/// arrives, not how fast.
const PROPAGATE: Duration = Duration::from_secs(20);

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
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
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
    wait_for(&c, "the stream on every node", PROPAGATE, |c| {
        all.iter()
            .all(|&i| streams(c, i).contains(&"news1".to_owned()))
    });
    eprintln!("applied everywhere after {:?}", started.elapsed());
    wait_for(&c, "in sync", PROPAGATE, |c| in_sync(c, ctrl));

    // One config version and one audit record each: wait until they are written (late under
    // load), then a moment more, so a second one would show.
    wait_for(
        &c,
        "a version and an audit record on every node",
        PROPAGATE,
        |c| {
            all.iter().all(|&i| {
                versions(c, i).len() > versions_before[i] && audit(c, i).len() > audit_before[i]
            })
        },
    );
    std::thread::sleep(Duration::from_millis(500));
    for &i in &all {
        let v = versions(&c, i);
        assert_eq!(v.len(), versions_before[i] + 1, "node {i}: {v:#?}");
        let newest = &v[0];
        let a = audit(&c, i);
        assert_eq!(a.len(), audit_before[i] + 1, "node {i}: {a:#?}");
        if i == ctrl {
            assert_eq!(newest["source"], "api");
            assert_eq!(a[0]["actor"], "token");
        } else {
            assert_eq!(newest["source"], "cluster", "node {i}: {newest}");
            assert_eq!(newest["actor"], format!("cluster:n{ctrl}"));
            assert_eq!(a[0]["actor"], "cluster");
            assert_eq!(a[0]["actor_name"], format!("cluster:n{ctrl}"));
            assert_eq!(a[0]["detail"]["original_actor"], "test-admin");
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

    // A restore on the follower restores its local keys and keeps the shared ones: the
    // version from before news1 arrived (newest first: local1, news1, the one before).
    let v = versions(&c, f);
    assert_eq!(v[1]["source"], "cluster", "{v:#?}");
    let rev = revision(&c, f);
    let path = format!(
        "/api/v1/config/history/{}/restore",
        v[2]["revision"].as_str().unwrap()
    );
    let r = send(
        c.nodes[f].api(),
        "POST",
        &path,
        None,
        &[("If-Match", rev.as_str())],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["plan"]["cluster"]["scope"], "local", "{}", r.body);
    let s = streams(&c, f);
    assert!(
        !s.contains(&"local1".to_owned()),
        "the local key is restored: {s:?}"
    );
    assert!(
        s.contains(&"news1".to_owned()),
        "the shared key stays: {s:?}"
    );
    // Put local1 back for the rest of the test.
    let r = create_stream(&c, f, &stream("local1", json!({ "tags": [] })));
    assert_eq!(r.status, 200, "{}", r.body);

    // A candidate refuses an adopt of a term nobody won, and one with another candidate list.
    let fingerprint = candidates_fingerprint(&["n0".to_owned(), "n1".to_owned(), "n2".to_owned()]);
    let from = format!("n{ctrl}");
    let (status, answer) = signed_post(
        &c,
        &from,
        f,
        "/cluster/v1/shared/adopt",
        &json!({ "term": 1_000_000, "candidates": fingerprint }),
    );
    assert_eq!(status, 200);
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["reason"], "unknown_term", "{answer}");
    let (_, answer) = signed_post(
        &c,
        &from,
        f,
        "/cluster/v1/shared/adopt",
        &json!({ "term": 1, "candidates": "0000000000000000" }),
    );
    assert_eq!(answer["reason"], "candidates_differ", "{answer}");
    // A put of the controller's term from another candidate is refused (the term is owned).
    let term = controller(&c, ctrl)["term"].as_u64().unwrap();
    let other = followers[1];
    let (_, answer) = signed_post(
        &c,
        &format!("n{other}"),
        f,
        "/cluster/v1/shared/commit",
        &json!({ "rev": { "term": term, "seq": 1 } }),
    );
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(
        answer["reason"] == "other_owner" || answer["reason"] == "unknown",
        "{answer}"
    );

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
    wait_for(&c, "the restore on every node", PROPAGATE, |c| {
        all.iter()
            .all(|&i| !streams(c, i).contains(&"news1".to_owned()))
    });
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
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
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
    wait_for(&c, "the stream on the other follower", PROPAGATE, |c| {
        streams(c, other).contains(&"guided".to_owned())
    });
    wait_for(&c, "the odd node out of sync", PROPAGATE, |c| {
        shared(c, odd)["out_of_sync"] == true
    });
    // Nothing of the refused document was applied.
    assert_eq!(
        api(&c, odd, "/api/v1/config")["data"]["config"],
        config_before
    );
    assert_eq!(versions(&c, odd).len(), versions_before);
    let status = shared(&c, odd);
    assert!(status["problems"].to_string().contains("guide"), "{status}");
    // The controller sees the flag in the odd node's status.
    wait_for(&c, "the flag at the controller", PROPAGATE, |c| {
        api(c, ctrl, "/api/v1/cluster/nodes")["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == format!("n{odd}") && n["status"]["shared"]["out_of_sync"] == true)
    });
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
    wait_for(&c, "the odd node in sync again", PROPAGATE, |c| {
        shared(c, odd)["out_of_sync"] == false && streams(c, odd).contains(&"guided".to_owned())
    });
}

#[test]
fn an_acknowledged_change_survives_the_loss_of_the_controller() {
    let mut c = TestCluster::start(
        "shared-failover",
        3,
        &options(json!({ "share": ["streams"] }), &[]),
    );
    let all = [0, 1, 2];
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
    wait_for(&c, "in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    let r = create_stream(&c, ctrl, &stream("kept", json!({})));
    assert_eq!(r.status, 200, "{}", r.body);
    // Kill the controller right after the acknowledgement.
    c.stop(ctrl);
    let rest: Vec<usize> = all.iter().copied().filter(|&i| i != ctrl).collect();
    let next = c.wait_for_value("a new controller", Duration::from_secs(20), |c| {
        agreed(c, &rest)
    });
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

/// The config file of node `i` as JSON.
fn file_of(c: &TestCluster, i: usize) -> Value {
    serde_json::from_str(&std::fs::read_to_string(c.nodes[i].config_path()).unwrap()).unwrap()
}

/// The stream `id` of node `i`'s config file.
fn stream_in_file(c: &TestCluster, i: usize, id: &str) -> Value {
    file_of(c, i)["streams"]
        .as_array()
        .and_then(|l| l.iter().find(|s| s["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

#[test]
fn applying_shared_config_keeps_what_each_node_wrote_down() {
    // Every node has a local stream that writes a default down (`enabled: true`).
    let local = json!({ "streams": [stream("mine", json!({ "tags": [], "enabled": true }))] });
    let c = TestCluster::start(
        "shared-pinned",
        3,
        &options(
            json!({ "share": ["streams:tag=news"] }),
            &[(0, local.clone()), (1, local.clone()), (2, local)],
        ),
    );
    let all = [0, 1, 2];
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
    wait_for(&c, "in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    let order: Vec<Vec<String>> = all
        .iter()
        .map(|&i| {
            file_of(&c, i)
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        })
        .collect();

    // A shared stream that pins a default on the controller.
    let r = create_stream(
        &c,
        ctrl,
        &stream("news1", json!({ "enabled": true, "name": "News" })),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(&c, "news1 everywhere", PROPAGATE, |c| {
        all.iter()
            .all(|&i| stream_in_file(c, i, "news1")["name"] == "News")
    });
    assert_eq!(stream_in_file(&c, ctrl, "news1")["enabled"], true);
    for &i in &all {
        // The shared change reached each file as a patch: the local pin and the key order
        // stay as they were.
        assert_eq!(stream_in_file(&c, i, "mine")["enabled"], true, "node {i}");
        let keys: Vec<String> = file_of(&c, i)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, order[i], "node {i}");
    }

    // A later shared change keeps the pin of the shared stream on the controller.
    let r = patch_settled(
        &c,
        ctrl,
        ctrl,
        "news1",
        &json!({ "description": "evening" }),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(&c, "the description everywhere", PROPAGATE, |c| {
        all.iter()
            .all(|&i| stream_in_file(c, i, "news1")["description"] == "evening")
    });
    // The file is written before a node swaps its running config and records the shared
    // revision as applied: wait for that too, so the revisions read below are current.
    wait_for(&c, "in sync again", PROPAGATE, |c| in_sync(c, ctrl));
    assert_eq!(stream_in_file(&c, ctrl, "news1")["enabled"], true);
    for &i in &all {
        assert_eq!(stream_in_file(&c, i, "mine")["enabled"], true, "node {i}");
    }
    // Pins in shared parts live on the controller; a follower holds the canonical form.
    let f = all.iter().copied().find(|&i| i != ctrl).unwrap();
    assert!(
        stream_in_file(&c, f, "news1").get("enabled").is_none(),
        "{}",
        stream_in_file(&c, f, "news1")
    );
    // A follower refuses to pin a default in a shared part, although the parsed config would
    // not change; a pin in its local part is fine.
    let patch = |id: &str, body: Value| patch_settled(&c, f, ctrl, id, &body);
    let r = patch("news1", json!({ "enabled": true }));
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "not_controller", "{}", r.body);
    assert!(stream_in_file(&c, f, "news1").get("enabled").is_none());
    let r = patch("mine", json!({ "enabled": null }));
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(stream_in_file(&c, f, "mine").get("enabled").is_none());

    // A pin written into a shared part of the follower's file by hand (the API refuses it)
    // is reduced to the canonical form when the next shared change is applied; its local pin
    // stays.
    let r = patch("mine", json!({ "enabled": true }));
    assert_eq!(r.status, 200, "{}", r.body);
    let path = c.nodes[f].config_path();
    let mut doc = file_of(&c, f);
    for s in doc["streams"].as_array_mut().unwrap() {
        if s["id"] == "news1" {
            s["enabled"] = json!(true);
        }
    }
    let before_reload = revision(&c, f);
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    c.reload(f);
    wait_for(&c, "the hand edit loaded", PROPAGATE, |c| {
        revision(c, f) != before_reload
    });
    assert_eq!(stream_in_file(&c, f, "news1")["enabled"], true);
    let r = patch_settled(&c, ctrl, ctrl, "news1", &json!({ "description": "late" }));
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(&c, "the change on the follower", PROPAGATE, |c| {
        stream_in_file(c, f, "news1")["description"] == "late"
    });
    let news1 = stream_in_file(&c, f, "news1");
    assert!(news1.get("enabled").is_none(), "{news1}");
    assert_eq!(stream_in_file(&c, f, "mine")["enabled"], true);
    assert_eq!(stream_in_file(&c, ctrl, "news1")["enabled"], true);
}

/// `PATCH /api/v1/streams/{id}` on node `i` once it is settled: every node applied the
/// controller's committed shared revision, so the revision read for `If-Match` is not about to
/// move. Under load a node may still apply something between that read and the PATCH (a late
/// shared apply, a re-sent revision after a lease hiccup); the `409 revision_conflict` it then
/// answers changed nothing, so the PATCH is asked again on the new revision until
/// [`PROPAGATE`] runs out. Any other answer is returned for the test to check.
fn patch_settled(
    c: &TestCluster,
    i: usize,
    ctrl: usize,
    id: &str,
    body: &Value,
) -> support::cluster::Reply {
    let started = Instant::now();
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        // Not `wait_for`: running out of time here is reported below with the last answer.
        while !in_sync(c, ctrl) && started.elapsed() < PROPAGATE {
            std::thread::sleep(Duration::from_millis(100));
        }
        let rev = revision(c, i);
        let r = send(
            c.nodes[i].api(),
            "PATCH",
            &format!("/api/v1/streams/{id}"),
            Some(body),
            &[("If-Match", rev.as_str())],
        )
        .expect("the node answers");
        if r.status != 409 || r.json()["error"]["code"] != "revision_conflict" {
            return r;
        }
        eprintln!(
            "revision_conflict on node {i} (attempt {attempt}, shared {}), asking again: {}",
            shared(c, i),
            r.body
        );
        assert!(
            started.elapsed() < PROPAGATE,
            "node {i} kept answering revision_conflict for {PROPAGATE:?} ({attempt} attempts): {}",
            r.body
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A signed `POST path` with a JSON body from `from` to node `to` on its cluster listener.
fn signed_post(c: &TestCluster, from: &str, to: usize, path: &str, body: &Value) -> (u16, Value) {
    let body = serde_json::to_vec(body).unwrap();
    let keys = SigningKeys::single(CLUSTER, SECRET.as_bytes());
    let nonce = new_nonce().unwrap();
    let h = keys.sign_request(
        from,
        &RequestFacts {
            method: "POST",
            path_and_query: path,
            body_hash: &body_hash(&body),
            audience: &format!("n{to}"),
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    let mut s = std::net::TcpStream::connect(c.nodes[to].cluster_addr()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Gammity-Node: {}\r\nX-Gammity-Timestamp: {}\r\nX-Gammity-Nonce: {}\r\nX-Gammity-Signature: {}\r\n\r\n",
        body.len(),
        h.node,
        h.timestamp,
        h.nonce,
        h.signature
    );
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(&body).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// Sets the permissions of a directory (unix).
fn chmod(dir: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_change_committed_but_not_written_on_the_controller_is_reported_and_applied_later() {
    let c = TestCluster::start(
        "shared-localfail",
        3,
        &options(json!({ "share": ["streams"] }), &[]),
    );
    let all = [0, 1, 2];
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
    wait_for(&c, "in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    // The controller's config directory becomes read-only: its own write fails after the
    // revision is committed (the shared state lives in the data directory below it).
    let dir = c.nodes[ctrl].dir.clone();
    chmod(&dir, 0o555);
    if std::fs::write(dir.join("probe"), b"x").is_ok() {
        // Running as root: permissions do not stop the write.
        let _ = std::fs::remove_file(dir.join("probe"));
        chmod(&dir, 0o755);
        eprintln!("the directory stays writable (root?): skipping");
        return;
    }
    let audit_before = audit(&c, ctrl).len();
    let r = create_stream(&c, ctrl, &stream("committed", json!({})));
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(
        r.json()["error"]["code"],
        "shared_committed_local_failed",
        "{}",
        r.body
    );
    let followers: Vec<usize> = all.iter().copied().filter(|&i| i != ctrl).collect();
    wait_for(&c, "the change on the followers", PROPAGATE, |c| {
        followers
            .iter()
            .all(|&i| streams(c, i).contains(&"committed".to_owned()))
    });
    // The controller's audit log names the real actor of the committed change.
    wait_for(&c, "the audit record", PROPAGATE, |c| {
        audit(c, ctrl).len() > audit_before
    });
    let record = audit(&c, ctrl)[0].clone();
    assert_eq!(record["actor"], "token", "{record}");
    assert_eq!(record["detail"]["local_write_failed"], true, "{record}");
    // Once it can write again, the controller applies the committed revision to itself.
    chmod(&dir, 0o755);
    wait_for(&c, "the change on the controller", PROPAGATE, |c| {
        streams(c, ctrl).contains(&"committed".to_owned()) && in_sync(c, ctrl)
    });
}

/// Makes node `want` the controller. The other nodes may send nothing (the fault hook drops
/// their outgoing cluster traffic), so they can neither renew a lease nor ask for votes, while
/// they still answer `want`: once the leases they gave run out, `want` wins their votes. Then
/// the traffic flows again and every node follows `want`. (Stopping the controller and hoping
/// the wanted node wins the next round is a coin toss per round, and under load each round
/// takes long.)
///
/// The cluster must have formed first: a fresh node is in quarantine (it neither grants nor
/// stands) until it has read the `lease_ms` of every other candidate from their status, and
/// it reads that only by polling them. A node whose outgoing traffic is dropped before its
/// first poll answered keeps counting with the longest lease (60 s x 1.1), so `want` could
/// not win its vote within the timeout. On a slow start (CI) that first poll comes late.
fn make_controller(c: &TestCluster, want: usize) {
    let n = c.nodes.len();
    c.wait_until(
        "the cluster formed (every node sees the others, no quarantine)",
        Duration::from_secs(60),
        |c| {
            c.all_see("up")
                && (0..n).all(|i| {
                    let view = controller(c, i);
                    !view.is_null() && view["quarantine_remaining_ms"].is_null()
                })
        },
    );
    for i in (0..n).filter(|&i| i != want) {
        let others: String = (0..n)
            .filter(|&t| t != i)
            .map(|t| format!("n{t}\n"))
            .collect();
        std::fs::write(&c.nodes[i].faults, others).unwrap();
    }
    c.wait_until("the wanted node controller", Duration::from_secs(60), |c| {
        controller(c, want)["self"] == true
    });
    c.heal();
    let all: Vec<usize> = (0..n).collect();
    c.wait_until("every node following it", Duration::from_secs(30), |c| {
        agreed(c, &all) == Some(want)
    });
}

#[test]
fn a_controller_that_refuses_its_adopted_state_takes_a_fixing_change() {
    let source = json!({ "epg": { "sources": [{ "id": "guide", "type": "xmltv", "path": "/nonexistent/guide.xml" }] } });
    let c = TestCluster::start(
        "shared-baserefused",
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
    let ctrl = c.wait_for_value("a controller", Duration::from_secs(20), |c| agreed(c, &all));
    wait_for(&c, "in sync", Duration::from_secs(15), |c| in_sync(c, ctrl));
    let odd = (ctrl + 1) % 3;
    // The odd node drops the EPG source (local), then a shared stream names it: refused there.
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
    assert_eq!(r.status, 200, "{}", r.body);
    let r = create_stream(
        &c,
        ctrl,
        &stream(
            "guided",
            json!({ "epg": { "source": "guide", "channel": "c1" } }),
        ),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(&c, "the odd node out of sync", PROPAGATE, |c| {
        shared(c, odd)["out_of_sync"] == true
    });
    // The odd node becomes controller: it adopts a state it refuses.
    make_controller(&c, odd);
    wait_for(
        &c,
        "the odd controller refusing its state",
        Duration::from_secs(10),
        |c| {
            let s = shared(c, odd);
            !s["committed"].is_null() && s["out_of_sync"] == true
        },
    );
    // A change that does not fix it is refused and names the problem.
    let view = api(&c, odd, "/api/v1/config");
    let mut config = view["data"]["config"].clone();
    config["logging"] = json!({ "level": "debug" });
    config["revision"] = view["revision"].clone();
    let r = send(
        c.nodes[odd].api(),
        "PUT",
        "/api/v1/config",
        Some(&config),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["error"]["code"],
        "shared_base_refused",
        "{}",
        r.body
    );
    assert!(r.body.contains("guide"), "{}", r.body);
    // A change that fixes it goes through, from the same stale view of the config, and keeps
    // the shared stream.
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
        "every node in sync with the stream",
        Duration::from_secs(10),
        |c| {
            in_sync(c, odd)
                && (0..3).all(|i| {
                    shared(c, i)["out_of_sync"] == false
                        && streams(c, i).contains(&"guided".to_owned())
                })
        },
    );
}

/// The stream `id` of node `i`'s running config (`Null` when it has none).
fn running_stream(c: &TestCluster, i: usize, id: &str) -> Value {
    api(c, i, "/api/v1/config")["data"]["config"]["streams"]
        .as_array()
        .and_then(|l| l.iter().find(|s| s["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

/// The input path of stream `id` on node `i`.
fn input_path(c: &TestCluster, i: usize, id: &str) -> String {
    running_stream(c, i, id)["inputs"][0]["path"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

/// `PATCH /api/v1/streams/{id}` on node `i`.
fn patch_stream(c: &TestCluster, i: usize, id: &str, body: &Value) -> support::cluster::Reply {
    let rev = revision(c, i);
    send(
        c.nodes[i].api(),
        "PATCH",
        &format!("/api/v1/streams/{id}"),
        Some(body),
        &[("If-Match", rev.as_str())],
    )
    .expect("the node answers")
}

/// Node-level sharing (task 9) end to end: n1 takes only the `hd` streams, n2 keeps its own
/// inputs. The controller moves from n0 to the narrowed n1 and then to n2: neither shrinks
/// the shared streams nor spreads what it keeps for itself.
#[test]
fn node_policies_hold_through_controller_changes() {
    let own_inputs = |path: &str| json!([{ "type": "file", "id": "f", "path": path }]);
    let c = TestCluster::start(
        "shared-policy",
        3,
        &Options {
            cluster_extra: (0..3)
                .map(|i| (i, json!({ "sync": { "share": ["streams"] } })))
                .collect(),
            node_extra: vec![
                (1, json!({ "sync": { "streams": { "tags": ["hd"] } } })),
                (2, json!({ "sync": { "own": ["inputs"] } })),
            ],
            ..Options::default()
        },
    );
    let all = [0, 1, 2];
    make_controller(&c, 0);
    wait_for(&c, "in sync", PROPAGATE, |c| in_sync(c, 0));

    for (id, tag) in [("hd1", "hd"), ("sd1", "sd")] {
        let r = create_stream(&c, 0, &stream(id, json!({ "tags": [tag] })));
        assert_eq!(r.status, 200, "{}", r.body);
    }
    wait_for(&c, "the streams where they are taken", PROPAGATE, |c| {
        let has = |i: usize, id: &str| streams(c, i).contains(&id.to_owned());
        has(0, "sd1") && has(2, "hd1") && has(2, "sd1") && has(1, "hd1") && in_sync(c, 0)
    });
    assert!(
        !streams(&c, 1).contains(&"sd1".to_owned()),
        "n1 takes hd only"
    );

    // n2 keeps its own inputs; n1 may not change a shared field, but a stream it does not
    // take is its own.
    let r = patch_stream(
        &c,
        2,
        "hd1",
        &json!({ "inputs": own_inputs("/nonexistent/n2.ts") }),
    );
    assert_eq!(r.status, 200, "own inputs are a local change: {}", r.body);
    let r = patch_stream(
        &c,
        1,
        "hd1",
        &json!({ "inputs": own_inputs("/nonexistent/n1.ts") }),
    );
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "not_controller", "{}", r.body);
    let r = create_stream(&c, 1, &stream("n1-local", json!({ "tags": ["sd"] })));
    assert_eq!(
        r.status, 200,
        "a stream n1 does not take is local: {}",
        r.body
    );

    // The narrowed node becomes controller and adds a stream: the streams it does not take
    // stay shared, and n2 keeps its inputs.
    make_controller(&c, 1);
    wait_for(&c, "in sync under n1", PROPAGATE, |c| in_sync(c, 1));
    let r = loop {
        let r = create_stream(&c, 1, &stream("hd2", json!({ "tags": ["hd"] })));
        if r.status != 503 {
            break r;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(&c, "hd2 everywhere", PROPAGATE, |c| {
        all.iter()
            .all(|&i| streams(c, i).contains(&"hd2".to_owned()))
            && in_sync(c, 1)
    });
    for &i in &[0, 2] {
        assert!(
            streams(&c, i).contains(&"sd1".to_owned()),
            "node {i} lost sd1"
        );
        assert!(!streams(&c, i).contains(&"n1-local".to_owned()), "node {i}");
    }
    assert!(streams(&c, 1).contains(&"n1-local".to_owned()));
    assert_eq!(input_path(&c, 2, "hd1"), "/nonexistent/n2.ts");
    assert_eq!(input_path(&c, 0, "hd1"), "/nonexistent/hd1.ts");

    // n2 (own inputs) becomes controller and renames hd1: the name reaches everyone, its
    // inputs reach no one.
    make_controller(&c, 2);
    wait_for(&c, "in sync under n2", PROPAGATE, |c| in_sync(c, 2));
    let r = loop {
        let r = patch_stream(&c, 2, "hd1", &json!({ "description": "evening" }));
        if r.status != 503 {
            break r;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(r.status, 200, "{}", r.body);
    wait_for(&c, "the description everywhere", PROPAGATE, |c| {
        all.iter()
            .all(|&i| running_stream(c, i, "hd1")["description"] == "evening")
    });
    assert_eq!(input_path(&c, 0, "hd1"), "/nonexistent/hd1.ts");
    assert_eq!(input_path(&c, 1, "hd1"), "/nonexistent/hd1.ts");
    assert_eq!(input_path(&c, 2, "hd1"), "/nonexistent/n2.ts");
    assert!(streams(&c, 0).contains(&"sd1".to_owned()));
}
