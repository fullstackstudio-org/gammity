//! Byte-exact PAT/PMT roundtrips and packetizer checks against the ffmpeg-generated fixtures
//! in `tests/fixtures/` (see `scripts/gen-fixtures.sh`).

use std::collections::HashMap;
use std::path::PathBuf;

use gammity_ts::packet::{PID_PAT, TS_PACKET_SIZE};
use gammity_ts::psi::pmt::Codec;
use gammity_ts::{Pat, Pmt, SectionAssembler, SectionPacketizer, TsAligner, TsPacket};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Aligns the file through `TsAligner` in awkward chunk sizes and returns the packets.
fn aligned_packets(data: &[u8]) -> Vec<u8> {
    let mut aligner = TsAligner::new();
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(1000) {
        aligner.push_into(chunk, &mut out);
    }
    assert_eq!(aligner.dropped_bytes(), 0);
    assert_eq!(aligner.sync_losses(), 0);
    assert_eq!(out.len(), data.len(), "every byte belongs to a packet");
    out
}

/// First complete section on `pid`, plus the raw packets that carried it.
fn first_section(packets: &[u8], pid: u16) -> (Vec<u8>, Vec<u8>) {
    let mut asm = SectionAssembler::new();
    let mut carried = Vec::new();
    for raw in packets.as_chunks::<TS_PACKET_SIZE>().0.iter() {
        let pkt = TsPacket::from_slice(raw).expect("packet");
        if pkt.pid() != pid {
            continue;
        }
        if pkt.pusi() {
            carried.clear();
        }
        carried.extend_from_slice(raw);
        let mut found = None;
        asm.push(&pkt, |s| {
            if found.is_none() {
                found = Some(s.to_vec());
            }
        });
        if let Some(section) = found {
            return (section, carried);
        }
    }
    panic!("no section on PID {pid:#x}");
}

/// Checks that the packetizer reproduces the muxer's packets for `section` exactly.
fn assert_packetizer_matches(pid: u16, section: &[u8], original: &[u8]) {
    let first = TsPacket::from_slice(original).expect("packet");
    let mut ours = Vec::new();
    let next = SectionPacketizer::new(pid)
        .expect("pid")
        .packetize(section, first.cc(), &mut ours);
    assert_eq!(ours, original, "packetized PID {pid:#x}");
    let count = original.len() / TS_PACKET_SIZE;
    assert_eq!(usize::from(next), (usize::from(first.cc()) + count) % 16);
}

/// Expected elementary streams: PID, codec, language.
type Streams = &'static [(u16, Codec, Option<&'static str>)];

struct Expected {
    file: &'static str,
    tsid: u16,
    programs: &'static [(u16, u16, Streams)],
}

const FIXTURES: &[Expected] = &[
    Expected {
        file: "h264_aac_spts.ts",
        tsid: 1,
        programs: &[(
            1,
            0x1000,
            &[(0x100, Codec::H264, None), (0x101, Codec::AacAdts, None)],
        )],
    },
    Expected {
        file: "mpeg2_mp2_spts.ts",
        tsid: 0x42,
        programs: &[(
            0x0102,
            0x0200,
            &[
                (0x210, Codec::Mpeg2Video, None),
                (0x211, Codec::Mpeg1Audio, Some("nld")),
            ],
        )],
    },
    Expected {
        file: "hevc_ac3_spts.ts",
        tsid: 1,
        programs: &[(
            0x2001,
            0x0FA0,
            &[
                (0xFB0, Codec::Hevc, None),
                (0xFB1, Codec::Ac3, Some("eng")),
                (0xFB2, Codec::Eac3, Some("deu")),
            ],
        )],
    },
    Expected {
        file: "mpts_3programs.ts",
        tsid: 1,
        programs: &[
            (
                101,
                0x0300,
                &[(0x400, Codec::H264, None), (0x401, Codec::AacAdts, None)],
            ),
            (
                102,
                0x0301,
                &[
                    (0x402, Codec::Mpeg2Video, None),
                    (0x403, Codec::Mpeg1Audio, None),
                ],
            ),
            (103, 0x0302, &[(0x404, Codec::AacAdts, None)]),
        ],
    },
];

#[test]
fn pat_pmt_roundtrip_is_byte_exact() {
    for exp in FIXTURES {
        let data = fixture(exp.file);
        let packets = aligned_packets(&data);

        let (pat_bytes, pat_packets) = first_section(&packets, PID_PAT);
        let pat = Pat::parse(&pat_bytes).unwrap_or_else(|e| panic!("{}: PAT: {e}", exp.file));
        assert_eq!(
            pat.to_section().expect("serialize PAT"),
            pat_bytes,
            "{}",
            exp.file
        );
        assert_eq!(pat.transport_stream_id, exp.tsid, "{}", exp.file);
        assert_eq!(pat.programs().count(), exp.programs.len(), "{}", exp.file);
        assert_packetizer_matches(PID_PAT, &pat_bytes, &pat_packets);

        for &(number, pmt_pid, streams) in exp.programs {
            assert_eq!(pat.pmt_pid(number), Some(pmt_pid), "{}", exp.file);
            let (pmt_bytes, pmt_packets) = first_section(&packets, pmt_pid);
            let pmt = Pmt::parse(&pmt_bytes).unwrap_or_else(|e| panic!("{}: PMT: {e}", exp.file));
            assert_eq!(
                pmt.to_section().expect("serialize PMT"),
                pmt_bytes,
                "{} program {number}",
                exp.file
            );
            assert_eq!(pmt.program_number, number);
            assert_packetizer_matches(pmt_pid, &pmt_bytes, &pmt_packets);

            let got: Vec<_> = pmt
                .streams
                .iter()
                .map(|s| {
                    (
                        s.pid,
                        s.codec(),
                        s.language().and_then(|l| l.as_str().map(str::to_owned)),
                    )
                })
                .collect();
            let want: Vec<_> = streams
                .iter()
                .map(|&(pid, codec, lang)| (pid, codec, lang.map(str::to_owned)))
                .collect();
            assert_eq!(got, want, "{} program {number}: {pmt:#?}", exp.file);
        }
    }
}

#[test]
fn every_section_in_the_fixtures_parses() {
    for exp in FIXTURES {
        let packets = aligned_packets(&fixture(exp.file));
        let pmt_pids: Vec<u16> = exp.programs.iter().map(|p| p.1).collect();
        let mut assemblers: HashMap<u16, SectionAssembler> = HashMap::new();
        let mut counts: HashMap<u16, usize> = HashMap::new();
        for raw in packets.as_chunks::<TS_PACKET_SIZE>().0.iter() {
            let pkt = TsPacket::from_slice(raw).expect("packet");
            let pid = pkt.pid();
            if pid != PID_PAT && !pmt_pids.contains(&pid) {
                continue;
            }
            let asm = assemblers.entry(pid).or_default();
            asm.push(&pkt, |s| {
                if pid == PID_PAT {
                    Pat::parse(s).expect("PAT");
                } else {
                    Pmt::parse(s).expect("PMT");
                }
                *counts.entry(pid).or_default() += 1;
            });
        }
        for (pid, asm) in &assemblers {
            assert_eq!(asm.discontinuities(), 0, "{} PID {pid:#x}", exp.file);
            assert_eq!(asm.errors(), 0, "{} PID {pid:#x}", exp.file);
            assert!(counts.get(pid).copied().unwrap_or(0) > 1, "PSI is repeated");
        }
    }
}

#[test]
fn pcr_is_present_and_monotonic() {
    for exp in FIXTURES {
        let packets = aligned_packets(&fixture(exp.file));
        let (pmt_bytes, _) = first_section(&packets, exp.programs[0].1);
        let pmt = Pmt::parse(&pmt_bytes).expect("PMT");
        let mut last = None;
        let mut count = 0;
        for raw in packets.as_chunks::<TS_PACKET_SIZE>().0.iter() {
            let pkt = TsPacket::from_slice(raw).expect("packet");
            if pkt.pid() != pmt.pcr_pid {
                continue;
            }
            if let Some(pcr) = pkt.pcr() {
                if let Some(prev) = last {
                    let delta = pcr.ticks_since(prev);
                    assert!(delta < 27_000_000, "{}: PCR jump {delta}", exp.file);
                }
                last = Some(pcr);
                count += 1;
            }
        }
        assert!(count > 5, "{}: only {count} PCRs", exp.file);
    }
}

#[test]
fn aligner_recovers_from_garbage_in_real_stream() {
    let data = fixture("h264_aac_spts.ts");
    let cut = 50 * TS_PACKET_SIZE;
    let mut corrupted = data[..cut].to_vec();
    corrupted.extend_from_slice(&[0x00, 0x47, 0x12, 0x34, 0x47, 0x47, 0x00]);
    corrupted.extend_from_slice(&data[cut + 100..]); // also lose part of a packet

    let mut aligner = TsAligner::new();
    let mut out = Vec::new();
    for chunk in corrupted.chunks(1316) {
        aligner.push_into(chunk, &mut out);
    }
    assert_eq!(aligner.sync_losses(), 1);
    assert!(aligner.is_locked());
    assert_eq!(out.len() % TS_PACKET_SIZE, 0);
    // Everything before the damage, and everything from the next whole packet on, survives.
    let resume = (cut / TS_PACKET_SIZE + 1) * TS_PACKET_SIZE;
    assert_eq!(&out[..cut], &data[..cut]);
    assert_eq!(&out[cut..], &data[resume..]);
}
