//! A `satip` adapter in the adapter manager against the fake SAT>IP server: lock and signal,
//! the PID plan of the streams reaching the server, a scan of the services of the fixture,
//! a refused tune showing the server's reason, and recovery from a lost session.
//! Seconds of the config last 10 ms here (`time_unit`).

#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_config::model::Adapter;
use gammity_core::{Demand, SourceRegistry, TaskTracker};
use gammity_dvb::{
    AdapterManager, AdapterState, ManagerOptions, ManualClock, ScanMode, ScanRequest, ScanState,
    backend::{
        fake::{FakeBackend, Scenario},
        satip::fake_server::{FakeSatipConfig, FakeSatipServer, ServedPids},
    },
    testing::{MptsSpec, ProgramSpec, build_mpts, pids_of},
};

const UNIT: Duration = Duration::from_millis(10);

fn mpts() -> Vec<u8> {
    let mut spec = MptsSpec::new(vec![
        ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]),
        ProgramSpec::new(102, 0x200, &[(0x1B, 0x201), (0x0F, 0x202)]),
    ]);
    spec.packets = 30_000;
    spec.bitrate_bps = 8_000_000;
    build_mpts(&spec)
}

fn adapter(port: u16, transport: &str) -> Adapter {
    serde_json::from_value(serde_json::json!({
        "id": "a1",
        "type": "satip",
        "satip": { "host": "127.0.0.1", "port": port, "transport": transport },
        "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v",
                  "symbol_rate": 27500 },
        // The server drives the LNB: these are ignored (and warned about by validation).
        "lnb": { "type": "universal" },
        "diseqc": { "committed": 2, "tone_burst": "a" },
        "relock_grace_s": 60,
        // A slow machine must not turn a late first report into a retune.
        "lock_timeout_s": 600,
    }))
    .unwrap()
}

fn manager() -> AdapterManager {
    AdapterManager::new(
        // No local device is involved: the backend is never opened for a satip adapter.
        Arc::new(FakeBackend::new(Scenario {
            cams: Vec::new(),
            devices: Vec::new(),
        })),
        ManagerOptions {
            time_unit: UNIT,
            sleeper: Arc::new(ManualClock::new()),
            ..ManagerOptions::default()
        },
    )
}

async fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn state(m: &AdapterManager) -> AdapterState {
    m.status("a1").unwrap().borrow().state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_satip_adapter_locks_and_serves_the_pids_of_its_streams() {
    for transport in ["udp", "tcp"] {
        let server = FakeSatipServer::start(FakeSatipConfig::new(mpts()))
            .await
            .unwrap();
        let manager = manager();
        manager.start(&adapter(server.port(), transport)).unwrap();
        let registry = SourceRegistry::new(TaskTracker::new());
        let mut sub = registry
            .subscribe(&manager.source_factory_for("a1"), Demand::programs([101]))
            .unwrap();

        wait_until("lock", Duration::from_secs(10), || {
            state(&manager) == AdapterState::Locked
        })
        .await;
        // No SEC sequence, no intermediate frequency: the transponder as configured.
        assert_eq!(
            server.tunes(),
            ["src=1&freq=11778&pol=v&msys=dvbs2&sr=27500"],
            "{transport}"
        );
        let status = manager.status("a1").unwrap().borrow().clone();
        let signal = status.signal.unwrap();
        assert!(signal.lock);
        assert_eq!(signal.signal_pct, Some(78.0));
        assert_eq!(signal.snr_db, None, "SAT>IP reports no dB");

        // The bus only carries what the plan asked for, and the server was asked for it.
        let wanted: BTreeSet<u16> = [
            0x00, 0x01, 0x10, 0x11, 0x12, 0x14, 0x100, 0x200, 0x101, 0x102,
        ]
        .into_iter()
        .collect();
        wait_until("the plan at the server", Duration::from_secs(10), || {
            matches!(server.served_pids(), Some(ServedPids::List(p)) if p.contains(&0x101) && !p.contains(&0x201) && p.is_subset(&wanted))
        })
        .await;
        let mut seen = BTreeSet::new();
        for _ in 0..40 {
            let chunk = tokio::time::timeout(Duration::from_secs(5), sub.rx().recv())
                .await
                .unwrap()
                .unwrap();
            seen.extend(pids_of(chunk.data()));
        }
        assert!(seen.contains(&0x101) && seen.contains(&0x0), "{seen:x?}");
        assert!(!seen.contains(&0x201), "{seen:x?}");

        // The subscriber leaves: nothing but the SI is kept (or nothing at all).
        drop(sub);
        wait_until("an idle plan", Duration::from_secs(10), || {
            match server.served_pids() {
                Some(ServedPids::List(p)) => !p.contains(&0x101),
                _ => false,
            }
        })
        .await;
        assert!(manager.shutdown().await.hung.is_empty());
        wait_until("the teardown", Duration::from_secs(3), || {
            server.sessions() == 0
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_of_the_current_transponder_finds_the_services_of_the_fixture() {
    let server = FakeSatipServer::start(FakeSatipConfig::new(mpts()))
        .await
        .unwrap();
    let manager = manager();
    manager.start(&adapter(server.port(), "udp")).unwrap();
    wait_until("lock", Duration::from_secs(10), || {
        state(&manager) == AdapterState::Locked
    })
    .await;
    let mut request = ScanRequest::new(ScanMode::Current);
    request.timeout_s = 300;
    manager.start_scan("a1", request).unwrap();
    let start = Instant::now();
    let result = loop {
        if let Some(p) = manager.scan("a1")
            && p.state != ScanState::Running
        {
            break p;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "scan never ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(result.state, ScanState::Completed);
    let t = &result.transponders[0];
    assert!(t.locked && t.configured, "{t:?}");
    let mut pnrs: Vec<u16> = t.services.iter().map(|s| s.pnr).collect();
    pnrs.sort_unstable();
    assert_eq!(pnrs, [101, 102]);

    // A listed transponder is a retune on the same session, and back.
    let other: gammity_config::model::Tune = serde_json::from_value(serde_json::json!({
        "system": "dvbs2", "frequency_mhz": 12188, "polarization": "h", "symbol_rate": 27500,
    }))
    .unwrap();
    let mut request = ScanRequest::new(ScanMode::List);
    request.transponders = vec![other];
    request.interrupt = true;
    request.timeout_s = 300;
    manager.start_scan("a1", request).unwrap();
    let start = Instant::now();
    loop {
        if manager.scan("a1").is_some_and(|p| {
            p.state != ScanState::Running
                && p.transponders
                    .iter()
                    .any(|t| format!("{:?}", t.tune).contains("12188"))
        }) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "scan never ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_until(
        "back on the configured transponder",
        Duration::from_secs(10),
        || {
            state(&manager) == AdapterState::Locked
                && server
                    .current_query()
                    .is_some_and(|q| q.contains("freq=11778"))
        },
    )
    .await;
    let tunes = server.tunes();
    assert!(
        tunes.iter().any(|q| q.contains("freq=12188&pol=h")),
        "{tunes:?}"
    );
    assert_eq!(
        server.requests_of("SETUP").len(),
        1,
        "one session throughout"
    );
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_tune_shows_the_reason_of_the_server_and_recovers() {
    let mut config = FakeSatipConfig::new(mpts());
    config.refuse_tune = Some((503, "Service Unavailable".to_owned()));
    let server = FakeSatipServer::start(config).await.unwrap();
    let manager = manager();
    manager.start(&adapter(server.port(), "udp")).unwrap();
    wait_until("the error", Duration::from_secs(10), || {
        let s = manager.status("a1").unwrap().borrow().clone();
        s.state == AdapterState::Error
            && s.error
                .as_deref()
                .is_some_and(|e| e.contains("503 Service Unavailable"))
    })
    .await;
    server.refuse_tunes(None);
    wait_until(
        "lock after the refusal ends",
        Duration::from_secs(20),
        || state(&manager) == AdapterState::Locked,
    )
    .await;
    assert!(manager.status("a1").unwrap().borrow().restarts >= 1);
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_session_is_set_up_again_with_the_same_wishes() {
    let server = FakeSatipServer::start(FakeSatipConfig::new(mpts()))
        .await
        .unwrap();
    let manager = manager();
    manager.start(&adapter(server.port(), "udp")).unwrap();
    let registry = SourceRegistry::new(TaskTracker::new());
    let mut sub = registry
        .subscribe(&manager.source_factory_for("a1"), Demand::programs([102]))
        .unwrap();
    wait_until("lock", Duration::from_secs(10), || {
        state(&manager) == AdapterState::Locked
    })
    .await;
    wait_until(
        "the plan",
        Duration::from_secs(10),
        || matches!(server.served_pids(), Some(ServedPids::List(p)) if p.contains(&0x201)),
    )
    .await;

    server.drop_connections();
    wait_until("a restart", Duration::from_secs(10), || {
        manager.status("a1").unwrap().borrow().restarts >= 1
    })
    .await;
    wait_until("lock again", Duration::from_secs(20), || {
        state(&manager) == AdapterState::Locked
            && matches!(server.served_pids(), Some(ServedPids::List(p)) if p.contains(&0x201))
    })
    .await;
    assert_eq!(server.requests_of("SETUP").len(), 2);
    // The stream gets data again.
    let mut seen = BTreeSet::new();
    let start = Instant::now();
    while !seen.contains(&0x201) {
        assert!(start.elapsed() < Duration::from_secs(10), "{seen:x?}");
        if let Ok(Ok(chunk)) =
            tokio::time::timeout(Duration::from_millis(200), sub.rx().recv()).await
        {
            seen.extend(pids_of(chunk.data()));
        }
    }
    assert!(manager.shutdown().await.hung.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_server_is_an_error_state_that_keeps_trying() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let manager = manager();
    manager.start(&adapter(port, "udp")).unwrap();
    wait_until("the error", Duration::from_secs(10), || {
        let s = manager.status("a1").unwrap().borrow().clone();
        s.state == AdapterState::Error
            && s.error
                .as_deref()
                .is_some_and(|e| e.contains("cannot connect to the SAT>IP server"))
    })
    .await;
    // The server appears: the adapter finds it.
    let server = FakeSatipServer::start_on(
        std::net::IpAddr::from([127, 0, 0, 1]),
        port,
        FakeSatipConfig::new(mpts()),
    )
    .await
    .unwrap();
    wait_until("lock", Duration::from_secs(40), || {
        state(&manager) == AdapterState::Locked
    })
    .await;
    drop(server);
    assert!(manager.shutdown().await.hung.is_empty());
}
