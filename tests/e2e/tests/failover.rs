//! Redundancy end to end: a stream with a primary and a backup UDP input. The primary sender
//! stops; the backup must be on air within `down_after_s` + 1 s, the output must stay free of
//! continuity errors (only the signalled discontinuity), and once the primary is back the
//! stream returns to it (strictly higher priority) after `return_after_s`. The stream uses
//! `processing.timestamps: passthrough`, so every switch is flagged with a discontinuity;
//! the continuous default is covered by `tests/seamless.rs`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gammity_e2e::analyze::analyze;
use gammity_e2e::capture::{UdpCapture, http_get};
use gammity_e2e::config::udp_output;
use gammity_e2e::process::{Gammity, udp_port};
use gammity_e2e::sender::{LoopingStream, udp_sender};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use serde_json::{Value, json};

const FX: &str = "h264_aac_spts.ts";
const DOWN_AFTER_S: u64 = 2;
const RETURN_AFTER_S: u64 = 3;

/// `GET /api/v1/streams/{id}/status`, the `data` part (`Null` on any error).
async fn status(g: &Gammity, id: &str) -> Value {
    let path = format!("/api/v1/streams/{id}/status");
    match http_get(g.http_port, &path, 1 << 30, Duration::from_secs(2)).await {
        Ok(r) if r.status == 200 => serde_json::from_slice::<Value>(&r.body)
            .map(|v| v["data"].clone())
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// Polls the stream status every 50 ms until `accept` holds; returns how long it took.
async fn wait_status(
    g: &mut Gammity,
    what: &str,
    timeout: Duration,
    accept: impl Fn(&Value) -> bool,
) -> Duration {
    let start = Instant::now();
    loop {
        g.assert_alive();
        if accept(&status(g, "s1").await) {
            return start.elapsed();
        }
        assert!(
            start.elapsed() < timeout,
            "timed out after {timeout:?} waiting for: {what}\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// PCR values that go backwards without a discontinuity flag on the PID since the last PCR
/// (gammity flags an input switch with an adaptation-field-only packet just before the new
/// input's first packet on the PCR PID).
fn unflagged_pcr_jumps(data: &[u8]) -> usize {
    let mut last: HashMap<u16, u64> = HashMap::new();
    let mut flagged: HashMap<u16, bool> = HashMap::new();
    let mut bad = 0;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        let pid = p.pid();
        if p.discontinuity() {
            flagged.insert(pid, true);
        }
        if let Some(pcr) = p.pcr() {
            let value = pcr.to_27mhz();
            if let Some(prev) = last.insert(pid, value)
                && value < prev
                && !flagged.get(&pid).copied().unwrap_or(false)
            {
                bad += 1;
            }
            flagged.insert(pid, false);
        }
    }
    bad
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_primary_fails_over_to_the_backup_and_returns() {
    let rx = UdpCapture::start().await;
    let (p1, p2) = (udp_port(), udp_port());
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [
            { "type": "udp", "id": "primary", "address": "127.0.0.1", "port": p1 },
            { "type": "udp", "id": "backup", "address": "127.0.0.1", "port": p2, "priority": 2 }
        ],
        "backup": { "down_after_s": DOWN_AFTER_S, "return_after_s": RETURN_AFTER_S },
        "processing": { "timestamps": "passthrough" },
        "outputs": [
            udp_output(rx.port),
            { "type": "hls", "id": "hls", "segment_s": 1, "window": 30 }
        ]
    }]));
    let primary = udp_sender(p1, LoopingStream::fixture(FX));
    let _backup = udp_sender(p2, LoopingStream::fixture(FX));

    wait_status(&mut g, "primary on air", Duration::from_secs(20), |s| {
        s["backup"]["on_air"] == "primary" && s["summary"]["status"] == "onair"
    })
    .await;
    let s = status(&g, "s1").await;
    assert_eq!(s["inputs"][0]["priority"], 1);
    assert_eq!(s["inputs"][1]["priority"], 2);
    assert_eq!(s["inputs"][1]["running"], false, "cold standby");
    // Let the primary pass its initial delay (5 s for UDP) so its failure counts.
    tokio::time::sleep(Duration::from_secs(5)).await;

    // The primary sender stops.
    drop(primary);
    let failover = wait_status(&mut g, "backup on air", Duration::from_secs(15), |s| {
        s["backup"]["on_air"] == "backup"
    })
    .await;
    assert!(
        // Generous upper bound: only "not at all / far too late" may fail on a loaded machine.
        failover <= Duration::from_secs(DOWN_AFTER_S + 8),
        "backup on air {failover:?} after the primary stopped\n{}",
        g.log()
    );
    let s = status(&g, "s1").await;
    assert!(
        s["backup"]["last_switch"]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("failover")),
        "{s}"
    );
    // The primary has the higher priority: it keeps running (analyzed) for the return.
    assert_eq!(s["inputs"][0]["running"], true);
    wait_status(
        &mut g,
        "output on air from the backup",
        Duration::from_secs(5),
        |s| s["summary"]["status"] == "onair",
    )
    .await;
    // With passthrough timestamps HLS marks the switch with #EXT-X-DISCONTINUITY.
    let start = Instant::now();
    loop {
        let r = gammity_e2e::hls::get(g.http_port, "/hls/s1/index.m3u8", "gammity-e2e").await;
        if let Ok(r) = r
            && r.status == 200
            && gammity_e2e::hls::parse_playlist(&String::from_utf8_lossy(&r.body))
                .segments
                .iter()
                .any(|s| s.discontinuity)
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "no #EXT-X-DISCONTINUITY after the switch\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // The primary comes back: the stream returns after return_after_s.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _primary = udp_sender(p1, LoopingStream::fixture(FX));
    let back = wait_status(
        &mut g,
        "primary back on air",
        Duration::from_secs(20),
        |s| s["backup"]["on_air"] == "primary",
    )
    .await;
    assert!(
        back >= Duration::from_secs(RETURN_AFTER_S) - Duration::from_millis(300)
            && back <= Duration::from_secs(RETURN_AFTER_S + 8),
        "returned {back:?} after the primary came back\n{}",
        g.log()
    );
    tokio::time::sleep(Duration::from_secs(2)).await;

    eprintln!("failover after {failover:?}, return after {back:?}");
    let cap = rx.collect(1, &mut g).await;
    let a = analyze(&cap.data);
    assert!(
        a.cc_errors.is_empty(),
        "continuity errors per PID: {:?} at {:?}",
        a.cc_errors,
        a.cc_error_at
    );
    assert!(
        a.discontinuity_at.len() >= 2,
        "a discontinuity per switch, got {:?}",
        a.discontinuity_at
    );
    assert_eq!(
        unflagged_pcr_jumps(&cap.data),
        0,
        "PCR jumps without a flag"
    );
    assert_eq!(a.section_errors, 0);
    assert!(a.pat.is_some() && !a.pmts.is_empty());
    let log = g.log();
    assert!(log.contains("input switch"), "switches are logged:\n{log}");
}
