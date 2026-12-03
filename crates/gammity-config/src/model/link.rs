//! The gammity link (`link`): a signed, read-only server-to-server protocol under
//! `/link/v1/` that offers streams to named peers.
//!
//! This module holds the publisher side: who may read what (`peers`). Without `peers` nothing
//! under `/link/v1/` exists. A stream is offered by a `link` output (see
//! [`super::LinkOutput`]) or by a peer whose `streams` is `"all"` or a selector.
//!
//! The subscriber side is `upstreams`: where the streams of another server are pulled from
//! and with which key. A `gammity` input (see [`super::GammityInput`]) names them in `from`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use super::net::IpRule;
use crate::secret::Secret;

/// Generates `get()` / `is()` / `schema()` for one defaulted field, like `defaults.rs`.
macro_rules! default_value {
    ($name:ident: $ty:ty = $val:expr) => {
        mod $name {
            #[allow(unused_imports)]
            use super::*;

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

default_value!(max_streams: u32 = 1000);
default_value!(srt_latency_ms: u32 = 200);
default_value!(peer_share: Vec<LinkShare> = LinkShare::DEFAULT_PEER.to_vec());
default_value!(transports: Vec<LinkTransport> = vec![LinkTransport::Http, LinkTransport::Srt]);

/// Shortest link key, in bytes, after `${env:NAME}` is resolved.
pub const MIN_LINK_KEY_LEN: usize = 32;

/// Most peers of one publisher.
pub const MAX_LINK_PEERS: usize = 256;

/// Most upstreams of one subscriber.
pub const MAX_LINK_UPSTREAMS: usize = 64;

/// Most servers a stream may pass through on its way over the link (the `via` list of the
/// descriptor); a longer chain is refused as a loop.
pub const MAX_LINK_HOPS: usize = 8;

/// The gammity link of this server.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Link {
    /// The name of this server towards linked servers; empty uses the host name.
    ///
    /// What a subscriber signs its requests to (the audience of the signature) and names as
    /// the upstream's `publisher` (a-z, 0-9, `_`, `-`). Default: `cluster.id` when there is
    /// a cluster (every node presents the one publisher), else the id kept in
    /// `<data_dir>/link/instance.json`: the host name of the first start (lower-case, other
    /// characters as `-`), or the random instance id of an install that predates that. The
    /// effective id is shown in `GET /api/v1/link`; it never changes by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The address other servers reach this server at; empty derives it from the listeners.
    ///
    /// The base address of this server's link listener, for example
    /// `https://origin.example:8443` (scheme, host and port; no path). It is the address in
    /// the join codes made under Link, Add a peer; a request that names an address of its own
    /// wins. Default: the `url` of this node in `cluster.nodes`, else the first listener with
    /// the `link` role on an address other than loopback (an unspecified bind address takes
    /// the first address of an interface that is up), `https` when that listener has TLS.
    /// The derived address is shown in `GET /api/v1/link`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertise: Option<String>,
    /// The peers that may read streams of this server (default closed: without peers,
    /// `/link/v1/` answers 404 on every listener). Served on listeners with the `link` role.
    #[serde(
        default,
        serialize_with = "super::node::serialize_written",
        skip_serializing_if = "super::node::none_written"
    )]
    pub peers: Vec<LinkPeer>,
    /// The servers this one pulls streams from (`gammity` inputs name them in `from`). Every
    /// enabled upstream is contacted (`hello`, then one long-poll for changes) even while no
    /// input uses it, so its state shows in `GET /api/v1/link`.
    #[serde(
        default,
        serialize_with = "super::node::serialize_written",
        skip_serializing_if = "super::node::none_written"
    )]
    pub upstreams: Vec<LinkUpstream>,
    /// How peers may pull streams over SRT: `auto` (one listener for the whole server),
    /// `outputs` (a stream's own SRT output) or `off` (HTTP-TS only).
    ///
    /// `auto`: one SRT listener of the link serves every stream, on `srt_port` or an automatic
    /// port; callers are authorised with their link key. `outputs`: there is no listener of
    /// the link; a stream is offered over SRT only when it has an enabled `srt` output in
    /// listener mode that a subscriber can call without anything typed in (no `passphrase`,
    /// `streamid` or `packetfilter`, not bound to loopback), and the descriptor announces that
    /// output's port. Such a pull is not authorised with the link key: it is an ordinary
    /// caller of the output (its `play` policy and `max_clients` apply). Streams without such
    /// an output are pulled over HTTP-TS. `off`: HTTP-TS only. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LinkSrt>)]
    pub srt: LinkSrt,
    /// The SRT passphrase of the link, for every node of a cluster; empty: no extra
    /// passphrase.
    ///
    /// 10 to 79 characters (`${env:NAME}` recommended). With `srt: auto` it is mixed into the
    /// key of every SRT pull, which is always encrypted with the caller's link key: a caller
    /// needs both. With `srt: outputs` a stream is offered over SRT only when its `srt` output
    /// has this passphrase (or both are empty). Subscribers use it when they connect: the
    /// other nodes of a cluster have it (`"defaults"` of `cluster.sync` shares it, so it is
    /// set once for the whole cluster), a server outside the cluster sets it on its upstream
    /// entry (`link.upstreams[].srt_passphrase`). Never sent over the link: a descriptor only
    /// says that a passphrase is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srt_passphrase: Option<Secret>,
    /// The UDP port peers pull streams over SRT from (`srt: auto`); empty picks one by itself.
    ///
    /// One SRT listener serves every stream of this server (a caller names the stream in its
    /// SRT stream id), so the port is per server, not per stream, and has nothing to do with
    /// the ports of `srt` outputs. Without a port the listener starts on 8890, or on a free
    /// port when 8890 is taken, and the descriptors announce it, so subscribers need no
    /// setting; set a port to keep it fixed (a firewall rule). `0` is the older spelling of
    /// `srt: off`. Not used with `srt: outputs` or `off`.
    /// Every caller is authorised during the SRT handshake with its link key (a signed stream
    /// id, and a passphrase derived from the key); a caller without a valid signature never
    /// receives a byte. Runs only with `peers` or a `cluster`; the other nodes of a cluster
    /// pull over it too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srt_port: Option<u16>,
    /// Mirror rules: for every stream in the catalogue of the named upstreams
    /// that matches, this server derives a stream with one `gammity` input and the rule's
    /// outputs and policy. Derived streams are never written to this file and are read-only
    /// in the API; a configured stream with the same id wins.
    #[serde(
        default,
        serialize_with = "super::node::serialize_written",
        skip_serializing_if = "super::node::none_written"
    )]
    pub mirrors: Vec<LinkMirror>,
}

impl Link {
    /// The enabled mirror rules.
    pub fn enabled_mirrors(&self) -> impl Iterator<Item = &LinkMirror> {
        self.mirrors.iter().filter(|m| m.enabled)
    }

    /// The peer `id`.
    #[must_use]
    pub fn peer(&self, id: &str) -> Option<&LinkPeer> {
        self.peers.iter().find(|p| p.id == id)
    }

    /// The upstream `id`.
    #[must_use]
    pub fn upstream(&self, id: &str) -> Option<&LinkUpstream> {
        self.upstreams.iter().find(|u| u.id == id)
    }

    /// The SRT mode in effect: `srt`, except that `srt_port: 0` (the older spelling) means
    /// `off`.
    #[must_use]
    pub fn srt_mode(&self) -> LinkSrt {
        if self.srt_port == Some(0) {
            LinkSrt::Off
        } else {
            self.srt
        }
    }

    /// Whether any peer is configured (the publisher exists at all).
    #[must_use]
    pub fn publishes(&self) -> bool {
        !self.peers.is_empty()
    }
}

/// One peer: another gammity (or anything speaking the link protocol) that may read streams
/// of this server with its own key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkPeer {
    /// Peer id, unique among the peers (a-z, 0-9, `_`, `-`); the peer sends it in
    /// `X-Gammity-Node`.
    pub id: String,
    /// The key this peer signs with (`${env:NAME}` recommended), at least 32 characters. One
    /// key per peer, never shared between peers.
    pub key: Secret,
    /// The key before a rotation: still accepted (answers are signed with the key that
    /// verified the request), so the peer can be switched later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_key: Option<Secret>,
    /// Which streams the peer may see: `"linked"` (the streams with an enabled `link`
    /// output, default), `"all"`, or a selector. A stream outside the grant does not exist
    /// for the peer.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LinkStreams>)]
    pub streams: LinkStreams,
    /// What the peer may read of a granted stream. Default: `ts`, `meta`, `epg`, `preview`,
    /// `dvr`; `dvr_mirror` (raw archive copy) must be named explicitly.
    #[serde(default = "peer_share::get", skip_serializing_if = "peer_share::is")]
    #[schemars(transform = peer_share::schema)]
    pub share: Vec<LinkShare>,
    /// Addresses the peer may connect from (addresses, CIDR networks or ranges, after `http.trusted_proxies`); empty: any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<IpRule>,
    /// Concurrent TS pulls of this peer. Default: 1000.
    #[serde(default = "max_streams::get", skip_serializing_if = "max_streams::is")]
    #[schemars(transform = max_streams::schema)]
    #[schemars(range(min = 1))]
    pub max_streams: u32,
    /// A disabled peer is refused like an unknown one, and its running pulls end.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Which components of every stream this peer reads travel to it, by type. Applied on
    /// top of the filter of the stream's `link` output (a component passes only when both let
    /// it through).
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// Set only on the implicit peer entry of another node of this server's cluster (task
    /// 15.4), never from a config file: such a peer sees every stream with every share, and
    /// the `link` output of a stream (meant for outside peers) does not narrow it.
    #[serde(skip)]
    #[schemars(skip)]
    pub cluster_node: bool,
    /// Dashboard access: also list this server in the server switcher and on All servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manage: Option<super::NodeManage>,
    /// Set by `Config::resolve` on an entry made from `nodes[]`; never from a config file.
    #[serde(skip)]
    #[schemars(skip)]
    pub node: super::NodeMark,
}

impl LinkPeer {
    /// The implicit peer entry of the cluster node `id`: every stream, every
    /// share including `dvr_mirror`, no address list, no filter and no limit on concurrent
    /// pulls. Its key is never used: the keys of cluster nodes come from the cluster secret.
    #[must_use]
    pub fn cluster_node(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            key: Secret::new(""),
            previous_key: None,
            streams: LinkStreams::Keyword(LinkStreamsKeyword::All),
            share: LinkShare::ALL.to_vec(),
            allow: Vec::new(),
            max_streams: u32::MAX,
            enabled: true,
            filter: super::ComponentFilter::default(),
            cluster_node: true,
            manage: None,
            node: super::NodeMark::default(),
        }
    }

    /// Whether the peer's own share names `share`.
    #[must_use]
    pub fn shares(&self, share: LinkShare) -> bool {
        self.share.contains(&share)
    }
}

/// How the link offers SRT (`link.srt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkSrt {
    /// One SRT listener for the whole server, on an automatic port (or `srt_port`).
    #[default]
    Auto,
    /// A stream's own SRT output in listener mode; streams without one use HTTP-TS.
    Outputs,
    /// No SRT: HTTP-TS only.
    Off,
}

impl LinkSrt {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Outputs => "outputs",
            Self::Off => "off",
        }
    }
}

/// Which transport a subscriber pulls the transport stream over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkPull {
    /// HTTP-TS (SRT is only used when it is asked for).
    #[default]
    Auto,
    /// HTTP-TS under `/link/v1/streams/{id}/ts`.
    Http,
    /// SRT on the publisher's `link.srt_port`; the pull fails (and the next provider is
    /// tried) when the publisher does not offer it.
    Srt,
}

impl LinkPull {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Http => "http",
            Self::Srt => "srt",
        }
    }
}

/// One upstream: another gammity this server pulls streams from. The other
/// side must list this server as a peer (`link.peers[]`) with the same key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkUpstream {
    /// Upstream id, unique among the upstreams (a-z, 0-9, `_`, `-`); `gammity` inputs name
    /// it in `from`.
    pub id: String,
    /// Base URL of the other server's link listener: `https://host:port`, without user info,
    /// path or query. `http://` needs `allow_plaintext`.
    pub url: String,
    /// The id this server has at the other one: the `id` of its entry in the other server's
    /// `link.peers`. Sent as `X-Gammity-Node`.
    pub peer: String,
    /// The key of that peer entry (`${env:NAME}` recommended), at least 32 characters.
    pub key: Secret,
    /// The key before a rotation: tried once when the current key is refused, so either
    /// side can be switched first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_key: Option<Secret>,
    /// The link id of the other server (its `link.id`): what every request is signed to.
    /// Default: the upstream's own `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    /// How the transport stream is pulled from this upstream: `http`, `srt`, or `auto`
    /// (HTTP-TS). A `gammity` input's own `transport` wins over this one. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LinkPull>)]
    pub transport: LinkPull,
    /// SRT latency in milliseconds for pulls from this upstream; the pull uses the largest
    /// of this, the input's `latency_ms` and what the upstream offers. Default: what the
    /// upstream offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 20, max = 10_000))]
    pub srt_latency_ms: Option<u32>,
    /// The UDP port to call for SRT pulls when the upstream's SRT listener is reached on
    /// another port than the one it announces (a port forward). Default: the port in the
    /// upstream's descriptor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub srt_port: Option<u16>,
    /// The SRT passphrase of the other server's link (its `link.srt_passphrase`, 10 to 79
    /// characters), for SRT pulls when it has one. Default: this server's own
    /// `link.srt_passphrase` (the one of the cluster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srt_passphrase: Option<Secret>,
    /// Allow an `http://` URL. Requests and answers are signed either way, but over plain
    /// HTTP anyone on the path can read the streams.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub allow_plaintext: bool,
    /// A PEM file with the CA certificates that sign the other server's certificate (for a
    /// private CA); only these are trusted for this upstream. Default: the system roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
    /// The SHA-256 fingerprint of the other server's certificate (64 hex digits, `:` between
    /// the bytes allowed): only that certificate is accepted, whoever issued it. Set by
    /// pairing with a join code when the other server's certificate is not trusted by the
    /// system (a self-signed one). A renewed certificate has another fingerprint: pair again,
    /// or remove the pin once the certificate is signed by a trusted CA. Wins over `ca`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// A disabled upstream is not contacted.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Channels of this upstream that this server takes by itself (one mirror rule
    /// `_node_<id>`). Absent: none; a `gammity` input names the channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take: Option<super::NodeTake>,
    /// The most any channel takes over from this upstream (name and logos, guide, preview,
    /// archive), whatever its input or mirror rule asks for. Default: no limit (everything
    /// on, archive `mirror`).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<super::MirrorCeiling>)]
    pub mirror: super::MirrorCeiling,
    /// Dashboard access: also list this server in the server switcher and on All servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manage: Option<super::NodeManage>,
    /// Set by `Config::resolve` on an entry made from `nodes[]`; never from a config file.
    #[serde(skip)]
    #[schemars(skip)]
    pub node: super::NodeMark,
}

impl LinkUpstream {
    /// The link id requests are signed to: `publisher`, else the upstream's own id.
    #[must_use]
    pub fn audience(&self) -> &str {
        self.publisher.as_deref().unwrap_or(&self.id)
    }
}

/// What a peer may read of a stream.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LinkShare {
    /// The transport stream.
    Ts,
    /// Name, description, category, tags, guide id and logo URL.
    Meta,
    /// The programme guide.
    Epg,
    /// The preview picture.
    Preview,
    /// Catch-up through this server's playback code.
    Dvr,
    /// The raw archive (bulk copy); never part of the default.
    DvrMirror,
}

impl LinkShare {
    /// Every share, in a fixed order.
    pub const ALL: [Self; 6] = [
        Self::Ts,
        Self::Meta,
        Self::Epg,
        Self::Preview,
        Self::Dvr,
        Self::DvrMirror,
    ];

    /// The share of a peer that does not name one.
    pub const DEFAULT_PEER: [Self; 5] = [Self::Ts, Self::Meta, Self::Epg, Self::Preview, Self::Dvr];

    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ts => "ts",
            Self::Meta => "meta",
            Self::Epg => "epg",
            Self::Preview => "preview",
            Self::Dvr => "dvr",
            Self::DvrMirror => "dvr_mirror",
        }
    }
}

/// Which streams a peer may see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum LinkStreams {
    /// `"linked"` or `"all"`.
    Keyword(LinkStreamsKeyword),
    /// The streams that match any list of the selector.
    Selector(LinkSelector),
}

impl Default for LinkStreams {
    fn default() -> Self {
        Self::Keyword(LinkStreamsKeyword::Linked)
    }
}

/// A keyword for [`LinkStreams`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkStreamsKeyword {
    /// The streams with an enabled `link` output.
    Linked,
    /// Every stream of this server.
    All,
}

/// Streams by id, category or tag: a stream matches when any list names it. An
/// empty selector matches nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkSelector {
    /// Stream ids.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Stream categories (`streams[].category`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Stream tags (`streams[].tags`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Most mirror rules of one server.
pub const MAX_LINK_MIRRORS: usize = 64;

/// Whether the streams a mirror rule derives run on demand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MirrorOnDemand {
    /// `false`: the derived streams always run (they pull from the upstream all the time);
    /// `true` is the same as `{}`.
    Switch(bool),
    /// The derived streams start at the first play request and stop after `idle_timeout_s`
    /// without viewers.
    On(super::OnDemand),
}

impl Default for MirrorOnDemand {
    fn default() -> Self {
        Self::On(super::OnDemand::default())
    }
}

impl MirrorOnDemand {
    /// The on-demand setting of a derived stream: `None` when the streams always run.
    #[must_use]
    pub fn resolve(&self) -> Option<super::OnDemand> {
        match self {
            Self::Switch(false) => None,
            Self::Switch(true) => Some(super::OnDemand::default()),
            Self::On(od) => Some(od.clone()),
        }
    }
}

/// A mirror rule: whole servers without per-stream config. Every
/// stream that one of the upstreams in `from` offers this server and that matches `include`
/// and not `exclude` becomes a derived stream: one `gammity` input with every matching
/// upstream of `from` (in that order, with failover), the rule's `outputs`, `play` and `dvr`,
/// and the metadata of the upstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkMirror {
    /// Rule id, unique among the mirror rules (a-z, 0-9, `_`, `-`); shown as the reason of
    /// every stream it derives.
    pub id: String,
    /// The upstreams (ids of `link.upstreams`) whose catalogue is mirrored, best first. Inside
    /// a cluster also nodes and groups of `cluster` (a group stands for its members); a stream
    /// that several of them offer becomes one derived stream that pulls from all of them.
    pub from: Vec<String>,
    /// Inside a cluster: the nodes and groups that apply this rule (a node applies it when it
    /// or one of its groups is named; a node outside the scope ignores the rule). Absent: the
    /// nodes with the role `deliver`. Only meaningful with a `cluster` section.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    /// Only streams that match this selector (by id, category or tag; a stream
    /// matches when any list names it). Absent: every stream of the catalogue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<LinkSelector>,
    /// Streams that match this selector are left out (applied after `include`).
    #[serde(default, skip_serializing_if = "is_default")]
    pub exclude: LinkSelector,
    /// Whether the derived streams run on demand: `{ "idle_timeout_s": n }` (default, with
    /// the usual idle timeout) or `false` (always running).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MirrorOnDemand>)]
    pub on_demand: MirrorOnDemand,
    /// The outputs of every derived stream. Only outputs without an address of their own:
    /// `http_ts`, `hls`, `dash`, `icecast` and `preview`, without `path` or `push` (each derived
    /// stream gets the default path of its id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<super::Output>,
    /// The play policy of every derived stream (like `streams[].play`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<super::PlayPolicy>,
    /// The archive of every derived stream (like `streams[].dvr`): it records locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvr: Option<super::StreamDvr>,
    /// Which facilities of the upstream the derived streams take over (like the `mirror` of
    /// a `gammity` input).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<super::GammityMirror>)]
    pub mirror: super::GammityMirror,
    /// A disabled rule derives nothing.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Which components the derived streams accept from the upstream (the `filter` of their
    /// `gammity` input).
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// Set by `Config::resolve` on the rule made from the `take` of an upstream; never from a
    /// config file.
    #[serde(skip)]
    #[schemars(skip)]
    pub node: super::NodeMark,
}

impl LinkSelector {
    /// Whether a stream with these properties matches any list of the selector (an empty
    /// selector matches nothing).
    #[must_use]
    pub fn matches(&self, id: &str, category: Option<&str>, tags: &[String]) -> bool {
        self.ids.iter().any(|i| i == id)
            || category.is_some_and(|c| self.categories.iter().any(|x| x == c))
            || tags.iter().any(|t| self.tags.contains(t))
    }

    /// Whether every list is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.categories.is_empty() && self.tags.is_empty()
    }
}

/// A transport the `link` output offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkTransport {
    /// HTTP-TS under `/link/v1/streams/{id}/ts`.
    Http,
    /// SRT on `link.srt_port`.
    Srt,
}

/// The `link` output: offers the stream to the link peers. It starts no task:
/// the stream is read only while a peer pulls it, and changing the output restarts nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// A disabled `link` output offers nothing to peers whose `streams` is `"linked"`.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Which components of the stream this server offers over the link, by type. A peer's own
    /// `filter` is applied on top (a component passes only when both let it through).
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// Narrows what peers may read of this stream (intersected with each peer's `share`).
    /// Default: no narrowing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<Vec<LinkShare>>,
    /// Only these peers (ids of `link.peers`) may see the stream; empty: every peer whose
    /// grant covers it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<String>,
    /// Transports offered. Default: `http` and `srt` (SRT is only offered while `link.srt_port` is set).
    #[serde(default = "transports::get", skip_serializing_if = "transports::is")]
    #[schemars(transform = transports::schema)]
    pub transports: Vec<LinkTransport>,
    /// SRT latency offered to subscribers, in milliseconds. Default: 200.
    #[serde(
        default = "srt_latency_ms::get",
        skip_serializing_if = "srt_latency_ms::is"
    )]
    #[schemars(transform = srt_latency_ms::schema)]
    #[schemars(range(min = 20, max = 10_000))]
    pub srt_latency_ms: u32,
}

/// The SRT output of `stream` the link offers under `srt: outputs`, and whether it is
/// encrypted: the first enabled `srt` output in listener mode that a subscriber can call
/// without anything typed in (no `streamid` or `packetfilter`, not bound to a loopback
/// address) and whose passphrase matches `link_passphrase` (`link.srt_passphrase`): both
/// empty (not encrypted), or the same (encrypted with the link SRT passphrase, which every
/// subscriber of the link knows).
#[must_use]
pub fn link_srt_output<'a>(
    stream: &'a super::Stream,
    link_passphrase: Option<&Secret>,
) -> Option<(&'a super::SrtOutput, bool)> {
    stream.outputs.iter().find_map(|o| match o {
        super::Output::Srt(srt) if srt_output_callable(srt) => {
            link_srt_passphrase_matches(srt, link_passphrase)?
                .then(|| (srt, srt.passphrase.is_some()))
        }
        _ => None,
    })
}

/// Whether a subscriber of the link could call `srt` (an enabled listener without a stream
/// id or packet filter, not on the shared SRT port, not bound to loopback), whatever its
/// passphrase.
#[must_use]
pub fn srt_output_callable(srt: &super::SrtOutput) -> bool {
    srt.enabled
        && srt.mode == super::SrtMode::Listener
        && !srt.shared
        && srt.streamid.as_deref().is_none_or(str::is_empty)
        && srt.packetfilter.is_none()
        && !srt.host.as_deref().is_some_and(is_loopback_host)
}

/// Whether the passphrase of `srt` is the link SRT passphrase (both empty, or the same);
/// `None` when either cannot be resolved.
#[must_use]
pub fn link_srt_passphrase_matches(
    srt: &super::SrtOutput,
    link_passphrase: Option<&Secret>,
) -> Option<bool> {
    match (srt.passphrase.as_ref(), link_passphrase) {
        (None, None) => Some(true),
        (Some(own), Some(link)) => Some(own.resolve().ok()? == link.resolve().ok()?),
        _ => Some(false),
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_minimal_peer_gets_the_defaults() {
        let p: LinkPeer = serde_json::from_str(r#"{ "id": "edge", "key": "k" }"#).unwrap();
        assert_eq!(p.streams, LinkStreams::Keyword(LinkStreamsKeyword::Linked));
        assert_eq!(p.share, LinkShare::DEFAULT_PEER.to_vec());
        assert!(!p.shares(LinkShare::DvrMirror));
        assert_eq!(p.max_streams, 1000);
        assert!(p.enabled);
        // Defaults are not written back.
        assert_eq!(
            serde_json::to_string(&p).unwrap(),
            r#"{"id":"edge","key":"k"}"#
        );
    }

    #[test]
    fn streams_takes_a_keyword_or_a_selector() {
        let all: LinkStreams = serde_json::from_str(r#""all""#).unwrap();
        assert_eq!(all, LinkStreams::Keyword(LinkStreamsKeyword::All));
        let sel: LinkStreams =
            serde_json::from_str(r#"{ "ids": ["a"], "categories": ["news"] }"#).unwrap();
        assert!(matches!(sel, LinkStreams::Selector(_)));
        assert!(serde_json::from_str::<LinkStreams>(r#""some""#).is_err());
        assert!(serde_json::from_str::<LinkStreams>(r#"{ "idz": [] }"#).is_err());
    }

    #[test]
    fn a_mirror_rule_has_quiet_defaults_and_takes_on_demand_false() {
        let m: LinkMirror = serde_json::from_str(r#"{ "id": "all", "from": ["hq"] }"#).unwrap();
        assert!(m.enabled && m.include.is_none() && m.exclude.is_empty());
        assert_eq!(
            m.on_demand.resolve(),
            Some(crate::model::OnDemand::default())
        );
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"id":"all","from":["hq"]}"#
        );
        let off: LinkMirror =
            serde_json::from_str(r#"{ "id": "all", "from": ["hq"], "on_demand": false }"#).unwrap();
        assert_eq!(off.on_demand.resolve(), None);
        let idle: LinkMirror = serde_json::from_str(
            r#"{ "id": "all", "from": ["hq"], "on_demand": { "idle_timeout_s": 7 } }"#,
        )
        .unwrap();
        assert_eq!(idle.on_demand.resolve().unwrap().idle_timeout_s, 7);
        assert!(
            serde_json::from_str::<LinkMirror>(r#"{ "id": "x", "from": [], "f": 1 }"#).is_err()
        );
    }

    #[test]
    fn a_selector_matches_any_list() {
        let sel = LinkSelector {
            ids: vec!["a".into()],
            categories: vec!["news".into()],
            tags: vec!["hd".into()],
        };
        assert!(sel.matches("a", None, &[]));
        assert!(sel.matches("b", Some("news"), &[]));
        assert!(sel.matches("b", None, &["hd".into()]));
        assert!(!sel.matches("b", Some("sport"), &["sd".into()]));
        assert!(!LinkSelector::default().matches("a", None, &[]));
    }

    #[test]
    fn a_link_output_has_quiet_defaults() {
        let o: LinkOutput = serde_json::from_str(r#"{ "id": "link" }"#).unwrap();
        assert!(o.enabled);
        assert_eq!(o.share, None);
        assert_eq!(o.transports, vec![LinkTransport::Http, LinkTransport::Srt]);
        assert_eq!(o.srt_latency_ms, 200);
        assert_eq!(serde_json::to_string(&o).unwrap(), r#"{"id":"link"}"#);
    }
}
