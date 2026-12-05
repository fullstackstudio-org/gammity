//! One test per TR 101 290 indicator, with crafted transport streams fed through the analyzer.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer, crc32_mpeg2};
use tokio::time::Instant;

use super::*;
use crate::analyzer::{Analyzer, AnalyzerHandle};

type Packet = [u8; TS_PACKET_SIZE];

const VIDEO: u16 = 0x100;
const AUDIO: u16 = 0x101;
const PMT_PID: u16 = 0x1000;

/// An analyzer fed at chosen times, with continuity counters per PID.
struct Feed {
    a: Analyzer,
    h: AnalyzerHandle,
    t0: Instant,
    cc: HashMap<u16, u8>,
    /// Elementary streams the PMT lists.
    streams: Vec<(u8, u16)>,
    /// A second program in the PAT (PMT on [`OTHER_PMT_PID`], video and audio that never
    /// come), and whether its PMT is sent.
    other: Option<bool>,
}

const OTHER_PMT_PID: u16 = 0x1010;
const OTHER_VIDEO: u16 = 0x200;
const OTHER_AUDIO: u16 = 0x201;

impl Feed {
    fn new() -> Self {
        let h = AnalyzerHandle::new();
        Self {
            a: Analyzer::new(h.clone()),
            h,
            t0: Instant::now(),
            cc: HashMap::new(),
            streams: vec![(0x1B, VIDEO)],
            other: None,
        }
    }

    fn at(&mut self, ms: u64, data: &[u8]) {
        self.a.feed(data, self.t0 + Duration::from_millis(ms));
    }

    fn tick(&mut self, ms: u64) {
        self.a.tick(self.t0 + Duration::from_millis(ms));
    }

    fn next_cc(&mut self, pid: u16) -> u8 {
        let cc = self.cc.entry(pid).or_insert(15);
        *cc = (*cc + 1) & 0x0F;
        *cc
    }

    /// The packets of `section` on `pid`.
    fn section(&mut self, pid: u16, section: &[u8]) -> Vec<u8> {
        let start = self.cc.get(&pid).map_or(0, |c| (c + 1) & 0x0F);
        let mut out = Vec::new();
        let next = SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, start, &mut out);
        self.cc.insert(pid, next.wrapping_sub(1) & 0x0F);
        out
    }

    fn pat(&mut self) -> Vec<u8> {
        let mut programs = vec![PatEntry {
            program_number: 1,
            pid: PMT_PID,
        }];
        if self.other.is_some() {
            programs.push(PatEntry {
                program_number: 2,
                pid: OTHER_PMT_PID,
            });
        }
        let pat = Pat::new(1, 0, programs).to_section().expect("pat");
        self.section(0, &pat)
    }

    fn pmt(&mut self) -> Vec<u8> {
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: VIDEO,
            program_descriptors: Vec::new(),
            streams: self
                .streams
                .iter()
                .map(|&(stream_type, pid)| PmtStream {
                    stream_type,
                    pid,
                    descriptors: Vec::new(),
                })
                .collect(),
        }
        .to_section()
        .expect("pmt");
        let mut d = self.section(PMT_PID, &pmt);
        if self.other == Some(true) {
            let other = Pmt {
                program_number: 2,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: OTHER_VIDEO,
                program_descriptors: Vec::new(),
                streams: [(0x1B, OTHER_VIDEO), (0x0F, OTHER_AUDIO)]
                    .into_iter()
                    .map(|(stream_type, pid)| PmtStream {
                        stream_type,
                        pid,
                        descriptors: Vec::new(),
                    })
                    .collect(),
            }
            .to_section()
            .expect("pmt");
            d.extend(self.section(OTHER_PMT_PID, &other));
        }
        d
    }

    /// A payload packet on `pid` (not a unit start).
    fn es(&mut self, pid: u16) -> Packet {
        let cc = self.next_cc(pid);
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = (pid >> 8) as u8 & 0x1F;
        p[2] = pid as u8;
        p[3] = 0x10 | cc;
        p
    }

    /// A PES unit start on `pid` with a PTS.
    fn pes(&mut self, pid: u16) -> Packet {
        let mut p = self.es(pid);
        p[1] |= 0x40;
        p[4..18].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1]);
        p
    }

    fn report(&self) -> Arc<Tr101290Snapshot> {
        self.h.tr101290().expect("a report")
    }

    fn count(&self, i: Indicator) -> u64 {
        self.report().get(i).expect("indicator").count
    }

    fn status(&self, i: Indicator) -> IndicatorStatus {
        self.report().get(i).expect("indicator").status
    }

    /// A healthy stream from `from` to `to` ms in 10 ms steps: PAT and PMT every 100 ms (when
    /// `psi`), a video PES with PTS every 40 ms, payload every step, plus `extra`.
    fn run(
        &mut self,
        from: u64,
        to: u64,
        psi: bool,
        mut extra: impl FnMut(&mut Self, u64) -> Vec<u8>,
    ) {
        for ms in (from..to).step_by(10) {
            let mut d = Vec::new();
            if psi && ms.is_multiple_of(100) {
                d.extend(self.pat());
                d.extend(self.pmt());
            }
            if ms.is_multiple_of(40) {
                d.extend(self.pes(VIDEO));
            } else {
                d.extend(self.es(VIDEO));
            }
            d.extend(extra(self, ms));
            self.at(ms, &d);
        }
    }
}

fn none(_: &mut Feed, _: u64) -> Vec<u8> {
    Vec::new()
}

/// A long section with a valid CRC: `body` after the 8 header bytes.
fn long_section(table_id: u8, ext: u16, number: u8, body: &[u8]) -> Vec<u8> {
    let len = 5 + body.len() + 4;
    let mut s = vec![
        table_id,
        0xF0 | (len >> 8) as u8,
        len as u8,
        (ext >> 8) as u8,
        ext as u8,
        0xC1,
        number,
        1,
    ];
    s.extend_from_slice(body);
    let crc = crc32_mpeg2(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    s
}

/// SDT actual (body: original_network_id, reserved, no services).
fn sdt(table_id: u8, tsid: u16) -> Vec<u8> {
    long_section(table_id, tsid, 0, &[0, 1, 0xFF])
}

/// EIT p/f section `number` of service 1.
fn eit(table_id: u8, number: u8) -> Vec<u8> {
    long_section(table_id, 1, number, &[0, 1, 0, 1, 1, table_id])
}

/// TDT (short section, 5 bytes of UTC).
fn tdt() -> Vec<u8> {
    vec![0x70, 0x70, 5, 0xE0, 0x00, 0x12, 0x00, 0x00]
}

#[test]
fn a_healthy_stream_has_no_errors() {
    let mut f = Feed::new();
    f.run(0, 3000, true, none);
    f.tick(3000);
    let r = f.report();
    for i in &r.indicators {
        assert_eq!(i.count, 0, "{}", i.indicator.name());
        assert_ne!(i.status, IndicatorStatus::Error, "{}", i.indicator.name());
    }
    assert_eq!(
        f.status(Indicator::NitActualError),
        IndicatorStatus::NotPresent
    );
    assert_eq!(
        f.status(Indicator::BufferError),
        IndicatorStatus::NotApplicable
    );
    assert_eq!(
        f.status(Indicator::PcrAccuracyError),
        IndicatorStatus::NotApplicable
    );
    assert_eq!(f.status(Indicator::PatError2), IndicatorStatus::Ok);
}

#[test]
fn sync_byte_errors_and_sync_loss() {
    let mut f = Feed::new();
    f.run(0, 200, true, none);
    let mut bad = f.es(VIDEO);
    bad[0] = 0x00;
    // One corrupted sync byte: an error, sync stays.
    f.at(200, &bad);
    f.run(210, 300, true, none);
    // Two in a row: sync lost; five good ones regain it.
    let mut two = bad.to_vec();
    two.extend_from_slice(&bad);
    f.at(300, &two);
    f.tick(1000);
    assert_eq!(f.count(Indicator::SyncByteError), 3);
    assert_eq!(f.count(Indicator::TsSyncLoss), 1);
    assert_eq!(f.status(Indicator::TsSyncLoss), IndicatorStatus::Error);
    f.run(1000, 1100, true, none);
    assert!(f.a.tr.in_sync);
}

#[test]
fn pat_error_2_on_a_late_pat_a_wrong_table_and_scrambling() {
    let mut f = Feed::new();
    f.run(0, 1000, true, none);
    // PAT stops for a second while the PMT goes on.
    f.run(1000, 2000, false, |f, ms| {
        if ms.is_multiple_of(100) {
            f.pmt()
        } else {
            Vec::new()
        }
    });
    f.run(2000, 2500, true, none);
    f.tick(2500);
    assert_eq!(f.count(Indicator::PatError2), 1, "one gap, one error");
    assert_eq!(f.count(Indicator::PmtError2), 0);
    // A table other than the PAT on PID 0.
    let other = long_section(0x02, 1, 0, &[0xE1, 0x00, 0xF0, 0x00]);
    let d = f.section(0, &other);
    f.at(2500, &d);
    // A scrambled packet on PID 0.
    let mut s = f.es(0);
    s[3] |= 0x80;
    f.at(2510, &s);
    f.tick(3000);
    assert_eq!(f.count(Indicator::PatError2), 3);
    assert_eq!(f.status(Indicator::PatError2), IndicatorStatus::Error);
}

#[test]
fn continuity_count_error() {
    let mut f = Feed::new();
    f.run(0, 500, true, none);
    f.next_cc(VIDEO); // skip one: the next packet is out of sequence
    f.run(500, 1000, true, none);
    f.tick(1000);
    assert_eq!(f.count(Indicator::ContinuityCountError), 1);
}

#[test]
fn pmt_error_2_when_the_pmt_stays_away() {
    let mut f = Feed::new();
    f.run(0, 500, true, none);
    f.run(500, 1500, false, |f, ms| {
        if ms.is_multiple_of(100) {
            f.pat()
        } else {
            Vec::new()
        }
    });
    f.tick(1500);
    assert_eq!(f.count(Indicator::PmtError2), 1);
    assert_eq!(
        f.status(Indicator::PmtError2),
        IndicatorStatus::Error,
        "still missing"
    );
    f.run(1500, 2000, true, none);
    f.tick(9000);
    assert_eq!(f.count(Indicator::PmtError2), 1);
}

#[test]
fn pid_error_for_a_referenced_pid_that_never_comes() {
    let mut f = Feed::new();
    f.streams.push((0x0F, AUDIO));
    f.run(0, 7000, true, none);
    f.tick(7000);
    let r = f.report();
    assert_eq!(f.count(Indicator::PidError), 1);
    assert_eq!(r.missing_pids, vec![AUDIO]);
    assert_eq!(f.status(Indicator::PidError), IndicatorStatus::Error);
}

#[test]
fn transport_error() {
    let mut f = Feed::new();
    f.run(0, 200, true, none);
    let mut p = f.es(VIDEO);
    p[1] |= 0x80;
    f.at(200, &p);
    f.tick(1000);
    assert_eq!(f.count(Indicator::TransportError), 1);
}

#[test]
fn crc_error_in_a_pat() {
    let mut f = Feed::new();
    f.run(0, 300, true, none);
    let mut pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: PMT_PID,
        }],
    )
    .to_section()
    .expect("pat");
    let last = pat.len() - 1;
    pat[last] ^= 0xFF;
    let d = f.section(0, &pat);
    f.at(300, &d);
    f.tick(1000);
    assert_eq!(f.count(Indicator::CrcError), 1);
    assert_eq!(f.count(Indicator::PatError2), 0);
}

/// A PCR-only packet (adaptation field) on `pid` with `ticks`.
fn pcr_packet(f: &mut Feed, pid: u16, ticks: u64, discontinuity: bool) -> Packet {
    let cc = f.cc.get(&pid).copied().unwrap_or(0);
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[0] = SYNC_BYTE;
    p[1] = (pid >> 8) as u8 & 0x1F;
    p[2] = pid as u8;
    p[3] = 0x20 | cc;
    p[4] = 183;
    p[5] = 0x10 | if discontinuity { 0x80 } else { 0 };
    let base = ticks / 300;
    let ext = ticks % 300;
    p[6] = (base >> 25) as u8;
    p[7] = (base >> 17) as u8;
    p[8] = (base >> 9) as u8;
    p[9] = (base >> 1) as u8;
    p[10] = ((base & 1) << 7) as u8 | 0x7E | (ext >> 8) as u8;
    p[11] = ext as u8;
    p
}

fn null_packet() -> Packet {
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[0] = SYNC_BYTE;
    p[1] = 0x1F;
    p[2] = 0xFF;
    p[3] = 0x10;
    p
}

#[test]
fn pcr_repetition_and_discontinuity_errors() {
    let mut f = Feed::new();
    let mut d = pcr_packet(&mut f, VIDEO, 0, false).to_vec();
    f.at(0, &d);
    d = pcr_packet(&mut f, VIDEO, 27_000 * 60, false).to_vec(); // 60 ms
    f.at(60, &d);
    d = pcr_packet(&mut f, VIDEO, 27_000 * 500, false).to_vec(); // a jump
    f.at(80, &d);
    f.tick(1000);
    assert_eq!(f.count(Indicator::PcrRepetitionError), 1);
    assert_eq!(f.count(Indicator::PcrDiscontinuityIndicatorError), 1);
    assert_eq!(
        f.report()
            .get(Indicator::PcrRepetitionError)
            .map(|i| i.indicator.group()),
        Some(Some("PCR_error"))
    );
}

#[test]
fn pcr_accuracy_on_a_constant_bitrate_ts() {
    let mut f = Feed::new();
    // 10 ms steps of one PCR packet and nine null packets: 1000 packets per second.
    let step = |f: &mut Feed, ms: u64, offset: u64| {
        let mut d = pcr_packet(f, VIDEO, ms * 27_000 + offset, false).to_vec();
        for _ in 0..9 {
            d.extend_from_slice(&null_packet());
        }
        f.at(ms, &d);
    };
    for ms in (0..3010).step_by(10) {
        step(&mut f, ms, 0);
    }
    assert!(f.report().constant_bitrate);
    assert_eq!(f.status(Indicator::PcrAccuracyError), IndicatorStatus::Ok);
    assert!(
        f.report()
            .pcr_accuracy_max_ns
            .is_some_and(|ns| ns < PCR_ACCURACY_NS)
    );
    // One PCR 2 us off: two steps are wrong by 2 us.
    for ms in (3010..3500).step_by(10) {
        step(&mut f, ms, if ms == 3200 { 54 } else { 0 });
    }
    f.tick(4000);
    assert_eq!(f.count(Indicator::PcrAccuracyError), 2);
}

#[test]
fn pts_error_on_a_long_pts_gap() {
    let mut f = Feed::new();
    f.run(0, 500, true, none);
    // 800 ms of video payload without a unit start.
    for ms in (500u64..1300).step_by(10) {
        let mut d = Vec::new();
        if ms.is_multiple_of(100) {
            d.extend(f.pat());
            d.extend(f.pmt());
        }
        d.extend(f.es(VIDEO));
        f.at(ms, &d);
    }
    f.run(1300, 1500, true, none);
    f.tick(2000);
    assert_eq!(f.count(Indicator::PtsError), 1);
}

#[test]
fn cat_error_for_scrambling_without_cat_and_a_wrong_table() {
    let mut f = Feed::new();
    f.run(0, 1100, true, |f, _| {
        let mut p = f.es(VIDEO + 2);
        p[3] |= 0x80;
        p.to_vec()
    });
    f.tick(2000);
    assert_eq!(f.count(Indicator::CatError), 1);
    // A CAT clears it; another table on PID 1 counts again.
    let cat = long_section(0x01, 0xFFFF, 0, &[]);
    let d = f.section(1, &cat);
    f.at(2000, &d);
    let wrong = long_section(0x42, 1, 0, &[0, 1, 0xFF]);
    let d = f.section(1, &wrong);
    f.at(2010, &d);
    f.tick(3000);
    assert_eq!(f.count(Indicator::CatError), 2);
}

#[test]
fn nit_actual_error_only_once_a_nit_was_seen() {
    let mut f = Feed::new();
    f.run(0, 2000, true, none);
    f.tick(2000);
    assert_eq!(
        f.status(Indicator::NitActualError),
        IndicatorStatus::NotPresent
    );
    let nit = long_section(0x40, 1, 0, &[0xF0, 0x00, 0xF0, 0x00]);
    let d = f.section(0x10, &nit);
    f.at(2000, &d);
    f.run(2010, 13_000, true, none);
    f.tick(13_000);
    assert_eq!(f.count(Indicator::NitActualError), 1);
    assert_eq!(f.status(Indicator::NitActualError), IndicatorStatus::Error);
    // A table id that does not belong on PID 0x10.
    let d = f.section(0x10, &sdt(0x42, 1));
    f.at(13_000, &d);
    f.tick(14_000);
    assert_eq!(f.count(Indicator::NitActualError), 2);
}

#[test]
fn nit_other_error() {
    let mut f = Feed::new();
    let nit = long_section(0x41, 7, 0, &[0xF0, 0x00, 0xF0, 0x00]);
    f.run(0, 12_000, true, |f, ms| {
        if ms == 0 {
            f.section(0x10, &nit)
        } else {
            Vec::new()
        }
    });
    f.tick(12_000);
    assert_eq!(f.count(Indicator::NitOtherError), 1);
}

#[test]
fn si_repetition_and_sdt_actual_error_for_a_section_repeated_too_fast() {
    let mut f = Feed::new();
    f.run(0, 400, true, |f, ms| match ms {
        0 | 10 => f.section(0x11, &sdt(0x42, 1)),
        _ => Vec::new(),
    });
    f.tick(1000);
    assert_eq!(f.count(Indicator::SdtActualError), 1);
    assert_eq!(f.count(Indicator::SiRepetitionError), 1);
}

#[test]
fn sdt_actual_and_other_stop() {
    let mut f = Feed::new();
    f.run(0, 12_000, true, |f, ms| {
        if ms == 0 {
            let mut d = f.section(0x11, &sdt(0x42, 1));
            d.extend(f.section(0x11, &sdt(0x46, 2)));
            d
        } else {
            Vec::new()
        }
    });
    f.tick(12_000);
    assert_eq!(f.count(Indicator::SdtActualError), 1);
    assert_eq!(f.count(Indicator::SdtOtherError), 1);
}

#[test]
fn eit_actual_other_and_pf_errors() {
    let mut f = Feed::new();
    // EIT p/f actual: only section 0 for 3 s, then nothing; EIT other once.
    f.run(0, 12_000, true, |f, ms| {
        let mut d = Vec::new();
        if ms < 3000 && ms.is_multiple_of(500) {
            d.extend(f.section(0x12, &eit(0x4E, 0)));
        }
        if ms == 0 {
            d.extend(f.section(0x12, &eit(0x4F, 0)));
        }
        d
    });
    f.tick(12_000);
    assert_eq!(f.count(Indicator::EitPfError), 1, "section 1 never came");
    assert_eq!(f.count(Indicator::EitActualError), 1);
    assert_eq!(f.count(Indicator::EitOtherError), 1);
    // Another table id on PID 0x12.
    let d = f.section(0x12, &sdt(0x42, 1));
    f.at(12_000, &d);
    f.tick(13_000);
    assert_eq!(f.count(Indicator::EitActualError), 2);
}

#[test]
fn rst_and_tdt_errors() {
    let mut f = Feed::new();
    f.run(0, 33_000, true, |f, ms| {
        let mut d = Vec::new();
        if ms == 0 {
            d.extend(f.section(0x14, &tdt()));
            // Not a RST on the RST PID.
            d.extend(f.section(0x13, &tdt()));
        }
        d
    });
    f.tick(33_000);
    assert_eq!(f.count(Indicator::TdtError), 1, "TDT stopped for 30 s");
    assert_eq!(f.count(Indicator::RstError), 1);
}

#[test]
fn unreferenced_pid() {
    let mut f = Feed::new();
    f.run(0, 3000, true, |f, _| f.es(0x300).to_vec());
    f.tick(3000);
    let r = f.report();
    assert_eq!(f.count(Indicator::UnreferencedPid), 1, "once per PID");
    assert_eq!(r.unreferenced_pids, vec![0x300]);
    assert_eq!(f.status(Indicator::UnreferencedPid), IndicatorStatus::Error);
}

#[test]
fn silence_suspends_the_timeouts() {
    let mut f = Feed::new();
    f.run(0, 1000, true, none);
    // Nothing at all for five seconds, then the stream comes back.
    f.run(6000, 7000, true, none);
    f.tick(7000);
    assert_eq!(f.count(Indicator::PatError2), 0);
    assert_eq!(f.count(Indicator::PmtError2), 0);
    assert_eq!(f.count(Indicator::PtsError), 0);
}

#[test]
fn counters_reset_on_request() {
    let mut f = Feed::new();
    f.run(0, 500, true, none);
    f.next_cc(VIDEO);
    f.run(500, 1000, true, none);
    f.tick(1000);
    let first = f.report();
    let cc = first.get(Indicator::ContinuityCountError).expect("cc");
    assert_eq!(
        (cc.count, cc.last_1m, cc.last_15m, cc.last_1h),
        (1, 1, 1, 1)
    );
    assert!(cc.first_unix_ms.is_some() && cc.last_unix_ms.is_some());
    f.h.reset_tr101290();
    f.run(1000, 2000, true, none);
    f.tick(2000);
    let r = f.report();
    assert!(r.revision > first.revision);
    let cc = r.get(Indicator::ContinuityCountError).expect("cc");
    assert_eq!((cc.count, cc.first_unix_ms), (0, None));
}

#[test]
fn the_report_is_republished_only_when_it_changes() {
    let mut f = Feed::new();
    f.run(0, 2000, true, none);
    f.tick(2000);
    let rev = f.h.tr101290_revision();
    f.run(2000, 4000, true, none);
    f.tick(4000);
    assert_eq!(f.h.tr101290_revision(), rev);
}

#[test]
fn rates_cover_their_windows() {
    let mut r = Rates::new();
    r.add(0, 2);
    r.add(100, 3);
    assert_eq!(r.sums(100), (3, 5, 5));
    assert_eq!(r.sums(1000), (0, 0, 5));
    assert_eq!(r.sums(4000), (0, 0, 0));
}

#[test]
fn indicators_have_names_numbers_and_priorities() {
    assert_eq!(Indicator::ALL.len(), INDICATORS);
    for (i, ind) in Indicator::ALL.iter().enumerate() {
        assert_eq!(ind.index(), i);
        assert_eq!(Indicator::from_name(ind.name()), Some(*ind));
        let major = ind.number().split('.').next().expect("number");
        assert_eq!(major, ind.priority().to_string());
    }
}

// ---------------------------------------------------------------------- field test cases

const SCTE35: u16 = 0x102;
const DATA: u16 = 0x103;

fn program_1() -> Tr101290Scope {
    Tr101290Scope {
        programs: Some([1].into()),
        pids: None,
    }
}

#[test]
fn an_unscoped_multiplex_expects_every_program() {
    let mut f = Feed::new();
    f.other = Some(true);
    f.run(0, 7000, true, none);
    f.tick(7000);
    assert_eq!(f.count(Indicator::PidError), 2);
    assert_eq!(f.report().missing_pids, vec![OTHER_VIDEO, OTHER_AUDIO]);
}

#[test]
fn a_filtered_multiplex_expects_only_the_selected_program() {
    // A DVB adapter with a hardware PID filter: the PAT lists both programs and both PMTs
    // come, but only the elementary streams of program 1 are passed.
    let mut f = Feed::new();
    f.other = Some(true);
    f.a.set_tr101290_scope(program_1());
    f.run(0, 12_000, true, none);
    f.tick(12_000);
    assert_eq!(f.count(Indicator::PidError), 0);
    assert!(f.report().missing_pids.is_empty());
    // The PIDs of program 2 are still referenced: not unreferenced either.
    assert_eq!(f.count(Indicator::UnreferencedPid), 0);
    // The PMT of program 2 is not passed at all: no PMT_error_2 for it.
    let mut f = Feed::new();
    f.other = Some(false);
    f.a.set_tr101290_scope(program_1());
    f.run(0, 12_000, true, none);
    f.tick(12_000);
    assert_eq!(f.count(Indicator::PmtError2), 0);
    assert_eq!(f.count(Indicator::PidError), 0);
    // The selected program is checked as before.
    let mut f = Feed::new();
    f.other = Some(true);
    f.streams.push((0x0F, AUDIO));
    f.a.set_tr101290_scope(program_1());
    f.run(0, 7000, true, none);
    f.tick(7000);
    assert_eq!(f.count(Indicator::PidError), 1);
    assert_eq!(f.report().missing_pids, vec![AUDIO]);
}

#[test]
fn a_pid_filter_limits_the_expected_pids() {
    let mut f = Feed::new();
    f.streams.push((0x0F, AUDIO));
    f.a.set_tr101290_scope(Tr101290Scope {
        programs: None,
        pids: Some([0, PMT_PID, VIDEO].into()),
    });
    f.run(0, 7000, true, none);
    f.tick(7000);
    assert_eq!(f.count(Indicator::PidError), 0);
}

#[test]
fn sporadic_pids_are_not_expected_by_pid_error() {
    let mut f = Feed::new();
    // SCTE-35 (stream type 0x86) and private sections (0x05) carry data now and then.
    f.streams.push((0x86, SCTE35));
    f.streams.push((0x05, DATA));
    f.run(0, 12_000, true, none);
    f.tick(12_000);
    assert_eq!(f.count(Indicator::PidError), 0);
    assert!(f.report().missing_pids.is_empty());
}

/// EIT p/f actual sections 0 and 1 of service 1, each every `period` ms, section 1
/// `offset` ms after section 0.
fn eit_carousel(period: u64, offset: u64) -> impl FnMut(&mut Feed, u64) -> Vec<u8> {
    move |f: &mut Feed, ms: u64| {
        let mut d = Vec::new();
        if ms.is_multiple_of(period) {
            d.extend(f.section(0x12, &eit(0x4E, 0)));
        }
        if ms >= offset && (ms - offset).is_multiple_of(period) {
            d.extend(f.section(0x12, &eit(0x4E, 1)));
        }
        d
    }
}

#[test]
fn eit_sections_at_2_05_s_are_not_an_error() {
    // As measured on a professional headend: each section every 2.05 s, interleaved.
    let mut f = Feed::new();
    f.run(0, 30_000, true, eit_carousel(2050, 1020));
    f.tick(30_000);
    assert_eq!(f.count(Indicator::EitPfError), 0);
    assert_eq!(f.count(Indicator::EitActualError), 0);
    // Both sections together every 2.05 s: the EIT actual gap is 2.05 s as well.
    let mut f = Feed::new();
    f.run(0, 30_000, true, eit_carousel(2050, 0));
    f.tick(30_000);
    assert_eq!(f.count(Indicator::EitPfError), 0);
    assert_eq!(f.count(Indicator::EitActualError), 0);
}

#[test]
fn eit_pf_error_when_section_1_stops() {
    let mut f = Feed::new();
    // Both sections for 10 s, then section 0 alone.
    f.run(0, 20_000, true, |f, ms| {
        let mut d = Vec::new();
        if ms.is_multiple_of(1000) {
            d.extend(f.section(0x12, &eit(0x4E, 0)));
            if ms < 10_000 {
                d.extend(f.section(0x12, &eit(0x4E, 1)));
            }
        }
        d
    });
    f.tick(20_000);
    assert_eq!(f.count(Indicator::EitPfError), 1);
    assert_eq!(f.status(Indicator::EitPfError), IndicatorStatus::Error);
    assert_eq!(f.count(Indicator::EitActualError), 0);
}

/// 10 ms of a healthy stream at content time `ms`: a PCR on the video PID every 20 ms,
/// PAT (when `pat`) and PMT every 100 ms, an SDT every 500 ms, EIT p/f sections every
/// second, a video PES every 40 ms.
fn content(f: &mut Feed, ms: u64, pat: bool) -> Vec<u8> {
    let mut d = Vec::new();
    if ms.is_multiple_of(20) {
        d.extend_from_slice(&pcr_packet(f, VIDEO, ms * 27_000, false));
    }
    if ms.is_multiple_of(100) {
        if pat {
            d.extend(f.pat());
        }
        d.extend(f.pmt());
    }
    if ms.is_multiple_of(500) {
        d.extend(f.section(0x11, &sdt(0x42, 1)));
    }
    if ms.is_multiple_of(1000) {
        d.extend(f.section(0x12, &eit(0x4E, 0)));
    }
    if ms % 1000 == 500 {
        d.extend(f.section(0x12, &eit(0x4E, 1)));
    }
    if ms.is_multiple_of(40) {
        d.extend(f.pes(VIDEO));
    } else {
        d.extend(f.es(VIDEO));
    }
    d
}

/// Delivers the content from `from` to `to` ms in bursts: each burst carries `sizes[i]` ms
/// of content and arrives at once, when its content ends (the way HTTP delivers it).
fn bursts(f: &mut Feed, from: u64, to: u64, sizes: &[u64], pat: impl Fn(u64) -> bool) {
    let mut ms = from;
    let mut i = 0;
    while ms < to {
        let size = sizes[i % sizes.len()];
        let end = (ms + size).min(to);
        let mut d = Vec::new();
        for t in (ms..end).step_by(10) {
            d.extend(content(f, t, pat(t)));
        }
        f.at(end, &d);
        ms = end;
        i += 1;
    }
}

const SI_TIMED: [Indicator; 7] = [
    Indicator::PatError2,
    Indicator::PmtError2,
    Indicator::PtsError,
    Indicator::SiRepetitionError,
    Indicator::SdtActualError,
    Indicator::EitActualError,
    Indicator::EitPfError,
];

#[test]
fn bursty_arrival_with_a_steady_pcr_has_no_timing_errors() {
    let mut f = Feed::new();
    // 200 to 900 ms of content per burst, arriving 200 to 900 ms apart.
    bursts(&mut f, 0, 20_000, &[800, 200, 900, 400, 600], |_| true);
    f.tick(20_000);
    for i in SI_TIMED {
        assert_eq!(f.count(i), 0, "{}", i.name());
    }
    assert_eq!(f.report().time_base, TimeBase::Pcr);
}

#[test]
fn without_a_pcr_the_arrival_time_is_used() {
    let mut f = Feed::new();
    f.run(0, 2000, true, none);
    f.tick(2000);
    assert_eq!(f.report().time_base, TimeBase::Arrival);
}

#[test]
fn the_clock_follows_the_arrival_when_the_pcr_stops() {
    let mut f = Feed::new();
    for t in (0..2000).step_by(10) {
        let d = content(&mut f, t, true);
        f.at(t, &d);
    }
    // The PCR stops, the rest goes on; then the PAT stops too.
    let f2 = |f: &mut Feed, t: u64, pat: bool| {
        let d: Vec<u8> = content(f, t, pat)
            .chunks(TS_PACKET_SIZE)
            .filter(|p| p[3] & 0x30 != 0x20)
            .flatten()
            .copied()
            .collect();
        f.at(t, &d);
    };
    for t in (2000..4000).step_by(10) {
        f2(&mut f, t, true);
    }
    f.tick(4000);
    assert_eq!(f.report().time_base, TimeBase::Arrival);
    for t in (4000..6000).step_by(10) {
        f2(&mut f, t, !(4000..5000).contains(&t));
    }
    f.tick(6000);
    assert_eq!(f.count(Indicator::PatError2), 1);
}

#[test]
fn bursty_arrival_still_finds_a_pat_that_stops() {
    let mut f = Feed::new();
    // The PAT is missing from 5 s to 6 s of content time.
    bursts(&mut f, 0, 10_000, &[800, 200, 900, 400, 600], |t| {
        !(5000..6000).contains(&t)
    });
    f.tick(10_000);
    assert_eq!(f.count(Indicator::PatError2), 1);
    assert_eq!(f.count(Indicator::SiRepetitionError), 0);
}

#[test]
fn segments_with_pauses_between_them_have_no_timing_errors() {
    // HLS: two seconds of content every two seconds, fetched within 100 ms.
    let mut f = Feed::new();
    for seg in 0..10u64 {
        let start = seg * 2000;
        let mut d = Vec::new();
        for t in (start..start + 2000).step_by(10) {
            d.extend(content(&mut f, t, true));
        }
        // Delivered in five chunks over 100 ms, 1.9 s after the previous segment came.
        let at = start + 100;
        let per = d.len().div_ceil(5 * TS_PACKET_SIZE) * TS_PACKET_SIZE;
        for (k, chunk) in d.chunks(per).enumerate() {
            f.at(at + k as u64 * 20, chunk);
        }
    }
    f.tick(21_000);
    for i in SI_TIMED {
        assert_eq!(f.count(i), 0, "{}", i.name());
    }
}

#[test]
fn an_outage_with_a_pcr_jump_counts_no_timeouts() {
    let mut f = Feed::new();
    for t in (0..2000).step_by(10) {
        let d = content(&mut f, t, true);
        f.at(t, &d);
    }
    // The source stops for five seconds; the live encoder went on meanwhile.
    for t in (7000..9000).step_by(10) {
        let d = content(&mut f, t, true);
        f.at(t, &d);
    }
    f.tick(9000);
    for i in SI_TIMED {
        assert_eq!(f.count(i), 0, "{}", i.name());
    }
}
