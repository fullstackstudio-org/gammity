//! The descramble stage (`StageSlot::AfterSelect`): see the [module docs](super).

use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::OnMissingKey;
use gammity_core::stream::stages::{EcmStream, EmmStream, ProgramPlan, StageFactory};
use gammity_core::{CarryState, HealthSignal, PacketStage, StageCtx, TsBatch};
use gammity_csa::{KeyPair, Packet, Parity, descramble_packet, descramble_packets};
use gammity_ts::{SectionAssembler, StreamKind, TsPacket};
use tokio::time::Instant;

use super::delay::DelayLine;
use crate::key::{KeyProvider, KeySlot, KeyState};
use crate::status::{DescrambleMode, DescrambleState, DescrambleStats, KeyStatus};

/// Consecutive PES-start misses after which a key counts as wrong (CAS-AD-5).
pub const BAD_KEY_AFTER: u8 = 10;

/// Length of the window over which the `scrambled` health judgement is made.
pub const HEALTH_WINDOW: Duration = Duration::from_secs(1);

/// The input counts as scrambled when at least this share (in percent) of its scrambled
/// packets in a window could not be descrambled.
pub const SCRAMBLED_SHARE_PERCENT: u64 = 10;

/// Descrambling settings of one input slot.
#[derive(Debug, Clone)]
pub struct InputDescramble {
    /// Mode, for the status.
    pub mode: DescrambleMode,
    /// Where the keys come from.
    pub provider: Arc<dyn KeyProvider>,
    /// What happens to scrambled packets without a usable key.
    pub on_missing_key: OnMissingKey,
    /// Delay of the whole stream before descrambling (`shift_ms`); zero for none.
    pub shift: Duration,
    /// False for a mode this build cannot descramble yet (status `not_supported`).
    pub supported: bool,
    /// Counters, kept by the caller across stream restarts.
    pub stats: Arc<DescrambleStats>,
    /// The `scrambled` health judgement of the input after descrambling (CAS-AD-7); the same
    /// signal goes into the input slot of the stream.
    pub signal: HealthSignal,
}

/// Builds a [`DescrambleStage`] for every new pipeline of a stream. Index = input slot.
#[derive(Debug, Clone)]
pub struct DescrambleFactory {
    inputs: Arc<[Option<InputDescramble>]>,
}

impl DescrambleFactory {
    /// A factory for the input slots of one stream (`None`: that input does not descramble).
    pub fn new(inputs: Vec<Option<InputDescramble>>) -> Self {
        Self {
            inputs: Arc::from(inputs),
        }
    }
}

impl StageFactory for DescrambleFactory {
    fn build(&self) -> Box<dyn PacketStage> {
        Box::new(DescrambleStage::new(Arc::clone(&self.inputs)))
    }
}

const NO_SLOT: u8 = 0xFF;
const CLEAR: u8 = 0xFE;
const MISSING: u8 = 0xFD;
/// At most this many key slots per program (more ECM streams share the last one).
const MAX_SLOTS: usize = 0xF0;

/// State of one key slot as seen by the stage.
#[derive(Debug)]
struct SlotState {
    slot: KeySlot,
    keys: Option<Arc<KeyState>>,
    /// Per parity (even, odd): the key may descramble (proved by a PES start, or trusted
    /// provisionally).
    verified: [bool; 2],
    /// Per parity: the key is trusted provisionally and has not produced a PES start yet.
    provisional: [bool; 2],
    /// Per parity: PES-start misses in a row.
    misses: [u8; 2],
    /// The key was recognised as wrong and has not descrambled since.
    bad: bool,
    /// The source whose key last proved itself in this slot (lead decision 6); `None` at the
    /// start, after `bad_key`, and while keys come from an unknown source.
    trusted: Option<u64>,
    /// Per parity: the source that delivered the half in use (a half that did not change in
    /// a newer answer keeps its own source).
    half_source: [Option<u64>; 2],
}

impl SlotState {
    fn new(slot: KeySlot) -> Self {
        Self {
            slot,
            keys: None,
            verified: [false; 2],
            provisional: [false; 2],
            misses: [0; 2],
            bad: false,
            trusted: None,
            half_source: [None; 2],
        }
    }

    /// Loads the slot once per batch. A changed half from the trusted source is applied
    /// provisionally; any other changed half must prove itself on a PES start first.
    fn refresh(&mut self, stats: &DescrambleStats) {
        let now = self.slot.load();
        let seq = |k: &Option<Arc<KeyState>>| k.as_ref().map(|k| k.seq);
        if seq(&now) == seq(&self.keys) {
            return;
        }
        let source = now.as_ref().and_then(|k| k.source);
        let trust = !self.bad && source.is_some() && source == self.trusted;
        for (i, parity) in [Parity::Even, Parity::Odd].into_iter().enumerate() {
            let old = self.keys.as_ref().and_then(|k| k.keys.get(parity));
            let new = now.as_ref().and_then(|k| k.keys.get(parity));
            if old != new {
                let provisional = trust && new.is_some();
                self.verified[i] = provisional;
                self.provisional[i] = provisional;
                self.misses[i] = 0;
                self.half_source[i] = source;
                if provisional {
                    stats.provisional_key();
                }
            }
        }
        if now.is_some() {
            stats.cw_change();
            stats.cw_changed_now();
        }
        self.keys = now;
    }

    /// The key of `parity` produced a PES start: it and its source are trusted.
    fn proved(&mut self, parity: usize) {
        self.verified[parity] = true;
        self.provisional[parity] = false;
        self.misses[parity] = 0;
        self.bad = false;
        let Some(source) = self.half_source[parity] else {
            return;
        };
        self.trusted = Some(source);
        // The other half from the same source (normally the next cryptoperiod's key from the
        // same answer, which starts in the middle of a PES): trust it as well.
        let other = 1 - parity;
        if self.half_source[other] != Some(source) {
            return;
        }
        let par = if other == 0 {
            Parity::Even
        } else {
            Parity::Odd
        };
        if !self.verified[other] && self.pair().and_then(|p| p.get(par)).is_some() {
            self.verified[other] = true;
            self.provisional[other] = true;
            self.misses[other] = 0;
        }
    }

    fn status(&self, parity: usize) -> KeyStatus {
        let par = if parity == 0 {
            Parity::Even
        } else {
            Parity::Odd
        };
        match self.pair().and_then(|p| p.get(par)) {
            None => KeyStatus::Missing,
            Some(_) if self.provisional[parity] => KeyStatus::Provisional,
            Some(_) if self.verified[parity] => KeyStatus::Verified,
            Some(_) if self.bad => KeyStatus::Bad,
            Some(_) => KeyStatus::Unverified,
        }
    }

    fn pair(&self) -> Option<&KeyPair> {
        self.keys.as_ref().map(|k| &k.keys)
    }
}

/// ECM assembly of one ECM PID.
#[derive(Debug)]
struct EcmTap {
    ecm: EcmStream,
    asm: SectionAssembler,
    last: Option<u64>,
}

/// EMM assembly of one EMM PID.
#[derive(Debug)]
struct EmmTap {
    emm: EmmStream,
    asm: SectionAssembler,
    last: Option<u64>,
}

/// FNV-1a over a section (change detection only; never logged with content).
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Health window counters.
#[derive(Debug, Default)]
struct Window {
    start: Option<Instant>,
    packets: u64,
    scrambled: u64,
    left: u64,
}

/// The descramble stage. See the [module docs](super).
pub struct DescrambleStage {
    inputs: Arc<[Option<InputDescramble>]>,
    /// Input slot the stage is set up for.
    active: Option<usize>,
    plan: Option<Arc<ProgramPlan>>,
    /// Slot index per input PID (`NO_SLOT`: the default slot).
    pid_slot: Box<[u8; 0x2000]>,
    default_slot: u8,
    /// Input PIDs of video and audio streams, on which a descrambled PES start is checked.
    check: Box<[u64; 128]>,
    slots: Vec<SlotState>,
    ecm: Vec<EcmTap>,
    emm: Vec<EmmTap>,
    route: Vec<u8>,
    /// Parity (0 even, 1 odd) per packet of the window, for the checks after descrambling.
    parity: Vec<u8>,
    scratch: Vec<Packet>,
    delay: DelayLine,
    shift: Duration,
    window: Window,
}

impl std::fmt::Debug for DescrambleStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DescrambleStage")
            .field("active", &self.active)
            .field("slots", &self.slots.len())
            .field("ecm", &self.ecm.len())
            .finish_non_exhaustive()
    }
}

fn pid_of(p: &Packet) -> u16 {
    (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])
}

fn pusi(p: &Packet) -> bool {
    p[1] & 0x40 != 0
}

/// Whether the payload of a (clear) packet starts with a PES start code; `None` when it has
/// fewer than three payload bytes.
fn pes_start(p: &Packet) -> Option<bool> {
    let afc = (p[3] >> 4) & 0x3;
    if afc & 0x1 == 0 {
        return None;
    }
    let mut off = 4usize;
    if afc & 0x2 != 0 {
        off += 1 + usize::from(p[4]);
    }
    let start = p.get(off..off + 3)?;
    Some(start == [0, 0, 1])
}

impl DescrambleStage {
    /// A stage for the given input slots.
    pub fn new(inputs: Arc<[Option<InputDescramble>]>) -> Self {
        Self {
            inputs,
            active: None,
            plan: None,
            pid_slot: Box::new([NO_SLOT; 0x2000]),
            default_slot: NO_SLOT,
            check: Box::new([0; 128]),
            slots: Vec::new(),
            ecm: Vec::new(),
            emm: Vec::new(),
            route: Vec::new(),
            parity: Vec::new(),
            scratch: Vec::new(),
            delay: DelayLine::default(),
            shift: Duration::ZERO,
            window: Window::default(),
        }
    }

    fn config(&self, input: usize) -> Option<&InputDescramble> {
        self.inputs.get(input).and_then(Option::as_ref)
    }

    fn checked(&self, pid: u16) -> bool {
        let pid = usize::from(pid & 0x1FFF);
        self.check[pid >> 6] & (1u64 << (pid & 63)) != 0
    }

    /// Leaves the current input: its judgement is unknown again.
    fn deactivate(&mut self) {
        if let Some(cfg) = self.active.and_then(|i| self.config(i)) {
            cfg.signal.set_scrambled(None);
            cfg.stats.set_state(DescrambleState::Off);
            cfg.provider.on_deactivate();
        }
        self.active = None;
        self.plan = None;
        self.slots.clear();
        self.ecm.clear();
        self.emm.clear();
        self.delay.clear();
        self.window = Window::default();
        self.shift = Duration::ZERO;
    }

    fn activate(&mut self, input: usize) {
        self.deactivate();
        self.active = Some(input);
        if let Some(cfg) = self.config(input) {
            cfg.signal.set_scrambled(None);
            cfg.stats.set_state(if cfg.supported {
                DescrambleState::WaitingKey
            } else {
                DescrambleState::NotSupported
            });
            cfg.provider.on_activate();
            self.shift = cfg.shift;
        }
    }

    /// Follows a new program plan: key routing, checked PIDs and ECM taps.
    fn refresh_plan(&mut self, ctx: &StageCtx, cfg: &InputDescramble) {
        let same = match (&self.plan, &ctx.program) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => !self.slots.is_empty(),
            _ => false,
        };
        if same {
            return;
        }
        self.plan.clone_from(&ctx.program);
        let plan = self.plan.as_deref();
        let routing = cfg.provider.routing(plan);

        let mut old = std::mem::take(&mut self.slots);
        let mut index_of = |slot: &KeySlot, slots: &mut Vec<SlotState>| -> u8 {
            if let Some(i) = slots.iter().position(|s| s.slot.same(slot)) {
                return u8::try_from(i).unwrap_or(NO_SLOT);
            }
            if slots.len() >= MAX_SLOTS {
                return u8::try_from(slots.len() - 1).unwrap_or(NO_SLOT);
            }
            // Keep what is known about a slot across plans (verified keys).
            let state = match old.iter().position(|s| s.slot.same(slot)) {
                Some(i) => old.swap_remove(i),
                None => SlotState::new(slot.clone()),
            };
            slots.push(state);
            u8::try_from(slots.len() - 1).unwrap_or(NO_SLOT)
        };
        let mut slots = Vec::new();
        self.pid_slot.fill(NO_SLOT);
        self.default_slot = routing
            .default
            .as_ref()
            .map_or(NO_SLOT, |s| index_of(s, &mut slots));
        for (pid, slot) in &routing.per_pid {
            let i = index_of(slot, &mut slots);
            if let Some(entry) = self.pid_slot.get_mut(usize::from(*pid & 0x1FFF)) {
                *entry = i;
            }
        }
        self.slots = slots;

        self.check.fill(0);
        if let Some(input) = plan.and_then(|p| p.input.as_ref()) {
            for s in &input.pmt.streams {
                if matches!(s.kind(), StreamKind::Video | StreamKind::Audio) {
                    let pid = usize::from(s.pid & 0x1FFF);
                    self.check[pid >> 6] |= 1u64 << (pid & 63);
                }
            }
        }

        let mut taps = std::mem::take(&mut self.ecm);
        self.ecm = plan
            .and_then(|p| p.ca.as_ref())
            .map(|ca| {
                ca.ecm
                    .iter()
                    .map(|e| match taps.iter().position(|t| t.ecm.pid == e.pid) {
                        Some(i) => {
                            let mut t = taps.swap_remove(i);
                            t.ecm = e.clone();
                            t
                        }
                        None => EcmTap {
                            ecm: e.clone(),
                            asm: SectionAssembler::new(),
                            last: None,
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut taps = std::mem::take(&mut self.emm);
        self.emm = plan
            .and_then(|p| p.ca.as_ref())
            .filter(|_| cfg.provider.wants_emm())
            .map(|ca| {
                ca.emm
                    .iter()
                    .map(|e| match taps.iter().position(|t| t.emm.pid == e.pid) {
                        Some(i) => {
                            let mut t = taps.swap_remove(i);
                            t.emm = e.clone();
                            t
                        }
                        None => EmmTap {
                            emm: e.clone(),
                            asm: SectionAssembler::new(),
                            last: None,
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    /// Feeds EMM packets of the window to the provider (a section that repeats right away is
    /// passed once; the provider dedupes and limits further).
    fn tap_emm(&mut self, batch: &TsBatch, cfg: &InputDescramble) {
        if self.emm.is_empty() {
            return;
        }
        for raw in batch.iter() {
            let pid = pid_of(raw);
            let Some(tap) = self.emm.iter_mut().find(|t| t.emm.pid == pid) else {
                continue;
            };
            let EmmTap { emm, asm, last } = tap;
            asm.push(&TsPacket::new(raw), |section| {
                if !matches!(section.first(), Some(0x82..=0x8F)) {
                    return;
                }
                let h = hash(section);
                if *last != Some(h) {
                    *last = Some(h);
                    cfg.provider.on_emm(emm, section);
                }
            });
        }
    }

    /// Feeds ECM packets of the window to the provider (new content only).
    fn tap_ecm(&mut self, batch: &TsBatch, cfg: &InputDescramble) {
        if self.ecm.is_empty() || !cfg.provider.wants_ecm() {
            return;
        }
        for raw in batch.iter() {
            let pid = pid_of(raw);
            let Some(tap) = self.ecm.iter_mut().find(|t| t.ecm.pid == pid) else {
                continue;
            };
            let EcmTap { ecm, asm, last } = tap;
            asm.push(&TsPacket::new(raw), |section| {
                if !matches!(section.first(), Some(0x80 | 0x81)) {
                    return;
                }
                let h = hash(section);
                if *last != Some(h) {
                    *last = Some(h);
                    cfg.stats.ecm_section();
                    cfg.provider.on_ecm(ecm, section);
                }
            });
        }
    }

    /// One more PES-start miss on `slot`/`parity`.
    fn miss(st: &mut SlotState, parity: usize, cfg: &InputDescramble) {
        st.misses[parity] = st.misses[parity].saturating_add(1);
        if st.misses[parity] < BAD_KEY_AFTER {
            return;
        }
        st.misses[parity] = 0;
        st.verified[parity] = false;
        st.provisional[parity] = false;
        // The source lost its trust: the next key must prove itself first.
        st.trusted = None;
        if !st.bad {
            st.bad = true;
            cfg.stats.bad_key_event();
            tracing::warn!(mode = ?cfg.mode, "key does not descramble the stream (bad_key)");
            cfg.provider.on_bad_key(&st.slot);
        }
    }

    fn descramble(&mut self, batch: &mut TsBatch, cfg: &InputDescramble) {
        for st in &mut self.slots {
            st.refresh(&cfg.stats);
        }
        let packets = batch.packets_mut();
        let n = packets.len();
        self.route.clear();
        self.route.resize(n, CLEAR);
        self.parity.clear();
        self.parity.resize(n, 0);
        let (mut scrambled, mut missing) = (0u64, 0u64);
        let mut key_status = None;
        let mut single: Option<u8> = None;
        let mut several = false;

        for (i, p) in packets.iter().enumerate() {
            let tsc = p[3] >> 6;
            if tsc < 2 {
                continue;
            }
            scrambled += 1;
            let pid = pid_of(p);
            let own = self
                .pid_slot
                .get(usize::from(pid))
                .copied()
                .unwrap_or(NO_SLOT);
            let s = if own == NO_SLOT {
                self.default_slot
            } else {
                own
            };
            let Some(st) = self.slots.get_mut(usize::from(s)) else {
                self.route[i] = MISSING;
                missing += 1;
                key_status = Some(KeyStatus::Missing);
                continue;
            };
            let parity = usize::from(tsc & 1);
            self.parity[i] = tsc & 1;
            let par = if parity == 0 {
                Parity::Even
            } else {
                Parity::Odd
            };
            let Some(pair) = st.keys.as_ref().map(|k| &k.keys) else {
                self.route[i] = MISSING;
                missing += 1;
                key_status = Some(KeyStatus::Missing);
                continue;
            };
            if pair.get(par).is_none() {
                self.route[i] = MISSING;
                missing += 1;
                key_status = Some(KeyStatus::Missing);
                continue;
            }
            if !st.verified[parity] {
                // Prove the key on a copy before anything descrambled with it leaves.
                if pusi(p) && {
                    let pid = usize::from(pid & 0x1FFF);
                    self.check[pid >> 6] & (1u64 << (pid & 63)) != 0
                } {
                    let mut copy = *p;
                    descramble_packet(&mut copy, pair);
                    match pes_start(&copy) {
                        Some(true) => st.proved(parity),
                        Some(false) => Self::miss(st, parity, cfg),
                        None => {}
                    }
                }
                if !st.verified[parity] {
                    self.route[i] = MISSING;
                    missing += 1;
                    key_status = Some(st.status(parity));
                    continue;
                }
            }
            key_status = Some(st.status(parity));
            self.route[i] = s;
            match single {
                None => single = Some(s),
                Some(x) if x != s => several = true,
                _ => {}
            }
        }

        let mut descrambled = 0u64;
        match single {
            Some(s) if !several && missing == 0 => {
                if let Some(pair) = self.slots.get(usize::from(s)).and_then(SlotState::pair) {
                    descrambled += descramble_packets(packets, pair).descrambled as u64;
                }
            }
            Some(_) => {
                for (s, st) in self.slots.iter().enumerate() {
                    let Some(pair) = st.pair() else { continue };
                    let s = u8::try_from(s).unwrap_or(NO_SLOT);
                    self.scratch.clear();
                    for (p, r) in packets.iter().zip(&self.route) {
                        if *r == s {
                            self.scratch.push(*p);
                        }
                    }
                    if self.scratch.is_empty() {
                        continue;
                    }
                    descrambled += descramble_packets(&mut self.scratch, pair).descrambled as u64;
                    let mut back = self.scratch.iter();
                    for (p, r) in packets.iter_mut().zip(&self.route) {
                        if *r == s
                            && let Some(d) = back.next()
                        {
                            *p = *d;
                        }
                    }
                }
            }
            None => {}
        }

        // Keep checking keys in use: a PES start confirms a provisional half, ten misses in a
        // row mark the key as wrong.
        if single.is_some() {
            for ((p, &r), &par) in packets.iter().zip(&self.route).zip(&self.parity) {
                if r == CLEAR || r == MISSING || !pusi(p) || !self.checked(pid_of(p)) {
                    continue;
                }
                let Some(st) = self.slots.get_mut(usize::from(r)) else {
                    continue;
                };
                let parity = usize::from(par & 1);
                match pes_start(p) {
                    Some(true) => st.proved(parity),
                    Some(false) if st.verified[parity] => Self::miss(st, parity, cfg),
                    _ => {}
                }
            }
        }

        let mut dropped = 0u64;
        if missing > 0 && cfg.on_missing_key == OnMissingKey::Drop {
            let route = &self.route;
            let mut k = 0usize;
            dropped = batch.retain(|_| {
                let keep = route.get(k).is_none_or(|&r| r != MISSING);
                k += 1;
                keep
            }) as u64;
        }
        cfg.stats.count(scrambled, descrambled, missing, dropped);
        if let Some(k) = key_status {
            cfg.stats.set_key(k);
        }
        if !cfg.supported {
            cfg.stats.set_state(DescrambleState::NotSupported);
        } else if scrambled > 0 {
            let state = if descrambled > 0 {
                DescrambleState::Descrambling
            } else if self.slots.iter().any(|s| s.bad) {
                DescrambleState::BadKey
            } else {
                DescrambleState::WaitingKey
            };
            cfg.stats.set_state(state);
        }
        self.window.packets += n as u64;
        self.window.scrambled += scrambled;
        self.window.left += missing;
    }

    fn health(&mut self, now: Instant, cfg: &InputDescramble) {
        let start = *self.window.start.get_or_insert(now);
        if now < start + HEALTH_WINDOW {
            return;
        }
        let w = std::mem::take(&mut self.window);
        self.window.start = Some(now);
        if w.packets == 0 {
            return;
        }
        let scrambled = w.left > 0 && w.left * 100 >= w.scrambled * SCRAMBLED_SHARE_PERCENT;
        cfg.signal.set_scrambled(Some(scrambled));
    }
}

impl PacketStage for DescrambleStage {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        if self.active != Some(ctx.input) {
            self.activate(ctx.input);
        }
        let inputs = Arc::clone(&self.inputs);
        let Some(cfg) = inputs.get(ctx.input).and_then(Option::as_ref) else {
            return;
        };
        self.refresh_plan(ctx, cfg);
        self.tap_ecm(batch, cfg);
        self.tap_emm(batch, cfg);
        if !self.shift.is_zero() {
            self.delay.pass(batch, ctx.now, self.shift);
        }
        if !batch.is_empty() {
            self.descramble(batch, cfg);
        }
        self.health(ctx.now, cfg);
    }

    fn on_input_switch(&mut self, ctx: &mut StageCtx) {
        self.activate(ctx.input);
    }

    fn next_wakeup(&self) -> Option<Instant> {
        if self.shift.is_zero() {
            return None;
        }
        self.delay.next_due(self.shift)
    }

    fn suspend(&mut self, _carry: &mut CarryState) {
        self.deactivate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pes_start_after_adaptation_field() {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = 0x41;
        p[3] = 0x10;
        p[4..7].copy_from_slice(&[0, 0, 1]);
        assert_eq!(pes_start(&p), Some(true));
        p[3] = 0x30;
        p[4] = 10;
        assert_eq!(pes_start(&p), Some(false));
        p[15..18].copy_from_slice(&[0, 0, 1]);
        assert_eq!(pes_start(&p), Some(true));
        p[3] = 0x20;
        assert_eq!(pes_start(&p), None);
        p[3] = 0x30;
        p[4] = 183;
        assert_eq!(pes_start(&p), None);
    }
}
