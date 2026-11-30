//! The cluster foundation (task 15.1, AD-44 membership, AD-45, AD-46, AD-47): nodes that know,
//! authenticate and observe each other.
//!
//! - [`auth`]: signing and verifying node-to-node requests and answers.
//! - [`seal`]: ChaCha20-Poly1305 sealing for payloads that hold secrets.
//! - [`client`]: the cluster HTTP client (timeouts, bounded bodies, no redirects, mTLS).
//! - [`view`]: the [`view::ClusterView`] with the node states of AD-46.
//! - [`status`]: this node's status document.
//! - [`catalogue`]: this node's stream catalogue and its generation.
//!
//! [`ClusterService`] ties them together: once a second it polls `GET /cluster/v1/status` of
//! every other node and records the answers in the view; a second loop fetches the catalogue
//! and the DVR range table of a peer only when their generation changed, at most a few per
//! round, so the work per tick is bounded whatever the size of the catalogues. The routes
//! under `/cluster/v1/` ([`peer_router`]) are served on listeners with the `cluster` role and
//! accept nothing but valid cluster signatures; the API routes never look at them.
//!
//! Nothing here runs without a `cluster` section. The secret and the derived keys never
//! appear in logs, the API or the audit log.

pub mod auth;
pub mod catalogue;
pub mod client;
pub mod seal;
pub mod status;
pub mod view;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::future::join_all;
use gammity_config::ConfigStore;
use gammity_config::model::Cluster;
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::dto::{
    Catalogue, ClusterGroupView, ClusterNodeView, ClusterOverview, DvrRanges, NodeState,
    NodeStatus, StateCount,
};
use auth::{NODE_HEADER, NONCE_HEADER, RequestParts, SIGNATURE_HEADER, SigningKeys, Verifier};
use catalogue::CatalogueState;
use client::{ClusterClient, FetchError};
use seal::Sealer;
use view::{ClusterView, PROTOCOL, PollFailure};

/// Interval of the status polls.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Longest a status poll may take.
const POLL_TIMEOUT: Duration = Duration::from_millis(900);
/// Largest status document accepted.
const STATUS_LIMIT: usize = 256 * 1024;
/// Interval of the catalogue/DVR fetch loop.
const FETCH_INTERVAL: Duration = Duration::from_millis(500);
/// Most catalogue (and, separately, DVR table) fetches per round.
const FETCHES_PER_ROUND: usize = 4;
/// Longest a catalogue or DVR table fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest catalogue or DVR table accepted.
const FETCH_LIMIT: usize = 8 * 1024 * 1024;
/// Largest body of a node-to-node request.
const REQUEST_LIMIT: usize = 16 * 1024 * 1024;
/// Largest answer of a node-to-node route (answers are buffered to be signed).
const RESPONSE_LIMIT: usize = 16 * 1024 * 1024;
/// A refused peer is logged at most this often (per address).
const REFUSAL_LOG_EVERY: Duration = Duration::from_secs(60);
/// The prefix of the node-to-node routes.
pub const PREFIX: &str = "/cluster/v1";

/// What this node itself offers its peers.
#[derive(Debug, Default)]
struct Local {
    status: Arc<NodeStatus>,
    catalogue: CatalogueState,
    dvr: Arc<DvrRanges>,
}

#[derive(Debug)]
struct Inner {
    own_id: String,
    store: ConfigStore,
    boot: Cluster,
    verifier: Verifier,
    sealer: Sealer,
    client: ClusterClient,
    view: RwLock<ClusterView>,
    local: RwLock<Local>,
    started: Instant,
    started_ms: u64,
    refusals: Mutex<HashMap<String, Instant>>,
}

/// The cluster membership of this node. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct ClusterService {
    inner: Arc<Inner>,
}

impl ClusterService {
    /// Sets up the cluster of `cluster` (the boot config's section): resolves the secrets,
    /// derives the keys and builds the client. The error is a message for people that never
    /// contains a secret.
    pub fn new(store: &ConfigStore, cluster: &Cluster) -> Result<Self, String> {
        let secret = zeroize::Zeroizing::new(
            cluster
                .secret
                .resolve()
                .map_err(|e| format!("cluster.secret: {e}"))?
                .into_owned(),
        );
        let previous = match &cluster.previous_secret {
            Some(p) => Some(zeroize::Zeroizing::new(
                p.resolve()
                    .map_err(|e| format!("cluster.previous_secret: {e}"))?
                    .into_owned(),
            )),
            None => None,
        };
        let previous_bytes = previous.as_ref().map(|p| p.as_bytes());
        let keys = SigningKeys::new(secret.as_bytes(), previous_bytes);
        let sealer = Sealer::new(secret.as_bytes(), previous_bytes).map_err(|e| e.to_string())?;
        let client = ClusterClient::new(&cluster.id, cluster.tls.as_ref())?;
        let mut view = ClusterView::new();
        let now = Instant::now();
        view.set_peers(
            cluster
                .nodes
                .iter()
                .filter(|n| n.id != cluster.id)
                .map(|n| n.id.as_str()),
            now,
        );
        Ok(Self {
            inner: Arc::new(Inner {
                own_id: cluster.id.clone(),
                store: store.clone(),
                boot: cluster.clone(),
                verifier: Verifier::new(keys),
                sealer,
                client,
                view: RwLock::new(view),
                local: RwLock::new(Local::default()),
                started: now,
                started_ms: auth::now_ms(),
                refusals: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// This node's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.inner.own_id
    }

    /// The signing keys (to sign requests of later cluster features).
    #[must_use]
    pub fn keys(&self) -> &SigningKeys {
        self.inner.verifier.keys()
    }

    /// The sealing keys.
    #[must_use]
    pub fn sealer(&self) -> &Sealer {
        &self.inner.sealer
    }

    /// The cluster HTTP client.
    #[must_use]
    pub fn client(&self) -> &ClusterClient {
        &self.inner.client
    }

    /// The cluster section in effect: the running config's when it still describes this node,
    /// else the one gammity started with (identity changes need a restart).
    #[must_use]
    pub fn current(&self) -> Cluster {
        match &self.inner.store.config().cluster {
            Some(c) if c.id == self.inner.own_id => c.clone(),
            _ => self.inner.boot.clone(),
        }
    }

    /// Whether the running config's cluster section differs from the boot config's in a part
    /// that only takes effect after a restart (identity, secrets, TLS, or its removal).
    #[must_use]
    pub fn restart_pending(&self) -> bool {
        match &self.inner.store.config().cluster {
            Some(c) => !c.identity_eq(&self.inner.boot),
            None => true,
        }
    }

    /// A copy of the view (for the API; the copy is cheap: documents are shared).
    #[must_use]
    pub fn view(&self) -> ClusterView {
        self.inner
            .view
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts the heartbeat poller and the catalogue fetcher; both stop on `cancel`.
    pub fn spawn(&self, api: &ApiState, cancel: CancellationToken) {
        let this = self.clone();
        let token = cancel.clone();
        let api = api.clone();
        tokio::spawn(async move { this.heartbeat_loop(&api, token).await });
        let this = self.clone();
        tokio::spawn(async move { this.fetch_loop(cancel).await });
    }

    async fn heartbeat_loop(&self, api: &ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            self.refresh_local(api);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.poll_once() => {}
            }
        }
    }

    /// Rebuilds this node's status and catalogue from in-memory state.
    pub fn refresh_local(&self, api: &ApiState) {
        let config = api.config().config();
        let cluster = self.current();
        let rows = api.hub().rows();
        let sessions = api.hub().sessions_snapshot().sessions;
        let system = api.hub().system_stats();
        let entries = catalogue::entries(&rows, |id| {
            config
                .stream(id)
                .map(|s| s.packages.clone())
                .unwrap_or_default()
        });
        let revision = api.config().revision();
        let mut local = self
            .inner
            .local
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let catalogue_gen = local.catalogue.update(entries);
        let dvr_gen = local.dvr.generation;
        local.status = Arc::new(status::build(&status::LocalFacts {
            config: &config,
            cluster: &cluster,
            rows: &rows,
            sessions: &sessions,
            cpu_percent: system.cpu_percent,
            host_cpu_percent: system.host_cpu_percent,
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            dvr_free_gb: None,
            catalogue_gen,
            dvr_gen,
            revision: revision.short(),
        }));
    }

    /// The status document to send now.
    #[must_use]
    pub fn local_status(&self) -> NodeStatus {
        let base = (*self
            .inner
            .local
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .status)
            .clone();
        let mut status =
            status::stamp(base, auth::now_ms(), self.inner.started.elapsed().as_secs());
        if status.node.is_empty() {
            // Polled before the first tick: identity at least.
            status.node.clone_from(&self.inner.own_id);
            status.protocol = PROTOCOL.to_owned();
            status.version = env!("CARGO_PKG_VERSION").to_owned();
        }
        status
    }

    /// One round of status polls to every other node.
    pub async fn poll_once(&self) {
        let cluster = self.current();
        let peers: Vec<_> = cluster
            .nodes
            .iter()
            .filter(|n| n.id != self.inner.own_id)
            .cloned()
            .collect();
        {
            let mut view = self
                .inner
                .view
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            view.set_peers(peers.iter().map(|n| n.id.as_str()), Instant::now());
        }
        let keys = self.keys();
        let polls = peers.iter().map(|n| async move {
            let result = self
                .inner
                .client
                .get_json::<NodeStatus>(
                    keys,
                    &n.id,
                    &n.url,
                    &format!("{PREFIX}/status"),
                    STATUS_LIMIT,
                    POLL_TIMEOUT,
                )
                .await;
            (n.id.clone(), result)
        });
        let results = join_all(polls).await;
        let dead_after = Duration::from_millis(u64::from(cluster.dead_after_ms));
        let now = Instant::now();
        let mut view = self
            .inner
            .view
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for (id, result) in results {
            let before = view.peer(&id).map(|p| p.state);
            match result {
                Ok((status, _)) if status.node != id => view.record_failure(
                    &id,
                    PollFailure::Unreachable(format!("answered as node {:?}", status.node)),
                    dead_after,
                    now,
                ),
                Ok((status, fetched)) => {
                    view.record_ok(&id, status, fetched.rtt, fetched.local_mid_ms, now);
                }
                Err(e) => view.record_failure(&id, poll_failure(e), dead_after, now),
            }
            if let Some(peer) = view.peer(&id)
                && before != Some(peer.state)
            {
                log_transition(&id, before, peer.state, peer.error.as_deref());
            }
        }
    }

    async fn fetch_loop(&self, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(FETCH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.fetch_once() => {}
            }
        }
    }

    /// Fetches the catalogues and DVR tables whose generation changed (bounded per round).
    pub async fn fetch_once(&self) {
        let (catalogues, dvrs) = self
            .inner
            .view
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .fetch_plan(FETCHES_PER_ROUND);
        if catalogues.is_empty() && dvrs.is_empty() {
            return;
        }
        let cluster = self.current();
        let url = |id: &str| cluster.node(id).map(|n| n.url.clone());
        let keys = self.keys();
        let catalogue_jobs = catalogues.iter().filter_map(|id| {
            let base = url(id)?;
            Some(async move {
                let r = self
                    .inner
                    .client
                    .get_json::<Catalogue>(
                        keys,
                        id,
                        &base,
                        &format!("{PREFIX}/catalogue"),
                        FETCH_LIMIT,
                        FETCH_TIMEOUT,
                    )
                    .await;
                (id.clone(), r)
            })
        });
        let dvr_jobs = dvrs.iter().filter_map(|id| {
            let base = url(id)?;
            Some(async move {
                let r = self
                    .inner
                    .client
                    .get_json::<DvrRanges>(
                        keys,
                        id,
                        &base,
                        &format!("{PREFIX}/dvr/ranges"),
                        FETCH_LIMIT,
                        FETCH_TIMEOUT,
                    )
                    .await;
                (id.clone(), r)
            })
        });
        let (cats, dvrs) = tokio::join!(join_all(catalogue_jobs), join_all(dvr_jobs));
        let mut view = self
            .inner
            .view
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for (id, r) in cats {
            match r {
                Ok((c, _)) => view.record_catalogue(&id, c),
                Err(e) => tracing::debug!(node = %id, "catalogue fetch failed: {e:?}"),
            }
        }
        for (id, r) in dvrs {
            match r {
                Ok((d, _)) => view.record_dvr(&id, d),
                Err(e) => tracing::debug!(node = %id, "DVR range fetch failed: {e:?}"),
            }
        }
    }

    /// `GET /api/v1/cluster/nodes`: every node, this one first.
    #[must_use]
    pub fn node_views(&self) -> Vec<ClusterNodeView> {
        let cluster = self.current();
        let view = self.view();
        let now = Instant::now();
        let now_ms = auth::now_ms();
        let since_ms = |at: Instant| now_ms.saturating_sub(ms(now.saturating_duration_since(at)));
        let mut out = Vec::with_capacity(cluster.nodes.len());
        if let Some(own) = cluster.own() {
            out.push(ClusterNodeView {
                id: own.id.clone(),
                is_self: true,
                url: own.url.clone(),
                play_url: own.play_url.clone(),
                roles: own.roles.clone(),
                groups: cluster.groups_of(&own.id),
                zone: own.zone.clone(),
                state: NodeState::Up,
                state_since_ms: self.inner.started_ms,
                last_seen_ms_ago: Some(0),
                rtt_ms: None,
                clock_skew_ms: Some(0),
                clock_warning: false,
                error: None,
                catalogue_streams: Some(
                    u32::try_from(
                        self.inner
                            .local
                            .read()
                            .unwrap_or_else(PoisonError::into_inner)
                            .catalogue
                            .current()
                            .streams
                            .len(),
                    )
                    .unwrap_or(u32::MAX),
                ),
                status: Some(self.local_status()),
            });
        }
        for node in cluster.nodes.iter().filter(|n| n.id != cluster.id) {
            let peer = view.peer(&node.id);
            out.push(ClusterNodeView {
                id: node.id.clone(),
                is_self: false,
                url: node.url.clone(),
                play_url: node.play_url.clone(),
                roles: node.roles.clone(),
                groups: cluster.groups_of(&node.id),
                zone: node.zone.clone(),
                state: peer.map_or(NodeState::Down, |p| p.state),
                state_since_ms: peer.map_or(self.inner.started_ms, |p| since_ms(p.state_since)),
                last_seen_ms_ago: peer
                    .and_then(|p| p.last_ok)
                    .map(|t| ms(now.saturating_duration_since(t))),
                rtt_ms: peer
                    .and_then(|p| p.rtt)
                    .map(|d| (d.as_secs_f64() * 1_000_000.0).round() / 1000.0),
                clock_skew_ms: peer.and_then(|p| p.skew_ms),
                clock_warning: peer.is_some_and(view::PeerView::clock_warning),
                error: peer.and_then(|p| p.error.clone()),
                catalogue_streams: peer
                    .and_then(|p| p.catalogue.as_ref())
                    .map(|c| u32::try_from(c.streams.len()).unwrap_or(u32::MAX)),
                status: peer.and_then(|p| p.status.as_deref().cloned()),
            });
        }
        out
    }

    /// `GET /api/v1/cluster`.
    #[must_use]
    pub fn overview(&self) -> ClusterOverview {
        let cluster = self.current();
        let nodes = self.node_views();
        let mut states: Vec<StateCount> = Vec::new();
        for n in &nodes {
            match states.iter_mut().find(|s| s.state == n.state) {
                Some(s) => s.count += 1,
                None => states.push(StateCount {
                    state: n.state,
                    count: 1,
                }),
            }
        }
        ClusterOverview {
            enabled: true,
            node: Some(self.inner.own_id.clone()),
            protocol: PROTOCOL.to_owned(),
            states,
            groups: cluster
                .groups
                .iter()
                .map(|g| ClusterGroupView {
                    id: g.id.clone(),
                    nodes: g.nodes.clone(),
                    roles: g.roles.clone(),
                })
                .collect(),
            nodes,
        }
    }

    /// Whether a refusal from `peer` should be logged now (at most once a minute per peer).
    fn log_refusal(&self, peer: &str) -> bool {
        let mut map = self
            .inner
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if map.len() > 1024 {
            map.retain(|_, t| now.saturating_duration_since(*t) < REFUSAL_LOG_EVERY);
        }
        match map.get(peer) {
            Some(t) if now.saturating_duration_since(*t) < REFUSAL_LOG_EVERY => false,
            _ => {
                map.insert(peer.to_owned(), now);
                true
            }
        }
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn poll_failure(e: FetchError) -> PollFailure {
    match e {
        FetchError::Refused(code) => PollFailure::Refused(code),
        FetchError::BadSignature => PollFailure::BadResponseSignature,
        FetchError::Unreachable(reason) => PollFailure::Unreachable(reason),
    }
}

fn log_transition(id: &str, before: Option<NodeState>, after: NodeState, error: Option<&str>) {
    let from = before.map_or("unknown", NodeState::as_str);
    match after {
        NodeState::Up => tracing::info!(node = %id, from, "cluster node is up"),
        NodeState::Draining => tracing::info!(node = %id, from, "cluster node is draining"),
        state => tracing::warn!(
            node = %id,
            from,
            state = state.as_str(),
            reason = error.unwrap_or(""),
            "cluster node changed state"
        ),
    }
}

// ---- node-to-node routes ---------------------------------------------------------------

/// The verified sender of a node-to-node request.
#[derive(Debug, Clone)]
pub struct PeerNode(pub String);

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": message } })),
    )
        .into_response()
}

/// The router of the `cluster` role: everything under [`PREFIX`], behind [`guard`]. Without
/// a cluster section every path answers 404.
pub fn peer_router(api: ApiState) -> Router {
    let routes: Router<ApiState> = Router::new()
        .route("/status", get(peer_status))
        .route("/catalogue", get(peer_catalogue))
        .route("/dvr/ranges", get(peer_dvr))
        .fallback(|| async { refuse(StatusCode::NOT_FOUND, "not_found", "unknown path") })
        .layer(middleware::from_fn_with_state(api.clone(), guard));
    Router::new().nest(PREFIX, routes.with_state(api))
}

/// A JSON answer; [`guard`] signs it on the way out.
fn json_answer<T: Serialize>(data: &T) -> Response {
    Json(data).into_response()
}

async fn peer_status(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => json_answer(&c.local_status()),
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

async fn peer_catalogue(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => {
            let catalogue = c
                .inner
                .local
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .catalogue
                .current();
            json_answer(&*catalogue)
        }
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

async fn peer_dvr(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => {
            let dvr = Arc::clone(
                &c.inner
                    .local
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .dvr,
            );
            json_answer(&*dvr)
        }
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

/// Verifies the cluster signature of every request under [`PREFIX`] and signs the answer.
/// Sessions, API tokens and the loopback administrator mean nothing here.
async fn guard(State(api): State<ApiState>, request: Request, next: Next) -> Response {
    let Some(cluster) = api.cluster().cloned() else {
        return refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            "this node has no cluster section",
        );
    };
    let peer_addr = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_default();
    let (mut parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, REQUEST_LIMIT).await else {
        return refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "the request body is too large",
        );
    };
    // The router is nested under the prefix, which axum strips: the signature covers the
    // path as sent.
    let path_and_query = format!(
        "{PREFIX}{}",
        parts.uri.path_and_query().map_or("", |p| p.as_str())
    );
    let header = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
    let method = parts.method.as_str().to_owned();
    let current = cluster.current();
    let verified = cluster
        .inner
        .verifier
        .verify(
            &RequestParts {
                node: header(NODE_HEADER),
                timestamp: header(auth::TIMESTAMP_HEADER),
                nonce: header(NONCE_HEADER),
                signature: header(SIGNATURE_HEADER),
                method: &method,
                path_and_query: &path_and_query,
                body: &body,
            },
            auth::now_ms(),
            |id| id != current.id && current.node(id).is_some(),
        )
        .map(|n| (n.to_owned(), header(NONCE_HEADER).unwrap_or("").to_owned()));
    let (node, nonce) = match verified {
        Ok(v) => v,
        Err(refusal) => {
            if cluster.log_refusal(&peer_addr) {
                // The claimed node id is untrusted text from the network; it is only logged.
                tracing::warn!(
                    peer = %peer_addr,
                    claimed_node = header(NODE_HEADER).unwrap_or(""),
                    reason = refusal.message(),
                    "refused a cluster request"
                );
            }
            let status = if refusal == auth::Refusal::Busy {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::UNAUTHORIZED
            };
            return refuse(status, refusal.code(), refusal.message());
        }
    };
    parts.extensions.insert(PeerNode(node));
    let response = next.run(Request::from_parts(parts, Body::from(body))).await;
    sign_response(&cluster, &nonce, response).await
}

async fn sign_response(cluster: &ClusterService, nonce: &str, response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, RESPONSE_LIMIT).await else {
        return refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "too_large",
            "the answer is too large to sign",
        );
    };
    let signature =
        cluster
            .keys()
            .sign_response(cluster.id(), nonce, parts.status.as_u16(), &bytes);
    if let (Ok(node), Ok(sig)) = (
        HeaderValue::from_str(cluster.id()),
        HeaderValue::from_str(&signature),
    ) {
        parts.headers.insert(NODE_HEADER, node);
        parts.headers.insert(SIGNATURE_HEADER, sig);
    }
    parts.headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    Response::from_parts(parts, Body::from(bytes))
}

// ---- for `gammity cluster status` ------------------------------------------------------

/// Reads `GET {base_url}/api/v1/cluster` of a running gammity (for the CLI); `token` is an API
/// token. The error is a message for people.
pub async fn fetch_overview(
    base_url: &str,
    token: Option<&str>,
) -> Result<ClusterOverview, String> {
    crate::auth::backend::install_crypto_provider();
    let http = reqwest::Client::builder()
        .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))?;
    let url = format!("{}/api/v1/cluster", base_url.trim_end_matches('/'));
    let mut request = http.get(&url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("cannot reach {url}: {}", e.without_url()))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("cannot read the answer of {url}: {}", e.without_url()))?;
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid answer from {url}: {e}"))?;
    if !status.is_success() || body["ok"] != serde_json::Value::Bool(true) {
        let message = body["error"]["message"]
            .as_str()
            .unwrap_or("request failed")
            .to_owned();
        return Err(format!("{url}: HTTP {}: {message}", status.as_u16()));
    }
    serde_json::from_value(body["data"].clone())
        .map_err(|e| format!("unexpected answer from {url}: {e}"))
}
