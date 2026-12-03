//! Controller election (task 15.2) end to end: real `gammity run` processes on loopback
//! (`support/cluster.rs`) elect one controller, replace it when it dies or is cut off, keep
//! the minority side without one, survive flapping partitions and skewed clocks, and refuse
//! stale terms.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use gammity_api::peer::auth::{CLUSTER, RequestFacts, SigningKeys, body_hash, new_nonce, now_ms};
use serde_json::{Value, json};
use support::cluster::{Options, SECRET, TestCluster, get};

/// `GET /api/v1/cluster/controller` of node `i` (`Null` when it does not answer).
fn controller(c: &TestCluster, i: usize) -> Value {
    get(c.nodes[i].api(), "/api/v1/cluster/controller", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

/// The nodes (of `among`) that say they are controller right now.
fn claimants(c: &TestCluster, among: &[usize]) -> Vec<String> {
    among
        .iter()
        .filter(|&&i| controller(c, i)["self"] == true)
        .map(|&i| format!("n{i}"))
        .collect()
}

/// The controller every node of `among` agrees on, if they all agree on one that is one of
/// them and says so itself.
fn agreed(c: &TestCluster, among: &[usize]) -> Option<String> {
    let views: Vec<Value> = among.iter().map(|&i| controller(c, i)).collect();
    let ids: BTreeSet<String> = views
        .iter()
        .map(|v| v["id"].as_str().unwrap_or("").to_owned())
        .collect();
    if ids.len() != 1 {
        return None;
    }
    let id = ids.into_iter().next()?;
    let index: usize = id.strip_prefix('n')?.parse().ok()?;
    (among.contains(&index) && views[among.iter().position(|&i| i == index)?]["self"] == true)
        .then_some(id)
}

fn index(id: &str) -> usize {
    id.trim_start_matches('n').parse().unwrap()
}

fn term_of(c: &TestCluster, i: usize) -> u64 {
    controller(c, i)["term"].as_u64().unwrap_or(0)
}

/// A signed `POST path` with a JSON body from `from` to `to` on `to`'s cluster listener.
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

/// Polls all `among` every 50 ms for `duration` and fails if two of them say they are
/// controller in the same sweep.
fn never_two(c: &TestCluster, among: &[usize], duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        let who = claimants(c, among);
        assert!(who.len() <= 1, "two controllers at once: {who:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn three_nodes_elect_one_controller_quickly() {
    let cluster = TestCluster::start("elect", 3, &Options::default());
    let all = [0, 1, 2];
    // A majority answers the heartbeat after about a second; then 3 x lease_ms at most.
    let started = Instant::now();
    let id = cluster.wait_for_value("one agreed controller", Duration::from_secs(10), |c| {
        agreed(c, &all)
    });
    let took = started.elapsed();
    eprintln!("elected after {took:?}");
    never_two(&cluster, &all, Duration::from_secs(3));
    assert_eq!(
        agreed(&cluster, &all).as_deref(),
        Some(id.as_str()),
        "the controller moved"
    );

    let c = index(&id);
    let view = controller(&cluster, c);
    assert_eq!(view["role"], "controller", "{view}");
    assert_eq!(view["majority"], 2);
    assert_eq!(view["candidates"], json!(["n0", "n1", "n2"]));
    assert!(
        view["lease_remaining_ms"].as_u64().unwrap() <= 2700,
        "{view}"
    );
    assert!(view["since_ms"].as_u64().is_some());
    let term = view["term"].as_u64().unwrap();
    assert!(term >= 1);
    let follower = (c + 1) % 3;
    let f = controller(&cluster, follower);
    assert_eq!(f["role"], "follower", "{f}");
    assert_eq!(f["term"].as_u64(), Some(term));
    assert_eq!(f["voted_for"].as_str(), Some(id.as_str()));

    // The overview, the status documents and the metrics show it as well.
    let overview = get(cluster.nodes[follower].api(), "/api/v1/cluster", &[])
        .unwrap()
        .json();
    assert_eq!(overview["data"]["controller"]["id"], id.as_str());
    let nodes = cluster.nodes_view(follower);
    let entry = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(entry["status"]["controller"]["id"], id.as_str(), "{entry}");
    let metrics = get(cluster.nodes[follower].api(), "/metrics", &[])
        .unwrap()
        .body;
    assert!(
        metrics.contains(&format!("gammity_cluster_controller{{node=\"{id}\"}} 1")),
        "{metrics}"
    );
    assert!(
        metrics.contains(&format!("gammity_cluster_term {term}")),
        "{metrics}"
    );
    // The grant is on disk.
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(cluster.nodes[follower].dir.join("data/cluster/term.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(record["granted_to"], id.as_str(), "{record}");
    assert!(
        cluster.nodes[c]
            .log()
            .contains("cluster controller changed")
    );
}

#[test]
fn a_killed_controller_is_replaced_and_rejoins_as_follower() {
    let mut cluster = TestCluster::start("kill", 3, &Options::default());
    let all = [0, 1, 2];
    let old = cluster.wait_for_value("a controller", Duration::from_secs(10), |c| agreed(c, &all));
    let old_i = index(&old);
    let old_term = term_of(&cluster, old_i);
    cluster.stop(old_i);
    let rest: Vec<usize> = all.iter().copied().filter(|&i| i != old_i).collect();
    let started = Instant::now();
    let new = cluster.wait_for_value("a new controller", Duration::from_secs(10), |c| {
        agreed(c, &rest).filter(|id| *id != old)
    });
    eprintln!("replaced after {:?}", started.elapsed());
    let new_term = term_of(&cluster, index(&new));
    assert!(new_term > old_term, "{new_term} <= {old_term}");

    cluster.restart(old_i);
    cluster.wait_until("the old controller follows", Duration::from_secs(10), |c| {
        agreed(c, &all).as_deref() == Some(new.as_str())
    });
    never_two(&cluster, &all, Duration::from_secs(3));
    assert_eq!(agreed(&cluster, &all).as_deref(), Some(new.as_str()));
    let back = controller(&cluster, old_i);
    assert_eq!(back["role"], "follower", "{back}");
    assert_eq!(back["term"].as_u64(), Some(new_term));
}

#[test]
fn a_killed_controller_is_replaced_within_three_short_leases() {
    // lease_ms 1000: the survivors may stand once the dead controller's own validity (as
    // its last status reported it) and their leases for it have run out. Before the fix a
    // self-claim counted until the node was marked down (dead_after_ms, the default 4 s
    // here, plus a poll), so a new controller came only after ~4.5 s.
    let short = json!({ "lease_ms": 1000 });
    let options = Options {
        cluster_extra: (0..3).map(|i| (i, short.clone())).collect(),
        dead_after_ms: Some(4000),
        ..Options::default()
    };
    let mut cluster = TestCluster::start("kill1s", 3, &options);
    let all = [0, 1, 2];
    cluster.wait_until("a controller", Duration::from_secs(10), |c| {
        agreed(c, &all).is_some()
    });
    // Let the heartbeat settle on it, then kill it (read in one sweep: under load a single
    // read may catch a node between two polls).
    std::thread::sleep(Duration::from_millis(1500));
    let old = cluster.wait_for_value("the settled controller", Duration::from_secs(10), |c| {
        agreed(c, &all)
    });
    let old_i = index(&old);
    assert_eq!(controller(&cluster, old_i)["lease_ms"], 1000);
    let rest: Vec<usize> = all.iter().copied().filter(|&i| i != old_i).collect();
    let killed = Instant::now();
    cluster.stop(old_i);
    loop {
        let elected = rest
            .iter()
            .any(|&i| controller(&cluster, i)["self"] == true);
        if elected {
            break;
        }
        assert!(
            killed.elapsed() < Duration::from_secs(3),
            "no new controller within 3 x lease_ms after the controller died"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let took = killed.elapsed();
    eprintln!("a new controller {took:?} after the kill");
    cluster.wait_until("the others agree", Duration::from_secs(3), |c| {
        agreed(c, &rest).is_some_and(|id| id != old)
    });
    never_two(&cluster, &rest, Duration::from_secs(2));
}

#[test]
fn a_node_that_lost_its_term_file_waits_before_it_votes() {
    let mut cluster = TestCluster::start("wipe", 3, &Options::default());
    let all = [0, 1, 2];
    let ctl = index(
        &cluster.wait_for_value("a controller", Duration::from_secs(10), |c| agreed(c, &all)),
    );
    let voter = (ctl + 1) % 3;
    // The voter loses its data directory and comes back at once.
    cluster.stop(voter);
    std::fs::remove_dir_all(cluster.nodes[voter].dir.join("data/cluster")).unwrap();
    cluster.restart(voter);
    let started = Instant::now();
    cluster.wait_until("the voter answers", Duration::from_secs(10), |c| {
        !controller(c, voter).is_null()
    });
    let view = controller(&cluster, voter);
    let remaining = view["quarantine_remaining_ms"].as_u64();
    assert!(
        remaining.is_some(),
        "no quarantine after a lost term file: {view}"
    );
    // It refuses to vote while the quarantine runs.
    let candidates = json!(["n0", "n1", "n2"]);
    let other = (ctl + 2) % 3;
    let (_, a) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/request",
        &json!({ "term": 1000, "round": 1, "lease_ms": 3000, "candidates": candidates }),
    );
    if remaining.is_some_and(|r| r > 500) {
        assert_eq!(a["reason"], "quarantine", "{a}");
    }
    // Once it has heard every other candidate's lease_ms (3000), it waits 1.1 x that, then
    // follows the controller again (which never lost office).
    cluster.wait_until("the quarantine ends", Duration::from_secs(10), |c| {
        controller(c, voter)["quarantine_remaining_ms"].is_null()
    });
    eprintln!("quarantine over {:?} after the restart", started.elapsed());
    cluster.wait_until("all agree", Duration::from_secs(10), |c| {
        agreed(c, &all).is_some()
    });
    never_two(&cluster, &all, Duration::from_secs(2));
}

#[test]
fn the_minority_has_no_controller_and_the_partition_heals() {
    let cluster = TestCluster::start("minority", 3, &Options::default());
    let all = [0, 1, 2];
    let old = cluster.wait_for_value("a controller", Duration::from_secs(10), |c| agreed(c, &all));
    let old_i = index(&old);
    let old_term = term_of(&cluster, old_i);
    let rest: Vec<usize> = all.iter().copied().filter(|&i| i != old_i).collect();
    cluster.partition(&[old_i], &rest);
    let started = Instant::now();
    // The cut-off controller steps down within its lease and stands no more.
    cluster.wait_until("the minority steps down", Duration::from_secs(4), |c| {
        controller(c, old_i)["self"] == false
    });
    let elect = Instant::now();
    let elected = cluster.wait_for_value("the majority elects", Duration::from_secs(10), |c| {
        agreed(c, &rest).filter(|id| *id != old)
    });
    eprintln!(
        "majority elected {elected} {:?} after the minority stepped down, {:?} after the cut",
        elect.elapsed(),
        started.elapsed()
    );
    // The minority side stays without a controller (and does not inflate its term). The
    // majority never has two; a lease renewal that runs late under heavy load may leave it
    // without one for a moment, so its controller is checked once more at the end.
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        let v = controller(&cluster, old_i);
        assert_eq!(v["self"], false, "{v}");
        assert!(v["id"].is_null(), "the minority follows someone: {v}");
        assert!(claimants(&cluster, &rest).len() <= 1);
        std::thread::sleep(Duration::from_millis(100));
    }
    let new = cluster.wait_for_value(
        "the majority keeps a controller",
        Duration::from_secs(10),
        |c| agreed(c, &rest).filter(|id| *id != old),
    );
    let minority_vote = controller(&cluster, old_i)["voted_term"].as_u64().unwrap();
    assert_eq!(minority_vote, old_term, "the minority stood alone");

    cluster.heal();
    cluster.wait_until(
        "one controller after the heal",
        Duration::from_secs(10),
        |c| agreed(c, &all).as_deref() == Some(new.as_str()),
    );
    never_two(&cluster, &all, Duration::from_secs(2));
    // The old controller now knows the newer term: orders of its own old term are stale.
    assert!(term_of(&cluster, old_i) > old_term);
}

#[test]
fn flapping_partitions_never_give_two_controllers() {
    let cluster = TestCluster::start("flap", 3, &Options::default());
    let all = [0, 1, 2];
    cluster.wait_until("a controller", Duration::from_secs(10), |c| {
        agreed(c, &all).is_some()
    });
    let cuts: [(&[usize], &[usize]); 6] = [
        (&[0], &[1, 2]),
        (&[1], &[0, 2]),
        (&[2], &[0, 1]),
        (&[0, 1], &[2]),
        (&[1], &[2]),
        (&[0], &[2]),
    ];
    let mut seed = std::process::id() as usize;
    for round in 0..12 {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let (a, b) = cuts[(seed >> 8) % cuts.len()];
        cluster.heal();
        cluster.partition(a, b);
        // Partitions of 0.3 .. 2.3 s: often shorter than a lease.
        let hold = Duration::from_millis(300 + ((seed >> 4) % 2000) as u64);
        eprintln!("round {round}: cut {a:?} | {b:?} for {hold:?}");
        never_two(&cluster, &all, hold);
    }
    cluster.heal();
    let took = cluster.wait_until(
        "one controller after the flapping",
        Duration::from_secs(10),
        |c| agreed(c, &all).is_some(),
    );
    eprintln!("settled after {took:?}");
    never_two(&cluster, &all, Duration::from_secs(2));
}

#[test]
fn skewed_clocks_within_the_window_change_nothing() {
    // n0 runs 12 s ahead, n2 12 s behind: 24 s apart, inside the 30 s signing window.
    let options = Options {
        env: vec![
            (0, "GAMMITY_TEST_CLOCK_OFFSET_MS".into(), "12000".into()),
            (2, "GAMMITY_TEST_CLOCK_OFFSET_MS".into(), "-12000".into()),
        ],
        ..Options::default()
    };
    let mut cluster = TestCluster::start("skew", 3, &options);
    let all = [0, 1, 2];
    cluster.wait_until("all up", Duration::from_secs(6), |c| c.all_see("up"));
    let skew_of = |observer: usize, target: &str| {
        cluster
            .nodes_view(observer)
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == target)
            .unwrap()["clock_skew_ms"]
            .as_i64()
            .unwrap()
    };
    let ahead = skew_of(1, "n0");
    assert!((11_000..13_000).contains(&ahead), "skew {ahead}");
    let apart = skew_of(0, "n2");
    assert!((-25_000..-23_000).contains(&apart), "skew {apart}");
    let first =
        cluster.wait_for_value("a controller", Duration::from_secs(10), |c| agreed(c, &all));
    never_two(&cluster, &all, Duration::from_secs(3));
    // Failover works the same with skewed clocks.
    let i = index(&first);
    cluster.stop(i);
    let rest: Vec<usize> = all.iter().copied().filter(|&k| k != i).collect();
    cluster.wait_until("a new controller", Duration::from_secs(10), |c| {
        agreed(c, &rest).is_some_and(|id| id != first)
    });
    cluster.restart(i);
    cluster.wait_until("all follow one", Duration::from_secs(10), |c| {
        agreed(c, &all).is_some()
    });
    never_two(&cluster, &all, Duration::from_secs(2));
}

#[test]
fn stale_terms_and_foreign_grants_are_refused() {
    let cluster = TestCluster::start("fence", 3, &Options::default());
    let all = [0, 1, 2];
    let ctl = cluster.wait_for_value("a controller", Duration::from_secs(10), |c| agreed(c, &all));
    let c = index(&ctl);
    let voter = (c + 1) % 3;
    let other = (c + 2) % 3;
    let term = term_of(&cluster, voter);
    let candidates = json!(["n0", "n1", "n2"]);
    let ask = |t: u64| json!({ "term": t, "round": 1, "lease_ms": 3000, "candidates": candidates });

    // A renewal of an older term (a stale controller) is refused, and so is the current term
    // from a node that did not win it.
    let (status, a) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/renew",
        &ask(term.saturating_sub(1)),
    );
    assert_eq!(status, 200, "{a}");
    assert_eq!(a["granted"], false, "{a}");
    assert_eq!(a["reason"], "stale_term", "{a}");
    let (_, a) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/renew",
        &ask(term),
    );
    assert_eq!(a["reason"], "term_taken", "{a}");
    // A newer term while the controller's lease runs: refused, naming the holder.
    let (_, a) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/request",
        &ask(term + 100),
    );
    assert_eq!(a["reason"], "leased", "{a}");
    assert_eq!(a["holder"], ctl.as_str(), "{a}");
    // Another candidate list is refused whatever the term.
    let (_, a) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/request",
        &json!({ "term": term + 200, "round": 1, "lease_ms": 3000, "candidates": ["n0", "n1"] }),
    );
    assert_eq!(a["reason"], "candidates_differ", "{a}");
    // A release by a node that does not hold the lease changes nothing.
    let (status, _) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/release",
        &json!({ "term": term }),
    );
    assert_eq!(status, 200);
    // Unsigned or malformed asks get nowhere.
    let (status, _) = signed_post(
        &cluster,
        &format!("n{other}"),
        voter,
        "/cluster/v1/election/request",
        &json!({ "term": "x" }),
    );
    assert_eq!(status, 400);
    let r = get(
        cluster.nodes[voter].cluster_addr(),
        "/cluster/v1/election/request",
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 401);

    never_two(&cluster, &all, Duration::from_secs(2));
    assert_eq!(agreed(&cluster, &all).as_deref(), Some(ctl.as_str()));
    // None of this moved the voter's record past the real term.
    assert_eq!(
        controller(&cluster, voter)["voted_term"].as_u64(),
        Some(term)
    );
}

#[test]
fn a_single_candidate_is_always_controller() {
    // With two nodes the harness gives only n0 the controller role.
    let cluster = TestCluster::start("single", 2, &Options::default());
    cluster.wait_until("n0 controller, n1 knows", Duration::from_secs(6), |c| {
        controller(c, 0)["self"] == true && controller(c, 1)["id"] == "n0"
    });
    let n1 = controller(&cluster, 1);
    assert_eq!(n1["role"], "observer", "{n1}");
    let n0 = controller(&cluster, 0);
    assert_eq!(n0["majority"], 1);
    // It never asks anyone and stays controller while the other node is cut off.
    cluster.partition(&[0], &[1]);
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        assert_eq!(controller(&cluster, 0)["self"], true);
        std::thread::sleep(Duration::from_millis(100));
    }
}
