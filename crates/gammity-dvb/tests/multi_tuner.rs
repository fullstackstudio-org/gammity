//! Adapters on multi-tuner cards (a headend with octa DVB-C/T2 PCIe cards): every adapter of a
//! card shares the card's sysfs path, so `device_path` alone does not say which tuner an
//! adapter is. These run the manager on the fake backend, which refuses a second open of a
//! frontend with `EBUSY` like the kernel.

#![allow(clippy::unwrap_used)]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_config::model::Adapter;
use gammity_dvb::{
    AdapterManager, AdapterState, DeviceRef, ManagerOptions, ManualClock,
    backend::fake::{DeviceScript, FakeBackend, FakeEvent, Scenario, TransponderScript},
    testing::{MptsSpec, ProgramSpec, build_mpts},
};

const UNIT: Duration = Duration::from_millis(10);
const CARD_A: &str = "/sys/devices/pci0000:00/0000:00:1c.0/0000:01:00.0";
const CARD_B: &str = "/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0";

fn options() -> ManagerOptions {
    ManagerOptions {
        time_unit: UNIT,
        sleeper: Arc::new(ManualClock::new()),
        ..ManagerOptions::default()
    }
}

fn mpts() -> Vec<u8> {
    let mut spec = MptsSpec::new(vec![ProgramSpec::new(101, 0x100, &[(0x1B, 0x101)])]);
    spec.packets = 20_000;
    spec.bitrate_bps = 8_000_000;
    build_mpts(&spec)
}

/// Two octa cards: adapters 0..7 on card A, 8..15 on card B, frontend 0 each, every one tuned
/// to 346 MHz.
fn headend() -> FakeBackend {
    let data = mpts();
    let devices = (0..16u32)
        .map(|n| {
            let mut t = TransponderScript::new(346.0).with_data(data.clone());
            t.bitrate_bps = Some(8_000_000);
            let mut d = DeviceScript::new(n, 0).with_transponder(t);
            d.name = "Silicon Labs Si2183".to_owned();
            d.device_path = Some(if n < 8 { CARD_A } else { CARD_B }.to_owned());
            d
        })
        .collect();
    FakeBackend::new(Scenario {
        devices,
        cams: Vec::new(),
    })
}

#[allow(clippy::needless_pass_by_value)]
fn dvbc(id: &str, extra: serde_json::Value) -> Adapter {
    let mut v = serde_json::json!({
        "id": id,
        "tune": { "system": "dvbc", "frequency_mhz": 346, "symbol_rate": 6875 }
    });
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    serde_json::from_value(v).unwrap()
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn state(m: &AdapterManager, id: &str) -> (AdapterState, Option<String>) {
    let s = m.status(id).unwrap().borrow().clone();
    (s.state, s.error)
}

fn opened(backend: &FakeBackend) -> Vec<u32> {
    let mut v: Vec<u32> = backend
        .log()
        .into_iter()
        .filter(|e| e.event == FakeEvent::Open)
        .map(|e| e.device.adapter)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The production bug: the dashboard wrote `device_path` (the card) and the adapter number of
/// the tuner that was picked. Adapter 1 of card A and adapter 10 of card B then opened the
/// first adapter of their card, which other adapters had: EBUSY in a loop. Now the configured
/// number picks the adapter of the card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_path_with_an_adapter_number_opens_that_adapter() {
    let backend = headend();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    let adapters = [
        dvbc("c0", serde_json::json!({ "adapter": 0 })),
        dvbc(
            "c1",
            serde_json::json!({ "adapter": 1, "device_path": CARD_A }),
        ),
        dvbc("c8", serde_json::json!({ "adapter": 8 })),
        dvbc(
            "c10",
            serde_json::json!({ "adapter": 10, "device_path": CARD_B }),
        ),
    ];
    manager.start_all(&adapters).unwrap();
    for id in ["c0", "c1", "c8", "c10"] {
        wait_until(&format!("{id} locked"), || {
            state(&manager, id).0 == AdapterState::Locked
        })
        .await;
    }
    assert_eq!(opened(&backend), vec![0, 1, 8, 10]);

    let devices = manager.devices();
    let used = |n: u32| {
        devices
            .iter()
            .find(|d| d.info.device.adapter == n)
            .unwrap()
            .used_by
            .clone()
    };
    assert_eq!(used(1).as_deref(), Some("c1"));
    assert_eq!(used(10).as_deref(), Some("c10"));
    // Before, every frontend of card B showed as used by c10.
    assert_eq!(used(11), None);
    let ten = devices
        .iter()
        .find(|d| d.info.device.adapter == 10)
        .unwrap();
    assert_eq!(ten.device_index, Some(2));
    assert_eq!(ten.card_adapters, 8);
    manager.shutdown().await;
}

/// `device_index` names the adapter of the card whatever number it got at boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_index_picks_the_adapter_of_the_card() {
    let backend = headend();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager
        .start_all(&[dvbc(
            "c13",
            serde_json::json!({ "device_path": CARD_B, "device_index": 5 }),
        )])
        .unwrap();
    wait_until("c13 locked", || {
        state(&manager, "c13").0 == AdapterState::Locked
    })
    .await;
    assert_eq!(opened(&backend), vec![13]);
    manager.shutdown().await;
}

/// A card path with a number that is not on the card does not open some other tuner: the
/// adapter reports why and names the candidates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ambiguous_card_path_is_an_error_not_another_tuner() {
    let backend = headend();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager
        .start_all(&[dvbc("lost", serde_json::json!({ "device_path": CARD_B }))])
        .unwrap();
    wait_until("the error", || {
        state(&manager, "lost").0 == AdapterState::Error
    })
    .await;
    let (_, error) = state(&manager, "lost");
    let error = error.unwrap();
    assert!(
        error.contains("adapter 8, 9, 10, 11, 12, 13, 14, 15"),
        "{error}"
    );
    assert!(error.contains("device_index"), "{error}");
    tokio::time::sleep(UNIT * 20).await;
    assert!(opened(&backend).is_empty(), "nothing may be opened");
    manager.shutdown().await;
}

/// Two adapters on one frontend: the second says which adapter has it, does not touch the
/// device and backs off instead of retrying every second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frontend_taken_by_another_adapter_is_reported_by_name() {
    let backend = headend();
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager
        .start_all(&[dvbc("first", serde_json::json!({ "adapter": 9 }))])
        .unwrap();
    wait_until("first locked", || {
        state(&manager, "first").0 == AdapterState::Locked
    })
    .await;
    manager
        .start_all(&[dvbc(
            "second",
            serde_json::json!({ "device_path": CARD_B, "device_index": 1 }),
        )])
        .unwrap();
    wait_until("the busy error", || {
        state(&manager, "second").0 == AdapterState::Error
    })
    .await;
    let error = state(&manager, "second").1.unwrap();
    assert_eq!(error, "adapter9/frontend0 is in use by adapter first");
    let opens = || {
        backend
            .log()
            .into_iter()
            .filter(|e| e.event == FakeEvent::Open)
            .count()
    };
    let before = opens();
    // Backoff: at least five configured seconds before the next attempt.
    tokio::time::sleep(UNIT * 30).await;
    assert_eq!(opens(), before);
    let restarts = manager.status("second").unwrap().borrow().restarts;
    assert_eq!(restarts, 0);

    let devices = manager.devices();
    let nine = devices.iter().find(|d| d.info.device.adapter == 9).unwrap();
    assert_eq!(nine.used_by.as_deref(), Some("first"));
    assert_eq!(nine.also_wanted_by, vec!["second".to_owned()]);
    manager.shutdown().await;
}

/// A frontend another program holds: `EBUSY` from the kernel, reported with who has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frontend_held_by_another_process_names_it() {
    let mut device = DeviceScript::new(3, 0).with_transponder(TransponderScript::new(346.0));
    device.held_by = Some("tvheadend (4242)".to_owned());
    let backend = FakeBackend::new(Scenario {
        devices: vec![device],
        cams: Vec::new(),
    });
    let manager = AdapterManager::new(Arc::new(backend.clone()), options());
    manager
        .start_all(&[dvbc("c3", serde_json::json!({ "adapter": 3 }))])
        .unwrap();
    wait_until("the busy error", || {
        state(&manager, "c3").0 == AdapterState::Error
    })
    .await;
    let error = state(&manager, "c3").1.unwrap();
    assert_eq!(
        error,
        "adapter3/frontend0 is in use by another process: tvheadend (4242) (EBUSY)"
    );
    let devices = manager.devices();
    assert_eq!(devices[0].held_by, vec!["tvheadend (4242)".to_owned()]);
    assert_eq!(
        devices[0].info.device,
        DeviceRef {
            adapter: 3,
            frontend: 0
        }
    );
    manager.shutdown().await;
}
