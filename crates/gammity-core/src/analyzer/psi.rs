//! PAT/PMT tracking on a raw transport stream.
//!
//! [`PsiTracker`] reassembles the PAT on PID 0 and the PMTs of the programs it is asked to
//! follow, and reports a change only when the CRC of a section differs from the last one seen
//! for that table. Repeated, unchanged sections cost a CRC comparison and nothing else: no
//! parsing and no allocation. It is shared by the `select` stage (one program) and the
//! [`crate::analyzer::Analyzer`] (all programs).

use gammity_ts::packet::PID_PAT;
use gammity_ts::psi::{TABLE_ID_PAT, TABLE_ID_PMT};
use gammity_ts::{Pat, Pmt, SectionAssembler, TsPacket};

/// Which programs of the PAT a [`PsiTracker`] follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramFilter {
    /// Every program (analyzer).
    All,
    /// The first program listed in the PAT.
    First,
    /// The program with this number.
    Number(u16),
}

/// What a packet changed in the tracked PSI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PsiChange {
    /// The (merged) PAT changed.
    pub pat: bool,
    /// At least one tracked PMT changed.
    pub pmt: bool,
}

impl PsiChange {
    /// True when anything changed.
    pub fn any(self) -> bool {
        self.pat || self.pmt
    }

    fn merge(&mut self, other: Self) {
        self.pat |= other.pat;
        self.pmt |= other.pmt;
    }
}

/// One followed program: its PMT PID, assembler and the last PMT seen.
#[derive(Debug)]
struct PmtSlot {
    program_number: u16,
    pid: u16,
    asm: SectionAssembler,
    crc: Option<u32>,
    pmt: Option<Pmt>,
}

/// Small bitset over the 8192 PIDs.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PidSet([u64; 128]);

impl std::fmt::Debug for PidSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Default for PidSet {
    fn default() -> Self {
        Self([0; 128])
    }
}

impl PidSet {
    #[inline]
    pub(crate) fn contains(&self, pid: u16) -> bool {
        let pid = usize::from(pid & 0x1FFF);
        self.0
            .get(pid >> 6)
            .is_some_and(|w| w & (1u64 << (pid & 63)) != 0)
    }

    #[inline]
    pub(crate) fn insert(&mut self, pid: u16) {
        let pid = usize::from(pid & 0x1FFF);
        if let Some(w) = self.0.get_mut(pid >> 6) {
            *w |= 1u64 << (pid & 63);
        }
    }

    #[inline]
    pub(crate) fn remove(&mut self, pid: u16) {
        let pid = usize::from(pid & 0x1FFF);
        if let Some(w) = self.0.get_mut(pid >> 6) {
            *w &= !(1u64 << (pid & 63));
        }
    }

    pub(crate) fn fill(&mut self) {
        self.0 = [u64::MAX; 128];
    }

    pub(crate) fn clear(&mut self) {
        self.0 = [0; 128];
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        (0u16..0x2000).filter(|&p| self.contains(p))
    }
}

/// Reassembles and parses PAT and PMTs, reporting changes by section CRC. See module docs.
#[derive(Debug)]
pub struct PsiTracker {
    filter: ProgramFilter,
    pat_asm: SectionAssembler,
    /// CRC and parsed section per `section_number` of the current PAT version.
    pat_sections: Vec<Option<(u32, Pat)>>,
    pat: Option<Pat>,
    pmts: Vec<PmtSlot>,
    /// PID 0 plus every followed PMT PID: the fast "is this PSI" check.
    psi_pids: PidSet,
}

impl PsiTracker {
    /// Creates a tracker following the programs selected by `filter`.
    pub fn new(filter: ProgramFilter) -> Self {
        let mut psi_pids = PidSet::default();
        psi_pids.insert(PID_PAT);
        Self {
            filter,
            pat_asm: SectionAssembler::new(),
            pat_sections: Vec::new(),
            pat: None,
            pmts: Vec::new(),
            psi_pids,
        }
    }

    /// Forgets everything (input switch): the next PAT/PMT is reported as a change.
    pub fn reset(&mut self) {
        self.pat_asm.reset();
        self.pat_sections.clear();
        self.pat = None;
        self.pmts.clear();
        self.psi_pids.clear();
        self.psi_pids.insert(PID_PAT);
    }

    /// True when `pid` carries PSI this tracker follows (PID 0 or a followed PMT PID).
    #[inline]
    pub fn is_psi_pid(&self, pid: u16) -> bool {
        self.psi_pids.contains(pid)
    }

    /// The current PAT, merged over its sections.
    pub fn pat(&self) -> Option<&Pat> {
        self.pat.as_ref()
    }

    /// The followed programs as `(program_number, pmt_pid, pmt)`, in PAT order.
    pub fn programs(&self) -> impl Iterator<Item = (u16, u16, Option<&Pmt>)> + '_ {
        self.pmts
            .iter()
            .map(|s| (s.program_number, s.pid, s.pmt.as_ref()))
    }

    /// The first followed program that has a PMT: `(pmt_pid, pmt)`.
    pub fn first_pmt(&self) -> Option<(u16, &Pmt)> {
        self.pmts
            .iter()
            .find_map(|s| s.pmt.as_ref().map(|p| (s.pid, p)))
    }

    /// Feeds one packet. Packets on other PIDs are ignored cheaply.
    pub fn push(&mut self, packet: &TsPacket<'_>) -> PsiChange {
        let pid = packet.pid();
        if !self.psi_pids.contains(pid) {
            return PsiChange::default();
        }
        let mut change = PsiChange::default();
        if pid == PID_PAT {
            let mut pat_changed = false;
            let Self {
                pat_asm,
                pat_sections,
                pat,
                ..
            } = self;
            pat_asm.push(packet, |section| {
                pat_changed |= Self::on_pat_section(pat_sections, pat, section);
            });
            if pat_changed {
                self.update_slots();
                change.pat = true;
            }
        }
        // A PMT PID may in theory equal another program's PMT PID; check every slot.
        for slot in self.pmts.iter_mut().filter(|s| s.pid == pid) {
            let PmtSlot {
                program_number,
                asm,
                crc,
                pmt,
                ..
            } = slot;
            let mut changed = false;
            asm.push(packet, |section| {
                changed |= Self::on_pmt_section(*program_number, crc, pmt, section);
            });
            change.merge(PsiChange {
                pat: false,
                pmt: changed,
            });
        }
        change
    }

    /// Handles a complete PAT section; returns true when the merged PAT changed.
    fn on_pat_section(
        sections: &mut Vec<Option<(u32, Pat)>>,
        merged: &mut Option<Pat>,
        section: &[u8],
    ) -> bool {
        if section.first() != Some(&TABLE_ID_PAT) {
            return false;
        }
        let Some(crc) = section_crc(section) else {
            return false;
        };
        // Header bytes: section_number at 6, last_section_number at 7.
        let (Some(&number), Some(&last)) = (section.get(6), section.get(7)) else {
            return false;
        };
        let idx = usize::from(number);
        if sections.len() != usize::from(last) + 1 {
            sections.clear();
            sections.resize_with(usize::from(last) + 1, || None);
        }
        if sections
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|(c, _)| *c == crc)
        {
            return false;
        }
        let Ok(pat) = Pat::parse(section) else {
            return false;
        };
        if !pat.current_next {
            return false;
        }
        // A new version invalidates the other sections of the old one.
        if sections
            .iter()
            .flatten()
            .any(|(_, p)| p.version != pat.version)
        {
            sections.iter_mut().for_each(|s| *s = None);
        }
        if let Some(slot) = sections.get_mut(idx) {
            *slot = Some((crc, pat));
        }
        if sections.iter().any(Option::is_none) {
            return false;
        }
        let parts: Vec<Pat> = sections.iter().flatten().map(|(_, p)| p.clone()).collect();
        let Ok(new) = Pat::merge(&parts) else {
            return false;
        };
        if merged.as_ref() == Some(&new) {
            return false;
        }
        *merged = Some(new);
        true
    }

    /// Handles a complete section on a PMT PID; returns true when this program's PMT changed.
    fn on_pmt_section(
        program_number: u16,
        crc_slot: &mut Option<u32>,
        pmt_slot: &mut Option<Pmt>,
        section: &[u8],
    ) -> bool {
        if section.first() != Some(&TABLE_ID_PMT) {
            return false;
        }
        // table_id_extension (bytes 3..5) is the program number; a PMT PID may carry several.
        let (Some(&hi), Some(&lo)) = (section.get(3), section.get(4)) else {
            return false;
        };
        if u16::from_be_bytes([hi, lo]) != program_number {
            return false;
        }
        let Some(crc) = section_crc(section) else {
            return false;
        };
        if *crc_slot == Some(crc) {
            return false;
        }
        let Ok(pmt) = Pmt::parse(section) else {
            return false;
        };
        if !pmt.current_next {
            return false;
        }
        *crc_slot = Some(crc);
        *pmt_slot = Some(pmt);
        true
    }

    /// Rebuilds the followed PMT slots after a PAT change, keeping unchanged ones.
    fn update_slots(&mut self) {
        let Some(pat) = &self.pat else {
            return;
        };
        let wanted: Vec<(u16, u16)> = match self.filter {
            ProgramFilter::All => pat.programs().map(|e| (e.program_number, e.pid)).collect(),
            ProgramFilter::First => pat
                .programs()
                .take(1)
                .map(|e| (e.program_number, e.pid))
                .collect(),
            ProgramFilter::Number(n) => pat
                .programs()
                .filter(|e| e.program_number == n)
                .take(1)
                .map(|e| (e.program_number, e.pid))
                .collect(),
        };
        let mut old = std::mem::take(&mut self.pmts);
        for (program_number, pid) in wanted {
            match old
                .iter()
                .position(|s| s.program_number == program_number && s.pid == pid)
            {
                Some(i) => self.pmts.push(old.swap_remove(i)),
                None => self.pmts.push(PmtSlot {
                    program_number,
                    pid,
                    asm: SectionAssembler::new(),
                    crc: None,
                    pmt: None,
                }),
            }
        }
        self.psi_pids.clear();
        self.psi_pids.insert(PID_PAT);
        for s in &self.pmts {
            self.psi_pids.insert(s.pid);
        }
    }

    /// Builds an owned snapshot of the PAT and the followed PMTs.
    pub fn snapshot(&self) -> PsiSnapshot {
        PsiSnapshot {
            pat: self.pat.clone(),
            pmts: self
                .pmts
                .iter()
                .filter_map(|s| {
                    s.pmt.as_ref().map(|p| PmtEntry {
                        pid: s.pid,
                        pmt: p.clone(),
                    })
                })
                .collect(),
        }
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

/// A PMT together with the PID it was received on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmtEntry {
    /// PMT PID.
    pub pid: u16,
    /// The parsed table.
    pub pmt: Pmt,
}

/// Owned copy of the PSI tree as far as v1 models it (PAT and PMTs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PsiSnapshot {
    /// The PAT, if one was received.
    pub pat: Option<Pat>,
    /// PMTs of the programs in the PAT that were received, in PAT order.
    pub pmts: Vec<PmtEntry>,
}

impl PsiSnapshot {
    /// The PMT of `program_number`, if received.
    pub fn pmt(&self, program_number: u16) -> Option<&PmtEntry> {
        self.pmts
            .iter()
            .find(|e| e.pmt.program_number == program_number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::TS_PACKET_SIZE;
    use gammity_ts::{PatEntry, PmtStream, SectionPacketizer};

    fn packets(pid: u16, section: &[u8], cc: u8) -> Vec<u8> {
        let mut out = Vec::new();
        SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, cc, &mut out);
        out
    }

    fn feed(t: &mut PsiTracker, data: &[u8]) -> PsiChange {
        let mut c = PsiChange::default();
        for p in data.as_chunks::<TS_PACKET_SIZE>().0 {
            c.merge(t.push(&TsPacket::new(p)));
        }
        c
    }

    fn pmt(pnr: u16, version: u8, pids: &[u16]) -> Pmt {
        Pmt {
            program_number: pnr,
            version,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: pids.first().copied().unwrap_or(0x1FFF),
            program_descriptors: Vec::new(),
            streams: pids
                .iter()
                .map(|&pid| PmtStream {
                    stream_type: 0x1B,
                    pid,
                    descriptors: Vec::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn reports_changes_only_on_new_crc() {
        let pat = Pat::new(
            1,
            0,
            vec![
                PatEntry {
                    program_number: 1,
                    pid: 0x100,
                },
                PatEntry {
                    program_number: 2,
                    pid: 0x200,
                },
            ],
        )
        .to_section()
        .expect("pat");
        let mut t = PsiTracker::new(ProgramFilter::Number(2));
        assert_eq!(
            feed(&mut t, &packets(0, &pat, 0)),
            PsiChange {
                pat: true,
                pmt: false
            }
        );
        assert!(t.is_psi_pid(0x200) && !t.is_psi_pid(0x100));
        // Same PAT again: no change.
        assert!(!feed(&mut t, &packets(0, &pat, 1)).any());

        let p2 = pmt(2, 0, &[0x201]).to_section().expect("pmt");
        // A PMT for another program on the same PID is ignored.
        let p1 = pmt(1, 0, &[0x101]).to_section().expect("pmt");
        assert!(!feed(&mut t, &packets(0x200, &p1, 0)).any());
        assert!(feed(&mut t, &packets(0x200, &p2, 1)).pmt);
        assert!(!feed(&mut t, &packets(0x200, &p2, 2)).any());
        let p2b = pmt(2, 1, &[0x201, 0x202]).to_section().expect("pmt");
        assert!(feed(&mut t, &packets(0x200, &p2b, 3)).pmt);
        assert_eq!(t.first_pmt().map(|(_, p)| p.streams.len()), Some(2));

        let snap = t.snapshot();
        assert_eq!(snap.pmts.len(), 1);
        assert_eq!(snap.pmt(2).map(|e| e.pid), Some(0x200));
    }

    #[test]
    fn multi_section_pat_is_merged() {
        let entries: Vec<PatEntry> = (1..=300)
            .map(|n| PatEntry {
                program_number: n,
                pid: 0x100 + n,
            })
            .collect();
        let sections = Pat::new(7, 3, entries).to_sections().expect("sections");
        assert!(sections.len() > 1);
        let mut t = PsiTracker::new(ProgramFilter::All);
        let mut data = Vec::new();
        let mut cc = 0;
        for s in &sections {
            cc = SectionPacketizer::new(0)
                .expect("pid")
                .packetize(s, cc, &mut data);
        }
        assert!(feed(&mut t, &data).pat);
        assert_eq!(t.pat().map(|p| p.programs().count()), Some(300));
        assert_eq!(t.programs().count(), 300);
    }
}
