//! Deterministic simulation of the controller election ([`super::election`]): thousands of
//! seeded schedules with message loss, delay, duplication and reordering, node crashes and
//! restarts (only the term record survives), partitions, wrong hints, and clocks whose rates
//! differ by up to 1 % (and whose offsets differ arbitrarily).
//!
//! Checked over every schedule:
//! - **safety**: two nodes are never controller at the same real time. A node's tenure runs
//!   from the event that made it controller to the real time its local validity ends (or it
//!   stepped down or crashed); a new tenure must start after every other tenure ended;
//! - **liveness**: after the chaos, a majority of candidates is connected, alive and has
//!   accurate hints, and one of them is controller within `3 x lease_ms` (counted from the
//!   moment the messages still in flight from the chaos phase have arrived).

#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    clippy::needless_range_loop,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::election::{Answer, Ask, Effect, Election, Hints, Release, Settings};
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
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 1.0 < p
    }
}

#[derive(Debug, Clone)]
enum Msg {
    Ask(Ask),
    Answer(Answer),
    Release(Release),
}

#[derive(Debug, Clone)]
enum Event {
    Deliver { from: usize, to: usize, msg: Msg },
    Tick,
}

#[derive(Debug, Clone, Copy)]
struct Tenure {
    term: u64,
    end: f64,
}

struct Node {
    id: String,
    machine: Option<Election>,
    disk: TermRecord,
    /// Local ms per real ms.
    rate: f64,
    /// Local ms at real time 0.
    offset: f64,
    tenure: Option<Tenure>,
    /// End of the last tenure (real µs).
    last_end: Option<f64>,
}

impl Node {
    fn local(&self, real_us: u64) -> u64 {
        (real_us as f64 / 1000.0 * self.rate + self.offset) as u64
    }

    /// The real time (µs) at which the local clock reads `local_ms`.
    fn real_of(&self, local_ms: u64) -> f64 {
        (local_ms as f64 - self.offset) / self.rate * 1000.0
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

struct Sim {
    rng: Rng,
    nodes: Vec<Node>,
    lease_ms: u64,
    now_us: u64,
    seq: u64,
    queue: BinaryHeap<Reverse<(u64, u64, usize)>>,
    events: Vec<Option<(usize, Event)>>,
    /// Group of each node; messages pass only within a group.
    group: Vec<u8>,
    net: Net,
    /// Hints follow the topology (else they are random).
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
    trace: bool,
}

impl Sim {
    fn new(seed: u64, n: usize, lease_ms: u64) -> Self {
        let mut rng = Rng(seed);
        let ids: Vec<String> = (0..n).map(|i| format!("n{i}")).collect();
        let nodes = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let rate = 1.0 + (rng.below(2001) as f64 - 1000.0) / 100_000.0;
                let offset = rng.below(10_000_000) as f64;
                let settings = Settings::new(id, ids.clone(), lease_ms);
                let mut node = Node {
                    id: id.clone(),
                    machine: None,
                    disk: TermRecord::default(),
                    rate,
                    offset,
                    tenure: None,
                    last_end: None,
                };
                let seed = rng.next() ^ i as u64;
                node.machine = Some(Election::new(
                    settings,
                    TermRecord::default(),
                    node.local(0),
                    seed,
                ));
                node
            })
            .collect();
        let mut sim = Self {
            rng,
            nodes,
            lease_ms,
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
            accurate_hints: true,
            tenures: 0,
            max_sent_delay_us: 0,
            eager: false,
            min_gap_us: f64::INFINITY,
            trace: false,
        };
        sim.schedule(0, None, Event::Tick);
        sim
    }

    fn schedule(&mut self, at_us: u64, node: Option<usize>, event: Event) {
        self.seq += 1;
        self.events.push(Some((node.unwrap_or(usize::MAX), event)));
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

    fn majority(&self) -> usize {
        self.nodes.len() / 2 + 1
    }

    fn send(&mut self, from: usize, to: usize, msg: Msg) {
        if self.rng.chance(self.net.loss) {
            return;
        }
        let copies = if self.rng.chance(self.net.dup) { 2 } else { 1 };
        for _ in 0..copies {
            let delay_us = self
                .rng
                .between(self.net.min_delay_ms * 1000, self.net.max_delay_ms * 1000);
            self.max_sent_delay_us = self.max_sent_delay_us.max(delay_us);
            self.schedule(
                self.now_us + delay_us,
                Some(to),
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

    /// Carries out effects of node `i`; persists before sending (synchronously).
    fn effects(&mut self, i: usize, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Persist(r) => self.nodes[i].disk = r,
                Effect::Ask { to, ask } => {
                    let to = self.index(&to);
                    self.send(i, to, Msg::Ask(ask));
                }
                Effect::Release { to, release } => {
                    let to = self.index(&to);
                    self.send(i, to, Msg::Release(release));
                }
            }
        }
    }

    fn hints(&mut self, i: usize) -> Hints {
        if !self.accurate_hints {
            return Hints {
                majority_reachable: self.rng.chance(0.8),
                controller_seen: self.rng.chance(0.2),
            };
        }
        let g = self.group[i];
        let reachable = (0..self.nodes.len())
            .filter(|&j| self.group[j] == g && self.nodes[j].machine.is_some())
            .count();
        let now = self.now_us;
        let seen = (0..self.nodes.len()).any(|j| {
            j != i
                && self.group[j] == g
                && self.nodes[j]
                    .machine
                    .as_ref()
                    .is_some_and(|m| m.controller_until(self.nodes[j].local(now)).is_some())
        });
        Hints {
            majority_reachable: reachable >= self.majority(),
            controller_seen: seen,
        }
    }

    /// Updates the tenure of node `i` after something happened to it, and checks safety.
    fn observe(&mut self, i: usize) {
        let now = self.now_us as f64;
        let state = self.nodes[i]
            .machine
            .as_ref()
            .and_then(|m| m.controller_until(self.nodes[i].local(self.now_us)));
        let node = &self.nodes[i];
        match (node.tenure, state) {
            (Some(t), Some((term, until))) if t.term == term => {
                let end = node.real_of(until);
                self.nodes[i].tenure = Some(Tenure { end, ..t });
            }
            (_, Some((term, until))) => {
                let end = node.real_of(until);
                for (j, other) in self.nodes.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    if let Some(end) = other.tenure.map(|o| o.end).or(other.last_end) {
                        self.min_gap_us = self.min_gap_us.min(now - end);
                    }
                    if let Some(o) = other.tenure {
                        assert!(
                            o.end <= now,
                            "split brain: {} became controller in term {term} at {now:.0} µs \
                             while {} is controller in term {} until {:.0} µs",
                            self.nodes[i].id,
                            other.id,
                            o.term,
                            o.end
                        );
                    }
                }
                if self.trace {
                    eprintln!("{now:>12.0} {} controller term {term}", self.nodes[i].id);
                }
                self.tenures += 1;
                if let Some(old) = self.nodes[i].tenure {
                    self.nodes[i].last_end = Some(old.end.min(now));
                }
                self.nodes[i].tenure = Some(Tenure { term, end });
            }
            (Some(t), None) => {
                // Stepped down (or its validity ran out): the tenure ended now at the latest.
                self.nodes[i].last_end = Some(t.end.min(now));
                self.nodes[i].tenure = None;
            }
            (None, None) => {}
        }
    }

    fn crash(&mut self, i: usize) {
        let now = self.now_us as f64;
        self.nodes[i].machine = None;
        if let Some(t) = self.nodes[i].tenure.take() {
            self.nodes[i].last_end = Some(t.end.min(now));
        }
    }

    fn restart(&mut self, i: usize) {
        if self.nodes[i].machine.is_some() {
            return;
        }
        let ids: Vec<String> = self.nodes.iter().map(|n| n.id.clone()).collect();
        let settings = Settings::new(&self.nodes[i].id, ids, self.lease_ms);
        let local = self.nodes[i].local(self.now_us);
        let seed = self.rng.next();
        let disk = self.nodes[i].disk.clone();
        let mut machine = Election::new(settings, disk, local, seed);
        machine.set_eager(self.eager);
        self.nodes[i].machine = Some(machine);
    }

    /// Runs until real time `until_us`; `on_tick` may change faults between steps.
    fn run_until(&mut self, until_us: u64, chaos: bool) {
        let tick_us = (self.lease_ms * 1000 / 60).max(1000);
        while let Some(Reverse((at, _, slot))) = self.queue.peek().copied() {
            if at > until_us {
                break;
            }
            self.queue.pop();
            self.now_us = at;
            let Some((_, event)) = self.events[slot].take() else {
                continue;
            };
            match event {
                Event::Tick => {
                    if chaos {
                        self.chaos_step();
                    }
                    for i in 0..self.nodes.len() {
                        let local = self.nodes[i].local(self.now_us);
                        let hints = self.hints(i);
                        let fx = match self.nodes[i].machine.as_mut() {
                            Some(m) => m.tick(local, hints),
                            None => continue,
                        };
                        self.effects(i, fx);
                        self.observe(i);
                    }
                    self.schedule(self.now_us + tick_us, None, Event::Tick);
                }
                Event::Deliver { from, to, msg } => {
                    if self.group[from] != self.group[to] {
                        continue;
                    }
                    let local = self.nodes[to].local(self.now_us);
                    let from_id = self.nodes[from].id.clone();
                    let Some(m) = self.nodes[to].machine.as_mut() else {
                        continue;
                    };
                    match msg {
                        Msg::Ask(ask) => {
                            let (answer, persist) = m.on_ask(local, &ask);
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
                            if let Some(r) = persist {
                                self.nodes[to].disk = r;
                            }
                            self.send(to, from, Msg::Answer(answer));
                        }
                        Msg::Answer(answer) => {
                            let fx = m.on_answer(local, &from_id, &answer);
                            self.effects(to, fx);
                        }
                        Msg::Release(r) => m.on_release(&r),
                    }
                    self.observe(to);
                }
            }
        }
        self.now_us = until_us;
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
        // Crashes and restarts.
        for i in 0..n {
            if self.nodes[i].machine.is_some() {
                if self.rng.chance(0.002) {
                    self.crash(i);
                }
            } else if self.rng.chance(0.02) {
                self.restart(i);
            }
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
}

/// One schedule: chaos, then a stable phase in which a random majority must elect.
fn schedule(seed: u64, n: usize) -> (u64, f64) {
    let mut rng = Rng(seed ^ 0xA5A5_5A5A);
    let lease_ms = [1000, 3000, 5000][rng.below(3) as usize];
    let mut sim = Sim::new(seed, n, lease_ms);
    sim.trace = std::env::var_os("ELECTION_SIM_TRACE").is_some();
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
    sim.accurate_hints = rng.chance(0.5);
    sim.set_eager(rng.chance(0.5));
    let chaos_us = rng.between(0, 15) * lease_ms * 1000;
    sim.run_until(chaos_us, true);

    // Stable: a random majority (or more) is connected, alive and told the truth.
    let size = rng.between(sim.majority() as u64, n as u64) as usize;
    let mut members: Vec<usize> = (0..n).collect();
    for k in (1..n).rev() {
        members.swap(k, rng.below(k as u64 + 1) as usize);
    }
    members.truncate(size);
    for i in 0..n {
        sim.group[i] = if members.contains(&i) { 0 } else { 1 + i as u8 };
    }
    for &i in &members {
        sim.restart(i);
    }
    sim.net = Net {
        loss: 0.0,
        dup: 0.0,
        min_delay_ms: 1,
        max_delay_ms: 20,
    };
    sim.accurate_hints = true;
    sim.set_eager(false);
    let stable = sim.now_us;
    // Messages of the chaos phase may still arrive (within the majority) until then.
    let drained = stable
        + if chaos_us == 0 {
            0
        } else {
            max_delay_ms * 1000
        };
    let deadline = drained + 3 * lease_ms * 1000;
    let step = lease_ms * 1000 / 60;
    let mut elected = None;
    while sim.now_us < deadline + 2 * lease_ms * 1000 {
        let next = sim.now_us + step;
        sim.run_until(next, false);
        let now = sim.now_us;
        if elected.is_none()
            && members.iter().any(|&i| {
                sim.nodes[i]
                    .machine
                    .as_ref()
                    .is_some_and(|m| m.controller_until(sim.nodes[i].local(now)).is_some())
            })
        {
            elected = Some(now);
        }
    }
    let at = elected.unwrap_or_else(|| {
        panic!(
            "seed {seed}, {n} candidates, lease {lease_ms} ms: no controller among {members:?} \
             within 3 leases of the stable phase (stable at {stable} µs, deadline {deadline} µs)"
        )
    });
    assert!(
        at <= deadline.max(stable),
        "seed {seed}, {n} candidates, lease {lease_ms} ms: elected only at {at} µs, \
         {:.2} leases after the stable phase began (drained at {drained} µs)",
        (at - drained.min(at)) as f64 / (lease_ms * 1000) as f64
    );
    (sim.tenures, sim.min_gap_us / (lease_ms * 1000) as f64)
}

/// Runs `count` schedules from `first_seed` for `n` candidates.
fn run(first_seed: u64, count: u64, n: usize) {
    if let Some(only) = std::env::var("ELECTION_SIM_ONLY")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        schedule(only, n);
        return;
    }
    let mut tenures = 0;
    let mut min_gap = f64::INFINITY;
    for seed in first_seed..first_seed + count {
        let (t, gap) = schedule(seed, n);
        tenures += t;
        min_gap = min_gap.min(gap);
    }
    eprintln!(
        "{count} schedules with {n} candidates: {tenures} tenures, smallest gap between two tenures of \
         different nodes {min_gap:.3} leases"
    );
    assert!(
        tenures >= count,
        "the schedules elected too rarely: {tenures}"
    );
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
