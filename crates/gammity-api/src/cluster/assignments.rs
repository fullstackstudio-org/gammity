//! Placement on this node (AD-49, task 15.6): the controller half runs the pure
//! [`scheduler::schedule`] once a second and serves the [`Table`]; every node fetches the
//! table when the `(term, generation)` the controller advertises moves, reports the jobs it
//! runs by it, and fences its exclusive jobs.
//!
//! - **Controller.** At the start of a term it waits until a majority of the nodes reported
//!   (at most [`ADOPT_WAIT`]); the first round then adopts the jobs the nodes report, so a
//!   controller change moves nothing. Each round turns the config into jobs
//!   ([`jobs::extract`]), the view into node facts ([`capacity::facts`]), and keeps the new
//!   table in memory only (it is rebuilt from the reports, never persisted). It raises
//!   `cluster_job_unplaced`, `cluster_job_moved` and `cluster_node_down`.
//! - **Every node.** The table travels in two steps: the controller's status (polled by every
//!   node once a second anyway) carries `controller_table { term, generation, seen_ms_ago }`
//!   (the table it holds when it answers), and a node whose table is older fetches
//!   `GET /cluster/v1/assignments` from the controller. Tables of a term lower than the
//!   highest this node has seen are refused (AD-44). A node's `jobs[]` and its
//!   `assignments` (the table they were read from) come from one snapshot of its table.
//! - **Fencing.** A node may run an exclusive job only until [`fence_until`] of its last
//!   poll of the controller: the time the poll was sent, minus how long ago the controller
//!   had last heard from this node, plus `lease_ms`, and only once it holds the table that
//!   status advertised (fetch first, then extend). The controller re-places an exclusive job
//!   of a silent node only [`scheduler::fence_ms`] after it last heard from it (`lease_ms`
//!   plus an explicit margin), so the two never overlap, whatever the clocks say and in
//!   whichever direction a link fails. Without a controller a node keeps running its
//!   non-exclusive jobs (fail static) and reports its exclusive ones as `fenced`.
//! - **Clock.** Fence, "last heard" and the controller's own times are on the cluster clock
//!   ([`super::clock`]): `CLOCK_BOOTTIME` on Linux, so a suspend or a VM pause the guest sees
//!   counts; on macOS `CLOCK_MONOTONIC` (which keeps running in sleep there); elsewhere
//!   `CLOCK_MONOTONIC`, not supported for clusters.
//!
//! Draining is a flag of the node itself (`POST /api/v1/cluster/nodes/{id}/drain` on any node
//! reaches it over `/cluster/v1/drain`): it is in the node's status, so a new controller sees
//! it too, and it is kept in `<data_dir>/cluster/drain.json` across restarts.
//!
//! # What stage derivation (task 15.7) does with this
//!
//! - **Reports the running set.** [`Placement::report`] reports the jobs the data plane runs
//!   (the jobs of the effective config the runtime applied last, [`Placement::set_running`]),
//!   plus the jobs of the table that have not started yet; a job that is still stopping is
//!   reported until the runtime stopped it, so the controller never places it elsewhere too
//!   early.
//! - **Gates exclusive outputs at every flush.** Every push output of a placed stream sends
//!   through a [`gammity_core::gate::SendGate`] whose cell this placement sets, under its
//!   lock, whenever the table, the fence or the rules change ([`Placement::set_gate_rules`]):
//!   open until the fence's end while this node runs the job by its table, else closed. The
//!   cell is a deadline on the cluster clock, so a lapsed fence closes it at the next flush by
//!   itself, without a timer, a packet or a running task; a closed gate drops what the
//!   output would send. An exclusive job whose push outputs are its only exclusivity is
//!   reported `fenced` as soon as all its gates are closed.
//! - **Timer on the fence.** The stage loop of the cluster derives again when the fence
//!   lapses ([`Placement::fence_until`]), so an exclusive job that is exclusive for more than
//!   its push outputs (a tuner, Simulcrypt) stops then; it is reported until it stopped.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_core::gate::{self, Gates};
use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::capacity::{self, Health, JobState};
use super::clock;
use super::jobs::{self, Job, JobKind};
use super::scheduler::{self, Output, Requests, Settings};
use super::stage::GateRule;
use super::table::{self, Table};
use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::dto::{
    AssignmentsRef, ClusterJobNode, ClusterJobPending, ClusterJobView, ClusterJobs, ClusterMove,
    ClusterMoves, JobReport, NodeState, StreamRow, StreamState,
};
use crate::peer::auth::now_ms;

/// Longest a new controller waits for a majority of the nodes to report before its first
/// round (AD-49), milliseconds.
pub const ADOPT_WAIT_MS: u64 = 5000;

/// [`ADOPT_WAIT_MS`] as a duration.
pub const ADOPT_WAIT: Duration = Duration::from_millis(ADOPT_WAIT_MS);

/// Interval of the placement loop.
pub const TICK: Duration = Duration::from_secs(1);

/// Largest assignment table accepted from the controller.
const TABLE_LIMIT: usize = 16 * 1024 * 1024;

/// Longest a table fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// The local time (milliseconds of the cluster clock) until which a node may run its
/// exclusive jobs, from one poll of the controller sent at `sent_at` whose answer said the
/// controller last heard from this node `seen_ms_ago` before: `sent_at - seen_ms_ago +
/// lease_ms`. The controller heard from the node at or after `sent_at - seen_ms_ago` (it
/// answered after the poll was sent), so this ends no later than `lease_ms` after that,
/// measured on the node.
#[must_use]
pub fn fence_until(sent_at: u64, seen_ms_ago: u64, lease_ms: u64) -> u64 {
    sent_at.saturating_sub(seen_ms_ago).saturating_add(lease_ms)
}

/// Why a controller round did not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    /// This node is not the controller.
    NotController,
    /// The controller waits for the nodes to report at the start of its term.
    Adopting,
}

/// A job the data plane of this node runs: from the effective config the runtime applied
/// last ([`Placement::set_running`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunningJob {
    /// The table generation the job had when it was last in this node's table.
    pub generation: u64,
    /// Whether the job is exclusive (by the table when it was in it).
    pub exclusive: bool,
    /// Whether the job's exclusivity is only in its push outputs, which are gated: it is not
    /// producing anything exclusive once all its gates are closed.
    pub gated_only: bool,
    /// The streams that carry it out here (whose gates count).
    pub streams: Vec<String>,
    /// A job that is exclusive for more than its gated outputs (a tuner, Simulcrypt) whose
    /// stream the runtime stopped: its source lingers in the source registry until then
    /// (cluster clock), so it is still reported as running.
    pub lingers_until: Option<u64>,
}

/// How long a stopped stream's source may linger after the runtime stopped it
/// ([`gammity_core::registry::LINGER`]) plus a margin, milliseconds: a job that is exclusive
/// for more than its gated outputs is reported that long after its stream stopped.
pub const SOURCE_LINGER_MS: u64 = {
    let linger = gammity_core::registry::LINGER.as_millis();
    #[allow(clippy::cast_possible_truncation)]
    {
        linger as u64 + 1000
    }
};

/// What this node reports of its table: the jobs and the table they come from, taken from
/// one snapshot.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// The jobs of the status document.
    pub jobs: Vec<JobReport>,
    /// The version of the table they were read from (`None`: no table yet).
    pub table: Option<(u64, u64)>,
}

#[derive(Debug, Default)]
struct State {
    /// The newest table this node has: its own on the controller, else fetched.
    table: Arc<Table>,
    /// This node moves its jobs away.
    draining: bool,
    /// The term this node is controller in, and since when (cluster clock).
    term_start: Option<(u64, u64)>,
    /// Whether the first round of that term ran.
    adopted: bool,
    /// When `auto` rebalancing last moved a job (cluster clock).
    last_auto_ms: Option<u64>,
    /// What the GPU upgrade rule of the scheduler remembers between rounds (cluster clock).
    upgrades: scheduler::GpuUpgrades,
    /// Until when this node may run its exclusive jobs (cluster clock).
    fence_until: Option<u64>,
    /// Jobs `cluster_job_unplaced` was raised for (cleared once placed).
    alerted: BTreeSet<String>,
    /// Nodes `cluster_node_down` was raised for (cleared once alive).
    down: BTreeSet<String>,
    /// Moves of jobs between nodes this node decided as controller.
    moves_total: u64,
    /// The jobs of the last round (controller) for the API.
    jobs: Arc<Vec<Job>>,
    /// A local counter that grows whenever a job of this node's table moved (the assignment
    /// generation of the provider resolver, task 15.4). Never goes back, unlike a table
    /// generation after a term change.
    moved: u64,
    /// This node's id (set with the gate rules).
    own: String,
    /// The rule of every gate, by gate key (task 15.7).
    gate_rules: std::collections::BTreeMap<String, GateRule>,
    /// The jobs the data plane runs (`None` until the runtime applied a config).
    running: Option<std::collections::BTreeMap<String, RunningJob>>,
    /// The stage each stream runs as here, from the config the runtime applied last.
    stages: Arc<std::collections::BTreeMap<String, String>>,
    /// Jobs this node cannot run, with why (task 15.7).
    failed: std::collections::BTreeMap<String, String>,
}

/// Placement on this node. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct Placement {
    state: Arc<Mutex<State>>,
    /// The send gates of the push outputs of placed streams (task 15.7).
    gates: Arc<Gates>,
    /// Moves when the table changed or the node became fenced in: the stage loop derives
    /// again.
    changes: Arc<watch::Sender<u64>>,
    /// `<data_dir>/cluster/drain.json` (none in tests).
    drain_file: Option<PathBuf>,
    /// Serialises changes of the drain flag with their write to `drain.json`, so the file
    /// always ends with the last change.
    drain_lock: Arc<Mutex<()>>,
}

impl Placement {
    /// Placement whose gates read `clock` instead of the cluster clock (the simulation).
    #[cfg(test)]
    pub(crate) fn with_clock(clock: gate::GateClock) -> Self {
        Self {
            gates: Arc::new(Gates::new(clock)),
            ..Self::default()
        }
    }

    /// Sets the table and the fence as `fetch` and `follow` would (the simulation).
    #[cfg(test)]
    pub(crate) fn set_for_test(&self, table: Table, fence_until: Option<u64>) {
        let mut st = self.lock();
        st.table = Arc::new(table);
        st.fence_until = fence_until;
        self.sync_gates(&st);
    }
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            gates: Arc::new(Gates::new(clock::now_ms)),
            changes: Arc::new(watch::channel(0).0),
            drain_file: None,
            drain_lock: Arc::default(),
        }
    }
}

/// The content of `drain.json`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct DrainRecord {
    draining: bool,
}

impl Placement {
    /// Placement with the drain flag kept in `<data_dir>/cluster/drain.json`; a draining
    /// node stays draining across a restart.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("cluster").join("drain.json");
        let draining = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<DrainRecord>(&bytes)
                .map(|r| r.draining)
                .unwrap_or_else(|e| {
                    tracing::warn!(path = %path.display(), "cannot read the drain file, not draining: {e}");
                    false
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                tracing::warn!(path = %path.display(), "cannot read the drain file, not draining: {e}");
                false
            }
        };
        if draining {
            tracing::info!("this node drains (kept from before the restart)");
        }
        let p = Self {
            drain_file: Some(path),
            ..Self::default()
        };
        p.lock().draining = draining;
        p
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The newest table this node has.
    #[must_use]
    pub fn table(&self) -> Arc<Table> {
        Arc::clone(&self.lock().table)
    }

    /// The send gates of the push outputs of placed streams: the wiring of outputs takes its
    /// cells from here.
    #[must_use]
    pub fn gates(&self) -> Arc<Gates> {
        Arc::clone(&self.gates)
    }

    /// A counter that moves when the table changed or this node became fenced in.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// The table and whether this node is fenced in at `now_ms`, from one snapshot: the
    /// input of stage derivation.
    #[must_use]
    pub fn stage_input(&self, now_ms: u64) -> (Arc<Table>, bool) {
        let st = self.lock();
        (
            Arc::clone(&st.table),
            st.fence_until.is_some_and(|u| now_ms < u),
        )
    }

    /// Sets the rules of the gates (from the stage derivation of the file config) and this
    /// node's id, and the gates from them.
    pub fn set_gate_rules(&self, own: &str, rules: std::collections::BTreeMap<String, GateRule>) {
        let mut st = self.lock();
        if st.own != own || st.gate_rules != rules {
            st.own = own.to_owned();
            st.gate_rules = rules;
        }
        self.sync_gates(&st);
    }

    /// Sets every gate cell from the rules, the table and the fence. Called under the lock
    /// whenever one of them changes, so a cell never lags the table: a table that takes a job
    /// away closes its gates before the fence can be extended on it.
    fn sync_gates(&self, st: &State) {
        let fence = st.fence_until.unwrap_or(gate::CLOSED);
        self.gates.update(|key| match st.gate_rules.get(key)? {
            GateRule::Open => Some(gate::OPEN),
            GateRule::Job(job) => st
                .table
                .entries
                .get(job)
                .filter(|e| e.node == st.own)
                .map(|_| fence),
        });
    }

    /// Sets the gates again (after the runtime created new cells).
    pub fn refresh_gates(&self) {
        let st = self.lock();
        self.sync_gates(&st);
    }

    /// The runtime applied a config in which the data plane runs `running` (task 15.7), with
    /// `stages` the stage of every stream that runs as a stage here. Generations and
    /// exclusivity come from the table (else from what was known before).
    ///
    /// A job that is exclusive for more than its gated outputs and is no longer in `running`
    /// stays in the running set for [`SOURCE_LINGER_MS`] (its source may still be read), so
    /// the controller does not start it elsewhere before it is released. `now_ms` is the
    /// cluster clock.
    pub fn set_running(
        &self,
        running: std::collections::BTreeMap<String, RunningJob>,
        stages: std::collections::BTreeMap<String, String>,
        now_ms: u64,
    ) {
        let mut st = self.lock();
        let before = st.running.take().unwrap_or_default();
        let own = st.own.clone();
        let mut merged: std::collections::BTreeMap<String, RunningJob> = running
            .into_iter()
            .map(|(id, mut job)| {
                // Only an entry of this node (or the old side of its handover) says the
                // generation this node runs the job with.
                let mine = st.table.entries.get(&id).filter(|e| {
                    own.is_empty() || e.node == own || e.handover_from.as_deref() == Some(&own)
                });
                match mine {
                    Some(e) => {
                        job.generation = e.generation;
                        job.exclusive = e.exclusive;
                    }
                    None => {
                        if let Some(old) = before.get(&id) {
                            job.generation = old.generation;
                            job.exclusive = job.exclusive || old.exclusive;
                        }
                    }
                }
                (id, job)
            })
            .collect();
        for (id, mut old) in before {
            if merged.contains_key(&id) || old.gated_only || !old.exclusive {
                continue;
            }
            let until = *old
                .lingers_until
                .get_or_insert(now_ms.saturating_add(SOURCE_LINGER_MS));
            if now_ms < until {
                merged.insert(id, old);
            }
        }
        st.running = Some(merged);
        st.stages = Arc::new(stages);
        self.sync_gates(&st);
    }

    /// Sets the jobs this node cannot run (an adapter they need has no device), with why:
    /// they are reported `failed` while the table gives them to this node.
    pub fn set_failed(&self, failed: std::collections::BTreeMap<String, String>) {
        self.lock().failed = failed;
    }

    /// The stage each stream runs as here (for the catalogue), from the config the runtime
    /// applied last.
    #[must_use]
    pub fn stages(&self) -> Arc<std::collections::BTreeMap<String, String>> {
        Arc::clone(&self.lock().stages)
    }

    fn notify(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// Whether this node drains.
    #[must_use]
    pub fn draining(&self) -> bool {
        self.lock().draining
    }

    /// Starts or ends draining this node and keeps the flag on disk; changes are serialised
    /// with their write. The error is a message for people: the flag is changed in memory
    /// but would not survive a restart. Blocking (a small synced write).
    pub fn set_draining(&self, draining: bool) -> Result<(), String> {
        let _serial = self
            .drain_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let changed = {
            let mut st = self.lock();
            let changed = st.draining != draining;
            st.draining = draining;
            changed
        };
        if changed {
            if draining {
                tracing::info!("this node drains: the controller moves its jobs away one by one");
            } else {
                tracing::info!("this node no longer drains");
            }
        }
        match &self.drain_file {
            // Written also when unchanged: an earlier failed write is repaired.
            Some(path) => store_drain(path, draining).map_err(|e| {
                format!(
                    "the drain flag is set but cannot be kept across a restart: cannot write {}: {e}",
                    path.display()
                )
            }),
            None => Ok(()),
        }
    }

    /// As controller of `term`: this node fences its own exclusive jobs in until `now_ms` +
    /// `lease_ms`, but only once it holds a committed table of this term (after adoption):
    /// before that its table is the previous term's and may be stale.
    pub fn fence_as_controller(&self, term: u64, now_ms: u64, lease_ms: u64) {
        let mut st = self.lock();
        if st.table.term == term {
            let was = st.fence_until.is_some_and(|u| now_ms < u);
            st.fence_until = Some(now_ms + lease_ms);
            self.sync_gates(&st);
            if !was {
                self.notify();
            }
        }
    }

    /// Moves decided by this node as controller since it started.
    #[must_use]
    pub fn moves_total(&self) -> u64 {
        self.lock().moves_total
    }

    /// The jobs of the controller's last round (empty on other nodes).
    #[must_use]
    pub fn jobs(&self) -> Arc<Vec<Job>> {
        Arc::clone(&self.lock().jobs)
    }

    /// Until when (cluster clock, [`clock::now_ms`]) this node may run its exclusive jobs.
    #[must_use]
    pub fn fence_until(&self) -> Option<u64> {
        self.lock().fence_until
    }

    /// Whether this node may run its exclusive jobs at `now_ms` (cluster clock): it holds
    /// the table its controller advertised and that controller heard from it recently.
    #[must_use]
    pub fn fenced_in(&self, now_ms: u64) -> bool {
        self.lock().fence_until.is_some_and(|u| now_ms < u)
    }

    /// The jobs this node runs by its table, with whether it only hands them over, leaving
    /// out exclusive jobs it must not run at `now_ms` (cluster clock). What stage derivation
    /// (task 15.7) starts.
    #[must_use]
    pub fn runnable(&self, own_id: &str, now_ms: u64) -> Vec<(String, bool)> {
        let st = self.lock();
        let fenced_in = st.fence_until.is_some_and(|u| now_ms < u);
        st.table
            .jobs_of(own_id)
            .filter(|(_, e, _)| !e.exclusive || fenced_in)
            .map(|(id, _, handover)| (id.to_owned(), handover))
            .collect()
    }

    /// The jobs this node reports in its status and the table they come from, from one
    /// snapshot (task 15.7): the jobs the data plane runs ([`Placement::set_running`]) and
    /// the jobs of its table that have not started yet. A job the table took away is still
    /// reported while it runs. States: `fenced` for an exclusive job that produces nothing
    /// exclusive (not running, or running with every gate closed when its push outputs are
    /// its only exclusivity), else `running` on air and `starting` otherwise. `now_ms` is the
    /// cluster clock.
    /// `muxes_onair`: the multiplexes on air here with their bitrate (bit/s), for `mux:` jobs.
    #[must_use]
    pub fn report(
        &self,
        own_id: &str,
        rows: &[StreamRow],
        muxes_onair: &std::collections::BTreeMap<String, u64>,
        now_ms: u64,
    ) -> Report {
        self.report_with(own_id, now_ms, |subject| {
            match subject.strip_prefix("mux:") {
                Some(mux) => muxes_onair.get(mux).copied(),
                None => rows
                    .iter()
                    .find(|r| r.id == subject && r.status == StreamState::Onair)
                    .map(|r| r.input_bitrate_bps),
            }
        })
    }

    /// [`Placement::report`] with `on_air` telling whether a stream (or `mux:<id>`, a
    /// multiplex) is on air (and its input bitrate, bit/s).
    #[must_use]
    pub fn report_with(
        &self,
        own_id: &str,
        now_ms: u64,
        on_air: impl Fn(&str) -> Option<u64>,
    ) -> Report {
        let st = self.lock();
        let fenced_in = st.fence_until.is_some_and(|u| now_ms < u);
        let mut running: std::collections::BTreeMap<String, RunningJob> =
            st.running.clone().unwrap_or_default();
        running.retain(|_, r| r.lingers_until.is_none_or(|u| now_ms < u));
        let running = &running;
        let mine: std::collections::BTreeMap<&str, (&table::Entry, bool)> = st
            .table
            .jobs_of(own_id)
            .map(|(id, e, handover)| (id, (e, handover)))
            .collect();
        // Jobs this node cannot run are reported even when the table gives them elsewhere
        // (generation 0): the scheduler does not place them back here.
        let ids: BTreeSet<&str> = mine
            .keys()
            .copied()
            .chain(running.keys().map(String::as_str))
            .chain(st.failed.keys().map(String::as_str))
            .collect();
        let jobs = ids
            .into_iter()
            .map(|id| {
                let entry = mine.get(id);
                let run = running.get(id);
                let exclusive =
                    entry.map_or_else(|| run.is_some_and(|r| r.exclusive), |(e, _)| e.exclusive);
                let generation =
                    entry.map_or_else(|| run.map_or(0, |r| r.generation), |(e, _)| e.generation);
                let handover = entry.is_some_and(|(_, h)| *h);
                let subject = stream_of(id)
                    .map(str::to_owned)
                    .or_else(|| id.starts_with("mux:").then(|| id.to_owned()));
                let input_bps = subject
                    .as_deref()
                    .and_then(&on_air)
                    .filter(|_| run.is_some());
                let on_air = input_bps.is_some();
                let failed = st.failed.get(id);
                let state = match run {
                    _ if failed.is_some() => Some(JobState::Failed),
                    _ if !exclusive => None,
                    None if fenced_in && entry.is_some() => None,
                    None => Some(JobState::Fenced),
                    Some(r)
                        if r.gated_only && !r.streams.iter().any(|s| self.gates.any_open(s)) =>
                    {
                        Some(JobState::Fenced)
                    }
                    Some(_) => None,
                }
                .unwrap_or(if on_air && !id.starts_with("transcode:") {
                    JobState::Running
                } else {
                    JobState::Starting
                });
                #[allow(clippy::cast_precision_loss)]
                let mbps = input_bps
                    .filter(|_| id.starts_with("ingest:") || id.starts_with("mux:"))
                    .map(|bps| (bps as f64 / 1000.0).round() / 1000.0);
                JobReport {
                    id: id.to_owned(),
                    generation,
                    state: state.as_str().to_owned(),
                    handover,
                    mbps,
                    reason: failed.cloned(),
                    gpu: Vec::new(),
                    cpu_cores: None,
                    gpu_degraded: false,
                    software: false,
                }
            })
            .collect();
        Report {
            jobs,
            table: (st.table.term > 0).then(|| st.table.version()),
        }
    }

    /// The `controller_table` of this node's status: on the controller, the table it holds
    /// right now and how long ago it last heard from each node (cluster clock); `None` on
    /// other nodes.
    #[must_use]
    pub fn controller_table(&self, svc: &ClusterService) -> Option<AssignmentsRef> {
        let table = self.table();
        if table.term == 0 || svc.controller().controller_term() != Some(table.term) {
            return None;
        }
        let view = svc.view();
        let now = clock::now_ms();
        let mut seen = std::collections::BTreeMap::new();
        seen.insert(svc.id().to_owned(), 0);
        for (id, peer) in view.peers() {
            if let Some(t) = peer.last_ok_ms {
                seen.insert(id.clone(), now.saturating_sub(t));
            }
        }
        Some(AssignmentsRef {
            term: table.term,
            generation: table.generation,
            seen_ms_ago: seen,
        })
    }

    /// Bumps the local move counter and tells the provider resolver (task 15.4) when a job
    /// of `old` moved in `new`.
    fn announce(st: &mut State, svc: &ClusterService, old: &Table, new: &Table) {
        if !table::moved(old, new).is_empty() {
            st.moved += 1;
            svc.set_assignment_generation(st.moved);
        }
    }

    /// One controller round. With `commit` the new table is kept and served (and events
    /// raised); without it the round is a preview. Blocking work is small (the pure
    /// scheduler over in-memory state).
    pub fn step(
        &self,
        svc: &ClusterService,
        api: &ApiState,
        requests: &Requests,
        commit: bool,
    ) -> Result<Output, StepError> {
        let Some(term) = svc.controller().controller_term() else {
            let mut st = self.lock();
            st.term_start = None;
            st.adopted = false;
            return Err(StepError::NotController);
        };
        let now = clock::now_ms();
        let cluster = svc.current();
        let view = svc.view();
        // Built before the lock: the status reads this placement.
        let own = svc.local_status();
        let config = api.config().config();
        let mut st = self.lock();
        if st.term_start.map(|(t, _)| t) != Some(term) {
            st.term_start = Some((term, now));
            st.adopted = false;
            st.upgrades = scheduler::GpuUpgrades::default();
        }
        let started = st.term_start.map_or(now, |(_, at)| at);
        let term_age = now.saturating_sub(started);
        if !st.adopted {
            let reporting = 1 + view
                .peers()
                .filter(|(_, p)| {
                    matches!(p.state, NodeState::Up | NodeState::Draining) && p.status.is_some()
                })
                .count();
            let majority = cluster.nodes.len() / 2 + 1;
            if reporting < majority && term_age < ADOPT_WAIT_MS {
                return Err(StepError::Adopting);
            }
            if commit {
                st.adopted = true;
            }
        }
        let jobs = jobs::extract(&config);
        let facts = capacity::facts(&cluster, &view, &own, now);
        let settings =
            Settings::for_lease(u64::from(cluster.lease_ms), cluster.scheduler.rebalance)
                .with_gpu_upgrade(
                    cluster.scheduler.gpu_upgrade,
                    cluster.scheduler.gpu_upgrade_after_s,
                );
        let previous = Arc::clone(&st.table);
        let out = scheduler::schedule(scheduler::Input {
            jobs: &jobs,
            nodes: &facts,
            previous: &previous,
            term,
            now_ms: now,
            term_age_ms: term_age,
            settings: &settings,
            requests,
            last_auto_ms: st.last_auto_ms,
            upgrades: &st.upgrades,
        });
        if !commit {
            return Ok(out);
        }
        if out.auto_moved {
            st.last_auto_ms = Some(now);
        }
        st.upgrades = out.upgrades.clone();
        self.raise(api, &mut st, &previous, &out, &jobs, &facts);
        if out.table != *previous {
            if out.table.version() != previous.version() {
                tracing::debug!(
                    term = out.table.term,
                    generation = out.table.generation,
                    assigned = out.table.entries.len(),
                    pending = out.table.pending.len(),
                    "new assignment table"
                );
            }
            Self::announce(&mut st, svc, &previous, &out.table);
            st.table = Arc::new(out.table.clone());
            self.sync_gates(&st);
            self.notify();
        }
        st.jobs = Arc::new(jobs);
        drop(st);
        // It sees itself and holds the newest table of its term: fenced in (not before the
        // first committed round of the term).
        self.fence_as_controller(term, now, u64::from(cluster.lease_ms));
        Ok(out)
    }

    /// Raises the events of one committed round.
    fn raise(
        &self,
        api: &ApiState,
        st: &mut State,
        previous: &Table,
        out: &Output,
        jobs: &[Job],
        facts: &[capacity::NodeFacts],
    ) {
        let events = api.runtime().events();
        let at_ms = now_ms();
        for m in out.moves.iter().filter(|m| m.from.is_some()) {
            st.moves_total += 1;
            let from = m.from.clone().unwrap_or_default();
            tracing::info!(job = %m.job, from = %from, to = %m.to, cause = m.cause.as_str(), "cluster job moved");
            events.send(StreamEvent {
                stream: StreamId::new(event_stream(&m.job)),
                kind: StreamEventKind::ClusterJobMoved,
                input: Some(m.to.clone()),
                from: Some(from.clone()),
                reason: move_reason(m, &from),
                at_ms,
                switch: None,
            });
        }
        for (id, p) in &out.table.pending {
            if p.code.unplaced() && st.alerted.insert(id.clone()) {
                tracing::warn!(job = %id, code = p.code.as_str(), "{}", p.message);
                events.send(StreamEvent {
                    stream: StreamId::new(event_stream(id)),
                    kind: StreamEventKind::ClusterJobUnplaced,
                    input: None,
                    from: None,
                    reason: format!("{id}: {}", p.message),
                    at_ms,
                    switch: None,
                });
            }
        }
        st.alerted.retain(|id| {
            out.table.pending.get(id).is_some_and(|p| p.code.unplaced())
                && jobs.iter().any(|j| j.id == *id)
        });
        for f in facts {
            let holds = previous.jobs_of(&f.id).next().is_some();
            if f.health.alive() {
                st.down.remove(&f.id);
            } else if holds && st.down.insert(f.id.clone()) {
                let count = previous.jobs_of(&f.id).count();
                let state = if f.health == Health::Down {
                    "down"
                } else {
                    "unreachable"
                };
                tracing::warn!(node = %f.id, jobs = count, "a cluster node with jobs is {state}");
                events.send(StreamEvent {
                    stream: StreamId::new(""),
                    kind: StreamEventKind::ClusterNodeDown,
                    input: Some(f.id.clone()),
                    from: None,
                    reason: format!("node {} is {state}; it ran {count} job(s)", f.id),
                    at_ms,
                    switch: None,
                });
            }
        }
    }

    /// The table and then the fence from the controller this node follows: called once a
    /// second on every node that is not the controller. The fence is extended only once
    /// this node holds the table the same status advertised (fetch first, then extend), so
    /// a node never runs an exclusive job on a table the controller has moved past.
    pub async fn follow(&self, svc: &ClusterService) {
        let view = svc.view();
        let lease = u64::from(svc.current().lease_ms);
        let highest = svc.controller().highest_term();
        let own = svc.id().to_owned();
        let found = view.peers().find_map(|(id, p)| {
            let status = p.status.as_deref()?;
            let claims = status.controller.id.as_deref() == Some(id.as_str())
                && status
                    .controller
                    .lease_remaining_ms
                    .is_some_and(|ms| ms > 0)
                && status.controller.term >= highest
                && matches!(p.state, NodeState::Up | NodeState::Draining);
            let a = status
                .controller_table
                .as_ref()
                .filter(|a| a.term == status.controller.term)?;
            claims.then(|| (id.clone(), a.clone(), p.sent_at_ms))
        });
        let Some((controller, advertised, sent_at)) = found else {
            return;
        };
        let wanted = (advertised.term, advertised.generation);
        if svc.controller().check_term(advertised.term).is_err() {
            return;
        }
        if self.table().version() < wanted {
            self.fetch(svc, &controller).await;
        }
        // The poll that carried this status was sent at `sent_at` (cluster clock).
        if let (Some(sent), Some(seen)) = (sent_at, advertised.seen_ms_ago.get(&own)) {
            let until = fence_until(sent, *seen, lease);
            let mut st = self.lock();
            if st.table.version() >= wanted && st.fence_until.is_none_or(|u| u < until) {
                let now = clock::now_ms();
                let was = st.fence_until.is_some_and(|u| now < u);
                st.fence_until = Some(until);
                self.sync_gates(&st);
                if !was && now < until {
                    self.notify();
                }
            }
        }
    }

    /// Fetches the controller's table and applies it when it is newer.
    async fn fetch(&self, svc: &ClusterService, controller: &str) {
        let Some(url) = svc.current().node(controller).map(|n| n.url.clone()) else {
            return;
        };
        let path = format!("{PREFIX}/assignments");
        let call = svc.call(controller, &url, &path, TABLE_LIMIT, FETCH_TIMEOUT);
        match svc.client().get_json::<Table>(&call).await {
            Ok((table, _)) => {
                if table.term < svc.controller().highest_term() {
                    return;
                }
                let mut st = self.lock();
                if table.version() > st.table.version() {
                    tracing::debug!(
                        controller = %controller,
                        term = table.term,
                        generation = table.generation,
                        "applied the assignment table"
                    );
                    let old = Arc::clone(&st.table);
                    Self::announce(&mut st, svc, &old, &table);
                    st.table = Arc::new(table);
                    self.sync_gates(&st);
                    self.notify();
                }
            }
            Err(e) => {
                tracing::debug!(controller = %controller, "assignment table fetch failed: {e:?}");
            }
        }
    }

    /// One tick of the placement loop: a controller round, or following the controller.
    pub async fn tick(&self, svc: &ClusterService, api: &ApiState) {
        match self.step(svc, api, &Requests::default(), true) {
            Ok(_) | Err(StepError::Adopting) => {}
            Err(StepError::NotController) => self.follow(svc).await,
        }
    }
}

/// Writes `drain.json` durably (temporary file, sync, rename, sync of the directory).
fn store_drain(path: &Path, draining: bool) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::fs::create_dir_all(&dir)?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = dir.join(format!("drain.json.{}.{seq}.tmp", std::process::id()));
    let bytes = serde_json::to_vec(&DrainRecord { draining })?;
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        std::fs::File::open(&dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// `GET /api/v1/cluster/jobs`: the jobs of this node's config joined with its table.
#[must_use]
pub fn jobs_view(svc: &ClusterService, config: &gammity_config::Config) -> ClusterJobs {
    let cluster = svc.current();
    let placement = svc.placement();
    let table = placement.table();
    let view = svc.view();
    let own = svc.local_status();
    let now = clock::now_ms();
    // The controller's times are on its cluster clock; shown as Unix milliseconds.
    let wall = now_ms();
    // Only the controller's own times are on its clock; a copy elsewhere shows none.
    let is_controller = svc.controller().controller_term() == Some(table.term) && table.term > 0;
    let to_wall = |t: u64| is_controller.then(|| wall.saturating_sub(now.saturating_sub(t)));
    let facts = capacity::facts(&cluster, &view, &own, now);
    let jobs = jobs::extract(config);
    let mut ids: BTreeSet<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    ids.extend(table.entries.keys().map(String::as_str));
    ids.extend(table.pending.keys().map(String::as_str));
    let encoding = |node: &str, job: &Job| {
        let t = job.transcode.as_ref().filter(|t| t.wants_gpu())?;
        let nt = facts.iter().find(|f| f.id == node)?.transcode.as_ref()?;
        let plan = super::ladder::measured(t, nt, nt.jobs.get(&job.id)?)?;
        Some(
            match plan.tier {
                super::ladder::Tier::Full => "gpu",
                super::ladder::Tier::Partial => "partial",
                super::ladder::Tier::Software => "cpu",
            }
            .to_owned(),
        )
    };
    let reported = |node: &str, job: &str| {
        facts
            .iter()
            .find(|f| f.id == node)
            .and_then(|f| f.jobs.get(job))
            .map(|r| r.state.as_str().to_owned())
    };
    let mut load: std::collections::BTreeMap<&str, capacity::Amount> =
        facts.iter().map(|f| (f.id.as_str(), [0.0; 4])).collect();
    let mut count: std::collections::BTreeMap<&str, u32> = std::collections::BTreeMap::new();
    let out: Vec<ClusterJobView> = ids
        .into_iter()
        .map(|id| {
            let job = jobs.iter().find(|j| j.id == id);
            let entry = table.entries.get(id);
            if let (Some(job), Some(e)) = (job, entry) {
                for node in std::iter::once(e.node.as_str()).chain(e.handover_from.as_deref()) {
                    if let Some(l) = load.get_mut(node) {
                        *l = capacity::add(*l, &job.demand);
                    }
                }
            }
            if let Some(e) = entry {
                *count.entry(e.node.as_str()).or_default() += 1;
            }
            let pending = table.pending.get(id).map(|p| ClusterJobPending {
                code: p.code.as_str().to_owned(),
                message: p.message.clone(),
                node: p.node.clone(),
                target: p.target.clone(),
                since_ms: to_wall(p.since_ms),
            });
            let state = match (entry, &pending) {
                (Some(e), _) if e.handover_from.is_some() => "moving",
                (Some(_), _) => "assigned",
                _ => "pending",
            };
            ClusterJobView {
                id: id.to_owned(),
                kind: kind_of(id).map_or("unknown", JobKind::as_str).to_owned(),
                subject: job.map_or_else(
                    || {
                        // A part of a stream transcoded inline names the stream (AD-75).
                        gammity_config::inline::owner_id(
                            id.split_once(':')
                                .map_or(id, |(_, s)| s)
                                .split('#')
                                .next()
                                .unwrap_or(id),
                        )
                        .to_owned()
                    },
                    |j| j.subject.clone(),
                ),
                group: job.map(|j| j.group.clone()),
                priority: job.map_or(0, |j| j.priority),
                exclusive: job.map(|j| j.exclusive.clone()).unwrap_or_default(),
                state: state.to_owned(),
                node: entry.map(|e| e.node.clone()),
                generation: entry.map(|e| e.generation),
                handover_from: entry.and_then(|e| e.handover_from.clone()),
                since_ms: entry.and_then(|e| to_wall(e.since_ms)),
                reported: entry.and_then(|e| reported(&e.node, id)),
                cause: entry.and_then(|e| e.cause).map(|c| c.as_str().to_owned()),
                encoding: entry
                    .zip(job)
                    .filter(|(e, _)| reported(&e.node, id).as_deref() == Some("running"))
                    .and_then(|(e, j)| encoding(&e.node, j)),
                pending: if entry.is_some() { None } else { pending },
            }
        })
        .collect();
    let nodes = facts
        .iter()
        .map(|f| {
            let known = f.capacity.iter().any(Option::is_some);
            ClusterJobNode {
                id: f.id.clone(),
                state: if f.id == cluster.id {
                    NodeState::Up
                } else {
                    view.peer(&f.id).map_or(NodeState::Down, |p| p.state)
                },
                draining: f.draining,
                jobs: count.get(f.id.as_str()).copied().unwrap_or(0),
                utilisation: known.then(|| {
                    let u = capacity::utilisation(&f.capacity, &load[f.id.as_str()]);
                    (u * 1000.0).round() / 1000.0
                }),
            }
        })
        .collect();
    ClusterJobs {
        enabled: true,
        controller: svc.controller().info().id,
        is_controller,
        term: table.term,
        generation: table.generation,
        rebalance: match cluster.scheduler.rebalance {
            gammity_config::model::RebalanceMode::Manual => "manual",
            gammity_config::model::RebalanceMode::Auto => "auto",
        }
        .to_owned(),
        jobs: out,
        nodes,
    }
}

/// `GET /api/v1/cluster/streams/{id}` (task 15.7): where each stage of a placed stream runs
/// as this node sees it: the node per stage, its state and bitrate from the node's catalogue,
/// and the hops between nodes. `None` when the stream does not exist or is not placed.
///
/// A stream transcoded inline (AD-75) is shown as the stream: its ingest and DVR jobs are those
/// of its source part, its transcoder is listed under `transcoders`, and the hops go from the
/// ingest node to the transcoding node and from there to the nodes that deliver or record it.
#[must_use]
pub fn stream_view(
    svc: &ClusterService,
    config: &gammity_config::Config,
    id: &str,
) -> Option<serde_json::Value> {
    use gammity_config::inline::{SOURCE, TRANSCODE, part_id};
    // Internal ids are not streams of their own here.
    if gammity_config::inline::split_part(id).is_some() {
        return None;
    }
    let lowered = jobs::lowered(config);
    let config: &gammity_config::Config = &lowered;
    config.stream(id)?;
    let source_id = part_id(id, SOURCE);
    let inline = config.stream(&source_id).is_some();
    let placed_id = if inline { source_id.as_str() } else { id };
    let placement = config.stream(placed_id)?.placement.as_ref()?;
    let cluster = svc.current();
    let table = svc.placement().table();
    let view = svc.view();
    let own = svc.own_catalogue();
    let entry_of = |node: &str, sid: &str| -> Option<crate::dto::CatalogueEntry> {
        if node == cluster.id {
            return own.streams.iter().find(|e| e.id == sid).cloned();
        }
        let peer = view.peer(node)?;
        let catalogue = peer.catalogue.as_ref()?;
        let at = *peer.catalogue_index.get(sid)?;
        catalogue.streams.get(at).cloned()
    };
    // What runs of the stream on a node: the stream itself, else (on a node that only ingests
    // a stream transcoded inline) its source part.
    let entry_any = |node: &str| entry_of(node, id).or_else(|| entry_of(node, placed_id));
    let node_state = |node: &str| {
        if node == cluster.id {
            "up".to_owned()
        } else {
            view.peer(node)
                .map_or("down", |p| p.state.as_str())
                .to_owned()
        }
    };
    let node_json = |node: &str| {
        let e = entry_any(node);
        serde_json::json!({
            "node": node,
            "node_state": node_state(node),
            "stage": e.as_ref().map(|e| e.stage.clone()),
            "state": e.as_ref().map_or_else(|| "absent".to_owned(), |e| e.state.clone()),
            "on_air": e.as_ref().is_some_and(|e| e.on_air),
            "bitrate_bps": e.as_ref().map_or(0, |e| e.bitrate_bps),
        })
    };
    let job_json = |job: &str| {
        let e = table.entries.get(job);
        serde_json::json!({
            "job": job,
            "node": e.map(|e| e.node.clone()),
            "handover_from": e.and_then(|e| e.handover_from.clone()),
            "generation": e.map(|e| e.generation),
            "pending": table.pending.get(job).map(|p| serde_json::json!({
                "code": p.code.as_str(), "message": p.message
            })),
        })
    };
    let ingest_job = format!("ingest:{placed_id}");
    let ingest_node = table.entries.get(&ingest_job).map(|e| e.node.clone());
    let dvr_jobs: Vec<String> = table
        .entries
        .keys()
        .filter(|j| {
            j.strip_prefix("dvr:")
                .and_then(|r| r.split_once('#'))
                .is_some_and(|(s, _)| s == placed_id)
        })
        .cloned()
        .collect();
    let deliver: BTreeSet<String> = cluster
        .groups
        .iter()
        .filter(|g| placement.deliver.contains(&g.id))
        .flat_map(|g| g.nodes.iter().cloned())
        .collect();
    let transcoders: Vec<serde_json::Value> = config
        .transcoders
        .iter()
        .filter(|t| t.source == placed_id && t.placement.is_some())
        .map(|t| job_json(&format!("transcode:{}", t.id)))
        .collect();
    // The node that transcodes a stream transcoded inline: the middle of its chain.
    let transcode_node = inline
        .then(|| format!("transcode:{}", part_id(id, TRANSCODE)))
        .and_then(|job| table.entries.get(&job))
        .map(|e| e.node.clone());
    let mut nodes: BTreeSet<String> = deliver.clone();
    nodes.extend(ingest_node.clone());
    nodes.extend(transcode_node.clone());
    for j in &dvr_jobs {
        if let Some(e) = table.entries.get(j) {
            nodes.insert(e.node.clone());
        }
    }
    let hop = |from: &Option<String>, to: &str, e: crate::dto::CatalogueEntry| {
        serde_json::json!({
            "from": from,
            "to": to,
            "stage": e.stage,
            "on_air": e.on_air,
            "bitrate_bps": e.bitrate_bps,
        })
    };
    let hops: Vec<serde_json::Value> = match &transcode_node {
        // ingest -> transcode (the source part), transcode -> every other node (the stream).
        Some(tc) => {
            let mut out = Vec::new();
            if Some(tc) != ingest_node.as_ref()
                && let Some(e) = entry_of(tc, placed_id)
            {
                out.push(hop(&ingest_node, tc, e));
            }
            for n in nodes.iter().filter(|n| *n != tc) {
                if let Some(e) = entry_of(n, id) {
                    out.push(hop(&transcode_node, n, e));
                }
            }
            out
        }
        None => nodes
            .iter()
            .filter(|n| Some(*n) != ingest_node.as_ref())
            .filter_map(|n| Some(hop(&ingest_node, n, entry_any(n)?)))
            .collect(),
    };
    Some(serde_json::json!({
        "id": id,
        "inline": inline,
        "placement": placement,
        "ingest": job_json(&ingest_job),
        "dvr": dvr_jobs.iter().map(|j| job_json(j)).collect::<Vec<_>>(),
        "transcoders": transcoders,
        "deliver": deliver,
        "nodes": nodes.iter().map(|n| node_json(n)).collect::<Vec<_>>(),
        "hops": hops,
        "term": table.term,
        "generation": table.generation,
    }))
}

/// The text of the `cluster_job_moved` event of `m`, which left `from`.
#[must_use]
pub fn move_reason(m: &scheduler::Move, from: &str) -> String {
    match m.cause {
        scheduler::MoveCause::GpuUpgrade => format!(
            "{} moved to GPU on {} (it ran on the CPU of {from})",
            m.job, m.to
        ),
        cause => format!(
            "{} moved from {from} to {} ({})",
            m.job,
            m.to,
            cause.as_str()
        ),
    }
}

/// The API form of the moves of a round.
#[must_use]
pub fn moves_view(out: &Output, preview: bool) -> ClusterMoves {
    ClusterMoves {
        preview,
        moves: out
            .moves
            .iter()
            .filter(|m| m.from.is_some())
            .map(|m| ClusterMove {
                job: m.job.clone(),
                from: m.from.clone(),
                to: m.to.clone(),
                cause: m.cause.as_str().to_owned(),
            })
            .collect(),
        generation: out.table.generation,
    }
}

/// The stream of a job (`ingest:<s>`, `dvr:<s>#<n>`); `None` for a transcoder.
#[must_use]
pub fn stream_of(job: &str) -> Option<&str> {
    if let Some(s) = job.strip_prefix("ingest:") {
        return Some(s);
    }
    job.strip_prefix("dvr:")
        .map(|s| s.split('#').next().unwrap_or(s))
}

/// The stream an event about `job` names: the stream of [`stream_of`], and for a job of a
/// stream transcoded inline (its source part, its transcoder) that stream (AD-75); empty for
/// a standalone transcoder or a multiplex.
#[must_use]
pub fn event_stream(job: &str) -> &str {
    match stream_of(job) {
        Some(s) => gammity_config::inline::owner_id(s),
        None => job
            .strip_prefix("transcode:")
            .and_then(gammity_config::inline::split_part)
            .map_or("", |(parent, _)| parent),
    }
}

/// The kind of a job from its id.
#[must_use]
pub fn kind_of(job: &str) -> Option<JobKind> {
    match job.split(':').next()? {
        "ingest" => Some(JobKind::Ingest),
        "transcode" => Some(JobKind::Transcode),
        "dvr" => Some(JobKind::Dvr),
        "mux" => Some(JobKind::Mux),
        _ => None,
    }
}

/// The body of `POST /cluster/v1/drain`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DrainBody {
    /// Start (`true`) or end draining.
    pub draining: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fence_ends_a_lease_after_the_controller_last_heard() {
        assert_eq!(fence_until(10_000, 1500, 3000), 11_500);
        assert_eq!(fence_until(1000, 5000, 3000), 3000);
    }

    #[test]
    fn job_ids_name_their_stream_and_kind() {
        assert_eq!(stream_of("ingest:tv"), Some("tv"));
        assert_eq!(stream_of("dvr:tv#2"), Some("tv"));
        assert_eq!(stream_of("transcode:ladder"), None);
        // Events of the jobs of a stream transcoded inline name the stream (AD-75).
        assert_eq!(event_stream("ingest:tv"), "tv");
        assert_eq!(event_stream("ingest:tv~source"), "tv");
        assert_eq!(event_stream("dvr:tv~source#2"), "tv");
        assert_eq!(event_stream("transcode:tv~transcode"), "tv");
        assert_eq!(event_stream("transcode:ladder"), "");
        assert_eq!(event_stream("mux:m"), "");
        assert_eq!(kind_of("dvr:tv#2"), Some(JobKind::Dvr));
        assert_eq!(kind_of("nope"), None);
    }

    #[test]
    fn exclusive_jobs_are_fenced_without_a_controller() {
        let p = Placement::default();
        let mut table = Table {
            term: 1,
            generation: 2,
            ..Table::default()
        };
        for (id, exclusive) in [("ingest:tv", true), ("ingest:web", false)] {
            table.entries.insert(
                id.to_owned(),
                super::super::table::Entry {
                    node: "a".to_owned(),
                    generation: 2,
                    handover_from: None,
                    exclusive,
                    since_ms: 0,
                    fenced_since_ms: None,
                    cause: None,
                },
            );
        }
        p.lock().table = Arc::new(table);
        let now = 50_000;
        let states = |p: &Placement| -> Vec<(String, String)> {
            p.report("a", &[], &std::collections::BTreeMap::new(), now)
                .jobs
                .into_iter()
                .map(|r| (r.id, r.state))
                .collect()
        };
        assert_eq!(
            states(&p),
            [
                ("ingest:tv".to_owned(), "fenced".to_owned()),
                ("ingest:web".to_owned(), "starting".to_owned())
            ]
        );
        // jobs[] and the table version come from one snapshot.
        assert_eq!(
            p.report("a", &[], &std::collections::BTreeMap::new(), now)
                .table,
            Some((1, 2))
        );
        assert_eq!(p.runnable("a", now), [("ingest:web".to_owned(), false)]);
        p.lock().fence_until = Some(now + 3000);
        assert_eq!(states(&p)[0].1, "starting");
        assert_eq!(p.runnable("a", now).len(), 2);
        assert!(!p.fenced_in(now + 3000));
    }

    fn entry(node: &str, exclusive: bool) -> super::super::table::Entry {
        super::super::table::Entry {
            node: node.to_owned(),
            generation: 2,
            handover_from: None,
            exclusive,
            since_ms: 0,
            fenced_since_ms: None,
            cause: None,
        }
    }

    fn running(jobs: &[(&str, bool)]) -> std::collections::BTreeMap<String, RunningJob> {
        jobs.iter()
            .map(|(id, gated_only)| {
                (
                    (*id).to_owned(),
                    RunningJob {
                        gated_only: *gated_only,
                        streams: vec![stream_of(id).unwrap().to_owned()],
                        ..RunningJob::default()
                    },
                )
            })
            .collect()
    }

    /// Task 15.7: the report follows the data plane, and the gates follow table and fence.
    #[test]
    fn the_report_and_the_gates_follow_the_running_set() {
        let p = Placement::default();
        let gates = p.gates();
        let mc = gates.gate("tv/mc");
        let other = gates.gate("radio/mc");
        let rules = [
            ("tv/mc".to_owned(), GateRule::Job("ingest:tv".to_owned())),
            ("radio/mc".to_owned(), GateRule::Open),
        ]
        .into_iter()
        .collect();
        p.set_gate_rules("a", rules);
        assert!(!mc.is_open() && other.is_open(), "no table: closed");
        let now = clock::now_ms();
        let mut table = Table {
            term: 1,
            generation: 2,
            ..Table::default()
        };
        table
            .entries
            .insert("ingest:tv".to_owned(), entry("a", true));
        table
            .entries
            .insert("ingest:dvb".to_owned(), entry("a", true));
        p.lock().table = Arc::new(table.clone());
        p.lock().fence_until = Some(now + 60_000);
        p.refresh_gates();
        assert!(mc.is_open(), "assigned and fenced in");
        let state = |p: &Placement, id: &str| {
            p.report(
                "a",
                &[],
                &std::collections::BTreeMap::new(),
                clock::now_ms(),
            )
            .jobs
            .into_iter()
            .find(|r| r.id == id)
            .map(|r| r.state)
        };
        // Assigned, not running yet: starting.
        assert_eq!(state(&p, "ingest:tv").as_deref(), Some("starting"));
        p.set_running(
            running(&[("ingest:tv", true), ("ingest:dvb", false)]),
            [("tv".to_owned(), "ingest".to_owned())]
                .into_iter()
                .collect(),
            clock::now_ms(),
        );
        assert_eq!(p.stages().get("tv").map(String::as_str), Some("ingest"));
        // The table takes both away; the streams still run (stopping).
        table.entries.clear();
        table.generation = 3;
        p.lock().table = Arc::new(table);
        p.refresh_gates();
        assert!(!mc.is_open(), "the gate closes with the table");
        // Gated only: nothing exclusive leaves the node, so `fenced`.
        assert_eq!(state(&p, "ingest:tv").as_deref(), Some("fenced"));
        // A tuner job is still reported while its stream runs: the controller waits.
        assert_eq!(state(&p, "ingest:dvb").as_deref(), Some("starting"));
        let r = p.report(
            "a",
            &[],
            &std::collections::BTreeMap::new(),
            clock::now_ms(),
        );
        assert_eq!(
            r.jobs
                .iter()
                .find(|j| j.id == "ingest:dvb")
                .map(|j| j.generation),
            Some(2),
            "the generation it ran with"
        );
        // The runtime stopped them: the gated one is gone at once; the tuner job is reported
        // until its source can no longer linger.
        let stopped = clock::now_ms();
        p.set_running(running(&[]), std::collections::BTreeMap::new(), stopped);
        let ids = |now: u64| -> Vec<String> {
            p.report("a", &[], &std::collections::BTreeMap::new(), now)
                .jobs
                .into_iter()
                .map(|j| j.id)
                .collect()
        };
        assert_eq!(ids(stopped), ["ingest:dvb"]);
        assert!(ids(stopped + SOURCE_LINGER_MS).is_empty());
        // A job it cannot run is reported, also when it is not assigned here.
        p.set_failed(
            [(
                "ingest:tv".to_owned(),
                "adapter sat1 is no_device".to_owned(),
            )]
            .into_iter()
            .collect(),
        );
        let r = p.report(
            "a",
            &[],
            &std::collections::BTreeMap::new(),
            clock::now_ms() + SOURCE_LINGER_MS,
        );
        assert_eq!(r.jobs[0].state, "failed");
        assert_eq!(r.jobs[0].generation, 0);
        assert!(r.jobs[0].reason.as_deref().unwrap().contains("sat1"));
    }

    #[test]
    fn a_lapsed_fence_closes_the_gate_by_itself() {
        let p = Placement::default();
        let mc = p.gates().gate("tv/mc");
        p.set_gate_rules(
            "a",
            [("tv/mc".to_owned(), GateRule::Job("ingest:tv".to_owned()))]
                .into_iter()
                .collect(),
        );
        let mut table = Table {
            term: 1,
            generation: 2,
            ..Table::default()
        };
        table
            .entries
            .insert("ingest:tv".to_owned(), entry("a", true));
        p.lock().table = Arc::new(table);
        p.lock().fence_until = Some(clock::now_ms() + 150);
        p.refresh_gates();
        assert!(mc.is_open());
        std::thread::sleep(Duration::from_millis(200));
        assert!(!mc.is_open(), "no timer, no event: the deadline passed");
    }

    #[test]
    fn a_controller_is_fenced_in_only_on_a_table_of_its_term() {
        let p = Placement::default();
        p.lock().table = Arc::new(Table {
            term: 3,
            generation: 7,
            ..Table::default()
        });
        // Term 4 began; the first round has not committed: its table is term 3's.
        p.fence_as_controller(4, 1000, 3000);
        assert!(!p.fenced_in(1000));
        p.lock().table = Arc::new(Table {
            term: 4,
            generation: 8,
            ..Table::default()
        });
        p.fence_as_controller(4, 1000, 3000);
        assert!(p.fenced_in(1000) && !p.fenced_in(4000));
    }

    #[test]
    fn the_drain_flag_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("gammity-drain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Placement::new(&dir);
        assert!(!p.draining());
        p.set_draining(true).unwrap();
        assert!(Placement::new(&dir).draining());
        p.set_draining(false).unwrap();
        assert!(!Placement::new(&dir).draining());
        std::fs::write(dir.join("cluster/drain.json"), "garbage").unwrap();
        assert!(!Placement::new(&dir).draining());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
