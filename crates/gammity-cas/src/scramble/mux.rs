//! DVB Simulcrypt on the services of a multiplex: the [`ServiceCa`] and [`MuxCa`] hooks of the
//! multiplexer core (`gammity_core::mux::ca`).
//!
//! - [`MuxServiceScramble`] (one per scrambled service) builds a [`ServiceCa`] around the same
//!   [`ServiceScs`] a scrambled stream uses: a [`ScramblerCore`](super::ScramblerCore) with one
//!   ECMG stream per CA system. It scrambles the elementary streams of the service's output
//!   PMT as their packets leave their slots and queues the ECM packets, which the core sends
//!   with SI priority. Its PMT hook puts one CA descriptor per CA system into the service's
//!   PMT. Every service has its own timeline and is fail-closed on its own (CAS-AD-9).
//! - [`MuxCaScramble`] (one per multiplex with EMMs) carries the CAT with one CA descriptor per
//!   CA system with an EMM generator, and the EMMs of those generators, once for the whole
//!   multiplex, each within its `max_kbps` and only in slots that would carry a null packet.
//!
//! The core counts time in 27 MHz ticks; the timeline works with [`Instant`]s. Both hooks map
//! ticks onto the instant of their first tick, so ECMs and crypto periods follow the slot
//! clock of the multiplex.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use gammity_config::model::ScramblePids;
use gammity_core::mux::clock::{Ticks, duration_from_ticks};
use gammity_core::mux::{MuxCa, MuxCaFactory, ServiceCa, ServiceCaFactory};
use gammity_core::stream::stages::PmtHook;
use gammity_ts::Pmt;
use gammity_ts::packet::{PID_CAT, TS_PACKET_SIZE, set_cc};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::core::{CwSource, OsRandom};
use super::psi::{CaSignal, cat_section, es_pids};
use super::scs::{EmmFeed, ServiceScs, packetize};
use super::stage::{CAT_INTERVAL, ScrambleSpec, ScrambleStats, SimulcryptPmtHook};
use crate::simulcrypt::EmmBlock;

/// Most ECM packets queued per service (they go out with SI priority, so this is never
/// reached in practice).
const ECM_QUEUE: usize = 1024;

/// Maps the ticks of the multiplex onto instants: the first tick seen is now.
#[derive(Debug, Default)]
struct TickClock {
    base: Option<(Instant, Ticks)>,
}

impl TickClock {
    fn at(&mut self, t: Ticks) -> Instant {
        let (i0, t0) = *self.base.get_or_insert_with(|| (Instant::now(), t));
        i0 + duration_from_ticks(t.saturating_sub(t0))
    }
}

type SourceFn = dyn Fn() -> Box<dyn CwSource> + Send + Sync;

/// The scrambling of one multiplex service; see the [module docs](self). EMMs of its CA
/// systems are ignored here (a multiplex carries them once, see [`MuxCaScramble`]).
pub struct MuxServiceScramble {
    spec: ScrambleSpec,
    stats: Arc<ScrambleStats>,
    source: Arc<SourceFn>,
}

impl fmt::Debug for MuxServiceScramble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MuxServiceScramble")
            .field("cp", &self.spec.cp)
            .field("cas", &self.spec.cas.len())
            .finish_non_exhaustive()
    }
}

impl MuxServiceScramble {
    /// Scrambling with control words from the OS CSPRNG.
    #[must_use]
    pub fn new(spec: ScrambleSpec, stats: Arc<ScrambleStats>) -> Self {
        Self::with_source(
            spec,
            stats,
            Arc::new(|| Box::new(OsRandom) as Box<dyn CwSource>),
        )
    }

    /// Scrambling with control words from `source` (tests).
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

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &Arc<ScrambleStats> {
        &self.stats
    }
}

impl ServiceCaFactory for MuxServiceScramble {
    fn build(&self) -> Box<dyn ServiceCa> {
        let mut reserved = Box::new([false; 0x2000]);
        for c in &self.spec.cas {
            reserved[usize::from(c.signal.ecm_pid & 0x1FFF)] = true;
        }
        Box::new(MuxServiceScrambler {
            scs: ServiceScs::new(&self.spec, Arc::clone(&self.stats), (self.source)()),
            pids: self.spec.pids,
            es: Box::new([false; 0x2000]),
            reserved,
            queue: VecDeque::new(),
            clock: TickClock::default(),
            stats: Arc::clone(&self.stats),
        })
    }

    fn pmt_hook(&self) -> Arc<dyn PmtHook> {
        Arc::new(SimulcryptPmtHook::new(
            self.spec.cas.iter().map(|c| c.signal.clone()).collect(),
        ))
    }
}

struct MuxServiceScrambler {
    scs: ServiceScs,
    pids: ScramblePids,
    es: Box<[bool; 0x2000]>,
    /// The ECM PIDs: never scrambled.
    reserved: Box<[bool; 0x2000]>,
    queue: VecDeque<[u8; TS_PACKET_SIZE]>,
    clock: TickClock,
    stats: Arc<ScrambleStats>,
}

impl fmt::Debug for MuxServiceScrambler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MuxServiceScrambler")
            .field("queued_ecm", &self.queue.len())
            .finish_non_exhaustive()
    }
}

fn pid_of(p: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([p[1], p[2]]) & 0x1FFF)
}

impl ServiceCa for MuxServiceScrambler {
    fn set_pmt(&mut self, pmt: Option<&Pmt>) {
        self.es.fill(false);
        if let Some(pmt) = pmt {
            for pid in es_pids(pmt, self.pids) {
                let i = usize::from(pid & 0x1FFF);
                if !self.reserved[i] {
                    self.es[i] = true;
                }
            }
        }
    }

    fn tick(&mut self, now: Ticks) {
        let now = self.clock.at(now);
        self.scs.advance(now);
        let queue = &mut self.queue;
        self.scs.ecm_due(now, |p| {
            if queue.len() >= ECM_QUEUE {
                queue.pop_front();
            }
            queue.push_back(p);
        });
    }

    fn scramble(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) {
        if !self.es[pid_of(packet)] {
            return;
        }
        if let Some(scrambler) = self.scs.scrambler() {
            let s = scrambler.scramble_packets(std::slice::from_mut(packet));
            self.stats.scrambled.add(s.scrambled as u64);
        }
    }

    fn next_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        match self.queue.pop_front() {
            Some(p) => {
                *packet = p;
                true
            }
            None => false,
        }
    }
}

/// The EMM generator of one CA system in a multiplex.
#[derive(Debug, Clone)]
pub struct MuxEmmCas {
    /// `cas[].id`.
    pub id: String,
    /// CAID, EMM PID and private data for the CAT (`signal.emm` is set).
    pub signal: CaSignal,
    /// The EMM blocks of its EMM generator.
    pub tx: broadcast::Sender<Arc<EmmBlock>>,
    /// Bitrate cap.
    pub max_kbps: u32,
}

/// The CAT and EMMs of a multiplex; see the [module docs](self).
#[derive(Debug)]
pub struct MuxCaScramble {
    cas: Vec<MuxEmmCas>,
    stats: Arc<ScrambleStats>,
}

impl MuxCaScramble {
    /// The EMMs of `cas` (at least one), counted in `stats` (`emm_packets`, `emm_dropped`).
    #[must_use]
    pub fn new(cas: Vec<MuxEmmCas>, stats: Arc<ScrambleStats>) -> Self {
        Self { cas, stats }
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &Arc<ScrambleStats> {
        &self.stats
    }
}

impl MuxCaFactory for MuxCaScramble {
    fn build(&self) -> Box<dyn MuxCa> {
        let signals: Vec<CaSignal> = self.cas.iter().map(|c| c.signal.clone()).collect();
        Box::new(MuxCaSource {
            feeds: self
                .cas
                .iter()
                .filter_map(|c| {
                    let (pid, _) = c.signal.emm.as_ref()?;
                    Some(EmmFeed::new(&c.tx, *pid, c.max_kbps))
                })
                .collect(),
            cat: cat_section(&signals, 0).map(|s| packetize(PID_CAT, &s, false)),
            cat_cc: 0,
            cat_due: None,
            queue: VecDeque::new(),
            rr: 0,
            clock: TickClock::default(),
            stats: Arc::clone(&self.stats),
        })
    }
}

struct MuxCaSource {
    feeds: Vec<EmmFeed>,
    cat: Option<Vec<[u8; TS_PACKET_SIZE]>>,
    cat_cc: u8,
    cat_due: Option<Instant>,
    /// CAT packets that are due.
    queue: VecDeque<[u8; TS_PACKET_SIZE]>,
    rr: usize,
    clock: TickClock,
    stats: Arc<ScrambleStats>,
}

impl fmt::Debug for MuxCaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MuxCaSource")
            .field("feeds", &self.feeds.len())
            .finish_non_exhaustive()
    }
}

impl MuxCa for MuxCaSource {
    fn tick(&mut self, now: Ticks) {
        let now = self.clock.at(now);
        for feed in &mut self.feeds {
            feed.refill(now, &self.stats);
        }
        if let Some(cat) = &self.cat
            && self.cat_due.is_none_or(|d| d <= now)
            && self.queue.is_empty()
        {
            for p in cat {
                let mut p = *p;
                let _ = set_cc(&mut p, self.cat_cc);
                self.cat_cc = (self.cat_cc + 1) & 0x0F;
                self.queue.push_back(p);
            }
            self.cat_due = Some(now + CAT_INTERVAL);
        }
    }

    fn next_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        match self.queue.pop_front() {
            Some(p) => {
                *packet = p;
                true
            }
            None => false,
        }
    }

    fn next_free_packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        let n = self.feeds.len();
        for k in 0..n {
            let i = (self.rr + k) % n;
            if let Some(p) = self.feeds.get_mut(i).and_then(EmmFeed::pop) {
                *packet = p;
                self.rr = (i + 1) % n;
                self.stats.emm_packets.inc();
                return true;
            }
        }
        false
    }
}
