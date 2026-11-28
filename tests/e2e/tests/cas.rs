//! BISS descrambling end to end: a BISS-scrambled file input through the gammity binary to a
//! UDP output, checked with our own analyzer (byte-identical elementary-stream payloads to the
//! clear fixture), ffprobe and TSDuck; a TSDuck-scrambled input (`tsp -P scrambler`) as an
//! interop check; and the failover health after the descrambler: a wrong key makes the input
//! unhealthy (`scrambled`) and the stream moves to a clear backup.
//!
//! Test keys only; they protect nothing.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use gammity_cas::descramble::biss;
use gammity_config::model::BissChecksum;
use gammity_csa::{Key, Parity, scramble_packets_where};
use gammity_e2e::analyze::analyze;
use gammity_e2e::capture::{UdpCapture, http_get};
use gammity_e2e::config::{Transform, udp_output};
use gammity_e2e::process::{Gammity, StartOptions, TempDir, fixture, fixture_path};
use gammity_e2e::tools;
use gammity_e2e::verify::{verify, want_bytes_before_wrap};
use gammity_ts::TsPacket;
use serde_json::{Value, json};

const FX: &str = "h264_aac_spts.ts";
const KEY: &str = "A1B2C3D4E5F6";
const KEY16: &str = "A1B2C316D4E5F6AF";

/// Writes `fx` with its elementary streams scrambled under `key` (even parity) to `dir`.
fn scrambled_file(dir: &TempDir, fx: &str, key: &Key) -> PathBuf {
    let data = fixture(fx);
    let a = analyze(&data);
    let es = a.es_pids();
    let mut pkts = data.as_chunks::<188>().0.to_vec();
    let stats = scramble_packets_where(&mut pkts, key, Parity::Even, |p| {
        es.contains(&TsPacket::new(p).pid())
    });
    assert!(stats.scrambled > 100, "{stats:?}");
    let path = dir.path().join(format!("biss-{fx}"));
    std::fs::write(&path, pkts.concat()).expect("write scrambled fixture");
    path
}

fn file_input(id: &str, path: &std::path::Path, descramble: Option<Value>) -> Value {
    let mut v = json!({ "type": "file", "id": id, "path": path, "loop": true });
    if let Some(d) = descramble {
        v["descramble"] = d;
    }
    v
}

async fn biss_file_to_udp(
    path: &std::path::Path,
    descramble: Value,
    env: Vec<(String, std::ffi::OsString)>,
    what: &str,
) {
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        json!([{
            "id": "s1",
            "inputs": [file_input("in", path, Some(descramble))],
            "outputs": [udp_output(rx.port)]
        }]),
        StartOptions {
            env,
            ..StartOptions::default()
        },
    );
    let t = Transform::none();
    let cap = rx.collect(want_bytes_before_wrap(FX, &t), &mut g).await;
    let out = analyze(&cap.data);
    assert!(
        cap.data.as_chunks::<188>().0.iter().all(|p| p[3] >> 6 == 0),
        "{what}: scrambled packets in the output"
    );
    // The regenerated PMT has no CA descriptor (tag 0x09).
    for pmt in out.pmts.values() {
        let has_ca = pmt
            .program_descriptors
            .iter()
            .chain(pmt.streams.iter().flat_map(|s| s.descriptors.iter()))
            .any(|d| d.tag == 0x09);
        assert!(!has_ca, "{what}: CA descriptor in the output PMT");
    }
    verify(&cap, FX, &t, what);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn biss_mode_1_file_to_udp_is_the_clear_source() {
    let dir = TempDir::new("biss1");
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let path = scrambled_file(&dir, FX, &key);
    // The key comes from the environment, as it should in production.
    biss_file_to_udp(
        &path,
        json!({ "type": "biss", "key": "${env:E2E_BISS_KEY}" }),
        vec![("E2E_BISS_KEY".into(), KEY.into())],
        "biss mode 1",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn biss_mode_e_file_to_udp_is_the_clear_source() {
    let dir = TempDir::new("bisse");
    let id = "00451338957377";
    let sw = gammity_csa::cw_checksum([0x13, 0x57, 0x9B, 0, 0x24, 0x68, 0xAC, 0]);
    let esw: String = biss::mode_e_encrypt(sw, id)
        .unwrap()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    let path = scrambled_file(&dir, FX, &Key::with_checksum(sw));
    biss_file_to_udp(
        &path,
        json!({ "type": "biss_e", "esw": esw, "id": id }),
        Vec::new(),
        "biss mode E",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tsduck_scrambled_input_is_descrambled() {
    if !tools::have("tsp") {
        return;
    }
    let dir = TempDir::new("tspscr");
    let src = analyze(&fixture(FX));
    let pnr = src.program_numbers()[0];
    let out = dir.path().join("tsp-scrambled.ts");
    let status = Command::new("tsp")
        .arg("-I")
        .arg("file")
        .arg(fixture_path(FX))
        .args(["-P", "scrambler", &pnr.to_string(), "--cw", KEY16])
        .arg("-O")
        .arg("file")
        .arg(&out)
        .status()
        .expect("run tsp");
    assert!(status.success(), "tsp scrambler failed");
    let scrambled = std::fs::read(&out).expect("tsp output");
    let n = scrambled
        .as_chunks::<188>()
        .0
        .iter()
        .filter(|p| p[3] >> 6 >= 2)
        .count();
    assert!(n > 100, "tsp scrambled {n} packets");
    // 16 digits with correct checksum bytes: `auto` and `none` give the same control word.
    biss_file_to_udp(
        &out,
        json!({ "type": "biss", "key": KEY16, "checksum": "none" }),
        Vec::new(),
        "tsp -P scrambler",
    )
    .await;
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_key_makes_the_input_unhealthy_and_the_clear_backup_takes_over() {
    let dir = TempDir::new("biss-failover");
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let path = scrambled_file(&dir, FX, &key);
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([{
        "id": "s1",
        "inputs": [
            file_input("biss", &path, Some(json!({ "type": "biss", "key": "0102030405AA" }))),
            file_input("clear", &fixture_path(FX), None)
        ],
        "backup": {
            "down_after_s": 1,
            "initial_delay_s": 1,
            "fail_on": ["no_data", "scrambled"]
        },
        "outputs": [udp_output(rx.port)]
    }]));
    let start = Instant::now();
    loop {
        g.assert_alive();
        let s = status(&g, "s1").await;
        if s["backup"]["on_air"] == "clear" {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the clear backup never took over: {s}\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Nothing scrambled ever left: the wrong key dropped everything until the switch.
    let cap = rx.collect(16 * 1024, &mut g).await;
    assert!(
        cap.data.as_chunks::<188>().0.iter().all(|p| p[3] >> 6 == 0),
        "scrambled packets in the output"
    );
}

// ---------------------------------------------------------------------------------------------
// Softcam (task 8.6): a file input with `descramble.type = "cam"` gets its control word from an
// in-process fake newcamd server (test ECM format, CAS-AD-11).

const CAM_CAID: u16 = 0x7F01;
const CAM_ECM_PID: u16 = 0x1FF0;
const CAM_DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];

/// Writes `fx` scrambled under `cw` (even parity), its PMT with a CA descriptor for
/// [`CAM_ECM_PID`], and a test ECM carrying `cw` after every PMT.
fn cam_scrambled_file(dir: &TempDir, fx: &str, cw: [u8; 8]) -> PathBuf {
    use gammity_ts::descriptor::CaDescriptor;
    use gammity_ts::{KnownDescriptor, Pmt, SectionAssembler, SectionPacketizer};

    let data = fixture(fx);
    let a = analyze(&data);
    let es = a.es_pids();
    let pmt_pids = a.pmt_pids();
    let mut pkts = data.as_chunks::<188>().0.to_vec();
    let stats = scramble_packets_where(&mut pkts, &Key::new(cw), Parity::Even, |p| {
        es.contains(&TsPacket::new(p).pid())
    });
    assert!(stats.scrambled > 100, "{stats:?}");
    let mut pair = [0u8; 16];
    pair[..8].copy_from_slice(&cw);
    let ecm = gammity_cas::testing::test_ecm(0x80, &pair, 1);
    let ca = KnownDescriptor::Ca(CaDescriptor {
        ca_system_id: CAM_CAID,
        ca_pid: CAM_ECM_PID,
        private_data: Vec::new(),
    })
    .to_descriptor()
    .expect("ca descriptor");
    let mut asm = SectionAssembler::new();
    let (mut pmt_cc, mut ecm_cc) = (0u8, 0u8);
    let mut out = Vec::with_capacity(data.len() + data.len() / 10);
    for p in &pkts {
        let pid = TsPacket::new(p).pid();
        if !pmt_pids.contains(&pid) {
            out.extend_from_slice(p);
            continue;
        }
        let mut sections = Vec::new();
        asm.push(&TsPacket::new(p), |s| sections.push(s.to_vec()));
        for s in sections {
            let mut pmt = Pmt::parse(&s).expect("fixture PMT");
            pmt.program_descriptors.push(ca.clone());
            let section = pmt.to_section().expect("PMT");
            pmt_cc = SectionPacketizer::new(pid)
                .expect("pid")
                .packetize(&section, pmt_cc, &mut out);
            ecm_cc = SectionPacketizer::new(CAM_ECM_PID)
                .expect("pid")
                .packetize(&ecm, ecm_cc, &mut out);
        }
    }
    let path = dir.path().join(format!("cam-{fx}"));
    std::fs::write(&path, out).expect("write scrambled fixture");
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn softcam_file_to_udp_is_the_clear_source() {
    use gammity_cas::newcamd::{CardData, CardProvider};
    use gammity_cas::testing::{FakeNewcamdConfig, FakeNewcamdServer};

    let server = FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "e2e".into(),
        password: "e2e-pass".into(),
        des_key: CAM_DES,
        card: CardData {
            caid: CAM_CAID,
            au: false,
            ua: [0; 8],
            providers: vec![CardProvider {
                ident: 0,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(20),
    })
    .await
    .expect("fake newcamd server");
    let dir = TempDir::new("cam");
    let path = cam_scrambled_file(&dir, FX, [0x11, 0x22, 0x33, 0x66, 0x44, 0x55, 0x66, 0xFF]);
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        json!([{
            "id": "s1",
            "inputs": [file_input("in", &path, Some(json!({ "type": "cam", "cams": ["cam1"] })))],
            "outputs": [udp_output(rx.port)]
        }]),
        StartOptions {
            env: vec![("E2E_CAM_PASS".into(), "e2e-pass".into())],
            extra: Some(json!({ "softcam": [{
                "id": "cam1", "type": "newcamd", "host": "127.0.0.1",
                "port": server.addr().port(), "user": "e2e",
                "password": "${env:E2E_CAM_PASS}",
                "des_key": "0102030405060708091011121314"
            }]})),
            ..StartOptions::default()
        },
    );
    let t = Transform::none();
    let cap = rx.collect(want_bytes_before_wrap(FX, &t), &mut g).await;
    assert!(
        cap.data.as_chunks::<188>().0.iter().all(|p| p[3] >> 6 == 0),
        "softcam: scrambled packets in the output"
    );
    let out = analyze(&cap.data);
    assert_eq!(out.count(CAM_ECM_PID), 0, "the ECM PID is stripped");
    for pmt in out.pmts.values() {
        assert!(
            !pmt.program_descriptors.iter().any(|d| d.tag == 0x09),
            "CA descriptor in the output PMT"
        );
    }
    verify(&cap, FX, &t, "softcam");
    assert!(server.ecm_requests() >= 1);
    assert_eq!(server.logins(), (1, 0));
    assert!(!g.log().contains("e2e-pass"), "the password is in the log");
}
