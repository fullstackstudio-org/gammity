//! Types of the Nodes API (`GET /nodes`, `GET /nodes/{id}`, `POST /nodes/convert` and the
//! `nodes` WebSocket topic): every other gammity server in one list, whatever it is to this
//! one (see `gammity_config::model::Node`). Built from the link state, the cluster view and
//! the servers overview; no key, token or secret appears in any of them.

use gammity_config::nodes::components::ComponentState;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AuditChange, ClusterNodeView, LinkSessionView, LinkUpstreamStream, NodeLoad, NodeMaintenance,
    NodeResources, NodeState,
};

/// Answer of `GET /nodes` and the `nodes` topic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodesOverview {
    /// This server.
    #[serde(rename = "self")]
    pub this: NodesSelf,
    /// How many entries are still written in the older spelling (`link.peers`,
    /// `link.upstreams`, `link.mirrors`, `cluster.nodes`, `ui.servers`); the conversion
    /// moves them to `nodes[]`.
    pub legacy: NodesLegacy,
    /// Every node, one row per entry: a server that is both an upstream and a downstream is
    /// two rows with the same id.
    pub nodes: Vec<NodeRow>,
}

/// This server as the Nodes pages need it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodesSelf {
    /// The id of this server in its cluster; absent without a `cluster` section.
    pub id: Option<String>,
    /// Whether this server has a `cluster` section.
    pub cluster: bool,
    /// The id other servers sign their link requests to (see `GET /link`).
    pub link_id: Option<String>,
}

/// Counts of the entries written in the older spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct NodesLegacy {
    /// Entries of `link.peers`.
    pub peers: u32,
    /// Entries of `link.upstreams`.
    pub upstreams: u32,
    /// Hand-written rules of `link.mirrors`.
    pub mirrors: u32,
    /// Entries of `cluster.nodes`.
    pub cluster_nodes: u32,
    /// Entries of `ui.servers`.
    pub servers: u32,
}

impl NodesLegacy {
    /// Whether anything is written in the older spelling.
    #[must_use]
    pub fn any(&self) -> bool {
        self.peers + self.upstreams + self.mirrors + self.cluster_nodes + self.servers > 0
    }
}

/// Dashboard access of a node (`manage`), without the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeManageView {
    /// The address of its API listener, without credentials.
    pub url: Option<String>,
    /// An API token is stored; it is never shown here (admins read it from `GET /servers`).
    pub has_token: bool,
}

/// One node as the list shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeRow {
    /// The node id (for an entry of `ui.servers`: its name).
    pub id: String,
    /// `upstream`, `downstream`, `neighbor` or `managed`.
    pub relation: String,
    /// Where the entry is written: `nodes`, or `link.upstreams`, `link.peers`,
    /// `cluster.nodes`, `ui.servers` in the older spelling.
    pub spelling: String,
    /// This row is this server itself (a neighbor that is the node answering).
    pub this_server: bool,
    /// The name it is shown with, when it has one.
    pub name: Option<String>,
    /// Where the other server is reached (its link or cluster address, or its API address for
    /// a managed one), without credentials; absent for a downstream (it connects to us).
    pub address: Option<String>,
    /// `up`, `connecting`, `down`, ... (the states of the relation, see `live`).
    pub state: String,
    /// Why, when the state is not a healthy one.
    pub state_reason: Option<String>,
    /// Cluster roles of a neighbor.
    pub roles: Vec<String>,
    /// Zone of a neighbor.
    pub zone: Option<String>,
    /// The gammity version of the other server, when known.
    pub version: Option<String>,
    /// Seconds since the other server started, when it reported it: a neighbor in its last
    /// status, a managed server in its last summary. Absent for an upstream and a downstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_s: Option<u64>,
    /// Dashboard access of the node.
    pub manage: Option<NodeManageView>,
    /// One line for the list.
    pub summary: String,
    /// What the relation shows live.
    pub live: NodeLive,
}

/// What is live about a node, by relation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeLive {
    /// This server pulls from it.
    Upstream(UpstreamLive),
    /// It pulls from this server.
    Downstream(DownstreamLive),
    /// A member of the cluster.
    Neighbor(Box<NeighborLive>),
    /// Only opened from this dashboard.
    Managed(ManagedLive),
}

/// Live state of an upstream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpstreamLive {
    /// `connecting`, `up`, `unauthorized`, `incompatible`, `down` or `disabled`.
    pub state: String,
    /// Its clock minus this server's, in milliseconds.
    pub clock_skew_ms: Option<i64>,
    /// Streams of it that inputs of this server pull.
    pub streams: u32,
    /// Pulls from it that run now.
    pub pulls: u32,
}

/// Live state of a downstream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownstreamLive {
    /// Whether its keys could be resolved.
    pub usable: bool,
    /// Its running pulls.
    pub sessions: u32,
    /// Bytes sent to it since the start.
    pub bytes: u64,
}

/// Live state of a neighbor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NeighborLive {
    /// State as this node sees it.
    pub state: NodeState,
    /// Its load, from its last status.
    pub load: Option<NodeLoad>,
    /// Its capacity per resource.
    pub capacity: Option<NodeResources>,
    /// Maintenance of the node.
    pub maintenance: NodeMaintenance,
    /// Whether it runs the shared config of the cluster (`true`), refused the newest revision
    /// (`false`), or the cluster shares nothing / the node did not report (`null`).
    pub shared: Option<bool>,
}

/// Live state of a managed server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManagedLive {
    /// Whether it answered the last summary request (`null`: not asked yet).
    pub reachable: Option<bool>,
    /// Configured streams.
    pub streams: Option<u32>,
    /// Streams that are not on air.
    pub off_air: Option<u32>,
}

/// Answer of `GET /nodes/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeDetail {
    /// The node id.
    pub id: String,
    /// One entry per relation the id has here.
    pub entries: Vec<NodeEntryDetail>,
}

/// One entry of a node with its live detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeEntryDetail {
    /// The row of the list.
    pub row: NodeRow,
    /// The entry as it is written, secrets shown as `***`.
    pub entry: serde_json::Value,
    /// Upstream: the streams it offers that inputs of this server use, with what is known of
    /// them.
    #[serde(default)]
    pub streams: Vec<LinkUpstreamStream>,
    /// Downstream: its running pulls.
    #[serde(default)]
    pub sessions: Vec<LinkSessionView>,
    /// Neighbor: everything `GET /cluster/nodes/{id}` shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<ClusterNodeView>,
    /// Neighbor: what it effectively takes of the shared config, per component, with the
    /// source (cluster, group or the node) and counts from the shared documents this server
    /// holds. Read-only: the policy is written on the controller.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<ComponentState>,
    /// Why `components` is empty although the cluster shares config (a conflict in the
    /// groups of the node).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub component_problems: Vec<String>,
}

/// What `POST /nodes/convert` moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct NodesMoved {
    /// Entries of `link.upstreams` that became `upstream` nodes.
    pub upstreams: u32,
    /// Entries of `link.peers` that became `downstream` nodes.
    pub downstreams: u32,
    /// Entries of `cluster.nodes` that became `neighbor` nodes.
    pub neighbors: u32,
    /// Entries of `ui.servers` that became `managed` nodes.
    pub managed: u32,
    /// Entries of `ui.servers` that became the `manage` of a node.
    pub manage: u32,
    /// Mirror rules that became the `take` of an upstream.
    pub takes: u32,
}

/// Something the conversion left as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodesConvertNote {
    /// Where it is written.
    pub path: String,
    /// What stays and why.
    pub message: String,
}

/// Answer of `POST /nodes/convert`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodesConvertResult {
    /// Nothing was written (`?preview=1`).
    pub preview: bool,
    /// What moved (or would move).
    pub moved: NodesMoved,
    /// What stays as it is.
    pub notes: Vec<NodesConvertNote>,
    /// The change to the config document, secrets shown as `***`; only in a preview.
    #[serde(default)]
    pub changes: Vec<AuditChange>,
    /// Whether the converted config loads and resolves to the same servers as now.
    pub lossless: bool,
}
