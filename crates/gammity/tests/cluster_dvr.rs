//! DVR replication between cluster nodes (task 15.10), with real processes on loopback, a
//! `cluster` section and no `link` section:
//!
//! - n0 records `cam`, n1 keeps a mirror of it (`sync { from: ["n0"], mode: "mirror" }`), n2
//!   holds no archive and only observes. The sealed extents of n1 are byte-identical to n0's,
//!   `GET /api/v1/cluster/dvr` on n2 lists both archives with n1's provider and lag, the
//!   lag is in n1's node status, and with n0 killed n1 serves catch-up from its copy alone.
//! - n0 and n1 both record `cam` and repair each other (`from` names the group `dvr`). n1 is
//!   down for 45 s (`GAMMITY_TEST_REPAIR_DOWN_S` sets it; 120 is the original two minutes): n0 serves
//!   the outage meanwhile, and after n1 starts again its archive converges without a hole.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, get};
use support::link::fixture;

/// Seconds per extent on every node (instead of 600), so a few of them are sealed quickly.
const EXTENT_S: &str = "10";

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .try_into()
        .unwrap()
}

struct Reply {
    status: u16,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A plain HTTP/1.1 `GET` of a play path (no credentials), the body de-chunked.
fn fetch(addr: SocketAddr, path: &str) -> Reply {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete answer");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut body = raw[split + 4..].to_vec();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body = dechunk(&body);
    }
    Reply { status, body }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(end) = raw.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&raw[..end])
            .ok()
            .and_then(|t| usize::from_str_radix(t.split(';').next().unwrap_or("").trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || raw.len() < end + 2 + size {
            break;
        }
        out.extend_from_slice(&raw[end + 2..end + 2 + size]);
        raw = &raw[(end + 4 + size).min(raw.len())..];
    }
    out
}

fn data(c: &TestCluster, i: usize, path: &str) -> Value {
    get(c.nodes[i].api(), path, &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn dvr_info(c: &TestCluster, i: usize) -> Value {
    data(c, i, "/api/v1/streams/cam/dvr")
}

/// The row of node `node` for `cam` in `GET /cluster/dvr` of node `i`.
fn cluster_row(c: &TestCluster, i: usize, node: &str) -> Value {
    data(c, i, "/api/v1/cluster/dvr")["streams"]
        .as_array()
        .and_then(|s| s.iter().find(|s| s["stream"] == "cam"))
        .and_then(|s| s["nodes"].as_array())
        .and_then(|n| n.iter().find(|n| n["node"] == node).cloned())
        .unwrap_or(Value::Null)
}

fn archive_dir(c: &TestCluster, i: usize) -> PathBuf {
    c.nodes[i].dir.join("data").join("dvr").join("cam")
}

/// The extents of an archive directory: `day/stem` → (sealed, data length).
fn extents(dir: &Path) -> BTreeMap<String, (bool, u64)> {
    let mut out = BTreeMap::new();
    let Ok(days) = std::fs::read_dir(dir) else {
        return out;
    };
    for day in days.flatten() {
        let name = day.file_name().to_string_lossy().into_owned();
        if name.len() != 10 || !day.path().is_dir() {
            continue;
        }
        for f in std::fs::read_dir(day.path()).unwrap().flatten() {
            let file = f.file_name().to_string_lossy().into_owned();
            if let Some(stem) = file.strip_suffix(".ts") {
                let sealed = day.path().join(format!("{stem}.sum")).exists();
                let len = f.metadata().map_or(0, |m| m.len());
                out.insert(format!("{name}/{stem}"), (sealed, len));
            }
        }
    }
    out
}

/// (identical, differing) among the extents sealed on both sides.
fn compare(a: &Path, b: &Path) -> (usize, Vec<String>) {
    let (ea, eb) = (extents(a), extents(b));
    let (mut same, mut differ) = (0, Vec::new());
    for (key, (sealed, _)) in &ea {
        if !*sealed || !eb.get(key).is_some_and(|(s, _)| *s) {
            continue;
        }
        let equal = ["ts", "idx", "sum"].iter().all(|ext| {
            std::fs::read(a.join(format!("{key}.{ext}"))).ok()
                == std::fs::read(b.join(format!("{key}.{ext}"))).ok()
        });
        if equal {
            same += 1;
        } else {
            differ.push(key.clone());
        }
    }
    (same, differ)
}

/// Like `wait_until`, with the archive state of every node in the panic message.
fn wait_or_dump(c: &TestCluster, what: &str, timeout: Duration, f: impl Fn(&TestCluster) -> bool) {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if f(c) {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let mut dump = String::new();
    for (i, node) in c.nodes.iter().enumerate() {
        let log = node.log();
        let tail: Vec<&str> = log.lines().rev().take(40).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        dump.push_str(&format!(
            "\n--- n{i} ---\ndvr: {}\ncluster dvr: {}\nlog:\n{}\n",
            dvr_info(c, i),
            data(c, i, "/api/v1/cluster/dvr"),
            tail.join("\n")
        ));
    }
    panic!("timed out after {timeout:?} waiting for {what}{dump}");
}

fn options(extra: Vec<(usize, Value)>, groups: bool) -> Options {
    let env = |name: &str, value: &str| -> Vec<(usize, String, String)> {
        (0..3)
            .map(|i| (i, name.to_owned(), value.to_owned()))
            .collect()
    };
    let mut o = Options {
        extra,
        play: vec![0, 1, 2],
        env: env("GAMMITY_DVR_EXTENT_S", EXTENT_S),
        ..Options::default()
    };
    o.env.extend(env("GAMMITY_TEST", "1"));
    if groups {
        o.cluster_extra = (0..3)
            .map(|i| {
                (
                    i,
                    json!({ "groups": [{ "id": "dvr", "nodes": ["n0", "n1"] }] }),
                )
            })
            .collect();
    }
    o
}

fn looping() -> Value {
    json!({ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true })
}

/// A stream with the given `dvr` block, fed by a looping file.
fn recording(dvr: &Value) -> Value {
    json!({ "streams": [{ "id": "cam", "inputs": [looping()],
        "outputs": [{ "type": "http_ts", "id": "ts" }], "dvr": dvr }] })
}

/// A node with `storage_sync: false` is no source for a mirror: n1 copies nothing from n0 and
/// its status says why (`not_shared`) instead of retrying in the dark.
#[test]
fn a_mirror_of_a_node_with_storage_sync_off_copies_nothing_and_says_why() {
    let mut o = options(
        vec![
            (0, recording(&json!({ "retention_h": 1, "segment_s": 1 }))),
            (
                1,
                json!({ "streams": [{ "id": "cam",
                    "inputs": [{ "type": "gammity", "id": "g", "from": ["n0"] }],
                    "outputs": [{ "type": "http_ts", "id": "ts" }],
                    "dvr": { "retention_h": 1, "segment_s": 1,
                             "sync": { "from": ["n0"], "mode": "mirror" } } }] }),
            ),
        ],
        false,
    );
    o.node_extra = vec![(0, json!({ "dvr": { "storage_sync": false } }))];
    let c = TestCluster::start("dvr-mirror-sync-off", 3, &o);
    let dir1 = archive_dir(&c, 1);
    // n0 has recorded a few extents (and is not a source for n1).
    wait_or_dump(&c, "n0 records for 20 s", Duration::from_secs(90), |c| {
        dvr_info(c, 0)["seconds"].as_f64().unwrap_or(0.0) > 20.0
    });
    wait_or_dump(
        &c,
        "n1 says why it copies nothing",
        Duration::from_secs(60),
        |c| {
            let sync = &dvr_info(c, 1)["sync"];
            sync["state"] == "not_shared"
                && sync["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("storage_sync"))
        },
    );
    assert!(
        extents(&dir1).values().all(|(sealed, _)| !sealed),
        "n1 copied sealed extents of a node with storage_sync off: {:?}",
        extents(&dir1)
    );
}

#[test]
fn a_mirror_node_keeps_a_byte_identical_copy_and_a_third_node_shows_the_state() {
    let mut c = TestCluster::start(
        "dvr-mirror",
        3,
        &options(
            vec![
                (0, recording(&json!({ "retention_h": 1, "segment_s": 1 }))),
                (
                    1,
                    json!({ "streams": [{ "id": "cam",
                        "inputs": [{ "type": "gammity", "id": "g", "from": ["n0"] }],
                        "outputs": [{ "type": "http_ts", "id": "ts" }],
                        "dvr": { "retention_h": 1, "segment_s": 1,
                                 "sync": { "from": ["n0"], "mode": "mirror" } } }] }),
                ),
            ],
            false,
        ),
    );
    let (dir0, dir1) = (archive_dir(&c, 0), archive_dir(&c, 1));

    // n1 catches up with three sealed extents and follows the live edge.
    wait_or_dump(
        &c,
        "n1 mirrors three sealed extents",
        Duration::from_secs(120),
        |c| compare(&dir0, &dir1).0 >= 3 && dvr_info(c, 1)["sync"]["state"] == "live",
    );
    let info = dvr_info(&c, 1);
    assert_eq!(info["sync"]["mode"], "mirror", "{info}");
    assert_eq!(info["sync"]["provider"], "n0", "{info}");
    let (same, differ) = compare(&dir0, &dir1);
    assert!(
        same >= 3 && differ.is_empty(),
        "{same} identical, differing: {differ:?}"
    );

    // The third node lists both archives, with the mirror's provider and lag, from the range
    // tables it holds.
    wait_or_dump(&c, "n2 shows both archives", Duration::from_secs(60), |c| {
        let (a, b) = (cluster_row(c, 2, "n0"), cluster_row(c, 2, "n1"));
        a["mode"] == "record"
            && b["mode"] == "mirror"
            && b["provider"] == "n0"
            && b["sync_state"] == "live"
            && a["seconds"].as_f64().unwrap_or(0.0) > 20.0
            && b["seconds"].as_f64().unwrap_or(0.0) > 20.0
    });
    let (n0, n1) = (cluster_row(&c, 2, "n0"), cluster_row(&c, 2, "n1"));
    assert_eq!(
        (n0["is_self"].clone(), n1["is_self"].clone()),
        (false.into(), false.into())
    );
    assert!(
        n1["lag_s"]
            .as_f64()
            .is_some_and(|l| (0.0..=15.0).contains(&l)),
        "a mirror in step with n0 reports a small lag: {n1}"
    );
    assert!(
        n1["ranges"].as_array().is_some_and(|r| !r.is_empty()),
        "{n1}"
    );
    // The same view on the node itself, and the lag in the node status the topology reads.
    let own = cluster_row(&c, 1, "n1");
    assert_eq!(own["is_self"], true, "{own}");
    wait_or_dump(
        &c,
        "n1's lag in its node status on n2",
        Duration::from_secs(30),
        |c| data(c, 2, "/api/v1/cluster/nodes/n1")["status"]["dvr_lag_ms"].is_u64(),
    );
    // A node that keeps no archive shows none of its own.
    assert_eq!(cluster_row(&c, 2, "n2"), Value::Null);

    // n0 dies: n2 shows it down with its last table, and n1 serves its copy alone.
    let to = now_s();
    c.stop(0);
    c.wait_until("n0 down on n2", Duration::from_secs(20), |c| {
        c.state(2, 0).as_deref() == Some("down")
    });
    let row = cluster_row(&c, 2, "n0");
    assert_eq!(row["state"], "down", "{row}");
    let playlist = fetch(
        c.nodes[1].api(),
        &format!("/dvr/cam/index-{}-10.m3u8", to - 30),
    );
    assert_eq!(playlist.status, 200, "{}", playlist.text());
    let text = playlist.text();
    let uri = text
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .expect("a segment")
        .to_owned();
    let seg = fetch(c.nodes[1].api(), &format!("/dvr/cam/{uri}"));
    assert_eq!(seg.status, 200, "{uri}");
    assert!(seg.body.len() > 188 && seg.body[0] == 0x47, "{uri}");
}

#[test]
fn two_recorders_repair_each_other_through_a_group_and_converge_after_an_outage() {
    let down_s: u64 = std::env::var("GAMMITY_TEST_REPAIR_DOWN_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(45);
    let dvr = json!({ "retention_h": 1, "segment_s": 1,
                      "sync": { "from": ["dvr"], "mode": "repair" } });
    let mut c = TestCluster::start(
        "dvr-repair",
        3,
        &options(vec![(0, recording(&dvr)), (1, recording(&dvr))], true),
    );

    // Both record without a hole, and n2 sees both as repairing recorders.
    wait_or_dump(
        &c,
        "both recording for 20 s",
        Duration::from_secs(90),
        |c| {
            [0, 1].iter().all(|&i| {
                let info = dvr_info(c, i);
                info["seconds"].as_f64().unwrap_or(0.0) > 20.0
                    && info["sync"]["mode"] == "repair"
                    && info["sync"]["state"] == "complete"
            })
        },
    );
    wait_or_dump(&c, "n2 shows both repairs", Duration::from_secs(30), |c| {
        ["n0", "n1"].iter().all(|n| {
            let row = cluster_row(c, 2, n);
            row["mode"] == "repair" && row["holes"] == 0
        })
    });

    // n1 is down for `down_s`; n2 sees it down and n0 serves the outage meanwhile.
    let killed_s = now_s();
    c.stop(1);
    c.wait_until("n1 down on n2", Duration::from_secs(20), |c| {
        c.state(2, 1).as_deref() == Some("down")
    });
    std::thread::sleep(Duration::from_secs(down_s));
    let alone = fetch(
        c.nodes[0].api(),
        &format!("/dvr/cam/index-{}-{}.m3u8", killed_s + 5, down_s.min(60)),
    );
    assert_eq!(alone.status, 200, "{}", alone.text());
    assert!(alone.text().contains("#EXTINF"), "{}", alone.text());
    c.restart(1);
    let restarted_s = now_s();

    // Within two minutes n1's ranges show no hole.
    let started = Instant::now();
    wait_or_dump(
        &c,
        "n1's archive without a hole",
        Duration::from_secs(120),
        |c| {
            let info = dvr_info(c, 1);
            let ranges = info["ranges"].as_array().cloned().unwrap_or_default();
            ranges.len() == 1
                && ranges[0]["from_ms"].as_i64().unwrap_or(i64::MAX) < (killed_s - 15) * 1000
                && ranges[0]["to_ms"].as_i64().unwrap_or(0) > (restarted_s + 5) * 1000
                && info["sync"]["state"] == "complete"
                && info["sync"]["holes"] == 0
        },
    );
    eprintln!(
        "n1 repaired its {down_s} s outage {:?} after its restart",
        started.elapsed()
    );
    let info = dvr_info(&c, 1);
    assert!(
        info["sync"]["repaired"].as_u64().unwrap_or(0) >= 1,
        "{info}"
    );
    assert_eq!(info["sync"]["provider"], "n0", "{info}");

    // The third node's table follows: n1 holds one range again and reports no holes.
    wait_or_dump(&c, "n2 sees n1 repaired", Duration::from_secs(40), |c| {
        let row = cluster_row(c, 2, "n1");
        row["state"] == "up"
            && row["holes"] == 0
            && row["ranges"].as_array().is_some_and(|r| r.len() == 1)
    });
}
