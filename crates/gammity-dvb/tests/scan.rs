//! Scans on the fake backend: `current` beside running streams, a NIT-driven network scan
//! across three transponders, frequencies without lock, the exclusivity rule, cancel and the
//! table timeout. Seconds of the config last 10 ms here (`time_unit`).

#![allow(clippy::unwrap_used)]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_config::model::{Adapter, Tune};
use gammity_core::{Demand, SourceRegistry, TaskTracker};
use gammity_dvb::{
    AdapterManager, AdapterState, ManagerOptions, ManualClock, ScanError, ScanMode, ScanProgress,
    ScanRequest, ScanState, TransponderOrigin,
    backend::fake::{DeviceScript, FakeBackend, Scenario, SignalScript, TransponderScript},
    testing::{MptsSpec, ProgramSpec, build_mpts, cc_errors, pids_of},
};
use gammity_ts::{
    KnownDescriptor, Nit, NitTransportStream,
    delivery::TerrestrialDelivery,
    descriptor::{LcnEntry, LcnLayout, lcn_descriptors},
    text::{Charset, DvbString},
};

const UNIT: Duration = Duration::from_millis(10);
const NETWORK: u16 = 0x3001;
const ONID: u16 = 0x2001;

fn options() -> ManagerOptions {
    ManagerOptions {
        time_unit: UNIT,
        sleeper: Arc::new(ManualClock::new()),
        ..ManagerOptions::default()
    }
}

/// A scan request whose table timeout is far beyond what a loaded machine needs. A scan that
/// ends on complete tables returns early anyway; one that ends at the timeout (no NIT) simply
/// waits for it, and the packet pump needs real time for the tables, which a tight timeout
/// would race against under CPU load.
fn scan_request(mode: ScanMode) -> ScanRequest {
    let mut request = ScanRequest::new(mode);
    request.timeout_s = 300;
    request
}

fn adapter(frequency: f64) -> Adapter {
    serde_json::from_value(serde_json::json!({
        "id": "a1",
        "adapter": 0,
        "tune": { "system": "dvbt", "frequency_mhz": frequency },
        // A lock loss in a scenario is part of the script, not a reason to retune.
        "relock_grace_s": 60,
    }))
    .unwrap()
}

fn dvbt(frequency: f64) -> Tune {
    serde_json::from_value(serde_json::json!({ "system": "dvbt", "frequency_mhz": frequency }))
        .unwrap()
}

fn terrestrial(frequency_mhz: u32) -> KnownDescriptor {
    KnownDescriptor::TerrestrialDelivery(TerrestrialDelivery {
        centre_frequency_10hz: frequency_mhz * 100_000,
        bandwidth: 0,
        high_priority: true,
        no_time_slicing: true,
        no_mpe_fec: true,
        constellation: 2,
        hierarchy: 0,
        code_rate_hp: 1,
        code_rate_lp: 0,
        guard_interval: 2,
        transmission_mode: 1,
        other_frequency: false,
    })
}

/// A NIT actual announcing `(tsid, frequency)` with LCNs `tsid * 10 + k` for the services
/// `tsid * 100 + k`.
fn nit(transports: &[(u16, u32)]) -> Vec<u8> {
    let transport_streams = transports
        .iter()
        .map(|&(tsid, frequency)| {
            let mut descriptors = vec![terrestrial(frequency).to_descriptor().unwrap()];
            let lcns: Vec<LcnEntry> = (1..=2u16)
                .map(|k| LcnEntry {
                    service_id: tsid * 100 + k,
                    visible: true,
                    lcn: tsid * 10 + k,
                })
                .collect();
            descriptors.extend(lcn_descriptors(LcnLayout::Eacem, &lcns).unwrap());
            NitTransportStream {
                transport_stream_id: tsid,
                original_network_id: ONID,
                descriptors,
            }
        })
        .collect();
    Nit {
        actual: true,
        network_id: NETWORK,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        network_descriptors: vec![
            KnownDescriptor::NetworkName(DvbString::encode("Fake net", Charset::Iso6937))
                .to_descriptor()
                .unwrap(),
        ],
        transport_streams,
    }
    .to_section()
    .unwrap()
}

/// The MPTS of transponder `tsid`: services `tsid*100 + 1` (TV, free) and `+ 2` (radio,
/// scrambled), the NIT of `network` unless `None`.
fn mpts(tsid: u16, network: Option<&[(u16, u32)]>, packets: usize) -> Vec<u8> {
    let base = tsid * 0x100;
    let mut tv = ProgramSpec::new(tsid * 100 + 1, base, &[(0x1B, base + 1), (0x0F, base + 2)]);
    tv.name = format!("TV {tsid}");
    tv.provider = format!("Provider {tsid}");
    let mut radio = ProgramSpec::new(tsid * 100 + 2, base + 0x10, &[(0x0F, base + 0x11)]);
    radio.name = format!("Radio {tsid}");
    radio.service_type = 0x02;
    radio.ecm = vec![(0x0B00, base + 0x1F)];
    let mut spec = MptsSpec::new(vec![tv, radio]);
    spec.tsid = tsid;
    spec.onid = ONID;
    spec.packets = packets;
    spec.bitrate_bps = 8_000_000;
    if let Some(network) = network {
        spec.extra.push((0x10, nit(network)));
    }
    build_mpts(&spec)
}

fn transponder(frequency: f64, data: Vec<u8>) -> TransponderScript {
    let mut t = TransponderScript::new(frequency)
        .with_data(data)
        .with_signal(SignalScript {
            snr_db: Some(20.0),
            ..SignalScript::default()
        });
    t.bitrate_bps = Some(8_000_000);
    t
}

/// The network of three transponders: 474 (tsid 1) announces 482 (tsid 2), 490 (tsid 3) and
/// 498 (tsid 4, never locks).
fn network() -> &'static [(u16, u32)] {
    &[(1, 474), (2, 482), (3, 490), (4, 498)]
}

fn three_transponders() -> FakeBackend {
    let mut no_lock = TransponderScript::new(498.0);
    no_lock.no_lock = true;
    FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(474.0, mpts(1, Some(network()), 40_000)))
                .with_transponder(transponder(482.0, mpts(2, Some(network()), 2_000)))
                .with_transponder(transponder(490.0, mpts(3, Some(network()), 2_000)))
                .with_transponder(no_lock),
        ],
    })
}

async fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn state(m: &AdapterManager) -> AdapterState {
    m.status("a1").unwrap().borrow().state
}

async fn locked(m: &AdapterManager) {
    wait_until("lock", Duration::from_secs(5), || {
        state(m) == AdapterState::Locked
    })
    .await;
}

async fn finished(m: &AdapterManager, timeout: Duration) -> Arc<ScanProgress> {
    let start = Instant::now();
    loop {
        if let Some(p) = m.scan("a1")
            && p.state != ScanState::Running
        {
            return p;
        }
        assert!(
            start.elapsed() < timeout,
            "scan did not finish: {:?}",
            m.scan("a1")
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_network_scan_follows_the_nit_across_three_transponders() {
    let backend = three_transponders();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter(474.0)).unwrap();
    locked(&manager).await;
    let mut updates = manager.scan_updates();

    let id = manager
        .start_scan("a1", scan_request(ScanMode::Nit))
        .unwrap();
    assert_eq!(
        manager.start_scan("a1", scan_request(ScanMode::Nit)),
        Err(ScanError::Running("a1".to_owned())),
        "one scan per adapter"
    );
    let result = finished(&manager, Duration::from_secs(20)).await;
    assert_eq!(result.id, id);
    assert_eq!(result.state, ScanState::Completed, "{result:?}");
    assert_eq!(result.mode, ScanMode::Nit);

    let freqs: Vec<f64> = result
        .transponders
        .iter()
        .map(|t| t.tune.frequency_mhz())
        .collect();
    assert_eq!(freqs, [474.0, 482.0, 490.0, 498.0]);
    let first = &result.transponders[0];
    assert_eq!(first.origin, TransponderOrigin::Configured);
    assert!(
        first.configured && first.locked && first.complete,
        "{first:?}"
    );
    assert_eq!(first.network_id, Some(NETWORK));
    assert_eq!(first.network_name.as_deref(), Some("Fake net"));
    assert!(first.signal.as_ref().unwrap().snr_db.is_some());
    for (i, t) in result.transponders[..3].iter().enumerate() {
        let tsid = u16::try_from(i + 1).unwrap();
        assert!(t.locked && t.complete, "{t:?}");
        assert_eq!(t.transport_stream_id, Some(tsid));
        assert_eq!(t.original_network_id, Some(ONID));
        if i > 0 {
            assert_eq!(t.origin, TransponderOrigin::Nit);
            assert!(!t.configured);
            // The NIT tuning carries the descriptor's parameters.
            let Tune::Dvbt(d) = &t.tune else {
                panic!("dvbt expected")
            };
            assert_eq!(d.bandwidth_mhz, Some(8.0));
        }
        assert_eq!(t.services.len(), 2);
        let tv = &t.services[0];
        assert_eq!(tv.pnr, tsid * 100 + 1);
        assert_eq!(tv.name.as_deref(), Some(format!("TV {tsid}").as_str()));
        assert_eq!(
            tv.provider.as_deref(),
            Some(format!("Provider {tsid}").as_str())
        );
        assert_eq!(tv.service_type, Some(0x01));
        assert!(!tv.scrambled);
        assert_eq!((tv.video, tv.audio), (1, 1));
        assert_eq!(tv.lcn, Some(tsid * 10 + 1));
        let radio = &t.services[1];
        assert_eq!(radio.service_type, Some(0x02));
        assert!(radio.scrambled);
        assert_eq!(radio.ca_system_ids, [0x0B00]);
        assert_eq!((radio.video, radio.audio), (0, 1));
        assert_eq!(radio.lcn, Some(tsid * 10 + 2));
    }
    // The announced transponder that never locks is listed, without services.
    let dead = &result.transponders[3];
    assert!(!dead.locked);
    assert_eq!(dead.error.as_deref(), Some("no lock"));
    assert!(dead.services.is_empty());
    assert_eq!(result.services_found(), 6);

    // Progress went out as it happened.
    let mut seen_running = false;
    while let Ok(p) = updates.try_recv() {
        if p.state == ScanState::Running && p.current >= 2 {
            seen_running = true;
        }
    }
    assert!(seen_running, "progress updates");

    // Back on the configured transponder.
    locked(&manager).await;
    let last = backend.tune_log().last().unwrap().clone();
    assert_eq!(last.transponder_khz, 474_000);
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_current_scan_leaves_the_streams_alone() {
    let backend = three_transponders();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter(474.0)).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
        .unwrap();
    locked(&manager).await;
    // Let the plan of the program settle.
    let mut received = Vec::new();
    let settle = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle {
        if let Ok(Ok(chunk)) =
            tokio::time::timeout(Duration::from_millis(100), sub.rx().recv()).await
        {
            received.extend_from_slice(chunk.data());
        }
    }
    received.clear();
    let tunes = backend.tune_log().len();

    manager
        .start_scan("a1", ScanRequest::new(ScanMode::Current))
        .unwrap();
    let mut longest_gap = Duration::ZERO;
    let mut last = Instant::now();
    loop {
        if let Ok(Ok(chunk)) =
            tokio::time::timeout(Duration::from_millis(100), sub.rx().recv()).await
        {
            received.extend_from_slice(chunk.data());
            longest_gap = longest_gap.max(last.elapsed());
            last = Instant::now();
        }
        if manager
            .scan("a1")
            .is_some_and(|p| p.state != ScanState::Running)
        {
            break;
        }
    }
    let result = manager.scan("a1").unwrap();
    assert_eq!(result.state, ScanState::Completed);
    assert_eq!(result.transponders.len(), 1);
    let t = &result.transponders[0];
    assert!(t.locked && t.complete && t.configured, "{t:?}");
    assert_eq!(t.services.len(), 2);
    assert_eq!(t.services[0].name.as_deref(), Some("TV 1"));
    assert_eq!(t.services[0].lcn, Some(11));
    // The transponders the NIT announces are listed, not visited; the tuned one is in use.
    assert_eq!(result.announced.len(), 4);
    let announced: Vec<(u16, Option<&str>)> = result
        .announced
        .iter()
        .map(|a| (a.transport_stream_id, a.in_use_by.as_deref()))
        .collect();
    assert_eq!(
        announced,
        [(1, Some("a1")), (2, None), (3, None), (4, None)]
    );
    assert!(result.announced.iter().all(|a| a.actual));
    assert_eq!(result.announced[1].network_id, NETWORK);
    assert_eq!(
        result.announced[1].network_name.as_deref(),
        Some("Fake net")
    );
    assert!((result.announced[1].tune.frequency_mhz() - 482.0).abs() < 1e-6);
    // No retune, the stream kept flowing without a continuity error.
    assert_eq!(backend.tune_log().len(), tunes);
    assert_eq!(state(&manager), AdapterState::Locked);
    assert!(pids_of(&received).contains(&0x101));
    assert_eq!(cc_errors(&received, 0x101), 0);
    assert_eq!(cc_errors(&received, 0x102), 0);
    assert!(
        longest_gap < Duration::from_millis(300),
        "gap {longest_gap:?}"
    );
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupting_scans_need_permission_and_pause_the_bus() {
    // 482 has no NIT: the scan waits there for the table timeout, long enough to watch.
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(474.0, mpts(1, Some(network()), 40_000)))
                .with_transponder(transponder(482.0, mpts(2, None, 2_000))),
        ],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter(474.0)).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
        .unwrap();
    wait_until("a subscriber", Duration::from_secs(5), || {
        manager.status("a1").unwrap().borrow().subscribers == 1
    })
    .await;
    locked(&manager).await;

    let err = manager
        .start_scan("a1", ScanRequest::new(ScanMode::Nit))
        .unwrap_err();
    assert!(
        matches!(err, ScanError::InUse { subscribers: 1, .. }),
        "{err:?}"
    );
    // `current` never interrupts.
    manager
        .start_scan("a1", ScanRequest::new(ScanMode::Current))
        .unwrap();
    finished(&manager, Duration::from_secs(5)).await;

    let mut request = ScanRequest::new(ScanMode::List);
    request.transponders = vec![dvbt(482.0)];
    request.interrupt = true;
    request.timeout_s = 300;
    manager.start_scan("a1", request).unwrap();
    wait_until("scanning", Duration::from_secs(5), || {
        state(&manager) == AdapterState::Scanning
    })
    .await;
    // While the scan has the device, nothing reaches the stream: no packet of the other
    // transponder (PIDs 0x2xx) ever does.
    let mut during = Vec::new();
    while manager
        .scan("a1")
        .is_some_and(|p| p.state == ScanState::Running)
    {
        if let Ok(Ok(chunk)) =
            tokio::time::timeout(Duration::from_millis(20), sub.rx().recv()).await
        {
            during.extend_from_slice(chunk.data());
        }
    }
    let result = manager.scan("a1").unwrap();
    assert_eq!(result.state, ScanState::Completed);
    assert_eq!(result.transponders[0].transport_stream_id, Some(2));
    assert!(
        !pids_of(&during).iter().any(|p| (0x200..0x300).contains(p)),
        "packets of the scanned transponder reached the bus"
    );
    // Afterwards the stream gets its program again.
    locked(&manager).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut after = Vec::new();
    while !pids_of(&after).contains(&0x101) {
        assert!(Instant::now() < deadline, "the stream did not come back");
        if let Ok(Ok(chunk)) =
            tokio::time::timeout(Duration::from_millis(100), sub.rx().recv()).await
        {
            after.extend_from_slice(chunk.data());
        }
    }
    drop(sub);
    registry.shutdown().await;
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frequencies_without_lock_are_skipped() {
    let backend = three_transponders();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter(474.0)).unwrap();
    locked(&manager).await;
    let mut request = ScanRequest::new(ScanMode::List);
    // 506 MHz is not on the air at all; 498 has a carrier but never locks.
    request.transponders = vec![dvbt(506.0), dvbt(490.0), dvbt(498.0), dvbt(490.0)];
    manager.start_scan("a1", request).unwrap();
    let result = finished(&manager, Duration::from_secs(20)).await;
    assert_eq!(result.state, ScanState::Completed);
    let summary: Vec<(f64, bool)> = result
        .transponders
        .iter()
        .map(|t| (t.tune.frequency_mhz(), t.locked))
        .collect();
    // The repeated 490 is scanned once.
    assert_eq!(summary, [(506.0, false), (490.0, true), (498.0, false)]);
    assert_eq!(result.transponders[1].services.len(), 2);
    assert_eq!(result.transponders[1].origin, TransponderOrigin::List);
    assert_eq!(result.transponders[0].error.as_deref(), Some("no lock"));
    locked(&manager).await;
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_scan_tunes_back() {
    // Transponder 482 has no NIT and a long table timeout: the scan waits there.
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(474.0, mpts(1, Some(network()), 40_000)))
                .with_transponder(transponder(482.0, mpts(2, None, 2_000))),
        ],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter(474.0)).unwrap();
    locked(&manager).await;
    let mut request = ScanRequest::new(ScanMode::List);
    request.transponders = vec![dvbt(482.0), dvbt(490.0)];
    request.timeout_s = 300;
    manager.start_scan("a1", request).unwrap();
    wait_until("the scan on 482", Duration::from_secs(5), || {
        backend
            .tune_log()
            .last()
            .is_some_and(|t| t.transponder_khz == 482_000)
    })
    .await;
    assert!(!manager.cancel_scan("nope"));
    assert!(manager.cancel_scan("a1"));
    let cancelled_at = Instant::now();
    let result = finished(&manager, Duration::from_secs(2)).await;
    assert_eq!(result.state, ScanState::Cancelled);
    assert!(result.finished.is_some());
    assert!(!manager.cancel_scan("a1"), "nothing runs any more");
    // Back on its transponder within the lock timeout (10 units).
    locked(&manager).await;
    assert!(cancelled_at.elapsed() < UNIT * 10 + Duration::from_millis(500));
    assert_eq!(backend.tune_log().last().unwrap().transponder_khz, 474_000);
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_tables_end_at_the_timeout() {
    // Transponder 482 has PAT, PMTs and SDT but no NIT.
    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(474.0, mpts(1, None, 40_000)))
                .with_transponder(transponder(482.0, mpts(2, None, 2_000))),
        ],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager.start(&adapter(474.0)).unwrap();
    locked(&manager).await;

    let mut request = ScanRequest::new(ScanMode::List);
    request.transponders = vec![dvbt(482.0)];
    request.timeout_s = 100;
    let started = Instant::now();
    manager.start_scan("a1", request).unwrap();
    let result = finished(&manager, Duration::from_secs(10)).await;
    assert!(started.elapsed() >= UNIT * 20, "waited for the timeout");
    assert_eq!(result.state, ScanState::Completed);
    let t = &result.transponders[0];
    assert!(t.locked && !t.complete);
    assert_eq!(t.services.len(), 2, "what arrived is kept");
    assert!(t.error.as_deref().unwrap().contains("NIT"), "{t:?}");

    // `current` on a transponder without NIT also ends at the timeout.
    let mut request = ScanRequest::new(ScanMode::Current);
    request.timeout_s = 100;
    locked(&manager).await;
    manager.start_scan("a1", request).unwrap();
    let result = finished(&manager, Duration::from_secs(10)).await;
    assert_eq!(result.state, ScanState::Completed);
    assert!(!result.transponders[0].complete);
    assert_eq!(result.transponders[0].services.len(), 2);

    // Bad requests.
    assert!(matches!(
        manager.start_scan("a1", ScanRequest::new(ScanMode::List)),
        Err(ScanError::Invalid(_))
    ));
    let mut zero = ScanRequest::new(ScanMode::Current);
    zero.timeout_s = 0;
    assert!(matches!(
        manager.start_scan("a1", zero),
        Err(ScanError::Invalid(_))
    ));
    assert_eq!(
        manager.start_scan("a9", ScanRequest::new(ScanMode::Current)),
        Err(ScanError::Unknown("a9".to_owned()))
    );
    manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_without_a_device_fails() {
    let backend = FakeBackend::new(Scenario::default());
    let manager = AdapterManager::new(Arc::new(backend), options());
    manager.start(&adapter(474.0)).unwrap();
    wait_until("no device", Duration::from_secs(5), || {
        state(&manager) == AdapterState::NoDevice
    })
    .await;
    manager
        .start_scan("a1", ScanRequest::new(ScanMode::Nit))
        .unwrap();
    let result = finished(&manager, Duration::from_secs(5)).await;
    assert_eq!(result.state, ScanState::Failed);
    assert!(result.error.as_deref().unwrap().contains("not open"));
    manager.shutdown().await;
}

/// A scan through a Unicable LNB: every transponder sends its own channel change command
/// and the frontend stays on the user band.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_through_unicable_sends_a_command_per_transponder() {
    use gammity_dvb::SecStep;

    let backend = FakeBackend::new(Scenario {
        cams: Vec::new(),
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(10744.0, mpts(1, None, 40_000)))
                .with_transponder(transponder(11778.0, mpts(2, None, 2_000))),
        ],
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let adapter: Adapter = serde_json::from_value(serde_json::json!({
        "id": "a1",
        "adapter": 0,
        "tune": { "system": "dvbs2", "frequency_mhz": 10744, "polarization": "h",
                  "symbol_rate": 27500 },
        "lnb": { "unicable": { "version": 2, "scr": 3, "frequency_mhz": 1400, "position": 5 } },
        "relock_grace_s": 60,
    }))
    .unwrap();
    manager.start(&adapter).unwrap();
    locked(&manager).await;
    backend.clear_log();

    let mut request = scan_request(ScanMode::List);
    request.transponders = ["10744:h", "11778:v"]
        .iter()
        .map(|t| {
            let (f, p) = t.split_once(':').unwrap();
            serde_json::from_value(serde_json::json!({
                "system": "dvbs2", "frequency_mhz": f.parse::<f64>().unwrap(),
                "polarization": p, "symbol_rate": 27500
            }))
            .unwrap()
        })
        .collect();
    manager.start_scan("a1", request).unwrap();
    let result = finished(&manager, Duration::from_secs(20)).await;
    assert_eq!(result.state, ScanState::Completed);
    assert!(result.transponders.iter().all(|t| t.locked));

    let commands: Vec<Vec<u8>> = backend
        .sec_log()
        .into_iter()
        .filter_map(|(_, step)| match step {
            SecStep::Command(c) => Some(c.as_bytes().to_vec()),
            _ => None,
        })
        .collect();
    // EN 50607, user band 3 (index 2), position 5 (index 4):
    // 10744 H low band: IF 994, T 894 = 0x37E -> d1 = 2 << 3 | 3, d3 = 4 << 2 | 2 | 0.
    // 11778 V high band: IF 1178, T 1078 = 0x436 -> d1 = 2 << 3 | 4, d3 = 4 << 2 | 0 | 1.
    assert!(
        commands.contains(&vec![0x70, 0x13, 0x7E, 0x12]),
        "{commands:02X?}"
    );
    assert!(
        commands.contains(&vec![0x70, 0x14, 0x36, 0x11]),
        "{commands:02X?}"
    );
    manager.shutdown().await;
}
