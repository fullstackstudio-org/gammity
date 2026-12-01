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
//!   node once a second anyway) carries `assignments { term, generation, seen_ms_ago }`, and
//!   a node whose table is older fetches `GET /cluster/v1/assignments` from the controller.
//!   Tables of a term lower than the highest this node has seen are refused (AD-44).
//! - **Fencing.** A node may run an exclusive job only until [`fence_until`] of its last
//!   poll of the controller: the time the poll was sent, minus how long ago the controller
//!   had last heard from this node, plus `lease_ms`. The controller re-places an exclusive job
//!   of a silent node only [`scheduler::fence_ms`] (more than `lease_ms`) after it last heard
//!   from it, so the two never overlap, whatever the clocks say and in whichever direction a
//!   link fails. Without a controller a node keeps running its non-exclusive jobs (fail
//!   static) and reports its exclusive ones as `fenced`.
//!
//! Draining is a flag of the node itself (`POST /api/v1/cluster/nodes/{id}/drain` on any node
//! reaches it over `/cluster/v1/drain`): it is in the node's status, so a new controller sees
//! it too. It is not persisted: a restarted node is not draining.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use serde::{Deserialize, Serialize};

use super::capacity::{self, Health, JobState};
use super::jobs::{self, Job, JobKind};
use super::scheduler::{self, Output, Requests, Settings};
use super::table::Table;
use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::dto::{
    AssignmentsRef, ClusterJobNode, ClusterJobPending, ClusterJobView, ClusterJobs, ClusterMove,
    ClusterMoves, JobReport, NodeState, StreamRow, StreamState,
};
use crate::peer::auth::now_ms;

/// Longest a new controller waits for a majority of the nodes to report before its first
/// round (AD-49).
pub const ADOPT_WAIT: Duration = Duration::from_secs(5);

/// Interval of the placement loop.
pub const TICK: Duration = Duration::from_secs(1);

/// Largest assignment table accepted from the controller.
const TABLE_LIMIT: usize = 16 * 1024 * 1024;

/// Longest a table fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// The local time (milliseconds of any monotonic clock) until which a node may run its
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

#[derive(Debug, Default)]
struct State {
    /// The newest table this node has: its own on the controller, else fetched.
    table: Arc<Table>,
    /// This node moves its jobs away.
    draining: bool,
    /// The term this node is controller in, and since when.
    term_start: Option<(u64, Instant)>,
    /// Whether the first round of that term ran.
    adopted: bool,
    /// When `auto` rebalancing last moved a job.
    last_auto_ms: Option<u64>,
    /// Until when this node may run its exclusive jobs.
    fence_until: Option<Instant>,
    /// Jobs `cluster_job_unplaced` was raised for (cleared once placed).
    alerted: BTreeSet<String>,
    /// Nodes `cluster_node_down` was raised for (cleared once alive).
    down: BTreeSet<String>,
    /// Moves of jobs between nodes this node decided as controller.
    moves_total: u64,
    /// The jobs of the last round (controller) for the API.
    jobs: Arc<Vec<Job>>,
}

/// Placement on this node. Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct Placement {
    state: Arc<Mutex<State>>,
}

impl Placement {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The newest table this node has.
    #[must_use]
    pub fn table(&self) -> Arc<Table> {
        Arc::clone(&self.lock().table)
    }

    /// Whether this node drains.
    #[must_use]
    pub fn draining(&self) -> bool {
        self.lock().draining
    }

    /// Starts or ends draining this node.
    pub fn set_draining(&self, draining: bool) {
        let mut st = self.lock();
        if st.draining != draining {
            st.draining = draining;
            if draining {
                tracing::info!("this node drains: the controller moves its jobs away one by one");
            } else {
                tracing::info!("this node no longer drains");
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

    /// Whether this node may run its exclusive jobs now (it hears from a controller that
    /// sees it).
    #[must_use]
    pub fn fenced_in(&self, now: Instant) -> bool {
        self.lock().fence_until.is_some_and(|u| now < u)
    }

    /// The jobs this node runs by its table, with whether it only hands them over, leaving
    /// out exclusive jobs it must not run now. What stage derivation (task 15.7) starts.
    #[must_use]
    pub fn runnable(&self, own_id: &str, now: Instant) -> Vec<(String, bool)> {
        let st = self.lock();
        let fenced_in = st.fence_until.is_some_and(|u| now < u);
        st.table
            .jobs_of(own_id)
            .filter(|(_, e, _)| !e.exclusive || fenced_in)
            .map(|(id, _, handover)| (id.to_owned(), handover))
            .collect()
    }

    /// The jobs this node reports in its status: those of its table, with their state from
    /// the stream rows (`running` on air, else `starting`) or `fenced`.
    #[must_use]
    pub fn report(&self, own_id: &str, rows: &[StreamRow], now: Instant) -> Vec<JobReport> {
        let st = self.lock();
        let fenced_in = st.fence_until.is_some_and(|u| now < u);
        st.table
            .jobs_of(own_id)
            .map(|(id, e, handover)| {
                let row = stream_of(id).and_then(|s| rows.iter().find(|r| r.id == s));
                let on_air = row.is_some_and(|r| r.status == StreamState::Onair);
                let state = if e.exclusive && !fenced_in {
                    JobState::Fenced
                } else if on_air && !id.starts_with("transcode:") {
                    JobState::Running
                } else {
                    JobState::Starting
                };
                #[allow(clippy::cast_precision_loss)]
                let mbps = row
                    .filter(|_| on_air && id.starts_with("ingest:"))
                    .map(|r| (r.input_bitrate_bps as f64 / 1000.0).round() / 1000.0);
                JobReport {
                    id: id.to_owned(),
                    generation: e.generation,
                    state: state.as_str().to_owned(),
                    handover,
                    mbps,
                }
            })
            .collect()
    }

    /// The `assignments` part of this node's status: its table's version and, on the
    /// controller, how long ago it last heard from each node.
    #[must_use]
    pub fn assignments_ref(&self, svc: &ClusterService) -> Option<AssignmentsRef> {
        let table = self.table();
        if table.term == 0 {
            return None;
        }
        let mut seen = std::collections::BTreeMap::new();
        if svc.controller().controller_term() == Some(table.term) {
            let view = svc.view();
            let now = Instant::now();
            seen.insert(svc.id().to_owned(), 0);
            for (id, peer) in view.peers() {
                if let Some(t) = peer.last_ok {
                    let ms = u64::try_from(now.saturating_duration_since(t).as_millis())
                        .unwrap_or(u64::MAX);
                    seen.insert(id.clone(), ms);
                }
            }
        }
        Some(AssignmentsRef {
            term: table.term,
            generation: table.generation,
            seen_ms_ago: seen,
        })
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
        let now = Instant::now();
        let cluster = svc.current();
        let view = svc.view();
        // Built before the lock: the status reads this placement.
        let own = svc.local_status();
        let config = api.config().config();
        let mut st = self.lock();
        if st.term_start.map(|(t, _)| t) != Some(term) {
            st.term_start = Some((term, now));
            st.adopted = false;
        }
        let started = st.term_start.map_or(now, |(_, at)| at);
        // While this node is controller it sees itself.
        st.fence_until = Some(now + Duration::from_millis(u64::from(cluster.lease_ms)));
        if !st.adopted {
            let reporting = 1 + view
                .peers()
                .filter(|(_, p)| {
                    matches!(p.state, NodeState::Up | NodeState::Draining) && p.status.is_some()
                })
                .count();
            let majority = cluster.nodes.len() / 2 + 1;
            if reporting < majority && now.saturating_duration_since(started) < ADOPT_WAIT {
                return Err(StepError::Adopting);
            }
            if commit {
                st.adopted = true;
            }
        }
        let jobs = jobs::extract(&config);
        let facts = capacity::facts(&cluster, &view, &own, now);
        let settings =
            Settings::for_lease(u64::from(cluster.lease_ms), cluster.scheduler.rebalance);
        let now_ms = now_ms();
        let previous = Arc::clone(&st.table);
        let out = scheduler::schedule(scheduler::Input {
            jobs: &jobs,
            nodes: &facts,
            previous: &previous,
            term,
            now_ms,
            term_age_ms: u64::try_from(now.saturating_duration_since(started).as_millis())
                .unwrap_or(u64::MAX),
            settings: &settings,
            requests,
            last_auto_ms: st.last_auto_ms,
        });
        if !commit {
            return Ok(out);
        }
        if out.auto_moved {
            st.last_auto_ms = Some(now_ms);
        }
        self.raise(api, &mut st, &previous, &out, &jobs, &facts);
        if out.table != *previous {
            if out.table.generation != previous.generation || out.table.term != previous.term {
                tracing::debug!(
                    term = out.table.term,
                    generation = out.table.generation,
                    assigned = out.table.entries.len(),
                    pending = out.table.pending.len(),
                    "new assignment table"
                );
            }
            st.table = Arc::new(out.table.clone());
        }
        st.jobs = Arc::new(jobs);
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
                stream: StreamId::new(stream_of(&m.job).unwrap_or("")),
                kind: StreamEventKind::ClusterJobMoved,
                input: Some(m.to.clone()),
                from: Some(from.clone()),
                reason: format!(
                    "{} moved from {from} to {} ({})",
                    m.job,
                    m.to,
                    m.cause.as_str()
                ),
                at_ms,
                switch: None,
            });
        }
        for (id, p) in &out.table.pending {
            if p.code.unplaced() && st.alerted.insert(id.clone()) {
                tracing::warn!(job = %id, code = p.code.as_str(), "{}", p.message);
                events.send(StreamEvent {
                    stream: StreamId::new(stream_of(id).unwrap_or("")),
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

    /// The fence and the table from the controller this node follows: called once a second
    /// on every node that is not the controller.
    pub async fn follow(&self, svc: &ClusterService) {
        let view = svc.view();
        let lease = Duration::from_millis(u64::from(svc.current().lease_ms));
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
                .assignments
                .as_ref()
                .filter(|a| a.term == status.controller.term)?;
            claims.then(|| (id.clone(), a.clone(), p.last_ok, p.rtt))
        });
        let Some((controller, advertised, last_ok, rtt)) = found else {
            return;
        };
        if let (Some(at), Some(seen)) = (last_ok, advertised.seen_ms_ago.get(&own)) {
            // The poll was sent one round trip before its answer arrived.
            let sent = at.checked_sub(rtt.unwrap_or_default()).unwrap_or(at);
            let until = sent
                .checked_sub(Duration::from_millis(*seen))
                .map(|t| t + lease);
            let mut st = self.lock();
            if let Some(until) = until
                && st.fence_until.is_none_or(|u| u < until)
            {
                st.fence_until = Some(until);
            }
        }
        if (advertised.term, advertised.generation) <= self.table().version()
            || svc.controller().check_term(advertised.term).is_err()
        {
            return;
        }
        let Some(url) = svc.current().node(&controller).map(|n| n.url.clone()) else {
            return;
        };
        let path = format!("{PREFIX}/assignments");
        let call = svc.call(&controller, &url, &path, TABLE_LIMIT, FETCH_TIMEOUT);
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
                    st.table = Arc::new(table);
                }
            }
            Err(e) => {
                tracing::debug!(controller = %controller, "assignment table fetch failed: {e:?}")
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

/// `GET /api/v1/cluster/jobs`: the jobs of this node's config joined with its table.
#[must_use]
pub fn jobs_view(svc: &ClusterService, config: &gammity_config::Config) -> ClusterJobs {
    let cluster = svc.current();
    let placement = svc.placement();
    let table = placement.table();
    let view = svc.view();
    let own = svc.local_status();
    let now = Instant::now();
    let facts = capacity::facts(&cluster, &view, &own, now);
    let jobs = jobs::extract(config);
    let mut ids: BTreeSet<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    ids.extend(table.entries.keys().map(String::as_str));
    ids.extend(table.pending.keys().map(String::as_str));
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
                since_ms: p.since_ms,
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
                        id.split_once(':')
                            .map_or(id, |(_, s)| s)
                            .split('#')
                            .next()
                            .unwrap_or(id)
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
                since_ms: entry.map(|e| e.since_ms),
                reported: entry.and_then(|e| reported(&e.node, id)),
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
        is_controller: svc.controller().controller_term() == Some(table.term) && table.term > 0,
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

/// The kind of a job from its id.
#[must_use]
pub fn kind_of(job: &str) -> Option<JobKind> {
    match job.split(':').next()? {
        "ingest" => Some(JobKind::Ingest),
        "transcode" => Some(JobKind::Transcode),
        "dvr" => Some(JobKind::Dvr),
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
                },
            );
        }
        p.lock().table = Arc::new(table);
        let now = Instant::now();
        let states = |p: &Placement| -> Vec<(String, String)> {
            p.report("a", &[], now)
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
        assert_eq!(p.runnable("a", now), [("ingest:web".to_owned(), false)]);
        p.lock().fence_until = Some(now + Duration::from_secs(3));
        assert_eq!(states(&p)[0].1, "starting");
        assert_eq!(p.runnable("a", now).len(), 2);
    }
}
