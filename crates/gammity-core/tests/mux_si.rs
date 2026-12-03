//! Acceptance tests of the mux SI source (task 6.2d): a [`MuxCore`] with a [`MuxSi`] on a fake
//! clock, fed with synthetic SPTS, and the SI in its output checked table by table.
//!
//! Set `GAMMITY_MUX_SI_TS_OUT=<file>` to also write the output of the five-service scenario
//! (with a simulated restart halfway) for TSDuck (`tsanalyze`, `tsp -P continuity`).

use std::collections::HashMap;
use std::time::Duration;

use gammity_core::mux::{
    LcnMode, MuxCore, MuxNitSpec, MuxPidSpec, MuxServiceEit, MuxServiceSpec, MuxSi, MuxSiSpec,
    MuxSpec, MuxTimeSpec, MuxTot, NetworkDirectory, NitMode, NitScope, TICKS_PER_SECOND, Ticks,
    TimeSource,
};
use gammity_ts::delivery::{CableDelivery, cable_modulation, fec};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::{PID_NIT, PID_SDT, PID_TDT};
use gammity_ts::text::Charset;
use gammity_ts::{
    Descriptor, KnownDescriptor, Nit, Pat, PatEntry, Pmt, PmtStream, Sdt, SdtService,
    SectionAssembler, SectionPacketizer, Tdt, Tot, TsPacket,
};

const S: Ticks = TICKS_PER_SECOND;
const MS: Ticks = S / 1000;
const BITRATE: u64 = 10_000_000;
const NETWORK_NAME: &str = "Example Net";
/// 2026-11-28 12:00:00 UTC.
const ANCHOR: &str = "2026-11-28T12:00:00Z";

fn unix(ts: &str) -> i64 {
    ts.parse::<jiff::Timestamp>()
        .expect("timestamp")
        .as_second()
}

fn cable() -> Descriptor {
    KnownDescriptor::CableDelivery(
        CableDelivery::new(378_000, 6_900, cable_modulation::QAM256, fec::AUTO).expect("cable"),
    )
    .to_descriptor()
    .expect("descriptor")
}

// ---------------------------------------------------------------------------------------
// Specs

fn service(id: u16, lcn: Option<u16>) -> MuxServiceSpec {
    let mut s = MuxServiceSpec::new(id, format!("stream-{id}"));
    s.lcn = lcn;
    s
}

/// Five services: 101 (config name and provider, LCN 1), 102 (input SDT names, LCN 2),
/// 103 (nothing names it, radio type, no LCN), 104 (LCN 4), 105 (hidden, LCN 5).
fn five_services() -> Vec<MuxServiceSpec> {
    let mut s101 = service(101, Some(1));
    s101.name = Some("News HD".into());
    s101.provider = Some("ServProv".into());
    let s102 = service(102, Some(2));
    let mut s103 = service(103, None);
    s103.service_type = Some(0x02);
    let s104 = service(104, Some(4));
    let mut s105 = service(105, Some(5));
    s105.visible = false;
    vec![s101, s102, s103, s104, s105]
}

fn spec_with(id: &str, tsid: u16, services: Vec<MuxServiceSpec>) -> MuxSpec {
    MuxSpec {
        ca: None,
        id: id.into(),
        tsid,
        onid: 8720,
        bitrate_bps: BITRATE,
        delay: Duration::from_millis(250),
        pids: MuxPidSpec::default(),
        services,
        si: MuxSiSpec {
            network_id: 8720,
            network_name: NETWORK_NAME.into(),
            nit: MuxNitSpec {
                delivery: Some(cable()),
                ..MuxNitSpec::default()
            },
            time: MuxTimeSpec {
                tdt: true,
                tot: Some(MuxTot {
                    country: *b"NLD",
                    timezone: "Europe/Amsterdam".into(),
                    region_id: 0,
                }),
            },
            ..MuxSiSpec::default()
        },
    }
}

fn five_spec() -> MuxSpec {
    spec_with("mux-1", 1001, five_services())
}

// ---------------------------------------------------------------------------------------
// Synthetic input

/// An input SPTS: PAT, PMT (H.264 + AAC) and optionally an SDT every 5th chunk, ES packets
/// without PCR in between.
struct Feed {
    service_id: u16,
    sdt: Option<Vec<u8>>,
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
        streams: vec![
            PmtStream {
                stream_type: 0x1B,
                pid: 0x100,
                descriptors: Vec::new(),
            },
            PmtStream {
                stream_type: 0x0F,
                pid: 0x101,
                descriptors: Vec::new(),
            },
        ],
    }
}

fn input_sdt(name: &str, provider: &str) -> Vec<u8> {
    Sdt {
        actual: true,
        transport_stream_id: 7,
        original_network_id: 9,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: vec![SdtService {
            service_id: 1,
            eit_schedule: false,
            eit_present_following: true,
            running_status: 4,
            free_ca_mode: false,
            descriptors: vec![
                KnownDescriptor::Service(gammity_ts::descriptor::ServiceDescriptor::new(
                    0x01,
                    provider,
                    name,
                    Charset::Iso6937,
                ))
                .to_descriptor()
                .expect("descriptor"),
            ],
        }],
    }
    .to_section()
    .expect("sdt")
}

impl Feed {
    fn new(service_id: u16, sdt: Option<Vec<u8>>) -> Self {
        Self {
            service_id,
            sdt,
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

    /// One chunk of 7 packets.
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
            if let Some(sdt) = self.sdt.clone() {
                self.section(0x11, &sdt, &mut out);
            }
        }
        while out.len() < 7 * TS_PACKET_SIZE {
            self.es(0x100, &mut out);
        }
        self.step += 1;
        out
    }
}

// ---------------------------------------------------------------------------------------
// Rig

struct Rig {
    core: MuxCore,
    feeds: Vec<Feed>,
    now: Ticks,
    /// Number of steps taken.
    steps: u64,
    /// Everything this rig's cores have sent, in order.
    out: Vec<u8>,
}

fn five_feeds() -> Vec<Feed> {
    vec![
        Feed::new(101, None),
        Feed::new(102, Some(input_sdt("Input 102", "InProv"))),
        Feed::new(103, None),
        Feed::new(104, None),
        Feed::new(105, None),
    ]
}

fn mux_si(spec: &MuxSpec, network: &NetworkDirectory) -> Box<MuxSi> {
    Box::new(
        MuxSi::new(spec.id.clone())
            .with_network(network.clone())
            .with_time_source(TimeSource::Anchored {
                unix_secs: unix(ANCHOR),
                at: 0,
            }),
    )
}

impl Rig {
    fn new(spec: MuxSpec, feeds: Vec<Feed>, network: &NetworkDirectory) -> Self {
        let si = mux_si(&spec, network);
        Self {
            core: MuxCore::new(spec, 0).with_si(si),
            feeds,
            now: 0,
            steps: 0,
            out: Vec::new(),
        }
    }

    /// One poll of the mux task (5 ms); the sources deliver a chunk every fourth step, about
    /// 500 kbit/s each.
    fn step(&mut self) {
        self.now += 5 * MS;
        self.steps += 1;
        if self.steps % 4 == 1 {
            for f in &mut self.feeds {
                let data = f.chunk();
                self.core.push(f.service_id, &data, self.now);
            }
        }
        self.core.poll(self.now, &mut self.out);
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / 5 {
            self.step();
        }
    }

    /// Restarts the mux task: a new core (and SI source) that resumes from the old one.
    fn restart(&mut self, spec: MuxSpec, network: &NetworkDirectory) {
        let carry = self.core.suspend();
        let si = mux_si(&spec, network);
        self.core = MuxCore::resume(spec, self.now, &carry).with_si(si);
    }

    fn mark(&self) -> usize {
        self.out.len()
    }
}

// ---------------------------------------------------------------------------------------
// Analysis

#[derive(Debug, Clone)]
struct Seen {
    /// Index of the packet that completed the section.
    packet: usize,
    pid: u16,
    section: Vec<u8>,
}

impl Seen {
    fn table_id(&self) -> u8 {
        self.section[0]
    }

    fn version(&self) -> u8 {
        (self.section[5] >> 1) & 0x1F
    }

    fn extension(&self) -> u16 {
        u16::from_be_bytes([self.section[3], self.section[4]])
    }
}

/// Every section on the SI PIDs (below 0x20) and on `extra` PIDs, in output order.
fn sections(out: &[u8], extra: &[u16]) -> Vec<Seen> {
    let mut asm: HashMap<u16, SectionAssembler> = HashMap::new();
    let mut seen = Vec::new();
    for (i, p) in out.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let pkt = TsPacket::new(p);
        let pid = pkt.pid();
        if pid >= 0x20 && !extra.contains(&pid) {
            continue;
        }
        asm.entry(pid).or_default().push(&pkt, |s| {
            seen.push(Seen {
                packet: i,
                pid,
                section: s.to_vec(),
            });
        });
    }
    seen
}

fn of_table(all: &[Seen], table_id: u8) -> Vec<&Seen> {
    all.iter().filter(|s| s.table_id() == table_id).collect()
}

/// The sections of the last complete round of a table (all sections with the version of the
/// final one).
fn last_round(all: &[Seen], table_id: u8) -> Vec<&Seen> {
    let tables = of_table(all, table_id);
    let version = tables.last().expect("table present").version();
    let mut round: Vec<&Seen> = tables
        .iter()
        .rev()
        .take_while(|s| s.version() == version)
        .copied()
        .collect();
    round.reverse();
    // Keep one of every section_number.
    let last = round[0].section[7];
    let mut one: Vec<&Seen> = Vec::new();
    for n in 0..=last {
        one.push(
            round
                .iter()
                .rev()
                .find(|s| s.section[6] == n)
                .expect("section"),
        );
    }
    one
}

fn pids_in(out: &[u8], pids: &[u16]) -> Vec<(usize, u16, u8)> {
    out.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let pkt = TsPacket::new(p);
            pids.contains(&pkt.pid())
                .then(|| (i, pkt.pid(), p[3] & 0x0F))
        })
        .collect()
}

/// Asserts that `pids` have an unbroken continuity counter sequence in `out`.
fn assert_continuous(out: &[u8], pids: &[u16]) {
    let mut last: HashMap<u16, u8> = HashMap::new();
    for (i, pid, cc) in pids_in(out, pids) {
        if let Some(&prev) = last.get(&pid) {
            assert_eq!(
                cc,
                (prev + 1) & 0x0F,
                "CC jump on PID {pid:#x} at packet {i}"
            );
        }
        last.insert(pid, cc);
    }
}

fn pmt_pid(k: u16) -> u16 {
    0x100 + 16 * k
}

fn si_pids() -> Vec<u16> {
    let mut pids = vec![0x0000, PID_NIT, PID_SDT, PID_TDT];
    pids.extend((0..5).map(pmt_pid));
    pids
}

fn slot_time(packet: usize) -> Duration {
    Duration::from_nanos((packet as u64) * 1504 * 1_000_000_000 / BITRATE)
}

// ---------------------------------------------------------------------------------------
// Expectations, built independently of the SI source

fn expected_pat(tsid: u16, version: u8, entries: &[(u16, u16)]) -> Vec<u8> {
    Pat::new(
        tsid,
        version,
        entries
            .iter()
            .map(|&(program_number, pid)| PatEntry {
                program_number,
                pid,
            })
            .collect(),
    )
    .to_section()
    .expect("pat")
}

fn service_descriptor(service_type: u8, provider: &str, name: &str) -> Descriptor {
    // Hand-written: tag 0x48, ISO 6937 text without selector.
    let mut d = vec![service_type, provider.len() as u8];
    d.extend_from_slice(provider.as_bytes());
    d.push(name.len() as u8);
    d.extend_from_slice(name.as_bytes());
    Descriptor::new(0x48, d).expect("descriptor")
}

fn sdt_service(id: u16, pf: bool, running: u8, d: Descriptor) -> SdtService {
    SdtService {
        service_id: id,
        eit_schedule: false,
        eit_present_following: pf,
        running_status: running,
        free_ca_mode: false,
        descriptors: vec![d],
    }
}

fn expected_sdt(version: u8, names: &[(u16, bool, u8, Descriptor)]) -> Vec<u8> {
    Sdt {
        actual: true,
        transport_stream_id: 1001,
        original_network_id: 8720,
        version,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: names
            .iter()
            .map(|(id, pf, running, d)| sdt_service(*id, *pf, *running, d.clone()))
            .collect(),
    }
    .to_section()
    .expect("sdt")
}

fn five_names(name_102: &str) -> Vec<(u16, bool, u8, Descriptor)> {
    vec![
        (
            101,
            false,
            4,
            service_descriptor(0x01, "ServProv", "News HD"),
        ),
        (102, true, 4, service_descriptor(0x01, "InProv", name_102)),
        (103, false, 4, service_descriptor(0x02, "", "stream-103")),
        (104, false, 4, service_descriptor(0x01, "", "stream-104")),
        (105, false, 4, service_descriptor(0x01, "", "stream-105")),
    ]
}

/// The transport descriptors of a NIT entry, hand-written: delivery system (cable, 378 MHz,
/// 6.9 MBd, 256-QAM), service list, and `lcn` (the channel number descriptors as bytes).
fn expected_ts_descriptors(services: &[(u16, u8)], lcn: &[u8]) -> Vec<u8> {
    // 0x44, len 11: frequency 03780000 (BCD, 100 Hz units), reserved + FEC outer 2, modulation
    // 5, symbol rate 0069000 + FEC inner 0.
    let mut d = vec![
        0x44, 0x0B, 0x03, 0x78, 0x00, 0x00, 0xFF, 0xF2, 0x05, 0x00, 0x69, 0x00, 0x00,
    ];
    d.push(0x41);
    d.push((services.len() * 3) as u8);
    for (id, ty) in services {
        d.extend_from_slice(&id.to_be_bytes());
        d.push(*ty);
    }
    d.extend_from_slice(lcn);
    d
}

fn ts_loop_of(nit: &[u8], tsid: u16) -> Option<Vec<u8>> {
    let nit = Nit::parse(nit).expect("nit");
    nit.transport_streams
        .iter()
        .find(|t| t.transport_stream_id == tsid)
        .map(|t| {
            let mut out = Vec::new();
            Descriptor::write_loop(&t.descriptors, &mut out).expect("loop");
            out
        })
}

// ---------------------------------------------------------------------------------------
// Tests

#[test]
fn five_services_all_tables_byte_for_byte() {
    let network = NetworkDirectory::new();
    let mut rig = Rig::new(five_spec(), five_feeds(), &network);
    rig.run(11_000);
    let all = sections(&rig.out, &(0..5).map(pmt_pid).collect::<Vec<_>>());

    // PAT: program 0 -> NIT, then the five services on their blocks.
    let pat = last_round(&all, 0x00);
    assert_eq!(pat.len(), 1);
    let mut entries = vec![(0, 0x10)];
    entries.extend((0..5).map(|k| (101 + k, pmt_pid(k))));
    assert_eq!(pat[0].section, expected_pat(1001, 0, &entries));

    // PMTs: the PMT of the core with the service id, block PIDs, version 0.
    for k in 0..5u16 {
        let view = rig.core.view();
        let mut pmt = view.services[usize::from(k)].pmt.expect("pmt").clone();
        pmt.version = 0;
        let seen: Vec<_> = all
            .iter()
            .filter(|s| s.pid == pmt_pid(k) && s.table_id() == 0x02)
            .collect();
        assert!(!seen.is_empty(), "PMT {k}");
        assert!(
            seen.iter()
                .all(|s| s.section == pmt.to_section().expect("pmt"))
        );
        assert_eq!(pmt.program_number, 101 + k);
        assert!(pmt.streams.iter().all(|s| s.pid / 16 == pmt_pid(k) / 16));
        assert_eq!(pmt.pcr_pid, pmt_pid(k) + 1);
    }

    // SDT: names by the precedence rule, running_status 4, EIT p/f from the input SDT.
    let sdt = last_round(&all, 0x42);
    assert_eq!(sdt.len(), 1);
    assert_eq!(sdt[0].section, expected_sdt(0, &five_names("Input 102")));
    assert_eq!(sdt[0].pid, PID_SDT);

    // NIT: network name, one loop with delivery, service list and EACEM channel numbers.
    let nit = last_round(&all, 0x40);
    assert_eq!(nit.len(), 1);
    assert_eq!(nit[0].pid, PID_NIT);
    let services = [(101, 1), (102, 1), (103, 2), (104, 1), (105, 1)];
    let eacem = [
        0x5F, 0x04, 0x00, 0x00, 0x00, 0x28, 0x83, 0x10, 0x00, 0x65, 0xFC, 0x01, 0x00, 0x66, 0xFC,
        0x02, 0x00, 0x68, 0xFC, 0x04, 0x00, 0x69, 0x7C, 0x05,
    ];
    let mut name = vec![0x40, NETWORK_NAME.len() as u8];
    name.extend_from_slice(NETWORK_NAME.as_bytes());
    let parsed = Nit::parse(&nit[0].section).expect("nit");
    assert_eq!(parsed.network_id, 8720);
    assert_eq!(parsed.version, 0);
    let mut got_name = Vec::new();
    Descriptor::write_loop(&parsed.network_descriptors, &mut got_name).expect("loop");
    assert_eq!(got_name, name);
    assert_eq!(parsed.transport_streams.len(), 1);
    assert_eq!(parsed.transport_streams[0].original_network_id, 8720);
    assert_eq!(
        ts_loop_of(&nit[0].section, 1001).expect("own loop"),
        expected_ts_descriptors(&services, &eacem)
    );

    // TDT and TOT: valid, on PID 0x14, time of the anchor plus elapsed.
    let tdt = of_table(&all, 0x70);
    assert!(tdt.len() >= 2, "TDT repeats");
    let first = Tdt::parse(&tdt[0].section)
        .expect("tdt")
        .utc
        .to_unix()
        .expect("time");
    assert!((unix(ANCHOR)..unix(ANCHOR) + 2).contains(&first));
    let last = Tdt::parse(&tdt.last().expect("tdt").section)
        .expect("tdt")
        .utc
        .to_unix()
        .expect("time");
    assert!(last >= first + 9 && last <= unix(ANCHOR) + 11);
    let tot = of_table(&all, 0x73);
    assert!(!tot.is_empty());
    assert!(tot.iter().all(|s| s.pid == PID_TDT));
    let tot = Tot::parse(&tot.last().expect("tot").section).expect("tot");
    let offsets = tot.local_time_offsets();
    assert_eq!(offsets.len(), 1);
    assert_eq!(&offsets[0].country, b"NLD");
    assert_eq!((offsets[0].offset(), offsets[0].next_offset()), (60, 120));
    assert_eq!(
        offsets[0].time_of_change.to_unix(),
        Some(unix("2027-03-28T01:00:00Z"))
    );

    assert_continuous(&rig.out, &si_pids());
}

#[test]
fn repetition_intervals() {
    let network = NetworkDirectory::new();
    let mut rig = Rig::new(five_spec(), five_feeds(), &network);
    rig.run(16_000);
    let all = sections(&rig.out, &(0..5).map(pmt_pid).collect::<Vec<_>>());
    let gaps = |table_id: u8, pid: Option<u16>| -> Vec<Duration> {
        let times: Vec<Duration> = all
            .iter()
            .filter(|s| s.table_id() == table_id && pid.is_none_or(|p| s.pid == p))
            .map(|s| slot_time(s.packet))
            .collect();
        times.windows(2).map(|w| w[1] - w[0]).collect()
    };
    let near = |gaps: Vec<Duration>, ms: u64| {
        assert!(gaps.len() >= 2, "table repeats: {ms} ms gaps {gaps:?}");
        for g in gaps {
            let ms_f = g.as_secs_f64() * 1000.0;
            assert!(
                (ms as f64 - 15.0..=ms as f64 + 15.0).contains(&ms_f),
                "gap {ms_f} ms, wanted about {ms}"
            );
        }
    };
    near(gaps(0x00, None), 100);
    near(gaps(0x02, Some(pmt_pid(2))), 100);
    near(gaps(0x42, None), 500);
    near(gaps(0x40, None), 2_000);
    near(gaps(0x70, None), 5_000);
    near(gaps(0x73, None), 5_000);
}

#[test]
fn name_change_bumps_only_the_sdt_and_a_service_more_bumps_pat_sdt_nit() {
    let network = NetworkDirectory::new();
    let mut rig = Rig::new(five_spec(), five_feeds(), &network);
    rig.run(1_000);
    let before = rig.mark();

    // Rename service 102 through the config: only the SDT changes.
    let mut renamed = five_spec();
    renamed.services[1].name = Some("Second".into());
    rig.core.apply(renamed.clone()).expect("apply");
    rig.run(3_000);
    let all = sections(&rig.out, &(0..5).map(pmt_pid).collect::<Vec<_>>());
    let version = |table_id: u8| last_round(&all, table_id)[0].version();
    assert_eq!(version(0x42), 1, "SDT");
    assert_eq!(version(0x00), 0, "PAT");
    assert_eq!(version(0x40), 0, "NIT");
    for k in 0..5 {
        let v = all
            .iter()
            .rev()
            .find(|s| s.pid == pmt_pid(k) && s.table_id() == 0x02)
            .expect("pmt");
        assert_eq!(v.version(), 0, "PMT {k}");
    }
    let mut names = five_names("Input 102");
    names[1].3 = service_descriptor(0x01, "InProv", "Second");
    assert_eq!(last_round(&all, 0x42)[0].section, expected_sdt(1, &names));
    assert!(rig.out.len() > before);

    // A sixth service appears: PAT, SDT and NIT move, the existing PMTs stay.
    let mut added = renamed;
    added.services.push(service(106, Some(6)));
    rig.feeds.push(Feed::new(106, None));
    rig.core.apply(added).expect("apply");
    rig.run(3_000);
    let mut pmts = (0..6).map(pmt_pid).collect::<Vec<_>>();
    pmts.push(0x1000);
    let all = sections(&rig.out, &pmts);
    let version = |table_id: u8| last_round(&all, table_id)[0].version();
    assert_eq!(version(0x00), 1, "PAT");
    assert_eq!(version(0x42), 2, "SDT");
    assert_eq!(version(0x40), 1, "NIT");
    for k in 0..5 {
        let v = all
            .iter()
            .rev()
            .find(|s| s.pid == pmt_pid(k) && s.table_id() == 0x02)
            .expect("pmt");
        assert_eq!(v.version(), 0, "PMT {k}");
    }
    let new_pmt = all
        .iter()
        .rev()
        .find(|s| s.pid == pmt_pid(5) && s.table_id() == 0x02)
        .expect("new PMT");
    assert_eq!(new_pmt.extension(), 106);
    assert_eq!(new_pmt.version(), 0);
    let nit = last_round(&all, 0x40);
    let listed = Nit::parse(&nit[0].section).expect("nit").transport_streams[0].service_list();
    assert_eq!(listed.len(), 6);
    assert_continuous(&rig.out, &si_pids());
}

#[test]
fn restart_keeps_versions_and_continuity() {
    let network = NetworkDirectory::new();
    let mut rig = Rig::new(five_spec(), five_feeds(), &network);
    rig.run(1_000);
    let mut renamed = five_spec();
    renamed.services[1].name = Some("Second".into());
    rig.core.apply(renamed.clone()).expect("apply");
    rig.run(1_500);
    let split = rig.mark();

    // The mux task restarts with the same spec: nothing may jump back.
    rig.restart(renamed.clone(), &network);
    rig.run(2_500);
    let all = sections(&rig.out[split..], &[]);
    assert_eq!(last_round(&all, 0x42)[0].version(), 1, "SDT after restart");
    assert_eq!(last_round(&all, 0x00)[0].version(), 0, "PAT after restart");
    assert_eq!(last_round(&all, 0x40)[0].version(), 0, "NIT after restart");
    assert_continuous(&rig.out, &si_pids());

    // A restart that comes with a change moves on from the carried version.
    let mut added = renamed;
    added.services.push(service(106, Some(6)));
    rig.feeds.push(Feed::new(106, None));
    rig.restart(added, &network);
    rig.run(2_000);
    let all = sections(&rig.out, &[]);
    assert_eq!(last_round(&all, 0x42)[0].version(), 2, "SDT");
    assert_eq!(last_round(&all, 0x00)[0].version(), 1, "PAT");
    let mut si = si_pids();
    si.push(pmt_pid(5));
    assert_continuous(&rig.out, &si);

    if let Ok(path) = std::env::var("GAMMITY_MUX_SI_TS_OUT") {
        std::fs::write(path, &rig.out).expect("write TS");
    }
}

/// The channel number descriptors of the four modes, as bytes.
#[test]
fn lcn_in_every_mode() {
    let eacem: Vec<u8> = vec![
        0x5F, 0x04, 0x00, 0x00, 0x00, 0x28, 0x83, 0x10, 0x00, 0x65, 0xFC, 0x01, 0x00, 0x66, 0xFC,
        0x02, 0x00, 0x68, 0xFC, 0x04, 0x00, 0x69, 0x7C, 0x05,
    ];
    let nordig_v1: Vec<u8> = vec![
        0x5F, 0x04, 0x00, 0x00, 0x00, 0x29, 0x83, 0x10, 0x00, 0x65, 0xC0, 0x01, 0x00, 0x66, 0xC0,
        0x02, 0x00, 0x68, 0xC0, 0x04, 0x00, 0x69, 0x40, 0x05,
    ];
    let mut nordig_v2: Vec<u8> = vec![0x5F, 0x04, 0x00, 0x00, 0x00, 0x29, 0x87, 0x21, 0x01];
    nordig_v2.push(NETWORK_NAME.len() as u8);
    nordig_v2.extend_from_slice(NETWORK_NAME.as_bytes());
    nordig_v2.extend_from_slice(b"NLD");
    nordig_v2.push(0x10);
    nordig_v2.extend_from_slice(&[
        0x00, 0x65, 0xFC, 0x01, 0x00, 0x66, 0xFC, 0x02, 0x00, 0x68, 0xFC, 0x04, 0x00, 0x69, 0x7C,
        0x05,
    ]);
    let services = [(101, 1), (102, 1), (103, 2), (104, 1), (105, 1)];
    for (mode, lcn) in [
        (LcnMode::Eacem, eacem),
        (LcnMode::NordigV1, nordig_v1),
        (LcnMode::NordigV2, nordig_v2),
        (LcnMode::None, Vec::new()),
    ] {
        let mut spec = five_spec();
        spec.si.nit.lcn = mode;
        let mut rig = Rig::new(spec, five_feeds(), &NetworkDirectory::new());
        rig.run(2_500);
        let all = sections(&rig.out, &[]);
        let nit = last_round(&all, 0x40);
        assert_eq!(
            ts_loop_of(&nit[0].section, 1001).expect("loop"),
            expected_ts_descriptors(&services, &lcn),
            "{mode:?}"
        );
    }
}

#[test]
fn nit_off_has_no_nit_and_no_network_entry_in_the_pat() {
    let mut spec = five_spec();
    spec.si.nit.mode = NitMode::Off;
    let mut rig = Rig::new(spec, five_feeds(), &NetworkDirectory::new());
    rig.run(2_500);
    let all = sections(&rig.out, &[]);
    assert!(of_table(&all, 0x40).is_empty());
    let entries: Vec<(u16, u16)> = (0..5).map(|k| (101 + k, pmt_pid(k))).collect();
    assert_eq!(
        last_round(&all, 0x00)[0].section,
        expected_pat(1001, 0, &entries)
    );
}

#[test]
fn network_scope_lists_every_multiplex_of_the_network_and_follows_changes() {
    let network = NetworkDirectory::new();
    let mut a = Rig::new(
        spec_with(
            "mux-a",
            1001,
            vec![service(101, Some(1)), service(102, Some(2))],
        ),
        vec![Feed::new(101, None), Feed::new(102, None)],
        &network,
    );
    let mut b_spec = spec_with(
        "mux-b",
        1002,
        vec![service(201, Some(11)), service(202, Some(12))],
    );
    b_spec.si.nit.delivery = None;
    let mut b = Rig::new(
        b_spec.clone(),
        vec![Feed::new(201, None), Feed::new(202, None)],
        &network,
    );
    // A third multiplex of another network never shows up.
    let mut other = spec_with("mux-x", 3001, vec![service(301, Some(1))]);
    other.si.network_id = 99;
    let mut x = Rig::new(other, vec![Feed::new(301, None)], &network);
    for _ in 0..600 {
        a.step();
        b.step();
        x.step();
    }
    let all = sections(&a.out, &[]);
    let nit = last_round(&all, 0x40);
    let parsed = Nit::parse(&nit[0].section).expect("nit");
    let tsids: Vec<u16> = parsed
        .transport_streams
        .iter()
        .map(|t| t.transport_stream_id)
        .collect();
    assert_eq!(tsids, vec![1001, 1002]);
    let own = &parsed.transport_streams[0];
    let other = &parsed.transport_streams[1];
    assert_eq!(own.service_list().len(), 2);
    assert_eq!(
        other
            .service_list()
            .iter()
            .map(|s| s.service_id)
            .collect::<Vec<_>>(),
        vec![201, 202]
    );
    assert_eq!(
        other
            .logical_channels()
            .iter()
            .map(|l| l.lcn)
            .collect::<Vec<_>>(),
        vec![11, 12]
    );
    let version_before = parsed.version;

    // Service 203 appears in B: A's NIT follows without a restart of A.
    let mut b_more = b_spec;
    b_more.services.push(service(203, Some(13)));
    b.feeds.push(Feed::new(203, None));
    b.core.apply(b_more).expect("apply");
    for _ in 0..600 {
        a.step();
        b.step();
    }
    let all = sections(&a.out, &[]);
    let parsed = Nit::parse(&last_round(&all, 0x40)[0].section).expect("nit");
    assert_eq!(parsed.version, (version_before + 1) & 0x1F);
    let b_loop = parsed
        .transport_streams
        .iter()
        .find(|t| t.transport_stream_id == 1002)
        .expect("loop of B");
    assert_eq!(b_loop.service_list().len(), 3);

    // With scope = self only the own multiplex is listed.
    let mut solo = spec_with("mux-s", 1003, vec![service(401, Some(21))]);
    solo.si.nit.scope = NitScope::SelfOnly;
    let mut s = Rig::new(solo, vec![Feed::new(401, None)], &network);
    s.run(2_500);
    let all = sections(&s.out, &[]);
    let parsed = Nit::parse(&last_round(&all, 0x40)[0].section).expect("nit");
    assert_eq!(parsed.transport_streams.len(), 1);
    assert_eq!(parsed.transport_streams[0].transport_stream_id, 1003);
}

#[test]
fn sdt_and_names_for_many_services_split_into_sections() {
    let services: Vec<MuxServiceSpec> = (0..60u16)
        .map(|k| {
            let mut s = service(500 + k, Some(k + 1));
            s.name = Some(format!("A fairly long service name number {k:02}"));
            s.provider = Some("Example Provider".into());
            s
        })
        .collect();
    let spec = spec_with("mux-big", 1001, services);
    let mut rig = Rig::new(spec, Vec::new(), &NetworkDirectory::new());
    rig.run(2_500);
    let all = sections(&rig.out, &[]);
    let sdt = last_round(&all, 0x42);
    assert!(sdt.len() >= 2, "SDT spans several sections");
    let mut ids = Vec::new();
    for (n, s) in sdt.iter().enumerate() {
        assert_eq!(usize::from(s.section[6]), n);
        assert_eq!(usize::from(s.section[7]), sdt.len() - 1);
        assert!(s.section.len() <= 1024);
        let part = Sdt::parse(&s.section).expect("sdt");
        ids.extend(part.services.iter().map(|x| x.service_id));
        assert!(
            part.services.iter().all(|x| x.running_status == 1),
            "no PMT yet"
        );
    }
    assert_eq!(ids, (500..560).collect::<Vec<u16>>());
    // No PMT without input: the PAT only has the NIT.
    assert_eq!(
        last_round(&all, 0x00)[0].section,
        expected_pat(1001, 0, &[(0, 0x10)])
    );
}

#[test]
fn mux_provider_and_eit_off() {
    let mut spec = spec_with("mux-p", 1001, vec![service(101, None), service(102, None)]);
    spec.si.provider = Some("Example".into());
    spec.services[1].eit = MuxServiceEit::Off;
    let mut rig = Rig::new(
        spec,
        vec![
            Feed::new(101, None),
            Feed::new(102, Some(input_sdt("Two", "InProv"))),
        ],
        &NetworkDirectory::new(),
    );
    rig.run(2_000);
    let all = sections(&rig.out, &[]);
    let sdt = Sdt::parse(&last_round(&all, 0x42)[0].section).expect("sdt");
    assert_eq!(sdt.services[0].provider().as_deref(), Some("Example"));
    assert_eq!(sdt.services[0].name().as_deref(), Some("stream-101"));
    // The mux provider beats the input one; the input name stays; EIT is off by config.
    assert_eq!(sdt.services[1].provider().as_deref(), Some("Example"));
    assert_eq!(sdt.services[1].name().as_deref(), Some("Two"));
    assert!(!sdt.services[1].eit_present_following);
}

#[test]
fn tot_follows_the_zone_rules() {
    let case = |zone: &str, at: &str| -> (i32, i32, Option<i64>) {
        let mut spec = five_spec();
        spec.si.time.tot = Some(MuxTot {
            country: *b"XXX",
            timezone: zone.into(),
            region_id: 0,
        });
        let si = Box::new(
            MuxSi::new(spec.id.clone()).with_time_source(TimeSource::Anchored {
                unix_secs: unix(at),
                at: 0,
            }),
        );
        let mut rig = Rig {
            core: MuxCore::new(spec, 0).with_si(si),
            feeds: Vec::new(),
            now: 0,
            steps: 0,
            out: Vec::new(),
        };
        rig.run(500);
        let all = sections(&rig.out, &[]);
        let tot = Tot::parse(&of_table(&all, 0x73)[0].section).expect("tot");
        let e = tot.local_time_offsets().remove(0);
        (e.offset(), e.next_offset(), e.time_of_change.to_unix())
    };
    // Summer time in Amsterdam: +2 h, back to +1 h on the last Sunday of October (01:00 UTC).
    assert_eq!(
        case("Europe/Amsterdam", "2026-07-01T10:00:00Z"),
        (120, 60, Some(unix("2026-10-25T01:00:00Z")))
    );
    // West of Greenwich: the polarity bit is set and the minutes are the magnitude.
    assert_eq!(
        case("America/New_York", ANCHOR),
        (-300, -240, Some(unix("2027-03-14T07:00:00Z")))
    );
    // No change ahead: the time of change is the current time and the offset stays.
    assert_eq!(case("UTC", ANCHOR), (0, 0, Some(unix(ANCHOR))));
}

#[test]
fn start_up_holds_the_tables_until_the_services_have_a_pmt_or_the_grace_ends() {
    // Two services that never deliver anything: nothing but the time tables for the grace
    // period (so a restart shows no versions that settle a moment later), then the tables
    // with the services as not running.
    let spec = spec_with(
        "mux-h",
        1001,
        vec![service(101, Some(1)), service(102, Some(2))],
    );
    let mut rig = Rig::new(spec, Vec::new(), &NetworkDirectory::new());
    rig.run(1_500);
    let early = sections(&rig.out, &[]);
    assert!(of_table(&early, 0x00).is_empty(), "no PAT yet");
    assert!(of_table(&early, 0x42).is_empty(), "no SDT yet");
    assert!(of_table(&early, 0x40).is_empty(), "no NIT yet");
    assert!(
        !of_table(&early, 0x70).is_empty(),
        "the time goes out at once"
    );
    rig.run(1_500);
    let all = sections(&rig.out, &[]);
    for table_id in [0x00u8, 0x42, 0x40] {
        assert_eq!(
            last_round(&all, table_id)[0].version(),
            0,
            "table {table_id:#x}"
        );
    }
    let sdt = Sdt::parse(&last_round(&all, 0x42)[0].section).expect("sdt");
    assert!(sdt.services.iter().all(|s| s.running_status == 1));
    assert_continuous(&rig.out, &[0x0000, PID_NIT, PID_SDT, PID_TDT]);
}

// ---------------------------------------------------------------------------------------
// Custom tables

fn custom_section(table_id: u8, extension: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    gammity_ts::section::LongSection {
        table_id,
        private_indicator: true,
        table_id_extension: extension,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        body,
    }
    .write(1021, &mut out)
    .expect("section");
    out
}

fn custom_spec(
    pid: u16,
    ms: u64,
    replace: bool,
    section: Vec<u8>,
) -> gammity_core::stream::stages::CustomTableSpec {
    gammity_core::stream::stages::CustomTableSpec {
        label: format!("table {:#x}", section[0]),
        pid,
        interval: Duration::from_millis(ms),
        replace,
        table_id: section[0],
        extension: u16::from_be_bytes([section[3], section[4]]),
        sections: vec![section],
        live_time: false,
    }
}

#[test]
fn custom_tables_in_a_multiplex() {
    let network = NetworkDirectory::new();
    let mut spec = five_spec();
    // A BAT next to the SDT, and a NIT actual of our own instead of the generated one.
    let bat = custom_section(0x4A, 7, &[0xF0, 0x00, 0xF0, 0x00]);
    let nit = custom_section(0x40, 4242, &[0xF0, 0x00, 0xF0, 0x00]);
    spec.si.custom_tables = vec![
        custom_spec(PID_SDT, 1000, false, bat),
        custom_spec(PID_NIT, 3000, true, nit),
    ];
    let mut rig = Rig::new(spec, five_feeds(), &network);
    rig.run(16_000);
    let all = sections(&rig.out, &[]);
    let bats = of_table(&all, 0x4A);
    assert!(bats.len() >= 10, "BAT repeated: {}", bats.len());
    for w in bats.windows(2) {
        let ms = (slot_time(w[1].packet) - slot_time(w[0].packet)).as_secs_f64() * 1000.0;
        assert!((985.0..=1015.0).contains(&ms), "BAT gap {ms} ms");
    }
    let nits = of_table(&all, 0x40);
    assert!(nits.len() >= 4, "custom NIT sent: {}", nits.len());
    for n in &nits {
        assert_eq!(n.extension(), 4242, "only the custom NIT goes out");
        let end = n.section.len() - 4;
        assert_eq!(
            gammity_ts::crc32_mpeg2(&n.section[..end]).to_be_bytes(),
            n.section[end..]
        );
    }
    // PAT, SDT and the rest are still generated; the CCs on the shared PIDs stay continuous.
    assert!(!of_table(&all, 0x42).is_empty());
    assert_continuous(&rig.out, &si_pids());
}
