//! Deterministic simulation of placement with failing nodes (task 15.6): a cluster of three
//! to five nodes, controllers that come and go by term, links that drop in one or both
//! directions, nodes that crash and return. The controller runs the real [`schedule`] once a
//! second on what its polls saw; every node fences its exclusive jobs with the rule of
//! [`super::assignments::fence_until`] from its polls of the controller.
//!
//! Asserted at every step of every schedule: no exclusive job is produced by two nodes at
//! the same time. And, after the network heals, every job runs again (so the safety is not
//! bought by never running anything).

#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::BTreeMap;

use gammity_config::model::RebalanceMode;

use super::assignments::fence_until;
use super::capacity::{Health, JobState, NodeFacts, Reported};
use super::scheduler::tests::job;
use super::scheduler::{Input, Requests, Settings, schedule};
use super::table::Table;

const LEASE_MS: u64 = 3000;
const DEAD_AFTER_MS: u64 = 4000;
const STEP_MS: u64 = 100;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[derive(Default, Clone)]
struct Node {
    crashed: bool,
    table: Table,
    /// Local time until which it may run its exclusive jobs.
    fence_until: u64,
    /// The highest controller term it has seen.
    highest_term: u64,
    /// Phase of its polls within a second.
    phase: u64,
}

impl Node {
    fn report(&self, id: &str, now: u64) -> BTreeMap<String, Reported> {
        if self.crashed {
            return BTreeMap::new();
        }
        self.table
            .jobs_of(id)
            .map(|(job, e, handover)| {
                let state = if e.exclusive && now >= self.fence_until {
                    JobState::Fenced
                } else {
                    JobState::Running
                };
                (
                    job.to_owned(),
                    Reported {
                        generation: e.generation,
                        state,
                        handover,
                        mbps: None,
                    },
                )
            })
            .collect()
    }

    /// Whether the node produces `job` now.
    fn produces(&self, id: &str, job: &str, now: u64) -> bool {
        !self.crashed
            && self.table.runs(id, job)
            && (!self.table.entries[job].exclusive || now < self.fence_until)
    }
}

/// What a node reported: its jobs and the version of its table.
type NodeReport = (BTreeMap<String, Reported>, (u64, u64));

/// The controller of one term.
struct Controller {
    node: usize,
    term: u64,
    start: u64,
    end: u64,
    table: Table,
    /// Last successful poll per node, in this term.
    seen: BTreeMap<usize, u64>,
    /// Last report per node.
    reports: BTreeMap<usize, NodeReport>,
}

struct Sim {
    rng: Rng,
    nodes: Vec<Node>,
    /// `reach[a][b]`: traffic from a to b arrives.
    reach: Vec<Vec<bool>>,
    controllers: Vec<Controller>,
    jobs: Vec<super::jobs::Job>,
    settings: Settings,
    /// The last events, printed when an assertion fails.
    log: std::collections::VecDeque<String>,
    /// Jobs moved between nodes over the whole run.
    moves: usize,
}

impl Sim {
    fn new(seed: u64) -> Self {
        let mut rng = Rng(seed | 1);
        let n = 3 + rng.below(3) as usize;
        let ids: Vec<String> = (0..n).map(|i| format!("n{i}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut jobs = Vec::new();
        for i in 0..4 {
            let mut j = job(&format!("tv{i}"), &refs);
            j.exclusive = vec!["push".to_owned()];
            jobs.push(j);
        }
        jobs.push(job("web", &refs));
        let nodes = (0..n)
            .map(|_| Node {
                phase: rng.below(10) * STEP_MS,
                ..Node::default()
            })
            .collect();
        Self {
            rng,
            nodes,
            reach: vec![vec![true; n]; n],
            controllers: Vec::new(),
            jobs,
            settings: Settings::for_lease(LEASE_MS, RebalanceMode::Manual),
            log: std::collections::VecDeque::new(),
            moves: 0,
        }
    }

    fn note(&mut self, line: String) {
        if self.log.len() >= 300 {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    fn link(&self, a: usize, b: usize) -> bool {
        a == b || (!self.nodes[a].crashed && !self.nodes[b].crashed && self.reach[a][b])
    }

    fn both(&self, a: usize, b: usize) -> bool {
        self.link(a, b) && self.link(b, a)
    }

    fn current(&self, now: u64) -> Option<usize> {
        self.controllers
            .iter()
            .position(|c| c.start <= now && now < c.end && !self.nodes[c.node].crashed)
    }

    /// Plans the controller terms: each lasts a while, the next starts on another (or the
    /// same) node shortly after the previous one's lease ended.
    fn plan_controllers(&mut self, until: u64) {
        let mut t = 0;
        let mut term = 0;
        while t < until {
            term += 1;
            let node = self.rng.below(self.nodes.len() as u64) as usize;
            let len = (5000 + self.rng.below(30_000)) / STEP_MS * STEP_MS;
            self.controllers.push(Controller {
                node,
                term,
                start: t,
                end: t + len,
                table: Table::default(),
                seen: BTreeMap::new(),
                reports: BTreeMap::new(),
            });
            // A new term begins once the grants of the old one ran out: right after its
            // holder's lease ended, or later.
            t += len + self.rng.below(LEASE_MS) / STEP_MS * STEP_MS;
        }
    }

    fn chaos(&mut self, now: u64, calm_after: u64) {
        let n = self.nodes.len();
        if now >= calm_after {
            for row in &mut self.reach {
                row.fill(true);
            }
            for node in &mut self.nodes {
                node.crashed = false;
            }
            return;
        }
        if self.rng.chance(4) {
            let a = self.rng.below(n as u64) as usize;
            let b = self.rng.below(n as u64) as usize;
            self.reach[a][b] = !self.reach[a][b];
            if self.rng.chance(50) {
                self.reach[b][a] = self.reach[a][b];
            }
            self.note(format!("{now}: reach {:?}", self.reach));
        }
        if self.rng.chance(1) {
            let a = self.rng.below(n as u64) as usize;
            let crashed = self.nodes[a].crashed;
            self.note(format!("{now}: n{a} crash/restart (crashed was {crashed})"));
            let node = &mut self.nodes[a];
            if node.crashed {
                // Restart: an empty table, no fence.
                *node = Node {
                    phase: node.phase,
                    ..Node::default()
                };
            } else {
                node.crashed = true;
                // A crashed controller loses its term.
                for c in &mut self.controllers {
                    if c.node == a && c.start <= now && now < c.end {
                        c.end = now;
                    }
                }
            }
        }
    }

    fn controller_round(&mut self, c: usize, now: u64) {
        let n = self.nodes.len();
        let me = self.controllers[c].node;
        for i in 0..n {
            if i == me {
                continue;
            }
            if self.both(me, i) {
                let id = format!("n{i}");
                let report = self.nodes[i].report(&id, now);
                let version = self.nodes[i].table.version();
                let ctl = &mut self.controllers[c];
                ctl.seen.insert(i, now);
                ctl.reports.insert(i, (report, version));
            }
        }
        let ctl = &self.controllers[c];
        let own = &self.nodes[me];
        let facts: Vec<NodeFacts> = (0..n)
            .map(|i| {
                let mut f = NodeFacts::up(&format!("n{i}"));
                if i == me {
                    f.jobs = own.report(&f.id, now);
                    f.table = own.table.version();
                    return f;
                }
                let age = ctl.seen.get(&i).map(|s| now - s);
                f.seen_ms_ago = age;
                f.health = match age {
                    Some(a) if a < 2500 => Health::Up,
                    Some(a) if a < DEAD_AFTER_MS => Health::Suspect,
                    _ => Health::Down,
                };
                if let Some((jobs, version)) = ctl.reports.get(&i) {
                    f.jobs.clone_from(jobs);
                    f.table = *version;
                }
                f
            })
            .collect();
        let out = schedule(Input {
            jobs: &self.jobs,
            nodes: &facts,
            previous: &ctl.table,
            term: ctl.term,
            now_ms: now,
            term_age_ms: now - ctl.start,
            settings: &self.settings,
            requests: &Requests::default(),
            last_auto_ms: None,
        });
        self.moves += out.moves.iter().filter(|m| m.from.is_some()).count();
        for m in &out.moves {
            self.note(format!(
                "{now}: ctl n{me} t{} move {:?}",
                self.controllers[c].term, m
            ));
        }
        for (j, p) in &out.table.pending {
            self.note(format!(
                "{now}: ctl n{me} pending {j} {:?} {:?} after {}",
                p.code, p.node, p.after_generation
            ));
        }
        self.note(format!(
            "{now}: ctl n{me} facts {:?}",
            facts
                .iter()
                .map(|f| (
                    f.id.clone(),
                    f.health,
                    f.seen_ms_ago,
                    f.table,
                    f.jobs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.state))
                        .collect::<Vec<_>>()
                ))
                .collect::<Vec<_>>()
        ));
        let entries: Vec<_> = out
            .table
            .entries
            .iter()
            .map(|(k, e)| (k.clone(), e.node.clone(), e.generation))
            .collect();
        self.note(format!(
            "{now}: ctl table {:?} {entries:?}",
            out.table.version()
        ));
        let ctl = &mut self.controllers[c];
        ctl.table = out.table;
        // The controller applies its own table at once and sees itself.
        let node = &mut self.nodes[me];
        if ctl.table.version() > node.table.version() && ctl.term >= node.highest_term {
            node.table = ctl.table.clone();
        }
        node.highest_term = node.highest_term.max(ctl.term);
        node.fence_until = node.fence_until.max(now + LEASE_MS);
    }

    fn node_poll(&mut self, i: usize, c: usize, now: u64) {
        let ctl = &self.controllers[c];
        if ctl.node == i || !self.both(i, ctl.node) {
            return;
        }
        // The answer carries how long ago the controller last heard from this node.
        let Some(seen) = ctl.seen.get(&i).map(|s| now - s) else {
            return;
        };
        let node = &mut self.nodes[i];
        if ctl.term < node.highest_term {
            return;
        }
        node.highest_term = ctl.term;
        node.fence_until = node.fence_until.max(fence_until(now, seen, LEASE_MS));
        let fence = node.fence_until;
        if ctl.table.version() > node.table.version() {
            node.table = ctl.table.clone();
        }
        let v = node.table.version();
        self.note(format!(
            "{now}: n{i} polled ctl seen {seen} fence {fence} table {v:?}"
        ));
    }

    fn check(&self, now: u64, seed: u64) {
        for job in self.jobs.iter().filter(|j| j.is_exclusive()) {
            let producers: Vec<usize> = (0..self.nodes.len())
                .filter(|&i| self.nodes[i].produces(&format!("n{i}"), &job.id, now))
                .collect();
            if producers.len() > 1 {
                for l in &self.log {
                    eprintln!("{l}");
                }
            }
            assert!(
                producers.len() <= 1,
                "seed {seed}: {} produced by {producers:?} at {now} ms",
                job.id
            );
        }
    }

    /// Runs one schedule; returns how many jobs moved between nodes.
    fn run(seed: u64) -> usize {
        let mut sim = Self::new(seed);
        let calm_after = 90_000;
        sim.plan_controllers(calm_after);
        // After the chaos one controller stays for good, and the network is whole.
        let last_end = sim.controllers.last().map_or(0, |c| c.end);
        let start = last_end.max(calm_after) + LEASE_MS;
        let end = start + 25_000;
        sim.controllers.push(Controller {
            node: 0,
            term: sim.controllers.len() as u64 + 1,
            start,
            end: u64::MAX,
            table: Table::default(),
            seen: BTreeMap::new(),
            reports: BTreeMap::new(),
        });
        let mut now = 0;
        while now < end {
            sim.chaos(now, calm_after);
            if let Some(c) = sim.current(now) {
                if (now - sim.controllers[c].start).is_multiple_of(1000) {
                    sim.controller_round(c, now);
                }
                for i in 0..sim.nodes.len() {
                    if (now + 1000 - sim.nodes[i].phase).is_multiple_of(1000) {
                        sim.node_poll(i, c, now);
                    }
                }
            }
            sim.check(now, seed);
            now += STEP_MS;
        }
        // Liveness: once healed, every job runs on exactly one node.
        for job in &sim.jobs {
            let producers = (0..sim.nodes.len())
                .filter(|&i| sim.nodes[i].produces(&format!("n{i}"), &job.id, now))
                .count();
            assert_eq!(
                producers, 1,
                "seed {seed}: {} not running after the heal",
                job.id
            );
        }
        sim.moves
    }
}

#[test]
fn exclusive_jobs_never_run_twice_through_failures_and_controller_changes() {
    let schedules: u64 = std::env::var("GAMMITY_PLACEMENT_SIM_SCHEDULES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let mut moves = 0;
    for seed in 1..=schedules {
        moves += Sim::run(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    }
    // The schedules exercised failover, not only a quiet cluster.
    assert!(
        moves >= schedules as usize,
        "only {moves} moves in {schedules} schedules"
    );
}
