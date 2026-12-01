//! Tests of the component filter: every component, the PSI rewrites (CRC, versions), PID
//! changes and the combination of filters.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gammity_ts::Descriptor;
use gammity_ts::descriptor::tag;
use gammity_ts::psi::pat::{Pat, PatEntry};
use gammity_ts::psi::pmt::PmtStream;
use gammity_ts::psi::sdt::{Sdt, SdtService};
use gammity_ts::psi::tdt_tot::{Tdt, UtcTime};
use gammity_ts::section::{LongSection, SectionAssembler, SectionPacketizer};

use super::*;

const PMT_PID: u16 = 0x100;
const VIDEO: u16 = 0x101;
const AUDIO_NLD: u16 = 0x102;
const AUDIO_ENG: u16 = 0x103;
const SCTE: u16 = 0x104;
const TTX: u16 = 0x105;
const ECM: u16 = 0x1F0;
const EMM: u16 = 0x1F1;

fn lang(code: &[u8; 3]) -> Descriptor {
    let mut d = code.to_vec();
    d.push(0);
    Descriptor::new(tag::ISO_639_LANGUAGE, d).unwrap()
}

fn ca(pid: u16) -> Descriptor {
    let p = pid.to_be_bytes();
    Descriptor::new(tag::CA, vec![0x0B, 0x00, 0xE0 | p[0], p[1]]).unwrap()
}

fn cuei() -> Descriptor {
    Descriptor::new(tag::REGISTRATION, b"CUEI".to_vec()).unwrap()
}

fn es(stream_type: u8, pid: u16, descriptors: Vec<Descriptor>) -> PmtStream {
    PmtStream {
        stream_type,
        pid,
        descriptors,
    }
}

fn pmt(version: u8, eng_pid: u16) -> Pmt {
    Pmt {
        program_number: 1,
        version,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO,
        program_descriptors: vec![cuei(), ca(ECM)],
        streams: vec![
            es(0x1B, VIDEO, vec![]),
            es(0x0F, AUDIO_NLD, vec![lang(b"nld")]),
            es(0x0F, eng_pid, vec![lang(b"eng")]),
            es(0x86, SCTE, vec![]),
            es(
                0x06,
                TTX,
                vec![Descriptor::new(tag::TELETEXT, vec![b'n', b'l', b'd', 0x09, 0x00]).unwrap()],
            ),
        ],
    }
}

fn pat(with_nit: bool) -> Pat {
    let mut entries = vec![PatEntry {
        program_number: 1,
        pid: PMT_PID,
    }];
    if with_nit {
        entries.insert(
            0,
            PatEntry {
                program_number: 0,
                pid: 0x10,
            },
        );
    }
    Pat::new(7, 3, entries)
}

fn sdt() -> Sdt {
    Sdt {
        actual: true,
        transport_stream_id: 7,
        original_network_id: 1,
        version: 5,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: vec![SdtService {
            service_id: 1,
            eit_schedule: true,
            eit_present_following: true,
            running_status: 4,
            free_ca_mode: false,
            descriptors: vec![],
        }],
    }
}

fn long(table_id: u8, ext: u16) -> Vec<u8> {
    let mut out = Vec::new();
    LongSection {
        table_id,
        private_indicator: true,
        table_id_extension: ext,
        version: 1,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        body: &[0, 7, 0, 1, 0, 0x4E],
    }
    .write(1021, &mut out)
    .unwrap();
    out
}

fn tot() -> Vec<u8> {
    // table_id 0x73, section_length 11: UTC time (5), descriptors_loop_length 0 (2), CRC (4).
    let mut s = vec![0x73, 0x70, 0x0B, 0xE7, 0x5A, 0x12, 0x00, 0x00, 0xF0, 0x00];
    let crc = gammity_ts::crc32_mpeg2(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    s
}

thread_local! {
    static CC: std::cell::RefCell<HashMap<u16, u8>> = std::cell::RefCell::new(HashMap::new());
}

/// The continuity counter of the next packet of `pid` (continuous across a test).
fn take_cc(pid: u16, packets: u8) -> u8 {
    CC.with(|cc| {
        let mut cc = cc.borrow_mut();
        let c = cc.entry(pid).or_insert(0);
        let now = *c;
        *c = (now + packets) & 0x0F;
        now
    })
}

fn section_packets(pid: u16, section: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let n = SectionPacketizer::packet_count(section.len()) as u8;
    SectionPacketizer::new(pid)
        .unwrap()
        .packetize(section, take_cc(pid, n), &mut out);
    out
}

/// One payload packet of `pid`, with a PCR in the adaptation field when `pcr` is true.
fn es_packet(pid: u16, _cc: u8, pcr: bool) -> Vec<u8> {
    let cc = take_cc(pid, 1);
    let mut p = vec![0x47, (pid >> 8) as u8 & 0x1F, pid as u8];
    if pcr {
        p.push(0x30 | (cc & 0x0F));
        p.extend_from_slice(&[7, 0x10, 0x12, 0x34, 0x56, 0x78, 0x80, 0x00]);
    } else {
        p.push(0x10 | (cc & 0x0F));
    }
    p.resize(188, 0xAA);
    p
}

/// A whole little stream: PAT, CAT, PMT, SDT, EIT p/f and schedule, TDT, TOT, NIT and one
/// packet of every elementary stream, ECM and EMM.
fn stream(pmt: &Pmt) -> Vec<u8> {
    let mut ts = Vec::new();
    ts.extend(section_packets(0, &pat(true).to_section().unwrap()));
    let cat = Cat::new(2, vec![ca(EMM)]);
    ts.extend(section_packets(1, &cat.to_section().unwrap()));
    ts.extend(section_packets(PMT_PID, &pmt.to_section().unwrap()));
    ts.extend(section_packets(0x11, &sdt().to_section().unwrap()));
    ts.extend(section_packets(0x12, &long(0x4E, 1)));
    ts.extend(section_packets(0x12, &long(0x50, 1)));
    ts.extend(section_packets(
        0x14,
        &Tdt {
            utc: UtcTime::from_unix(1_764_000_000).unwrap(),
        }
        .to_section(),
    ));
    ts.extend(section_packets(0x14, &tot()));
    ts.extend(section_packets(0x10, &long(0x40, 1)));
    for (i, s) in pmt.streams.iter().enumerate() {
        ts.extend(es_packet(s.pid, i as u8, s.pid == pmt.pcr_pid));
    }
    ts.extend(es_packet(ECM, 0, false));
    ts.extend(es_packet(EMM, 0, false));
    ts
}

/// What came out: packets per PID and the sections per PID (CRC-checked by the parsers).
struct Out {
    packets: HashMap<u16, Vec<[u8; 188]>>,
    sections: HashMap<u16, Vec<Vec<u8>>>,
}

impl Out {
    fn pids(&self) -> Vec<u16> {
        let mut p: Vec<u16> = self.packets.keys().copied().collect();
        p.sort_unstable();
        p
    }

    fn has(&self, pid: u16) -> bool {
        self.packets.contains_key(&pid)
    }

    fn pmt(&self) -> Pmt {
        Pmt::parse(self.sections[&PMT_PID].last().unwrap()).expect("valid PMT with CRC")
    }

    fn table_ids(&self, pid: u16) -> Vec<u8> {
        self.sections
            .get(&pid)
            .map(|s| s.iter().map(|x| x[0]).collect())
            .unwrap_or_default()
    }
}

fn run(state: &mut FilterState, ts: &[u8], at: Instant) -> Out {
    let mut packets: HashMap<u16, Vec<[u8; 188]>> = HashMap::new();
    let mut asm: HashMap<u16, SectionAssembler> = HashMap::new();
    let mut sections: HashMap<u16, Vec<Vec<u8>>> = HashMap::new();
    for piece in ts.chunks(7 * 188) {
        let chunk = TsChunk::new_unchecked(Bytes::copy_from_slice(piece), at);
        state.apply(chunk, |c| {
            assert!(c.packet_count() <= 7);
            for p in c.packets() {
                let packet = TsPacket::new(p);
                let pid = packet.pid();
                packets.entry(pid).or_default().push(*p);
                if pid < 0x20 || pid == PMT_PID {
                    asm.entry(pid).or_default().push(&packet, |s| {
                        sections.entry(pid).or_default().push(s.to_vec())
                    });
                }
            }
        });
    }
    Out { packets, sections }
}

fn filter(drop: &[&str], keep: &[&str]) -> Arc<ComponentFilter> {
    let rule = |list: &[&str], keep: bool| {
        let mut r = FilterRule {
            keep,
            ..FilterRule::default()
        };
        for c in list {
            match *c {
                "video" => r.streams.push(PidRef::Video),
                "audio" => r.streams.push(PidRef::Audio),
                "audio:nld" => r.streams.push(PidRef::AudioLang(*b"nld")),
                "audio:eng" => r.streams.push(PidRef::AudioLang(*b"eng")),
                "scte35" => r.streams.push(PidRef::Scte35),
                "teletext" => r.streams.push(PidRef::Teletext),
                "eit_pf" => r.tables.push(Table::EitPf),
                "eit_schedule" => r.tables.push(Table::EitSchedule),
                "sdt" => r.tables.push(Table::Sdt),
                "nit" => r.tables.push(Table::Nit),
                "tdt" => r.tables.push(Table::Tdt),
                "tot" => r.tables.push(Table::Tot),
                "ca" => r.tables.push(Table::Ca),
                other => panic!("{other}"),
            }
        }
        r
    };
    let mut rules = Vec::new();
    if !drop.is_empty() {
        rules.push(rule(drop, false));
    }
    if !keep.is_empty() {
        rules.push(rule(keep, true));
    }
    Arc::new(ComponentFilter::new(rules, 12345))
}

fn state(drop: &[&str], keep: &[&str]) -> FilterState {
    FilterState::new(filter(drop, keep))
}

/// Runs the stream twice (the first round learns the PAT/PMT) and returns the second round.
fn settled(state: &mut FilterState, pmt: &Pmt) -> Out {
    let now = Instant::now();
    run(state, &stream(pmt), now);
    run(state, &stream(pmt), now)
}

#[test]
fn dropping_scte35_rewrites_the_pmt_and_removes_cuei() {
    let mut s = state(&["scte35"], &[]);
    let input = pmt(4, AUDIO_ENG);
    let out = settled(&mut s, &input);
    assert!(!out.has(SCTE));
    for pid in [
        VIDEO, AUDIO_NLD, AUDIO_ENG, TTX, ECM, EMM, 0x12, 0x14, 0x10, 0x11, 1,
    ] {
        assert!(out.has(pid), "{pid:#x}");
    }
    let pmt = out.pmt();
    assert!(pmt.streams.iter().all(|s| s.pid != SCTE));
    assert_eq!(pmt.streams.len(), 4);
    assert!(
        !pmt.program_descriptors
            .iter()
            .any(|d| d.tag == tag::REGISTRATION),
        "CUEI goes with the last SCTE-35 stream"
    );
    assert!(pmt.program_descriptors.iter().any(|d| d.tag == tag::CA));
    let step = filter(&["scte35"], &[]).version_step();
    assert_eq!(pmt.version, (4 + step) & 0x1F);
    assert_ne!(pmt.version, 4);
    // Every repetition is the same section (same version, same CRC).
    let again = settled(&mut s, &input);
    assert_eq!(again.sections[&PMT_PID], out.sections[&PMT_PID]);
}

#[test]
fn a_component_that_moves_to_another_pid_stays_filtered() {
    let mut s = state(&["audio:eng"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert!(!out.has(AUDIO_ENG));
    assert!(out.has(AUDIO_NLD));
    // The English audio moves to 0x150 in a new PMT version: the old PID is free again, the
    // new one is removed.
    let moved = pmt(2, 0x150);
    let out = settled(&mut s, &moved);
    assert!(!out.has(0x150), "the moved stream is still removed");
    let pmt = out.pmt();
    assert!(pmt.streams.iter().all(|s| s.pid != 0x150));
    assert_eq!(
        pmt.streams.iter().map(|s| s.pid).collect::<Vec<_>>(),
        vec![VIDEO, AUDIO_NLD, SCTE, TTX]
    );
}

#[test]
fn dropping_eit_pf_keeps_the_schedule_and_clears_the_sdt_flag() {
    let mut s = state(&["eit_pf"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert_eq!(out.table_ids(0x12), vec![0x50]);
    let sdt_out = Sdt::parse(out.sections[&0x11].last().unwrap()).expect("valid SDT");
    let svc = &sdt_out.services[0];
    assert!(!svc.eit_present_following);
    assert!(svc.eit_schedule);
    assert_ne!(sdt_out.version, 5);
    assert!(out.has(SCTE), "the PMT is not touched by a table filter");
    assert_eq!(out.pmt(), pmt(1, AUDIO_ENG));
}

#[test]
fn dropping_both_eit_kinds_removes_the_pid_and_both_flags() {
    let mut s = state(&["eit_pf", "eit_schedule"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert!(!out.has(0x12));
    let sdt_out = Sdt::parse(out.sections[&0x11].last().unwrap()).unwrap();
    assert!(!sdt_out.services[0].eit_present_following);
    assert!(!sdt_out.services[0].eit_schedule);
}

#[test]
fn dropping_the_sdt_keeps_other_tables_of_its_pid() {
    let mut s = state(&["sdt"], &[]);
    let mut ts = stream(&pmt(1, AUDIO_ENG));
    ts.extend(section_packets(0x11, &long(0x4A, 9)));
    let now = Instant::now();
    run(&mut s, &ts, now);
    let out = run(&mut s, &ts, now);
    assert_eq!(out.table_ids(0x11), vec![0x4A]);
}

#[test]
fn dropping_the_nit_removes_it_from_the_pat() {
    let mut s = state(&["nit"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert!(!out.has(0x10));
    let p = Pat::parse(out.sections[&0].last().unwrap()).expect("valid PAT");
    assert_eq!(
        p.entries,
        vec![PatEntry {
            program_number: 1,
            pid: PMT_PID
        }]
    );
    assert_ne!(p.version, 3);
}

#[test]
fn time_tables_are_filtered_one_by_one() {
    let mut s = state(&["tdt"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert_eq!(out.table_ids(0x14), vec![0x73]);
    let mut s = state(&["tdt", "tot"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert!(!out.has(0x14));
}

#[test]
fn dropping_ca_strips_descriptors_ecm_emm_and_the_cat() {
    let mut s = state(&["ca"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    for pid in [ECM, EMM, 1] {
        assert!(!out.has(pid), "{pid:#x}");
    }
    let pmt = out.pmt();
    assert!(pmt.program_descriptors.iter().all(|d| d.tag != tag::CA));
    assert!(
        pmt.program_descriptors
            .iter()
            .any(|d| d.tag == tag::REGISTRATION),
        "CUEI stays with its SCTE-35 stream"
    );
    assert!(out.has(SCTE) && out.has(VIDEO));
}

#[test]
fn a_removed_stream_that_carries_the_pcr_leaves_pcr_only_packets() {
    let mut s = state(&["video"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    let pmt = out.pmt();
    assert!(pmt.streams.iter().all(|s| s.pid != VIDEO));
    assert_eq!(pmt.pcr_pid, VIDEO, "the PCR PID stays");
    let video = &out.packets[&VIDEO];
    assert!(!video.is_empty());
    for p in video {
        let packet = TsPacket::new(p);
        assert!(!packet.has_payload());
        assert!(packet.pcr().is_some());
    }
}

#[test]
fn keep_is_a_whitelist() {
    let mut s = state(&[], &["video", "audio:nld", "sdt"]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert_eq!(out.pids(), vec![0, 0x11, PMT_PID, VIDEO, AUDIO_NLD]);
    assert_eq!(
        out.pmt().streams.iter().map(|s| s.pid).collect::<Vec<_>>(),
        vec![VIDEO, AUDIO_NLD]
    );
}

#[test]
fn combined_filters_remove_what_either_removes() {
    let f = filter(&["scte35"], &[]);
    let g = filter(&["eit_pf"], &[]);
    let both = Arc::new((*f).clone().and(&g));
    assert!(!both.passes_table(Table::EitPf));
    let mut s = FilterState::new(both);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert!(!out.has(SCTE));
    assert_eq!(out.table_ids(0x12), vec![0x50]);
    // A keep and a drop: what passes must pass both.
    let k = filter(&[], &["video", "audio"]);
    let d = filter(&["audio:eng"], &[]);
    let mut s = FilterState::new(Arc::new((*k).clone().and(&d)));
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert_eq!(
        out.pmt().streams.iter().map(|s| s.pid).collect::<Vec<_>>(),
        vec![VIDEO, AUDIO_NLD]
    );
}

#[test]
fn an_untouched_chunk_is_handed_on_as_it_is() {
    let mut s = state(&["eit_schedule"], &[]);
    let data = Bytes::from(es_packet(VIDEO, 0, false));
    let chunk = TsChunk::new_unchecked(data.clone(), Instant::now());
    let mut got = None;
    s.apply(chunk, |c| got = Some(c));
    assert_eq!(got.unwrap().data().as_ptr(), data.as_ptr());
}

#[test]
fn streams_wait_for_the_pmt_and_give_up_waiting_after_a_while() {
    let mut s = state(&["scte35"], &[]);
    let t0 = Instant::now();
    let early = run(&mut s, &es_packet(VIDEO, 0, false), t0);
    assert!(
        !early.has(VIDEO),
        "nothing unclassified passes before the PMT"
    );
    let late = run(
        &mut s,
        &es_packet(VIDEO, 1, false),
        t0 + Duration::from_secs(3),
    );
    assert!(late.has(VIDEO));
}

#[test]
fn removed_tables_are_listed() {
    let f = filter(&["eit_pf", "ca"], &[]);
    assert_eq!(f.removed_tables(), vec![Table::EitPf, Table::Ca]);
    assert!(filter(&[], &["video"]).removed_tables().len() == Table::ALL.len());
}

#[test]
fn keep_with_ca_keeps_the_ecm_the_emm_and_the_cat() {
    let mut s = state(&[], &["video", "audio", "ca"]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    for pid in [ECM, EMM, 1, VIDEO, AUDIO_NLD, AUDIO_ENG] {
        assert!(out.has(pid), "{pid:#x}");
    }
    for pid in [SCTE, TTX, 0x11, 0x12, 0x14, 0x10] {
        assert!(!out.has(pid), "{pid:#x}");
    }
    // The CA descriptors that stay point at the ECM that passes, and the CAT at the EMM.
    let pmt_out = out.pmt();
    let ecms: Vec<u16> = pmt_out
        .program_descriptors
        .iter()
        .filter_map(ca_pid)
        .collect();
    assert_eq!(ecms, vec![ECM]);
    let cat = Cat::parse(out.sections[&1].last().unwrap()).expect("valid CAT");
    assert_eq!(
        cat.descriptors
            .iter()
            .filter_map(ca_pid)
            .collect::<Vec<_>>(),
        vec![EMM]
    );
    // A drop filter that leaves CA alone passes them too.
    let mut s = state(&["scte35"], &[]);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    for pid in [ECM, EMM, 1] {
        assert!(out.has(pid), "{pid:#x}");
    }
}

#[test]
fn two_programs_on_one_pmt_pid_are_kept_apart() {
    // An MPTS whose two programs share the PMT PID: program 2 has its own streams.
    let mut second = pmt(1, AUDIO_ENG);
    second.program_number = 2;
    second.pcr_pid = 0x201;
    second.program_descriptors = Vec::new();
    second.streams = vec![es(0x1B, 0x201, vec![]), es(0x86, 0x202, vec![])];
    let two = Pat::new(
        7,
        3,
        vec![
            PatEntry {
                program_number: 1,
                pid: PMT_PID,
            },
            PatEntry {
                program_number: 2,
                pid: PMT_PID,
            },
        ],
    );
    let ts = |s: &mut Vec<u8>| {
        s.extend(section_packets(0, &two.to_section().unwrap()));
        s.extend(section_packets(
            PMT_PID,
            &pmt(1, AUDIO_ENG).to_section().unwrap(),
        ));
        s.extend(section_packets(PMT_PID, &second.to_section().unwrap()));
        for pid in [VIDEO, SCTE, 0x201, 0x202] {
            s.extend(es_packet(pid, 0, pid == VIDEO || pid == 0x201));
        }
    };
    let mut s = state(&["scte35"], &[]);
    let now = Instant::now();
    let mut round = Vec::new();
    ts(&mut round);
    run(&mut s, &round, now);
    assert_eq!(s.pmts.len(), 2, "one state per program");
    let mut round = Vec::new();
    ts(&mut round);
    let out = run(&mut s, &round, now);
    for pid in [VIDEO, 0x201] {
        assert!(out.has(pid), "{pid:#x}");
    }
    for pid in [SCTE, 0x202] {
        assert!(!out.has(pid), "{pid:#x}");
    }
    let pmts: Vec<Pmt> = out.sections[&PMT_PID]
        .iter()
        .map(|s| Pmt::parse(s).unwrap())
        .collect();
    assert_eq!(pmts.len(), 2);
    let p2 = pmts.iter().find(|p| p.program_number == 2).unwrap();
    assert_eq!(
        p2.streams.iter().map(|s| s.pid).collect::<Vec<_>>(),
        vec![0x201]
    );
    let p1 = pmts.iter().find(|p| p.program_number == 1).unwrap();
    assert!(p1.streams.iter().all(|s| s.pid != SCTE));
    // Repetitions are served from each program's own state: the same bytes again.
    let mut round = Vec::new();
    ts(&mut round);
    let again = run(&mut s, &round, now);
    assert_eq!(again.sections[&PMT_PID], out.sections[&PMT_PID]);
}

#[test]
fn a_rewritten_pmt_stays_rewritten_so_versions_never_collide() {
    let f = filter(&["scte35"], &[]);
    let step = f.version_step();
    let mut s = FilterState::new(f);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert_eq!(out.pmt().version, (1 + step) & 0x1F);
    // The next input version has no SCTE-35 and happens to carry the version the filter gave
    // the first one: it is rewritten anyway (stepped), never passed as it is.
    let mut next = pmt((1 + step) & 0x1F, AUDIO_ENG);
    next.streams.retain(|s| s.pid != SCTE);
    next.program_descriptors
        .retain(|d| d.tag != tag::REGISTRATION);
    let out = settled(&mut s, &next);
    let got = out.pmt();
    assert_eq!(got.version, (1 + 2 * step) & 0x1F);
    assert_ne!(got.version, (1 + step) & 0x1F);
}

#[test]
fn pcr_only_packets_keep_the_pcr_and_the_discontinuity_flag() {
    let mut s = state(&["video"], &[]);
    let now = Instant::now();
    run(&mut s, &stream(&pmt(1, AUDIO_ENG)), now);
    // A video packet with PCR, the discontinuity indicator and a random access flag.
    let mut p = es_packet(VIDEO, 0, true);
    p[5] |= 0x80 | 0x40;
    let pcr = p[6..12].to_vec();
    let out = run(&mut s, &p, now);
    let got = &out.packets[&VIDEO];
    assert_eq!(got.len(), 1);
    let q = TsPacket::new(&got[0]);
    assert_eq!(q.afc(), gammity_ts::AdaptationFieldControl::AdaptationOnly);
    assert!(!q.pusi());
    assert_eq!(
        q.cc(),
        0,
        "adaptation-only packets do not advance the counter"
    );
    let af = q.adaptation_field().expect("adaptation field");
    assert_eq!(af.len(), 183);
    assert!(af.discontinuity(), "the discontinuity indicator travels");
    assert!(af.has_pcr());
    assert!(
        !af.random_access(),
        "only the discontinuity and PCR flags are kept"
    );
    assert_eq!(&af.as_bytes()[1..7], pcr.as_slice());
    assert!(af.as_bytes()[7..].iter().all(|b| *b == 0xFF));
    // A video packet without PCR leaves nothing.
    let out = run(&mut s, &es_packet(VIDEO, 1, false), now);
    assert!(!out.has(VIDEO));
}

#[tokio::test]
async fn a_filtered_receiver_hands_out_filtered_chunks_and_survives_a_lag() {
    use crate::bus::{BusTx, RecvError, TryRecvError};
    let tx = BusTx::new(4);
    let mut rx = tx.subscribe().with_filter(state(&["tdt", "tot"], &[]));
    assert_ne!(rx.filter_fingerprint(), 0);
    assert_eq!(tx.subscribe().filter_fingerprint(), 0);
    let chunk =
        |pid: u16| TsChunk::new_unchecked(Bytes::from(es_packet(pid, 0, false)), Instant::now());
    let first_pid = |c: TsChunk| TsPacket::new(c.packets().next().unwrap()).pid();
    // A chunk the filter removes completely is skipped: the next one comes out.
    tx.send(chunk(0x14));
    tx.send(chunk(VIDEO));
    assert_eq!(first_pid(rx.recv().await.unwrap()), VIDEO);
    // Overrun the ring: the lag is reported (and resets the filter's partial sections), then
    // the receiver goes on filtering.
    for _ in 0..6 {
        tx.send(chunk(0x14));
    }
    tx.send(chunk(AUDIO_NLD));
    assert!(matches!(rx.recv().await, Err(RecvError::Lagged(_))));
    assert_eq!(first_pid(rx.recv().await.unwrap()), AUDIO_NLD);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn a_second_filter_counts_over_what_the_first_leaves() {
    use crate::stream::stages::layout::PidRef;
    // The first filter leaves video and the English audio; the second asks for "the first audio
    // stream", which is then the English one, while over the input it would be the Dutch one.
    let first = filter(&[], &["video", "audio:eng"]);
    let second = Arc::new(ComponentFilter::new(
        vec![FilterRule {
            keep: true,
            streams: vec![PidRef::AudioIndex(0)],
            tables: Vec::new(),
        }],
        9,
    ));
    let chained = Arc::new((*first).clone().then(Arc::clone(&second)));
    let mut s = FilterState::new(chained);
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert_eq!(
        out.pmt().streams.iter().map(|s| s.pid).collect::<Vec<_>>(),
        vec![AUDIO_ENG]
    );
    // Intersected instead (`and`), both read the input and the Dutch audio is the first one:
    // nothing is left of the English audio.
    let mut s = FilterState::new(Arc::new((*first).clone().and(&second)));
    let out = settled(&mut s, &pmt(1, AUDIO_ENG));
    assert!(out.pmt().streams.is_empty());
    // An empty first stage with a second one is not empty.
    let only_second = ComponentFilter::default().then(second);
    assert!(!only_second.is_empty());
    assert!(
        ComponentFilter::default()
            .then(Arc::new(ComponentFilter::default()))
            .is_empty()
    );
}
