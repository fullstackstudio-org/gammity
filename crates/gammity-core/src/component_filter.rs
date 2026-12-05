//! Component filters (task 15L.13): removes components of a processed stream by type, for one
//! reader of the stream bus (an output, a link peer's pull, a pulled input).
//!
//! A [`ComponentFilter`] is a list of rules; a component passes when every rule lets it
//! through (a `keep` rule passes what it names, a `drop` rule what it does not name), so the
//! filters of several levels combine by intersection: the drop of any level wins. Elementary
//! streams are named by role ([`PidRef`]: `video`, `audio:nld`, `scte35`, ...) and resolved
//! against the current PMT every time a PMT changes, so a component that moves to another PID
//! stays filtered. Tables are named by kind ([`Table`]).
//!
//! A [`FilterState`] applies a filter to a stream of chunks and keeps the PSI consistent:
//!
//! - the PMT loses the removed elementary streams; with `ca` removed also every CA
//!   descriptor; when the last SCTE-35 stream goes, the program's `CUEI` registration goes
//!   with it. A PCR carried by a removed stream keeps flowing as adaptation-only packets.
//! - the SDT keeps its services but clears `EIT_present_following_flag` /
//!   `EIT_schedule_flag` when the EIT of that kind is removed; a removed SDT leaves the BAT.
//! - a removed NIT also leaves the PAT (its network entry).
//! - EIT p/f and schedule, TDT and TOT are filtered section by section.
//!
//! A rewritten section gets the version of its input plus a fixed step derived from the
//! filter (2..=30), so a receiver sees a new version when a filter starts or changes, and the
//! same version for every repetition. A section the filter leaves unchanged keeps its bytes.
//! A filter only removes, it never adds. Rewritten PIDs are packetized again, one section per
//! packet run, with their own continuity counters.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_ts::descriptor::tag;
use gammity_ts::packet::{PID_CAT, PID_NULL, PID_PAT, TS_PACKET_SIZE};
use gammity_ts::psi::pat::PatEntry;
use gammity_ts::psi::sdt::Sdt;
use gammity_ts::psi::{
    PID_EIT, PID_NIT, PID_SDT, PID_TDT, TABLE_ID_EIT_PF_ACTUAL, TABLE_ID_EIT_PF_OTHER,
    TABLE_ID_SDT_ACTUAL, TABLE_ID_SDT_OTHER, TABLE_ID_TDT, TABLE_ID_TOT,
};
use gammity_ts::section::{SectionAssembler, SectionPacketizer};
use gammity_ts::{Cat, Codec, Pmt, TsPacket};

use crate::chunk::TsChunk;
use crate::output::{CaptureFeed, Output, OutputCtx, OutputError, OutputFactory};
use crate::stream::stages::InputProgram;
use crate::stream::stages::layout::{PidRef, matched_pids};

/// A table kind a filter can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Table {
    /// EIT present/following (0x4E, 0x4F).
    EitPf,
    /// EIT schedule (0x50..=0x6F).
    EitSchedule,
    /// SDT actual and other (0x42, 0x46).
    Sdt,
    /// NIT (and the network entry of the PAT).
    Nit,
    /// TDT (0x70).
    Tdt,
    /// TOT (0x73).
    Tot,
    /// The CAT, ECM and EMM PIDs and CA descriptors.
    Ca,
}

impl Table {
    /// Every table kind.
    pub const ALL: [Self; 7] = [
        Self::EitPf,
        Self::EitSchedule,
        Self::Sdt,
        Self::Nit,
        Self::Tdt,
        Self::Tot,
        Self::Ca,
    ];
}

/// One rule of a filter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilterRule {
    /// `true`: only what the rule names passes; `false`: what it names is removed.
    pub keep: bool,
    /// Elementary streams by role.
    pub streams: Vec<PidRef>,
    /// Table kinds.
    pub tables: Vec<Table>,
}

impl FilterRule {
    fn names_table(&self, t: Table) -> bool {
        self.tables.contains(&t)
    }

    fn passes_table(&self, t: Table) -> bool {
        self.names_table(t) == self.keep
    }
}

/// Which components pass (see the module docs). Build it with [`ComponentFilter::new`]; an
/// empty filter changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComponentFilter {
    rules: Vec<FilterRule>,
    fingerprint: u64,
    /// A second filter that reads what this one delivers (see [`ComponentFilter::then`]).
    next: Option<Arc<ComponentFilter>>,
}

impl ComponentFilter {
    /// A filter of `rules`; `fingerprint` identifies it (a hash of its config) and sets the
    /// version step of the sections it rewrites.
    #[must_use]
    pub fn new(rules: Vec<FilterRule>, fingerprint: u64) -> Self {
        Self {
            rules,
            fingerprint,
            next: None,
        }
    }

    /// The filter that lets a component through only when both `self` and `other` do.
    #[must_use]
    pub fn and(mut self, other: &Self) -> Self {
        self.rules.extend(other.rules.iter().cloned());
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.fingerprint, other.fingerprint).hash(&mut h);
        self.fingerprint = h.finish();
        self
    }

    /// The filter that reads what `self` delivers through `next`: selectors of `next` (a stream
    /// by its index, `audio#1`) count over the programme `self` leaves, not over the input's.
    /// [`ComponentFilter::and`] is different: both then see the input.
    #[must_use]
    pub fn then(mut self, next: Arc<Self>) -> Self {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.fingerprint, next.fingerprint).hash(&mut h);
        self.fingerprint = h.finish();
        self.next = Some(next);
        self
    }

    /// True when the filter changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.next.as_ref().is_none_or(|n| n.is_empty())
    }

    /// The fingerprint.
    #[must_use]
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Whether the table kind `t` passes.
    #[must_use]
    pub fn passes_table(&self, t: Table) -> bool {
        self.rules.iter().all(|r| r.passes_table(t))
    }

    /// Whether the filter can remove elementary streams (a `keep` rule always can).
    #[must_use]
    pub fn selects_streams(&self) -> bool {
        self.rules.iter().any(|r| r.keep || !r.streams.is_empty())
    }

    /// The table kinds the filter removes.
    #[must_use]
    pub fn removed_tables(&self) -> Vec<Table> {
        Table::ALL
            .into_iter()
            .filter(|t| !self.passes_table(*t))
            .collect()
    }

    fn has_keep(&self) -> bool {
        self.rules.iter().any(|r| r.keep)
    }

    fn version_step(&self) -> u8 {
        // 2..=30: never 0 (a rewrite must look new) and never 1 or 31, so a rewritten section
        // cannot take the version of the neighbouring input version.
        2 + u8::try_from(self.fingerprint % 29).unwrap_or(0)
    }
}

/// What happens to the packets of one PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Passed unchanged.
    Pass,
    /// Removed.
    Drop,
    /// Not known yet: removed until the PMTs are known.
    Unknown,
    /// The PAT: observed; rewritten when the NIT is removed.
    Pat,
    /// A PMT: rewritten.
    Pmt,
    /// PID 0x11: SDT rewritten or removed, other tables kept.
    Sdt,
    /// PID 0x12: EIT filtered by kind.
    Eit,
    /// PID 0x14: TDT and TOT filtered.
    Time,
    /// The CAT: observed for its EMM PIDs; removed when CA is removed.
    Cat,
    /// A removed stream that carries the PCR: adaptation-only packets with the PCR stay.
    PcrOnly,
}

/// The state of one program.
#[derive(Debug)]
struct Program {
    /// The input section, to recognise repetitions.
    input: Vec<u8>,
    /// The section that goes out.
    output: Vec<u8>,
    /// Elementary streams that pass.
    pass: Vec<u16>,
    /// Elementary streams that are removed.
    drop: Vec<u16>,
    /// ECM PIDs (removed when CA is removed, passed when it is kept).
    ecm: Vec<u16>,
    /// The PCR PID: passed when it is not a removed stream, else PCR-only.
    pcr: u16,
    /// The filter changed this program's PMT once: every later version is rewritten too,
    /// so an unchanged input version can never collide with a rewritten one.
    rewritten: bool,
}

/// How long a filter that needs the PMT waits for it before unknown PIDs follow the default.
const READY_TIMEOUT: Duration = Duration::from_secs(2);

/// Most packets in one chunk handed out (the size of the stream bus).
const CHUNK_PACKETS: usize = 7;

/// Applies a [`ComponentFilter`] to one reader's chunks. See the module docs.
pub struct FilterState {
    filter: Arc<ComponentFilter>,
    step: u8,
    class: Box<[Class]>,
    cc: Box<[u8]>,
    asm: HashMap<u16, SectionAssembler>,
    /// `true` when the filter needs the PMT (it removes streams or CA data).
    needs_pmt: bool,
    observe_pat: bool,
    rewrite_pat: bool,
    drop_sdt: bool,
    clear_pf: bool,
    clear_schedule: bool,
    drop_pf: bool,
    drop_schedule: bool,
    drop_tdt: bool,
    drop_tot: bool,
    drop_nit: bool,
    drop_ca: bool,
    tsid: u16,
    pat_version: Option<u8>,
    pat_sections: BTreeMap<u8, Vec<PatEntry>>,
    programs: Vec<PatEntry>,
    nit_pid: u16,
    /// Per (PMT PID, program number): an MPTS may carry several programs on one PMT PID.
    pmts: HashMap<(u16, u16), Program>,
    emm: Vec<u16>,
    cat_section: Vec<u8>,
    started: Option<Instant>,
    ready: bool,
    out: Vec<u8>,
    /// The state of [`ComponentFilter::then`]: it reads what this one delivers.
    next: Option<Box<FilterState>>,
}

impl std::fmt::Debug for FilterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilterState")
            .field("filter", &self.filter)
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}

impl FilterState {
    /// A fresh state for `filter`.
    #[must_use]
    pub fn new(filter: Arc<ComponentFilter>) -> Self {
        let f = &*filter;
        let drop_pf = !f.passes_table(Table::EitPf);
        let drop_schedule = !f.passes_table(Table::EitSchedule);
        let drop_nit = !f.passes_table(Table::Nit);
        let drop_ca = !f.passes_table(Table::Ca);
        let needs_pmt = f.selects_streams() || drop_ca;
        let mut state = Self {
            step: f.version_step(),
            class: vec![Class::Pass; 8192].into_boxed_slice(),
            cc: vec![0; 8192].into_boxed_slice(),
            asm: HashMap::new(),
            needs_pmt,
            observe_pat: needs_pmt || drop_nit,
            rewrite_pat: drop_nit,
            drop_sdt: !f.passes_table(Table::Sdt),
            clear_pf: drop_pf,
            clear_schedule: drop_schedule,
            drop_pf,
            drop_schedule,
            drop_tdt: !f.passes_table(Table::Tdt),
            drop_tot: !f.passes_table(Table::Tot),
            drop_nit,
            drop_ca,
            tsid: 0,
            pat_version: None,
            pat_sections: BTreeMap::new(),
            programs: Vec::new(),
            nit_pid: PID_NIT,
            pmts: HashMap::new(),
            emm: Vec::new(),
            cat_section: Vec::new(),
            started: None,
            ready: !needs_pmt,
            out: Vec::new(),
            next: filter
                .next
                .as_ref()
                .filter(|n| !n.is_empty())
                .map(|n| Box::new(Self::new(Arc::clone(n)))),
            filter,
        };
        state.rebuild();
        state
    }

    /// The filter.
    #[must_use]
    pub fn filter(&self) -> &Arc<ComponentFilter> {
        &self.filter
    }

    /// The reader missed chunks: partial sections are dropped.
    pub fn discontinuity(&mut self) {
        for asm in self.asm.values_mut() {
            asm.reset();
        }
        if let Some(next) = self.next.as_mut() {
            next.discontinuity();
        }
    }

    /// Filters `chunk` and hands the result to `emit`, in chunks of at most 7 packets.
    /// Nothing is emitted when every packet was removed; a chunk the filter does not touch is
    /// handed on as it is.
    pub fn apply(&mut self, chunk: TsChunk, mut emit: impl FnMut(TsChunk)) {
        if self.next.is_none() {
            return self.apply_stage(chunk, emit);
        }
        self.apply_chained(chunk, &mut emit);
    }

    /// [`FilterState::apply`] with a second stage: what this stage delivers goes through it.
    fn apply_chained(&mut self, chunk: TsChunk, emit: &mut dyn FnMut(TsChunk)) {
        let Some(mut next) = self.next.take() else {
            return self.apply_stage(chunk, emit);
        };
        let mut middle = Vec::new();
        self.apply_stage(chunk, |c| middle.push(c));
        for c in middle {
            next.apply(c, &mut *emit);
        }
        self.next = Some(next);
    }

    fn apply_stage(&mut self, chunk: TsChunk, mut emit: impl FnMut(TsChunk)) {
        let recv = chunk.recv();
        let started = *self.started.get_or_insert(recv);
        if !self.ready && recv.saturating_duration_since(started) >= READY_TIMEOUT {
            self.ready = true;
            self.rebuild();
        }
        let untouched = chunk.packets().all(|p| {
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            self.class_of(pid) == Class::Pass
        });
        if untouched {
            emit(chunk);
            return;
        }
        let mut out = std::mem::take(&mut self.out);
        out.clear();
        for p in chunk.packets() {
            self.packet(p, &mut out);
        }
        for piece in out.chunks(CHUNK_PACKETS * TS_PACKET_SIZE) {
            emit(TsChunk::new_unchecked(Bytes::copy_from_slice(piece), recv));
        }
        self.out = out;
    }

    fn class_of(&self, pid: u16) -> Class {
        self.class
            .get(usize::from(pid))
            .copied()
            .unwrap_or(Class::Drop)
    }

    fn set(&mut self, pid: u16, class: Class) {
        if let Some(c) = self.class.get_mut(usize::from(pid)) {
            *c = class;
        }
    }

    fn packet(&mut self, p: &[u8; TS_PACKET_SIZE], out: &mut Vec<u8>) {
        let packet = TsPacket::new(p);
        let pid = packet.pid();
        match self.class_of(pid) {
            Class::Pass => out.extend_from_slice(p),
            Class::Drop | Class::Unknown => {}
            Class::PcrOnly => self.pcr_only(&packet, out),
            Class::Pat => {
                if !self.rewrite_pat {
                    out.extend_from_slice(p);
                }
                for section in self.sections(pid, &packet) {
                    if let Some(bytes) = self.handle_pat(&section)
                        && self.rewrite_pat
                    {
                        self.emit_section(pid, &bytes, out);
                    }
                }
            }
            Class::Pmt => {
                for section in self.sections(pid, &packet) {
                    if let Some(bytes) = self.handle_pmt(pid, &section) {
                        self.emit_section(pid, &bytes, out);
                    }
                }
            }
            Class::Cat => {
                if !self.drop_ca {
                    out.extend_from_slice(p);
                }
                for section in self.sections(pid, &packet) {
                    self.handle_cat(&section);
                }
            }
            Class::Sdt | Class::Eit | Class::Time => {
                for section in self.sections(pid, &packet) {
                    if let Some(bytes) = self.handle_si(&section) {
                        self.emit_section(pid, &bytes, out);
                    }
                }
            }
        }
    }

    /// The sections the packet completes.
    fn sections(&mut self, pid: u16, packet: &TsPacket<'_>) -> Vec<Vec<u8>> {
        let mut done = Vec::new();
        self.asm
            .entry(pid)
            .or_default()
            .push(packet, |s| done.push(s.to_vec()));
        done
    }

    fn emit_section(&mut self, pid: u16, section: &[u8], out: &mut Vec<u8>) {
        let Ok(packetizer) = SectionPacketizer::new(pid) else {
            return;
        };
        let Some(cc) = self.cc.get_mut(usize::from(pid)) else {
            return;
        };
        *cc = packetizer.packetize(section, *cc, out);
    }

    /// An adaptation-only packet with the PCR of `packet`, if it has one.
    fn pcr_only(&self, packet: &TsPacket<'_>, out: &mut Vec<u8>) {
        let Some(af) = packet.adaptation_field() else {
            return;
        };
        let Some(pcr) = af.as_bytes().get(1..7).filter(|_| af.has_pcr()) else {
            return;
        };
        let raw = packet.as_bytes();
        let start = out.len();
        // Adaptation only (no payload): the continuity counter does not advance, keep it at 0.
        out.extend_from_slice(&[
            raw[0],
            raw[1] & 0x1F,
            raw[2],
            0x20,
            183,
            af.as_bytes().first().copied().unwrap_or(0) & 0x90,
        ]);
        out.extend_from_slice(pcr);
        out.resize(start + TS_PACKET_SIZE, 0xFF);
    }

    fn handle_pat(&mut self, section: &[u8]) -> Option<Vec<u8>> {
        let pat = gammity_ts::psi::pat::Pat::parse(section).ok()?;
        if !pat.current_next {
            return Some(section.to_vec());
        }
        if self.pat_version != Some(pat.version) || self.tsid != pat.transport_stream_id {
            self.pat_sections.clear();
            self.pat_version = Some(pat.version);
            self.tsid = pat.transport_stream_id;
        }
        self.pat_sections
            .insert(pat.section_number, pat.entries.clone());
        let mut programs: Vec<PatEntry> = Vec::new();
        let mut nit_pid = PID_NIT;
        for e in self.pat_sections.values().flatten() {
            if e.program_number == 0 {
                nit_pid = e.pid;
            } else if !programs.contains(e) {
                programs.push(*e);
            }
        }
        if programs != self.programs || nit_pid != self.nit_pid {
            self.pmts.retain(|(pid, program), _| {
                programs
                    .iter()
                    .any(|e| e.pid == *pid && e.program_number == *program)
            });
            self.programs = programs;
            self.nit_pid = nit_pid;
            self.check_ready();
            self.rebuild();
        } else if !self.ready {
            self.check_ready();
            if self.ready {
                self.rebuild();
            }
        }
        if !self.rewrite_pat {
            return None;
        }
        let mut out = pat.clone();
        out.entries.retain(|e| e.program_number != 0);
        if out.entries.len() == pat.entries.len() {
            return Some(section.to_vec());
        }
        out.version = pat.version.wrapping_add(self.step) & 0x1F;
        out.to_section().ok()
    }

    fn check_ready(&mut self) {
        if !self.ready
            && !self.programs.is_empty()
            && self
                .programs
                .iter()
                .all(|e| self.pmts.contains_key(&(e.pid, e.program_number)))
        {
            self.ready = true;
        }
    }

    fn handle_cat(&mut self, section: &[u8]) {
        if section == self.cat_section.as_slice() {
            return;
        }
        let Ok(cat) = Cat::parse(section) else {
            return;
        };
        self.cat_section = section.to_vec();
        self.emm = cat
            .descriptors
            .iter()
            .filter_map(ca_pid)
            .filter(|&pid| pid < PID_NULL)
            .collect();
        self.rebuild();
    }

    fn handle_pmt(&mut self, pid: u16, section: &[u8]) -> Option<Vec<u8>> {
        // The program number is the table id extension (bytes 3 and 4 of the section).
        let program = u16::from_be_bytes([*section.get(3)?, *section.get(4)?]);
        let key = (pid, program);
        if let Some(p) = self.pmts.get(&key)
            && p.input == section
        {
            return Some(p.output.clone());
        }
        let pmt = Pmt::parse(section).ok()?;
        if !pmt.current_next || pmt.section_number != 0 {
            return Some(section.to_vec());
        }
        let was_rewritten = self.pmts.get(&key).is_some_and(|p| p.rewritten);
        let input = InputProgram {
            transport_stream_id: self.tsid,
            pmt_pid: pid,
            pmt,
        };
        let matched: Vec<(bool, _)> = self
            .filter
            .rules
            .iter()
            .map(|r| (r.keep, matched_pids(&r.streams, Some(&input))))
            .collect();
        let passes = |es: u16| matched.iter().all(|(keep, set)| set.contains(es) == *keep);
        let pmt = input.pmt;
        let mut out = pmt.clone();
        out.streams.retain(|s| passes(s.pid));
        // The ECM PIDs, whether CA is removed (they go) or kept (they pass: no program lists
        // them as a stream, so a `keep` would otherwise lose them).
        let ecm: Vec<u16> = pmt
            .program_descriptors
            .iter()
            .chain(pmt.streams.iter().flat_map(|s| s.descriptors.iter()))
            .filter(|d| d.tag == tag::CA)
            .filter_map(ca_pid)
            .filter(|&p| p < PID_NULL)
            .collect();
        if self.drop_ca {
            out.program_descriptors.retain(|d| d.tag != tag::CA);
            for s in &mut out.streams {
                s.descriptors.retain(|d| d.tag != tag::CA);
            }
        }
        let scte = Codec::Other(gammity_ts::scte35::STREAM_TYPE);
        let had_scte = pmt.streams.iter().any(|s| s.codec() == scte);
        let has_scte = out.streams.iter().any(|s| s.codec() == scte);
        if had_scte && !has_scte {
            out.program_descriptors.retain(|d| !is_cuei(d));
        }
        let rewritten = was_rewritten || out != pmt;
        let bytes = if rewritten {
            out.version = pmt.version.wrapping_add(self.step) & 0x1F;
            out.to_section().ok()?
        } else {
            section.to_vec()
        };
        let pass: Vec<u16> = out.streams.iter().map(|s| s.pid).collect();
        let drop: Vec<u16> = pmt
            .streams
            .iter()
            .map(|s| s.pid)
            .filter(|p| !pass.contains(p))
            .collect();
        let program = Program {
            input: section.to_vec(),
            output: bytes.clone(),
            pass,
            drop,
            ecm,
            pcr: pmt.pcr_pid,
            rewritten,
        };
        // Repetitions of the same section cost nothing; only a change rebuilds the classes.
        self.pmts.insert(key, program);
        self.check_ready();
        self.rebuild();
        Some(bytes)
    }

    /// A section of PID 0x11, 0x12 or 0x14: the bytes that go out, or `None`.
    fn handle_si(&self, section: &[u8]) -> Option<Vec<u8>> {
        let table_id = *section.first()?;
        match table_id {
            TABLE_ID_SDT_ACTUAL | TABLE_ID_SDT_OTHER => {
                if self.drop_sdt {
                    return None;
                }
                if !self.clear_pf && !self.clear_schedule {
                    return Some(section.to_vec());
                }
                let sdt = Sdt::parse(section).ok()?;
                let mut out = sdt.clone();
                for s in &mut out.services {
                    if self.clear_pf {
                        s.eit_present_following = false;
                    }
                    if self.clear_schedule {
                        s.eit_schedule = false;
                    }
                }
                if out == sdt {
                    return Some(section.to_vec());
                }
                out.version = sdt.version.wrapping_add(self.step) & 0x1F;
                out.to_section().ok()
            }
            TABLE_ID_EIT_PF_ACTUAL | TABLE_ID_EIT_PF_OTHER => {
                (!self.drop_pf).then(|| section.to_vec())
            }
            0x50..=0x6F => (!self.drop_schedule).then(|| section.to_vec()),
            TABLE_ID_TDT => (!self.drop_tdt).then(|| section.to_vec()),
            TABLE_ID_TOT => (!self.drop_tot).then(|| section.to_vec()),
            _ => Some(section.to_vec()),
        }
    }

    /// Recomputes the class of every PID from the filter and what is known of the stream.
    fn rebuild(&mut self) {
        let default = if !self.ready {
            Class::Unknown
        } else if self.filter.has_keep() {
            Class::Drop
        } else {
            Class::Pass
        };
        let keep = self.filter.has_keep();
        self.class.fill(default);
        self.set(PID_NULL, Class::Pass);
        self.set(
            PID_PAT,
            if self.observe_pat {
                Class::Pat
            } else {
                Class::Pass
            },
        );
        // The CAT is read for its EMM PIDs whenever the PMT is (a `keep` needs them too).
        self.set(
            PID_CAT,
            if self.drop_ca || self.needs_pmt {
                Class::Cat
            } else {
                Class::Pass
            },
        );
        let nit = if self.drop_nit {
            Class::Drop
        } else {
            Class::Pass
        };
        self.set(PID_NIT, nit);
        self.set(self.nit_pid, nit);
        let sdt = if self.drop_sdt || self.clear_pf || self.clear_schedule {
            Class::Sdt
        } else {
            Class::Pass
        };
        self.set(PID_SDT, sdt);
        let eit = match (self.drop_pf, self.drop_schedule) {
            (true, true) => Class::Drop,
            (false, false) => Class::Pass,
            _ => Class::Eit,
        };
        self.set(PID_EIT, eit);
        let time = match (self.drop_tdt, self.drop_tot) {
            (true, true) => Class::Drop,
            (false, false) => Class::Pass,
            _ => Class::Time,
        };
        self.set(PID_TDT, time);
        let ca = if self.drop_ca {
            Class::Drop
        } else {
            Class::Pass
        };
        for pid in self.emm.clone() {
            self.set(pid, ca);
        }
        // Removed streams first, then what passes: a PID that one program passes stays.
        let pmt_class = if self.needs_pmt {
            Class::Pmt
        } else {
            Class::Pass
        };
        let mut passing = Vec::new();
        for program in self.pmts.values() {
            for &pid in &program.drop {
                let class = if pid == program.pcr {
                    Class::PcrOnly
                } else {
                    Class::Drop
                };
                if let Some(c) = self.class.get_mut(usize::from(pid)) {
                    *c = class;
                }
            }
            for &pid in &program.ecm {
                if let Some(c) = self.class.get_mut(usize::from(pid)) {
                    *c = ca;
                }
            }
            passing.extend_from_slice(&program.pass);
            if program.pcr != PID_NULL && !program.drop.contains(&program.pcr) {
                passing.push(program.pcr);
            }
        }
        for pid in passing {
            self.set(pid, Class::Pass);
        }
        for e in self.programs.clone() {
            self.set(e.pid, pmt_class);
        }
        if keep && !self.drop_ca {
            // A kept CA keeps its ECMs and EMMs, which no program lists as a stream (and which
            // a removed stream sharing their PID must not take along).
            for pid in self
                .pmts
                .values()
                .flat_map(|p| p.ecm.clone())
                .chain(self.emm.clone())
                .collect::<Vec<_>>()
            {
                self.set(pid, Class::Pass);
            }
            self.set(PID_CAT, Class::Cat);
        }
    }
}

/// The PID of a CA descriptor (ECM PID in a PMT, EMM PID in the CAT).
fn ca_pid(d: &gammity_ts::Descriptor) -> Option<u16> {
    if d.tag != tag::CA {
        return None;
    }
    let hi = *d.data.get(2)?;
    let lo = *d.data.get(3)?;
    Some((u16::from(hi & 0x1F) << 8) | u16::from(lo))
}

/// Whether `d` is a registration descriptor with the format identifier `CUEI`.
fn is_cuei(d: &gammity_ts::Descriptor) -> bool {
    d.tag == tag::REGISTRATION
        && d.data.get(..4) == Some(&gammity_ts::scte35::CUEI.to_be_bytes()[..])
}

/// Wraps an output factory so the output reads its stream through `filter`. `None` returns
/// the factory unchanged.
#[must_use]
pub fn filtered_output(
    factory: Arc<dyn OutputFactory>,
    filter: Option<Arc<ComponentFilter>>,
) -> Arc<dyn OutputFactory> {
    match filter {
        Some(filter) if !filter.is_empty() => Arc::new(FilteredFactory {
            inner: factory,
            filter,
        }),
        _ => factory,
    }
}

#[derive(Debug)]
struct FilteredFactory {
    inner: Arc<dyn OutputFactory>,
    filter: Arc<ComponentFilter>,
}

impl OutputFactory for FilteredFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(FilteredOutput {
            inner: self.inner.create()?,
            filter: Arc::clone(&self.filter),
        }))
    }

    fn capture_feed(&self) -> CaptureFeed {
        match self.inner.capture_feed() {
            CaptureFeed::Output => CaptureFeed::Output,
            // This filter comes first, then the inner output's own.
            CaptureFeed::Bus(inner) => CaptureFeed::Bus(Some(match inner {
                Some(inner) => Arc::new(ComponentFilter::clone(&self.filter).then(inner)),
                None => Arc::clone(&self.filter),
            })),
        }
    }
}

struct FilteredOutput {
    inner: Box<dyn Output>,
    filter: Arc<ComponentFilter>,
}

#[async_trait]
impl Output for FilteredOutput {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        ctx.bus = ctx.bus.with_filter(FilterState::new(self.filter));
        self.inner.run(ctx).await
    }
}

#[cfg(test)]
#[path = "component_filter_tests.rs"]
mod tests;
