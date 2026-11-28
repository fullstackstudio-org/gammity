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

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::ScramblePids;
use gammity_core::stats::Counter;
use gammity_core::stream::stages::PmtHook;
use gammity_core::{PacketStage, StageCtx, StageFactory, TsBatch};
use gammity_csa::Scrambler;
use gammity_ts::packet::{PID_CAT, TS_PACKET_SIZE, set_cc, set_pid};
use gammity_ts::{Pmt, SectionPacketizer};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::core::{CoreCas, CwSource, EcmParams, OsRandom, ScramblerCore, Scrambling};
use super::psi::{CaSignal, es_pids, set_pmt_ca_descriptors};
use crate::simulcrypt::{EcmgClient, EcmgStream, EmmBlock, StreamEvent};

/// Repetition interval of the CAT the stage sends.
pub const CAT_INTERVAL: Duration = Duration::from_millis(200);
/// Most EMM packets waiting per CA system; older ones are dropped beyond this.
const EMM_BACKLOG: usize = 4096;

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

struct Link {
    stream: EcmgStream,
    signal: CaSignal,
    access_criteria: Option<Vec<u8>>,
    ecm_cc: u8,
    ecm_packets: Vec<[u8; TS_PACKET_SIZE]>,
    ecm_generation: u64,
    ecm_due: Option<Instant>,
    emm: Option<EmmFeed>,
}

struct EmmFeed {
    rx: broadcast::Receiver<Arc<EmmBlock>>,
    pid: u16,
    cc: u8,
    backlog: VecDeque<[u8; TS_PACKET_SIZE]>,
    /// Bytes per second.
    rate: f64,
    /// Bytes that may be sent now.
    budget: f64,
    last: Option<Instant>,
}

/// See the [module docs](self).
pub struct ScrambleStage {
    links: Vec<Link>,
    core_cas: Vec<CoreCas>,
    cp: Duration,
    pids: ScramblePids,
    source: Option<Box<dyn CwSource>>,
    core: Option<ScramblerCore>,
    scrambler: Option<Scrambler>,
    key_generation: u64,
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
            .field("cas", &self.links.len())
            .field("core", &self.core)
            .finish_non_exhaustive()
    }
}

fn packetize(pid: u16, data: &[u8], ts_packets: bool) -> Vec<[u8; TS_PACKET_SIZE]> {
    let mut out = Vec::new();
    if ts_packets {
        for p in data.as_chunks::<TS_PACKET_SIZE>().0 {
            if p[0] == 0x47 {
                let mut p = *p;
                if set_pid(&mut p, pid).is_ok() {
                    out.push(p);
                }
            }
        }
        return out;
    }
    let Ok(packetizer) = SectionPacketizer::new(pid) else {
        return out;
    };
    let mut bytes = Vec::new();
    let mut rest = data;
    while rest.len() >= 3 && rest[0] != 0xFF {
        let Some(len) = gammity_ts::section::section_length(rest) else {
            break;
        };
        let total = len + 3;
        let Some(section) = rest.get(..total) else {
            break;
        };
        packetizer.packetize(section, 0, &mut bytes);
        rest = &rest[total..];
    }
    out.extend_from_slice(bytes.as_chunks::<TS_PACKET_SIZE>().0);
    out
}

fn pid_of(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[1], p[2]]) & 0x1FFF
}

impl ScrambleStage {
    fn new(spec: &ScrambleSpec, stats: Arc<ScrambleStats>, source: Box<dyn CwSource>) -> Self {
        let mut reserved = Box::new([false; 0x2000]);
        let mut links = Vec::new();
        let mut cat_signals = Vec::new();
        for c in &spec.cas {
            reserved[usize::from(c.signal.ecm_pid & 0x1FFF)] = true;
            let emm = match (&c.emm, &c.signal.emm) {
                (Some((tx, kbps)), Some((pid, _))) => {
                    reserved[usize::from(*pid & 0x1FFF)] = true;
                    let rate = f64::from(*kbps) * 1000.0 / 8.0;
                    Some(EmmFeed {
                        rx: tx.subscribe(),
                        pid: *pid,
                        cc: 0,
                        backlog: VecDeque::new(),
                        rate,
                        budget: 0.0,
                        last: None,
                    })
                }
                _ => None,
            };
            if emm.is_some() {
                cat_signals.push(c.signal.clone());
            }
            links.push(Link {
                stream: c.ecmg.stream(spec.cp),
                signal: c.signal.clone(),
                access_criteria: c.access_criteria.clone(),
                ecm_cc: 0,
                ecm_packets: Vec::new(),
                ecm_generation: 0,
                ecm_due: None,
                emm,
            });
        }
        let cat = super::psi::cat_section(&cat_signals, 0).map(|s| packetize(PID_CAT, &s, false));
        if cat.is_some() {
            reserved[usize::from(PID_CAT)] = true;
        }
        Self {
            core_cas: spec
                .cas
                .iter()
                .map(|c| CoreCas {
                    fail_open: c.fail_open,
                })
                .collect(),
            links,
            cp: spec.cp,
            pids: spec.pids,
            source: Some(source),
            core: None,
            scrambler: None,
            key_generation: 0,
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

    fn take_events(&mut self, now: Instant) {
        let Some(core) = self.core.as_mut() else {
            return;
        };
        for (i, link) in self.links.iter_mut().enumerate() {
            while let Some(ev) = link.stream.try_event() {
                match ev {
                    StreamEvent::Open(status) => core.set_channel(i, Some(EcmParams::from(status))),
                    StreamEvent::Down => core.set_channel(i, None),
                    StreamEvent::Ecm { cp, datagram } => {
                        self.stats.ecms.inc();
                        core.on_ecm(i, cp, datagram.0.clone(), now);
                    }
                }
            }
        }
    }

    fn drain_emm(feed: &mut EmmFeed, stats: &ScrambleStats) {
        loop {
            match feed.rx.try_recv() {
                Ok(block) => {
                    for p in packetize(feed.pid, &block.data.0, block.ts_packets) {
                        if feed.backlog.len() >= EMM_BACKLOG {
                            feed.backlog.pop_front();
                            stats.emm_dropped.inc();
                        }
                        feed.backlog.push_back(p);
                    }
                }
                Err(broadcast::error::TryRecvError::Lagged(n)) => stats.emm_dropped.add(n),
                Err(_) => break,
            }
        }
    }

    fn insert(&mut self, batch: &mut TsBatch, now: Instant) {
        let Some(core) = self.core.as_ref() else {
            return;
        };
        for (i, link) in self.links.iter_mut().enumerate() {
            if let Some((ecm, generation)) = core.ecm_on_air(i)
                && generation != link.ecm_generation
            {
                link.ecm_generation = generation;
                link.ecm_packets = packetize(link.signal.ecm_pid, &ecm.data, ecm.ts_packets);
                link.ecm_due = Some(now);
            }
            if !link.ecm_packets.is_empty() && link.ecm_due.is_some_and(|d| d <= now) {
                for p in &link.ecm_packets {
                    let mut p = *p;
                    let _ = set_cc(&mut p, link.ecm_cc);
                    link.ecm_cc = (link.ecm_cc + 1) & 0x0F;
                    if batch.extend_from_packets(&p).is_ok() {
                        self.stats.ecm_packets.inc();
                    }
                }
                link.ecm_due = Some(now + core.rep_period(i));
            }
            if let Some(feed) = link.emm.as_mut() {
                Self::drain_emm(feed, &self.stats);
                let elapsed = feed
                    .last
                    .map_or(Duration::ZERO, |l| now.saturating_duration_since(l));
                feed.last = Some(now);
                // At most one second of budget may pile up.
                feed.budget = (feed.budget + elapsed.as_secs_f64() * feed.rate).min(feed.rate);
                while feed.budget >= TS_PACKET_SIZE as f64 {
                    let Some(mut p) = feed.backlog.pop_front() else {
                        break;
                    };
                    feed.budget -= TS_PACKET_SIZE as f64;
                    let _ = set_cc(&mut p, feed.cc);
                    feed.cc = (feed.cc + 1) & 0x0F;
                    if batch.extend_from_packets(&p).is_ok() {
                        self.stats.emm_packets.inc();
                    }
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
        if self.core.is_none() {
            let source = self.source.take().unwrap_or_else(|| Box::new(OsRandom));
            self.core = Some(ScramblerCore::new(self.cp, &self.core_cas, source, now));
        }
        self.take_events(now);
        let Some(core) = self.core.as_mut() else {
            return;
        };
        for p in core.poll(now) {
            let link = &self.links[p.cas];
            if link.stream.provision(
                p.cp_number,
                p.cws,
                Some(p.cp_duration),
                link.access_criteria.clone(),
            ) {
                self.stats.provisions.inc();
            }
        }
        if core.key_generation() != self.key_generation {
            self.key_generation = core.key_generation();
            self.scrambler = match core.scrambling() {
                Scrambling::Clear => None,
                Scrambling::Key(key, parity) => Some(Scrambler::new(key.clone(), *parity)),
            };
        }
        let counters = core.counters();
        self.stats.cp.set(counters.cp);
        self.stats.extended.set(counters.extended);
        self.stats.clear.set(u64::from(self.scrambler.is_none()));
        self.stats
            .no_ecm
            .set(u64::from((0..self.links.len()).all(|i| !core.has_ecm(i))));

        self.update_es(ctx);
        let reserved = &self.reserved;
        if batch.iter().any(|p| reserved[usize::from(pid_of(p))]) {
            batch.retain(|p| !reserved[usize::from(pid_of(p))]);
        }
        if let Some(scrambler) = &self.scrambler {
            let es = &self.es;
            let s: gammity_csa::ScrambleStats = scrambler
                .scramble_packets_where(batch.packets_mut(), |p| es[usize::from(pid_of(p))]);
            self.stats.scrambled.add(s.scrambled as u64);
        }
        self.insert(batch, now);
    }

    fn next_wakeup(&self) -> Option<Instant> {
        let core = self.core.as_ref()?;
        let last = self.last_now?;
        let mut next = core.next_due().min(last + IDLE_WAKEUP);
        for l in &self.links {
            if let Some(d) = l.ecm_due
                && !l.ecm_packets.is_empty()
            {
                next = next.min(d);
            }
            if let Some(feed) = &l.emm
                && !feed.backlog.is_empty()
            {
                next = next.min(last + Duration::from_millis(20));
            }
        }
        if let Some(d) = self.cat_due {
            next = next.min(d);
        }
        Some(next)
    }
}
