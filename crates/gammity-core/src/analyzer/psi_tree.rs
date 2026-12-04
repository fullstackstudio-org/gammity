//! The full PSI/SI tree of a transport stream: PAT and PMTs (from [`super::PsiTracker`]) plus
//! CAT, NIT actual/other, SDT actual/other, EIT present/following and TDT/TOT.
//!
//! [`SiTracker`] reassembles the DVB SI PIDs (CAT `0x01`, NIT `0x10` or the network PID from
//! the PAT, SDT/BAT `0x11`, EIT `0x12`, TDT/TOT `0x14`) and keeps the last parsed section per
//! sub-table and section number. Like the PAT/PMT tracker it compares the section CRC first:
//! a repeated, unchanged section costs a map lookup and nothing else. Only a section with a
//! new CRC is parsed (which also verifies the CRC) and marks the tree as changed.
//!
//! The time of TDT and TOT changes with every table, so it does not mark the tree changed;
//! it is kept separately ([`SiTracker::time_unix`]) and published as a gauge. A TOT counts as
//! changed only when its descriptors (the local time offsets) change.
//!
//! EIT schedule tables are not part of the tree (they are large and belong to the EPG); only
//! sections 0 (present) and 1 (following) of tables `0x4E`/`0x4F` are kept. The number of
//! stored sections is capped at [`MAX_SI_SECTIONS`] so a hostile input cannot grow the tree
//! without bound.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gammity_ts::packet::PID_CAT;
use gammity_ts::psi::{
    PID_EIT, PID_NIT, PID_SDT, PID_TDT, TABLE_ID_CAT, TABLE_ID_EIT_PF_ACTUAL,
    TABLE_ID_EIT_PF_OTHER, TABLE_ID_NIT_ACTUAL, TABLE_ID_NIT_OTHER, TABLE_ID_SDT_ACTUAL,
    TABLE_ID_SDT_OTHER, TABLE_ID_TDT, TABLE_ID_TOT,
};
use gammity_ts::{Cat, Eit, EitEvent, Nit, Sdt, SectionAssembler, Tdt, Tot, TsPacket, crc32_mpeg2};

use super::psi::PsiSnapshot;

/// Most SI sections kept in the tree (all tables together).
pub const MAX_SI_SECTIONS: usize = 4096;

/// Source of tree revisions: unique per process, so a restarted analyzer never repeats one.
static REVISION: AtomicU64 = AtomicU64::new(1);

/// The next tree revision.
pub(crate) fn next_revision() -> u64 {
    REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Present and following event of one service (EIT p/f).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EitPf {
    /// From EIT actual (`0x4E`) or other (`0x4F`).
    pub actual: bool,
    /// `service_id`.
    pub service_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// Table version.
    pub version: u8,
    /// Section 0: the event running now.
    pub present: Option<EitEvent>,
    /// Section 1: the next event.
    pub following: Option<EitEvent>,
}

/// The DVB SI part of the tree. Multi-section tables are merged (the sections present, in
/// section order).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SiSnapshot {
    /// Conditional access table.
    pub cat: Option<Cat>,
    /// NIT of this network.
    pub nit_actual: Option<Nit>,
    /// NITs of other networks.
    pub nit_other: Vec<Nit>,
    /// SDT of this transport stream.
    pub sdt_actual: Option<Sdt>,
    /// SDTs of other transport streams.
    pub sdt_other: Vec<Sdt>,
    /// Present/following events, actual first, by service id.
    pub eit_pf: Vec<EitPf>,
    /// Time offset table (its time is the time it was last changed; see [`SiTracker`]).
    pub tot: Option<Tot>,
}

/// The whole tree as published (only when a section CRC changed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PsiTreeSnapshot {
    /// Unique, increasing per publication.
    pub revision: u64,
    /// PAT and PMTs.
    pub psi: PsiSnapshot,
    /// CAT, NIT, SDT, EIT p/f, TOT.
    pub si: SiSnapshot,
}

/// A parsed SI section.
#[derive(Debug, Clone)]
enum Table {
    Cat(Cat),
    Nit(Nit),
    Sdt(Sdt),
    Eit(Eit),
}

/// Identifies one section: sub-table (`table_id`, extension, extra ids) and section number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SectionKey {
    table_id: u8,
    ext: u16,
    /// `original_network_id` (SDT) or `transport_stream_id << 16 | original_network_id` (EIT).
    extra: u32,
    section: u8,
}

#[derive(Debug, Clone)]
struct Stored {
    version: u8,
    crc: u32,
    table: Table,
}

/// Index of the assembler per SI PID.
const ASM_CAT: usize = 0;
const ASM_NIT: usize = 1;
const ASM_SDT: usize = 2;
const ASM_EIT: usize = 3;
const ASM_TDT: usize = 4;

/// Reassembles and parses the DVB SI tables of one transport stream. See the module docs.
#[derive(Debug)]
pub struct SiTracker {
    nit_pid: u16,
    asm: [SectionAssembler; 5],
    sections: BTreeMap<SectionKey, Stored>,
    /// CRC over the TOT descriptor loop, and the TOT.
    tot: Option<(u32, Tot)>,
    time_unix: Option<i64>,
    cap_logged: bool,
}

impl Default for SiTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SiTracker {
    /// An empty tracker (NIT on PID `0x10` until the PAT says otherwise).
    pub fn new() -> Self {
        Self {
            nit_pid: PID_NIT,
            asm: Default::default(),
            sections: BTreeMap::new(),
            tot: None,
            time_unix: None,
            cap_logged: false,
        }
    }

    /// Follows the NIT on `pid` (the PAT's network PID); `None` returns to `0x10`.
    pub fn set_nit_pid(&mut self, pid: Option<u16>) {
        let pid = pid.unwrap_or(PID_NIT) & 0x1FFF;
        if pid != self.nit_pid {
            self.nit_pid = pid;
            if let Some(a) = self.asm.get_mut(ASM_NIT) {
                a.reset();
            }
        }
    }

    /// True when `pid` carries SI this tracker follows.
    #[inline]
    pub fn is_si_pid(&self, pid: u16) -> bool {
        matches!(pid, PID_CAT | PID_SDT | PID_EIT | PID_TDT) || pid == self.nit_pid
    }

    /// The latest TDT/TOT time, Unix seconds.
    pub fn time_unix(&self) -> Option<i64> {
        self.time_unix
    }

    /// Forgets everything (input switch).
    pub fn reset(&mut self) {
        for a in &mut self.asm {
            a.reset();
        }
        self.sections.clear();
        self.tot = None;
        self.time_unix = None;
        self.nit_pid = PID_NIT;
    }

    /// Feeds one packet; returns true when the tree changed. Other PIDs are ignored.
    pub fn push(&mut self, packet: &TsPacket<'_>) -> bool {
        self.push_observed(packet, |_, _| {})
    }

    /// [`Self::push`], showing every complete section to `observe` (with its PID) before it
    /// is used: whatever its table id, CRC or version.
    pub fn push_observed<F: FnMut(u16, &[u8])>(
        &mut self,
        packet: &TsPacket<'_>,
        mut observe: F,
    ) -> bool {
        let pid = packet.pid();
        let which = match pid {
            p if p == self.nit_pid => ASM_NIT,
            PID_CAT => ASM_CAT,
            PID_SDT => ASM_SDT,
            PID_EIT => ASM_EIT,
            PID_TDT => ASM_TDT,
            _ => return false,
        };
        let Self {
            asm,
            sections,
            tot,
            time_unix,
            cap_logged,
            ..
        } = self;
        let Some(asm) = asm.get_mut(which) else {
            return false;
        };
        let mut changed = false;
        asm.push(packet, |section| {
            observe(pid, section);
            changed |= on_section(which, section, sections, tot, time_unix, cap_logged);
        });
        changed
    }

    /// Builds the SI part of the tree.
    pub fn snapshot(&self) -> SiSnapshot {
        let mut si = SiSnapshot {
            tot: self.tot.as_ref().map(|(_, t)| t.clone()),
            ..SiSnapshot::default()
        };
        let mut cat: Vec<&Cat> = Vec::new();
        // Sub-tables in key order; the sections of one sub-table are adjacent.
        let mut nit: Vec<(SectionKey, Vec<&Nit>)> = Vec::new();
        let mut sdt: Vec<(SectionKey, Vec<&Sdt>)> = Vec::new();
        let mut eit: Vec<(SectionKey, Vec<&Eit>)> = Vec::new();
        fn group<'a, T>(groups: &mut Vec<(SectionKey, Vec<&'a T>)>, key: SectionKey, t: &'a T) {
            let sub = SectionKey { section: 0, ..key };
            match groups.last_mut() {
                Some((k, v)) if *k == sub => v.push(t),
                _ => groups.push((sub, vec![t])),
            }
        }
        for (key, stored) in &self.sections {
            match &stored.table {
                Table::Cat(c) => cat.push(c),
                Table::Nit(n) => group(&mut nit, *key, n),
                Table::Sdt(s) => group(&mut sdt, *key, s),
                Table::Eit(e) => group(&mut eit, *key, e),
            }
        }
        if let Some(first) = cat.first() {
            si.cat = Some(Cat {
                section_number: 0,
                last_section_number: 0,
                descriptors: cat
                    .iter()
                    .flat_map(|c| c.descriptors.iter().cloned())
                    .collect(),
                ..(*first).clone()
            });
        }
        for (key, parts) in nit {
            let Some(first) = parts.first() else { continue };
            let merged = Nit {
                section_number: 0,
                last_section_number: 0,
                network_descriptors: parts
                    .iter()
                    .flat_map(|n| n.network_descriptors.iter().cloned())
                    .collect(),
                transport_streams: parts
                    .iter()
                    .flat_map(|n| n.transport_streams.iter().cloned())
                    .collect(),
                ..(*first).clone()
            };
            if key.table_id == TABLE_ID_NIT_ACTUAL && si.nit_actual.is_none() {
                si.nit_actual = Some(merged);
            } else {
                si.nit_other.push(merged);
            }
        }
        for (key, parts) in sdt {
            let Some(first) = parts.first() else { continue };
            let merged = Sdt {
                section_number: 0,
                last_section_number: 0,
                services: parts
                    .iter()
                    .flat_map(|s| s.services.iter().cloned())
                    .collect(),
                ..(*first).clone()
            };
            if key.table_id == TABLE_ID_SDT_ACTUAL && si.sdt_actual.is_none() {
                si.sdt_actual = Some(merged);
            } else {
                si.sdt_other.push(merged);
            }
        }
        for (key, parts) in eit {
            let Some(first) = parts.first() else { continue };
            let event = |n: u8| {
                parts
                    .iter()
                    .find(|e| e.section_number == n)
                    .and_then(|e| e.events.first().cloned())
            };
            si.eit_pf.push(EitPf {
                actual: key.table_id == TABLE_ID_EIT_PF_ACTUAL,
                service_id: first.service_id,
                transport_stream_id: first.transport_stream_id,
                original_network_id: first.original_network_id,
                version: first.version,
                present: event(0),
                following: event(1),
            });
        }
        si
    }

    /// Bytes of reassembly buffers held (allocated on the first section of each PID).
    pub fn buffer_bytes(&self) -> usize {
        self.asm.len() * (gammity_ts::section::MAX_SECTION_LENGTH + 3)
    }
}

/// The CRC_32 field of a complete long section (its last four bytes).
fn section_crc(section: &[u8]) -> Option<u32> {
    let tail = section
        .len()
        .checked_sub(4)
        .and_then(|i| section.get(i..))?;
    <[u8; 4]>::try_from(tail).ok().map(u32::from_be_bytes)
}

fn u16_at(s: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*s.get(at)?, *s.get(at + 1)?]))
}

/// Handles one complete section of SI PID `which`; returns true when the tree changed.
fn on_section(
    which: usize,
    section: &[u8],
    sections: &mut BTreeMap<SectionKey, Stored>,
    tot: &mut Option<(u32, Tot)>,
    time_unix: &mut Option<i64>,
    cap_logged: &mut bool,
) -> bool {
    let Some(&table_id) = section.first() else {
        return false;
    };
    match (which, table_id) {
        (ASM_TDT, TABLE_ID_TDT) => {
            if let Ok(t) = Tdt::parse(section) {
                *time_unix = t.utc.to_unix();
            }
            return false;
        }
        (ASM_TDT, TABLE_ID_TOT) => {
            let Ok(t) = Tot::parse(section) else {
                return false;
            };
            *time_unix = t.utc.to_unix();
            // Header (3) + UTC (5) up to the CRC: the descriptor loop with its length.
            let key = crc32_mpeg2(
                section
                    .get(8..section.len().saturating_sub(4))
                    .unwrap_or_default(),
            );
            if tot.as_ref().is_some_and(|(k, _)| *k == key) {
                return false;
            }
            *tot = Some((key, t));
            return true;
        }
        (ASM_CAT, TABLE_ID_CAT)
        | (ASM_NIT, TABLE_ID_NIT_ACTUAL | TABLE_ID_NIT_OTHER)
        | (ASM_SDT, TABLE_ID_SDT_ACTUAL | TABLE_ID_SDT_OTHER)
        | (ASM_EIT, TABLE_ID_EIT_PF_ACTUAL | TABLE_ID_EIT_PF_OTHER) => {}
        _ => return false,
    }
    // Long section header: ext at 3, version/current_next at 5, section_number at 6.
    let (Some(ext), Some(&vb), Some(&number)) =
        (u16_at(section, 3), section.get(5), section.get(6))
    else {
        return false;
    };
    if vb & 0x01 == 0 {
        return false; // not applicable yet
    }
    let version = (vb >> 1) & 0x1F;
    let extra = match table_id {
        TABLE_ID_SDT_ACTUAL | TABLE_ID_SDT_OTHER => u32::from(u16_at(section, 8).unwrap_or(0)),
        TABLE_ID_EIT_PF_ACTUAL | TABLE_ID_EIT_PF_OTHER => {
            if number > 1 {
                return false;
            }
            (u32::from(u16_at(section, 8).unwrap_or(0)) << 16)
                | u32::from(u16_at(section, 10).unwrap_or(0))
        }
        _ => 0,
    };
    let key = SectionKey {
        table_id,
        ext: if table_id == TABLE_ID_CAT { 0 } else { ext },
        extra,
        section: number,
    };
    let Some(crc) = section_crc(section) else {
        return false;
    };
    let known = sections.get(&key);
    if known.is_some_and(|s| s.crc == crc) {
        return false;
    }
    if known.is_none() && sections.len() >= MAX_SI_SECTIONS {
        if !*cap_logged {
            *cap_logged = true;
            tracing::warn!(
                max = MAX_SI_SECTIONS,
                "too many SI sections; further sub-tables are left out of the PSI tree"
            );
        }
        return false;
    }
    let table = match table_id {
        TABLE_ID_CAT => Cat::parse(section).map(Table::Cat),
        TABLE_ID_NIT_ACTUAL | TABLE_ID_NIT_OTHER => Nit::parse(section).map(Table::Nit),
        TABLE_ID_SDT_ACTUAL | TABLE_ID_SDT_OTHER => Sdt::parse(section).map(Table::Sdt),
        _ => Eit::parse(section).map(Table::Eit),
    };
    let Ok(table) = table else {
        return false;
    };
    // A new version invalidates the other sections of the old one.
    let first = SectionKey { section: 0, ..key };
    let last = SectionKey {
        section: u8::MAX,
        ..key
    };
    let stale: Vec<SectionKey> = sections
        .range(first..=last)
        .filter(|(k, s)| **k != key && s.version != version)
        .map(|(k, _)| *k)
        .collect();
    for k in stale {
        sections.remove(&k);
    }
    sections.insert(
        key,
        Stored {
            version,
            crc,
            table,
        },
    );
    true
}

/// Builds a tree snapshot with a fresh revision.
pub(crate) fn tree(psi: PsiSnapshot, si: SiSnapshot) -> Arc<PsiTreeSnapshot> {
    Arc::new(PsiTreeSnapshot {
        revision: next_revision(),
        psi,
        si,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::TS_PACKET_SIZE;
    use gammity_ts::{SdtService, SectionPacketizer};

    fn feed(t: &mut SiTracker, pid: u16, section: &[u8]) -> bool {
        let mut out = Vec::new();
        SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, 0, &mut out);
        let mut changed = false;
        for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
            changed |= t.push(&TsPacket::new(raw));
        }
        // Each call starts with CC 0; reset so the assembler does not see a jump.
        for a in &mut t.asm {
            a.reset();
        }
        changed
    }

    fn sdt(version: u8, name: &str) -> Vec<u8> {
        use gammity_ts::descriptor::ServiceDescriptor;
        use gammity_ts::{Charset, KnownDescriptor};
        let d = KnownDescriptor::Service(ServiceDescriptor::new(1, "prov", name, Charset::Utf8))
            .to_descriptor()
            .expect("descriptor");
        Sdt {
            actual: true,
            transport_stream_id: 1,
            original_network_id: 2,
            version,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            services: vec![SdtService {
                service_id: 7,
                eit_schedule: false,
                eit_present_following: true,
                running_status: 4,
                free_ca_mode: false,
                descriptors: vec![d],
            }],
        }
        .to_section()
        .expect("sdt")
    }

    #[test]
    fn changes_only_on_new_crc() {
        let mut t = SiTracker::new();
        assert!(feed(&mut t, PID_SDT, &sdt(0, "One")));
        assert!(!feed(&mut t, PID_SDT, &sdt(0, "One")), "repeat");
        assert!(feed(&mut t, PID_SDT, &sdt(1, "Two")));
        let s = t.snapshot();
        let sdt = s.sdt_actual.expect("sdt");
        assert_eq!(sdt.services[0].name().as_deref(), Some("Two"));
        assert!(s.sdt_other.is_empty());
        // A corrupted section (bad CRC) is ignored.
        let mut bad = self::sdt(2, "Three");
        let n = bad.len();
        bad[n - 1] ^= 0xFF;
        assert!(!feed(&mut t, PID_SDT, &bad));
    }

    #[test]
    fn tdt_moves_the_clock_but_not_the_tree() {
        let mut t = SiTracker::new();
        let tdt = Tdt {
            utc: gammity_ts::UtcTime::from_unix(1_700_000_000).expect("time"),
        }
        .to_section();
        assert!(!feed(&mut t, PID_TDT, &tdt));
        assert_eq!(t.time_unix(), Some(1_700_000_000));
    }
}
