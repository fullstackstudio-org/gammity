//! SAT>IP adapters end to end, without a server: gammity runs with an adapter of
//! `type: "satip"` that points at the in-process fake SAT>IP server of `gammity-dvb`, which
//! serves a recording over RTP at its own pace through the PID filter plan the adapter asks
//! for. Everything else is real: the adapter task, the source registry, streams and outputs.
//! (The scan of the services of a recording is in `crates/gammity-dvb/tests/satip_adapter.rs`.)
//!
//! Not a proof for real servers: see docs/testing.md ("SAT>IP against a real server").

use std::time::Duration;

use gammity_dvb::backend::satip::fake_server::{FakeSatipConfig, FakeSatipServer};
use serde_json::{Value, json};

use crate::capture::UdpCapture;
use crate::config::Transform;
use crate::process::{Gammity, StartOptions};
use crate::scenario_dvb::{MPTS, api, dvb_stream, wait_api};
use crate::sender::LoopingStream;
use crate::verify::{verify, want_bytes};

/// How long the generated recording is: longer than any scenario.
const RECORDING_SECONDS: usize = 120;

/// The fake server serving `recording` at `bitrate_bps`.
async fn server(recording: Vec<u8>, bitrate_bps: u64) -> FakeSatipServer {
    let mut config = FakeSatipConfig::new(recording);
    config.bitrate_bps = bitrate_bps;
    FakeSatipServer::start(config)
        .await
        .expect("fake SAT>IP server")
}

/// The looped recording of `fx` with continuous counters and its bit rate.
fn looped(fx: &str) -> (Vec<u8>, u64) {
    let mut looping = LoopingStream::fixture(fx);
    let bytes_per_s = looping.rate();
    let packets = (bytes_per_s * RECORDING_SECONDS as f64 / 188.0) as usize;
    (looping.next_message(packets), (bytes_per_s * 8.0) as u64)
}

/// An adapter on the fake server, tuned to `frequency_mhz` over `transport`.
pub fn adapter(id: &str, port: u16, transport: &str, frequency_mhz: f64) -> Value {
    json!({
        "id": id,
        "type": "satip",
        "satip": { "host": "127.0.0.1", "port": port, "transport": transport },
        "tune": { "system": "dvbt", "frequency_mhz": frequency_mhz },
        "relock_grace_s": 60,
    })
}

fn options(adapters: Value, epg: Option<Value>) -> StartOptions {
    let mut extra = json!({ "adapters": adapters });
    if let Some(epg) = epg {
        extra["epg"] = epg;
    }
    StartOptions {
        extra: Some(extra),
        ..StartOptions::default()
    }
}

/// One adapter, three streams (one program each) over `transport`: every output is an SPTS
/// of its program, the adapter is locked and filters only the PIDs of the plan.
pub async fn three_streams_from_a_satip_adapter(transport: &str) {
    let (recording, bitrate) = looped(MPTS);
    let server = server(recording, bitrate).await;
    let pnrs = [101u16, 102, 103];
    let receivers = vec![
        UdpCapture::start().await,
        UdpCapture::start().await,
        UdpCapture::start().await,
    ];
    let streams: Vec<Value> = pnrs
        .iter()
        .zip(&receivers)
        .map(|(pnr, rx)| dvb_stream(&format!("ch{pnr}"), "a1", *pnr, rx.port))
        .collect();
    let mut g = Gammity::start_with(
        Value::Array(streams),
        options(
            json!([adapter("a1", server.port(), transport, 474.0)]),
            None,
        ),
    );
    for (pnr, rx) in pnrs.iter().zip(&receivers) {
        let t = Transform::program(*pnr);
        let cap = rx.collect(want_bytes(MPTS, &t), &mut g).await;
        verify(
            &cap,
            MPTS,
            &t,
            &format!("satip {transport} -> udp, program {pnr}"),
        );
    }
    let detail = wait_api(
        &mut g,
        "/api/v1/adapters/a1",
        "a locked adapter with its services",
        Duration::from_secs(10),
        |d| {
            d["status"]["state"] == "locked"
                && d["services"]["services"]
                    .as_array()
                    .is_some_and(|s| s.len() == 3)
        },
    )
    .await;
    assert_eq!(detail["filters"]["mode"], "pids", "{detail}");
    assert_eq!(detail["streams"].as_array().map(Vec::len), Some(3));
    let adapters = api(&g, "/api/v1/adapters").await;
    assert_eq!(adapters[0]["kind"], "satip", "{adapters}");
    assert_eq!(
        adapters[0]["server"],
        format!("127.0.0.1:{}", server.port()).as_str()
    );
    // The server was asked for the transponder of the config, on one session.
    assert_eq!(server.requests_of("SETUP").len(), 1);
    assert!(
        server.tunes()[0].starts_with("freq=474&"),
        "{:?}",
        server.tunes()
    );
    g.assert_alive();
}

/// EPG from the transponder of a SAT>IP adapter: an `eit` source reads the EIT through the
/// adapter, which asks the server for the EIT PID instead of the whole transport stream.
pub async fn eit_source_from_a_satip_adapter() {
    use crate::scenario_eit_source::{EVENTS, ONID, SERVICES, TSID, fixture_with_eit};

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let (_, bitrate) = looped(MPTS);
    let server = server(fixture_with_eit(MPTS, now), bitrate).await;
    let mut g = Gammity::start_with(
        json!([]),
        options(
            json!([adapter("a1", server.port(), "udp", 474.0)]),
            Some(json!({ "sources": [{ "id": "dvb", "type": "eit", "adapter": "a1" }] })),
        ),
    );
    let sources = wait_api(
        &mut g,
        "/api/v1/epg/sources",
        "three channels with complete schedules from the adapter",
        Duration::from_secs(40),
        |d| {
            d.as_array()
                .and_then(|a| a.iter().find(|s| s["id"] == "dvb"))
                .is_some_and(|s| s["channels"] == 3 && s["eit"]["schedule_complete"] == 3)
        },
    )
    .await;
    let source = sources
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"] == "dvb"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(source["state"], "ok", "{source}");
    assert_eq!(source["eit"]["input"], "dvb://a1", "{source}");
    let channels = api(&g, "/api/v1/epg/channels?source=dvb").await;
    for (id, name) in SERVICES {
        let channel_id = format!("{id}.{TSID}.{ONID}");
        let c = channels
            .as_array()
            .and_then(|a| a.iter().find(|c| c["id"] == channel_id.as_str()))
            .unwrap_or_else(|| panic!("channel {channel_id} missing: {channels}"));
        assert_eq!(c["names"][0]["text"], name);
        assert_eq!(c["events"], EVENTS, "{c}");
    }
    let detail = api(&g, "/api/v1/adapters/a1").await;
    assert_eq!(detail["filters"]["mode"], "pids", "{detail}");
    let pids: Vec<u64> = detail["filters"]["pids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    assert!(pids.contains(&0x12), "EIT filtered: {pids:?}");
    assert!(!pids.contains(&0x2000), "no whole TS: {pids:?}");
    g.assert_alive();
}

/// The server drops the connection: the adapter restarts, sets the session up again and the
/// stream returns.
pub async fn the_adapter_recovers_from_a_lost_session() {
    let (recording, bitrate) = looped(MPTS);
    let server = server(recording, bitrate).await;
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        json!([dvb_stream("ch101", "a1", 101, rx.port)]),
        options(json!([adapter("a1", server.port(), "udp", 474.0)]), None),
    );
    let t = Transform::program(101);
    let before = rx.collect(want_bytes(MPTS, &t), &mut g).await;
    verify(&before, MPTS, &t, "before the session is lost");

    server.drop_connections();
    wait_api(
        &mut g,
        "/api/v1/adapters/a1",
        "a restart and lock again",
        Duration::from_secs(40),
        |d| d["status"]["state"] == "locked" && d["status"]["restarts"].as_u64().unwrap_or(0) >= 1,
    )
    .await;
    assert_eq!(server.requests_of("SETUP").len(), 2);
    let after = rx
        .collect(before.data.len() + want_bytes(MPTS, &t), &mut g)
        .await;
    assert!(after.data.len() > before.data.len());
    let status = api(&g, "/api/v1/streams/ch101/status").await;
    assert_eq!(status["summary"]["status"], "onair", "{status}");
    g.assert_alive();
}
