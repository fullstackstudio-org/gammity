//! Types of the gammity link: what `GET /link` shows of the publisher (its
//! peers, their running pulls and the refusal counters). Keys never appear here; peer
//! addresses only as the operator sees them in the session list.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Answer of `GET /link`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkOverview {
    /// Whether this server offers streams over the link (`link.peers` has entries).
    pub publishing: bool,
    /// The link id peers sign their requests to (`link.id`, else `cluster.id`, else the
    /// instance id); `None` while nothing is published and no id is configured.
    pub id: Option<String>,
    /// The link id an empty `link.id` stands for: `cluster.id`, else the id kept in
    /// `<data_dir>/link/instance.json` (the host name of the first start, or the instance id
    /// of an install from before that).
    #[serde(default)]
    pub default_id: String,
    /// The address other servers reach this server's link listener at: `link.advertise`,
    /// else [`Self::default_advertise`]; what join codes carry when the request names none.
    #[serde(default)]
    pub advertise: Option<String>,
    /// The address an empty `link.advertise` stands for: the `url` of this node in
    /// `cluster.nodes`, else the first listener with the `link` role off loopback; `None`
    /// when none can be derived.
    #[serde(default)]
    pub default_advertise: Option<String>,
    /// The instance id of this server (`cluster.id` or `<data_dir>/link/instance.json`);
    /// `None` until the publisher first needed it.
    pub instance: Option<String>,
    /// Version of the link protocol.
    pub protocol: u32,
    /// The configured peers (without their keys).
    pub peers: Vec<LinkPeerView>,
    /// The running pulls of every peer.
    pub sessions: Vec<LinkSessionView>,
    /// Refused requests since the start, per reason.
    pub refusals: Vec<LinkRefusalCount>,
    /// The servers this one pulls from (`link.upstreams`, and the inline form of `gammity`
    /// inputs), with their state.
    #[serde(default)]
    pub upstreams: Vec<LinkUpstreamView>,
    /// The `gammity` inputs of the running streams.
    #[serde(default)]
    pub inputs: Vec<LinkInputView>,
    /// The mirror rules (`link.mirrors`) and how many streams each derives now.
    #[serde(default)]
    pub mirrors: Vec<LinkMirrorView>,
    /// What the derivation wants an operator to know (a configured stream that wins over a
    /// derived one, an id that cannot be used, ...).
    #[serde(default)]
    pub derived_warnings: Vec<String>,
    /// How the link offers SRT: `auto`, `outputs` or `off` (`link.srt`; `srt_port: 0` is
    /// `off`).
    #[serde(default)]
    pub srt_mode: String,
    /// The SRT listener of the link; `None` while there is none (no peers and no cluster, or
    /// `link.srt_port` is 0).
    #[serde(default)]
    pub srt: Option<LinkSrtView>,
}

/// The SRT listener of the link publisher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkSrtView {
    /// The UDP port: `link.srt_port`, or the automatic port the listener runs on (`None`
    /// until it is bound).
    pub port: Option<u16>,
    /// The port was picked automatically (`link.srt_port` is empty).
    #[serde(default)]
    pub automatic: bool,
    /// The listener is up.
    pub listening: bool,
    /// Why it is not up although it should be (the port could not be bound).
    pub error: Option<String>,
}

/// One mirror rule as `GET /link` shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkMirrorView {
    /// Rule id.
    pub id: String,
    /// The rule is enabled.
    pub enabled: bool,
    /// The upstreams whose catalogue it mirrors.
    pub from: Vec<String>,
    /// Streams it derives now.
    pub streams: usize,
}

/// One peer as `GET /link` shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkPeerView {
    /// Peer id.
    pub id: String,
    /// Whether the peer may connect.
    pub enabled: bool,
    /// Whether its keys could be resolved (an `${env:NAME}` that is unset or too short makes
    /// the peer unusable; the reason is in the log).
    pub usable: bool,
    /// Which streams it may see: `linked`, `all` or `selector`.
    pub streams: String,
    /// What it may read of a granted stream.
    pub share: Vec<String>,
    /// Addresses it may connect from (empty: any).
    pub allow: Vec<String>,
    /// Most concurrent TS pulls.
    pub max_streams: u32,
    /// Its running pulls.
    pub sessions: u32,
    /// Bytes sent to it since the start.
    pub bytes_out: u64,
    /// A key rotation is under way: the peer's key before it is still accepted until the
    /// peer signs with the new one.
    #[serde(default)]
    pub rotating: bool,
}

/// One running pull of a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkSessionView {
    /// Session id (for `DELETE /link/sessions/{id}`; not a viewer session id).
    pub id: u64,
    /// Peer id.
    pub peer: String,
    /// Stream id.
    pub stream: String,
    /// `http` (HTTP-TS) or `srt`.
    pub transport: String,
    /// The peer's address (after `http.trusted_proxies`).
    pub address: Option<String>,
    /// Bytes sent.
    pub bytes: u64,
    /// When the pull started, Unix milliseconds.
    pub since_ms: u64,
    /// Link statistics (SRT only): round-trip time in microseconds, packets lost on the way
    /// to the peer and packets sent again.
    #[serde(default)]
    pub srt: Option<LinkSrtStats>,
}

/// Link statistics of an SRT pull, from the side that shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkSrtStats {
    /// Smoothed round-trip time in microseconds (0: not measured yet).
    pub rtt_us: u64,
    /// Packets lost (detected by the receiver; from the sender's side: reported by it).
    pub lost: u64,
    /// Packets retransmitted (sender) or recovered by a retransmission (receiver).
    pub retransmitted: u64,
    /// Receiver: packets given up on because they could not be recovered within the latency.
    /// Sender (publisher's session list): messages dropped because libsrt's send buffer was
    /// full, as the session's own `dropped` counter counts them.
    pub dropped: u64,
    /// The latency the connection runs with, in milliseconds (receiver only).
    pub latency_ms: Option<u32>,
}

/// Refused requests of one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkRefusalCount {
    /// `unknown_peer`, `bad_signature`, `address`, `stale`, `replay`, `malformed`, `busy`,
    /// `rate_limited` or `max_streams`.
    pub reason: String,
    /// Refusals since the start.
    pub count: u64,
}

/// One upstream as `GET /link` shows it (never its key).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkUpstreamView {
    /// Upstream id (`@<stream>/<input>` for the inline form of a `gammity` input).
    pub id: String,
    /// The base URL of its link listener.
    pub url: String,
    /// The id this server has at the upstream.
    pub peer: String,
    /// The link id requests are signed to.
    pub publisher: String,
    /// `connecting`, `up`, `unauthorized`, `incompatible` or `down`.
    pub state: String,
    /// The last error, when the state is not `up`.
    pub error: Option<String>,
    /// Since when the state holds, Unix milliseconds.
    pub since_ms: u64,
    /// The upstream's clock minus this server's, in milliseconds (from `hello`).
    pub clock_skew_ms: Option<i64>,
    /// A hint when the clocks differ enough to endanger the signatures.
    pub hint: Option<String>,
    /// The gammity version of the upstream.
    pub version: Option<String>,
    /// The instance id of the upstream.
    pub instance: Option<String>,
    /// What the upstream lets this server read.
    pub share: Vec<String>,
    /// Descriptor requests since the start.
    pub descriptor_fetches: u64,
    /// The streams the `gammity` inputs pull from this upstream, with what is known of them.
    pub streams: Vec<LinkUpstreamStream>,
    /// The upstream is another node of this server's cluster (implicit, keys from the
    /// cluster secret).
    #[serde(default)]
    pub cluster_node: bool,
    /// A key rotation is under way: the key before it is kept until the upstream confirmed
    /// the new one.
    #[serde(default)]
    pub rotating: bool,
    /// The upstream's certificate is pinned by its fingerprint (paired with a join code).
    #[serde(default)]
    pub pinned: bool,
}

/// One stream pulled from an upstream, as the cached descriptor shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkUpstreamStream {
    /// The id of the stream at the upstream.
    pub id: String,
    /// `present`, `absent` (the upstream does not have it for this server) or `pending`.
    pub state: String,
    /// Generation of the descriptor.
    pub generation: Option<u64>,
    /// On air at the upstream.
    pub on_air: Option<bool>,
    /// The name at the upstream (with the `meta` share).
    pub name: Option<String>,
    /// The servers the stream passed through, the upstream's own last.
    pub via: Vec<String>,
    /// What the cached descriptor says about the stream (the dashboard's "what the upstream
    /// shares"); absent while the state is not `present`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<LinkStreamSummary>,
}

/// The facilities and timing facts of one upstream stream, taken from its cached descriptor
/// (never the stream's address, key or any file path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkStreamSummary {
    /// The service in the transport stream (name, tracks), when the `ts` share covers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<crate::dto::LinkService>,
    /// Timing facts of the upstream (keyframe interval, segment length, start time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hints: Option<crate::dto::LinkHints>,
    /// The stream runs at the upstream only while someone pulls it.
    pub on_demand: bool,
    /// The upstream shares the guide of the stream with this server.
    pub epg: bool,
    /// The upstream shares the preview picture with this server.
    pub preview: bool,
    /// The upstream offers catch-up (archive) of the stream to this server.
    pub dvr: bool,
    /// The upstream lets this server copy the raw archive (`dvr_mirror`).
    pub dvr_mirror: bool,
}

/// One `gammity` input of a stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkInputView {
    /// The stream it belongs to.
    pub stream: String,
    /// The input id.
    pub input: String,
    /// The id of the stream at the upstream.
    pub upstream_stream: String,
    /// `idle`, `connecting`, `running` or `failed`.
    pub state: String,
    /// Why it failed, or what it waits for.
    pub reason: Option<String>,
    /// The upstream it pulls from now.
    pub provider: Option<String>,
    /// How it pulls: `http` or `srt`.
    pub transport: String,
    /// What decided the transport: `input` (the input's own `transport`), `upstream` (the
    /// entry's), or in a cluster the config path of the rule for the hop
    /// (`cluster.transport_rules[1]`, `cluster.transport`). None for the plain default.
    #[serde(default)]
    pub transport_rule: Option<String>,
    /// Link statistics of the running pull, for `srt` (round-trip time, loss, retransmits).
    #[serde(default)]
    pub srt: Option<LinkSrtStats>,
    /// The generation of the descriptor of the stream at the provider when the pull started.
    pub generation: Option<u64>,
    /// The servers the stream passed through, the provider's own last.
    pub via: Vec<String>,
    /// Times the pull ended and was started again (at the same or the next provider).
    pub reconnects: u64,
    /// Bytes received.
    pub bytes: u64,
    /// The bitrate of the pull over the last second or so, bit/s (0 while it pulls nothing).
    #[serde(default)]
    pub bitrate_bps: u64,
    /// The provider is another node of this server's cluster (a stage hop).
    #[serde(default)]
    pub cluster_hop: bool,
    /// The providers in `from`, best first, with what each is worth now.
    pub providers: Vec<LinkProviderView>,
}

/// One provider of a `gammity` input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkProviderView {
    /// The upstream id.
    pub id: String,
    /// `ready`, `standby`, `pending`, `down`, `unauthorized`, `incompatible`, `missing` or
    /// `loop`.
    pub state: String,
    /// The last error, for `down`.
    pub error: Option<String>,
}

/// Answer of `GET /link/upstreams/{id}/catalogue`: the streams an upstream offers this
/// server, for the stream picker of the dashboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkUpstreamCatalogue {
    /// The upstream id.
    pub upstream: String,
    /// The streams (at most 5000).
    pub streams: Vec<crate::dto::LinkCatalogueEntry>,
    /// The upstream has more streams than listed.
    pub truncated: bool,
}

/// `GET /sources?kind=gammity&q=`: the streams this server can pull from other gammity
/// servers, the other nodes of its cluster and its link upstreams together, for
/// the new-stream wizard. Names streams and providers only: no URL, address or key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceCatalogue {
    /// The kind of source (`gammity`).
    pub kind: String,
    /// The streams that match the search, by name.
    pub sources: Vec<SourceEntry>,
    /// Every provider with its health, whatever the search.
    pub providers: Vec<SourceProvider>,
    /// More streams matched than are listed.
    pub truncated: bool,
}

/// One stream of another gammity server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceEntry {
    /// The id of the stream at the provider (what a `gammity` input names as `stream`).
    pub stream: String,
    /// Display name, when the provider shares it.
    pub name: Option<String>,
    /// Category, when the provider shares it.
    pub category: Option<String>,
    /// The cluster node or link upstream that offers it (what `from` names).
    pub provider: String,
    /// `node` (another node of this cluster) or `upstream` (a link upstream).
    pub provider_kind: String,
    /// The health of the provider (`up`, `down`, `suspect`, `connecting`, ...).
    pub provider_state: String,
    /// On air at a provider that is up.
    pub on_air: bool,
    /// The stream's state at a cluster node (`onair`, `idle`, `error`, ...).
    pub state: Option<String>,
    /// The stage a cluster node runs it as (`local`, `ingest`, `transcode`).
    pub stage: Option<String>,
    /// Codecs of the video and audio tracks.
    pub codecs: Vec<String>,
    /// How it can be pulled: `cluster` (chosen automatically inside the cluster) or `http`
    /// (HTTP-TS over the link).
    pub transports: Vec<String>,
}

/// One provider of [`SourceCatalogue`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceProvider {
    /// Node or upstream id.
    pub id: String,
    /// `node` or `upstream`.
    pub kind: String,
    /// Its health.
    pub state: String,
    /// Streams it offers this server.
    pub streams: u32,
    /// Why its streams are not listed (without addresses).
    pub error: Option<String>,
}
