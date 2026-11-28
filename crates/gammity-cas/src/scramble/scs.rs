//! The parts of the SCS that a scrambled stream ([`ScrambleStage`](super::ScrambleStage)) and a
//! scrambled multiplex service ([`mux`](super::mux)) share: [`ServiceScs`] (one
//! [`ScramblerCore`] with the ECMG streams of its CA systems and the ECM carousel per CA
//! system) and [`EmmFeed`] (the EMMs of one EMM generator within its bitrate cap).
//!
//! Nothing here locks or awaits: ECMs and channel changes are taken with `try_event`,
//! `CW_provision`s are queued without waiting, EMMs come from a broadcast receiver.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use gammity_csa::Scrambler;
use gammity_ts::SectionPacketizer;
use gammity_ts::packet::{TS_PACKET_SIZE, set_cc, set_pid};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::core::{CoreCas, CwSource, EcmParams, OsRandom, ScramblerCore, Scrambling};
use super::psi::CaSignal;
use super::stage::{ScrambleSpec, ScrambleStats};
use crate::simulcrypt::{EcmgStream, EmmBlock, StreamEvent};

/// Most EMM packets waiting per CA system; older ones are dropped beyond this.
pub(crate) const EMM_BACKLOG: usize = 4096;

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// TS packets of a datagram: TS packets as they come (PID set), or sections packetized.
pub(crate) fn packetize(pid: u16, data: &[u8], ts_packets: bool) -> Vec<[u8; TS_PACKET_SIZE]> {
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

struct EcmLink {
    stream: EcmgStream,
    signal: CaSignal,
    access_criteria: Option<Vec<u8>>,
    cc: u8,
    packets: Vec<[u8; TS_PACKET_SIZE]>,
    generation: u64,
    due: Option<Instant>,
}

/// The timeline, key and ECM carousel of one scrambled service.
pub(crate) struct ServiceScs {
    links: Vec<EcmLink>,
    core_cas: Vec<CoreCas>,
    cp: Duration,
    source: Option<Box<dyn CwSource>>,
    core: Option<ScramblerCore>,
    scrambler: Option<Scrambler>,
    key_generation: u64,
    stats: Arc<ScrambleStats>,
}

impl ServiceScs {
    /// Opens one ECMG stream per CA system of `spec`.
    pub(crate) fn new(
        spec: &ScrambleSpec,
        stats: Arc<ScrambleStats>,
        source: Box<dyn CwSource>,
    ) -> Self {
        Self {
            links: spec
                .cas
                .iter()
                .map(|c| EcmLink {
                    stream: c.ecmg.stream(spec.cp),
                    signal: c.signal.clone(),
                    access_criteria: c.access_criteria.clone(),
                    cc: 0,
                    packets: Vec::new(),
                    generation: 0,
                    due: None,
                })
                .collect(),
            core_cas: spec
                .cas
                .iter()
                .map(|c| CoreCas {
                    fail_open: c.fail_open,
                })
                .collect(),
            cp: spec.cp,
            source: Some(source),
            core: None,
            scrambler: None,
            key_generation: 0,
            stats,
        }
    }

    /// Advances the timeline to `now`: starts the core on the first call, takes ECMs and
    /// channel changes, sends the `CW_provision`s that are due, follows key changes and
    /// publishes the counters.
    pub(crate) fn advance(&mut self, now: Instant) {
        if self.core.is_none() {
            let source = self.source.take().unwrap_or_else(|| Box::new(OsRandom));
            self.core = Some(ScramblerCore::new(self.cp, &self.core_cas, source, now));
        }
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
            self.stats.last_cp_ms.set(unix_ms());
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
    }

    /// The scrambler with the key in force (`None`: send in clear, `fail: "open"`).
    pub(crate) fn scrambler(&self) -> Option<&Scrambler> {
        self.scrambler.as_ref()
    }

    /// Hands every ECM packet that is due at `now` to `emit` (continuity counter set): the ECM
    /// of each CA system again every `ECM_rep_period`, at once when a newer one went on air.
    pub(crate) fn ecm_due(&mut self, now: Instant, mut emit: impl FnMut([u8; TS_PACKET_SIZE])) {
        let Some(core) = self.core.as_ref() else {
            return;
        };
        for (i, link) in self.links.iter_mut().enumerate() {
            if let Some((ecm, generation)) = core.ecm_on_air(i)
                && generation != link.generation
            {
                link.generation = generation;
                link.packets = packetize(link.signal.ecm_pid, &ecm.data, ecm.ts_packets);
                link.due = Some(now);
            }
            if !link.packets.is_empty() && link.due.is_some_and(|d| d <= now) {
                for p in &link.packets {
                    let mut p = *p;
                    let _ = set_cc(&mut p, link.cc);
                    link.cc = (link.cc + 1) & 0x0F;
                    self.stats.ecm_packets.inc();
                    emit(p);
                }
                link.due = Some(now + core.rep_period(i));
            }
        }
    }

    /// When something is due next (crypto period boundary, provision or ECM repetition).
    pub(crate) fn next_due(&self) -> Option<Instant> {
        let core = self.core.as_ref()?;
        let mut next = core.next_due();
        for l in &self.links {
            if let Some(d) = l.due
                && !l.packets.is_empty()
            {
                next = next.min(d);
            }
        }
        Some(next)
    }
}

/// The EMMs of one EMM generator on one EMM PID, within a bitrate cap.
pub(crate) struct EmmFeed {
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

impl EmmFeed {
    /// A feed of the blocks of `tx` on `pid`, at most `kbps`.
    pub(crate) fn new(tx: &broadcast::Sender<Arc<EmmBlock>>, pid: u16, kbps: u32) -> Self {
        Self {
            rx: tx.subscribe(),
            pid,
            cc: 0,
            backlog: VecDeque::new(),
            rate: f64::from(kbps) * 1000.0 / 8.0,
            budget: 0.0,
            last: None,
        }
    }

    /// Takes the blocks that arrived and adds the budget earned since the last call (at most
    /// one second of it piles up).
    pub(crate) fn refill(&mut self, now: Instant, stats: &ScrambleStats) {
        loop {
            match self.rx.try_recv() {
                Ok(block) => {
                    for p in packetize(self.pid, &block.data.0, block.ts_packets) {
                        if self.backlog.len() >= EMM_BACKLOG {
                            self.backlog.pop_front();
                            stats.emm_dropped.inc();
                        }
                        self.backlog.push_back(p);
                    }
                }
                Err(broadcast::error::TryRecvError::Lagged(n)) => stats.emm_dropped.add(n),
                Err(_) => break,
            }
        }
        let elapsed = self
            .last
            .map_or(Duration::ZERO, |l| now.saturating_duration_since(l));
        self.last = Some(now);
        self.budget = (self.budget + elapsed.as_secs_f64() * self.rate).min(self.rate);
    }

    /// The next EMM packet the budget allows (continuity counter set).
    pub(crate) fn pop(&mut self) -> Option<[u8; TS_PACKET_SIZE]> {
        if self.budget < TS_PACKET_SIZE as f64 {
            return None;
        }
        let mut p = self.backlog.pop_front()?;
        self.budget -= TS_PACKET_SIZE as f64;
        let _ = set_cc(&mut p, self.cc);
        self.cc = (self.cc + 1) & 0x0F;
        Some(p)
    }

    /// Whether EMM packets are waiting.
    pub(crate) fn has_backlog(&self) -> bool {
        !self.backlog.is_empty()
    }
}
