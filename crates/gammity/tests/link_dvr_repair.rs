//! The gap repair over the gammity link (AD-53 `repair`, task 15L.10), with two real processes
//! on loopback and no `cluster` section: A and B both record the same source and name each
//! other as upstream with `dvr.sync.mode: "repair"` (both share `dvr` and `dvr_mirror`).
//! B is stopped for 45 s (more than four extents) and started again:
//!
//! - within two minutes B's ranges show no hole any more (the outage was imported from A, in
//!   extents flagged imported), and the repair reports the hole as repaired;
//! - the imported segments are A's, byte for byte;
//! - with A gone, a VOD playlist across the former hole plays from B alone, with discontinuity
//!   markers at both joins.
//!
//! `GAMMITY_TEST_REPAIR_DOWN_S` sets the outage (default 45; 120 is the two-minute outage of the
//! task's acceptance run). The assertions need at least 25 s: more than 20 imported segments of
//! 1 s and two imported extents of 10 s.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use support::link::{KEY_A, KEY_B, LinkNode, LinkRig, Ports, fixture, upstream};

/// Seconds per extent on both sides (instead of 600), so the outage spans several of A's.
const EXTENT_S: &str = "10";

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

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .try_into()
        .unwrap()
}

fn dvr_info(node: &LinkNode) -> Value {
    node.data("/api/v1/streams/cam/dvr")
}

fn archive_dir(node: &LinkNode) -> PathBuf {
    node.data_dir().join("dvr").join("cam")
}

/// The imported extents of an archive directory (header flag bit 0 of the `.idx`).
fn imported_extents(dir: &Path) -> usize {
    let Ok(days) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut n = 0;
    for day in days.flatten() {
        if !day.path().is_dir() || day.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        for f in std::fs::read_dir(day.path()).unwrap().flatten() {
            if f.path().extension().is_some_and(|e| e == "idx")
                && let Ok(b) = std::fs::read(f.path())
                && b.len() >= 8
                && u16::from_le_bytes([b[6], b[7]]) & 1 == 1
            {
                n += 1;
            }
        }
    }
    n
}

/// The stored bytes of the segment starting at `start_ms` in an archive directory, read
/// through the extent indexes (32-byte header, 64-byte records: start at 8, offset at 28,
/// length at 36, flags at 40 with the seal at bit 15).
fn raw_segment(dir: &Path, start_ms: i64) -> Option<Vec<u8>> {
    for day in std::fs::read_dir(dir).ok()?.flatten() {
        if !day.path().is_dir() || day.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        for f in std::fs::read_dir(day.path()).ok()?.flatten() {
            let p = f.path();
            if p.extension().is_none_or(|e| e != "idx") {
                continue;
            }
            let idx = std::fs::read(&p).ok()?;
            for r in idx.get(32..)?.as_chunks::<64>().0 {
                let word = |at: usize, n: usize| {
                    let mut b = [0u8; 8];
                    b[..n].copy_from_slice(&r[at..at + n]);
                    u64::from_le_bytes(b)
                };
                if word(40, 2) & 0x8000 != 0 || word(8, 8) as i64 != start_ms {
                    continue;
                }
                let (offset, len) = (word(28, 8), word(36, 4));
                let data = std::fs::read(p.with_extension("ts")).ok()?;
                return data
                    .get(usize::try_from(offset).ok()?..usize::try_from(offset + len).ok()?)
                    .map(<[u8]>::to_vec);
            }
        }
    }
    None
}

/// The entries of a media playlist: (URI, whether a discontinuity tag precedes it).
fn entries(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut disc = false;
    for line in text.lines() {
        let line = line.trim();
        if line == "#EXT-X-DISCONTINUITY" {
            disc = true;
        } else if !line.is_empty() && !line.starts_with('#') {
            out.push((line.to_owned(), disc));
            disc = false;
        }
    }
    out
}

/// Like `wait_until`, with the state of both nodes in the panic message.
fn wait_or_dump(what: &str, timeout: Duration, nodes: [&LinkNode; 2], mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let mut dump = String::new();
    for node in nodes {
        let log = node.log();
        let tail: String = log
            .lines()
            .rev()
            .take(60)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        dump.push_str(&format!(
            "\n--- {} ---\ndvr: {}\nlog:\n{tail}\n",
            node.name,
            dvr_info(node)
        ));
    }
    panic!("timed out after {timeout:?} waiting for {what}{dump}");
}

fn recording(peer: &str) -> Value {
    json!([{
        "id": "cam",
        "inputs": [{ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true }],
        "outputs": [{ "type": "link", "id": "link" }],
        "dvr": { "retention_h": 1, "segment_s": 1,
                 "sync": { "from": [peer], "mode": "repair" } }
    }])
}

#[test]
fn a_restarted_recorder_fills_its_outage_from_the_other_one() {
    let down_s: u64 = std::env::var("GAMMITY_TEST_REPAIR_DOWN_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(45);
    let rig = LinkRig::new("dvr-repair");
    let (pa, pb) = (Ports::new(), Ports::new());
    let env = [("GAMMITY_DVR_EXTENT_S", EXTENT_S), ("GAMMITY_TEST", "1")];
    let share = json!(["ts", "meta", "epg", "preview", "dvr", "dvr_mirror"]);
    let mut a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        json!({
            "peers": [{ "id": "b", "key": KEY_A, "share": share }],
            "upstreams": [upstream("b", pb, "a", KEY_B)]
        }),
        recording("b"),
        &json!(["api", "play"]),
        &json!({}),
        &env,
    );
    let mut b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({
            "peers": [{ "id": "a", "key": KEY_B, "share": share }],
            "upstreams": [upstream("a", pa, "b", KEY_A)]
        }),
        recording("a"),
        &json!(["api", "play"]),
        &json!({}),
        &env,
    );

    // Both record; neither has a hole.
    wait_or_dump(
        "both recording for 20 s",
        Duration::from_secs(60),
        [&a, &b],
        || {
            [&a, &b].iter().all(|n| {
                let i = dvr_info(n);
                i["seconds"].as_f64().unwrap_or(0.0) > 20.0
                    && i["sync"]["mode"] == "repair"
                    && i["sync"]["state"] == "complete"
            })
        },
    );

    // B is down for `down_s`.
    let killed_s = now_s();
    b.kill();
    std::thread::sleep(Duration::from_secs(down_s));
    b.start_again();
    let restarted_s = now_s();

    // Within two minutes B's ranges show no hole.
    let started = Instant::now();
    wait_or_dump(
        "B's archive without a hole",
        Duration::from_secs(120),
        [&a, &b],
        || {
            let i = dvr_info(&b);
            let ranges = i["ranges"].as_array().cloned().unwrap_or_default();
            ranges.len() == 1
                && ranges[0]["from_ms"].as_i64().unwrap_or(i64::MAX) < (killed_s - 15) * 1000
                && ranges[0]["to_ms"].as_i64().unwrap_or(0) > (restarted_s + 5) * 1000
                && i["sync"]["state"] == "complete"
                && i["sync"]["holes"] == 0
        },
    );
    let took = started.elapsed();
    let info = dvr_info(&b);
    assert!(
        info["sync"]["repaired"].as_u64().unwrap_or(0) >= 1,
        "{info}"
    );
    assert!(
        info["sync"]["segments"].as_u64().unwrap_or(0) > 10,
        "{info}"
    );
    assert_eq!(info["sync"]["provider"], "a", "{info}");
    assert!(imported_extents(&archive_dir(&b)) >= 2, "{info}");
    eprintln!("B repaired its {down_s} s outage {took:?} after its restart");

    // A VOD playlist across the former hole, on both servers.
    let from = killed_s - 10;
    let dur = restarted_s - killed_s + 20;
    let vod = format!("index-{from}-{dur}.m3u8");
    let pa_text = fetch(a.api(), &format!("/dvr/cam/{vod}"));
    assert_eq!(pa_text.status, 200, "{}", pa_text.text());
    let theirs: HashSet<String> = entries(&pa_text.text()).into_iter().map(|e| e.0).collect();
    let pb_text = fetch(b.api(), &format!("/dvr/cam/{vod}"));
    assert_eq!(pb_text.status, 200, "{}", pb_text.text());
    let ours = entries(&pb_text.text());
    // Segment names are start times: the imported ones are A's.
    let imported: Vec<usize> = (0..ours.len())
        .filter(|&k| theirs.contains(&ours[k].0))
        .collect();
    assert!(imported.len() > 20, "{}", pb_text.text());
    let (first, last) = (imported[0], imported[imported.len() - 1]);
    assert!(first > 0 && last + 1 < ours.len(), "{}", pb_text.text());
    assert_eq!(
        imported.len(),
        last - first + 1,
        "the import is one block: {}",
        pb_text.text()
    );
    assert!(
        ours[first].1,
        "a discontinuity before the import:\n{}",
        pb_text.text()
    );
    assert!(
        ours[last + 1].1,
        "a discontinuity after the import:\n{}",
        pb_text.text()
    );
    // The imported segments are A's, byte for byte.
    for k in [first, (first + last) / 2, last] {
        let uri = &ours[k].0;
        let mine = fetch(b.api(), &format!("/dvr/cam/{uri}"));
        let orig = fetch(a.api(), &format!("/dvr/cam/{uri}"));
        assert_eq!((mine.status, orig.status), (200, 200), "{uri}");
        assert!(mine.body.len() > 188 && mine.body[0] == 0x47, "{uri}");
        // Served segments are adapted to the playlist they are in (continuity counters); the
        // archives hold the same bytes.
        let start: i64 = uri.trim_end_matches(".ts").parse().unwrap();
        let (x, y) = (
            raw_segment(&archive_dir(&b), start).expect("in B's archive"),
            raw_segment(&archive_dir(&a), start).expect("in A's archive"),
        );
        assert!(x == y, "{uri}: {} and {} bytes differ", x.len(), y.len());
    }

    // A is gone: the playlist and every segment come from B's own disk.
    a.kill();
    let alone = fetch(b.api(), &format!("/dvr/cam/{vod}"));
    assert_eq!(alone.status, 200, "{}", alone.text());
    assert_eq!(alone.text(), pb_text.text());
    for (uri, _) in entries(&alone.text()) {
        let seg = fetch(b.api(), &format!("/dvr/cam/{uri}"));
        assert_eq!(seg.status, 200, "{uri}");
        assert!(seg.body.len() > 188 && seg.body[0] == 0x47, "{uri}");
    }
}
