//! DVB SI, PES and keyframe checks against the fixtures in `tests/fixtures/`:
//! the ffmpeg SPTS/MPTS files (SDT, video) and `si_tables.ts`, made with TSDuck from the XML
//! in `tests/fixtures/si_tables/` (see `tests/fixtures/README.md`).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use gammity_ts::descriptor::{KnownDescriptor, tag};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::eit::Eit;
use gammity_ts::psi::sdt::running_status;
use gammity_ts::psi::{PID_EIT, PID_NIT, PID_SDT, PID_TDT, TABLE_ID_TDT, TABLE_ID_TOT};
use gammity_ts::{
    Cat, Codec, KeyframeScanner, Nit, Pat, PesHeader, Pmt, Sdt, SectionAssembler, Tdt, Tot,
    TsPacket, VideoCodec,
};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn packets(data: &[u8]) -> impl Iterator<Item = (usize, TsPacket<'_>)> {
    data.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .enumerate()
        .map(|(i, raw)| (i * TS_PACKET_SIZE, TsPacket::new(raw)))
}

/// All sections per PID, in stream order.
fn sections(data: &[u8], pids: &[u16]) -> HashMap<u16, Vec<Vec<u8>>> {
    let mut assemblers: HashMap<u16, SectionAssembler> = HashMap::new();
    let mut out: HashMap<u16, Vec<Vec<u8>>> = HashMap::new();
    for (_, pkt) in packets(data) {
        let pid = pkt.pid();
        if !pids.contains(&pid) {
            continue;
        }
        let list = out.entry(pid).or_default();
        assemblers
            .entry(pid)
            .or_default()
            .push(&pkt, |s| list.push(s.to_vec()));
    }
    for (pid, asm) in &assemblers {
        assert_eq!(asm.errors(), 0, "PID {pid:#x}");
        assert_eq!(asm.discontinuities(), 0, "PID {pid:#x}");
    }
    out
}

#[test]
fn ffmpeg_sdt_roundtrip_is_byte_exact() {
    let cases: &[(&str, &[(u16, &str)])] = &[
        ("h264_aac_spts.ts", &[(1, "Service01")]),
        ("mpeg2_mp2_spts.ts", &[(0x0102, "Service01")]),
        ("hevc_ac3_spts.ts", &[(0x2001, "Service01")]),
        (
            "mpts_3programs.ts",
            &[(101, "Een"), (102, "Twee"), (103, "Drie")],
        ),
    ];
    for &(file, services) in cases {
        let data = fixture(file);
        let all = sections(&data, &[PID_SDT]);
        let list = all.get(&PID_SDT).expect("SDT present");
        assert!(list.len() > 1, "{file}: SDT is repeated");
        for bytes in list {
            let sdt = Sdt::parse(bytes).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!(&sdt.to_section().expect("serialize"), bytes, "{file}");
            assert!(sdt.actual);
            let got: Vec<(u16, String)> = sdt
                .services
                .iter()
                .map(|s| (s.service_id, s.name().unwrap_or_default()))
                .collect();
            let want: Vec<(u16, String)> =
                services.iter().map(|&(id, n)| (id, n.to_owned())).collect();
            assert_eq!(got, want, "{file}");
            assert!(
                sdt.services
                    .iter()
                    .all(|s| s.provider().as_deref() == Some("FFmpeg"))
            );
        }
    }
}

#[test]
fn tsduck_si_tables_roundtrip_is_byte_exact() {
    let data = fixture("si_tables.ts");
    let all = sections(&data, &[0x0001, PID_NIT, PID_SDT, PID_EIT, PID_TDT]);
    let mut seen: BTreeMap<u8, usize> = BTreeMap::new();
    for (pid, list) in &all {
        for bytes in list {
            let table_id = bytes[0];
            *seen.entry(table_id).or_default() += 1;
            let reserialized = match *pid {
                0x0001 => Cat::parse(bytes).expect("CAT").to_section(),
                PID_NIT => Nit::parse(bytes).expect("NIT").to_section(),
                PID_SDT => Sdt::parse(bytes).expect("SDT").to_section(),
                PID_EIT => Eit::parse(bytes).expect("EIT").to_section(),
                PID_TDT if table_id == TABLE_ID_TDT => {
                    Ok(Tdt::parse(bytes).expect("TDT").to_section())
                }
                PID_TDT => Tot::parse(bytes).expect("TOT").to_section(),
                _ => unreachable!(),
            };
            assert_eq!(
                &reserialized.expect("serialize"),
                bytes,
                "table {table_id:#04x}"
            );
        }
    }
    // Every table of the XML sources came through.
    let ids: Vec<u8> = seen.keys().copied().collect();
    assert_eq!(
        ids,
        [
            0x01,
            0x40,
            0x41,
            0x42,
            0x46,
            0x4E,
            0x4F,
            0x50,
            TABLE_ID_TDT,
            TABLE_ID_TOT
        ]
    );
}

fn first<T>(data: &[u8], pid: u16, table_id: u8, parse: impl Fn(&[u8]) -> T) -> T {
    let all = sections(data, &[pid]);
    let bytes = all
        .get(&pid)
        .and_then(|l| l.iter().find(|s| s[0] == table_id))
        .unwrap_or_else(|| panic!("table {table_id:#04x} on PID {pid:#x}"));
    parse(bytes)
}

fn eit_section(data: &[u8], table_id: u8, section_number: u8) -> Eit {
    let all = sections(data, &[PID_EIT]);
    all[&PID_EIT]
        .iter()
        .map(|s| Eit::parse(s).expect("EIT"))
        .find(|e| e.table_id == table_id && e.section_number == section_number)
        .unwrap_or_else(|| panic!("EIT {table_id:#04x}/{section_number}"))
}

#[test]
fn tsduck_si_tables_content() {
    let data = fixture("si_tables.ts");

    let nit = first(&data, PID_NIT, 0x40, |b| Nit::parse(b).expect("NIT"));
    assert_eq!(nit.network_id, 0x3001);
    assert_eq!(nit.network_name().as_deref(), Some("gammity test net"));
    let ts = &nit.transport_streams[0];
    assert_eq!(ts.service_list().len(), 2);
    let lcn: Vec<(u16, bool, u16)> = ts
        .logical_channels()
        .iter()
        .map(|e| (e.service_id, e.visible, e.lcn))
        .collect();
    assert_eq!(lcn, [(0x0102, true, 21), (0x0103, false, 1000)]);
    // NorDig v1 with a channel number above 1023.
    let nordig = nit.transport_streams[1].logical_channels();
    assert_eq!((nordig[0].service_id, nordig[0].lcn), (0x0201, 1234));
    assert!(
        nit.transport_streams[1]
            .descriptors
            .iter()
            .any(|d| d.tag == tag::PRIVATE_DATA_SPECIFIER)
    );

    let sdt = first(&data, PID_SDT, 0x42, |b| Sdt::parse(b).expect("SDT"));
    let names: Vec<String> = sdt.services.iter().filter_map(|s| s.name()).collect();
    // TSDuck picks ISO 8859-15 and ISO 8859-13 tables for these names.
    assert_eq!(names, ["Test Één", "Łódź HD"]);
    let hd = sdt.service(0x0103).expect("service");
    assert!(hd.free_ca_mode && !hd.eit_schedule);
    assert_eq!(hd.running_status, running_status::PAUSING);
    let other = first(&data, PID_SDT, 0x46, |b| Sdt::parse(b).expect("SDT"));
    assert!(!other.actual);
    assert_eq!(other.services[0].name().as_deref(), Some("Café FM"));

    let pf = eit_section(&data, 0x4E, 0);
    let e = &pf.events[0];
    assert_eq!(e.event_id, 0x1234);
    assert_eq!(e.start_unix(), Some(1_764_331_200));
    assert_eq!(e.duration.to_secs(), Some(1800));
    let short = e.short_event().expect("short event");
    assert_eq!(short.event_name.decode(), "Journaal");
    assert_eq!(
        short.text.decode(),
        "Het nieuws van de dag, met één item over Ærø."
    );
    assert_eq!(
        e.extended_text(),
        "Eerste deel van de lange beschrijving. Tweede deel."
    );
    let items: Vec<(String, String)> = e
        .descriptors
        .iter()
        .filter_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::ExtendedEvent(x))) => Some(x.items),
            _ => None,
        })
        .flatten()
        .map(|i| (i.description.decode(), i.item.decode()))
        .collect();
    assert_eq!(items, [("Regie".to_owned(), "Iemand".to_owned())]);
    let rating = e.descriptors.iter().find_map(|d| match d.known() {
        Ok(Some(KnownDescriptor::ParentalRating(r))) => r.first().copied(),
        _ => None,
    });
    assert_eq!(rating.and_then(|r| r.minimum_age()), Some(12));

    let other_pf = eit_section(&data, 0x4F, 0);
    assert!(!other_pf.is_actual());
    let names: Vec<String> = other_pf
        .events
        .iter()
        .filter_map(|e| e.short_event().map(|s| s.event_name.decode()))
        .collect();
    assert_eq!(names, ["Morning show – “live”", "日本の音楽"]);
    assert_eq!(
        other_pf.events[0]
            .short_event()
            .expect("short")
            .event_name
            .0[0],
        0x15
    );

    let schedule = eit_section(&data, 0x50, 0);
    assert_eq!(schedule.schedule_index(), Some(0));
    let first_event = schedule.events[0].short_event().expect("short");
    assert_eq!(first_event.event_name.0[0], 0x0B, "ISO 8859-15 selector");
    assert_eq!(first_event.event_name.decode(), "Météo à 5 €");
    assert_eq!(
        schedule.events[1]
            .short_event()
            .expect("short")
            .event_name
            .decode(),
        "Œuvre"
    );
    assert!(schedule.events[1].free_ca_mode);

    let tdt = first(&data, PID_TDT, TABLE_ID_TDT, |b| {
        Tdt::parse(b).expect("TDT")
    });
    assert_eq!(tdt.utc.to_unix(), Some(1_764_331_530));
    let tot = first(&data, PID_TDT, TABLE_ID_TOT, |b| {
        Tot::parse(b).expect("TOT")
    });
    assert_eq!(tot.utc, tdt.utc);
    let offsets = tot.local_time_offsets();
    assert_eq!(offsets.len(), 2);
    assert_eq!((offsets[0].offset(), offsets[0].next_offset()), (60, 120));
    assert_eq!(&offsets[1].country, b"BRA");
    assert_eq!(offsets[1].region_id, 1);
    assert_eq!(
        (offsets[1].offset(), offsets[1].next_offset()),
        (-180, -120)
    );
    // 2026-03-29 01:00:00 UTC.
    assert_eq!(offsets[0].time_of_change.to_unix(), Some(1_774_746_000));

    let cat = first(&data, 0x0001, 0x01, |b| Cat::parse(b).expect("CAT"));
    let ca: Vec<(u16, u16, Vec<u8>)> = cat
        .ca_descriptors()
        .into_iter()
        .map(|c| (c.ca_system_id, c.ca_pid, c.private_data))
        .collect();
    assert_eq!(
        ca,
        [
            (0x0B00, 0x0600, vec![1, 2, 3]),
            (0x1801, 0x0601, Vec::new())
        ]
    );
}

/// Video PID and codec of the first program of a fixture.
fn video_pid(data: &[u8]) -> (u16, VideoCodec) {
    let pat_bytes = &sections(data, &[0])[&0][0];
    let pat = Pat::parse(pat_bytes).expect("PAT");
    let pmt_pid = pat.programs().next().expect("program").pid;
    let pmt = Pmt::parse(&sections(data, &[pmt_pid])[&pmt_pid][0]).expect("PMT");
    pmt.streams
        .iter()
        .find_map(|s| VideoCodec::from_codec(s.codec()).map(|c| (s.pid, c)))
        .expect("video stream")
}

/// Expected video frames per fixture, from
/// `ffprobe -show_frames -select_streams v -show_entries frame=key_frame,pkt_pos`
/// (ffmpeg 9.0.1): number of frames and the `pkt_pos` of every key frame.
const FFPROBE_FRAMES: &[(&str, usize, &[usize])] = &[
    ("h264_aac_spts.ts", 50, &[564, 24_064]),
    ("hevc_ac3_spts.ts", 50, &[564, 34_780]),
    (
        "mpeg2_mp2_spts.ts",
        50,
        &[564, 28_200, 55_460, 81_592, 106_408],
    ),
];

#[test]
fn keyframes_match_ffprobe() {
    for &(file, frames, keyframes) in FFPROBE_FRAMES {
        let data = fixture(file);
        let (pid, codec) = video_pid(&data);
        let mut scanner = KeyframeScanner::new(codec);
        let mut offsets = Vec::new();
        let mut verdicts = Vec::new();
        for (offset, pkt) in packets(&data) {
            if pkt.pid() != pid {
                continue;
            }
            offsets.push(offset);
            if let Some(f) = scanner.push(&pkt) {
                verdicts.push(f);
            }
        }
        assert_eq!(verdicts.len(), frames, "{file}: one verdict per frame");
        let found: Vec<usize> = verdicts
            .iter()
            .filter(|f| f.keyframe)
            .map(|f| offsets[f.pes_start_packet as usize])
            .collect();
        assert_eq!(found, keyframes, "{file}");
        // Every keyframe of these streams carries its parameter sets and the muxer's
        // random_access_indicator.
        for f in verdicts.iter().filter(|f| f.keyframe) {
            assert!(f.parameter_sets, "{file}");
            assert!(f.random_access_indicator, "{file}");
            assert!(f.pts.is_some(), "{file}");
        }
    }
}

#[test]
fn every_pes_header_in_the_fixtures_parses() {
    for file in [
        "h264_aac_spts.ts",
        "hevc_ac3_spts.ts",
        "mpeg2_mp2_spts.ts",
        "mpts_3programs.ts",
    ] {
        let data = fixture(file);
        let pat = Pat::parse(&sections(&data, &[0])[&0][0]).expect("PAT");
        let mut es_pids: HashMap<u16, Codec> = HashMap::new();
        for p in pat.programs() {
            let pmt = Pmt::parse(&sections(&data, &[p.pid])[&p.pid][0]).expect("PMT");
            for s in &pmt.streams {
                es_pids.insert(s.pid, s.codec());
            }
        }
        let mut last_pts: HashMap<u16, u64> = HashMap::new();
        let mut count = 0;
        for (_, pkt) in packets(&data) {
            if !pkt.pusi() || !es_pids.contains_key(&pkt.pid()) {
                continue;
            }
            let h = PesHeader::parse(pkt.payload().expect("payload"))
                .unwrap_or_else(|e| panic!("{file} PID {:#x}: {e}", pkt.pid()));
            let pts = h.pts.expect("PTS");
            if let Some(dts) = h.dts {
                assert!(dts <= pts, "{file}");
            }
            // Audio PTS only goes up; video may be reordered (B-frames).
            if es_pids[&pkt.pid()].kind() == gammity_ts::StreamKind::Audio
                && let Some(prev) = last_pts.insert(pkt.pid(), pts)
            {
                assert!(pts > prev, "{file}: audio PTS {prev} -> {pts}");
            }
            count += 1;
        }
        assert!(count > 50, "{file}: {count} PES headers");
    }
}

/// Writes a TS with tables built by gammity's own serializers to `$GAMMITY_SI_DUMP`, for an
/// independent check with TSDuck (`tstables --all-sections <file>`, see
/// `tests/fixtures/README.md`). Ignored by default.
#[test]
#[ignore = "manual cross-check with TSDuck"]
fn dump_generated_tables_for_tsduck() {
    use gammity_ts::descriptor::{
        ExtendedEventDescriptor, Language, LcnEntry, LocalTimeOffsetEntry, ServiceDescriptor,
        ShortEventDescriptor,
    };
    use gammity_ts::psi::eit::{EitEvent, EitService};
    use gammity_ts::psi::nit::NitTransportStream;
    use gammity_ts::psi::sdt::SdtService;
    use gammity_ts::{Charset, SectionPacketizer, UtcTime};

    let Ok(path) = std::env::var("GAMMITY_SI_DUMP") else {
        return;
    };
    let d = |k: KnownDescriptor| k.to_descriptor().expect("descriptor");
    let svc = EitService {
        service_id: 0x0102,
        transport_stream_id: 0x42,
        original_network_id: 0x2210,
    };
    let day = 1_764_288_000;
    let event = |start: i64, name: &str, charset: Charset| {
        let mut descriptors = vec![d(KnownDescriptor::ShortEvent(ShortEventDescriptor::new(
            Language(*b"nld"),
            name,
            "Korte tekst: één, Ærø, €",
            charset,
        )))];
        let long = "Lange tekst met accenten é ü ø € ".repeat(20);
        descriptors.extend(
            ExtendedEventDescriptor::split(Language(*b"nld"), &long, charset)
                .into_iter()
                .map(|x| d(KnownDescriptor::ExtendedEvent(x))),
        );
        EitEvent::new(start, 1800, descriptors)
    };
    let mut tables: Vec<(u16, Vec<u8>)> = Vec::new();
    let sdt = Sdt {
        actual: true,
        transport_stream_id: 0x42,
        original_network_id: 0x2210,
        version: 1,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: vec![SdtService {
            service_id: 0x0102,
            eit_schedule: true,
            eit_present_following: true,
            running_status: running_status::RUNNING,
            free_ca_mode: false,
            descriptors: vec![d(KnownDescriptor::Service(ServiceDescriptor::new(
                0x19,
                "gammity",
                "Één HD",
                Charset::Utf8,
            )))],
        }],
    };
    tables.extend(
        sdt.to_sections()
            .expect("sdt")
            .into_iter()
            .map(|s| (PID_SDT, s)),
    );
    let nit = Nit {
        actual: true,
        network_id: 0x3001,
        version: 1,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        network_descriptors: vec![d(KnownDescriptor::NetworkName("Net ø".into()))],
        transport_streams: vec![NitTransportStream {
            transport_stream_id: 0x42,
            original_network_id: 0x2210,
            descriptors: vec![d(KnownDescriptor::LogicalChannel(vec![LcnEntry {
                service_id: 0x0102,
                visible: true,
                lcn: 21,
            }]))],
        }],
    };
    tables.extend(
        nit.to_sections()
            .expect("nit")
            .into_iter()
            .map(|s| (PID_NIT, s)),
    );
    for e in Eit::present_following(
        svc,
        true,
        1,
        Some(event(day + 3600, "Nu: Journaal", Charset::Utf8)),
        Some(event(day + 5400, "Straks: Weer", Charset::Iso8859(15))),
    ) {
        tables.push((PID_EIT, e.to_section().expect("eit")));
    }
    let schedule: Vec<EitEvent> = (0..30)
        .map(|i| event(day + i * 5400, &format!("Programma {i}"), Charset::Iso6937))
        .collect();
    for e in Eit::schedule(svc, true, 1, day + 600, &schedule).expect("schedule") {
        tables.push((PID_EIT, e.to_section().expect("eit")));
    }
    let utc = UtcTime::from_unix(day + 12 * 3600).expect("time");
    tables.push((PID_TDT, Tdt { utc }.to_section()));
    let tot = Tot {
        utc,
        descriptors: vec![d(KnownDescriptor::LocalTimeOffset(vec![
            LocalTimeOffsetEntry {
                country: *b"NLD",
                region_id: 0,
                negative: false,
                offset_minutes: 60,
                time_of_change: UtcTime::from_unix(1_774_746_000).expect("time"),
                next_offset_minutes: 120,
            },
        ]))],
    };
    tables.push((PID_TDT, tot.to_section().expect("tot")));
    let mut out = Vec::new();
    let mut cc: HashMap<u16, u8> = HashMap::new();
    for (pid, section) in &tables {
        let next = SectionPacketizer::new(*pid).expect("pid").packetize(
            section,
            cc.get(pid).copied().unwrap_or(0),
            &mut out,
        );
        cc.insert(*pid, next);
    }
    std::fs::write(&path, out).expect("write dump");
}
