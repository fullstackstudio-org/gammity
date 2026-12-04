//! Peering over the gammity link with a join code (task 18.6).
//!
//! - `POST /api/v1/link/join-codes` (on the publisher, A): a code for a new peer id with the
//!   grant it gets (`streams`, `share`), bound to the certificate of A's link listener at the
//!   address the other server uses.
//! - `POST /pair/v1/link` (A's link listener): A generates the peer's key (256 random bits),
//!   adds the peer and answers with the key and A's link id, over the pinned connection.
//! - `POST /api/v1/link/join` (on the subscriber, B): reads the code, makes that request and
//!   adds A as an upstream. When A's certificate is not trusted by the system (self-signed),
//!   the upstream keeps its fingerprint (`fingerprint`) and accepts only that certificate.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gammity_config::MutationError;
use gammity_config::model::{LinkPeer, LinkUpstream, ListenerRole, MirrorCeiling, NodeTake};
use gammity_config::nodes::{self, Spelling};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::cluster::{listener_fingerprint, no_store, parse};
use super::code::{CodeKind, JoinCode, fingerprint_text};
use super::{
    CodeCreated, PairProof, admit, call_a, describe_error, make_code, pending_targets, read_code,
    write_config,
};
use crate::ApiState;
use crate::router::{fail, ok};

/// `POST /api/v1/link/join-codes`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    /// The base URL of this server's link listener as the other server reaches it. Left out,
    /// `link.advertise` is used, else the address derived from the listeners.
    #[serde(default)]
    url: Option<String>,
    /// The id of the new peer (default: `peer-<n>`).
    #[serde(default)]
    peer_id: Option<String>,
    /// Which streams it may see (as `link.peers[].streams`; default `"linked"`).
    #[serde(default)]
    streams: Option<Value>,
    /// What it may read (as `link.peers[].share`; default ts, meta, epg, preview, dvr).
    #[serde(default)]
    share: Option<Value>,
    /// Lifetime of the code in seconds (60 to 86400, default 900).
    #[serde(default)]
    expires_in_s: Option<u64>,
    /// Allow pairing over a plain HTTP link listener.
    #[serde(default)]
    allow_insecure: bool,
}

/// What a link join code is made for: the request of `POST /link/join-codes` or of
/// `POST /nodes/codes` with `relation: "downstream"`.
#[derive(Debug)]
pub(crate) struct LinkCodeRequest {
    /// The base URL of this server's link listener as the other server reaches it.
    pub url: Option<String>,
    /// The id of the new peer.
    pub peer_id: Option<String>,
    /// Which streams it may see (as `link.peers[].streams`).
    pub streams: Option<Value>,
    /// What it may read (as `link.peers[].share`).
    pub share: Option<Value>,
    /// Lifetime of the code in seconds.
    pub expires_in_s: Option<u64>,
    /// Allow pairing over a plain HTTP link listener.
    pub allow_insecure: bool,
    /// Where the new peer is written when the code is used.
    pub spelling: Spelling,
}

/// `POST /api/v1/link/join-codes`: a join code for a new peer of this server (written in
/// `link.peers` when it is used).
pub(crate) async fn create_code(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: CreateBody = match parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    make_link_code(
        &api,
        LinkCodeRequest {
            url: body.url,
            peer_id: body.peer_id,
            streams: body.streams,
            share: body.share,
            expires_in_s: body.expires_in_s,
            allow_insecure: body.allow_insecure,
            spelling: Spelling::Older,
        },
    )
    .await
}

/// Whether the code's scope says the new entry is written in `nodes[]`.
pub(crate) fn scope_spelling(scope: &Value) -> Spelling {
    if scope.get("nodes").and_then(Value::as_bool) == Some(true) {
        Spelling::Nodes
    } else {
        Spelling::Older
    }
}

/// A join code for a new peer of this server, with the grant bound to it.
pub(crate) async fn make_link_code(api: &ApiState, body: LinkCodeRequest) -> Response {
    let config = api.config().config();
    if !config
        .http
        .listeners
        .iter()
        .any(|l| l.roles.contains(&ListenerRole::Link))
    {
        return fail(
            StatusCode::CONFLICT,
            "no_link_listener",
            "this server needs a listener with the link role first (Settings, HTTP): the other server pulls from it",
            &[],
        );
    }
    let Some(url) = body
        .url
        .as_deref()
        .map(ToOwned::to_owned)
        .or_else(|| crate::link::advertise::effective(&config))
        .map(|u| u.trim().trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
    else {
        return fail(
            StatusCode::BAD_REQUEST,
            "url_required",
            "give url (the base address of this server's link listener as the other server reaches it) or set link.advertise: no address could be derived from the listeners",
            &[],
        );
    };
    if !super::cluster::base_url_ok_pub(&url) {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_url",
            "url is the base address of this server's link listener as the other server reaches it, for example https://origin.example:8443",
            &[],
        );
    }
    let fingerprint = match listener_fingerprint(&config, &url, ListenerRole::Link) {
        Ok(f) => f,
        Err(e) => return fail(StatusCode::CONFLICT, "no_tls_listener", &e, &[]),
    };
    if fingerprint.is_none() && !body.allow_insecure {
        return fail(
            StatusCode::CONFLICT,
            "plaintext_listener",
            "the link listener speaks plain HTTP, so the other server cannot check whom it talks to: give it TLS, or allow insecure pairing (trusted private network only)",
            &[],
        );
    }
    let pending = pending_targets(api, CodeKind::Link);
    // Ids of who may sign to this server: peers and cluster nodes, either spelling.
    let taken: Vec<&str> = config
        .link
        .peers
        .iter()
        .map(|p| p.id.as_str())
        .chain(
            config
                .cluster
                .iter()
                .flat_map(|c| c.nodes.iter().map(|n| n.id.as_str())),
        )
        .chain(pending.iter().map(String::as_str))
        .collect();
    let target = match body.peer_id.filter(|s| !s.is_empty()) {
        Some(id) => {
            if !gammity_config::ids::is_valid_id(&id) {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_id",
                    "a peer id has lowercase letters, digits, - and _ (at most 64)",
                    &[],
                );
            }
            if taken.contains(&id.as_str()) {
                return fail(
                    StatusCode::CONFLICT,
                    "id_taken",
                    &format!("peer id '{id}' is taken (by a peer or a pending join code)"),
                    &[],
                );
            }
            id
        }
        None => gammity_config::ids::numbered_id("peer", taken.iter().copied()),
    };
    // The grant must make a valid peer entry; checked now, not when the code is used.
    let mut scope = json!({ "streams": body.streams, "share": body.share });
    if body.spelling == Spelling::Nodes {
        scope["nodes"] = Value::Bool(true);
    }
    if let Err(e) = peer_entry(&target, "x".repeat(43).as_str(), &scope) {
        return fail(StatusCode::BAD_REQUEST, "bad_grant", &e, &[]);
    }
    match make_code(
        api,
        CodeKind::Link,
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

/// The peer entry of a code: id, key and the grant of `scope`.
fn peer_entry(id: &str, key: &str, scope: &Value) -> Result<LinkPeer, String> {
    let mut v = json!({ "id": id, "key": key });
    for k in ["streams", "share"] {
        if let Some(x) = scope.get(k).filter(|x| !x.is_null()) {
            v[k] = x.clone();
        }
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// What the subscriber sends to A.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PairRequest {
    #[serde(flatten)]
    proof: PairProof,
    /// The peer id of the code (must match).
    peer_id: String,
    /// gammity version of the subscriber.
    #[serde(default)]
    version: String,
}

/// A's answer.
#[derive(Serialize, Deserialize)]
pub(crate) struct PairAnswer {
    /// The peer id at A.
    peer_id: String,
    /// The new key.
    key: String,
    /// A's link id (what requests are signed to).
    publisher: String,
}

/// `POST /pair/v1/link` on A.
pub(crate) async fn serve_pair(api: ApiState, request: Request) -> Response {
    let (entry, body, _ip) = match admit::<PairRequest>(
        &api,
        request,
        CodeKind::Link,
        |b| &b.proof,
        |b| format!("peer {}", b.peer_id),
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
    if body.peer_id != entry.target {
        return refuse(
            StatusCode::BAD_REQUEST,
            "wrong_peer",
            &format!("the code is for peer '{}'", entry.target),
        );
    }
    let Some(key) = crate::secrets::generate() else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_randomness",
            "no random bytes available",
        );
    };
    let peer = match peer_entry(&entry.target, &key, &entry.scope) {
        Ok(p) => p,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, "bad_grant", &e),
    };
    let id = peer.id.clone();
    let spelling = scope_spelling(&entry.scope);
    let written = write_config(
        &api,
        "pairing",
        "link.peer_join",
        json!({ "peer": id, "code_id": entry.id }),
        move |c| {
            if c.link.peer(&peer.id).is_some() {
                return Err(MutationError::rejected(
                    409,
                    "peer_exists",
                    format!("peer '{}' exists already", peer.id),
                ));
            }
            nodes::insert(c, peer.clone(), spelling);
            Ok(())
        },
    )
    .await;
    if let Err(e) = written {
        if super::is_not_controller(&e) {
            return refuse(
                StatusCode::CONFLICT,
                "not_controller",
                "this server is not the cluster controller, which keeps the shared link peers: make the code on the controller",
            );
        }
        return refuse(StatusCode::CONFLICT, "pair_refused", &describe_error(&e));
    }
    tracing::info!(peer = %id, "a link peer paired with a join code");
    let config = api.config().config();
    no_store(
        Json(PairAnswer {
            peer_id: id,
            key: key.to_string(),
            publisher: api.link().link_id(&config),
        })
        .into_response(),
    )
}

/// `POST /api/v1/link/join` (on the subscriber B).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinBody {
    /// The join code from A.
    code: String,
    /// The id of the new upstream (default: A's link id, else `upstream-<n>`).
    #[serde(default)]
    upstream_id: Option<String>,
    /// Allow pairing over plain HTTP (both sides must allow it).
    #[serde(default)]
    allow_insecure: bool,
}

impl std::fmt::Debug for JoinBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinBody")
            .field("code", &"***")
            .field("upstream_id", &self.upstream_id)
            .finish_non_exhaustive()
    }
}

/// What `POST /api/v1/link/join` answers.
#[derive(Debug, Serialize)]
pub struct LinkJoined {
    /// The new upstream's id.
    pub upstream_id: String,
    /// This server's peer id at the upstream.
    pub peer_id: String,
    /// The upstream's link id.
    pub publisher: String,
    /// The upstream's certificate is pinned by its fingerprint (it is not trusted by the
    /// system).
    pub pinned: bool,
}

/// `POST /api/v1/link/join`: the upstream is written in `link.upstreams`.
pub(crate) async fn join(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: JoinBody = match parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let code = match read_code(&body.code, CodeKind::Link, body.allow_insecure) {
        Ok(c) => c,
        Err(r) => return r,
    };
    match join_link(
        &api,
        &code,
        LinkJoin {
            upstream_id: body.upstream_id,
            take: None,
            mirror: None,
            spelling: Spelling::Older,
        },
    )
    .await
    {
        Ok(joined) => ok(&api, &joined),
        Err(r) => r,
    }
}

/// How the subscriber writes the upstream of a link code.
#[derive(Debug)]
pub(crate) struct LinkJoin {
    /// The id of the new upstream (default: A's link id, else `upstream-<n>`).
    pub upstream_id: Option<String>,
    /// Channels taken from it by themselves (`take` of an upstream node).
    pub take: Option<NodeTake>,
    /// The most the channels take over from it (`mirror` of an upstream node).
    pub mirror: Option<MirrorCeiling>,
    /// Where the upstream is written.
    pub spelling: Spelling,
}

/// Uses link code `code` at its publisher A and writes A as an upstream of this server.
pub(crate) async fn join_link(
    api: &ApiState,
    code: &JoinCode,
    join: LinkJoin,
) -> Result<LinkJoined, Response> {
    let config = api.config().config();
    // Ids `from` can name: upstreams, cluster nodes and groups, either spelling.
    let taken = |config: &gammity_config::model::Config, id: &str| {
        config.link.upstream(id).is_some()
            || config
                .cluster
                .as_ref()
                .is_some_and(|c| c.node(id).is_some() || c.groups.iter().any(|g| g.id == id))
    };
    if let Some(id) = join.upstream_id.as_deref().filter(|s| !s.is_empty()) {
        if !gammity_config::ids::is_valid_id(id) {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "bad_id",
                "an upstream id has lowercase letters, digits, - and _ (at most 64)",
                &[],
            ));
        }
        if taken(&config, id) {
            return Err(fail(
                StatusCode::CONFLICT,
                "id_taken",
                &format!("upstream '{id}' exists already"),
                &[],
            ));
        }
    }
    let request = PairRequest {
        proof: PairProof {
            code: code.id_hex(),
            token: crate::secrets::base64url(&code.token),
        },
        peer_id: code.target.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let answer: PairAnswer = call_a(code, "link", &request)
        .await
        .map_err(|e| e.response())?;
    let config = api.config().config();
    let upstream_id = match join.upstream_id.filter(|s| !s.is_empty()) {
        Some(id) => id,
        None => {
            let slug = gammity_config::ids::slug_id(&answer.publisher);
            if !slug.is_empty() && !taken(&config, &slug) {
                slug
            } else {
                gammity_config::ids::numbered_id(
                    "upstream",
                    config.link.upstreams.iter().map(|u| u.id.as_str()).chain(
                        config
                            .cluster
                            .iter()
                            .flat_map(|c| c.nodes.iter().map(|n| n.id.as_str())),
                    ),
                )
            }
        }
    };
    let https = code.url.starts_with("https://");
    let pinned = match code.fingerprint {
        Some(fp) if https && !super::pin::trusted_by_system(&code.url).await => {
            Some(fingerprint_text(&fp))
        }
        _ => None,
    };
    let mut entry = json!({
        "id": upstream_id,
        "url": code.url,
        "peer": answer.peer_id,
        "key": answer.key,
    });
    if answer.publisher != upstream_id {
        entry["publisher"] = Value::String(answer.publisher.clone());
    }
    if !https {
        entry["allow_plaintext"] = Value::Bool(true);
    }
    if let Some(fp) = &pinned {
        entry["fingerprint"] = Value::String(fp.clone());
    }
    let mut upstream: LinkUpstream = match serde_json::from_value(entry) {
        Ok(u) => u,
        Err(e) => {
            return Err(fail(
                StatusCode::BAD_GATEWAY,
                "bad_answer",
                &e.to_string(),
                &[],
            ));
        }
    };
    upstream.take = join.take;
    if let Some(mirror) = join.mirror {
        upstream.mirror = mirror;
    }
    let id = upstream.id.clone();
    let spelling = join.spelling;
    let detail = json!({ "upstream": id, "via": code.url, "pinned": pinned.is_some() });
    let written = write_config(api, "pairing", "link.join", detail, move |c| {
        if c.link.upstream(&upstream.id).is_some() {
            return Err(MutationError::rejected(
                409,
                "id_taken",
                format!("upstream '{}' exists already", upstream.id),
            ));
        }
        nodes::insert(c, upstream.clone(), spelling);
        Ok(())
    })
    .await;
    match written {
        Ok(()) => Ok(LinkJoined {
            upstream_id: id,
            peer_id: answer.peer_id,
            publisher: answer.publisher,
            pinned: pinned.is_some(),
        }),
        Err(e) => Err(super::write_failed(
            api,
            &e,
            StatusCode::UNPROCESSABLE_ENTITY,
            "join_not_written",
            &format!(
                "the other server added this server as peer '{}', but the upstream cannot be written here: ",
                code.target
            ),
        )),
    }
}
