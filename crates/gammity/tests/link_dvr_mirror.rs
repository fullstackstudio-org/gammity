//! The archive mirror over the gammity link (AD-53 `mirror`, task 15L.9), with two real
//! processes on loopback: the origin records a stream and shares its raw archive
//! (`dvr_mirror`); the edge pulls the stream with a `gammity` input whose `mirror.dvr` is
//! `mirror` and so keeps a byte-identical copy of the archive (derived `dvr.sync.mode:
//! "mirror"`, no recorder of its own). Extents are cut short (`GAMMITY_DVR_EXTENT_S`) so that
//! many of them roll and seal within the test instead of within hours:
//!
//! - every extent the origin sealed is on the edge byte for byte (`.ts`, `.idx`, `.sum`), and
//!   a VOD playlist of the same range is the same text on both;
//! - the copy follows the live edge: its lag stays under 5 s;
//! - the edge is killed and started again: it resumes and converges (one continuous range,
//!   the extents sealed meanwhile copied whole, only the extent open at the kill differs);
//! - the origin stops: the edge still serves the mirrored range from its own disk.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::link::{KEY_A, LinkNode, LinkRig, Ports, fixture, upstream, wait_until};

/// Seconds per extent on both sides (instead of 600).
const EXTENT_S: &str = "4";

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

fn same_files(a: &Path, b: &Path, key: &str) -> bool {
    ["ts", "idx", "sum"].iter().all(|ext| {
        let (x, y) = (
            a.join(format!("{key}.{ext}")),
            b.join(format!("{key}.{ext}")),
        );
        std::fs::read(x).ok() == std::fs::read(y).ok()
    })
}

/// (identical, differing) among the extents sealed on both sides.
fn compare(a: &Path, b: &Path) -> (usize, Vec<String>) {
    let (ea, eb) = (extents(a), extents(b));
    let mut same = 0;
    let mut differ = Vec::new();
    for (key, (sealed, _)) in &ea {
        if !*sealed || !eb.get(key).is_some_and(|(s, _)| *s) {
            continue;
        }
        if same_files(a, b, key) {
            same += 1;
        } else {
            differ.push(key.clone());
        }
    }
    (same, differ)
}

/// Like [`wait_until`], with the state of both nodes in the panic message.
fn wait_or_dump(
    what: &str,
    timeout: Duration,
    nodes: [(&LinkNode, &str); 2],
    mut f: impl FnMut() -> bool,
) {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let mut dump = String::new();
    for (node, stream) in nodes {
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
            "\n--- {} ---\ndvr: {}\nextents: {:?}\nlog:\n{tail}\n",
            node.name,
            dvr_info(node, stream),
            extents(&archive_dir(node, stream)),
        ));
    }
    panic!("timed out after {timeout:?} waiting for {what}{dump}");
}

fn dvr_info(node: &LinkNode, stream: &str) -> Value {
    node.data(&format!("/api/v1/streams/{stream}/dvr"))
}

fn archive_dir(node: &LinkNode, archive: &str) -> PathBuf {
    node.data_dir().join("dvr").join(archive)
}

#[test]
fn the_edge_keeps_a_byte_identical_copy_and_serves_it_alone() {
    let rig = LinkRig::new("dvr-mirror");
    let (pa, pb) = (Ports::new(), Ports::new());
    let env = [("GAMMITY_DVR_EXTENT_S", EXTENT_S), ("GAMMITY_TEST", "1")];
    let mut a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [{ "id": "b", "key": KEY_A,
            "share": ["ts", "meta", "epg", "preview", "dvr", "dvr_mirror"] }] }),
        json!([{
            "id": "cam",
            "inputs": [{ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true }],
            "outputs": [{ "type": "link", "id": "link" }],
            "dvr": { "retention_h": 1, "segment_s": 1 }
        }]),
        &json!(["api", "play"]),
        &json!({}),
        &env,
    );
    let mut b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "edge", "inputs": [
            { "type": "gammity", "id": "g", "from": ["a"], "stream": "cam",
              "mirror": { "dvr": "mirror" } }
        ], "outputs": [{ "type": "http_ts", "id": "ts" }] }]),
        &json!(["api", "play"]),
        &json!({}),
        &env,
    );
    let (dir_a, dir_b) = (archive_dir(&a, "cam"), archive_dir(&b, "edge"));

    // The edge derives a mirror (no recorder) and catches up.
    wait_or_dump(
        "the edge mirrors three sealed extents",
        Duration::from_secs(90),
        [(&a, "cam"), (&b, "edge")],
        || compare(&dir_a, &dir_b).0 >= 3 && dvr_info(&b, "edge")["sync"]["state"] == "live",
    );
    let info = dvr_info(&b, "edge");
    assert_eq!(info["sync"]["mode"], "mirror", "{info}");
    assert_eq!(info["sync"]["provider"], "a", "{info}");
    assert_eq!(info["enabled"], true, "{info}");
    let row = b.row("edge");
    assert!(row["derived"].to_string().contains("dvr"), "{row}");

    // It follows the live edge: lag under 5 s, and its newest data within 5 s of the origin's.
    let watch = Instant::now();
    let mut samples = 0;
    while watch.elapsed() < Duration::from_secs(20) {
        let (ia, ib) = (dvr_info(&a, "cam"), dvr_info(&b, "edge"));
        let lag = ib["sync"]["lag_s"].as_f64().unwrap_or(f64::MAX);
        assert!(lag < 5.0, "lag {lag}: {ib}");
        if let (Some(ta), Some(tb)) = (ia["to_ms"].as_i64(), ib["to_ms"].as_i64()) {
            assert!(ta - tb < 5000, "origin {ta}, edge {tb}");
            samples += 1;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(samples > 20);
    let (same, differ) = compare(&dir_a, &dir_b);
    assert!(
        same >= 5 && differ.is_empty(),
        "{same} identical, differing: {differ:?}"
    );

    // A VOD playlist of a sealed range is the same text on both servers.
    let ranges = dvr_info(&a, "cam")["ranges"].clone();
    let from = ranges[0]["from_ms"].as_i64().unwrap() / 1000 + 1;
    let vod = format!("index-{from}-8.m3u8");
    let (pa_text, pb_text) = (
        fetch(a.api(), &format!("/dvr/cam/{vod}")),
        fetch(b.api(), &format!("/dvr/edge/{vod}")),
    );
    assert_eq!(pa_text.status, 200, "{}", pa_text.text());
    assert_eq!(pb_text.text(), pa_text.text());

    // Kill the edge; the origin rolls on. Started again, it resumes and converges.
    b.kill();
    std::thread::sleep(Duration::from_secs(10));
    b.start_again();
    wait_or_dump(
        "the edge converges after its restart",
        Duration::from_secs(90),
        [(&a, "cam"), (&b, "edge")],
        || {
            let (ia, ib) = (dvr_info(&a, "cam"), dvr_info(&b, "edge"));
            let (Some(ta), Some(tb)) = (ia["to_ms"].as_i64(), ib["to_ms"].as_i64()) else {
                return false;
            };
            ib["sync"]["state"] == "live"
                && ta - tb < 5000
                && ib["ranges"].as_array().is_some_and(|r| r.len() == 1)
        },
    );
    let (same_after, differ) = compare(&dir_a, &dir_b);
    // Only the extent that was open at the kill differs: the edge's recovery sealed its prefix
    // and the rest of it came into a continuation extent. Nothing sealed is ever rewritten.
    assert!(differ.len() <= 1, "differing: {differ:?}");
    assert!(same_after > same, "{same} then {same_after}");
    let ia = dvr_info(&a, "cam");
    let ib = dvr_info(&b, "edge");
    let (fa, fb) = (
        ia["from_ms"].as_i64().unwrap(),
        ib["from_ms"].as_i64().unwrap(),
    );
    assert!(
        fb - fa < 5000,
        "the copy starts where the origin does: {fa} {fb}"
    );

    // The origin stops: the edge still serves the mirrored range.
    let to = ib["to_ms"].as_i64().unwrap() / 1000;
    a.kill();
    let status = fetch(b.api(), "/dvr/edge/recording_status.json");
    assert_eq!(status.status, 200, "{}", status.text());
    let playlist = fetch(b.api(), &format!("/dvr/edge/index-{}-10.m3u8", to - 20));
    assert_eq!(playlist.status, 200, "{}", playlist.text());
    let text = playlist.text();
    assert!(text.contains("#EXT-X-ENDLIST"), "{text}");
    let uri = text
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .expect("a segment")
        .to_owned();
    let seg = fetch(b.api(), &format!("/dvr/edge/{uri}"));
    assert_eq!(seg.status, 200, "{uri}");
    assert!(seg.body.len() > 188 && seg.body[0] == 0x47);
    let info = dvr_info(&b, "edge");
    assert_ne!(info["sync"]["state"], "live", "{info}");
}

#[test]
fn without_the_dvr_mirror_share_the_edge_copies_nothing_and_says_not_shared() {
    let rig = LinkRig::new("dvr-mirror-share");
    let (pa, pb) = (Ports::new(), Ports::new());
    let _a = LinkNode::start_full(
        rig.root(),
        "a",
        pa,
        // The default share: catch-up, but not the raw archive.
        json!({ "peers": [{ "id": "b", "key": KEY_A }] }),
        json!([{
            "id": "cam",
            "inputs": [{ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true }],
            "outputs": [{ "type": "link", "id": "link" }],
            "dvr": { "retention_h": 1, "segment_s": 1 }
        }]),
        &json!(["api", "play"]),
        &json!({}),
        &[],
    );
    let b = LinkNode::start_full(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{ "id": "edge", "inputs": [
            { "type": "gammity", "id": "g", "from": ["a"], "stream": "cam",
              "mirror": { "dvr": "mirror" } }
        ], "outputs": [{ "type": "http_ts", "id": "ts" }] }]),
        &json!(["api", "play"]),
        &json!({}),
        &[],
    );
    wait_until("not_shared", Duration::from_secs(60), || {
        dvr_info(&b, "edge")["sync"]["state"] == "not_shared"
    });
    std::thread::sleep(Duration::from_secs(3));
    assert!(extents(&archive_dir(&b, "edge")).is_empty());
    // Not relayed instead: the edge has nothing to play.
    let r = fetch(b.api(), "/dvr/edge/recording_status.json");
    let text = r.text();
    assert!(
        r.status != 200 || !text.contains("\"from\""),
        "{} {text}",
        r.status
    );
}
