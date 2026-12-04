//! Nodes (`nodes[]`): every other gammity server, with what it is to this one.
//!
//! A node entry is the existing entry of the machinery plus a `relation`:
//!
//! - `upstream`: a [`LinkUpstream`] (this server pulls from it),
//! - `downstream`: a [`LinkPeer`] (it pulls from this server),
//! - `neighbor`: a [`ClusterNode`] (a member of this server's cluster, this server included),
//! - `managed`: a [`ManagedNode`] (only opened from this dashboard).
//!
//! `nodes[]` is the authored form. [`Config::resolve`](super::Config::resolve) moves every
//! entry into the runtime list of its relation (`link.upstreams`, `link.peers`,
//! `cluster.nodes`, `ui.servers`, plus a `link.mirrors` rule for `take` and a `ui.servers`
//! entry for `manage`) and marks it there with a [`NodeMark`]. Marked entries are never
//! serialised from the runtime lists, so the canonical JSON of a config is the document as
//! written. See `crate::nodes` for the resolution rules.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use super::{
    AllKeyword, ClusterNode, ComponentFilter, GammityDvrMirror, GammityMirror, LinkMirror,
    LinkPeer, LinkSelector, LinkUpstream, MirrorOnDemand, Output, PlayPolicy, StreamDvr, UiServer,
};
use crate::secret::Secret;

/// The prefix of the id of a mirror rule made from `take` of an upstream (`_node_<id>`).
/// Hand-written rules cannot use ids that start with `_`.
pub const TAKE_RULE_PREFIX: &str = "_node_";

/// One other gammity server and what it is to this one. The `relation` key selects the
/// variant; it cannot change in place (remove the entry and add it again).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "relation", rename_all = "snake_case")]
// The variants are the existing entries of the runtime lists, unboxed like those lists hold
// them; a config holds few nodes.
#[allow(clippy::large_enum_variant)]
pub enum Node {
    /// This server takes channels from it: the fields of `link.upstreams[]`.
    Upstream(LinkUpstream),
    /// It takes channels from this server, within its grant: the fields of `link.peers[]`.
    Downstream(LinkPeer),
    /// A member of this server's cluster (this server included): the fields of
    /// `cluster.nodes[]`. Needs a `cluster` section.
    Neighbor(ClusterNode),
    /// Only opened from this dashboard (server switcher, All servers); shares nothing.
    Managed(ManagedNode),
}

/// The relation of a node to this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Relation {
    /// `upstream`.
    Upstream,
    /// `downstream`.
    Downstream,
    /// `neighbor`.
    Neighbor,
    /// `managed`.
    Managed,
}

impl Relation {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upstream => "upstream",
            Self::Downstream => "downstream",
            Self::Neighbor => "neighbor",
            Self::Managed => "managed",
        }
    }
}

impl Node {
    /// The node's id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Upstream(u) => &u.id,
            Self::Downstream(p) => &p.id,
            Self::Neighbor(n) => &n.id,
            Self::Managed(m) => &m.id,
        }
    }

    /// The relation.
    #[must_use]
    pub fn relation(&self) -> Relation {
        match self {
            Self::Upstream(_) => Relation::Upstream,
            Self::Downstream(_) => Relation::Downstream,
            Self::Neighbor(_) => Relation::Neighbor,
            Self::Managed(_) => Relation::Managed,
        }
    }

    /// The dashboard access of the node (`manage`; a `managed` node has none of its own).
    #[must_use]
    pub fn manage(&self) -> Option<&NodeManage> {
        match self {
            Self::Upstream(u) => u.manage.as_ref(),
            Self::Downstream(p) => p.manage.as_ref(),
            Self::Neighbor(n) => n.manage.as_ref(),
            Self::Managed(_) => None,
        }
    }
}

/// A server that is only opened from this dashboard (`relation: "managed"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedNode {
    /// Node id, unique among the nodes (a-z, 0-9, `_`, `-`).
    pub id: String,
    /// Display name in the server switcher and on All servers. Default: the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Base URL of the other server's API listener, for example
    /// `https://tv2.example.net:8000`. The other server must list the origin of this
    /// dashboard in its `http.cors_origins`.
    pub url: String,
    /// API token of the other server (`gammity token create` there): what the All servers
    /// summary uses; dashboard users with the operator or admin role receive it to talk to
    /// the other API directly, observers never do. Use a token with the lowest role that is
    /// enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
}

/// Dashboard access to a node (`manage`): it is also listed in the server switcher and on
/// All servers. An API token is a different trust class than a link key or the cluster
/// secret; pairing never creates one.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeManage {
    /// Base URL of the node's API listener. Default for a neighbor: its `api_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// API token of the node (`gammity token create` there); see `ui.servers[].token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// Display name in the server switcher. Default: the node's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Which channels of an upstream `take` adds by itself: `"all"` or a selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NodeTakeStreams {
    /// Every channel the upstream offers this server.
    All(AllKeyword),
    /// The channels that match any list of the selector.
    Selector(LinkSelector),
}

impl Default for NodeTakeStreams {
    fn default() -> Self {
        Self::All(AllKeyword::All)
    }
}

/// Channels of an upstream that this server takes by itself (`take`): one mirror rule
/// `_node_<id>` in `link.mirrors` that mirrors this upstream, then the `failover` ones.
/// Absent: no channel is taken by itself (a `gammity` input names the channels).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeTake {
    /// Which channels: `"all"` (default) or a selector by id, category or tag.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<NodeTakeStreams>)]
    pub streams: NodeTakeStreams,
    /// Channels that match this selector are left out (applied after `streams`).
    #[serde(default, skip_serializing_if = "is_default")]
    pub exclude: LinkSelector,
    /// Further upstreams (ids of upstream nodes or `link.upstreams`) the channels are pulled
    /// from when this one fails, best first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover: Vec<String>,
    /// The outputs of every taken channel (like `link.mirrors[].outputs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    /// The play policy of every taken channel (like `streams[].play`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
    /// The archive of every taken channel (like `streams[].dvr`): it records locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvr: Option<StreamDvr>,
    /// Whether the taken channels run on demand (like `link.mirrors[].on_demand`).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MirrorOnDemand>)]
    pub on_demand: MirrorOnDemand,
    /// Which facilities of the upstream the taken channels take over (like the `mirror` of a
    /// `gammity` input).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GammityMirror>)]
    pub mirror: GammityMirror,
    /// Which components the taken channels accept from the upstream.
    #[serde(default, skip_serializing_if = "ComponentFilter::is_empty")]
    pub filter: ComponentFilter,
    /// Off: no channel is taken by itself (the rule derives nothing).
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
}

impl Default for NodeTake {
    fn default() -> Self {
        Self {
            streams: NodeTakeStreams::default(),
            exclude: LinkSelector::default(),
            failover: Vec::new(),
            outputs: Vec::new(),
            play: None,
            dvr: None,
            on_demand: MirrorOnDemand::default(),
            mirror: GammityMirror::default(),
            filter: ComponentFilter::default(),
            enabled: true,
        }
    }
}

/// The most the channels of an upstream take over from it (`link.upstreams[].mirror`, the
/// `mirror` of an upstream node): a ceiling over the `mirror` of each `gammity` input and
/// mirror rule. Unlike an input's `mirror`, every field defaults to the most (the archive to
/// `mirror`), so an upstream that sets nothing limits nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorCeiling {
    /// Name, description, category, tags, guide id and logo may be taken over.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub meta: bool,
    /// The programme guide may be taken over.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub epg: bool,
    /// The preview picture may be taken over.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub preview: bool,
    /// The most of the archive: `mirror` (default: a copy may be kept), `proxy` (only
    /// relayed) or `off`.
    #[serde(default = "ceiling_dvr", skip_serializing_if = "is_ceiling_dvr")]
    #[schemars(extend("default" = "mirror"))]
    pub dvr: GammityDvrMirror,
}

fn ceiling_dvr() -> GammityDvrMirror {
    GammityDvrMirror::Mirror
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_ceiling_dvr(v: &GammityDvrMirror) -> bool {
    *v == GammityDvrMirror::Mirror
}

impl MirrorCeiling {
    /// What a `gammity` input with `mirror` really takes over from an upstream with this
    /// ceiling: a facility the ceiling switches off is off, and the archive is the lower of
    /// the two (`off` < `proxy` < `mirror`). The ceiling never widens what the input asks
    /// for, and the default ceiling (everything allowed) returns `mirror` unchanged.
    #[must_use]
    pub fn cap(&self, mirror: GammityMirror) -> GammityMirror {
        GammityMirror {
            meta: mirror.meta && self.meta,
            epg: mirror.epg && self.epg,
            preview: mirror.preview && self.preview,
            dvr: lower_dvr(mirror.dvr, self.dvr),
        }
    }
}

/// The lower of two archive modes in the order `off` < `proxy` < `mirror`.
fn lower_dvr(a: GammityDvrMirror, b: GammityDvrMirror) -> GammityDvrMirror {
    fn rank(m: GammityDvrMirror) -> u8 {
        match m {
            GammityDvrMirror::Off => 0,
            GammityDvrMirror::Proxy => 1,
            GammityDvrMirror::Mirror => 2,
        }
    }
    if rank(a) <= rank(b) { a } else { b }
}

impl Default for MirrorCeiling {
    fn default() -> Self {
        Self {
            meta: true,
            epg: true,
            preview: true,
            dvr: GammityDvrMirror::Mirror,
        }
    }
}

/// Where an entry of a runtime list was written, for an entry [`Config::resolve`] made.
///
/// [`Config::resolve`]: super::Config::resolve
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authored {
    /// `nodes[i]`.
    Node(u32),
    /// `link.upstreams[i]`.
    Upstream(u32),
    /// `link.peers[i]`.
    Peer(u32),
    /// `cluster.nodes[i]`.
    ClusterNode(u32),
}

impl Authored {
    /// The config path of the entry, for example `nodes[3]`.
    #[must_use]
    pub fn path(self) -> String {
        match self {
            Self::Node(i) => format!("nodes[{i}]"),
            Self::Upstream(i) => format!("link.upstreams[{i}]"),
            Self::Peer(i) => format!("link.peers[{i}]"),
            Self::ClusterNode(i) => format!("cluster.nodes[{i}]"),
        }
    }
}

/// What made an entry of a runtime list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Made {
    /// The entry is `nodes[i]` itself.
    Node(u32),
    /// The mirror rule of the `take` of an upstream written at this place.
    Take(Authored),
    /// The `ui.servers` entry of the `manage` of an entry written at this place (for a
    /// `managed` node: [`Made::Node`]).
    Manage(Authored),
}

impl Made {
    /// The config path the entry was written at: `nodes[3]`, `nodes[3].take`,
    /// `link.peers[0].manage`, ...
    #[must_use]
    pub fn path(self) -> String {
        match self {
            Self::Node(i) => Authored::Node(i).path(),
            Self::Take(at) => format!("{}.take", at.path()),
            Self::Manage(at) => format!("{}.manage", at.path()),
        }
    }
}

/// The marker of an entry of a runtime list (`link.upstreams`, `link.peers`, `link.mirrors`,
/// `cluster.nodes`, `ui.servers`) that [`Config::resolve`] made from `nodes[]`, `take` or
/// `manage`. Such entries are never serialised from the runtime list (their authored form
/// is), and the marker is not part of the entry's value: two entries that differ only in
/// their marker are equal.
///
/// [`Config::resolve`]: super::Config::resolve
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeMark(Option<Made>);

impl NodeMark {
    /// A marker for an entry made by `made`.
    #[must_use]
    pub fn new(made: Made) -> Self {
        Self(Some(made))
    }

    /// What made the entry; `None` for an entry written in the list itself.
    #[must_use]
    pub fn made(self) -> Option<Made> {
        self.0
    }

    /// Whether [`Config::resolve`](super::Config::resolve) made the entry.
    #[must_use]
    pub fn is_made(self) -> bool {
        self.0.is_some()
    }
}

impl PartialEq for NodeMark {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for NodeMark {}

/// An entry of a runtime list that may carry a [`NodeMark`].
pub trait Marked {
    /// The marker.
    fn mark(&self) -> NodeMark;
}

macro_rules! marked {
    ($($ty:ty),*) => {
        $(impl Marked for $ty {
            fn mark(&self) -> NodeMark {
                self.node
            }
        })*
    };
}

marked!(LinkUpstream, LinkPeer, LinkMirror, ClusterNode, UiServer);

/// Serialises only the entries of `list` that are written in the list itself (no
/// [`NodeMark`]).
#[allow(clippy::ptr_arg)]
pub(crate) fn serialize_written<T, S>(list: &Vec<T>, serializer: S) -> Result<S::Ok, S::Error>
where
    T: Marked + Serialize,
    S: serde::Serializer,
{
    serializer.collect_seq(list.iter().filter(|e| !e.mark().is_made()))
}

/// Whether `list` has no entry written in the list itself.
#[allow(clippy::ptr_arg)]
pub(crate) fn none_written<T: Marked>(list: &Vec<T>) -> bool {
    list.iter().all(|e| e.mark().is_made())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_relation_parses_and_writes_back_as_written() {
        let cases = [
            json!({ "relation": "upstream", "id": "hq", "url": "https://192.0.2.1:8443",
                    "peer": "edge", "key": "${env:K}", "take": { "streams": { "tags": ["tv"] } },
                    "mirror": { "dvr": "proxy" }, "manage": { "url": "https://192.0.2.1:8000" } }),
            json!({ "relation": "downstream", "id": "edge", "key": "${env:K}",
                    "share": ["ts"], "manage": { "token": "${env:T}" } }),
            json!({ "relation": "neighbor", "id": "n1", "url": "https://192.0.2.2:8443",
                    "roles": ["ingest"] }),
            json!({ "relation": "managed", "id": "b", "name": "Headend B",
                    "url": "https://192.0.2.3:8000", "token": "${env:T}" }),
        ];
        for case in cases {
            let node: Node = serde_json::from_value(case.clone()).unwrap();
            assert_eq!(serde_json::to_value(&node).unwrap(), case);
        }
    }

    #[test]
    fn unknown_keys_and_relations_are_refused() {
        for bad in [
            json!({ "relation": "upstream", "id": "hq", "url": "u", "peer": "p", "key": "k",
                    "nope": 1 }),
            json!({ "relation": "managed", "id": "b", "url": "u", "roles": [] }),
            json!({ "relation": "friend", "id": "b" }),
            json!({ "id": "b", "url": "u" }),
            json!({ "relation": "upstream", "id": "hq", "url": "u", "peer": "p", "key": "k",
                    "take": { "streamz": "all" } }),
        ] {
            assert!(
                serde_json::from_value::<Node>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn take_has_quiet_defaults() {
        let take: NodeTake = serde_json::from_value(json!({})).unwrap();
        assert_eq!(take, NodeTake::default());
        assert_eq!(serde_json::to_value(&take).unwrap(), json!({}));
        let ceiling: MirrorCeiling = serde_json::from_value(json!({ "epg": false })).unwrap();
        assert_eq!(
            ceiling.dvr,
            GammityDvrMirror::Mirror,
            "no other field is capped"
        );
        assert_eq!(
            serde_json::to_value(MirrorCeiling::default()).unwrap(),
            json!({})
        );
        let all: NodeTake = serde_json::from_value(json!({ "streams": "all" })).unwrap();
        assert_eq!(all.streams, NodeTakeStreams::default());
        assert!(serde_json::from_value::<NodeTake>(json!({ "streams": "some" })).is_err());
    }

    #[test]
    fn the_ceiling_never_widens_and_the_default_changes_nothing() {
        use GammityDvrMirror::{Mirror, Off, Proxy};
        let asks = |dvr| GammityMirror {
            meta: true,
            epg: true,
            preview: true,
            dvr,
        };
        // The default ceiling lets everything through, whatever the input asks for.
        for mirror in [
            GammityMirror::default(),
            asks(Off),
            asks(Proxy),
            asks(Mirror),
            GammityMirror {
                meta: false,
                epg: false,
                preview: false,
                dvr: Off,
            },
        ] {
            assert_eq!(MirrorCeiling::default().cap(mirror), mirror);
        }
        // A ceiling switches facilities off and lowers the archive, never raises it.
        let ceiling = MirrorCeiling {
            meta: true,
            epg: false,
            preview: true,
            dvr: Proxy,
        };
        let capped = ceiling.cap(asks(Mirror));
        assert!(capped.meta && !capped.epg && capped.preview);
        assert_eq!(capped.dvr, Proxy);
        assert_eq!(ceiling.cap(asks(Off)).dvr, Off, "off stays off");
        let off = MirrorCeiling {
            dvr: Off,
            ..MirrorCeiling::default()
        };
        assert_eq!(off.cap(asks(Proxy)).dvr, Off);
        // An input that already asks for less keeps it.
        let narrow = GammityMirror {
            meta: false,
            epg: true,
            preview: false,
            dvr: Proxy,
        };
        let all = MirrorCeiling::default();
        assert_eq!(all.cap(narrow), narrow);
        assert!(!ceiling.cap(narrow).meta && !ceiling.cap(narrow).preview);
    }

    #[test]
    fn markers_are_not_part_of_the_value() {
        let a = NodeMark::default();
        let b = NodeMark::new(Made::Node(3));
        assert_eq!(a, b);
        assert!(b.is_made() && !a.is_made());
        assert_eq!(
            Made::Take(Authored::Upstream(2)).path(),
            "link.upstreams[2].take"
        );
        assert_eq!(Made::Manage(Authored::Node(1)).path(), "nodes[1].manage");
    }
}
