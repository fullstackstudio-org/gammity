//! Sources of type `eit` end to end inside the process: EIT built by our own generator (task
//! 4.2) for an MPTS with three services goes through a shared source, a section tap and the
//! collector into the store, and comes back as the same programmes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_core::mock::MockSourceFactory;
use gammity_core::{
    AnalyzerHandle, BackupHandle, InputRuntime, RuntimeRegistry, SectionTaps, SessionRegistry,
    SourceRegistry, StreamEvents, StreamId, StreamRuntime, StreamStatus, Supervisor,
    SupervisorConfig, TaskTracker, TsChunk,
};
use gammity_epg::eit::TextSettings;
use gammity_epg::{
    Channel, ChannelSnapshot, EitInputs, EitSettings, EpgManager, EpgStore, LangText, Programme,
    SourceState, SystemValue,
};
use gammity_ts::descriptor::{Language, ServiceDescriptor};
use gammity_ts::text::Charset;
use gammity_ts::{Eit, KnownDescriptor, Sdt, SdtService, SectionPacketizer};
use serde_json::json;
use tokio_util::sync::CancellationToken;

const TSID: u16 = 1;
const ONID: u16 = 8;
const SERVICES: [(u16, &str); 3] = [(101, "Één"), (102, "Twee"), (103, "Drie ☕")];

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .try_into()
        .unwrap()
}

fn text(s: &str) -> Box<[LangText]> {
    Box::new([LangText {
        lang: Some(Arc::from("nl")),
        text: s.into(),
    }])
}

/// Half-hour programmes from the start of the current three-hour segment, for 12 hours.
fn programmes(service: u16, now: i64) -> Vec<Programme> {
    let first = now - now.rem_euclid(3 * 3600);
    (0..24)
        .map(|i| {
            let start = first + i * 1800;
            Programme {
                channel: Arc::from("c"),
                start,
                stop: start + 1800,
                titles: text(&format!("Ünïcode {service} – nr {i} café")),
                sub_titles: Box::default(),
                descs: text(&format!("Beschrijving {i} van {service}")),
                categories: text("News"),
                rating: Some(SystemValue {
                    system: Some("kijkwijzer".into()),
                    value: "12".into(),
                }),
                episode_nums: Box::default(),
            }
        })
        .collect()
}

/// The EIT sections our generator builds for `programmes`, with the service ids set.
fn eit_sections(service: u16, programmes: &[Programme], now: i64) -> Vec<Vec<u8>> {
    let settings = EitSettings {
        text: TextSettings {
            language: Language(*b"nld"),
            charset: Charset::Utf8,
        },
        present_following: true,
        schedule: true,
        schedule_days: 1,
        max_bitrate_bps: 10_000_000,
    };
    let snapshot = ChannelSnapshot {
        channel: Channel::bare(Arc::from("c")),
        programmes: Arc::from(programmes.to_vec()),
    };
    let built = gammity_epg::schedule::build(Some(&snapshot), &settings, now);
    built
        .feed
        .tables
        .iter()
        .flat_map(|t| &t.parts)
        .flat_map(|p| &p.sections)
        .map(|s| {
            let mut eit = Eit::parse(s).unwrap();
            eit.service_id = service;
            eit.transport_stream_id = TSID;
            eit.original_network_id = ONID;
            eit.to_section().unwrap()
        })
        .collect()
}

fn sdt() -> Vec<u8> {
    Sdt {
        actual: true,
        transport_stream_id: TSID,
        original_network_id: ONID,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: SERVICES
            .iter()
            .map(|(id, name)| SdtService {
                service_id: *id,
                eit_schedule: true,
                eit_present_following: true,
                running_status: 4,
                free_ca_mode: false,
                descriptors: vec![
                    KnownDescriptor::Service(ServiceDescriptor::new(
                        1,
                        "Provider",
                        name,
                        Charset::Utf8,
                    ))
                    .to_descriptor()
                    .unwrap(),
                ],
            })
            .collect(),
    }
    .to_section()
    .unwrap()
}

/// Packetizes sections, keeping the continuity counters per PID across calls.
struct Packets {
    cc: BTreeMap<u16, u8>,
}

impl Packets {
    fn packetize(&mut self, pid: u16, sections: &[Vec<u8>], out: &mut Vec<u8>) {
        let p = SectionPacketizer::new(pid).unwrap();
        let cc = self.cc.entry(pid).or_insert(0);
        for s in sections {
            *cc = p.packetize(s, *cc, out);
        }
    }
}

fn runtime(mock: &MockSourceFactory, registry: &SourceRegistry) -> RuntimeRegistry {
    let supervisor = Supervisor::new(registry.clone(), SupervisorConfig::default());
    let rt = RuntimeRegistry::new(supervisor.view(), SessionRegistry::new());
    let factory = mock.as_factory();
    rt.insert(StreamRuntime {
        id: StreamId::new("mpts"),
        status: StreamStatus::Running,
        inputs: vec![InputRuntime {
            id: "in".into(),
            kind: "udp".into(),
            enabled: true,
            priority: 1,
            slot: Some(0),
            source: Some(factory.key()),
            factory: Some(factory),
            analyzer: None,
            error: None,
        }],
        output_analyzer: AnalyzerHandle::new(),
        output_problems: Vec::new(),
        warnings: Vec::new(),
        backup: BackupHandle::new(StreamEvents::new()),
        scte35: None,
    });
    rt
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_eit_of_an_mpts_comes_back_as_the_same_programmes() {
    let now = unix_now();
    let tracker = TaskTracker::new();
    let cancel = CancellationToken::new();
    let registry = SourceRegistry::new(tracker.clone());
    let mock = MockSourceFactory::new("mock://mpts");
    let taps = SectionTaps::new(registry.clone(), tracker.clone(), cancel.clone());
    let store = EpgStore::new();
    let manager = EpgManager::with_eit(
        store.clone(),
        tracker.clone(),
        cancel.clone(),
        EitInputs {
            runtime: runtime(&mock, &registry),
            taps: taps.clone(),
            adapters: None,
        },
    );
    let config = gammity_config::parse_value(&json!({
        "version": 1,
        "epg": { "sources": [
            { "id": "sig", "type": "eit", "stream": "mpts" },
            { "id": "one", "type": "eit", "stream": "mpts", "input": "in", "services": [102],
              "id_map": { "102.1.8": "twee.nl" } }
        ] },
        "streams": [{
            "id": "mpts",
            "inputs": [{ "id": "in", "type": "udp", "address": "239.255.0.1" }]
        }]
    }))
    .unwrap();
    manager.apply(&config);

    let expected: Vec<(u16, Vec<Programme>)> = SERVICES
        .iter()
        .map(|(id, _)| (*id, programmes(*id, now)))
        .collect();
    let mut eit = Vec::new();
    for (id, p) in &expected {
        eit.extend(eit_sections(*id, p, now));
    }
    let mut packets = Packets {
        cc: BTreeMap::new(),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let mut data = Vec::new();
        packets.packetize(0x11, &[sdt()], &mut data);
        packets.packetize(0x12, &eit, &mut data);
        mock.feed(TsChunk::new(bytes::Bytes::from(data), std::time::Instant::now()).unwrap());
        let done = ["sig", "one"].iter().all(|s| {
            store
                .source(s)
                .is_some_and(|st| st.state == SourceState::Ok && st.channels > 0)
        }) && store.source("sig").unwrap().channels == 3;
        if done {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no data: {:?}",
            store.sources()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(taps.len(), 1, "both sources share one tap");

    let status = store.source("sig").unwrap();
    assert_eq!(status.info.location, "stream mpts");
    let eit_status = status.eit.unwrap();
    assert_eq!(eit_status.input.as_deref(), Some("in"));
    assert_eq!(eit_status.services, 3);
    assert_eq!(eit_status.schedule_complete, 3);
    assert_eq!(eit_status.invalid_sections, 0);

    for (id, want) in &expected {
        let channel_id = format!("{id}.{TSID}.{ONID}");
        let snap = store.channel("sig", &channel_id).unwrap();
        let name = SERVICES.iter().find(|(s, _)| s == id).unwrap().1;
        assert_eq!(snap.channel.primary_name(), Some(name));
        let service = snap.channel.service.as_ref().unwrap();
        assert_eq!(
            (service.service_id, service.tsid, service.onid),
            (*id, TSID, ONID)
        );
        let got: Vec<(i64, i64, &str, &str)> = snap
            .programmes
            .iter()
            .map(|p| {
                (
                    p.start,
                    p.stop,
                    p.primary_title().unwrap(),
                    &*p.descs[0].text,
                )
            })
            .collect();
        let want: Vec<(i64, i64, &str, &str)> = want
            .iter()
            .map(|p| {
                (
                    p.start,
                    p.stop,
                    p.primary_title().unwrap(),
                    &*p.descs[0].text,
                )
            })
            .collect();
        assert_eq!(got, want, "service {id}");
        let first = &snap.programmes[0];
        assert_eq!(first.titles[0].lang.as_deref(), Some("nl"));
        assert_eq!(&*first.categories[0].text, "News/Current affairs");
        assert_eq!(first.rating.as_ref().map(|r| &*r.value), Some("12"));
    }

    // The filtered source has only service 102, under its mapped id.
    let one = store.channels(Some("one")).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(&*one[0].snapshot.channel.id, "twee.nl");

    manager.shutdown();
    cancel.cancel();
    registry.shutdown().await;
    tracker.close();
    tracker.wait().await;
}

#[tokio::test]
async fn eit_source_reports_a_stream_that_does_not_run() {
    let tracker = TaskTracker::new();
    let cancel = CancellationToken::new();
    let registry = SourceRegistry::new(tracker.clone());
    let supervisor = Supervisor::new(registry.clone(), SupervisorConfig::default());
    let store = EpgStore::new();
    let manager = EpgManager::with_eit(
        store.clone(),
        tracker.clone(),
        cancel.clone(),
        EitInputs {
            runtime: RuntimeRegistry::new(supervisor.view(), SessionRegistry::new()),
            taps: SectionTaps::new(registry.clone(), tracker.clone(), cancel.clone()),
            adapters: None,
        },
    );
    let config = gammity_config::parse_value(&json!({
        "version": 1,
        "epg": { "sources": [{ "id": "sig", "type": "eit", "stream": "s" }] },
        "streams": [{ "id": "s", "inputs": [{ "id": "i", "type": "udp", "address": "239.255.0.1" }] }]
    }))
    .unwrap();
    manager.apply(&config);
    assert!(manager.refresh("sig"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let st = store.source("sig").unwrap();
        if st.state == SourceState::Error {
            assert!(st.last_error.unwrap().contains("not running"));
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    manager.shutdown();
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
}
