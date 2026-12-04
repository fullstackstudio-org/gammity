//! Stage derivation (task 15.7) end to end: four real `gammity run` processes on loopback
//! (`support/cluster.rs`), two ingest nodes (`n0`, `n1`, group `in`) and two deliver nodes
//! (`n2`, `n3`, group `edge`), with placed streams that only the scheduler places:
//!
//! - `tv`: a looping file, an HTTP-TS output for viewers (stage `deliver`) and a UDP push
//!   (stage `ingest`, so the ingest job is exclusive) to a receiver of the test that counts
//!   the sources it hears from;
//! - `web`: the same without the push (a shared job).
//!
//! A placed stream plays on both deliver nodes, pulled over the link from the node that
//! ingests it; a drain moves the ingest with at most one discontinuity for the viewers and no
//! reconnect; killing the ingest node moves the job and the viewers recover within
//! `dead_after_ms` + 5 s; with the controller down every viewer keeps playing. Throughout, the
//! UDP receiver never hears the push from two nodes at once (their datagrams never
//! interleave).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get, send};

/// `dead_after_ms` of the harness.
const DEAD_AFTER: Duration = Duration::from_millis(2000);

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

fn jobs(c: &TestCluster, i: usize) -> Value {
    api(c, i, "/api/v1/cluster/jobs")["data"].clone()
}

/// Job id -> (node, handover_from), as node `i` has it.
fn placement(c: &TestCluster, i: usize) -> BTreeMap<String, (String, Option<String>)> {
    jobs(c, i)["jobs"]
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

/// What a viewer saw.
#[derive(Default)]
struct ViewerLog {
    /// When stream bytes arrived (not the response head).
    arrivals: Vec<Instant>,
    /// Times the connection ended.
    reconnects: usize,
    /// When a continuity error was seen (per PID tracking).
    cc_errors: Vec<Instant>,
}

/// A player reading `/play/<stream>` of `addr`, reconnecting when the connection ends.
struct Viewer {
    log: Arc<Mutex<ViewerLog>>,
    stop: Arc<AtomicBool>,
}

impl Viewer {
    fn start(addr: SocketAddr, stream: &str) -> Self {
        let log = Arc::new(Mutex::new(ViewerLog::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (l, s, path) = (
            Arc::clone(&log),
            Arc::clone(&stop),
            format!("/play/{stream}"),
        );
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                let Ok(mut conn) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                conn.set_read_timeout(Some(Duration::from_millis(200)))
                    .unwrap();
                let _ = conn.write_all(
                    format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
                );
                let mut buf = vec![0u8; 64 * 1024];
                let mut head: Vec<u8> = Vec::new();
                let mut in_body = false;
                let mut ok = false;
                let mut pending: Vec<u8> = Vec::new();
                let mut cc: BTreeMap<u16, u8> = BTreeMap::new();
                while !s.load(Ordering::SeqCst) {
                    match conn.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut data = &buf[..n];
                            let had = pending.len();
                            if !in_body {
                                head.extend_from_slice(data);
                                let Some(p) = head.windows(4).position(|w| w == b"\r\n\r\n") else {
                                    continue;
                                };
                                ok = head.starts_with(b"HTTP/1.1 200")
                                    || head.starts_with(b"HTTP/1.0 200");
                                in_body = true;
                                pending.extend_from_slice(&head[p + 4..]);
                                data = &[];
                                if !ok {
                                    break;
                                }
                            }
                            pending.extend_from_slice(data);
                            // Only stream bytes count as playing: the deliver node answers
                            // 200 at once and holds the body until its pull of the ingest
                            // node is on air, which can take seconds after a move.
                            if pending.len() == had {
                                continue;
                            }
                            let now = Instant::now();
                            let mut log = l.lock().unwrap();
                            log.arrivals.push(now);
                            // Align and check continuity per PID.
                            while pending.len() >= 188 {
                                if pending[0] != 0x47 {
                                    pending.remove(0);
                                    continue;
                                }
                                let p: Vec<u8> = pending.drain(..188).collect();
                                let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
                                let afc = (p[3] >> 4) & 0x3;
                                let counter = p[3] & 0x0F;
                                if pid == 0x1FFF || afc & 0x1 == 0 {
                                    continue;
                                }
                                if let Some(prev) = cc.insert(pid, counter)
                                    && counter != (prev + 1) & 0x0F
                                    && counter != prev
                                {
                                    log.cc_errors.push(now);
                                }
                            }
                        }
                        Err(_) => {}
                    }
                }
                if ok {
                    l.lock().unwrap().reconnects += 1;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        Self { log, stop }
    }

    /// Whether bytes arrived in the last `window`.
    fn playing(&self, window: Duration) -> bool {
        self.log
            .lock()
            .unwrap()
            .arrivals
            .last()
            .is_some_and(|t| t.elapsed() < window)
    }

    /// The longest gap between arrivals after `since`.
    fn longest_gap(&self, since: Instant) -> Duration {
        let log = self.log.lock().unwrap();
        let mut last = since;
        let mut longest = Duration::ZERO;
        for t in log.arrivals.iter().filter(|t| **t >= since) {
            longest = longest.max(t.duration_since(last));
            last = *t;
        }
        longest.max(last.elapsed())
    }

    /// The first arrival after `since`.
    fn first_after(&self, since: Instant) -> Option<Instant> {
        self.log
            .lock()
            .unwrap()
            .arrivals
            .iter()
            .find(|t| **t > since)
            .copied()
    }

    /// Discontinuities after `since`: continuity errors less than a second apart are one.
    fn discontinuities(&self, since: Instant) -> usize {
        let log = self.log.lock().unwrap();
        let mut events = 0;
        let mut last: Option<Instant> = None;
        for t in log.cc_errors.iter().filter(|t| **t >= since) {
            if last.is_none_or(|l| t.duration_since(l) > Duration::from_secs(1)) {
                events += 1;
            }
            last = Some(*t);
        }
        events
    }

    fn reconnects(&self) -> usize {
        self.log.lock().unwrap().reconnects
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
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
    /// `since`. After a move the old node's push goes on until it applied the table, so
    /// [`Receiver::hearing`] alone can still be the old sender.
    fn hearing_new(&self, window: Duration, since: Instant) -> bool {
        let seen = self.seen.lock().unwrap();
        let Some((last, from)) = seen.last() else {
            return false;
        };
        last.elapsed() < window
            && seen
                .iter()
                .find(|(_, f)| f == from)
                .is_some_and(|(first, _)| *first >= since)
    }

    /// Asserts that the push is never sent by two nodes at once: no datagram of another source
    /// lies between two datagrams of one source that arrived less than 200 ms apart (the
    /// source was sending on both sides of it).
    ///
    /// The check reads the order of the datagrams, not the gap between two senders: the socket
    /// queue keeps the order in which the kernel received them even when this thread is
    /// starved, and a move is break-before-make with no minimum gap (under load the old node
    /// can apply the table late and its report then reach the controller within 100 ms, so
    /// the new sender follows the old one's last datagram by about 100 ms). An overlap of the
    /// two senders longer than the push's datagram interval (tens of ms) interleaves them.
    fn assert_one_sender(&self) {
        let seen = self.seen.lock().unwrap();
        let window = Duration::from_millis(200);
        for (i, (t, from)) in seen.iter().enumerate() {
            let Some(next) = seen[i + 1..].iter().position(|(_, f)| f == from) else {
                continue;
            };
            let (u, _) = seen[i + 1 + next];
            if next > 0 && u.duration_since(*t) <= window {
                panic!(
                    "two nodes sent the exclusive push at once: {} between two datagrams of {from} \
                     {:?} apart; runs:\n{}",
                    seen[i + 1].1,
                    u.duration_since(*t),
                    runs(&seen)
                );
            }
        }
    }
}

/// The datagrams as runs of one source: first and last arrival (ms after the first datagram),
/// source, count, and the longest gap between two reads inside the run, for a failure message.
fn runs(seen: &[(Instant, SocketAddr)]) -> String {
    let Some((start, _)) = seen.first() else {
        return String::new();
    };
    let ms = |t: &Instant| t.duration_since(*start).as_millis();
    let mut out = String::new();
    let mut i = 0;
    while i < seen.len() {
        let mut j = i;
        let mut gap = Duration::ZERO;
        while j + 1 < seen.len() && seen[j + 1].1 == seen[i].1 {
            gap = gap.max(seen[j + 1].0.duration_since(seen[j].0));
            j += 1;
        }
        let before = (i > 0).then(|| seen[i].0.duration_since(seen[i - 1].0));
        out.push_str(&format!(
            "  {}..{} ms from {}: {} datagrams, longest gap {:?}, {:?} after the previous run\n",
            ms(&seen[i].0),
            ms(&seen[j].0),
            seen[i].1,
            j - i + 1,
            gap,
            before
        ));
        i = j + 1;
    }
    out
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn start(tag: &str, push_port: u16) -> TestCluster {
    start_with(tag, push_port, json!({}))
}

/// [`start`] with extra keys on the UDP push output (`cbr_kbps` for the paced path).
fn start_with(tag: &str, push_port: u16, push_extra: Value) -> TestCluster {
    let file = fixture();
    let mut push = json!({ "type": "udp", "id": "mc", "address": "127.0.0.1", "port": push_port });
    for (k, v) in push_extra.as_object().into_iter().flatten() {
        push[k] = v.clone();
    }
    let input = json!([ { "id": "f", "type": "file", "path": file, "loop": true } ]);
    let streams = json!([
        {
            "id": "tv",
            "inputs": input,
            "outputs": [ { "type": "http_ts", "id": "play" }, push ],
            "placement": { "ingest": "in", "deliver": ["edge"], "bitrate_mbps": 2 }
        },
        {
            "id": "web",
            "inputs": input,
            "outputs": [ { "type": "http_ts", "id": "play" } ],
            "placement": { "ingest": "in", "deliver": ["edge"], "bitrate_mbps": 2 }
        }
    ]);
    let groups = json!({ "groups": [
        { "id": "in", "nodes": ["n0", "n1"], "roles": ["ingest"] },
        { "id": "edge", "nodes": ["n2", "n3"], "roles": ["deliver"] }
    ] });
    let options = Options {
        play: (0..4).collect(),
        roles: vec![
            (0, json!(["controller", "ingest"])),
            (1, json!(["controller", "ingest"])),
            (2, json!(["controller", "deliver"])),
            (3, json!(["deliver"])),
        ],
        extra: (0..4).map(|i| (i, json!({ "streams": streams }))).collect(),
        cluster_extra: (0..4).map(|i| (i, groups.clone())).collect(),
        ..Options::default()
    };
    TestCluster::start(tag, 4, &options)
}

/// Waits until both jobs are placed (and not moving) and returns the controller and the
/// ingest node of each stream.
fn settled(c: &TestCluster, alive: &[usize]) -> (usize, BTreeMap<String, usize>) {
    // Placed, and still the same (controller, term, table) three seconds later: the start
    // of the cluster may need a second election.
    let snapshot = |c: &TestCluster| {
        controller(c, alive).and_then(|ctl| {
            let v = jobs(c, ctl);
            let p = placement(c, ctl);
            ["ingest:tv", "ingest:web"]
                .iter()
                .all(|j| p.get(*j).is_some_and(|(_, from)| from.is_none()))
                .then(|| (ctl, v["term"].clone(), p))
        })
    };
    c.wait_until("both jobs placed for good", Duration::from_secs(60), |c| {
        snapshot(c).is_some_and(|a| {
            std::thread::sleep(Duration::from_secs(3));
            snapshot(c) == Some(a)
        })
    });
    let ctl = controller(c, alive).unwrap();
    let ingest = placement(c, ctl)
        .into_iter()
        .map(|(j, (n, _))| (j.trim_start_matches("ingest:").to_owned(), index(&n)))
        .collect();
    (ctl, ingest)
}

fn viewers(c: &TestCluster, stream: &str) -> Vec<Viewer> {
    let v: Vec<Viewer> = [2, 3]
        .iter()
        .map(|&i| Viewer::start(c.nodes[i].api(), stream))
        .collect();
    c.wait_until(
        "the stream plays on both deliver nodes",
        Duration::from_secs(40),
        |_| v.iter().all(|v| v.playing(Duration::from_millis(500))),
    );
    v
}

#[test]
fn a_placed_stream_plays_on_the_deliver_nodes_and_a_drain_moves_its_ingest() {
    let rx = Receiver::start();
    let c = start("stage-drain", rx.port);
    let (ctl, ingest) = settled(&c, &[0, 1, 2, 3]);
    let tv = viewers(&c, "tv");
    let src = ingest["tv"];
    c.wait_until("the push arrives", Duration::from_secs(20), |_| {
        rx.hearing(Duration::from_millis(500))
    });
    // Only the ingest node runs the inputs and the push; the deliver nodes pull it.
    c.wait_until("the hops are known", Duration::from_secs(20), |c| {
        let v = api(c, 2, "/api/v1/cluster/streams/tv")["data"].clone();
        v["ingest"]["node"] == format!("n{src}").as_str()
            && v["hops"].as_array().is_some_and(|h| {
                h.len() == 2
                    && h.iter()
                        .all(|h| h["stage"] == "deliver" && h["bitrate_bps"].as_u64() > Some(0))
            })
    });
    let other = 1 - src;
    let rows = api(&c, other, "/api/v1/streams")["data"].clone();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != "tv" || r["enabled"] == false),
        "the other ingest node runs nothing of tv: {rows}"
    );
    // A drain of the ingest node moves the ingest; the viewers stay connected with at most
    // one discontinuity, and the push is never sent twice.
    let before = Instant::now();
    let reconnects: Vec<usize> = tv.iter().map(Viewer::reconnects).collect();
    let path = format!("/api/v1/cluster/nodes/n{src}/drain");
    let r = send(c.nodes[ctl].api(), "POST", &path, None, &[]).unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until(
        "both jobs left the drained node",
        Duration::from_secs(60),
        |c| {
            let p = placement(c, ctl);
            ["ingest:tv", "ingest:web"].iter().all(|j| {
                p.get(*j)
                    .is_some_and(|(n, from)| *n == format!("n{other}") && from.is_none())
            })
        },
    );
    c.wait_until(
        "the push from the new node",
        Duration::from_secs(20),
        |_| rx.sources(before).len() == 2 && rx.hearing(Duration::from_millis(500)),
    );
    std::thread::sleep(Duration::from_secs(3));
    for (v, r) in tv.iter().zip(reconnects) {
        assert!(v.playing(Duration::from_millis(500)));
        assert_eq!(v.reconnects(), r, "the viewer stayed connected");
        assert!(
            v.discontinuities(before) <= 1,
            "{} discontinuities",
            v.discontinuities(before)
        );
        assert!(v.longest_gap(before) < Duration::from_secs(3));
    }
    rx.assert_one_sender();
}

#[test]
fn a_killed_ingest_node_moves_its_jobs_and_the_viewers_recover() {
    let began = Instant::now();
    let rx = Receiver::start();
    let mut c = start("stage-kill", rx.port);
    let (ctl, ingest) = settled(&c, &[0, 1, 2, 3]);
    // Both jobs on the ingest node that is not the controller (if one of them is).
    let victim = if ctl < 2 { 1 - ctl } else { ingest["web"] };
    // The push to wait for: the victim's, a new sender when tv has to move there.
    let push_since = if ingest["tv"] == victim {
        began
    } else {
        Instant::now()
    };
    for job in ["ingest:tv", "ingest:web"] {
        if placement(&c, ctl)[job].0 != format!("n{victim}") {
            let path = format!("/api/v1/cluster/jobs/{job}/move");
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
    c.wait_until("both jobs on the victim", Duration::from_secs(60), |c| {
        let p = placement(c, ctl);
        ["ingest:tv", "ingest:web"].iter().all(|j| {
            p.get(*j)
                .is_some_and(|(n, from)| *n == format!("n{victim}") && from.is_none())
        })
    });
    let web = viewers(&c, "web");
    let tv = viewers(&c, "tv");
    c.wait_until("the push from the victim", Duration::from_secs(20), |_| {
        rx.hearing_new(Duration::from_millis(500), push_since)
    });
    std::thread::sleep(Duration::from_secs(1));
    let killed = Instant::now();
    c.stop(victim);
    // The shared job: the viewers recover within dead_after_ms + 5 s.
    let budget = DEAD_AFTER + Duration::from_secs(5);
    c.wait_until("web plays again", budget + Duration::from_secs(5), |_| {
        web.iter()
            .all(|v| v.first_after(killed + Duration::from_millis(300)).is_some())
    });
    for v in &web {
        let back = v
            .first_after(killed + Duration::from_millis(300))
            .unwrap()
            .duration_since(killed);
        assert!(back <= budget, "web came back after {back:?}");
    }
    // The exclusive job moves after the fence; its viewers follow. The survivor is a source
    // first heard after the kill: the victim's last datagrams (sent while it was being killed,
    // or still queued at a starved receiver) also arrive after `killed`, and so do bytes a
    // loaded deliver node had not passed on yet.
    c.wait_until(
        "the push from the survivor",
        Duration::from_secs(30),
        |_| rx.hearing_new(Duration::from_millis(500), killed),
    );
    let pushed = Instant::now();
    c.wait_until("tv plays again", Duration::from_secs(30), |_| {
        tv.iter().all(|v| v.first_after(pushed).is_some())
    });
    let survivor = 1 - victim;
    let ctl = controller(&c, &[survivor, 2, 3]).unwrap_or(ctl);
    assert_eq!(
        placement(&c, ctl)["ingest:tv"].0,
        format!("n{survivor}"),
        "tv runs on the surviving ingest node"
    );
    rx.assert_one_sender();
}

#[test]
fn with_the_controller_down_everything_keeps_playing() {
    let rx = Receiver::start();
    let mut c = start("stage-ctl", rx.port);
    let (ctl, ingest) = settled(&c, &[0, 1, 2, 3]);
    // The jobs away from the controller, so its loss moves nothing.
    if ctl < 2 {
        let path = format!("/api/v1/cluster/nodes/n{ctl}/drain");
        let r = send(c.nodes[ctl].api(), "POST", &path, None, &[]).unwrap();
        assert_eq!(r.status, 200, "{}", r.body);
        c.wait_until(
            "the controller ingests nothing",
            Duration::from_secs(60),
            |c| {
                let p = placement(c, ctl);
                ["ingest:tv", "ingest:web"].iter().all(|j| {
                    p.get(*j)
                        .is_some_and(|(n, from)| *n != format!("n{ctl}") && from.is_none())
                })
            },
        );
    }
    let _ = ingest;
    // Viewers on the deliver nodes that stay up.
    let edges: Vec<usize> = [2, 3].into_iter().filter(|&i| i != ctl).collect();
    let web: Vec<Viewer> = edges
        .iter()
        .map(|&i| Viewer::start(c.nodes[i].api(), "web"))
        .collect();
    let tv: Vec<Viewer> = edges
        .iter()
        .map(|&i| Viewer::start(c.nodes[i].api(), "tv"))
        .collect();
    c.wait_until("everything plays", Duration::from_secs(40), |_| {
        web.iter()
            .chain(tv.iter())
            .all(|v| v.playing(Duration::from_millis(500)))
            && rx.hearing(Duration::from_millis(500))
    });
    let down = Instant::now();
    c.stop(ctl);
    // Ten seconds without (and then with a new) controller: the viewers never stop. The
    // push pauses while the fence is lapsed and comes back from the same node.
    std::thread::sleep(Duration::from_secs(12));
    for v in web.iter().chain(tv.iter()) {
        assert!(
            v.longest_gap(down) < Duration::from_millis(1500),
            "a viewer stalled for {:?}",
            v.longest_gap(down)
        );
    }
    c.wait_until("the push is back", Duration::from_secs(30), |_| {
        rx.hearing(Duration::from_millis(500))
    });
    let alive: Vec<usize> = (0..4).filter(|&i| i != ctl).collect();
    let now_ctl = controller(&c, &alive);
    let p = now_ctl.map(|n| placement(&c, n));
    let log = rx
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| *t >= down)
        .map(|(t, f)| (t.duration_since(down).as_millis(), *f))
        .fold(Vec::<(u128, SocketAddr)>::new(), |mut acc, x| {
            if acc.last().is_none_or(|l| l.1 != x.1) {
                acc.push(x);
            }
            acc
        });
    assert_eq!(
        rx.sources(down).len(),
        1,
        "from the same node: {log:?} ctl was n{ctl}, placement {p:?}"
    );
    rx.assert_one_sender();
}

/// The ingest node stays up but is cut off from every other node (a partition, not a
/// crash): its fence ends, its gate closes and its push (CBR paced, so the pacer keeps
/// sending padding on its own clock) stops by itself before the controller lets the other
/// ingest node send. After the heal there is still one sender.
#[test]
fn a_partitioned_ingest_node_stops_its_push_before_another_node_starts() {
    let began = Instant::now();
    let rx = Receiver::start();
    let c = start_with("stage-part", rx.port, json!({ "cbr_kbps": 4000 }));
    let (ctl, ingest) = settled(&c, &[0, 1, 2, 3]);
    // tv on the ingest node that is not the controller.
    let victim = if ctl < 2 { 1 - ctl } else { ingest["tv"] };
    // The push to wait for: the victim's, a new sender when tv has to move there (the old
    // node's push goes on until it applied the table; a victim cut off before it ever sent
    // leaves one sender after the cut, not two).
    let push_since = if ingest["tv"] == victim {
        began
    } else {
        Instant::now()
    };
    if ingest["tv"] != victim {
        let r = send(
            c.nodes[ctl].api(),
            "POST",
            "/api/v1/cluster/jobs/ingest:tv/move",
            Some(&json!({ "to": format!("n{victim}") })),
            &[],
        )
        .unwrap();
        assert_eq!(r.status, 200, "{}", r.body);
    }
    c.wait_until("tv on the victim", Duration::from_secs(60), |c| {
        placement(c, ctl)
            .get("ingest:tv")
            .is_some_and(|(n, from)| *n == format!("n{victim}") && from.is_none())
    });
    c.wait_until("the push from the victim", Duration::from_secs(20), |_| {
        rx.hearing_new(Duration::from_millis(500), push_since)
    });
    let others: Vec<usize> = (0..4).filter(|&i| i != victim).collect();
    let cut = Instant::now();
    c.partition(&[victim], &others);
    let survivor = 1 - victim;
    c.wait_until(
        "tv moved to the other ingest node",
        Duration::from_secs(40),
        |c| {
            controller(c, &others).is_some_and(|ctl| {
                placement(c, ctl)
                    .get("ingest:tv")
                    .is_some_and(|(n, _)| *n == format!("n{survivor}"))
            })
        },
    );
    c.wait_until(
        "the push from the survivor",
        Duration::from_secs(20),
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

/// The one-sender check passes the handover seen under load (the new sender's first datagram
/// 111 ms after the old one's last) and fails two senders whose datagrams interleave.
#[test]
fn the_one_sender_check_tells_a_handover_from_an_overlap() {
    let a: SocketAddr = "127.0.0.1:49645".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:55912".parse().unwrap();
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let receiver = |seen: Vec<(Instant, SocketAddr)>| Receiver {
        port: 0,
        seen: Arc::new(Mutex::new(seen)),
        stop: Arc::new(AtomicBool::new(true)),
    };
    let handover = receiver(
        (0..10)
            .map(|i| (at(i * 30), a))
            .chain((0..10).map(|i| (at(270 + 111 + i * 30), b)))
            .collect(),
    );
    handover.assert_one_sender();
    let overlap = receiver(
        (0..10)
            .map(|i| (at(i * 30), a))
            .chain([(at(285), b), (at(300), a), (at(315), b)])
            .collect(),
    );
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        overlap.assert_one_sender();
    }));
    assert!(caught.is_err(), "interleaved senders pass the check");
}
