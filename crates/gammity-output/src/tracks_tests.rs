//! Tests of the per-request track filter on a TS segment: which PIDs survive, what the PMT
//! lists, that the continuity counters stay continuous and the bytes of a kept stream are the
//! input's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use gammity_core::TsChunk;
use gammity_ts::Descriptor;
use gammity_ts::descriptor::tag;
use gammity_ts::psi::pat::{Pat, PatEntry};
use gammity_ts::psi::pmt::PmtStream;
use gammity_ts::section::{SectionAssembler, SectionPacketizer};
use gammity_ts::{Pmt, TsPacket};

use crate::tracks::{filter_segment, parse, total_len};

const PMT_PID: u16 = 0x100;
const VIDEO: u16 = 0x101;
const AUDIO_NLD: u16 = 0x102;
const AUDIO_ENG: u16 = 0x103;
const TTX: u16 = 0x105;

fn es(stream_type: u8, pid: u16, descriptors: Vec<Descriptor>) -> PmtStream {
    PmtStream {
        stream_type,
        pid,
        descriptors,
    }
}

fn lang(code: &[u8; 3]) -> Descriptor {
    let mut d = code.to_vec();
    d.push(0);
    Descriptor::new(tag::ISO_639_LANGUAGE, d).unwrap()
}

fn pmt() -> Pmt {
    Pmt {
        program_number: 1,
        version: 2,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO,
        program_descriptors: vec![],
        streams: vec![
            es(0x1B, VIDEO, vec![]),
            es(0x0F, AUDIO_NLD, vec![lang(b"nld")]),
            es(0x0F, AUDIO_ENG, vec![lang(b"eng")]),
            es(
                0x06,
                TTX,
                vec![Descriptor::new(tag::TELETEXT, vec![b'n', b'l', b'd', 0x09, 0x00]).unwrap()],
            ),
        ],
    }
}

fn payload_packet(pid: u16, cc: u8, fill: u8) -> [u8; 188] {
    let mut p = [fill; 188];
    p[0] = 0x47;
    p[1] = ((pid >> 8) & 0x1F) as u8;
    p[2] = pid as u8;
    p[3] = 0x10 | (cc & 0x0F);
    p
}

/// One segment: PAT, PMT, then `rounds` rounds of one payload packet per stream, the way the
/// cutter delivers one.
fn segment(rounds: u8, start_cc: u8) -> Vec<u8> {
    let mut ts = Vec::new();
    let pat = Pat::new(
        7,
        3,
        vec![PatEntry {
            program_number: 1,
            pid: PMT_PID,
        }],
    );
    SectionPacketizer::new(0)
        .unwrap()
        .packetize(&pat.to_section().unwrap(), 0, &mut ts);
    SectionPacketizer::new(PMT_PID)
        .unwrap()
        .packetize(&pmt().to_section().unwrap(), 0, &mut ts);
    for round in 0..rounds {
        for s in &pmt().streams {
            ts.extend_from_slice(&payload_packet(
                s.pid,
                start_cc.wrapping_add(round),
                s.pid as u8,
            ));
        }
    }
    ts
}

struct Out {
    /// Packets per PID, in order.
    packets: BTreeMap<u16, Vec<[u8; 188]>>,
    pmt: Option<Pmt>,
}

fn read(parts: &[Bytes]) -> Out {
    let mut packets: BTreeMap<u16, Vec<[u8; 188]>> = BTreeMap::new();
    let mut asm = SectionAssembler::default();
    let mut pmt_section = None;
    for part in parts {
        assert_eq!(part.len() % 188, 0);
        for p in part.as_chunks::<188>().0.iter().copied() {
            let packet = TsPacket::new(&p);
            let pid = packet.pid();
            if pid == PMT_PID {
                asm.push(&packet, |s| pmt_section = Some(s.to_vec()));
            }
            packets.entry(pid).or_default().push(p);
        }
    }
    Out {
        packets,
        pmt: pmt_section.map(|s| Pmt::parse(&s).expect("a PMT with a valid CRC")),
    }
}

fn filtered(spec: (Option<&str>, Option<&str>), ts: &[u8]) -> Out {
    let filter = parse(spec.0, spec.1).unwrap().filter().unwrap();
    let parts = filter_segment(&[Bytes::copy_from_slice(ts)], &filter, &[]);
    read(&parts)
}

fn pids(out: &Out) -> BTreeSet<u16> {
    out.packets.keys().copied().collect()
}

fn listed(out: &Out) -> Vec<u16> {
    out.pmt
        .as_ref()
        .expect("a PMT")
        .streams
        .iter()
        .map(|s| s.pid)
        .collect()
}

fn continuous(packets: &[[u8; 188]]) -> bool {
    packets
        .windows(2)
        .all(|w| (w[0][3] & 0x0F).wrapping_add(1) & 0x0F == w[1][3] & 0x0F)
}

#[test]
fn only_the_chosen_pids_are_copied_and_the_pmt_lists_them() {
    let ts = segment(5, 14);
    // Second audio stream and the first video stream (the PCR stream).
    let out = filtered((Some("a2v1"), None), &ts);
    assert_eq!(pids(&out), BTreeSet::from([0, PMT_PID, VIDEO, AUDIO_ENG]));
    assert_eq!(listed(&out), [VIDEO, AUDIO_ENG]);
    assert_eq!(out.pmt.as_ref().unwrap().pcr_pid, VIDEO);
    // The kept streams are the input's, byte for byte, and keep their counters (14, 15, 0, ...):
    // the counters stay continuous even across the wrap.
    for pid in [VIDEO, AUDIO_ENG] {
        let got = &out.packets[&pid];
        assert_eq!(got.len(), 5);
        assert!(continuous(got), "{pid:#x}");
        assert_eq!(got[0][3] & 0x0F, 14);
        assert!(got.iter().all(|p| p[4..].iter().all(|b| *b == pid as u8)));
    }
    assert_eq!(out.packets[&PMT_PID].len(), 1);
}

#[test]
fn language_selection_and_text_tracks() {
    let ts = segment(2, 0);
    let out = filtered((None, Some("nld")), &ts);
    assert_eq!(pids(&out), BTreeSet::from([0, PMT_PID, AUDIO_NLD]));
    assert_eq!(listed(&out), [AUDIO_NLD]);
    let out = filtered((Some("v1t1"), Some("eng")), &ts);
    assert_eq!(listed(&out), [VIDEO, AUDIO_ENG, TTX]);
}

#[test]
fn a_selector_without_a_stream_delivers_the_psi_only() {
    let ts = segment(2, 0);
    let out = filtered((Some("a9"), None), &ts);
    assert_eq!(pids(&out), BTreeSet::from([0, PMT_PID]));
    assert!(listed(&out).is_empty());
}

#[test]
fn a_ragged_part_and_a_segment_without_psi_are_safe() {
    let filter = parse(Some("a1"), None).unwrap().filter().unwrap();
    // Media packets only: the filter cannot know the programme, so nothing passes.
    let media: Vec<u8> = (0..4)
        .flat_map(|i| payload_packet(AUDIO_NLD, i, 0xAB))
        .collect();
    assert!(filter_segment(&[Bytes::from(media)], &filter, &[]).is_empty());
    // A part that is not a whole number of packets loses its tail instead of failing.
    let mut ts = segment(2, 0);
    ts.extend_from_slice(&[0x47, 0, 0]);
    let parts = filter_segment(&[Bytes::from(ts)], &filter, &[]);
    assert_eq!(total_len(&parts) % 188, 0);
    assert!(!parts.is_empty());
}

#[test]
fn the_parts_of_a_segment_may_be_cut_anywhere_between_packets() {
    let ts = segment(6, 3);
    let filter = parse(Some("a1"), None).unwrap().filter().unwrap();
    let whole = filter_segment(&[Bytes::copy_from_slice(&ts)], &filter, &[]);
    let pieces: Vec<Bytes> = ts.chunks(188 * 3).map(Bytes::copy_from_slice).collect();
    let split = filter_segment(&pieces, &filter, &[]);
    assert_eq!(whole, split);
}

#[test]
fn a_part_without_psi_is_filtered_with_the_programme_as_seed() {
    // The PAT and PMT of the programme, as the stream's PSI snapshot has them.
    let ts = segment(4, 5);
    let psi_len = 2 * 188;
    let seed = vec![TsChunk::new_unchecked(
        Bytes::copy_from_slice(&ts[..psi_len]),
        std::time::Instant::now(),
    )];
    // A later part of a low-latency segment: media packets only.
    let part = Bytes::copy_from_slice(&ts[psi_len..]);
    let filter = parse(Some("a2"), None).unwrap().filter().unwrap();
    // Without the programme nothing can be told apart; with it, exactly the chosen stream remains
    // and no PAT or PMT is invented for a part that had none.
    assert!(filter_segment(std::slice::from_ref(&part), &filter, &[]).is_empty());
    let out = read(&filter_segment(&[part], &filter, &seed));
    assert_eq!(pids(&out), BTreeSet::from([AUDIO_ENG]));
    assert_eq!(out.packets[&AUDIO_ENG].len(), 4);
    assert!(continuous(&out.packets[&AUDIO_ENG]));
}
