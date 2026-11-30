//! How many ECM requests the softcam service sends (production incident 2026-11-30): a
//! program with several ECM channels for the card's CAID, of which the card is subscribed to
//! one, made gammity re-ask the unsubscribed channels for every repetition of their ECM (16
//! requests per second against a card that production shares).
//!
//! These tests drive a [`CamProvider`] directly, as the descramble stage would (an ECM section
//! is passed when its content differs from the previous section on the same PID), against an
//! in-process [`FakeNewcamdServer`] that answers the ECMs of chosen channels empty. The times
//! are scaled down (crypto period 1 s, ECM repetition 60 ms, demotion 3 s, backoff 100 ms ..
//! 800 ms); the rules are the same as with the real defaults. Test ECM format only, no keys.

// Helpers of these tests panic on purpose when a fixture cannot be built.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use gammity_cas::cam::EcmFailure;
use gammity_cas::newcamd::{CamState, CardData, CardProvider};
use gammity_cas::testing::{FakeMode, FakeNewcamdConfig, FakeNewcamdServer, test_ecm};
use gammity_cas::{CamInputSpec, CamOptions, CamProvider, CamService, KeyProvider};
use gammity_config::Secret;
use gammity_config::model::{Softcam, SoftcamType};
use gammity_core::stream::stages::{
    CaMode, CaPlan, EcmStream, InputProgram, PidTable, ProgramPlan, PsiMode,
};
use gammity_csa::Key;
use gammity_ts::{Pmt, PmtStream};
use tokio::time::Instant;

/// Irdeto, so the channel id (ChID) of an ECM is read from its bytes 6..8.
const CAID: u16 = 0x0604;
const DES_HEX: &str = "0102030405060708091011121314";
const DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];
const PERIOD: Duration = Duration::from_secs(1);
const REPEAT: Duration = Duration::from_millis(60);

fn softcam(port: u16, max_ecm_per_s: u32) -> Softcam {
    named("cam1", port, max_ecm_per_s)
}

fn named(id: &str, port: u16, max_ecm_per_s: u32) -> Softcam {
    Softcam {
        id: id.into(),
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
        ecm_timeout_ms: 400,
        reconnect_delay_s: 0,
        split_cam: false,
        emm: false,
        shift_ms: 0,
        skip_ecm: 0,
        max_ecm_per_s,
    }
}

async fn server(delay_ms: u64) -> FakeNewcamdServer {
    FakeNewcamdServer::start(FakeNewcamdConfig {
        user: "tester".into(),
        password: "test-pass".into(),
        des_key: DES,
        card: CardData {
            caid: CAID,
            au: false,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 0,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(delay_ms),
    })
    .await
    .unwrap()
}

fn options() -> CamOptions {
    CamOptions {
        return_after: Duration::from_millis(1500),
        demote_for: Duration::from_secs(3),
        backoff_first: Duration::from_millis(100),
        backoff_max: Duration::from_millis(800),
        ..CamOptions::default()
    }
}

fn spec(input: &str) -> CamInputSpec {
    spec_cams(input, &["cam1"])
}

fn spec_cams(input: &str, cams: &[&str]) -> CamInputSpec {
    CamInputSpec {
        stream: "s1".into(),
        input: input.into(),
        cams: cams.iter().map(|c| (*c).to_owned()).collect(),
        skip_ecm: 0,
        emm: false,
    }
}

async fn wait_connected(svc: &CamService) {
    for _ in 0..200 {
        let all = svc.softcams();
        if !all.is_empty() && all.iter().all(|s| s.state == Some(CamState::Connected)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("softcam did not connect: {:?}", svc.softcams());
}

/// A program with one video PID and the given ECM PIDs (in PMT order), as the selector plans it.
fn plan(sid: u16, ecm_pids: &[u16]) -> (ProgramPlan, Vec<EcmStream>) {
    let with: Vec<(u16, u16)> = ecm_pids.iter().map(|&p| (p, CAID)).collect();
    plan_caids(sid, &with)
}

/// Like [`plan`], with a CAID per ECM PID.
fn plan_caids(sid: u16, ecms: &[(u16, u16)]) -> (ProgramPlan, Vec<EcmStream>) {
    let ecm_pids: Vec<u16> = ecms.iter().map(|e| e.0).collect();
    let ecm: Vec<EcmStream> = ecms
        .iter()
        .map(|&(pid, caid)| EcmStream {
            pid,
            caid,
            private: Vec::new(),
            es_pids: vec![0x101],
        })
        .collect();
    let pmt = Pmt {
        program_number: sid,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x101,
        program_descriptors: Vec::new(),
        streams: vec![PmtStream {
            stream_type: 0x02,
            pid: 0x101,
            descriptors: Vec::new(),
        }],
    };
    let plan = ProgramPlan {
        generation: 1,
        mode: PsiMode::Passthrough,
        table: PidTable::identity(),
        input: Some(InputProgram {
            transport_stream_id: 1,
            pmt_pid: 0x100,
            pmt,
        }),
        output: None,
        pcr_pid: Some(0x101),
        input_service: None,
        ca_mode: CaMode::Pass,
        ca: Some(CaPlan {
            ecm: ecm.clone(),
            emm: Vec::new(),
        }),
        ca_pids: ecm_pids,
    };
    (plan, ecm)
}

/// The control word of crypto period `k` (of service `sid`).
fn cw(sid: u16, k: u64) -> [u8; 8] {
    let mut c = [0u8; 8];
    c[..2].copy_from_slice(&sid.to_be_bytes());
    c[2..].copy_from_slice(&k.to_be_bytes()[2..]);
    c
}

/// The ECM of period `k` on `channel`: the current and the next control word, each in the
/// half of its parity (period `k` is even when `k` is even).
fn ecm(sid: u16, channel: u8, k: u64) -> Vec<u8> {
    let (cur, next) = (cw(sid, k), cw(sid, k + 1));
    let mut pair = [0u8; 16];
    let (even, odd) = if k.is_multiple_of(2) {
        (cur, next)
    } else {
        (next, cur)
    };
    pair[..8].copy_from_slice(&even);
    pair[8..].copy_from_slice(&odd);
    let table = if k.is_multiple_of(2) { 0x80 } else { 0x81 };
    let nonce = (u32::from(channel) << 24) | u32::try_from(k).unwrap();
    test_ecm(table, &pair, nonce)
}

/// What one ECM PID carries: the channels on it, sent in turn.
struct Pid {
    stream: EcmStream,
    channels: Vec<u8>,
    last: Option<Vec<u8>>,
}

/// Plays the ECM PIDs of one program into a provider for `run`, like the descramble stage
/// does: one section every `REPEAT / channels` per PID, passed on when it differs from the
/// previous section of that PID. Calls `each` after every round with the current period.
async fn play(
    provider: &CamProvider,
    sid: u16,
    pids: &mut [Pid],
    run: Duration,
    mut each: impl FnMut(u64, Duration),
) {
    let start = Instant::now();
    let rounds = 6;
    let step = REPEAT / rounds;
    let mut i = 0u32;
    loop {
        let t = start.elapsed();
        if t >= run {
            break;
        }
        let k = u64::try_from(t.as_millis() / PERIOD.as_millis()).unwrap();
        for p in pids.iter_mut() {
            let n = p.channels.len();
            let ch = p.channels[usize::try_from(i).unwrap() % n];
            let section = ecm(sid, ch, k);
            if p.last.as_ref() != Some(&section) {
                provider.on_ecm(&p.stream, &section);
                p.last = Some(section);
            }
        }
        each(k, t);
        i += 1;
        tokio::time::sleep_until(start + step * i).await;
    }
}

fn pids(ecm: &[EcmStream], channels: &[&[u8]]) -> Vec<Pid> {
    ecm.iter()
        .zip(channels)
        .map(|(s, c)| Pid {
            stream: s.clone(),
            channels: c.to_vec(),
            last: None,
        })
        .collect()
}

/// The even and odd key of the provider's only slot.
fn keys(p: &CamProvider) -> (Option<Key>, Option<Key>) {
    p.slots()[0]
        .load()
        .map_or((None, None), |s| (s.keys.even.clone(), s.keys.odd.clone()))
}

/// Whether the slot holds the control words of period `k` and `k + 1`.
fn holds(p: &CamProvider, sid: u16, k: u64) -> bool {
    let (even, odd) = keys(p);
    let (cur, next) = (Key::new(cw(sid, k)), Key::new(cw(sid, k + 1)));
    let (e, o) = if k.is_multiple_of(2) {
        (cur, next)
    } else {
        (next, cur)
    };
    even == Some(e) && odd == Some(o)
}

/// The production case: one ECM PID carries three channels (ChIDs) for the card's CAID, and
/// the card is subscribed to one of them. Each channel's ECM repeats every 60 ms and changes
/// every crypto period. Only the subscribed channel is asked, once per period; the others
/// are asked once, then not again for the demotion time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsubscribed_channels_on_one_pid_are_not_asked_again() {
    let srv = server(20).await;
    srv.set_empty_channels(&[2, 3]);
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[2, 3, 1]]);
    let mut late = Vec::new();
    let mut since: Option<(u64, Duration)> = None;
    play(&p, 7, &mut pids, Duration::from_millis(4500), |k, t| {
        // The keys of a new period must be there well within the period.
        match since {
            Some((sk, st)) if sk == k => {
                if !holds(&p, 7, k) && t - st > Duration::from_millis(500) {
                    late.push(k);
                }
            }
            _ => since = Some((k, t)),
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let channels = srv.ecm_channels();
    eprintln!("requests by channel: {channels:?}");
    let count = |c: u8| channels.iter().filter(|&&x| x == c).count();
    // Periods 0..=4: one request each for channel 1.
    assert!(count(1) <= 6, "channel 1 asked {} times", count(1));
    // Asked once at the start, and once more after the 3 s demotion at most.
    assert!(count(2) <= 2, "channel 2 asked {} times", count(2));
    assert!(count(3) <= 2, "channel 3 asked {} times", count(3));
    assert!(late.is_empty(), "late control words in periods {late:?}");
    assert!(holds(&p, 7, 4), "slot does not hold period 4");
    let s = p.stats().snapshot();
    assert!(s.deduped > 50, "repeated ECMs were not deduplicated: {s:?}");
    assert_eq!(s.ecm_pid, Some(0x600));
}

/// Three ECM PIDs; the card is subscribed only to the channel on the last one. The service
/// tries the PIDs in PMT order, sticks to the one that returns control words and does not
/// alternate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pid_with_control_words_is_chosen_and_kept() {
    let srv = server(20).await;
    srv.set_empty_channels(&[2, 3]);
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x00B, 0x037, 0x270E]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[2], &[3], &[1]]);
    play(&p, 7, &mut pids, Duration::from_millis(4500), |_, _| {}).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let channels = srv.ecm_channels();
    eprintln!("requests by channel: {channels:?}");
    let count = |c: u8| channels.iter().filter(|&&x| x == c).count();
    assert!(count(1) <= 6, "PID 0x270E asked {} times", count(1));
    assert!(count(2) <= 2, "PID 0x00B asked {} times", count(2));
    assert!(count(3) <= 2, "PID 0x037 asked {} times", count(3));
    // After the first probes, only the PID with control words is asked.
    let first_found = channels.iter().position(|&c| c == 1).unwrap();
    let after: Vec<u8> = channels[first_found..]
        .iter()
        .copied()
        .filter(|&c| c != 1)
        .collect();
    assert!(
        after.len() <= 2,
        "other PIDs asked after the good one: {channels:?}"
    );
    assert!(holds(&p, 7, 4), "slot does not hold period 4");
    assert_eq!(p.stats().snapshot().ecm_pid, Some(0x270E));
}

/// A softcam that answers nothing for the program (OSCam "rejected group"): requests are
/// bounded by demotion and backoff, and the input shows why it has no key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_softcam_that_answers_nothing_is_not_flooded() {
    let srv = server(5).await;
    srv.set_empty_channels(&[1, 2, 3]);
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x00B, 0x037, 0x270E]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[2], &[3], &[1]]);
    play(&p, 7, &mut pids, Duration::from_millis(4500), |_, _| {}).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let n = srv.ecm_requests();
    eprintln!("requests by channel: {:?}", srv.ecm_channels());
    // First probes (3), the last PID once per period (5), the demoted ones once more each (2).
    assert!(n <= 12, "{n} requests for a program the card cannot decode");
    let s = p.stats().snapshot();
    assert_eq!(s.failure, Some(EcmFailure::NotFound), "{s:?}");
    assert!(s.ok == 0);
}

/// Identical ECMs are asked once, also when they reach the service again (another input of
/// the same service, a section that comes back between others on the PID).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answered_ecm_is_not_sent_again() {
    let srv = server(20).await;
    srv.set_empty_channels(&[2]);
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    for _ in 0..20 {
        p.on_ecm(&ecm[0], &self::ecm(7, 2, 0));
        p.on_ecm(&ecm[0], &self::ecm(7, 1, 0));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        srv.ecm_channels(),
        vec![2, 1],
        "requests: {:?}",
        srv.ecm_channels()
    );
    assert!(holds(&p, 7, 0));
}

/// The cap per softcam connection: 20 programs whose ECMs all change at once make at most
/// `max_ecm_per_s` requests per second; the rest wait (the newest ECM per program wins) and
/// are counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cap_per_connection_holds() {
    let srv = server(0).await;
    let svc = CamService::start(&[softcam(srv.addr().port(), 5)], options());
    wait_connected(&svc).await;
    let mut inputs = Vec::new();
    for sid in 1..=20u16 {
        let p = svc.provider(spec(&format!("in{sid}")));
        let (pl, ecm) = plan(sid, &[0x600]);
        p.routing(Some(&pl));
        p.on_activate();
        inputs.push((p, ecm));
    }
    let start = Instant::now();
    for k in 0..3u64 {
        for (sid, (p, ecm)) in (1u16..).zip(&inputs) {
            p.on_ecm(&ecm[0], &ecm_section(sid, k));
        }
        tokio::time::sleep_until(start + PERIOD * u32::try_from(k + 1).unwrap()).await;
    }
    let times = srv.ecm_times();
    for (i, t) in times.iter().enumerate() {
        let in_window = times[i..]
            .iter()
            // A little under a second: timer jitter on a loaded machine.
            .take_while(|u| u.duration_since(*t) < Duration::from_millis(980))
            .count();
        assert!(in_window <= 5, "{in_window} requests within one second");
    }
    let capped = svc.softcams()[0].stats.ecm_capped;
    assert!(capped > 0, "nothing was capped");
    assert!(times.len() >= 10, "only {} requests went out", times.len());
}

fn ecm_section(sid: u16, k: u64) -> Vec<u8> {
    ecm(sid, 1, k)
}

/// The channel in charge stops delivering (the subscription moved to another channel): its
/// failure lifts the demotion of the others, the working one is found within a period or two
/// and kept, and the slot gets that channel's keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_the_preferred_channel_fails_another_takes_over() {
    let srv = server(20).await;
    srv.set_empty_channels(&[2]);
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[2, 1]]);
    let mut switched = false;
    play(&p, 7, &mut pids, Duration::from_millis(4500), |_, t| {
        if !switched && t >= Duration::from_millis(1500) {
            switched = true;
            srv.set_empty_channels(&[1]);
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let channels = srv.ecm_channels();
    eprintln!("requests by channel: {channels:?}");
    assert!(holds(&p, 7, 4), "slot does not hold period 4: {channels:?}");
    assert!(
        channels.len() <= 10,
        "{} requests: {channels:?}",
        channels.len()
    );
    // Periods 3 and 4 are served by channel 2 alone.
    assert_eq!(channels.last(), Some(&2), "{channels:?}");
}

/// Two softcams whose cards both lack three of the four channels on the PID: the failed probes
/// are not failures of the softcam (another channel may deliver), so neither softcam is
/// benched and the subscribed channel is found and kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsubscribed_probes_do_not_bench_the_softcam() {
    let one = server(20).await;
    let two = server(20).await;
    one.set_empty_channels(&[1, 2, 3]);
    two.set_empty_channels(&[1, 2, 3]);
    let svc = CamService::start(
        &[
            named("cam1", one.addr().port(), 10),
            named("cam2", two.addr().port(), 10),
        ],
        options(),
    );
    wait_connected(&svc).await;
    let p = svc.provider(spec_cams("in", &["cam1", "cam2"]));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[1, 2, 3, 4]]);
    play(&p, 7, &mut pids, Duration::from_millis(4500), |_, _| {}).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let s = p.stats().snapshot();
    eprintln!(
        "cam1: {:?}, cam2: {:?}",
        one.ecm_channels(),
        two.ecm_channels()
    );
    assert_eq!(s.cam_switches, 0, "{s:?}");
    assert!(holds(&p, 7, 4), "slot does not hold period 4: {s:?}");
    assert_eq!(
        two.ecm_requests(),
        0,
        "cam2 asked: {:?}",
        two.ecm_channels()
    );
    let channels = one.ecm_channels();
    let count = |c: u8| channels.iter().filter(|&&x| x == c).count();
    assert!(count(4) <= 6, "channel 4 asked {} times", count(4));
    for c in 1..=3 {
        assert!(count(c) <= 2, "channel {c} asked {} times", count(c));
    }
}

/// Simulcrypt: an ECM PID of a CA system no softcam accepts next to the one the card has. A
/// first empty answer on the only usable channel is an outage (recorded as such) with a short
/// backoff; that channel is not demoted behind one nobody can ask, so the next period has its
/// keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_nobody_can_ask_is_no_alternative() {
    let srv = server(20).await;
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    srv.set_empty_next(1);
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan_caids(7, &[(0x601, 0x0500), (0x602, CAID)]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[2], &[1]]);
    let mut failure_seen = false;
    let mut period1 = false;
    play(&p, 7, &mut pids, Duration::from_millis(2500), |_, t| {
        failure_seen |= p.stats().snapshot().failure == Some(EcmFailure::NotFound);
        if t >= Duration::from_millis(1500) && t < Duration::from_millis(2000) {
            period1 |= holds(&p, 7, 1);
        }
    })
    .await;
    let channels = srv.ecm_channels();
    assert!(failure_seen, "the outage was not recorded");
    assert!(period1, "no keys for period 1: {channels:?}");
    assert!(channels.iter().all(|&c| c == 1), "{channels:?}");
}

/// More programs on one connection than its queue holds, under the cap: every program gets
/// its keys, each ECM is asked about once, and nothing loops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_programs_than_the_queue_all_get_keys() {
    let srv = server(0).await;
    let svc = CamService::start(&[softcam(srv.addr().port(), 20)], options());
    wait_connected(&svc).await;
    let mut inputs = Vec::new();
    for sid in 1..=48u16 {
        let p = svc.provider(spec(&format!("in{sid}")));
        let (pl, ecm) = plan(sid, &[0x600]);
        p.routing(Some(&pl));
        p.on_activate();
        inputs.push((sid, p, ecm));
    }
    for (sid, p, ecm) in &inputs {
        p.on_ecm(&ecm[0], &ecm_section(*sid, 0));
    }
    let start = Instant::now();
    let all = || inputs.iter().all(|(sid, p, _)| holds(p, *sid, 0));
    while !all() && start.elapsed() < Duration::from_secs(8) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let missing: Vec<u16> = inputs
        .iter()
        .filter(|(sid, p, _)| !holds(p, *sid, 0))
        .map(|(sid, _, _)| *sid)
        .collect();
    assert!(missing.is_empty(), "no keys for {missing:?}");
    let n = srv.ecm_requests();
    assert!(n <= 52, "{n} requests for 48 ECMs");
}

/// One empty answer on the channel in charge (a passing hiccup of the card): the same ECM is
/// asked once more after the short backoff, so the period does not go without keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passing_empty_answer_costs_no_period() {
    let srv = server(20).await;
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    let mut pids = pids(&ecm, &[&[1]]);
    let mut late = Vec::new();
    let mut since: Option<(u64, Duration)> = None;
    let mut armed = false;
    play(&p, 7, &mut pids, Duration::from_millis(3500), |k, t| {
        if !armed && t >= Duration::from_millis(1900) {
            armed = true;
            srv.set_empty_next(1);
        }
        match since {
            Some((sk, st)) if sk == k => {
                if !holds(&p, 7, k) && t - st > Duration::from_millis(500) {
                    late.push(k);
                }
            }
            _ => since = Some((k, t)),
        }
    })
    .await;
    let s = p.stats().snapshot();
    assert!(s.empty >= 1, "the hiccup did not happen: {s:?}");
    assert!(
        late.is_empty(),
        "late control words in periods {late:?}: {s:?}"
    );
}

/// A softcam whose connection is replaced while a request is in flight (a changed config):
/// the request is answered, so the channel is asked again on the new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_connection_does_not_block_the_channel() {
    let srv = server(0).await;
    let mut cfg = softcam(srv.addr().port(), 10);
    cfg.ecm_timeout_ms = 10_000;
    let svc = CamService::start(std::slice::from_ref(&cfg), options());
    wait_connected(&svc).await;
    srv.set_mode(FakeMode::Silent);
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    p.on_ecm(&ecm[0], &ecm_section(7, 0));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(srv.ecm_requests(), 1);
    srv.set_mode(FakeMode::Normal);
    cfg.ecm_timeout_ms = 9_000;
    svc.apply(std::slice::from_ref(&cfg));
    let start = Instant::now();
    while !holds(&p, 7, 0) && start.elapsed() < Duration::from_secs(3) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(holds(&p, 7, 0), "{:?}", p.stats().snapshot());
}

/// An input that left the air asks nothing more, also not for an ECM that timed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_input_off_air_asks_nothing() {
    let srv = server(0).await;
    let svc = CamService::start(&[softcam(srv.addr().port(), 10)], options());
    wait_connected(&svc).await;
    srv.set_mode(FakeMode::Silent);
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    p.on_ecm(&ecm[0], &ecm_section(7, 0));
    tokio::time::sleep(Duration::from_millis(100)).await;
    p.on_deactivate();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        srv.ecm_requests(),
        1,
        "requests after the input left the air"
    );
}

/// A static ECM (or one with a long period) that could not be asked because no softcam was
/// connected stays due: when the softcam connects long after the ECM last changed (here past
/// a `retry_for` of 1 s, standing for 30 s), the keys still arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_softcam_that_connects_late_still_serves_a_static_ecm() {
    let addr = server(0).await.stop();
    let svc = CamService::start(
        &[softcam(addr.port(), 10)],
        CamOptions {
            retry_for: Duration::from_secs(1),
            ..options()
        },
    );
    let p = svc.provider(spec("in"));
    let (pl, ecm) = plan(7, &[0x600]);
    p.routing(Some(&pl));
    p.on_activate();
    p.on_ecm(&ecm[0], &ecm_section(7, 0));
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(p.stats().snapshot().failure, Some(EcmFailure::NoSoftcam));
    let srv = FakeNewcamdServer::start_on(
        addr,
        FakeNewcamdConfig {
            user: "tester".into(),
            password: "test-pass".into(),
            des_key: DES,
            card: CardData {
                caid: CAID,
                au: false,
                ua: [0, 0, 0, 0, 1, 2, 3, 4],
                providers: vec![CardProvider {
                    ident: 0,
                    sa: [0; 8],
                }],
            },
            delay: Duration::ZERO,
        },
    )
    .await
    .unwrap();
    let start = Instant::now();
    while !holds(&p, 7, 0) && start.elapsed() < Duration::from_secs(8) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(holds(&p, 7, 0), "{:?}", p.stats().snapshot());
    assert_eq!(srv.ecm_requests(), 1);
}
