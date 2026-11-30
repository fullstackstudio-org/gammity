//! Simulcrypt scrambling as a closed loop (task 8.12, CAS-AD-11).
//!
//! A clear synthetic program runs in real time through the pipeline of a "head-end" stream
//! with Simulcrypt (`select -> filter_remap -> scramble -> psi_carousel -> cc_fix`, the
//! [`ScrambleStage`] getting its ECMs from an in-process [`FakeEcmg`]); its output feeds the
//! pipeline of a "receiver" stream that descrambles with a softcam (the [`CamService`] asks an
//! in-process [`FakeNewcamdServer`], which reads the control words back out of the test ECMs).
//! The receiver's elementary streams must equal the clear source byte for byte after the
//! first key, across every crypto period. The other tests check fail-closed and fail-open
//! starts, an ECMG outage, the crypto period timing and two CA systems at once.
//!
//! The crypto period is 1 s and the loop runs 15 s by default (`GAMMITY_LOOP_SECS` changes
//! that; the plan's long run is `GAMMITY_LOOP_SECS=600`). Test keys and a test ECM format
//! only.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use gammity_cas::newcamd::{CamState, CardData, CardProvider};
use gammity_cas::scramble::{
    CaSignal, ScrambleCasSpec, ScrambleFactory, ScrambleSpec, ScrambleStats,
};
use gammity_cas::simulcrypt::{EcmgClient, EcmgConfig};
use gammity_cas::testing::{FakeEcmg, FakeEcmgConfig, FakeNewcamdConfig, FakeNewcamdServer};
use gammity_cas::{
    CamInputSpec, CamOptions, CamService, DescrambleFactory, DescrambleMode, DescrambleStats,
    InputDescramble,
};
use gammity_config::Secret;
use gammity_config::model::{OnMissingKey, ScramblePids, Softcam, SoftcamType};
use gammity_core::stream::stages::{CaSelect, ProcessingSpec, ProcessorFactory, StageSlot};
use gammity_core::{HealthSignal, Pipeline, PipelineFactory, StageCtx, TsBatch, TsChunk};
use gammity_csa::Packet;
use gammity_ts::descriptor::CaDescriptor;
use gammity_ts::{
    KnownDescriptor, Pat, PatEntry, Pmt, PmtStream, SectionAssembler, SectionPacketizer, TsPacket,
};
use tokio::time::Instant;

const SUPER_CAS: u32 = 0x7F01_0000;
const CAID: u16 = 0x7F01;
const SUPER_CAS_2: u32 = 0x7F02_0000;
const PROGRAM: u16 = 7;
const PMT_PID: u16 = 0x100;
const VIDEO: u16 = 0x101;
const AUDIO: u16 = 0x102;
const ECM_PID: u16 = 0x1F00;
const ECM_PID_2: u16 = 0x1F01;
const DES_HEX: &str = "0102030405060708091011121314";
const DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];
/// Packets per millisecond (about 3 Mbit/s).
const PER_MS: u64 = 2;
const PES_LEN: u64 = 7;
const CP: Duration = Duration::from_secs(1);

fn loop_secs() -> u64 {
    std::env::var("GAMMITY_LOOP_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(15)
}

/// The clear program for `duration`: PAT and PMT every 100 ms, video and audio PES packets.
fn synth(duration: Duration) -> (Vec<Packet>, Vec<Duration>) {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: PROGRAM,
            pid: PMT_PID,
        }],
    )
    .to_section()
    .unwrap();
    let pmt = Pmt {
        program_number: PROGRAM,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO,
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
    let mut times = Vec::new();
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
                    out.push(*p);
                    times.push(t);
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
                *b = (*n as u8).wrapping_add(i as u8).wrapping_mul(13);
            }
            if start {
                let sid = if *pid == VIDEO { 0xE0 } else { 0xC0 };
                p[4..13].copy_from_slice(&[0, 0, 1, sid, 0, 0, 0x80, 0, 0]);
            }
            *n += 1;
            out.push(p);
            times.push(t);
        }
    }
    (out, times)
}

#[derive(Default)]
struct Run {
    out: Vec<Packet>,
    at: Vec<Duration>,
}

struct Driver {
    pipeline: Pipeline,
    batch: TsBatch,
    ctx: StageCtx,
    base: Instant,
    run: Run,
}

impl Driver {
    fn new(f: &ProcessorFactory, base: Instant) -> Self {
        Self {
            pipeline: f.build(),
            batch: TsBatch::new(),
            ctx: StageCtx::new(base, 0),
            base,
            run: Run::default(),
        }
    }

    /// Feeds packets of time `t`; returns what came out.
    fn feed(&mut self, pkts: &[Packet], t: Duration) -> Vec<Packet> {
        self.ctx.now = self.base + t;
        for p in pkts {
            let c = TsChunk::new(Bytes::copy_from_slice(p), std::time::Instant::now()).unwrap();
            self.pipeline
                .selector
                .select(&c, &mut self.batch, &mut self.ctx);
        }
        for stage in &mut self.pipeline.stages {
            stage.process(&mut self.batch, &mut self.ctx);
        }
        self.batch.commit();
        let mut out = Vec::new();
        while let Some(b) = self.batch.take_chunk(7) {
            out.extend_from_slice(b.as_chunks::<188>().0);
        }
        for p in &out {
            self.run.out.push(*p);
            self.run.at.push(t);
        }
        out
    }
}

fn ecmg_config(port: u16, super_cas_id: u32) -> EcmgConfig {
    EcmgConfig {
        host: "127.0.0.1".into(),
        port,
        channel_id: 1,
        super_cas_id,
        version: 3,
        timeout: Duration::from_secs(2),
        reconnect_delay: Duration::from_millis(200),
        first_stream_id: 0,
    }
}

fn cas_spec(client: &EcmgClient, caid: u16, ecm_pid: u16, fail_open: bool) -> ScrambleCasSpec {
    ScrambleCasSpec {
        id: format!("cas{caid:04x}"),
        ecmg: client.clone(),
        signal: CaSignal {
            caid,
            ecm_pid,
            ecm_private: vec![0x00, 0x01],
            emm: None,
        },
        access_criteria: Some(vec![0x01, 0x02]),
        fail_open,
        emm: None,
    }
}

/// The head-end pipeline: Simulcrypt scrambling with `cas`.
fn head_end(cas: Vec<ScrambleCasSpec>, stats: Arc<ScrambleStats>) -> ProcessorFactory {
    let factory = Arc::new(ScrambleFactory::new(
        ScrambleSpec {
            cp: CP,
            pids: ScramblePids::Av,
            cas,
        },
        stats,
    ));
    ProcessorFactory::new(ProcessingSpec::default())
        .with_pmt_hook(factory.pmt_hook())
        .with_stage(StageSlot::AfterFilter, factory)
}

fn softcam(port: u16) -> Softcam {
    Softcam {
        id: "cam1".into(),
        name: None,
        enabled: true,
        kind: SoftcamType::Newcamd,
        host: "127.0.0.1".into(),
        port,
        user: "tester".into(),
        password: Secret::new("test-pass"),
        des_key: Some(Secret::new(DES_HEX)),
        caid: None,
        timeout_s: 2,
        ecm_timeout_ms: 800,
        reconnect_delay_s: 0,
        split_cam: false,
        emm: false,
        shift_ms: 0,
        skip_ecm: 0,
        max_ecm_per_s: 10,
    }
}

async fn newcamd() -> FakeNewcamdServer {
    FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "tester".into(),
        password: "test-pass".into(),
        des_key: DES,
        card: CardData {
            caid: CAID,
            au: true,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 1,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(30),
    })
    .await
    .unwrap()
}

/// The receiver pipeline: softcam descrambling of CAID [`CAID`].
fn receiver(svc: &CamService) -> (ProcessorFactory, Arc<DescrambleStats>) {
    let provider = svc.provider(CamInputSpec {
        stream: "rx".into(),
        input: "in".into(),
        cams: vec!["cam1".into()],
        skip_ecm: 0,
        emm: false,
    });
    let stats = Arc::new(DescrambleStats::new());
    let input = InputDescramble {
        mode: DescrambleMode::Cam,
        provider,
        on_missing_key: OnMissingKey::Drop,
        shift: Duration::ZERO,
        supported: true,
        stats: Arc::clone(&stats),
        signal: HealthSignal::new(),
    };
    let spec = ProcessingSpec {
        ca_select: vec![Some(CaSelect {
            caids: vec![CAID],
            ecm_pid: None,
            emm: false,
        })],
        ..ProcessingSpec::default()
    };
    (
        ProcessorFactory::new(spec).with_stage(
            StageSlot::AfterSelect,
            Arc::new(DescrambleFactory::new(vec![Some(input)])),
        ),
        stats,
    )
}

async fn wait_connected(svc: &CamService) {
    for _ in 0..300 {
        if svc
            .softcams()
            .iter()
            .any(|s| s.state == Some(CamState::Connected))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("softcam did not connect");
}

/// Plays `pkts` in real time through `head` and (when given) `rx` chained; `at` runs at
/// every step with the elapsed time.
async fn play(
    head: &mut Driver,
    mut rx: Option<&mut Driver>,
    pkts: &[Packet],
    times: &[Duration],
    mut at: impl FnMut(Duration),
) {
    let base = Instant::now();
    let mut i = 0;
    let end = *times.last().unwrap();
    loop {
        let now = base.elapsed();
        at(now);
        let from = i;
        while i < pkts.len() && times[i] <= now {
            i += 1;
        }
        let t = now.min(end);
        let out = head.feed(&pkts[from..i], t);
        if let Some(r) = rx.as_deref_mut() {
            r.feed(&out, t);
        }
        if i >= pkts.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn pid(p: &Packet) -> u16 {
    TsPacket::new(p).pid()
}

fn es_of(pkts: &[Packet], want: u16) -> Vec<Packet> {
    pkts.iter()
        .filter(|p| pid(p) == want)
        .map(|p| {
            let mut q = *p;
            q[3] &= 0xF0;
            q
        })
        .collect()
}

/// The CA descriptors of the output PMT.
fn ca_descriptors(out: &[Packet]) -> Vec<CaDescriptor> {
    let mut asm = SectionAssembler::new();
    let mut found = Vec::new();
    for p in out.iter().filter(|p| pid(p) == PMT_PID) {
        asm.push(&TsPacket::new(p), |s| {
            if found.is_empty()
                && let Ok(pmt) = Pmt::parse(s)
            {
                found = pmt
                    .program_descriptors
                    .iter()
                    .filter_map(|d| match d.known() {
                        Ok(Some(KnownDescriptor::Ca(c))) => Some(c),
                        _ => None,
                    })
                    .collect();
            }
        });
    }
    found
}

/// Parity switches per ES PID in the scrambled output.
fn parity_switches(out: &[Packet], es: u16) -> Vec<usize> {
    let mut at = Vec::new();
    let mut last = None;
    for (i, p) in out.iter().filter(|p| pid(p) == es).enumerate() {
        let tsc = p[3] >> 6;
        if last.is_some_and(|l| l != tsc) {
            at.push(i);
        }
        last = Some(tsc);
    }
    at
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulcrypt_to_softcam_gives_the_clear_program_back() {
    let secs = loop_secs();
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let client = EcmgClient::start(ecmg_config(ecmg.port(), SUPER_CAS));
    let cam = newcamd().await;
    let svc = CamService::start(&[softcam(cam.addr().port())], CamOptions::default());
    wait_connected(&svc).await;

    let (pkts, times) = synth(Duration::from_secs(secs));
    let stats = Arc::new(ScrambleStats::default());
    let base = Instant::now();
    let mut head = Driver::new(
        &head_end(
            vec![cas_spec(&client, CAID, ECM_PID, false)],
            Arc::clone(&stats),
        ),
        base,
    );
    let (rx_factory, rx_stats) = receiver(&svc);
    let mut rx = Driver::new(&rx_factory, base);
    play(&mut head, Some(&mut rx), &pkts, &times, |_| {}).await;

    // The head-end output is scrambled on the elementary streams, with the CA descriptor.
    let out = &head.run.out;
    let cas = ca_descriptors(out);
    assert_eq!(cas.len(), 1, "one CA descriptor");
    assert_eq!((cas[0].ca_system_id, cas[0].ca_pid), (CAID, ECM_PID));
    assert_eq!(cas[0].private_data, vec![0x00, 0x01]);
    assert!(out.iter().any(|p| pid(p) == ECM_PID), "ECMs on air");
    for es in [VIDEO, AUDIO] {
        let all: Vec<&Packet> = out.iter().filter(|p| pid(p) == es).collect();
        assert!(
            all.iter().all(|p| p[3] >> 6 >= 2),
            "every ES packet scrambled"
        );
    }
    let switches = parity_switches(out, VIDEO).len() as u64;
    assert!(
        switches + 2 >= secs,
        "about one parity switch per second: {switches}"
    );
    let st_cp = stats.cp.get();
    assert!(st_cp + 2 >= secs, "crypto periods: {st_cp}");
    assert_eq!(stats.extended.get(), 0, "no period extended");
    assert_eq!(stats.no_ecm.get(), 0);

    // The receiver gets the clear program back byte for byte after the first key.
    let rx_out = &rx.run.out;
    for es in [VIDEO, AUDIO] {
        let want = es_of(&pkts, es);
        let have = es_of(rx_out, es);
        assert!(
            have.iter().all(|p| p[3] >> 6 == 0),
            "nothing left scrambled"
        );
        let lost = want.len() - have.len();
        assert!(
            lost <= 2000,
            "PID {es:#x}: {lost} packets lost (the start before the first key only)"
        );
        assert!(
            want[lost..] == have[..],
            "PID {es:#x} differs from the clear source after the first key"
        );
    }
    let d = rx_stats.snapshot();
    assert_eq!(d.bad_key, 0, "{d:?}");
    assert!(d.cw_changes + 3 >= secs, "{d:?}");
    assert!(
        ecmg.provisions() >= secs,
        "one CW_provision per period at least"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_an_ecmg_the_output_stays_scrambled_or_goes_clear_with_fail_open() {
    // Nothing listens on this port.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = EcmgClient::start(ecmg_config(port, SUPER_CAS));
    let (pkts, times) = synth(Duration::from_secs(3));
    for fail_open in [false, true] {
        let stats = Arc::new(ScrambleStats::default());
        let mut head = Driver::new(
            &head_end(
                vec![cas_spec(&client, CAID, ECM_PID, fail_open)],
                Arc::clone(&stats),
            ),
            Instant::now(),
        );
        play(&mut head, None, &pkts, &times, |_| {}).await;
        let out = &head.run.out;
        let es: Vec<&Packet> = out.iter().filter(|p| pid(p) == VIDEO).collect();
        assert!(!es.is_empty());
        if fail_open {
            assert!(
                es.iter().all(|p| p[3] >> 6 == 0),
                "fail: open sends in clear"
            );
            assert_eq!(stats.clear.get(), 1);
        } else {
            assert!(
                es.iter().all(|p| p[3] >> 6 == 0b10),
                "fail-closed: scrambled, even"
            );
            assert_eq!(stats.clear.get(), 0);
        }
        assert!(
            !out.iter().any(|p| pid(p) == ECM_PID),
            "no ECM without an ECMG"
        );
        assert_eq!(stats.no_ecm.get(), 1);
        assert_eq!(stats.cp.get(), 0, "the first period is extended");
        // The CA descriptor is there either way: receivers know the service is scrambled.
        assert_eq!(ca_descriptors(out).len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ecmg_outage_extends_the_period_and_the_receiver_keeps_descrambling() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let client = EcmgClient::start(ecmg_config(ecmg.port(), SUPER_CAS));
    let cam = newcamd().await;
    let svc = CamService::start(&[softcam(cam.addr().port())], CamOptions::default());
    wait_connected(&svc).await;
    let (pkts, times) = synth(Duration::from_secs(10));
    let stats = Arc::new(ScrambleStats::default());
    let base = Instant::now();
    let mut head = Driver::new(
        &head_end(
            vec![cas_spec(&client, CAID, ECM_PID, false)],
            Arc::clone(&stats),
        ),
        base,
    );
    let (rx_factory, rx_stats) = receiver(&svc);
    let mut rx = Driver::new(&rx_factory, base);
    let mut cp_at_outage = None;
    let mut cp_before_back = None;
    let s = Arc::clone(&stats);
    play(&mut head, Some(&mut rx), &pkts, &times, |t| {
        if t >= Duration::from_secs(3) && cp_at_outage.is_none() {
            cp_at_outage = Some(s.cp.get());
            ecmg.set_down(true);
        }
        if t >= Duration::from_secs(7) && cp_before_back.is_none() {
            cp_before_back = Some(s.cp.get());
            ecmg.set_down(false);
        }
    })
    .await;
    let (down, back) = (cp_at_outage.unwrap(), cp_before_back.unwrap());
    // The ECMs of the current and the next period are asked one period ahead, so up to three
    // more periods can start on ECMs that were already on air or in hand when it went down.
    assert!(
        back <= down + 3,
        "at most the periods whose ECM was in hand: {down} -> {back}"
    );
    assert!(stats.extended.get() >= 1, "the period was extended");
    assert!(stats.cp.get() > back, "rotation resumes after the outage");
    // Nothing of the receiver's output is lost or wrong after the first key.
    for es in [VIDEO, AUDIO] {
        let want = es_of(&pkts, es);
        let have = es_of(&rx.run.out, es);
        let lost = want.len() - have.len();
        assert!(lost <= 2000, "PID {es:#x}: {lost} lost");
        assert!(want[lost..] == have[..], "PID {es:#x} differs");
    }
    assert_eq!(rx_stats.snapshot().bad_key, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_ca_systems_get_two_ecm_pids_and_two_descriptors() {
    let e1 = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let e2 = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS_2))
        .await
        .unwrap();
    let c1 = EcmgClient::start(ecmg_config(e1.port(), SUPER_CAS));
    let c2 = EcmgClient::start(ecmg_config(e2.port(), SUPER_CAS_2));
    let (pkts, times) = synth(Duration::from_secs(4));
    let stats = Arc::new(ScrambleStats::default());
    let mut head = Driver::new(
        &head_end(
            vec![
                cas_spec(&c1, CAID, ECM_PID, false),
                cas_spec(&c2, 0x7F02, ECM_PID_2, false),
            ],
            Arc::clone(&stats),
        ),
        Instant::now(),
    );
    play(&mut head, None, &pkts, &times, |_| {}).await;
    let out = &head.run.out;
    let cas = ca_descriptors(out);
    assert_eq!(
        cas.iter()
            .map(|c| (c.ca_system_id, c.ca_pid))
            .collect::<Vec<_>>(),
        vec![(CAID, ECM_PID), (0x7F02, ECM_PID_2)]
    );
    // Both ECM PIDs carry ECMs with the same control words.
    let mut ecms = [Vec::new(), Vec::new()];
    for (k, epid) in [ECM_PID, ECM_PID_2].into_iter().enumerate() {
        let mut asm = SectionAssembler::new();
        for p in out.iter().filter(|p| pid(p) == epid) {
            asm.push(&TsPacket::new(p), |s| {
                if let Some(cw) = gammity_cas::testing::decode_test_ecm(s)
                    && ecms[k].last() != Some(&cw)
                {
                    ecms[k].push(cw);
                }
            });
        }
    }
    assert!(ecms[0].len() >= 3, "{}", ecms[0].len());
    let n = ecms[0].len().min(ecms[1].len());
    assert!(n >= 3);
    assert_eq!(
        ecms[0][..n],
        ecms[1][..n],
        "same control words for both CA systems"
    );
    assert!(stats.cp.get() >= 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emms_from_the_emmg_go_out_capped_with_a_cat() {
    use gammity_cas::simulcrypt::{EmmgConfig, EmmgServer};
    use gammity_cas::testing::FakeEmmgClient;
    const EMM_PID: u16 = 0x1F10;
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let client = EcmgClient::start(ecmg_config(ecmg.port(), SUPER_CAS));
    let tx = EmmgServer::channel();
    let server = EmmgServer::start(
        EmmgConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            udp: false,
            allow: Vec::new(),
            max_kbps: 64,
        },
        tx.clone(),
    )
    .await
    .unwrap();
    let mut spec = cas_spec(&client, CAID, ECM_PID, false);
    spec.signal.emm = Some((EMM_PID, vec![0xAB]));
    spec.emm = Some((tx, 64));
    let stats = Arc::new(ScrambleStats::default());
    let mut head = Driver::new(&head_end(vec![spec], Arc::clone(&stats)), Instant::now());
    let (mut emmg, granted) =
        FakeEmmgClient::connect(server.local_addr(), 3, 0x7F01_0000, false, 64)
            .await
            .unwrap();
    assert_eq!(granted, Some(64));
    // The stage subscribes when it is built; the EMMs come after that. Far more than
    // 64 kbit/s can carry in the run: 400 sections of 150 bytes.
    let emms: Vec<Vec<u8>> = (0..400u16)
        .map(|i| {
            let mut s = vec![0x82, 0x70, 147];
            s.extend(std::iter::repeat_n((i & 0xFF) as u8, 147));
            s
        })
        .collect();
    for chunk in emms.chunks(20) {
        emmg.send_tcp(chunk).await.unwrap();
    }
    let (pkts, times) = synth(Duration::from_secs(3));
    play(&mut head, None, &pkts, &times, |_| {}).await;
    let out = &head.run.out;
    let emm_packets = out.iter().filter(|p| pid(p) == EMM_PID).count() as u64;
    // 64 kbit/s is about 42 packets per second.
    assert!(
        (60..=140).contains(&emm_packets),
        "EMM packets: {emm_packets}"
    );
    assert_eq!(stats.emm_packets.get(), emm_packets);
    // The CAT names the EMM PID with the private data.
    let mut asm = SectionAssembler::new();
    let mut cat = None;
    for p in out.iter().filter(|p| pid(p) == 1) {
        asm.push(&TsPacket::new(p), |s| {
            if let Ok(c) = gammity_ts::Cat::parse(s) {
                cat = Some(c);
            }
        });
    }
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

/// Interop with TSDuck: our SCS gets its ECMs from `tsecmg` (clear test ECMs in TS packets,
/// `delay_start` 200 ms), and `tsp -P descrambler` reads the control words out of those ECMs
/// and descrambles our output back to the clear program. `tsp -P tables` must see our CA
/// descriptor in the PMT.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tsduck_descrambles_our_output_with_tsecmg_ecms() {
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
    let mut cfg = ecmg_config(port, SUPER_CAS);
    cfg.version = 2;
    let client = EcmgClient::start(cfg);
    let (pkts, times) = synth(Duration::from_secs(8));
    let stats = Arc::new(ScrambleStats::default());
    let mut head = Driver::new(
        &head_end(
            vec![cas_spec(&client, CAID, ECM_PID, false)],
            Arc::clone(&stats),
        ),
        Instant::now(),
    );
    play(&mut head, None, &pkts, &times, |_| {}).await;
    assert!(stats.cp.get() >= 5, "crypto periods: {}", stats.cp.get());
    assert_eq!(stats.no_ecm.get(), 0, "tsecmg ECMs on air");

    let dir = std::env::temp_dir().join(format!("gammity-tsduck-scs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("scrambled.ts");
    let output = dir.join("clear.ts");
    std::fs::write(&input, head.run.out.as_flattened()).unwrap();
    let tables = std::process::Command::new("tsp")
        .args(["-I", "file"])
        .arg(&input)
        .args(["-P", "tables", "--pid", "0x100", "--max-tables", "1"])
        .args(["-O", "drop"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tables.stdout).to_lowercase()
        + &String::from_utf8_lossy(&tables.stderr).to_lowercase();
    assert!(
        text.contains("ca (0x09"),
        "a CA descriptor in the PMT: {text}"
    );
    assert!(text.contains("0x7f01"), "CA_system_id in the PMT: {text}");
    assert!(
        text.contains("ecm pid: 0x1f00"),
        "ECM PID in the PMT: {text}"
    );
    let status = std::process::Command::new("tsp")
        .args(["-I", "file"])
        .arg(&input)
        .args(["-P", "descrambler", &PROGRAM.to_string(), "--synchronous"])
        .args(["-O", "file"])
        .arg(&output)
        .status()
        .unwrap();
    assert!(status.success(), "tsp: {status}");
    let back = std::fs::read(&output).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let back: Vec<Packet> = back.as_chunks::<188>().0.to_vec();
    for es in [VIDEO, AUDIO] {
        let want = es_of(&pkts, es);
        let got: Vec<&Packet> = back.iter().filter(|p| pid(p) == es).collect();
        let first_clear = got
            .iter()
            .position(|p| p[3] >> 6 == 0)
            .expect("TSDuck descrambled something");
        let clear: Vec<Packet> = got[first_clear..]
            .iter()
            .map(|p| {
                let mut q = **p;
                q[3] &= 0xF0;
                q
            })
            .collect();
        assert!(
            got[first_clear..].iter().all(|p| p[3] >> 6 == 0),
            "PID {es:#x}: TSDuck left packets scrambled after the first key"
        );
        let lost = want.len() - clear.len();
        assert!(
            lost <= 2000,
            "PID {es:#x}: {lost} lost before the first key"
        );
        assert!(
            want[lost..] == clear[..],
            "PID {es:#x}: TSDuck's descrambling differs from the clear source"
        );
    }
}
