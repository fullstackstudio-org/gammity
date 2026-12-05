//! `GET /cluster`, `GET /cluster/controller`, `GET /cluster/nodes` and `GET /cluster/nodes/{id}`
//! (AD-58, tasks 15.1 and 15.2): the
//! cluster as this node sees it, aggregated on the server from its `ClusterView` (no
//! browser-to-peer calls). Without a `cluster` section `GET /cluster` says `enabled: false`
//! and the node list is empty. No secret or key appears in any answer.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;

use crate::ApiState;
use crate::cluster::assignments::{self, StepError};
use crate::cluster::scheduler::{MoveRequest, Requests};
use crate::cluster::view::PROTOCOL;
use crate::dto::{ClusterAlign, ClusterDvr, ClusterJobs, ClusterNodeView, ClusterOverview};
use crate::router::{fail, ok};

/// `GET /cluster`.
pub(crate) async fn overview(State(api): State<ApiState>) -> Response {
    let overview = match api.cluster() {
        Some(c) => c.overview(),
        None => ClusterOverview {
            enabled: false,
            node: None,
            protocol: PROTOCOL.to_owned(),
            states: Vec::new(),
            groups: Vec::new(),
            nodes: Vec::new(),
            controller: None,
            standby: None,
        },
    };
    ok(&api, &overview)
}

/// What the `cluster` topic carries on a node without a `cluster` section.
pub(crate) fn empty_live() -> crate::dto::ClusterLive {
    crate::dto::ClusterLive {
        overview: ClusterOverview {
            enabled: false,
            node: None,
            protocol: PROTOCOL.to_owned(),
            states: Vec::new(),
            groups: Vec::new(),
            nodes: Vec::new(),
            controller: None,
            standby: None,
        },
        jobs: ClusterJobs {
            enabled: false,
            controller: None,
            is_controller: false,
            term: 0,
            generation: 0,
            rebalance: "manual".to_owned(),
            jobs: Vec::new(),
            nodes: Vec::new(),
        },
        dvr: ClusterDvr {
            enabled: false,
            streams: Vec::new(),
        },
        balancer: None,
    }
}

/// The state of the `cluster` WebSocket topic (task 15.14): overview, jobs, DVR and balancer
/// answers of this node in one value.
pub(crate) fn live(api: &ApiState) -> crate::dto::ClusterLive {
    let Some(c) = api.cluster() else {
        return empty_live();
    };
    crate::dto::ClusterLive {
        overview: c.overview(),
        jobs: assignments::jobs_view(c, &api.config().config()),
        dvr: c.dvr_overview(),
        balancer: Some(c.balancer_overview()),
    }
}

/// `GET /cluster/standby`: the hot-standby pair as this node sees it (task 15.12).
pub(crate) async fn standby(State(api): State<ApiState>) -> Response {
    match api.cluster().and_then(|c| c.standby()) {
        Some(sb) => ok(&api, &sb.view()),
        None => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "this node is not part of a hot-standby pair (no cluster.standby)",
            &[],
        ),
    }
}

/// The body of `POST /cluster/standby/switch`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchBody {
    /// Promote this node although the peer does not answer.
    #[serde(default)]
    force: bool,
}

/// `POST /cluster/standby/switch` (task 15.12), body `{ "force": false }` (optional): moves
/// the active role to the other node of the pair, demoting the active node before the other
/// is promoted. Refused (409) while the peer does not answer, unless `force`.
pub(crate) async fn standby_switch(State(api): State<ApiState>, body: Bytes) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    let Some(sb) = c.standby() else {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "this node is not part of a hot-standby pair (no cluster.standby)",
            &[],
        );
    };
    let body: SwitchBody = if body.iter().all(u8::is_ascii_whitespace) {
        SwitchBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(e) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "invalid",
                    &format!("invalid body: {e}"),
                    &[],
                );
            }
        }
    };
    match crate::cluster::standby::switch(c, sb, &api, body.force).await {
        Ok(view) => ok(&api, &view),
        Err(e) => {
            let code = match e {
                crate::cluster::standby::SwitchError::PeerDown => "peer_down",
                crate::cluster::standby::SwitchError::NoActive(_) => "no_active",
                crate::cluster::standby::SwitchError::Peer(_) => "peer_refused",
            };
            fail(StatusCode::CONFLICT, code, &e.describe(), &[])
        }
    }
}

/// `GET /cluster/controller`: the controller election as this node sees it (task 15.2).
pub(crate) async fn controller(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => ok(&api, &c.controller().view()),
        None => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "this node has no cluster section",
            &[],
        ),
    }
}

/// `GET /cluster/nodes`.
pub(crate) async fn nodes(State(api): State<ApiState>) -> Response {
    let nodes: Vec<ClusterNodeView> = api.cluster().map(|c| c.node_views()).unwrap_or_default();
    ok(&api, &nodes)
}

/// `GET /cluster/nodes/{id}`.
pub(crate) async fn node(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let found = api
        .cluster()
        .and_then(|c| c.node_views().into_iter().find(|n| n.id == id));
    match found {
        Some(n) => ok(&api, &n),
        None => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no cluster node {id:?}"),
            &[],
        ),
    }
}

/// Per component what the node effectively takes (`effective_sync`), for `GET /cluster/shared`.
fn components_of(
    cluster: &gammity_config::model::Cluster,
    id: &str,
    docs: Option<&gammity_config::shared::Docs>,
) -> Vec<gammity_config::nodes::components::ComponentState> {
    gammity_config::nodes::components::effective_sync(cluster, id, docs).unwrap_or_default()
}

/// `GET /cluster/shared` (task 15.3): the shared config as this node has it: its sync state,
/// the revision it applied with the manifest and the documents (secrets redacted), and per
/// node the shared parts (`scope`: `*` for the whole cluster, else the group that shares
/// it) and `components[]` (what the node effectively takes of each component, with its source
/// and counts), computed from this node's cluster section and the documents it holds.
pub(crate) async fn shared(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster() else {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "this node has no cluster section",
            &[],
        );
    };
    let config = api.config().config();
    let cluster = c.current();
    let state = c.shared().shown_state();
    let docs = state.as_ref().map(|s| &s.docs);
    let nodes: Vec<serde_json::Value> = cluster
        .nodes
        .iter()
        .map(
            |n| match gammity_config::shared::node_pieces(&cluster, &n.id) {
                Ok(pieces) => serde_json::json!({
                    "id": n.id,
                    "parts": pieces.iter().map(|p| serde_json::json!({
                        "scope": p.scope,
                        "section": p.section,
                        "key": p.key(),
                    })).collect::<Vec<_>>(),
                    "components": components_of(&cluster, &n.id, docs),
                }),
                Err(problems) => {
                    serde_json::json!({ "id": n.id, "parts": [], "problems": problems })
                }
            },
        )
        .collect();
    let value = serde_json::json!({
        "status": c.shared().status(&config),
        "controller": c.controller().info().id,
        "is_controller": c.controller().controller_term().is_some(),
        "state": c.shared().view(),
        "nodes": nodes,
        "storage_error": c.shared().storage_error(),
    });
    ok(&api, &value)
}

/// `GET /cluster/dvr` (task 15.10): per stream with an archive anywhere in the cluster, what
/// every node holds and how the copies stand (mode, provider, lag, holes, bytes behind), from
/// the range tables this node already has. Without a `cluster` section `enabled: false`.
pub(crate) async fn dvr(State(api): State<ApiState>) -> Response {
    let answer = match api.cluster() {
        Some(c) => c.dvr_overview(),
        None => ClusterDvr {
            enabled: false,
            streams: Vec::new(),
        },
    };
    ok(&api, &answer)
}

/// `GET /cluster/balancer` (task 15.9): the weights the balancer of this node gives the
/// delivery nodes now, its counters per target node and reason, and the last decisions.
pub(crate) async fn balancer(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => ok(&api, &c.balancer_overview()),
        None => no_cluster(),
    }
}

fn no_cluster() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "not_found",
        "this node has no cluster section",
        &[],
    )
}

/// `GET /cluster/streams/{id}` (task 15.7): where each stage of a placed stream runs.
pub(crate) async fn stream(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    let config = api.config().config();
    match assignments::stream_view(c, &config, &id) {
        Some(v) => ok(&api, &v),
        None => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "no placed stream with this id",
            &[],
        ),
    }
}

/// `GET /cluster/streams`: every stream of the cluster with its state, bitrate, viewers and
/// stage on every node (see [`crate::cluster::streams`]). Without a `cluster` section
/// `enabled: false` and no streams: a standalone server shows its plain stream list.
pub(crate) async fn streams(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => {
            let view = c.streams_view(&api).await;
            ok(&api, &view)
        }
        None => ok(&api, &crate::dto::ClusterStreams::default()),
    }
}

/// `POST /cluster/nodes/{id}/streams/{stream}/{action}` (operator): `start`, `stop` or
/// `restart` of a stream on any node of the cluster. On this node it is the stream route
/// itself (`/streams/{id}/enable`, `disable`, `restart`); on another node that node runs its
/// own route, asked over the signed cluster link, and its answer comes back as it is.
pub(crate) async fn stream_action(
    State(api): State<ApiState>,
    Path((node, id, action)): Path<(String, String, String)>,
) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    let Some(action) = crate::cluster::streams::Action::parse(&action) else {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown stream action: use start, stop or restart",
            &[],
        );
    };
    // The audit record names the stream action and the node it ran on.
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: Some(action.audit_action().to_owned()),
            target: Some(id.clone()),
            detail: Some(serde_json::json!({ "node": node })),
        });
    }
    c.stream_action(&api, &node, &id, action).await
}

/// `GET /cluster/jobs` (task 15.6): every job of the placed streams and transcoders, where
/// it runs or why it waits, and the share of each node.
pub(crate) async fn jobs(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster() else {
        return ok(
            &api,
            &ClusterJobs {
                enabled: false,
                controller: None,
                is_controller: false,
                term: 0,
                generation: 0,
                rebalance: "manual".to_owned(),
                jobs: Vec::new(),
                nodes: Vec::new(),
            },
        );
    };
    let config = api.config().config();
    ok(&api, &assignments::jobs_view(c, &config))
}

/// `?state=` of `GET /cluster/align`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct AlignQuery {
    #[serde(default)]
    state: Option<String>,
}

/// The `align` view without a cluster: nothing is exchanged, so nothing is known of sets.
fn empty_align() -> ClusterAlign {
    ClusterAlign {
        node: None,
        controller: None,
        decider: false,
        streams: Vec::new(),
        sets: Vec::new(),
    }
}

/// What `GET /cluster/align` and the `align` topic answer; `state` keeps only what is in it.
pub(crate) fn align_view(api: &ApiState, state: Option<&str>) -> ClusterAlign {
    match api.cluster() {
        Some(c) => crate::cluster::align::view::cluster_align(c, state),
        None => empty_align(),
    }
}

/// `GET /cluster/align[?state=]`: the aligned streams of this server and their sets.
pub(crate) async fn align(State(api): State<ApiState>, Query(q): Query<AlignQuery>) -> Response {
    let state = q.state.as_deref().filter(|s| !s.is_empty());
    if let Some(s) = state
        && !crate::cluster::align::view::is_state_name(s)
    {
        return fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            &format!("unknown align state {s:?}"),
            &[],
        );
    }
    ok(&api, &align_view(&api, state))
}

async fn set_drain(api: &ApiState, id: &str, draining: bool) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    if c.current().node(id).is_none() {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no cluster node {id:?}"),
            &[],
        );
    }
    match crate::cluster::drain_node(c, id, draining).await {
        Ok(()) => ok(api, &serde_json::json!({ "id": id, "draining": draining })),
        // This node could not keep the flag on disk, or the other node did not take it.
        Err(message) if id == c.id() => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "not_persisted",
            &message,
            &[],
        ),
        Err(message) => fail(StatusCode::BAD_GATEWAY, "unreachable", &message, &[]),
    }
}

/// `POST /cluster/nodes/{id}/drain`: the controller moves the node's jobs away one by one
/// (make-before-break for non-exclusive jobs, break-before-make for exclusive ones).
pub(crate) async fn drain(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    set_drain(&api, &id, true).await
}

/// `POST /cluster/nodes/{id}/undrain`: the node takes jobs again (nothing moves back by
/// itself).
pub(crate) async fn undrain(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    set_drain(&api, &id, false).await
}

/// `?preview=1`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct PreviewQuery {
    #[serde(default)]
    preview: Option<String>,
}

impl PreviewQuery {
    fn on(&self) -> bool {
        self.preview
            .as_deref()
            .is_some_and(|v| matches!(v, "1" | "true" | "yes"))
    }
}

fn step_failed(api: &ApiState, e: &StepError) -> Response {
    match e {
        StepError::NotController => crate::routes::mutate::not_controller_response(
            api,
            "only the cluster controller moves jobs",
        ),
        StepError::Adopting => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "adopting",
            "the controller is collecting the reports of the nodes (a new term began); try again in a few seconds",
            &[],
        ),
    }
}

/// `POST /cluster/rebalance?preview=1` (task 15.6): moves jobs from the most to the least
/// loaded members of their groups (non-exclusive jobs only, make-before-break, at most 32).
/// With `preview` nothing changes and the answer lists what would move. Controller only.
pub(crate) async fn rebalance(
    State(api): State<ApiState>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    let requests = Requests {
        moves: Vec::new(),
        rebalance: true,
    };
    let preview = q.on();
    match c.placement().step(c, &api, &requests, !preview) {
        Ok(out) => ok(&api, &assignments::moves_view(&out, preview)),
        Err(e) => step_failed(&api, &e),
    }
}

/// The body of `POST /cluster/jobs/{id}/move`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveBody {
    /// The node to move to; absent: the best other candidate.
    #[serde(default)]
    to: Option<String>,
}

/// `POST /cluster/jobs/{id}/move` (task 15.6), body `{ "to": "<node>" }` (optional): moves
/// one job (`#` in the id as `%23`). A non-exclusive job moves make-before-break, an
/// exclusive one break-before-make. Controller only; `?preview=1` changes nothing.
pub(crate) async fn move_job(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<PreviewQuery>,
    body: Bytes,
) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    let body: MoveBody = if body.iter().all(u8::is_ascii_whitespace) {
        MoveBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(e) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "invalid",
                    &format!("invalid body: {e}"),
                    &[],
                );
            }
        }
    };
    let requests = Requests {
        moves: vec![MoveRequest {
            job: id,
            to: body.to,
        }],
        rebalance: false,
    };
    let preview = q.on();
    // Refused requests change nothing: check them on a preview first.
    match c.placement().step(c, &api, &requests, false) {
        Ok(out) => {
            if let Some(r) = out.refused.first() {
                let status = if r.reason == "no such job" {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::CONFLICT
                };
                return fail(status, "move_refused", &r.reason, &[]);
            }
            if preview {
                return ok(&api, &assignments::moves_view(&out, true));
            }
        }
        Err(e) => return step_failed(&api, &e),
    }
    match c.placement().step(c, &api, &requests, true) {
        Ok(out) => match out.refused.first() {
            Some(r) => fail(StatusCode::CONFLICT, "move_refused", &r.reason, &[]),
            None => ok(&api, &assignments::moves_view(&out, false)),
        },
        Err(e) => step_failed(&api, &e),
    }
}
