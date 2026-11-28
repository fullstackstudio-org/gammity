//! Scrambling through the whole engine (tasks 8.9 and 8.12), on loopback UDP:
//!
//! - BISS: a clear file stream with a `udp` output scrambled with BISS feeds a second stream
//!   whose `udp` input descrambles with the same key; a second output of the first stream
//!   (HTTP-TS) stays clear.
//! - Simulcrypt: a clear file stream with `scramble` (ECMG: an in-process `FakeEcmg`) sends on
//!   UDP to a stream that descrambles with a softcam (an in-process `FakeNewcamdServer`, which
//!   reads the control words out of the test ECMs). Its HTTP-TS output must be clear, and the
//!   scrambled stream's output carries the CA descriptor, ECMs and `free_CA_mode`.
//!
//! Test keys and loopback addresses only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::{Server, fixture};
use gammity_cas::newcamd::{CardData, CardProvider};
use gammity_cas::testing::{FakeEcmg, FakeEcmgConfig, FakeNewcamdConfig, FakeNewcamdServer};
use gammity_core::analyzer::psi::{ProgramFilter, PsiTracker};
use gammity_ts::descriptor::CaDescriptor;
use gammity_ts::{KnownDescriptor, Pmt, Sdt, SectionAssembler, TsPacket};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "A1B2C3D4E5F6";
const DES_HEX: &str = "0102030405060708091011121314";
const DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Reads about `bytes` of TS from `path` of the server and returns the packets. HTTP/1.0, so
/// the body is not chunked.
async fn read_ts(s: &Server, path: &str, bytes: usize) -> Vec<[u8; 188]> {
    let mut conn = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    conn.write_all(format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut body = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while body.len() < bytes && std::time::Instant::now() < deadline {
        let mut chunk = [0u8; 16384];
        let n = tokio::time::timeout(Duration::from_secs(10), conn.read(&mut chunk))
            .await
            .expect("data in time")
            .unwrap();
        assert!(n > 0, "connection closed");
        body.extend_from_slice(&chunk[..n]);
    }
    let head_end = body
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response head")
        + 4;
    assert!(
        body.starts_with(b"HTTP/1.0 200") || body.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&body[..head_end])
    );
    let body = &body[head_end..];
    // Align on the sync byte.
    let off = (0..188)
        .find(|&o| body[o..].iter().step_by(188).take(20).all(|b| *b == 0x47))
        .expect("aligned TS");
    body[off..].as_chunks::<188>().0.to_vec()
}

fn es_pids(pkts: &[[u8; 188]]) -> (Option<Pmt>, Vec<u16>) {
    let mut t = PsiTracker::new(ProgramFilter::First);
    let mut pmt = None;
    for p in pkts {
        t.push(&TsPacket::new(p));
        if let Some((_, found)) = t.first_pmt() {
            pmt = Some(found.clone());
            break;
        }
    }
    let es = pmt
        .as_ref()
        .map(|p| p.streams.iter().map(|s| s.pid).collect())
        .unwrap_or_default();
    (pmt, es)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn biss_output_feeds_a_biss_input_and_a_plain_output_stays_clear() {
    let port = free_udp_port();
    let text = json!({
        "version": 1,
        "streams": [
            {
                "id": "src",
                "inputs": [{ "type": "file", "id": "f", "path": fixture("mpeg2_mp2_spts.ts"),
                             "loop": true }],
                "outputs": [
                    { "type": "udp", "id": "biss", "address": "127.0.0.1", "port": port,
                      "scramble": { "type": "biss", "key": KEY } },
                    { "type": "http_ts", "id": "clear" }
                ]
            },
            {
                "id": "rx",
                "inputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": port,
                             "descramble": { "type": "biss", "key": KEY } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            }
        ]
    })
    .to_string();
    let s = Server::start("biss-out", &text).await;
    let clear = read_ts(&s, "/play/src", 300_000).await;
    let (_, es) = es_pids(&clear);
    assert!(!es.is_empty());
    assert!(
        clear
            .iter()
            .filter(|p| es.contains(&TsPacket::new(p).pid()))
            .all(|p| p[3] >> 6 == 0),
        "the output without scramble is clear"
    );
    let rx = read_ts(&s, "/play/rx", 300_000).await;
    let es_rx: Vec<&[u8; 188]> = rx
        .iter()
        .filter(|p| es.contains(&TsPacket::new(p).pid()))
        .collect();
    assert!(
        es_rx.len() > 500,
        "elementary streams pass: {}",
        es_rx.len()
    );
    assert!(es_rx.iter().all(|p| p[3] >> 6 == 0), "descrambled to clear");
    // The PES starts of the descrambled stream are real PES headers.
    let starts = es_rx
        .iter()
        .filter(|p| TsPacket::new(p).pusi())
        .filter(|p| {
            let pl = TsPacket::new(p).payload().unwrap_or(&[]);
            pl.starts_with(&[0, 0, 1])
        })
        .count();
    assert!(starts > 10, "PES starts: {starts}");
    let status = s.get("/api/v1/streams/rx/status").await.json();
    assert_eq!(
        status["data"]["inputs"][0]["descramble"]["state"], "descrambling",
        "{status}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simulcrypt_stream_feeds_a_softcam_stream() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(0x7F01_0000))
        .await
        .unwrap();
    let cam = FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "tester".into(),
        password: "cam-pass-for-tests".into(),
        des_key: DES,
        card: CardData {
            caid: 0x7F01,
            au: true,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 1,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(20),
    })
    .await
    .unwrap();
    let port = free_udp_port();
    let text = json!({
        "version": 1,
        "cas": [{
            "id": "cas1", "super_cas_id": "7F010000",
            "ecmg": { "host": "127.0.0.1", "port": ecmg.port(), "channel_id": 1, "cp_s": 1 }
        }],
        "softcam": [{
            "id": "cam1", "type": "newcamd", "host": "127.0.0.1", "port": cam.addr().port(),
            "user": "tester", "password": "cam-pass-for-tests", "des_key": DES_HEX
        }],
        "streams": [
            {
                "id": "head",
                "inputs": [{ "type": "file", "id": "f", "path": fixture("mpeg2_mp2_spts.ts"),
                             "loop": true }],
                "scramble": { "cas": [{ "id": "cas1", "ecm_pid": 7000,
                                        "ecm_private_data": "0001" }] },
                "outputs": [
                    { "type": "udp", "id": "u", "address": "127.0.0.1", "port": port },
                    { "type": "http_ts", "id": "http" }
                ]
            },
            {
                "id": "rx",
                "inputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": port,
                             "descramble": { "type": "cam", "cams": ["cam1"] } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            }
        ]
    })
    .to_string();
    let s = Server::start("simulcrypt", &text).await;

    let head = read_ts(&s, "/play/head", 600_000).await;
    let (pmt, es) = es_pids(&head);
    let pmt = pmt.expect("PMT in the scrambled output");
    let ca: Vec<CaDescriptor> = pmt
        .program_descriptors
        .iter()
        .filter_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::Ca(c))) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(ca.len(), 1, "{pmt:?}");
    assert_eq!((ca[0].ca_system_id, ca[0].ca_pid), (0x7F01, 7000));
    assert_eq!(ca[0].private_data, vec![0x00, 0x01]);
    assert!(head.iter().any(|p| TsPacket::new(p).pid() == 7000), "ECMs");
    let es_head: Vec<&[u8; 188]> = head
        .iter()
        .filter(|p| es.contains(&TsPacket::new(p).pid()) && TsPacket::new(p).has_payload())
        .collect();
    assert!(
        es_head.iter().all(|p| p[3] >> 6 >= 2),
        "every output is scrambled"
    );
    let mut asm = SectionAssembler::new();
    let mut free_ca = None;
    for p in head.iter().filter(|p| TsPacket::new(p).pid() == 0x11) {
        asm.push(&TsPacket::new(p), |sec| {
            if let Ok(sdt) = Sdt::parse(sec) {
                free_ca = sdt.services.first().map(|s| s.free_ca_mode);
            }
        });
    }
    assert_eq!(free_ca, Some(true), "free_CA_mode in the SDT");

    // The receiving stream descrambles it to clear.
    s.wait_until("rx descrambles", async |s| {
        let st = s.get("/api/v1/streams/rx/status").await.json();
        st["data"]["inputs"][0]["descramble"]["state"] == "descrambling"
    })
    .await;
    let rx = read_ts(&s, "/play/rx", 600_000).await;
    let es_rx: Vec<&[u8; 188]> = rx
        .iter()
        .filter(|p| es.contains(&TsPacket::new(p).pid()))
        .collect();
    assert!(
        es_rx.len() > 1000,
        "elementary streams pass: {}",
        es_rx.len()
    );
    assert!(es_rx.iter().all(|p| p[3] >> 6 == 0), "descrambled to clear");
    assert!(ecmg.provisions() >= 2);
    // The CA systems appear in the registry with their ECM PID.
    let st = s.get("/api/v1/streams/rx/status").await.json();
    assert_eq!(st["data"]["inputs"][0]["descramble"]["bad_key"], 0, "{st}");
    let head = s.get("/api/v1/streams/head/status").await.json();
    assert_eq!(head["data"]["scramble"]["state"], "scrambling", "{head}");
    assert_eq!(
        head["data"]["scramble"]["cas"][0]["ecm_pid"], 7000,
        "{head}"
    );
    assert_eq!(head["data"]["scramble"]["cp_s"], 1, "{head}");
}

fn pmt_of(pkts: &[[u8; 188]], program: u16) -> Option<Pmt> {
    let mut t = PsiTracker::new(ProgramFilter::Number(program));
    for p in pkts {
        t.push(&TsPacket::new(p));
        if let Some((_, found)) = t.first_pmt() {
            return Some(found.clone());
        }
    }
    None
}

/// Simulcrypt on a multiplex service: of the two services of a multiplex, 101 is scrambled
/// (ECMs from a `FakeEcmg`) and 102 stays clear. A stream takes service 101 from the UDP output
/// of the multiplex and descrambles it with a softcam. `GET /cas` lists the CA system with the
/// multiplex service as user, the multiplex status shows the `scramble` block, and the metrics
/// carry the Simulcrypt families.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simulcrypt_multiplex_service_feeds_a_softcam_stream() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(0x7F01_0000))
        .await
        .unwrap();
    let cam = FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "tester".into(),
        password: "cam-pass-for-tests".into(),
        des_key: DES,
        card: CardData {
            caid: 0x7F01,
            au: true,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 1,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(20),
    })
    .await
    .unwrap();
    let port = free_udp_port();
    let file = |id: &str| {
        json!({ "id": id, "inputs": [{ "type": "file", "id": "f",
                "path": fixture("mpeg2_mp2_spts.ts"), "loop": true }] })
    };
    let text = json!({
        "version": 1,
        "cas": [{
            "id": "cas1", "super_cas_id": "7F010000",
            "ecmg": { "host": "127.0.0.1", "port": ecmg.port(), "channel_id": 1, "cp_s": 1 }
        }],
        "softcam": [{
            "id": "cam1", "type": "newcamd", "host": "127.0.0.1", "port": cam.addr().port(),
            "user": "tester", "password": "cam-pass-for-tests", "des_key": DES_HEX
        }],
        "streams": [
            file("a"),
            file("b"),
            {
                "id": "rx",
                "inputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": port,
                             "pnr": 101,
                             "descramble": { "type": "cam", "cams": ["cam1"] } }],
                "outputs": [{ "type": "http_ts", "id": "http" }]
            }
        ],
        "multiplexes": [{
            "id": "m", "tsid": 1, "onid": 2, "network_id": 2, "network_name": "Example",
            "bitrate_kbps": 15000,
            "services": [
                { "stream": "a", "service_id": 101,
                  "scramble": { "cas": [{ "id": "cas1", "ecm_private_data": "0001" }] } },
                { "stream": "b", "service_id": 102 }
            ],
            "outputs": [
                { "type": "udp", "id": "u", "address": "127.0.0.1", "port": port },
                { "type": "http_ts", "id": "http" }
            ]
        }]
    })
    .to_string();
    let s = Server::start("simulcrypt-mux", &text).await;

    let mux = read_ts(&s, "/play/m", 1_500_000).await;
    let pmt101 = pmt_of(&mux, 101).expect("PMT of service 101");
    let ca: Vec<CaDescriptor> = pmt101
        .program_descriptors
        .iter()
        .filter_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::Ca(c))) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(ca.len(), 1, "{pmt101:?}");
    assert_eq!(ca[0].ca_system_id, 0x7F01);
    assert!(
        (0x1F00..=0x1FFE).contains(&ca[0].ca_pid),
        "ECM PID from the CA range: {}",
        ca[0].ca_pid
    );
    assert!(
        mux.iter().any(|p| TsPacket::new(p).pid() == ca[0].ca_pid),
        "ECMs"
    );
    let es101: Vec<u16> = pmt101.streams.iter().map(|s| s.pid).collect();
    let scrambled = mux
        .iter()
        .filter(|p| es101.contains(&TsPacket::new(p).pid()) && TsPacket::new(p).has_payload())
        .filter(|p| p[3] >> 6 >= 2)
        .count();
    assert!(scrambled > 100, "service 101 is scrambled: {scrambled}");
    let pmt102 = pmt_of(&mux, 102).expect("PMT of service 102");
    let es102: Vec<u16> = pmt102.streams.iter().map(|s| s.pid).collect();
    assert!(
        mux.iter()
            .filter(|p| es102.contains(&TsPacket::new(p).pid()))
            .all(|p| p[3] >> 6 == 0),
        "service 102 stays clear"
    );

    s.wait_until("rx descrambles the multiplex service", async |s| {
        let st = s.get("/api/v1/streams/rx/status").await.json();
        st["data"]["inputs"][0]["descramble"]["state"] == "descrambling"
    })
    .await;
    let rx = read_ts(&s, "/play/rx", 600_000).await;
    let (_, es) = es_pids(&rx);
    let es_rx: Vec<&[u8; 188]> = rx
        .iter()
        .filter(|p| es.contains(&TsPacket::new(p).pid()))
        .collect();
    assert!(
        es_rx.len() > 1000,
        "elementary streams pass: {}",
        es_rx.len()
    );
    assert!(es_rx.iter().all(|p| p[3] >> 6 == 0), "descrambled to clear");

    let systems = s.get("/api/v1/cas").await.json();
    let sys = &systems["data"][0];
    assert_eq!(sys["id"], "cas1", "{systems}");
    assert_eq!(sys["ecmg"]["state"], "open", "{systems}");
    assert_eq!(sys["users"][0]["publisher"], "m", "{systems}");
    assert_eq!(sys["users"][0]["service_id"], 101, "{systems}");
    let one = s.get("/api/v1/cas/cas1").await.json();
    assert_eq!(one["data"]["caid"], 0x7F01, "{one}");
    assert_eq!(s.get("/api/v1/cas/nope").await.status, 404);
    let st = s.get("/api/v1/multiplexes/m/status").await.json();
    let services = st["data"]["services"].as_array().unwrap();
    let svc = services.iter().find(|x| x["service_id"] == 101).unwrap();
    assert_eq!(svc["scramble"]["state"], "scrambling", "{svc}");
    assert!(svc["scramble"]["cp_number"].as_u64().unwrap() >= 1, "{svc}");
    let clear = services.iter().find(|x| x["service_id"] == 102).unwrap();
    assert!(clear.get("scramble").is_none(), "{clear}");
    let metrics = s.get("/metrics").await.text;
    assert!(
        metrics.contains("gammity_ecmg_up{cas=\"cas1\"} 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("gammity_scramble_cp_switches_total{publisher=\"m\",service=\"101\"}"),
        "{metrics}"
    );
    assert!(metrics.contains("gammity_ecmg_ecm_latency_seconds_count{cas=\"cas1\"}"));
}
