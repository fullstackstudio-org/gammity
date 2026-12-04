//! Pairing with a one-time join code instead of copying secrets (task 18.6).
//!
//! **On node A** an administrator makes a join code ("Add node" on the Cluster page, "Add
//! peer" on the Link page): a random token, A's address, the SHA-256 fingerprint of the
//! certificate A's listener presents, an expiry (15 minutes by default) and the id the new
//! side gets ([`code`]). A keeps only the token's hash, single use and revocable
//! ([`store`]); making, using, refusing and revoking a code are audit-logged, and a code is
//! never logged.
//!
//! **On node B** an administrator pastes the code ("Join a cluster", "Join with code"). B
//! connects to A over TLS and accepts only the certificate of the fingerprint ([`pin`]), sends
//! the token and its own details, and A checks the code: right token, not expired, not used,
//! not revoked, the right kind. Then:
//!
//! - **cluster** ([`cluster`]): A adds B to `cluster.nodes`, tells the other nodes (over the
//!   signed cluster transport), and answers B with B's cluster section: the cluster secret,
//!   the node list, the groups and the settings. B writes it and starts as a member after a
//!   restart (the cluster identity is fixed at start-up).
//! - **link** ([`link`]): A generates a new key, adds B as a peer with the grant chosen when
//!   the code was made, and answers B with the key; B adds A as an upstream.
//!
//! Both sides write through the normal config write path (a config version and an audit
//! record each). Where a new entry goes depends on the route: the Nodes routes
//! (`POST /nodes/codes`, `/nodes/join`, `/nodes/cluster`) write it in `nodes[]` on every side
//! (a code made there carries `"nodes": true` in its scope, and a cluster member told about the
//! new node gets the same hint); the older routes keep writing the older spelling. Changes of
//! an existing entry (a rotated key, a re-join) are made where it is written
//! (`gammity_config::nodes::edit`). A plain HTTP listener has no certificate to pin: pairing over it is refused
//! unless *both* sides explicitly allow it (`allow_insecure`), because the code and the secret
//! then cross the network readable to anyone on the path.
//!
//! The unauthenticated routes under `/pair/v1/` ([`peer_router`]) live on listeners with the
//! `cluster` role (cluster joins) and the `link` role (link peering). Wrong codes count
//! towards a lockout per address and globally ([`limit`]); every refusal is answered the same
//! way (`403 invalid_code`) and the precise reason only goes to the audit log.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

pub mod cluster;
pub mod code;
pub mod limit;
pub mod link;
pub mod pin;
pub mod store;

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use gammity_config::model::Config;
use gammity_config::{MutationError, MutationMeta, VersionSource};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ApiState;
use code::{CodeKind, JoinCode};
use store::{CodeEntry, CodeState, CodeStore, RedeemError};

/// The prefix of the pairing routes.
pub const PREFIX: &str = "/pair/v1";
/// Default lifetime of a join code.
pub const DEFAULT_EXPIRES_S: u64 = 900;
/// Shortest lifetime.
pub const MIN_EXPIRES_S: u64 = 60;
/// Longest lifetime.
pub const MAX_EXPIRES_S: u64 = 86_400;
/// Largest pairing request.
const BODY_LIMIT: usize = 16 * 1024;

/// The pairing state of this node: the join codes and the lockout.
#[derive(Debug)]
pub struct Pairing {
    store: OnceLock<CodeStore>,
    lockout: limit::Lockout,
}

impl Default for Pairing {
    fn default() -> Self {
        Self::new()
    }
}

impl Pairing {
    /// A fresh state; the code store is opened on first use (it needs the data directory).
    #[must_use]
    pub fn new() -> Self {
        Self {
            store: OnceLock::new(),
            lockout: limit::Lockout::new(Instant::now()),
        }
    }

    /// The join codes of this node, in `<data_dir>/pairing/`.
    pub fn store(&self, api: &ApiState) -> &CodeStore {
        self.store.get_or_init(|| {
            let config = api.config().config();
            let dir = gammity_config::history::data_dir(&config, api.config().path());
            CodeStore::open(&dir.join("pairing"))
        })
    }

    /// The lockout of the pairing routes.
    #[must_use]
    pub fn lockout(&self) -> &limit::Lockout {
        &self.lockout
    }
}

/// Unix milliseconds now.
#[must_use]
pub fn now_ms() -> u64 {
    crate::peer::auth::now_ms()
}

/// A new code of `kind` for `target`, stored on this node; the text is returned once.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn make_code(
    api: &ApiState,
    kind: CodeKind,
    target: &str,
    url: &str,
    fingerprint: Option<[u8; 32]>,
    expires_s: u64,
    allow_insecure: bool,
    scope: Value,
) -> Result<(JoinCode, CodeEntry), String> {
    let random = crate::secrets::random_bytes(code::ID_BYTES + code::TOKEN_BYTES)
        .ok_or("no random bytes available")?;
    let mut id = [0u8; code::ID_BYTES];
    id.copy_from_slice(&random[..code::ID_BYTES]);
    let mut token = [0u8; code::TOKEN_BYTES];
    token.copy_from_slice(&random[code::ID_BYTES..]);
    let now = now_ms();
    let expires_s = expires_s.clamp(MIN_EXPIRES_S, MAX_EXPIRES_S);
    let code = JoinCode {
        kind,
        id,
        token,
        expires_s: now / 1000 + expires_s,
        fingerprint,
        target: target.to_owned(),
        url: url.trim_end_matches('/').to_owned(),
    };
    let entry = CodeEntry {
        id: code.id_hex(),
        kind,
        target: target.to_owned(),
        token_hash: crate::auth::crypto::sha256_hex(&token),
        created_ms: now,
        expires_ms: code.expires_s * 1000,
        created_by: crate::routes::mutate::actor_label(),
        allow_insecure,
        scope,
        state: CodeState::Pending,
        closed_ms: None,
        note: None,
        failures: 0,
    };
    {
        let (api2, stored) = (api.clone(), entry.clone());
        tokio::task::spawn_blocking(move || api2.pairing().store(&api2).add(stored, now))
            .await
            .map_err(|_| "the code could not be stored".to_owned())??;
    }
    api.audit().event(
        "pairing.code_create",
        Some(target),
        json!({
            "kind": kind.as_str(),
            "code_id": entry.id,
            "expires_ms": entry.expires_ms,
            "insecure": fingerprint.is_none(),
        }),
        false,
        None,
    );
    Ok((code, entry))
}

/// The ids pending codes of `kind` will give (not to be handed out twice).
pub(crate) fn pending_targets(api: &ApiState, kind: CodeKind) -> Vec<String> {
    let now = now_ms();
    api.pairing()
        .store(api)
        .list(now)
        .into_iter()
        .filter(|c| c.kind == kind && c.state == CodeState::Pending)
        .map(|c| c.target)
        .collect()
}

/// The answer of `POST /api/v1/{cluster,link}/join-codes`.
#[derive(Debug, Serialize)]
pub struct CodeCreated {
    /// The join code, shown once.
    pub code: String,
    /// The code id (to revoke it).
    pub id: String,
    /// What it pairs.
    pub kind: CodeKind,
    /// The node id or peer id the joining side gets.
    pub target: String,
    /// Unix ms of expiry.
    pub expires_ms: u64,
    /// The address the joining side contacts.
    pub url: String,
    /// The certificate fingerprint the joining side insists on (`AA:BB:...`); `null` for a
    /// plain HTTP listener.
    pub fingerprint: Option<String>,
}

impl CodeCreated {
    pub(crate) fn of(code: &JoinCode) -> Self {
        Self {
            code: code.encode(),
            id: code.id_hex(),
            kind: code.kind,
            target: code.target.clone(),
            expires_ms: code.expires_s * 1000,
            url: code.url.clone(),
            fingerprint: code.fingerprint.as_ref().map(code::fingerprint_text),
        }
    }
}

/// A code as `GET /api/v1/pairing/codes` lists it (no token, no hash).
#[derive(Debug, Serialize)]
pub struct CodeView {
    /// The code id.
    pub id: String,
    /// What it pairs.
    pub kind: CodeKind,
    /// The node id or peer id the joining side gets.
    pub target: String,
    /// `pending`, `used`, `revoked` or `expired`.
    pub state: CodeState,
    /// Unix ms.
    pub created_ms: u64,
    /// Unix ms.
    pub expires_ms: u64,
    /// Who made it.
    pub created_by: Option<String>,
    /// Unix ms of use or revocation.
    pub closed_ms: Option<u64>,
    /// Who used it, or why it was revoked.
    pub note: Option<String>,
    /// Plain HTTP pairing allowed.
    pub insecure: bool,
}

impl From<CodeEntry> for CodeView {
    fn from(c: CodeEntry) -> Self {
        Self {
            id: c.id,
            kind: c.kind,
            target: c.target,
            state: c.state,
            created_ms: c.created_ms,
            expires_ms: c.expires_ms,
            created_by: c.created_by,
            closed_ms: c.closed_ms,
            note: c.note,
            insecure: c.allow_insecure,
        }
    }
}

// ---- writing the config ------------------------------------------------------------------

/// Writes a change of this node's config made by pairing or a rotation: on the running
/// revision (tried again when another change came first), as a config version, and recorded
/// in the audit log: for the current request when there is one (with `action`), else as
/// `system` with `name`. The closure may run more than once.
pub(crate) async fn write_config<F>(
    api: &ApiState,
    name: &str,
    action: &str,
    detail: Value,
    mutate: F,
) -> Result<(), MutationError>
where
    F: Fn(&mut Config) -> Result<(), MutationError> + Send + Sync + 'static,
{
    let mutate = Arc::new(mutate);
    let request = crate::audit::context::current();
    for _ in 0..5 {
        let store = api.config().clone();
        let revision = store.revision();
        let tag = gammity_config::SharedTag::default();
        let meta = MutationMeta {
            actor: crate::routes::mutate::actor_label().or_else(|| Some(name.to_owned())),
            source: VersionSource::Api,
            shared: tag.clone(),
        };
        let f = Arc::clone(&mutate);
        let cluster = api.cluster().cloned();
        let gate_cluster = cluster.clone();
        let gate_actor = meta.actor.clone();
        let committed: Arc<std::sync::Mutex<Option<crate::cluster::shared_store::SharedRev>>> =
            Arc::default();
        let gate_committed = Arc::clone(&committed);
        let result = tokio::task::spawn_blocking(move || {
            // The same gate as every API change (task 15.3): a change of shared parts is
            // refused on a node that is not the controller (`not_controller`), and committed
            // as a shared revision on the controller.
            store.apply_mutation_as(&meta, revision.as_str(), |c| {
                let Some(cluster) = gate_cluster else {
                    return f(c);
                };
                let before = c.clone();
                let prepared = cluster.shared().prepare(&cluster, c)?;
                f(c)?;
                if let Some(rev) = cluster.shared_gate(&before, c, gate_actor, &prepared)? {
                    tag.set(rev.to_string());
                    *gate_committed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rev);
                }
                Ok(())
            })
        })
        .await
        .map_err(|_| MutationError::Io("the change could not be carried out".to_owned()))?;
        let committed = committed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match result {
            Ok(applied) => {
                if let (Some(c), Some(rev)) = (&cluster, committed) {
                    c.shared().mark_applied(rev, applied.revision.clone());
                }
                if Arc::ptr_eq(&applied.before, &applied.after) {
                    return Ok(());
                }
                if let Some(r) = &request {
                    let mut hint = r.hint();
                    hint.action.get_or_insert_with(|| action.to_owned());
                    hint.detail.get_or_insert(detail);
                    r.set_hint(hint);
                    api.audit().config_change(
                        Some(r),
                        applied.before,
                        applied.after,
                        applied.base.short(),
                        applied.revision.short(),
                    );
                } else {
                    api.audit().system_change(
                        name,
                        action,
                        detail,
                        applied.before,
                        applied.after,
                        applied.base.short(),
                        applied.revision.short(),
                    );
                }
                return Ok(());
            }
            // Committed cluster-wide already: the controller applies it itself; never again.
            Err(e) if committed.is_some() => {
                tracing::error!("a change committed cluster-wide could not be written here: {e:?}");
                return Ok(());
            }
            Err(MutationError::Conflict { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    Err(MutationError::rejected(
        409,
        "busy",
        "the config kept changing; try again",
    ))
}

/// Whether `e` says the change touches shared config and this node is not the controller.
#[must_use]
pub fn is_not_controller(e: &MutationError) -> bool {
    matches!(e, MutationError::Rejected { code, .. } if code == "not_controller")
}

/// The API answer of a failed write: `409 not_controller` naming the controller, else
/// `status code` with the message.
pub(crate) fn write_failed(
    api: &ApiState,
    e: &MutationError,
    status: StatusCode,
    code: &str,
    prefix: &str,
) -> Response {
    if is_not_controller(e) {
        return crate::routes::mutate::not_controller_response(
            api,
            &format!(
                "{prefix}this part of the config is shared in the cluster: do this on the controller"
            ),
        );
    }
    crate::router::fail(status, code, &format!("{prefix}{}", describe_error(e)), &[])
}

/// A mutation error as one line for people.
#[must_use]
pub fn describe_error(e: &MutationError) -> String {
    match e {
        MutationError::Invalid(problems) => problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "),
        MutationError::Rejected { message, .. } => message.clone(),
        MutationError::ReadOnly => "the config file is read-only".to_owned(),
        MutationError::Conflict { .. } => "the config changed meanwhile".to_owned(),
        MutationError::Io(e) => e.clone(),
    }
}

// ---- the routes under /pair/v1 ---------------------------------------------------------

/// The roles of the listener a pairing request came in on.
#[derive(Debug, Clone, Copy)]
pub struct PairListener {
    /// The listener has the `cluster` role: cluster joins are answered.
    pub cluster: bool,
    /// The listener has the `link` role: link peering is answered.
    pub link: bool,
}

/// The router of `/pair/v1/` for a listener with the `cluster` and/or `link` role.
pub fn peer_router(api: ApiState, listener: PairListener) -> Router {
    let routes: Router<ApiState> = Router::new()
        .route("/hello", get(hello))
        .route("/cluster", post(pair_cluster))
        .route("/link", post(pair_link))
        .fallback(|| async { refusal(StatusCode::NOT_FOUND, "not_found", "unknown path") })
        .layer(Extension(listener))
        .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT));
    Router::new().nest(PREFIX, routes.with_state(api))
}

fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    let mut r = (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": message } })),
    )
        .into_response();
    r.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    r
}

/// `GET /pair/v1/hello`: that pairing is spoken here (nothing else).
async fn hello() -> Response {
    Json(json!({ "ok": true, "protocol": 1 })).into_response()
}

/// What every pairing request carries.
#[derive(Serialize, Deserialize)]
pub struct PairProof {
    /// The code id (16 hex characters).
    pub code: String,
    /// The token, URL-safe base64.
    pub token: String,
}

impl std::fmt::Debug for PairProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairProof")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

/// The real client of a request: the TCP peer, or the forwarded client when the peer is in
/// `http.trusted_proxies` (as for the play routes).
fn client_ip(api: &ApiState, request: &Request) -> Option<IpAddr> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    api.auth().client_ip(peer, request.headers())
}

fn too_many(code: &str, message: &str, wait: std::time::Duration) -> Response {
    let mut r = refusal(StatusCode::TOO_MANY_REQUESTS, code, message);
    if let Ok(v) = axum::http::HeaderValue::from_str(&wait.as_secs().max(1).to_string()) {
        r.headers_mut().insert(axum::http::header::RETRY_AFTER, v);
    }
    r
}

/// Checks the limits, reads the body, redeems the code. On success: the code entry and the
/// body; on failure the ready answer.
pub(crate) async fn admit<T: serde::de::DeserializeOwned>(
    api: &ApiState,
    request: Request,
    kind: CodeKind,
    proof: impl Fn(&T) -> &PairProof,
    who: impl Fn(&T) -> String,
) -> Result<(CodeEntry, T, Option<IpAddr>), Response> {
    let ip = client_ip(api, &request);
    let tls = request
        .extensions()
        .get::<crate::tls::ListenerTls>()
        .is_some();
    let lockout = api.pairing().lockout();
    if let Err(wait) = lockout.check(ip, Instant::now()) {
        return Err(too_many(
            "locked_out",
            "too many wrong join codes from this address: try again later",
            wait,
        ));
    }
    let body = axum::body::to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| {
            refusal(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "the request is too large",
            )
        })?;
    let parsed: T = serde_json::from_slice(&body).map_err(|_| {
        refusal(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "malformed pairing request",
        )
    })?;
    // A request that names a pending code is never limited globally (three wrong tokens
    // revoke that code); everything else shares one bucket.
    if !api
        .pairing()
        .store(api)
        .is_pending(&proof(&parsed).code, now_ms())
        && let Err(wait) = lockout.take_unknown(Instant::now())
    {
        return Err(too_many(
            "rate_limited",
            "too many pairing requests with unknown codes: try again shortly",
            wait,
        ));
    }
    let p = proof(&parsed);
    let token = crate::secrets::base64url_decode(&p.token).unwrap_or_default();
    let now = now_ms();
    let who_text = format!(
        "{} ({})",
        ip.map_or_else(|| "?".to_owned(), |i| i.to_string()),
        who(&parsed)
    );
    let result = {
        let (api2, id, who2) = (api.clone(), p.code.clone(), who_text.clone());
        tokio::task::spawn_blocking(move || {
            api2.pairing()
                .store(&api2)
                .redeem(&id, &token, kind, &who2, now)
        })
        .await
        .unwrap_or(Err(RedeemError::Io))
    };
    let refused = |reason: &str| {
        lockout.fail(ip, Instant::now());
        api.audit().event(
            "pairing.refused",
            None,
            json!({ "kind": kind.as_str(), "code_id": p.code.chars().take(32).collect::<String>(), "reason": reason }),
            true,
            ip,
        );
        tracing::warn!(client = ?ip, kind = kind.as_str(), reason, "refused a pairing request");
        refusal(
            StatusCode::FORBIDDEN,
            "invalid_code",
            "the join code is not valid (wrong, expired, already used or revoked): make a new one",
        )
    };
    let entry = match result {
        Ok(e) => e,
        Err(RedeemError::Io) => {
            return Err(refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the join code cannot be marked used on this node: try again",
            ));
        }
        Err(e) => return Err(refused(e.as_str())),
    };
    if !tls && !entry.allow_insecure {
        // A code for a TLS listener, presented over plain HTTP: someone else is listening.
        return Err(refused("plaintext"));
    }
    api.audit().event(
        "pairing.code_used",
        Some(&entry.target),
        json!({ "kind": kind.as_str(), "code_id": entry.id, "by": who_text }),
        false,
        ip,
    );
    Ok((entry, parsed, ip))
}

async fn pair_cluster(
    State(api): State<ApiState>,
    Extension(listener): Extension<PairListener>,
    request: Request,
) -> Response {
    if !listener.cluster {
        return refusal(StatusCode::NOT_FOUND, "not_found", "unknown path");
    }
    cluster::serve_join(api, request).await
}

async fn pair_link(
    State(api): State<ApiState>,
    Extension(listener): Extension<PairListener>,
    request: Request,
) -> Response {
    if !listener.link {
        return refusal(StatusCode::NOT_FOUND, "not_found", "unknown path");
    }
    link::serve_pair(api, request).await
}

// ---- the joining side ------------------------------------------------------------------

/// Why B's request to A failed, for the API answer of B.
#[derive(Debug)]
pub(crate) enum CallError {
    /// A's certificate is not the one of the code.
    Fingerprint,
    /// A could not be reached.
    Unreachable(String),
    /// A refused (status, code, message from A: trusted, the connection is pinned).
    Refused(u16, String, String),
}

impl CallError {
    pub(crate) fn response(&self) -> Response {
        match self {
            Self::Fingerprint => crate::router::fail(
                StatusCode::BAD_GATEWAY,
                "fingerprint_mismatch",
                "the other server presented another certificate than the join code names: nothing was sent. Check the address, or make a new code on the other server",
                &[],
            ),
            Self::Unreachable(e) => crate::router::fail(
                StatusCode::BAD_GATEWAY,
                "unreachable",
                &format!("the other server cannot be reached: {e}"),
                &[],
            ),
            Self::Refused(status, code, message) => crate::router::fail(
                if *status == 403 {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::BAD_GATEWAY
                },
                code,
                &format!("the other server refused: {message}"),
                &[],
            ),
        }
    }
}

/// Posts `body` to `<code.url>/pair/v1/<route>` over the pinned connection and reads the JSON
/// answer.
pub(crate) async fn call_a<B: Serialize, T: serde::de::DeserializeOwned>(
    code: &JoinCode,
    route: &str,
    body: &B,
) -> Result<T, CallError> {
    let client = pin::client(code.fingerprint, std::time::Duration::from_secs(20))
        .map_err(CallError::Unreachable)?;
    let url = format!("{}{PREFIX}/{route}", code.url);
    let payload = serde_json::to_vec(body)
        .map_err(|e| CallError::Unreachable(format!("cannot encode the request: {e}")))?;
    let response = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(payload)
        .send()
        .await
        .map_err(|e| {
            let mut text = String::new();
            let mut source: Option<&dyn std::error::Error> = Some(&e);
            while let Some(s) = source {
                text.push_str(&s.to_string());
                text.push(' ');
                source = s.source();
            }
            if text.contains("fingerprint of the join code") {
                CallError::Fingerprint
            } else {
                CallError::Unreachable(e.without_url().to_string())
            }
        })?;
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| CallError::Unreachable(e.without_url().to_string()))?;
    if bytes.len() > 1024 * 1024 {
        return Err(CallError::Unreachable("the answer is too large".to_owned()));
    }
    if !(200..300).contains(&status) {
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let code = v["error"]["code"].as_str().unwrap_or("refused");
        let message = v["error"]["message"].as_str().unwrap_or("no reason given");
        return Err(CallError::Refused(
            status,
            code.chars().take(64).collect(),
            message.chars().take(500).collect(),
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| CallError::Unreachable(format!("unexpected answer: {e}")))
}

/// Reads a join code from an API body for `kind`, checking the expiry with this side's clock
/// and the transport: a code without fingerprint needs `allow_insecure` here too.
pub(crate) fn read_code(
    text: &str,
    kind: CodeKind,
    allow_insecure: bool,
) -> Result<JoinCode, Response> {
    let code = JoinCode::decode(text).map_err(|e| {
        crate::router::fail(StatusCode::BAD_REQUEST, "bad_code", &e.to_string(), &[])
    })?;
    if code.kind != kind {
        let message = match code.kind {
            CodeKind::Cluster => "this is a code to join a cluster: use it on the Cluster page",
            CodeKind::Link => "this is a code for the gammity link: use it on the Link page",
        };
        return Err(crate::router::fail(
            StatusCode::BAD_REQUEST,
            "wrong_kind",
            message,
            &[],
        ));
    }
    if code.expires_s * 1000 <= now_ms() {
        return Err(crate::router::fail(
            StatusCode::BAD_REQUEST,
            "expired",
            "the join code has expired: make a new one on the other server",
            &[],
        ));
    }
    let https = code.url.starts_with("https://");
    if (code.fingerprint.is_none() || !https) && !allow_insecure {
        return Err(crate::router::fail(
            StatusCode::BAD_REQUEST,
            "insecure_refused",
            "the other server offers pairing over plain HTTP only: the code and the secret would cross the network readable. Allow insecure pairing on this side too only on a trusted private network",
            &[],
        ));
    }
    Ok(code)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn code(expires_s: u64, url: &str, fingerprint: Option<[u8; 32]>) -> String {
        JoinCode {
            kind: CodeKind::Link,
            id: [1; code::ID_BYTES],
            token: [2; code::TOKEN_BYTES],
            expires_s,
            fingerprint,
            target: "peer-1".to_owned(),
            url: url.to_owned(),
        }
        .encode()
    }

    #[test]
    fn the_joining_side_checks_expiry_kind_and_transport() {
        let later = now_ms() / 1000 + 600;
        let ok = code(later, "https://a.example:8443", Some([7; 32]));
        assert!(read_code(&ok, CodeKind::Link, false).is_ok());
        let expired = code(now_ms() / 1000 - 1, "https://a.example:8443", Some([7; 32]));
        let r = read_code(&expired, CodeKind::Link, false).unwrap_err();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            read_code(&ok, CodeKind::Cluster, false)
                .unwrap_err()
                .status(),
            StatusCode::BAD_REQUEST
        );
        let plain = code(later, "http://a.example:8080", None);
        assert!(read_code(&plain, CodeKind::Link, false).is_err());
        assert!(read_code(&plain, CodeKind::Link, true).is_ok());
        assert!(read_code("gmj1-garbage", CodeKind::Link, true).is_err());
    }
}
