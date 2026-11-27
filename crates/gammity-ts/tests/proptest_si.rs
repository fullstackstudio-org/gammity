//! Property tests for DVB SI tables, descriptors, text, PES headers and the keyframe scanner:
//! arbitrary input never panics, and structured input roundtrips.

use gammity_ts::descriptor::{Descriptor, KnownDescriptor, tag};
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use gammity_ts::psi::eit::{Eit, EitEvent};
use gammity_ts::psi::nit::NitTransportStream;
use gammity_ts::section::LongSection;
use gammity_ts::text::{self, Charset};
use gammity_ts::{
    BcdDuration, Cat, KeyframeScanner, Nit, PesHeader, Sdt, SdtService, Tdt, Tot, TsPacket,
    UtcTime, VideoCodec,
};
use proptest::prelude::*;

fn arb_descriptor() -> impl Strategy<Value = Descriptor> {
    (
        prop_oneof![
            Just(tag::SERVICE),
            Just(tag::SHORT_EVENT),
            Just(tag::EXTENDED_EVENT),
            Just(tag::LOGICAL_CHANNEL),
            any::<u8>()
        ],
        prop::collection::vec(any::<u8>(), 0..24),
    )
        .prop_map(|(tag, data)| Descriptor { tag, data })
}

fn arb_descriptors() -> impl Strategy<Value = Vec<Descriptor>> {
    prop::collection::vec(arb_descriptor(), 0..4)
}

fn arb_sdt() -> impl Strategy<Value = Sdt> {
    (
        any::<bool>(),
        any::<u16>(),
        any::<u16>(),
        0u8..32,
        prop::collection::vec(
            (any::<u16>(), any::<u8>(), arb_descriptors()).prop_map(
                |(service_id, bits, descriptors)| SdtService {
                    service_id,
                    eit_schedule: bits & 1 != 0,
                    eit_present_following: bits & 2 != 0,
                    running_status: (bits >> 2) & 7,
                    free_ca_mode: bits & 0x20 != 0,
                    descriptors,
                },
            ),
            0..8,
        ),
    )
        .prop_map(
            |(actual, transport_stream_id, original_network_id, version, services)| Sdt {
                actual,
                transport_stream_id,
                original_network_id,
                version,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                services,
            },
        )
}

fn arb_nit() -> impl Strategy<Value = Nit> {
    (
        any::<bool>(),
        any::<u16>(),
        0u8..32,
        arb_descriptors(),
        prop::collection::vec(
            (any::<u16>(), any::<u16>(), arb_descriptors()).prop_map(
                |(transport_stream_id, original_network_id, descriptors)| NitTransportStream {
                    transport_stream_id,
                    original_network_id,
                    descriptors,
                },
            ),
            0..6,
        ),
    )
        .prop_map(
            |(actual, network_id, version, network_descriptors, transport_streams)| Nit {
                actual,
                network_id,
                version,
                current_next: false,
                section_number: 0,
                last_section_number: 0,
                network_descriptors,
                transport_streams,
            },
        )
}

fn arb_eit() -> impl Strategy<Value = Eit> {
    (
        0x4Eu8..=0x6F,
        any::<u16>(),
        any::<[u8; 6]>(),
        prop::collection::vec(
            (
                any::<u16>(),
                any::<[u8; 5]>(),
                any::<[u8; 3]>(),
                any::<u8>(),
                arb_descriptors(),
            )
                .prop_map(|(event_id, start, duration, bits, descriptors)| EitEvent {
                    event_id,
                    start_time: UtcTime(start),
                    duration: BcdDuration(duration),
                    running_status: bits & 7,
                    free_ca_mode: bits & 8 != 0,
                    descriptors,
                }),
            0..6,
        ),
    )
        .prop_map(|(table_id, service_id, ids, events)| Eit {
            table_id,
            service_id,
            version: ids[0] & 0x1F,
            current_next: true,
            section_number: ids[1],
            last_section_number: ids[1],
            transport_stream_id: u16::from_be_bytes([ids[2], ids[3]]),
            original_network_id: 0x2210,
            segment_last_section_number: ids[4],
            last_table_id: ids[5],
            events,
        })
}

/// A string made of characters that `charset` can represent.
fn representable_string(charset: Charset) -> impl Strategy<Value = String> {
    prop::collection::vec(any::<char>(), 0..40).prop_map(move |chars| {
        chars
            .into_iter()
            .filter(|&c| !c.is_control() && text::is_representable(&c.to_string(), charset))
            // The private-use control code points have a meaning of their own.
            .filter(|&c| !('\u{E080}'..='\u{E09F}').contains(&c))
            .collect()
    })
}

/// A string drawn from the upper half of a single-byte table.
fn table_string(charset: Charset) -> impl Strategy<Value = String> {
    prop::collection::vec(0xA0u8..=0xFF, 0..40).prop_map(move |bytes| {
        let mut raw = charset.selector().to_vec();
        raw.push(b'x');
        raw.extend_from_slice(&bytes);
        text::decode(&raw)
            .chars()
            .filter(|&c| c != '\u{FFFD}')
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn si_parsers_never_panic(data in prop::collection::vec(any::<u8>(), 0..600)) {
        let _ = Sdt::parse(&data);
        let _ = Nit::parse(&data);
        let _ = Cat::parse(&data);
        let _ = Eit::parse(&data);
        let _ = Tdt::parse(&data);
        let _ = Tot::parse(&data);
        let _ = PesHeader::parse(&data);
        let _ = text::decode(&data);
        for t in 0..=u8::MAX {
            let _ = KnownDescriptor::parse(t, data.get(..data.len().min(255)).unwrap_or_default());
        }
    }

    #[test]
    fn si_parsers_never_panic_with_valid_crc(
        table_id in prop_oneof![
            Just(0x01u8), Just(0x40), Just(0x41), Just(0x42), Just(0x46), Just(0x4E), 0x50u8..0x70
        ],
        body in prop::collection::vec(
            prop_oneof![4 => any::<u8>(), 1 => Just(0u8), 1 => Just(0xF0u8), 1 => Just(0x48u8)],
            0..400,
        ),
    ) {
        let mut section = Vec::new();
        LongSection {
            table_id,
            private_indicator: true,
            table_id_extension: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body: &body,
        }
        .write(4093, &mut section)
        .expect("write");
        if let Ok(sdt) = Sdt::parse(&section) {
            for s in &sdt.services {
                let _ = (s.name(), s.provider());
            }
            let _ = sdt.to_sections();
        }
        if let Ok(nit) = Nit::parse(&section) {
            let _ = nit.network_name();
            for ts in &nit.transport_streams {
                let _ = (ts.service_list(), ts.logical_channels());
            }
            let _ = nit.to_sections();
        }
        if let Ok(cat) = Cat::parse(&section) {
            let _ = cat.ca_descriptors();
        }
        if let Ok(eit) = Eit::parse(&section) {
            for e in &eit.events {
                let _ = (e.start_unix(), e.end_unix(), e.short_event(), e.extended_text());
            }
        }
        // The same body as a TOT (short section with CRC).
        let mut tot = vec![0x73, 0x70 | ((body.len() + 4) >> 8) as u8 & 0x0F, (body.len() + 4) as u8];
        tot.extend_from_slice(&body);
        let crc = gammity_ts::crc32_mpeg2(&tot);
        tot.extend_from_slice(&crc.to_be_bytes());
        if let Ok(t) = Tot::parse(&tot) {
            let _ = t.local_time_offsets();
        }
    }

    #[test]
    fn exact_descriptors_roundtrip(
        t in prop_oneof![
            Just(tag::NETWORK_NAME), Just(tag::SERVICE_LIST), Just(tag::SERVICE),
            Just(tag::SHORT_EVENT), Just(tag::EXTENDED_EVENT), Just(tag::CONTENT),
            Just(tag::PARENTAL_RATING),
        ],
        data in prop::collection::vec(any::<u8>(), 0..60),
    ) {
        // These descriptors have no reserved bits: whatever parses must encode identically.
        if let Ok(Some(k)) = KnownDescriptor::parse(t, &data) {
            prop_assert_eq!(k.to_descriptor().expect("encode").data, data);
        }
    }

    #[test]
    fn sdt_roundtrip(sdt in arb_sdt()) {
        let bytes = sdt.to_section().expect("serialize");
        prop_assert_eq!(Sdt::parse(&bytes).expect("parse"), sdt);
    }

    #[test]
    fn nit_roundtrip(nit in arb_nit()) {
        let bytes = nit.to_section().expect("serialize");
        prop_assert_eq!(Nit::parse(&bytes).expect("parse"), nit);
    }

    #[test]
    fn eit_roundtrip(eit in arb_eit()) {
        let bytes = eit.to_section().expect("serialize");
        prop_assert_eq!(Eit::parse(&bytes).expect("parse"), eit);
    }

    #[test]
    fn utc_time_roundtrip(secs in 0i64..2_085_978_495) {
        let t = UtcTime::from_unix(secs).expect("in range");
        prop_assert_eq!(t.to_unix(), Some(secs));
    }

    #[test]
    fn utf8_text_roundtrip(s in representable_string(Charset::Utf8)) {
        prop_assert_eq!(text::decode(&text::encode(&s, Charset::Utf8)), s);
    }

    #[test]
    fn iso6937_text_roundtrip(s in representable_string(Charset::Iso6937)) {
        prop_assert_eq!(text::decode(&text::encode(&s, Charset::Iso6937)), s);
    }

    #[test]
    fn iso8859_text_roundtrip(
        part in prop_oneof![1u8..=11, 13u8..=15],
        seed in prop::collection::vec(0xA0u8..=0xFF, 0..40),
    ) {
        let charset = Charset::Iso8859(part);
        let mut raw = charset.selector().to_vec();
        raw.push(b'x');
        raw.extend_from_slice(&seed);
        let s: String = text::decode(&raw).chars().filter(|&c| c != '\u{FFFD}').collect();
        prop_assert!(text::is_representable(&s, charset));
        prop_assert_eq!(text::decode(&text::encode(&s, charset)), s);
    }

    #[test]
    fn iso8859_15_strings_roundtrip(s in table_string(Charset::Iso8859(15))) {
        prop_assert_eq!(text::decode(&text::encode(&s, Charset::Iso8859(15))), s);
    }

    #[test]
    fn bounded_encoding_respects_the_limit(
        s in any::<String>(),
        max in 0usize..64,
        charset in prop_oneof![Just(Charset::Utf8), Just(Charset::Iso6937), Just(Charset::Iso8859(2))],
    ) {
        let (bytes, used) = text::encode_bounded(&s, charset, max);
        prop_assert!(bytes.len() <= max);
        prop_assert!(s.is_char_boundary(used));
    }

    #[test]
    fn keyframe_scanner_never_panics(
        packets in prop::collection::vec(prop::collection::vec(any::<u8>(), 184), 1..20),
        flags in prop::collection::vec(any::<u8>(), 20),
        codec in prop_oneof![Just(VideoCodec::H264), Just(VideoCodec::Hevc), Just(VideoCodec::Mpeg2)],
    ) {
        let mut scanner = KeyframeScanner::new(codec);
        for (i, payload) in packets.iter().enumerate() {
            let mut p = [0u8; TS_PACKET_SIZE];
            p[0] = SYNC_BYTE;
            p[1] = flags[i] & 0x40;
            p[2] = 0x20;
            // Random adaptation field control and scrambling bits.
            p[3] = (flags[i] & 0xF0) | (i as u8 & 0x0F);
            p[4..].copy_from_slice(payload);
            if let Some(f) = scanner.push(&TsPacket::new(&p)) {
                prop_assert!(f.pes_start_packet <= i as u64);
            }
        }
        prop_assert_eq!(scanner.packets(), packets.len() as u64);
    }
}
