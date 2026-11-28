//! `select`: the one copy point of the stream. Follows the input PAT/PMT and SDT, picks the
//! program and copies only the packets that can reach the output.
//!
//! - Regenerate mode: nothing is copied until the PMT of the selected program (`pnr`, or the
//!   first program of the PAT) is known. From then on only PIDs the current [`PidTable`] lets
//!   through are copied; input PAT/PMT/SDT are never copied because the carousel regenerates
//!   them. CAT, NIT and TDT/TOT are copied when their policy is `pass` (they are in the table);
//!   the EIT actual of the selected service is rewritten to the outgoing service id, tsid and
//!   onid and appended in place of the input EIT packets (EIT other and the EIT of other
//!   services are dropped).
//! - Passthrough mode: everything except `drop_pids` is copied from the first packet on. The
//!   PSI is still followed so that later stages know the PCR PID and selectors in `drop_pids`
//!   can be resolved.
//!
//! CA data (see [`super::ca`]): the selector also follows the CAT. When the input on air
//! descrambles ([`ProcessingSpec::ca_select`]) the plan carries a [`CaPlan`] and the selector
//! copies its ECM (and EMM) PIDs into the batch for the descrambler stage even when the table
//! drops them; `filter_remap` removes them again unless `processing.ca` passes them. An input
//! switch to an input with a different CA selection rebuilds the plan.
//!
//! On an input switch the PSI state is forgotten (the new input's PAT/PMT/SDT are parsed
//! afresh) but the current plan stays in force until the new PMT arrives, so identical
//! redundant inputs switch without a gap. A program that disappears from the PAT also leaves
//! the last plan in force; the analyzer reports the missing PSI.
//!
//! [`PidTable`]: super::PidTable

use std::sync::Arc;

use gammity_ts::TsPacket;
use gammity_ts::packet::{PID_CAT, PID_NULL, PID_PAT, TS_PACKET_SIZE};
use gammity_ts::psi::{PID_EIT, PID_SDT};

use crate::analyzer::psi::{ProgramFilter, PsiTracker};
use crate::batch::TsBatch;
use crate::chunk::TsChunk;
use crate::stream::stages::ca::{CaPlan, CatWatcher, is_scrambled_program};
use crate::stream::stages::filter_remap::PidTable;
use crate::stream::stages::psi_builder::{CaContext, InputService, PmtHook, build_output_with};
use crate::stream::stages::si::{EitIds, EitRewriter, SdtWatcher};
use crate::stream::stages::{EitPolicy, InputProgram, ProcessingSpec, ProgramPlan, PsiMode};
use crate::stream::{Selector, StageCtx};

/// The program selector. See the module docs.
#[derive(Debug)]
pub struct ProgramSelector {
    spec: Arc<ProcessingSpec>,
    hooks: Arc<[Arc<dyn PmtHook>]>,
    psi: PsiTracker,
    sdt: SdtWatcher,
    cat: CatWatcher,
    eit: EitRewriter,
    /// Ids the EIT is rewritten to, from the current plan (regenerate mode, EIT passes).
    eit_ids: Option<EitIds>,
    plan: Option<Arc<ProgramPlan>>,
    generation: u64,
    /// The program followed now: the `pnr` of the input on air ([`StageCtx::input_pnr`]),
    /// else the spec's.
    pnr: Option<u16>,
    /// Index of the input slot on air ([`StageCtx::input`]).
    slot: usize,
}

fn filter_for(pnr: Option<u16>) -> ProgramFilter {
    pnr.map_or(ProgramFilter::First, ProgramFilter::Number)
}

impl ProgramSelector {
    /// Creates a selector for `spec`.
    pub fn new(spec: Arc<ProcessingSpec>) -> Self {
        let filter = filter_for(spec.pnr);
        let mut s = Self {
            pnr: spec.pnr,
            spec,
            hooks: Arc::from(Vec::new()),
            psi: PsiTracker::new(filter),
            sdt: SdtWatcher::default(),
            cat: CatWatcher::default(),
            eit: EitRewriter::default(),
            eit_ids: None,
            plan: None,
            generation: 0,
            slot: 0,
        };
        if s.spec.psi_mode == PsiMode::Passthrough {
            s.publish(None, None);
        }
        s
    }

    /// Runs `hooks` on every regenerated PMT.
    #[must_use]
    pub fn with_pmt_hooks(mut self, hooks: Arc<[Arc<dyn PmtHook>]>) -> Self {
        self.hooks = hooks;
        self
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
    fn publish(&mut self, input: Option<InputProgram>, input_service: Option<InputService>) {
        self.generation += 1;
        let ca_mode = self.spec.ca_mode_for(self.slot);
        let cat = self.cat.cat();
        let ca = match (self.spec.ca_select_for(self.slot), &input) {
            (Some(select), Some(i)) => Some(CaPlan::build(&i.pmt, cat.as_ref(), select)),
            _ => None,
        };
        let ca_pids = ca.as_ref().map(CaPlan::pids).unwrap_or_default();
        let plan = match (self.spec.psi_mode, input) {
            (PsiMode::Passthrough, input) => {
                let table = PidTable::passthrough(&self.spec, input.as_ref());
                let pcr_pid = input
                    .as_ref()
                    .map(|i| i.pmt.pcr_pid)
                    .filter(|&p| p != PID_NULL && table.passes(p));
                ProgramPlan {
                    generation: self.generation,
                    mode: PsiMode::Passthrough,
                    table,
                    input,
                    output: None,
                    pcr_pid,
                    input_service,
                    ca_mode,
                    ca,
                    ca_pids,
                }
            }
            (PsiMode::Regenerate, Some(input)) => {
                let ctx = CaContext {
                    mode: ca_mode,
                    cat: cat.as_ref(),
                };
                let (table, output, pcr_pid) =
                    build_output_with(&self.spec, &input, &self.hooks, ctx);
                ProgramPlan {
                    generation: self.generation,
                    mode: PsiMode::Regenerate,
                    table,
                    input: Some(input),
                    output: Some(output),
                    pcr_pid,
                    input_service,
                    ca_mode,
                    ca,
                    ca_pids,
                }
            }
            (PsiMode::Regenerate, None) => return,
        };
        self.eit_ids = match (&plan.input, &plan.output) {
            (Some(i), Some(o)) if self.spec.tables.eit == EitPolicy::Pass => Some(EitIds {
                input_service: i.pmt.program_number,
                service: o.pmt.program_number,
                tsid: o.pat.transport_stream_id,
                onid: self.spec.set_onid,
            }),
            _ => None,
        };
        tracing::debug!(plan = ?plan, "new program plan");
        self.plan = Some(Arc::new(plan));
    }

    /// What the input SDT says about the program of `input`.
    fn service_of(&self, input: &InputProgram) -> Option<InputService> {
        self.sdt.service(input.pmt.program_number)
    }

    fn on_psi_change(&mut self) {
        let Some(input) = self.input_program() else {
            return;
        };
        if let Some(plan) = &self.plan
            && plan.input.as_ref() == Some(&input)
        {
            return;
        }
        let service = self.service_of(&input);
        // Keep what is known about the service until the new input's SDT arrives.
        let service = service.or_else(|| {
            self.plan
                .as_ref()
                .filter(|p| {
                    p.input.as_ref().map(|i| i.pmt.program_number) == Some(input.pmt.program_number)
                })
                .and_then(|p| p.input_service.clone())
        });
        self.publish(Some(input), service);
    }

    /// A new CAT matters for a scrambled program (EMM PIDs pass or are collected).
    fn on_cat_change(&mut self) {
        let Some(plan) = &self.plan else { return };
        let Some(input) = plan.input.clone() else {
            return;
        };
        let emm = self.spec.ca_select_for(self.slot).is_some_and(|s| s.emm);
        if !emm && !is_scrambled_program(&input.pmt) {
            return;
        }
        let service = plan.input_service.clone();
        self.publish(Some(input), service);
    }

    fn on_sdt_change(&mut self) {
        let Some(plan) = &self.plan else { return };
        let Some(input) = plan.input.clone() else {
            return;
        };
        let service = self.service_of(&input);
        if service.is_none() || service == plan.input_service {
            return;
        }
        self.publish(Some(input), service);
    }
}

impl Selector for ProgramSelector {
    fn select(&mut self, chunk: &TsChunk, batch: &mut TsBatch, ctx: &mut StageCtx) {
        self.follow_pnr(ctx);
        // The first input on air can be any slot (no switch announces it).
        if ctx.input != self.slot {
            let ca_changed =
                self.spec.ca_select_for(self.slot) != self.spec.ca_select_for(ctx.input);
            self.slot = ctx.input;
            if ca_changed && let Some(plan) = self.plan.clone() {
                self.publish(plan.input.clone(), plan.input_service.clone());
            }
        }
        let data = chunk.data();
        // Copy runs of consecutive wanted packets with one call each.
        let mut run: Option<usize> = None;
        for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
            let pkt = TsPacket::new(raw);
            let pid = pkt.pid();
            if self.psi.is_psi_pid(pid) && self.psi.push(&pkt).any() {
                self.on_psi_change();
            }
            if pid == PID_SDT && self.sdt.push(&pkt) {
                self.on_sdt_change();
            }
            if pid == PID_CAT && self.cat.push(&pkt) {
                self.on_cat_change();
            }
            let regenerate = self
                .plan
                .as_ref()
                .is_some_and(|p| p.mode == PsiMode::Regenerate);
            if regenerate && pid == PID_EIT {
                if let Some(start) = run.take() {
                    copy(batch, data, start, i);
                }
                if let Some(ids) = self.eit_ids {
                    let out = self.eit.push(&pkt, ids);
                    if !out.is_empty()
                        && let Err(e) = batch.extend_from_packets(out)
                    {
                        tracing::debug!(error = %e, "dropping rewritten EIT packets");
                    }
                }
                continue;
            }
            let wanted = match &self.plan {
                None => false,
                Some(plan) => match plan.mode {
                    PsiMode::Passthrough => plan.table.passes(pid) || plan.copies_for_ca(pid),
                    // PSI of the input is regenerated, never copied.
                    PsiMode::Regenerate => {
                        pid != PID_PAT
                            && pid != PID_SDT
                            && plan.input.as_ref().is_none_or(|i| i.pmt_pid != pid)
                            && (plan.table.passes(pid) || plan.copies_for_ca(pid))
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

    fn on_input_switch(&mut self, ctx: &mut StageCtx) {
        self.follow_pnr(ctx);
        let ca_changed = self.spec.ca_select_for(self.slot) != self.spec.ca_select_for(ctx.input);
        self.slot = ctx.input;
        self.psi.reset();
        self.sdt.reset();
        self.cat.reset();
        self.eit.reset();
        // The stream task switches only once the new input's PAT/PMT are known; take its
        // program from there, so a different PID layout does not wait for the next PMT. An
        // identical program keeps the current plan (and the PMT version).
        let known = ctx
            .input_psi
            .as_deref()
            .and_then(|psi| self.program_in(psi));
        // The CA handling follows the input on air: rebuild with the current program when only
        // the CA selection differs and the new input's PSI is not known yet.
        let known = known.or_else(|| {
            ca_changed
                .then(|| self.plan.as_ref().and_then(|p| p.input.clone()))
                .flatten()
        });
        if let Some(input) = known {
            let unchanged = !ca_changed
                && self
                    .plan
                    .as_ref()
                    .is_some_and(|p| p.input.as_ref() == Some(&input));
            if !unchanged {
                let service = self
                    .plan
                    .as_ref()
                    .filter(|p| {
                        p.input.as_ref().map(|i| i.pmt.program_number)
                            == Some(input.pmt.program_number)
                    })
                    .and_then(|p| p.input_service.clone());
                self.publish(Some(input), service);
                ctx.program.clone_from(&self.plan);
            }
        }
    }
}

impl ProgramSelector {
    /// Follows the program number of the input on air (inputs of one stream may carry the
    /// program under different numbers).
    fn follow_pnr(&mut self, ctx: &StageCtx) {
        let pnr = ctx.input_pnr.or(self.spec.pnr);
        if pnr != self.pnr {
            self.pnr = pnr;
            self.psi = PsiTracker::new(filter_for(pnr));
        }
    }

    /// The selected program in an analyzer's PSI model: `pnr`, or the first program of the PAT.
    fn program_in(&self, psi: &crate::analyzer::PsiSnapshot) -> Option<InputProgram> {
        let pat = psi.pat.as_ref()?;
        let number = match self.pnr {
            Some(n) => n,
            None => {
                pat.entries
                    .iter()
                    .find(|e| e.program_number != 0)?
                    .program_number
            }
        };
        let entry = psi.pmt(number)?;
        Some(InputProgram {
            transport_stream_id: pat.transport_stream_id,
            pmt_pid: entry.pid,
            pmt: entry.pmt.clone(),
        })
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
