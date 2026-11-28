//! [`ScrambleStage`]: DVB Simulcrypt scrambling of a stream in its pipeline
//! ([`StageSlot::AfterFilter`](gammity_core::StageSlot::AfterFilter), on output PIDs).
//!
//! Per batch the stage takes the ECMs and channel changes its [`EcmgStream`]s received, lets
//! the [`ScramblerCore`] advance and sends its `CW_provision`s (never blocking), scrambles the
//! elementary streams of the output PMT that `pids` selects with the key in force, and inserts
//! the ECM of every CA system on its ECM PID every `ECM_rep_period`, plus with `emm` the CAT
//! (every [`CAT_INTERVAL`]) and the EMMs of the EMM generators within their `max_kbps`. Packets
//! of the input on the ECM and EMM PIDs (and on the CAT PID while the stage sends its own CAT)
//! are dropped. The CA descriptors of the PMT come from [`SimulcryptPmtHook`]; nothing on the
//! packet path locks or awaits.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::ScramblePids;
use gammity_core::stats::Counter;
use gammity_core::stream::stages::PmtHook;
use gammity_core::{PacketStage, StageCtx, StageFactory, TsBatch};
use gammity_ts::Pmt;
use gammity_ts::packet::{PID_CAT, TS_PACKET_SIZE, set_cc};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::core::{CwSource, OsRandom};
use super::psi::{CaSignal, es_pids, set_pmt_ca_descriptors};
use super::scs::{EmmFeed, ServiceScs, packetize};
use crate::simulcrypt::{EcmgClient, EmmBlock};

/// Repetition interval of the CAT the stage sends.
pub const CAT_INTERVAL: Duration = Duration::from_millis(200);

/// Counters and state of one scrambled service (shared over restarts of the stream).
#[derive(Debug, Default)]
pub struct ScrambleStats {
    /// Current crypto period number.
    pub cp: Counter,
    /// Crypto periods extended because an ECM was missing.
    pub extended: Counter,
    /// ECMs received.
    pub ecms: Counter,
    /// `CW_provision`s sent.
    pub provisions: Counter,
    /// Packets scrambled.
    pub scrambled: Counter,
    /// ECM packets inserted.
    pub ecm_packets: Counter,
    /// EMM packets inserted.
    pub emm_packets: Counter,
    /// EMM packets dropped (over the bitrate cap or the backlog).
    pub emm_dropped: Counter,
    /// 1 while the service is sent in clear (`fail: "open"` before the first ECM).
    pub clear: Counter,
    /// 1 while no CA system has an ECM on air (fail-closed or clear).
    pub no_ecm: Counter,
    /// When the key last changed (a new crypto period), Unix milliseconds; 0 before.
    pub last_cp_ms: Counter,
}

/// One CA system of a scrambled service.
#[derive(Debug, Clone)]
pub struct ScrambleCasSpec {
    /// The `cas[]` id.
    pub id: String,
    /// The client of its ECMG channel.
    pub ecmg: EcmgClient,
    /// What goes into its CA descriptors (CAID, ECM PID, private data, EMM).
    pub signal: CaSignal,
    /// `access_criteria` for every `CW_provision`.
    pub access_criteria: Option<Vec<u8>>,
    /// `fail: "open"`.
    pub fail_open: bool,
    /// EMM blocks of its EMM generator and the bitrate cap, when the service carries EMMs.
    pub emm: Option<(broadcast::Sender<Arc<EmmBlock>>, u32)>,
}

/// Settings of [`ScrambleFactory`].
#[derive(Debug, Clone)]
pub struct ScrambleSpec {
    /// Crypto period (at least what the ECMGs ask for).
    pub cp: Duration,
    /// Which elementary streams are scrambled.
    pub pids: ScramblePids,
    /// The CA systems.
    pub cas: Vec<ScrambleCasSpec>,
}

/// Adds the CA descriptors of a scrambled service to the regenerated PMT (replacing any the
/// input had).
#[derive(Debug)]
pub struct SimulcryptPmtHook {
    signals: Vec<CaSignal>,
}

impl SimulcryptPmtHook {
    /// A hook for `signals`.
    #[must_use]
    pub fn new(signals: Vec<CaSignal>) -> Self {
        Self { signals }
    }
}

impl PmtHook for SimulcryptPmtHook {
    fn rewrite_pmt(&self, _input: &Pmt, output: &mut Pmt) {
        set_pmt_ca_descriptors(output, &self.signals);
    }
}

type SourceFn = dyn Fn() -> Box<dyn CwSource> + Send + Sync;

/// Builds a [`ScrambleStage`] for every (re)start of the stream; also the [`PmtHook`].
pub struct ScrambleFactory {
    spec: ScrambleSpec,
    stats: Arc<ScrambleStats>,
    source: Arc<SourceFn>,
}

impl fmt::Debug for ScrambleFactory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrambleFactory")
            .field("cp", &self.spec.cp)
            .field("cas", &self.spec.cas.len())
            .finish_non_exhaustive()
    }
}

impl ScrambleFactory {
    /// A factory with control words from the OS CSPRNG.
    #[must_use]
    pub fn new(spec: ScrambleSpec, stats: Arc<ScrambleStats>) -> Self {
        Self::with_source(
            spec,
            stats,
            Arc::new(|| Box::new(OsRandom) as Box<dyn CwSource>),
        )
    }

    /// A factory with control words from `source` (tests).
    #[must_use]
    pub fn with_source(
        spec: ScrambleSpec,
        stats: Arc<ScrambleStats>,
        source: Arc<SourceFn>,
    ) -> Self {
        Self {
            spec,
            stats,
            source,
        }
    }

    /// The PMT hook with the CA descriptors of this service.
    #[must_use]
    pub fn pmt_hook(&self) -> Arc<dyn PmtHook> {
        Arc::new(SimulcryptPmtHook::new(
            self.spec.cas.iter().map(|c| c.signal.clone()).collect(),
        ))
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &Arc<ScrambleStats> {
        &self.stats
    }
}

impl StageFactory for ScrambleFactory {
    fn build(&self) -> Box<dyn PacketStage> {
        Box::new(ScrambleStage::new(
            &self.spec,
            Arc::clone(&self.stats),
            (self.source)(),
        ))
    }
}

/// See the [module docs](self).
pub struct ScrambleStage {
    scs: ServiceScs,
    emm: Vec<EmmFeed>,
    pids: ScramblePids,
    plan_generation: Option<u64>,
    es: Box<[bool; 0x2000]>,
    /// PIDs of the input this stage replaces (ECM, EMM, CAT).
    reserved: Box<[bool; 0x2000]>,
    cat: Option<Vec<[u8; TS_PACKET_SIZE]>>,
    cat_cc: u8,
    cat_due: Option<Instant>,
    last_now: Option<Instant>,
    stats: Arc<ScrambleStats>,
}

/// Longest time between two runs of the stage while the input is idle: channel changes and
/// ECMs are picked up and provisions sent at least this often.
const IDLE_WAKEUP: Duration = Duration::from_millis(100);

impl fmt::Debug for ScrambleStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrambleStage")
            .field("emm", &self.emm.len())
            .finish_non_exhaustive()
    }
}

fn pid_of(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[1], p[2]]) & 0x1FFF
}

impl ScrambleStage {
    fn new(spec: &ScrambleSpec, stats: Arc<ScrambleStats>, source: Box<dyn CwSource>) -> Self {
        let mut reserved = Box::new([false; 0x2000]);
        let mut emm = Vec::new();
        let mut cat_signals = Vec::new();
        for c in &spec.cas {
            reserved[usize::from(c.signal.ecm_pid & 0x1FFF)] = true;
            if let (Some((tx, kbps)), Some((pid, _))) = (&c.emm, &c.signal.emm) {
                reserved[usize::from(*pid & 0x1FFF)] = true;
                emm.push(EmmFeed::new(tx, *pid, *kbps));
                cat_signals.push(c.signal.clone());
            }
        }
        let cat = super::psi::cat_section(&cat_signals, 0).map(|s| packetize(PID_CAT, &s, false));
        if cat.is_some() {
            reserved[usize::from(PID_CAT)] = true;
        }
        Self {
            scs: ServiceScs::new(spec, Arc::clone(&stats), source),
            emm,
            pids: spec.pids,
            plan_generation: None,
            es: Box::new([false; 0x2000]),
            reserved,
            cat,
            cat_cc: 0,
            cat_due: None,
            last_now: None,
            stats,
        }
    }

    fn update_es(&mut self, ctx: &StageCtx) {
        let plan = ctx.program.as_deref();
        let generation = plan.map(|p| p.generation);
        if generation == self.plan_generation {
            return;
        }
        self.plan_generation = generation;
        self.es.fill(false);
        if let Some(out) = plan.and_then(|p| p.output.as_ref()) {
            for pid in es_pids(&out.pmt, self.pids) {
                if !self.reserved[usize::from(pid & 0x1FFF)] {
                    self.es[usize::from(pid & 0x1FFF)] = true;
                }
            }
        }
    }

    fn insert(&mut self, batch: &mut TsBatch, now: Instant) {
        self.scs.ecm_due(now, |p| {
            let _ = batch.extend_from_packets(&p);
        });
        for feed in &mut self.emm {
            feed.refill(now, &self.stats);
            while let Some(p) = feed.pop() {
                if batch.extend_from_packets(&p).is_ok() {
                    self.stats.emm_packets.inc();
                }
            }
        }
        if let Some(cat) = &self.cat
            && self.cat_due.is_none_or(|d| d <= now)
        {
            for p in cat {
                let mut p = *p;
                let _ = set_cc(&mut p, self.cat_cc);
                self.cat_cc = (self.cat_cc + 1) & 0x0F;
                let _ = batch.extend_from_packets(&p);
            }
            self.cat_due = Some(now + CAT_INTERVAL);
        }
    }
}

impl PacketStage for ScrambleStage {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let now = ctx.now;
        self.last_now = Some(now);
        self.scs.advance(now);
        self.update_es(ctx);
        let reserved = &self.reserved;
        if batch.iter().any(|p| reserved[usize::from(pid_of(p))]) {
            batch.retain(|p| !reserved[usize::from(pid_of(p))]);
        }
        if let Some(scrambler) = self.scs.scrambler() {
            let es = &self.es;
            let s: gammity_csa::ScrambleStats = scrambler
                .scramble_packets_where(batch.packets_mut(), |p| es[usize::from(pid_of(p))]);
            self.stats.scrambled.add(s.scrambled as u64);
        }
        self.insert(batch, now);
    }

    fn next_wakeup(&self) -> Option<Instant> {
        let last = self.last_now?;
        let mut next = self.scs.next_due()?.min(last + IDLE_WAKEUP);
        if self.emm.iter().any(EmmFeed::has_backlog) {
            next = next.min(last + Duration::from_millis(20));
        }
        if let Some(d) = self.cat_due {
            next = next.min(d);
        }
        Some(next)
    }
}
