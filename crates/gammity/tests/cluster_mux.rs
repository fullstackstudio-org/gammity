//! Placed multiplexes end to end: three real `gammity run` processes on loopback
//! (`support/cluster.rs`), all controller candidates in the groups `in` (ingest of the
//! stream) and `mux` (the multiplex). The stream `tv` (a looping file) is placed with
//! `placement.ingest`, the multiplex `m` with `placement.group` and a UDP push to a receiver
//! of the test that records the source of every datagram.
//!
//! The multiplex runs on one node, pulling `tv` from the node that ingests it; the node that
//! runs it is killed; the multiplex moves to another node after the fence and the packets
//! then arrive from that node only. Throughout, the receiver never hears the multiplex from
//! two nodes at once (their datagrams never interleave), also when the node is partitioned instead of killed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};
use support::one_sender;

fn fixture() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/h264_aac_spts.ts")
        .display()
        .to_string()
}

fn api(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json())
        .unwrap_or(Value::Null)
}

/// Job id -> (node, handover_from), as node `i` has it.
fn placement(c: &TestCluster, i: usize) -> BTreeMap<String, (String, Option<String>)> {
    api(c, i, "/api/v1/cluster/jobs")["data"]["jobs"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|j| {
                    Some((
                        j["id"].as_str()?.to_owned(),
                        (
                            j["node"].as_str()?.to_owned(),
                            j["handover_from"].as_str().map(str::to_owned),
                        ),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn controller(c: &TestCluster, alive: &[usize]) -> Option<usize> {
    let ids: Vec<String> = alive
        .iter()
        .map(|&i| {
            api(c, i, "/api/v1/cluster/controller")["data"]["id"]
                .as_str()
                .unwrap_or("")
                .to_owned()
        })
        .collect();
    let first = ids.first()?.clone();
    if first.is_empty() || ids.iter().any(|i| *i != first) {
        return None;
    }
    first.strip_prefix('n')?.parse().ok()
}

fn index(node: &str) -> usize {
    node.strip_prefix('n').unwrap().parse().unwrap()
}

/// A UDP receiver that records the source of every datagram.
struct Receiver {
    port: u16,
    seen: Arc<Mutex<Vec<(Instant, SocketAddr)>>>,
    stop: Arc<AtomicBool>,
}

impl Receiver {
    fn start() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let port = sock.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (Arc::clone(&seen), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 2048];
            while !st.load(Ordering::SeqCst) {
                if let Ok((_, from)) = sock.recv_from(&mut buf) {
                    s.lock().unwrap().push((Instant::now(), from));
                }
            }
        });
        Self { port, seen, stop }
    }

    /// The sources heard after `since`, in order of their first datagram.
    fn sources(&self, since: Instant) -> Vec<SocketAddr> {
        let mut out = Vec::new();
        for (t, from) in self.seen.lock().unwrap().iter() {
            if *t >= since && !out.contains(from) {
                out.push(*from);
            }
        }
        out
    }

    /// Whether a datagram arrived in the last `window`.
    fn hearing(&self, window: Duration) -> bool {
        self.seen
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(t, _)| t.elapsed() < window)
    }

    /// Whether a datagram arrived in the last `window` from a source first heard at or after
    /// `since` (see [`one_sender::hearing_new`]).
    fn hearing_new(&self, window: Duration, since: Instant) -> bool {
        one_sender::hearing_new(&self.seen.lock().unwrap(), window, since)
    }

    /// Asserts that the multiplex is never sent by two nodes at once (see
    /// [`one_sender::assert_one_sender`]).
    fn assert_one_sender(&self) {
        one_sender::assert_one_sender(&self.seen.lock().unwrap(), "the multiplex");
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn start(tag: &str, push_port: u16) -> TestCluster {
    let input = json!([ { "id": "f", "type": "file", "path": fixture(), "loop": true } ]);
    let streams = json!([
        {
            "id": "tv",
            "inputs": input,
            "outputs": [ { "type": "http_ts", "id": "play" } ],
            "placement": { "ingest": "in", "bitrate_mbps": 2 }
        }
    ]);
    let muxes = json!([
        {
            "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 4000,
            "network_id": 1, "network_name": "Test",
            "services": [ { "stream": "tv", "service_id": 1 } ],
            "outputs": [ { "type": "udp", "id": "mc", "address": "127.0.0.1", "port": push_port } ],
            "placement": { "group": "mux" }
        }
    ]);
    let groups = json!({ "groups": [
        { "id": "in", "nodes": ["n0", "n1", "n2"], "roles": ["ingest"] },
        { "id": "mux", "nodes": ["n0", "n1", "n2"], "roles": ["ingest"] }
    ] });
    let options = Options {
        play: (0..3).collect(),
        extra: (0..3)
            .map(|i| (i, json!({ "streams": streams, "multiplexes": muxes })))
            .collect(),
        cluster_extra: (0..3).map(|i| (i, groups.clone())).collect(),
        ..Options::default()
    };
    TestCluster::start(tag, 3, &options)
}

/// Waits until both jobs are placed (and not moving) for good and returns the controller.
fn settled(c: &TestCluster, alive: &[usize]) -> usize {
    let snapshot = |c: &TestCluster| {
        controller(c, alive).and_then(|ctl| {
            let p = placement(c, ctl);
            ["ingest:tv", "mux:m"]
                .iter()
                .all(|j| p.get(*j).is_some_and(|(_, from)| from.is_none()))
                .then_some((ctl, p))
        })
    };
    c.wait_until("both jobs placed for good", Duration::from_secs(60), |c| {
        snapshot(c).is_some_and(|a| {
            std::thread::sleep(Duration::from_secs(3));
            snapshot(c) == Some(a)
        })
    });
    controller(c, alive).unwrap()
}

#[test]
fn a_killed_node_moves_its_multiplex_and_only_the_new_node_sends() {
    let began = Instant::now();
    let rx = Receiver::start();
    let mut c = start("mux-kill", rx.port);
    let ctl = settled(&c, &[0, 1, 2]);
    // The multiplex on a node that is not the controller (so its loss moves nothing else).
    let victim = (0..3).find(|&i| i != ctl).unwrap();
    // The push to wait for: the victim's, a new sender when the multiplex has to move there
    // (the old node's push goes on until it applied the table, and a victim cut off or killed
    // before it ever sent would leave the survivors' sender as the only one).
    let push_since = if placement(&c, ctl)["mux:m"].0 == format!("n{victim}") {
        began
    } else {
        Instant::now()
    };
    if placement(&c, ctl)["mux:m"].0 != format!("n{victim}") {
        let r = send(
            c.nodes[ctl].api(),
            "POST",
            "/api/v1/cluster/jobs/mux:m/move",
            Some(&json!({ "to": format!("n{victim}") })),
            &[],
        )
        .unwrap();
        assert_eq!(r.status, 200, "{}", r.body);
    }
    c.wait_until(
        "the multiplex on the victim",
        Duration::from_secs(60),
        |c| {
            placement(c, ctl)
                .get("mux:m")
                .is_some_and(|(n, from)| *n == format!("n{victim}") && from.is_none())
        },
    );
    c.wait_until(
        "the multiplex from the victim",
        Duration::from_secs(30),
        |_| rx.hearing_new(Duration::from_millis(500), push_since),
    );
    // The multiplex page of any node says where it runs.
    let status = api(&c, ctl, "/api/v1/multiplexes/m/status")["data"].clone();
    assert_eq!(status["cluster"]["id"], "mux:m", "{status}");
    assert_eq!(status["cluster"]["node"], format!("n{victim}").as_str());
    // Only the victim sends it.
    let before = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(rx.sources(before).len(), 1);
    let killed = Instant::now();
    c.stop(victim);
    let alive: Vec<usize> = (0..3).filter(|&i| i != victim).collect();
    c.wait_until(
        "the multiplex moved to a surviving node",
        Duration::from_secs(40),
        |c| {
            controller(c, &alive).is_some_and(|ctl| {
                placement(c, ctl)
                    .get("mux:m")
                    .is_some_and(|(n, _)| *n != format!("n{victim}"))
            })
        },
    );
    c.wait_until(
        "the multiplex from the new node",
        Duration::from_secs(40),
        |_| {
            rx.sources(killed + Duration::from_millis(200)).len() == 1
                && rx.hearing(Duration::from_millis(500))
        },
    );
    let ctl = controller(&c, &alive).unwrap();
    let to = index(&placement(&c, ctl)["mux:m"].0);
    assert!(alive.contains(&to));
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        rx.sources(killed + Duration::from_millis(200)).len(),
        1,
        "only the new node sends"
    );
    assert!(rx.hearing(Duration::from_millis(500)));
    let status = api(&c, to, "/api/v1/multiplexes/m/status")["data"].clone();
    assert_eq!(
        status["cluster"]["node"],
        format!("n{to}").as_str(),
        "{status}"
    );
    // The node that does not run it keeps it disabled.
    let other = alive.iter().copied().find(|&i| i != to).unwrap();
    let rows = api(&c, other, "/api/v1/multiplexes")["data"].clone();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != "m" || r["status"] == "off"),
        "{rows}"
    );
    rx.assert_one_sender();
}

/// The node that runs the multiplex stays up but is cut off from the others (a partition, not
/// a crash): its fence ends and its gate closes before the controller lets another node send
/// the multiplex. After the heal there is still one sender.
#[test]
fn a_partitioned_node_stops_its_multiplex_before_another_node_sends_it() {
    let began = Instant::now();
    let rx = Receiver::start();
    let c = start("mux-part", rx.port);
    let ctl = settled(&c, &[0, 1, 2]);
    let victim = (0..3).find(|&i| i != ctl).unwrap();
    // The push to wait for: the victim's, a new sender when the multiplex has to move there
    // (the old node's push goes on until it applied the table, and a victim cut off or killed
    // before it ever sent would leave the survivors' sender as the only one).
    let push_since = if placement(&c, ctl)["mux:m"].0 == format!("n{victim}") {
        began
    } else {
        Instant::now()
    };
    if placement(&c, ctl)["mux:m"].0 != format!("n{victim}") {
        let r = send(
            c.nodes[ctl].api(),
            "POST",
            "/api/v1/cluster/jobs/mux:m/move",
            Some(&json!({ "to": format!("n{victim}") })),
            &[],
        )
        .unwrap();
        assert_eq!(r.status, 200, "{}", r.body);
    }
    c.wait_until(
        "the multiplex on the victim",
        Duration::from_secs(60),
        |c| {
            placement(c, ctl)
                .get("mux:m")
                .is_some_and(|(n, from)| *n == format!("n{victim}") && from.is_none())
        },
    );
    c.wait_until(
        "the multiplex from the victim",
        Duration::from_secs(30),
        |_| rx.hearing_new(Duration::from_millis(500), push_since),
    );
    let others: Vec<usize> = (0..3).filter(|&i| i != victim).collect();
    let cut = Instant::now();
    c.partition(&[victim], &others);
    c.wait_until(
        "the multiplex moved to another node",
        Duration::from_secs(40),
        |c| {
            controller(c, &others).is_some_and(|ctl| {
                placement(c, ctl)
                    .get("mux:m")
                    .is_some_and(|(n, _)| *n != format!("n{victim}"))
            })
        },
    );
    c.wait_until(
        "the multiplex from the new node",
        Duration::from_secs(30),
        |_| rx.sources(cut).len() == 2 && rx.hearing(Duration::from_millis(500)),
    );
    rx.assert_one_sender();
    c.heal();
    std::thread::sleep(Duration::from_secs(6));
    rx.assert_one_sender();
    assert!(
        rx.hearing(Duration::from_millis(500)),
        "still one sender after the heal"
    );
}

/// A manual move (`POST /api/v1/cluster/jobs/mux:m/move`) is break-before-make: the old node
/// stops sending (the controller applies the move to its own gates at once, so this can be
/// within milliseconds of the request) before the new one starts, and afterwards only the new
/// node sends.
#[test]
fn a_moved_multiplex_is_sent_by_one_node_at_a_time() {
    let rx = Receiver::start();
    let c = start("mux-move", rx.port);
    let ctl = settled(&c, &[0, 1, 2]);
    c.wait_until("the multiplex arrives", Duration::from_secs(30), |_| {
        rx.hearing(Duration::from_millis(500))
    });
    let from = index(&placement(&c, ctl)["mux:m"].0);
    let to = (0..3).find(|&i| i != from).unwrap();
    let old = rx.sources(Instant::now() - Duration::from_secs(1));
    assert_eq!(old.len(), 1, "one sender before the move: {old:?}");
    // Only the node of the job runs the multiplex; the others keep it disabled (also the
    // nodes that ran nothing placed since their start).
    let other = (0..3).find(|&i| i != from && i != to).unwrap();
    for i in [to, other] {
        let st = api(&c, i, "/api/v1/multiplexes/m/status")["data"].clone();
        assert_eq!(st["summary"]["status"], "off", "n{i}: {st}");
    }
    let moved = Instant::now();
    let r = send(
        c.nodes[ctl].api(),
        "POST",
        "/api/v1/cluster/jobs/mux:m/move",
        Some(&json!({ "to": format!("n{to}") })),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until(
        "the multiplex on the target",
        Duration::from_secs(40),
        |c| {
            placement(c, ctl)
                .get("mux:m")
                .is_some_and(|(n, from)| *n == format!("n{to}") && from.is_none())
        },
    );
    c.wait_until(
        "the multiplex from the target",
        Duration::from_secs(30),
        |_| {
            rx.sources(moved).iter().any(|s| !old.contains(s))
                && rx.hearing(Duration::from_millis(500))
        },
    );
    std::thread::sleep(Duration::from_secs(2));
    let last = rx.sources(Instant::now() - Duration::from_millis(1500));
    assert_eq!(last.len(), 1, "one sender after the move: {last:?}");
    assert!(
        !old.contains(&last[0]),
        "the target sends, not the old node"
    );
    rx.assert_one_sender();
}

/// The one-sender check passes the handover seen under load and fails an overlap.
#[test]
fn the_one_sender_check_tells_a_handover_from_an_overlap() {
    one_sender::self_test_handover_vs_overlap();
}
