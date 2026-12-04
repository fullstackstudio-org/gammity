//! Joining a cluster with a join code (task 18.6).
//!
//! - `POST /api/v1/cluster/join-codes` (on a member, A): a code for a new node id with its
//!   roles and zone, bound to the certificate of A's cluster listener.
//! - `POST /pair/v1/cluster` (A's cluster listener, unauthenticated except for the code): A
//!   adds the node to its `cluster.nodes`, tells the other nodes (`POST /cluster/v1/members/add`,
//!   signed with the cluster keys, retried for a while for nodes that are down), and answers
//!   with the cluster section of the new node: the secrets, nodes, groups and settings. The
//!   connection is pinned to the certificate of the code, so the secret is only readable to
//!   the joining node.
//! - `POST /api/v1/cluster/join` (on the new node, B): reads the code, makes that request and
//!   writes the answer as its `cluster` section. The node is a member after a restart.
//!
//! A cluster with mutual TLS (`cluster.tls`) is not joined this way: a new node needs its own
//! certificate of the cluster CA before it can talk to anybody.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gammity_config::MutationError;
use gammity_config::model::{Cluster, ClusterNode, ClusterRole, Config, ListenerRole};
use gammity_config::nodes::{self, Spelling};
use gammity_config::secret::Secret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::code::CodeKind;
use super::{
    CodeCreated, PairProof, admit, call_a, describe_error, make_code, pending_targets, read_code,
    write_config,
};
use crate::ApiState;
use crate::router::{fail, ok};

/// How long A keeps telling a node that was down about a new member.
const DISTRIBUTE_FOR: Duration = Duration::from_secs(600);
/// Pause between tries.
const DISTRIBUTE_EVERY: Duration = Duration::from_secs(5);

/// `POST /api/v1/cluster/join-codes`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    /// The id of the new node (default: `node-<n>`).
    #[serde(default)]
    node_id: Option<String>,
    /// Its roles (default: `deliver`).
    #[serde(default)]
    roles: Option<Vec<ClusterRole>>,
    /// Its zone.
    #[serde(default)]
    zone: Option<String>,
    /// Lifetime of the code in seconds (60 to 86400, default 900).
    #[serde(default)]
    expires_in_s: Option<u64>,
    /// Allow pairing over a plain HTTP cluster listener.
    #[serde(default)]
    allow_insecure: bool,
    /// The base address of this server's cluster listener as the new node reaches it, when
    /// that differs from this node's `url` in `cluster.nodes` (a separate backbone network, for
    /// example). The code carries it, and the certificate pinned is the one served there.
    #[serde(default)]
    url: Option<String>,
    /// A code for a node that is in the cluster already but cannot talk to it any more (it
    /// was away longer than the grace period of a key rotation): `node_id` names it, and the
    /// join hands it the current cluster key again. Its roles and zone stay.
    #[serde(default)]
    rejoin: bool,
}

/// The URL `url` of a listener with `role` and TLS on this server: the SHA-256 of its
/// certificate. `Ok(None)` for an `http://` URL.
pub(crate) fn listener_fingerprint(
    config: &Config,
    url: &str,
    role: ListenerRole,
) -> Result<Option<[u8; 32]>, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
    match parsed.scheme() {
        "http" => return Ok(None),
        "https" => {}
        other => return Err(format!("{url}: unsupported scheme {other}")),
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let listener = config
        .http
        .listeners
        .iter()
        .filter(|l| l.roles.contains(&role) && l.tls.is_some())
        .find(|l| l.bind.port() == port)
        .ok_or_else(|| {
            format!(
                "no listener with the {} role and TLS on port {port} (the port of {url})",
                role_name(role)
            )
        })?;
    let tls = listener.tls.as_ref().ok_or("the listener has no TLS")?;
    super::pin::file_fingerprint(std::path::Path::new(&tls.cert)).map(Some)
}

fn role_name(role: ListenerRole) -> &'static str {
    match role {
        ListenerRole::Cluster => "cluster",
        ListenerRole::Link => "link",
        ListenerRole::Api => "api",
        ListenerRole::Ui => "ui",
        ListenerRole::Play => "play",
        ListenerRole::Acme => "acme",
    }
}

/// The keys of a node's policy a code may carry besides `roles` and `zone` (AD-N7: they are
/// part of the shared manifest, so only the controller binds them to a code).
pub(crate) const POLICY_KEYS: [&str; 3] = ["sync", "dvr", "transcoding"];

/// What a cluster join code is made for: the request of `POST /cluster/join-codes` or of
/// `POST /nodes/codes` with `relation: "neighbor"`.
#[derive(Debug)]
pub(crate) struct ClusterCodeRequest {
    /// The id of the new node.
    pub node_id: Option<String>,
    /// Its roles (default: `deliver`).
    pub roles: Option<Vec<ClusterRole>>,
    /// Its zone.
    pub zone: Option<String>,
    /// Its policy beyond roles and zone (keys of [`POLICY_KEYS`]), as written in a node entry.
    pub policy: serde_json::Map<String, Value>,
    /// Lifetime of the code in seconds.
    pub expires_in_s: Option<u64>,
    /// Allow pairing over a plain HTTP cluster listener.
    pub allow_insecure: bool,
    /// The address of this server's cluster listener as the new node reaches it.
    pub url: Option<String>,
    /// A re-join code for a member.
    pub rejoin: bool,
    /// Where the new node is written when the code is used.
    pub spelling: Spelling,
}

/// `POST /api/v1/cluster/join-codes`: a join code for a new node of this cluster (written in
/// `cluster.nodes` when it is used).
pub(crate) async fn create_code(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: CreateBody = match parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    make_cluster_code(
        &api,
        ClusterCodeRequest {
            node_id: body.node_id,
            roles: body.roles,
            zone: body.zone,
            policy: serde_json::Map::new(),
            expires_in_s: body.expires_in_s,
            allow_insecure: body.allow_insecure,
            url: body.url,
            rejoin: body.rejoin,
            spelling: Spelling::Older,
        },
    )
    .await
}

/// A join code for a new node of this cluster, with its roles, zone and policy bound to it.
pub(crate) async fn make_cluster_code(api: &ApiState, body: ClusterCodeRequest) -> Response {
    let config = api.config().config();
    let (Some(_), Some(cluster)) = (api.cluster(), config.cluster.as_ref()) else {
        return fail(
            StatusCode::CONFLICT,
            "no_cluster",
            "this server is not a cluster member: start a cluster here first, or join one with a code from a member",
            &[],
        );
    };
    if cluster.tls.is_some() {
        return fail(
            StatusCode::CONFLICT,
            "cluster_mtls",
            "this cluster uses mutual TLS (cluster.tls): a new node needs its own certificate of the cluster CA, so it is added by hand",
            &[],
        );
    }
    let pending = pending_targets(api, CodeKind::Cluster);
    let taken: Vec<&str> = cluster
        .nodes
        .iter()
        .map(|n| n.id.as_str())
        .chain(pending.iter().map(String::as_str))
        .collect();
    let rejoin_of = if body.rejoin {
        let Some(node) = body
            .node_id
            .as_deref()
            .and_then(|id| cluster.node(id))
            .filter(|n| n.id != cluster.id)
        else {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_rejoin",
                "a re-join code names a node of this cluster other than this one (node_id)",
                &[],
            );
        };
        Some(node.clone())
    } else {
        None
    };
    let target = match body.node_id.filter(|s| !s.is_empty()) {
        Some(id) if rejoin_of.is_some() => id,
        Some(id) => {
            if !gammity_config::ids::is_valid_id(&id) {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_id",
                    "a node id has lowercase letters, digits, - and _ (at most 64)",
                    &[],
                );
            }
            if taken.contains(&id.as_str()) {
                return fail(
                    StatusCode::CONFLICT,
                    "id_taken",
                    &format!("node id '{id}' is taken (by a node or a pending join code)"),
                    &[],
                );
            }
            id
        }
        None => gammity_config::ids::numbered_id("node", taken.iter().copied()),
    };
    let roles = match &rejoin_of {
        Some(node) => node.roles.clone(),
        None => body.roles.unwrap_or_else(|| vec![ClusterRole::Deliver]),
    };
    if rejoin_of.is_none() && roles.contains(&ClusterRole::Controller) {
        // Pending codes for controllers count too: each of them may be used.
        let pending_controllers = api
            .pairing()
            .store(api)
            .list(super::now_ms())
            .iter()
            .filter(|c| {
                c.kind == CodeKind::Cluster
                    && c.state == super::store::CodeState::Pending
                    && scope_has_controller(&c.scope)
            })
            .count();
        let candidates = cluster
            .nodes
            .iter()
            .filter(|n| n.has_role(ClusterRole::Controller))
            .count()
            + pending_controllers
            + 1;
        if !matches!(candidates, 1 | 3 | 5) {
            return fail(
                StatusCode::BAD_REQUEST,
                "controller_count",
                &format!(
                    "with this node {candidates} nodes would have the controller role: a cluster needs 1, 3 or 5"
                ),
                &[],
            );
        }
    }
    let Some(own) = cluster.node(&cluster.id) else {
        return fail(
            StatusCode::CONFLICT,
            "no_cluster",
            "this node is not in its own node list",
            &[],
        );
    };
    let url = match body
        .url
        .as_deref()
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| !u.is_empty())
    {
        Some(u) if !base_url_ok(u) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_url",
                "url is the base address of this server's cluster listener as the new node reaches it, for example https://10.0.0.12:8443",
                &[],
            );
        }
        Some(u) => u.to_owned(),
        None => own.url.clone(),
    };
    let fingerprint = match listener_fingerprint(&config, &url, ListenerRole::Cluster) {
        Ok(f) => f,
        Err(e) => return fail(StatusCode::CONFLICT, "no_tls_listener", &e, &[]),
    };
    if fingerprint.is_none() && !body.allow_insecure {
        return fail(
            StatusCode::CONFLICT,
            "plaintext_listener",
            "this node's cluster listener speaks plain HTTP, so the new node cannot check whom it talks to: give the cluster listener TLS, or allow insecure pairing (trusted private network only)",
            &[],
        );
    }
    let mut scope = match &rejoin_of {
        Some(node) => json!({ "roles": roles, "zone": node.zone, "rejoin": true }),
        None => json!({ "roles": roles, "zone": body.zone }),
    };
    if rejoin_of.is_none() {
        if let Some(key) = body
            .policy
            .keys()
            .find(|k| !POLICY_KEYS.contains(&k.as_str()))
        {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_policy",
                &format!("a node's policy has roles, zone, sync, dvr and transcoding, not {key:?}"),
                &[],
            );
        }
        for (key, value) in body.policy.iter().filter(|(_, v)| !v.is_null()) {
            scope[key] = value.clone();
        }
        // The policy must make a valid node entry; checked now, not when the code is used.
        if let Err(e) = node_entry(&target, "https://192.0.2.1:8443", &scope) {
            return fail(StatusCode::BAD_REQUEST, "bad_policy", &e, &[]);
        }
        // Who takes what is controller-managed (AD-N7): a policy is bound on the controller.
        let controller = api
            .cluster()
            .is_some_and(|c| c.controller().controller_term().is_some());
        if !controller && POLICY_KEYS.iter().any(|k| scope.get(*k).is_some()) {
            return crate::routes::mutate::not_controller_response(
                api,
                "what a node takes of the shared config is decided on the controller: make this code there",
            );
        }
    }
    if body.spelling == Spelling::Nodes {
        scope["nodes"] = Value::Bool(true);
    }
    match make_code(
        api,
        CodeKind::Cluster,
        &target,
        &url,
        fingerprint,
        body.expires_in_s.unwrap_or(super::DEFAULT_EXPIRES_S),
        body.allow_insecure,
        scope,
    )
    .await
    {
        Ok((code, _)) => no_store(ok(api, &CodeCreated::of(&code))),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, "code_failed", &e, &[]),
    }
}

/// The node entry of a cluster code for node `id` at `url`: its roles (default `deliver`),
/// zone and policy from `scope`.
fn node_entry(id: &str, url: &str, scope: &Value) -> Result<ClusterNode, String> {
    let mut node = json!({
        "id": id,
        "url": url,
        "roles": scope.get("roles").cloned().filter(|v| !v.is_null()).unwrap_or_else(|| json!(["deliver"])),
    });
    for key in std::iter::once("zone").chain(POLICY_KEYS) {
        if let Some(v) = scope.get(key).filter(|v| !v.is_null()) {
            node[key] = v.clone();
        }
    }
    serde_json::from_value(node).map_err(|e| e.to_string())
}

fn scope_has_controller(scope: &Value) -> bool {
    scope["roles"]
        .as_array()
        .is_some_and(|r| r.iter().any(|v| v == "controller"))
}

/// Marks an answer that carries a code or a secret as not to be cached.
pub(crate) fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    r
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    let body: &[u8] = if body.iter().all(u8::is_ascii_whitespace) {
        b"{}"
    } else {
        body
    };
    serde_json::from_slice(body)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, "bad_json", &e.to_string(), &[]))
}

/// What the joining node sends to A.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct JoinRequest {
    #[serde(flatten)]
    proof: PairProof,
    /// The id of the code (must match).
    node_id: String,
    /// The joining node's cluster URL.
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_url: Option<String>,
    /// The SHA-256 of the certificate of the joining node's cluster listener (`AA:BB:...`),
    /// for an `https://` url: the member pins it (`cluster.nodes[].fingerprint`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    /// gammity version of the joining node.
    #[serde(default)]
    version: String,
    /// The cluster protocol of the joining node. Left out by a node that predates it (it reads
    /// no node policy in the answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<String>,
}

/// A's answer.
#[derive(Serialize, Deserialize)]
pub(crate) struct JoinAnswer {
    /// The cluster section of the new node.
    cluster: Value,
}

/// The cluster section `cluster` as node `id` needs it: its own id, the secrets as values
/// (an `${env:NAME}` of A is resolved, B has no such variable), no TLS files, no standby pair.
/// After an automatic key rotation, `key` is the current cluster key: B starts on it (and
/// fetches the previous one, for nodes still catching up, from the others).
///
/// Every member goes out in the older spelling (`cluster.nodes`), also those written in
/// `nodes[]` here (their marker is cleared, or the serialisation would leave them out), and
/// without `manage`: dashboard access is this server's own, and pairing never hands out an
/// API token (AD-N5).
///
/// The policy of the members (`sync`) and the fields every node keeps for itself
/// (`sync.own` of the cluster and its groups) are left out for a joiner that does not read
/// them (`policy` false: a node on cluster protocol before 1.2, which refuses unknown fields);
/// a node on 1.2 gets the members' policy from the controller's manifest as every member does.
fn section_for(
    cluster: &Cluster,
    id: &str,
    key: Option<zeroize::Zeroizing<String>>,
    policy: bool,
) -> Result<Value, String> {
    let mut c = cluster.clone();
    c.id = id.to_owned();
    c.tls = None;
    c.standby = None;
    for n in &mut c.nodes {
        n.manage = None;
        n.node = gammity_config::model::NodeMark::default();
        if !policy {
            n.sync = None;
        }
    }
    if !policy {
        // Fields a node before cluster protocol 1.2 does not know: its strict parse of the
        // section would refuse them, and it could not act on them anyway.
        let syncs = std::iter::once(&mut c.sync).chain(c.groups.iter_mut().map(|g| &mut g.sync));
        for sync in syncs.flatten() {
            sync.own.clear();
        }
    }
    let literal = |path: &str, s: &Secret| -> Result<Secret, String> {
        s.resolve()
            .map(|v| Secret::new(v.into_owned()))
            .map_err(|e| format!("{path}: {e}"))
    };
    c.secret = literal("cluster.secret", &c.secret)?;
    c.previous_secret = c
        .previous_secret
        .as_ref()
        .map(|s| literal("cluster.previous_secret", s))
        .transpose()?;
    c.next_secret = c
        .next_secret
        .as_ref()
        .map(|s| literal("cluster.next_secret", s))
        .transpose()?;
    if let Some(key) = key {
        c.secret = Secret::new(key.as_str());
        c.previous_secret = None;
        c.next_secret = None;
    }
    serde_json::to_value(&c).map_err(|e| e.to_string())
}

/// On a re-join: a member this server keeps in `nodes[]` stays there (its marker makes the
/// change go back into that node), and every member keeps this server's own dashboard access
/// (`manage`), which the answer never carries.
fn keep_local_members(section: &mut Cluster, old: &Cluster) {
    for n in &mut section.nodes {
        if let Some(o) = old.nodes.iter().find(|o| o.id == n.id) {
            n.manage.clone_from(&o.manage);
            n.node = o.node;
        }
    }
}

/// `POST /pair/v1/cluster` on A.
pub(crate) async fn serve_join(api: ApiState, request: Request) -> Response {
    let (entry, body, _ip) = match admit::<JoinRequest>(
        &api,
        request,
        CodeKind::Cluster,
        |b| &b.proof,
        |b| format!("node {} at {}", b.node_id, b.url),
    )
    .await
    {
        Ok(v) => v,
        Err(r) => return r,
    };
    let refuse = |status: StatusCode, code: &str, message: &str| {
        no_store(
            (
                status,
                Json(json!({ "ok": false, "error": { "code": code, "message": message } })),
            )
                .into_response(),
        )
    };
    if body.node_id != entry.target {
        return refuse(
            StatusCode::BAD_REQUEST,
            "wrong_node",
            &format!("the code is for node '{}'", entry.target),
        );
    }
    let Some(service) = api.cluster().cloned() else {
        return refuse(
            StatusCode::CONFLICT,
            "no_cluster",
            "this server left the cluster",
        );
    };
    let rejoin = entry.scope.get("rejoin").and_then(Value::as_bool) == Some(true);
    if !rejoin && scope_has_controller(&entry.scope) {
        let candidates = service
            .current()
            .nodes
            .iter()
            .filter(|n| n.has_role(ClusterRole::Controller))
            .count()
            + 1;
        if !matches!(candidates, 1 | 3 | 5) {
            return refuse(
                StatusCode::CONFLICT,
                "controller_count",
                &format!(
                    "with this node {candidates} nodes would have the controller role: a cluster needs 1, 3 or 5"
                ),
            );
        }
    }
    let mut node = match node_entry(&body.node_id, body.url.trim_end_matches('/'), &entry.scope) {
        Ok(n) => n,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, "bad_node", &e),
    };
    node.play_url.clone_from(&body.play_url);
    node.api_url.clone_from(&body.api_url);
    node.fingerprint = body
        .fingerprint
        .as_deref()
        .filter(|_| body.url.starts_with("https://"))
        .and_then(super::pin::parse_fingerprint)
        .map(|fp| super::code::fingerprint_text(&fp));
    let spelling = super::link::scope_spelling(&entry.scope);
    let added = node.clone();
    let written = write_config(
        &api,
        "pairing",
        if rejoin {
            "cluster.node_rejoin"
        } else {
            "cluster.node_join"
        },
        json!({ "node": added.id, "url": added.url, "code_id": entry.id }),
        move |c| {
            let cluster = c
                .cluster
                .as_ref()
                .ok_or_else(|| MutationError::rejected(409, "no_cluster", "no cluster section"))?;
            if rejoin {
                // The node is listed already (in either spelling): only where it is reached
                // may have changed.
                let updated = nodes::edit::<ClusterNode, _>(c, &added.id, |n| {
                    n.url.clone_from(&added.url);
                    n.fingerprint.clone_from(&added.fingerprint);
                    if added.play_url.is_some() {
                        n.play_url.clone_from(&added.play_url);
                    }
                    if added.api_url.is_some() {
                        n.api_url.clone_from(&added.api_url);
                    }
                });
                return updated.ok_or_else(|| {
                    MutationError::rejected(
                        409,
                        "no_node",
                        format!("node '{}' is not in the cluster any more", added.id),
                    )
                });
            }
            if cluster.node(&added.id).is_some() {
                return Err(MutationError::rejected(
                    409,
                    "node_exists",
                    format!("node '{}' is already in the cluster", added.id),
                ));
            }
            nodes::insert(c, added.clone(), spelling);
            Ok(())
        },
    )
    .await;
    if let Err(e) = written {
        return refuse(StatusCode::CONFLICT, "join_refused", &describe_error(&e));
    }
    tracing::info!(node = %node.id, url = %node.url, "a node joined the cluster with a join code");
    let config = api.config().config();
    let Some(cluster) = config.cluster.as_ref() else {
        return refuse(StatusCode::CONFLICT, "no_cluster", "no cluster section");
    };
    if !rejoin {
        distribute(&api, &service, cluster, &node, spelling);
    }
    // After an automatic rotation the joiner gets the key in use, not the bootstrap secret of
    // the config.
    let key = service
        .ring()
        .filter(|_| service.key_epoch() > 0)
        .map(|r| r.current.secret);
    let policy = body
        .protocol
        .as_deref()
        .is_some_and(crate::cluster::view::supports_node_policy);
    match section_for(cluster, &node.id, key, policy) {
        Ok(section) => no_store(Json(JoinAnswer { cluster: section }).into_response()),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "secret", &e),
    }
}

/// Tells every other node about the new member `node` (they each list every node in their
/// own config). Nodes that do not answer are tried again for [`DISTRIBUTE_FOR`]. The node goes
/// without its policy (`sync`): that reaches every node in the controller's manifest, and a
/// member that is not the controller refuses a change of it.
fn distribute(
    api: &ApiState,
    service: &crate::cluster::ClusterService,
    cluster: &Cluster,
    node: &ClusterNode,
    spelling: Spelling,
) {
    let mut node = node.clone();
    node.sync = None;
    node.manage = None;
    node.node = gammity_config::model::NodeMark::default();
    let in_nodes = spelling == Spelling::Nodes;
    for other in cluster
        .nodes
        .iter()
        .filter(|n| n.id != cluster.id && n.id != node.id)
    {
        let service = service.clone();
        let api = api.clone();
        let to = other.id.clone();
        let node = node.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            loop {
                match service.add_member_at(&to, &node, in_nodes).await {
                    Ok(()) => {
                        tracing::info!(node = %to, member = %node.id, "told a node about the new member");
                        return;
                    }
                    Err(e) => {
                        if started.elapsed() >= DISTRIBUTE_FOR {
                            tracing::warn!(node = %to, member = %node.id, "could not tell a node about the new member: {e}; add it to that node's cluster.nodes by hand");
                            api.audit().event(
                                "cluster.member_distribute_failed",
                                Some(&node.id),
                                json!({ "node": to, "error": e }),
                                true,
                                None,
                            );
                            return;
                        }
                        tracing::debug!(node = %to, "member not distributed yet: {e}");
                    }
                }
                tokio::time::sleep(DISTRIBUTE_EVERY).await;
            }
        });
    }
}

/// `POST /cluster/v1/members/add` (signed by another node): add a node to this node's list.
#[derive(Debug, Serialize, Deserialize)]
pub struct MemberAdd {
    /// The new member.
    pub node: ClusterNode,
    /// The member that added it wrote it in `nodes[]`: write it there too. Left out by nodes
    /// that predate it; a node that does not know it ignores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_nodes: bool,
}

/// Applies a [`MemberAdd`] here; `Ok` also when the node is listed already.
pub(crate) async fn apply_member_add(
    api: &ApiState,
    from: &str,
    add: MemberAdd,
) -> Result<(), String> {
    let mut node = add.node;
    // A policy only comes with the controller's manifest (see `distribute`).
    node.sync = None;
    node.manage = None;
    let in_nodes = add.in_nodes;
    let detail = json!({ "node": node.id, "url": node.url, "from": from });
    let result = write_config(
        api,
        &format!("cluster:{from}"),
        "cluster.member_add",
        detail,
        move |c| {
            let Some(cluster) = c.cluster.as_ref() else {
                return Err(MutationError::rejected(
                    409,
                    "no_cluster",
                    "no cluster section",
                ));
            };
            if cluster.node(&node.id).is_none() {
                // Where the adding member wrote it, or where this node's neighbors are written.
                let spelling = if in_nodes {
                    Spelling::Nodes
                } else {
                    nodes::neighbor_spelling(c)
                };
                nodes::insert(c, node.clone(), spelling);
            }
            Ok(())
        },
    )
    .await;
    result.map_err(|e| describe_error(&e))
}

/// `POST /api/v1/cluster/join` (on the joining node B).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinBody {
    /// The join code from A.
    code: String,
    /// The base URL of this node's cluster listener as the others reach it.
    url: String,
    #[serde(default)]
    play_url: Option<String>,
    #[serde(default)]
    api_url: Option<String>,
    /// Allow pairing over plain HTTP (both sides must allow it).
    #[serde(default)]
    allow_insecure: bool,
    /// This node is a member already and joins again with a re-join code for its own id
    /// (it was away longer than the grace period of a key rotation).
    #[serde(default)]
    rejoin: bool,
}

impl std::fmt::Debug for JoinBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinBody")
            .field("code", &"***")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// What `POST /api/v1/cluster/join` answers.
#[derive(Debug, Serialize)]
pub struct Joined {
    /// This node's id in the cluster.
    pub node_id: String,
    /// Nodes in the cluster, this one included.
    pub nodes: usize,
    /// The cluster starts after a restart of gammity.
    pub restart_required: bool,
}

/// Whether `url` is a plain base URL (`http(s)://host[:port]`).
pub(crate) fn base_url_ok_pub(url: &str) -> bool {
    base_url_ok(url)
}

fn base_url_ok(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.path().trim_end_matches('/').is_empty()
            && u.query().is_none()
    })
}

/// `POST /api/v1/cluster/join`: the members are written in `cluster.nodes`.
pub(crate) async fn join(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: JoinBody = match parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match join_cluster(
        &api,
        ClusterJoin {
            code: body.code,
            url: body.url,
            play_url: body.play_url,
            api_url: body.api_url,
            allow_insecure: body.allow_insecure,
            rejoin: body.rejoin,
            spelling: Spelling::Older,
        },
    )
    .await
    {
        Ok(joined) => ok(&api, &joined),
        Err(r) => r,
    }
}

/// How this node joins a cluster with a code.
pub(crate) struct ClusterJoin {
    /// The join code from a member.
    pub code: String,
    /// The base URL of this node's cluster listener as the others reach it.
    pub url: String,
    /// Its play URL.
    pub play_url: Option<String>,
    /// Its API URL.
    pub api_url: Option<String>,
    /// Allow pairing over plain HTTP (both sides must allow it).
    pub allow_insecure: bool,
    /// This node is a member already and joins again with a re-join code for its own id.
    pub rejoin: bool,
    /// Where members this node does not list yet are written.
    pub spelling: Spelling,
}

impl std::fmt::Debug for ClusterJoin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterJoin")
            .field("code", &"***")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Uses cluster code `join.code` at its member and writes the cluster section it answers.
pub(crate) async fn join_cluster(api: &ApiState, body: ClusterJoin) -> Result<Joined, Response> {
    let config = api.config().config();
    // A member may join again (a re-join code for its own id): the case of a node that was
    // away longer than the grace period of a key rotation.
    let member_id = config.cluster.as_ref().map(|c| c.id.clone());
    if member_id.is_some() != body.rejoin {
        return Err(fail(
            StatusCode::CONFLICT,
            if body.rejoin {
                "not_member"
            } else {
                "already_member"
            },
            if body.rejoin {
                "this server is not in a cluster: join with a normal join code"
            } else {
                "this server is in a cluster already"
            },
            &[],
        ));
    }
    if !config
        .http
        .listeners
        .iter()
        .any(|l| l.roles.contains(&ListenerRole::Cluster))
    {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "no_cluster_listener",
            "this server needs a listener with the cluster role first (Settings, HTTP): the other nodes reach it there",
            &[],
        ));
    }
    if !base_url_ok(&body.url) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_url",
            "url is the base address of this server's cluster listener, for example https://10.0.0.12:8443",
            &[],
        ));
    }
    let code = read_code(&body.code, CodeKind::Cluster, body.allow_insecure)?;
    let rejoin = member_id.is_some();
    if member_id.is_some_and(|id| id != code.target) {
        return Err(fail(
            StatusCode::CONFLICT,
            "already_member",
            "this server is in a cluster already (a re-join code for this node's own id lets it join again)",
            &[],
        ));
    }
    // This node's certificate, for the member to pin (so the nodes talk over TLS even with
    // self-signed certificates).
    let own_fingerprint = listener_fingerprint(&config, &body.url, ListenerRole::Cluster)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, "no_tls_listener", &e, &[]))?;
    let request = JoinRequest {
        proof: PairProof {
            code: code.id_hex(),
            token: crate::secrets::base64url(&code.token),
        },
        node_id: code.target.clone(),
        url: body.url.trim_end_matches('/').to_owned(),
        play_url: body.play_url.filter(|s| !s.is_empty()),
        api_url: body.api_url.filter(|s| !s.is_empty()),
        fingerprint: own_fingerprint.as_ref().map(super::code::fingerprint_text),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol: Some(crate::cluster::view::PROTOCOL.to_owned()),
    };
    let answer: JoinAnswer = call_a(&code, "cluster", &request)
        .await
        .map_err(|e| e.response())?;
    let mut cluster: Cluster = serde_json::from_value(answer.cluster).map_err(|e| {
        fail(
            StatusCode::BAD_GATEWAY,
            "bad_answer",
            &format!("the other server's answer is not a cluster section: {e}"),
            &[],
        )
    })?;
    if cluster.id != code.target {
        return Err(fail(
            StatusCode::BAD_GATEWAY,
            "bad_answer",
            "the other server answered for another node id",
            &[],
        ));
    }
    // The member's certificate is the one of the code: pin it.
    if let Some(fp) = code
        .fingerprint
        .filter(|_| code.url.starts_with("https://"))
    {
        for n in &mut cluster.nodes {
            if n.url.trim_end_matches('/') == code.url && n.fingerprint.is_none() {
                n.fingerprint = Some(super::code::fingerprint_text(&fp));
            }
        }
    }
    let nodes = cluster.nodes.len();
    let node_id = cluster.id.clone();
    let detail = json!({ "node": node_id, "via": code.url, "nodes": nodes });
    let action = if rejoin {
        "cluster.rejoin"
    } else {
        "cluster.join"
    };
    let spelling = body.spelling;
    let written = write_config(api, "pairing", action, detail, move |c| {
        let mut section = cluster.clone();
        let known: Vec<String> = match &c.cluster {
            None if !rejoin => Vec::new(),
            Some(old) if rejoin && old.id == section.id => {
                // Its own TLS files and standby pair stay; the secret, the nodes and the
                // settings are the cluster's.
                section.tls.clone_from(&old.tls);
                section.standby.clone_from(&old.standby);
                keep_local_members(&mut section, old);
                old.nodes.iter().map(|n| n.id.clone()).collect()
            }
            _ => {
                return Err(MutationError::rejected(
                    409,
                    "already_member",
                    "this server is in a cluster already",
                ));
            }
        };
        // Members this node lists already stay where they are written; new ones go where
        // asked.
        let fresh: Vec<ClusterNode> = if spelling == Spelling::Nodes {
            let (keep, fresh) = std::mem::take(&mut section.nodes)
                .into_iter()
                .partition(|n| known.contains(&n.id));
            section.nodes = keep;
            fresh
        } else {
            Vec::new()
        };
        c.cluster = Some(section);
        for n in fresh {
            nodes::insert(c, n, Spelling::Nodes);
        }
        Ok(())
    })
    .await;
    match written {
        Ok(()) => {
            if rejoin {
                // Same identity: the new key applies at once (a changed cluster.secret
                // replaces the old key ring).
                if let Some(service) = api.cluster() {
                    service.reload_keys();
                }
                tracing::info!(node = %node_id, nodes, "joined the cluster again with a re-join code");
            } else {
                tracing::info!(node = %node_id, nodes, "joined a cluster with a join code; it starts after a restart");
            }
            Ok(Joined {
                node_id,
                nodes,
                restart_required: !rejoin,
            })
        }
        Err(e) => Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "join_not_written",
            &format!(
                "the other server added this node, but its cluster section cannot be written here: {}. Fix that and join again with a new code (remove node '{}' on the other server first)",
                describe_error(&e),
                code.target
            ),
            &[],
        )),
    }
}

/// `POST /api/v1/nodes/cluster` ("Start a cluster here").
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartBody {
    /// This server's node id (default: its link id, so peers keep signing to the same id).
    #[serde(default)]
    pub id: Option<String>,
    /// The base URL of this server's cluster listener as the other nodes reach it.
    pub url: String,
    /// Base URL viewers use to reach this server.
    #[serde(default)]
    pub play_url: Option<String>,
    /// Base URL of this server's dashboard and API.
    #[serde(default)]
    pub api_url: Option<String>,
    /// Its roles (default: every role but `balancer`: it keeps doing what it does).
    #[serde(default)]
    pub roles: Option<Vec<ClusterRole>>,
    /// Its zone.
    #[serde(default)]
    pub zone: Option<String>,
    /// What the cluster shares (`cluster.sync.share`; default: guide sources and transcoding
    /// profiles). An empty list shares nothing.
    #[serde(default)]
    pub share: Option<Vec<String>>,
    /// Plain `http://` between the nodes (`cluster.allow_plaintext`): private networks only.
    #[serde(default)]
    pub allow_plaintext: bool,
}

/// What a new cluster shares when the request names nothing (product owner decision 1):
/// guide sources and transcoding profiles. Access is left out on purpose: sharing accounts
/// replaces a joining server's own administrators.
pub(crate) const START_SHARE: [&str; 2] = ["epg.sources", "transcode_profiles"];

/// The roles of the first node when the request names none.
const START_ROLES: [ClusterRole; 6] = [
    ClusterRole::Controller,
    ClusterRole::Ingest,
    ClusterRole::Transcode,
    ClusterRole::Dvr,
    ClusterRole::Origin,
    ClusterRole::Deliver,
];

/// "Start a cluster here": a `cluster` section with a generated secret, and this server as its
/// first node (a `neighbor` in `nodes[]`). The cluster starts after a restart, as after a join.
pub(crate) async fn start(api: &ApiState, body: StartBody) -> Result<Joined, Response> {
    let config = api.config().config();
    if config.cluster.is_some() {
        return Err(fail(
            StatusCode::CONFLICT,
            "already_member",
            "this server is in a cluster already",
            &[],
        ));
    }
    if !config
        .http
        .listeners
        .iter()
        .any(|l| l.roles.contains(&ListenerRole::Cluster))
    {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "no_cluster_listener",
            "this server needs a listener with the cluster role first (Settings, HTTP): the other nodes reach it there",
            &[],
        ));
    }
    let url = body.url.trim().trim_end_matches('/').to_owned();
    if !base_url_ok(&url) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_url",
            "url is the base address of this server's cluster listener, for example https://10.0.0.12:8443",
            &[],
        ));
    }
    if url.starts_with("http://") && !body.allow_plaintext {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "plaintext_refused",
            "plain http:// between the nodes sends the cluster traffic readable: give the cluster listener TLS, or allow plain HTTP (allow_plaintext, trusted private network only)",
            &[],
        ));
    }
    let link_id = api.link().link_id(&config);
    let id = match body.id.filter(|s| !s.is_empty()) {
        Some(id) if !gammity_config::ids::is_valid_id(&id) => {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "bad_id",
                "a node id has lowercase letters, digits, - and _ (at most 64)",
                &[],
            ));
        }
        Some(id) => id,
        None => Some(gammity_config::ids::slug_id(&link_id))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "node-1".to_owned()),
    };
    let Some(secret) = crate::secrets::generate() else {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_randomness",
            "no random bytes available",
            &[],
        ));
    };
    let share: Vec<String> = body
        .share
        .unwrap_or_else(|| START_SHARE.iter().map(|s| (*s).to_owned()).collect());
    let mut section = json!({ "id": id, "secret": secret.as_str() });
    if !share.is_empty() {
        section["sync"] = json!({ "share": share });
    }
    if body.allow_plaintext {
        section["allow_plaintext"] = Value::Bool(true);
    }
    let section: Cluster = serde_json::from_value(section)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, "bad_request", &e.to_string(), &[]))?;
    let mut own = json!({
        "id": id,
        "url": url,
        "roles": body.roles.unwrap_or_else(|| START_ROLES.to_vec()),
    });
    for (key, value) in [
        ("play_url", body.play_url),
        ("api_url", body.api_url),
        ("zone", body.zone),
    ] {
        if let Some(v) = value.filter(|s| !s.is_empty()) {
            own[key] = Value::String(v);
        }
    }
    let own: ClusterNode = serde_json::from_value(own)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, "bad_request", &e.to_string(), &[]))?;
    // Without `link.id`, the link id becomes the cluster id: keep the one the peers sign to.
    let keep_link_id = (config.link.id.is_none() && link_id != id && !config.link.peers.is_empty())
        .then_some(link_id);
    let detail = json!({ "node": id, "url": own.url, "share": share });
    let written = write_config(api, "nodes", "cluster.start", detail, move |c| {
        if c.cluster.is_some() {
            return Err(MutationError::rejected(
                409,
                "already_member",
                "this server is in a cluster already",
            ));
        }
        if let Some(link_id) = &keep_link_id {
            c.link.id = Some(link_id.clone());
        }
        c.cluster = Some(section.clone());
        nodes::insert(c, own.clone(), Spelling::Nodes);
        Ok(())
    })
    .await;
    match written {
        Ok(()) => {
            tracing::info!(node = %id, "started a cluster here; it starts after a restart");
            Ok(Joined {
                node_id: id,
                nodes: 1,
                restart_required: true,
            })
        }
        Err(e) => Err(super::write_failed(
            api,
            &e,
            StatusCode::UNPROCESSABLE_ENTITY,
            "start_not_written",
            "the cluster section cannot be written: ",
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const SECRET: &str = "cccccccccccccccccccccccccccccccccccccccc";

    /// A cluster written in `nodes[]`, with dashboard access (an API token) on one member
    /// and one member in the older spelling.
    fn controller() -> gammity_config::Config {
        gammity_config::load_value(&json!({
            "version": 1,
            "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "cluster"] }] },
            "cluster": { "id": "a", "secret": SECRET,
                         "nodes": [{ "id": "c", "url": "https://192.0.2.3:8443",
                                     "manage": { "url": "https://192.0.2.3:8000",
                                                 "token": "MANAGETOKENMARK-c" } }] },
            "nodes": [
                { "relation": "neighbor", "id": "a", "url": "https://192.0.2.1:8443",
                  "roles": ["controller", "ingest", "deliver"] },
                { "relation": "neighbor", "id": "b", "url": "https://192.0.2.2:8443",
                  "api_url": "https://192.0.2.2:8000",
                  "manage": { "token": "MANAGETOKENMARK-b" } }
            ]
        }))
        .unwrap()
        .config
    }

    #[test]
    fn the_join_answer_carries_every_member_and_no_api_token() {
        let config = controller();
        let section = section_for(config.cluster.as_ref().unwrap(), "d", None, true).unwrap();
        let answer = serde_json::to_string(&JoinAnswer {
            cluster: section.clone(),
        })
        .unwrap();
        assert!(!answer.contains("MANAGETOKENMARK"), "{answer}");
        assert!(!answer.contains("manage"), "{answer}");
        let ids: Vec<&str> = section["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["c", "a", "b"]);
        // The joiner (also one on the previous release) reads it as its cluster section.
        let joined: Cluster = serde_json::from_value(section).unwrap();
        assert_eq!(joined.nodes.len(), 3);
        assert_eq!(joined.id, "d");
    }

    #[test]
    fn a_joiner_before_node_policy_gets_no_policy_and_old_messages_still_parse() {
        let mut config = controller();
        gammity_config::nodes::edit::<ClusterNode, _>(&mut config, "b", |n| {
            n.sync = Some(gammity_config::model::NodeSync {
                local: vec!["transcode_profiles".to_owned()],
                ..Default::default()
            });
        })
        .unwrap();
        let mut cluster = config.cluster.clone().unwrap();
        cluster.sync.get_or_insert_default().own = vec![gammity_config::model::StreamPart::Outputs];
        let with = section_for(&cluster, "d", None, true).unwrap();
        let without = section_for(&cluster, "d", None, false).unwrap();
        assert!(with["nodes"].to_string().contains("\"sync\""), "{with}");
        assert_eq!(with["sync"]["own"], json!(["outputs"]));
        assert!(
            !without["nodes"].to_string().contains("\"sync\""),
            "{without}"
        );
        assert!(without["sync"].get("own").is_none(), "{without}");
        // A member add without the spelling hint (a node of the previous release) parses, and
        // the hint is only sent when set.
        let old: MemberAdd = serde_json::from_value(json!({
            "node": { "id": "x", "url": "https://192.0.2.9:8443" }
        }))
        .unwrap();
        assert!(!old.in_nodes);
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("in_nodes")
                .is_none()
        );
        // A join request of the previous release (no protocol) parses too.
        let req: JoinRequest = serde_json::from_value(json!({
            "code": "0000000000000000", "token": "AAAA", "node_id": "x",
            "url": "https://192.0.2.9:8443", "version": "0.8.0"
        }))
        .unwrap();
        assert!(req.protocol.is_none());
    }

    #[test]
    fn a_policy_code_makes_a_valid_node_entry_or_none() {
        let scope = json!({ "roles": ["deliver"], "zone": "z1",
                            "sync": { "local": ["transcode_profiles"] }, "nodes": true });
        let n = node_entry("b", "https://192.0.2.2:8443", &scope).unwrap();
        assert_eq!(n.zone.as_deref(), Some("z1"));
        assert_eq!(n.sync.unwrap().local, ["transcode_profiles"]);
        let n = node_entry("b", "https://192.0.2.2:8443", &json!({})).unwrap();
        assert_eq!(n.roles, [ClusterRole::Deliver]);
        assert!(node_entry("b", "u", &json!({ "sync": { "nope": 1 } })).is_err());
    }

    #[test]
    fn a_rejoin_keeps_the_members_written_in_nodes_and_their_access() {
        let mut config = controller();
        let doc = gammity_config::document::canonical(&config);
        let mut draft = gammity_config::Draft::new(config.clone(), doc);
        // The answer: every member, b with another address.
        let mut section = config.cluster.clone().unwrap();
        for n in &mut section.nodes {
            n.manage = None;
            n.node = gammity_config::model::NodeMark::default();
            if n.id == "b" {
                n.url = "https://192.0.2.22:8443".to_owned();
            }
        }
        keep_local_members(&mut section, config.cluster.as_ref().unwrap());
        draft.cluster = Some(section);
        let written = draft.document().clone();
        let nodes = written["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2, "{written}");
        assert_eq!(nodes[1]["url"], "https://192.0.2.22:8443");
        assert_eq!(nodes[1]["manage"]["token"], "MANAGETOKENMARK-b");
        let old_spelling = written["cluster"]["nodes"].as_array().unwrap();
        assert_eq!(old_spelling.len(), 1);
        assert_eq!(old_spelling[0]["manage"]["token"], "MANAGETOKENMARK-c");
        config.resolve();
        assert!(draft.config().is_resolved());
    }
}
