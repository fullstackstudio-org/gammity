//! T2-MI on an adapter, on the fake backend: the device plays an outer TS (built with the
//! synthetic encapsulator of `gammity_ts::t2mi::testing`; no T2-MI feed or hardware exists to
//! test with, so this is untested on real hardware) and the adapter delivers the inner stream:
//! the service list comes from the inner tables, a scan lists the inner services and the
//! demux only filters the PAT and the T2-MI PID. Seconds of the config last 10 ms here.

#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_config::model::Adapter;
use gammity_core::{Demand, SourceRegistry, TaskTracker};
use gammity_dvb::{
    AdapterManager, AdapterState, FilterMode, FilterPlan, ManagerOptions, ManualClock, ScanMode,
    ScanRequest, ScanState,
    backend::fake::{DeviceScript, FakeBackend, Scenario, SignalScript, TransponderScript},
    testing::{MptsSpec, ProgramSpec, build_mpts, cc_errors, pids_of},
};
use gammity_ts::t2mi::testing::{Mode, OuterOptions, PlpConfig, PlpInput, encapsulate};

const UNIT: Duration = Duration::from_millis(10);
const OUTER_PID: u16 = 0x1000;
const PLP: u8 = 3;

fn options() -> ManagerOptions {
    ManagerOptions {
        time_unit: UNIT,
        sleeper: Arc::new(ManualClock::new()),
        ..ManagerOptions::default()
    }
}

fn adapter(t2mi: Option<serde_json::Value>) -> Adapter {
    let mut v = serde_json::json!({
        "id": "a1",
        "adapter": 0,
        "tune": { "system": "dvbt", "frequency_mhz": 474 },
        "relock_grace_s": 60,
    });
    if let Some(t) = t2mi {
        v["t2mi"] = t;
    }
    serde_json::from_value(v).unwrap()
}

/// The inner stream: two services on their own PIDs.
fn inner() -> Vec<u8> {
    let mut tv = ProgramSpec::new(701, 0x700, &[(0x1B, 0x701), (0x0F, 0x702)]);
    tv.name = "Inner TV".into();
    let mut radio = ProgramSpec::new(702, 0x710, &[(0x0F, 0x711)]);
    radio.name = "Inner Radio".into();
    radio.service_type = 0x02;
    let mut spec = MptsSpec::new(vec![tv, radio]);
    spec.tsid = 7;
    spec.packets = 9_000;
    spec.bitrate_bps = 8_000_000;
    build_mpts(&spec)
}

/// The outer stream the device plays: the inner one in PLP 3 of T2-MI on PID 0x1000, another
/// PLP beside it, PAT and another PID interleaved.
fn outer(mode: Mode) -> Vec<u8> {
    let plps = [
        PlpInput {
            config: PlpConfig::new(0),
            inner: gammity_ts::t2mi::testing::inner_stream(2_000, 5),
        },
        PlpInput {
            config: PlpConfig::new(PLP).mode(mode).data_field_bytes(1800),
            inner: inner(),
        },
    ];
    encapsulate(&plps, &OuterOptions::new(OUTER_PID))
}

fn backend(data: Vec<u8>) -> FakeBackend {
    let mut t = TransponderScript::new(474.0)
        .with_data(data)
        .with_signal(SignalScript {
            snr_db: Some(20.0),
            ..SignalScript::default()
        });
    t.bitrate_bps = Some(8_000_000);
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

fn t2mi() -> serde_json::Value {
    serde_json::json!({ "pid": OUTER_PID, "plp": PLP })
}

async fn run(mode: Mode) {
    let manager = AdapterManager::new(Arc::new(backend(outer(mode))), options());
    manager.start(&adapter(Some(t2mi()))).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([701]))
        .unwrap();

    // The hardware filter: the PAT and the T2-MI PID, whatever the subscribers want.
    wait_until("the T2-MI plan", Duration::from_secs(5), || {
        manager.filter_plan("a1") == Some(FilterPlan::Pids(BTreeSet::from([0x0000, OUTER_PID])))
    })
    .await;
    wait_until("lock", Duration::from_secs(5), || {
        manager.status("a1").unwrap().borrow().state == AdapterState::Locked
    })
    .await;
    let status = manager.status("a1").unwrap().borrow().clone();
    assert_eq!(status.filter_mode, FilterMode::Pids);
    assert_eq!(status.filter_count, 2);

    // The service list is the one of the inner stream.
    let mut services = manager.services("a1").unwrap();
    wait_until("the inner services", Duration::from_secs(10), || {
        let s = services.borrow_and_update();
        s.services.contains_key(&701) && s.services.contains_key(&702)
    })
    .await;
    assert_eq!(services.borrow().transport_stream_id, Some(7));

    // The bus carries the inner stream: its PIDs, none of the outer ones, without
    // continuity errors.
    let mut got = Vec::new();
    for _ in 0..200 {
        got.extend_from_slice(sub.rx().recv().await.unwrap().data());
    }
    let seen: BTreeSet<u16> = pids_of(&got).into_iter().collect();
    assert!(!seen.contains(&OUTER_PID), "{seen:x?}");
    assert!(
        seen.is_subset(&BTreeSet::from([
            0x0000, 0x0001, 0x0010, 0x0011, 0x0014, 0x700, 0x701, 0x702, 0x710, 0x711, 0x1FFF,
        ])),
        "{seen:x?}"
    );
    assert!(seen.contains(&0x701) || seen.contains(&0x700), "{seen:x?}");
    for pid in [0x0000, 0x700, 0x701, 0x702, 0x710, 0x711] {
        assert_eq!(cc_errors(&got, pid), 0, "pid {pid:#x}");
    }

    // The status shows the decapsulation, with both PLPs of the feed.
    wait_until("the T2-MI status", Duration::from_secs(5), || {
        manager
            .status("a1")
            .unwrap()
            .borrow()
            .t2mi
            .as_ref()
            .is_some_and(|t| t.stats.inner_packets > 0 && t.plps.len() == 2)
    })
    .await;
    let report = manager.status("a1").unwrap().borrow().t2mi.clone().unwrap();
    assert_eq!((report.pid, report.plp), (OUTER_PID, PLP));
    assert_eq!(report.stats.crc_errors, 0);
    assert_eq!(report.stats.count_gaps, 0);
    let plps: Vec<u8> = report.plps.iter().map(|p| p.plp).collect();
    assert_eq!(plps, [0, PLP]);

    drop(sub);
    registry.shutdown().await;
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adapter_delivers_the_inner_stream_of_a_normal_mode_plp() {
    run(Mode::Normal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adapter_delivers_the_inner_stream_of_a_high_efficiency_plp() {
    run(Mode::HighEfficiency).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_lists_the_inner_services() {
    let manager = AdapterManager::new(Arc::new(backend(outer(Mode::Normal))), options());
    manager.start(&adapter(Some(t2mi()))).unwrap();
    wait_until("lock", Duration::from_secs(5), || {
        manager.status("a1").unwrap().borrow().state == AdapterState::Locked
    })
    .await;

    // No NIT in the inner stream: the scan waits for the (short) table timeout.
    let mut request = ScanRequest::new(ScanMode::Current);
    request.timeout_s = 100;
    manager.start_scan("a1", request).unwrap();
    let start = Instant::now();
    let result = loop {
        if let Some(p) = manager.scan("a1")
            && p.state != ScanState::Running
        {
            break p;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "scan hangs");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(result.state, ScanState::Completed, "{result:?}");
    let t = &result.transponders[0];
    assert!(t.locked && t.configured, "{t:?}");
    assert_eq!(t.transport_stream_id, Some(7));
    let names: Vec<_> = t.services.iter().map(|s| s.name.as_deref()).collect();
    assert_eq!(names, [Some("Inner TV"), Some("Inner Radio")]);
    assert_eq!(t.services[0].pmt_pid, 0x700);
    assert_eq!((t.services[0].video, t.services[0].audio), (1, 1));
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_t2mi_the_outer_stream_is_what_the_adapter_delivers() {
    // The same device, no `t2mi`: nothing of the inner stream is found, the T2-MI PID is
    // just another PID of the transponder, and the status has no T2-MI part.
    let manager = AdapterManager::new(Arc::new(backend(outer(Mode::Normal))), options());
    manager.start(&adapter(None)).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::all())
        .unwrap();
    let mut got = Vec::new();
    for _ in 0..100 {
        got.extend_from_slice(sub.rx().recv().await.unwrap().data());
    }
    assert!(pids_of(&got).contains(&OUTER_PID));
    let status = manager.status("a1").unwrap().borrow().clone();
    assert!(status.t2mi.is_none());
    assert!(manager.services("a1").unwrap().borrow().services.is_empty());
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}
