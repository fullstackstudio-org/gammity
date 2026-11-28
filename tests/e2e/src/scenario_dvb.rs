//! DVB adapters end to end, without a card: gammity runs on the fake backend
//! (`GAMMITY_DVB_BACKEND=fake:<scenario.json>`), which replays a recorded MPTS at its own
//! pace through the PID filter plan the adapter applies. Everything above the kernel is real:
//! the adapter task, the source registry, the streams and the outputs.
//!
//! The recording is a generated fixture looped for a while with continuous continuity
//! counters, so the replay does not wrap during a scenario.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::analyze::analyze;
use crate::capture::{UdpCapture, http_get};
use crate::config::{Transform, udp_output};
use crate::process::{Gammity, StartOptions, TempDir, udp_port};
use crate::sender::{LoopingStream, udp_sender};
use crate::verify::{verify, want_bytes};

/// The recording the fake transponders replay: three programs (101, 102 and 103).
pub const MPTS: &str = "mpts_3programs.ts";
/// The environment variable that selects the backend.
pub const BACKEND_ENV: &str = "GAMMITY_DVB_BACKEND";
/// How long the generated recording is: longer than any scenario.
const RECORDING_SECONDS: usize = 120;

/// One transponder of the fake device.
#[derive(Debug, Clone)]
pub struct Transponder {
    /// The frequency as configured (`tune.frequency_mhz`).
    pub frequency_mhz: f64,
    /// Windows in which lock is lost: `(at_ms, duration_ms)` after the tune.
    pub lock_lost: Vec<(u64, u64)>,
}

impl Transponder {
    /// A transponder that locks at once and keeps lock.
    pub fn new(frequency_mhz: f64) -> Self {
        Self {
            frequency_mhz,
            lock_lost: Vec::new(),
        }
    }

    /// Lock is lost from `at_ms` for `duration_ms` after every tune.
    pub fn losing_lock(mut self, at_ms: u64, duration_ms: u64) -> Self {
        self.lock_lost.push((at_ms, duration_ms));
        self
    }
}

/// A scenario file for the fake backend with one device (adapter 0, frontend 0) and a
/// recording that every transponder replays.
#[derive(Debug)]
pub struct FakeDvb {
    /// Keeps the files until the scenario is over.
    _dir: TempDir,
    scenario: PathBuf,
}

impl FakeDvb {
    /// Writes the recording of `fx` and the scenario with `transponders`.
    pub fn new(fx: &str, transponders: &[Transponder]) -> Self {
        let mut looping = LoopingStream::fixture(fx);
        let bytes_per_s = looping.rate();
        let packets = (bytes_per_s * RECORDING_SECONDS as f64 / 188.0) as usize;
        let bitrate_bps = (bytes_per_s * 8.0) as u64;
        Self::with_recording(
            &looping.next_message(packets),
            Some(bitrate_bps),
            transponders,
        )
    }

    /// Writes `recording` (paced at `bitrate_bps`, or by its PCRs) and the scenario with
    /// `transponders`; the fake replays it in a loop.
    pub fn with_recording(
        recording_data: &[u8],
        bitrate_bps: Option<u64>,
        transponders: &[Transponder],
    ) -> Self {
        let dir = TempDir::new("dvb");
        let recording = dir.path().join("recording.ts");
        std::fs::write(&recording, recording_data).expect("write recording");
        let transponders: Vec<Value> = transponders
            .iter()
            .map(|t| {
                json!({
                    "frequency_mhz": t.frequency_mhz,
                    "file": recording,
                    "bitrate_bps": bitrate_bps,
                    "loop": true,
                    "lock_after_ms": 100,
                    "signal": { "snr_db": 13.2, "ber": 1.2e-7 },
                    "lock_lost": t.lock_lost.iter()
                        .map(|(at, duration)| json!({ "at_ms": at, "duration_ms": duration }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let scenario = dir.path().join("scenario.json");
        std::fs::write(
            &scenario,
            serde_json::to_vec_pretty(&json!({
                "devices": [{ "adapter": 0, "frontend": 0, "name": "Fake tuner",
                              "transponders": transponders }]
            }))
            .expect("json"),
        )
        .expect("write scenario");
        Self {
            _dir: dir,
            scenario,
        }
    }

    /// The options that start gammity on this scenario with `adapters` in its config.
    pub fn options(&self, adapters: Value) -> StartOptions {
        StartOptions {
            env: vec![(
                BACKEND_ENV.to_owned(),
                format!("fake:{}", self.scenario.display()).into(),
            )],
            extra: Some(json!({ "adapters": adapters })),
            ..StartOptions::default()
        }
    }
}

/// An adapter on the fake device, tuned to `frequency_mhz` (DVB-T keeps the config short).
pub fn adapter(id: &str, frequency_mhz: f64) -> Value {
    json!({
        "id": id,
        "adapter": 0,
        "tune": { "system": "dvbt", "frequency_mhz": frequency_mhz },
        // A lock loss in a scenario is part of the script, not a reason to retune.
        "relock_grace_s": 60,
    })
}

/// A stream with a `dvb` input on `adapter` selecting `pnr`, and a UDP output.
pub fn dvb_stream(id: &str, adapter: &str, pnr: u16, out_port: u16) -> Value {
    json!({
        "id": id,
        "inputs": [{ "type": "dvb", "id": "tuner", "adapter": adapter, "pnr": pnr }],
        "outputs": [udp_output(out_port)],
    })
}

/// `GET path` of the API, the `data` part (`Null` on any error).
pub async fn api(g: &Gammity, path: &str) -> Value {
    match http_get(g.http_port, path, 1 << 30, Duration::from_secs(2)).await {
        Ok(r) if r.status == 200 => serde_json::from_slice::<Value>(&r.body)
            .map(|v| v["data"].clone())
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// Polls `path` until `accept` holds on its data; panics with the gammity log on timeout.
pub async fn wait_api(
    g: &mut Gammity,
    path: &str,
    what: &str,
    timeout: Duration,
    accept: impl Fn(&Value) -> bool,
) -> Value {
    let start = Instant::now();
    loop {
        g.assert_alive();
        let data = api(g, path).await;
        if accept(&data) {
            return data;
        }
        assert!(
            start.elapsed() < timeout,
            "timed out after {timeout:?} waiting for {what}; last answer: {data}\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// One adapter, three streams (one program each), UDP outputs: every output is an SPTS of
/// its program and clean, the adapter is locked and filters only the PIDs of the plan.
pub async fn three_streams_from_one_adapter() {
    let fake = FakeDvb::new(MPTS, &[Transponder::new(474.0)]);
    let pnrs = [101u16, 102, 103];
    let receivers: Vec<UdpCapture> = vec![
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
        fake.options(json!([adapter("a1", 474.0)])),
    );
    for (pnr, rx) in pnrs.iter().zip(&receivers) {
        let t = Transform::program(*pnr);
        let cap = rx.collect(want_bytes(MPTS, &t), &mut g).await;
        verify(&cap, MPTS, &t, &format!("dvb a1 -> udp, program {pnr}"));
    }

    // The adapter shows lock and the signal of the script, with the services of the air.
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
    assert_eq!(detail["status"]["signal"]["snr_db"], 13.2);
    assert_eq!(detail["filters"]["mode"], "pids", "{detail}");
    assert_eq!(detail["streams"].as_array().map(Vec::len), Some(3));
    let adapters = api(&g, "/api/v1/adapters").await;
    assert_eq!(adapters.as_array().map(Vec::len), Some(1));
    g.assert_alive();
}

/// A change of the tuning in the config file retunes the adapter in place: no stream
/// restarts, no input is re-created, and data keeps flowing on the new transponder.
pub async fn retune_does_not_restart_streams() {
    let fake = FakeDvb::new(MPTS, &[Transponder::new(474.0), Transponder::new(482.0)]);
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        json!([dvb_stream("ch101", "a1", 101, rx.port)]),
        fake.options(json!([adapter("a1", 474.0)])),
    );
    let t = Transform::program(101);
    let before = rx.collect(want_bytes(MPTS, &t), &mut g).await;
    verify(&before, MPTS, &t, "before the retune");
    wait_api(
        &mut g,
        "/api/v1/adapters/a1",
        "locked on 474",
        Duration::from_secs(10),
        |d| d["status"]["state"] == "locked" && d["tune"] == "474 MHz",
    )
    .await;

    g.rewrite_section("adapters", json!([adapter("a1", 482.0)]));
    let detail = wait_api(
        &mut g,
        "/api/v1/adapters/a1",
        "locked on 482 after one retune",
        Duration::from_secs(20),
        |d| {
            d["status"]["state"] == "locked"
                && d["tune"] == "482 MHz"
                && d["status"]["retunes"] == 1
        },
    )
    .await;
    assert_eq!(detail["status"]["restarts"], 0, "{detail}");

    // Data keeps arriving on the same stream.
    let after = rx
        .collect(before.data.len() + want_bytes(MPTS, &t), &mut g)
        .await;
    let tail = &after.data[before.data.len()..];
    let a = analyze(tail);
    assert!(a.pat.is_some(), "the PAT of the stream after the retune");
    let status = api(&g, "/api/v1/streams/ch101/status").await;
    assert_eq!(status["summary"]["status"], "onair", "{status}");
    let log = g.log();
    assert!(
        log.contains("adapter config changed"),
        "the retune is logged:\n{log}"
    );
    assert!(
        !log.contains("stream updated from config"),
        "a stream was changed for a retune:\n{log}"
    );
    assert!(
        !log.contains("restarting stream"),
        "a stream restarted for a retune:\n{log}"
    );
    g.assert_alive();
}

/// Redundancy between a `dvb` input (priority 1) and a UDP input (priority 2): lock loss on
/// the transponder moves the stream to the UDP input, and it returns when lock is back.
pub async fn dvb_and_udp_redundancy() {
    // Lock is lost 8 s after the (only) tune and comes back 7 s later.
    let fake = FakeDvb::new(MPTS, &[Transponder::new(474.0).losing_lock(8_000, 7_000)]);
    let rx = UdpCapture::start().await;
    let backup_port = udp_port();
    let _backup = udp_sender(backup_port, LoopingStream::fixture("h264_aac_spts.ts"));
    let mut g = Gammity::start_with(
        json!([{
            "id": "s1",
            "inputs": [
                { "type": "dvb", "id": "tuner", "adapter": "a1", "pnr": 101 },
                { "type": "udp", "id": "backup", "address": "127.0.0.1", "port": backup_port,
                  "priority": 2 }
            ],
            "backup": { "down_after_s": 2, "return_after_s": 3, "initial_delay_s": 2 },
            "outputs": [udp_output(rx.port)]
        }]),
        fake.options(json!([adapter("a1", 474.0)])),
    );
    let on_air = |want: &'static str| {
        move |s: &Value| s["backup"]["on_air"] == want && s["summary"]["status"] == "onair"
    };
    wait_api(
        &mut g,
        "/api/v1/streams/s1/status",
        "the tuner on air",
        Duration::from_secs(20),
        on_air("tuner"),
    )
    .await;
    wait_api(
        &mut g,
        "/api/v1/streams/s1/status",
        "the backup on air after the lock loss",
        Duration::from_secs(25),
        on_air("backup"),
    )
    .await;
    let adapter_after_loss = api(&g, "/api/v1/adapters/a1").await;
    assert!(
        adapter_after_loss["events"]
            .as_array()
            .is_some_and(|e| e.iter().any(|e| e["kind"] == "lock_lost")),
        "the adapter reports the lock loss: {adapter_after_loss}"
    );
    wait_api(
        &mut g,
        "/api/v1/streams/s1/status",
        "the tuner back on air",
        Duration::from_secs(30),
        on_air("tuner"),
    )
    .await;
    let detail = api(&g, "/api/v1/adapters/a1").await;
    assert!(
        detail["events"].as_array().is_some_and(|e| e
            .iter()
            .filter(|e| e["kind"] == "lock")
            .count()
            >= 2),
        "the adapter locked again: {detail}"
    );
    assert_eq!(
        detail["status"]["retunes"], 0,
        "the script did that, not a retune"
    );
    g.assert_alive();
}

/// EPG from the transponder (task 7.11): the fake adapter replays an MPTS with EIT
/// present/following and schedule for three services, and an `eit` source reads the adapter
/// directly (`"adapter": "a1"`, no stream at all). The API shows the three channels with the
/// written programmes, and the adapter filters the EIT PID instead of the whole TS.
pub async fn eit_source_from_adapter() {
    use crate::scenario_eit_source::{EVENTS, ONID, SERVICES, TSID, fixture_with_eit, title};

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let fake = FakeDvb::with_recording(
        &fixture_with_eit(MPTS, now),
        None,
        &[Transponder::new(474.0)],
    );
    let mut options = fake.options(json!([adapter("a1", 474.0)]));
    if let Some(extra) = options.extra.as_mut() {
        extra["epg"] = json!({ "sources": [{ "id": "dvb", "type": "eit", "adapter": "a1" }] });
    }
    let mut g = Gammity::start_with(json!([]), options);

    let source = wait_api(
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
    let source = source
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"] == "dvb"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(source["kind"], "eit");
    assert_eq!(source["state"], "ok", "{source}");
    assert_eq!(source["location"], "adapter a1", "{source}");
    assert_eq!(source["eit"]["input"], "dvb://a1", "{source}");
    assert_eq!(source["eit"]["services"], 3);

    let channels = api(&g, "/api/v1/epg/channels?source=dvb").await;
    for (id, name) in SERVICES {
        let channel_id = format!("{id}.{TSID}.{ONID}");
        let c = channels
            .as_array()
            .and_then(|a| a.iter().find(|c| c["id"] == channel_id.as_str()))
            .unwrap_or_else(|| panic!("channel {channel_id} missing: {channels}"));
        assert_eq!(c["names"][0]["text"], name);
        assert_eq!(c["events"], EVENTS, "{c}");
        let nn = api(
            &g,
            &format!("/api/v1/epg/channels/{channel_id}/now?source=dvb"),
        )
        .await;
        let now_title = nn["now"]["titles"][0]["text"].as_str().unwrap_or_default();
        assert!(
            (0..EVENTS).any(|i| now_title == title(id, i)),
            "now/next of {channel_id}: {nn}"
        );
    }

    // The adapter filters the EIT for the tap, not the whole transport stream.
    let detail = api(&g, "/api/v1/adapters/a1").await;
    assert_eq!(detail["filters"]["mode"], "pids", "{detail}");
    let pids: Vec<u64> = detail["filters"]["pids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    assert!(pids.contains(&0x12), "EIT filtered: {pids:?}");
    assert!(pids.contains(&0x11), "SDT filtered: {pids:?}");
    assert!(!pids.contains(&0x2000), "no whole TS: {pids:?}");
    assert!(
        detail["status"]["subscribers"].as_u64().unwrap_or(0) >= 1,
        "{detail}"
    );
    g.assert_alive();
}
