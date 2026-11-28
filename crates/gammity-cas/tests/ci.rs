//! DVB-CI end to end on the fake DVB backend with [`FakeCam`]: the adapter manager with the
//! [`CiService`] as CA hook factory, a CAM in the slot of adapter 0, programs that inputs
//! want descrambled. Seconds of the config last 10 ms (`time_unit`), the EN 50221 timers run
//! in real time.

#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    clippy::chunks_exact_to_as_chunks
)]

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use gammity_cas::{
    DescrambleState, DescrambleStats,
    ci::{
        CiProgramSpec, CiService, FakeCamFactory, FakeCamHandle,
        codec::{CMD_OK_DESCRAMBLING, CaPmt, ListManagement},
        fake_scramble,
    },
};
use gammity_config::{diff::AdapterChange, model::Adapter};
use gammity_core::{Demand, SourceRegistry, TaskTracker};
use gammity_dvb::{
    AdapterManager, CiProgramState, CiState, ManagerOptions, ManualClock,
    backend::fake::{CamScript, DeviceScript, FakeBackend, Scenario, TransponderScript},
    testing::{MptsSpec, ProgramSpec, build_mpts},
};

const UNIT: Duration = Duration::from_millis(10);

fn adapter(frequency: u32, ci: serde_json::Value) -> Adapter {
    serde_json::from_value(serde_json::json!({
        "id": "a1",
        "tune": { "system": "dvbt2", "frequency_mhz": frequency, "bandwidth_mhz": 8 },
        "ci": ci
    }))
    .unwrap()
}

fn programs(version: u8) -> Vec<ProgramSpec> {
    let mut list = vec![
        ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]),
        ProgramSpec::new(102, 0x200, &[(0x1B, 0x201)]),
        ProgramSpec::new(103, 0x300, &[(0x1B, 0x301)]),
    ];
    for (i, p) in list.iter_mut().enumerate() {
        p.ecm = vec![(0x0B00, 0x1F0 + u16::try_from(i).unwrap())];
        p.version = version;
    }
    list
}

/// Three scrambled programs; with `version_change` the second half carries PMT version 1.
fn scrambled_mpts(version_change: bool) -> Vec<u8> {
    let build = |version| {
        let mut spec = MptsSpec::new(programs(version));
        spec.packets = 6_000;
        spec.psi_every = 50;
        spec.bitrate_bps = 8_000_000;
        build_mpts(&spec)
    };
    let mut data = build(0);
    if version_change {
        data.extend(build(1));
    }
    for packet in data.chunks_exact_mut(188) {
        let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
        if [0x101, 0x102, 0x201, 0x301].contains(&pid) {
            fake_scramble(packet);
        }
    }
    data
}

fn transponder(frequency: f64, data: Vec<u8>) -> TransponderScript {
    let mut t = TransponderScript::new(frequency).with_data(data);
    t.bitrate_bps = Some(8_000_000);
    t
}

struct Rig {
    manager: AdapterManager,
    registry: SourceRegistry,
    cams: Arc<FakeCamFactory>,
    service: CiService,
}

fn rig(cam: CamScript, version_change: bool) -> Rig {
    let backend = FakeBackend::new(Scenario {
        devices: vec![
            DeviceScript::new(0, 0)
                .with_transponder(transponder(498.0, scrambled_mpts(version_change)))
                .with_transponder(transponder(506.0, scrambled_mpts(false))),
        ],
        cams: vec![cam],
    });
    let cams = Arc::new(FakeCamFactory::new());
    backend.set_ca_factory(Arc::clone(&cams) as _);
    let service = CiService::new();
    let manager = AdapterManager::new(
        Arc::new(backend),
        ManagerOptions {
            time_unit: UNIT,
            sleeper: Arc::new(ManualClock::new()),
            ca_hooks: Arc::new(service.clone()),
            ..ManagerOptions::default()
        },
    );
    Rig {
        manager,
        registry: SourceRegistry::new(TaskTracker::new()),
        cams,
        service,
    }
}

fn want(service: &CiService, pnrs: &[u16]) -> Vec<Arc<DescrambleStats>> {
    let stats: Vec<Arc<DescrambleStats>> = pnrs
        .iter()
        .map(|_| Arc::new(DescrambleStats::new()))
        .collect();
    let specs = pnrs
        .iter()
        .zip(&stats)
        .map(|(pnr, stats)| CiProgramSpec {
            pnr: *pnr,
            stats: Arc::clone(stats),
        })
        .collect();
    service.set_programs(HashMap::from([("a1".to_owned(), specs)]));
    stats
}

async fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn cam(rig: &Rig) -> FakeCamHandle {
    let mut found = None;
    wait_until("the CAM to be opened", Duration::from_secs(5), || {
        found = rig.cams.cam(0, 0);
        found.is_some()
    })
    .await;
    found.unwrap()
}

fn shape(pmts: &[CaPmt]) -> Vec<(ListManagement, u16)> {
    pmts.iter().map(|p| (p.list, p.pnr)).collect()
}

fn ci_status(rig: &Rig) -> Option<gammity_dvb::CiStatus> {
    rig.manager.status("a1").unwrap().borrow().ci.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cam_gets_the_ci_programs_then_add_update_and_a_new_list_after_a_retune() {
    let rig = rig(CamScript::default(), true);
    let stats = want(&rig.service, &[101, 102]);
    rig.manager
        .start(&adapter(498, serde_json::json!({ "ca_delay_s": 5 })))
        .unwrap();
    let factory = rig.manager.source_factory_for("a1");
    let _one = rig
        .registry
        .subscribe(&factory, Demand::programs([101]))
        .unwrap();
    let _two = rig
        .registry
        .subscribe(&factory, Demand::programs([102]))
        .unwrap();
    // A demanded program without a ci input is no business of the CAM.
    let _other = rig
        .registry
        .subscribe(&factory, Demand::programs([103]))
        .unwrap();
    let cam = cam(&rig).await;

    wait_until("the first list", Duration::from_secs(10), || {
        cam.ca_pmts().len() >= 2
    })
    .await;
    let first = cam.ca_pmts();
    assert_eq!(
        shape(&first[..2]),
        [(ListManagement::First, 101), (ListManagement::Last, 102)]
    );
    assert!(first.iter().all(|p| p.cmd == Some(CMD_OK_DESCRAMBLING)));
    assert_eq!(first[0].pids, [0x101, 0x102]);
    assert_eq!(first[0].caids, [0x0B00]);
    wait_until("descrambling states", Duration::from_secs(5), || {
        stats
            .iter()
            .all(|s| s.state() == DescrambleState::Descrambling)
    })
    .await;
    let status = ci_status(&rig).unwrap();
    assert_eq!(status.state, CiState::Ready);
    assert_eq!(status.module.as_deref(), Some("Fake CAM"));
    assert_eq!(status.caids, [0x0B00]);

    // A third program gets a ci input: `add`.
    cam.clear_ca_pmts();
    let stats3 = want(&rig.service, &[101, 102, 103]);
    wait_until("add 103", Duration::from_secs(5), || {
        cam.ca_pmts()
            .iter()
            .any(|p| (p.list, p.pnr) == (ListManagement::Add, 103))
    })
    .await;
    wait_until("103 descrambling", Duration::from_secs(5), || {
        stats3[2].state() == DescrambleState::Descrambling
    })
    .await;

    // The recording switches to PMT version 1 halfway: `update`.
    wait_until("an update", Duration::from_secs(15), || {
        cam.ca_pmts()
            .iter()
            .any(|p| p.list == ListManagement::Update && p.version == 1)
    })
    .await;

    // A retune: one new list with every program.
    cam.clear_ca_pmts();
    rig.manager
        .apply(
            "a1",
            AdapterChange::Retune,
            Some(&adapter(506, serde_json::json!({ "ca_delay_s": 5 }))),
        )
        .await
        .unwrap();
    wait_until("the list after the retune", Duration::from_secs(10), || {
        cam.ca_pmts().len() >= 3
    })
    .await;
    assert_eq!(
        shape(&cam.ca_pmts()[..3]),
        [
            (ListManagement::First, 101),
            (ListManagement::More, 102),
            (ListManagement::Last, 103)
        ]
    );
    rig.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_services_leaves_the_rest_with_ci_limit() {
    let rig = rig(CamScript::default(), false);
    let stats = want(&rig.service, &[101, 102, 103]);
    rig.manager
        .start(&adapter(498, serde_json::json!({ "max_services": 2 })))
        .unwrap();
    let factory = rig.manager.source_factory_for("a1");
    let _all = rig
        .registry
        .subscribe(&factory, Demand::programs([101, 102, 103]))
        .unwrap();
    let cam = cam(&rig).await;
    wait_until("ci_limit", Duration::from_secs(10), || {
        stats[2].state() == DescrambleState::CiLimit
            && stats[0].state() == DescrambleState::Descrambling
            && stats[1].state() == DescrambleState::Descrambling
    })
    .await;
    assert_eq!(cam.active_programs(), [101, 102]);
    assert!(cam.ca_pmts().iter().all(|p| p.pnr != 103));
    let status = ci_status(&rig).unwrap();
    assert_eq!(
        status
            .programs
            .iter()
            .map(|p| (p.pnr, p.state))
            .collect::<Vec<_>>(),
        [
            (101, CiProgramState::Descrambling),
            (102, CiProgramState::Descrambling),
            (103, CiProgramState::Limit)
        ]
    );
    rig.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ca_delay_holds_the_first_ca_pmt_back() {
    let rig = rig(CamScript::default(), false);
    want(&rig.service, &[101]);
    // 80 configured seconds = 800 ms here.
    rig.manager
        .start(&adapter(498, serde_json::json!({ "ca_delay_s": 80 })))
        .unwrap();
    let factory = rig.manager.source_factory_for("a1");
    let _one = rig
        .registry
        .subscribe(&factory, Demand::programs([101]))
        .unwrap();
    let cam = cam(&rig).await;
    wait_until("the module to be ready", Duration::from_secs(10), || {
        ci_status(&rig).is_some_and(|s| s.state == CiState::Ready)
    })
    .await;
    let ready = Instant::now();
    wait_until("the first ca_pmt", Duration::from_secs(10), || {
        !cam.ca_pmts().is_empty()
    })
    .await;
    // The module was detected before it reported ready; most of the delay remains.
    assert!(
        ready.elapsed() >= Duration::from_millis(300),
        "{:?}",
        ready.elapsed()
    );
    assert_eq!(shape(&cam.ca_pmts()), [(ListManagement::Only, 101)]);
    rig.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_reset_removal_and_reinsertion_recover() {
    let rig = rig(CamScript::default(), false);
    let stats = want(&rig.service, &[101]);
    rig.manager
        .start(&adapter(498, serde_json::json!({})))
        .unwrap();
    let factory = rig.manager.source_factory_for("a1");
    let _one = rig
        .registry
        .subscribe(&factory, Demand::programs([101]))
        .unwrap();
    let cam = cam(&rig).await;
    wait_until("the first list", Duration::from_secs(10), || {
        !cam.ca_pmts().is_empty()
    })
    .await;

    // The module resets itself: a new list within 10 s.
    cam.clear_ca_pmts();
    let start = Instant::now();
    cam.self_reset();
    wait_until(
        "recovery after a module reset",
        Duration::from_secs(10),
        || cam.active_programs() == [101],
    )
    .await;
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(shape(&cam.ca_pmts()), [(ListManagement::Only, 101)]);
    assert!(ci_status(&rig).unwrap().resets >= 1);

    // Taken out: no module, the input waits.
    cam.remove();
    wait_until("no module", Duration::from_secs(5), || {
        ci_status(&rig).is_some_and(|s| s.state == CiState::NoModule)
            && stats[0].state() == DescrambleState::WaitingKey
    })
    .await;
    // Put back: descrambling again within 10 s.
    cam.clear_ca_pmts();
    let start = Instant::now();
    cam.insert();
    wait_until(
        "recovery after reinsertion",
        Duration::from_secs(10),
        || cam.active_programs() == [101] && stats[0].state() == DescrambleState::Descrambling,
    )
    .await;
    assert!(start.elapsed() < Duration::from_secs(10));
    rig.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn date_time_is_answered_menus_are_closed_and_the_dvr_comes_out_clear() {
    let rig = rig(
        CamScript {
            date_time_s: Some(1),
            menu: true,
            ..CamScript::default()
        },
        false,
    );
    want(&rig.service, &[101]);
    rig.manager
        .start(&adapter(498, serde_json::json!({})))
        .unwrap();
    let factory = rig.manager.source_factory_for("a1");
    let mut one = rig
        .registry
        .subscribe(&factory, Demand::programs([101]))
        .unwrap();
    let cam = cam(&rig).await;
    wait_until("two date-time answers", Duration::from_secs(10), || {
        cam.date_times() >= 2
    })
    .await;
    wait_until("the menu closed", Duration::from_secs(5), || {
        cam.mmi_closed() >= 1
    })
    .await;
    assert!(ci_status(&rig).unwrap().mmi_closed >= 1);

    // The CAM in the slot descrambles before the demux: program 101 arrives clear.
    wait_until("descrambling", Duration::from_secs(10), || {
        cam.active_programs() == [101]
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut clear = 0;
    while clear < 50 {
        assert!(Instant::now() < deadline, "no clear packets of program 101");
        let chunk = one.rx().recv().await.unwrap();
        for p in chunk.data().chunks_exact(188) {
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            if pid == 0x101 && p[3] & 0xC0 == 0 && p[3] & 0x20 == 0 {
                assert!(p[4..].iter().all(|b| *b == 0x01), "payload not restored");
                clear += 1;
            }
        }
    }
    rig.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adapter_without_ci_never_opens_the_ca_device() {
    let rig = rig(CamScript::default(), false);
    want(&rig.service, &[101]);
    let plain: Adapter = serde_json::from_value(serde_json::json!({
        "id": "a1",
        "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 }
    }))
    .unwrap();
    rig.manager.start(&plain).unwrap();
    let factory = rig.manager.source_factory_for("a1");
    let _one = rig
        .registry
        .subscribe(&factory, Demand::programs([101]))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(rig.cams.cam(0, 0).is_none(), "ca0 was opened");
    assert!(ci_status(&rig).is_none());
    rig.manager.shutdown().await;
}

/// The bus of one multiplex, for the `ci` adapter.
struct OneMux(gammity_core::StreamBusTx);

impl gammity_dvb::MuxFeeds for OneMux {
    fn bus(&self, id: &str) -> Option<gammity_core::StreamBusTx> {
        (id == "m1").then(|| self.0.clone())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_external_ci_card_descrambles_a_multiplex_for_three_streams() {
    let backend = FakeBackend::new(Scenario {
        devices: Vec::new(),
        cams: vec![CamScript {
            adapter: 2,
            ..CamScript::default()
        }],
    });
    let cams = Arc::new(FakeCamFactory::new());
    backend.set_ca_factory(Arc::clone(&cams) as _);
    let service = CiService::new();
    let bus = gammity_core::StreamBusTx::new(1024);
    let manager = AdapterManager::new(
        Arc::new(backend),
        ManagerOptions {
            time_unit: UNIT,
            sleeper: Arc::new(ManualClock::new()),
            ca_hooks: Arc::new(service.clone()),
            mux_feeds: Some(Arc::new(OneMux(bus.clone()))),
        },
    );
    let stats: Vec<Arc<DescrambleStats>> =
        (0..3).map(|_| Arc::new(DescrambleStats::new())).collect();
    service.set_programs(HashMap::from([(
        "ci1".to_owned(),
        [101u16, 102, 103]
            .iter()
            .zip(&stats)
            .map(|(pnr, s)| CiProgramSpec {
                pnr: *pnr,
                stats: Arc::clone(s),
            })
            .collect(),
    )]));
    let ci: Adapter = serde_json::from_value(serde_json::json!({
        "id": "ci1", "type": "ci", "adapter": 2, "multiplex": "m1", "bitrate_mbps": 72
    }))
    .unwrap();
    manager.start(&ci).unwrap();

    // The multiplex: three scrambled services with CA descriptors (`processing.ca = "pass"`).
    let data = bytes::Bytes::from(scrambled_mpts(false));
    let feeder = tokio::spawn(async move {
        loop {
            for chunk in data.chunks(188 * 7) {
                let chunk = gammity_core::TsChunk::new(
                    bytes::Bytes::copy_from_slice(chunk),
                    tokio::time::Instant::now().into_std(),
                )
                .unwrap();
                bus.send(chunk);
                tokio::time::sleep(Duration::from_micros(300)).await;
            }
        }
    });

    let registry = SourceRegistry::new(TaskTracker::new());
    let factory = manager.source_factory_for("ci1");
    let mut subs = Vec::new();
    for pnr in [101u16, 102, 103] {
        subs.push((
            pnr,
            registry
                .subscribe(&factory, Demand::programs([pnr]))
                .unwrap(),
        ));
    }
    wait_until(
        "three descrambled programs",
        Duration::from_secs(10),
        || {
            stats
                .iter()
                .all(|s| s.state() == DescrambleState::Descrambling)
        },
    )
    .await;
    let status = manager.status("ci1").unwrap().borrow().clone();
    assert_eq!(status.state, gammity_dvb::AdapterState::Locked);
    assert_eq!(status.ci.as_ref().unwrap().state, CiState::Ready);

    for (pnr, sub) in &mut subs {
        let es = match pnr {
            101 => 0x101,
            102 => 0x201,
            _ => 0x301,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut clear = 0;
        while clear < 30 {
            assert!(Instant::now() < deadline, "program {pnr} stays scrambled");
            let chunk = sub.rx().recv().await.unwrap();
            for p in chunk.data().chunks_exact(188) {
                let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
                if pid == es && p[3] & 0xC0 == 0 && p[3] & 0x20 == 0 {
                    let fill = u8::try_from(es & 0xFF).unwrap();
                    assert!(p[4..].iter().all(|b| *b == fill), "payload of {pnr}");
                    clear += 1;
                }
            }
        }
    }
    let cam = cams.cam(2, 0).unwrap();
    assert_eq!(cam.active_programs(), [101, 102, 103]);
    feeder.abort();
    manager.shutdown().await;
}
