//! EPG from the signal (task 4.4): an MPTS file with EIT present/following and schedule for
//! three services (written by the test with our own serializer, programmes around "now",
//! non-ASCII titles) as the input of a stream, and an `eit` source on that stream. The
//! channels and programmes the API shows are checked against what was written, and TSDuck
//! must read the same events from the file.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use gammity_ts::descriptor::{Language, ServiceDescriptor, ShortEventDescriptor};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::text::Charset;
use gammity_ts::{Eit, EitEvent, EitService, KnownDescriptor, Sdt, SdtService, SectionPacketizer};
use serde_json::{Value, json};

use crate::hls;
use crate::process::{Gammity, StartOptions, TempDir, fixture};
use crate::scenario_epg::tsduck_time;
use crate::tools;

pub const TSID: u16 = 0x0451;
pub const ONID: u16 = 0x2000;
pub const SERVICES: [(u16, &str); 3] = [(101, "Één"), (102, "Twee ☕"), (103, "Drie")];
pub const SEGMENT_S: i64 = 3 * 3600;
pub const EVENT_S: i64 = 1800;
pub const EVENTS: i64 = 24;

/// Title of event `i` of `service`.
pub fn title(service: u16, i: i64) -> String {
    format!("Ünïcode {service} – nr {i} café")
}

/// Starts of the events of every service: half-hour events from the start of the current
/// three-hour segment.
pub fn starts(now: i64) -> Vec<i64> {
    let first = now - now.rem_euclid(SEGMENT_S);
    (0..EVENTS).map(|i| first + i * EVENT_S).collect()
}

fn event(service: u16, i: i64, start: i64) -> EitEvent {
    let short = ShortEventDescriptor::new(
        Language(*b"nld"),
        &title(service, i),
        "Een beschrijving",
        Charset::Utf8,
    );
    EitEvent::new(
        start,
        EVENT_S as u32,
        vec![
            KnownDescriptor::ShortEvent(short)
                .to_descriptor()
                .expect("descriptor"),
        ],
    )
}

/// EIT p/f and schedule (table 0x50, one section per segment from midnight) of one service.
fn eit_sections(service: u16, now: i64) -> Vec<Vec<u8>> {
    let svc = EitService {
        service_id: service,
        transport_stream_id: TSID,
        original_network_id: ONID,
    };
    let starts = starts(now);
    let events: Vec<(i64, EitEvent)> = starts
        .iter()
        .zip(0..)
        .map(|(&s, i)| (s, event(service, i, s)))
        .collect();
    let mut out = Vec::new();
    let present = events
        .iter()
        .find(|(s, _)| *s <= now && now < s + EVENT_S)
        .map(|(_, e)| e.clone());
    let following = events
        .iter()
        .find(|(s, _)| *s > now)
        .map(|(_, e)| e.clone());
    for eit in Eit::present_following(svc, true, 0, present, following) {
        out.push(eit.to_section().expect("p/f section"));
    }
    let midnight = now - now.rem_euclid(86_400);
    let last_start = starts.last().copied().unwrap_or(now);
    let last_segment = u8::try_from((last_start - midnight) / SEGMENT_S).expect("segment");
    for segment in 0..=last_segment {
        let from = midnight + i64::from(segment) * SEGMENT_S;
        let in_segment: Vec<EitEvent> = events
            .iter()
            .filter(|(s, _)| *s >= from && *s < from + SEGMENT_S)
            .map(|(_, e)| e.clone())
            .collect();
        let eit = Eit {
            table_id: 0x50,
            service_id: service,
            version: 0,
            current_next: true,
            section_number: segment * 8,
            last_section_number: last_segment * 8,
            transport_stream_id: TSID,
            original_network_id: ONID,
            segment_last_section_number: segment * 8,
            last_table_id: 0x50,
            events: in_segment,
        };
        out.push(eit.to_section().expect("schedule section"));
    }
    out
}

fn sdt_section() -> Vec<u8> {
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
                        "Test",
                        name,
                        Charset::Utf8,
                    ))
                    .to_descriptor()
                    .expect("descriptor"),
                ],
            })
            .collect(),
    }
    .to_section()
    .expect("SDT section")
}

/// Packets of `sections` on `pid`, padded with stuffing packets to a multiple of 16, so the
/// continuity counter runs on when the file input loops.
fn packets(pid: u16, sections: &[Vec<u8>]) -> Vec<u8> {
    let p = SectionPacketizer::new(pid).expect("pid");
    let mut out = Vec::new();
    let mut cc = 0u8;
    for s in sections {
        cc = p.packetize(s, cc, &mut out);
    }
    while !(out.len() / TS_PACKET_SIZE).is_multiple_of(16) {
        let mut pkt = [0xFFu8; TS_PACKET_SIZE];
        pkt[0] = 0x47;
        pkt[1] = (pid >> 8) as u8 & 0x1F;
        pkt[2] = pid as u8;
        pkt[3] = 0x10 | (cc & 0x0F);
        cc = (cc + 1) & 0x0F;
        out.extend_from_slice(&pkt);
    }
    out
}

/// The MPTS fixture without its own SDT/EIT, with ours in front.
pub fn fixture_with_eit(fx: &str, now: i64) -> Vec<u8> {
    let mut out = packets(0x11, &[sdt_section()]);
    let mut eit = Vec::new();
    for (id, _) in SERVICES {
        eit.extend(eit_sections(id, now));
    }
    out.extend(packets(0x12, &eit));
    for raw in fixture(fx).as_chunks::<TS_PACKET_SIZE>().0 {
        let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
        if pid != 0x11 && pid != 0x12 {
            out.extend_from_slice(raw);
        }
    }
    out
}

pub async fn api(g: &Gammity, path: &str) -> Value {
    let reply = hls::get(g.http_port, path, "gammity-e2e")
        .await
        .unwrap_or_else(|e| panic!("GET {path}: {e}"));
    assert_eq!(
        reply.status,
        200,
        "GET {path}: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let v: Value = serde_json::from_slice(&reply.body).expect("json");
    v["data"].clone()
}

/// `(start, title)` of every event TSDuck reports.
fn tsduck_events(report: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut start: Option<String> = None;
    for line in report.lines() {
        let line = line.trim();
        if let Some((_, rest)) = line.split_once("Start UTC:") {
            start = Some(rest.trim().chars().take(19).collect::<String>());
        } else if let Some((_, name)) = line.split_once("Event name:")
            && let Some(s) = start.take()
        {
            out.insert((s, name.trim().trim_matches('"').to_owned()));
        }
    }
    out
}

/// MPTS file with EIT -> stream -> `eit` source -> API shows three channels with the written
/// programmes; TSDuck reads the same events from the file.
pub async fn eit_source_from_signal(fx: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let dir = TempDir::new("eit-source");
    let path = dir.path().join("mpts_eit.ts");
    std::fs::write(&path, fixture_with_eit(fx, now)).expect("write fixture");

    let g = Gammity::start_with(
        json!([{
            "id": "mpts",
            "inputs": [{ "type": "file", "id": "in", "path": path, "loop": true }]
        }]),
        StartOptions {
            extra: Some(
                json!({ "epg": { "sources": [{ "id": "sig", "type": "eit", "stream": "mpts" }] } }),
            ),
            ..StartOptions::default()
        },
    );

    let mut source = Value::Null;
    for _ in 0..60 {
        let sources = api(&g, "/api/v1/epg/sources").await;
        source = sources
            .as_array()
            .and_then(|a| a.iter().find(|s| s["id"] == "sig"))
            .cloned()
            .unwrap_or(Value::Null);
        if source["channels"] == 3 && source["eit"]["schedule_complete"] == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(
        source["channels"],
        3,
        "source status: {source}\n{}",
        g.log()
    );
    assert_eq!(source["kind"], "eit");
    assert_eq!(source["state"], "ok", "{source}");
    assert_eq!(source["eit"]["input"], "in");
    assert_eq!(source["eit"]["services"], 3);
    assert_eq!(source["eit"]["schedule_complete"], 3);

    let channels = api(&g, "/api/v1/epg/channels?source=sig").await;
    let by_id: BTreeMap<String, Value> = channels
        .as_array()
        .expect("channels")
        .iter()
        .map(|c| (c["id"].as_str().unwrap_or_default().to_owned(), c.clone()))
        .collect();
    let starts = starts(now);
    // The events are 30 minutes long and aligned to the half hour, so a slow run can cross an
    // event boundary between writing the fixture and asking for now/next: take the event on air
    // at the moment of the query.
    let on_air_at = |t: i64| {
        starts
            .iter()
            .position(|&s| s <= t && t < s + EVENT_S)
            .expect("an event on air") as i64
    };
    for (id, name) in SERVICES {
        let channel_id = format!("{id}.{TSID}.{ONID}");
        let c = by_id
            .get(&channel_id)
            .unwrap_or_else(|| panic!("channel {channel_id} missing: {channels}"));
        assert_eq!(c["names"][0]["text"], name);
        assert_eq!(c["events"], EVENTS, "{c}");
        let asked = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs() as i64;
        let on_air = on_air_at(asked);
        let nn = api(
            &g,
            &format!("/api/v1/epg/channels/{channel_id}/now?source=sig"),
        )
        .await;
        assert_eq!(nn["now"]["titles"][0]["text"], title(id, on_air), "{nn}");
        assert_eq!(nn["now"]["titles"][0]["lang"], "nl", "{nn}");
        assert_eq!(
            nn["next"]["titles"][0]["text"],
            title(id, on_air + 1),
            "{nn}"
        );
    }

    if tools::have("tsp") {
        let report = tools::tsp_tables(&path, 0x12);
        let seen = tsduck_events(&report);
        for (id, _) in SERVICES {
            for (i, s) in starts.iter().enumerate() {
                let want = (tsduck_time(*s), title(id, i as i64));
                assert!(
                    seen.contains(&want),
                    "TSDuck does not show {want:?}:\n{report}"
                );
            }
        }
        // TSDuck sees no other events than the ones written (p/f repeats two of them).
        assert_eq!(
            seen.len(),
            SERVICES.len() * EVENTS as usize,
            "TSDuck events: {seen:?}"
        );
    }
}
