//! [`MuxCore`]: the pure multiplexer (MUX-AD-3 to MUX-AD-7, MUX-AD-10).
//!
//! # Slots
//!
//! [`MuxCore::poll`] fills every slot of the [`SlotGrid`] that has started by `now` with
//! exactly one packet, in this order (MUX-AD-5):
//!
//! 1. an SI packet the [`SiSource`] says is due, then an ECM packet of a scrambled service or
//!    a CAT packet ([`ca`](crate::mux::ca)), except right after another such packet when a
//!    service packet is waiting: SI moves a service packet by at most one slot;
//! 2. the service packet with the earliest due time that is not later than the slot (ties go
//!    round-robin), scrambled on its way out when the service is scrambled;
//! 3. an EIT packet from the EIT source;
//! 4. an EMM packet within its bitrate cap;
//! 5. a null packet.
//!
//! The grid never moves with the load: under overload, service packets wait (and go once
//! they are more than `delay` late, counted as `overflow_dropped`) but every slot still
//! carries one packet. If `poll` is called more than [`MAX_BEHIND`] late (a stalled task),
//! the missed slots are skipped and every PCR PID gets a `discontinuity_indicator`.
//!
//! # Continuity
//!
//! Service packets go through one [`CcFix`] for the whole multiplex (blocks are disjoint, so
//! one table of 8192 PIDs suffices): steady state is transparent (source errors and
//! duplicates stay visible); an output PID that gets a new source (a service added on a
//! block used before, a PMT change that moves a slot, a restart of the mux task) continues
//! from its last counter. SI packets carry the counters of their source.
//!
//! # Hot reload
//!
//! [`MuxCore::apply`] takes a new [`MuxSpec`]. Services are keyed by `service_id`: kept ones
//! keep their block, PIDs, clock and queue; new ones get the lowest free automatic block (or
//! their `pid_base`); removed ones free theirs; a change of `stream`, `pnr` or `pid_base`
//! takes the service off and puts it back. A change of `bitrate`, `delay` or `pids` needs a
//! new core ([`MuxApplyError::RestartRequired`]); [`MuxCore::suspend`] and
//! [`MuxCore::resume`] carry the PID blocks and continuity counters over.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use gammity_ts::packet::{TS_PACKET_SIZE, write_null_packet};
use gammity_ts::psi::PID_EIT;

use crate::mux::ca::MuxCa;
use crate::mux::clock::{TICKS_PER_SECOND, Ticks, ticks_from_duration};
use crate::mux::pids::{PidBlock, PidOwners, StickyMap, allocate};
use crate::mux::sched::SlotGrid;
use crate::mux::service::{PCR_WAIT, Service, Shared};
use crate::mux::si::SiCarry;
use crate::mux::{MuxPidMode, MuxPidSpec, MuxServiceSpec, MuxSpec, MuxStats, MuxView, SiSource};
use crate::stream::stages::CcFix;
use crate::stream::stages::psi_builder::PmtHook;

/// When `poll` is this far behind the grid, the missed slots are skipped.
pub const MAX_BEHIND: Ticks = TICKS_PER_SECOND;

/// Smallest queue per service, in packets.
pub const MIN_QUEUE: usize = 1024;

/// Errors of [`MuxCore::apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MuxApplyError {
    /// `bitrate`, `delay` or `pids` changed: the mux task must restart with a new core.
    #[error("the bitrate, delay or PID settings changed; the multiplexer must restart")]
    RestartRequired,
}

/// What survives a restart of the mux task: PID blocks, sticky PID mappings, continuity
/// counters, and what the SI sources keep (table versions and their own counters).
#[derive(Debug, Clone)]
pub struct MuxCarry {
    pids: MuxPidSpec,
    cc: Box<[u8; 0x2000]>,
    services: Vec<CarriedService>,
    si: Option<SiCarry>,
    eit: Option<SiCarry>,
}

#[derive(Debug, Clone)]
struct CarriedService {
    spec: MuxServiceSpec,
    block: Option<PidBlock>,
    sticky: StickyMap,
}

/// What filled a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotKind {
    Si,
    Payload,
    Eit,
    Ca,
    Null,
}

/// The multiplexer core. See the module docs.
pub struct MuxCore {
    spec: MuxSpec,
    grid: SlotGrid,
    delay: Ticks,
    cap: usize,
    services: Vec<Service>,
    owners: PidOwners,
    cc: CcFix,
    hooks: Vec<Arc<dyn PmtHook>>,
    si: Option<Box<dyn SiSource>>,
    eit: Option<Box<dyn SiSource>>,
    ca: Option<Box<dyn MuxCa>>,
    /// Next service asked first for an ECM packet.
    ca_rr: usize,
    carried_si: Option<SiCarry>,
    carried_eit: Option<SiCarry>,
    si_dirty: bool,
    stats: Arc<MuxStats>,
    rr: usize,
    last_was_si: bool,
    null: [u8; TS_PACKET_SIZE],
}

impl std::fmt::Debug for MuxCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuxCore")
            .field("id", &self.spec.id)
            .field("slot", &self.grid.index())
            .field("services", &self.services)
            .finish_non_exhaustive()
    }
}

/// Queue capacity per service: two delays plus two PCR waits at the full mux bitrate.
fn queue_cap(spec: &MuxSpec) -> usize {
    let per_second = spec.bitrate_bps / 1504;
    let window = ticks_from_duration(spec.delay) * 2 + PCR_WAIT * 2;
    let packets = u128::from(per_second) * u128::from(window) / u128::from(TICKS_PER_SECOND);
    usize::try_from(packets)
        .unwrap_or(usize::MAX)
        .max(MIN_QUEUE)
}

impl MuxCore {
    /// A core for `spec` whose first slot starts at `now`.
    #[must_use]
    pub fn new(spec: MuxSpec, now: Ticks) -> Self {
        let mut core = Self::bare(spec, now);
        core.assign_blocks();
        core
    }

    /// A core for `spec` that continues from `carry` (a restart of the mux task). PID blocks
    /// and mappings are kept when the PID settings are unchanged; continuity counters always
    /// continue; every PCR PID that was on air gets a `discontinuity_indicator`.
    #[must_use]
    pub fn resume(spec: MuxSpec, now: Ticks, carry: &MuxCarry) -> Self {
        let mut core = Self::bare(spec, now);
        core.cc.restore(&carry.cc);
        if carry.pids == core.spec.pids {
            for s in &mut core.services {
                if let Some(c) = carry.services.iter().find(|c| !c.spec.replaces(&s.spec)) {
                    s.block = c.block;
                    s.sticky = c.sticky.clone();
                }
            }
        }
        core.carried_si.clone_from(&carry.si);
        core.carried_eit.clone_from(&carry.eit);
        core.assign_blocks();
        core
    }

    fn bare(spec: MuxSpec, now: Ticks) -> Self {
        let cap = queue_cap(&spec);
        let services = spec
            .services
            .iter()
            .map(|s| Service::new(s.clone(), spec.tsid, cap))
            .collect();
        let mut null = [0u8; TS_PACKET_SIZE];
        let _ = write_null_packet(&mut null);
        let ca = spec.ca.as_ref().map(|h| h.factory.build());
        let core = Self {
            ca,
            ca_rr: 0,
            grid: SlotGrid::new(now, spec.bitrate_bps),
            delay: ticks_from_duration(spec.delay),
            cap,
            spec,
            services,
            owners: PidOwners::default(),
            cc: CcFix::new(),
            hooks: Vec::new(),
            si: None,
            eit: None,
            carried_si: None,
            carried_eit: None,
            si_dirty: true,
            stats: Arc::new(MuxStats::default()),
            rr: 0,
            last_was_si: false,
            null,
        };
        core.publish_services();
        core
    }

    /// Takes the high-priority SI (PAT/PMT/SDT/NIT/TDT/TOT) from `si`.
    #[must_use]
    pub fn with_si(mut self, mut si: Box<dyn SiSource>) -> Self {
        if let Some(carry) = &self.carried_si {
            si.resume(carry);
        }
        self.si = Some(si);
        self.si_dirty = true;
        self
    }

    /// Takes the EIT from `eit` (after the services in the slot priority).
    #[must_use]
    pub fn with_eit(mut self, mut eit: Box<dyn SiSource>) -> Self {
        if let Some(carry) = &self.carried_eit {
            eit.resume(carry);
        }
        self.eit = Some(eit);
        self.si_dirty = true;
        self
    }

    /// Runs `hook` on every PMT the multiplexer builds (CAS adds its CA descriptors here).
    #[must_use]
    pub fn with_pmt_hook(mut self, hook: Arc<dyn PmtHook>) -> Self {
        self.hooks.push(hook);
        self
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &Arc<MuxStats> {
        &self.stats
    }

    /// The current spec.
    #[must_use]
    pub fn spec(&self) -> &MuxSpec {
        &self.spec
    }

    /// Start time of the next slot.
    #[must_use]
    pub fn next_slot_time(&self) -> Ticks {
        self.grid.next_time()
    }

    /// Index of the next slot (= packets sent so far, plus skipped slots).
    #[must_use]
    pub fn slot_index(&self) -> u64 {
        self.grid.index()
    }

    /// The owner table of the output PIDs (for the PID view of the API, and tests).
    #[must_use]
    pub fn owners(&self) -> &PidOwners {
        &self.owners
    }

    /// The PID block of a service.
    #[must_use]
    pub fn block_of(&self, service_id: u16) -> Option<PidBlock> {
        self.service(service_id).and_then(|s| s.block)
    }

    /// The output PIDs of a service: `(output PID, input PID)` for its elementary streams
    /// and PCR, PMT excluded.
    #[must_use]
    pub fn pids_of(&self, service_id: u16) -> Vec<(u16, u16)> {
        self.service(service_id)
            .and_then(|s| s.plan.as_ref())
            .map(|p| p.pairs.clone())
            .unwrap_or_default()
    }

    /// What the SI sources see now.
    #[must_use]
    pub fn view(&self) -> MuxView<'_> {
        MuxView {
            spec: &self.spec,
            services: self.services.iter().map(Service::view).collect(),
        }
    }

    fn service(&self, service_id: u16) -> Option<&Service> {
        self.services.iter().find(|s| s.id() == service_id)
    }

    fn publish_services(&self) {
        self.stats
            .set_services(self.services.iter().map(|s| Arc::clone(&s.stats)).collect());
    }

    /// Gives every service a block (auto mode) and installs the plans that are missing.
    fn assign_blocks(&mut self) {
        let Self {
            services,
            owners,
            cc,
            hooks,
            spec,
            delay,
            ..
        } = self;
        let mode = spec.pids.mode;
        let size = spec.pids.block;
        let release = |s: &mut Service, owners: &mut PidOwners, block: Option<PidBlock>| {
            s.release(owners);
            s.sticky.clear();
            s.block = block;
        };
        if mode == MuxPidMode::Auto {
            let explicit: Vec<(u16, PidBlock)> = spec
                .services
                .iter()
                .filter_map(|s| {
                    s.pid_base
                        .map(|base| (s.service_id, PidBlock { base, size }))
                })
                .collect();
            for s in services.iter_mut() {
                let want = s.spec.pid_base.map(|base| PidBlock { base, size });
                match (want, s.block) {
                    (Some(w), b) if b != Some(w) => release(s, owners, Some(w)),
                    (None, Some(b))
                        if !b.is_usable()
                            || b.size != size
                            || explicit
                                .iter()
                                .any(|(id, e)| *id != s.id() && e.overlaps(b)) =>
                    {
                        tracing::warn!(
                            service_id = s.id(),
                            "an explicit pid_base takes the PID block of the service; it moves"
                        );
                        release(s, owners, None);
                    }
                    _ => {}
                }
            }
            for i in 0..services.len() {
                if services.get(i).is_none_or(|s| s.block.is_some()) {
                    continue;
                }
                let taken: Vec<PidBlock> = explicit
                    .iter()
                    .map(|(_, b)| *b)
                    .chain(services.iter().filter_map(|s| s.block))
                    .collect();
                let block = allocate(spec.pids.start, size, &taken);
                if let Some(s) = services.get_mut(i) {
                    s.block = block;
                    if block.is_none() {
                        tracing::warn!(service_id = s.id(), "no free PID block for the service");
                    }
                }
            }
        } else {
            for s in services.iter_mut() {
                if s.block.is_some() {
                    release(s, owners, None);
                }
            }
        }
        let mut sh = Shared {
            owners,
            cc,
            hooks,
            mode,
            delay: *delay,
        };
        for s in services.iter_mut() {
            if s.needs_plan() {
                s.install_plan(&mut sh);
            }
        }
    }

    /// Applies a new spec while running. See the module docs.
    pub fn apply(&mut self, spec: MuxSpec) -> Result<(), MuxApplyError> {
        if self.spec.needs_restart(&spec) {
            return Err(MuxApplyError::RestartRequired);
        }
        if spec.ca != self.spec.ca {
            self.ca = spec.ca.as_ref().map(|h| h.factory.build());
        }
        let mut old = std::mem::take(&mut self.services);
        let mut next = Vec::with_capacity(spec.services.len());
        for sspec in &spec.services {
            match old
                .iter()
                .position(|s| s.id() == sspec.service_id && !s.spec.replaces(sspec))
            {
                Some(i) => {
                    let mut s = old.swap_remove(i);
                    s.spec = sspec.clone();
                    next.push(s);
                }
                None => next.push(Service::new(sspec.clone(), spec.tsid, self.cap)),
            }
        }
        for mut s in old {
            s.release(&mut self.owners);
        }
        self.services = next;
        self.spec = spec;
        self.rr = 0;
        self.assign_blocks();
        self.publish_services();
        self.si_dirty = true;
        Ok(())
    }

    /// The state to carry over a restart of the mux task.
    #[must_use]
    pub fn suspend(&self) -> MuxCarry {
        MuxCarry {
            pids: self.spec.pids,
            cc: self.cc.last_out(),
            services: self
                .services
                .iter()
                .map(|s| CarriedService {
                    spec: s.spec.clone(),
                    block: s.block,
                    sticky: s.sticky.clone(),
                })
                .collect(),
            si: self
                .si
                .as_ref()
                .and_then(|s| s.suspend())
                .or_else(|| self.carried_si.clone()),
            eit: self
                .eit
                .as_ref()
                .and_then(|s| s.suspend())
                .or_else(|| self.carried_eit.clone()),
        }
    }

    /// Feeds one chunk of the StreamBus of `service_id`, received at `recv`. Returns false
    /// for an unknown service.
    pub fn push(&mut self, service_id: u16, data: &[u8], recv: Ticks) -> bool {
        let Self {
            services,
            owners,
            cc,
            hooks,
            spec,
            delay,
            si_dirty,
            ..
        } = self;
        let Some(s) = services.iter_mut().find(|s| s.id() == service_id) else {
            return false;
        };
        let mut sh = Shared {
            owners,
            cc,
            hooks,
            mode: spec.pids.mode,
            delay: *delay,
        };
        if s.push(data, recv, &mut sh) {
            *si_dirty = true;
        }
        if let Some(eit) = &mut self.eit {
            for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
                if raw[0] == 0x47
                    && ((u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2])) == PID_EIT
                {
                    eit.input_packet(service_id, raw, recv);
                }
            }
        }
        true
    }

    /// Records `n` packets lost on the StreamBus of `service_id` (`Lagged`). The CC jump
    /// stays visible in the output; this only counts it.
    pub fn note_lagged(&mut self, service_id: u16, n: u64) {
        if let Some(s) = self.service(service_id) {
            s.stats.input_lagged.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Fills every slot that has started by `now` and appends the packets to `out`.
    /// Returns the number of packets appended.
    pub fn poll(&mut self, now: Ticks, out: &mut Vec<u8>) -> usize {
        let delay = self.delay;
        for s in &mut self.services {
            if s.tick(now, delay) {
                self.si_dirty = true;
            }
            if let Some(ca) = &mut s.ca {
                ca.tick(now);
            }
        }
        if let Some(ca) = &mut self.ca {
            ca.tick(now);
        }
        if self.si_dirty {
            self.si_dirty = false;
            let view = MuxView {
                spec: &self.spec,
                services: self.services.iter().map(Service::view).collect(),
            };
            if let Some(si) = &mut self.si {
                si.update(&view, now);
            }
            if let Some(eit) = &mut self.eit {
                eit.update(&view, now);
            }
        }
        if now.saturating_sub(self.grid.next_time()) > MAX_BEHIND {
            tracing::warn!(
                mux = %self.spec.id,
                behind_ms = (now - self.grid.next_time()) / 27_000,
                "multiplexer fell behind; slots skipped"
            );
            self.grid.skip_to(now);
            for s in &mut self.services {
                s.disc_pending = true;
            }
            self.stats.slot_skips.fetch_add(1, Ordering::Relaxed);
        }
        let mut counts = [0u64; 5];
        let mut packet = [0u8; TS_PACKET_SIZE];
        let mut n = 0usize;
        while self.grid.next_time() <= now {
            let t = self.grid.next_time();
            let kind = self.fill(t, &mut packet);
            out.extend_from_slice(&packet);
            self.grid.advance();
            n += 1;
            let idx = match kind {
                SlotKind::Si => 0,
                SlotKind::Payload => 1,
                SlotKind::Eit => 2,
                SlotKind::Null => 3,
                SlotKind::Ca => 4,
            };
            if let Some(c) = counts.get_mut(idx) {
                *c += 1;
            }
        }
        let st = &self.stats;
        st.slots.fetch_add(n as u64, Ordering::Relaxed);
        st.si_packets.fetch_add(counts[0], Ordering::Relaxed);
        st.payload_packets.fetch_add(counts[1], Ordering::Relaxed);
        st.eit_packets.fetch_add(counts[2], Ordering::Relaxed);
        st.null_packets.fetch_add(counts[3], Ordering::Relaxed);
        st.ca_packets.fetch_add(counts[4], Ordering::Relaxed);
        for s in &mut self.services {
            s.publish();
        }
        n
    }

    /// The service whose head packet goes in slot `t`, if any.
    fn pick(&mut self, t: Ticks) -> Option<usize> {
        let n = self.services.len();
        let mut best: Option<(Ticks, usize)> = None;
        for k in 0..n {
            let i = (self.rr + k) % n;
            let Some(s) = self.services.get_mut(i) else {
                continue;
            };
            if let Some(due) = s.eligible(t, self.delay)
                && best.is_none_or(|(d, _)| due < d)
            {
                best = Some((due, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// An ECM packet of a scrambled service (round-robin) or a CAT packet.
    fn ca_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        let n = self.services.len();
        for k in 0..n {
            let i = (self.ca_rr + k) % n;
            if let Some(ca) = self.services.get_mut(i).and_then(|s| s.ca.as_mut())
                && ca.next_packet(packet)
            {
                self.ca_rr = (i + 1) % n;
                return true;
            }
        }
        self.ca.as_mut().is_some_and(|ca| ca.next_packet(packet))
    }

    fn fill(&mut self, t: Ticks, packet: &mut [u8; TS_PACKET_SIZE]) -> SlotKind {
        let pick = self.pick(t);
        if !(self.last_was_si && pick.is_some()) {
            if let Some(si) = &mut self.si
                && si.next_packet(t, packet)
            {
                self.last_was_si = true;
                return SlotKind::Si;
            }
            if self.ca_packet(packet) {
                self.last_was_si = true;
                return SlotKind::Ca;
            }
        }
        self.last_was_si = false;
        if let Some(i) = pick
            && let Some(s) = self.services.get_mut(i)
            && s.emit(t, packet, &mut self.cc)
        {
            if let Some(ca) = &mut s.ca {
                ca.scramble(packet);
            }
            self.rr = (i + 1) % self.services.len().max(1);
            return SlotKind::Payload;
        }
        if let Some(eit) = &mut self.eit
            && eit.next_packet(t, packet)
        {
            return SlotKind::Eit;
        }
        if let Some(ca) = &mut self.ca
            && ca.next_free_packet(packet)
        {
            return SlotKind::Ca;
        }
        *packet = self.null;
        SlotKind::Null
    }
}
