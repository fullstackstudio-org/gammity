//! Component filters over the link and on outputs (task 15L.13), with real processes on
//! loopback: a peer filter that removes SCTE-35 (the subscriber gets no SCTE-35 stream and no
//! `CUEI` registration, while the publisher's own output still has both), a mirror rule that
//! refuses SCTE-35 on the subscriber side, and a local output filter.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use gammity_ts::psi::pat::Pat;
use gammity_ts::section::SectionAssembler;
use gammity_ts::{Pmt, TsPacket};
use serde_json::json;
use support::link::{KEY_A, LinkNode, LinkRig, Ports, fixture, peer, upstream, wait_until};

const SECS_20: Duration = Duration::from_secs(20);
const SCTE_PID: u16 = 500;

fn scte_input() -> serde_json::Value {
    json!({ "type": "file", "id": "main", "path": fixture("scte35_spts.ts") })
}

/// About `bytes` of the TS a play path serves.
fn read_ts(addr: SocketAddr, path: &str, bytes: usize) -> Vec<[u8; 188]> {
    let deadline = Instant::now() + SECS_20;
    loop {
        if let Some(ts) = try_read_ts(addr, path, bytes) {
            return ts;
        }
        assert!(Instant::now() < deadline, "{path} never served a stream");
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn try_read_ts(addr: SocketAddr, path: &str, bytes: usize) -> Option<Vec<[u8; 188]>> {
    let mut conn = TcpStream::connect(addr).ok()?;
    conn.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    conn.write_all(format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").as_bytes())
        .ok()?;
    let mut body = Vec::new();
    let mut buf = [0u8; 16384];
    while body.len() < bytes {
        let n = conn.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    if !(body.starts_with(b"HTTP/1.0 200") || body.starts_with(b"HTTP/1.1 200")) {
        return None;
    }
    let head = body.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let body = &body[head..];
    let off = (0..188).find(|&o| {
        body.get(o..)
            .is_some_and(|b| b.iter().step_by(188).take(20).all(|x| *x == 0x47))
    })?;
    Some(body[off..].as_chunks::<188>().0.to_vec())
}

/// The PIDs of a capture and its (last) PMT.
struct Capture {
    pids: HashSet<u16>,
    pmt: Pmt,
}

fn capture(packets: &[[u8; 188]]) -> Capture {
    let mut asm: HashMap<u16, SectionAssembler> = HashMap::new();
    let mut pmt_pid = None;
    let mut pmt = None;
    let mut pids = HashSet::new();
    for p in packets {
        let packet = TsPacket::new(p);
        let pid = packet.pid();
        pids.insert(pid);
        let mut sections = Vec::new();
        if pid == 0 || Some(pid) == pmt_pid {
            asm.entry(pid)
                .or_default()
                .push(&packet, |s| sections.push(s.to_vec()));
        }
        for s in sections {
            if pid == 0 {
                if let Ok(pat) = Pat::parse(&s) {
                    pmt_pid = pat
                        .programs()
                        .find(|e| e.program_number != 0)
                        .map(|e| e.pid);
                }
            } else if let Ok(p) = Pmt::parse(&s) {
                pmt = Some(p);
            }
        }
    }
    Capture {
        pids,
        pmt: pmt.expect("a PMT in the capture"),
    }
}

fn has_scte(pmt: &Pmt) -> bool {
    pmt.streams.iter().any(|s| s.stream_type == 0x86)
}

fn has_cuei(pmt: &Pmt) -> bool {
    pmt.program_descriptors
        .iter()
        .any(|d| d.tag == 0x05 && d.data.starts_with(b"CUEI"))
}

#[test]
fn a_peer_filter_removes_scte35_and_cuei_from_what_the_peer_gets() {
    let rig = LinkRig::new("filter-peer");
    let (pa, pb) = (Ports::new(), Ports::new());
    let mut b_peer = peer("b", KEY_A);
    b_peer["filter"] = json!({ "drop": ["scte35"] });
    let a = LinkNode::start_with_roles(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [b_peer] }),
        json!([{
            "id": "ch1",
            "inputs": [scte_input()],
            "outputs": [
                { "type": "link", "id": "link" },
                { "type": "http_ts", "id": "plain", "path": "/play/plain" },
                { "type": "http_ts", "id": "lean", "path": "/play/lean",
                  "filter": { "keep": ["video", "audio"] } }
            ]
        }]),
        &json!(["api", "play"]),
    );
    let b = LinkNode::start_with_roles(
        rig.root(),
        "b",
        pb,
        json!({ "upstreams": [upstream("a", pa, "b", KEY_A)] }),
        json!([{
            "id": "ch1",
            "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }],
            "outputs": [{ "type": "http_ts", "id": "play" }]
        }]),
        &json!(["api", "play"]),
    );
    wait_until("A on air", SECS_20, || a.on_air("ch1"));
    wait_until("B on air", SECS_20, || b.on_air("ch1"));

    // The publisher's own output still carries SCTE-35 (the test is not vacuous).
    let plain = capture(&read_ts(a.api(), "/play/plain", 400_000));
    assert!(has_scte(&plain.pmt), "{:?}", plain.pmt);
    assert!(has_cuei(&plain.pmt));
    assert!(plain.pids.contains(&SCTE_PID));

    // A local output filter: only video and audio, and none of the SI the keep omits.
    let lean = capture(&read_ts(a.api(), "/play/lean", 400_000));
    assert_eq!(lean.pmt.streams.len(), 2, "{:?}", lean.pmt);
    assert!(!lean.pids.contains(&SCTE_PID));
    assert!(!lean.pids.contains(&0x11), "SDT not kept");
    assert!(!has_cuei(&lean.pmt));

    // What B got from A has neither the SCTE-35 stream nor the CUEI registration.
    let pulled = capture(&read_ts(b.api(), "/play/ch1", 400_000));
    assert!(!has_scte(&pulled.pmt), "{:?}", pulled.pmt);
    assert!(!has_cuei(&pulled.pmt), "{:?}", pulled.pmt);
    assert!(!pulled.pids.contains(&SCTE_PID));
    assert!(pulled.pmt.streams.iter().any(|s| s.stream_type == 0x1B));

    // Removing the peer filter ends the pull; B pulls again and gets SCTE-35 back.
    a.edit(|c| {
        c["link"]["peers"][0]
            .as_object_mut()
            .unwrap()
            .remove("filter");
    });
    wait_until("SCTE-35 arrives again", SECS_20, || {
        try_read_ts(b.api(), "/play/ch1", 400_000).is_some_and(|ts| has_scte(&capture(&ts).pmt))
    });
}

#[test]
fn a_mirror_rule_filter_refuses_components_on_the_subscriber_side() {
    let rig = LinkRig::new("filter-mirror");
    let (pa, pb) = (Ports::new(), Ports::new());
    let a = LinkNode::start(
        rig.root(),
        "a",
        pa,
        json!({ "peers": [peer("b", KEY_A)] }),
        json!([{
            "id": "ch1",
            "category": "tv",
            "inputs": [scte_input()],
            "outputs": [{ "type": "link", "id": "link" }]
        }]),
    );
    let b = LinkNode::start_with_roles(
        rig.root(),
        "b",
        pb,
        json!({
            "upstreams": [upstream("a", pa, "b", KEY_A)],
            "mirrors": [{
                "id": "tv", "from": ["a"], "on_demand": false,
                "outputs": [{ "type": "http_ts", "id": "play" }],
                "filter": { "drop": ["scte35"] }
            }]
        }),
        json!([]),
        &json!(["api", "play"]),
    );
    wait_until("A on air", SECS_20, || a.on_air("ch1"));
    wait_until("the derived stream is on air", SECS_20, || b.on_air("ch1"));
    let pulled = capture(&read_ts(b.api(), "/play/ch1", 400_000));
    assert!(!has_scte(&pulled.pmt), "{:?}", pulled.pmt);
    assert!(!has_cuei(&pulled.pmt));
    assert!(!pulled.pids.contains(&SCTE_PID));
}
