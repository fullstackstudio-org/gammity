//! Descriptors and tables that a multiplexer builds: LCN (EACEM, NorDig v1/v2), delivery system
//! descriptors, private data specifiers, multi-section NIT/SDT and the TOT.

use gammity_ts::delivery::{
    CableDelivery, SatelliteDelivery, T2Delivery, T2Extended, TerrestrialDelivery,
    cable_modulation, fec,
};
use gammity_ts::descriptor::{
    Descriptor, LcnEntry, LcnLayout, LcnV2List, LocalTimeOffsetEntry, PDS_EACEM, PDS_NORDIG,
    ServiceDescriptor, ServiceListEntry, lcn_descriptors, lcn_v2_descriptors,
    service_list_descriptors, tag,
};
use gammity_ts::psi::nit::NitTransportStream;
use gammity_ts::{Charset, DvbString, KnownDescriptor, Nit, Sdt, SdtService, Tot, UtcTime};

fn roundtrip(k: &KnownDescriptor) -> Descriptor {
    let raw = k.to_descriptor().expect("encode");
    assert_eq!(raw.known().expect("decode").as_ref(), Some(k));
    raw
}

fn entry(service_id: u16, visible: bool, lcn: u16) -> LcnEntry {
    LcnEntry {
        service_id,
        visible,
        lcn,
    }
}

fn lcn_entries(descriptors: &[Descriptor]) -> Vec<LcnEntry> {
    descriptors
        .iter()
        .filter(|d| d.tag == tag::LOGICAL_CHANNEL)
        .flat_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::LogicalChannel(e))) => e,
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

#[test]
fn private_data_specifier() {
    let raw = roundtrip(&KnownDescriptor::PrivateDataSpecifier(PDS_EACEM));
    assert_eq!(raw.tag, 0x5F);
    assert_eq!(raw.data, [0, 0, 0, 0x28]);
    for bad in [&[0u8; 3][..], &[0u8; 5][..]] {
        let d = Descriptor {
            tag: tag::PRIVATE_DATA_SPECIFIER,
            data: bad.to_vec(),
        };
        assert!(d.known().is_err());
    }
}

#[test]
fn eacem_lcn_descriptors_have_the_reserved_bits_set() {
    let list = lcn_descriptors(
        LcnLayout::Eacem,
        &[entry(0x0102, true, 21), entry(7, false, 1023)],
    )
    .expect("build");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].tag, tag::PRIVATE_DATA_SPECIFIER);
    assert_eq!(list[0].data, PDS_EACEM.to_be_bytes());
    assert_eq!(list[1].tag, tag::LOGICAL_CHANNEL);
    assert_eq!(
        list[1].data,
        [0x01, 0x02, 0xFC, 0x15, 0x00, 0x07, 0x7F, 0xFF]
    );
    assert_eq!(
        lcn_entries(&list),
        [entry(0x0102, true, 21), entry(7, false, 1023)]
    );
    assert!(lcn_descriptors(LcnLayout::Eacem, &[entry(1, true, 1024)]).is_err());
}

#[test]
fn nordig_v1_lcn_descriptors() {
    let list = lcn_descriptors(
        LcnLayout::NordigV1,
        &[entry(6, true, 1234), entry(9, true, 16383)],
    )
    .expect("build");
    assert_eq!(list[0].data, PDS_NORDIG.to_be_bytes());
    assert_eq!(list[1].data, [0, 6, 0xC4, 0xD2, 0, 9, 0xFF, 0xFF]);
    assert_eq!(lcn_entries(&list)[0].lcn, 1234);
    assert!(lcn_descriptors(LcnLayout::NordigV1, &[entry(1, true, 16384)]).is_err());
    assert_eq!(lcn_descriptors(LcnLayout::NordigV1, &[]), Ok(Vec::new()));
}

#[test]
fn lcn_descriptors_split_every_63_services() {
    let entries: Vec<LcnEntry> = (0..130).map(|i| entry(100 + i, true, i + 1)).collect();
    let list = lcn_descriptors(LcnLayout::Eacem, &entries).expect("build");
    // PDS + 63 + 63 + 4.
    assert_eq!(list.len(), 4);
    assert!(list.iter().all(|d| d.data.len() <= 255));
    assert_eq!(lcn_entries(&list), entries);
}

#[test]
fn service_list_descriptors_split_every_85_services() {
    assert_eq!(service_list_descriptors(&[]), Ok(Vec::new()));
    let entries: Vec<ServiceListEntry> = (0..170)
        .map(|i| ServiceListEntry {
            service_id: i,
            service_type: 1,
        })
        .collect();
    let list = service_list_descriptors(&entries).expect("build");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].data.len(), 255);
    let more = service_list_descriptors(&entries[..86]).expect("build");
    assert_eq!(more.len(), 2);
    assert_eq!(more[1].data.len(), 3);
}

#[test]
fn nordig_v2_layout_and_roundtrip() {
    let list = LcnV2List {
        list_id: 1,
        // ISO 6937 (the default table) has no selector byte.
        list_name: DvbString::encode("Main", Charset::Iso6937),
        country: *b"NLD",
        entries: vec![entry(0x0101, true, 1), entry(0x0102, false, 1023)],
    };
    let raw = roundtrip(&KnownDescriptor::LogicalChannelV2(vec![list.clone()]));
    assert_eq!(raw.tag, 0x87);
    assert_eq!(
        raw.data,
        [
            1, 4, b'M', b'a', b'i', b'n', b'N', b'L', b'D', 8, 0x01, 0x01, 0xFC, 0x01, 0x01, 0x02,
            0x7F, 0xFF
        ]
    );
    // Two lists in one descriptor, the second one empty.
    let second = LcnV2List {
        list_id: 2,
        list_name: DvbString::default(),
        country: *b"BEL",
        entries: Vec::new(),
    };
    roundtrip(&KnownDescriptor::LogicalChannelV2(vec![list, second]));
    // The entry loop length no longer matches the data.
    let mut bad = raw.data;
    bad.pop();
    assert!(
        Descriptor {
            tag: tag::LOGICAL_CHANNEL_V2,
            data: bad
        }
        .known()
        .is_err()
    );
    let too_high = KnownDescriptor::LogicalChannelV2(vec![LcnV2List {
        list_id: 1,
        list_name: DvbString::default(),
        country: *b"NLD",
        entries: vec![entry(1, true, 1024)],
    }]);
    assert!(too_high.to_descriptor().is_err());
}

#[test]
fn nordig_v2_descriptors_split_and_keep_the_list_id() {
    let entries: Vec<LcnEntry> = (0..100).map(|i| entry(i, true, i + 1)).collect();
    let name = DvbString::from("List");
    let out = lcn_v2_descriptors(7, &name, *b"NLD", &entries).expect("build");
    assert_eq!(out[0].data, PDS_NORDIG.to_be_bytes());
    assert!(out.len() >= 3);
    let mut back = Vec::new();
    for d in &out[1..] {
        let Ok(Some(KnownDescriptor::LogicalChannelV2(lists))) = d.known() else {
            panic!("not NorDig v2");
        };
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].list_id, 7);
        back.extend(lists[0].entries.clone());
    }
    assert_eq!(back, entries);
    assert_eq!(lcn_v2_descriptors(1, &name, *b"NLD", &[]), Ok(Vec::new()));
    let huge = DvbString(vec![b'x'; 250]);
    assert!(lcn_v2_descriptors(1, &huge, *b"NLD", &entries).is_err());
}

#[test]
fn delivery_descriptors_roundtrip_through_known() {
    let cable =
        CableDelivery::new(378_000, 6900, cable_modulation::QAM256, fec::AUTO).expect("fits");
    let raw = roundtrip(&KnownDescriptor::CableDelivery(cable));
    assert_eq!(raw.tag, 0x44);
    assert_eq!(raw.data.len(), 11);

    let sat = SatelliteDelivery {
        frequency_10khz: 1_172_725,
        orbital_position_tenths: 192,
        east: true,
        polarization: 1,
        roll_off: 0,
        s2: false,
        modulation_type: 1,
        symbol_rate_100sps: 275_000,
        fec_inner: fec::R3_4,
    };
    assert_eq!(
        roundtrip(&KnownDescriptor::SatelliteDelivery(sat)).tag,
        0x43
    );

    let terrestrial = TerrestrialDelivery {
        centre_frequency_10hz: 47_400_000,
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
    };
    assert_eq!(
        roundtrip(&KnownDescriptor::TerrestrialDelivery(terrestrial)).tag,
        0x5A
    );

    let t2 = T2Delivery {
        plp_id: 0,
        t2_system_id: 1,
        extended: Some(T2Extended {
            siso_miso: 0,
            bandwidth: 1,
            guard_interval: 2,
            transmission_mode: 3,
            other_frequency: false,
            tfs: false,
        }),
        cells: vec![0, 1, 0x12, 0x34, 0],
    };
    let raw = roundtrip(&KnownDescriptor::T2Delivery(t2));
    assert_eq!((raw.tag, raw.data[0]), (0x7F, 0x04));
    // Other extension descriptors are not decoded; an empty one is malformed.
    assert_eq!(
        Descriptor {
            tag: tag::EXTENSION,
            data: vec![0x05, 1, 2]
        }
        .known(),
        Ok(None)
    );
    assert!(
        Descriptor {
            tag: tag::EXTENSION,
            data: vec![]
        }
        .known()
        .is_err()
    );
}

/// The transport stream loop a mux writes for one of its multiplexes.
fn mux_stream(tsid: u16, services: u16, first_lcn: u16) -> NitTransportStream {
    let ids: Vec<u16> = (0..services).map(|i| tsid * 100 + i).collect();
    let list: Vec<ServiceListEntry> = ids
        .iter()
        .map(|&service_id| ServiceListEntry {
            service_id,
            service_type: 0x19,
        })
        .collect();
    let lcns: Vec<LcnEntry> = ids
        .iter()
        .zip(first_lcn..)
        .map(|(&id, lcn)| entry(id, true, lcn))
        .collect();
    let mut descriptors = service_list_descriptors(&list).expect("service list");
    descriptors.push(
        KnownDescriptor::CableDelivery(
            CableDelivery::new(
                330_000 + u32::from(tsid) * 8000,
                6900,
                cable_modulation::QAM256,
                fec::AUTO,
            )
            .expect("fits"),
        )
        .to_descriptor()
        .expect("descriptor"),
    );
    descriptors.extend(lcn_descriptors(LcnLayout::Eacem, &lcns).expect("lcn"));
    NitTransportStream {
        transport_stream_id: tsid,
        original_network_id: 0x2210,
        descriptors,
    }
}

fn nit(streams: Vec<NitTransportStream>) -> Nit {
    Nit {
        actual: true,
        network_id: 0x3001,
        version: 4,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        network_descriptors: vec![
            KnownDescriptor::NetworkName(DvbString::encode("Example Net", Charset::Iso6937))
                .to_descriptor()
                .expect("descriptor"),
        ],
        transport_streams: streams,
    }
}

#[test]
fn nit_with_three_transport_streams_and_sixty_services_fits_one_section() {
    let nit = nit((1..=3).map(|t| mux_stream(t, 20, t * 100)).collect());
    let sections = nit.to_sections().expect("split");
    assert_eq!(sections.len(), 1);
    let back = Nit::parse(&sections[0]).expect("parse");
    assert_eq!(back.transport_streams.len(), 3);
    let total: usize = back
        .transport_streams
        .iter()
        .map(|t| t.service_list().len())
        .sum();
    assert_eq!(total, 60);
    assert_eq!(back.transport_streams[2].logical_channels()[0].lcn, 300);
    assert_eq!(back.network_name().as_deref(), Some("Example Net"));
}

#[test]
fn nit_with_three_big_transport_streams_splits_and_merges() {
    // 3 x 60 services: about 500 bytes per transport stream, so it needs two sections.
    let nit = nit((1..=3).map(|t| mux_stream(t, 60, t * 100)).collect());
    let sections = nit.to_sections().expect("split");
    assert!(sections.len() >= 2, "{} sections", sections.len());
    let parsed: Vec<Nit> = sections
        .iter()
        .map(|s| {
            assert!(s.len() <= 1024);
            Nit::parse(s).expect("parse")
        })
        .collect();
    assert_eq!(parsed[0].network_name().as_deref(), Some("Example Net"));
    assert!(parsed[1..].iter().all(|p| p.network_descriptors.is_empty()));
    let merged = Nit::merge(&parsed).expect("merge");
    assert_eq!(merged, nit);
    let services: usize = merged
        .transport_streams
        .iter()
        .map(|t| t.service_list().len())
        .sum();
    assert_eq!(services, 180);
    // No transport stream is split over two sections.
    for p in &parsed {
        for t in &p.transport_streams {
            assert_eq!(t.service_list().len(), 60);
            assert_eq!(t.logical_channels().len(), 60);
        }
    }
}

#[test]
fn sdt_with_many_services_splits_and_merges() {
    let services: Vec<SdtService> = (0..40)
        .map(|i| SdtService {
            service_id: 100 + i,
            eit_schedule: true,
            eit_present_following: true,
            running_status: 4,
            free_ca_mode: false,
            descriptors: vec![
                KnownDescriptor::Service(ServiceDescriptor::new(
                    0x19,
                    "Example",
                    &format!("Channel number {i} with a long name"),
                    Charset::Utf8,
                ))
                .to_descriptor()
                .expect("descriptor"),
            ],
        })
        .collect();
    let sdt = Sdt {
        actual: true,
        transport_stream_id: 1001,
        original_network_id: 0x2210,
        version: 3,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services,
    };
    let sections = sdt.to_sections().expect("split");
    assert!(sections.len() >= 2);
    let parsed: Vec<Sdt> = sections
        .iter()
        .map(|s| {
            assert!(s.len() <= 1024);
            Sdt::parse(s).expect("parse")
        })
        .collect();
    assert_eq!(Sdt::merge(&parsed).expect("merge"), sdt);
}

/// Writes the tables a mux builds (3 x 60-service NIT in two sections, a multi-section SDT,
/// TDT and TOT) to a TS and lets TSDuck's `tstables` read it. Skipped, with a message, when
/// `tstables` is not installed.
#[test]
fn tsduck_reads_the_generated_tables() {
    use gammity_ts::SectionPacketizer;
    use gammity_ts::psi::tdt_tot::Tdt;
    use gammity_ts::psi::{PID_NIT, PID_SDT, PID_TDT};
    use std::collections::HashMap;
    use std::process::Command;

    let probe = Command::new("tstables").arg("--version").output();
    if probe.is_err() {
        eprintln!("SKIPPED tsduck_reads_the_generated_tables: tstables (TSDuck) not installed");
        return;
    }

    let mut tables: Vec<(u16, Vec<u8>)> = Vec::new();
    let nit = nit((1..=3).map(|t| mux_stream(t, 60, t * 100)).collect());
    tables.extend(
        nit.to_sections()
            .expect("nit")
            .into_iter()
            .map(|s| (PID_NIT, s)),
    );

    // NorDig v2 variant of the first transport stream, as a second NIT version.
    let v2 = Nit {
        version: 5,
        transport_streams: vec![{
            let mut ts = mux_stream(1, 3, 1);
            ts.descriptors.retain(|d| d.tag != tag::LOGICAL_CHANNEL);
            ts.descriptors
                .retain(|d| d.tag != tag::PRIVATE_DATA_SPECIFIER);
            let entries = [
                entry(100, true, 1),
                entry(101, true, 2),
                entry(102, false, 3),
            ];
            ts.descriptors.extend(
                lcn_v2_descriptors(1, &DvbString::from("Main"), *b"NLD", &entries).expect("v2"),
            );
            ts
        }],
        ..nit
    };
    tables.extend(
        v2.to_sections()
            .expect("nit")
            .into_iter()
            .map(|s| (PID_NIT, s)),
    );

    let services: Vec<SdtService> = (0..40)
        .map(|i| SdtService {
            service_id: 100 + i,
            eit_schedule: false,
            eit_present_following: true,
            running_status: 4,
            free_ca_mode: false,
            descriptors: vec![
                KnownDescriptor::Service(ServiceDescriptor::new(
                    0x19,
                    "Example",
                    &format!("Channel number {i} with a long name"),
                    Charset::Iso6937,
                ))
                .to_descriptor()
                .expect("descriptor"),
            ],
        })
        .collect();
    let sdt = Sdt {
        actual: true,
        transport_stream_id: 1001,
        original_network_id: 0x2210,
        version: 3,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services,
    };
    tables.extend(
        sdt.to_sections()
            .expect("sdt")
            .into_iter()
            .map(|s| (PID_SDT, s)),
    );

    let utc = UtcTime::from_unix(1_764_288_000).expect("time");
    tables.push((PID_TDT, Tdt { utc }.to_section()));
    let tot = Tot {
        utc,
        descriptors: vec![
            KnownDescriptor::LocalTimeOffset(vec![LocalTimeOffsetEntry {
                country: *b"NLD",
                region_id: 0,
                negative: false,
                offset_minutes: 60,
                time_of_change: UtcTime::from_unix(1_774_746_000).expect("time"),
                next_offset_minutes: 120,
            }])
            .to_descriptor()
            .expect("descriptor"),
        ],
    };
    tables.push((PID_TDT, tot.to_section().expect("tot")));

    let mut ts = Vec::new();
    let mut cc: HashMap<u16, u8> = HashMap::new();
    for (pid, section) in &tables {
        let next = SectionPacketizer::new(*pid).expect("pid").packetize(
            section,
            cc.get(pid).copied().unwrap_or(0),
            &mut ts,
        );
        cc.insert(*pid, next);
    }
    let path = std::env::temp_dir().join(format!("gammity-mux-si-{}.ts", std::process::id()));
    std::fs::write(&path, &ts).expect("write TS");
    let out = Command::new("tstables")
        .args([
            "--all-sections",
            "--pid",
            "0x10",
            "--pid",
            "0x11",
            "--pid",
            "0x14",
        ])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let out = out.expect("run tstables");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "tstables failed:\n{stderr}");
    assert!(
        !stderr.to_lowercase().contains("error"),
        "tstables reported errors:\n{stderr}"
    );
    let text = stdout.to_lowercase();
    for needle in [
        "nit actual",
        "sdt actual",
        "local time offset",
        "cable delivery system",
        "service list",
        "logical channel number (0x83",
        "nordig logical channel (v2)",
        "private data specifier",
        "channel number: 100",
        "frequency: 338.0000 mhz",
    ] {
        assert!(text.contains(needle), "{needle:?} missing in:\n{stdout}");
    }
}

#[test]
fn tot_with_local_time_offset_is_byte_exact() {
    let lto = KnownDescriptor::LocalTimeOffset(vec![LocalTimeOffsetEntry {
        country: *b"NLD",
        region_id: 0,
        negative: false,
        offset_minutes: 60,
        time_of_change: UtcTime::from_unix(1_774_746_000).expect("time"),
        next_offset_minutes: 120,
    }]);
    let tot = Tot {
        utc: UtcTime::from_unix(1_764_288_000).expect("time"),
        descriptors: vec![lto.to_descriptor().expect("descriptor")],
    };
    let bytes = tot.to_section().expect("serialize");
    let back = Tot::parse(&bytes).expect("parse");
    assert_eq!(back, tot);
    assert_eq!(back.to_section().expect("serialize"), bytes);
}
