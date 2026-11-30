//! The adapter manager end to end on the fake backend: lock, filter plans from demand and
//! PSI, lock loss, restarts, a vanished card, the watchdog, retunes from the config diff and
//! many adapters at once. Seconds of the config last 10 ms here (`time_unit`).

#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_config::{diff::AdapterChange, model::Adapter};
use gammity_core::{Demand, SourceRegistry, TaskTracker};
use gammity_dvb::{
    AdapterEvent, AdapterEventKind, AdapterManager, AdapterState, DeviceRef, FilterMode,
    FilterPlan, ManagerOptions, ManualClock, SecStep,
    backend::fake::{DeviceScript, FakeBackend, Scenario, SignalScript, TransponderScript},
    testing::{MptsSpec, ProgramSpec, build_mpts, cc_errors, pids_of},
};
use tokio::sync::broadcast;

const UNIT: Duration = Duration::from_millis(10);
const DEV0: DeviceRef = DeviceRef {
    adapter: 0,
    frontend: 0,
};

fn adapter(id: &str, number: u32, frequency: u32, polarization: &str) -> Adapter {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "adapter": number,
        "tune": { "system": "dvbs2", "frequency_mhz": frequency,
                  "polarization": polarization, "symbol_rate": 27500 },
        "lnb": { "type": "universal" },
        "diseqc": { "committed": 1, "tone_burst": "a" }
    }))
    .unwrap()
}

fn programs() -> Vec<ProgramSpec> {
    vec![
        ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]),
        ProgramSpec::new(102, 0x200, &[(0x1B, 0x201), (0x0F, 0x202)]),
        ProgramSpec::new(103, 0x300, &[(0x1B, 0x301)]),
    ]
}

fn mpts(packets: usize) -> Vec<u8> {
    let mut spec = MptsSpec::new(programs());
    spec.packets = packets;
    spec.bitrate_bps = 8_000_000;
    build_mpts(&spec)
}

fn transponder(frequency: f64, data: Vec<u8>) -> TransponderScript {
    let mut t = TransponderScript::new(frequency).with_data(data);
    t.bitrate_bps = Some(8_000_000);
    t
}

fn options() -> ManagerOptions {
    ManagerOptions {
        time_unit: UNIT,
        // DiSEqC waits run on a virtual clock: no real sleeping.
        sleeper: Arc::new(ManualClock::new()),
        ..ManagerOptions::default()
    }
}

fn one_device(t: TransponderScript) -> FakeBackend {
    FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![DeviceScript::new(0, 0).with_transponder(t)],
    })
}

async fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn state(m: &AdapterManager, id: &str) -> AdapterState {
    m.status(id).unwrap().borrow().state
}

fn plan_of(list: &[u16]) -> FilterPlan {
    FilterPlan::Pids(list.iter().copied().collect())
}

/// Collects the kinds of the events of `rx` so far.
fn drain(rx: &mut broadcast::Receiver<AdapterEvent>, into: &mut Vec<AdapterEvent>) {
    while let Ok(e) = rx.try_recv() {
        into.push(e);
    }
}

const BASE: [u16; 8] = [0x00, 0x01, 0x10, 0x11, 0x14, 0x100, 0x200, 0x300];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn program_subscribers_get_exactly_their_pids() {
    let backend = one_device(transponder(11778.0, mpts(40_000)));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start_all(&[adapter("a1", 0, 11778, "v")]).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let factory = manager.source_factory_for("a1");
    let mut one = registry
        .subscribe(&factory, Demand::programs([101]))
        .unwrap();
    let two = registry
        .subscribe(&factory, Demand::programs([102]))
        .unwrap();
    assert_eq!(registry.len(), 1, "one source dvb://a1");

    let mut both = BASE.to_vec();
    both.extend([0x12, 0x101, 0x102, 0x201, 0x202]);
    wait_until("the plan of both programs", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(plan_of(&both))
    })
    .await;
    let status = manager.status("a1").unwrap().borrow().clone();
    assert_eq!(status.state, AdapterState::Locked);
    assert_eq!(status.filter_mode, FilterMode::Pids);
    assert_eq!(status.filter_count, both.len());
    assert_eq!(status.subscribers, 2);

    // The bus only carries the planned PIDs.
    let mut seen = BTreeSet::new();
    for _ in 0..50 {
        let chunk = one.rx().recv().await.unwrap();
        seen.extend(pids_of(chunk.data()));
    }
    assert!(seen.is_subset(&both.iter().copied().collect()), "{seen:x?}");
    assert!(!seen.contains(&0x301));

    // One subscriber leaves: only its PIDs go.
    drop(two);
    let mut first = BASE.to_vec();
    first.extend([0x12, 0x101, 0x102]);
    wait_until("the plan of program 101", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(plan_of(&first))
    })
    .await;
    drop(one);
    registry.shutdown().await;
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_ts_subscriber_switches_to_0x2000_and_back() {
    let backend = one_device(transponder(11778.0, mpts(40_000)));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::all())
        .unwrap();
    wait_until("the whole TS", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(FilterPlan::WholeTs)
    })
    .await;
    assert_eq!(
        manager.status("a1").unwrap().borrow().filter_mode,
        FilterMode::WholeTs
    );
    sub.set_demand(Demand::programs([103]));
    let mut expected = BASE.to_vec();
    expected.extend([0x12, 0x301]);
    wait_until("the plan of program 103", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(plan_of(&expected))
    })
    .await;
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}

/// Gives every payload packet of every PID a continuous counter.
fn renumber(ts: &mut [u8]) {
    let mut counters = std::collections::HashMap::<u16, u8>::new();
    for p in ts.as_chunks_mut::<188>().0 {
        if p[3] & 0x10 == 0 {
            continue;
        }
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        let cc = counters.entry(pid).or_insert(0);
        p[3] = (p[3] & 0xF0) | *cc;
        *cc = (*cc + 1) & 0x0F;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_pmt_version_adds_its_pid_without_continuity_errors() {
    // First half: program 101 has video and one audio; second half: version 1 adds 0x103.
    let mut spec = MptsSpec::new(programs());
    spec.packets = 6000;
    spec.bitrate_bps = 8_000_000;
    let mut ts = build_mpts(&spec);
    spec.programs[0].version = 1;
    spec.programs[0].streams.push((0x0F, 0x103));
    ts.extend(build_mpts(&spec));
    renumber(&mut ts);
    assert_eq!(cc_errors(&ts, 0x101), 0);

    let backend = one_device(transponder(11778.0, ts).once());
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    // The stream ends once: no watchdog restart (which would replay it) while collecting.
    let mut a = adapter("a1", 0, 11778, "v");
    a.no_data_restart_s = 3600;
    manager.start(&a).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
        .unwrap();

    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), sub.rx().recv()).await {
            Ok(Ok(chunk)) => received.extend_from_slice(chunk.data()),
            Ok(Err(e)) => panic!("bus: {e}"),
            // The stream ended.
            Err(_) if !received.is_empty() => break,
            Err(_) => {}
        }
    }
    let pids = pids_of(&received);
    assert!(pids.contains(&0x101) && pids.contains(&0x102));
    assert!(pids.contains(&0x103), "the new audio PID came through");
    assert_eq!(cc_errors(&received, 0x101), 0, "video kept its continuity");
    assert_eq!(cc_errors(&received, 0x102), 0, "audio kept its continuity");
    assert!(manager.filter_plan("a1").unwrap().passes(0x103));
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}

fn sec_steps(backend: &FakeBackend) -> Vec<SecStep> {
    backend.sec_log().into_iter().map(|(_, s)| s).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lock_loss_retunes_with_the_full_sequence_and_three_failures_restart() {
    let backend = one_device(transponder(11778.0, mpts(40_000)));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let mut events = manager.events();
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    wait_until("lock", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::Locked
    })
    .await;
    let first_sequence = sec_steps(&backend);
    assert!(first_sequence.len() >= 5, "{first_sequence:?}");
    assert_eq!(backend.tune_log().len(), 1);

    backend.force_lock_lost(DEV0, true);
    let mut seen = Vec::new();
    wait_until(
        "a restart after failed retunes",
        Duration::from_secs(5),
        || {
            drain(&mut events, &mut seen);
            seen.iter().any(|e| e.kind == AdapterEventKind::Restart)
        },
    )
    .await;
    let kinds: Vec<AdapterEventKind> = seen.iter().map(|e| e.kind).collect();
    let lost = kinds
        .iter()
        .position(|k| *k == AdapterEventKind::LockLost)
        .unwrap();
    let retunes: Vec<&AdapterEvent> = seen
        .iter()
        .filter(|e| e.kind == AdapterEventKind::Retune)
        .collect();
    assert!(
        lost < kinds
            .iter()
            .position(|k| *k == AdapterEventKind::Retune)
            .unwrap()
    );
    assert_eq!(retunes.len(), 3, "{kinds:?}");
    assert_eq!(retunes[0].reason.as_deref(), Some("lock lost"));
    let restart = seen
        .iter()
        .find(|e| e.kind == AdapterEventKind::Restart)
        .unwrap();
    assert_eq!(restart.reason.as_deref(), Some("no lock after 3 tunes"));

    // Every retune ran the whole SEC sequence again.
    let steps = sec_steps(&backend);
    assert!(steps.len() >= 4 * first_sequence.len());
    for k in 0..4 {
        let n = first_sequence.len();
        assert_eq!(
            steps[k * n..(k + 1) * n],
            first_sequence[..],
            "sequence {k}"
        );
    }
    assert!(
        backend
            .log()
            .iter()
            .any(|e| e.event == gammity_dvb::backend::fake::FakeEvent::Close)
    );

    // Lock comes back after the restart.
    backend.force_lock_lost(DEV0, false);
    wait_until("lock again", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::Locked
    })
    .await;
    let status = manager.status("a1").unwrap().borrow().clone();
    assert!(status.restarts >= 1);
    assert!(status.retunes >= 3);
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vanished_card_is_no_device_until_it_returns() {
    let backend = one_device(transponder(11778.0, mpts(40_000)));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let mut events = manager.events();
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    wait_until("lock", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::Locked
    })
    .await;
    backend.set_device_gone(DEV0, true);
    wait_until("no device", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::NoDevice
    })
    .await;
    let mut seen = Vec::new();
    drain(&mut events, &mut seen);
    assert!(seen.iter().any(|e| e.kind == AdapterEventKind::DeviceLost));
    // Still away after a few attempts.
    tokio::time::sleep(UNIT * 20).await;
    assert_eq!(state(&manager, "a1"), AdapterState::NoDevice);
    assert_eq!(manager.filter_plan("a1"), Some(FilterPlan::none()));
    backend.set_device_gone(DEV0, false);
    wait_until(
        "lock after the card returned",
        Duration::from_secs(5),
        || state(&manager, "a1") == AdapterState::Locked,
    )
    .await;
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_watchdog_restarts_a_locked_adapter_without_data() {
    // Locks, but the transponder carries nothing.
    let backend = one_device(TransponderScript::new(11778.0));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let mut events = manager.events();
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    let mut seen = Vec::new();
    wait_until("a no-data restart", Duration::from_secs(5), || {
        drain(&mut events, &mut seen);
        seen.iter()
            .any(|e| e.kind == AdapterEventKind::Restart && e.reason.as_deref() == Some("no data"))
    })
    .await;
    assert!(seen.iter().any(|e| e.kind == AdapterEventKind::Lock));
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retune_from_the_diff_keeps_the_source_running() {
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(11778.0, mpts(40_000)))
                .with_transponder(transponder(12012.0, mpts(40_000))),
        ],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
        .unwrap();
    wait_until("lock", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::Locked
    })
    .await;
    let _ = sub.rx().recv().await.unwrap();
    assert_eq!(sub.stats().starts.get(), 1);

    let moved = adapter("a1", 0, 12012, "h");
    manager
        .apply("a1", AdapterChange::Retune, Some(&moved))
        .await
        .unwrap();
    wait_until("the retune", Duration::from_secs(5), || {
        backend
            .tune_log()
            .last()
            .is_some_and(|t| t.transponder_khz == 12_012_000)
    })
    .await;
    wait_until(
        "lock on the new transponder",
        Duration::from_secs(5),
        || state(&manager, "a1") == AdapterState::Locked,
    )
    .await;
    // Data keeps flowing through the same source; it was never restarted.
    let _ = sub.rx().recv().await.unwrap();
    assert_eq!(sub.stats().starts.get(), 1);
    assert_eq!(sub.stats().failures.get(), 0);
    let status = manager.status("a1").unwrap().borrow().clone();
    assert_eq!(status.retunes, 1);
    assert_eq!(status.restarts, 0);
    // The device stayed open.
    assert_eq!(
        backend
            .log()
            .iter()
            .filter(|e| e.event == gammity_dvb::backend::fake::FakeEvent::Open)
            .count(),
        1
    );

    // A restart change reopens the device, still without restarting the source.
    manager
        .apply("a1", AdapterChange::Restart, Some(&moved))
        .await
        .unwrap();
    wait_until("the reopen", Duration::from_secs(5), || {
        backend
            .log()
            .iter()
            .filter(|e| e.event == gammity_dvb::backend::fake::FakeEvent::Open)
            .count()
            == 2
    })
    .await;
    wait_until("lock after the reopen", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::Locked
    })
    .await;
    assert_eq!(sub.stats().starts.get(), 1);
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixteen_adapters_start_and_stop_without_hanging_threads() {
    let devices = (0..16)
        .map(|n| DeviceScript::new(n, 0).with_transponder(transponder(11778.0, mpts(4000))))
        .collect();
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices,
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let adapters: Vec<Adapter> = (0..16)
        .map(|n| adapter(&format!("a{n}"), n, 11778, "v"))
        .collect();
    manager.start_all(&adapters).unwrap();
    assert_eq!(manager.ids().len(), 16);
    wait_until("16 locks", Duration::from_secs(10), || {
        manager
            .statuses()
            .iter()
            .all(|s| s.state == AdapterState::Locked)
    })
    .await;
    let started = Instant::now();
    let report = manager.shutdown().await;
    assert_eq!(report.stopped, 16);
    assert!(report.hung.is_empty(), "{:?}", report.hung);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(manager.ids().is_empty());
    // Every tuner was closed.
    let closes = backend
        .log()
        .iter()
        .filter(|e| e.event == gammity_dvb::backend::fake::FakeEvent::Close)
        .count();
    assert_eq!(closes, 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_and_too_many_filters_fall_back_to_the_whole_ts() {
    // The driver takes 4 filters; the base plan alone needs 8.
    let mut device = DeviceScript::new(0, 0).with_transponder(transponder(11778.0, mpts(40_000)));
    device.max_filters = Some(4);
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![device],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let mut events = manager.events();
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    wait_until("the whole TS", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(FilterPlan::WholeTs)
    })
    .await;
    let mut seen = Vec::new();
    drain(&mut events, &mut seen);
    assert!(
        seen.iter()
            .any(|e| e.kind == AdapterEventKind::FilterFallback)
    );
    manager.shutdown().await;

    // The configured limit: two programs need more than 10 PIDs.
    let backend = one_device(transponder(11778.0, mpts(40_000)));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let mut events = manager.events();
    let mut a = adapter("a1", 0, 11778, "v");
    a.max_filters = 10;
    manager.start(&a).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let sub = registry
        .subscribe(
            &manager.source_factory_for("a1"),
            Demand::programs([101, 102]),
        )
        .unwrap();
    wait_until("the whole TS", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(FilterPlan::WholeTs)
    })
    .await;
    let mut seen = Vec::new();
    wait_until("the fallback event", Duration::from_secs(5), || {
        drain(&mut events, &mut seen);
        seen.iter().any(|e| {
            e.kind == AdapterEventKind::FilterFallback
                && e.reason
                    .as_deref()
                    .is_some_and(|r| r.contains("10 filters"))
        })
    })
    .await;
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_carries_the_signal_and_the_services() {
    let t = transponder(11778.0, mpts(40_000)).with_signal(SignalScript {
        signal_dbm: Some(-41.0),
        snr_db: Some(14.5),
        ber: Some(1e-7),
        unc_total: Some(3),
        ..SignalScript::default()
    });
    let backend = one_device(t);
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    let mut services = manager.services("a1").unwrap();
    wait_until("signal values", Duration::from_secs(5), || {
        manager
            .status("a1")
            .unwrap()
            .borrow()
            .signal
            .as_ref()
            .is_some_and(|s| s.snr_db.is_some())
    })
    .await;
    let signal = manager
        .status("a1")
        .unwrap()
        .borrow()
        .signal
        .clone()
        .unwrap();
    assert!(signal.lock);
    assert_eq!(
        signal.bits,
        ["signal", "carrier", "viterbi", "sync", "lock"]
    );
    assert_eq!(signal.signal_dbm, Some(-41.0));
    assert_eq!(signal.signal_pct, None, "no invented values");
    assert_eq!(signal.snr_db, Some(14.5));
    assert_eq!(signal.ber, Some(1e-7));
    assert_eq!(signal.unc_total, Some(3));
    wait_until("the services", Duration::from_secs(5), || {
        services.borrow_and_update().all_pmts_known()
    })
    .await;
    let s = services.borrow().clone();
    assert_eq!(s.services.len(), 3);
    assert_eq!(s.services[&102].name.as_deref(), Some("Service 102"));
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_hardware_a_system_adapter_reports_why() {
    let manager = AdapterManager::new(gammity_dvb::system_backend(), options());
    let mut a = adapter("a1", 63, 11778, "v");
    a.frontend = 0;
    manager.start(&a).unwrap();
    #[cfg(target_os = "linux")]
    let (expected, error) = (AdapterState::NoDevice, "device not found");
    #[cfg(not(target_os = "linux"))]
    let (expected, error) = (AdapterState::Error, "DVB requires Linux");
    wait_until("the state", Duration::from_secs(5), || {
        state(&manager, "a1") == expected
    })
    .await;
    assert_eq!(
        manager.status("a1").unwrap().borrow().error.as_deref(),
        Some(error)
    );
    // A source on it does not fail: it waits for the adapter.
    let registry = SourceRegistry::new(TaskTracker::new());
    let sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sub.stats().failures.get(), 0);
    assert!(matches!(
        *sub.status().borrow(),
        gammity_core::SourceStatus::Failed { .. }
    ));
    drop(sub);
    registry.shutdown().await;
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_an_adapter_ends_its_source() {
    let backend = one_device(transponder(11778.0, mpts(40_000)));
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter("a1", 0, 11778, "v")).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
        .unwrap();
    wait_until("lock", Duration::from_secs(5), || {
        state(&manager, "a1") == AdapterState::Locked
    })
    .await;
    manager
        .apply("a1", AdapterChange::Removed, None)
        .await
        .unwrap();
    assert!(manager.ids().is_empty());
    wait_until("the source failure", Duration::from_secs(5), || {
        sub.stats().failures.get() >= 1
    })
    .await;
    drop(sub);
    registry.shutdown().await;
}

/// Unicable: the ODU ignores the first two commands (collisions on the shared cable); the
/// adapter repeats the whole sequence after a random delay and locks on the third. The
/// status shows the user band and the last command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unicable_repeats_the_command_after_a_collision_and_reports_it() {
    let adapter: Adapter = serde_json::from_value(serde_json::json!({
        "id": "u1",
        "adapter": 0,
        "tune": { "system": "dvbs2", "frequency_mhz": 10744, "polarization": "h",
                  "symbol_rate": 27500 },
        "lnb": { "unicable": { "version": 1, "scr": 1, "frequency_mhz": 1210, "position": "a" } }
    }))
    .unwrap();
    let mut device = DeviceScript::new(0, 0).with_transponder(transponder(10744.0, mpts(40_000)));
    device.unicable_collisions = 2;
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![device],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start_all(&[adapter]).unwrap();

    wait_until("lock after the collisions", Duration::from_secs(5), || {
        state(&manager, "u1") == AdapterState::Locked
    })
    .await;

    let commands: Vec<Vec<u8>> = backend
        .sec_log()
        .into_iter()
        .filter_map(|(_, step)| match step {
            SecStep::Command(c) => Some(c.as_bytes().to_vec()),
            _ => None,
        })
        .collect();
    assert_eq!(commands, vec![vec![0xE0, 0x10, 0x5A, 0x08, 0xC9]; 3]);
    let status = manager.status("u1").unwrap().borrow().clone();
    let unicable = status.unicable.expect("unicable status");
    assert_eq!((unicable.version, unicable.scr), (1, 1));
    assert!((unicable.user_band_mhz - 1210.0).abs() < 1e-9);
    assert_eq!(unicable.last_command.as_deref(), Some("E0 10 5A 08 C9"));
    // The frontend tuned to the user band, not to the transponder.
    let tunes = backend.tune_log();
    assert!(!tunes.is_empty());
    assert!(
        tunes
            .iter()
            .all(|t| t.frequency() == Some(1_210_000) && t.transponder_khz == 10_744_000)
    );
}
