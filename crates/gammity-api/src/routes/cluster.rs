//! `GET /cluster`, `GET /cluster/controller`, `GET /cluster/nodes` and `GET /cluster/nodes/{id}`
//! (AD-58, tasks 15.1 and 15.2): the
//! cluster as this node sees it, aggregated on the server from its `ClusterView` (no
//! browser-to-peer calls). Without a `cluster` section `GET /cluster` says `enabled: false`
//! and the node list is empty. No secret or key appears in any answer.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;

use crate::ApiState;
use crate::cluster::view::PROTOCOL;
use crate::dto::{ClusterNodeView, ClusterOverview};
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
        },
    };
    ok(&api, &overview)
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
