//! Cluster types: the status document a node answers on `GET /cluster/v1/status`,
//! its stream catalogue and DVR range table, and the view of the cluster that
//! `GET /api/v1/cluster*` shows. No secret or key ever appears here.
//!
//! The node-to-node documents are read leniently (unknown fields are ignored and missing ones
//! take their default), so nodes of a newer minor protocol version can talk to older ones.

use std::collections::BTreeMap;

use gammity_config::model::ClusterRole;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// State of a node as seen from this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    /// Answers its status polls.
    Up,
    /// Missed two polls in a row.
    Suspect,
    /// Has not answered for `cluster.dead_after_ms` (or was never reached).
    #[default]
    Down,
    /// Answers, but is moving its work away.
    Draining,
    /// Answers with another major protocol version.
    Incompatible,
    /// Refuses this node's signature, or signs with another secret.
    Unauthorized,
}

impl NodeState {
    /// The name in the API and in metrics.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Suspect => "suspect",
            Self::Down => "down",
            Self::Draining => "draining",
            Self::Incompatible => "incompatible",
            Self::Unauthorized => "unauthorized",
        }
    }
}

/// The status document of a node (`GET /cluster/v1/status`), polled by every other node once
/// a second. Small by design: the catalogue and the DVR ranges are fetched separately and
/// only when their generation changed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeStatus {
    /// Cluster protocol version, `major.minor`; another major version is `incompatible`.
    pub protocol: String,
    /// gammity version.
    pub version: String,
    /// Node id.
    pub node: String,
    /// The node's clock (Unix milliseconds) when it answered; gives the clock skew.
    pub now_ms: u64,
    /// Seconds since the node started.
    pub uptime_s: u64,
    /// Roles of the node (from its config).
    pub roles: Vec<ClusterRole>,
    /// Groups the node is a member of.
    pub groups: Vec<String>,
    /// Location label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// Whether the node is moving its work away.
    pub draining: bool,
    /// The controller term and who the node believes is controller.
    pub controller: ControllerInfo,
    /// Current load.
    pub load: NodeLoad,
    /// Capacity per resource: declared in the config or probed.
    pub capacity: NodeResources,
    /// Usage per resource.
    pub usage: NodeResources,
    /// The jobs the node runs, with their generation.
    pub jobs: Vec<JobReport>,
    /// The assignment table the node's `jobs` were read from, from the same
    /// snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignments: Option<AssignmentsRef>,
    /// On the controller: the table it holds at the moment it answers, with how long ago it
    /// last heard from each node. A node extends the fence of its exclusive jobs only once it
    /// holds at least this table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller_table: Option<AssignmentsRef>,
    /// Revision of the node's config.
    pub config_revision: String,
    /// Generation of the stream catalogue; it changes when the catalogue does.
    pub catalogue_gen: u64,
    /// Generation of the DVR range table.
    pub dvr_gen: u64,
    /// The largest replication lag of this node's archive copies (`dvr.sync` mirrors), in
    /// milliseconds; absent while the node copies nothing (the topology view shows it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dvr_lag_ms: Option<u64>,
    /// The shared config of the cluster on this node.
    pub shared: SharedSync,
    /// The link speed of the network interface the node serves on, as detected (Linux
    /// sysfs). Without a declared `capacity.mbps_out` / `mbps_in` it is the node's
    /// bandwidth capacity. Absent when unknown (no limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected: Option<DetectedLink>,
    /// Per other node: the streams of this node whose input pulls from it, for maintenance
    /// (how many would or did move to another input, and those that cannot). Only nodes
    /// with something to say are listed.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub pulls_from: BTreeMap<String, PullsFrom>,
    /// The epoch of the cluster key the node signs with: 0 for the configured
    /// `cluster.secret`, else the Unix ms at which the automatic rotation made it. A node that
    /// sees a higher epoch at another node fetches the newer key from it. Never the key.
    #[serde(skip_serializing_if = "is_zero")]
    pub key_epoch: u64,
    /// The node takes its cluster secret from an environment variable, so the cluster key
    /// is not rotated automatically.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub key_env: bool,
    /// The node speaks stream alignment (`/cluster/v1/align`). Absent (so `false`) on nodes of
    /// an older version, which is how a peer tells "no alignment" from "alignment, but no
    /// aligned streams here".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub align: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// The detected link speed of a node (`NodeStatus.detected`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DetectedLink {
    /// The interface(s) it was read from (`eth0`, or `bond0` over its members).
    pub interfaces: Vec<String>,
    /// Link speed, Mbit/s (full duplex: the same in and out).
    pub mbps: f64,
}

/// What one node's streams take from another node (`NodeStatus.pulls_from`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PullsFrom {
    /// Streams whose input on air pulls from the node now.
    pub on_node: u32,
    /// Of those, the streams that have another input to move to.
    pub movable: u32,
    /// Streams switching to another input now (maintenance).
    pub moving: u32,
    /// Streams that moved to another input because the node is in maintenance.
    pub moved: u32,
    /// Streams that stay on the node in maintenance, with why (at most 100).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<BlockedStream>,
}

/// A stream that cannot move off a node in maintenance.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct BlockedStream {
    /// The node that runs the stream (filled in when the reports of the nodes are merged).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node: String,
    /// Stream id.
    pub stream: String,
    /// Why: `no_other_input`, `no_healthy_input` or `manual`.
    pub reason: String,
}

/// Maintenance of one node, merged from what every node reports (`ClusterNodeView`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeMaintenance {
    /// The node is in maintenance (draining).
    pub active: bool,
    /// Streams elsewhere that pull from the node, or did before maintenance moved them.
    pub streams: u32,
    /// Of those, moved to another input.
    pub moved: u32,
    /// Switching now.
    pub moving: u32,
    /// Would switch input when maintenance starts (before it starts: the preview).
    pub movable: u32,
    /// Streams that stay on the node, with why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<BlockedStream>,
}

/// A revision of the shared config of the cluster: the term of the controller that wrote it
/// and a counter within that term. Revisions are ordered by term, then counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
pub struct SharedRev {
    /// The term of the controller that wrote it.
    pub term: u64,
    /// The counter within the term (from 1).
    pub seq: u64,
}

/// The shared config of the cluster as one node has it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SharedSync {
    /// Whether this node's cluster section shares any config (`cluster.sync` or a group's).
    pub enabled: bool,
    /// On the controller: the newest revision a majority of the candidates committed; the
    /// other nodes fetch it when it differs from theirs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed: Option<SharedRev>,
    /// The revision this node applied last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<SharedRev>,
    /// This node refused the newest revision (it does not validate here) and runs its last
    /// good config (`config_out_of_sync`).
    pub out_of_sync: bool,
    /// Why, while `out_of_sync`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    /// The revision that was refused, while `out_of_sync`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<SharedRev>,
}

/// Controller state as one node sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ControllerInfo {
    /// Highest term the node has seen (0: none yet).
    pub term: u64,
    /// The node the node believes is controller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// How long, as far as the node knows, the controller's lease still runs (on the
    /// controller itself: its own validity), milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_remaining_ms: Option<u64>,
    /// The node's `cluster.lease_ms`: the longest validity it counts on as controller. A
    /// candidate that restarts without its term file waits until this has run out on every
    /// other candidate (unknown: 60000).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_ms: Option<u64>,
}

/// Load of a node.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeLoad {
    /// CPU use of gammity, percent of the whole machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f32>,
    /// CPU use of the whole machine, percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_cpu_percent: Option<f32>,
    /// Bitrate received by the active inputs, Mbit/s.
    pub mbps_in: f64,
    /// Bitrate sent to viewers, Mbit/s.
    pub mbps_out: f64,
    /// Viewer sessions.
    pub sessions: u32,
    /// Enabled streams.
    pub streams: u32,
    /// Streams on air.
    pub streams_onair: u32,
}

/// An amount per resource, as capacity or as usage. Absent values are unknown or
/// unlimited.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeResources {
    /// CPU cores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f64>,
    /// Incoming bandwidth, Mbit/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps_in: Option<f64>,
    /// Outgoing bandwidth, Mbit/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps_out: Option<f64>,
    /// Viewer sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u32>,
    /// Archive space, GB (capacity: the declared limit or the free space; usage: the space
    /// the archive takes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dvr_gb: Option<f64>,
    /// Tuners by adapter id (capacity: the node's enabled adapters; usage: those that
    /// enabled streams use).
    pub tuners: Vec<String>,
    /// GPUs, with their limits, what is reserved on them and what they can run.
    /// Only in `capacity`; `usage.gpus` stays empty.
    pub gpus: Vec<GpuReport>,
    /// What this node's ffmpeg can do and the cores its transcoders take.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcode: Option<TranscodeReport>,
}

/// The transcoding part of a node's status: the capability set of the
/// probe, as the scheduler constrains placement with it, and the software cores in use.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TranscodeReport {
    /// Video encoders that passed their test on the CPU (`libx264`, `libx265`, ...). Empty
    /// without a working ffmpeg: no ladder is placed on the node.
    pub encoders: Vec<String>,
    /// The filters the scheduler cares about (`scale`, `overlay`, `drawtext`, `yadif`, ...)
    /// that ffmpeg lists.
    pub filters: Vec<String>,
    /// In `usage`: the CPU cores the transcoder workers take (software renditions by
    /// resolution, a base per worker).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cores: Option<f64>,
}

/// One GPU of a node: its limits, what is reserved on it and what it can run.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct GpuReport {
    /// `nvidia:<index>` or the render node path.
    pub id: String,
    /// Index of the GPU on the node (NVIDIA; 0 for a render node).
    pub index: u32,
    /// Model name.
    pub name: String,
    /// Vendor (`nvidia`, `intel`, `amd`, `other`).
    pub vendor: String,
    /// Switched on in `settings.transcoding.gpus[]`.
    pub enabled: bool,
    /// Avoided after a device error: the node places no new ladder on it for a while.
    pub degraded: bool,
    /// Most encoder and decoder sessions gammity starts on it.
    pub max_sessions: u32,
    /// Sessions reserved by the running workers of the node.
    pub sessions: u32,
    /// Most video memory gammity reserves on it, MiB (absent: not limited).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_max_mb: Option<u64>,
    /// Video memory reserved by the running workers, MiB.
    pub memory_used_mb: u64,
    /// Video encoders that passed their test on it (`h264_nvenc`, `hevc_nvenc`, ...).
    pub encoders: Vec<String>,
    /// Source codecs it decodes on the device.
    pub decoders: Vec<String>,
    /// Device filters that passed their test on it (`scale_cuda`, ...).
    pub filters: Vec<String>,
}

/// What a transcode job holds on one GPU (measured: the reservation of its running worker).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct JobGpu {
    /// The GPU (`nvidia:<index>` or a render node path).
    pub device: String,
    /// Decode sessions.
    pub decode_sessions: u32,
    /// Encode sessions.
    pub encode_sessions: u32,
    /// Video memory, MiB.
    pub memory_mb: u64,
}

/// A job a node runs: one assigned to it by the controller's table.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct JobReport {
    /// Job id (`ingest:<stream>`, `transcode:<id>`, `dvr:<stream>#<n>`).
    pub id: String,
    /// Generation of the assignment the node runs.
    pub generation: u64,
    /// State of the job: `running` (on air), `starting`, `fenced` (an exclusive job that
    /// produces nothing exclusive on the node: no controller that sees it for `lease_ms`, or
    /// the table took it away) or `failed` (the node cannot run it, see `reason`).
    pub state: String,
    /// The node runs the job only as the old side of a handover (make-before-break): it
    /// stops once the new node is on air.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub handover: bool,
    /// Measured bitrate of the job, Mbit/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    /// Why the node cannot run it (`failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A transcode job: what its worker holds on each GPU right now. The scheduler counts
    /// this instead of its estimate once the ladder runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpu: Vec<JobGpu>,
    /// A transcode job: the CPU cores its worker takes right now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<f64>,
    /// A transcode job: a rendition that wants a GPU runs on the CPU, or the ladder waits,
    /// because a GPU of the node is degraded. The scheduler places the job on another node
    /// when one has the room.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gpu_degraded: bool,
    /// A transcode job whose ladder asks for a GPU encodes video on the CPU (no GPU had room
    /// when it started, or none is usable). The scheduler moves it once to a node where it
    /// fits on GPUs (`cluster.scheduler.gpu_upgrade`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub software: bool,
}

/// An assignment table: `(term, generation)` orders tables; in
/// `controller_table` also how long ago the controller last heard from each node (the nodes
/// fence their exclusive jobs with it).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AssignmentsRef {
    /// The term of the controller that made the table.
    pub term: u64,
    /// The generation of the table.
    pub generation: u64,
    /// On the controller: per node, milliseconds since its last valid status poll (the
    /// controller itself: 0). Absent for a node never reached in this term.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub seen_ms_ago: std::collections::BTreeMap<String, u64>,
}

/// The stream catalogue of a node (`GET /cluster/v1/catalogue`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Catalogue {
    /// Generation of this catalogue.
    pub generation: u64,
    /// The node's streams.
    pub streams: Vec<CatalogueEntry>,
}

/// One stream of a catalogue.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogueEntry {
    /// Stream id.
    pub id: String,
    /// Stage of the stream on that node (`local` for a stream from the node's own config).
    pub stage: String,
    /// Display name.
    pub name: String,
    /// Category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// State (`onair`, `idle`, `error`, ...).
    pub state: String,
    /// Whether the stream is on air.
    pub on_air: bool,
    /// Bitrate when the catalogue was made, bit/s.
    pub bitrate_bps: u64,
    /// Whether the node records the stream.
    pub has_dvr: bool,
    /// Generation of the stream's link descriptor: a node that sees it move fetches
    /// the descriptor, so cluster nodes need no watch loop.
    pub link_generation: u64,
    /// Codecs of the video and audio tracks (for stream pickers).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub codecs: Vec<String>,
    /// Whether the stream holds the alignment plan of its group on that node: `false` while it
    /// is `behind` or `ahead`, `true` while `aligned` or `converging`, absent for a stream
    /// without `align` or in another state (`alone`, `no_plan`, ...). The balancer ranks a
    /// node with `false` after the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aligned: Option<bool>,
}

/// The DVR range table of a node (`GET /cluster/v1/dvr/ranges`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DvrRanges {
    /// Generation of this table.
    pub generation: u64,
    /// Recorded ranges per stream.
    pub streams: Vec<DvrStreamRanges>,
}

/// The recorded ranges of one stream, and how this node keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DvrStreamRanges {
    /// Stream id.
    pub stream: String,
    /// `[start_ms, end_ms]` pairs, oldest first, at most as many as a link descriptor carries
    /// (older ranges are merged across the smallest gaps).
    pub ranges: Vec<(u64, u64)>,
    /// How the node keeps the archive (`record`, `mirror` or `repair`) and, for the two
    /// replication modes, where that stands.
    pub sync: DvrNodeSync,
}

/// How a node keeps the archive of one stream. The numbers are rounded so the
/// table's generation moves when something worth showing changed, not on every second of lag.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DvrNodeSync {
    /// `record` (the node records the stream), `mirror` (a copy of another node's archive) or
    /// `repair` (it records and fills its holes from another node).
    pub mode: String,
    /// What the copy or the repair does (`live`, `syncing`, `complete`, `pending`, ...; the
    /// states of `GET /streams/{id}/dvr`). Absent for `record`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The node it copies from now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// For `mirror`: how far the copy is behind its provider, milliseconds (rounded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lag_ms: Option<u64>,
    /// For `repair`: holes in the archive after the last pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holes: Option<u64>,
    /// For `mirror`: bytes still to copy (rounded up to a power of two).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_behind: Option<u64>,
}

/// `GET /api/v1/cluster/dvr`: per stream with an archive anywhere in the cluster,
/// what every node holds and how the copies stand, from this node's own table and the range
/// tables fetched from the others (never a request to a peer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterDvr {
    /// Whether this node has a `cluster` section.
    pub enabled: bool,
    /// The streams, by id.
    pub streams: Vec<ClusterDvrStream>,
}

/// The archives of one stream in the cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterDvrStream {
    /// Stream id.
    pub stream: String,
    /// Every node that keeps an archive of it, this one first.
    pub nodes: Vec<ClusterDvrNode>,
}

/// One node's archive of a stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterDvrNode {
    /// Node id.
    pub node: String,
    /// Whether this is the node that answers.
    pub is_self: bool,
    /// The node's state in the view (a node that is not `up` shows its last table).
    pub state: NodeState,
    /// `record`, `mirror` or `repair`.
    pub mode: String,
    /// What the copy or the repair does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_state: Option<String>,
    /// The node it copies from now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// For `mirror`: seconds behind the provider (rounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_s: Option<f64>,
    /// For `repair`: holes in the archive after the last pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<u64>,
    /// For `mirror`: bytes still to copy (rounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_behind: Option<u64>,
    /// Seconds of archive the node holds (the ranges, summed).
    pub seconds: f64,
    /// The ranges the node holds, oldest first.
    pub ranges: Vec<crate::dto::DvrRange>,
}

/// Answer of `GET /api/v1/cluster`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterOverview {
    /// Whether this node has a `cluster` section.
    pub enabled: bool,
    /// This node's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Cluster protocol version of this node.
    pub protocol: String,
    /// Nodes per state.
    pub states: Vec<StateCount>,
    /// The groups from the config.
    pub groups: Vec<ClusterGroupView>,
    /// Every node, this one first.
    pub nodes: Vec<ClusterNodeView>,
    /// The controller election as this node sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<ControllerView>,
    /// The hot-standby pair, when `cluster.standby` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<StandbyView>,
}

/// The role of a node of a hot-standby pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StandbyRole {
    /// Deciding (at start).
    Init,
    /// The push outputs send.
    Active,
    /// The push outputs are built and send nothing.
    Passive,
}

/// The peer of a hot-standby pair as this node last heard it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StandbyPeerView {
    /// The peer's node id.
    pub id: String,
    /// Whether its heartbeat was heard within `dead_after_ms`.
    pub up: bool,
    /// Its role in its last heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<StandbyRole>,
    /// Its priority in its last heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    /// Milliseconds since its last heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_ms_ago: Option<u64>,
    /// Why the last heartbeat to it failed (absent after a good one), for example "the peer
    /// answers but is not in standby mode".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One witness of a hot-standby pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StandbyWitnessView {
    /// The target as configured.
    pub target: String,
    /// Whether it answered in the last round (absent before the first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
}

/// `GET /api/v1/cluster/standby`: the hot-standby pair as this node sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StandbyView {
    /// This node's id.
    pub node: String,
    /// This node's role.
    pub role: StandbyRole,
    /// Since when it has the role, Unix milliseconds (an estimate from this node's clock).
    pub since_ms: u64,
    /// Why it has the role (absent while it decides at start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `cluster.standby.priority`.
    pub priority: u32,
    /// `cluster.standby.preempt`.
    pub preempt: bool,
    /// `cluster.standby.dead_after_ms`.
    pub dead_after_ms: u64,
    /// This node handed the role over by hand and does not take it back by rank.
    pub yielded: bool,
    /// This node was promoted with `force` while the peer did not answer: the witnesses do
    /// not demote it until the peer is heard again.
    pub forced: bool,
    /// The peer.
    pub peer: StandbyPeerView,
    /// The witnesses (empty when none are configured).
    pub witnesses: Vec<StandbyWitnessView>,
    /// `up` (a majority answered in the last round), `down` (no majority in the last two
    /// rounds), `unknown` (not probed yet, or one failed round) or `unconfigured`.
    pub witness: String,
    /// Role changes since the start.
    pub transitions: u64,
}

/// The role of a node in the controller election.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ElectionRole {
    /// The node is the controller.
    Controller,
    /// The node stands for a term right now.
    Candidate,
    /// A candidate that follows the controller (or waits for one).
    Follower,
    /// Not a candidate (no `controller` role): it learns the controller from the others.
    Observer,
    /// The node cannot take part: its term file cannot be read.
    Disabled,
}

/// `GET /api/v1/cluster/controller`: the controller election as this node sees it. Times are
/// measured on this node; the expiry as a wall-clock time is an estimate for people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ControllerView {
    /// The controller this node knows of, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Whether that is this node.
    #[serde(rename = "self")]
    pub is_self: bool,
    /// The highest controller term this node has seen; orders of a controller with a lower
    /// term are refused.
    pub term: u64,
    /// This node's role in the election.
    pub role: ElectionRole,
    /// How long the controller's lease still runs, as far as this node knows, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_remaining_ms: Option<u64>,
    /// When that lease ends on this node's clock (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_ms: Option<u64>,
    /// Since when this node is controller (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    /// The candidates (nodes with the `controller` role).
    pub candidates: Vec<String>,
    /// How many candidates make a majority.
    pub majority: u32,
    /// `cluster.lease_ms`.
    pub lease_ms: u32,
    /// The term this node last granted (its term file).
    pub voted_term: u64,
    /// The candidate it granted that term to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voted_for: Option<String>,
    /// While the node started without a usable term file (missing, or repaired by hand): how
    /// long it still neither grants nor stands, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine_remaining_ms: Option<u64>,
    /// Why the node cannot take part, for `disabled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `GET /api/v1/cluster/jobs`: the jobs of the placed streams and transcoders
/// and where they run, from the assignment table this node has (the controller's own, else
/// the last one fetched from it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterJobs {
    /// Whether this node has a `cluster` section.
    pub enabled: bool,
    /// The controller this node knows of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
    /// Whether this node is the controller (its table is the current one).
    pub is_controller: bool,
    /// The term of the table.
    pub term: u64,
    /// The generation of the table.
    pub generation: u64,
    /// `cluster.scheduler.rebalance`: `manual` or `auto`.
    pub rebalance: String,
    /// Every job, by id.
    pub jobs: Vec<ClusterJobView>,
    /// Every node with its share of the jobs.
    pub nodes: Vec<ClusterJobNode>,
}

/// One job and where it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterJobView {
    /// `ingest:<stream>`, `transcode:<transcoder>`, `dvr:<stream>#<n>` or `mux:<multiplex>`.
    pub id: String,
    /// `ingest`, `transcode`, `dvr` or `mux`.
    pub kind: String,
    /// The stream, transcoder or multiplex.
    pub subject: String,
    /// The group it is placed in (absent: not in this node's config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Placement priority (higher first).
    pub priority: u32,
    /// Why it is exclusive (empty: it is not).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive: Vec<String>,
    /// `assigned`, `moving` (a make-before-break handover runs) or `pending`.
    pub state: String,
    /// The node that runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The table generation in which it got that node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// While moving: the old node, which keeps it until the new one is on air.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_from: Option<String>,
    /// Since when it has that node (Unix milliseconds); only on the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    /// What its node reports: `running`, `starting` or `fenced`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported: Option<String>,
    /// Why it got its node: `placed`, `failover`, `invalid`, `drain`, `rebalance`, `manual`,
    /// `gpu_degraded` or `gpu_upgrade` (absent: adopted by a new controller).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// A transcode ladder that asks for a GPU, as its node reports it: `gpu` (all of it on
    /// GPUs), `partial` (some renditions on the CPU) or `cpu` (all of it on the CPU).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Why it waits, when pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<ClusterJobPending>,
}

/// Why a job waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterJobPending {
    /// `no_group`, `no_candidates`, `no_capacity`, `stopping` (an exclusive job waits until
    /// its old node stopped it) or `fencing` (until its silent old node must have stopped it).
    pub code: String,
    /// The same for people.
    pub message: String,
    /// For `stopping` and `fencing`: the node that may still run it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The node it is on its way to (a drain or a manual move).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Since when it waits for this reason (Unix milliseconds); only on the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
}

/// One node in `GET /api/v1/cluster/jobs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterJobNode {
    /// Node id.
    pub id: String,
    /// State as this node sees it.
    pub state: NodeState,
    /// Whether it drains.
    pub draining: bool,
    /// Jobs assigned to it (handovers to it included).
    pub jobs: u32,
    /// The share of its scarcest resource the assigned jobs take, 0 to 1 (absent: no
    /// capacity known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilisation: Option<f64>,
}

/// The answer of `POST /api/v1/cluster/rebalance` and `POST /api/v1/cluster/jobs/{id}/move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterMoves {
    /// Whether nothing was changed (`?preview=1`).
    pub preview: bool,
    /// The jobs that move.
    pub moves: Vec<ClusterMove>,
    /// The table generation after the change.
    pub generation: u64,
}

/// One job that moves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterMove {
    /// The job.
    pub job: String,
    /// The node it leaves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The node it goes to.
    pub to: String,
    /// `placed`, `failover`, `invalid`, `drain`, `rebalance`, `manual`, `gpu_degraded` or
    /// `gpu_upgrade`.
    pub cause: String,
}

/// How many nodes are in one state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StateCount {
    /// The state.
    pub state: NodeState,
    /// Number of nodes.
    pub count: u32,
}

/// A group of the cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterGroupView {
    /// Group id.
    pub id: String,
    /// Member nodes.
    pub nodes: Vec<String>,
    /// Shared roles.
    pub roles: Vec<ClusterRole>,
}

/// One node as this node sees it (`GET /api/v1/cluster/nodes`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterNodeView {
    /// Node id.
    pub id: String,
    /// Whether this is the node answering.
    #[serde(rename = "self")]
    pub is_self: bool,
    /// Cluster URL (from the config).
    pub url: String,
    /// Play URL (from the config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_url: Option<String>,
    /// Roles (from the config).
    pub roles: Vec<ClusterRole>,
    /// Groups the node is a member of (from the config).
    pub groups: Vec<String>,
    /// Location label (from the config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// State.
    pub state: NodeState,
    /// Unix milliseconds since when the node is in this state.
    pub state_since_ms: u64,
    /// Milliseconds since the last answer; absent when never reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_ms_ago: Option<u64>,
    /// Round trip of the last status poll, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<f64>,
    /// Estimated clock difference (node minus this node), milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_skew_ms: Option<i64>,
    /// The clock skew is above 5 s.
    pub clock_warning: bool,
    /// Why the last poll failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Streams in the last catalogue fetched from the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_streams: Option<u32>,
    /// The last status document of the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<NodeStatus>,
    /// Maintenance of the node: whether it is on, and the streams of the other nodes that
    /// pull from it (moved, moving, and those that cannot move).
    #[serde(default)]
    pub maintenance: NodeMaintenance,
}

/// What the `cluster` WebSocket topic carries: the answers of
/// `GET /cluster`, `/cluster/jobs`, `/cluster/dvr` and `/cluster/balancer` in one message, so
/// the dashboard updates every view from one "latest wins" state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterLive {
    /// The cluster as this node sees it (nodes, groups, controller, standby pair).
    pub overview: ClusterOverview,
    /// The jobs and where they run.
    pub jobs: ClusterJobs,
    /// The archives of the streams.
    pub dvr: ClusterDvr,
    /// The balancer of this node; absent without a `cluster` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balancer: Option<ClusterBalancer>,
}

/// `GET /api/v1/cluster/balancer`: how the balancer of this node weighs the
/// delivery nodes now, its counters and the last decisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterBalancer {
    /// Whether this node has the `balancer` role (answers `/lb/`).
    pub enabled: bool,
    /// `cluster.balancer.max_load`.
    pub max_load: f64,
    /// Every node of the cluster with the weight it has for a request that names no stream.
    pub nodes: Vec<ClusterBalancerNode>,
    /// Redirects counted per target node (`none` when nothing could serve) and reason.
    pub counters: Vec<ClusterBalancerSample>,
    /// The last decisions, newest first. Neither client addresses nor paths are kept.
    pub decisions: Vec<ClusterBalancerDecision>,
    /// The `play_redirect` hook of the balancer; absent while none is bound and nothing was
    /// ever decided by one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<ClusterBalancerRedirect>,
}

/// The `play_redirect` hook of the balancer (`cluster.balancer.redirect`) and how its answers
/// were used. A hook can never refuse a viewer: whatever goes wrong the balancer's own choice
/// is used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterBalancerRedirect {
    /// The `play_redirect` endpoint the balancer asks; absent when the binding was removed
    /// after counts were made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Requests a fresh answer of the hook steered.
    pub hook: u64,
    /// Requests a cached answer of the hook steered.
    pub cached: u64,
    /// Requests that took the balancer's own choice (no opinion, a failure, a refusal, an
    /// answer that broke a rule).
    pub default: u64,
}

/// One node as the balancer sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterBalancerNode {
    /// Node id.
    pub id: String,
    /// Whether this is the node that answers.
    pub is_self: bool,
    /// The node's zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// The node's state in the view.
    pub state: NodeState,
    /// Used share of its scarcest resource.
    pub load: f64,
    /// Its weight (size times headroom below `max_load`); 0 for a node that cannot be chosen.
    pub weight: f64,
    /// Its share of the viewers among the nodes of the best tier (0 when not in it).
    pub share: f64,
    /// `available`, `overloaded` (chosen only when no node has room), `draining` (last
    /// resort), or why it is excluded: `not_deliver`, `unavailable`, `no_stream`,
    /// `no_play_url`.
    pub status: String,
    /// How many aligned streams of the node are `behind` or `ahead` of their group (the
    /// balancer ranks the node after the aligned ones for those streams).
    #[serde(default)]
    pub unaligned_streams: u32,
}

/// Redirects of one node for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterBalancerSample {
    /// The target node, or `none`.
    pub node: String,
    /// `weighted`, `zone`, `dvr_range`, `unaligned`, `overloaded`, `draining`, `no_candidate`
    /// or `hook` (the `play_redirect` hook chose).
    pub reason: String,
    /// How many requests.
    pub count: u64,
}

/// One decision of the balancer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterBalancerDecision {
    /// When (Unix milliseconds).
    pub at_ms: u64,
    /// The play path family.
    pub family: String,
    /// The stream, when the path named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// The zone of the client's network, when it matched one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_zone: Option<String>,
    /// The node chosen, or none when nothing could serve.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Why.
    pub reason: String,
}

/// `GET /api/v1/cluster/align`: the streams of this server that align with others and the sets
/// they belong to, as this server knows them (on the controller every set is complete). The
/// first cut of the alignment API: the stream pages and the cluster view build on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClusterAlign {
    /// The controller this server knows of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
    /// This server's node id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Whether this server runs the decider.
    pub decider: bool,
    /// The aligned streams that run here.
    pub streams: Vec<AlignStreamView>,
    /// The sets (one per align key), from the last plan this server received or, on the
    /// decider, as the decider has them.
    pub sets: Vec<AlignSetView>,
}

/// One aligned stream of this server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlignStreamView {
    /// The stream id.
    pub stream: String,
    /// The input on air.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// How the stream holds the plan (the `align` block of the stream status).
    #[serde(flatten)]
    pub align: StreamAlign,
}

/// One set of servers that carry the same channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AlignSetView {
    /// The align key.
    pub key: String,
    /// The generation of the plan.
    pub generation: u64,
    /// How long after the earliest member the group sends, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ms: Option<i64>,
    /// Members that are present and aligned.
    #[serde(default)]
    pub aligned: u32,
    /// Members that are present.
    #[serde(default)]
    pub present: u32,
    /// How far apart the present members send the same picture, milliseconds (largest error
    /// against the plan minus the smallest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spread_ms: Option<i64>,
    /// The largest error against the plan of any present member, milliseconds (absolute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_error_ms: Option<i64>,
    /// The members.
    pub members: Vec<AlignMemberView>,
}

/// One member of a set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AlignMemberView {
    /// The node id.
    pub node: String,
    /// Its state as the decider sees it.
    pub state: String,
    /// Why it is not aligned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// How much later than the earliest member it receives the content, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_ms: Option<i64>,
    /// Its buffer, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<i64>,
    /// Its error against the plan, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_ms: Option<i64>,
    /// Whether it answered the decider's last exchange. A member that did not shows state
    /// `absent`, with its lag when the decider knows it.
    pub present: bool,
    /// Its smallest buffer, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_ms: Option<i64>,
    /// Its largest buffer, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<i64>,
    /// The bound of the error of its clock against the decider's, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_uncertain_ms: Option<i64>,
}

/// The `align` block of `GET /streams/{id}/status`: how this stream holds the plan of its
/// group. Only streams with `align` that run on this server have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamAlign {
    /// The align key.
    pub key: String,
    /// `aligned`, `converging`, `behind`, `ahead`, `alone`, `no_plan`, `different_source`,
    /// `unsupported`, `fed_by_member`, `off` or `no_memory`.
    pub state: String,
    /// Why it is not aligned: `too_far_behind`, `max_reached`, `byte_cap`, `no_pcr` (no clock
    /// to sample), `timeline_jump`, or `no_video` (from a server of stage 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The time behind or beyond, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_ms: Option<u64>,
    /// The generation of the plan it applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// The buffer now, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
    /// The buffer the plan asks, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_delay_ms: Option<u64>,
    /// Against the plan, milliseconds (positive: later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_ms: Option<i64>,
    /// The smallest buffer of this server, milliseconds (with `cover_ms`).
    pub floor_ms: u64,
    /// How much of the floor allows for the lag of the backup inputs (`cover_backups`),
    /// milliseconds; absent when nothing is covered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_ms: Option<u64>,
    /// The largest buffer of this server, milliseconds.
    pub max_ms: u64,
    /// How much later than the earliest member of the set this server receives the content,
    /// milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_ms: Option<i64>,
    /// Bytes held.
    pub buffer_bytes: u64,
    /// The bound of the error of this server's clock against the decider's, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_uncertain_ms: Option<i64>,
    /// The node that runs the decider this server follows (this server's own id on the
    /// decider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decider: Option<String>,
    /// How long ago the last plan came in, milliseconds (0 on the decider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_age_ms: Option<u64>,
    /// Steps that made the output wait.
    pub steps_wait: u64,
    /// Steps that skipped content.
    pub steps_drop: u64,
    /// Gaps of missing content.
    pub gaps: u64,
    /// Moves of the group target this server was told of since it started.
    pub retargets: u64,
    /// When the state last changed, Unix milliseconds (absent before this server saw it
    /// change).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_change: Option<u64>,
}

/// `GET /streams/{id}/align`: the set this stream belongs to, with every member as the plan's
/// member table has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamAlignSet {
    /// The stream id.
    pub stream: String,
    /// This server's view of the stream (the same as `align` in the stream status).
    pub align: StreamAlign,
    /// The set; absent while no plan has come in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<AlignSetView>,
}

/// The body of `POST /cluster/align/retarget` and `POST /streams/{id}/align/retarget`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlignRetargetRequest {
    /// Stream ids of this server whose align sets are meant (or align keys the table of this
    /// server knows). Ignored by `POST /streams/{id}/align/retarget`.
    #[serde(default)]
    pub ids: Vec<String>,
    /// `tighten`: the smallest target inside the most intervals (it may fall); `fit`: the
    /// target inside the most intervals, the current one on a tie.
    pub action: AlignRetargetAction,
}

/// What an operator asks of a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlignRetargetAction {
    /// The smallest target inside the most intervals; it may fall.
    Tighten,
    /// The target inside the most intervals, the current one on a tie.
    Fit,
}

/// The answer of a retarget request: it is queued at the decider and carried out at its next
/// step (within a second).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlignRetargetResult {
    /// The align keys asked for.
    pub keys: Vec<String>,
    /// What was asked.
    pub action: AlignRetargetAction,
}

// ---- the cluster-wide stream list --------------------------------------------------------

/// One stream as a node reports it to the other nodes (`GET /cluster/v1/stream-list`): every
/// stream the operator sees on that node, also the disabled ones, with the numbers of the
/// moment it answered.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PeerStreamRow {
    /// Stream id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Whether the stream is enabled in the node's config.
    pub enabled: bool,
    /// State (`onair`, `error`, `off`, `starting`, `idle`, `no_input`).
    pub state: String,
    /// Bitrate of the outgoing transport stream, bit/s.
    pub bitrate_bps: u64,
    /// Viewer sessions of the stream on that node.
    pub viewers: u32,
    /// The stage the stream runs as on that node (`local` for a stream of the node's own
    /// config, else `ingest`, `transcode`, `dvr` or `deliver` of a placed stream).
    pub stage: String,
}

/// The streams of a node (`GET /cluster/v1/stream-list`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PeerStreams {
    /// The streams, in the node's config order.
    pub streams: Vec<PeerStreamRow>,
}

/// `GET /api/v1/cluster/streams`: every stream of the cluster with its state on every node,
/// as this node sees it. Without a `cluster` section `enabled: false` and both lists are
/// empty (a standalone server shows its plain stream list).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ClusterStreams {
    /// Whether this node is part of a cluster.
    pub enabled: bool,
    /// The id of this node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Every node of the cluster, this one first, then in config order.
    pub nodes: Vec<ClusterStreamsNode>,
    /// Every stream that any node reports, by name.
    pub streams: Vec<ClusterStreamView>,
}

/// One node of [`ClusterStreams`] and where its numbers come from.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ClusterStreamsNode {
    /// Node id.
    pub id: String,
    /// Whether this is the node answering.
    pub is_self: bool,
    /// State of the node as this node sees it.
    pub state: NodeState,
    /// Where the stream states of this node come from: `live` (asked within the last few
    /// seconds), `catalogue` (its last catalogue: no disabled streams and no viewers, for an
    /// older node without the stream list) or `none` (nothing known: the node does not
    /// answer).
    pub source: String,
    /// The address of the node's dashboard (`cluster.nodes[].api_url`), for links to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashboard_url: Option<String>,
    /// Why the node's streams are not known (or only from its catalogue).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Streams the node reports.
    pub streams: u32,
    /// Of those, the streams on air.
    pub on_air: u32,
}

/// One stream of [`ClusterStreams`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ClusterStreamView {
    /// Stream id.
    pub id: String,
    /// Display name (this node's, else that of the first node that reports the stream).
    pub name: String,
    /// Category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Whether the stream is in this node's own list (its page opens on this dashboard).
    pub local: bool,
    /// The stream on every node that reports it, in the order of [`ClusterStreams::nodes`].
    /// A node that is missing does not have the stream (or is not known, see its `source`).
    pub nodes: Vec<ClusterStreamCell>,
}

/// A stream on one node.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ClusterStreamCell {
    /// Node id.
    pub node: String,
    /// State (`onair`, `error`, `off`, `starting`, `idle`, `no_input`).
    pub state: String,
    /// Whether the stream is enabled on that node.
    pub enabled: bool,
    /// Bitrate of the outgoing transport stream, bit/s.
    pub bitrate_bps: u64,
    /// Viewer sessions on that node; absent when the node only gave its catalogue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewers: Option<u32>,
    /// The stage the stream runs as there (`local`, `ingest`, `transcode`, `dvr`,
    /// `deliver`).
    pub stage: String,
}

/// What `POST /api/v1/cluster/nodes/{id}/streams/{stream}/{action}` asks another node over the
/// cluster link (`POST /cluster/v1/stream-action`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PeerStreamAction {
    /// Stream id.
    pub stream: String,
    /// `start`, `stop` or `restart`.
    pub action: String,
    /// The user or token that asked on the node that forwards the action (for the audit
    /// log of the node that runs it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

/// The answer of `POST /cluster/v1/stream-action`: the HTTP status and the body the node's
/// own stream route gave (the forwarding node hands both to its caller).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PeerStreamActionAnswer {
    /// HTTP status of the node's own route.
    pub status: u16,
    /// Its JSON body (the usual `{ ok, data | error }` envelope).
    pub body: serde_json::Value,
}
