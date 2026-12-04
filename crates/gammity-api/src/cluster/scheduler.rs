//! The scheduler of the controller (AD-49, task 15.6): sticky bin packing with hard
//! constraints, failover, fencing of exclusive jobs, drain, manual moves and guarded
//! rebalancing, as one pure function.
//!
//! [`schedule`] takes the jobs, the facts of every node, the previous table and the time,
//! and returns the next table and the moves it made. It does no I/O, reads no clock and
//! iterates only ordered maps, so the same inputs always give the same output, and every job
//! ends up either assigned or pending with a reason. A round is bounded: each job is looked
//! at once against each member of its group, a drain moves at most one job per node, and a
//! rebalance at most [`MAX_REBALANCE_MOVES`] jobs.
//!
//! The rules, in the order a round applies them:
//!
//! 1. **Adoption.** When the previous table is of another term (a new controller), it is
//!    rebuilt from the jobs the nodes report ([`adopt`]), so a controller change reshuffles
//!    nothing.
//! 2. **Keep.** A job stays on its node while the node is a member of its group, still meets
//!    its constraints and is `up` or `suspect`. A healthy job never moves unless asked.
//! 3. **Failover.** A job of a `down` (or `unauthorized`/`incompatible`) node is placed
//!    again; an exclusive one only once the node must have stopped it itself (`fence_ms`
//!    after it was last seen, see [`Settings::fence_ms`]).
//! 4. **Placement.** Unassigned jobs in priority order (higher first, then id): the
//!    candidates are the members of the job's group that are `up`, not draining, have its
//!    adapters, are in its zone, hold no other replica of the same archive and have room;
//!    the one with the most free capacity in its scarcest resource wins (then fewer jobs,
//!    then the lower id). An exclusive job is only placed when no other node may still run
//!    it. Placement comes before the voluntary moves below, so they never take the room a
//!    failover needs.
//! 5. **Requests.** Manual moves (`POST /cluster/jobs/{id}/move`).
//! 6. **Drain.** One job per draining node at a time: make-before-break for a non-exclusive
//!    job (the old node keeps it until the new one reports it on air, or for
//!    [`Settings::handover_timeout_ms`]), break-before-make for an exclusive one.
//! 7. **Rebalance.** On request, or by itself in `auto` mode (one job per
//!    [`Settings::auto_interval_ms`], only when a node is above 85% and another member of
//!    the group below 50%). Exclusive jobs never move for balance, nor do ladders that want a
//!    GPU.
//!
//! **Inline transcoders** (AD-75) prefer the node that runs the ingest job of their source
//! ([`Job::near`]) among equally good candidates (same tier, room within [`NEAR_TOLERANCE`]),
//! so a stream is not carried over the link between ingest and transcoding without need.
//!
//! **Transcode ladders** (AD-48, task 15.8) are placed by what a node really has: the
//! capabilities of its probe are a constraint (a ladder that needs `hevc_nvenc` never lands on
//! a node without it), GPU sessions and memory are counted per GPU on top of what the node
//! already carries ([`super::ladder`]), and the best fit wins: a node where the whole ladder
//! runs on GPUs comes before one that must encode part of it on the CPU, which comes before
//! one that encodes all of it there. The CPU is a last resort, not a tie-breaker. What the
//! node reports a running ladder to hold replaces the estimate. A ladder that runs with a
//! degraded GPU moves to a node where it fits on GPUs (rule 5b), and a job that has moved is
//! not moved again for [`TRANSCODE_HOLD_MS`] for such a reason, so ladders do not hop
//! between nodes when two of them keep failing.
//!
//! **GPU upgrade** (rule 5c): a ladder that asks for a GPU but runs on the CPU (no GPU node
//! had room when it was placed, or the GPU node joined late, as after a cold start of the
//! cluster) moves once to a node where the whole ladder fits on GPUs, make-before-break, so
//! viewers see no gap. Guarded against flapping: a node must have had the room for
//! [`Settings::gpu_upgrade_after_ms`] (hysteresis), a ladder moves this way at most once per
//! [`GPU_UPGRADE_HOLD_MS`], one move leaves and one reaches a node per round, and a ladder an
//! operator moved by hand, an exclusive one and one with `placement.gpu_upgrade: false` never
//! move for it. `cluster.scheduler.gpu_upgrade: false` switches the rule off.

use std::collections::{BTreeMap, BTreeSet};

use gammity_config::model::RebalanceMode;
use serde::{Deserialize, Serialize};

use super::capacity::{self, Amount, Health, JobState, NodeFacts};
use super::jobs::{Demand, Job, TranscodeDemand};
use super::ladder::{self, GpuLoad, Plan, Tier};
use super::table::{Entry, Pending, PendingCode, Table, same_pending};

/// Most jobs one rebalance moves.
pub const MAX_REBALANCE_MOVES: usize = 32;

/// Utilisation above which `auto` rebalancing takes a job off a node.
pub const AUTO_HIGH: f64 = 0.85;

/// Utilisation below which `auto` rebalancing may move a job to a node.
pub const AUTO_LOW: f64 = 0.5;

/// How much less room (a share of the scarcest resource) the preferred node of a job
/// ([`Job::near`]) may have than the best candidate and still count as equally good: the soft
/// preference of an inline transcoder for the node that ingests its source is a tie-break,
/// never a reason to take a clearly fuller node or a worse GPU tier.
pub const NEAR_TOLERANCE: f64 = 0.05;

/// How long a job stays where it is after it got a node, before a ladder moves for a degraded
/// GPU (10 minutes): a ladder is not moved back and forth between two nodes whose GPUs keep
/// failing in turn.
pub const TRANSCODE_HOLD_MS: u64 = 600_000;

/// How long after a ladder moved to a GPU node (rule 5c) it may move that way again (10
/// minutes).
pub const GPU_UPGRADE_HOLD_MS: u64 = 600_000;

/// How long a node must have had room for a ladder on its GPUs before the ladder moves there
/// by default (`cluster.scheduler.gpu_upgrade_after_s`).
pub const GPU_UPGRADE_AFTER_MS: u64 = 120_000;

/// The tunables of the scheduler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// How long after a node was last seen an exclusive job of it is placed elsewhere:
    /// `lease_ms` (after which the node stops it itself) plus a margin for clock rates and
    /// poll intervals.
    pub fence_ms: u64,
    /// Longest the old node of a make-before-break handover keeps a job when the new node
    /// never reports it on air.
    pub handover_timeout_ms: u64,
    /// `cluster.scheduler.rebalance`.
    pub rebalance: RebalanceMode,
    /// Shortest time between two moves of `auto` rebalancing.
    pub auto_interval_ms: u64,
    /// `cluster.scheduler.gpu_upgrade`: rule 5c is on.
    pub gpu_upgrade: bool,
    /// `cluster.scheduler.gpu_upgrade_after_s`, in milliseconds: how long a node must have
    /// had room for a ladder on its GPUs before the ladder moves there.
    pub gpu_upgrade_after_ms: u64,
}

impl Settings {
    /// The settings for a cluster with `lease_ms`.
    #[must_use]
    pub fn for_lease(lease_ms: u64, rebalance: RebalanceMode) -> Self {
        Self {
            fence_ms: fence_ms(lease_ms),
            handover_timeout_ms: 30_000,
            rebalance,
            auto_interval_ms: 30_000,
            gpu_upgrade: true,
            gpu_upgrade_after_ms: GPU_UPGRADE_AFTER_MS,
        }
    }

    /// These settings with `cluster.scheduler.gpu_upgrade` and `gpu_upgrade_after_s`.
    #[must_use]
    pub fn with_gpu_upgrade(mut self, on: bool, after_s: u32) -> Self {
        self.gpu_upgrade = on;
        self.gpu_upgrade_after_ms = u64::from(after_s) * 1000;
        self
    }
}

/// What rule 5c remembers between rounds (the controller keeps it, like the time of the last
/// `auto` rebalance; a new controller starts empty).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GpuUpgrades {
    /// Per job that runs on the CPU: since when a node has had room for it on GPUs (the
    /// controller's clock). A round without such a node forgets it.
    pub room_since: BTreeMap<String, u64>,
    /// Per job: when it last moved to a GPU node (kept for [`GPU_UPGRADE_HOLD_MS`]).
    pub last_ms: BTreeMap<String, u64>,
}

/// How far a node's fence may end after the controller's "last heard" time through
/// measurement alone: clock reads at whole milliseconds, the poll's send time taken just
/// before the request leaves, the controller's age taken at its round (not at the answer).
pub const FENCE_ESTIMATE_ERROR_MS: u64 = 500;

/// The longest a node may take from the end of its fence (or from applying a table without
/// the job) until the exclusive output has actually stopped sending. Stage derivation (task
/// 15.7) must gate exclusive outputs within this.
pub const FENCE_STOP_LATENCY_MS: u64 = 500;

/// How long after the controller last heard from a node an exclusive job of that node may be
/// placed elsewhere. The budget, explicitly:
///
/// - `lease_ms`: the node's fence ends at most `lease_ms` after the controller last heard
///   from it (see `assignments::fence_until`);
/// - [`FENCE_ESTIMATE_ERROR_MS`]: measurement error of that bound;
/// - [`FENCE_STOP_LATENCY_MS`]: the node's time to actually stop sending;
/// - 10% of `lease_ms`: clock rate drift between the two machines (rates may differ by up
///   to 1%; 10% leaves room for a VM whose clock runs off).
#[must_use]
pub fn fence_ms(lease_ms: u64) -> u64 {
    lease_ms + FENCE_ESTIMATE_ERROR_MS + FENCE_STOP_LATENCY_MS + lease_ms / 10
}

/// The extra time a node may take to release an exclusive job that is exclusive for more
/// than its gated push outputs (a tuner, Simulcrypt; task 15.7): such a job is stopped by
/// stopping its stream, not by a gate. The budget: the node's stage loop sees the end of the
/// fence within 250 ms, the run loop applies the change (up to 2 s behind a config change),
/// the streams of every such job stop together (their tasks and outputs are cancelled at
/// once and get one deadline of 1.5 stop timeouts, 1.5 s, before they are aborted: the time
/// does not grow with the number of streams), and a source lingers in the source registry
/// for up to 5 s more (the node keeps reporting the job meanwhile): 8.75 s, plus a margin.
pub const SLOW_STOP_MS: u64 = 10_000;

/// The fence of `job`: [`Settings::fence_ms`], plus [`SLOW_STOP_MS`] for a job that stops
/// slowly ([`Job::stops_slowly`]).
#[must_use]
pub fn fence_of(settings: &Settings, job: &Job) -> u64 {
    if job.stops_slowly() {
        settings.fence_ms + SLOW_STOP_MS
    } else {
        settings.fence_ms
    }
}

/// A manual move of one job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRequest {
    /// The job.
    pub job: String,
    /// The node to move it to; `None`: the best other candidate.
    pub to: Option<String>,
}

/// What an operator asked for in this round.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Requests {
    /// Manual moves.
    pub moves: Vec<MoveRequest>,
    /// Rebalance every group now.
    pub rebalance: bool,
}

/// Why a job got a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveCause {
    /// A job that had no node.
    Placed,
    /// Its node is down.
    Failover,
    /// Its node no longer meets the job's constraints (left the group, lost an adapter).
    Invalid,
    /// Its node drains.
    Drain,
    /// Rebalancing.
    Rebalance,
    /// A manual move.
    Manual,
    /// A transcode ladder runs with a degraded GPU and another node has room for it on GPUs.
    GpuDegraded,
    /// A transcode ladder runs on the CPU and another node has had room for it on GPUs.
    GpuUpgrade,
}

impl MoveCause {
    /// The name in the API and in events.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Placed => "placed",
            Self::Failover => "failover",
            Self::Invalid => "invalid",
            Self::Drain => "drain",
            Self::Rebalance => "rebalance",
            Self::Manual => "manual",
            Self::GpuDegraded => "gpu_degraded",
            Self::GpuUpgrade => "gpu_upgrade",
        }
    }
}

/// One job that got a node, or that left one on its way to another (break-before-make).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    /// The job.
    pub job: String,
    /// The node it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The node it gets (for an exclusive job leaving a live node: the node it will get
    /// once the old one stopped it).
    pub to: String,
    /// Why.
    pub cause: MoveCause,
}

/// A request that could not be carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// The job.
    pub job: String,
    /// Why, for people.
    pub reason: String,
}

/// Everything one round looks at.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The jobs, any order.
    pub jobs: &'a [Job],
    /// Every node of the cluster.
    pub nodes: &'a [NodeFacts],
    /// The table of the previous round (another term: adopted from the reports instead).
    pub previous: &'a Table,
    /// The controller's term.
    pub term: u64,
    /// The controller's clock, Unix milliseconds.
    pub now_ms: u64,
    /// How long this controller has been controller, milliseconds: a node it has not seen
    /// in this term counts as last seen when the term began.
    pub term_age_ms: u64,
    /// Tunables.
    pub settings: &'a Settings,
    /// What an operator asked for.
    pub requests: &'a Requests,
    /// When `auto` rebalancing last moved a job.
    pub last_auto_ms: Option<u64>,
    /// What rule 5c remembered from the previous round.
    pub upgrades: &'a GpuUpgrades,
}

/// What one round decided.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Output {
    /// The next table.
    pub table: Table,
    /// The jobs that got a node (or left one for a chosen node), in decision order.
    pub moves: Vec<Move>,
    /// Requests that were refused.
    pub refused: Vec<Refusal>,
    /// Whether `auto` rebalancing moved a job.
    pub auto_moved: bool,
    /// What rule 5c remembers for the next round.
    pub upgrades: GpuUpgrades,
}

/// Rebuilds a table of `term` from what the nodes report (AD-49, start of a term): every
/// reported job keeps its node and its generation. A job reported by several nodes goes to
/// the one that runs it as assigned (not as the old side of a handover) with the highest
/// generation, then the lower node id; a live node that reports it as the old side of a
/// handover stays that.
///
/// An exclusive job that its node reports only as `fenced` (it stopped it while there was no
/// controller) is not adopted as running: a newer holder this controller has not heard from
/// yet might still run it. It waits as `fencing` with that node as its target and goes back
/// there (with a new generation) once no other node can still run it.
#[must_use]
pub fn adopt(nodes: &[NodeFacts], jobs: &[Job], term: u64, now_ms: u64) -> Table {
    let exclusive: BTreeSet<&str> = jobs
        .iter()
        .filter(|j| j.is_exclusive())
        .map(|j| j.id.as_str())
        .collect();
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    let mut ordered: Vec<&NodeFacts> = nodes.iter().collect();
    ordered.sort_by(|a, b| a.id.cmp(&b.id));
    let mut fenced: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for node in &ordered {
        for (job, r) in node.jobs.iter().filter(|(_, r)| !r.handover) {
            if r.unheld_failure() {
                continue;
            }
            if !r.active() && exclusive.contains(job.as_str()) {
                if fenced.get(job).is_none_or(|(g, _)| r.generation > *g) {
                    fenced.insert(job.clone(), (r.generation, node.id.clone()));
                }
                continue;
            }
            let better = entries.get(job).is_none_or(|e| r.generation > e.generation);
            if better {
                entries.insert(
                    job.clone(),
                    Entry {
                        node: node.id.clone(),
                        generation: r.generation,
                        handover_from: None,
                        exclusive: exclusive.contains(job.as_str()),
                        since_ms: now_ms,
                        fenced_since_ms: None,
                        cause: None,
                    },
                );
            }
        }
    }
    for node in ordered.iter().filter(|n| n.health.alive()) {
        for (job, r) in node.jobs.iter().filter(|(_, r)| r.handover && r.active()) {
            if let Some(e) = entries.get_mut(job)
                && e.handover_from.is_none()
                && e.node != node.id
                && e.generation == r.generation
                && !e.exclusive
            {
                e.handover_from = Some(node.id.clone());
            }
        }
    }
    let generation = nodes
        .iter()
        .map(|n| n.table.1)
        .chain(entries.values().map(|e| e.generation))
        .max()
        .unwrap_or(0);
    let pending = fenced
        .into_iter()
        .filter(|(job, _)| !entries.contains_key(job))
        .map(|(job, (_, node))| {
            (
                job,
                Pending {
                    code: PendingCode::Fencing,
                    message: format!(
                        "exclusive: {node} stopped it without a controller; it goes back there once no other node can run it"
                    ),
                    node: None,
                    after_generation: 0,
                    target: Some(node),
                    since_ms: now_ms,
                },
            )
        })
        .collect();
    Table {
        term,
        generation,
        entries,
        pending,
    }
}

/// The state of one round.
struct Round<'a> {
    input: Input<'a>,
    nodes: BTreeMap<&'a str, &'a NodeFacts>,
    jobs: BTreeMap<&'a str, &'a Job>,
    /// The generation of anything this round changes.
    next_gen: u64,
    load: BTreeMap<String, Amount>,
    /// What is taken on the GPUs of each node that reported its transcoding: what the node
    /// carries that this controller does not place, plus the ladders charged so far.
    gpu_load: BTreeMap<String, Vec<GpuLoad>>,
    count: BTreeMap<String, usize>,
    /// `(spread key, node)` pairs taken.
    spread: BTreeSet<(String, String)>,
    entries: BTreeMap<String, Entry>,
    pending: BTreeMap<String, Pending>,
    moves: Vec<Move>,
    refused: Vec<Refusal>,
    /// Jobs that changed node in this round (not moved twice).
    touched: BTreeSet<String>,
    /// Exclusive jobs that left a node in this round: that node may still run them.
    leaving: BTreeMap<String, String>,
    /// Exclusive jobs whose node may still run them until a fence has passed from now: a
    /// node no longer in the cluster, or one that kept them fenced (on a report that may be
    /// stale).
    missing: BTreeMap<String, String>,
    /// Where a job should go back to when it is placed in this round.
    hint: BTreeMap<String, String>,
    /// A node a job must not be placed on in this round (it keeps it fenced).
    avoid: BTreeMap<String, String>,
    previous: &'a Table,
    /// Rule 5c's memory for the next round.
    upgrades: GpuUpgrades,
}

/// One round of the scheduler (see the module documentation).
#[must_use]
pub fn schedule(input: Input<'_>) -> Output {
    let adopted;
    let previous = if input.previous.term == input.term {
        input.previous
    } else {
        adopted = adopt(input.nodes, input.jobs, input.term, input.now_ms);
        &adopted
    };
    let term_changed = input.previous.term != input.term;
    let base_gen = previous
        .generation
        .max(input.previous.generation)
        .max(input.nodes.iter().map(|n| n.table.1).max().unwrap_or(0));
    let mut round = Round {
        input,
        nodes: input.nodes.iter().map(|n| (n.id.as_str(), n)).collect(),
        jobs: input.jobs.iter().map(|j| (j.id.as_str(), j)).collect(),
        next_gen: base_gen + 1,
        load: input
            .nodes
            .iter()
            .map(|n| (n.id.clone(), [0.0; 4]))
            .collect(),
        gpu_load: input
            .nodes
            .iter()
            .filter_map(|n| Some((n.id.clone(), ladder::baseline(n.transcode.as_ref()?))))
            .collect(),
        count: input.nodes.iter().map(|n| (n.id.clone(), 0)).collect(),
        spread: BTreeSet::new(),
        entries: BTreeMap::new(),
        pending: BTreeMap::new(),
        moves: Vec::new(),
        refused: Vec::new(),
        touched: BTreeSet::new(),
        leaving: BTreeMap::new(),
        missing: BTreeMap::new(),
        hint: BTreeMap::new(),
        avoid: BTreeMap::new(),
        previous,
        upgrades: GpuUpgrades::default(),
    };
    let order = round.order();
    let mut unassigned: Vec<(&Job, Option<String>, MoveCause)> = Vec::new();
    for job in &order {
        match round.keep(job) {
            Keep::Kept => {}
            Keep::Place(from, cause) => unassigned.push((job, from, cause)),
        }
    }
    // Jobs without a node first: a voluntary move never takes the room a failover needs.
    for (job, from, cause) in unassigned {
        round.place(job, from, cause);
    }
    round.requests();
    round.gpu_degraded();
    round.gpu_upgrade();
    round.drain();
    let auto_moved = round.rebalance();
    let mut table = Table {
        term: input.term,
        generation: base_gen,
        entries: round.entries,
        pending: round.pending,
    };
    let changed = term_changed
        || table.entries != previous.entries
        || !same_pending(&table.pending, &previous.pending);
    if changed {
        table.generation = round.next_gen;
    } else {
        table.generation = previous.generation.max(input.previous.generation);
    }
    Output {
        table,
        moves: round.moves,
        refused: round.refused,
        auto_moved,
        upgrades: round.upgrades,
    }
}

enum Keep {
    Kept,
    Place(Option<String>, MoveCause),
}

impl<'a> Round<'a> {
    /// The jobs, higher priority first, then by id.
    fn order(&self) -> Vec<&'a Job> {
        let mut jobs: Vec<&'a Job> = self.jobs.values().copied().collect();
        jobs.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
        jobs
    }

    /// The demand of `job`, measured on `node` when it reports a bitrate. A ladder takes the
    /// cores its plan on the node needs (what the node reports once it runs).
    fn demand(&self, job: &Job, node: &str) -> Demand {
        let measured = self
            .nodes
            .get(node)
            .and_then(|n| n.jobs.get(&job.id))
            .and_then(|r| r.mbps);
        let mut d = match measured {
            Some(m) => job.demand.with_measured(job.kind, m),
            None => job.demand,
        };
        if let Some(Ok(plan)) = self.nodes.get(node).and_then(|n| self.plan_on(job, n)) {
            d.cpu = plan.cores;
        }
        d
    }

    /// Where the ladder of `job` would run on `node` given what is taken now: `None` for a job
    /// that is not a ladder or a node that has not reported its capabilities (they are not
    /// checked then). Once the node reports the job running, its plan is what the worker
    /// holds.
    fn plan_on(&self, job: &Job, node: &NodeFacts) -> Option<Result<Plan, String>> {
        let t = job.transcode_on(&node.id)?;
        let nt = node.transcode.as_ref()?;
        let running = node
            .jobs
            .get(&job.id)
            .is_some_and(capacity::Reported::active);
        if running
            && let Some(plan) = nt
                .jobs
                .get(&job.id)
                .and_then(|u| ladder::measured(t, nt, u))
        {
            return Some(Ok(plan));
        }
        let load = self.gpu_load.get(&node.id).map_or(&[][..], Vec::as_slice);
        Some(ladder::plan(t, nt, load))
    }

    /// How well the ladder of `job` fits `node`, and the free share of the scarcest GPU after
    /// it (1 when it uses none). A ladder on a node whose capabilities are unknown fits
    /// partly: a node that is known to have a GPU for it is better.
    fn fit_of(&self, job: &Job, node: &NodeFacts) -> Result<(Tier, f64), String> {
        match self.plan_on(job, node) {
            Some(Ok(plan)) => {
                let head = node.transcode.as_ref().map_or(1.0, |nt| {
                    let load = self.gpu_load.get(&node.id).map_or(&[][..], Vec::as_slice);
                    plan.gpu_headroom(nt, load)
                });
                Ok((plan.tier, head))
            }
            Some(Err(why)) => Err(why),
            None if job
                .transcode_on(&node.id)
                .is_some_and(TranscodeDemand::wants_gpu) =>
            {
                Ok((Tier::Partial, 1.0))
            }
            None => Ok((Tier::Full, 1.0)),
        }
    }

    fn charge(&mut self, job: &Job, node: &str) {
        let plan = self
            .nodes
            .get(node)
            .and_then(|n| self.plan_on(job, n))
            .and_then(Result::ok);
        if let (Some(plan), Some(load)) = (plan, self.gpu_load.get_mut(node)) {
            ladder::apply(load, &plan);
        }
        let d = self.demand(job, node);
        if let Some(l) = self.load.get_mut(node) {
            *l = capacity::add(*l, &d);
        }
        if let Some(c) = self.count.get_mut(node) {
            *c += 1;
        }
        if let Some(key) = &job.spread {
            self.spread.insert((key.clone(), node.to_owned()));
        }
    }

    /// How long ago `node` was last seen, counting a node not seen in this term as seen when
    /// the term began.
    fn age(&self, node: &NodeFacts) -> u64 {
        let term = self.input.term_age_ms;
        node.seen_ms_ago.map_or(term, |s| s.min(term))
    }

    /// Whether `node` is a member of `job`'s group and meets its constraints.
    fn meets(job: &Job, node: &NodeFacts) -> bool {
        job.candidates.contains(&node.id)
            && !job.refused.contains_key(&node.id)
            && job.adapters.iter().all(|a| node.tuners.contains(a))
            && job
                .zone
                .as_ref()
                .is_none_or(|z| node.zone.as_ref() == Some(z))
            && Self::capable(job, node).is_ok()
    }

    /// Whether the node has what a ladder needs of ffmpeg and its GPUs (a node that has not
    /// reported its capabilities is not checked).
    fn capable(job: &Job, node: &NodeFacts) -> Result<(), String> {
        match (job.transcode_on(&node.id), &node.transcode) {
            (Some(t), Some(nt)) => ladder::supports(t, nt),
            _ => Ok(()),
        }
    }

    /// Rule 2 and 3 for one job.
    fn keep(&mut self, job: &'a Job) -> Keep {
        let Some(prev) = self.previous.entries.get(&job.id) else {
            return Keep::Place(None, MoveCause::Placed);
        };
        let Some(node) = self.nodes.get(prev.node.as_str()).copied() else {
            // Removed from cluster.nodes: it may still run the job until it fenced itself.
            if job.is_exclusive() {
                self.missing.insert(job.id.clone(), prev.node.clone());
            }
            return Keep::Place(Some(prev.node.clone()), MoveCause::Invalid);
        };
        if !Self::meets(job, node) {
            if job.is_exclusive() && self.may_run(node, job) {
                self.leaving.insert(job.id.clone(), node.id.clone());
            }
            return Keep::Place(Some(node.id.clone()), MoveCause::Invalid);
        }
        // The node cannot run it (task 15.7: an adapter without its device): elsewhere, and
        // not back there in this round.
        if node
            .jobs
            .get(&job.id)
            .is_some_and(|r| r.state == JobState::Failed)
        {
            if job.is_exclusive() && self.may_run(node, job) {
                self.leaving.insert(job.id.clone(), node.id.clone());
            }
            self.avoid.insert(job.id.clone(), node.id.clone());
            return Keep::Place(Some(node.id.clone()), MoveCause::Invalid);
        }
        let fence = fence_of(self.input.settings, job);
        if job.is_exclusive()
            && let Some(old) = prev.handover_from.as_ref()
        {
            // It became exclusive during a make-before-break move: the new side stops, the
            // job goes back to the old side (which still runs it) once the new one stopped.
            self.leaving.insert(job.id.clone(), node.id.clone());
            if let Some(old_node) = self.nodes.get(old.as_str())
                && old_node.health == Health::Up
                && Self::meets(job, old_node)
            {
                self.hint.insert(job.id.clone(), old.clone());
            }
            return Keep::Place(Some(node.id.clone()), MoveCause::Invalid);
        }
        if !node.health.alive() {
            let fenced_off = self.age(node) >= fence;
            if !job.is_exclusive() || fenced_off {
                return Keep::Place(Some(node.id.clone()), MoveCause::Failover);
            }
        }
        let mut entry = prev.clone();
        entry.exclusive = job.is_exclusive();
        // A node that answers but keeps an exclusive job fenced (it does not hear the
        // controller: a one-way partition, another protocol version) loses it after the fence.
        let fenced = job.is_exclusive()
            && node
                .jobs
                .get(&job.id)
                .is_some_and(|r| r.state == JobState::Fenced);
        if fenced {
            let since = prev.fenced_since_ms.unwrap_or(self.input.now_ms);
            if self.input.now_ms.saturating_sub(since) >= fence {
                // The report may be a second or two old: the node may have heard the
                // controller since. It waits as `fencing` on the node for another fence_ms
                // before it goes anywhere, and then not back to this node.
                self.missing.insert(job.id.clone(), node.id.clone());
                self.avoid.insert(job.id.clone(), node.id.clone());
                return Keep::Place(Some(node.id.clone()), MoveCause::Failover);
            }
            entry.fenced_since_ms = Some(since);
        } else {
            entry.fenced_since_ms = None;
        }
        if let Some(old) = entry.handover_from.clone() {
            let done = self.handover_done(job, &entry, &old);
            if done {
                entry.handover_from = None;
            }
        }
        if let Some(old) = entry.handover_from.clone() {
            // The old side still runs it.
            self.charge(job, &old);
        }
        self.charge(job, &node.id);
        self.entries.insert(job.id.clone(), entry);
        Keep::Kept
    }

    /// Whether `node` may still run a job it had: it answers, or stopped answering less than
    /// `fence_ms` ago.
    fn may_run(&self, node: &NodeFacts, job: &Job) -> bool {
        node.health.alive() || self.age(node) < fence_of(self.input.settings, job)
    }

    /// Whether the handover of `entry` from `old` is over: the new node reports the job on
    /// air with this generation, the old node is gone, or the handover took too long.
    fn handover_done(&self, job: &Job, entry: &Entry, old: &str) -> bool {
        let on_air = self
            .nodes
            .get(entry.node.as_str())
            .and_then(|n| n.jobs.get(&job.id))
            .is_some_and(|r| {
                r.state == JobState::Running && r.generation == entry.generation && !r.handover
            });
        let old_gone = self.nodes.get(old).is_none_or(|n| !n.health.alive());
        let timed_out = self.input.now_ms.saturating_sub(entry.since_ms)
            >= self.input.settings.handover_timeout_ms;
        on_air || old_gone || timed_out
    }

    /// The nodes that could take `job` now (rule 4), excluding `except`, best first.
    fn candidates(
        &self,
        job: &Job,
        except: Option<&str>,
    ) -> Result<Vec<&'a NodeFacts>, (PendingCode, String)> {
        if job.candidates.is_empty() {
            return Err((
                PendingCode::NoGroup,
                format!("group {:?} does not exist or has no members", job.group),
            ));
        }
        let mut eligible = Vec::new();
        let mut reasons: BTreeSet<String> = BTreeSet::new();
        for id in &job.candidates {
            if Some(id.as_str()) == except {
                continue;
            }
            let Some(node) = self.nodes.get(id.as_str()).copied() else {
                reasons.insert(format!("{id}: not a cluster node"));
                continue;
            };
            if let Some(why) = job.refused.get(id) {
                reasons.insert(format!("{id}: {why}"));
            } else if node.health != Health::Up {
                reasons.insert(format!("{id}: not up"));
            } else if node.draining {
                reasons.insert(format!("{id}: draining"));
            } else if let Some(a) = job.adapters.iter().find(|a| !node.tuners.contains(*a)) {
                reasons.insert(format!("{id}: no adapter {a}"));
            } else if job
                .zone
                .as_ref()
                .is_some_and(|z| node.zone.as_ref() != Some(z))
            {
                reasons.insert(format!("{id}: other zone"));
            } else if let Err(why) = Self::capable(job, node) {
                reasons.insert(format!("{id}: {why}"));
            } else if job
                .spread
                .as_ref()
                .is_some_and(|k| self.spread.contains(&(k.clone(), id.clone())))
            {
                reasons.insert(format!("{id}: has another replica"));
            } else if node
                .jobs
                .get(&job.id)
                .is_some_and(|r| r.state == JobState::Failed)
            {
                reasons.insert(format!("{id}: cannot run it"));
            } else {
                eligible.push(node);
            }
        }
        if eligible.is_empty() {
            let list: Vec<String> = reasons.into_iter().collect();
            return Err((
                PendingCode::NoCandidates,
                format!(
                    "no member of group {:?} can take it ({})",
                    job.group,
                    list.join(", ")
                ),
            ));
        }
        let mut full: Vec<String> = Vec::new();
        let mut fitting: Vec<(Tier, f64, usize, &'a NodeFacts)> = Vec::new();
        for n in eligible {
            // A ladder: the best fit on the GPUs of the node, the CPU only as a last resort.
            let (tier, gpu_head) = match self.fit_of(job, n) {
                Ok(fit) => fit,
                Err(why) => {
                    full.push(format!("{}: {why}", n.id));
                    continue;
                }
            };
            let load = self.load.get(&n.id).copied().unwrap_or([0.0; 4]);
            let d = self.demand(job, &n.id);
            if !capacity::fits(&n.capacity, &load, &d) {
                full.push(format!("{}: no room", n.id));
                continue;
            }
            fitting.push((
                tier,
                capacity::headroom(&n.capacity, &load, &d).min(gpu_head),
                self.count.get(&n.id).copied().unwrap_or(0),
                n,
            ));
        }
        if fitting.is_empty() {
            let detail = if job.transcode.is_some() && !full.is_empty() {
                format!(" ({})", full.join(", "))
            } else {
                String::new()
            };
            return Err((
                PendingCode::NoCapacity,
                format!("no member of group {:?} has room for it{detail}", job.group),
            ));
        }
        fitting.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.id.cmp(&b.3.id))
        });
        // The soft preference of an inline transcoder (AD-75): the node of its source's ingest
        // job goes first when it is as good as the best (the same tier, about as much room).
        if let Some(near) = self.near_node(job)
            && let Some(&(tier, head, _, _)) = fitting.first()
            && let Some(at) = fitting
                .iter()
                .position(|f| f.3.id == near && f.0 == tier && f.1 >= head - NEAR_TOLERANCE)
        {
            let preferred = fitting.remove(at);
            fitting.insert(0, preferred);
        }
        Ok(fitting.into_iter().map(|(_, _, _, n)| n).collect())
    }

    /// The node of the job `job` prefers ([`Job::near`]): where this round put it, else where
    /// the previous table has it.
    fn near_node(&self, job: &Job) -> Option<&str> {
        let near = job.near.as_deref()?;
        self.entries
            .get(near)
            .or_else(|| self.previous.entries.get(near))
            .map(|e| e.node.as_str())
    }

    /// The node that may still run exclusive `job` besides `target` (`None`: a node this
    /// controller cannot name, early in its term), and whether it answers (`stopping`) or
    /// must fence itself first (`fencing`).
    fn blocker(
        &self,
        job: &Job,
        target: Option<&str>,
    ) -> Option<(PendingCode, Option<String>, u64)> {
        if !job.is_exclusive() {
            return None;
        }
        if let Some(node) = self.leaving.get(&job.id)
            && Some(node.as_str()) != target
        {
            return Some((PendingCode::Stopping, Some(node.clone()), self.next_gen));
        }
        let fence = fence_of(self.input.settings, job);
        let now = self.input.now_ms;
        if let Some(node) = self.missing.get(&job.id) {
            return Some((PendingCode::Fencing, Some(node.clone()), 0));
        }
        // A wait for a node to fence itself lasts fence_ms from its start, whatever the
        // node's reports say in between (they may be stale).
        if let Some(p) = self.previous.pending.get(&job.id)
            && p.code == PendingCode::Fencing
            && let Some(node) = &p.node
            && Some(node.as_str()) != target
            && now.saturating_sub(p.since_ms) < fence
        {
            return Some((PendingCode::Fencing, Some(node.clone()), 0));
        }
        let prev_stop = self
            .previous
            .pending
            .get(&job.id)
            .filter(|p| p.code == PendingCode::Stopping);
        for node in self.nodes.values() {
            if Some(node.id.as_str()) == target {
                continue;
            }
            // A node that has not reported in this term may run anything an earlier
            // controller gave it, until it must have fenced itself. In the first fence_ms of
            // a term only a report made from a table of this term counts.
            let term_age = self.input.term_age_ms;
            let known = node.seen_ms_ago.is_some_and(|s| s <= term_age)
                && (term_age >= fence || node.table.0 == self.input.term);
            if !known && self.age(node) < fence {
                return Some((PendingCode::Fencing, Some(node.id.clone()), 0));
            }
            let reports = node
                .jobs
                .get(&job.id)
                .is_some_and(capacity::Reported::active);
            // A node that has not applied the table that took the job away may still run it,
            // but not beyond a fence from the start of the wait: without the newer table it
            // cannot extend its fence (fetch first, then extend).
            let lagging = prev_stop.is_some_and(|p| {
                p.node.as_deref() == Some(node.id.as_str())
                    && node.table.1 < p.after_generation
                    && now.saturating_sub(p.since_ms) < fence
            });
            if !(reports || lagging) {
                continue;
            }
            if node.health.alive() {
                let after = prev_stop.map_or(self.previous.generation, |p| p.after_generation);
                return Some((PendingCode::Stopping, Some(node.id.clone()), after));
            }
            if self.age(node) < fence {
                return Some((PendingCode::Fencing, Some(node.id.clone()), 0));
            }
        }
        // In the first fence_ms of a term a node removed from cluster.nodes is invisible: it
        // may still run what an earlier controller gave it.
        if self.input.term_age_ms < fence {
            return Some((PendingCode::Fencing, None, 0));
        }
        None
    }

    fn wait(
        &mut self,
        job: &Job,
        code: PendingCode,
        message: String,
        node: Option<String>,
        after: u64,
        target: Option<String>,
    ) {
        let since = self
            .previous
            .pending
            .get(&job.id)
            .filter(|p| p.code == code)
            .map_or(self.input.now_ms, |p| p.since_ms);
        self.pending.insert(
            job.id.clone(),
            Pending {
                code,
                message,
                node,
                after_generation: after,
                target,
                since_ms: since,
            },
        );
    }

    /// Rule 4 for one unassigned job.
    fn place(&mut self, job: &Job, from: Option<String>, cause: MoveCause) {
        if self.entries.contains_key(&job.id) || self.pending.contains_key(&job.id) {
            return;
        }
        let waited = self.previous.pending.get(&job.id);
        // A drain or manual move of an exclusive job: announced when it left its node.
        let announced = waited.is_some_and(|p| p.target.is_some());
        let preferred = waited
            .and_then(|p| p.target.clone())
            .or_else(|| self.hint.get(&job.id).cloned());
        // A job that waited for its old node to stop or fence it moves from that node.
        let (from, cause) = match (from, waited.and_then(|p| p.node.clone())) {
            (None, Some(node)) => (Some(node), MoveCause::Failover),
            (from, _) => (from, cause),
        };
        let kept_fenced = waited
            .filter(|p| p.code == PendingCode::Fencing)
            .and_then(|p| p.node.as_deref())
            .filter(|n| {
                self.nodes.get(n).is_some_and(|f| {
                    f.jobs
                        .get(&job.id)
                        .is_some_and(|r| r.state == JobState::Fenced)
                })
            });
        let avoid = self.avoid.get(&job.id).map(String::as_str).or(kept_fenced);
        let ranked = self.candidates(job, avoid);
        let choice = match &ranked {
            Ok(list) => preferred
                .as_deref()
                .and_then(|t| list.iter().find(|n| n.id == t))
                .or_else(|| list.first())
                .map(|n| n.id.clone()),
            Err(_) => None,
        };
        if let Some((code, node, after)) = self.blocker(job, choice.as_deref()) {
            let message = match (code, &node) {
                (PendingCode::Stopping, Some(n)) => format!("exclusive: waits until {n} stopped it"),
                (_, Some(n)) => format!("exclusive: waits until {n} must have fenced it"),
                (_, None) => "exclusive: a new controller waits until every node of an earlier term must have fenced it".to_owned(),
            };
            // Room for it is kept where it runs now and where it goes.
            if let Some(t) = choice.as_deref().or(preferred.as_deref()) {
                self.charge(job, t);
            }
            if let Some(n) = node.as_deref()
                && self.nodes.contains_key(n)
                && choice.as_deref() != Some(n)
            {
                self.charge(job, n);
            }
            self.wait(job, code, message, node, after, preferred);
            return;
        }
        match (ranked, choice) {
            (Ok(_), Some(node)) => {
                self.assign(job, &node, None, cause);
                if !announced {
                    self.moves.push(Move {
                        job: job.id.clone(),
                        from,
                        to: node,
                        cause,
                    });
                }
            }
            (Err((code, message)), _) => self.wait(job, code, message, None, 0, preferred),
            (Ok(_), None) => {}
        }
    }

    fn assign(&mut self, job: &Job, node: &str, handover_from: Option<String>, cause: MoveCause) {
        self.charge(job, node);
        self.touched.insert(job.id.clone());
        self.entries.insert(
            job.id.clone(),
            Entry {
                node: node.to_owned(),
                generation: self.next_gen,
                handover_from,
                exclusive: job.is_exclusive(),
                since_ms: self.input.now_ms,
                fenced_since_ms: None,
                cause: Some(cause),
            },
        );
    }

    /// Moves an assigned `job` from its node to `to`: make-before-break for a non-exclusive
    /// job, break-before-make (the job waits as `stopping`) for an exclusive one.
    fn relocate(&mut self, job: &Job, to: &str, cause: MoveCause) {
        let Some(from) = self.entries.get(&job.id).map(|e| e.node.clone()) else {
            return;
        };
        // The old node keeps its share until it stopped the job (it may still run it).
        if job.is_exclusive() {
            self.entries.remove(&job.id);
            self.touched.insert(job.id.clone());
            self.leaving.insert(job.id.clone(), from.clone());
            // Room is kept for it on the target meanwhile.
            self.charge(job, to);
            self.pending.insert(
                job.id.clone(),
                Pending {
                    code: PendingCode::Stopping,
                    message: format!("exclusive: waits until {from} stopped it"),
                    node: Some(from.clone()),
                    after_generation: self.next_gen,
                    target: Some(to.to_owned()),
                    since_ms: self.input.now_ms,
                },
            );
        } else {
            // The old node keeps running it until the new one is on air.
            self.assign(job, to, Some(from.clone()), cause);
        }
        self.moves.push(Move {
            job: job.id.clone(),
            from: Some(from),
            to: to.to_owned(),
            cause,
        });
    }

    /// Rule 5: manual moves.
    fn requests(&mut self) {
        for req in &self.input.requests.moves {
            let Some(job) = self.jobs.get(req.job.as_str()).copied() else {
                self.refused.push(Refusal {
                    job: req.job.clone(),
                    reason: "no such job".to_owned(),
                });
                continue;
            };
            let Some(entry) = self.entries.get(&job.id).cloned() else {
                self.refused.push(Refusal {
                    job: job.id.clone(),
                    reason: "the job has no node yet".to_owned(),
                });
                continue;
            };
            if entry.handover_from.is_some() || self.touched.contains(&job.id) {
                self.refused.push(Refusal {
                    job: job.id.clone(),
                    reason: "the job is moving already".to_owned(),
                });
                continue;
            }
            if req.to.as_deref() == Some(entry.node.as_str()) {
                self.refused.push(Refusal {
                    job: job.id.clone(),
                    reason: format!("the job runs on {} already", entry.node),
                });
                continue;
            }
            // Its own load does not count against another node, but its spread key on its
            // current node must not block itself.
            let ranked = self.candidates(job, Some(&entry.node));
            let target = match (&ranked, &req.to) {
                (Ok(list), Some(to)) => list.iter().find(|n| n.id == *to).map(|n| n.id.clone()).ok_or_else(|| {
                    format!("{to} cannot take it now (not a candidate, not up, draining, constraints or capacity)")
                }),
                (Ok(list), None) => list.first().map(|n| n.id.clone()).ok_or_else(|| "no other node can take it".to_owned()),
                (Err((_, m)), _) => Err(m.clone()),
            };
            match target {
                Ok(to) => self.relocate(job, &to, MoveCause::Manual),
                Err(reason) => self.refused.push(Refusal {
                    job: job.id.clone(),
                    reason,
                }),
            }
        }
    }

    /// Rule 5b: a ladder whose node reports a degraded GPU (a rendition that wants a GPU runs
    /// on the CPU, or the ladder waits) moves to a node where the whole ladder fits on GPUs.
    /// One ladder per node per round, and not within [`TRANSCODE_HOLD_MS`] of the job's last
    /// move: the old node's GPU may recover, and a ladder is never worth hopping for.
    fn gpu_degraded(&mut self) {
        let mut left: BTreeSet<String> = BTreeSet::new();
        for job in self.order() {
            let Some(entry) = self.entries.get(&job.id).cloned() else {
                continue;
            };
            if !job
                .transcode_on(&entry.node)
                .is_some_and(TranscodeDemand::wants_gpu)
            {
                continue;
            }
            if entry.handover_from.is_some()
                || self.touched.contains(&job.id)
                || left.contains(&entry.node)
                || self.input.now_ms.saturating_sub(entry.since_ms) < TRANSCODE_HOLD_MS
            {
                continue;
            }
            let degraded = self
                .nodes
                .get(entry.node.as_str())
                .and_then(|n| n.transcode.as_ref())
                .and_then(|nt| nt.jobs.get(&job.id))
                .is_some_and(|u| u.gpu_degraded);
            if !degraded {
                continue;
            }
            let Ok(targets) = self.candidates(job, Some(&entry.node)) else {
                continue;
            };
            let best = targets
                .first()
                .copied()
                .filter(|n| matches!(self.plan_on(job, n), Some(Ok(p)) if p.tier == Tier::Full));
            if let Some(to) = best {
                left.insert(entry.node.clone());
                self.relocate(job, &to.id.clone(), MoveCause::GpuDegraded);
            }
        }
    }

    /// Rule 5c: a ladder that asks for a GPU but runs on the CPU moves, make-before-break, to
    /// a node where the whole ladder fits on GPUs once such a node has had the room for
    /// [`Settings::gpu_upgrade_after_ms`]. One move leaves and one reaches a node per round;
    /// a ladder moves this way at most once per [`GPU_UPGRADE_HOLD_MS`].
    fn gpu_upgrade(&mut self) {
        let now = self.input.now_ms;
        let mut last_ms: BTreeMap<String, u64> = self
            .input
            .upgrades
            .last_ms
            .iter()
            .filter(|(id, t)| {
                self.jobs.contains_key(id.as_str()) && now.saturating_sub(**t) < GPU_UPGRADE_HOLD_MS
            })
            .map(|(id, t)| (id.clone(), *t))
            .collect();
        let mut room_since: BTreeMap<String, u64> = BTreeMap::new();
        if self.input.settings.gpu_upgrade {
            let mut busy: BTreeSet<String> = BTreeSet::new();
            for job in self.order() {
                if last_ms.contains_key(&job.id) {
                    continue;
                }
                let Some((from, to)) = self.upgrade_target(job) else {
                    continue;
                };
                let since = self
                    .input
                    .upgrades
                    .room_since
                    .get(&job.id)
                    .copied()
                    .unwrap_or(now);
                if now.saturating_sub(since) < self.input.settings.gpu_upgrade_after_ms
                    || busy.contains(&from)
                    || busy.contains(&to)
                {
                    room_since.insert(job.id.clone(), since);
                    continue;
                }
                busy.insert(from);
                busy.insert(to.clone());
                self.relocate(job, &to, MoveCause::GpuUpgrade);
                last_ms.insert(job.id.clone(), now);
            }
        }
        self.upgrades = GpuUpgrades {
            room_since,
            last_ms,
        };
    }

    /// For rule 5c: `(its node, the node to move to)` when `job` is a ladder that may move to
    /// a GPU node now. It must ask for a GPU, run on air on its node (reported with its
    /// generation, no handover) encoding on the CPU for a reason other than a degraded GPU
    /// (rule 5b handles that), not be exclusive (break-before-make would interrupt it), not
    /// have been placed there by hand and not have opted out; the best other candidate must
    /// fit the whole ladder on GPUs.
    fn upgrade_target(&self, job: &Job) -> Option<(String, String)> {
        let t = job.transcode.as_ref()?;
        if !t.wants_gpu() || !t.gpu_upgrade || job.is_exclusive() {
            return None;
        }
        let entry = self.entries.get(&job.id)?;
        if entry.handover_from.is_some()
            || self.touched.contains(&job.id)
            || entry.cause == Some(MoveCause::Manual)
        {
            return None;
        }
        let node = self.nodes.get(entry.node.as_str()).copied()?;
        let on_air = node.jobs.get(&job.id).is_some_and(|r| {
            r.state == JobState::Running && r.generation == entry.generation && !r.handover
        });
        let usage = node.transcode.as_ref()?.jobs.get(&job.id)?;
        if node.health != Health::Up || !on_air || !usage.software || usage.gpu_degraded {
            return None;
        }
        if !matches!(self.plan_on(job, node), Some(Ok(p)) if p.tier > Tier::Full) {
            return None;
        }
        let targets = self.candidates(job, Some(&entry.node)).ok()?;
        let best = targets.first().copied()?;
        matches!(self.plan_on(job, best), Some(Ok(p)) if p.tier == Tier::Full)
            .then(|| (entry.node.clone(), best.id.clone()))
    }

    /// Rule 6: one job per draining node, when no move off it is in flight.
    fn drain(&mut self) {
        let draining: Vec<String> = self
            .nodes
            .values()
            .filter(|n| n.draining && n.health.alive())
            .map(|n| n.id.clone())
            .collect();
        for node in draining {
            let in_flight = self
                .entries
                .values()
                .any(|e| e.handover_from.as_deref() == Some(node.as_str()))
                || self.pending.values().any(|p| {
                    p.code == PendingCode::Stopping && p.node.as_deref() == Some(node.as_str())
                })
                || self.previous.pending.values().any(|p| {
                    p.code == PendingCode::Stopping && p.node.as_deref() == Some(node.as_str())
                });
            if in_flight {
                continue;
            }
            let order = self.order();
            for job in order {
                let on_node = self
                    .entries
                    .get(&job.id)
                    .is_some_and(|e| e.node == node && !self.touched.contains(&job.id));
                if !on_node {
                    continue;
                }
                let target = self
                    .candidates(job, Some(&node))
                    .ok()
                    .and_then(|l| l.first().map(|n| n.id.clone()));
                if let Some(to) = target {
                    self.relocate(job, &to, MoveCause::Drain);
                    break;
                }
            }
        }
    }

    /// Rule 7. Returns whether `auto` rebalancing moved a job.
    fn rebalance(&mut self) -> bool {
        let settings = self.input.settings;
        let auto = !self.input.requests.rebalance
            && settings.rebalance == RebalanceMode::Auto
            && self
                .input
                .last_auto_ms
                .is_none_or(|t| self.input.now_ms.saturating_sub(t) >= settings.auto_interval_ms);
        if !self.input.requests.rebalance && !auto {
            return false;
        }
        let limit = if auto { 1 } else { MAX_REBALANCE_MOVES };
        // The load as it will be once the moves of this round are done.
        let mut planned = self.load.clone();
        for (id, e) in &self.entries {
            if let (Some(old), Some(job)) = (&e.handover_from, self.jobs.get(id.as_str())) {
                let d = self.demand(job, old);
                if let Some(l) = planned.get_mut(old) {
                    *l = capacity::sub(*l, &d);
                }
            }
        }
        let util = |planned: &BTreeMap<String, Amount>, node: &NodeFacts| {
            capacity::utilisation(
                &node.capacity,
                &planned.get(&node.id).copied().unwrap_or([0.0; 4]),
            )
        };
        let mut moved = 0;
        while moved < limit {
            // The most utilised node that has a job that may move.
            let mut sources: Vec<(f64, &'a NodeFacts)> = self
                .nodes
                .values()
                .filter(|n| n.health == Health::Up)
                .map(|n| (util(&planned, n), *n))
                .filter(|(u, _)| *u > 0.0)
                .collect();
            sources.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
            let mut best: Option<(&'a Job, String, String)> = None;
            'sources: for (u_from, from) in sources {
                if auto && u_from <= AUTO_HIGH {
                    break;
                }
                // Lower priority jobs move first.
                let mut movable: Vec<&'a Job> = self
                    .entries
                    .iter()
                    .filter(|(id, e)| {
                        e.node == from.id
                            && e.handover_from.is_none()
                            && !self.touched.contains(*id)
                    })
                    .filter_map(|(id, _)| self.jobs.get(id.as_str()).copied())
                    .filter(|j| !j.is_exclusive())
                    .filter(|j| {
                        !j.transcode_on(&from.id)
                            .is_some_and(TranscodeDemand::wants_gpu)
                    })
                    .collect();
                movable.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
                for job in movable {
                    let d = self.demand(job, &from.id);
                    let from_after = capacity::utilisation(
                        &from.capacity,
                        &capacity::sub(planned.get(&from.id).copied().unwrap_or([0.0; 4]), &d),
                    );
                    let Ok(targets) = self.candidates(job, Some(&from.id)) else {
                        continue;
                    };
                    let mut pick: Option<(f64, &'a NodeFacts)> = None;
                    for t in targets {
                        let before = util(&planned, t);
                        if auto && before >= AUTO_LOW {
                            continue;
                        }
                        let after = capacity::utilisation(
                            &t.capacity,
                            &capacity::add(
                                planned.get(&t.id).copied().unwrap_or([0.0; 4]),
                                &self.demand(job, &t.id),
                            ),
                        );
                        let worst = after.max(from_after);
                        if worst + 1e-9 < u_from
                            && pick.is_none_or(|(w, p)| worst < w || (worst == w && t.id < p.id))
                        {
                            pick = Some((worst, t));
                        }
                    }
                    if let Some((_, t)) = pick {
                        best = Some((job, from.id.clone(), t.id.clone()));
                        break 'sources;
                    }
                }
            }
            let Some((job, from, to)) = best else {
                break;
            };
            let d_from = self.demand(job, &from);
            let d_to = self.demand(job, &to);
            if let Some(l) = planned.get_mut(&from) {
                *l = capacity::sub(*l, &d_from);
            }
            if let Some(l) = planned.get_mut(&to) {
                *l = capacity::add(*l, &d_to);
            }
            self.relocate(job, &to, MoveCause::Rebalance);
            moved += 1;
        }
        auto && moved > 0
    }
}

#[cfg(test)]
#[path = "scheduler_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "scheduler_ladder_tests.rs"]
mod ladder_tests;

#[cfg(test)]
#[path = "scheduler_mux_tests.rs"]
mod mux_tests;
