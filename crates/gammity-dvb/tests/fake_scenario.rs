//! The fake backend driven the way the binary will: a scenario file plus `.ts` files on disk,
//! an adapter from the config, the SEC sequence, a tune, a filter plan and the replayed DVR.

#![allow(clippy::unwrap_used)]

use std::{path::PathBuf, sync::atomic::AtomicBool, time::Duration};

use gammity_config::model::Adapter;
use gammity_dvb::{
    DeviceRef, FilterPlan, SecStep, TunerBackend, Voltage,
    backend::fake::FakeBackend,
    diseqc::run_sequence,
    prepare,
    testing::{TsSpec, build_ts, pids_of},
    time::SystemClock,
};

/// A scratch directory that removes itself.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-dvb-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn a_scenario_file_replays_a_ts_file_through_the_filter_plan() {
    let dir = TempDir::new("scenario");
    // Two transponders, each with its own stream; the second path is relative to the scenario.
    std::fs::write(
        dir.0.join("one.ts"),
        build_ts(&TsSpec::new(&[0x100, 0x101, 0x102, 0x11], 400, 20_000_000)),
    )
    .unwrap();
    std::fs::create_dir_all(dir.0.join("streams")).unwrap();
    std::fs::write(
        dir.0.join("streams/two.ts"),
        build_ts(&TsSpec::new(&[0x200, 0x201], 400, 20_000_000)),
    )
    .unwrap();
    std::fs::write(
        dir.0.join("scenario.json"),
        r#"{ "devices": [{
              "adapter": 0, "name": "Fake S2",
              "transponders": [
                { "frequency_mhz": 11778, "polarization": "v", "file": "one.ts",
                  "lock_after_ms": 20,
                  "signal": { "signal_dbm": -41.0, "snr_db": 14.5 } },
                { "frequency_mhz": 12012, "polarization": "h", "file": "streams/two.ts" }
              ] }] }"#,
    )
    .unwrap();

    let backend = FakeBackend::from_file(&dir.0.join("scenario.json")).unwrap();
    assert_eq!(backend.probe().len(), 1);
    let mut tuner = backend
        .open(&DeviceRef {
            adapter: 0,
            frontend: 0,
        })
        .unwrap();

    // The satellite sequence of the config, run on the real clock (short waits only).
    let adapter: Adapter = serde_json::from_str(
        r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
             "polarization": "v", "symbol_rate": 27500 }, "lnb": { "tone": "off" } }"#,
    )
    .unwrap();
    let prepared = prepare(&adapter).unwrap();
    let steps = prepared.sec_sequence(false);
    assert_eq!(steps[1], SecStep::Voltage(Voltage::V13));
    run_sequence(
        tuner.as_mut(),
        &steps,
        &SystemClock::new(),
        &AtomicBool::new(false),
    )
    .unwrap();
    tuner.tune(&prepared.props).unwrap();

    // Lock arrives after the scripted 20 ms.
    let mut locked = false;
    for _ in 0..100 {
        if tuner.status().unwrap().lock {
            locked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(locked);
    assert_eq!(tuner.signal().unwrap().snr_db, Some(14.5));

    // Three PIDs of four reach the DVR.
    tuner
        .apply_filters(&FilterPlan::from_pids([0x100, 0x102, 0x11]))
        .unwrap();
    let mut reader = tuner.ts_reader().unwrap();
    let mut buf = vec![0u8; 32 * 1024];
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read(&mut buf))
        .await
        .expect("data arrives")
        .unwrap();
    assert!(n >= 188 && n % 188 == 0);
    let pids = pids_of(&buf[..n]);
    assert!(
        pids.iter().all(|p| [0x100, 0x102, 0x11].contains(p)),
        "{pids:?}"
    );

    // Retuning to the other transponder (horizontal, 12012) replays the second file.
    let second: Adapter = serde_json::from_str(
        r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 12012,
             "polarization": "h", "symbol_rate": 27500 } }"#,
    )
    .unwrap();
    tuner.tune(&prepare(&second).unwrap().props).unwrap();
    tuner.apply_filters(&FilterPlan::WholeTs).unwrap();
    let mut saw_second = false;
    for _ in 0..50 {
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read(&mut buf))
            .await
            .expect("data arrives")
            .unwrap();
        if pids_of(&buf[..n])
            .iter()
            .any(|p| *p == 0x200 || *p == 0x201)
        {
            saw_second = true;
            break;
        }
    }
    assert!(saw_second);

    // What the adapter did is on record.
    assert_eq!(backend.tune_log().len(), 2);
    assert_eq!(backend.filter_log().len(), 2);
    assert!(
        backend
            .sec_log()
            .iter()
            .any(|(_, s)| *s == SecStep::Voltage(Voltage::V13))
    );
}

#[test]
fn a_missing_scenario_or_stream_is_an_error() {
    let missing = std::env::temp_dir().join("gammity-dvb-does-not-exist.json");
    assert!(FakeBackend::from_file(&missing).is_err());

    let dir = TempDir::new("missing-ts");
    std::fs::write(
        dir.0.join("scenario.json"),
        r#"{ "devices": [{ "transponders": [{ "frequency_mhz": 11778, "file": "gone.ts" }] }] }"#,
    )
    .unwrap();
    let backend = FakeBackend::from_file(&dir.0.join("scenario.json")).unwrap();
    let mut tuner = backend
        .open(&DeviceRef {
            adapter: 0,
            frontend: 0,
        })
        .unwrap();
    let adapter: Adapter = serde_json::from_str(
        r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
             "polarization": "v", "symbol_rate": 27500 } }"#,
    )
    .unwrap();
    // The tune itself reports the unreadable stream file.
    let err = tuner.tune(&prepare(&adapter).unwrap().props).unwrap_err();
    assert!(err.to_string().contains("gone.ts"), "{err}");
}
