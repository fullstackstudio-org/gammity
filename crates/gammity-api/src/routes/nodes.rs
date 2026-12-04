//! The Nodes API: every other gammity server in one list, whatever it is to this server
//! (`upstream`, `downstream`, `neighbor`, `managed`; see `gammity_config::model::Node`).
//!
//! - `GET /nodes`: one row per entry, from the config (either spelling), the link state, the
//!   cluster view and the cached summaries of the servers overview. It adds no I/O to the
//!   request beyond what `GET /servers/overview` does (a cached fetch of the managed
//!   servers).
//! - `GET /nodes/{id}`: the entries of one id with the live detail of their relation.
//! - `POST /nodes/convert[?preview=1]`: moves the older spelling to `nodes[]` as one config
//!   change (shared-config gate, plan and audit as for every mutation).
//! - `POST /nodes/test`, `POST /nodes/{id}/rotate`: aliases of the link tests and rotations,
//!   plus a test of a managed server.
//!
//! Every answer is built from DTOs, never by serialising the config; the only place an entry
//! is shown as written is `GET /nodes/{id}`, after redaction. No key, token or secret leaves
//! this module, and addresses lose their credentials.

use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::model::{
    ClusterNode, Config, LinkPeer, LinkUpstream, ManagedNode, Marked, Node, UiServer,
};
use gammity_config::nodes::{convert_counted, resolves_equal};
use gammity_config::redact::{self, redact_url};
use gammity_config::secret::Secret;
use gammity_config::{MutationError, load_value};
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutate::{self, Mode};
use super::servers;
use super::testing::{self, Pick};
use crate::ApiState;
use crate::dto::{
    AuditChange, ClusterNodeView, ClusterOverview, DownstreamLive, LinkOverview, ManagedLive,
    NeighborLive, NodeDetail, NodeEntryDetail, NodeLive, NodeManageView, NodeRow, NodesConvertNote,
    NodesConvertResult, NodesLegacy, NodesMoved, NodesOverview, NodesSelf, ServerOverview,
    TestResponse, UpstreamLive,
};
use crate::router::{fail, ok};

/// One entry of the config that is a node, as it is written.
enum Entry<'a> {
    Upstream(&'a LinkUpstream),
    Downstream(&'a LinkPeer),
    Neighbor(&'a ClusterNode),
    Managed(&'a ManagedNode),
    /// An entry of `ui.servers` (the older spelling of a managed node; its id is its name).
    Server(&'a UiServer),
}

impl Entry<'_> {
    fn relation(&self) -> &'static str {
        match self {
            Self::Upstream(_) => "upstream",
            Self::Downstream(_) => "downstream",
            Self::Neighbor(_) => "neighbor",
            Self::Managed(_) | Self::Server(_) => "managed",
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Upstream(e) => &e.id,
            Self::Downstream(e) => &e.id,
            Self::Neighbor(e) => &e.id,
            Self::Managed(e) => &e.id,
            Self::Server(e) => &e.name,
        }
    }

    /// The entry as written, with its `relation`, secrets still in it.
    fn json(&self) -> Value {
        let (value, id) = match self {
            Self::Upstream(e) => (serde_json::to_value(e), None),
            Self::Downstream(e) => (serde_json::to_value(e), None),
            Self::Neighbor(e) => (serde_json::to_value(e), None),
            Self::Managed(e) => (serde_json::to_value(e), None),
            Self::Server(e) => (serde_json::to_value(e), Some(e.name.clone())),
        };
        let mut value = value.unwrap_or(Value::Null);
        if let Value::Object(map) = &mut value {
            map.insert("relation".to_owned(), self.relation().into());
            if let Some(id) = id {
                map.insert("id".to_owned(), id.into());
            }
        }
        value
    }
}

/// Where each entry is written: `nodes`, or the list of the older spelling.
const NODES: &str = "nodes";

/// Every node entry of the config: the older spelling first (upstreams, peers, neighbors,
/// servers), then `nodes[]` in file order. Entries made by `Config::resolve` (they are the
/// authored entry's runtime copy) and the implicit peers of cluster nodes are left out.
fn entries(config: &Config) -> Vec<(&'static str, Entry<'_>)> {
    let mut all = Vec::new();
    all.extend(
        config
            .link
            .upstreams
            .iter()
            .filter(|e| !e.mark().is_made())
            .map(|e| ("link.upstreams", Entry::Upstream(e))),
    );
    all.extend(
        config
            .link
            .peers
            .iter()
            .filter(|e| !e.mark().is_made() && !e.cluster_node)
            .map(|e| ("link.peers", Entry::Downstream(e))),
    );
    if let Some(cluster) = &config.cluster {
        all.extend(
            cluster
                .nodes
                .iter()
                .filter(|e| !e.mark().is_made())
                .map(|e| ("cluster.nodes", Entry::Neighbor(e))),
        );
    }
    all.extend(
        config
            .ui
            .servers
            .iter()
            .filter(|e| !e.mark().is_made())
            .map(|e| ("ui.servers", Entry::Server(e))),
    );
    all.extend(config.nodes.iter().map(|n| {
        (
            NODES,
            match n {
                Node::Upstream(e) => Entry::Upstream(e),
                Node::Downstream(e) => Entry::Downstream(e),
                Node::Neighbor(e) => Entry::Neighbor(e),
                Node::Managed(e) => Entry::Managed(e),
            },
        )
    }));
    all
}

/// What the rows are built from: no I/O, only state the process already holds.
struct Sources {
    config: Arc<Config>,
    link: LinkOverview,
    cluster: Option<ClusterOverview>,
    remote: Option<Arc<Vec<ServerOverview>>>,
}

impl Sources {
    fn of(api: &ApiState, remote: Option<Arc<Vec<ServerOverview>>>) -> Self {
        Self {
            config: api.config().config(),
            link: api.link().overview(),
            cluster: api.cluster().map(|c| c.overview()),
            remote,
        }
    }

    fn remote_of(&self, name: &str, url: &str) -> Option<&ServerOverview> {
        servers::overview_of(self.remote.as_deref()?, name, url)
    }

    fn row(&self, spelling: &str, entry: &Entry<'_>) -> NodeRow {
        match entry {
            Entry::Upstream(u) => self.upstream(spelling, u),
            Entry::Downstream(p) => self.downstream(spelling, p),
            Entry::Neighbor(n) => self.neighbor(spelling, n),
            Entry::Managed(m) => {
                self.managed(spelling, &m.id, m.name.as_deref(), &m.url, m.token.as_ref())
            }
            Entry::Server(s) => {
                self.managed(spelling, &s.name, Some(&s.name), &s.url, s.token.as_ref())
            }
        }
    }

    fn upstream(&self, spelling: &str, u: &LinkUpstream) -> NodeRow {
        let view = self.link.upstreams.iter().find(|v| v.id == u.id);
        let pulls = self
            .link
            .inputs
            .iter()
            .filter(|i| i.provider.as_deref() == Some(u.id.as_str()) && i.state == "running")
            .count();
        let streams = view.map_or(0, |v| v.streams.len());
        let state = if u.enabled {
            view.map_or("connecting", |v| v.state.as_str()).to_owned()
        } else {
            "disabled".to_owned()
        };
        let reason = view.and_then(|v| v.error.clone()).filter(|_| state != "up");
        let summary = match (&reason, state.as_str()) {
            (_, "disabled") => "Switched off".to_owned(),
            (Some(why), _) => why.clone(),
            (None, "up") => format!("{streams} stream{} used, {pulls} running", plural(streams)),
            (None, other) => capitalise(other),
        };
        NodeRow {
            id: u.id.clone(),
            relation: "upstream".to_owned(),
            spelling: spelling.to_owned(),
            this_server: false,
            name: u.manage.as_ref().and_then(|m| m.name.clone()),
            address: Some(redact_url(&u.url)),
            state: state.clone(),
            state_reason: reason,
            roles: Vec::new(),
            zone: None,
            version: view.and_then(|v| v.version.clone()),
            uptime_s: None,
            manage: manage_view(u.manage.as_ref(), None),
            summary,
            live: NodeLive::Upstream(UpstreamLive {
                state,
                clock_skew_ms: view.and_then(|v| v.clock_skew_ms),
                streams: count(streams),
                pulls: count(pulls),
            }),
        }
    }

    fn downstream(&self, spelling: &str, p: &LinkPeer) -> NodeRow {
        let view = self.link.peers.iter().find(|v| v.id == p.id);
        let usable = view.is_none_or(|v| v.usable);
        let sessions = view.map_or(0, |v| v.sessions);
        let bytes = view.map_or(0, |v| v.bytes_out);
        let (state, reason) = if !p.enabled {
            ("disabled", None)
        } else if !usable {
            (
                "unusable",
                Some("its key cannot be resolved (an environment variable is unset or too short)"),
            )
        } else if sessions > 0 {
            ("active", None)
        } else {
            ("idle", None)
        };
        let summary = match state {
            "disabled" => "Switched off".to_owned(),
            "unusable" => "Its key cannot be used".to_owned(),
            _ if sessions == 0 => "No pulls running".to_owned(),
            _ => format!("{sessions} pull{} running", plural(sessions as usize)),
        };
        NodeRow {
            id: p.id.clone(),
            relation: "downstream".to_owned(),
            spelling: spelling.to_owned(),
            this_server: false,
            name: p.manage.as_ref().and_then(|m| m.name.clone()),
            address: None,
            state: state.to_owned(),
            state_reason: reason.map(str::to_owned),
            roles: Vec::new(),
            zone: None,
            version: None,
            uptime_s: None,
            manage: manage_view(p.manage.as_ref(), None),
            summary,
            live: NodeLive::Downstream(DownstreamLive {
                usable,
                sessions,
                bytes,
            }),
        }
    }

    fn neighbor(&self, spelling: &str, n: &ClusterNode) -> NodeRow {
        let view = self
            .cluster
            .as_ref()
            .and_then(|c| c.nodes.iter().find(|v| v.id == n.id));
        let this_server = view.is_some_and(|v| v.is_self)
            || self.config.cluster.as_ref().is_some_and(|c| c.id == n.id);
        let roles: Vec<String> = view
            .map_or_else(|| n.roles.clone(), |v| v.roles.clone())
            .iter()
            .map(|r| role_name(*r))
            .collect();
        let (state, reason, live) = match view {
            Some(v) => (
                v.state.as_str().to_owned(),
                v.error.clone(),
                NeighborLive {
                    state: v.state,
                    load: v.status.as_ref().map(|s| s.load.clone()),
                    capacity: v.status.as_ref().map(|s| s.capacity.clone()),
                    maintenance: v.maintenance.clone(),
                    shared: v
                        .status
                        .as_ref()
                        .filter(|s| s.shared.enabled)
                        .map(|s| !s.shared.out_of_sync),
                },
            ),
            // No cluster running here (the entry needs a `cluster` section).
            None => (
                "unavailable".to_owned(),
                Some("this server has no cluster section".to_owned()),
                NeighborLive {
                    state: crate::dto::NodeState::Down,
                    load: None,
                    capacity: None,
                    maintenance: crate::dto::NodeMaintenance::default(),
                    shared: None,
                },
            ),
        };
        let summary = if roles.is_empty() {
            "No roles".to_owned()
        } else {
            roles.join(", ")
        };
        NodeRow {
            id: n.id.clone(),
            relation: "neighbor".to_owned(),
            spelling: spelling.to_owned(),
            this_server,
            name: n.manage.as_ref().and_then(|m| m.name.clone()),
            address: Some(redact_url(&n.url)),
            state,
            state_reason: reason,
            roles,
            zone: view.map_or_else(|| n.zone.clone(), |v| v.zone.clone()),
            version: view.and_then(|v| v.status.as_ref().map(|s| s.version.clone())),
            uptime_s: view.and_then(|v| v.status.as_ref().map(|s| s.uptime_s)),
            manage: manage_view(n.manage.as_ref(), n.api_url.as_deref()),
            summary,
            live: NodeLive::Neighbor(Box::new(live)),
        }
    }

    fn managed(
        &self,
        spelling: &str,
        id: &str,
        name: Option<&str>,
        url: &str,
        token: Option<&Secret>,
    ) -> NodeRow {
        // `ui.servers` is keyed by name: a managed node without a name is listed by its id.
        let key = name.unwrap_or(id);
        let seen = self.remote_of(key, url);
        let (state, reason) = match seen {
            Some(s) if s.reachable => ("up", None),
            Some(s) => ("unreachable", s.error.clone()),
            None => ("unknown", None),
        };
        let summary = match seen {
            Some(s) if s.reachable => format!(
                "{} stream{}, {} off air",
                s.streams_total.unwrap_or(0),
                plural(s.streams_total.unwrap_or(0) as usize),
                off_air(s).unwrap_or(0)
            ),
            Some(_) => reason.clone().unwrap_or_else(|| "Not reachable".to_owned()),
            None => "Not asked yet".to_owned(),
        };
        NodeRow {
            id: id.to_owned(),
            relation: "managed".to_owned(),
            spelling: spelling.to_owned(),
            this_server: false,
            name: name.map(str::to_owned),
            address: Some(redact_url(url)),
            state: state.to_owned(),
            state_reason: reason,
            roles: Vec::new(),
            zone: None,
            version: seen.and_then(|s| s.version.clone()),
            uptime_s: seen.and_then(|s| s.uptime_s),
            manage: Some(NodeManageView {
                url: Some(redact_url(url)),
                has_token: token.is_some(),
            }),
            summary,
            live: NodeLive::Managed(ManagedLive {
                reachable: seen.map(|s| s.reachable),
                streams: seen.and_then(|s| s.streams_total),
                off_air: seen.and_then(off_air),
            }),
        }
    }

    fn overview(&self) -> NodesOverview {
        let legacy = NodesLegacy {
            peers: count(
                self.config
                    .link
                    .peers
                    .iter()
                    .filter(|e| !e.mark().is_made() && !e.cluster_node)
                    .count(),
            ),
            upstreams: count(
                self.config
                    .link
                    .upstreams
                    .iter()
                    .filter(|e| !e.mark().is_made())
                    .count(),
            ),
            mirrors: count(
                self.config
                    .link
                    .mirrors
                    .iter()
                    .filter(|e| !e.mark().is_made())
                    .count(),
            ),
            cluster_nodes: count(self.config.cluster.as_ref().map_or(0, |c| {
                c.nodes.iter().filter(|e| !e.mark().is_made()).count()
            })),
            servers: count(
                self.config
                    .ui
                    .servers
                    .iter()
                    .filter(|e| !e.mark().is_made())
                    .count(),
            ),
        };
        NodesOverview {
            this: NodesSelf {
                id: self.config.cluster.as_ref().map(|c| c.id.clone()),
                cluster: self.config.cluster.is_some(),
                link_id: self.link.id.clone(),
            },
            legacy,
            nodes: entries(&self.config)
                .iter()
                .map(|(spelling, entry)| self.row(spelling, entry))
                .collect(),
        }
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn capitalise(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

fn off_air(s: &ServerOverview) -> Option<u32> {
    Some(s.streams_total?.saturating_sub(s.streams_onair?))
}

fn role_name(role: gammity_config::model::ClusterRole) -> String {
    serde_json::to_value(role)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The dashboard access of an entry, without its token: `manage`, with the API address of a
/// neighbor as the default URL.
fn manage_view(
    manage: Option<&gammity_config::model::NodeManage>,
    api_url: Option<&str>,
) -> Option<NodeManageView> {
    let manage = manage?;
    Some(NodeManageView {
        url: manage.url.as_deref().or(api_url).map(redact_url),
        has_token: manage.token.is_some(),
    })
}

/// The answer of `GET /nodes`, or of the `nodes` topic when the servers are not fetched
/// (only what is cached is read).
pub(crate) fn live(api: &ApiState) -> NodesOverview {
    let config = api.config().config();
    if !config.ui.servers.is_empty() {
        servers::refresh_in_background(config.ui.servers.clone());
    }
    Sources::of(api, servers::cached_overviews()).overview()
}

/// `GET /nodes`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let config = api.config().config();
    let remote = servers::remote_overviews(&config.ui.servers).await;
    ok(&api, &Sources::of(&api, Some(remote)).overview())
}

/// What node `id` effectively takes of the shared config, per component, from the cluster
/// section and the shared documents this server holds (the second value: why there is no
/// answer). Empty without a cluster.
pub(crate) fn components_of(
    api: &ApiState,
    id: &str,
) -> (
    Vec<gammity_config::nodes::components::ComponentState>,
    Vec<String>,
) {
    let Some(cluster) = api.cluster() else {
        return (Vec::new(), Vec::new());
    };
    let state = cluster.shared().shown_state();
    match gammity_config::nodes::components::effective_sync(
        &cluster.current(),
        id,
        state.as_ref().map(|s| &s.docs),
    ) {
        Ok(components) => (components, Vec::new()),
        Err(problems) => (Vec::new(), problems),
    }
}

/// `GET /nodes/{id}`.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().config();
    let remote = servers::remote_overviews(&config.ui.servers).await;
    let sources = Sources::of(&api, Some(remote));
    let found: Vec<NodeEntryDetail> = entries(&config)
        .iter()
        .filter(|(_, e)| e.id() == id)
        .map(|(spelling, entry)| {
            let mut value = entry.json();
            redact::redact(&mut value);
            let row = sources.row(spelling, entry);
            let streams = match entry {
                Entry::Upstream(u) => sources
                    .link
                    .upstreams
                    .iter()
                    .find(|v| v.id == u.id)
                    .map(|v| v.streams.clone())
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let sessions = match entry {
                Entry::Downstream(p) => sources
                    .link
                    .sessions
                    .iter()
                    .filter(|s| s.peer == p.id)
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            let cluster: Option<ClusterNodeView> = match entry {
                Entry::Neighbor(n) => sources
                    .cluster
                    .as_ref()
                    .and_then(|c| c.nodes.iter().find(|v| v.id == n.id).cloned()),
                _ => None,
            };
            let (components, component_problems) = match entry {
                Entry::Neighbor(n) => components_of(&api, &n.id),
                _ => (Vec::new(), Vec::new()),
            };
            NodeEntryDetail {
                row,
                entry: value,
                streams,
                sessions,
                cluster,
                components,
                component_problems,
            }
        })
        .collect();
    if found.is_empty() {
        return fail(
            StatusCode::NOT_FOUND,
            "node_not_found",
            &format!("no node with id {id:?}"),
            &[],
        );
    }
    ok(&api, &NodeDetail { id, entries: found })
}

// ---- convert ----------------------------------------------------------------------------

/// Query of `POST /nodes/convert`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ConvertQuery {
    /// Only show what would change.
    #[serde(default)]
    preview: Option<String>,
}

impl ConvertQuery {
    fn preview(&self) -> bool {
        self.preview
            .as_deref()
            .is_some_and(|v| matches!(v, "" | "1" | "true" | "yes"))
    }
}

fn moved_dto(m: gammity_config::nodes::Moved) -> NodesMoved {
    NodesMoved {
        upstreams: count(m.upstreams),
        downstreams: count(m.downstreams),
        neighbors: count(m.neighbors),
        managed: count(m.managed),
        manage: count(m.manage),
        takes: count(m.takes),
    }
}

/// What converting `document` would do; `None` when it would not be lossless.
struct Converted {
    document: Value,
    moved: gammity_config::nodes::Moved,
    notes: Vec<NodesConvertNote>,
    lossless: bool,
}

fn convert(document: &Value) -> Converted {
    let (converted, notes, moved) = convert_counted(document);
    let lossless = match (load_value(document), load_value(&converted)) {
        (Ok(before), Ok(after)) => resolves_equal(&before.config, &after.config),
        _ => false,
    };
    Converted {
        document: converted,
        moved,
        notes: notes
            .into_iter()
            .map(|n| NodesConvertNote {
                path: n.path,
                message: n.message,
            })
            .collect(),
        lossless,
    }
}

/// `POST /nodes/convert[?preview=1]`: the older spelling of the other servers becomes
/// `nodes[]`. With `preview` nothing is written and the answer carries the change; without it
/// the change is one config version (it needs the revision like every mutation).
pub(crate) async fn convert_route(
    State(api): State<ApiState>,
    Query(query): Query<ConvertQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut body = match mutate::json_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let preview = query.preview();
    let mode = match Mode::of(preview, &headers, Some(&mut body)) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let snapshot = api.config().snapshot();
    let done = convert(&snapshot.document);
    let result = |preview: bool, changes: Vec<AuditChange>| NodesConvertResult {
        preview,
        moved: moved_dto(done.moved),
        notes: done.notes.clone(),
        changes,
        lossless: done.lossless,
    };
    match mode {
        Mode::Plan(tag) => {
            // A preview records nothing.
            if let Some(request) = crate::audit::context::current() {
                request.mark_handled();
            }
            if let Some(tag) = &tag
                && !snapshot.revision.matches(tag)
            {
                return mutate::error_response(&MutationError::Conflict {
                    current: snapshot.revision.clone(),
                });
            }
            let changes = crate::audit::diff::diff(&snapshot.document, &done.document).changes;
            ok(&api, &result(true, changes))
        }
        Mode::Write(revision) => {
            if done.moved.is_empty() {
                return fail(
                    StatusCode::CONFLICT,
                    "nothing_to_convert",
                    "every other server is written as a node already",
                    &[],
                );
            }
            let summary = result(false, Vec::new());
            mutate::execute(
                &api,
                Mode::Write(revision),
                |draft| {
                    mutate::edit_json(draft, |document, original| {
                        let done = convert(original);
                        if !done.lossless {
                            return Err(MutationError::rejected(
                                422,
                                "conversion_not_lossless",
                                "the converted config would not resolve to the same servers as \
                                 the current one; nothing was changed",
                            ));
                        }
                        *document = done.document;
                        Ok(())
                    })
                },
                |_| summary,
            )
            .await
        }
    }
}

// ---- test -------------------------------------------------------------------------------

/// A server to test as a managed one: only its address and token matter.
#[derive(Debug, Deserialize)]
struct ManagedCandidate {
    url: String,
    #[serde(default)]
    token: Option<Secret>,
}

/// `POST /nodes/test` `{ "relation", "id", "node": { ..the entry.. } }`: the test of the
/// relation. An upstream and a downstream run the tests of `POST /link/upstreams/test` and
/// `POST /link/peers/test`; a managed one asks `GET /api/v1/system` with its token. A secret
/// shown as `***` is taken from the stored entry with the same id.
pub(crate) async fn test(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match testing::begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let relation = value.get("relation").and_then(Value::as_str).unwrap_or("");
    if !matches!(relation, "upstream" | "downstream" | "managed") {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "`relation` is `upstream`, `downstream` or `managed` (a neighbor is checked by the \
             cluster: see GET /cluster/nodes)",
            &[],
        );
    }
    let entry = match testing::entry_of(&value, "node") {
        Ok(e) => e,
        Err(r) => return r,
    };
    let id = entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let config = api.config().config();
    // Where the stored entry lives decides which part of the config the placeholders of the
    // candidate are restored from.
    let stored = entries(&config)
        .iter()
        .find(|(_, e)| e.relation() == relation && e.id() == id)
        .map(|(spelling, _)| *spelling);
    let (wrap, pick): (Value, Vec<Pick>) = {
        let mut entry = entry;
        if let Value::Object(map) = &mut entry {
            map.remove("relation");
        }
        match (stored, relation) {
            (Some("link.upstreams"), _) => (
                json!({ "link": { "upstreams": [entry] } }),
                vec![Pick::Key("link"), Pick::Key("upstreams"), Pick::First],
            ),
            (Some("link.peers"), _) => (
                json!({ "link": { "peers": [entry] } }),
                vec![Pick::Key("link"), Pick::Key("peers"), Pick::First],
            ),
            (Some("ui.servers"), _) => {
                let mut entry = entry;
                if let Value::Object(map) = &mut entry {
                    map.insert("name".to_owned(), id.clone().into());
                    map.remove("id");
                }
                (
                    json!({ "ui": { "servers": [entry] } }),
                    vec![Pick::Key("ui"), Pick::Key("servers"), Pick::First],
                )
            }
            _ => {
                let mut entry = entry;
                if let Value::Object(map) = &mut entry {
                    map.insert("relation".to_owned(), relation.into());
                }
                (
                    json!({ "nodes": [entry] }),
                    vec![Pick::Key("nodes"), Pick::First],
                )
            }
        }
    };
    let mut candidate = match testing::restored(&api, wrap, &pick) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Value::Object(map) = &mut candidate {
        map.remove("relation");
    }
    match relation {
        "upstream" => {
            let upstream: LinkUpstream = match testing::typed(candidate, "upstream") {
                Ok(u) => u,
                Err(r) => return r,
            };
            testing::check_upstream(&api, &upstream).await
        }
        "downstream" => {
            let peer: LinkPeer = match testing::typed(candidate, "downstream") {
                Ok(p) => p,
                Err(r) => return r,
            };
            testing::check_peer(&api, &peer)
        }
        _ => {
            let managed: ManagedCandidate = match serde_json::from_value(candidate) {
                Ok(m) => m,
                Err(e) => {
                    return fail(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_entry",
                        &format!("the managed node is not valid: {e}"),
                        &[],
                    );
                }
            };
            check_managed(&api, &id, managed).await
        }
    }
}

/// The test of a managed server: `GET /api/v1/system` with its token.
async fn check_managed(api: &ApiState, id: &str, candidate: ManagedCandidate) -> Response {
    let started = Instant::now();
    if !(candidate.url.starts_with("http://") || candidate.url.starts_with("https://")) {
        let t = TestResponse::fail("the address must start with http:// or https://")
            .with("Address", redact_url(&candidate.url))
            .took(started);
        return ok(api, &t);
    }
    let server = UiServer {
        name: id.to_owned(),
        url: candidate.url.clone(),
        token: candidate.token,
        node: gammity_config::model::NodeMark::default(),
    };
    let seen = servers::fetch(&server).await;
    let t = if seen.reachable {
        TestResponse::pass(format!(
            "Connected to gammity {}",
            seen.version.as_deref().unwrap_or("(unknown version)")
        ))
        .with("Address", redact_url(&candidate.url))
        .with_opt("Version", seen.version.clone())
        .with_opt("Host", seen.hostname.clone())
        .with_opt("Streams", seen.streams_total.map(|n| n.to_string()))
        .with_opt("On air", seen.streams_onair.map(|n| n.to_string()))
    } else {
        TestResponse::fail(seen.error.unwrap_or_else(|| "no answer".to_owned()))
            .with("Address", redact_url(&candidate.url))
    };
    ok(api, &t.took(started))
}

// ---- rotate -----------------------------------------------------------------------------

/// Query of `POST /nodes/{id}/rotate`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct RotateQuery {
    /// `upstream` or `downstream`; may be left out when the id has one link entry only.
    #[serde(default)]
    relation: Option<String>,
}

/// `POST /nodes/{id}/rotate?relation=`: the key rotation of the peer or upstream (the same
/// as `POST /link/peers/{id}/rotate` and `POST /link/upstreams/{id}/rotate`).
pub(crate) async fn rotate(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<RotateQuery>,
) -> Response {
    let config = api.config().config();
    let have: Vec<&'static str> = entries(&config)
        .iter()
        .filter(|(_, e)| e.id() == id)
        .map(|(_, e)| e.relation())
        .collect();
    if have.is_empty() {
        return fail(
            StatusCode::NOT_FOUND,
            "node_not_found",
            &format!("no node with id {id:?}"),
            &[],
        );
    }
    let linked: Vec<&str> = have
        .iter()
        .copied()
        .filter(|r| matches!(*r, "upstream" | "downstream"))
        .collect();
    let relation = match query.relation.as_deref() {
        Some(r @ ("upstream" | "downstream")) if linked.contains(&r) => r,
        Some(other) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("node {id:?} has no {other:?} entry with a link key to rotate"),
                &[],
            );
        }
        None => match linked.as_slice() {
            [one] => one,
            [] => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "only an upstream or a downstream has a link key to rotate (a neighbor uses \
                     the cluster secret: POST /cluster/secret/rotate)",
                    &[],
                );
            }
            _ => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "this id is both an upstream and a downstream: say which key with \
                     ?relation=upstream or ?relation=downstream",
                    &[],
                );
            }
        },
    };
    if relation == "downstream" {
        match crate::link::rotation::rotate_peer(&api, &id).await {
            Ok(()) => ok(
                &api,
                &json!({ "id": id, "relation": relation, "rotating": true }),
            ),
            Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
        }
    } else {
        match crate::link::rotation::rotate_upstream(&api, &id).await {
            Ok(()) => {
                let rotating = api
                    .config()
                    .config()
                    .link
                    .upstream(&id)
                    .is_some_and(|u| u.previous_key.is_some());
                ok(
                    &api,
                    &json!({ "id": id, "relation": relation, "rotating": rotating }),
                )
            }
            Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
        }
    }
}

// ---- pairing: codes, join, start a cluster ----------------------------------------------
//
// Thin wrappers over the pairing of `crate::pairing`: the same code creation, redemption,
// lockout, pinning, `allow_insecure` rules and audit records as `POST /link/join-codes`,
// `/link/join`, `/cluster/join-codes` and `/cluster/join`. What differs is where a new entry
// is written: these routes write it in `nodes[]` (on both sides, and on every cluster member
// that is told about a new neighbor); the older routes keep writing the older spelling.

/// The grant of a downstream code: what it may see and read (as `link.peers[]`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CodeGrant {
    #[serde(default)]
    streams: Option<Value>,
    #[serde(default)]
    share: Option<Value>,
}

/// `POST /nodes/codes`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CodesBody {
    /// `downstream` (a link code) or `neighbor` (a cluster code).
    relation: String,
    /// The id the new node gets (default: generated).
    #[serde(default)]
    id: Option<String>,
    /// This server's address as the other server reaches it (the link listener for a
    /// downstream, the cluster listener for a neighbor).
    #[serde(default)]
    url: Option<String>,
    /// Lifetime of the code in seconds (60 to 86400, default 900).
    #[serde(default)]
    expires_in_s: Option<u64>,
    /// Allow pairing over a plain HTTP listener (the other side must allow it too).
    #[serde(default)]
    allow_insecure: bool,
    /// Downstream only: its grant.
    #[serde(default)]
    grant: Option<CodeGrant>,
    /// Neighbor only: its `roles`, `zone`, `sync` (and the further policy of a node entry).
    #[serde(default)]
    policy: Option<serde_json::Map<String, Value>>,
}

/// `POST /nodes/codes`: a join code for a new downstream or neighbor, with its grant or policy
/// bound to the code. The answer is the one of the older join-code routes.
pub(crate) async fn codes(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: CodesBody = match crate::pairing::cluster::parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match body.relation.as_str() {
        "downstream" => {
            if body.policy.is_some() {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "a downstream gets a grant (streams, share), not a policy",
                    &[],
                );
            }
            let grant = body.grant.unwrap_or_default();
            crate::pairing::link::make_link_code(
                &api,
                crate::pairing::link::LinkCodeRequest {
                    url: body.url,
                    peer_id: body.id,
                    streams: grant.streams,
                    share: grant.share,
                    expires_in_s: body.expires_in_s,
                    allow_insecure: body.allow_insecure,
                    spelling: gammity_config::nodes::Spelling::Nodes,
                },
            )
            .await
        }
        "neighbor" => {
            if body.grant.is_some() {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "a neighbor gets a policy (roles, zone, sync), not a grant",
                    &[],
                );
            }
            let mut policy = body.policy.unwrap_or_default();
            let roles = match policy.remove("roles").filter(|v| !v.is_null()) {
                None => None,
                Some(v) => match serde_json::from_value(v) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        return fail(
                            StatusCode::BAD_REQUEST,
                            "bad_policy",
                            &format!("policy.roles: {e}"),
                            &[],
                        );
                    }
                },
            };
            let zone = match policy.remove("zone") {
                None | Some(Value::Null) => None,
                Some(Value::String(z)) => Some(z),
                Some(_) => {
                    return fail(
                        StatusCode::BAD_REQUEST,
                        "bad_policy",
                        "policy.zone is a text",
                        &[],
                    );
                }
            };
            crate::pairing::cluster::make_cluster_code(
                &api,
                crate::pairing::cluster::ClusterCodeRequest {
                    node_id: body.id,
                    roles,
                    zone,
                    policy,
                    expires_in_s: body.expires_in_s,
                    allow_insecure: body.allow_insecure,
                    url: body.url,
                    rejoin: false,
                    spelling: gammity_config::nodes::Spelling::Nodes,
                },
            )
            .await
        }
        other => fail(
            StatusCode::BAD_REQUEST,
            "bad_relation",
            &format!(
                "a join code is made for a downstream or a neighbor, not {other:?} (an upstream is added with the code of the other server, a managed server with its address and token)"
            ),
            &[],
        ),
    }
}

/// `POST /nodes/join`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinBody {
    /// The join code of the other server.
    code: String,
    /// Link code: the id of the new upstream (default: the other server's link id). Cluster
    /// code: the node id of the code (it is not chosen here).
    #[serde(default)]
    id: Option<String>,
    /// Cluster code: this server's cluster address as the other nodes reach it.
    #[serde(default)]
    url: Option<String>,
    /// Cluster code: base URL viewers use to reach this server.
    #[serde(default)]
    play_url: Option<String>,
    /// Cluster code: base URL of this server's dashboard and API.
    #[serde(default)]
    api_url: Option<String>,
    /// Link code: channels taken from the upstream by themselves.
    #[serde(default)]
    take: Option<gammity_config::model::NodeTake>,
    /// Link code: the most the channels take over from the upstream.
    #[serde(default)]
    mirror: Option<gammity_config::model::MirrorCeiling>,
    /// Allow pairing over plain HTTP (the other side must allow it too).
    #[serde(default)]
    allow_insecure: bool,
}

impl std::fmt::Debug for JoinBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinBody")
            .field("code", &"***")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The answer of `POST /nodes/join` and `POST /nodes/cluster`: the answer of the older route
/// with `kind`, `relation` and `id` in front.
fn joined_answer(api: &ApiState, kind: &str, relation: &str, id: &str, joined: Value) -> Response {
    let mut answer = json!({ "kind": kind, "relation": relation, "id": id });
    if let (Some(a), Value::Object(j)) = (answer.as_object_mut(), joined) {
        a.extend(j);
    }
    ok(api, &answer)
}

/// `POST /nodes/join`: uses a join code of another server. A link code adds that server as an
/// `upstream` node, a cluster code joins its cluster (every member a `neighbor` node; restart
/// required, as with `POST /cluster/join`).
pub(crate) async fn join(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: JoinBody = match crate::pairing::cluster::parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let kind = match crate::pairing::code::JoinCode::decode(&body.code) {
        Ok(c) => c.kind,
        Err(e) => return fail(StatusCode::BAD_REQUEST, "bad_code", &e.to_string(), &[]),
    };
    let only = |what: &str, which: &str| {
        fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            &format!("{what} is only for {which}"),
            &[],
        )
    };
    match kind {
        crate::pairing::code::CodeKind::Link => {
            if body.url.is_some() || body.play_url.is_some() || body.api_url.is_some() {
                return only("url, play_url and api_url are", "a cluster code");
            }
            let code = match crate::pairing::read_code(
                &body.code,
                crate::pairing::code::CodeKind::Link,
                body.allow_insecure,
            ) {
                Ok(c) => c,
                Err(r) => return r,
            };
            let joined = crate::pairing::link::join_link(
                &api,
                &code,
                crate::pairing::link::LinkJoin {
                    upstream_id: body.id,
                    take: body.take,
                    mirror: body.mirror,
                    spelling: gammity_config::nodes::Spelling::Nodes,
                },
            )
            .await;
            match joined {
                Ok(j) => {
                    let id = j.upstream_id.clone();
                    joined_answer(
                        &api,
                        "link",
                        "upstream",
                        &id,
                        serde_json::to_value(&j).unwrap_or_default(),
                    )
                }
                Err(r) => r,
            }
        }
        crate::pairing::code::CodeKind::Cluster => {
            if body.take.is_some() || body.mirror.is_some() {
                return only("take and mirror are", "a link code");
            }
            let Some(url) = body.url else {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "url_required",
                    "give url: the base address of this server's cluster listener as the other nodes reach it",
                    &[],
                );
            };
            if let Some(id) = body.id.as_deref().filter(|s| !s.is_empty())
                && crate::pairing::code::JoinCode::decode(&body.code).is_ok_and(|c| c.target != id)
            {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_id",
                    "the node id of a cluster code is chosen where the code was made",
                    &[],
                );
            }
            // A member joins again with a re-join code for its own id.
            let rejoin = api.config().config().cluster.is_some();
            let joined = crate::pairing::cluster::join_cluster(
                &api,
                crate::pairing::cluster::ClusterJoin {
                    code: body.code,
                    url,
                    play_url: body.play_url,
                    api_url: body.api_url,
                    allow_insecure: body.allow_insecure,
                    rejoin,
                    spelling: gammity_config::nodes::Spelling::Nodes,
                },
            )
            .await;
            match joined {
                Ok(j) => {
                    let id = j.node_id.clone();
                    joined_answer(
                        &api,
                        "cluster",
                        "neighbor",
                        &id,
                        serde_json::to_value(&j).unwrap_or_default(),
                    )
                }
                Err(r) => r,
            }
        }
    }
}

/// `POST /nodes/cluster`: "Start a cluster here". A `cluster` section with a generated secret
/// that shares guide sources and transcoding profiles (unless `share` says otherwise), and this
/// server as its first `neighbor` node. The cluster starts after a restart.
pub(crate) async fn start_cluster(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: crate::pairing::cluster::StartBody = match crate::pairing::cluster::parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match crate::pairing::cluster::start(&api, body).await {
        Ok(j) => {
            let id = j.node_id.clone();
            crate::pairing::cluster::no_store(joined_answer(
                &api,
                "cluster",
                "neighbor",
                &id,
                serde_json::to_value(&j).unwrap_or_default(),
            ))
        }
        Err(r) => r,
    }
}
