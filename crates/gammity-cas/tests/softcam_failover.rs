//! Softcam failover made visible (task 16.14): the events `softcam_failover` and
//! `softcam_recovered`, the status of an input that is away from its primary softcam, the
//! per-input tunables, and the `parallel` mode (the first two connected softcams are asked at
//! once, the first valid control word wins) with the caps of the ECM scheduler intact.
//!
//! The tests drive a [`CamProvider`] directly (as the descramble stage does) against in-process
//! [`FakeNewcamdServer`]s; the times are scaled down. Test ECM format only, no keys.

// Helpers of these tests panic on purpose when a fixture cannot be built.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use gammity_cas::cam::EcmFailure;
use gammity_cas::newcamd::{CamState, CardData, CardProvider};
use gammity_cas::testing::{FakeMode, FakeNewcamdConfig, FakeNewcamdServer, test_ecm};
use gammity_cas::{CamInputSpec, CamOptions, CamProvider, CamService, KeyProvider};
use gammity_config::Secret;
use gammity_config::model::{CamMode, Softcam, SoftcamType};
use gammity_core::stream::stages::{
    CaMode, CaPlan, EcmStream, InputProgram, PidTable, ProgramPlan, PsiMode,
};
use gammity_core::{StreamEvent, StreamEventKind, StreamEvents};
use gammity_csa::Key;
use gammity_ts::{Pmt, PmtStream};
use tokio::sync::broadcast;
use tokio::time::Instant;

const CAID: u16 = 0x0604;
const DES_HEX: &str = "0102030405060708091011121314";
const DES: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14];
const SID: u16 = 7;

fn softcam(id: &str, port: u16, ecm_timeout_ms: u32, max_ecm_per_s: u32) -> Softcam {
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
        ecm_timeout_ms,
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

fn options(events: &StreamEvents) -> CamOptions {
    CamOptions {
        return_after: Duration::from_millis(1500),
        demote_for: Duration::from_secs(3),
        backoff_first: Duration::from_millis(100),
        backoff_max: Duration::from_millis(800),
        events: Some(events.clone()),
        ..CamOptions::default()
    }
}

fn spec(input: &str, cams: &[&str], mode: CamMode) -> CamInputSpec {
    CamInputSpec {
        mode,
        ..CamInputSpec::new("s1", input, cams.iter().map(|c| (*c).to_owned()).collect())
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
    panic!("softcams did not connect: {:?}", svc.softcams());
}

/// A program with one video PID and one ECM PID.
fn plan(sid: u16) -> (ProgramPlan, EcmStream) {
    let ecm = EcmStream {
        pid: 0x600,
        caid: CAID,
        private: Vec::new(),
        es_pids: vec![0x101],
    };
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
            ecm: vec![ecm.clone()],
            emm: Vec::new(),
        }),
        ca_pids: vec![0x600],
    };
    (plan, ecm)
}

fn cw(sid: u16, k: u64) -> [u8; 8] {
    let mut c = [0u8; 8];
    c[..2].copy_from_slice(&sid.to_be_bytes());
    c[2..].copy_from_slice(&k.to_be_bytes()[2..]);
    c
}

/// The ECM of crypto period `k`: the current and the next control word.
fn ecm_section(sid: u16, k: u64) -> Vec<u8> {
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
    test_ecm(table, &pair, u32::try_from(k).unwrap())
}

/// Whether the provider's only slot holds the control words of period `k` and `k + 1`.
fn holds(p: &CamProvider, sid: u16, k: u64) -> bool {
    let Some(state) = p.slots()[0].load() else {
        return false;
    };
    let (cur, next) = (Key::new(cw(sid, k)), Key::new(cw(sid, k + 1)));
    let (e, o) = if k.is_multiple_of(2) {
        (cur, next)
    } else {
        (next, cur)
    };
    state.keys.even == Some(e) && state.keys.odd == Some(o)
}

/// Registers an input for program `sid` and puts it on air.
fn input(
    svc: &CamService,
    spec: CamInputSpec,
    sid: u16,
) -> (std::sync::Arc<CamProvider>, EcmStream) {
    let p = svc.provider(spec);
    let (pl, ecm) = plan(sid);
    p.routing(Some(&pl));
    p.on_activate();
    (p, ecm)
}

async fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn drain(rx: &mut broadcast::Receiver<StreamEvent>, into: &mut Vec<StreamEvent>) {
    while let Ok(e) = rx.try_recv() {
        into.push(e);
    }
}

/// The primary stops answering: after three time-outs the backup takes over and the event
/// says who failed and why; the input shows since when it is away and why; once the primary
/// answers again and has been fine for `return_after` it is back and the second event follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failover_and_recovery_raise_events_and_show_why() {
    let one = server(10).await;
    let two = server(10).await;
    let events = StreamEvents::new();
    let mut rx = events.subscribe();
    let svc = CamService::start(
        &[
            softcam("cam1", one.addr().port(), 150, 20),
            softcam("cam2", two.addr().port(), 400, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    one.set_mode(FakeMode::Silent);
    let (p, ecm) = input(&svc, spec("in", &["cam1", "cam2"], CamMode::Failover), SID);
    let mut seen = Vec::new();
    let mut away_status = None;
    let mut healed = false;
    let start = Instant::now();
    let mut k = 0u64;
    while start.elapsed() < Duration::from_millis(6500) {
        p.on_ecm(&ecm, &ecm_section(SID, k));
        k += 1;
        tokio::time::sleep(Duration::from_millis(250)).await;
        drain(&mut rx, &mut seen);
        let s = p.stats().snapshot();
        if away_status.is_none() && s.failover.is_some() {
            away_status = s.failover;
        }
        if !healed && start.elapsed() >= Duration::from_millis(2000) {
            healed = true;
            one.set_mode(FakeMode::Normal);
        }
    }
    drain(&mut rx, &mut seen);
    let kinds: Vec<StreamEventKind> = seen.iter().map(|e| e.kind).collect();
    let fo = kinds
        .iter()
        .position(|k| *k == StreamEventKind::SoftcamFailover)
        .unwrap_or_else(|| panic!("no failover event: {kinds:?}"));
    let rec = kinds
        .iter()
        .position(|k| *k == StreamEventKind::SoftcamRecovered)
        .unwrap_or_else(|| panic!("no recovery event: {kinds:?}"));
    assert!(fo < rec, "{kinds:?}");
    let fo = &seen[fo];
    assert_eq!(fo.stream.as_str(), "s1");
    assert_eq!(fo.input.as_deref(), Some("in"));
    assert_eq!(fo.from.as_deref(), Some("cam1"));
    assert_eq!(fo.reason, "Softcam cam2 took over: cam1 gave no answer");
    let rec = &seen[rec];
    assert_eq!(rec.input.as_deref(), Some("in"));
    assert_eq!(rec.from.as_deref(), Some("cam2"));
    assert!(rec.reason.contains("cam1"), "{}", rec.reason);
    let away = away_status.expect("the input showed that it was away from its primary");
    assert_eq!(away.primary, "cam1");
    assert_eq!(away.reason, EcmFailure::Timeout);
    assert!(away.since_ms > 1_700_000_000_000, "{away:?}");
    let s = p.stats().snapshot();
    assert_eq!(s.active_cam.as_deref(), Some("cam1"), "{s:?}");
    assert_eq!(s.failover, None, "back on the primary: {s:?}");
    assert!(!s.parallel);
}

/// `failover_after` per input: one time-out is enough when the input says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failover_after_can_be_set_per_input() {
    let one = server(10).await;
    let two = server(10).await;
    let events = StreamEvents::new();
    let mut rx = events.subscribe();
    let svc = CamService::start(
        &[
            softcam("cam1", one.addr().port(), 150, 20),
            softcam("cam2", two.addr().port(), 400, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    one.set_mode(FakeMode::Silent);
    let (p, ecm) = input(
        &svc,
        CamInputSpec {
            fails_to_switch: Some(1),
            return_after: Some(Duration::from_secs(60)),
            ..spec("in", &["cam1", "cam2"], CamMode::Failover)
        },
        SID,
    );
    p.on_ecm(&ecm, &ecm_section(SID, 0));
    wait_for("the first key", Duration::from_secs(3), || {
        holds(&p, SID, 0)
    })
    .await;
    // One request to the silent cam1 timed out, then cam2 answered: no second try at cam1.
    assert_eq!(one.ecm_requests(), 1, "cam1 asked once");
    let mut seen = Vec::new();
    drain(&mut rx, &mut seen);
    assert!(
        seen.iter()
            .any(|e| e.kind == StreamEventKind::SoftcamFailover),
        "{seen:?}"
    );
    assert_eq!(p.stats().snapshot().active_cam.as_deref(), Some("cam2"));
}

/// A switch that is no failure (the ECM has another CAID than the softcam in charge takes) is
/// not a failover: no event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_without_a_failure_raises_no_event() {
    let one = server(10).await;
    let two = server(10).await;
    let events = StreamEvents::new();
    let mut rx = events.subscribe();
    let mut c1 = softcam("cam1", one.addr().port(), 400, 20);
    c1.caid = Some(gammity_config::model::Caid(0x0500));
    let svc = CamService::start(
        &[c1, softcam("cam2", two.addr().port(), 400, 20)],
        options(&events),
    );
    wait_connected(&svc).await;
    let (p, ecm) = input(&svc, spec("in", &["cam1", "cam2"], CamMode::Failover), SID);
    p.on_ecm(&ecm, &ecm_section(SID, 0));
    wait_for("the first key", Duration::from_secs(3), || {
        holds(&p, SID, 0)
    })
    .await;
    let mut seen = Vec::new();
    drain(&mut rx, &mut seen);
    // cam1 only takes CAID 0500, so the 0604 ECM went to cam2 without anything failing.
    assert_eq!(p.stats().snapshot().active_cam.as_deref(), Some("cam2"));
    assert!(seen.is_empty(), "{seen:?}");
    assert_eq!(p.stats().snapshot().failover, None);
}

/// Parallel mode: a slow first softcam and a fast second one; the fast answer wins, so the key
/// is there long before the slow softcam would have answered, and each softcam was asked
/// exactly once (both requests are counted).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_the_fast_softcam_wins() {
    let slow = server(900).await;
    let fast = server(20).await;
    let events = StreamEvents::new();
    let svc = CamService::start(
        &[
            softcam("slow", slow.addr().port(), 3000, 20),
            softcam("fast", fast.addr().port(), 3000, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    let (p, ecm) = input(&svc, spec("in", &["slow", "fast"], CamMode::Parallel), SID);
    assert!(p.stats().snapshot().parallel);
    let start = Instant::now();
    p.on_ecm(&ecm, &ecm_section(SID, 0));
    wait_for("the key", Duration::from_secs(3), || holds(&p, SID, 0)).await;
    let took = start.elapsed();
    assert!(
        took < Duration::from_millis(600),
        "the fast softcam should win, took {took:?}"
    );
    // Let the slow answer arrive: it changes nothing.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(holds(&p, SID, 0));
    assert_eq!(slow.ecm_requests(), 1);
    assert_eq!(fast.ecm_requests(), 1);
    let s = p.stats().snapshot();
    assert_eq!(s.requests, 2, "both requests are counted: {s:?}");
    assert_eq!(s.cam_switches, 0, "{s:?}");
    assert_eq!(s.failover, None, "{s:?}");
    assert_eq!(s.timeouts, 0, "{s:?}");
}

/// A repeated ECM is still asked once per softcam: the pair does not turn into two requests
/// per repetition.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_asks_each_content_once_per_softcam() {
    let a = server(20).await;
    let b = server(20).await;
    let events = StreamEvents::new();
    let svc = CamService::start(
        &[
            softcam("a", a.addr().port(), 1000, 20),
            softcam("b", b.addr().port(), 1000, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    let (p, ecm) = input(&svc, spec("in", &["a", "b"], CamMode::Parallel), SID);
    for k in 0..3u64 {
        for _ in 0..10 {
            p.on_ecm(&ecm, &ecm_section(SID, k));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        wait_for("the key", Duration::from_secs(2), || holds(&p, SID, k)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(a.ecm_requests(), 3, "a");
    assert_eq!(b.ecm_requests(), 3, "b");
    assert!(p.stats().snapshot().deduped >= 20);
}

/// The caps hold in parallel mode: 20 programs asked of two softcams at once never make more
/// than `max_ecm_per_s` requests per second over either connection; what does not fit waits
/// (and is counted as capped), and every request, both legs, is counted for the input.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_respects_the_cap_per_connection() {
    let a = server(0).await;
    let b = server(0).await;
    let events = StreamEvents::new();
    let svc = CamService::start(
        &[
            softcam("a", a.addr().port(), 1000, 5),
            softcam("b", b.addr().port(), 1000, 5),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    let mut inputs = Vec::new();
    for sid in 1..=20u16 {
        let (p, ecm) = input(
            &svc,
            spec(&format!("in{sid}"), &["a", "b"], CamMode::Parallel),
            sid,
        );
        inputs.push((sid, p, ecm));
    }
    let start = Instant::now();
    for k in 0..3u64 {
        for (sid, p, ecm) in &inputs {
            p.on_ecm(ecm, &ecm_section(*sid, k));
        }
        tokio::time::sleep_until(start + Duration::from_secs(k + 1)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    for (name, srv) in [("a", &a), ("b", &b)] {
        let times = srv.ecm_times();
        for (i, t) in times.iter().enumerate() {
            let in_window = times[i..]
                .iter()
                .take_while(|u| u.duration_since(*t) < Duration::from_millis(980))
                .count();
            assert!(
                in_window <= 5,
                "{name}: {in_window} requests within one second"
            );
        }
        assert!(
            times.len() >= 10,
            "{name}: only {} requests went out",
            times.len()
        );
    }
    for s in svc.softcams() {
        assert!(s.stats.ecm_capped > 0, "{}: nothing was capped", s.id);
    }
    // The inputs counted both legs of what they sent; what the servers saw is within it.
    let counted: u64 = inputs
        .iter()
        .map(|(_, p, _)| p.stats().snapshot().requests)
        .sum();
    let seen = a.ecm_requests() + b.ecm_requests();
    assert!(counted >= seen, "counted {counted}, servers saw {seen}");
    assert!(
        counted <= 20 * 3 * 2,
        "counted {counted}: more than two legs per ECM"
    );
}

/// A softcam that is silent in parallel mode costs nothing (the partner answers at once), but
/// its time-outs still count against it: after `failover_after` of them it drops out of the
/// pair and the failover event follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_a_silent_partner_costs_nothing_and_drops_out() {
    let silent = server(10).await;
    let fast = server(10).await;
    let events = StreamEvents::new();
    let mut rx = events.subscribe();
    let svc = CamService::start(
        &[
            softcam("silent", silent.addr().port(), 150, 20),
            softcam("fast", fast.addr().port(), 400, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    silent.set_mode(FakeMode::Silent);
    let (p, ecm) = input(
        &svc,
        CamInputSpec {
            fails_to_switch: Some(2),
            ..spec("in", &["silent", "fast"], CamMode::Parallel)
        },
        SID,
    );
    let mut seen = Vec::new();
    for k in 0..6u64 {
        let start = Instant::now();
        p.on_ecm(&ecm, &ecm_section(SID, k));
        wait_for("the key", Duration::from_secs(2), || holds(&p, SID, k)).await;
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "period {k} took {:?}",
            start.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        drain(&mut rx, &mut seen);
    }
    let fo = seen
        .iter()
        .find(|e| e.kind == StreamEventKind::SoftcamFailover)
        .unwrap_or_else(|| panic!("no failover event: {seen:?}"));
    assert_eq!(fo.from.as_deref(), Some("silent"));
    assert_eq!(fo.reason, "Softcam fast took over: silent gave no answer");
    // Once benched the silent softcam is not asked any more.
    assert!(
        silent.ecm_requests() <= 4,
        "{} requests",
        silent.ecm_requests()
    );
    let s = p.stats().snapshot();
    assert_eq!(s.active_cam.as_deref(), Some("fast"), "{s:?}");
    assert_eq!(
        s.failover.as_ref().map(|f| f.reason),
        Some(EcmFailure::Timeout)
    );
}

/// Parallel mode, the primary answers empty first and the backup is silent: the request gets
/// one verdict when its last leg is done (not found: the channel waits), so the same ECM is
/// not sent again and again. Each softcam sees the content once within `retry_for`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_empty_primary_and_silent_backup_do_not_loop() {
    let empty = server(10).await;
    let silent = server(10).await;
    let events = StreamEvents::new();
    let svc = CamService::start(
        &[
            softcam("empty", empty.addr().port(), 400, 20),
            softcam("silent", silent.addr().port(), 150, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    empty.set_mode(FakeMode::Empty);
    silent.set_mode(FakeMode::Silent);
    let (p, ecm) = input(
        &svc,
        spec("in", &["empty", "silent"], CamMode::Parallel),
        SID,
    );
    p.on_ecm(&ecm, &ecm_section(SID, 0));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(empty.ecm_requests(), 1, "empty asked once");
    assert_eq!(silent.ecm_requests(), 1, "silent asked once");
    let s = p.stats().snapshot();
    assert_eq!(s.requests, 2, "{s:?}");
    assert_eq!(s.failure, Some(EcmFailure::NotFound), "{s:?}");
}

/// A backup that is silent as the second leg drops out too: its time-outs count against it
/// whichever leg it is, and after `failover_after` of them it is not asked any more. The
/// primary stays in charge (no failover event), and losing-leg time-outs are not request
/// time-outs of the input.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_a_silent_backup_drops_out() {
    let fast = server(10).await;
    let silent = server(10).await;
    let events = StreamEvents::new();
    let mut rx = events.subscribe();
    let svc = CamService::start(
        &[
            softcam("fast", fast.addr().port(), 400, 20),
            softcam("silent", silent.addr().port(), 150, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    silent.set_mode(FakeMode::Silent);
    let (p, ecm) = input(
        &svc,
        CamInputSpec {
            fails_to_switch: Some(2),
            return_after: Some(Duration::from_secs(60)),
            ..spec("in", &["fast", "silent"], CamMode::Parallel)
        },
        SID,
    );
    for k in 0..6u64 {
        p.on_ecm(&ecm, &ecm_section(SID, k));
        wait_for("the key", Duration::from_secs(2), || holds(&p, SID, k)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(fast.ecm_requests(), 6);
    assert_eq!(silent.ecm_requests(), 2, "benched after two time-outs");
    let mut seen = Vec::new();
    drain(&mut rx, &mut seen);
    assert!(seen.is_empty(), "{seen:?}");
    let s = p.stats().snapshot();
    assert_eq!(s.active_cam.as_deref(), Some("fast"), "{s:?}");
    assert_eq!(
        s.timeouts, 0,
        "losing legs are not request time-outs: {s:?}"
    );
    assert_eq!(s.leg_timeouts, 2, "{s:?}");
    assert_eq!(s.failover, None, "{s:?}");
}

/// Parallel mode: whichever softcam of the pair wins, the keys carry the same source (the
/// pair reads one card), so the stage keeps trusting the changed half at a parity change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_keys_keep_one_source_whichever_softcam_wins() {
    let a = server(10).await;
    let b = server(10).await;
    let events = StreamEvents::new();
    let svc = CamService::start(
        &[
            softcam("a", a.addr().port(), 400, 20),
            softcam("b", b.addr().port(), 400, 20),
        ],
        options(&events),
    );
    wait_connected(&svc).await;
    let (p, ecm) = input(&svc, spec("in", &["a", "b"], CamMode::Parallel), SID);
    // Period 0: b is silent, so a delivers.
    b.set_mode(FakeMode::Silent);
    p.on_ecm(&ecm, &ecm_section(SID, 0));
    wait_for("key 0", Duration::from_secs(2), || holds(&p, SID, 0)).await;
    let first = p.slots()[0].load().and_then(|k| k.source);
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Period 1: a is silent, so b delivers.
    b.set_mode(FakeMode::Normal);
    a.set_mode(FakeMode::Silent);
    p.on_ecm(&ecm, &ecm_section(SID, 1));
    wait_for("key 1", Duration::from_secs(2), || holds(&p, SID, 1)).await;
    let second = p.slots()[0].load().and_then(|k| k.source);
    assert!(first.is_some());
    assert_eq!(first, second, "one source for the pair");
}

/// A program with two ECM streams of different CAIDs for the same video PID.
fn plan_two_caids(sid: u16) -> (ProgramPlan, EcmStream, EcmStream) {
    let (mut pl, mut first) = plan(sid);
    first.caid = 0x0500;
    let second = EcmStream {
        pid: 0x601,
        caid: CAID,
        private: Vec::new(),
        es_pids: vec![0x101],
    };
    if let Some(ca) = pl.ca.as_mut() {
        ca.ecm = vec![first.clone(), second.clone()];
    }
    pl.ca_pids = vec![0x600, 0x601];
    (pl, first, second)
}

/// One failure of the softcam in charge followed by a switch because the next ECM has a
/// CAID it does not take is no failover: no event, no failover status.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caid_switch_after_one_failure_is_no_failover() {
    let one = server(10).await;
    let two = server(10).await;
    let events = StreamEvents::new();
    let mut rx = events.subscribe();
    let mut c1 = softcam("cam1", one.addr().port(), 400, 20);
    c1.caid = Some(gammity_config::model::Caid(0x0500));
    let svc = CamService::start(
        &[c1, softcam("cam2", two.addr().port(), 400, 20)],
        options(&events),
    );
    wait_connected(&svc).await;
    one.set_mode(FakeMode::Empty);
    let p = svc.provider(spec("in", &["cam1", "cam2"], CamMode::Failover));
    let (pl, e0500, e0604) = plan_two_caids(SID);
    p.routing(Some(&pl));
    p.on_activate();
    p.on_ecm(&e0500, &ecm_section(SID, 0));
    wait_for("the empty answer", Duration::from_secs(2), || {
        p.stats().snapshot().empty == 1
    })
    .await;
    p.on_ecm(&e0604, &ecm_section(SID, 0));
    wait_for("the key from cam2", Duration::from_secs(2), || {
        holds(&p, SID, 0)
    })
    .await;
    let s = p.stats().snapshot();
    assert!(s.cam_switches >= 1, "the 0604 ECM went to cam2: {s:?}");
    assert_eq!(s.failover, None, "{s:?}");
    let mut seen = Vec::new();
    drain(&mut rx, &mut seen);
    assert!(seen.is_empty(), "{seen:?}");
}
