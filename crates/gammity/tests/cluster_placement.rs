//! Placement and the scheduler (task 15.6) end to end: real `gammity run` processes on
//! loopback (`support/cluster.rs`) with placed streams. The controller assigns every job and
//! every node gets the same table; a job of a killed node moves to another member of its
//! group (an exclusive one only after the fence); a drain asked on any node empties the
//! drained node one job at a time; a manual move works on the controller and is refused
//! elsewhere with the controller's URL; a rebalance preview changes nothing.
//!
//! With stage derivation (task 15.7) a placed stream runs only on the node its job is on
//! (`cluster_stage.rs` tests that end to end); here the streams are there to be placed (and to
//! be on air, which ends a make-before-break handover).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};

fn fixture() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/h264_aac_spts.ts")
        .display()
        .to_string()
}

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

fn jobs(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/jobs")["data"].clone()
}

/// Job id -> node, as node `i` has it.
fn placement(c: &TestCluster, i: usize) -> BTreeMap<String, String> {
    jobs(c, i)["jobs"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|j| {
                    Some((j["id"].as_str()?.to_owned(), j["node"].as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn job<'a>(view: &'a Value, id: &str) -> Option<&'a Value> {
    view["jobs"].as_array()?.iter().find(|j| j["id"] == id)
}

fn index(node: &str) -> usize {
    node.strip_prefix('n').unwrap().parse().unwrap()
}

const JOBS: [&str; 3] = ["ingest:mc", "ingest:news", "ingest:web"];

/// Three nodes in one ingest group, three placed streams on each (`mc` is exclusive: it
/// pushes UDP).
fn start(tag: &str) -> TestCluster {
    let file = fixture();
    let stream = |id: &str, outputs: Value| {
        json!({
            "id": id,
            "inputs": [ { "id": "f", "type": "file", "path": file } ],
            "outputs": outputs,
            "placement": { "ingest": "in", "bitrate_mbps": 2 },
        })
    };
    let streams = json!([
        stream("news", json!([])),
        stream("web", json!([])),
        stream(
            "mc",
            json!([ { "type": "udp", "id": "push", "address": "127.0.0.1", "port": 9 } ])
        ),
    ]);
    let groups =
        json!({ "groups": [ { "id": "in", "nodes": ["n0", "n1", "n2"], "roles": ["ingest"] } ] });
    let options = Options {
        extra: (0..3).map(|i| (i, json!({ "streams": streams }))).collect(),
        cluster_extra: (0..3).map(|i| (i, groups.clone())).collect(),
        ..Options::default()
    };
    TestCluster::start(tag, 3, &options)
}

/// Waits until a controller is agreed and every node has its table with every job placed.
fn settled(c: &TestCluster, among: &[usize]) -> usize {
    c.wait_until("an agreed controller", Duration::from_secs(20), |c| {
        agreed(c, among).is_some()
    });
    let ctl = agreed(c, among).unwrap();
    c.wait_until(
        "every job placed on every node",
        Duration::from_secs(20),
        |c| {
            let reference = placement(c, ctl);
            let generation = jobs(c, ctl)["generation"].clone();
            reference.len() == JOBS.len()
                && among.iter().all(|&i| {
                    placement(c, i) == reference && jobs(c, i)["generation"] == generation
                })
        },
    );
    agreed(c, among).unwrap()
}

#[test]
fn jobs_are_placed_and_every_node_has_the_same_table() {
    let c = start("place");
    let ctl = settled(&c, &[0, 1, 2]);
    let view = jobs(&c, ctl);
    assert_eq!(view["is_controller"], true);
    let nodes: BTreeSet<String> = placement(&c, ctl).into_values().collect();
    assert!(nodes.len() >= 2, "the jobs are spread: {view}");
    let mc = job(&view, "ingest:mc").unwrap();
    assert_eq!(mc["exclusive"], json!(["push output push (udp)"]));
    assert_eq!(mc["state"], "assigned");
    // The nodes report their jobs, and the metrics count them.
    let follower = (0..3).find(|&i| i != ctl).unwrap();
    c.wait_until("reported jobs", Duration::from_secs(10), |c| {
        let v = jobs(c, ctl);
        JOBS.iter()
            .all(|id| job(&v, id).is_some_and(|j| j["reported"].is_string()))
    });
    // Only the controller exports the job counts.
    let metrics = get(c.nodes[ctl].api(), "/metrics", &[]).unwrap().body;
    assert!(
        metrics.contains("gammity_cluster_jobs{state=\"assigned\"} 3"),
        "{metrics}"
    );
    let metrics = get(c.nodes[follower].api(), "/metrics", &[]).unwrap().body;
    assert!(!metrics.contains("gammity_cluster_jobs{"), "{metrics}");
}

#[test]
fn a_job_of_a_killed_node_moves_and_an_exclusive_one_after_the_fence() {
    let mut c = start("failover");
    let ctl = settled(&c, &[0, 1, 2]);
    // Put both kinds of job on one follower, so the controller survives the kill.
    let victim = (0..3).find(|&i| i != ctl).unwrap();
    for id in ["ingest:mc", "ingest:web"] {
        if placement(&c, ctl)[id] != format!("n{victim}") {
            let path = format!("/api/v1/cluster/jobs/{id}/move");
            let r = send(
                c.nodes[ctl].api(),
                "POST",
                &path,
                Some(&json!({ "to": format!("n{victim}") })),
                &[],
            )
            .unwrap();
            assert_eq!(r.status, 200, "{}", r.body);
        }
    }
    c.wait_until("both jobs on the victim", Duration::from_secs(40), |c| {
        let p = placement(c, ctl);
        let v = jobs(c, ctl);
        let on = |id: &str| p.get(id).is_some_and(|n| *n == format!("n{victim}"));
        on("ingest:mc")
            && on("ingest:web")
            && job(&v, "ingest:web").is_some_and(|j| j["state"] == "assigned")
    });
    c.stop(victim);
    let started = std::time::Instant::now();
    c.wait_until(
        "web moved off the dead node",
        Duration::from_secs(15),
        |c| {
            placement(c, ctl)
                .get("ingest:web")
                .is_some_and(|n| *n != format!("n{victim}"))
        },
    );
    let web_moved = started.elapsed();
    c.wait_until("mc moved off the dead node", Duration::from_secs(20), |c| {
        placement(c, ctl)
            .get("ingest:mc")
            .is_some_and(|n| *n != format!("n{victim}"))
    });
    let mc_moved = started.elapsed();
    // dead_after_ms is 2000 in the harness, lease_ms 3000: the exclusive job waits for the
    // fence, 4300 ms after the node was last seen (at most a poll interval before the kill).
    assert!(
        mc_moved >= Duration::from_millis(3300),
        "the exclusive job moved after {mc_moved:?} (web after {web_moved:?})"
    );
    let survivors: Vec<usize> = (0..3).filter(|&i| i != victim).collect();
    c.wait_until("every job on a survivor", Duration::from_secs(10), |c| {
        let p = placement(c, ctl);
        JOBS.iter()
            .all(|id| p.get(*id).is_some_and(|n| survivors.contains(&index(n))))
    });
}

#[test]
fn drain_empties_a_node_and_moves_are_for_the_controller() {
    let c = start("drain");
    let ctl = settled(&c, &[0, 1, 2]);
    let follower = (0..3).find(|&i| i != ctl).unwrap();
    let other = (0..3).find(|&i| i != ctl && i != follower).unwrap();
    // A move on a node that is not the controller is refused with the controller's URL.
    let r = send(
        c.nodes[follower].api(),
        "POST",
        "/api/v1/cluster/jobs/ingest:web/move",
        None,
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "not_controller");
    assert_eq!(r.json()["controller"]["id"], format!("n{ctl}"));
    // A move to a node that does not exist is refused by the scheduler.
    let r = send(
        c.nodes[ctl].api(),
        "POST",
        "/api/v1/cluster/jobs/ingest:web/move",
        Some(&json!({ "to": "n9" })),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "move_refused");
    // A rebalance preview changes nothing.
    let before = jobs(&c, ctl)["generation"].clone();
    let r = send(
        c.nodes[ctl].api(),
        "POST",
        "/api/v1/cluster/rebalance?preview=1",
        None,
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["data"]["preview"], true);
    assert_eq!(jobs(&c, ctl)["generation"], before);
    // Drain the follower, asked on the other follower (forwarded over the cluster link).
    let target = format!("n{follower}");
    let path = format!("/api/v1/cluster/nodes/{target}/drain");
    let r = send(c.nodes[other].api(), "POST", &path, None, &[]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until(
        "the drained node is draining everywhere",
        Duration::from_secs(10),
        |c| {
            (0..3)
                .filter(|&i| i != follower)
                .all(|i| c.state(i, follower).as_deref() == Some("draining"))
        },
    );
    c.wait_until(
        "the drained node has no jobs",
        Duration::from_secs(60),
        |c| {
            let v = jobs(c, ctl);
            v["jobs"].as_array().is_some_and(|l| {
                l.len() == JOBS.len()
                    && l.iter().all(|j| {
                        j["node"] != target.as_str()
                            && j["handover_from"] != target.as_str()
                            && j["state"] == "assigned"
                    })
            })
        },
    );
    let v = jobs(&c, ctl);
    let node = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == target.as_str())
        .unwrap();
    assert_eq!(node["draining"], true);
    assert_eq!(node["jobs"], 0);
    // Undrain: nothing moves back by itself.
    let placed = placement(&c, ctl);
    let path = format!("/api/v1/cluster/nodes/{target}/undrain");
    let r = send(c.nodes[ctl].api(), "POST", &path, None, &[]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until("the node is up again", Duration::from_secs(10), |c| {
        c.state(ctl, follower).as_deref() == Some("up")
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(placement(&c, ctl), placed);
}

/// Job id -> (node, generation), as node `i` has it.
fn assignments(c: &TestCluster, i: usize) -> BTreeMap<String, (String, u64)> {
    jobs(c, i)["jobs"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|j| {
                    Some((
                        j["id"].as_str()?.to_owned(),
                        (j["node"].as_str()?.to_owned(), j["generation"].as_u64()?),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_new_controller_adopts_the_table_without_moving_a_job() {
    let mut c = start("adopt");
    let ctl = settled(&c, &[0, 1, 2]);
    // Empty the controller first, so its loss moves nothing.
    let path = format!("/api/v1/cluster/nodes/n{ctl}/drain");
    let r = send(c.nodes[ctl].api(), "POST", &path, None, &[]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    let own = format!("n{ctl}");
    c.wait_until("the controller has no jobs", Duration::from_secs(60), |c| {
        let v = jobs(c, ctl);
        v["jobs"].as_array().is_some_and(|l| {
            l.len() == JOBS.len()
                && l.iter().all(|j| {
                    j["node"] != own.as_str()
                        && j["handover_from"] != own.as_str()
                        && j["state"] == "assigned"
                })
        })
    });
    let before = assignments(&c, ctl);
    let term = jobs(&c, ctl)["term"].as_u64().unwrap();
    c.stop(ctl);
    let survivors: Vec<usize> = (0..3).filter(|&i| i != ctl).collect();
    c.wait_until(
        "a new controller with its own table",
        Duration::from_secs(40),
        |c| {
            agreed(c, &survivors).is_some_and(|n| {
                let v = jobs(c, n);
                v["is_controller"] == true && v["term"].as_u64().is_some_and(|t| t > term)
            })
        },
    );
    let next = agreed(&c, &survivors).unwrap();
    // The shared jobs keep their node and generation. The exclusive one was stopped by its
    // node while there was no controller (longer than lease_ms): it goes back to the same
    // node once the old controller must have fenced it too, with a new generation.
    let shared = |a: &BTreeMap<String, (String, u64)>| {
        a.iter()
            .filter(|(id, _)| *id != "ingest:mc")
            .map(|(id, v)| (id.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(shared(&assignments(&c, next)), shared(&before));
    c.wait_until(
        "the exclusive job back on its node",
        Duration::from_secs(20),
        |c| assignments(c, next).get("ingest:mc").map(|(n, _)| n) == Some(&before["ingest:mc"].0),
    );
    // And it stays that way.
    std::thread::sleep(Duration::from_secs(3));
    let after = assignments(&c, next);
    assert_eq!(shared(&after), shared(&before));
    assert_eq!(after["ingest:mc"].0, before["ingest:mc"].0);
}
