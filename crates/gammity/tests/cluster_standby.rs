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

/// `dead_after_ms` of the pair that is started together: a node that has not heard its peer
/// within it decides alone, so "together" means within this window. Under heavy parallel load
/// the second process can come up many seconds after the first; the longest window the config
/// allows keeps the premise of the test true. Only the start depends on it: two deciding nodes
/// that hear each other decide at once.
const TOGETHER_MS: u64 = 60_000;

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
    start_with(tag, None, DEAD_AFTER_MS)
}

/// [`start`] with `dead_after_ms` for the pair; with `ecmg` (a port) the stream is
/// Simulcrypt-scrambled by CA system `cas1` with `fail: "open"`, and both nodes also serve it
/// over HTTP-TS on their API port (HLS and DASH cannot carry a Simulcrypt stream).
fn start_with(tag: &str, ecmg: Option<u16>, dead_after_ms: u64) -> Pair {
    let receiver = Receiver::start();
    let witness = TcpListener::bind("127.0.0.1:0").unwrap();
    let witness_url = format!("tcp://127.0.0.1:{}", witness.local_addr().unwrap().port());
    let mut stream = json!({
        "id": "tv",
        "inputs": [ { "id": "f", "type": "file", "path": fixture() } ],
        "outputs": [ { "type": "udp", "id": "mc", "address": "127.0.0.1", "port": receiver.port } ],
    });
    let mut extra = json!({});
    if let Some(port) = ecmg {
        stream["scramble"] = json!({ "cas": [ { "id": "cas1", "ecm_pid": 7000 } ] });
        stream["outputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "type": "http_ts", "id": "http" }));
        extra["cas"] = json!([ {
            "id": "cas1", "super_cas_id": "7F010000", "fail": "open",
            "ecmg": { "host": "127.0.0.1", "port": port, "channel_id": 1, "cp_s": 1 }
        } ]);
    }
    extra["streams"] = json!([stream]);
    let standby = |peer: &str, priority: u32| {
        json!({ "standby": {
            "peer": peer,
            "priority": priority,
            "dead_after_ms": dead_after_ms,
            "witness": [witness_url],
        } })
    };
    let options = Options {
        roles: vec![(0, json!(["ingest"])), (1, json!(["ingest"]))],
        extra: (0..2).map(|i| (i, extra.clone())).collect(),
        play: if ecmg.is_some() {
            vec![0, 1]
        } else {
            Vec::new()
        },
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

/// Waits until the pair settled with `n1` active and `n0` passive, where the tests of failover
/// and switching start from. Started together the pair decides by rank (`n1`); under heavy
/// parallel load the second process can come up after the first one's `dead_after_ms`, and
/// then `n0` took the role alone and `n1` followed it (both by the rules, see
/// [`both_started_together_elect_by_priority_and_only_the_active_sends`] for the start
/// itself). Then `n0` is restarted: `n1` takes over and `n0` comes back passive.
fn settle_with_n1_active(p: &mut Pair) {
    p.cluster.wait_until(
        "one node active, one passive",
        Duration::from_secs(20),
        |c| roles_are(c, 1, 0) || roles_are(c, 0, 1),
    );
    if roles_are(&p.cluster, 0, 1) {
        eprintln!("n0 took the role alone at the start: restarting it");
        p.cluster.stop(0);
        p.cluster
            .wait_until("n1 active", Duration::from_secs(20), |c| {
                role(c, 1) == "active"
            });
        p.cluster.restart(0);
    }
    p.cluster
        .wait_until("n1 active, n0 passive", Duration::from_secs(20), |c| {
            roles_are(c, 1, 0)
        });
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
/// the same arguments, with this build of gammity, the node's API URL and a token file. It names
/// no config file: `--url` alone must do.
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
            "http://127.0.0.1:8000" => format!("http://{}", c.nodes[i].api()),
            "/etc/keepalived/gammity.token" => token.display().to_string(),
            other => other.to_owned(),
        })
        .collect();
    assert!(
        !args.iter().any(|a| a == "-c" || a == "--config"),
        "{args:?}"
    );
    std::process::Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(&args)
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap()
        .status
        .code()
}

#[test]
fn both_started_together_elect_by_priority_and_only_the_active_sends() {
    let p = start_with("standby-elect", None, TOGETHER_MS);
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
    // Nodes that hear each other at once decide by rank before their first witness rounds
    // are in (a witness is "unknown" until a round answers), so the witness is awaited.
    c.wait_until("n1 sees the witness", Duration::from_secs(10), |c| {
        standby(c, 1)["witness"] == "up"
    });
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
    settle_with_n1_active(&mut p);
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
    let mut p = start("standby-switch");
    settle_with_n1_active(&mut p);
    let c = &p.cluster;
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

/// About `bytes` of `/play/tv` of node `i` (HTTP/1.0, so the body is not chunked), as TS
/// packets.
fn read_ts(c: &TestCluster, i: usize, bytes: usize) -> Vec<[u8; 188]> {
    use std::io::{Read, Write};
    let mut conn = std::net::TcpStream::connect(c.nodes[i].api()).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    conn.write_all(b"GET /play/tv HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut body = Vec::new();
    let mut chunk = [0u8; 16384];
    while body.len() < bytes {
        let n = conn.read(&mut chunk).unwrap();
        assert!(
            n > 0,
            "connection closed: {}",
            String::from_utf8_lossy(&body)
        );
        body.extend_from_slice(&chunk[..n]);
    }
    let start = body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&body[..start]).into_owned();
    assert!(
        head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200"),
        "{head}"
    );
    let ts = &body[start..];
    let sync = ts.iter().position(|b| *b == 0x47).unwrap();
    ts[sync..].as_chunks::<188>().0.to_vec()
}

/// Whether the elementary streams of `packets` (payload packets outside PSI, the ECM PID and
/// null packets) are all scrambled, and whether ECMs are in it.
fn scrambled_with_ecms(packets: &[[u8; 188]]) -> (bool, bool, usize) {
    let pid = |p: &[u8; 188]| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
    let es: Vec<&[u8; 188]> = packets
        .iter()
        .filter(|p| {
            let pid = pid(p);
            pid >= 0x20 && pid != 7000 && pid != 0x1FFF && p[3] & 0x10 != 0 && !is_psi(packets, pid)
        })
        .collect();
    let all = !es.is_empty() && es.iter().all(|p| p[3] >> 6 >= 2);
    let ecms = packets.iter().any(|p| pid(p) == 7000);
    (all, ecms, es.len())
}

/// Whether `pid` carries sections (PMT): a payload unit start with a pointer field and a
/// table id below 0x80 that is not PES (`00 00 01`).
fn is_psi(packets: &[[u8; 188]], pid: u16) -> bool {
    packets.iter().any(|p| {
        let this = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        this == pid && p[1] & 0x40 != 0 && p[3] >> 6 == 0 && p[4..7] != [0, 0, 1]
    })
}

fn status(c: &TestCluster, i: usize) -> Value {
    get(c.nodes[i].api(), "/api/v1/streams/tv/status", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

/// Task 15.12, Simulcrypt in a pair: the ECMG is connected on the active node only. The
/// passive node never sends clear (`fail: "open"` is not honoured in a pair), its pull
/// outputs answer `503 standby_passive`, and after a switch it scrambles with ECMs and serves.
#[test]
fn a_passive_node_never_serves_a_simulcrypt_stream_in_clear() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ecmg = rt
        .block_on(gammity_cas::testing::FakeEcmg::start(
            gammity_cas::testing::FakeEcmgConfig::new(0x7F01_0000),
        ))
        .unwrap();
    let mut p = start_with("standby-cas", Some(ecmg.port()), DEAD_AFTER_MS);
    settle_with_n1_active(&mut p);
    let c = &p.cluster;
    // The active node scrambles with ECMs.
    c.wait_until("n1 scrambles with ECMs", Duration::from_secs(20), |c| {
        status(c, 1)["scramble"]["state"] == "scrambling"
    });
    let (all, ecms, n) = scrambled_with_ecms(&read_ts(c, 1, 400_000));
    assert!(
        all && ecms && n > 100,
        "active: scrambled {all}, ECMs {ecms}, {n} packets"
    );
    // The passive node: fail closed (never clear) and its ECMG link waits.
    let st = status(c, 0);
    assert_eq!(st["scramble"]["state"], "fail_closed", "{st}");
    assert_eq!(st["scramble"]["cas"][0]["ecmg"], "standby", "{st}");
    // Its pull outputs refuse with 503 standby_passive.
    for path in ["/play/tv", "/play/tv.ts"] {
        let r = get(c.nodes[0].api(), path, &[("Host", "localhost")]).unwrap();
        assert_eq!(r.status, 503, "{path}: {}", r.body);
        assert!(r.body.starts_with("standby_passive"), "{path}: {}", r.body);
        assert_eq!(r.header("retry-after"), Some("2"), "{path}");
    }
    // Only the active node sends on the push output.
    settled_sender(&p);
    // A switch: n0 takes over, connects to the ECMG and serves scrambled with ECMs.
    let r = switch(c, 0, &json!({}));
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until("n0 scrambles with ECMs", Duration::from_secs(20), |c| {
        status(c, 0)["scramble"]["state"] == "scrambling"
    });
    let (all, ecms, n) = scrambled_with_ecms(&read_ts(c, 0, 400_000));
    assert!(
        all && ecms && n > 100,
        "promoted: scrambled {all}, ECMs {ecms}, {n} packets"
    );
    let r = get(c.nodes[1].api(), "/play/tv", &[("Host", "localhost")]).unwrap();
    assert_eq!(r.status, 503, "{}", r.body);
    drop(ecmg);
}
