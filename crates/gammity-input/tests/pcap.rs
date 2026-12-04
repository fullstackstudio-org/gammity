//! Pcap source: flow selection, RTP strip, pacing on the capture timestamps and looping.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod common;

use std::time::Duration;

use common::{collect, fixture, registry, subscribe};
use gammity_config::model::PcapInput;
use gammity_input::PcapFactory;
use gammity_ts::pcap::{Endpoints, PcapWriter};

/// Datagrams of 7 packets, 40 ms apart.
const STEP_NS: u64 = 40_000_000;

fn flow(addr: &str) -> Endpoints {
    Endpoints {
        src: "10.1.1.1:4000".parse().unwrap(),
        dst: addr.parse().unwrap(),
    }
}

/// A capture of `ts` as two flows (the first is noise, then TS with RTP on 239.1.1.1:5000 and
/// the same TS plain on 239.2.2.2:6000).
fn capture(ts: &[u8]) -> Vec<u8> {
    let mut w = PcapWriter::new();
    let mut out = PcapWriter::file_header().to_vec();
    w.datagram(
        &mut out,
        1_000,
        flow("239.9.9.9:9999"),
        b"not transport stream",
    );
    for (i, part) in ts.chunks(7 * 188).enumerate() {
        let at = 1_000_000_000 + i as u64 * STEP_NS;
        let mut rtp = vec![0x80, 33, (i >> 8) as u8, i as u8, 0, 0, 0, 0, 0, 0, 0, 1];
        rtp.extend_from_slice(part);
        w.datagram(&mut out, at, flow("239.1.1.1:5000"), &rtp);
        // The other flow is shifted so it can be told apart.
        let mut other = part.to_vec();
        other[1] ^= 0x40; // flip the transport priority bit of the first packet
        w.datagram(&mut out, at + 1_000, flow("239.2.2.2:6000"), &other);
    }
    out
}

fn input(path: &std::path::Path, extra: serde_json::Value) -> PcapInput {
    let mut v = serde_json::json!({ "id": "p", "path": path });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(v).unwrap()
}

fn write_capture(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-pcap-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("capture.pcap");
    std::fs::write(&path, bytes).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn replays_the_first_ts_flow_paced_on_the_timestamps() {
    let want = fixture();
    let path = write_capture("first", &capture(&want));
    let factory = PcapFactory::new(&input(&path, serde_json::json!({ "loop": false }))).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    let expected = Duration::from_nanos((want.len().div_ceil(7 * 188) as u64 - 1) * STEP_NS);
    let (got, first, last) = collect(&mut sub, want.len(), expected + Duration::from_secs(5)).await;
    assert!(got == want, "replayed bytes differ from the first flow");
    let played = last.unwrap().duration_since(first.unwrap());
    assert!(
        played.abs_diff(expected) < Duration::from_millis(300),
        "played {played:?}, captured {expected:?}"
    );
    assert!(stats.skipped.get() >= 1, "the noise flow is skipped");
    assert_eq!(stats.loops.get(), 0);
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_flow_setting_picks_another_flow() {
    let want = fixture();
    let path = write_capture("flow", &capture(&want));
    let factory = PcapFactory::new(&input(
        &path,
        serde_json::json!({ "flow": "239.2.2.2:6000", "loop": false }),
    ))
    .unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    let (got, _, _) = collect(&mut sub, want.len(), Duration::from_secs(8)).await;
    assert_eq!(got.len(), want.len());
    // The second flow differs in one bit of the first packet of every datagram.
    for (i, (a, b)) in got.chunks(7 * 188).zip(want.chunks(7 * 188)).enumerate() {
        assert_eq!(a[1] ^ b[1], 0x40, "datagram {i}");
        assert_eq!(a[2..], b[2..]);
    }
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn loops_and_keeps_the_counters_going() {
    let want = fixture();
    let path = write_capture("loop", &capture(&want));
    let factory = PcapFactory::new(&input(&path, serde_json::json!({ "loop": true }))).unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    let (got, _, _) = collect(&mut sub, want.len() * 2, Duration::from_secs(10)).await;
    assert_eq!(got.len(), want.len() * 2);
    assert!(got[..want.len()] == want[..], "first pass differs");
    assert!(stats.loops.get() >= 1);
    // Continuity over the wrap, per PID.
    let mut last: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
    for raw in got.as_chunks::<188>().0 {
        let p = gammity_ts::packet::TsPacket::new(raw);
        if p.pid() == 0x1FFF {
            continue;
        }
        if let Some(prev) = last.insert(p.pid(), p.cc()) {
            let next = if p.has_payload() {
                (prev + 1) & 0xF
            } else {
                prev
            };
            assert!(p.cc() == next || p.cc() == prev, "pid {:#x}", p.pid());
        }
    }
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_capture_without_ts_fails_the_source() {
    let mut w = PcapWriter::new();
    let mut out = PcapWriter::file_header().to_vec();
    w.datagram(&mut out, 1, flow("239.9.9.9:9999"), b"hello");
    let path = write_capture("none", &out);
    let factory = PcapFactory::new(&input(&path, serde_json::json!({}))).unwrap();
    let registry = registry();
    let sub = subscribe(&registry, factory);
    let mut status = sub.status();
    let failed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = status.borrow_and_update().clone();
            if matches!(s, gammity_core::SourceStatus::Failed { .. }) {
                return s;
            }
            if status.changed().await.is_err() {
                return s;
            }
        }
    })
    .await;
    assert!(
        matches!(failed, Ok(gammity_core::SourceStatus::Failed { .. })),
        "{failed:?}"
    );
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}
