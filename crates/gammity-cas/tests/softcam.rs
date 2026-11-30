//! Softcam descrambling as a closed loop (task 8.6, CAS-AD-11): a synthetic program scrambled
//! with `gammity_csa` under control words that change every cryptoperiod, with ECMs in the test
//! format on an ECM PID named by a CA descriptor, runs in real time through `select ->
//! descramble -> filter_remap -> psi_carousel -> cc_fix`; the [`CamService`] gets the control
//! words from an in-process [`FakeNewcamdServer`]. The output must equal the clear program.
//!
//! The timings are scaled down from the plan (cryptoperiod 1 s instead of 2 s, a few seconds
//! instead of five minutes) to keep the suite fast; the mechanisms are the same. The parity
//! switch of the synthetic stream falls in the middle of a PES packet, as on air: the new key
//! half comes from the softcam that already delivered a verified key, so the stage trusts it
//! provisionally (lead decision 6) and no packet of a cryptoperiod is lost. Test keys only.

// Helpers of these tests panic on purpose when a fixture cannot be built.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use gammity_cas::newcamd::{CamState, CardData, CardProvider};
use gammity_cas::testing::{FakeMode, FakeNewcamdConfig, FakeNewcamdServer, test_ecm};
use gammity_cas::{
    CamInputSpec, CamOptions, CamProvider, CamService, DescrambleFactory, DescrambleMode,
    DescrambleState, DescrambleStats, InputDescramble,
};
use gammity_config::Secret;
use gammity_config::model::{OnMissingKey, Softcam, SoftcamType};
use gammity_core::stream::stages::{CaSelect, ProcessingSpec, ProcessorFactory, StageSlot};
use gammity_core::{HealthSignal, Pipeline, PipelineFactory, StageCtx, TsBatch, TsChunk};
use gammity_csa::{Key, Packet, Parity, scramble_packets_where};
use gammity_ts::descriptor::CaDescriptor;
use gammity_ts::{
    Cat, Descriptor, KnownDescriptor, Pat, PatEntry, Pmt, PmtStream, SectionPacketizer, TsPacket,
};
use tokio::time::Instant;

const CAID: u16 = 0x7F01;
const OTHER_CAID: u16 = 0x7F77;
const PROGRAM: u16 = 7;
const PMT_PID: u16 = 0x100;
const VIDEO: u16 = 0x101;
const AUDIO: u16 = 0x102;
const ECM_PID: u16 = 0x1F0;
const EMM_PID: u16 = 0x1E0;
const OTHER_EMM_PID: u16 = 0x1E1;
const DES_HEX: &str = "0102030405060708091011121314";
const DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];
/// Packets per millisecond (about 3 Mbit/s).
const PER_MS: u64 = 2;
/// Packets per PES. Not a divisor of the cryptoperiod (1000 packets per PID), so the parity
/// switches fall in the middle of a PES packet.
const PES_LEN: u64 = 7;

fn ca_desc(caid: u16, pid: u16) -> Descriptor {
    KnownDescriptor::Ca(CaDescriptor {
        ca_system_id: caid,
        ca_pid: pid,
        private_data: vec![0x00, 0x01],
    })
    .to_descriptor()
    .expect("ca descriptor")
}

/// What ECMs carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EcmKind {
    /// Current and next control word (the usual case).
    CurrentAndNext,
    /// Only the current control word: its key is known only once the ECM is answered.
    CurrentOnly,
}

#[derive(Debug, Clone)]
struct Gen {
    period: Duration,
    duration: Duration,
    ecm: EcmKind,
    emm: bool,
}

fn cw(k: u64) -> [u8; 8] {
    core::array::from_fn(|i| ((k as u8).wrapping_mul(29) ^ (i as u8).wrapping_mul(71)) | 0x10)
}

/// The scrambled program and the same program in clear, with the time of every packet.
struct Synth {
    scrambled: Vec<Packet>,
    clear: Vec<Packet>,
    times: Vec<Duration>,
    /// Distinct ECMs (one per cryptoperiod).
    ecms: u64,
    /// Parity switches that fell in the middle of a PES packet.
    mid_pes_switches: u64,
}

fn synth(g: &Gen) -> Synth {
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
        program_descriptors: vec![ca_desc(CAID, ECM_PID)],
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
    let cat = Cat::new(
        0,
        vec![ca_desc(CAID, EMM_PID), ca_desc(OTHER_CAID, OTHER_EMM_PID)],
    )
    .to_section()
    .unwrap();

    let mut cc = [0u8; 0x2000];
    let mut scrambled = Vec::new();
    let mut clear = Vec::new();
    let mut times = Vec::new();
    let mut section = |pid: u16,
                       s: &[u8],
                       t: Duration,
                       sc: &mut Vec<Packet>,
                       cl: &mut Vec<Packet>,
                       tm: &mut Vec<Duration>| {
        let mut out = Vec::new();
        let c = &mut cc[usize::from(pid)];
        *c = SectionPacketizer::new(pid)
            .unwrap()
            .packetize(s, *c, &mut out);
        for p in out.as_chunks::<188>().0 {
            sc.push(*p);
            cl.push(*p);
            tm.push(t);
        }
    };
    let period_ms = g.period.as_millis() as u64;
    let total_ms = g.duration.as_millis() as u64;
    // Per ES PID: packets so far, the key index of the current PES, continuity counter.
    let mut es = [(VIDEO, 0u64, 0u64, 0u8), (AUDIO, 0, 0, 0)];
    let mut emm_seq = 0u32;
    let mut mid_pes_switches = 0u64;
    for ms in 0..total_ms {
        let t = Duration::from_millis(ms);
        if ms % 100 == 0 {
            section(0, &pat, t, &mut scrambled, &mut clear, &mut times);
            section(PMT_PID, &pmt, t, &mut scrambled, &mut clear, &mut times);
            if g.emm {
                section(1, &cat, t, &mut scrambled, &mut clear, &mut times);
            }
            let j = ms / period_ms;
            let (cur, next) = (cw(j), cw(j + 1));
            let next = if g.ecm == EcmKind::CurrentOnly {
                [0; 8]
            } else {
                next
            };
            let mut pair = [0u8; 16];
            let (even, odd) = if j.is_multiple_of(2) {
                (cur, next)
            } else {
                (next, cur)
            };
            pair[..8].copy_from_slice(&even);
            pair[8..].copy_from_slice(&odd);
            let ecm = test_ecm(0x80 | (j % 2) as u8, &pair, j as u32);
            section(ECM_PID, &ecm, t, &mut scrambled, &mut clear, &mut times);
        }
        if g.emm && ms % 10 == 0 {
            // 100 distinct EMMs per second for the card's CAID, each sent twice, and EMMs of
            // another CAID that must never reach the server.
            emm_seq += 1;
            let mine = [
                0x82,
                0x70,
                0x05,
                0xC0,
                0,
                0,
                (emm_seq >> 8) as u8,
                emm_seq as u8,
            ];
            section(EMM_PID, &mine, t, &mut scrambled, &mut clear, &mut times);
            section(EMM_PID, &mine, t, &mut scrambled, &mut clear, &mut times);
            let other = [
                0x82,
                0x70,
                0x05,
                0xEE,
                0,
                0,
                (emm_seq >> 8) as u8,
                emm_seq as u8,
            ];
            section(
                OTHER_EMM_PID,
                &other,
                t,
                &mut scrambled,
                &mut clear,
                &mut times,
            );
        }
        for k in 0..PER_MS {
            let (pid, n, key_index, c) = &mut es[(k % 2) as usize];
            let start = *n % PES_LEN == 0;
            // The key changes at the cryptoperiod boundary, wherever the PES is.
            let index = ms / period_ms;
            if index != *key_index && !start {
                mid_pes_switches += 1;
            }
            *key_index = index;
            let mut p = [0u8; 188];
            p[0] = 0x47;
            p[1] = (if start { 0x40 } else { 0 }) | (*pid >> 8) as u8;
            p[2] = *pid as u8;
            p[3] = 0x10 | *c;
            *c = (*c + 1) & 0x0F;
            for (i, b) in p[4..].iter_mut().enumerate() {
                *b = (*n as u8).wrapping_add(i as u8).wrapping_mul(7);
            }
            if start {
                let sid = if *pid == VIDEO { 0xE0 } else { 0xC0 };
                p[4..13].copy_from_slice(&[0, 0, 1, sid, 0, 0, 0x80, 0, 0]);
            }
            *n += 1;
            clear.push(p);
            let parity = if *key_index % 2 == 0 {
                Parity::Even
            } else {
                Parity::Odd
            };
            let mut s = [p];
            scramble_packets_where(&mut s, &Key::new(cw(*key_index)), parity, |_| true);
            scrambled.push(s[0]);
            times.push(t);
        }
    }
    Synth {
        scrambled,
        clear,
        times,
        ecms: total_ms.div_ceil(period_ms),
        mid_pes_switches,
    }
}

fn softcam(id: &str, port: u16, password: &str) -> Softcam {
    Softcam {
        id: id.into(),
        name: None,
        enabled: true,
        kind: SoftcamType::Newcamd,
        host: "127.0.0.1".into(),
        port,
        user: "tester".into(),
        password: Secret::new(password),
        des_key: Some(Secret::new(DES_HEX)),
        caid: None,
        timeout_s: 2,
        ecm_timeout_ms: 400,
        reconnect_delay_s: 0,
        split_cam: false,
        emm: false,
        shift_ms: 0,
        skip_ecm: 0,
        max_ecm_per_s: 10,
    }
}

fn card() -> CardData {
    CardData {
        caid: CAID,
        au: true,
        ua: [0, 0, 0, 0, 1, 2, 3, 4],
        providers: vec![CardProvider {
            ident: 1,
            sa: [0; 8],
        }],
    }
}

async fn server(delay_ms: u64) -> FakeNewcamdServer {
    FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "tester".into(),
        password: "test-pass".into(),
        des_key: DES,
        card: card(),
        delay: Duration::from_millis(delay_ms),
    })
    .await
    .unwrap()
}

fn options() -> CamOptions {
    CamOptions {
        return_after: Duration::from_millis(1500),
        ..CamOptions::default()
    }
}

fn spec(cams: &[&str], input: &str) -> CamInputSpec {
    CamInputSpec {
        stream: "s1".into(),
        input: input.into(),
        cams: cams.iter().map(|c| (*c).to_owned()).collect(),
        skip_ecm: 0,
        emm: false,
    }
}

fn input(provider: Arc<CamProvider>, shift: Duration) -> InputDescramble {
    InputDescramble {
        mode: DescrambleMode::Cam,
        provider,
        on_missing_key: OnMissingKey::Drop,
        shift,
        supported: true,
        stats: Arc::new(DescrambleStats::new()),
        signal: HealthSignal::new(),
    }
}

fn factory(inp: Option<InputDescramble>, emm: bool) -> ProcessorFactory {
    let spec = ProcessingSpec {
        ca_select: vec![Some(CaSelect {
            caids: vec![CAID],
            ecm_pid: None,
            emm,
        })],
        ..ProcessingSpec::default()
    };
    match inp {
        Some(i) => ProcessorFactory::new(spec).with_stage(
            StageSlot::AfterSelect,
            Arc::new(DescrambleFactory::new(vec![Some(i)])),
        ),
        None => ProcessorFactory::new(spec),
    }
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

    fn feed(&mut self, p: &Packet, t: Duration) {
        self.ctx.now = self.base + t;
        let c = TsChunk::new(Bytes::copy_from_slice(p), std::time::Instant::now()).unwrap();
        self.pipeline
            .selector
            .select(&c, &mut self.batch, &mut self.ctx);
        for stage in &mut self.pipeline.stages {
            stage.process(&mut self.batch, &mut self.ctx);
        }
        self.batch.commit();
        self.drain(t);
    }

    fn drain(&mut self, t: Duration) {
        while let Some(b) = self.batch.take_chunk(7) {
            for q in b.as_chunks::<188>().0 {
                self.run.out.push(*q);
                self.run.at.push(t);
            }
        }
    }

    /// Lets a delayed stage release what is due at `t`.
    fn tick(&mut self, t: Duration) {
        self.ctx.now = self.base + t;
        for stage in &mut self.pipeline.stages {
            stage.process(&mut self.batch, &mut self.ctx);
        }
        self.batch.commit();
        self.drain(t);
    }
}

/// Feeds `pkts` in real time to every driver; `at` runs hooks at given times. Returns the
/// wall time the run took (longer than the stream on a loaded machine).
async fn play(
    drivers: &mut [&mut Driver],
    pkts: &[Packet],
    times: &[Duration],
    mut at: impl FnMut(Duration),
) -> Duration {
    let base = Instant::now();
    let mut i = 0;
    let end = *times.last().unwrap() + Duration::from_millis(1);
    loop {
        let now = base.elapsed();
        at(now);
        while i < pkts.len() && times[i] <= now {
            for d in drivers.iter_mut() {
                d.feed(&pkts[i], times[i]);
            }
            i += 1;
        }
        if i >= pkts.len() && now >= end {
            break;
        }
        for d in drivers.iter_mut() {
            d.tick(now.min(end));
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    base.elapsed()
}

fn on_pid(run: &Run, pid: u16) -> Vec<Packet> {
    run.out
        .iter()
        .filter(|p| TsPacket::new(p).pid() == pid)
        .map(|p| {
            let mut q = *p;
            q[3] &= 0xF0;
            q
        })
        .collect()
}

/// The clear reference: the clear program through the same pipeline without descrambler.
fn reference(s: &Synth, emm: bool) -> Run {
    let mut d = Driver::new(&factory(None, emm), Instant::now());
    for (p, t) in s.clear.iter().zip(&s.times) {
        d.feed(p, *t);
    }
    d.run
}

/// The output equals the clear reference per ES PID after a lost prefix of at most
/// `max_lost` packets per PID: nothing lost or wrong after the first key.
fn assert_clean_after_start(got: &Run, clear: &Run, max_lost: usize, what: &str) {
    for pid in [VIDEO, AUDIO] {
        let want = on_pid(clear, pid);
        let have = on_pid(got, pid);
        assert!(!have.is_empty(), "{what}: PID {pid:#x} passes");
        assert!(
            have.iter().all(|p| p[3] >> 6 == 0),
            "{what}: scrambled packets left"
        );
        let lost = want.len() - have.len();
        let starts_at = want.iter().position(|p| Some(p) == have.first());
        let gaps: Vec<usize> = {
            // Indices (in the source) after which packets are missing.
            let mut j = 0usize;
            let mut gaps = Vec::new();
            for p in &have {
                let k = want[j..].iter().position(|w| w == p).map_or(j, |k| j + k);
                if k != j {
                    gaps.push(j);
                }
                j = k + 1;
            }
            gaps
        };
        assert!(
            lost <= max_lost,
            "{what}: {lost} packets of {pid:#x} lost (output starts at source packet \
             {starts_at:?}, gaps after {gaps:?})"
        );
        assert!(
            want[lost..] == have[..],
            "{what}: PID {pid:#x} differs from the clear source after the first key"
        );
    }
}

/// The last `n` packets per ES PID equal the clear reference's.
fn assert_clean_tail(got: &Run, clear: &Run, n: usize, what: &str) {
    for pid in [VIDEO, AUDIO] {
        let want = on_pid(clear, pid);
        let have = on_pid(got, pid);
        assert!(
            have.len() >= n,
            "{what}: {} packets of {pid:#x}",
            have.len()
        );
        assert!(
            want[want.len() - n..] == have[have.len() - n..],
            "{what}: tail of {pid:#x} differs from the clear source"
        );
    }
}

/// Packets per ES PID in `d`.
fn per_pid(d: Duration) -> usize {
    (d.as_millis() as u64 * PER_MS / 2) as usize
}

async fn wait_connected(svc: &CamService, id: &str) {
    for _ in 0..200 {
        if svc
            .softcams()
            .iter()
            .any(|s| s.id == id && s.state == Some(CamState::Connected))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{id} did not connect: {:?}", svc.softcams());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn key_changes_descramble_without_a_lost_packet() {
    let srv = server(300).await;
    let svc = CamService::start(
        &[softcam("cam1", srv.addr().port(), "test-pass")],
        options(),
    );
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(6),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    assert!(
        s.mid_pes_switches >= 2 * (s.ecms - 1) - 1,
        "parity switches mid-PES: {}",
        s.mid_pes_switches
    );
    let provider = svc.provider(spec(&["cam1"], "a"));
    let inp = input(Arc::clone(&provider), Duration::ZERO);
    let stats = Arc::clone(&inp.stats);
    let mut d = Driver::new(&factory(Some(inp), false), Instant::now());
    play(&mut [&mut d], &s.scrambled, &s.times, |_| {}).await;

    assert_clean_after_start(
        &d.run,
        &reference(&s, false),
        per_pid(Duration::from_millis(700)),
        "300 ms",
    );
    let st = stats.snapshot();
    assert_eq!(st.state, DescrambleState::Descrambling);
    assert_eq!(st.bad_key, 0);
    assert!(st.cw_changes >= s.ecms - 1, "{st:?}");
    let cs = provider.stats().snapshot();
    assert!(cs.ok >= s.ecms - 1 && cs.timeouts == 0, "{cs:?}");
    assert_eq!(cs.active_cam.as_deref(), Some("cam1"));
    assert_eq!(srv.ecm_requests(), s.ecms, "one request per ECM");
    assert!(srv.ecm_sids().iter().all(|&sid| sid == PROGRAM));
    let sc = &svc.softcams()[0];
    assert_eq!(sc.caid, Some(CAID));
    assert!(sc.stats.avg_ms.unwrap() >= 300, "{:?}", sc.stats);
}

/// A slow softcam (answers after 600 ms) and ECMs that only carry the current control word:
/// without `shift_ms` every cryptoperiod starts without its key; with a shift of 1200 ms the
/// stage holds the stream long enough and nothing is lost (the margin of 600 ms over the
/// answer time absorbs a loaded machine).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shift_covers_a_slow_softcam() {
    const SHIFT: Duration = Duration::from_millis(1200);
    let srv = server(600).await;
    let mut c = softcam("cam1", srv.addr().port(), "test-pass");
    c.ecm_timeout_ms = 1500;
    let svc = CamService::start(&[c], options());
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(5),
        ecm: EcmKind::CurrentOnly,
        emm: false,
    };
    let s = synth(&g);
    let clear = reference(&s, false);

    let shifted = input(svc.provider(spec(&["cam1"], "shifted")), SHIFT);
    let stats = Arc::clone(&shifted.stats);
    let mut a = Driver::new(&factory(Some(shifted), false), Instant::now());
    let plain = input(svc.provider(spec(&["cam1"], "plain")), Duration::ZERO);
    let plain_stats = Arc::clone(&plain.stats);
    let mut b = Driver::new(&factory(Some(plain), false), Instant::now());
    play(&mut [&mut a, &mut b], &s.scrambled, &s.times, |_| {}).await;

    // The shifted output ends `SHIFT` of input early; compare what it emitted.
    let emitted = |r: &Run, pid| on_pid(r, pid).len();
    let lost_cap = per_pid(SHIFT + Duration::from_millis(100));
    for pid in [VIDEO, AUDIO] {
        let want = on_pid(&clear, pid);
        let have = on_pid(&a.run, pid);
        let held = per_pid(SHIFT) + 20;
        let first = want
            .iter()
            .position(|p| Some(p) == have.first())
            .expect("output starts somewhere in the source");
        assert!(first <= lost_cap, "{first} packets lost at the start");
        assert!(
            want[first..first + have.len()] == have[..],
            "PID {pid:#x}: shifted output differs from the clear source"
        );
        assert!(
            want.len() - (first + have.len()) <= held,
            "still held at the end"
        );
        assert!(emitted(&a.run, pid) > 0);
    }
    assert_eq!(stats.snapshot().bad_key, 0);
    // Without shift the start of each cryptoperiod is lost.
    let ps = plain_stats.snapshot();
    assert!(
        ps.undescrambled > 3 * per_pid(Duration::from_millis(400)) as u64,
        "{ps:?}"
    );
    assert!(
        on_pid(&b.run, VIDEO).len()
            < on_pid(&clear, VIDEO).len() - 3 * per_pid(Duration::from_millis(400))
    );
}

/// Two streams on the same service make one request per ECM (in-flight dedupe and cache).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_streams_share_one_request_per_ecm() {
    let srv = server(200).await;
    let svc = CamService::start(
        &[softcam("cam1", srv.addr().port(), "test-pass")],
        options(),
    );
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(4),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    let clear = reference(&s, false);
    let p1 = svc.provider(spec(&["cam1"], "a"));
    let p2 = svc.provider(spec(&["cam1"], "b"));
    let mut a = Driver::new(
        &factory(Some(input(Arc::clone(&p1), Duration::ZERO)), false),
        Instant::now(),
    );
    let mut b = Driver::new(
        &factory(Some(input(Arc::clone(&p2), Duration::ZERO)), false),
        Instant::now(),
    );
    play(&mut [&mut a, &mut b], &s.scrambled, &s.times, |_| {}).await;
    assert_clean_after_start(
        &a.run,
        &clear,
        per_pid(Duration::from_millis(600)),
        "stream a",
    );
    assert_clean_after_start(
        &b.run,
        &clear,
        per_pid(Duration::from_millis(600)),
        "stream b",
    );
    assert_eq!(srv.ecm_requests(), s.ecms);
    let (s1, s2) = (p1.stats().snapshot(), p2.stats().snapshot());
    assert_eq!(s1.requests + s2.requests, s.ecms, "{s1:?} {s2:?}");
    assert_eq!(
        s1.joined + s2.joined + s1.cache_hits + s2.cache_hits,
        s.ecms,
        "{s1:?} {s2:?}"
    );
}

/// The server goes away and comes back: the client reconnects and descrambling recovers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_restart_reconnects_and_recovers() {
    let srv = server(100).await;
    let addr = srv.addr();
    let svc = CamService::start(&[softcam("cam1", addr.port(), "test-pass")], options());
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(8),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    let p = svc.provider(spec(&["cam1"], "a"));
    let inp = input(Arc::clone(&p), Duration::ZERO);
    let stats = Arc::clone(&inp.stats);
    let mut d = Driver::new(&factory(Some(inp), false), Instant::now());
    let mut srv = Some(srv);
    let mut restarted = None;
    let mut down_seen = false;
    let restart = tokio::runtime::Handle::current();
    let mut stopped = false;
    play(&mut [&mut d], &s.scrambled, &s.times, |t| {
        if t >= Duration::from_millis(2100) && srv.is_some() {
            srv.take().map(FakeNewcamdServer::stop);
            stopped = true;
        }
        // Wait for the client to notice the outage, however long that takes on a loaded
        // machine, before the server comes back.
        if stopped && restarted.is_none() {
            down_seen |= svc.softcams()[0].state != Some(CamState::Connected);
        }
        if t >= Duration::from_millis(3000) && down_seen && restarted.is_none() {
            restarted = Some(restart.spawn(FakeNewcamdServer::start_on(
                addr,
                FakeNewcamdConfig {
                    user: "tester".into(),
                    password: "test-pass".into(),
                    des_key: DES,
                    card: card(),
                    delay: Duration::from_millis(100),
                },
            )));
        }
    })
    .await;
    assert!(down_seen, "the outage was seen");
    let _srv2 = restarted
        .expect("the server was restarted")
        .await
        .unwrap()
        .unwrap();
    let st = stats.snapshot();
    assert!(
        st.undescrambled > 0,
        "keys were missing during the outage: {st:?}"
    );
    assert_eq!(st.state, DescrambleState::Descrambling);
    assert_clean_tail(
        &d.run,
        &reference(&s, false),
        per_pid(Duration::from_millis(2500)),
        "after restart",
    );
    assert!(svc.softcams()[0].stats.connects >= 2);
}

/// A wrong password shows as `login_failed` with the error; nothing scrambled passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_password_shows_login_failed() {
    let srv = server(0).await;
    let svc = CamService::start(&[softcam("cam1", srv.addr().port(), "wrong")], options());
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_millis(1500),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    let p = svc.provider(spec(&["cam1"], "a"));
    let inp = input(Arc::clone(&p), Duration::ZERO);
    let stats = Arc::clone(&inp.stats);
    let mut d = Driver::new(&factory(Some(inp), false), Instant::now());
    play(&mut [&mut d], &s.scrambled, &s.times, |_| {}).await;
    let sc = &svc.softcams()[0];
    assert_eq!(sc.state, Some(CamState::LoginFailed), "{sc:?}");
    assert_eq!(sc.last_error.as_deref(), Some("login failed"));
    let st = stats.snapshot();
    assert_eq!(st.state, DescrambleState::WaitingKey);
    assert_eq!(st.descrambled, 0);
    assert!(on_pid(&d.run, VIDEO).is_empty(), "nothing scrambled passes");
    assert!(p.stats().snapshot().no_cam > 0);
    assert!(srv.logins().1 >= 1);
}

/// A softcam without a `des_key` logs in with the standard newcamd key
/// `01 02 ... 14`: it connects to a server that uses that key, and a server with another key
/// refuses it. A key typed with spaces is the same key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_softcam_without_des_key_uses_the_standard_newcamd_key() {
    let srv = server(0).await;
    let mut cam = softcam("cam1", srv.addr().port(), "test-pass");
    cam.des_key = None;
    let svc = CamService::start(&[cam], options());
    wait_connected(&svc, "cam1").await;
    assert!(srv.logins().0 >= 1);

    let srv = server(0).await;
    let mut cam = softcam("cam2", srv.addr().port(), "test-pass");
    cam.des_key = Some(Secret::new("01 02 03 04 05 06 07 08 09 10 11 12 13 14"));
    let svc = CamService::start(&[cam], options());
    wait_connected(&svc, "cam2").await;
}

/// A softcam with its own key does not log in to a server that uses the standard one (the
/// server drops the connection: it cannot decrypt the login).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_softcam_with_another_des_key_does_not_connect() {
    let srv = server(0).await;
    let mut cam = softcam("cam1", srv.addr().port(), "test-pass");
    cam.des_key = Some(Secret::new("00112233445566778899AABBCCDD"));
    let svc = CamService::start(&[cam], options());
    tokio::time::sleep(Duration::from_millis(800)).await;
    let state = svc.softcams().first().and_then(|s| s.state);
    assert_ne!(state, Some(CamState::Connected), "{:?}", svc.softcams());
    assert_eq!(srv.logins().0, 0);
}

/// The first softcam stops answering: after three time-outs the second takes over; when the
/// first answers again it is used again once it has been fine for `return_after`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failover_to_the_second_softcam_and_back() {
    let one = server(50).await;
    let two = server(50).await;
    let mut c1 = softcam("cam1", one.addr().port(), "test-pass");
    c1.ecm_timeout_ms = 150;
    let c2 = softcam("cam2", two.addr().port(), "test-pass");
    let svc = CamService::start(&[c1, c2], options());
    wait_connected(&svc, "cam1").await;
    wait_connected(&svc, "cam2").await;
    one.set_mode(FakeMode::Silent);
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(8),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    let p = svc.provider(spec(&["cam1", "cam2"], "a"));
    let inp = input(Arc::clone(&p), Duration::ZERO);
    let mut d = Driver::new(&factory(Some(inp), false), Instant::now());
    let mut healed = false;
    let mut on_two_at_heal = 0;
    let mut back_at = None;
    let mut switches = 0;
    let end = play(&mut [&mut d], &s.scrambled, &s.times, |t| {
        if t >= Duration::from_millis(2500) && !healed {
            healed = true;
            on_two_at_heal = one.ecm_requests();
            one.set_mode(FakeMode::Normal);
        }
        // The last switch back to cam1 (an early attempt can fail again while it is silent).
        let cs = p.stats().snapshot();
        if cs.cam_switches != switches {
            switches = cs.cam_switches;
            back_at = (cs.active_cam.as_deref() == Some("cam1")).then_some(t);
        }
    })
    .await
    .min(g.duration);
    let cs = p.stats().snapshot();
    assert!(cs.timeouts >= 3, "{cs:?}");
    assert!(cs.cam_switches >= 2, "switched over and back: {cs:?}");
    assert_eq!(cs.active_cam.as_deref(), Some("cam1"), "{cs:?}");
    assert!(two.ecm_requests() >= 2, "cam2 answered meanwhile");
    assert!(
        one.ecm_requests() > on_two_at_heal,
        "cam1 used again after it healed"
    );
    // The failback is a source switch: the first new half from cam1 must prove itself on a PES
    // start (lead decision 6), so a few packets may go at the next parity switch. From the
    // cryptoperiod after that on, the output is clean.
    let back_at = back_at.expect("failback seen");
    let settled = back_at + Duration::from_millis(1200);
    assert!(
        settled + Duration::from_millis(500) <= end,
        "failback too late to check ({back_at:?})"
    );
    assert_clean_tail(
        &d.run,
        &reference(&s, false),
        per_pid(end - settled),
        "after failback",
    );
    // The failover kept the stream going: little more than the first second is missing.
    let lost = on_pid(&reference(&s, false), VIDEO).len() - on_pid(&d.run, VIDEO).len();
    assert!(lost <= per_pid(Duration::from_millis(1500)), "{lost} lost");
}

/// `split_cam` gives every input its own connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_cam_opens_a_connection_per_input() {
    let srv = server(20).await;
    let mut c = softcam("cam1", srv.addr().port(), "test-pass");
    c.split_cam = true;
    let svc = CamService::start(&[c], options());
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(2),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    let clear = reference(&s, false);
    let mut a = Driver::new(
        &factory(
            Some(input(svc.provider(spec(&["cam1"], "a")), Duration::ZERO)),
            false,
        ),
        Instant::now(),
    );
    let mut b = Driver::new(
        &factory(
            Some(input(svc.provider(spec(&["cam1"], "b")), Duration::ZERO)),
            false,
        ),
        Instant::now(),
    );
    play(&mut [&mut a, &mut b], &s.scrambled, &s.times, |_| {}).await;
    assert_eq!(srv.logins().0, 2, "one login per input");
    assert_eq!(svc.softcams()[0].connections, 2);
    // Each connection asks for itself, with a short gap until it is logged in.
    assert_clean_after_start(&a.run, &clear, per_pid(Duration::from_millis(600)), "a");
    assert_clean_after_start(&b.run, &clear, per_pid(Duration::from_millis(600)), "b");
}

/// A changed softcam reconnects without touching the stream; descrambling goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_softcam_reconnects_without_a_stream_restart() {
    let srv = server(50).await;
    let c = softcam("cam1", srv.addr().port(), "test-pass");
    let svc = CamService::start(std::slice::from_ref(&c), options());
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(5),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    let p = svc.provider(spec(&["cam1"], "a"));
    let mut d = Driver::new(
        &factory(Some(input(Arc::clone(&p), Duration::ZERO)), false),
        Instant::now(),
    );
    let mut changed = false;
    play(&mut [&mut d], &s.scrambled, &s.times, |t| {
        if t >= Duration::from_millis(1500) && !changed {
            changed = true;
            let mut c2 = c.clone();
            c2.ecm_timeout_ms = 1000;
            svc.apply(&[c2]);
        }
    })
    .await;
    assert_eq!(srv.logins().0, 2, "reconnected once");
    assert_clean_after_start(
        &d.run,
        &reference(&s, false),
        per_pid(Duration::from_millis(500)),
        "across the change",
    );
}

/// With `emm: true` only EMMs of the card's CAID reach the server, deduplicated and at most
/// 20 per second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emms_for_the_card_only_and_limited() {
    let srv = server(20).await;
    let mut c = softcam("cam1", srv.addr().port(), "test-pass");
    c.emm = true;
    let svc = CamService::start(&[c], options());
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_secs(3),
        ecm: EcmKind::CurrentAndNext,
        emm: true,
    };
    let s = synth(&g);
    let mut sp = spec(&["cam1"], "a");
    sp.emm = true;
    let p = svc.provider(sp);
    let mut d = Driver::new(
        &factory(Some(input(Arc::clone(&p), Duration::ZERO)), true),
        Instant::now(),
    );
    let took = play(&mut [&mut d], &s.scrambled, &s.times, |_| {}).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let emms = srv.emms();
    assert!(!emms.is_empty(), "EMMs forwarded");
    assert!(emms.iter().all(|e| e[3] == 0xC0), "only the card's CAID");
    // The limit is per wall-clock second: a run that took longer than the stream may forward
    // more, but never more than 20 per started second (plus the window in progress). The
    // source offers 100 per second, so an unlimited path would exceed this by far.
    let seconds = took.as_secs() + 2;
    assert!(
        emms.len() as u64 <= 20 * seconds,
        "{} EMMs in {took:?}: not limited",
        emms.len()
    );
    let mut uniq = emms.clone();
    uniq.dedup();
    assert_eq!(uniq.len(), emms.len(), "duplicates were sent");
    assert_eq!(p.stats().snapshot().emm_sent, emms.len() as u64);
    assert_clean_after_start(
        &d.run,
        &reference(&s, true),
        per_pid(Duration::from_millis(500)),
        "with EMM",
    );
}

/// An input's first ECM is queued right after its registration: the service must handle the
/// registration first, or that ECM is dropped and its cryptoperiod goes without key (the stage
/// sends each ECM only once). On a single-threaded runtime both messages are always waiting
/// when the service task runs.
#[tokio::test(flavor = "current_thread")]
async fn the_first_ecm_after_registration_is_not_lost() {
    let srv = server(0).await;
    let svc = CamService::start(
        &[softcam("cam1", srv.addr().port(), "test-pass")],
        options(),
    );
    wait_connected(&svc, "cam1").await;
    let g = Gen {
        period: Duration::from_secs(1),
        duration: Duration::from_millis(50),
        ecm: EcmKind::CurrentAndNext,
        emm: false,
    };
    let s = synth(&g);
    for i in 0..16 {
        let p = svc.provider(spec(&["cam1"], &format!("in{i}")));
        let mut d = Driver::new(
            &factory(Some(input(Arc::clone(&p), Duration::ZERO)), false),
            Instant::now(),
        );
        // No await between the registration and the first ECM.
        for (pkt, t) in s.scrambled.iter().zip(&s.times) {
            d.feed(pkt, *t);
        }
        let mut answered = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if p.stats().snapshot().ok > 0 {
                answered = true;
                break;
            }
        }
        assert!(
            answered,
            "input {i}: first ECM lost: {:?}",
            p.stats().snapshot()
        );
    }
}
