//! One service of a multiplex: ingest and queue.
//!
//! # Ingest
//!
//! The service reads the transport stream of its stream (a SPTS, or an MPTS from which `pnr`
//! picks one program) packet by packet. It follows the input PAT/PMT with the same
//! [`PsiTracker`] the stream selector uses, and the SDT actual with the same watcher. On every
//! PMT change it lays the program out (in its PID block, or on the input PIDs in preserve
//! mode) and builds the PID table and the output PMT with
//! [`build_output_with_layout`], the PSI builder of the stream pipeline. Only the elementary
//! streams (and the PCR PID) of the program are taken; PAT, PMT, SDT, EIT, NIT, TDT, CAT and
//! null packets of the input never reach the output (MUX-AD-8).
//!
//! # Due times
//!
//! Every taken packet is queued with its input position (packet index in the stream). A
//! packet's encoder time is interpolated on that position between the two PCRs around it, so
//! packets wait in the queue (unresolved) until the next PCR of the program arrives. Its due
//! time is `local(encoder time) + delay` from the [`ClockModel`]. When no PCR comes for
//! [`PCR_WAIT`] the waiting packets fall back to `arrival + delay`; a program without a PCR
//! always uses that. Due times never go backwards within a service.
//!
//! A PCR packet remembers its encoder time and its unclamped due time; when it is sent in
//! slot `t` its PCR becomes `pcr + (t - due) * (1 + eps)`, which is the model's
//! `pcr_s(t - delay)` up to one tick and stays right across a re-anchor that happens while
//! the packet waits.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE, set_discontinuity, set_pcr, set_pid};
use gammity_ts::pcr::PCR_WRAP;
use gammity_ts::psi::PID_SDT;
use gammity_ts::{Pcr, TsPacket};

use crate::analyzer::psi::{ProgramFilter, PsiTracker};
use crate::mux::ca::ServiceCa;
use crate::mux::clock::{Anchor, ClockModel, TICKS_PER_SECOND, Ticks};
use crate::mux::pids::{PidBlock, PidOwners, StickyMap, usable_service_pid};
use crate::mux::{MuxPidMode, MuxServiceSpec, ServiceState, ServiceStats, ServiceView};
use crate::stream::stages::CcFix;
use crate::stream::stages::filter_remap::{PidAction, PidTable, make_pcr_only};
use crate::stream::stages::layout::resolve;
use crate::stream::stages::psi_builder::{CaContext, PmtHook, build_output_with_layout};
use crate::stream::stages::si::SdtWatcher;
use crate::stream::stages::{
    CaMode, EitPolicy, InputProgram, InputService, OutputPsi, ProcessingSpec, SiPolicy, SiTables,
    TdtPolicy,
};

/// Longest wait for the next PCR before queued packets fall back to their arrival time.
pub const PCR_WAIT: Ticks = TICKS_PER_SECOND / 10;

/// A service without input for this long is `waiting`.
pub const IDLE_AFTER: Ticks = TICKS_PER_SECOND;

/// A drop keeps the service `overflow` for this long.
pub const OVERFLOW_HOLD: Ticks = TICKS_PER_SECOND;

const UNRESOLVED: Ticks = Ticks::MAX;

/// One queued packet.
#[derive(Clone)]
pub(crate) struct Queued {
    pub(crate) data: [u8; TS_PACKET_SIZE],
    /// Earliest slot time; `UNRESOLVED` until the next PCR (or the fallback) decides it.
    pub(crate) due: Ticks,
    pub(crate) recv: Ticks,
    /// Index of the packet in the input stream.
    pos: u64,
    /// For a PCR packet: its encoder time (unwrapped) and unclamped due time.
    pcr: Option<(i64, Ticks)>,
    /// Set `discontinuity_indicator` when sent.
    disc: bool,
}

/// The current program plan of a service.
#[derive(Debug)]
pub(crate) struct Plan {
    table: PidTable,
    pub(crate) psi: OutputPsi,
    /// Input PCR PID, if the program has a PCR that reaches the output.
    pcr_in: Option<u16>,
    /// Output PIDs owned by this plan.
    pids: Vec<u16>,
    /// `(output PID, input PID)` pairs.
    pub(crate) pairs: Vec<(u16, u16)>,
}

/// What the core lends a service while it works.
pub(crate) struct Shared<'a> {
    pub(crate) owners: &'a mut PidOwners,
    pub(crate) cc: &'a mut CcFix,
    pub(crate) hooks: &'a [Arc<dyn PmtHook>],
    pub(crate) mode: MuxPidMode,
    pub(crate) delay: Ticks,
}

/// One service. See the module docs.
pub(crate) struct Service {
    pub(crate) spec: MuxServiceSpec,
    proc_spec: ProcessingSpec,
    psi: PsiTracker,
    sdt: SdtWatcher,
    input: Option<InputProgram>,
    input_service: Option<InputService>,
    pub(crate) block: Option<PidBlock>,
    pub(crate) sticky: StickyMap,
    pub(crate) plan: Option<Plan>,
    /// The last plan was refused (PID clash, or no block).
    conflict: bool,
    pub(crate) clock: ClockModel,
    queue: VecDeque<Queued>,
    cap: usize,
    /// Number of unresolved packets at the tail of the queue.
    unresolved: usize,
    /// Last PCR of the current clock epoch: input position and encoder time.
    last_pcr: Option<(u64, i64)>,
    last_due: Ticks,
    pos: u64,
    last_recv: Option<Ticks>,
    last_overflow: Option<Ticks>,
    /// Set the discontinuity flag on the next PCR packet sent (the grid skipped).
    pub(crate) disc_pending: bool,
    pub(crate) stats: Arc<ServiceStats>,
    pub(crate) state: ServiceState,
    /// Simulcrypt scrambling (`spec.scramble`) and its PMT hook.
    pub(crate) ca: Option<Box<dyn ServiceCa>>,
    ca_hook: Option<Arc<dyn PmtHook>>,
    // Counters published once per poll.
    out: u64,
    late: u64,
    dropped: u64,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("service_id", &self.spec.service_id)
            .field("block", &self.block)
            .field("state", &self.state)
            .field("queue", &self.queue.len())
            .field("scrambled", &self.ca.is_some())
            .finish_non_exhaustive()
    }
}

fn processing_spec(spec: &MuxServiceSpec, tsid: u16) -> ProcessingSpec {
    ProcessingSpec {
        pnr: spec.pnr,
        set_pnr: Some(spec.service_id),
        set_tsid: Some(tsid),
        tables: SiTables {
            nit: SiPolicy::Drop,
            eit: EitPolicy::Drop,
            cat: SiPolicy::Drop,
            tdt: TdtPolicy::Drop,
            tot: None,
        },
        // A scrambled service never forwards the CA data of its input: its own CA
        // descriptors (PMT hook) and ECMs replace them.
        ca: if spec.scramble.is_some() {
            CaMode::Strip
        } else {
            CaMode::Auto
        },
        ..ProcessingSpec::default()
    }
}

impl Service {
    pub(crate) fn new(spec: MuxServiceSpec, tsid: u16, cap: usize) -> Self {
        let filter = spec.pnr.map_or(ProgramFilter::First, ProgramFilter::Number);
        let stats = Arc::new(ServiceStats::new(spec.service_id));
        let ca = spec.scramble.as_ref().map(|h| h.factory.build());
        let ca_hook = spec.scramble.as_ref().map(|h| h.factory.pmt_hook());
        Self {
            ca,
            ca_hook,
            proc_spec: processing_spec(&spec, tsid),
            spec,
            psi: PsiTracker::new(filter),
            sdt: SdtWatcher::default(),
            input: None,
            input_service: None,
            block: None,
            sticky: StickyMap::new(),
            plan: None,
            conflict: false,
            clock: ClockModel::new(),
            queue: VecDeque::new(),
            cap: cap.max(1),
            unresolved: 0,
            last_pcr: None,
            last_due: 0,
            pos: 0,
            last_recv: None,
            last_overflow: None,
            disc_pending: false,
            stats,
            state: ServiceState::Waiting,
            out: 0,
            late: 0,
            dropped: 0,
        }
    }

    pub(crate) fn id(&self) -> u16 {
        self.spec.service_id
    }

    /// Whether the service knows its program but has no plan (refused, or its block was
    /// taken away).
    pub(crate) fn needs_plan(&self) -> bool {
        self.input.is_some() && self.plan.is_none()
    }

    /// The view the SI sources get.
    pub(crate) fn view(&self) -> ServiceView<'_> {
        let plan = self.plan.as_ref();
        ServiceView {
            spec: &self.spec,
            state: self.state,
            block: self.block,
            input_tsid: self.input.as_ref().map(|i| i.transport_stream_id),
            input_pmt: self.input.as_ref().map(|i| &i.pmt),
            pmt_pid: plan.map(|p| p.psi.pmt_pid),
            pmt: plan.map(|p| &p.psi.pmt),
            input_service: self.input_service.as_ref(),
        }
    }

    /// Releases every output PID and drops the plan (the service leaves, or its block is
    /// taken away).
    pub(crate) fn release(&mut self, owners: &mut PidOwners) {
        if let Some(plan) = self.plan.take() {
            for pid in plan.pids {
                owners.release(pid, self.id());
            }
        }
        if let Some(ca) = &mut self.ca {
            ca.set_pmt(None);
        }
        // What was queued carries the released PIDs; it may not go out any more.
        self.queue.clear();
        self.unresolved = 0;
    }

    /// Feeds the packets of one StreamBus chunk received at `recv`. Returns true when what
    /// the SI sources see changed.
    pub(crate) fn push(&mut self, data: &[u8], recv: Ticks, sh: &mut Shared<'_>) -> bool {
        let mut changed = false;
        self.last_recv = Some(recv);
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let pkt = TsPacket::new(raw);
            let pos = self.pos;
            self.pos += 1;
            if !pkt.has_sync() || pkt.tei() {
                continue;
            }
            let pid = pkt.pid();
            if self.psi.is_psi_pid(pid) && self.psi.push(&pkt).any() {
                changed |= self.on_psi_change(sh);
            }
            if pid == PID_SDT && self.sdt.push(&pkt) {
                changed |= self.on_sdt_change();
            }
            let Some(plan) = &self.plan else { continue };
            let (out, pcr_only) = match plan.table.get(pid) {
                PidAction::Drop => continue,
                PidAction::Forward(o) => (o, false),
                PidAction::PcrOnly(o) => (o, true),
            };
            let is_pcr_pid = plan.pcr_in == Some(pid);
            self.enqueue(raw, pos, out, pcr_only, is_pcr_pid, recv, sh);
        }
        self.publish_queue();
        changed
    }

    fn on_sdt_change(&mut self) -> bool {
        let Some(input) = &self.input else {
            return false;
        };
        let service = self.sdt.service(input.pmt.program_number);
        if service.is_none() || service == self.input_service {
            return false;
        }
        self.input_service = service;
        true
    }

    fn on_psi_change(&mut self, sh: &mut Shared<'_>) -> bool {
        let Some(pat) = self.psi.pat() else {
            return false;
        };
        let Some((pmt_pid, pmt)) = self.psi.first_pmt() else {
            return false;
        };
        let input = InputProgram {
            transport_stream_id: pat.transport_stream_id,
            pmt_pid,
            pmt: pmt.clone(),
        };
        if self.input.as_ref() == Some(&input) && self.plan.is_some() {
            return false;
        }
        let number = input.pmt.program_number;
        if self.input.as_ref().map(|i| i.pmt.program_number) != Some(number) {
            self.input_service = self.sdt.service(number);
        }
        self.input = Some(input);
        self.install_plan(sh);
        true
    }

    /// Lays out the known input program and installs the plan, if the PIDs are free.
    pub(crate) fn install_plan(&mut self, sh: &mut Shared<'_>) {
        let Some(input) = self.input.clone() else {
            return;
        };
        let input = &input;
        let layout = match sh.mode {
            MuxPidMode::Auto => {
                let Some(block) = self.block else {
                    self.refuse(sh.owners, "no free PID block");
                    return;
                };
                let (layout, exhausted) = self.sticky.layout(block, input);
                if exhausted > 0 {
                    tracing::warn!(
                        service_id = self.spec.service_id,
                        streams = exhausted,
                        "pid_block_exhausted: streams left out of the service"
                    );
                    self.stats
                        .pid_block_exhausted
                        .fetch_add(u64::from(exhausted), Ordering::Relaxed);
                }
                layout
            }
            MuxPidMode::Preserve => {
                let mut layout = resolve(&self.proc_spec, input);
                layout.streams.retain(|s| usable_service_pid(s.output_pid));
                layout
            }
        };
        let own_hooks: Vec<Arc<dyn PmtHook>>;
        let hooks = match &self.ca_hook {
            None => sh.hooks,
            Some(h) => {
                own_hooks = sh.hooks.iter().cloned().chain([Arc::clone(h)]).collect();
                &own_hooks
            }
        };
        let (table, psi, pcr_out) = build_output_with_layout(
            &self.proc_spec,
            input,
            &layout,
            hooks,
            CaContext {
                mode: self.proc_spec.ca.effective(false),
                cat: None,
            },
        );
        let mut pids = vec![psi.pmt_pid];
        let mut pairs = Vec::with_capacity(psi.pmt.streams.len() + 1);
        for s in &layout.streams {
            if let PidAction::Forward(o) = table.get(s.input_pid) {
                pids.push(o);
                pairs.push((o, s.input_pid));
            }
        }
        let pcr_in = input.pmt.pcr_pid;
        if let Some(o) = pcr_out
            && pcr_in != PID_NULL
        {
            if !pids.contains(&o) {
                pids.push(o);
            }
            if !pairs.contains(&(o, pcr_in)) {
                pairs.push((o, pcr_in));
            }
        }
        let me = self.id();
        let in_block = |p: u16| self.block.is_none_or(|b| b.contains(p));
        if let Some(bad) = pids
            .iter()
            .find(|p| !usable_service_pid(**p) || !in_block(**p))
        {
            let why = format!("output PID {bad:#06x} is reserved");
            self.refuse(sh.owners, &why);
            return;
        }
        if let Some(clash) = pids
            .iter()
            .find(|p| sh.owners.owner(**p).is_some_and(|o| o != me))
        {
            let why = format!(
                "output PID {clash:#06x} is used by service {}",
                sh.owners.owner(*clash).unwrap_or_default()
            );
            self.refuse(sh.owners, &why);
            return;
        }
        let old = self.plan.take();
        if let Some(old) = &old {
            for &p in &old.pids {
                if !pids.contains(&p) {
                    sh.owners.release(p, me);
                }
            }
        }
        for &p in &pids {
            sh.owners.claim(p, me);
        }
        // An output PID that gets a new source continues its counter from the last one sent.
        for pair in &pairs {
            if old.as_ref().is_none_or(|o| !o.pairs.contains(pair)) {
                sh.cc.resync(pair.0);
            }
        }
        self.conflict = false;
        if let Some(ca) = &mut self.ca {
            ca.set_pmt(Some(&psi.pmt));
        }
        self.plan = Some(Plan {
            table,
            psi,
            pcr_in: (pcr_in != PID_NULL && pcr_out.is_some()).then_some(pcr_in),
            pids,
            pairs,
        });
    }

    fn refuse(&mut self, owners: &mut PidOwners, why: &str) {
        tracing::warn!(
            service_id = self.spec.service_id,
            reason = why,
            "pid_conflict: service not taken into the multiplex"
        );
        self.release(owners);
        self.conflict = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue(
        &mut self,
        raw: &[u8; TS_PACKET_SIZE],
        pos: u64,
        out: u16,
        pcr_only: bool,
        is_pcr_pid: bool,
        recv: Ticks,
        sh: &mut Shared<'_>,
    ) {
        if self.queue.len() >= self.cap {
            self.dropped += 1;
            self.last_overflow = Some(recv);
            return;
        }
        let mut data = *raw;
        if pcr_only && !make_pcr_only(&mut data) {
            return;
        }
        if set_pid(&mut data, out).is_err() {
            return;
        }
        let pkt = TsPacket::new(&data);
        let pcr = if is_pcr_pid { pkt.pcr() } else { None };
        let source_disc = is_pcr_pid && pkt.discontinuity();
        self.queue.push_back(Queued {
            data,
            due: UNRESOLVED,
            recv,
            pos,
            pcr: None,
            disc: false,
        });
        self.unresolved += 1;
        self.stats.packets_in.fetch_add(1, Ordering::Relaxed);
        match (pcr, self.plan.as_ref().and_then(|p| p.pcr_in)) {
            (Some(pcr), _) => self.on_pcr(pcr, source_disc, out, recv, sh),
            (None, Some(_)) => {
                if source_disc {
                    // A discontinuity without a PCR (the stream switched inputs): the next
                    // PCR starts a new time base.
                    self.clock.mark_discontinuity();
                }
            }
            // No PCR in this program: arrival time it is.
            (None, None) => self.resolve_by_arrival(recv, sh.delay),
        }
    }

    fn on_pcr(&mut self, pcr: Pcr, source_disc: bool, out: u16, recv: Ticks, sh: &Shared<'_>) {
        let update = self.clock.on_pcr(pcr, source_disc, recv, sh.delay / 2);
        let disc = match update.anchor {
            // A PID that was on air before gets a new time base.
            Anchor::First => sh.cc.last_cc(out).is_some(),
            Anchor::Resync => {
                self.stats.clock_resync.fetch_add(1, Ordering::Relaxed);
                tracing::info!(
                    service_id = self.spec.service_id,
                    "clock_resync: the clock model of the service re-anchored"
                );
                true
            }
            Anchor::Kept => false,
        };
        // Interpolate only across a plausible PCR interval: positions count the packets that
        // arrived, so across a gap in the input (a stall, lost packets) they say nothing.
        let max_span = i64::try_from(2 * PCR_WAIT).unwrap_or(i64::MAX);
        let interpolate = match (update.anchor, self.last_pcr) {
            (Anchor::Kept, Some((pa, ca))) if (1..=max_span).contains(&(update.pcr - ca)) => {
                Some((pa, ca))
            }
            _ => None,
        };
        let now_pos = self.queue.back().map_or(0, |q| q.pos);
        let pcr_due = u64::try_from(self.clock.local_of(update.pcr)).unwrap_or(0) + sh.delay;
        let delay = sh.delay;
        let start = self.queue.len() - self.unresolved;
        let mut last_due = self.last_due;
        let mut late = 0u64;
        let clock = &self.clock;
        for q in self.queue.range_mut(start..) {
            let due = if q.pos == now_pos {
                pcr_due
            } else if let Some((pa, ca)) = interpolate {
                let span = i128::from(now_pos.saturating_sub(pa).max(1));
                let off = i128::from(q.pos.saturating_sub(pa));
                let c = i128::from(ca) + i128::from(update.pcr - ca) * off / span;
                let c = i64::try_from(c).unwrap_or(update.pcr);
                u64::try_from(clock.local_of(c)).unwrap_or(0) + delay
            } else {
                q.recv + delay
            };
            let due = due.max(last_due);
            if due < recv {
                late += 1;
            }
            last_due = due;
            q.due = due;
        }
        if let Some(q) = self.queue.back_mut() {
            q.pcr = Some((update.pcr, pcr_due));
            q.disc = disc;
        }
        self.last_due = last_due;
        self.late += late;
        self.unresolved = 0;
        self.last_pcr = Some((now_pos, update.pcr));
    }

    /// Resolves all waiting packets by their arrival time.
    fn resolve_by_arrival(&mut self, now: Ticks, delay: Ticks) {
        let start = self.queue.len() - self.unresolved;
        let mut last_due = self.last_due;
        for q in self.queue.range_mut(start..) {
            let due = (q.recv + delay).max(last_due);
            if due < now {
                self.late += 1;
            }
            last_due = due;
            q.due = due;
        }
        self.last_due = last_due;
        self.unresolved = 0;
    }

    /// Housekeeping at the start of a poll: waiting packets whose PCR does not come fall
    /// back to their arrival time, and the state is refreshed. Returns true when the state
    /// changed.
    pub(crate) fn tick(&mut self, now: Ticks, delay: Ticks) -> bool {
        if self.unresolved > 0
            && let Some(first) = self.queue.get(self.queue.len() - self.unresolved)
            && now.saturating_sub(first.recv) > PCR_WAIT
        {
            self.resolve_by_arrival(now, delay);
        }
        let state = if self.conflict {
            ServiceState::PidConflict
        } else if self.plan.is_none()
            || self
                .last_recv
                .is_none_or(|r| now.saturating_sub(r) > IDLE_AFTER)
        {
            ServiceState::Waiting
        } else if self
            .last_overflow
            .is_some_and(|t| now.saturating_sub(t) <= OVERFLOW_HOLD)
        {
            ServiceState::Overflow
        } else {
            ServiceState::Running
        };
        let changed = state != self.state;
        self.state = state;
        self.stats.set_state(state);
        changed
    }

    /// Drops head packets that are more than `delay` past their due time at slot `t`, then
    /// returns the due time of the head if it may go in slot `t`.
    pub(crate) fn eligible(&mut self, t: Ticks, delay: Ticks) -> Option<Ticks> {
        loop {
            let head = self.queue.front()?;
            if head.due == UNRESOLVED {
                return None;
            }
            if head.due.saturating_add(delay) < t {
                self.queue.pop_front();
                self.dropped += 1;
                self.last_overflow = Some(t);
                continue;
            }
            return (head.due <= t).then_some(head.due);
        }
    }

    /// Sends the head packet in slot `t` into `packet`: PCR restamped, CC fixed.
    pub(crate) fn emit(
        &mut self,
        t: Ticks,
        packet: &mut [u8; TS_PACKET_SIZE],
        cc: &mut CcFix,
    ) -> bool {
        let Some(q) = self.queue.pop_front() else {
            return false;
        };
        *packet = q.data;
        if let Some((pcr, pcr_due)) = q.pcr {
            let waited = i64::try_from(t.saturating_sub(pcr_due)).unwrap_or(i64::MAX);
            let stamped = pcr.saturating_add(self.clock.scale(waited));
            let wrapped = stamped.rem_euclid(i64::try_from(PCR_WRAP).unwrap_or(i64::MAX));
            let _ = set_pcr(
                packet,
                Pcr::from_27mhz(u64::try_from(wrapped).unwrap_or_default()),
            );
            if q.disc || self.disc_pending {
                let _ = set_discontinuity(packet, true);
                self.disc_pending = false;
            }
            let queued = t.saturating_sub(q.recv);
            self.stats
                .queue_time_us
                .store(queued * 1000 / 27_000, Ordering::Relaxed);
        }
        cc.fix_packet(packet);
        self.out += 1;
        true
    }

    fn publish_queue(&self) {
        self.stats
            .queue_packets
            .store(self.queue.len() as u64, Ordering::Relaxed);
    }

    /// Publishes the counters gathered since the last call.
    pub(crate) fn publish(&mut self) {
        let s = &self.stats;
        s.packets_out.fetch_add(self.out, Ordering::Relaxed);
        s.late_packets.fetch_add(self.late, Ordering::Relaxed);
        s.overflow_dropped
            .fetch_add(self.dropped, Ordering::Relaxed);
        s.eps_ppb.store(self.clock.eps_ppb(), Ordering::Relaxed);
        s.set_block(self.block);
        self.out = 0;
        self.late = 0;
        self.dropped = 0;
        self.publish_queue();
    }
}
