//! Property tests: arbitrary input never panics, and structured input roundtrips.

use gammity_ts::descriptor::Descriptor;
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use gammity_ts::section::LongSection;
use gammity_ts::{
    Pat, PatEntry, Pmt, PmtStream, SectionAssembler, SectionPacketizer, TsAligner, TsPacket,
};
use proptest::prelude::*;

/// Random bytes biased towards the sync byte and PSI-looking values, to reach deeper paths.
fn ts_like_bytes(max: usize) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        prop_oneof![
            4 => any::<u8>(),
            1 => Just(SYNC_BYTE),
            1 => Just(0x00u8),
            1 => Just(0xFFu8),
            1 => Just(0xB0u8),
        ],
        0..max,
    )
}

fn arb_descriptor() -> impl Strategy<Value = Descriptor> {
    (any::<u8>(), prop::collection::vec(any::<u8>(), 0..12))
        .prop_map(|(tag, data)| Descriptor { tag, data })
}

fn arb_pmt() -> impl Strategy<Value = Pmt> {
    (
        any::<u16>(),
        0u8..32,
        any::<bool>(),
        0u16..0x2000,
        prop::collection::vec(arb_descriptor(), 0..4),
        prop::collection::vec(
            (
                any::<u8>(),
                0u16..0x2000,
                prop::collection::vec(arb_descriptor(), 0..4),
            )
                .prop_map(|(stream_type, pid, descriptors)| PmtStream {
                    stream_type,
                    pid,
                    descriptors,
                }),
            0..8,
        ),
    )
        .prop_map(
            |(program_number, version, current_next, pcr_pid, program_descriptors, streams)| Pmt {
                program_number,
                version,
                current_next,
                section_number: 0,
                last_section_number: 0,
                pcr_pid,
                program_descriptors,
                streams,
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn aligner_never_panics(data in ts_like_bytes(4000), split in 1usize..700) {
        let mut aligner = TsAligner::new();
        let mut total = 0usize;
        for chunk in data.chunks(split) {
            aligner.push(chunk, |run| {
                let packets = run.packets();
                assert_eq!(packets.len() % TS_PACKET_SIZE, 0);
                assert!(packets.as_chunks::<TS_PACKET_SIZE>().0.iter().all(|p| p[0] == SYNC_BYTE));
                total += packets.len();
            });
        }
        // Every input byte is either emitted, dropped or still pending.
        let accounted = total as u64 + aligner.dropped_bytes() + aligner.pending() as u64;
        prop_assert_eq!(accounted, data.len() as u64);
    }

    #[test]
    fn packet_accessors_never_panic(raw in prop::array::uniform32(any::<u8>()), fill in any::<u8>()) {
        let mut p = [fill; TS_PACKET_SIZE];
        p[..32].copy_from_slice(&raw);
        let pkt = TsPacket::new(&p);
        let _ = (pkt.pid(), pkt.cc(), pkt.pusi(), pkt.afc(), pkt.scrambling(), pkt.discontinuity());
        if let Some(af) = pkt.adaptation_field() {
            let _ = (af.pcr(), af.opcr(), af.random_access());
        }
        let _ = pkt.payload();
        let _ = pkt.pcr();
    }

    #[test]
    fn assembler_never_panics(data in ts_like_bytes(188 * 12), pid_bits in any::<bool>()) {
        let mut asm = SectionAssembler::new();
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0.iter() {
            let Some(pkt) = TsPacket::from_slice(raw) else { continue };
            asm.push(&pkt, |section| {
                // Whatever comes out must be parse-safe too.
                let _ = LongSection::parse(section);
                let _ = Pat::parse(section);
                let _ = Pmt::parse(section);
                if pid_bits {
                    let _ = Descriptor::parse_loop(section);
                }
            });
        }
    }

    #[test]
    fn assembler_never_panics_with_continuous_cc(
        payloads in prop::collection::vec((any::<bool>(), ts_like_bytes(184)), 1..24),
    ) {
        // Valid headers with a continuous counter, so random payloads reach section reassembly.
        let mut asm = SectionAssembler::new();
        for (i, (pusi, payload)) in payloads.iter().enumerate() {
            let mut p = [0xFFu8; TS_PACKET_SIZE];
            p[0] = SYNC_BYTE;
            p[1] = if *pusi { 0x40 } else { 0x00 };
            p[2] = 0x20;
            p[3] = 0x10 | (i as u8 & 0x0F);
            p[4..4 + payload.len()].copy_from_slice(payload);
            asm.push(&TsPacket::new(&p), |section| {
                let _ = Pmt::parse(section);
            });
        }
        prop_assert_eq!(asm.discontinuities(), 0);
    }

    #[test]
    fn psi_parsers_never_panic(data in ts_like_bytes(1100)) {
        let _ = LongSection::parse(&data);
        let _ = Pat::parse(&data);
        let _ = Pmt::parse(&data);
        if let Ok(descs) = Descriptor::parse_loop(&data) {
            for d in descs {
                let _ = d.known();
            }
        }
    }

    #[test]
    fn psi_parsers_never_panic_with_valid_crc(
        table_id in prop_oneof![Just(0u8), Just(2u8), any::<u8>()],
        body in ts_like_bytes(300),
    ) {
        // Wrap random bodies in a correct header + CRC so the table parsers see them.
        let mut section = Vec::new();
        LongSection {
            table_id,
            private_indicator: false,
            table_id_extension: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body: &body,
        }
        .write(4093, &mut section)
        .expect("write");
        let _ = Pat::parse(&section);
        if let Ok(pmt) = Pmt::parse(&section) {
            // A successfully parsed PMT must serialize back to the same bytes when its
            // reserved bits were already set to 1; at least it must not panic.
            let _ = pmt.to_section();
            for s in &pmt.streams {
                let _ = (s.codec(), s.kind(), s.language());
            }
        }
    }

    #[test]
    fn pmt_roundtrip(pmt in arb_pmt()) {
        let bytes = pmt.to_section().expect("serialize");
        prop_assert_eq!(Pmt::parse(&bytes).expect("parse"), pmt);
    }

    #[test]
    fn pat_roundtrip_through_packets(
        tsid in any::<u16>(),
        version in 0u8..32,
        entries in prop::collection::vec((any::<u16>(), 0u16..0x2000), 0..400),
        cc in 0u8..16,
    ) {
        let entries = entries
            .into_iter()
            .map(|(program_number, pid)| PatEntry { program_number, pid })
            .collect();
        let pat = Pat::new(tsid, version, entries);
        let sections = pat.to_sections().expect("split");
        let mut packets = Vec::new();
        let packetizer = SectionPacketizer::new(0).expect("pid");
        packetizer.packetize_all(sections.iter().map(Vec::as_slice), cc, &mut packets);

        let mut asm = SectionAssembler::new();
        let mut parsed = Vec::new();
        for raw in packets.as_chunks::<TS_PACKET_SIZE>().0.iter() {
            let pkt = TsPacket::from_slice(raw).expect("packet");
            asm.push(&pkt, |s| parsed.push(Pat::parse(s).expect("parse")));
        }
        prop_assert_eq!(parsed.len(), sections.len());
        prop_assert_eq!(Pat::merge(&parsed).expect("merge"), pat);
    }
}
