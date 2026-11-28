use super::*;
use crate::scte35::descriptor::tag;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// A `splice_insert` with a break duration and an avail descriptor (the common example of
/// the SCTE 35 tooling, base64 `/DAvAAAAAAAA///wFAVIAACPf+/+c2nALv4AUsz1AAAAAAAKAAhDVUVJAAABNWLbowo=`).
const INSERT: &str = "fc302f000000000000fffff014054800008f7feffe7369c02efe0052ccf500000000000a0008435545490000013562dba30a";
/// A `time_signal` with a Provider Placement Opportunity Start segmentation descriptor (TI UPID).
const SIGNAL: &str = "fc3034000000000000fffff00506fe72bd0050001e021c435545494800008e7fcf0001a599b00808000000002ca0a18a3402009ac9d17e";

fn roundtrip(s: &SpliceInfoSection) -> SpliceInfoSection {
    let bytes = s.to_bytes().unwrap();
    assert_eq!(crc32_mpeg2(&bytes), 0, "CRC");
    let back = SpliceInfoSection::parse(&bytes).unwrap();
    assert_eq!(&back, s);
    assert_eq!(back.to_bytes().unwrap(), bytes, "stable bytes");
    back
}

#[test]
fn parses_a_known_splice_insert_and_writes_it_back_byte_exact() {
    let data = unhex(INSERT);
    let s = SpliceInfoSection::parse(&data).unwrap();
    assert_eq!(s.tier, 0xFFF);
    assert_eq!(s.pts_adjustment, 0);
    let SpliceCommand::Insert(i) = s.command().unwrap() else {
        panic!("{s:?}")
    };
    assert_eq!(i.event_id, 0x4800_008F);
    assert!(i.out_of_network && !i.immediate && !i.cancel);
    assert_eq!(i.program_time, Some(0x0_7369_C02E));
    assert_eq!(
        i.break_duration,
        Some(BreakDuration {
            auto_return: true,
            duration: 0x0052_CCF5
        })
    );
    assert_eq!(s.descriptors(), &[SpliceDescriptor::Avail(0x135)]);
    assert_eq!(
        s.cue(),
        Some(Cue::Out {
            duration: Some(0x0052_CCF5)
        })
    );
    assert_eq!(s.splice_pts(), Some(0x0_7369_C02E));
    assert_eq!(s.event_id(), Some(0x4800_008F));
    assert_eq!(s.to_bytes().unwrap(), data);
}

#[test]
fn parses_a_known_time_signal_with_segmentation_and_writes_it_back() {
    let data = unhex(SIGNAL);
    let s = SpliceInfoSection::parse(&data).unwrap();
    assert_eq!(
        s.command(),
        Some(&SpliceCommand::TimeSignal(Some(0x0_72BD_0050)))
    );
    let seg = s.segmentations().next().unwrap();
    assert_eq!(seg.event_id, 0x4800_008E);
    assert_eq!(seg.type_id, segmentation_type::PROVIDER_PO_START);
    assert_eq!(seg.duration, Some(0x0000_01A5_99B0));
    assert_eq!(seg.upid.upid_type, 0x08);
    assert_eq!(seg.upid.data, unhex("000000002ca0a18a"));
    assert_eq!(seg.segment_num, 2);
    assert_eq!(seg.sub_segment, None, "absent in this older section");
    let r = seg.restrictions.unwrap();
    assert!(!r.web_delivery_allowed && r.no_regional_blackout && r.archive_allowed);
    assert_eq!(r.device_restrictions, 3);
    assert_eq!(
        s.cue(),
        Some(Cue::Out {
            duration: Some(0x0000_01A5_99B0)
        })
    );
    assert_eq!(s.to_bytes().unwrap(), data);
}

#[test]
fn crc_errors_and_garbage_are_rejected() {
    let mut data = unhex(INSERT);
    data[10] ^= 0x01;
    assert_eq!(SpliceInfoSection::parse(&data), Err(Scte35Error::Crc));
    assert_eq!(
        SpliceInfoSection::parse(&[0x02, 0xB0, 0x0D]),
        Err(Scte35Error::TableId(0x02))
    );
    assert!(SpliceInfoSection::parse(&[0xFC, 0x30]).is_err());
    let data = unhex(INSERT);
    assert_eq!(
        SpliceInfoSection::parse(&data[..20]),
        Err(Scte35Error::Length)
    );
    // Arbitrary bytes never panic.
    for n in 0..data.len() {
        let mut d = data.clone();
        d[n] = d[n].wrapping_add(0x5A);
        let _ = SpliceInfoSection::parse(&d);
    }
}

#[test]
fn every_command_roundtrips() {
    let commands = vec![
        SpliceCommand::Null,
        SpliceCommand::BandwidthReservation,
        SpliceCommand::TimeSignal(None),
        SpliceCommand::TimeSignal(Some(PTS_MASK)),
        SpliceCommand::Insert(SpliceInsert::program(7, true, None)),
        SpliceCommand::Insert(SpliceInsert {
            break_duration: Some(BreakDuration {
                auto_return: false,
                duration: 30 * PTS_HZ,
            }),
            unique_program_id: 0x1234,
            avail_num: 1,
            avails_expected: 2,
            ..SpliceInsert::program(8, true, Some(0x1_0000_0001))
        }),
        SpliceCommand::Insert(SpliceInsert {
            components: Some(vec![
                SpliceComponent {
                    tag: 1,
                    time: Some(900),
                },
                SpliceComponent {
                    tag: 2,
                    time: Some(1800),
                },
            ]),
            program_time: None,
            ..SpliceInsert::program(9, false, Some(0))
        }),
        SpliceCommand::Insert(SpliceInsert {
            components: Some(vec![SpliceComponent { tag: 5, time: None }]),
            ..SpliceInsert::program(10, true, None)
        }),
        SpliceCommand::Insert(SpliceInsert {
            cancel: true,
            out_of_network: false,
            immediate: false,
            program_time: None,
            ..SpliceInsert::program(11, false, None)
        }),
        SpliceCommand::Schedule(vec![
            ScheduledEvent {
                event_id: 1,
                cancel: false,
                out_of_network: true,
                utc_splice_time: Some(1_400_000_000),
                components: None,
                break_duration: Some(BreakDuration {
                    auto_return: true,
                    duration: 60 * PTS_HZ,
                }),
                unique_program_id: 3,
                avail_num: 1,
                avails_expected: 1,
            },
            ScheduledEvent {
                event_id: 2,
                cancel: false,
                out_of_network: false,
                utc_splice_time: None,
                components: Some(vec![(1, 1_400_000_060), (2, 1_400_000_061)]),
                break_duration: None,
                unique_program_id: 3,
                avail_num: 0,
                avails_expected: 0,
            },
            ScheduledEvent {
                event_id: 3,
                cancel: true,
                out_of_network: false,
                utc_splice_time: None,
                components: None,
                break_duration: None,
                unique_program_id: 0,
                avail_num: 0,
                avails_expected: 0,
            },
        ]),
        SpliceCommand::Private {
            identifier: 0x4142_4344,
            data: vec![1, 2, 3, 4, 5],
        },
        SpliceCommand::Unknown {
            command_type: 0x42,
            data: vec![9, 8, 7],
        },
    ];
    for command in commands {
        let mut s = SpliceInfoSection::new(command);
        s.pts_adjustment = 0x1_2345_6789;
        s.tier = 0x123;
        s.sap_type = 1;
        roundtrip(&s);
    }
}

#[test]
fn every_descriptor_roundtrips() {
    let descriptors = vec![
        SpliceDescriptor::Avail(0xDEAD_BEEF),
        SpliceDescriptor::Dtmf {
            preroll: 50,
            chars: b"121#".to_vec(),
        },
        SpliceDescriptor::Time {
            tai_seconds: 0x0000_6543_2100,
            tai_ns: 500_000_000,
            utc_offset: 37,
        },
        SpliceDescriptor::Segmentation(SegmentationDescriptor {
            sub_segment: Some((1, 3)),
            segment_num: 1,
            segments_expected: 4,
            upid: Upid {
                upid_type: 0x0C,
                data: vec![0x41, 0x42, 0x43, 0x44, 0xAA],
            },
            restrictions: Some(SegmentationRestrictions {
                web_delivery_allowed: true,
                no_regional_blackout: false,
                archive_allowed: true,
                device_restrictions: 2,
            }),
            ..SegmentationDescriptor::new(
                1,
                segmentation_type::DISTRIBUTOR_PO_START,
                Some(0xFF_FFFF_FFFF),
            )
        }),
        SpliceDescriptor::Segmentation(SegmentationDescriptor {
            components: Some(vec![(1, 0), (2, PTS_MASK)]),
            upid: Upid {
                upid_type: 0x03,
                data: b"ABCD01234567".to_vec(),
            },
            ..SegmentationDescriptor::new(2, segmentation_type::PROGRAM_START, None)
        }),
        SpliceDescriptor::Segmentation(SegmentationDescriptor {
            cancel: true,
            ..SegmentationDescriptor::new(3, 0, None)
        }),
        SpliceDescriptor::Other {
            tag: 0x04,
            identifier: CUEI,
            data: vec![0x10, 0x01, 0x65, 0x6E, 0x67, 0x00],
        },
        SpliceDescriptor::Other {
            tag: 0x80,
            identifier: 0x5850_5459,
            data: vec![1, 2],
        },
    ];
    let mut s = SpliceInfoSection::new(SpliceCommand::TimeSignal(Some(123_456)));
    if let Payload::Clear { descriptors: d, .. } = &mut s.payload {
        *d = descriptors;
    }
    let back = roundtrip(&s);
    assert_eq!(back.descriptors().len(), 8);
    assert_eq!(back.descriptors()[6].tag(), 0x04);
}

#[test]
fn time_signal_cues_follow_the_segmentation_type() {
    let with = |type_id: u8, duration: Option<u64>| {
        let mut s = SpliceInfoSection::new(SpliceCommand::TimeSignal(Some(1000)));
        if let Payload::Clear { descriptors, .. } = &mut s.payload {
            descriptors.push(SpliceDescriptor::Segmentation(SegmentationDescriptor::new(
                5, type_id, duration,
            )));
        }
        s
    };
    assert_eq!(
        with(segmentation_type::PROVIDER_AD_START, Some(900)).cue(),
        Some(Cue::Out {
            duration: Some(900)
        })
    );
    assert_eq!(
        with(segmentation_type::BREAK_END, None).cue(),
        Some(Cue::In)
    );
    assert_eq!(with(segmentation_type::PROGRAM_START, None).cue(), None);
    assert_eq!(with(0x22, None).event_id(), Some(5));
    assert_eq!(
        SpliceInfoSection::new(SpliceCommand::Null).cue(),
        None,
        "heartbeat"
    );
}

#[test]
fn encrypted_sections_pass_through_untouched() {
    // A clear section turned into an "encrypted" one: the bytes after the tier stay opaque.
    let clear = SpliceInfoSection::new(SpliceCommand::Insert(SpliceInsert::program(
        1,
        true,
        Some(900),
    )))
    .to_bytes()
    .unwrap();
    let mut data = clear[..clear.len() - 4].to_vec();
    data[4] |= 0x80 | (3 << 1); // encrypted_packet, algorithm 3
    data[9] = 7; // cw_index
    data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]); // E_CRC_32 (part of the opaque bytes)
    let len = data.len() - 3 + 4;
    data[1] = (data[1] & 0xF0) | (len >> 8) as u8;
    data[2] = len as u8;
    let crc = crc32_mpeg2(&data);
    data.extend_from_slice(&crc.to_be_bytes());

    let s = SpliceInfoSection::parse(&data).unwrap();
    assert!(s.encrypted());
    assert_eq!(s.command(), None);
    assert_eq!(s.cue(), None);
    let Payload::Encrypted {
        algorithm,
        cw_index,
        ..
    } = &s.payload
    else {
        panic!()
    };
    assert_eq!((*algorithm, *cw_index), (3, 7));
    assert_eq!(s.to_bytes().unwrap(), data, "byte exact");
}

#[test]
fn pts_adjustment_correction_shifts_the_splice_time_and_fixes_the_crc() {
    let mut s = SpliceInfoSection::new(SpliceCommand::TimeSignal(Some(PTS_MASK - 100)));
    s.pts_adjustment = 50;
    let mut bytes = s.to_bytes().unwrap();
    assert_eq!(s.splice_pts(), Some(PTS_MASK - 50));

    adjust_pts(&mut bytes, 200).unwrap();
    let moved = SpliceInfoSection::parse(&bytes).unwrap();
    assert_eq!(moved.pts_adjustment, 250);
    assert_eq!(moved.splice_pts(), Some(149), "wraps at 2^33");

    adjust_pts(&mut bytes, -300).unwrap();
    let back = SpliceInfoSection::parse(&bytes).unwrap();
    assert_eq!(back.pts_adjustment, PTS_MASK - 49, "negative wraps too");
    assert_eq!(back.splice_pts(), Some(PTS_MASK - 150));

    let mut enc = unhex(INSERT);
    enc[4] |= 0x80;
    let n = enc.len();
    let crc = crc32_mpeg2(&enc[..n - 4]);
    enc[n - 4..].copy_from_slice(&crc.to_be_bytes());
    adjust_pts(&mut enc, 90_000).unwrap();
    let e = SpliceInfoSection::parse(&enc).unwrap();
    assert!(e.encrypted());
    assert_eq!(e.pts_adjustment, 90_000);
    assert_eq!(
        adjust_pts(&mut [0x00, 0x00], 1),
        Err(Scte35Error::TableId(0))
    );
}

#[test]
fn legacy_unknown_command_length_is_accepted() {
    let s = SpliceInfoSection::new(SpliceCommand::Insert(SpliceInsert::program(
        3,
        false,
        Some(1234),
    )));
    let mut bytes = s.to_bytes().unwrap();
    bytes[11] |= 0x0F;
    bytes[12] = 0xFF;
    let n = bytes.len();
    let crc = crc32_mpeg2(&bytes[..n - 4]);
    bytes[n - 4..].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(SpliceInfoSection::parse(&bytes).unwrap(), s);
}

#[test]
fn upids_have_a_readable_form() {
    let u = |t: u8, d: &[u8]| {
        Upid {
            upid_type: t,
            data: d.to_vec(),
        }
        .display()
    };
    assert_eq!(u(0x03, b"ABCD01234567"), "ABCD01234567");
    assert_eq!(
        u(0x08, &[0, 0, 0, 0, 0x2C, 0xA0, 0xA1, 0x8A]),
        "0x000000002CA0A18A"
    );
    assert_eq!(
        u(0x0A, &[0x14, 0x78, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01]),
        "10.5240/0000-0000-0000-0000-0001"
    );
    assert_eq!(
        u(0x0D, &[0x03, 2, b'A', b'B', 0x0F, 3, b'u', b'r', b'n']),
        "Ad-ID: AB | URI: urn"
    );
    assert_eq!(upid_type_name(0x0F), "URI");
    assert_eq!(
        segmentation_type_name(0x34),
        "Provider Placement Opportunity Start"
    );
    assert_eq!(tag::SEGMENTATION, 2);
}

#[test]
fn scte35_streams_are_found_in_a_pmt() {
    use crate::psi::pmt::PmtStream;
    let s = |t: u8, d: Vec<crate::Descriptor>| PmtStream {
        stream_type: t,
        pid: 0x1F4,
        descriptors: d,
    };
    assert!(is_scte35_stream(&s(0x86, vec![])));
    assert!(is_scte35_stream(&s(0x06, vec![cuei_registration()])));
    assert!(!is_scte35_stream(&s(0x06, vec![])));
    assert!(!is_scte35_stream(&s(0x1B, vec![])));
    assert_eq!(hex(&[0xFC, 0x30]), "0xFC30");
}
