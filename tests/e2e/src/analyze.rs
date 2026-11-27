//! Structural analysis of a captured transport stream, built on `gammity-ts`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use gammity_ts::packet::{PID_NULL, PID_PAT, TS_PACKET_SIZE, TsPacket};
use gammity_ts::{Pat, Pmt, SectionAssembler};

/// What a capture contains.
#[derive(Debug, Default)]
pub struct Analysis {
    /// Number of whole 188-byte packets.
    pub packets: usize,
    /// Bytes beyond the last whole packet (a capture must be aligned).
    pub trailing_bytes: usize,
    /// Packets that do not start with the sync byte.
    pub sync_errors: usize,
    /// Packets with the transport error indicator set.
    pub tei: usize,
    /// Packet count per PID.
    pub pids: BTreeMap<u16, usize>,
    /// Continuity errors per PID (null packets, packets without payload, duplicates and
    /// packets with the discontinuity indicator are excused).
    pub cc_errors: BTreeMap<u16, usize>,
    /// Packet index and PID of every continuity error.
    pub cc_error_at: Vec<(usize, u16)>,
    /// Packet index of every packet with the discontinuity indicator.
    pub discontinuity_at: Vec<usize>,
    /// Section CRC/structure errors seen on the PAT and PMT PIDs.
    pub section_errors: u64,
    /// The last PAT seen.
    pub pat: Option<Pat>,
    /// Number of PAT sections seen.
    pub pat_count: usize,
    /// The last PMT seen per program number.
    pub pmts: BTreeMap<u16, Pmt>,
    /// Number of PMT sections seen per program number.
    pub pmt_count: BTreeMap<u16, usize>,
    /// PCR packets per PID.
    pub pcr_packets: BTreeMap<u16, usize>,
    /// PCR values that went backwards without a discontinuity indicator.
    pub pcr_backwards: usize,
    /// Largest distance in 188-byte packets between two PCRs of the same PID.
    pub max_pcr_gap_packets: usize,
}

impl Analysis {
    /// Program numbers of the PAT, in wire order.
    pub fn program_numbers(&self) -> Vec<u16> {
        self.pat
            .as_ref()
            .map(|p| p.programs().map(|e| e.program_number).collect())
            .unwrap_or_default()
    }

    /// The PMT PIDs listed in the PAT.
    pub fn pmt_pids(&self) -> BTreeSet<u16> {
        self.pat
            .as_ref()
            .map(|p| p.programs().map(|e| e.pid).collect())
            .unwrap_or_default()
    }

    /// Elementary stream PIDs of all PMTs seen.
    pub fn es_pids(&self) -> BTreeSet<u16> {
        self.pmts
            .values()
            .flat_map(|p| p.streams.iter().map(|s| s.pid))
            .collect()
    }

    /// Number of packets on a PID (0 if absent).
    pub fn count(&self, pid: u16) -> usize {
        self.pids.get(&pid).copied().unwrap_or(0)
    }

    /// PIDs that carry packets but are declared nowhere (not PAT, a PMT PID, an elementary
    /// stream, null, or one of `allowed`).
    pub fn stray_pids(&self, allowed: &[u16]) -> Vec<u16> {
        let pmt_pids = self.pmt_pids();
        let es = self.es_pids();
        self.pids
            .keys()
            .copied()
            .filter(|p| {
                *p != PID_PAT
                    && *p != PID_NULL
                    && !pmt_pids.contains(p)
                    && !es.contains(p)
                    && !allowed.contains(p)
            })
            .collect()
    }

    /// Excuses continuity errors that sit within `window` packets of a packet with the
    /// discontinuity indicator: a looping file source restarts every PID's counter at the
    /// wrap and signals it only on its first PCR packet.
    pub fn excuse_loops(&mut self, window: usize) {
        let flags = self.discontinuity_at.clone();
        self.cc_error_at
            .retain(|(i, _)| !flags.iter().any(|f| i.abs_diff(*f) <= window));
        self.cc_errors.clear();
        for (_, pid) in &self.cc_error_at {
            *self.cc_errors.entry(*pid).or_default() += 1;
        }
    }

    /// Fails the test if the capture is structurally unclean. `what` names the scenario.
    pub fn assert_clean(&self, what: &str) {
        assert_eq!(self.trailing_bytes, 0, "{what}: capture is not 188-aligned");
        assert!(self.packets > 0, "{what}: empty capture");
        assert_eq!(self.sync_errors, 0, "{what}: packets without sync byte");
        assert_eq!(self.tei, 0, "{what}: packets with the error indicator");
        assert!(
            self.cc_errors.is_empty(),
            "{what}: continuity errors per PID: {:?}",
            self.cc_errors
        );
        assert_eq!(self.section_errors, 0, "{what}: PSI section errors");
        assert_eq!(self.pcr_backwards, 0, "{what}: PCR went backwards");
        assert!(self.pat.is_some(), "{what}: no PAT in the output");
        assert!(!self.pmts.is_empty(), "{what}: no PMT in the output");
        // Every program of the PAT must have a PMT on the wire.
        for pnr in self.program_numbers() {
            assert!(
                self.pmts.contains_key(&pnr),
                "{what}: program {pnr} is in the PAT but its PMT never arrived"
            );
        }
    }
}

/// Parses `data` (188-byte packets) into an [`Analysis`].
pub fn analyze(data: &[u8]) -> Analysis {
    let mut a = Analysis {
        trailing_bytes: data.len() % TS_PACKET_SIZE,
        ..Analysis::default()
    };
    let mut last_cc: HashMap<u16, u8> = HashMap::new();
    let mut last_pcr: HashMap<u16, (u64, usize)> = HashMap::new();
    let mut pat_asm = SectionAssembler::new();
    let mut pmt_asm: HashMap<u16, SectionAssembler> = HashMap::new();

    for (index, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        a.packets += 1;
        let p = TsPacket::new(raw);
        if !p.has_sync() {
            a.sync_errors += 1;
            continue;
        }
        if p.tei() {
            a.tei += 1;
        }
        let pid = p.pid();
        *a.pids.entry(pid).or_default() += 1;
        if p.discontinuity() {
            a.discontinuity_at.push(index);
        }

        if pid != PID_NULL && p.has_payload() {
            let cc = p.cc();
            if let Some(prev) = last_cc.insert(pid, cc)
                && !p.discontinuity()
                && cc != (prev + 1) & 0x0F
                && cc != prev
            {
                *a.cc_errors.entry(pid).or_default() += 1;
                a.cc_error_at.push((index, pid));
            }
        }

        if let Some(pcr) = p.pcr() {
            *a.pcr_packets.entry(pid).or_default() += 1;
            let value = pcr.to_27mhz();
            if let Some((prev, prev_index)) = last_pcr.insert(pid, (value, index)) {
                if value < prev && !p.discontinuity() {
                    a.pcr_backwards += 1;
                }
                a.max_pcr_gap_packets = a.max_pcr_gap_packets.max(index - prev_index);
            }
        }

        if pid == PID_PAT {
            pat_asm.push(&p, |section| match Pat::parse(section) {
                Ok(pat) => {
                    a.pat_count += 1;
                    a.pat = Some(pat);
                }
                Err(_) => a.section_errors += 1,
            });
        } else if a.pmt_pids().contains(&pid) {
            let asm = pmt_asm.entry(pid).or_default();
            asm.push(&p, |section| match Pmt::parse(section) {
                Ok(pmt) => {
                    *a.pmt_count.entry(pmt.program_number).or_default() += 1;
                    a.pmts.insert(pmt.program_number, pmt);
                }
                Err(_) => a.section_errors += 1,
            });
        }
    }
    a.section_errors +=
        pat_asm.errors() + pmt_asm.values().map(SectionAssembler::errors).sum::<u64>();
    a
}

/// The payload bytes of every elementary-stream packet of `data`, keyed by PID.
///
/// A processor that only drops or renumbers PIDs must not change payloads, so the payload of
/// every packet in the output has to be found in this set (under its original PID).
pub fn es_payloads(data: &[u8], psi_pids: &BTreeSet<u16>) -> HashSet<(u16, Vec<u8>)> {
    let mut set = HashSet::new();
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == PID_NULL || p.pid() == PID_PAT || psi_pids.contains(&p.pid()) {
            continue;
        }
        if let Some(payload) = p.payload() {
            set.insert((p.pid(), payload.to_vec()));
        }
    }
    set
}

/// Counts elementary-stream packets of `data` whose payload is not in `source`, after mapping
/// their PID back through `to_source` (output PID -> source PID; identity when absent).
pub fn foreign_payloads(
    data: &[u8],
    source: &HashSet<(u16, Vec<u8>)>,
    psi_pids: &BTreeSet<u16>,
    to_source: &HashMap<u16, u16>,
) -> usize {
    let mut foreign = 0;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        let pid = p.pid();
        if pid == PID_NULL || pid == PID_PAT || psi_pids.contains(&pid) {
            continue;
        }
        let Some(payload) = p.payload() else {
            continue;
        };
        let origin = to_source.get(&pid).copied().unwrap_or(pid);
        if !source.contains(&(origin, payload.to_vec())) {
            foreign += 1;
        }
    }
    foreign
}
