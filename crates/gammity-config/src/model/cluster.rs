//! The cluster (`cluster`): the nodes this gammity works with, how it authenticates them and
//! how it watches them (AD-44 membership, AD-45, AD-46, AD-47).
//!
//! Without a `cluster` section gammity behaves exactly as a single server. With one, it polls
//! every other node once a second over listeners with the `cluster` role, signs every
//! node-to-node request with keys derived from `secret`, and keeps a view of the state of each
//! node.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::is_false;
use crate::secret::Secret;

/// Generates `get()` / `is()` / `schema()` for one defaulted field, like `defaults.rs`.
macro_rules! default_value {
    ($name:ident: $ty:ty = $val:expr) => {
        mod $name {
            pub(super) fn get() -> $ty {
                $val
            }

            pub(super) fn is(v: &$ty) -> bool {
                *v == $val
            }

            pub(super) fn schema(schema: &mut schemars::Schema) {
                schema.insert("default".to_owned(), serde_json::json!($val));
            }
        }
    };
}

default_value!(dead_after_ms: u32 = 4000);
default_value!(lease_ms: u32 = 3000);

/// Shortest allowed `cluster.lease_ms`.
pub const MIN_LEASE_MS: u32 = 1000;

/// Longest allowed `cluster.lease_ms`. The controller election also refuses asks that carry
/// a longer lease, and bounds what a node that lost its term file may have granted by it.
pub const MAX_LEASE_MS: u32 = 60_000;

/// Most nodes in one cluster.
pub const MAX_CLUSTER_NODES: usize = 64;

/// Shortest cluster secret, in bytes, after `${env:NAME}` is resolved.
pub const MIN_CLUSTER_SECRET_LEN: usize = 16;

/// The cluster this node belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cluster {
    /// The id of this node; it must be one of `nodes[].id`. Changing it needs a restart.
    pub id: String,
    /// The shared cluster secret (`${env:NAME}` recommended). Every node-to-node request is
    /// signed with keys derived from it; it never travels over the network. Whoever holds it
    /// has full access to the cluster, so treat it like a root credential. At least 32
    /// characters. Changing it needs a restart.
    pub secret: Secret,
    /// The secret before a rotation: requests signed with it are still accepted (and are
    /// answered with it), so nodes can be switched one by one. Step 2 of a rotation: the new
    /// secret becomes `secret`, the old one moves here. Changing it needs a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_secret: Option<Secret>,
    /// The secret of a coming rotation: requests signed with it are already accepted (and are
    /// answered with it), while this node still signs with `secret`. Step 1 of a rotation, on
    /// every node before any node signs with the new secret. Changing it needs a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_secret: Option<Secret>,
    /// Mutual TLS for the cluster listeners and the cluster client: listeners with the
    /// `cluster` role present `cert` and require a client certificate that chains to `ca`;
    /// the client presents the same certificate and verifies peers against `ca`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<ClusterTls>,
    /// Allow `http://` node URLs without `tls`. Node-to-node traffic is then readable on the
    /// network (requests stay signed): only for a private network.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_plaintext: bool,
    /// A node that has not answered for this long is `down`. Default: 4000.
    #[serde(
        default = "dead_after_ms::get",
        skip_serializing_if = "dead_after_ms::is"
    )]
    #[schemars(transform = dead_after_ms::schema)]
    #[schemars(range(min = 1000, max = 600_000))]
    pub dead_after_ms: u32,
    /// Length of a controller lease (used by the controller election). Default: 3000.
    #[serde(default = "lease_ms::get", skip_serializing_if = "lease_ms::is")]
    #[schemars(transform = lease_ms::schema)]
    #[schemars(range(min = 1000, max = 60_000))]
    pub lease_ms: u32,
    /// Every node of the cluster, this one included (at most 64).
    pub nodes: Vec<ClusterNode>,
    /// Sets of nodes that share work for some roles. A role in a group must be held by every
    /// member.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ClusterGroup>,
    /// What every node shares through the controller (AD-55, task 15.3): sections and
    /// selectors such as `"softcam"`, `"epg.sources"`, `"settings.failover"`,
    /// `"streams:tag=news"`, `"streams:id=npo-*"` or `"defaults"`. Everything not listed stays
    /// local to the node. A group's `sync` wins for its members, section by section. Absent
    /// here and on every group: nothing is shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<ClusterSync>,
    /// The scheduler of the controller (AD-49, task 15.6): how jobs of placed streams and
    /// transcoders are moved between nodes.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub scheduler: SchedulerSettings,
}

/// The scheduler of the controller (`cluster.scheduler`, AD-49).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchedulerSettings {
    /// When jobs move to even out the load of a group. `manual` (default): only on
    /// `POST /api/v1/cluster/rebalance`. `auto`: also by itself, at most one job per 30 s and
    /// only while a node of a group is above 85% of a resource and another member below 50%.
    /// Exclusive jobs (tuners, push outputs, Simulcrypt) never move for balance.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub rebalance: RebalanceMode,
}

/// When the scheduler rebalances (`cluster.scheduler.rebalance`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RebalanceMode {
    /// Only when asked (`POST /api/v1/cluster/rebalance`).
    #[default]
    Manual,
    /// Also by itself, guarded (one job per 30 s, a node above 85% and another below 50%).
    Auto,
}

/// Highest `placement.priority`.
pub const MAX_PLACEMENT_PRIORITY: u32 = 1000;

/// Most DVR replicas of one stream.
pub const MAX_DVR_REPLICAS: u32 = 8;

default_value!(dvr_replicas: u32 = 1);

/// Where the stages of a stream run in a cluster (`streams[].placement`, AD-48). The
/// controller's scheduler places the ingest stage on one node of the `ingest` group and each
/// DVR replica on a node of the DVR group (task 15.6). Without `placement` a stream runs on
/// every node that has it in its config, as without a cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamPlacement {
    /// The group whose nodes may ingest the stream (inputs, descrambling, processing and push
    /// outputs); exactly one member runs it. The group must share the role `ingest`.
    pub ingest: String,
    /// The groups whose nodes serve the stream to viewers (not a job: every member serves it,
    /// pulling it on demand). Each must share the role `deliver`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliver: Vec<String>,
    /// Recording on `replicas` nodes of a group that shares the role `dvr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvr: Option<DvrPlacement>,
    /// Higher is placed first when capacity is short (0 to 1000). Default: 0.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    #[schemars(range(max = 1000))]
    pub priority: u32,
    /// The bitrate the scheduler counts for the stream until its job reports a measured one,
    /// Mbit/s. Default: 8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.01, max = 10_000.0))]
    pub bitrate_mbps: Option<f64>,
    /// Only nodes with this `zone` may run the stream's jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

/// The DVR stage of a placed stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvrPlacement {
    /// The group whose nodes record the stream; it must share the role `dvr`.
    pub group: String,
    /// How many members record it, each on another node (1 to 8). Default: 1.
    #[serde(
        default = "dvr_replicas::get",
        skip_serializing_if = "dvr_replicas::is"
    )]
    #[schemars(transform = dvr_replicas::schema)]
    #[schemars(range(min = 1, max = 8))]
    pub replicas: u32,
}

/// Where a transcoder runs in a cluster (`transcoders[].placement`, AD-48): the whole ladder
/// on one node of `group`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TranscoderPlacement {
    /// The group whose nodes may run the transcoder; it must share the role `transcode`.
    pub group: String,
    /// Higher is placed first when capacity is short (0 to 1000). Default: 0.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    #[schemars(range(max = 1000))]
    pub priority: u32,
    /// CPU cores the scheduler counts for the transcoder. Default: an estimate per rendition
    /// from its resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 1024.0))]
    pub cpu: Option<f64>,
    /// Only nodes with this `zone` may run the transcoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "the signature serde's skip_serializing_if needs"
)]
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// What a cluster or a group shares through the controller (AD-55 as amended).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClusterSync {
    /// The shared parts: a section (`"auth"`), a part of a section (`"epg.sources"`,
    /// `"settings.failover"`, `"link.mirrors"`), entries of a list by tag or id pattern
    /// (`"streams:tag=news"`, `"streams:id=npo-*"`), `"<section>:none"` (local, also when the
    /// whole cluster shares it), or `"defaults"` (auth, users, api_tokens, epg, monitoring,
    /// streams, multiplexes, transcoders, transcode_profiles, softcam, cas and link.mirrors).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub share: Vec<String>,
    /// Parts of what `share` names that stay local: a part of a shared section
    /// (`"epg.sources"`) or entries of a shared list (`"streams:tag=local"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

impl ClusterSync {
    /// Whether it names nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.share.is_empty() && self.exclude.is_empty()
    }
}

impl Cluster {
    /// Whether anything is shared through the controller: `sync` here or on a group.
    #[must_use]
    pub fn shares_config(&self) -> bool {
        self.sync.as_ref().is_some_and(|s| !s.share.is_empty())
            || self
                .groups
                .iter()
                .any(|g| g.sync.as_ref().is_some_and(|s| !s.share.is_empty()))
    }

    /// The entry of this node in `nodes`.
    #[must_use]
    pub fn own(&self) -> Option<&ClusterNode> {
        self.node(&self.id)
    }

    /// The node `id`.
    #[must_use]
    pub fn node(&self, id: &str) -> Option<&ClusterNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// The ids of the groups `node` is a member of.
    #[must_use]
    pub fn groups_of(&self, node: &str) -> Vec<String> {
        self.groups
            .iter()
            .filter(|g| g.nodes.iter().any(|n| n == node))
            .map(|g| g.id.clone())
            .collect()
    }

    /// The parts that only take effect after a restart of gammity: the node's identity, the
    /// secrets and the TLS material.
    #[must_use]
    pub fn identity_eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.secret == other.secret
            && self.previous_secret == other.previous_secret
            && self.next_secret == other.next_secret
            && self.tls == other.tls
    }
}

/// Mutual TLS material for the cluster (PEM files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClusterTls {
    /// The CA (PEM) that every node certificate must chain to.
    pub ca: String,
    /// This node's certificate chain (PEM).
    pub cert: String,
    /// This node's private key (PEM file path).
    pub key: String,
}

/// What a node may do (AD-47). Roles are composable; a small setup gives one node all of
/// them.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ClusterRole {
    /// May be elected controller (1, 3 or 5 nodes have it).
    Controller,
    /// Receives sources: tuners, CAM, IP, RTMP, SRT.
    Ingest,
    /// Runs transcoders.
    Transcode,
    /// Records archives.
    Dvr,
    /// Keeps processed streams available for other nodes.
    Origin,
    /// Packages and serves streams to viewers.
    Deliver,
    /// Redirects viewers to a delivery node (`/lb/`).
    Balancer,
}

impl ClusterRole {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Controller => "controller",
            Self::Ingest => "ingest",
            Self::Transcode => "transcode",
            Self::Dvr => "dvr",
            Self::Origin => "origin",
            Self::Deliver => "deliver",
            Self::Balancer => "balancer",
        }
    }
}

/// One node of the cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClusterNode {
    /// Node id, unique in the cluster (letters, digits, `-`, `_`, `.`).
    pub id: String,
    /// Base URL of the node's cluster listener, for example `https://10.0.0.11:8443`.
    pub url: String,
    /// Base URL viewers use to reach the node (redirects of the balancer and of catch-up);
    /// default: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_url: Option<String>,
    /// What the node may do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<ClusterRole>,
    /// Location label (a site or a data centre), for placement and the balancer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// Declared limits per resource; what is not declared is probed or unlimited.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub capacity: NodeCapacity,
    /// Base URL of the node's dashboard and API, for example `https://n1.example:8000`. A
    /// node that refuses a change of shared config (`409 not_controller`) names the
    /// controller's `api_url`, so the dashboard can send the operator there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
}

impl ClusterNode {
    /// Whether the node has `role`.
    #[must_use]
    pub fn has_role(&self, role: ClusterRole) -> bool {
        self.roles.contains(&role)
    }
}

/// Declared capacity of a node (AD-47). Every field is optional.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeCapacity {
    /// CPU cores available to gammity (default: the cores of the machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.1))]
    pub cpu: Option<f64>,
    /// Incoming bandwidth, Mbit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub mbps_in: Option<u32>,
    /// Outgoing bandwidth, Mbit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub mbps_out: Option<u32>,
    /// Viewer sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub sessions: Option<u32>,
    /// Archive space, GB (default: the free space of the archive filesystem).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub dvr_gb: Option<u32>,
}

/// A named set of nodes that share work for some roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClusterGroup {
    /// Group id, unique among the groups.
    pub id: String,
    /// The member nodes, by id.
    pub nodes: Vec<String>,
    /// The roles the group shares; every member must hold each of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<ClusterRole>,
    /// What the members share through the controller (see `cluster.sync`). For a section
    /// it names, this wins over `cluster.sync` for the members. A node in several groups
    /// gets the parts of all of them; two of its groups sharing the same part is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<ClusterSync>,
}
