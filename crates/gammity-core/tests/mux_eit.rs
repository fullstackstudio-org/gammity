//! Acceptance tests of the merged EIT of a multiplex (task 6.2e): a [`MuxCore`] with a
//! [`MuxSi`] and a [`MuxEit`] on a fake clock. Three services take a generator feed, two pass
//! the EIT their input carries in-band.
//!
//! Set `GAMMITY_MUX_EIT_TS_OUT=<file>` to also write the output of the main scenario for
//! TSDuck (`tstables --pid 0x12`, `tsp -P continuity`).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;
use std::time::Duration;

use gammity_core::mux::{
    EitFeeds, EitFlags, MuxCore, MuxEit, MuxPidSpec, MuxServiceEit, MuxServiceSpec, MuxSi,
    MuxSiSpec, MuxSpec, TICKS_PER_SECOND, Ticks,
};
use gammity_core::stream::stages::{EitFeed, LiveEit, PsiVersionStore, SiPart, SiTable, TableKey};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::{PID_EIT, PID_SDT};
use gammity_ts::{
    Eit, EitEvent, Pat, PatEntry, Pmt, PmtStream, Sdt, SectionAssembler, SectionPacketizer,
    TsPacket,
};

const S: Ticks = TICKS_PER_SECOND;
const MS: Ticks = S / 1000;
const BITRATE: u64 = 10_000_000;
const TSID: u16 = 1001;
const ONID: u16 = 8720;
const START: i64 = 1_795_000_000;

// ---------------------------------------------------------------------------------------
// EIT sections

fn eit(table_id: u8, section: u8, last: u8, events: usize, base: i64, version: u8) -> Vec<u8> {
    Eit {
        table_id,
        service_id: 1,
        version,
        current_next: true,
        section_number: section,
        last_section_number: last,
        transport_stream_id: 7,
        original_network_id: 9,
        segment_last_section_number: last,
        last_table_id: if table_id == 0x4E { 0x4E } else { 0x50 },
        events: (0..events)
            .map(|i| EitEvent::new(base + 1800 * i as i64, 1800, Vec::new()))
            .collect(),
    }
    .to_section()
    .expect("eit")
}

/// A generator feed: present/following (2 sections, every 2 s) and a schedule of
/// `schedule_sections` sections of 150 events (every 10 s).
fn feed(base: i64, schedule_sections: u8) -> EitFeed {
    let last = schedule_sections.saturating_sub(1);
    EitFeed {
        present_following: true,
        schedule: schedule_sections > 0,
        tables: [
            Some(SiTable {
                table_id: 0x4E,
                parts: vec![SiPart {
                    interval: Duration::from_secs(2),
                    sections: vec![
                        eit(0x4E, 0, 1, 1, base, 0),
                        eit(0x4E, 1, 1, 1, base + 1800, 0),
                    ],
                }],
            }),
            (schedule_sections > 0).then(|| SiTable {
                table_id: 0x50,
                parts: vec![SiPart {
                    interval: Duration::from_secs(10),
                    sections: (0..schedule_sections)
                        .map(|n| eit(0x50, n, last, 150, base + 86_400 * i64::from(n), 0))
                        .collect(),
                }],
            }),
        ]
        .into_iter()
        .flatten()
        .collect(),
    }
}

// ---------------------------------------------------------------------------------------
// Synthetic input

/// An input SPTS: PAT, PMT and SDT every 5th chunk, with in-band EIT when `pass`, ES packets
/// without PCR in between.
struct Input {
    service_id: u16,
    pass: bool,
    ccs: HashMap<u16, u8>,
    step: u64,
}

fn input_pmt() -> Pmt {
    Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x100,
        program_descriptors: Vec::new(),
        streams: vec![PmtStream {
            stream_type: 0x1B,
            pid: 0x100,
            descriptors: Vec::new(),
        }],
    }
}

impl Input {
    fn new(service_id: u16, pass: bool) -> Self {
        Self {
            service_id,
            pass,
            ccs: HashMap::new(),
            step: 0,
        }
    }

    fn section(&mut self, pid: u16, section: &[u8], out: &mut Vec<u8>) {
        let cc = self.ccs.entry(pid).or_insert(0);
        *cc = SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, *cc, out);
    }

    fn es(&mut self, pid: u16, out: &mut Vec<u8>) {
        let cc = self.ccs.entry(pid).or_insert(0);
        let mut p = [0xABu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | *cc;
        *cc = (*cc + 1) & 0x0F;
        out.extend_from_slice(&p);
    }

    /// One chunk (a chunk every 20 ms: PSI every 100 ms, pass p/f every second, pass
    /// schedule every 4 s, and a section of another program that must not get through).
    fn chunk(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.step.is_multiple_of(5) {
            let pat = Pat::new(
                7,
                0,
                vec![PatEntry {
                    program_number: 1,
                    pid: 0x1000,
                }],
            )
            .to_section()
            .expect("pat");
            self.section(0, &pat, &mut out);
            self.section(0x1000, &input_pmt().to_section().expect("pmt"), &mut out);
        }
        if self.pass && self.step.is_multiple_of(50) {
            let base = START + 600 * i64::from(self.service_id);
            self.section(PID_EIT, &eit(0x4E, 0, 1, 1, base, 3), &mut out);
            self.section(PID_EIT, &eit(0x4E, 1, 1, 1, base + 1800, 3), &mut out);
            let mut other = eit(0x4E, 0, 0, 1, base, 1);
            // Program 2 of the input: filtered out.
            other[3..5].copy_from_slice(&2u16.to_be_bytes());
            let end = other.len() - 4;
            let crc = gammity_ts::crc32_mpeg2(&other[..end]);
            other[end..].copy_from_slice(&crc.to_be_bytes());
            self.section(PID_EIT, &other, &mut out);
        }
        if self.pass && self.step.is_multiple_of(200) {
            let base = START + 600 * i64::from(self.service_id);
            self.section(PID_EIT, &eit(0x50, 0, 0, 40, base, 5), &mut out);
        }
        while out.len() < 7 * TS_PACKET_SIZE || out.len() % (7 * TS_PACKET_SIZE) != 0 {
            self.es(0x100, &mut out);
        }
        self.step += 1;
        out
    }
}

// ---------------------------------------------------------------------------------------
// Rig

struct Handles {
    feeds: EitFeeds,
    lives: BTreeMap<u16, LiveEit>,
    flags: EitFlags,
    versions: PsiVersionStore,
}

fn handles() -> Handles {
    let mut lives = BTreeMap::new();
    let mut map = BTreeMap::new();
    for sid in [101u16, 102, 103] {
        let live = LiveEit::new();
        live.set(feed(START + 3600 * i64::from(sid), 2));
        map.insert(format!("stream-{sid}"), live.clone());
        lives.insert(sid, live);
    }
    let feeds = EitFeeds::new();
    feeds.set(map);
    Handles {
        feeds,
        lives,
        flags: EitFlags::new(),
        versions: PsiVersionStore::new(),
    }
}

fn spec(max_bps: u64) -> MuxSpec {
    let mut services: Vec<MuxServiceSpec> = (101..=105)
        .map(|id| MuxServiceSpec::new(id, format!("stream-{id}")))
        .collect();
    // 104 passes explicitly; 105 is `auto` without a generator, so it passes too.
    services[3].eit = MuxServiceEit::Pass;
    MuxSpec {
        ca: None,
        id: "mux-1".into(),
        tsid: TSID,
        onid: ONID,
        bitrate_bps: BITRATE,
        delay: Duration::from_millis(250),
        pids: MuxPidSpec::default(),
        services,
        si: MuxSiSpec {
            network_id: ONID,
            network_name: "Example Net".into(),
            eit_max_bps: max_bps,
            ..MuxSiSpec::default()
        },
    }
}

struct Rig {
    core: MuxCore,
    inputs: Vec<Input>,
    now: Ticks,
    steps: u64,
    out: Vec<u8>,
}

fn core(
    spec: MuxSpec,
    h: &Handles,
    now: Ticks,
    carry: Option<&gammity_core::mux::MuxCarry>,
) -> MuxCore {
    let si = MuxSi::new(spec.id.clone())
        .with_version_store(h.versions.clone())
        .with_eit_flags(h.flags.clone());
    let eit_src = MuxEit::new(spec.id.clone())
        .with_version_store(h.versions.clone())
        .with_feeds(h.feeds.clone())
        .with_eit_flags(h.flags.clone());
    let core = match carry {
        Some(c) => MuxCore::resume(spec, now, c),
        None => MuxCore::new(spec, now),
    };
    let stats = std::sync::Arc::clone(core.stats());
    core.with_si(Box::new(si))
        .with_eit(Box::new(eit_src.with_stats(stats)))
}

impl Rig {
    fn new(spec: MuxSpec, h: &Handles) -> Self {
        Self {
            core: core(spec, h, 0, None),
            inputs: (101..=105).map(|id| Input::new(id, id >= 104)).collect(),
            now: 0,
            steps: 0,
            out: Vec::new(),
        }
    }

    fn step(&mut self) {
        self.now += 5 * MS;
        self.steps += 1;
        if self.steps % 4 == 1 {
            for i in &mut self.inputs {
                let data = i.chunk();
                self.core.push(i.service_id, &data, self.now);
            }
        }
        self.core.poll(self.now, &mut self.out);
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / 5 {
            self.step();
        }
    }

    fn restart(&mut self, spec: MuxSpec, h: &Handles) {
        let carry = self.core.suspend();
        self.core = core(spec, h, self.now, Some(&carry));
    }
}

// ---------------------------------------------------------------------------------------
// Analysis

#[derive(Debug, Clone)]
struct Seen {
    packet: usize,
    section: Vec<u8>,
}

impl Seen {
    fn eit(&self) -> Eit {
        Eit::parse(&self.section).expect("valid EIT section (CRC)")
    }
}

/// Every section on `pid`, with the assembler's error count.
fn sections(out: &[u8], pid: u16) -> (Vec<Seen>, u64) {
    let mut asm = SectionAssembler::new();
    let mut seen = Vec::new();
    for (i, p) in out.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let pkt = TsPacket::new(p);
        if pkt.pid() != pid {
            continue;
        }
        asm.push(&pkt, |s| {
            seen.push(Seen {
                packet: i,
                section: s.to_vec(),
            });
        });
    }
    (seen, asm.errors() + asm.discontinuities())
}

fn assert_continuous(out: &[u8], pid: u16) {
    let mut last: Option<u8> = None;
    for (i, p) in out.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        if TsPacket::new(p).pid() != pid {
            continue;
        }
        let cc = p[3] & 0x0F;
        if let Some(prev) = last {
            assert_eq!(
                cc,
                (prev + 1) & 0x0F,
                "CC jump on PID {pid:#x} at packet {i}"
            );
        }
        last = Some(cc);
    }
}

fn packet_time(packet: usize) -> Duration {
    Duration::from_nanos((packet as u64) * 1504 * 1_000_000_000 / BITRATE)
}

/// The largest gap between present/following sections of `service_id` (section 0), and the
/// first one.
fn pf_gaps(seen: &[Seen], service_id: u16) -> (Duration, Duration) {
    let times: Vec<Duration> = seen
        .iter()
        .filter(|s| s.section[0] == 0x4E && s.eit().service_id == service_id && s.section[6] == 0)
        .map(|s| packet_time(s.packet))
        .collect();
    assert!(!times.is_empty(), "no p/f for service {service_id}");
    let gap = times
        .windows(2)
        .map(|w| w[1] - w[0])
        .max()
        .unwrap_or_default();
    (gap, times[0])
}

fn write_ts(out: &[u8]) {
    if let Ok(path) = std::env::var("GAMMITY_MUX_EIT_TS_OUT") {
        std::fs::write(path, out).expect("write TS");
    }
}

// ---------------------------------------------------------------------------------------
// Tests

#[test]
fn five_services_give_one_clean_eit() {
    let h = handles();
    let mut rig = Rig::new(spec(500_000), &h);
    rig.run(12_000);
    write_ts(&rig.out);

    let (seen, errors) = sections(&rig.out, PID_EIT);
    assert_eq!(errors, 0, "sections interleaved or broken");
    assert_continuous(&rig.out, PID_EIT);
    assert!(!seen.is_empty());
    let mut by_service: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
    for s in &seen {
        let e = s.eit();
        assert_eq!(e.transport_stream_id, TSID);
        assert_eq!(e.original_network_id, ONID);
        assert!(
            (101..=105).contains(&e.service_id),
            "service {}",
            e.service_id
        );
        by_service.entry(e.service_id).or_default().push(e.table_id);
    }
    for sid in 101..=105u16 {
        let tables = &by_service[&sid];
        assert!(tables.contains(&0x4E), "p/f of {sid}");
        assert!(tables.contains(&0x50), "schedule of {sid}");
        // p/f repeats within 2 s (generator interval 2 s, passed source every second),
        // after the start-up hold of the SDT.
        let (gap, _) = pf_gaps(&seen, sid);
        assert!(
            gap <= Duration::from_millis(2100),
            "p/f gap of {sid}: {gap:?}"
        );
    }
    // The section of the other input program was filtered: passed p/f has two sections.
    let passed: Vec<Eit> = seen
        .iter()
        .map(Seen::eit)
        .filter(|e| e.service_id == 104 && e.table_id == 0x4E)
        .collect();
    assert!(
        passed
            .iter()
            .all(|e| e.last_section_number == 1 && e.version == 3)
    );

    // The SDT flags follow what is sent.
    let mut flags = BTreeMap::new();
    let (sdts, _) = sections(&rig.out, PID_SDT);
    let sdt = Sdt::parse(&sdts.last().expect("sdt").section).expect("sdt");
    for s in &sdt.services {
        flags.insert(s.service_id, (s.eit_schedule, s.eit_present_following));
    }
    for sid in 101..=105u16 {
        assert_eq!(flags[&sid], (true, true), "SDT flags of {sid}");
    }
    let stats = rig.core.stats();
    assert!(stats.eit_packets.load(Ordering::Relaxed) > 0);
    assert_eq!(stats.eit_dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn off_sends_nothing_and_clears_the_flags() {
    let h = handles();
    let mut s = spec(500_000);
    s.services[0].eit = MuxServiceEit::Off;
    s.services[4].eit = MuxServiceEit::Off;
    let mut rig = Rig::new(s, &h);
    rig.run(6_000);
    let (seen, _) = sections(&rig.out, PID_EIT);
    assert!(
        seen.iter()
            .all(|s| ![101, 105].contains(&s.eit().service_id))
    );
    let (sdts, _) = sections(&rig.out, PID_SDT);
    let sdt = Sdt::parse(&sdts.last().expect("sdt").section).expect("sdt");
    for svc in &sdt.services {
        let off = [101, 105].contains(&svc.service_id);
        assert_eq!(svc.eit_present_following, !off, "{}", svc.service_id);
    }
}

#[test]
fn a_low_budget_keeps_present_following_and_defers_the_schedule() {
    let h = handles();
    // 40 kbit/s: far below the schedule (3 x 2 sections of ~14 packets every 10 s plus the
    // passed schedule), enough for p/f (5 x 2 packets every 2 s, plus passed p/f each second).
    let mut rig = Rig::new(spec(40_000), &h);
    rig.run(20_000);
    let (seen, errors) = sections(&rig.out, PID_EIT);
    assert_eq!(errors, 0);
    assert_continuous(&rig.out, PID_EIT);
    for sid in 101..=105u16 {
        let (gap, _) = pf_gaps(&seen, sid);
        assert!(
            gap <= Duration::from_millis(2600),
            "p/f gap of {sid}: {gap:?}"
        );
    }
    let eit_packets = rig.core.stats().eit_packets.load(Ordering::Relaxed);
    let seconds = rig.now / S;
    assert!(
        eit_packets * 1504 <= 40_000 * seconds + 23 * 1504 * 2,
        "EIT over budget: {eit_packets} packets in {seconds} s"
    );
    assert!(rig.core.stats().eit_deferred.load(Ordering::Relaxed) > 0);
}

#[test]
fn an_epg_refresh_changes_only_that_stream() {
    let h = handles();
    let mut rig = Rig::new(spec(500_000), &h);
    rig.run(5_000);
    let key = |table_id: u8, sid: u16| (table_id, sid);
    let versions = |out: &[u8], from: usize| -> BTreeMap<(u8, u16), u8> {
        let (seen, _) = sections(&out[from..], PID_EIT);
        seen.iter()
            .map(|s| {
                let e = s.eit();
                (key(e.table_id, e.service_id), e.version)
            })
            .collect()
    };
    let before = versions(&rig.out, 0);
    // New schedule for stream 102 only (p/f unchanged).
    let mut f = feed(START + 3600 * 102, 2);
    f.tables[1] = SiTable {
        table_id: 0x50,
        parts: vec![SiPart {
            interval: Duration::from_secs(10),
            sections: vec![eit(0x50, 0, 0, 10, START, 0)],
        }],
    };
    h.lives[&102].set(f);
    let mark = rig.out.len();
    rig.run(12_000);
    let after = versions(&rig.out, mark);
    for (k, v) in &after {
        let changed = *k == key(0x50, 102);
        if changed {
            assert_ne!(before[k], *v, "{k:?} must change");
        } else {
            assert_eq!(before.get(k), Some(v), "{k:?} must not change");
        }
    }
}

#[test]
fn versions_and_continuity_survive_a_restart() {
    let h = handles();
    let mut rig = Rig::new(spec(500_000), &h);
    rig.run(5_000);
    let key = TableKey {
        table_id: 0x50,
        extension: 101,
    };
    let mid = h
        .versions
        .version(&gammity_core::StreamId::new("mux-1"), key);
    assert!(mid.is_some());
    rig.restart(spec(500_000), &h);
    // A changed feed after the restart moves on from the stored version.
    h.lives[&101].set(feed(START, 1));
    rig.run(12_000);
    assert_continuous(&rig.out, PID_EIT);
    let (seen, errors) = sections(&rig.out, PID_EIT);
    assert_eq!(errors, 0);
    let last = seen
        .iter()
        .rev()
        .map(Seen::eit)
        .find(|e| e.table_id == 0x50 && e.service_id == 101)
        .expect("schedule of 101");
    assert_eq!(last.version, (mid.unwrap_or(0) + 1) & 0x1F);
    let flags = sections(&rig.out, PID_SDT).0;
    assert!(!flags.is_empty());
}

#[test]
fn services_added_live_get_their_eit() {
    let h = handles();
    let mut s = spec(500_000);
    s.services.truncate(3);
    let mut rig = Rig::new(s, &h);
    rig.run(4_000);
    rig.core.apply(spec(500_000)).expect("live apply");
    let mark = rig.out.len();
    rig.run(6_000);
    let (seen, _) = sections(&rig.out[mark..], PID_EIT);
    for sid in [104u16, 105] {
        assert!(seen.iter().any(|s| s.eit().service_id == sid), "{sid}");
    }
    // And removed again: its tables stop.
    let mut s = spec(500_000);
    s.services.remove(1);
    rig.core.apply(s).expect("live apply");
    rig.run(1_000);
    let mark = rig.out.len();
    rig.run(12_000);
    let (seen, _) = sections(&rig.out[mark..], PID_EIT);
    assert!(seen.iter().all(|s| s.eit().service_id != 102));
}
