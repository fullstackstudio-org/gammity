//! Deterministic simulation of placement with failing nodes (task 15.6): a cluster of three
//! to five nodes, controllers that come and go by term, links that drop in one or both
//! directions, nodes that crash and return, and operators that drain, move and rebalance.
//!
//! The model follows the real code closely:
//!
//! - every message has its own latency, and a request and its answer are separate events
//!   (the answer carries the state of the peer when the request arrived);
//! - every node has its own clock, running up to 1% fast or slow;
//! - the controller polls every node once a second and stamps "last heard" when the answer
//!   arrives; it runs the real [`schedule`] once a second on what its polls saw;
//! - every node polls the controller once a second; the answer carries the advertised table
//!   version and how long ago the controller heard from the node; the node fetches the table
//!   as a separate request (which may fail) and extends its fence ([`fence_until`]) only once
//!   it holds the advertised table;
//! - **the real reporting path** (task 15.7, the default): every node holds a real
//!   [`Placement`] whose table and fence follow the node's, derives its streams the way stage
//!   derivation does (a job runs while its table gives it the job; a stream the table took
//!   away keeps running until its stop, which takes up to 3 s), tells the placement what its
//!   data plane runs ([`Placement::set_running`]) and reports with the real
//!   [`Placement::report`], once a second (so reports are up to a second stale). An
//!   exclusive job is produced only while its stream runs **and** the real gate of its push
//!   output is open (the gate reads the node's own clock). Nothing else stops an output.
//! - the abstract model of task 15.6 (`real: false`): a node reports from a snapshot of its
//!   table and of what it still sends; an exclusive output stops up to 400 ms after it lost
//!   its fence or its assignment.
//!
//! Asserted at every step of every schedule: no exclusive job is produced by two nodes at
//! the same time. And, after the network heals, every job runs again (so the safety is not
//! bought by never running anything).

#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use gammity_config::model::RebalanceMode;

use std::cell::Cell;

use super::assignments::{Placement, RunningJob, fence_until};
use super::capacity::{Health, JobState, NodeFacts, Reported};
use super::jobs::Job;
use super::scheduler::tests::job;
use super::scheduler::{Input, MoveRequest, Requests, Settings, schedule};
use super::stage::GateRule;
use super::table::Table;

const LEASE_MS: u64 = 3000;
const DEAD_AFTER_MS: u64 = 4000;
const STEP_MS: u64 = 50;
/// Longest one-way latency of a message.
const MAX_LATENCY_MS: u64 = 300;
/// Longest time an exclusive output takes to stop.
const MAX_STOP_MS: u64 = 400;
/// Longest time a stream takes to stop on the real path (its gate closes at once).
const MAX_STREAM_STOP_MS: u64 = 3000;
/// How long a stopped stream's source lingers ([`gammity_core::registry::LINGER`]).
#[allow(clippy::cast_possible_truncation)]
const LINGER_MS: u64 = gammity_core::registry::LINGER.as_millis() as u64;

thread_local! {
    /// The local clock of the node whose gates are asked (the real path).
    static SIM_NOW: Cell<u64> = const { Cell::new(0) };
}

/// The gate clock of the simulation: the local time of the node being asked.
fn sim_now() -> u64 {
    SIM_NOW.with(Cell::get)
}

/// The gate key of the push output of `job`.
fn out_key(job: &str) -> String {
    gammity_core::gate::Gates::key(job, "out")
}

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

    fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }

    /// One step to [`MAX_LATENCY_MS`]: never zero, so an answer is never due in the step
    /// that is being delivered.
    fn latency(&mut self) -> u64 {
        (1 + self.below(MAX_LATENCY_MS / STEP_MS)) * STEP_MS
    }
}

/// What a node tells the controller.
#[derive(Clone, Default)]
struct Snapshot {
    jobs: BTreeMap<String, Reported>,
    table: (u64, u64),
    draining: bool,
}

#[derive(Clone, Default)]
struct Node {
    crashed: bool,
    /// Clock: `local = offset + real * rate`.
    rate: f64,
    offset: u64,
    table: Table,
    /// Local time until which it may run its exclusive jobs.
    fence_until: u64,
    highest_term: u64,
    draining: bool,
    /// Per exclusive job: when its output stops (`None`: it sends).
    on: BTreeMap<String, Option<u64>>,
    /// The generation each running job runs with.
    running_gen: BTreeMap<String, u64>,
    snapshot: Snapshot,
    phase: u64,
    /// Every table fetch fails until then (a node whose fetches keep failing for a while).
    fetch_broken_until: u64,
    /// The real path: the node's real placement (created at its first step).
    placement: Option<Placement>,
    /// The table version and fence last given to `placement`.
    synced: Option<((u64, u64), u64)>,
    /// The real path: the streams the data plane runs, with when a stopping one is gone.
    data: BTreeMap<String, Option<u64>>,
    /// The running set last given to `placement`.
    data_synced: Vec<String>,
    /// The real path: tuner jobs whose stream stopped but whose source still lingers in the
    /// source registry, until then (real time): they still use the tuner.
    lingering: BTreeMap<String, u64>,
    /// The real path with every gate open (a check that the simulation sees the gate).
    ungated: bool,
}

impl Node {
    fn local(&self, real: u64) -> u64 {
        self.offset + (real as f64 * self.rate) as u64
    }

    fn fenced_in(&self, real: u64) -> bool {
        self.local(real) < self.fence_until
    }

    /// Whether the table and the fence let it run `job` now.
    fn allowed(&self, id: &str, job: &str, real: u64) -> bool {
        self.table.runs(id, job) && (!self.table.entries[job].exclusive || self.fenced_in(real))
    }

    /// Updates what it sends; `stop` is how long an output takes to stop.
    fn advance(&mut self, id: &str, jobs: &[Job], real: u64, stop: u64) {
        for j in jobs {
            let allowed = !self.crashed && self.allowed(id, &j.id, real);
            if allowed {
                self.on.insert(j.id.clone(), None);
                self.running_gen
                    .insert(j.id.clone(), self.table.entries[&j.id].generation);
            } else if let Some(state) = self.on.get_mut(&j.id) {
                if self.crashed {
                    self.on.remove(&j.id);
                    continue;
                }
                match state {
                    None => *state = Some(real + stop),
                    Some(at) if real >= *at => {
                        self.on.remove(&j.id);
                        self.running_gen.remove(&j.id);
                    }
                    Some(_) => {}
                }
            }
        }
    }

    fn produces(&self, job: &str) -> bool {
        !self.crashed && self.on.contains_key(job)
    }

    /// The real path: hands the table, the fence and the running set to the real placement
    /// (creating it with the gate rules of stage derivation on first use).
    fn sync_real(&mut self, id: &str, jobs: &[Job], real: u64) -> &Placement {
        let local = self.local(real);
        SIM_NOW.with(|c| c.set(local));
        let placement = self.placement.get_or_insert_with(|| {
            let p = Placement::with_clock(sim_now);
            let rules = jobs
                .iter()
                .filter(|j| j.is_exclusive() && !j.stops_slowly())
                .map(|j| {
                    let rule = if self.ungated {
                        GateRule::Open
                    } else {
                        GateRule::Job(j.id.clone())
                    };
                    (out_key(&j.id), rule)
                })
                .collect();
            for j in jobs
                .iter()
                .filter(|j| j.is_exclusive() && !j.stops_slowly())
            {
                // The wiring takes the cell when it builds the output.
                let _ = p.gates().cell(&out_key(&j.id));
            }
            p.set_gate_rules(id, rules);
            p
        });
        let key = (self.table.version(), self.fence_until);
        if self.synced != Some(key) {
            placement.set_for_test(self.table.clone(), Some(self.fence_until));
            self.synced = Some(key);
        }
        let keys: Vec<String> = self.data.keys().cloned().collect();
        if keys != self.data_synced {
            placement.set_running(
                keys.iter()
                    .map(|k| {
                        (
                            k.clone(),
                            RunningJob {
                                gated_only: !jobs.iter().any(|j| j.id == *k && j.stops_slowly()),
                                streams: vec![k.clone()],
                                ..RunningJob::default()
                            },
                        )
                    })
                    .collect(),
                BTreeMap::new(),
                local,
            );
            self.data_synced = keys;
        }
        placement
    }

    /// The real path: what stage derivation runs (a job runs while the table gives it to
    /// this node; push outputs are gated, so the fence does not stop the stream), with a
    /// stream the table took away stopping after `stop`.
    fn advance_real(&mut self, id: &str, jobs: &[Job], real: u64, stop: u64) {
        let fenced_in = self.fenced_in(real);
        self.lingering.retain(|_, until| real < *until);
        for j in jobs {
            if self.crashed {
                self.data.clear();
                self.lingering.clear();
                break;
            }
            // A tuner job is derived only while the node is fenced in; a gated job runs
            // whatever the fence (its gates close instead).
            let derived = self.table.runs(id, &j.id) && (!j.stops_slowly() || fenced_in);
            if derived {
                self.data.insert(j.id.clone(), None);
                self.lingering.remove(&j.id);
            } else if let Some(state) = self.data.get_mut(&j.id) {
                match state {
                    None => *state = Some(real + stop),
                    Some(at) if real >= *at => {
                        self.data.remove(&j.id);
                        if j.stops_slowly() {
                            self.lingering.insert(j.id.clone(), real + LINGER_MS);
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        if !self.crashed {
            self.sync_real(id, jobs, real);
        }
    }

    /// The real path: whether the push output of `job` sends now: its stream runs and its
    /// real gate is open on this node's clock.
    fn produces_real(&self, job: &str, real: u64) -> bool {
        if self.crashed {
            return false;
        }
        // A tuner job has no gate: it uses the tuner while its stream runs or its source
        // lingers.
        if !self.has_gate(job) {
            return self.data.contains_key(job)
                || self.lingering.get(job).is_some_and(|u| real < *u);
        }
        if !self.data.contains_key(job) {
            return false;
        }
        SIM_NOW.with(|c| c.set(self.local(real)));
        self.placement
            .as_ref()
            .is_some_and(|p| p.gates().cell(&out_key(job)).is_open())
    }

    /// Whether the push output of `job` has a gate (every exclusive job but the tuner ones).
    fn has_gate(&self, job: &str) -> bool {
        self.placement
            .as_ref()
            .is_some_and(|p| p.gates().snapshot().iter().any(|(k, _)| *k == out_key(job)))
    }

    /// The real path: the snapshot from the real report.
    fn refresh_real(&mut self, id: &str, jobs: &[Job], real: u64) {
        let local = self.local(real);
        let data: BTreeSet<String> = self.data.keys().cloned().collect();
        let report = self
            .sync_real(id, jobs, real)
            .report_with(id, local, |stream| {
                data.contains(&format!("ingest:{stream}")).then_some(0)
            });
        let jobs = report
            .jobs
            .into_iter()
            .map(|r| {
                let state = match r.state.as_str() {
                    "running" => JobState::Running,
                    "fenced" => JobState::Fenced,
                    _ => JobState::Starting,
                };
                (
                    r.id,
                    Reported {
                        generation: r.generation,
                        state,
                        handover: r.handover,
                        mbps: None,
                    },
                )
            })
            .collect();
        self.snapshot = Snapshot {
            jobs,
            table: self.table.version(),
            draining: self.draining,
        };
    }

    /// Takes the snapshot it reports: the jobs of its table and those it still sends.
    fn refresh(&mut self, id: &str, real: u64, from_running: bool) {
        let fenced_in = self.fenced_in(real);
        let mut jobs: BTreeMap<String, Reported> = self
            .table
            .jobs_of(id)
            .map(|(job, e, handover)| {
                let state = if e.exclusive && !fenced_in && !self.on.contains_key(job) {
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
            .collect();
        // A job it still sends counts as running, table or not (what task 15.7 must do;
        // without it, see `table_only_reports_leave_a_gap_until_stage_derivation`).
        for (job, generation) in self.running_gen.iter().filter(|_| from_running) {
            jobs.entry(job.clone()).or_insert(Reported {
                generation: *generation,
                state: JobState::Running,
                handover: false,
                mbps: None,
            });
        }
        self.snapshot = Snapshot {
            jobs,
            table: self.table.version(),
            draining: self.draining,
        };
    }
}

/// The controller of one term.
struct Controller {
    node: usize,
    term: u64,
    start: u64,
    end: u64,
    table: Table,
    /// Last answer per node (controller's local time) and what it said.
    seen: BTreeMap<usize, (u64, Snapshot)>,
    /// Whether the first round of the term ran (after `ADOPT_WAIT_MS` or a majority).
    adopted: bool,
}

enum Event {
    /// A poll of node `node` by controller `ctl` arrives at the node.
    CtlPollArrives { ctl: usize, node: usize },
    /// Its answer arrives at the controller.
    CtlPollAnswer {
        ctl: usize,
        node: usize,
        snapshot: Snapshot,
    },
    /// A poll of controller `ctl` by `node`, sent at node-local `sent`, arrives there.
    NodePollArrives { ctl: usize, node: usize, sent: u64 },
    /// Its answer arrives at the node.
    NodePollAnswer {
        ctl: usize,
        node: usize,
        sent: u64,
        term: u64,
        advertised: (u64, u64),
        seen: Option<u64>,
    },
    /// A table fetch arrives at the controller.
    FetchArrives {
        ctl: usize,
        node: usize,
        until: Option<u64>,
        wanted: (u64, u64),
    },
    /// Its answer arrives at the node.
    FetchAnswer {
        node: usize,
        table: Table,
        until: Option<u64>,
        wanted: (u64, u64),
    },
}

struct Sim {
    seed: u64,
    rng: Rng,
    nodes: Vec<Node>,
    /// `reach[a][b]`: traffic from a to b arrives.
    reach: Vec<Vec<bool>>,
    controllers: Vec<Controller>,
    jobs: Vec<Job>,
    settings: Settings,
    events: BTreeMap<u64, Vec<Event>>,
    /// The last events, printed when an assertion fails.
    log: VecDeque<String>,
    /// Jobs moved between nodes over the whole run.
    moves: usize,
    /// The chaos is over: no more failures and no more operator requests.
    calm: bool,
    /// Nodes report what they still send (the requirement on task 15.7); `false`: from the
    /// table only.
    from_running: bool,
    /// Assert at every step (`false`: count the overlaps instead).
    strict: bool,
    /// Steps at which an exclusive job was produced by two nodes (when not strict).
    overlaps: usize,
    /// Longest time an exclusive output takes to stop.
    max_stop_ms: u64,
    /// Nodes run the real reporting path and gates (task 15.7); `false`: the abstract model.
    real: bool,
    /// The real path with every gate open.
    ungated: bool,
}

impl Sim {
    fn new(seed: u64) -> Self {
        let mut rng = Rng(seed | 1);
        let n = 3 + rng.below(3) as usize;
        let ids: Vec<String> = (0..n).map(|i| format!("n{i}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut jobs = Vec::new();
        for i in 0..4 {
            let mut j = job(&format!("ingest:tv{i}"), &refs);
            j.exclusive = vec!["push".to_owned()];
            jobs.push(j);
        }
        // A tuner job: exclusive for more than a push output, so it stops its stream when
        // its node is not fenced in, and its source lingers after that.
        let mut tuner = job("ingest:dvb0", &refs);
        tuner.exclusive = vec!["tuner".to_owned()];
        tuner.slow_stop = true;
        jobs.push(tuner);
        jobs.push(job("ingest:web", &refs));
        jobs.push(job("ingest:news", &refs));
        let nodes = (0..n)
            .map(|_| Node {
                rate: 0.99 + rng.below(2001) as f64 / 100_000.0,
                offset: rng.below(1_000_000),
                phase: rng.below(1000 / STEP_MS) * STEP_MS,
                ..Node::default()
            })
            .collect();
        Self {
            seed,
            rng,
            nodes,
            reach: vec![vec![true; n]; n],
            controllers: Vec::new(),
            jobs,
            settings: Settings::for_lease(LEASE_MS, RebalanceMode::Manual),
            events: BTreeMap::new(),
            log: VecDeque::new(),
            moves: 0,
            calm: false,
            from_running: true,
            strict: true,
            overlaps: 0,
            max_stop_ms: MAX_STREAM_STOP_MS,
            real: true,
            ungated: false,
        }
    }

    fn note(&mut self, line: String) {
        if self.log.len() >= 400 {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    fn link(&self, a: usize, b: usize) -> bool {
        a == b || (!self.nodes[a].crashed && !self.nodes[b].crashed && self.reach[a][b])
    }

    fn send(&mut self, at: u64, from: usize, to: usize, event: Event) {
        if self.link(from, to) {
            let delay = self.rng.latency();
            self.events.entry(at + delay).or_default().push(event);
        }
    }

    /// The controller in office at `real`, if its node runs.
    fn current(&self, real: u64) -> Option<usize> {
        self.controllers
            .iter()
            .position(|c| c.start <= real && real < c.end && !self.nodes[c.node].crashed)
    }

    /// Whether controller `c` is in office at `real`.
    fn in_office(&self, c: usize, real: u64) -> bool {
        let ctl = &self.controllers[c];
        ctl.start <= real && real < ctl.end && !self.nodes[ctl.node].crashed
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
                adopted: false,
            });
            // A new term begins once the grants of the old one ran out: right after its
            // holder's lease ended, or later.
            t += len + self.rng.below(LEASE_MS) / STEP_MS * STEP_MS;
        }
    }

    fn chaos(&mut self, real: u64, calm_after: u64) {
        let n = self.nodes.len();
        if real >= calm_after {
            self.calm = true;
            for row in &mut self.reach {
                row.fill(true);
            }
            for node in &mut self.nodes {
                if node.crashed {
                    // Restart: an empty table, no fence, nothing sent.
                    *node = Node {
                        rate: node.rate,
                        offset: node.offset,
                        phase: node.phase,
                        ..Node::default()
                    };
                }
                node.draining = false;
                node.fetch_broken_until = 0;
            }
            return;
        }
        if self.rng.chance(8) {
            let a = self.rng.below(n as u64) as usize;
            let b = self.rng.below(n as u64) as usize;
            self.reach[a][b] = !self.reach[a][b];
            if self.rng.chance(500) {
                self.reach[b][a] = self.reach[a][b];
            }
            self.note(format!("{real}: reach {:?}", self.reach));
        }
        if self.rng.chance(2) {
            let a = self.rng.below(n as u64) as usize;
            let crashed = self.nodes[a].crashed;
            self.note(format!(
                "{real}: n{a} crash/restart (crashed was {crashed})"
            ));
            let node = &mut self.nodes[a];
            if node.crashed {
                // Restart: an empty table, no fence, nothing sent.
                *node = Node {
                    rate: node.rate,
                    offset: node.offset,
                    phase: node.phase,
                    draining: node.draining,
                    ..Node::default()
                };
            } else {
                node.crashed = true;
                node.on.clear();
                node.running_gen.clear();
                // A crashed controller loses its term.
                for c in &mut self.controllers {
                    if c.node == a && c.start <= real && real < c.end {
                        c.end = real;
                    }
                }
            }
        }
        if self.rng.chance(3) {
            let a = self.rng.below(n as u64) as usize;
            let until = real + 2000 + self.rng.below(18_000) / STEP_MS * STEP_MS;
            self.nodes[a].fetch_broken_until = until;
            self.note(format!("{real}: n{a} fetches fail until {until}"));
        }
        if self.rng.chance(3) {
            let a = self.rng.below(n as u64) as usize;
            self.nodes[a].draining = !self.nodes[a].draining;
            self.note(format!("{real}: n{a} draining {}", self.nodes[a].draining));
        }
    }

    fn controller_round(&mut self, c: usize, real: u64) {
        let n = self.nodes.len();
        let me = self.controllers[c].node;
        let now = self.nodes[me].local(real);
        // Polls: answered later, see `deliver`.
        for i in (0..n).filter(|&i| i != me) {
            self.send(real, me, i, Event::CtlPollArrives { ctl: c, node: i });
        }
        let own = self.nodes[me].snapshot.clone();
        let ctl = &self.controllers[c];
        let start_local = self.nodes[me].local(ctl.start);
        if !ctl.adopted {
            // Wait for a majority of reports, at most ADOPT_WAIT_MS; no round, no fence.
            let reporting = 1 + ctl.seen.len();
            let waited = now.saturating_sub(start_local);
            if reporting < n / 2 + 1 && waited < super::assignments::ADOPT_WAIT_MS {
                self.note(format!("{real}: ctl n{me} waits for reports ({reporting})"));
                return;
            }
            self.controllers[c].adopted = true;
        }
        let ctl = &self.controllers[c];
        let facts: Vec<NodeFacts> = (0..n)
            .map(|i| {
                let mut f = NodeFacts::up(&format!("n{i}"));
                if i == me {
                    f.jobs = own.jobs.clone();
                    f.table = own.table;
                    f.draining = own.draining;
                    return f;
                }
                let seen = ctl.seen.get(&i);
                let age = seen.map(|(at, _)| now.saturating_sub(*at));
                f.seen_ms_ago = age;
                f.health = match age {
                    Some(a) if a < 2000 => Health::Up,
                    Some(a) if a < DEAD_AFTER_MS => Health::Suspect,
                    _ => Health::Down,
                };
                if let Some((_, s)) = seen {
                    f.jobs.clone_from(&s.jobs);
                    f.table = s.table;
                    f.draining = s.draining;
                }
                f
            })
            .collect();
        let mut requests = Requests::default();
        if !self.calm && self.rng.chance(50) {
            let j = self.rng.below(self.jobs.len() as u64) as usize;
            let to = self
                .rng
                .chance(500)
                .then(|| format!("n{}", self.rng.below(n as u64)));
            requests.moves.push(MoveRequest {
                job: self.jobs[j].id.clone(),
                to,
            });
        }
        requests.rebalance = !self.calm && self.rng.chance(30);
        let ctl = &self.controllers[c];
        let out = schedule(Input {
            jobs: &self.jobs,
            nodes: &facts,
            previous: &ctl.table,
            term: ctl.term,
            now_ms: now,
            term_age_ms: now.saturating_sub(start_local),
            settings: &self.settings,
            requests: &requests,
            last_auto_ms: None,
            upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
        });
        self.moves += out.moves.iter().filter(|m| m.from.is_some()).count();
        for m in &out.moves {
            self.note(format!(
                "{real}: ctl n{me} t{} move {m:?}",
                self.controllers[c].term
            ));
        }
        let entries: Vec<_> = out
            .table
            .entries
            .iter()
            .map(|(k, e)| (k.clone(), e.node.clone(), e.generation))
            .collect();
        let pending: Vec<_> = out
            .table
            .pending
            .iter()
            .map(|(k, p)| (k.clone(), p.code, p.node.clone()))
            .collect();
        self.note(format!(
            "{real}: ctl n{me} table {:?} {entries:?} pending {pending:?}",
            out.table.version()
        ));
        let term = self.controllers[c].term;
        self.controllers[c].table = out.table;
        // The controller holds its own table at once and sees itself: fenced in, but only
        // once it holds a committed table of its term (as `fence_as_controller`).
        let node = &mut self.nodes[me];
        if term >= node.highest_term {
            node.highest_term = term;
            if self.controllers[c].table.version() > node.table.version() {
                node.table = self.controllers[c].table.clone();
            }
            if node.table.term == term {
                node.fence_until = node.fence_until.max(now + LEASE_MS);
            }
        }
    }

    fn deliver(&mut self, real: u64, event: Event) {
        match event {
            Event::CtlPollArrives { ctl, node } => {
                let me = self.controllers[ctl].node;
                let snapshot = self.nodes[node].snapshot.clone();
                self.send(
                    real,
                    node,
                    me,
                    Event::CtlPollAnswer {
                        ctl,
                        node,
                        snapshot,
                    },
                );
            }
            Event::CtlPollAnswer {
                ctl,
                node,
                snapshot,
            } => {
                // Stamped when the answer arrives (the real poller does the same).
                if self.in_office(ctl, real) {
                    let me = self.controllers[ctl].node;
                    let at = self.nodes[me].local(real);
                    self.controllers[ctl].seen.insert(node, (at, snapshot));
                }
            }
            Event::NodePollArrives { ctl, node, sent } => {
                // Only a controller in office claims to be one.
                if !self.in_office(ctl, real) {
                    return;
                }
                let c = &self.controllers[ctl];
                let me = c.node;
                let now = self.nodes[me].local(real);
                let seen = c.seen.get(&node).map(|(at, _)| now.saturating_sub(*at));
                // The table it holds when it answers (not a snapshot): a node must not extend
                // its fence on a table the controller has moved past.
                let (term, advertised) = (c.term, c.table.version());
                self.send(
                    real,
                    me,
                    node,
                    Event::NodePollAnswer {
                        ctl,
                        node,
                        sent,
                        term,
                        advertised,
                        seen,
                    },
                );
            }
            Event::NodePollAnswer {
                ctl,
                node,
                sent,
                term,
                advertised,
                seen,
            } => {
                let v = self.nodes[node].table.version();
                self.note(format!(
                    "{real}: n{node} poll answer t{term} adv {advertised:?} has {v:?} seen {seen:?}"
                ));
                let n = &mut self.nodes[node];
                if n.crashed || term < n.highest_term || advertised.0 != term {
                    return;
                }
                n.highest_term = term;
                let until = seen.map(|s| fence_until(sent, s, LEASE_MS));
                if n.table.version() >= advertised {
                    if let Some(u) = until {
                        n.fence_until = n.fence_until.max(u);
                    }
                    return;
                }
                // Fetch first, then extend; a fetch may fail.
                if real < self.nodes[node].fetch_broken_until || self.rng.chance(150) {
                    self.note(format!("{real}: n{node} fetch lost"));
                    return;
                }
                let me = self.controllers[ctl].node;
                self.send(
                    real,
                    node,
                    me,
                    Event::FetchArrives {
                        ctl,
                        node,
                        until,
                        wanted: advertised,
                    },
                );
            }
            Event::FetchArrives {
                ctl,
                node,
                until,
                wanted,
            } => {
                // The real route answers only while its node is controller of the term.
                if !self.in_office(ctl, real) {
                    return;
                }
                let me = self.controllers[ctl].node;
                let table = self.controllers[ctl].table.clone();
                self.send(
                    real,
                    me,
                    node,
                    Event::FetchAnswer {
                        node,
                        table,
                        until,
                        wanted,
                    },
                );
            }
            Event::FetchAnswer {
                node,
                table,
                until,
                wanted,
            } => {
                let n = &mut self.nodes[node];
                if n.crashed || table.term < n.highest_term {
                    return;
                }
                if table.version() > n.table.version() {
                    n.table = table;
                }
                if n.table.version() >= wanted
                    && let Some(u) = until
                {
                    n.fence_until = n.fence_until.max(u);
                }
                let v = n.table.version();
                let f = n.fence_until;
                self.note(format!("{real}: n{node} fetched table {v:?} fence {f}"));
            }
        }
    }

    fn check(&mut self, real: u64) {
        for job in self.jobs.iter().filter(|j| j.is_exclusive()) {
            let producers: Vec<usize> = (0..self.nodes.len())
                .filter(|&i| {
                    if self.real {
                        self.nodes[i].produces_real(&job.id, real)
                    } else {
                        self.nodes[i].produces(&job.id)
                    }
                })
                .collect();
            if !self.strict {
                if producers.len() > 1 {
                    self.overlaps += 1;
                }
                continue;
            }
            if producers.len() > 1 {
                for l in &self.log {
                    eprintln!("{l}");
                }
            }
            assert!(
                producers.len() <= 1,
                "seed {}: {} produced by {producers:?} at {real} ms",
                self.seed,
                job.id
            );
        }
    }

    /// Runs one schedule; returns the moves and the overlaps counted (when not strict).
    fn run_with(mut sim: Self) -> (usize, usize) {
        let seed = sim.seed;
        let calm_after = 90_000;
        sim.plan_controllers(calm_after);
        // After the chaos one controller stays for good, and the network is whole.
        let last_end = sim.controllers.last().map_or(0, |c| c.end);
        let start = last_end.max(calm_after) + LEASE_MS;
        let end = start + 30_000;
        sim.controllers.push(Controller {
            node: 0,
            term: sim.controllers.len() as u64 + 1,
            start,
            end: u64::MAX,
            table: Table::default(),
            seen: BTreeMap::new(),
            adopted: false,
        });
        let jobs = sim.jobs.clone();
        let ungated = sim.ungated;
        let mut real = 0;
        while real < end {
            sim.chaos(real, calm_after);
            for event in sim.events.remove(&real).unwrap_or_default() {
                sim.deliver(real, event);
            }
            if let Some(c) = sim.current(real) {
                let since = real - sim.controllers[c].start;
                if since.is_multiple_of(1000) {
                    sim.controller_round(c, real);
                }
                let me = sim.controllers[c].node;
                for i in (0..sim.nodes.len()).filter(|&i| i != me) {
                    if (real + 1000 - sim.nodes[i].phase).is_multiple_of(1000) {
                        let sent = sim.nodes[i].local(real);
                        sim.send(
                            real,
                            i,
                            me,
                            Event::NodePollArrives {
                                ctl: c,
                                node: i,
                                sent,
                            },
                        );
                    }
                }
            }
            for i in 0..sim.nodes.len() {
                let stop = sim.rng.below(sim.max_stop_ms / STEP_MS + 1) * STEP_MS;
                let id = format!("n{i}");
                sim.nodes[i].ungated = ungated;
                if sim.real {
                    sim.nodes[i].advance_real(&id, &jobs, real, stop);
                } else {
                    sim.nodes[i].advance(&id, &jobs, real, stop);
                }
                if (real + 1000 - sim.nodes[i].phase + 250).is_multiple_of(1000) {
                    if sim.real {
                        sim.nodes[i].refresh_real(&id, &jobs, real);
                    } else {
                        let from_running = sim.from_running;
                        sim.nodes[i].refresh(&id, real, from_running);
                    }
                }
            }
            sim.check(real);
            real += STEP_MS;
        }
        if !sim.strict {
            return (sim.moves, sim.overlaps);
        }
        // Liveness: once healed, every exclusive job runs on exactly one node, every other
        // job on at least one.
        for j in &sim.jobs {
            let producers = (0..sim.nodes.len())
                .filter(|&i| {
                    if sim.real {
                        // A non-exclusive job has no gate: it runs where its stream runs.
                        !sim.nodes[i].crashed
                            && sim.nodes[i].data.contains_key(&j.id)
                            && (!j.is_exclusive() || sim.nodes[i].produces_real(&j.id, end))
                    } else {
                        sim.nodes[i].produces(&j.id)
                    }
                })
                .count();
            let ok = if j.is_exclusive() {
                producers == 1
            } else {
                producers >= 1
            };
            if !ok {
                for l in &sim.log {
                    eprintln!("{l}");
                }
            }
            assert!(
                ok,
                "seed {seed}: {} runs on {producers} nodes after the heal",
                j.id
            );
        }
        (sim.moves, 0)
    }
}

fn schedules(default: u64) {
    schedules_with(default, |_| {});
}

fn schedules_with(default: u64, setup: impl Fn(&mut Sim)) {
    schedules_part(default, (1, 1), setup);
}

/// Part `part.0` of `part.1` of the schedules `1..=default`: the schedules whose number
/// leaves remainder `part.0 - 1` divided by `part.1`. The parts of one schedule set are
/// separate tests, so a long set runs in parallel; together they run every schedule once.
fn schedules_part(default: u64, part: (u64, u64), setup: impl Fn(&mut Sim)) {
    let schedules: u64 = std::env::var("GAMMITY_PLACEMENT_SIM_SCHEDULES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default);
    let (k, of) = part;
    let mut moves = 0;
    let mut seeds = BTreeSet::new();
    for seed in (1..=schedules).filter(|s| s % of == k - 1) {
        let seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        seeds.insert(seed);
        let mut sim = Sim::new(seed);
        setup(&mut sim);
        moves += Sim::run_with(sim).0;
    }
    // The schedules exercised failover, drains and moves, not only a quiet cluster.
    assert!(
        moves >= seeds.len(),
        "only {moves} moves in {schedules} schedules"
    );
}

#[test]
fn exclusive_jobs_never_run_twice_through_failures_and_controller_changes() {
    schedules(300);
}

/// The same with 3,000 schedules (the slow set of `.config/nextest.toml`), in six parts of 500
/// that run in parallel.
mod exclusive_jobs_never_run_twice_in_3000_schedules {
    use super::schedules_part;

    const PARTS: u64 = 6;

    #[test]
    fn part_1() {
        schedules_part(3000, (1, PARTS), |_| {});
    }

    #[test]
    fn part_2() {
        schedules_part(3000, (2, PARTS), |_| {});
    }

    #[test]
    fn part_3() {
        schedules_part(3000, (3, PARTS), |_| {});
    }

    #[test]
    fn part_4() {
        schedules_part(3000, (4, PARTS), |_| {});
    }

    #[test]
    fn part_5() {
        schedules_part(3000, (5, PARTS), |_| {});
    }

    #[test]
    fn part_6() {
        schedules_part(3000, (6, PARTS), |_| {});
    }
}

/// The abstract model of task 15.6 (reports from the table plus what still sends, outputs
/// that stop within 400 ms): still safe.
#[test]
fn the_abstract_running_set_model_is_safe_too() {
    schedules_with(300, |sim| {
        sim.real = false;
        sim.max_stop_ms = MAX_STOP_MS;
    });
}

/// Why task 15.7 reports the running set and gates outputs, kept visible: in the abstract
/// model, a node that reports from its table only (not from what it still sends) drops a job
/// from its report the moment it applies a table without it, while its output may take
/// longer to go quiet than the controller takes to start it elsewhere; with outputs that
/// take up to 3 s to stop, the schedules find overlaps. The real path (the default above)
/// has streams that take as long to stop and finds none: the gate closes when the table is
/// applied, and the report says `fenced` only once every gate of the job is closed.
#[test]
fn table_only_reports_leave_a_gap_without_gates() {
    let mut overlaps = 0;
    for seed in 1..=300_u64 {
        let mut sim = Sim::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        sim.real = false;
        sim.from_running = false;
        sim.strict = false;
        sim.max_stop_ms = 3000;
        overlaps += Sim::run_with(sim).1;
    }
    assert!(
        overlaps > 0,
        "the table-only model no longer overlaps: check whether reporting changed"
    );
}

/// The real path sees the gate: with every gate open (only the stream's own stop, up to 3 s,
/// ends an output) the same schedules find overlaps.
#[test]
fn without_gates_the_real_path_overlaps() {
    let mut overlaps = 0;
    for seed in 1..=300_u64 {
        let mut sim = Sim::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        sim.ungated = true;
        sim.strict = false;
        overlaps += Sim::run_with(sim).1;
    }
    assert!(overlaps > 0, "the simulation does not see the gates");
}

/// Multiplex jobs (`mux:<id>`): gated push multiplexes and one with a Simulcrypt service
/// (it stops while its node is not fenced in), through the same failures and controller
/// changes. No multiplex is ever sent by two nodes at once.
#[test]
fn multiplex_jobs_never_run_twice() {
    schedules_with(300, |sim| {
        let ids: Vec<String> = (0..sim.nodes.len()).map(|i| format!("n{i}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut jobs = Vec::new();
        for i in 0..3 {
            let mut j = job(&format!("mux:m{i}"), &refs);
            j.kind = super::jobs::JobKind::Mux;
            j.exclusive = vec!["push output mc (udp)".to_owned()];
            jobs.push(j);
        }
        let mut scrambled = job("mux:scr", &refs);
        scrambled.kind = super::jobs::JobKind::Mux;
        scrambled.exclusive = vec!["push output mc (udp)".to_owned(), "simulcrypt".to_owned()];
        scrambled.slow_stop = true;
        jobs.push(scrambled);
        jobs.push(job("ingest:web", &refs));
        sim.jobs = jobs;
    });
}
