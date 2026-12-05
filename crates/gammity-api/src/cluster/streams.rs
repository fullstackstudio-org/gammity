//! The cluster-wide stream list: every stream of the cluster with its state, bitrate,
//! viewers and stage on every node (`GET /api/v1/cluster/streams`), and stream actions
//! (start, stop, restart) on any node from one list
//! (`POST /api/v1/cluster/nodes/{id}/streams/{stream}/{action}`).
//!
//! The browser never talks to another node. This node asks the other nodes for their stream
//! lists over the signed cluster link (`GET /cluster/v1/stream-list`), at most once per
//! [`LIVE_TTL`] whatever the number of dashboards, and falls back to the last catalogue of a
//! node that does not have the route (an older node). An action on another node goes over
//! the same link (`POST /cluster/v1/stream-action`): that node runs its own stream route,
//! records it in its own audit log (actor `cluster:<forwarding node>`, the user in `detail`)
//! and hands back the status and body of that route. The dashboard route itself needs the
//! operator role and is recorded on this node like every stream action.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::future::join_all;

use super::catalogue::{LOCAL_STAGE, state_name};
use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::dto::{
    CatalogueEntry, ClusterStreamCell, ClusterStreamView, ClusterStreams, ClusterStreamsNode,
    NodeState, PeerStreamAction, PeerStreamActionAnswer, PeerStreamRow, PeerStreams, StreamRow,
    StreamState,
};
use crate::peer::client::FetchError;
use crate::peer::{PeerSender, refuse};

/// How long the stream list of another node is reused before it is asked again.
pub const LIVE_TTL: Duration = Duration::from_secs(2);
/// Longest the stream list of another node may take.
const LIVE_TIMEOUT: Duration = Duration::from_secs(2);
/// Largest stream list accepted.
const LIVE_LIMIT: usize = 8 * 1024 * 1024;
/// Longest a stream action on another node may take (a restart waits up to 15 s for the
/// engine).
const ACTION_TIMEOUT: Duration = Duration::from_secs(20);
/// Largest answer of a stream action accepted.
const ACTION_LIMIT: usize = 256 * 1024;

/// A stream action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Enable the stream (`enabled: true` in the node's config).
    Start,
    /// Disable the stream (`enabled: false`).
    Stop,
    /// Restart the stream task and its inputs.
    Restart,
}

impl Action {
    /// The action of a path segment or body field.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "start" => Some(Self::Start),
            "stop" => Some(Self::Stop),
            "restart" => Some(Self::Restart),
            _ => None,
        }
    }

    /// The name in paths and bodies.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }

    /// The last segment of the node's own stream route (`/streams/{id}/<this>`).
    fn route(self) -> &'static str {
        match self {
            Self::Start => "enable",
            Self::Stop => "disable",
            Self::Restart => "restart",
        }
    }

    /// The audit action, the same as that of the node's own stream route.
    #[must_use]
    pub fn audit_action(self) -> &'static str {
        match self {
            Self::Start => "stream.enable",
            Self::Stop => "stream.disable",
            Self::Restart => "stream.restart",
        }
    }
}

/// The stream list a node offers the other nodes: every row the operator sees (also the
/// disabled streams, as `off`), with the stage of a placed stream.
#[must_use]
pub fn peer_rows(rows: &[StreamRow], stage: impl Fn(&str) -> Option<String>) -> Vec<PeerStreamRow> {
    rows.iter()
        .map(|r| PeerStreamRow {
            id: r.id.clone(),
            name: r.name.clone(),
            category: r.category.clone(),
            enabled: r.enabled,
            state: state_name(if r.enabled {
                r.status
            } else {
                StreamState::Off
            })
            .to_owned(),
            bitrate_bps: r.bitrate_bps,
            viewers: r.sessions,
            stage: stage(&r.id).unwrap_or_else(|| LOCAL_STAGE.to_owned()),
        })
        .collect()
}

/// What is known of the streams of one node.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    /// Its stream list, asked just now (or this node's own).
    Live(&'a [PeerStreamRow]),
    /// Its last catalogue: enabled streams only, no viewers.
    Catalogue(&'a [CatalogueEntry]),
    /// Nothing.
    None,
}

impl Source<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::Live(_) => "live",
            Self::Catalogue(_) => "catalogue",
            Self::None => "none",
        }
    }
}

/// One node as [`aggregate`] takes it.
#[derive(Debug, Clone)]
pub struct NodeInput<'a> {
    /// Node id.
    pub id: &'a str,
    /// Whether it is this node.
    pub is_self: bool,
    /// Its state as this node sees it.
    pub state: NodeState,
    /// The address of its dashboard.
    pub dashboard_url: Option<&'a str>,
    /// Why its streams are not (fully) known.
    pub error: Option<String>,
    /// Its streams.
    pub source: Source<'a>,
}

/// One stream of one node: id, name, category and the cell.
struct Reported<'a> {
    id: &'a str,
    name: &'a str,
    category: Option<&'a String>,
    cell: ClusterStreamCell,
}

fn reported<'a>(node: &NodeInput<'a>) -> Vec<Reported<'a>> {
    match node.source {
        Source::Live(rows) => rows
            .iter()
            .map(|r| Reported {
                id: &r.id,
                name: &r.name,
                category: r.category.as_ref(),
                cell: ClusterStreamCell {
                    node: node.id.to_owned(),
                    state: r.state.clone(),
                    enabled: r.enabled,
                    bitrate_bps: r.bitrate_bps,
                    viewers: Some(r.viewers),
                    stage: r.stage.clone(),
                },
            })
            .collect(),
        Source::Catalogue(entries) => entries
            .iter()
            .map(|e| Reported {
                id: &e.id,
                name: &e.name,
                category: e.category.as_ref(),
                cell: ClusterStreamCell {
                    node: node.id.to_owned(),
                    state: e.state.clone(),
                    enabled: true,
                    bitrate_bps: e.bitrate_bps,
                    viewers: None,
                    stage: e.stage.clone(),
                },
            })
            .collect(),
        Source::None => Vec::new(),
    }
}

/// The cluster-wide stream list from what is known of every node: one entry per stream id
/// that any node reports, with a cell for every node that reports it (in the order of
/// `nodes`). The name and category are this node's, else those of the first node that
/// reports the stream. Sorted by name, then id.
#[must_use]
pub fn aggregate(own: &str, nodes: &[NodeInput<'_>]) -> ClusterStreams {
    let mut streams: HashMap<String, ClusterStreamView> = HashMap::new();
    let mut out_nodes = Vec::with_capacity(nodes.len());
    // This node first: its names win.
    let order = nodes
        .iter()
        .filter(|n| n.is_self)
        .chain(nodes.iter().filter(|n| !n.is_self));
    for node in order {
        let list = reported(node);
        let on_air = list.iter().filter(|r| r.cell.state == "onair").count();
        out_nodes.push(ClusterStreamsNode {
            id: node.id.to_owned(),
            is_self: node.is_self,
            state: node.state,
            source: node.source.name().to_owned(),
            dashboard_url: node.dashboard_url.map(str::to_owned),
            error: node.error.clone(),
            streams: u32::try_from(list.len()).unwrap_or(u32::MAX),
            on_air: u32::try_from(on_air).unwrap_or(u32::MAX),
        });
        for r in list {
            let entry = streams
                .entry(r.id.to_owned())
                .or_insert_with(|| ClusterStreamView {
                    id: r.id.to_owned(),
                    name: r.name.to_owned(),
                    category: r.category.cloned(),
                    local: false,
                    nodes: Vec::new(),
                });
            entry.local |= node.is_self;
            // A node lists a stream once; a second row of the same id keeps the first.
            if !entry.nodes.iter().any(|c| c.node == r.cell.node) {
                entry.nodes.push(r.cell);
            }
        }
    }
    let mut streams: Vec<ClusterStreamView> = streams.into_values().collect();
    streams.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    ClusterStreams {
        enabled: true,
        node: Some(own.to_owned()),
        nodes: out_nodes,
        streams,
    }
}

/// What a node answered when its stream list was last asked for, and when.
type Entry = (Instant, Result<Arc<PeerStreams>, FetchError>);

/// The stream lists of the other nodes, as last asked.
#[derive(Debug, Default)]
pub struct Cache {
    /// Per node: when it was asked and what it answered. Held while the stale ones are
    /// asked again, so dashboards that ask at once share one round.
    entries: tokio::sync::Mutex<HashMap<String, Entry>>,
}

/// Whether the stream list of a node in `state` is worth asking for.
fn reachable(state: NodeState) -> bool {
    matches!(
        state,
        NodeState::Up | NodeState::Draining | NodeState::Suspect
    )
}

/// The words for a failed fetch of a node's stream list.
fn fetch_error(e: &FetchError) -> String {
    match e {
        FetchError::Refused(code) => format!("the node refused the request ({code})"),
        FetchError::BadSignature => "the answer is not signed by the node".to_owned(),
        FetchError::Busy => "the node is busy".to_owned(),
        FetchError::Unreachable(_) if e.signed_status() == Some(404) => {
            "the node is older and gives only its catalogue (no disabled streams, no viewers)"
                .to_owned()
        }
        FetchError::Unreachable(text) => text.clone(),
    }
}

impl ClusterService {
    /// The stream lists of the nodes in `ids` (the other nodes that answer), each at most
    /// [`LIVE_TTL`] old.
    async fn peer_streams(
        &self,
        ids: &[String],
    ) -> HashMap<String, Result<Arc<PeerStreams>, FetchError>> {
        let cluster = self.current();
        let mut cache = self.inner.streams.entries.lock().await;
        let now = Instant::now();
        let stale: Vec<(String, String)> = ids
            .iter()
            .filter(|id| {
                cache
                    .get(*id)
                    .is_none_or(|(at, _)| now.saturating_duration_since(*at) >= LIVE_TTL)
            })
            .filter_map(|id| Some((id.clone(), cluster.node(id)?.url.clone())))
            .collect();
        let path = format!("{PREFIX}/stream-list");
        let asked = join_all(stale.iter().map(|(id, base)| {
            let path = path.as_str();
            async move {
                let r = self
                    .inner
                    .client
                    .get_json::<PeerStreams>(&self.call(id, base, path, LIVE_LIMIT, LIVE_TIMEOUT))
                    .await
                    .map(|(s, _)| Arc::new(s));
                (id.clone(), r)
            }
        }))
        .await;
        let at = Instant::now();
        for (id, r) in asked {
            if let Err(e) = &r {
                tracing::debug!(node = %id, "stream list fetch failed: {e:?}");
            }
            cache.insert(id, (at, r));
        }
        // Nodes that left the cluster are forgotten.
        cache.retain(|id, _| cluster.node(id).is_some());
        ids.iter()
            .filter_map(|id| Some((id.clone(), cache.get(id)?.1.clone())))
            .collect()
    }

    /// `GET /api/v1/cluster/streams`: every stream of the cluster on every node.
    pub async fn streams_view(&self, api: &ApiState) -> ClusterStreams {
        let cluster = self.current();
        let stages = self.inner.placement.stages();
        let own_rows = peer_rows(&api.hub().rows(), |id| stages.get(id).cloned());
        let view = self.view();
        let others: Vec<String> = cluster
            .nodes
            .iter()
            .filter(|n| n.id != cluster.id)
            .filter(|n| view.peer(&n.id).is_some_and(|p| reachable(p.state)))
            .map(|n| n.id.clone())
            .collect();
        let fetched = self.peer_streams(&others).await;
        let mut inputs = Vec::with_capacity(cluster.nodes.len());
        for node in &cluster.nodes {
            let dashboard_url = node.api_url.as_deref();
            if node.id == cluster.id {
                inputs.push(NodeInput {
                    id: &node.id,
                    is_self: true,
                    state: NodeState::Up,
                    dashboard_url,
                    error: None,
                    source: Source::Live(&own_rows),
                });
                continue;
            }
            let peer = view.peer(&node.id);
            let state = peer.map_or(NodeState::Down, |p| p.state);
            let catalogue = peer
                .and_then(|p| p.catalogue.as_deref())
                .map(|c| c.streams.as_slice());
            let (source, error) = match fetched.get(&node.id) {
                Some(Ok(list)) => (Source::Live(list.streams.as_slice()), None),
                Some(Err(e)) => (
                    catalogue.map_or(Source::None, Source::Catalogue),
                    Some(fetch_error(e)),
                ),
                None => (
                    Source::None,
                    Some(
                        peer.and_then(|p| p.error.clone())
                            .unwrap_or_else(|| format!("the node is {}", state.as_str())),
                    ),
                ),
            };
            inputs.push(NodeInput {
                id: &node.id,
                is_self: false,
                state,
                dashboard_url,
                error,
                source,
            });
        }
        aggregate(&cluster.id, &inputs)
    }

    /// Runs `action` on stream `stream` of node `node`: here through the stream route of this
    /// node (in the audit context of the caller's request), elsewhere over the cluster link.
    /// The answer is that of the stream route of the node that ran it.
    pub async fn stream_action(
        &self,
        api: &ApiState,
        node: &str,
        stream: &str,
        action: Action,
    ) -> Response {
        if node == self.inner.own_id {
            return run_local(api, stream, action).await;
        }
        let cluster = self.current();
        let Some(target) = cluster.node(node) else {
            return crate::router::fail(
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("no cluster node {node:?}"),
                &[],
            );
        };
        let body = PeerStreamAction {
            stream: stream.to_owned(),
            action: action.as_str().to_owned(),
            actor: crate::routes::mutate::actor_label(),
        };
        let path = format!("{PREFIX}/stream-action");
        let call = self.call(node, &target.url, &path, ACTION_LIMIT, ACTION_TIMEOUT);
        match self
            .inner
            .client
            .post_json::<_, PeerStreamActionAnswer>(&call, &body)
            .await
        {
            Ok((answer, _)) => {
                // The next list asks that node again, so the change shows at once.
                self.inner.streams.entries.lock().await.remove(node);
                let status = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY);
                (status, axum::Json(answer.body)).into_response()
            }
            Err(e) if e.signed_status() == Some(404) => crate::router::fail(
                StatusCode::BAD_GATEWAY,
                "not_supported",
                &format!(
                    "node {node} does not take stream actions from other nodes yet: update it, or use its own dashboard"
                ),
                &[],
            ),
            Err(e) => crate::router::fail(
                StatusCode::BAD_GATEWAY,
                "unreachable",
                &format!("node {node} did not take it: {}", fetch_error(&e)),
                &[],
            ),
        }
    }
}

/// Runs `action` through this node's own stream route. A start or stop is based on the
/// running config (it changes one flag, so there is nothing to merge).
async fn run_local(api: &ApiState, stream: &str, action: Action) -> Response {
    let id = Path(stream.to_owned());
    match action {
        Action::Start | Action::Stop => {
            let mut headers = HeaderMap::new();
            if let Ok(v) = HeaderValue::from_str(api.config().revision().short()) {
                headers.insert(header::IF_MATCH, v);
            }
            if action == Action::Start {
                crate::routes::streams::enable(State(api.clone()), id, headers, Bytes::new()).await
            } else {
                crate::routes::streams::disable(State(api.clone()), id, headers, Bytes::new()).await
            }
        }
        Action::Restart => crate::router::restart_stream(State(api.clone()), id).await,
    }
}

/// `GET /cluster/v1/stream-list`: this node's stream list for the other nodes.
pub(super) async fn peer_streams(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster() else {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    };
    let stages = c.inner.placement.stages();
    let list = PeerStreams {
        streams: peer_rows(&api.hub().rows(), |id| stages.get(id).cloned()),
    };
    axum::Json(list).into_response()
}

/// `POST /cluster/v1/stream-action`: a stream action another node forwards for its user.
/// Runs this node's own stream route in an audit context of its own (actor
/// `cluster:<sender>`, the user of the other node in `detail`) and answers its status and
/// body.
pub(super) async fn peer_stream_action(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    if api.cluster().is_none() {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    }
    let Ok(request) = serde_json::from_slice::<PeerStreamAction>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid stream action");
    };
    let Some(action) = Action::parse(&request.action) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "unknown stream action");
    };
    if request.stream.is_empty() || request.stream.contains('/') {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid stream id");
    }
    let who = crate::audit::Who {
        actor: crate::audit::AuditActor::Cluster,
        name: Some(format!("cluster:{sender}")),
        role: None,
        ip: None,
    };
    let template = format!("/streams/{{id}}/{}", action.route());
    let path = format!("/streams/{}/{}", request.stream, action.route());
    let audited = Arc::new(crate::audit::RequestAudit::new(
        who,
        Method::POST,
        &template,
        &path,
    ));
    audited.set_hint(crate::audit::context::Hint {
        action: Some(action.audit_action().to_owned()),
        target: Some(request.stream.clone()),
        detail: Some(serde_json::json!({
            "via": sender,
            "original_actor": request.actor,
        })),
    });
    let response = crate::audit::context::scope(
        Arc::clone(&audited),
        run_local(&api, &request.stream, action),
    )
    .await;
    if response.status().is_success() && !audited.handled() {
        api.audit().action(&audited, None);
    }
    let status = response.status().as_u16();
    let body = match axum::body::to_bytes(response.into_body(), ACTION_LIMIT).await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        Err(_) => serde_json::Value::Null,
    };
    axum::Json(PeerStreamActionAnswer { status, body }).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, name: &str, state: &str, enabled: bool, viewers: u32) -> PeerStreamRow {
        PeerStreamRow {
            id: id.into(),
            name: name.into(),
            category: None,
            enabled,
            state: state.into(),
            bitrate_bps: if state == "onair" { 4_000_000 } else { 0 },
            viewers,
            stage: LOCAL_STAGE.into(),
        }
    }

    fn entry(id: &str, name: &str, state: &str, stage: &str) -> CatalogueEntry {
        CatalogueEntry {
            id: id.into(),
            stage: stage.into(),
            name: name.into(),
            state: state.into(),
            on_air: state == "onair",
            bitrate_bps: 1_000_000,
            ..CatalogueEntry::default()
        }
    }

    fn input<'a>(
        id: &'a str,
        is_self: bool,
        state: NodeState,
        source: Source<'a>,
    ) -> NodeInput<'a> {
        NodeInput {
            id,
            is_self,
            state,
            dashboard_url: None,
            error: None,
            source,
        }
    }

    #[test]
    fn every_stream_of_every_node_is_listed_once_with_a_cell_per_node() {
        let a = [
            row("news", "News", "onair", true, 3),
            row("film", "Film", "off", false, 0),
        ];
        let b = [
            row("news", "News on b", "error", true, 0),
            row("sport", "Sport", "onair", true, 7),
        ];
        let out = aggregate(
            "a",
            &[
                input("b", false, NodeState::Up, Source::Live(&b)),
                input("a", true, NodeState::Up, Source::Live(&a)),
            ],
        );
        assert!(out.enabled);
        assert_eq!(out.node.as_deref(), Some("a"));
        // This node first, then the others.
        let ids: Vec<&str> = out.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!((out.nodes[0].streams, out.nodes[0].on_air), (2, 1));
        assert_eq!((out.nodes[1].streams, out.nodes[1].on_air), (2, 1));
        // By name; this node's name wins.
        let names: Vec<&str> = out.streams.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Film", "News", "Sport"]);
        let news = &out.streams[1];
        assert!(news.local);
        let cells: Vec<(&str, &str, Option<u32>)> = news
            .nodes
            .iter()
            .map(|c| (c.node.as_str(), c.state.as_str(), c.viewers))
            .collect();
        assert_eq!(cells, [("a", "onair", Some(3)), ("b", "error", Some(0))]);
        let film = &out.streams[0];
        assert_eq!(film.nodes.len(), 1);
        assert!(!film.nodes[0].enabled);
        assert_eq!(film.nodes[0].state, "off");
        let sport = &out.streams[2];
        assert!(!sport.local, "only on b");
        assert_eq!(sport.nodes[0].node, "b");
    }

    #[test]
    fn a_node_known_only_by_its_catalogue_has_no_viewers_and_a_down_node_no_cells() {
        let a = [row("news", "News", "onair", true, 1)];
        let c = [entry("news", "News", "onair", "deliver")];
        let mut down = input("d", false, NodeState::Down, Source::None);
        down.error = Some("the node is down".into());
        let out = aggregate(
            "a",
            &[
                input("a", true, NodeState::Up, Source::Live(&a)),
                input("c", false, NodeState::Up, Source::Catalogue(&c)),
                down,
            ],
        );
        let sources: Vec<&str> = out.nodes.iter().map(|n| n.source.as_str()).collect();
        assert_eq!(sources, ["live", "catalogue", "none"]);
        assert_eq!(out.nodes[2].error.as_deref(), Some("the node is down"));
        assert_eq!(out.nodes[2].streams, 0);
        assert_eq!(out.streams.len(), 1);
        let cells = &out.streams[0].nodes;
        assert_eq!(cells.len(), 2, "nothing for the node that is down");
        assert_eq!(cells[1].node, "c");
        assert_eq!(cells[1].viewers, None);
        assert_eq!(cells[1].stage, "deliver");
        assert!(cells[1].enabled);
    }

    #[test]
    fn names_come_from_the_first_node_when_this_node_lacks_the_stream() {
        let b = [row("x", "From b", "idle", true, 0)];
        let c = [row("x", "From c", "onair", true, 0)];
        let out = aggregate(
            "a",
            &[
                input("a", true, NodeState::Up, Source::Live(&[])),
                input("b", false, NodeState::Up, Source::Live(&b)),
                input("c", false, NodeState::Up, Source::Live(&c)),
            ],
        );
        assert_eq!(out.streams[0].name, "From b");
        assert!(!out.streams[0].local);
        assert_eq!(out.streams[0].nodes.len(), 2);
    }

    #[test]
    fn rows_become_peer_rows_with_stage_and_viewers() {
        let stream_row = |id: &str, enabled: bool, status: StreamState, sessions: u32| {
            serde_json::from_value::<StreamRow>(serde_json::json!({
                "id": id, "name": id, "tags": [], "enabled": enabled, "status": status,
                "inputs_total": 1, "inputs_up": 1, "outputs_total": 0, "outputs_running": 0,
                "bitrate_bps": 5, "input_bitrate_bps": 5, "cc_errors": 0,
                "cc_errors_1m": 0, "scrambled": false, "subtitles": false,
                "sessions": sessions, "restarts": 0
            }))
            .unwrap()
        };
        let rows = vec![
            stream_row("on", true, StreamState::Onair, 2),
            stream_row("off", false, StreamState::Idle, 0),
        ];
        let out = peer_rows(&rows, |id| (id == "on").then(|| "ingest".to_owned()));
        assert_eq!(out[0].state, "onair");
        assert_eq!(out[0].viewers, 2);
        assert_eq!(out[0].stage, "ingest");
        assert_eq!(out[1].state, "off", "a disabled stream is off");
        assert_eq!(out[1].stage, LOCAL_STAGE);
    }

    #[test]
    fn actions_parse_and_map_to_the_stream_routes() {
        for (text, route, audit) in [
            ("start", "enable", "stream.enable"),
            ("stop", "disable", "stream.disable"),
            ("restart", "restart", "stream.restart"),
        ] {
            let a = Action::parse(text).unwrap();
            assert_eq!(a.as_str(), text);
            assert_eq!(a.route(), route);
            assert_eq!(a.audit_action(), audit);
        }
        assert_eq!(Action::parse("delete"), None);
    }

    #[test]
    fn only_nodes_that_answer_are_asked() {
        assert!(reachable(NodeState::Up));
        assert!(reachable(NodeState::Draining));
        assert!(reachable(NodeState::Suspect));
        assert!(!reachable(NodeState::Down));
        assert!(!reachable(NodeState::Unauthorized));
        assert!(!reachable(NodeState::Incompatible));
    }
}
