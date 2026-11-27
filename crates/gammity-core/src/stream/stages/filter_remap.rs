//! `filter_remap`: drop, remap and PCR-only rewriting of packets, in place.
//!
//! The work is driven by a [`PidTable`] (8192 entries of `u16`, 16 KiB) built once per PSI
//! change: [`PidTable::passthrough`] for `psi.mode = "passthrough"` and [`build_output`] for
//! regenerate mode, which also produces the regenerated PAT/PMT so that table and PSI always
//! agree.
//!
//! # PCR on a dropped PID
//!
//! When the PCR PID of the program is dropped (by `drop_pids`, or by `keep_pids` not listing
//! it) the program would lose its clock. Instead of dropping those packets the table marks the
//! PID [`PidAction::PcrOnly`]: packets that carry a PCR are rewritten to adaptation-field-only
//! packets that keep just the PCR (and the discontinuity flag), all other packets of the PID
//! are dropped. The output PMT keeps pointing its `PCR_PID` at that (possibly remapped) PID.
//! This is what broadcast muxers do with a separate PCR PID, and decoders handle it.

use std::fmt;

use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE};
use gammity_ts::{Pat, PatEntry, Pmt, PmtStream};

use crate::batch::TsBatch;
use crate::stream::stages::{InputProgram, OutputPsi, ProcessingSpec, plan};
use crate::stream::{PacketStage, StageCtx};

/// What happens to the packets of one input PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidAction {
    /// Removed.
    Drop,
    /// Forwarded on this output PID.
    Forward(u16),
    /// Only PCR-carrying packets are forwarded, reduced to their adaptation field, on this
    /// output PID.
    PcrOnly(u16),
}

const DROP: u16 = 0xFFFF;
const PCR_ONLY: u16 = 0x8000;

/// Per input PID action, 16 KiB. See [`PidAction`].
#[derive(Clone, PartialEq, Eq)]
pub struct PidTable(Box<[u16; 0x2000]>);

impl fmt::Debug for PidTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut m = f.debug_map();
        for pid in 0u16..0x2000 {
            match self.get(pid) {
                PidAction::Forward(o) if o == pid => {}
                PidAction::Drop => {}
                action => {
                    m.entry(&pid, &action);
                }
            }
        }
        m.finish()
    }
}

impl PidTable {
    /// A table that drops everything.
    pub fn drop_all() -> Self {
        Self(Box::new([DROP; 0x2000]))
    }

    /// A table that forwards every PID unchanged.
    pub fn identity() -> Self {
        let mut t = [0u16; 0x2000];
        for (pid, slot) in (0u16..).zip(t.iter_mut()) {
            *slot = pid;
        }
        Self(Box::new(t))
    }

    /// Passthrough mode: everything forwarded unchanged except `drop_pids`.
    pub fn passthrough(spec: &ProcessingSpec) -> Self {
        let mut t = Self::identity();
        for &pid in &spec.drop_pids {
            t.set(pid, PidAction::Drop);
        }
        t
    }

    /// The action for `pid`.
    #[inline]
    pub fn get(&self, pid: u16) -> PidAction {
        match self
            .0
            .get(usize::from(pid & 0x1FFF))
            .copied()
            .unwrap_or(DROP)
        {
            DROP => PidAction::Drop,
            v if v & PCR_ONLY != 0 => PidAction::PcrOnly(v & 0x1FFF),
            v => PidAction::Forward(v),
        }
    }

    /// Whether any packet of `pid` can pass (cheap check for the selector).
    #[inline]
    pub fn passes(&self, pid: u16) -> bool {
        self.0
            .get(usize::from(pid & 0x1FFF))
            .is_some_and(|&v| v != DROP)
    }

    /// Sets the action for `pid`.
    pub fn set(&mut self, pid: u16, action: PidAction) {
        let v = match action {
            PidAction::Drop => DROP,
            PidAction::Forward(o) => o & 0x1FFF,
            PidAction::PcrOnly(o) => PCR_ONLY | (o & 0x1FFF),
        };
        if let Some(slot) = self.0.get_mut(usize::from(pid & 0x1FFF)) {
            *slot = v;
        }
    }
}

/// Output PIDs must not be PSI/reserved PIDs or the null PID.
fn usable_out_pid(pid: u16) -> bool {
    (0x0010..PID_NULL).contains(&pid)
}

/// Builds the PID table and the regenerated PAT/PMT for `input` (regenerate mode).
///
/// Streams that do not pass `keep_pids`/`drop_pids` are removed from the PMT, remapped PIDs
/// are applied to the PMT, the PCR PID and the PMT PID. An output PID that collides with one
/// already in use (or is reserved) drops the later stream, with a warning. Returns the table,
/// the output PSI and the output PCR PID.
pub fn build_output(
    spec: &ProcessingSpec,
    input: &InputProgram,
) -> (PidTable, OutputPsi, Option<u16>) {
    let pmt = &input.pmt;
    let mut table = PidTable::drop_all();
    let mut used = crate::analyzer::psi::PidSet::default();

    let mut pmt_pid = spec.mapped(input.pmt_pid);
    if !usable_out_pid(pmt_pid) {
        pmt_pid = input.pmt_pid;
    }
    // The PMT PID is only known at runtime, so a remap target can land on it. The elementary
    // streams (and the PCR) keep the PID they were asked for; the PMT moves to a free one.
    let mut wanted = crate::analyzer::psi::PidSet::default();
    for s in pmt.streams.iter().filter(|s| spec.passes(s.pid)) {
        wanted.insert(spec.mapped(s.pid));
    }
    if pmt.pcr_pid != PID_NULL {
        wanted.insert(spec.mapped(pmt.pcr_pid));
    }
    if wanted.contains(pmt_pid) {
        let moved = (0x1000..PID_NULL).find(|p| !wanted.contains(*p) && *p != pmt_pid);
        if let Some(free) = moved {
            tracing::warn!(
                program = pmt.program_number,
                from = pmt_pid,
                to = free,
                "a PID remap target equals the output PMT PID; the PMT moved to a free PID"
            );
            pmt_pid = free;
        }
    }
    used.insert(pmt_pid);

    let mut streams = Vec::with_capacity(pmt.streams.len());
    for s in &pmt.streams {
        if !spec.passes(s.pid) {
            continue;
        }
        let out = spec.mapped(s.pid);
        if !usable_out_pid(out) || used.contains(out) {
            tracing::warn!(
                input_pid = s.pid,
                output_pid = out,
                "output PID collides or is reserved; stream dropped"
            );
            continue;
        }
        used.insert(out);
        table.set(s.pid, PidAction::Forward(out));
        streams.push(PmtStream {
            pid: out,
            ..s.clone()
        });
    }

    let pcr_pid = if pmt.pcr_pid == PID_NULL {
        None
    } else {
        match table.get(pmt.pcr_pid) {
            PidAction::Forward(out) => Some(out),
            _ => {
                let is_es = pmt.streams.iter().any(|s| s.pid == pmt.pcr_pid);
                let out = spec.mapped(pmt.pcr_pid);
                if !usable_out_pid(out) || used.contains(out) {
                    tracing::warn!(
                        input_pid = pmt.pcr_pid,
                        output_pid = out,
                        "PCR PID collides or is reserved; program sent without PCR"
                    );
                    None
                } else {
                    used.insert(out);
                    // A dedicated PCR PID that passes is forwarded whole; a dropped one (or
                    // a dropped stream that carries the PCR) keeps only its PCR packets.
                    let action = if !is_es && spec.passes(pmt.pcr_pid) {
                        PidAction::Forward(out)
                    } else {
                        PidAction::PcrOnly(out)
                    };
                    table.set(pmt.pcr_pid, action);
                    Some(out)
                }
            }
        }
    };

    let out_pmt = Pmt {
        program_number: pmt.program_number,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: pcr_pid.unwrap_or(PID_NULL),
        program_descriptors: pmt.program_descriptors.clone(),
        streams,
    };
    let pat = Pat::new(
        input.transport_stream_id,
        0,
        vec![PatEntry {
            program_number: pmt.program_number,
            pid: pmt_pid,
        }],
    );
    (
        table,
        OutputPsi {
            pat,
            pmt_pid,
            pmt: out_pmt,
        },
        pcr_pid,
    )
}

/// Reduces a packet to an adaptation-field-only packet that keeps its PCR and discontinuity
/// flag. Returns false (packet unchanged) when it carries no PCR.
pub fn make_pcr_only(p: &mut [u8]) -> bool {
    let Some(p) = p.get_mut(..TS_PACKET_SIZE) else {
        return false;
    };
    let has_af = p[3] & 0x20 != 0;
    // AF length >= 7 (flags + 6 PCR bytes) and the PCR_flag set.
    if !has_af || p[4] < 7 || p[4] > 183 || p[5] & 0x10 == 0 {
        return false;
    }
    let mut pcr = [0u8; 6];
    pcr.copy_from_slice(&p[6..12]);
    let disc = p[5] & 0x80;
    p[1] &= !0x40; // no payload, so no payload_unit_start
    p[3] = 0x20 | (p[3] & 0x0F); // not scrambled, adaptation only, keep the CC
    p[4] = 183;
    p[5] = disc | 0x10;
    p[6..12].copy_from_slice(&pcr);
    p[12..].fill(0xFF);
    true
}

/// The `filter_remap` stage. Without a plan in the context it leaves the batch untouched.
#[derive(Debug, Default)]
pub struct FilterRemap;

impl FilterRemap {
    /// Creates the stage.
    pub fn new() -> Self {
        Self
    }
}

impl PacketStage for FilterRemap {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let Some(plan) = plan(ctx) else {
            return;
        };
        let table = &plan.table;
        batch.retain(|p| {
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            match table.get(pid) {
                PidAction::Drop => false,
                PidAction::Forward(out) => {
                    if out != pid {
                        // Cannot fail: `p` is a whole packet and `out` a valid PID.
                        let _ = gammity_ts::packet::set_pid(p, out);
                    }
                    true
                }
                PidAction::PcrOnly(out) => {
                    if !make_pcr_only(p) {
                        return false;
                    }
                    let _ = gammity_ts::packet::set_pid(p, out);
                    true
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::stages::PidMapping;
    use gammity_ts::TsPacket;

    fn input() -> InputProgram {
        let es = |stream_type, pid| PmtStream {
            stream_type,
            pid,
            descriptors: Vec::new(),
        };
        InputProgram {
            transport_stream_id: 9,
            pmt_pid: 0x1000,
            pmt: Pmt {
                program_number: 5,
                version: 3,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: 0x100,
                program_descriptors: Vec::new(),
                streams: vec![es(0x1B, 0x100), es(0x0F, 0x101), es(0x0F, 0x102)],
            },
        }
    }

    #[test]
    fn drop_and_remap_update_pmt_and_table() {
        let spec = ProcessingSpec {
            drop_pids: vec![0x102],
            pid_map: vec![
                PidMapping {
                    from: 0x100,
                    to: 0x200,
                },
                PidMapping {
                    from: 0x1000,
                    to: 0x50,
                },
            ],
            ..ProcessingSpec::default()
        };
        let (t, psi, pcr) = build_output(&spec, &input());
        assert_eq!(t.get(0x100), PidAction::Forward(0x200));
        assert_eq!(t.get(0x101), PidAction::Forward(0x101));
        assert_eq!(t.get(0x102), PidAction::Drop);
        assert_eq!(t.get(0x1000), PidAction::Drop, "PMT is regenerated");
        assert_eq!(pcr, Some(0x200));
        assert_eq!(psi.pmt_pid, 0x50);
        assert_eq!(psi.pat.pmt_pid(5), Some(0x50));
        assert_eq!(psi.pat.transport_stream_id, 9);
        assert_eq!(psi.pmt.pcr_pid, 0x200);
        let pids: Vec<u16> = psi.pmt.streams.iter().map(|s| s.pid).collect();
        assert_eq!(pids, vec![0x200, 0x101]);
    }

    #[test]
    fn remap_onto_the_pmt_pid_moves_the_pmt_instead_of_dropping_the_pcr() {
        // The input PMT sits on 0x1000; the video (the PCR PID) is remapped onto it.
        let spec = ProcessingSpec {
            pid_map: vec![PidMapping {
                from: 0x100,
                to: 0x1000,
            }],
            ..ProcessingSpec::default()
        };
        let (t, psi, pcr) = build_output(&spec, &input());
        assert_eq!(t.get(0x100), PidAction::Forward(0x1000));
        assert_eq!(pcr, Some(0x1000), "the program keeps its PCR");
        assert_eq!(psi.pmt.pcr_pid, 0x1000);
        assert_eq!(psi.pmt.streams.len(), 3, "no stream is lost");
        assert_ne!(psi.pmt_pid, 0x1000, "the PMT moved");
        assert_eq!(psi.pmt_pid, 0x1001, "to the next free PID from 0x1000");
        assert_eq!(psi.pat.pmt_pid(5), Some(psi.pmt_pid));
        let out: Vec<u16> = psi.pmt.streams.iter().map(|s| s.pid).collect();
        assert!(!out.contains(&psi.pmt_pid));
    }

    #[test]
    fn dropped_pcr_pid_becomes_pcr_only_and_collisions_drop() {
        let spec = ProcessingSpec {
            keep_pids: vec![0x101, 0x102],
            pid_map: vec![PidMapping {
                from: 0x102,
                to: 0x101,
            }],
            ..ProcessingSpec::default()
        };
        let (t, psi, pcr) = build_output(&spec, &input());
        assert_eq!(t.get(0x100), PidAction::PcrOnly(0x100));
        assert_eq!(t.get(0x102), PidAction::Drop, "collides with 0x101");
        assert_eq!(pcr, Some(0x100));
        assert_eq!(psi.pmt.pcr_pid, 0x100);
        assert_eq!(psi.pmt.streams.len(), 1);
    }

    #[test]
    fn pcr_only_rewrite_keeps_pcr() {
        let mut p = [0xAAu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x41;
        p[2] = 0x00;
        p[3] = 0x37; // AF + payload, cc 7
        p[4] = 7;
        p[5] = 0x10 | 0x40; // PCR + random access
        p[6..12].copy_from_slice(&[1, 2, 3, 4, 0x7E, 6]);
        assert!(make_pcr_only(&mut p));
        let pk = TsPacket::new(&p);
        assert!(!pk.has_payload() && !pk.pusi());
        assert_eq!(pk.cc(), 7);
        assert!(pk.pcr().is_some());
        assert_eq!(&p[6..12], &[1, 2, 3, 4, 0x7E, 6]);
        let mut no_pcr = [0u8; TS_PACKET_SIZE];
        no_pcr[0] = 0x47;
        no_pcr[3] = 0x10;
        assert!(!make_pcr_only(&mut no_pcr));
    }
}
