//! The hot-standby pair (task 15.12) end to end: two real `gammity run` processes on loopback
//! (`support/cluster.rs`) with `cluster.standby`, both running the same stream with a UDP
//! output to one receiver, and a TCP listener of the test as their witness. Both started
//! together elect by priority and only the active node sends; killing the active node moves
//! the packets to the other within `dead_after_ms` + 500 ms; a manual switch moves the role
//! (demote first, then promote) and is refused while the peer is down; `gammity cluster
//! status --exit-code` answers 0 on the active node and 3 on the passive one.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};

/// `cluster.standby.dead_after_ms` of the pair.
const DEAD_AFTER_MS: u64 = 2000;

fn fixture() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/h264_aac_spts.ts")
        .display()
        .to_string()
}

/// Every datagram that reaches the receiver: when, and from which source port.
struct Receiver {
    port: u16,
    log: Arc<Mutex<Vec<(Instant, u16)>>>,
    stop: Arc<AtomicBool>,
}

impl Receiver {
    fn start() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let port = sock.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (l, s) = (Arc::clone(&log), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 65536];
            while !s.load(Ordering::Relaxed) {
                if let Ok((_, from)) = sock.recv_from(&mut buf) {
                    l.lock().unwrap().push((Instant::now(), from.port()));
                }
            }
        });
        Self { port, log, stop }
    }

    /// The source ports of the datagrams that arrived after `since`.
    fn sources_since(&self, since: Instant) -> BTreeSet<u16> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| *t >= since)
            .map(|(_, p)| *p)
            .collect()
    }

    /// The first datagram after `since` from a port other than `old`.
    fn first_other_since(&self, since: Instant, old: u16) -> Option<(Instant, u16)> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .find(|(t, p)| *t >= since && *p != old)
            .copied()
    }

    /// The last datagram from `port`.
    fn last_from(&self, port: u16) -> Option<Instant> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(_, p)| *p == port)
            .map(|(t, _)| *t)
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Pair {
    cluster: TestCluster,
    receiver: Receiver,
    _witness: TcpListener,
}

/// Two nodes; `n1` ranks higher (priority 200 against 100). Both run stream `tv` (a looping
/// file) with a UDP output to the receiver.
fn start(tag: &str) -> Pair {
    let receiver = Receiver::start();
    let witness = TcpListener::bind("127.0.0.1:0").unwrap();
    let witness_url = format!("tcp://127.0.0.1:{}", witness.local_addr().unwrap().port());
    let streams = json!([ {
        "id": "tv",
        "inputs": [ { "id": "f", "type": "file", "path": fixture() } ],
        "outputs": [ { "type": "udp", "id": "mc", "address": "127.0.0.1", "port": receiver.port } ],
    } ]);
    let standby = |peer: &str, priority: u32| {
        json!({ "standby": {
            "peer": peer,
            "priority": priority,
            "dead_after_ms": DEAD_AFTER_MS,
            "witness": [witness_url],
        } })
    };
    let options = Options {
        roles: vec![(0, json!(["ingest"])), (1, json!(["ingest"]))],
        extra: (0..2).map(|i| (i, json!({ "streams": streams }))).collect(),
        cluster_extra: vec![(0, standby("n1", 100)), (1, standby("n0", 200))],
        ..Options::default()
    };
    Pair {
        cluster: TestCluster::start(tag, 2, &options),
        receiver,
        _witness: witness,
    }
}

fn standby(c: &TestCluster, i: usize) -> Value {
    get(c.nodes[i].api(), "/api/v1/cluster/standby", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn role(c: &TestCluster, i: usize) -> String {
    standby(c, i)["role"].as_str().unwrap_or("").to_owned()
}

fn roles_are(c: &TestCluster, active: usize, passive: usize) -> bool {
    role(c, active) == "active" && role(c, passive) == "passive"
}

fn switch(c: &TestCluster, i: usize, body: &Value) -> support::cluster::Reply {
    send(
        c.nodes[i].api(),
        "POST",
        "/api/v1/cluster/standby/switch",
        Some(body),
        &[],
    )
    .unwrap()
}

/// Waits until datagrams arrive and returns the port of the only sender of the last second.
fn settled_sender(p: &Pair) -> u16 {
    p.cluster
        .wait_until("datagrams at the receiver", Duration::from_secs(20), |_| {
            !p.receiver
                .sources_since(Instant::now() - Duration::from_millis(500))
                .is_empty()
        });
    let since = Instant::now();
    std::thread::sleep(Duration::from_millis(1500));
    let sources = p.receiver.sources_since(since);
    assert_eq!(sources.len(), 1, "one sender only: {sources:?}");
    *sources.iter().next().unwrap()
}

fn exit_code(c: &TestCluster, i: usize) -> Option<i32> {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args([
            "cluster",
            "status",
            "--exit-code",
            "--url",
            &format!("http://{}", c.nodes[i].api()),
            "--token",
            support::test_auth::TOKEN,
        ])
        .output()
        .unwrap();
    out.status.code()
}

/// Runs the `vrrp_script` command of `packaging/keepalived.conf.example` against node `i`:
/// the same arguments, with this build of gammity, the node's config file and a token file.
fn example_script(c: &TestCluster, i: usize) -> Option<i32> {
    let example = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/keepalived.conf.example"),
    )
    .unwrap();
    let line = example
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("script \""))
        .expect("a script line");
    let command = line.trim_start_matches("script \"").trim_end_matches('"');
    let token = c.nodes[i].dir.join("keepalived.token");
    std::fs::write(&token, format!("{}\n", support::test_auth::TOKEN)).unwrap();
    let mut words = command.split_whitespace();
    assert_eq!(words.next(), Some("/usr/local/bin/gammity"));
    let args: Vec<String> = words
        .map(|w| match w {
            "/etc/gammity/gammity.json" => c.nodes[i].config_path().display().to_string(),
            "/etc/gammity/keepalived.token" => token.display().to_string(),
            other => other.to_owned(),
        })
        .collect();
    std::process::Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(&args)
        .output()
        .unwrap()
        .status
        .code()
}

#[test]
fn both_started_together_elect_by_priority_and_only_the_active_sends() {
    let p = start("standby-elect");
    let c = &p.cluster;
    c.wait_until("n1 active, n0 passive", Duration::from_secs(20), |c| {
        roles_are(c, 1, 0)
    });
    // Whichever heard the other first decided by rank; the other followed its role.
    let v = standby(c, 1);
    let reasons = [standby(c, 0)["reason"].clone(), v["reason"].clone()];
    assert!(
        reasons
            .iter()
            .any(|r| r == "both nodes started together and the rank decided"),
        "{reasons:?}"
    );
    assert_eq!(v["peer"]["up"], true, "{v}");
    assert_eq!(v["witness"], "up", "{v}");
    c.wait_until("n0 hears n1 active", Duration::from_secs(5), |c| {
        standby(c, 0)["peer"]["role"] == "active"
    });
    settled_sender(&p);
    // keepalived's view.
    assert_eq!(exit_code(c, 1), Some(0));
    assert_eq!(exit_code(c, 0), Some(3));
    assert_eq!(example_script(c, 1), Some(0));
    assert_eq!(example_script(c, 0), Some(3));
    // Status and metrics.
    let overview = get(c.nodes[0].api(), "/api/v1/cluster", &[])
        .unwrap()
        .json();
    assert_eq!(overview["data"]["standby"]["role"], "passive", "{overview}");
    let metrics = get(c.nodes[1].api(), "/metrics", &[]).unwrap().body;
    assert!(
        metrics.contains("gammity_cluster_standby_active 1"),
        "{metrics}"
    );
    let metrics = get(c.nodes[0].api(), "/metrics", &[]).unwrap().body;
    assert!(
        metrics.contains("gammity_cluster_standby_state{state=\"passive\"} 1"),
        "{metrics}"
    );
}

#[test]
fn killing_the_active_moves_the_packets_within_dead_after() {
    let mut p = start("standby-kill");
    p.cluster
        .wait_until("n1 active, n0 passive", Duration::from_secs(20), |c| {
            roles_are(c, 1, 0)
        });
    let old = settled_sender(&p);
    p.cluster.stop(1);
    let killed = Instant::now();
    let budget = Duration::from_millis(DEAD_AFTER_MS + 500);
    p.cluster
        .wait_until("datagrams from n0", budget + Duration::from_secs(5), |_| {
            p.receiver.first_other_since(killed, old).is_some()
        });
    let (at, _) = p.receiver.first_other_since(killed, old).unwrap();
    let took = at - killed;
    assert!(
        took <= budget,
        "the other node sent after {took:?} (budget {budget:?})"
    );
    assert_eq!(role(&p.cluster, 0), "active");
    assert_eq!(
        standby(&p.cluster, 0)["reason"],
        "the peer does not answer and the witnesses are reachable"
    );
    // A switch with the peer down is refused unless forced.
    let r = switch(&p.cluster, 0, &json!({}));
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "peer_down", "{}", r.body);
    // The killed node comes back and stays passive (no preempt).
    p.cluster.restart(1);
    p.cluster
        .wait_until("n1 back as passive", Duration::from_secs(20), |c| {
            roles_are(c, 0, 1)
        });
    std::thread::sleep(Duration::from_secs(2));
    assert!(roles_are(&p.cluster, 0, 1));
    assert_eq!(
        standby(&p.cluster, 1)["reason"],
        "the peer is active",
        "{}",
        standby(&p.cluster, 1)
    );
}

#[test]
fn a_manual_switch_moves_the_role_without_two_senders() {
    let p = start("standby-switch");
    let c = &p.cluster;
    c.wait_until("n1 active, n0 passive", Duration::from_secs(20), |c| {
        roles_are(c, 1, 0)
    });
    let old = settled_sender(&p);
    // Asked on the passive node: the active peer steps down first, then n0 takes over.
    let asked = Instant::now();
    let r = switch(c, 0, &json!({}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["data"]["role"], "active", "{}", r.body);
    assert!(roles_are(c, 0, 1));
    c.wait_until("datagrams from n0", Duration::from_secs(5), |_| {
        p.receiver.first_other_since(asked, old).is_some()
    });
    let (first_new, new) = p.receiver.first_other_since(asked, old).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let last_old = p.receiver.last_from(old).unwrap();
    assert!(
        last_old <= first_new,
        "n1 still sent {:?} after n0 began",
        last_old - first_new
    );
    assert_eq!(
        p.receiver
            .sources_since(Instant::now() - Duration::from_millis(400)),
        BTreeSet::from([new])
    );
    assert_eq!(standby(c, 1)["reason"], "switched by hand");
    // n1 ranks higher but does not take the role back by itself.
    std::thread::sleep(Duration::from_secs(2));
    assert!(roles_are(c, 0, 1));
    // And back, asked on the active node this time.
    let r = switch(c, 0, &json!({}));
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until("n1 active again", Duration::from_secs(5), |c| {
        roles_are(c, 1, 0)
    });
}
