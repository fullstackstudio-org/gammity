//! Simulcrypt on a multiplex service (tasks 8.12/8.13): a [`MuxCore`] with two services runs in
//! real time; service 101 is scrambled ([`MuxServiceScramble`], ECMs from an in-process
//! [`FakeEcmg`]), service 102 stays clear. The output must carry a PMT with a CA descriptor and
//! an ECM PID from 0x1F00 for 101 only, `free_CA_mode` in the SDT for 101 only, the ECMs on air,
//! and scrambled elementary streams of 101 that descramble (with the control words of the test
//! ECMs) back to the clear source byte for byte; 102 must equal its source unscrambled. A
//! second test adds EMMs: one CAT and one EMM PID for the multiplex, within `max_kbps`. With
//! TSDuck on the machine, `tsp -P descrambler` descrambles service 101 of the same kind of
//! output with ECMs from `tsecmg`, while 102 stays clear.
//!
//! Test keys and a test ECM format only.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use gammity_cas::scramble::{
    CaSignal, MuxCaScramble, MuxEmmCas, MuxServiceScramble, ScrambleCasSpec, ScrambleSpec,
    ScrambleStats,
};
use gammity_cas::simulcrypt::{DataType, EcmgClient, EcmgConfig, EmmBlock, EmmgServer, Opaque};
use gammity_cas::testing::{FakeEcmg, FakeEcmgConfig, decode_test_ecm};
use gammity_config::model::ScramblePids;
use gammity_core::mux::clock::ticks_from_duration;
use gammity_core::mux::{
    CaHandle, MuxCaFactory, MuxCore, MuxPidSpec, MuxServiceSpec, MuxSi, MuxSiSpec, MuxSpec,
    ServiceCaFactory,
};
use gammity_csa::{Descrambler, Key, Packet};
use gammity_ts::{
    Pat, PatEntry, Pmt, PmtStream, Sdt, SectionAssembler, SectionPacketizer, TsPacket,
};
use tokio::time::Instant;

const SUPER_CAS: u32 = 0x7F01_0000;
const CAID: u16 = 0x7F01;
const PMT_PID: u16 = 0x100;
const VIDEO: u16 = 0x101;
const AUDIO: u16 = 0x102;
/// Output PIDs: service 101 gets the first block (0x100..), 102 the second (0x110..).
const OUT_101: [u16; 2] = [0x101, 0x102];
const OUT_102: [u16; 2] = [0x111, 0x112];
const ECM_PID: u16 = 0x1F00;
const EMM_PID: u16 = 0x1F10;
const PER_MS: u64 = 2;
const PES_LEN: u64 = 7;
const CP: Duration = Duration::from_secs(1);
const BITRATE: u64 = 12_000_000;

fn pid(p: &Packet) -> u16 {
    TsPacket::new(p).pid()
}

/// A clear SPTS (program 7) for `duration`: PAT and PMT every 100 ms, video and audio PES
/// packets with content that depends on `seed`.
fn synth(duration: Duration, seed: u8) -> Vec<(Duration, Packet)> {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 7,
            pid: PMT_PID,
        }],
    )
    .to_section()
    .unwrap();
    let pmt = Pmt {
        program_number: 7,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x1FFF,
        program_descriptors: Vec::new(),
        streams: vec![
            PmtStream {
                stream_type: 0x02,
                pid: VIDEO,
                descriptors: Vec::new(),
            },
            PmtStream {
                stream_type: 0x03,
                pid: AUDIO,
                descriptors: Vec::new(),
            },
        ],
    }
    .to_section()
    .unwrap();
    let mut out = Vec::new();
    let mut cc = [0u8; 0x2000];
    let mut es = [(VIDEO, 0u64, 0u8), (AUDIO, 0, 0)];
    for ms in 0..duration.as_millis() as u64 {
        let t = Duration::from_millis(ms);
        if ms % 100 == 0 {
            for (pid, s) in [(0u16, &pat), (PMT_PID, &pmt)] {
                let mut bytes = Vec::new();
                let c = &mut cc[usize::from(pid)];
                *c = SectionPacketizer::new(pid)
                    .unwrap()
                    .packetize(s, *c, &mut bytes);
                for p in bytes.as_chunks::<188>().0 {
                    out.push((t, *p));
                }
            }
        }
        for k in 0..PER_MS {
            let (pid, n, c) = &mut es[(k % 2) as usize];
            let start = *n % PES_LEN == 0;
            let mut p = [0u8; 188];
            p[0] = 0x47;
            p[1] = (if start { 0x40 } else { 0 }) | (*pid >> 8) as u8;
            p[2] = *pid as u8;
            p[3] = 0x10 | *c;
            *c = (*c + 1) & 0x0F;
            for (i, b) in p[4..].iter_mut().enumerate() {
                *b = (*n as u8)
                    .wrapping_add(i as u8)
                    .wrapping_mul(13)
                    .wrapping_add(seed);
            }
            if start {
                let sid = if *pid == VIDEO { 0xE0 } else { 0xC0 };
                p[4..13].copy_from_slice(&[0, 0, 1, sid, 0, 0, 0x80, 0, 0]);
            }
            *n += 1;
            out.push((t, p));
        }
    }
    out
}

fn ecmg_config(port: u16, version: u8) -> EcmgConfig {
    EcmgConfig {
        host: "127.0.0.1".into(),
        port,
        channel_id: 1,
        super_cas_id: SUPER_CAS,
        version,
        timeout: Duration::from_secs(2),
        reconnect_delay: Duration::from_millis(200),
        first_stream_id: 0,
    }
}

fn scramble(client: &EcmgClient, stats: &Arc<ScrambleStats>) -> Arc<MuxServiceScramble> {
    Arc::new(MuxServiceScramble::new(
        ScrambleSpec {
            cp: CP,
            pids: ScramblePids::Av,
            cas: vec![ScrambleCasSpec {
                id: "cas1".into(),
                ecmg: client.clone(),
                signal: CaSignal {
                    caid: CAID,
                    ecm_pid: ECM_PID,
                    ecm_private: vec![0x00, 0x01],
                    emm: None,
                },
                access_criteria: Some(vec![0x01, 0x02]),
                fail_open: false,
                emm: None,
            }],
        },
        Arc::clone(stats),
    ))
}

fn mux_spec(svc: Arc<MuxServiceScramble>, ca: Option<Arc<MuxCaScramble>>) -> MuxSpec {
    let mut s101 = MuxServiceSpec::new(101, "a");
    s101.scramble = Some(CaHandle::new(1, svc as Arc<dyn ServiceCaFactory>));
    let s102 = MuxServiceSpec::new(102, "b");
    MuxSpec {
        id: "mux".into(),
        tsid: 1,
        onid: 1,
        bitrate_bps: BITRATE,
        delay: Duration::from_millis(150),
        pids: MuxPidSpec::default(),
        services: vec![s101, s102],
        si: MuxSiSpec {
            network_id: 1,
            ..MuxSiSpec::default()
        },
        ca: ca.map(|f| CaHandle::new(2, f as Arc<dyn MuxCaFactory>)),
    }
}

/// Runs `core` in real time over both sources; `at` runs once per tick with the elapsed time.
async fn run(
    core: &mut MuxCore,
    a: &[(Duration, Packet)],
    b: &[(Duration, Packet)],
    mut at: impl FnMut(Duration),
) -> Vec<Packet> {
    let start = Instant::now();
    let end = a.last().unwrap().0.max(b.last().unwrap().0);
    let (mut ia, mut ib) = (0, 0);
    let mut out = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    loop {
        tick.tick().await;
        let el = start.elapsed();
        at(el);
        let t = ticks_from_duration(el);
        for (src, i, id) in [(a, &mut ia, 101u16), (b, &mut ib, 102)] {
            let mut chunk = Vec::new();
            while *i < src.len() && src[*i].0 <= el {
                chunk.extend_from_slice(&src[*i].1);
                *i += 1;
            }
            if !chunk.is_empty() {
                core.push(id, &chunk, t);
            }
        }
        core.poll(t, &mut out);
        if el > end + Duration::from_millis(400) {
            break;
        }
    }
    out.as_chunks::<188>().0.to_vec()
}

fn sections(out: &[Packet], want: u16, mut f: impl FnMut(&[u8])) {
    let mut asm = SectionAssembler::new();
    for p in out.iter().filter(|p| pid(p) == want) {
        asm.push(&TsPacket::new(p), |s| f(s));
    }
}

/// The PMTs of the output by program number.
fn pmts(out: &[Packet]) -> Vec<Pmt> {
    let mut pat = None;
    sections(out, 0, |s| {
        if let Ok(p) = Pat::parse(s) {
            pat = Some(p);
        }
    });
    let pat = pat.expect("a PAT");
    let mut found: Vec<Pmt> = Vec::new();
    for e in pat.entries.iter().filter(|e| e.program_number != 0) {
        sections(out, e.pid, |s| {
            if let Ok(p) = Pmt::parse(s)
                && !found.iter().any(|f| f.program_number == p.program_number)
            {
                found.push(p);
            }
        });
    }
    found.sort_by_key(|p| p.program_number);
    found
}

/// `(CA_system_ID, CA_PID, private data)` of every CA descriptor of `pmt`.
fn ca_descriptors(pmt: &Pmt) -> Vec<(u16, u16, Vec<u8>)> {
    pmt.program_descriptors
        .iter()
        .chain(pmt.streams.iter().flat_map(|s| s.descriptors.iter()))
        .filter(|d| d.tag == 0x09 && d.data.len() >= 4)
        .map(|d| {
            (
                u16::from_be_bytes([d.data[0], d.data[1]]),
                u16::from_be_bytes([d.data[2], d.data[3]]) & 0x1FFF,
                d.data[4..].to_vec(),
            )
        })
        .collect()
}

fn es_payloads(pkts: &[(Duration, Packet)], want: u16) -> Vec<Vec<u8>> {
    pkts.iter()
        .filter(|(_, p)| pid(p) == want)
        .map(|(_, p)| p[4..].to_vec())
        .collect()
}

/// Descrambles `out` with the control words of the test ECMs on [`ECM_PID`] as they come, and
/// returns the payloads of `es` from the first clear packet on, plus how many packets of `es`
/// were scrambled in the output.
fn descramble_es(out: &[Packet], es: u16) -> (Vec<Vec<u8>>, usize) {
    let mut d = Descrambler::new();
    let mut asm = SectionAssembler::new();
    let mut got = Vec::new();
    let mut scrambled = 0;
    let mut keyed = false;
    for p in out {
        if pid(p) == ECM_PID {
            asm.push(&TsPacket::new(p), |s| {
                if let Some(cw) = decode_test_ecm(s) {
                    d.set_even(Some(Key::new(cw[..8].try_into().unwrap())));
                    d.set_odd(Some(Key::new(cw[8..].try_into().unwrap())));
                    keyed = true;
                }
            });
        } else if pid(p) == es {
            let mut q = *p;
            if q[3] >> 6 != 0 {
                scrambled += 1;
                if !keyed {
                    continue;
                }
                d.descramble_packets(std::slice::from_mut(&mut q));
            }
            got.push(q[4..].to_vec());
        }
    }
    (got, scrambled)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scrambled_service_descrambles_and_the_clear_one_stays_clear() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let client = EcmgClient::start(ecmg_config(ecmg.port(), 3));
    let stats = Arc::new(ScrambleStats::default());
    let mut core = MuxCore::new(mux_spec(scramble(&client, &stats), None), 0)
        .with_si(Box::new(MuxSi::new("mux")));
    let a = synth(Duration::from_secs(6), 0);
    let b = synth(Duration::from_secs(6), 99);
    let out = run(&mut core, &a, &b, |_| {}).await;

    assert!(stats.cp.get() >= 3, "crypto periods: {}", stats.cp.get());
    assert_eq!(stats.no_ecm.get(), 0, "ECMs on air");
    assert!(
        stats.scrambled.get() > 1000,
        "scrambled: {}",
        stats.scrambled.get()
    );
    assert!(
        core.stats()
            .ca_packets
            .load(std::sync::atomic::Ordering::Relaxed)
            > 10
    );

    // PMT of 101 carries our CA descriptor; 102 none.
    let pmts = pmts(&out);
    assert_eq!(pmts.len(), 2, "{pmts:?}");
    let ca = ca_descriptors(&pmts[0]);
    assert_eq!(ca, vec![(CAID, ECM_PID, vec![0x00, 0x01])]);
    assert!(ca_descriptors(&pmts[1]).is_empty(), "102 is clear");

    // free_CA_mode for 101 only.
    let mut sdt = None;
    sections(&out, 0x11, |s| {
        if let Ok(x) = Sdt::parse(s) {
            sdt = Some(x);
        }
    });
    let sdt = sdt.expect("an SDT");
    let free = |id: u16| {
        sdt.services
            .iter()
            .find(|s| s.service_id == id)
            .map(|s| s.free_ca_mode)
    };
    assert_eq!((free(101), free(102)), (Some(true), Some(false)));

    for (i, es) in OUT_101.iter().enumerate() {
        let want = es_payloads(&a, [VIDEO, AUDIO][i]);
        let (got, scrambled) = descramble_es(&out, *es);
        assert!(scrambled > 500, "PID {es:#x}: only {scrambled} scrambled");
        // The ECMG answers within the first crypto period; everything after is descrambled.
        let lost = want.len() - got.len();
        assert!(lost < 1000, "PID {es:#x}: {lost} lost before the first ECM");
        assert!(got.len() > 2000, "PID {es:#x}: {} packets", got.len());
        // The mux may still hold the tail in its queue; compare what came out.
        assert!(
            want[lost..lost + got.len()] == got[..],
            "PID {es:#x}: descrambled payload differs from the clear source"
        );
    }
    for (i, es) in OUT_102.iter().enumerate() {
        let want = es_payloads(&b, [VIDEO, AUDIO][i]);
        let got: Vec<&Packet> = out.iter().filter(|p| pid(p) == *es).collect();
        assert!(
            got.iter().all(|p| p[3] >> 6 == 0),
            "PID {es:#x} stays clear"
        );
        let got: Vec<Vec<u8>> = got.iter().map(|p| p[4..].to_vec()).collect();
        assert!(got.len() > 2000);
        assert!(
            want[..got.len()] == got[..],
            "PID {es:#x}: clear service changed"
        );
    }
    // No ECM PID leaks into the clear service and there is no CAT without EMMs.
    assert!(!out.iter().any(|p| pid(p) == 1), "no CAT without EMMs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_an_ecmg_the_service_is_scrambled_with_an_unknown_key() {
    // Nothing listens on this port: fail-closed.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = EcmgClient::start(ecmg_config(port, 3));
    let stats = Arc::new(ScrambleStats::default());
    let mut core = MuxCore::new(mux_spec(scramble(&client, &stats), None), 0)
        .with_si(Box::new(MuxSi::new("mux")));
    let a = synth(Duration::from_secs(2), 0);
    let b = synth(Duration::from_secs(2), 99);
    let out = run(&mut core, &a, &b, |_| {}).await;
    assert_eq!(stats.no_ecm.get(), 1);
    assert_eq!(stats.clear.get(), 0, "fail-closed");
    let es: Vec<&Packet> = out.iter().filter(|p| pid(p) == OUT_101[0]).collect();
    assert!(es.len() > 1000);
    assert!(es.iter().all(|p| p[3] >> 6 != 0), "every packet scrambled");
    assert!(
        !out.iter().any(|p| pid(p) == ECM_PID),
        "no ECM without an ECMG"
    );
    assert!(
        out.iter()
            .filter(|p| pid(p) == OUT_102[0])
            .all(|p| p[3] >> 6 == 0)
    );
    client.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emms_go_once_per_multiplex_within_their_cap() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let client = EcmgClient::start(ecmg_config(ecmg.port(), 3));
    let stats = Arc::new(ScrambleStats::default());
    let emm_stats = Arc::new(ScrambleStats::default());
    let tx = EmmgServer::channel();
    let ca = Arc::new(MuxCaScramble::new(
        vec![MuxEmmCas {
            id: "cas1".into(),
            signal: CaSignal {
                caid: CAID,
                ecm_pid: 0,
                ecm_private: Vec::new(),
                emm: Some((EMM_PID, vec![0xAB])),
            },
            tx: tx.clone(),
            max_kbps: 64,
        }],
        Arc::clone(&emm_stats),
    ));
    let mut core = MuxCore::new(mux_spec(scramble(&client, &stats), Some(ca)), 0)
        .with_si(Box::new(MuxSi::new("mux")));
    let a = synth(Duration::from_secs(3), 0);
    let b = synth(Duration::from_secs(3), 99);
    // A flood of EMM sections (far above 64 kbit/s): the cap holds.
    let mut section = vec![0x82, 0x70, 100];
    section.extend(std::iter::repeat_n(0x5A, 100));
    let mut sent = Duration::ZERO;
    let out = run(&mut core, &a, &b, |el| {
        while sent < el {
            let _ = tx.send(Arc::new(EmmBlock {
                ts_packets: false,
                data_type: DataType::Emm,
                data: Opaque(section.clone()),
            }));
            sent += Duration::from_millis(5);
        }
    })
    .await;
    let emm = out.iter().filter(|p| pid(p) == EMM_PID).count() as u64;
    // 64 kbit/s for about 3.4 s is about 145 packets.
    assert!((80..=190).contains(&emm), "EMM packets: {emm}");
    assert_eq!(emm_stats.emm_packets.get(), emm);
    let mut cat = None;
    sections(&out, 1, |s| {
        if let Ok(c) = gammity_ts::Cat::parse(s) {
            cat = Some(c);
        }
    });
    let cat = cat.expect("a CAT");
    let d = cat.ca_descriptors();
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].ca_system_id, d[0].ca_pid), (CAID, EMM_PID));
    assert_eq!(d[0].private_data, vec![0xAB]);
}

fn tsduck_available() -> bool {
    if std::process::Command::new("tsp")
        .arg("--version")
        .output()
        .is_ok()
    {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == "tsp"),
        "required tool tsp (TSDuck) is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: TSDuck (tsp, tsecmg) is not available on this machine");
    false
}

struct Kill(std::process::Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Interop with TSDuck: service 101 of our MPTS gets its ECMs from `tsecmg`, and
/// `tsp -P descrambler 101` descrambles it back to the clear source; service 102 stays clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tsduck_descrambles_a_scrambled_service_of_the_multiplex() {
    if !tsduck_available() {
        return;
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let _ecmg = Kill(
        std::process::Command::new("tsecmg")
            .args(["--port", &format!("127.0.0.1:{port}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let client = EcmgClient::start(ecmg_config(port, 2));
    let stats = Arc::new(ScrambleStats::default());
    let mut core = MuxCore::new(mux_spec(scramble(&client, &stats), None), 0)
        .with_si(Box::new(MuxSi::new("mux")));
    let a = synth(Duration::from_secs(8), 0);
    let b = synth(Duration::from_secs(8), 99);
    let out = run(&mut core, &a, &b, |_| {}).await;
    assert!(stats.cp.get() >= 5, "crypto periods: {}", stats.cp.get());
    assert_eq!(stats.no_ecm.get(), 0, "tsecmg ECMs on air");

    let dir = std::env::temp_dir().join(format!("gammity-tsduck-mux-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("mux.ts");
    let output = dir.join("clear.ts");
    std::fs::write(&input, out.as_flattened()).unwrap();
    let status = std::process::Command::new("tsp")
        .args(["-I", "file"])
        .arg(&input)
        .args(["-P", "descrambler", "101", "--synchronous"])
        .args(["-O", "file"])
        .arg(&output)
        .status()
        .unwrap();
    assert!(status.success(), "tsp: {status}");
    let back = std::fs::read(&output).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let back: Vec<Packet> = back.as_chunks::<188>().0.to_vec();
    for (i, es) in OUT_101.iter().enumerate() {
        let want = es_payloads(&a, [VIDEO, AUDIO][i]);
        let got: Vec<&Packet> = back.iter().filter(|p| pid(p) == *es).collect();
        let first_clear = got
            .iter()
            .position(|p| p[3] >> 6 == 0)
            .expect("TSDuck descrambled something");
        assert!(
            got[first_clear..].iter().all(|p| p[3] >> 6 == 0),
            "PID {es:#x}: TSDuck left packets scrambled after the first key"
        );
        let clear: Vec<Vec<u8>> = got[first_clear..].iter().map(|p| p[4..].to_vec()).collect();
        let lost = want.len() - clear.len().min(want.len());
        assert!(
            lost <= 3000,
            "PID {es:#x}: {lost} lost before the first key"
        );
        // The source tail that is still in the mux queue never came out.
        let n = clear.len().min(want.len() - lost);
        assert!(
            want[lost..lost + n] == clear[..n],
            "PID {es:#x}: TSDuck's descrambling differs from the clear source"
        );
    }
    for (i, es) in OUT_102.iter().enumerate() {
        let want = es_payloads(&b, [VIDEO, AUDIO][i]);
        let got: Vec<Vec<u8>> = back
            .iter()
            .filter(|p| pid(p) == *es)
            .map(|p| {
                assert_eq!(p[3] >> 6, 0, "PID {es:#x} stays clear");
                p[4..].to_vec()
            })
            .collect();
        assert!(got.len() > 2000);
        assert!(
            want[..got.len()] == got[..],
            "PID {es:#x}: clear service changed"
        );
    }
}
