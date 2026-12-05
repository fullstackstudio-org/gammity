//! The cluster (`cluster`): the nodes this gammity works with, how it authenticates them and
//! how it watches them.
//!
//! Without a `cluster` section gammity behaves exactly as a single server. With one, it polls
//! every other node once a second over listeners with the `cluster` role, signs every
//! node-to-node request with keys derived from `secret`, and keeps a view of the state of each
//! node.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::is_false;
use super::hooks::BalancerRedirect;
use super::net::Cidr;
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
default_value!(balancer_max_load: f64 = 0.85);
default_value!(standby_dead_after_ms: u32 = 1500);
default_value!(standby_priority: u32 = 100);
default_value!(standby_preempt_delay_ms: u32 = 30_000);
default_value!(yes: bool = true);
default_value!(gpu_upgrade_after_s: u32 = 120);

/// Shortest `cluster.scheduler.gpu_upgrade_after_s`.
pub const MIN_GPU_UPGRADE_AFTER_S: u32 = 5;
/// Longest `cluster.scheduler.gpu_upgrade_after_s`.
pub const MAX_GPU_UPGRADE_AFTER_S: u32 = 3600;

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
    /// The cluster secret the cluster starts with (a join code fills it in). Every
    /// node-to-node request is signed with keys derived from the cluster key; it never travels
    /// over the network in the clear. gammity rotates the key by itself (every 30 days, the
    /// old key stays accepted for 7 days) and keeps the rotated keys in its own state
    /// (`<data_dir>/cluster/keyring.json`), not in this file: this value stays as written.
    /// Changing it here replaces the rotated key on this node (do it on every node, as after
    /// a leak). With `${env:NAME}` the secret is managed in the variable and gammity does not
    /// rotate it. Whoever holds the key has full access to the cluster. At least 32
    /// characters.
    pub secret: Secret,
    /// Deprecated (advanced): a secret still accepted from a rotation by hand. gammity
    /// rotates the cluster key by itself; this stays valid for clusters that rotate by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("deprecated" = true))]
    pub previous_secret: Option<Secret>,
    /// Deprecated (advanced): a secret already accepted for a rotation by hand. gammity
    /// rotates the cluster key by itself; this stays valid for clusters that rotate by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("deprecated" = true))]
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
    /// Every node of the cluster, this one included (at most 64). They may also be written
    /// in `nodes[]` with `"relation": "neighbor"`.
    #[serde(
        default,
        serialize_with = "super::node::serialize_written",
        skip_serializing_if = "super::node::none_written"
    )]
    pub nodes: Vec<ClusterNode>,
    /// Sets of nodes that share work for some roles. A role in a group must be held by every
    /// member.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ClusterGroup>,
    /// What every node shares through the controller: sections and
    /// selectors such as `"softcam"`, `"epg.sources"`, `"settings.failover"`,
    /// `"streams:tag=news"`, `"streams:id=npo-*"` or `"defaults"`. Everything not listed stays
    /// local to the node. A group's `sync` wins for its members, section by section. Absent
    /// here and on every group: nothing is shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<ClusterSync>,
    /// The scheduler of the controller: how jobs of placed streams and
    /// transcoders are moved between nodes.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub scheduler: SchedulerSettings,
    /// How a node pulls a stream from another node: `http` (default;
    /// HTTP-TS on the cluster link) or `srt` (the link's SRT transport, for lossy hops). It
    /// is the default for every hop; `transport_rules` override it per pair of nodes, groups
    /// or zones. A `gammity` input with its own `transport` other than `auto` wins over both.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    #[schemars(transform = super::defaults::default_schema::<ClusterTransport>)]
    pub transport: ClusterTransport,
    /// SRT latency in milliseconds for hops over SRT that have none of their own; the pull
    /// uses the larger of this and what the providing node offers. Default: what the
    /// providing node offers (200 ms unless its link output says otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 20, max = 10_000))]
    pub srt_latency_ms: Option<u32>,
    /// Transport per pair of nodes, groups or zones (at most 64). A hop between two nodes
    /// takes the transport of the most specific rule that covers it (a node id counts more
    /// than a group, a group more than a zone; equal: the first rule); a hop no rule covers
    /// takes `transport`. Changing the rules applies live: a running pull whose transport
    /// changed is restarted, the others are left alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transport_rules: Vec<TransportRule>,
    /// What a node does with a catch-up (DVR) request for a range its own archive lacks when
    /// another node's archive holds it: `proxy` (default) authorises the viewer here and
    /// relays the answer of that node over the cluster link (it works for nodes viewers
    /// cannot reach and needs no `play_url`); `redirect` answers `302` to that node's
    /// `play_url`; `off` answers `404`. A node's own `dvr.fallback` wins over it. While it is
    /// left out (and the node has none of its own), an archive with `dvr.encryption` is
    /// redirected instead, because the relay is clear. Read per request, so a change applies
    /// live. Before 0.8.2 the default was `redirect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(transform = super::defaults::default_schema::<DvrFallback>)]
    pub dvr_fallback: Option<DvrFallback>,
    /// The balancer: how nodes with the `balancer` role answer `/lb/`.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub balancer: BalancerSettings,
    /// The hot-standby pair: two nodes run every stream warm, and the
    /// outputs that must not exist twice (multicast, modulators, SRT callers, RTMP and HTTP
    /// push, Simulcrypt) send only on the active one. Exclusive with `placement` and with the
    /// `controller` role. Changing it needs a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<ClusterStandby>,
}

/// Most `cluster.balancer.zones`.
pub const MAX_BALANCER_ZONES: usize = 64;

/// How the balancer picks a delivery node (`cluster.balancer`). It only acts on nodes
/// with the `balancer` role, and the settings are read per request, so a change applies live.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BalancerSettings {
    /// A node whose scarcest resource (CPU, outgoing bandwidth or viewer sessions, as far as
    /// it reports a capacity) is used above this share counts as full: it is only chosen
    /// when no other delivery node is available. Default: 0.85.
    #[serde(
        default = "balancer_max_load::get",
        skip_serializing_if = "balancer_max_load::is"
    )]
    #[schemars(transform = balancer_max_load::schema)]
    #[schemars(range(min = 0.05, max = 1.0))]
    pub max_load: f64,
    /// Client networks and the zone they belong to (at most 64): a client in `cidr` is sent
    /// to a node of that `zone` (`cluster.nodes[].zone`) while one of them is available. The
    /// first matching entry wins; a client that matches none is not tied to a zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<BalancerZone>,
    /// Ask a `play_redirect` hook where to send a viewer before the balancer answers `302`.
    /// The hook can only choose among the candidates or a host in its `allowed_hosts`; it
    /// can never refuse a viewer, and a failing, slow or refusing hook gives the balancer's
    /// own choice. See docs/hooks-play-redirect.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<BalancerRedirect>,
}

impl Default for BalancerSettings {
    fn default() -> Self {
        Self {
            max_load: balancer_max_load::get(),
            zones: Vec::new(),
            redirect: None,
        }
    }
}

/// A client network and its zone (`cluster.balancer.zones[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BalancerZone {
    /// The client network, for example `10.1.0.0/16`.
    pub cidr: Cidr,
    /// The zone of the nodes these clients prefer.
    pub zone: String,
}

/// Most `cluster.standby.witness` targets.
pub const MAX_STANDBY_WITNESSES: usize = 8;

/// Shortest allowed `cluster.standby.dead_after_ms`.
pub const MIN_STANDBY_DEAD_AFTER_MS: u32 = 1000;

/// Longest allowed `cluster.standby.preempt_delay_ms`.
pub const MAX_STANDBY_PREEMPT_DELAY_MS: u32 = 3_600_000;

/// Longest allowed `cluster.standby.dead_after_ms`.
pub const MAX_STANDBY_DEAD_AFTER_MS: u32 = 60_000;

/// The hot-standby pair (`cluster.standby`).
///
/// The two nodes exchange a heartbeat every 300 ms. At start a node waits `dead_after_ms`
/// for its peer: when the peer is active it becomes passive; when the peer does not answer
/// it becomes active, but only while a majority of the `witness` targets is reachable (an
/// isolated node stays passive); when both start together the higher `priority` wins, then
/// the lower node id. A node that comes back stays passive unless `preempt`. Two actives
/// after a partition heals: the one that ranks lower becomes passive at once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClusterStandby {
    /// The other node of the pair (an id of `cluster.nodes`).
    pub peer: String,
    /// The rank of this node when both decide at once (0 to 1000, higher wins; equal: the
    /// lower node id). Default: 100.
    #[serde(
        default = "standby_priority::get",
        skip_serializing_if = "standby_priority::is"
    )]
    #[schemars(transform = standby_priority::schema)]
    #[schemars(range(max = 1000))]
    pub priority: u32,
    /// A node that comes back takes the active role from a peer that ranks lower (the peer
    /// hands it over first, so there are never two actives). Default: false (a returning
    /// node stays passive).
    #[serde(default, skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub preempt: bool,
    /// With `preempt`: how long a returning node runs, and its streams with outputs that
    /// send only on the active node must be on air, before it asks for the role, in
    /// milliseconds (0 to 3600000). Default: 30000.
    #[serde(
        default = "standby_preempt_delay_ms::get",
        skip_serializing_if = "standby_preempt_delay_ms::is"
    )]
    #[schemars(transform = standby_preempt_delay_ms::schema)]
    #[schemars(range(max = 3_600_000))]
    pub preempt_delay_ms: u32,
    /// The peer is down when its heartbeat has not been answered for this long, in
    /// milliseconds (1000 to 60000). Default: 1500.
    #[serde(
        default = "standby_dead_after_ms::get",
        skip_serializing_if = "standby_dead_after_ms::is"
    )]
    #[schemars(transform = standby_dead_after_ms::schema)]
    #[schemars(range(min = 1000, max = 60_000))]
    pub dead_after_ms: u32,
    /// Things a node must reach before it takes the active role from a peer it cannot hear
    /// (at most 8): `tcp://host:port` (a TCP connect) or an `http://` / `https://` URL (a GET
    /// answered below 500). A majority must answer. Use things on the path to the viewers,
    /// such as the gateway. Empty: a node that cannot hear its peer always becomes active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness: Vec<String>,
}

/// A parsed `cluster.standby.witness` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WitnessTarget {
    /// `tcp://host:port`: a TCP connect.
    Tcp {
        /// Host name or address.
        host: String,
        /// Port.
        port: u16,
    },
    /// An `http://` or `https://` URL: a GET answered with a status below 500.
    Http(String),
}

impl WitnessTarget {
    /// Parses a witness; the error is a message for people.
    pub fn parse(text: &str) -> Result<Self, String> {
        if let Some(rest) = text.strip_prefix("tcp://") {
            let rest = rest.trim_end_matches('/');
            let (host, port) = rest
                .rsplit_once(':')
                .ok_or_else(|| "tcp:// needs host:port".to_owned())?;
            let host = host.trim_start_matches('[').trim_end_matches(']');
            if host.is_empty() || host.contains(['/', '@', ' ', '?', '#']) {
                return Err("tcp:// needs a host name or address".to_owned());
            }
            let port: u16 = port
                .parse()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| "tcp:// needs a port from 1 to 65535".to_owned())?;
            return Ok(Self::Tcp {
                host: host.to_owned(),
                port,
            });
        }
        if text.starts_with("http://") || text.starts_with("https://") {
            let rest = text.split_once("://").map_or("", |(_, r)| r);
            if rest.is_empty() || rest.starts_with('/') || rest.contains(' ') {
                return Err("the URL needs a host".to_owned());
            }
            return Ok(Self::Http(text.to_owned()));
        }
        Err("must be tcp://host:port or an http:// or https:// URL".to_owned())
    }
}

/// What a node does with a catch-up request for a range only another node has
/// (`cluster.dvr_fallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DvrFallback {
    // Declared first on purpose: the dashboard offers the options in schema order, and this is
    // the default.
    /// Authorise the viewer on this node and relay the answer of a node that has the range
    /// over the cluster link (the default).
    #[default]
    Proxy,
    /// `302` to the `play_url` of a node that has the range, same path and query, marked
    /// with `_r=1` so the other node never redirects again.
    Redirect,
    /// `404`: only what this node recorded itself.
    Off,
}

impl DvrFallback {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Redirect => "redirect",
            Self::Proxy => "proxy",
            Self::Off => "off",
        }
    }
}

/// Most `cluster.transport_rules`.
pub const MAX_TRANSPORT_RULES: usize = 64;

/// The transport of a hop between two nodes (`cluster.transport`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClusterTransport {
    /// HTTP-TS on the cluster link (the default; TCP, TLS and signing of the cluster).
    #[default]
    Http,
    /// SRT on the providing node's `link.srt_port`, authorised in the handshake with the link
    /// keys derived from the cluster secret.
    Srt,
}

impl ClusterTransport {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Srt => "srt",
        }
    }
}

/// Prefix of a zone selector in a transport rule: `zone:<name>` stands for the nodes whose
/// `zone` is `<name>`.
pub const ZONE_SELECTOR: &str = "zone:";

/// A transport for the hops between two sets of nodes (`cluster.transport_rules[]`).
///
/// Each side lists selectors: a node id, a group id, or `zone:<name>` (the nodes with that
/// `zone`). A hop (one node pulling a stream from another) is covered when one end is on side
/// `a` and the other on side `b`, in either direction. When several rules cover a hop the most
/// specific wins: per side a node id counts 3, a group 2 and a zone 1 (the best selector that
/// matches), and the rule with the highest sum wins; equal sums go to the first rule in the
/// list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TransportRule {
    /// One side of the hop: node ids, group ids or `zone:<name>`.
    pub a: Vec<String>,
    /// The other side of the hop.
    pub b: Vec<String>,
    /// The transport of the covered hops.
    pub transport: ClusterTransport,
    /// SRT latency in milliseconds for these hops (only with `srt`). Default:
    /// `cluster.srt_latency_ms`, else what the providing node offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 20, max = 10_000))]
    pub latency_ms: Option<u32>,
}

/// Where the transport of a hop came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopSource {
    /// `cluster.transport`: no rule covers the hop.
    Default,
    /// `cluster.transport_rules[index]`.
    Rule(usize),
}

impl HopSource {
    /// The config path that decided, for status and logs.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Default => "cluster.transport".to_owned(),
            Self::Rule(i) => format!("cluster.transport_rules[{i}]"),
        }
    }
}

/// The transport of one hop and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hop {
    /// The transport to pull with.
    pub transport: ClusterTransport,
    /// The SRT latency asked for, for `srt` (none: what the provider offers).
    pub latency_ms: Option<u32>,
    /// What decided.
    pub source: HopSource,
}

/// The scheduler of the controller (`cluster.scheduler`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchedulerSettings {
    /// When jobs move to even out the load of a group. `manual` (default): only on
    /// `POST /api/v1/cluster/rebalance`. `auto`: also by itself, at most one job per 30 s and
    /// only while a node of a group is above 85% of a resource and another member below 50%.
    /// Exclusive jobs (tuners, push outputs, Simulcrypt) never move for balance.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub rebalance: RebalanceMode,
    /// Move a transcode ladder that asks for a GPU but runs on the CPU (no GPU node had room
    /// when it was placed, or the GPU node joined late) to a node where the whole ladder fits
    /// on GPUs, once that node has had the room for `gpu_upgrade_after_s`. The move is
    /// make-before-break: the old node keeps the ladder until the new one delivers. At most
    /// once per ladder in 10 minutes; a ladder moved by hand, an exclusive one and one with
    /// `placement.gpu_upgrade: false` stay where they are. Default: true.
    #[serde(default = "yes::get", skip_serializing_if = "yes::is")]
    #[schemars(transform = yes::schema)]
    pub gpu_upgrade: bool,
    /// How long a GPU node must have room for a ladder that runs on the CPU before the ladder
    /// moves there, seconds (5 to 3600). Default: 120.
    #[serde(
        default = "gpu_upgrade_after_s::get",
        skip_serializing_if = "gpu_upgrade_after_s::is"
    )]
    #[schemars(transform = gpu_upgrade_after_s::schema)]
    #[schemars(range(min = 5, max = 3600))]
    pub gpu_upgrade_after_s: u32,
}

impl Default for SchedulerSettings {
    fn default() -> Self {
        Self {
            rebalance: RebalanceMode::default(),
            gpu_upgrade: true,
            gpu_upgrade_after_s: gpu_upgrade_after_s::get(),
        }
    }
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

/// Where the stages of a stream run in a cluster (`streams[].placement`). The
/// controller's scheduler places the ingest stage on one node of the `ingest` group and each
/// DVR replica on a node of the DVR group. Without `placement` a stream runs on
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
    #[schemars(extend("default" = 0))]
    pub priority: u32,
    /// The bitrate the scheduler counts for the stream until its job reports a measured one,
    /// Mbit/s. Default: 8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.01, max = 10_000.0))]
    #[schemars(extend("default" = 8))]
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

/// Where a transcoder runs in a cluster (`transcoders[].placement` and
/// `streams[].transcode.placement` of a stream transcoded inline): the whole ladder on
/// one node of `group`. A stream transcoded inline without it runs its worker in the group of
/// `placement.ingest`, with the stream's priority and no zone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TranscoderPlacement {
    /// The group whose nodes may run the transcoder; it must share the role `transcode`.
    pub group: String,
    /// Higher is placed first when capacity is short (0 to 1000). Default: 0.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    #[schemars(range(max = 1000))]
    #[schemars(extend("default" = 0))]
    pub priority: u32,
    /// CPU cores the scheduler counts for the transcoder. Default: an estimate per rendition
    /// from its resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 1024.0))]
    pub cpu: Option<f64>,
    /// Only nodes with this `zone` may run the transcoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// Whether the scheduler may move the ladder to a GPU node once one has room, when it was
    /// placed on the CPU (`cluster.scheduler.gpu_upgrade`). `false` keeps it where it is.
    /// Default: true.
    #[serde(default = "yes::get", skip_serializing_if = "yes::is")]
    #[schemars(transform = yes::schema)]
    pub gpu_upgrade: bool,
}

/// Where a multiplex runs in a cluster (`multiplexes[].placement`):
/// the whole multiplex (its multiplexer and every output) on exactly one node of `group`,
/// chosen by the controller's scheduler and moved when that node fails. A multiplex with a
/// push output (`udp`, an `srt` caller) is an exclusive job: it sends only while its node
/// holds the fence, so two nodes never send it at once. The streams of its services are
/// pulled to that node from where they run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MuxPlacement {
    /// The group whose nodes may run the multiplex; it must share the role `ingest`.
    pub group: String,
    /// Higher is placed first when capacity is short (0 to 1000). Default: 0.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    #[schemars(range(max = 1000), extend("default" = 0))]
    pub priority: u32,
    /// Adapters (ids of `adapters[]` in a node's config, for example the card of a modulator
    /// that this multiplex feeds) the node must have: only nodes that list every one of them
    /// may run the multiplex.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<String>,
    /// Only nodes with this `zone` may run the multiplex.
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

/// What a cluster or a group shares through the controller.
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
    /// Fields of the shared streams that every node of the cluster (or of the group) keeps
    /// for itself: `inputs` (with `backup`), `outputs`, `dvr`, `transcode`, `epg`. A stream
    /// that arrives new starts with the controller's value; after that each node changes its
    /// own. Needs cluster protocol 1.2 on every node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own: Vec<StreamPart>,
}

impl ClusterSync {
    /// Whether it names nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.share.is_empty() && self.exclude.is_empty() && self.own.is_empty()
    }
}

/// A field of a shared stream that a node can keep for itself (`own`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StreamPart {
    /// `inputs` and `backup`.
    Inputs,
    /// `outputs`.
    Outputs,
    /// `dvr`.
    Dvr,
    /// `transcode`.
    Transcode,
    /// `epg`.
    Epg,
}

impl StreamPart {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inputs => "inputs",
            Self::Outputs => "outputs",
            Self::Dvr => "dvr",
            Self::Transcode => "transcode",
            Self::Epg => "epg",
        }
    }

    /// The keys of a stream this part stands for.
    #[must_use]
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Inputs => &["inputs", "backup"],
            Self::Outputs => &["outputs"],
            Self::Dvr => &["dvr"],
            Self::Transcode => &["transcode"],
            Self::Epg => &["epg"],
        }
    }
}

/// The keyword `none`, used where either a selection or nothing can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoneKeyword {
    /// Nothing.
    None,
}

/// Which of the shared entries of a list a node takes: `"none"` or a selector by id,
/// category or tag (an entry that matches any list is taken).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NodeSelection {
    /// None of the shared entries.
    None(NoneKeyword),
    /// The shared entries that match the selector.
    Selector(super::LinkSelector),
}

/// What one node takes of what its cluster and groups share (`cluster.nodes[].sync`, the
/// `sync` of a neighbor node). A node can only take less: it narrows lists, keeps parts
/// local and keeps fields of the shared streams for itself. Written by the controller into
/// every node's file, so every node agrees on who takes what; change it on the controller.
/// Needs cluster protocol 1.2 on every node.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeSync {
    /// Which shared streams the node takes. Absent: every shared stream. A shared stream
    /// it does not take is removed from the node when the node's copy equals the shared one
    /// (fields it keeps for itself aside); a different stream with that id stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streams: Option<NodeSelection>,
    /// Which shared multiplexes the node takes (absent: every one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplexes: Option<NodeSelection>,
    /// Which shared transcoders the node takes, by id (absent: every one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcoders: Option<NodeSelection>,
    /// Shared parts the node keeps local: a section (`"users"`, `"transcode_profiles"`) or
    /// a part of one (`"epg.sources"`, `"settings.failover"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local: Vec<String>,
    /// Fields of the shared streams the node keeps for itself. Absent: those of the cluster
    /// or group (`own` there); `[]`: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<Vec<StreamPart>>,
}

/// The keyword `all` or `none` of a node's `dvr.record`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AllOrNone {
    /// Every channel.
    All,
    /// No channel.
    None,
}

/// Which channels a node records (`dvr.record` of a node): `"all"`, `"none"` or a selector
/// by id, category or tag (a channel that matches any list is recorded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NodeRecord {
    /// `"all"` or `"none"`.
    Keyword(AllOrNone),
    /// The channels that match the selector.
    Selector(super::LinkSelector),
}

impl NodeRecord {
    /// Whether a stream with these properties is recorded.
    #[must_use]
    pub fn matches(&self, id: &str, category: Option<&str>, tags: &[String]) -> bool {
        match self {
            Self::Keyword(AllOrNone::All) => true,
            Self::Keyword(AllOrNone::None) => false,
            Self::Selector(s) => s.matches(id, category, tags),
        }
    }
}

/// The DVR policy of one node (`cluster.nodes[].dvr`, the `dvr` of a neighbor node). It is
/// applied on top of the streams' own `dvr` sections; stream configs are not rewritten.
/// Written by the controller into every node's file; change it on the controller. Needs
/// cluster protocol 1.2 on every node.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeDvr {
    /// Which channels this node records. Absent: every channel with `dvr`. A channel it
    /// does not record keeps its catch-up through `fallback` (from the nodes that record it),
    /// and the scheduler places no DVR replica of it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<NodeRecord>,
    /// The most hours this node keeps any archive: the lower of this and the stream's
    /// `dvr.retention_h`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub retention_h: Option<u32>,
    /// Whether this node exchanges archive data with other nodes (`dvr.sync` with `repair` or
    /// `mirror`). `false` works both ways: it copies nothing from other nodes and is no
    /// source for theirs. Default: `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub storage_sync: Option<bool>,
    /// What this node does with a catch-up request for a range only another node holds.
    /// Absent: `cluster.dvr_fallback`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<DvrFallback>,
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

    /// Whether node `id` exchanges archive data with other nodes (its `dvr.storage_sync`,
    /// default `true`; a node that is not listed does).
    #[must_use]
    pub fn syncs_storage(&self, id: &str) -> bool {
        self.node(id)
            .and_then(|n| n.dvr.as_ref())
            .and_then(|d| d.storage_sync)
            .unwrap_or(true)
    }

    /// The entry of this node in `nodes`.
    #[must_use]
    pub fn own(&self) -> Option<&ClusterNode> {
        self.node(&self.id)
    }

    /// Whether this node is one of a hot-standby pair (`standby`).
    #[must_use]
    pub fn is_standby(&self) -> bool {
        self.standby.is_some()
    }

    /// The node `id`.
    #[must_use]
    pub fn node(&self, id: &str) -> Option<&ClusterNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// How `consumer` pulls a stream from `provider`: the most specific
    /// `transport_rules` entry that covers the hop, else `transport`. See [`TransportRule`]
    /// for the precedence.
    #[must_use]
    pub fn hop(&self, consumer: &str, provider: &str) -> Hop {
        let mut best: Option<(u32, usize, &TransportRule)> = None;
        for (index, rule) in self.transport_rules.iter().enumerate() {
            let score = |a: &[String], b: &[String]| {
                Some(self.side_score(a, consumer)? + self.side_score(b, provider)?)
            };
            let Some(score) = score(&rule.a, &rule.b).max(score(&rule.b, &rule.a)) else {
                continue;
            };
            if best.is_none_or(|(s, _, _)| score > s) {
                best = Some((score, index, rule));
            }
        }
        match best {
            Some((_, index, rule)) => Hop {
                transport: rule.transport,
                latency_ms: rule.latency_ms.or(self.srt_latency_ms),
                source: HopSource::Rule(index),
            },
            None => Hop {
                transport: self.transport,
                latency_ms: self.srt_latency_ms,
                source: HopSource::Default,
            },
        }
    }

    /// How specifically the selectors of one side of a rule name `node`: 3 for its id, 2 for
    /// a group it is in, 1 for its zone; `None` when no selector matches.
    fn side_score(&self, selectors: &[String], node: &str) -> Option<u32> {
        selectors
            .iter()
            .filter_map(|s| self.selector_score(s, node))
            .max()
    }

    fn selector_score(&self, selector: &str, node: &str) -> Option<u32> {
        if let Some(zone) = selector.strip_prefix(ZONE_SELECTOR) {
            let own = self.node(node)?.zone.as_deref()?;
            return (own == zone).then_some(1);
        }
        if selector == node {
            return Some(3);
        }
        self.groups
            .iter()
            .find(|g| g.id == selector)
            .filter(|g| g.nodes.iter().any(|n| n == node))
            .map(|_| 2)
    }

    /// The nodes a transport rule selector stands for (empty when it names nothing).
    #[must_use]
    pub fn selector_nodes(&self, selector: &str) -> Vec<&str> {
        self.nodes
            .iter()
            .map(|n| n.id.as_str())
            .filter(|n| self.selector_score(selector, n).is_some())
            .collect()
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
    /// TLS material and the hot-standby pair. The secrets take effect at once (a running
    /// node derives its keys again).
    #[must_use]
    pub fn identity_eq(&self, other: &Self) -> bool {
        self.id == other.id && self.tls == other.tls && self.standby == other.standby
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

/// What a node may do. Roles are composable; a small setup gives one node all of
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
    /// The SHA-256 fingerprint of the certificate the node's cluster listener presents (64
    /// hex digits, `:` between the bytes allowed). Filled in by joining with a join code:
    /// the cluster client accepts that certificate from any node even when the
    /// system does not trust it (a self-signed one); a certificate the system trusts is
    /// accepted as well, so a renewal by a trusted CA needs no change. Ignored with `tls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Dashboard access: also list this node in the server switcher and on All servers
    /// (`url` defaults to `api_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manage: Option<super::NodeManage>,
    /// What this node takes of the shared config: less than its cluster and groups share.
    /// Controller-managed: the controller writes it into every node's file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<NodeSync>,
    /// The DVR policy of this node: which channels it records, how long it keeps them at
    /// most, whether it exchanges archive data with other nodes and what it does with a
    /// catch-up request it cannot answer. Controller-managed like `sync`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvr: Option<NodeDvr>,
    /// The transcoding policy of this node: lighter settings of shared transcode profiles
    /// for this node (same rendition ids). Controller-managed like `sync`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcoding: Option<super::NodeTranscoding>,
    /// Set by `Config::resolve` on an entry made from `nodes[]`; never from a config file.
    #[serde(skip)]
    #[schemars(skip)]
    pub node: super::NodeMark,
}

impl ClusterNode {
    /// Whether the node has `role`.
    #[must_use]
    pub fn has_role(&self, role: ClusterRole) -> bool {
        self.roles.contains(&role)
    }
}

/// Declared capacity of a node. Every field is optional.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeCapacity {
    /// CPU cores available to gammity (default: the cores of the machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.1))]
    pub cpu: Option<f64>,
    /// Incoming bandwidth, Mbit/s. Default: the link speed detected on the network interface
    /// the node serves on (Linux); nothing detected is no limit. The scheduler, the balancer
    /// and the nodes that pull from this one count against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub mbps_in: Option<u32>,
    /// Outgoing bandwidth, Mbit/s. Default: the link speed detected on the network interface
    /// the node serves on (Linux); nothing detected is no limit. The scheduler, the balancer
    /// and the nodes that pull from this one count against it.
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Two sites: `a1`, `a2` in zone `a` (group `site-a`), `b1`, `b2` in zone `b`.
    fn cluster(rules: &str, transport: &str) -> Cluster {
        serde_json::from_str(&format!(
            r#"{{
                "id": "a1", "secret": "0123456789abcdef0123456789abcdef",
                "transport": "{transport}",
                "nodes": [
                    {{ "id": "a1", "url": "http://127.0.0.1:1", "zone": "a" }},
                    {{ "id": "a2", "url": "http://127.0.0.1:2", "zone": "a" }},
                    {{ "id": "b1", "url": "http://127.0.0.1:3", "zone": "b" }},
                    {{ "id": "b2", "url": "http://127.0.0.1:4", "zone": "b" }}
                ],
                "groups": [
                    {{ "id": "site-a", "nodes": ["a1", "a2"] }},
                    {{ "id": "site-b", "nodes": ["b1", "b2"] }}
                ],
                "transport_rules": {rules}
            }}"#
        ))
        .expect("cluster")
    }

    fn hop(c: &Cluster, consumer: &str, provider: &str) -> (ClusterTransport, HopSource) {
        let h = c.hop(consumer, provider);
        (h.transport, h.source)
    }

    #[test]
    fn without_rules_every_hop_takes_the_default() {
        let c = cluster("[]", "http");
        assert_eq!(
            hop(&c, "a1", "b1"),
            (ClusterTransport::Http, HopSource::Default)
        );
        let c = cluster("[]", "srt");
        assert_eq!(
            hop(&c, "a1", "a2"),
            (ClusterTransport::Srt, HopSource::Default)
        );
    }

    #[test]
    fn a_node_pair_rule_covers_that_pair_in_both_directions_only() {
        let c = cluster(
            r#"[{ "a": ["a1"], "b": ["b1"], "transport": "srt", "latency_ms": 300 }]"#,
            "http",
        );
        for (x, y) in [("a1", "b1"), ("b1", "a1")] {
            let h = c.hop(x, y);
            assert_eq!(h.transport, ClusterTransport::Srt, "{x} {y}");
            assert_eq!(h.latency_ms, Some(300));
            assert_eq!(h.source, HopSource::Rule(0));
        }
        for (x, y) in [("a1", "b2"), ("a2", "b1"), ("a1", "a2"), ("b1", "b2")] {
            assert_eq!(hop(&c, x, y).1, HopSource::Default, "{x} {y}");
        }
    }

    #[test]
    fn a_group_pair_and_a_zone_pair_cover_every_cross_site_hop() {
        for rules in [
            r#"[{ "a": ["site-a"], "b": ["site-b"], "transport": "srt" }]"#,
            r#"[{ "a": ["zone:a"], "b": ["zone:b"], "transport": "srt" }]"#,
            r#"[{ "a": ["site-a", "nowhere"], "b": ["zone:b"], "transport": "srt" }]"#,
        ] {
            let c = cluster(rules, "http");
            for (x, y) in [("a1", "b1"), ("a2", "b2"), ("b1", "a2")] {
                assert_eq!(hop(&c, x, y).0, ClusterTransport::Srt, "{rules} {x} {y}");
            }
            for (x, y) in [("a1", "a2"), ("b1", "b2")] {
                assert_eq!(hop(&c, x, y).0, ClusterTransport::Http, "{rules} {x} {y}");
            }
        }
    }

    #[test]
    fn the_most_specific_rule_wins_whatever_the_order() {
        let rules = r#"[
            { "a": ["zone:a"], "b": ["zone:b"], "transport": "srt", "latency_ms": 100 },
            { "a": ["site-a"], "b": ["site-b"], "transport": "srt", "latency_ms": 200 },
            { "a": ["a1"], "b": ["b1"], "transport": "http" }
        ]"#;
        let c = cluster(rules, "http");
        assert_eq!(
            hop(&c, "a1", "b1"),
            (ClusterTransport::Http, HopSource::Rule(2))
        );
        assert_eq!(c.hop("a2", "b1").latency_ms, Some(200));
        assert_eq!(
            hop(&c, "a2", "b1").1,
            HopSource::Rule(1),
            "group beats zone"
        );
        // A node against a group (3 + 2) beats a group pair (2 + 2).
        let rules = r#"[
            { "a": ["site-a"], "b": ["site-b"], "transport": "srt" },
            { "a": ["a1"], "b": ["site-b"], "transport": "http" }
        ]"#;
        let c = cluster(rules, "srt");
        assert_eq!(hop(&c, "a1", "b2").1, HopSource::Rule(1));
        assert_eq!(hop(&c, "a2", "b2").1, HopSource::Rule(0));
    }

    #[test]
    fn equal_rules_go_to_the_first_and_the_cluster_latency_is_the_fallback() {
        let rules = r#"[
            { "a": ["site-a"], "b": ["site-b"], "transport": "srt" },
            { "a": ["site-b"], "b": ["site-a"], "transport": "http" }
        ]"#;
        let mut c = cluster(rules, "http");
        assert_eq!(
            hop(&c, "a1", "b1"),
            (ClusterTransport::Srt, HopSource::Rule(0))
        );
        assert_eq!(c.hop("a1", "b1").latency_ms, None);
        c.srt_latency_ms = Some(400);
        assert_eq!(c.hop("a1", "b1").latency_ms, Some(400));
        assert_eq!(
            c.hop("a1", "a2").latency_ms,
            Some(400),
            "also on the default"
        );
    }

    #[test]
    fn a_zone_selector_needs_the_zone_and_selectors_name_their_nodes() {
        let mut c = cluster("[]", "http");
        c.nodes[3].zone = None;
        assert_eq!(c.selector_nodes("zone:b"), ["b1"]);
        assert_eq!(c.selector_nodes("site-a"), ["a1", "a2"]);
        assert_eq!(c.selector_nodes("a2"), ["a2"]);
        assert!(c.selector_nodes("zone:nowhere").is_empty());
        assert!(c.selector_nodes("ghost").is_empty());
    }
}
