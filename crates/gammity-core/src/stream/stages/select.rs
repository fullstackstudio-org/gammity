//! `select`: the one copy point of the stream. Follows the input PAT/PMT, picks the program
//! and copies only the packets that can reach the output.
//!
//! - Regenerate mode: nothing is copied until the PMT of the selected program (`pnr`, or the
//!   first program of the PAT) is known. From then on only PIDs the current [`PidTable`] lets
//!   through are copied; input PAT/PMT are never copied because the carousel regenerates them.
//! - Passthrough mode: everything except `drop_pids` is copied from the first packet on. The
//!   PSI is still followed so that later stages know the PCR PID.
//!
//! On an input switch the PSI state is forgotten (the new input's PAT/PMT are parsed afresh)
//! but the current plan stays in force until the new PMT arrives, so identical redundant
//! inputs switch without a gap. A program that disappears from the PAT also leaves the last
//! plan in force; the analyzer reports the missing PSI.
//!
//! [`PidTable`]: super::PidTable

use std::sync::Arc;

use gammity_ts::TsPacket;
use gammity_ts::packet::{PID_PAT, TS_PACKET_SIZE};

use crate::analyzer::psi::{ProgramFilter, PsiTracker};
use crate::batch::TsBatch;
use crate::chunk::TsChunk;
use crate::stream::stages::filter_remap::{PidTable, build_output};
use crate::stream::stages::{InputProgram, ProcessingSpec, ProgramPlan, PsiMode};
use crate::stream::{Selector, StageCtx};

/// The program selector. See the module docs.
#[derive(Debug)]
pub struct ProgramSelector {
    spec: Arc<ProcessingSpec>,
    psi: PsiTracker,
    plan: Option<Arc<ProgramPlan>>,
    generation: u64,
}

impl ProgramSelector {
    /// Creates a selector for `spec`.
    pub fn new(spec: Arc<ProcessingSpec>) -> Self {
        let filter = spec.pnr.map_or(ProgramFilter::First, ProgramFilter::Number);
        let mut s = Self {
            spec,
            psi: PsiTracker::new(filter),
            plan: None,
            generation: 0,
        };
        if s.spec.psi_mode == PsiMode::Passthrough {
            s.publish(None);
        }
        s
    }

    /// The current plan.
    pub fn plan(&self) -> Option<&Arc<ProgramPlan>> {
        self.plan.as_ref()
    }

    /// The selected input program, as far as the PSI is known.
    fn input_program(&self) -> Option<InputProgram> {
        let pat = self.psi.pat()?;
        let (pmt_pid, pmt) = self.psi.first_pmt()?;
        Some(InputProgram {
            transport_stream_id: pat.transport_stream_id,
            pmt_pid,
            pmt: pmt.clone(),
        })
    }

    /// Builds and installs a new plan for `input`.
    fn publish(&mut self, input: Option<InputProgram>) {
        self.generation += 1;
        let plan = match (self.spec.psi_mode, input) {
            (PsiMode::Passthrough, input) => {
                let table = PidTable::passthrough(&self.spec);
                let pcr_pid = input
                    .as_ref()
                    .map(|i| i.pmt.pcr_pid)
                    .filter(|&p| p != gammity_ts::packet::PID_NULL && table.passes(p));
                ProgramPlan {
                    generation: self.generation,
                    mode: PsiMode::Passthrough,
                    table,
                    input,
                    output: None,
                    pcr_pid,
                }
            }
            (PsiMode::Regenerate, Some(input)) => {
                let (table, output, pcr_pid) = build_output(&self.spec, &input);
                ProgramPlan {
                    generation: self.generation,
                    mode: PsiMode::Regenerate,
                    table,
                    input: Some(input),
                    output: Some(output),
                    pcr_pid,
                }
            }
            (PsiMode::Regenerate, None) => return,
        };
        tracing::debug!(plan = ?plan, "new program plan");
        self.plan = Some(Arc::new(plan));
    }

    fn on_psi_change(&mut self) {
        let Some(input) = self.input_program() else {
            return;
        };
        if self
            .plan
            .as_ref()
            .and_then(|p| p.input.as_ref())
            .is_some_and(|old| *old == input)
        {
            return;
        }
        self.publish(Some(input));
    }
}

impl Selector for ProgramSelector {
    fn select(&mut self, chunk: &TsChunk, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let data = chunk.data();
        // Copy runs of consecutive wanted packets with one call each.
        let mut run: Option<usize> = None;
        for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
            let pkt = TsPacket::new(raw);
            let pid = pkt.pid();
            if self.psi.is_psi_pid(pid) && self.psi.push(&pkt).any() {
                self.on_psi_change();
            }
            let wanted = match &self.plan {
                None => false,
                Some(plan) => match plan.mode {
                    PsiMode::Passthrough => plan.table.passes(pid),
                    // PSI of the input is regenerated, never copied.
                    PsiMode::Regenerate => {
                        pid != PID_PAT
                            && plan.input.as_ref().is_none_or(|i| i.pmt_pid != pid)
                            && plan.table.passes(pid)
                    }
                },
            };
            match (wanted, run) {
                (true, None) => run = Some(i),
                (false, Some(start)) => {
                    copy(batch, data, start, i);
                    run = None;
                }
                _ => {}
            }
        }
        if let Some(start) = run {
            copy(batch, data, start, chunk.packet_count());
        }
        let same = match (&self.plan, &ctx.program) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            ctx.program.clone_from(&self.plan);
        }
    }

    fn on_input_switch(&mut self, _ctx: &mut StageCtx) {
        self.psi.reset();
    }
}

fn copy(batch: &mut TsBatch, data: &[u8], from: usize, to: usize) {
    let Some(bytes) = data.get(from * TS_PACKET_SIZE..to * TS_PACKET_SIZE) else {
        return;
    };
    if let Err(e) = batch.extend_from_packets(bytes) {
        tracing::debug!(error = %e, "dropping malformed input packets");
    }
}
