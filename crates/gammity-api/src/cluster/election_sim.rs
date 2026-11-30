//! Deterministic simulation of the controller election ([`super::election`]): thousands of
//! seeded schedules with message loss, delay, duplication and reordering, node crashes and
//! restarts (only the term record survives, and sometimes not even that), failing writes of
//! the term record (sometimes after the new record reached the disk), suspended nodes,
//! partitions, wrong hints, `lease_ms` that differs between nodes and changes while they run,
//! changes of the candidate list, and clocks whose rates differ by up to 1 % (and whose
//! offsets differ arbitrarily).
//!
//! The hints come from a model of the heartbeat, as the driver computes them: every node
//! polls every other one once a second; a poll answers after a round trip, or fails after a
//! timeout. A node counts a peer as answering while its last poll answered, and the
//! controller a peer names while the lease that peer reported runs. Hints are therefore late
//! by up to a poll interval, as in the real cluster (only some chaos phases replace them with
//! random ones). The `lease_ms` the other candidates report narrows the quarantine of a node
//! that lost its record, as in the driver.
//!
//! Checked over every schedule:
//! - **safety**: two nodes are never controller at the same real time. A node's tenure runs
//!   from the event that made it controller to the real time its local validity ends (or it
//!   stepped down or crashed); whenever a node is controller, every other tenure must have
//!   ended. This is checked at every event of a node, so a holder that wakes up from a
//!   suspend believing in a validity that ended is caught as well;
//! - **liveness**: after the chaos, a majority of candidates is connected, alive and polls
//!   each other, and one of them is controller within `3 x lease_ms` (the longest of them),
//!   counted from the moment the messages still in flight from the chaos phase have arrived
//!   the quarantine of every member has ended, and so has the lease a member that restarted
//!   assumes for its last grant to another node.
//!
//! Two kinds of schedules must break safety, to show that the checks can fail: a holder
//! whose clock stops while it is suspended (the reason the driver uses `CLOCK_BOOTTIME`),
//! and candidate-list changes against the documented order.

#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    clippy::needless_range_loop,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::election::{
    Answer, Ask, Effect, Election, Hints, PeerHint, RESTART_PERMILLE, Refusal, Release, Settings,
    quarantine_bound,
};
use super::term::TermRecord;

/// A small deterministic generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }

    fn between(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }

    fn chance(&mut self, p: f64) -> bool {
        ((self.next() >> 11) as f64 / (1u64 << 53) as f64) < p
    }
}

/// The lease lengths the schedules use.
const LEASES: [u64; 3] = [1000, 3000, 5000];

/// Heartbeat poll interval and timeout (real ms), as in the driver.
const POLL_MS: u64 = 1000;
const POLL_TIMEOUT_MS: u64 = 900;

#[derive(Debug, Clone)]
enum Msg {
    Ask(Ask),
    Answer(Answer),
    Release(Release),
}

/// What a status document says about the election.
#[derive(Debug, Clone)]
struct Status {
    /// The controller the node names, with the lease it still gives it (ms).
    names: Option<(String, u64)>,
    lease_ms: u64,
}

#[derive(Debug, Clone)]
enum Event {
    Deliver {
        from: usize,
        to: usize,
        msg: Msg,
    },
    Tick,
    Poll {
        node: usize,
    },
    PollResult {
        node: usize,
        incarnation: u64,
        peer: usize,
        status: Option<Status>,
    },
}

#[derive(Debug, Clone, Copy)]
struct Tenure {
    term: u64,
    end: f64,
}

/// What node `i` knows about one peer from the heartbeat.
#[derive(Debug, Clone, Default)]
struct Obs {
    answered_once: bool,
    missed: u32,
    /// The controller the peer named and the local time (of the observer) its lease ends.
    names: Option<(String, u64)>,
    lease_ms: Option<u64>,
}

struct Node {
    id: String,
    settings: Settings,
    machine: Option<Election>,
    disk: TermRecord,
    /// Local ms per real ms.
    rate: f64,
    /// Local ms at real time 0.
    offset: f64,
    tenure: Option<Tenure>,
    /// End of the last tenure (real µs).
    last_end: Option<f64>,
    /// Suspended until this real time (µs): it neither runs nor answers.
    paused: Option<(u64, u64)>,
    /// Bumped at every restart; heartbeat results of an earlier process are dropped.
    incarnation: u64,
    hb: Vec<Obs>,
    /// Until when (real µs) a restarted node assumes the lease of its last grant to another
    /// node still runs (it grants nobody else before; liveness counts from there).
    assumed_until: f64,
}

impl Node {
    fn local(&self, real_us: u64) -> u64 {
        (real_us as f64 / 1000.0 * self.rate + self.offset) as u64
    }

    /// The real time (µs) at which the local clock reads `local_ms`.
    fn real_of(&self, local_ms: u64) -> f64 {
        (local_ms as f64 - self.offset) / self.rate * 1000.0
    }

    fn running(&self) -> bool {
        self.machine.is_some() && self.paused.is_none()
    }
}

/// The network of one phase.
#[derive(Debug, Clone, Copy)]
struct Net {
    loss: f64,
    dup: f64,
    min_delay_ms: u64,
    max_delay_ms: u64,
}

/// Which faults a schedule may use.
#[derive(Debug, Clone, Copy, Default)]
struct Faults {
    /// Chance that a write of the term record fails.
    write_fail: f64,
    /// Chance that a restart finds no term record.
    wipe: f64,
    /// Chance per tick and node of a suspend.
    pause: f64,
    /// A suspended node's clock stops (`CLOCK_MONOTONIC`) instead of running on
    /// (`CLOCK_BOOTTIME`).
    clock_stops: bool,
    /// Chance per tick of a `lease_ms` change of one node.
    lease_change: f64,
    /// Chance per tick that a running node crashes, and that a crashed one restarts.
    crash: f64,
    restart: f64,
}

struct Sim {
    rng: Rng,
    nodes: Vec<Node>,
    now_us: u64,
    seq: u64,
    queue: BinaryHeap<Reverse<(u64, u64, usize)>>,
    events: Vec<Option<Event>>,
    /// Group of each node; messages pass only within a group.
    group: Vec<u8>,
    net: Net,
    faults: Faults,
    /// Hints follow the heartbeat model (else they are random).
    accurate_hints: bool,
    /// Elections won (tenures started), to see that schedules do something.
    tenures: u64,
    /// Longest delay of a message sent so far.
    max_sent_delay_us: u64,
    /// Candidates stand whenever the voting rules allow (no back-off, no hints).
    eager: bool,
    /// Smallest gap seen between the end of one tenure and the start of the next one of
    /// another node, in µs.
    min_gap_us: f64,
    /// Overlapping tenures seen; with `strict` the first one panics.
    violations: u64,
    strict: bool,
    /// Writes that failed, records lost, suspends: to see that the faults happened.
    failed_writes: u64,
    wipes: u64,
    pauses: u64,
    trace: bool,
    /// Names the schedule (its seed) in failures.
    label: String,
}

impl Sim {
    /// `lists[i]` is the candidate list of node `i`, `leases[i]` its `lease_ms`; `fresh[i]`
    /// says whether it starts without a term record.
    fn new(seed: u64, lists: Vec<Vec<String>>, leases: Vec<u64>, fresh: Vec<bool>) -> Self {
        let n = lists.len();
        let mut rng = Rng(seed);
        let mut nodes = Vec::new();
        for i in 0..n {
            let id = format!("n{i}");
            let rate = 1.0 + (rng.below(2001) as f64 - 1000.0) / 100_000.0;
            let offset = rng.below(10_000_000) as f64;
            let settings = Settings::new(&id, lists[i].clone(), leases[i]);
            // A node that ran before has a record (here: it stood once, in term 0).
            let disk = if fresh[i] {
                TermRecord::default()
            } else {
                TermRecord {
                    term: 0,
                    granted_to: Some(id.clone()),
                    lease_ms: 0,
                }
            };
            let mut node = Node {
                id,
                settings: settings.clone(),
                machine: None,
                disk: disk.clone(),
                rate,
                offset,
                tenure: None,
                last_end: None,
                paused: None,
                incarnation: 0,
                hb: vec![Obs::default(); n],
                assumed_until: 0.0,
            };
            let seed = rng.next() ^ i as u64;
            node.machine = Some(Election::new(settings, disk, node.local(0), seed));
            nodes.push(node);
        }
        let mut sim = Self {
            rng,
            nodes,
            now_us: 0,
            seq: 0,
            queue: BinaryHeap::new(),
            events: Vec::new(),
            group: vec![0; n],
            net: Net {
                loss: 0.0,
                dup: 0.0,
                min_delay_ms: 1,
                max_delay_ms: 5,
            },
            faults: Faults::default(),
            accurate_hints: true,
            tenures: 0,
            max_sent_delay_us: 0,
            eager: false,
            min_gap_us: f64::INFINITY,
            violations: 0,
            strict: true,
            failed_writes: 0,
            wipes: 0,
            pauses: 0,
            trace: std::env::var_os("ELECTION_SIM_TRACE").is_some(),
            label: format!("seed {seed}"),
        };
        sim.schedule(0, Event::Tick);
        for i in 0..n {
            let phase = sim.rng.below(POLL_MS * 1000);
            sim.schedule(phase, Event::Poll { node: i });
        }
        sim
    }

    fn max_lease(&self) -> u64 {
        self.nodes
            .iter()
            .map(|n| n.settings.lease_ms)
            .max()
            .unwrap_or(1000)
    }

    fn schedule(&mut self, at_us: u64, event: Event) {
        self.seq += 1;
        self.events.push(Some(event));
        self.queue
            .push(Reverse((at_us, self.seq, self.events.len() - 1)));
    }

    fn set_eager(&mut self, eager: bool) {
        self.eager = eager;
        for node in &mut self.nodes {
            if let Some(m) = node.machine.as_mut() {
                m.set_eager(eager);
            }
        }
    }

    fn delay_us(&mut self) -> u64 {
        let d = self
            .rng
            .between(self.net.min_delay_ms * 1000, self.net.max_delay_ms * 1000);
        self.max_sent_delay_us = self.max_sent_delay_us.max(d);
        d
    }

    fn send(&mut self, from: usize, to: usize, msg: Msg) {
        if self.rng.chance(self.net.loss) {
            return;
        }
        let copies = if self.rng.chance(self.net.dup) { 2 } else { 1 };
        for _ in 0..copies {
            let at = self.now_us + self.delay_us();
            self.schedule(
                at,
                Event::Deliver {
                    from,
                    to,
                    msg: msg.clone(),
                },
            );
        }
    }

    fn index(&self, id: &str) -> usize {
        self.nodes.iter().position(|n| n.id == id).unwrap()
    }

    /// A write of `record` by node `i`; `false` when it failed. A failed write may still
    /// have put the record on disk (renamed, but the directory was not synced).
    fn write(&mut self, i: usize, record: &TermRecord) -> bool {
        if self.rng.chance(self.faults.write_fail) {
            self.failed_writes += 1;
            if self.rng.chance(0.5) {
                self.nodes[i].disk = record.clone();
            }
            return false;
        }
        self.nodes[i].disk = record.clone();
        true
    }

    /// Carries out effects of node `i` like the driver's `settle`: a record is written
    /// before anything after it; when that fails the round is aborted and only releases
    /// sent before it are kept.
    fn effects(&mut self, i: usize, effects: Vec<Effect>) {
        let mut out = Vec::new();
        for e in effects {
            match e {
                Effect::Persist(r) => {
                    if self.write(i, &r) {
                        if let Some(m) = self.nodes[i].machine.as_mut() {
                            m.persisted(&r);
                        }
                    } else {
                        let local = self.nodes[i].local(self.now_us);
                        if let Some(m) = self.nodes[i].machine.as_mut() {
                            m.abort(local);
                        }
                        out.retain(|e| matches!(e, Effect::Release { .. }));
                        break;
                    }
                }
                other => out.push(other),
            }
        }
        for e in out {
            match e {
                Effect::Ask { to, ask } => {
                    let to = self.index(&to);
                    self.send(i, to, Msg::Ask(ask));
                }
                Effect::Release { to, release } => {
                    let to = self.index(&to);
                    self.send(i, to, Msg::Release(release));
                }
                Effect::Persist(_) => {}
            }
        }
    }

    /// The election part of node `j`'s status document now: the controller it names first
    /// hand (itself, or a confirmed lease holder), else a peer that claims itself.
    fn status(&self, j: usize) -> Status {
        let node = &self.nodes[j];
        let local = node.local(self.now_us);
        let first_hand = node.machine.as_ref().and_then(|m| {
            m.snapshot(local)
                .controller
                .map(|(id, _, until)| (id, until.saturating_sub(local)))
        });
        let claimed = || {
            node.hb.iter().enumerate().find_map(|(k, o)| {
                let (id, until) = o.names.as_ref()?;
                (o.answered_once && *id == self.nodes[k].id && *until > local)
                    .then(|| (id.clone(), until - local))
            })
        };
        Status {
            names: first_hand.or_else(claimed),
            lease_ms: node.settings.lease_ms,
        }
    }

    /// A heartbeat round of node `i`.
    fn poll(&mut self, i: usize) {
        self.schedule(self.now_us + POLL_MS * 1000, Event::Poll { node: i });
        if !self.nodes[i].running() {
            return;
        }
        let incarnation = self.nodes[i].incarnation;
        for j in 0..self.nodes.len() {
            if j == i {
                continue;
            }
            let reachable = self.group[i] == self.group[j] && self.nodes[j].running();
            let answered = reachable && !self.rng.chance(self.net.loss);
            let rtt = self.delay_us() + self.delay_us();
            let (at, status) = if answered && rtt <= POLL_TIMEOUT_MS * 1000 {
                (self.now_us + rtt, Some(self.status(j)))
            } else if self.nodes[j].machine.is_none() && self.group[i] == self.group[j] {
                // Nothing listens: refused at once.
                (self.now_us + 1000, None)
            } else {
                (self.now_us + POLL_TIMEOUT_MS * 1000, None)
            };
            self.schedule(
                at,
                Event::PollResult {
                    node: i,
                    incarnation,
                    peer: j,
                    status,
                },
            );
        }
    }

    fn poll_result(&mut self, i: usize, incarnation: u64, j: usize, status: Option<Status>) {
        if !self.nodes[i].running() || self.nodes[i].incarnation != incarnation {
            return;
        }
        let local = self.nodes[i].local(self.now_us);
        let o = &mut self.nodes[i].hb[j];
        match status {
            Some(s) => {
                o.answered_once = true;
                o.missed = 0;
                o.names = s.names.map(|(id, left)| (id, local + left));
                o.lease_ms = Some(s.lease_ms);
            }
            None => o.missed += 1,
        }
    }

    fn hints(&mut self, i: usize) -> Hints {
        if !self.accurate_hints {
            return Hints {
                majority_reachable: self.rng.chance(0.8),
                controller_seen: self.rng.chance(0.2),
            };
        }
        let node = &self.nodes[i];
        let local = node.local(self.now_us);
        Hints::from_peers(
            &node.settings,
            self.nodes
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(j, peer)| {
                    let o = &node.hb[j];
                    PeerHint {
                        id: peer.id.as_str(),
                        answering: o.answered_once && o.missed == 0,
                        names: o
                            .names
                            .as_ref()
                            .filter(|(_, until)| *until > local)
                            .map(|(id, _)| id.as_str()),
                    }
                }),
        )
    }

    /// The quarantine bound of node `i` from what its heartbeat heard (always truthful: it
    /// is what the peers' own configs say).
    fn bound(&self, i: usize) -> u64 {
        let node = &self.nodes[i];
        quarantine_bound(&node.settings, |id| node.hb[self.index(id)].lease_ms)
    }

    /// Updates the tenure of node `i` after something happened to it, and checks safety.
    fn observe(&mut self, i: usize) {
        let now = self.now_us as f64;
        let state = self.nodes[i]
            .machine
            .as_ref()
            .filter(|_| self.nodes[i].paused.is_none())
            .and_then(|m| m.controller_until(self.nodes[i].local(self.now_us)));
        let node = &self.nodes[i];
        let Some((term, until)) = state else {
            if let Some(t) = node.tenure {
                // Stepped down (or its validity ran out): the tenure ended now at the latest.
                self.nodes[i].last_end = Some(t.end.min(now));
                self.nodes[i].tenure = None;
            }
            return;
        };
        let end = node.real_of(until);
        let new = node.tenure.is_none_or(|t| t.term != term);
        for (j, other) in self.nodes.iter().enumerate() {
            if j == i {
                continue;
            }
            if new && let Some(end) = other.tenure.map(|o| o.end).or(other.last_end) {
                self.min_gap_us = self.min_gap_us.min(now - end);
            }
            if let Some(o) = other.tenure
                && o.end > now
            {
                self.violations += 1;
                assert!(
                    !self.strict,
                    "{}: split brain: {} is controller in term {term} at {now:.0} µs while {} \
                     is controller in term {} until {:.0} µs",
                    self.label, self.nodes[i].id, other.id, o.term, o.end
                );
            }
        }
        if new {
            if self.trace {
                eprintln!("{now:>12.0} {} controller term {term}", self.nodes[i].id);
            }
            self.tenures += 1;
            if let Some(old) = self.nodes[i].tenure {
                self.nodes[i].last_end = Some(old.end.min(now));
            }
        }
        self.nodes[i].tenure = Some(Tenure { term, end });
    }

    fn crash(&mut self, i: usize) {
        let now = self.now_us as f64;
        self.nodes[i].machine = None;
        self.nodes[i].paused = None;
        if let Some(t) = self.nodes[i].tenure.take() {
            self.nodes[i].last_end = Some(t.end.min(now));
        }
    }

    fn restart(&mut self, i: usize) {
        if self.nodes[i].machine.is_some() {
            return;
        }
        if self.rng.chance(self.faults.wipe) {
            self.wipes += 1;
            self.nodes[i].disk = TermRecord::default();
        }
        let n = self.nodes.len();
        let node = &mut self.nodes[i];
        node.incarnation += 1;
        node.hb = vec![Obs::default(); n];
        let local = node.local(self.now_us);
        let seed = self.rng.next();
        let mut machine = Election::new(
            self.nodes[i].settings.clone(),
            self.nodes[i].disk.clone(),
            local,
            seed,
        );
        machine.set_eager(self.eager);
        self.nodes[i].machine = Some(machine);
        let node = &mut self.nodes[i];
        if node.disk.granted_to.as_ref().is_some_and(|g| *g != node.id) {
            let ms = node.disk.lease_ms.max(node.settings.lease_ms) * RESTART_PERMILLE / 1000;
            node.assumed_until = node.real_of(local + ms);
        }
    }

    /// Node `i` gets new settings (a config change); a stopped node starts with them.
    fn reconfigure(&mut self, i: usize, settings: Settings) {
        self.nodes[i].settings = settings.clone();
        let local = self.nodes[i].local(self.now_us);
        if self.nodes[i].paused.is_some() {
            // Applied when it wakes up (the next tick reconfigures it).
            return;
        }
        let fx = match self.nodes[i].machine.as_mut() {
            Some(m) => m.reconfigure(local, settings),
            None => return,
        };
        self.effects(i, fx);
        self.observe(i);
    }

    fn pause(&mut self, i: usize) {
        if !self.nodes[i].running() {
            return;
        }
        let lease = self.nodes[i].settings.lease_ms;
        let ms = self.rng.between(lease / 2, lease * 3);
        self.nodes[i].paused = Some((self.now_us, self.now_us + ms * 1000));
        self.pauses += 1;
    }

    fn wake(&mut self, i: usize) {
        let Some((from, _)) = self.nodes[i].paused.take() else {
            return;
        };
        if self.faults.clock_stops {
            // The local clock did not move while the node slept.
            let slept_ms = (self.now_us - from) as f64 / 1000.0;
            self.nodes[i].offset -= slept_ms * self.nodes[i].rate;
        }
        // The heartbeat results of before the suspend are stale.
        for o in &mut self.nodes[i].hb {
            o.missed = o.missed.max(1);
        }
        let settings = self.nodes[i].settings.clone();
        let local = self.nodes[i].local(self.now_us);
        if let Some(m) = self.nodes[i].machine.as_mut() {
            let fx = m.reconfigure(local, settings);
            self.effects(i, fx);
        }
        self.observe(i);
    }

    /// Runs until real time `until_us`.
    fn run_until(&mut self, until_us: u64, chaos: bool) {
        let tick_us = (self.max_lease() * 1000 / 60).max(1000);
        while let Some(Reverse((at, _, slot))) = self.queue.peek().copied() {
            if at > until_us {
                break;
            }
            self.queue.pop();
            self.now_us = at;
            let Some(event) = self.events[slot].take() else {
                continue;
            };
            match event {
                Event::Tick => {
                    if chaos {
                        self.chaos_step();
                    }
                    for i in 0..self.nodes.len() {
                        if self.nodes[i]
                            .paused
                            .is_some_and(|(_, end)| end <= self.now_us)
                        {
                            self.wake(i);
                        }
                        if !self.nodes[i].running() {
                            continue;
                        }
                        let local = self.nodes[i].local(self.now_us);
                        let hints = self.hints(i);
                        let bound = self.bound(i);
                        let m = self.nodes[i].machine.as_mut().unwrap();
                        m.narrow_quarantine(bound);
                        let fx = m.tick(local, hints);
                        self.effects(i, fx);
                        self.observe(i);
                    }
                    self.schedule(self.now_us + tick_us, Event::Tick);
                }
                Event::Poll { node } => self.poll(node),
                Event::PollResult {
                    node,
                    incarnation,
                    peer,
                    status,
                } => self.poll_result(node, incarnation, peer, status),
                Event::Deliver { from, to, msg } => self.deliver(from, to, msg),
            }
        }
        self.now_us = until_us;
    }

    fn deliver(&mut self, from: usize, to: usize, msg: Msg) {
        if self.group[from] != self.group[to] || !self.nodes[to].running() {
            return;
        }
        let local = self.nodes[to].local(self.now_us);
        let from_id = self.nodes[from].id.clone();
        match msg {
            Msg::Ask(ask) => {
                let m = self.nodes[to].machine.as_mut().unwrap();
                let before = m.clone();
                let (mut answer, persist) = m.on_ask(local, &ask);
                if let Some(r) = persist {
                    if self.write(to, &r) {
                        self.nodes[to].machine.as_mut().unwrap().persisted(&r);
                    } else {
                        // As the driver: put the machine back, refuse with `storage`.
                        let m = self.nodes[to].machine.insert(before);
                        answer =
                            Answer::refused(m.record().term, ask.round, Refusal::Storage, None);
                    }
                }
                if self.trace {
                    eprintln!(
                        "{:>12} {} -> {} {:?} t{} r{}: {} {:?} {:?}",
                        self.now_us,
                        ask.candidate,
                        self.nodes[to].id,
                        ask.kind,
                        ask.term,
                        ask.round,
                        answer.granted,
                        answer.reason,
                        answer.holder
                    );
                }
                self.send(to, from, Msg::Answer(answer));
            }
            Msg::Answer(answer) => {
                let m = self.nodes[to].machine.as_mut().unwrap();
                let fx = m.on_answer(local, &from_id, &answer);
                self.effects(to, fx);
            }
            Msg::Release(r) => self.nodes[to].machine.as_mut().unwrap().on_release(&r),
        }
        self.observe(to);
    }

    /// Random faults between ticks.
    fn chaos_step(&mut self) {
        let n = self.nodes.len();
        // Partitions change now and then.
        if self.rng.chance(0.01) {
            let groups = self.rng.between(1, 3) as u8;
            for g in &mut self.group {
                *g = self.rng.below(u64::from(groups)) as u8;
            }
        }
        // Crashes, restarts and suspends.
        for i in 0..n {
            if self.nodes[i].machine.is_some() {
                if self.rng.chance(self.faults.crash) {
                    self.crash(i);
                } else if self.rng.chance(self.faults.pause) {
                    self.pause(i);
                }
            } else if self.rng.chance(self.faults.restart) {
                self.restart(i);
            }
        }
        // A node gets another lease_ms.
        if self.rng.chance(self.faults.lease_change) {
            let i = self.rng.below(n as u64) as usize;
            let lease = LEASES[self.rng.below(3) as usize];
            let s = &self.nodes[i].settings;
            let settings = Settings::new(&s.id, s.candidates.clone(), lease);
            self.reconfigure(i, settings);
        }
        // The network itself changes.
        if self.rng.chance(0.01) {
            self.net.loss = self.rng.below(40) as f64 / 100.0;
            self.net.dup = self.rng.below(20) as f64 / 100.0;
        }
        if self.rng.chance(0.005) {
            self.accurate_hints = !self.accurate_hints;
        }
        if self.rng.chance(0.005) {
            self.set_eager(!self.eager);
        }
    }

    /// The stable phase: `members` are connected, alive, awake and polled honestly; one of
    /// them must be controller within 3 leases of `drained` (and of the end of their
    /// quarantines). `what` names the schedule in failures.
    fn stable(&mut self, members: &[usize], drained_after_us: u64, what: &str) {
        let n = self.nodes.len();
        for i in 0..n {
            self.group[i] = if members.contains(&i) { 0 } else { 1 + i as u8 };
        }
        for &i in members {
            self.wake(i);
            self.restart(i);
        }
        self.faults = Faults::default();
        self.net = Net {
            loss: 0.0,
            dup: 0.0,
            min_delay_ms: 1,
            max_delay_ms: 20,
        };
        self.accurate_hints = true;
        self.set_eager(false);
        let lease_us = self.max_lease() * 1000;
        let stable = self.now_us;
        let drained = stable + drained_after_us;
        let step = lease_us / 60;
        let mut elected = None;
        // The real time each member's quarantine ends (it only ever moves earlier).
        let mut quarantine_end = vec![0.0f64; n];
        loop {
            for &i in members {
                let node = &self.nodes[i];
                if let Some(u) = node
                    .machine
                    .as_ref()
                    .and_then(|m| m.quarantine_until(node.local(self.now_us)))
                {
                    quarantine_end[i] = node.real_of(u);
                }
            }
            let start = members
                .iter()
                .map(|&i| quarantine_end[i].max(self.nodes[i].assumed_until))
                .fold(drained as f64, f64::max);
            let deadline = start as u64 + 3 * lease_us;
            if self.now_us >= deadline + 2 * lease_us {
                let at = elected.unwrap_or_else(|| {
                    panic!(
                        "{what}: no controller among {members:?} within 3 leases of the stable \
                         phase (stable at {stable} µs, deadline {deadline} µs)"
                    )
                });
                assert!(
                    at <= deadline.max(stable),
                    "{what}: elected only at {at} µs, {:.2} leases after the stable phase began \
                     (drained at {drained} µs, quarantines and assumed leases over at {start:.0} µs)",
                    (at as f64 - start).max(0.0) / lease_us as f64
                );
                return;
            }
            let next = self.now_us + step;
            self.run_until(next, false);
            let now = self.now_us;
            if elected.is_none()
                && members.iter().any(|&i| {
                    self.nodes[i]
                        .machine
                        .as_ref()
                        .is_some_and(|m| m.controller_until(self.nodes[i].local(now)).is_some())
                })
            {
                elected = Some(now);
            }
        }
    }
}

fn ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("n{i}")).collect()
}

/// One schedule: chaos, then a stable phase in which a random majority must elect.
fn schedule(seed: u64, n: usize) -> Sim {
    schedule_with(seed, n, |_| {})
}

/// [`schedule`] with the faults of the chaos phase adjusted by `tweak`.
fn schedule_with(seed: u64, n: usize, tweak: impl Fn(&mut Faults)) -> Sim {
    let mut rng = Rng(seed ^ 0xA5A5_5A5A);
    let common = LEASES[rng.below(3) as usize];
    // Sometimes every node has its own lease_ms.
    let differ = rng.chance(0.3);
    let leases = (0..n)
        .map(|_| {
            if differ {
                LEASES[rng.below(3) as usize]
            } else {
                common
            }
        })
        .collect();
    let fresh = (0..n).map(|_| rng.chance(0.3)).collect();
    let mut sim = Sim::new(seed, vec![ids(n); n], leases, fresh);
    let lease_ms = sim.max_lease();
    // Chaos: delays up to a lease (and sometimes far beyond, to test stale messages).
    let max_delay_ms = if rng.chance(0.2) {
        lease_ms * 3
    } else {
        rng.between(1, lease_ms / 2)
    };
    sim.net = Net {
        loss: rng.below(30) as f64 / 100.0,
        dup: rng.below(15) as f64 / 100.0,
        min_delay_ms: 1,
        max_delay_ms,
    };
    sim.faults = Faults {
        write_fail: if rng.chance(0.3) {
            rng.below(30) as f64 / 100.0
        } else {
            0.0
        },
        wipe: if rng.chance(0.3) { 0.3 } else { 0.0 },
        pause: if rng.chance(0.3) { 0.002 } else { 0.0 },
        clock_stops: false,
        lease_change: if rng.chance(0.2) { 0.003 } else { 0.0 },
        crash: 0.002,
        restart: 0.02,
    };
    tweak(&mut sim.faults);
    sim.accurate_hints = rng.chance(0.5);
    sim.set_eager(rng.chance(0.5));
    let chaos_us = rng.between(0, 15) * lease_ms * 1000;
    sim.run_until(chaos_us, true);

    // Stable: a random majority (or more) is connected, alive and told the truth.
    let size = rng.between((n / 2 + 1) as u64, n as u64) as usize;
    let mut members: Vec<usize> = (0..n).collect();
    for k in (1..n).rev() {
        members.swap(k, rng.below(k as u64 + 1) as usize);
    }
    members.truncate(size);
    // Messages of the chaos phase may still arrive (within the majority) until then.
    let drained = if chaos_us == 0 {
        0
    } else {
        sim.max_sent_delay_us
    };
    sim.stable(
        &members,
        drained,
        &format!("seed {seed}, {n} candidates, lease {lease_ms} ms"),
    );
    sim
}

/// Runs `count` schedules from `first_seed` for `n` candidates.
fn run(first_seed: u64, count: u64, n: usize) {
    if let Some(only) = only() {
        schedule(only, n);
        return;
    }
    let mut tenures = 0;
    let mut min_gap = f64::INFINITY;
    let (mut writes, mut wipes, mut pauses) = (0, 0, 0);
    for seed in first_seed..first_seed + count {
        let sim = schedule(seed, n);
        tenures += sim.tenures;
        min_gap = min_gap.min(sim.min_gap_us / (sim.max_lease() * 1000) as f64);
        writes += sim.failed_writes;
        wipes += sim.wipes;
        pauses += sim.pauses;
    }
    eprintln!(
        "{count} schedules with {n} candidates (seeds {first_seed}..): {tenures} tenures, \
         smallest gap between two tenures of different nodes {min_gap:.3} leases, \
         {writes} failed writes, {wipes} lost records, {pauses} suspends"
    );
    assert!(
        tenures >= count,
        "the schedules elected too rarely: {tenures}"
    );
    if count >= 100 && n > 1 {
        assert!(
            writes > 0 && wipes > 0 && pauses > 0,
            "faults never happened"
        );
    }
}

/// A single seed to replay (`ELECTION_SIM_ONLY`, the seed a failure names).
fn only() -> Option<u64> {
    std::env::var("ELECTION_SIM_ONLY").ok()?.parse().ok()
}

/// Seeds can be shifted (`ELECTION_SIM_SEED`) and the count raised
/// (`ELECTION_SIM_SCHEDULES`) to search further.
fn params(default_count: u64) -> (u64, u64) {
    let seed = std::env::var("ELECTION_SIM_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let count = std::env::var("ELECTION_SIM_SCHEDULES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default_count);
    (seed, count)
}

/// Disks that fail often, with nodes that crash and come back quickly: the conditions under
/// which a grant that was answered `storage` but kept in memory (and renewed from memory)
/// would be forgotten by a restart while its holder is still controller.
#[test]
fn failing_disk_schedules() {
    let tweak = |f: &mut Faults| {
        f.write_fail = 0.5;
        f.crash = 0.01;
        f.restart = 0.3;
        f.wipe = 0.0;
    };
    if let Some(only) = only() {
        schedule_with(only, 3, tweak);
        return;
    }
    let (seed, count) = params(8000);
    for s in seed..seed + count {
        schedule_with(s * 5_000_011, 3, tweak);
    }
}

#[test]
fn one_candidate_schedules() {
    let (seed, count) = params(300);
    run(seed, count, 1);
}

#[test]
fn three_candidate_schedules() {
    let (seed, count) = params(1500);
    run(seed * 1_000_003, count, 3);
}

#[test]
fn five_candidate_schedules() {
    let (seed, count) = params(1200);
    run(seed * 2_000_003, count, 5);
}

/// Candidate-list changes: three candidates become five (`grow`) or five become three, the
/// nodes switching one by one at random moments, under chaos. Returns the overlapping
/// tenures seen (the run panics on the first one when `strict`).
fn list_change(seed: u64, grow: bool, documented: bool, strict: bool) -> u64 {
    let mut rng = Rng(seed ^ 0x5EED_0F11);
    let small: Vec<String> = ids(3);
    let big: Vec<String> = ids(5);
    let (from, to) = if grow { (&small, &big) } else { (&big, &small) };
    let lease = LEASES[rng.below(3) as usize];
    let fresh = vec![false; 5];
    let mut sim = Sim::new(seed, vec![from.clone(); 5], vec![lease; 5], fresh);
    sim.strict = strict;
    sim.net = Net {
        loss: rng.below(20) as f64 / 100.0,
        dup: rng.below(10) as f64 / 100.0,
        min_delay_ms: 1,
        max_delay_ms: rng.between(1, lease / 4),
    };
    sim.faults = Faults {
        write_fail: 0.02,
        ..Faults::default()
    };
    sim.set_eager(rng.chance(0.5));
    // The documented order: first the nodes that stop being candidates, then the
    // candidates that stay, one at a time, last the new candidates.
    let leaving: Vec<usize> = (0..5)
        .filter(|i| from.contains(&ids(5)[*i]) && !to.contains(&ids(5)[*i]))
        .collect();
    let staying: Vec<usize> = (0..5)
        .filter(|i| from.contains(&ids(5)[*i]) && to.contains(&ids(5)[*i]))
        .collect();
    let joining: Vec<usize> = (0..5)
        .filter(|i| !from.contains(&ids(5)[*i]) && to.contains(&ids(5)[*i]))
        .collect();
    let mut order: Vec<usize> = leaving
        .iter()
        .chain(&staying)
        .chain(&joining)
        .copied()
        .collect();
    if !documented {
        order.reverse();
    }
    let mut now = rng.between(1, 4) * lease * 1000;
    sim.run_until(now, false);
    for i in order {
        let settings = Settings::new(&format!("n{i}"), to.clone(), lease);
        sim.reconfigure(i, settings);
        now += rng.between(0, 3) * lease * 1000 + rng.below(lease * 1000);
        sim.run_until(now, rng.chance(0.3));
    }
    sim.run_until(now + 2 * lease * 1000, false);
    if strict {
        let members: Vec<usize> = (0..5).collect();
        let drained = sim.max_sent_delay_us;
        sim.stable(&members, drained, &format!("list change seed {seed}"));
    }
    sim.violations
}

#[test]
fn candidate_list_changes_in_the_documented_order_are_safe() {
    let (seed, count) = params(300);
    for s in seed..seed + count {
        list_change(s * 7_000_003, true, true, true);
        list_change(s * 7_000_003 + 1, false, true, true);
    }
}

#[test]
fn candidate_list_changes_against_the_documented_order_can_split() {
    // The documented order is needed: the simulation finds two controllers otherwise.
    let (seed, count) = params(200);
    let violations: u64 = (seed..seed + count)
        .map(|s| {
            list_change(s * 9_000_011, true, false, false)
                + list_change(s * 9_000_011 + 1, false, false, false)
        })
        .sum();
    eprintln!("{count} x 2 list changes against the order: {violations} overlaps");
    assert!(
        violations > 0,
        "the simulation never caught the unsafe order"
    );
}

/// Schedules in which nodes are suspended now and then; returns the overlaps seen.
fn suspends(seed: u64, clock_stops: bool, strict: bool) -> u64 {
    let mut rng = Rng(seed ^ 0x0051_EEF5);
    let lease = LEASES[rng.below(3) as usize];
    let mut sim = Sim::new(seed, vec![ids(3); 3], vec![lease; 3], vec![false; 3]);
    sim.strict = strict;
    sim.faults = Faults {
        pause: 0.01,
        clock_stops,
        crash: 0.002,
        restart: 0.02,
        ..Faults::default()
    };
    sim.net = Net {
        loss: 0.0,
        dup: 0.0,
        min_delay_ms: 1,
        max_delay_ms: 10,
    };
    sim.run_until(20 * lease * 1000, true);
    if strict {
        let drained = sim.max_sent_delay_us;
        sim.stable(&[0, 1, 2], drained, &format!("suspend seed {seed}"));
    }
    sim.violations
}

#[test]
fn a_clock_that_runs_through_a_suspend_keeps_one_controller() {
    let (seed, count) = params(300);
    for s in seed..seed + count {
        suspends(s * 3_000_017, false, true);
    }
}

#[test]
fn a_clock_that_stops_during_a_suspend_gives_two_controllers() {
    // Why the driver uses CLOCK_BOOTTIME: with CLOCK_MONOTONIC a controller that is
    // suspended for longer than its validity wakes up still believing in it.
    let (seed, count) = params(100);
    let violations: u64 = (seed..seed + count)
        .map(|s| suspends(s * 3_000_017, true, false))
        .sum();
    eprintln!("{count} schedules with stopping clocks: {violations} overlaps");
    assert!(
        violations > 0,
        "the simulation never caught the stopped clock"
    );
}
