//! What the scheduler knows about a node (AD-47, task 15.6): its health as this node sees
//! it, whether it drains, its capacity per resource, its tuners, and the jobs it reports.
//! [`NodeFacts`] is built from the [`super::view::ClusterView`] (and this node's own status)
//! by [`facts`]; everything else here is pure arithmetic on amounts per resource.
//!
//! Capacity is what the node reports (declared in `cluster.nodes[].capacity`, else probed);
//! the load the scheduler counts against it is the sum of the demands of the jobs assigned
//! to the node, so a scheduling round never depends on a measurement taken while jobs are
//! moving. A resource with unknown capacity is unlimited.

use std::collections::{BTreeMap, BTreeSet};

use gammity_config::model::Cluster;
use serde::{Deserialize, Serialize};

use super::jobs::Demand;
use super::view::ClusterView;
use crate::dto::{GpuReport, JobReport, NodeResources, NodeState, NodeStatus};

/// The resources the scheduler counts, in the order of [`Demand::as_array`].
pub const RESOURCES: [&str; 4] = ["cpu", "mbps_in", "mbps_out", "dvr_gb"];

/// Slack for floating point comparisons of amounts.
const EPSILON: f64 = 1e-9;

/// The health of a node for the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// Answers its polls.
    Up,
    /// Missed a few polls: its jobs stay where they are.
    Suspect,
    /// Has not answered for `dead_after_ms`: its jobs are placed again.
    Down,
    /// Answers but cannot take part (`unauthorized`, `incompatible`): like `down`.
    Unreachable,
}

impl Health {
    /// Whether the node may still be running its jobs as far as the scheduler can tell
    /// without waiting for a fence: it answers, or only just stopped answering.
    #[must_use]
    pub fn alive(self) -> bool {
        matches!(self, Self::Up | Self::Suspect)
    }
}

/// The state of a job as its node reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// On air.
    Running,
    /// Assigned, not on air yet (or its state is not known).
    Starting,
    /// An exclusive job the node stopped by itself: it has not heard from a controller that
    /// sees it for `lease_ms` (AD-49).
    Fenced,
    /// The node cannot run it (an adapter it needs has no device, task 15.7): the scheduler
    /// places it elsewhere.
    Failed,
}

impl JobState {
    /// The name in the status document.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Starting => "starting",
            Self::Fenced => "fenced",
            Self::Failed => "failed",
        }
    }

    /// Parses the name of the status document (unknown names count as `starting`).
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "fenced" => Self::Fenced,
            "failed" => Self::Failed,
            _ => Self::Starting,
        }
    }
}

/// One job a node reports.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reported {
    /// The assignment generation the node runs it with.
    pub generation: u64,
    /// Its state.
    pub state: JobState,
    /// Whether the node runs it only as the old side of a handover.
    pub handover: bool,
    /// Measured bitrate, Mbit/s.
    pub mbps: Option<f64>,
}

impl Reported {
    /// Whether the node may be producing the job's output. A `failed` report of a job the
    /// node does not hold (generation 0, task 15.7) only says it cannot run it there.
    #[must_use]
    pub fn active(&self) -> bool {
        self.state != JobState::Fenced && !self.unheld_failure()
    }

    /// A `failed` report of a job the node does not hold: it cannot run it.
    #[must_use]
    pub fn unheld_failure(&self) -> bool {
        self.state == JobState::Failed && self.generation == 0
    }
}

/// One GPU of a node as the scheduler counts it (task 15.8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuFacts {
    /// `nvidia:<index>` or the render node path.
    pub id: String,
    /// `nvidia`, `intel`, `amd` or `other`.
    pub vendor: String,
    /// Whether `settings.transcoding.gpus[]` allows it.
    pub enabled: bool,
    /// Avoided after a device error.
    pub degraded: bool,
    /// Most sessions gammity starts on it.
    pub max_sessions: u32,
    /// Sessions reserved on it (by anything on the node).
    pub sessions: u32,
    /// Most video memory gammity reserves on it, MiB (`None`: not limited).
    pub memory_max_mb: Option<u64>,
    /// Video memory reserved on it, MiB.
    pub memory_used_mb: u64,
    /// Encoders that passed their test on it.
    pub encoders: BTreeSet<String>,
}

/// What a transcode job holds on a node, as the node reports it (task 15.8). It replaces the
/// scheduler's estimate once the ladder runs.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct JobUsage {
    /// `(gpu id, sessions, memory in MiB)` held per GPU.
    pub gpu: Vec<(String, u32, u64)>,
    /// CPU cores the worker takes, when it runs.
    pub cpu_cores: Option<f64>,
    /// A rendition that wants a GPU runs on the CPU (or waits) because a GPU is degraded.
    pub gpu_degraded: bool,
    /// The ladder asks for a GPU but encodes video on the CPU (for any reason).
    #[serde(default)]
    pub software: bool,
}

/// What a node can transcode with (task 15.8): the capability set of its probe, its GPUs and
/// what its transcode jobs hold.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NodeTranscode {
    /// Video encoders that passed their test on the CPU.
    pub encoders: BTreeSet<String>,
    /// The filters ffmpeg lists (of the ones the node reports).
    pub filters: BTreeSet<String>,
    /// The GPUs.
    pub gpus: Vec<GpuFacts>,
    /// Per transcode job id: what it holds.
    pub jobs: BTreeMap<String, JobUsage>,
}

/// Capacity per resource, `None` = unknown (unlimited). Order of [`RESOURCES`].
pub type Capacity = [Option<f64>; 4];

/// An amount per resource. Order of [`RESOURCES`].
pub type Amount = [f64; 4];

/// What the scheduler knows about one node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeFacts {
    /// Node id.
    pub id: String,
    /// Health.
    pub health: Health,
    /// Whether it moves its jobs away.
    pub draining: bool,
    /// Zone.
    pub zone: Option<String>,
    /// Capacity per resource.
    pub capacity: Capacity,
    /// The adapters it has.
    pub tuners: BTreeSet<String>,
    /// How long ago it last answered, milliseconds (`None`: not since this node started).
    pub seen_ms_ago: Option<u64>,
    /// The assignment table it applied, `(term, generation)`.
    pub table: (u64, u64),
    /// The jobs it reports.
    pub jobs: BTreeMap<String, Reported>,
    /// What it can transcode with; `None` while it has not reported (an older version, or
    /// its capability probe has not run yet): its capabilities are then not checked.
    #[serde(default)]
    pub transcode: Option<NodeTranscode>,
}

impl NodeFacts {
    /// A node that is up, without limits, tuners or jobs (for tests and simulations).
    #[must_use]
    pub fn up(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            health: Health::Up,
            draining: false,
            zone: None,
            capacity: [None; 4],
            tuners: BTreeSet::new(),
            seen_ms_ago: Some(0),
            table: (0, 0),
            jobs: BTreeMap::new(),
            transcode: None,
        }
    }
}

/// The capacity part of a status document.
#[must_use]
pub fn capacity_of(r: &NodeResources) -> Capacity {
    [r.cpu, r.mbps_in, r.mbps_out, r.dvr_gb.filter(|g| *g > 0.0)]
}

/// The transcoding facts of a status document; `None` while the node has not reported its
/// capabilities.
#[must_use]
pub fn transcode_of(r: &NodeResources, jobs: &[JobReport]) -> Option<NodeTranscode> {
    let report = r.transcode.as_ref()?;
    Some(NodeTranscode {
        encoders: report.encoders.iter().cloned().collect(),
        filters: report.filters.iter().cloned().collect(),
        gpus: r.gpus.iter().map(gpu_facts).collect(),
        jobs: jobs
            .iter()
            .filter(|j| j.id.starts_with("transcode:"))
            .map(|j| {
                (
                    j.id.clone(),
                    JobUsage {
                        gpu: j
                            .gpu
                            .iter()
                            .map(|g| {
                                (
                                    g.device.clone(),
                                    g.decode_sessions + g.encode_sessions,
                                    g.memory_mb,
                                )
                            })
                            .collect(),
                        cpu_cores: j.cpu_cores.filter(|c| c.is_finite() && *c >= 0.0),
                        gpu_degraded: j.gpu_degraded,
                        software: j.software,
                    },
                )
            })
            .collect(),
    })
}

fn gpu_facts(g: &GpuReport) -> GpuFacts {
    GpuFacts {
        id: g.id.clone(),
        vendor: g.vendor.clone(),
        enabled: g.enabled,
        degraded: g.degraded,
        max_sessions: g.max_sessions,
        sessions: g.sessions,
        memory_max_mb: g.memory_max_mb,
        memory_used_mb: g.memory_used_mb,
        encoders: g.encoders.iter().cloned().collect(),
    }
}

/// The reported jobs of a status document.
#[must_use]
pub fn reported(jobs: &[JobReport]) -> BTreeMap<String, Reported> {
    jobs.iter()
        .map(|j| {
            (
                j.id.clone(),
                Reported {
                    generation: j.generation,
                    state: JobState::parse(&j.state),
                    handover: j.handover,
                    mbps: j.mbps,
                },
            )
        })
        .collect()
}

/// `a + b` per resource.
#[must_use]
pub fn add(a: Amount, b: &Demand) -> Amount {
    let b = b.as_array();
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]
}

/// `a - b` per resource, never below zero.
#[must_use]
pub fn sub(a: Amount, b: &Demand) -> Amount {
    let b = b.as_array();
    [
        (a[0] - b[0]).max(0.0),
        (a[1] - b[1]).max(0.0),
        (a[2] - b[2]).max(0.0),
        (a[3] - b[3]).max(0.0),
    ]
}

/// Whether `demand` fits on a node with `capacity` that carries `load`.
#[must_use]
pub fn fits(capacity: &Capacity, load: &Amount, demand: &Demand) -> bool {
    let d = demand.as_array();
    (0..4).all(|r| match capacity[r] {
        Some(cap) => d[r] <= EPSILON || load[r] + d[r] <= cap + EPSILON,
        None => true,
    })
}

/// The free share of the scarcest resource after adding `demand` (AD-49 scoring): the
/// minimum over the resources the job uses (all known ones when it uses none) of
/// `(capacity - load - demand) / capacity`; 1 when no capacity is known.
#[must_use]
pub fn headroom(capacity: &Capacity, load: &Amount, demand: &Demand) -> f64 {
    let d = demand.as_array();
    let share = |r: usize| capacity[r].map(|cap| (cap - load[r] - d[r]) / cap.max(EPSILON));
    let used: Vec<f64> = (0..4)
        .filter(|&r| d[r] > EPSILON)
        .filter_map(share)
        .collect();
    let values = if used.is_empty() {
        (0..4).filter_map(share).collect()
    } else {
        used
    };
    values.into_iter().fold(1.0_f64, f64::min)
}

/// The utilisation of a node: the highest `load / capacity` over its known resources (0
/// when none is known).
#[must_use]
pub fn utilisation(capacity: &Capacity, load: &Amount) -> f64 {
    (0..4)
        .filter_map(|r| capacity[r].map(|cap| load[r] / cap.max(EPSILON)))
        .fold(0.0_f64, f64::max)
}

fn health_of(state: NodeState) -> (Health, bool) {
    match state {
        NodeState::Up => (Health::Up, false),
        NodeState::Draining => (Health::Up, true),
        NodeState::Suspect => (Health::Suspect, false),
        NodeState::Down => (Health::Down, false),
        NodeState::Incompatible | NodeState::Unauthorized => (Health::Unreachable, false),
    }
}

/// The facts of every node of `cluster`: this node from `own` (its status document, built
/// now), the others from `view` (their last status and state). `now_ms` is the cluster
/// clock ([`super::clock`]), the clock of the view's `last_ok_ms`.
#[must_use]
pub fn facts(
    cluster: &Cluster,
    view: &ClusterView,
    own: &NodeStatus,
    now_ms: u64,
) -> Vec<NodeFacts> {
    cluster
        .nodes
        .iter()
        .map(|node| {
            let zone = node.zone.clone();
            if node.id == cluster.id {
                return NodeFacts {
                    id: node.id.clone(),
                    health: Health::Up,
                    draining: own.draining,
                    zone,
                    capacity: capacity_of(&own.capacity),
                    tuners: own.capacity.tuners.iter().cloned().collect(),
                    seen_ms_ago: Some(0),
                    table: own
                        .assignments
                        .as_ref()
                        .map_or((0, 0), |a| (a.term, a.generation)),
                    jobs: reported(&own.jobs),
                    transcode: transcode_of(&own.capacity, &own.jobs),
                };
            }
            let peer = view.peer(&node.id);
            let (health, draining) = peer.map_or((Health::Down, false), |p| health_of(p.state));
            let status = peer.and_then(|p| p.status.as_deref());
            NodeFacts {
                id: node.id.clone(),
                health,
                draining,
                zone,
                capacity: status.map_or([None; 4], |s| capacity_of(&s.capacity)),
                tuners: status
                    .map(|s| s.capacity.tuners.iter().cloned().collect())
                    .unwrap_or_default(),
                seen_ms_ago: peer
                    .and_then(|p| p.last_ok_ms)
                    .map(|t| now_ms.saturating_sub(t)),
                table: status
                    .and_then(|s| s.assignments.as_ref())
                    .map_or((0, 0), |a| (a.term, a.generation)),
                jobs: status.map(|s| reported(&s.jobs)).unwrap_or_default(),
                transcode: status.and_then(|s| transcode_of(&s.capacity, &s.jobs)),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demand(cpu: f64, mbps: f64) -> Demand {
        Demand {
            cpu,
            mbps_in: mbps,
            mbps_out: mbps,
            dvr_gb: 0.0,
        }
    }

    #[test]
    fn unknown_capacity_is_unlimited_and_the_scarcest_resource_scores() {
        let cap: Capacity = [Some(4.0), Some(100.0), None, None];
        let load: Amount = [1.0, 90.0, 500.0, 0.0];
        assert!(fits(&cap, &load, &demand(1.0, 10.0)));
        assert!(!fits(&cap, &load, &demand(1.0, 10.1)));
        // cpu: (4-1-1)/4 = 0.5, mbps_in: (100-90-5)/100 = 0.05.
        assert!((headroom(&cap, &load, &demand(1.0, 5.0)) - 0.05).abs() < 1e-9);
        assert!((headroom(&[None; 4], &load, &demand(1.0, 5.0)) - 1.0).abs() < 1e-9);
        assert!((utilisation(&cap, &load) - 0.9).abs() < 1e-9);
        assert!(utilisation(&[None; 4], &load).abs() < 1e-9);
    }

    #[test]
    fn job_states_round_trip() {
        for s in [
            JobState::Running,
            JobState::Starting,
            JobState::Fenced,
            JobState::Failed,
        ] {
            assert_eq!(JobState::parse(s.as_str()), s);
        }
        assert_eq!(JobState::parse("whatever"), JobState::Starting);
    }
}
