//! [`ScramblerCore`]: the SCS timeline of one Simulcrypt service, as a pure state machine.
//!
//! The core owns the control words and the crypto periods; it does no I/O and has no clock of
//! its own (every call gets `now`), so tests drive it with a fake clock. Per crypto period `n`
//! (parity `n % 2`, even first) it:
//!
//! - generates the control word `CW_n` from an injectable [`CwSource`] (the OS CSPRNG in
//!   production) and keeps the ones the ECMG needs (`CW_per_msg` around `n`, `lead_CW` ahead);
//! - asks every CA system for the ECM of the current and the next period ([`Provision`], one
//!   period ahead), again after a reconnect or when an answer does not come;
//! - puts the ECM of a period on air at its start plus `delay_start` (or ahead of time when
//!   `delay_start` is negative) and keeps the last ECM on air while no newer one exists;
//! - switches to `CW_{n+1}` at the end of the period only when, for every CA system that ever
//!   had an ECM on air, an ECM carrying `CW_{n+1}` has been on air for a short guard time.
//!   Otherwise the period is extended: it never switches to a control word whose ECM is not in
//!   the broadcast. A CA system that goes down keeps its last ECM on air and the period extends
//!   until it is back (CAS-AD-9).
//!
//! Without any ECM the service is still scrambled with `CW_0`, a control word nobody knows
//! (fail-closed), unless every CA system is `fail: "open"`: then it is sent in clear until the
//! first ECM is on air. Several CA systems (Simulcrypt) share the same control words.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use gammity_csa::{Key, Parity};
use tokio::time::Instant;

use crate::simulcrypt::ecmg::{ChannelStatus, CpCw};

/// A source of control words.
pub trait CwSource: Send + 'static {
    /// The next control word.
    fn next_cw(&mut self) -> [u8; 8];
}

/// Control words from the operating system's CSPRNG, with the usual checksum bytes (48 bits of
/// entropy, what receivers expect).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsRandom;

impl CwSource for OsRandom {
    fn next_cw(&mut self) -> [u8; 8] {
        let mut cw = [0u8; 8];
        if getrandom::fill(&mut cw).is_err() {
            // No entropy: a fixed control word would be guessable, so fail loudly instead of
            // scrambling with it.
            tracing::error!("no random control word available from the operating system");
            panic!("getrandom failed: cannot generate control words");
        }
        gammity_csa::cw_checksum(cw)
    }
}

/// What a CA system's ECMG asked for, in the units the core works with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EcmParams {
    /// When an ECM goes on air, relative to the start of its crypto period.
    pub delay_start_ms: i64,
    /// Control words ahead of the current one in an ECM.
    pub lead_cw: u8,
    /// Control words per ECM.
    pub cw_per_msg: u8,
    /// Repetition period of the ECM.
    pub rep_period: Duration,
    /// Shortest crypto period.
    pub min_cp: Duration,
    /// ECMs come as TS packets (`true`) or sections.
    pub ts_packets: bool,
    /// Longest time the ECMG takes for an ECM.
    pub max_comp_time: Duration,
}

impl From<ChannelStatus> for EcmParams {
    fn from(s: ChannelStatus) -> Self {
        Self {
            delay_start_ms: i64::from(s.delay_start),
            lead_cw: s.lead_cw,
            cw_per_msg: s.cw_per_msg.max(1),
            rep_period: Duration::from_millis(u64::from(s.ecm_rep_period.max(10))),
            min_cp: s.min_cp(),
            ts_packets: s.ts_packets,
            max_comp_time: Duration::from_millis(u64::from(s.max_comp_time)),
        }
    }
}

impl EcmParams {
    /// The first crypto period whose control word is in the ECM of period `cp`.
    fn first(&self, cp: i64) -> i64 {
        cp + i64::from(self.lead_cw) + 1 - i64::from(self.cw_per_msg)
    }

    /// Whether the ECM of period `ecm` carries the control word of period `cw`.
    fn carries(&self, ecm: i64, cw: i64) -> bool {
        let first = self.first(ecm);
        (first..first + i64::from(self.cw_per_msg)).contains(&cw)
    }
}

/// One CA system of the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoreCas {
    /// `fail: "open"`.
    pub fail_open: bool,
}

/// A `CW_provision` the owner must send to CA system `cas`.
#[derive(Clone, PartialEq, Eq)]
pub struct Provision {
    /// Index of the CA system.
    pub cas: usize,
    /// `CP_number`.
    pub cp_number: u16,
    /// `CP_CW_combination`s.
    pub cws: Vec<CpCw>,
    /// `CP_duration` in units of 100 ms.
    pub cp_duration: u16,
}

impl fmt::Debug for Provision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Provision")
            .field("cas", &self.cas)
            .field("cp_number", &self.cp_number)
            .field("cws", &self.cws.len())
            .finish_non_exhaustive()
    }
}

/// An ECM as the ECMG returned it.
#[derive(Clone, PartialEq, Eq)]
pub struct Ecm {
    /// The crypto period it belongs to.
    pub cp: i64,
    /// TS packets (`true`) or sections.
    pub ts_packets: bool,
    /// The datagram.
    pub data: Vec<u8>,
}

impl fmt::Debug for Ecm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ecm(cp {}, {} bytes)", self.cp, self.data.len())
    }
}

#[derive(Debug, Default)]
struct CasState {
    spec: CoreCas,
    /// Present while the ECM stream is open.
    params: Option<EcmParams>,
    /// The last parameters seen (used while the stream is down).
    last_params: Option<EcmParams>,
    /// Crypto periods asked for, with the time of the request.
    asked: BTreeMap<i64, Instant>,
    /// ECMs received, by crypto period, with their arrival.
    ecms: BTreeMap<i64, (Instant, Ecm)>,
    /// The ECM on air and since when.
    on_air: Option<(Instant, i64)>,
    /// Bumped whenever the ECM on air changes.
    generation: u64,
}

/// The scrambling in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scrambling {
    /// Sent in clear (`fail: "open"` before the first ECM).
    Clear,
    /// Scrambled with this key and parity.
    Key(Key, Parity),
}

/// What the core reports for status and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoreCounters {
    /// Current crypto period.
    pub cp: u64,
    /// Crypto periods that were extended (at least once) because an ECM was missing.
    pub extended: u64,
    /// ECMs taken.
    pub ecms: u64,
    /// Provisions handed out.
    pub provisions: u64,
}

/// See the [module docs](self).
pub struct ScramblerCore {
    nominal_cp: Duration,
    source: Box<dyn CwSource>,
    cws: BTreeMap<i64, [u8; 8]>,
    cur: i64,
    cur_start: Instant,
    /// Whether the current period has been counted as extended.
    cur_extended: bool,
    cas: Vec<CasState>,
    scrambling: Scrambling,
    key_generation: u64,
    counters: CoreCounters,
}

impl fmt::Debug for ScramblerCore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScramblerCore")
            .field("cp", &self.cur)
            .field("cas", &self.cas.len())
            .field("clear", &matches!(self.scrambling, Scrambling::Clear))
            .finish_non_exhaustive()
    }
}

/// How often an unanswered `CW_provision` is repeated.
const ASK_AGAIN: Duration = Duration::from_secs(2);

impl ScramblerCore {
    /// A core with crypto period `cp` for the CA systems `cas`, starting at `now` with period
    /// 0.
    pub fn new(cp: Duration, cas: &[CoreCas], source: Box<dyn CwSource>, now: Instant) -> Self {
        let mut core = Self {
            nominal_cp: cp.max(Duration::from_millis(100)),
            source,
            cws: BTreeMap::new(),
            cur: 0,
            cur_start: now,
            cur_extended: false,
            cas: cas
                .iter()
                .map(|spec| CasState {
                    spec: *spec,
                    ..CasState::default()
                })
                .collect(),
            scrambling: Scrambling::Clear,
            key_generation: 0,
            counters: CoreCounters::default(),
        };
        let open = !core.cas.is_empty() && core.cas.iter().all(|c| c.spec.fail_open);
        if !open {
            core.set_key();
        }
        core
    }

    fn cw(&mut self, cp: i64) -> [u8; 8] {
        if let Some(cw) = self.cws.get(&cp) {
            return *cw;
        }
        let cw = self.source.next_cw();
        self.cws.insert(cp, cw);
        cw
    }

    fn set_key(&mut self) {
        let cw = self.cw(self.cur);
        let parity = if self.cur % 2 == 0 {
            Parity::Even
        } else {
            Parity::Odd
        };
        self.scrambling = Scrambling::Key(Key::new(cw), parity);
        self.key_generation += 1;
    }

    /// The crypto period in force: the nominal one, at least what every ECMG asks for.
    #[must_use]
    pub fn cp_duration(&self) -> Duration {
        self.cas
            .iter()
            .filter_map(|c| c.last_params.map(|p| p.min_cp))
            .fold(self.nominal_cp, Duration::max)
    }

    /// The ECM stream of CA system `cas` opened (`Some`, with its parameters) or went down
    /// (`None`). Opening asks again for the ECMs still missing.
    pub fn set_channel(&mut self, cas: usize, params: Option<EcmParams>) {
        if let Some(c) = self.cas.get_mut(cas) {
            c.params = params;
            if params.is_some() {
                c.last_params = params;
            }
            c.asked.clear();
        }
    }

    /// An ECM for `cp_number` from CA system `cas`. ECMs for crypto periods that are neither
    /// current nor next are ignored.
    pub fn on_ecm(&mut self, cas: usize, cp_number: u16, data: Vec<u8>, now: Instant) {
        let cur = self.cur;
        let Some(c) = self.cas.get_mut(cas) else {
            return;
        };
        let Some(cp) = (cur - 1..=cur + 1).find(|k| (*k as u16) == cp_number) else {
            return;
        };
        let ts_packets = c.params.or(c.last_params).is_some_and(|p| p.ts_packets);
        c.ecms.insert(
            cp,
            (
                now,
                Ecm {
                    cp,
                    ts_packets,
                    data,
                },
            ),
        );
        self.counters.ecms += 1;
    }

    /// The scrambling in force.
    #[must_use]
    pub fn scrambling(&self) -> &Scrambling {
        &self.scrambling
    }

    /// Bumped on every change of [`ScramblerCore::scrambling`].
    #[must_use]
    pub fn key_generation(&self) -> u64 {
        self.key_generation
    }

    /// The ECM on air for CA system `cas`, with a generation that changes with it.
    #[must_use]
    pub fn ecm_on_air(&self, cas: usize) -> Option<(&Ecm, u64)> {
        let c = self.cas.get(cas)?;
        let (_, cp) = c.on_air?;
        c.ecms.get(&cp).map(|(_, e)| (e, c.generation))
    }

    /// The ECM repetition period CA system `cas` asked for.
    #[must_use]
    pub fn rep_period(&self, cas: usize) -> Duration {
        self.cas
            .get(cas)
            .and_then(|c| c.last_params)
            .map_or(Duration::from_millis(100), |p| p.rep_period)
    }

    /// The counters.
    #[must_use]
    pub fn counters(&self) -> CoreCounters {
        CoreCounters {
            cp: self.cur.max(0) as u64,
            ..self.counters
        }
    }

    /// Whether CA system `cas` has an ECM on air.
    #[must_use]
    pub fn has_ecm(&self, cas: usize) -> bool {
        self.cas.get(cas).is_some_and(|c| c.on_air.is_some())
    }

    /// When the next crypto period is due (the core wants a [`ScramblerCore::poll`] then).
    #[must_use]
    pub fn next_due(&self) -> Instant {
        self.cur_start + self.cp_duration()
    }

    fn guard(&self) -> Duration {
        (self.cp_duration() / 4).min(Duration::from_secs(1))
    }

    /// Advances the timeline to `now`: puts due ECMs on air, switches the crypto period when it
    /// may, and returns the `CW_provision`s to send.
    pub fn poll(&mut self, now: Instant) -> Vec<Provision> {
        self.update_on_air(now);
        if now >= self.next_due() {
            if self.may_switch(now) {
                self.switch(now);
                self.update_on_air(now);
            } else if !self.cur_extended {
                self.cur_extended = true;
                self.counters.extended += 1;
            }
        }
        if matches!(self.scrambling, Scrambling::Clear)
            && self.cas.iter().any(|c| c.on_air.is_some())
        {
            // fail: open, until the first ECM is on air.
            self.set_key();
        }
        self.provisions(now)
    }

    fn update_on_air(&mut self, now: Instant) {
        let cur = self.cur;
        let cur_start = self.cur_start;
        let cp = self.cp_duration();
        for c in &mut self.cas {
            let delay = c.params.or(c.last_params).map_or(0, |p| p.delay_start_ms);
            let at = |start: Instant, recv: Instant| {
                let due = if delay >= 0 {
                    start + Duration::from_millis(delay as u64)
                } else {
                    start
                        .checked_sub(Duration::from_millis(delay.unsigned_abs()))
                        .unwrap_or(start)
                };
                due.max(recv)
            };
            let mut best: Option<i64> = None;
            for (k, (recv, _)) in &c.ecms {
                let due = if *k == cur + 1 {
                    if delay < 0 {
                        Some(at(cur_start + cp, *recv))
                    } else {
                        None
                    }
                } else if *k == cur {
                    Some(at(cur_start, *recv))
                } else if *k < cur {
                    Some(*recv)
                } else {
                    None
                };
                if due.is_some_and(|d| d <= now) {
                    best = Some(best.map_or(*k, |b| b.max(*k)));
                }
            }
            if let Some(k) = best
                && c.on_air.is_none_or(|(_, old)| k > old)
            {
                c.on_air = Some((now, k));
                c.generation += 1;
            }
        }
    }

    fn may_switch(&self, now: Instant) -> bool {
        let next = self.cur + 1;
        let guard = self.guard();
        let mut any = false;
        for c in &self.cas {
            let Some((since, ecm)) = c.on_air else {
                // A CA system that never had an ECM on air holds nothing back.
                continue;
            };
            any = true;
            let Some(p) = c.params.or(c.last_params) else {
                return false;
            };
            let carried = p.carries(ecm, next) && now.duration_since(since) >= guard;
            // An ECMG without lead control words (and no early ECM) relies on the ECM of the
            // next period going on air just after the switch: it must have arrived.
            let late_ok = p.lead_cw == 0 && p.delay_start_ms >= 0 && c.ecms.contains_key(&next);
            if !(carried || late_ok) {
                return false;
            }
        }
        any
    }

    fn switch(&mut self, now: Instant) {
        let planned = self.next_due();
        self.cur += 1;
        // Keep the cadence when the switch is on time; restart it after an extension.
        self.cur_start = if now.duration_since(planned) < self.cp_duration() / 4 {
            planned
        } else {
            now
        };
        self.cur_extended = false;
        let keep_from = self.cur - 2;
        self.cws.retain(|k, _| *k >= keep_from);
        for c in &mut self.cas {
            let on_air = c.on_air.map(|(_, k)| k);
            c.ecms
                .retain(|k, _| *k >= self.cur - 1 || Some(*k) == on_air);
            c.asked.retain(|k, _| *k >= self.cur);
        }
        if !matches!(self.scrambling, Scrambling::Clear) {
            self.set_key();
        }
    }

    fn provisions(&mut self, now: Instant) -> Vec<Provision> {
        let mut out = Vec::new();
        let cp_units = u16::try_from(self.cp_duration().as_millis() / 100).unwrap_or(u16::MAX);
        for i in 0..self.cas.len() {
            let Some(p) = self.cas[i].params else {
                continue;
            };
            for k in [self.cur, self.cur + 1] {
                let c = &self.cas[i];
                if c.ecms.contains_key(&k) {
                    continue;
                }
                let wait = ASK_AGAIN.max(p.max_comp_time * 4);
                if c.asked
                    .get(&k)
                    .is_some_and(|t| now.duration_since(*t) < wait)
                {
                    continue;
                }
                let first = p.first(k);
                let cws = (first..first + i64::from(p.cw_per_msg))
                    .map(|j| CpCw {
                        cp: j as u16,
                        cw: self.cw(j),
                    })
                    .collect();
                self.cas[i].asked.insert(k, now);
                self.counters.provisions += 1;
                out.push(Provision {
                    cas: i,
                    cp_number: k as u16,
                    cws,
                    cp_duration: cp_units,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Control word `n` of a test: every byte `n + 1`.
    #[derive(Debug, Default)]
    struct Counting(u8);

    impl CwSource for Counting {
        fn next_cw(&mut self) -> [u8; 8] {
            self.0 += 1;
            [self.0; 8]
        }
    }

    fn params(delay_start_ms: i64) -> EcmParams {
        EcmParams {
            delay_start_ms,
            lead_cw: 1,
            cw_per_msg: 2,
            rep_period: Duration::from_millis(100),
            min_cp: Duration::from_secs(1),
            ts_packets: false,
            max_comp_time: Duration::from_millis(100),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Answers every provision at once, like an ECMG with no computation time.
    fn answer(core: &mut ScramblerCore, ps: &[Provision], now: Instant) {
        for p in ps {
            core.on_ecm(p.cas, p.cp_number, vec![p.cp_number as u8], now);
        }
    }

    fn key_of(core: &ScramblerCore) -> Option<(Parity, Key)> {
        match core.scrambling() {
            Scrambling::Key(k, p) => Some((*p, k.clone())),
            Scrambling::Clear => None,
        }
    }

    #[test]
    fn normal_timeline_switches_every_period_and_provisions_ahead() {
        let t0 = Instant::now();
        let mut core = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default()],
            Box::new(Counting::default()),
            t0,
        );
        assert_eq!(key_of(&core).map(|k| k.0), Some(Parity::Even));
        core.set_channel(0, Some(params(0)));
        let ps = core.poll(t0);
        assert_eq!(
            ps.iter().map(|p| p.cp_number).collect::<Vec<_>>(),
            vec![0, 1],
            "current and next period"
        );
        assert_eq!(
            ps[0].cws.iter().map(|c| c.cp).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(ps[0].cws[0].cw, [1; 8]);
        assert_eq!(ps[0].cp_duration, 10);
        answer(&mut core, &ps, t0 + ms(10));
        assert!(core.poll(t0 + ms(20)).is_empty(), "nothing more to ask");
        assert_eq!(core.ecm_on_air(0).map(|(e, _)| e.cp), Some(0));
        let mut switches = 0;
        let mut t = t0 + ms(20);
        for _ in 0..1000 {
            t += ms(10);
            let before = core.counters().cp;
            let ps = core.poll(t);
            answer(&mut core, &ps, t);
            if core.counters().cp != before {
                switches += 1;
                let (parity, _) = key_of(&core).unwrap();
                let expect = if core.counters().cp.is_multiple_of(2) {
                    Parity::Even
                } else {
                    Parity::Odd
                };
                assert_eq!(parity, expect);
                // The ECM on air after the switch carries the new control word.
                let (ecm, _) = core.ecm_on_air(0).unwrap();
                assert!(params(0).carries(ecm.cp, core.cur));
            }
        }
        assert_eq!(switches, 10, "one switch per second over ten seconds");
        assert_eq!(core.counters().extended, 0);
    }

    #[test]
    fn a_late_ecm_extends_the_period_and_never_switches_without_it() {
        let t0 = Instant::now();
        let mut core = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default()],
            Box::new(Counting::default()),
            t0,
        );
        core.set_channel(0, Some(params(0)));
        let ps = core.poll(t0);
        // Only the ECM of period 0 comes (it carries CW_0 and CW_1).
        answer(&mut core, &ps[..1], t0);
        let mut t = t0;
        while t < t0 + ms(2500) {
            t += ms(10);
            let _ = core.poll(t);
        }
        // Period 1 may start (ECM 0 carries CW_1), period 2 needs ECM 1: extended.
        assert_eq!(core.counters().cp, 1);
        assert_eq!(core.counters().extended, 1);
        let (_, key1) = key_of(&core).unwrap();
        assert_eq!(key1, Key::new([2; 8]));
        // Asked again for period 1 (and 2) after the wait.
        let ps = core.poll(t + ASK_AGAIN);
        assert!(ps.iter().any(|p| p.cp_number == 1));
        answer(&mut core, &ps, t + ASK_AGAIN);
        // Not at once: the new ECM must be on air for the guard time first.
        let at = t + ASK_AGAIN;
        let _ = core.poll(at);
        assert_eq!(core.counters().cp, 1);
        let _ = core.poll(at + core.guard());
        assert_eq!(core.counters().cp, 2, "switches once the ECM is on air");
    }

    #[test]
    fn ecmg_outage_keeps_the_last_ecm_and_recovers() {
        let t0 = Instant::now();
        let mut core = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default()],
            Box::new(Counting::default()),
            t0,
        );
        core.set_channel(0, Some(params(0)));
        let mut t = t0;
        // Two healthy seconds.
        while t < t0 + ms(2050) {
            let ps = core.poll(t);
            answer(&mut core, &ps, t);
            t += ms(10);
        }
        assert_eq!(core.counters().cp, 2);
        core.set_channel(0, None);
        let (_, ecm_before) = core.ecm_on_air(0).map(|(e, g)| (e.cp, g)).unwrap();
        let _ = ecm_before;
        while t < t0 + ms(6000) {
            assert!(core.poll(t).is_empty(), "nothing is asked while down");
            t += ms(10);
        }
        // The ECM of period 3 had already come (one period ahead), so period 4 still starts
        // on it (it carries CW_4); period 5 needs ECM 4: extended.
        assert_eq!(core.counters().cp, 4);
        assert!(core.ecm_on_air(0).is_some(), "the last ECM stays on air");
        assert_eq!(core.counters().extended, 1);
        core.set_channel(0, Some(params(0)));
        let ps = core.poll(t);
        assert_eq!(
            ps.iter().map(|p| p.cp_number).collect::<Vec<_>>(),
            vec![4, 5]
        );
        answer(&mut core, &ps, t);
        let end = t + ms(3000);
        while t < end {
            let ps = core.poll(t);
            answer(&mut core, &ps, t);
            t += ms(10);
        }
        assert!(
            core.counters().cp >= 7,
            "back to normal: {:?}",
            core.counters()
        );
    }

    #[test]
    fn start_without_ecmg_is_closed_or_open() {
        let t0 = Instant::now();
        let mut closed = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas { fail_open: false }],
            Box::new(Counting::default()),
            t0,
        );
        let mut open = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas { fail_open: true }],
            Box::new(Counting::default()),
            t0,
        );
        for i in 0..500 {
            let t = t0 + ms(10 * i);
            assert!(closed.poll(t).is_empty());
            assert!(open.poll(t).is_empty());
        }
        assert!(
            matches!(closed.scrambling(), Scrambling::Key(_, Parity::Even)),
            "fail-closed: scrambled with a control word nobody knows"
        );
        assert_eq!(
            open.scrambling(),
            &Scrambling::Clear,
            "fail: open sends in clear"
        );
        assert_eq!(closed.counters().cp, 0);
        // The open one scrambles as soon as an ECM is on air.
        let t = t0 + ms(5000);
        open.set_channel(0, Some(params(0)));
        let ps = open.poll(t);
        answer(&mut open, &ps, t);
        let _ = open.poll(t + ms(1));
        assert!(matches!(open.scrambling(), Scrambling::Key(_, _)));
        assert!(open.has_ecm(0));
    }

    #[test]
    fn delay_start_moves_the_ecm_on_air() {
        let t0 = Instant::now();
        let mut core = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default()],
            Box::new(Counting::default()),
            t0,
        );
        core.set_channel(0, Some(params(200)));
        let ps = core.poll(t0);
        answer(&mut core, &ps, t0);
        let _ = core.poll(t0 + ms(100));
        assert!(core.ecm_on_air(0).is_none(), "delay_start 200 ms");
        let _ = core.poll(t0 + ms(200));
        assert_eq!(core.ecm_on_air(0).map(|(e, _)| e.cp), Some(0));
        // Period 1 at 1 s; its ECM at 1.2 s.
        let ps = core.poll(t0 + ms(1000));
        answer(&mut core, &ps, t0 + ms(1000));
        assert_eq!(core.counters().cp, 1);
        assert_eq!(core.ecm_on_air(0).map(|(e, _)| e.cp), Some(0));
        let _ = core.poll(t0 + ms(1200));
        assert_eq!(core.ecm_on_air(0).map(|(e, _)| e.cp), Some(1));

        // A negative delay puts the next ECM on air before the switch.
        let mut early = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default()],
            Box::new(Counting::default()),
            t0,
        );
        early.set_channel(0, Some(params(-300)));
        let ps = early.poll(t0);
        answer(&mut early, &ps, t0);
        let _ = early.poll(t0 + ms(600));
        assert_eq!(early.ecm_on_air(0).map(|(e, _)| e.cp), Some(0));
        let _ = early.poll(t0 + ms(700));
        assert_eq!(early.ecm_on_air(0).map(|(e, _)| e.cp), Some(1));
        assert_eq!(early.counters().cp, 0);
    }

    #[test]
    fn two_cas_share_the_control_words_and_both_hold_the_switch() {
        let t0 = Instant::now();
        let mut core = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default(), CoreCas::default()],
            Box::new(Counting::default()),
            t0,
        );
        core.set_channel(0, Some(params(0)));
        core.set_channel(1, Some(params(0)));
        let ps = core.poll(t0);
        assert_eq!(ps.len(), 4);
        let a: Vec<_> = ps.iter().filter(|p| p.cas == 0).collect();
        let b: Vec<_> = ps.iter().filter(|p| p.cas == 1).collect();
        assert_eq!(a[0].cws, b[0].cws, "same control words for both");
        answer(&mut core, &ps, t0);
        let mut t = t0;
        while t < t0 + ms(1500) {
            t += ms(10);
            let ps = core.poll(t);
            // Only CA system 0 answers from now on.
            let only: Vec<Provision> = ps.into_iter().filter(|p| p.cas == 0).collect();
            answer(&mut core, &only, t);
        }
        assert_eq!(core.counters().cp, 1);
        while t < t0 + ms(5000) {
            t += ms(10);
            let ps = core.poll(t);
            let only: Vec<Provision> = ps.into_iter().filter(|p| p.cas == 0).collect();
            answer(&mut core, &only, t);
        }
        // CA system 1 answered periods 0 and 1 at the start; ECM 1 carries CW_2, so period 2
        // starts, and period 3 needs an ECM it never sends: extended.
        assert_eq!(core.counters().cp, 2);
        assert_eq!(core.counters().extended, 1);
    }

    #[test]
    fn debug_hides_control_words() {
        let t0 = Instant::now();
        let mut core = ScramblerCore::new(
            Duration::from_secs(1),
            &[CoreCas::default()],
            Box::new(Counting(0x40)),
            t0,
        );
        core.set_channel(0, Some(params(0)));
        let ps = core.poll(t0);
        let text = format!("{core:?} {ps:?} {:?}", core.scrambling());
        assert!(!text.contains("65"), "{text}");
    }

    #[test]
    fn os_random_has_checksums() {
        let cw = OsRandom.next_cw();
        assert!(gammity_csa::has_valid_checksum(&cw));
        assert_ne!(OsRandom.next_cw(), cw);
    }
}
