//! Generated secrets, API tokens, join codes and rotations (task 18.6): the routes with which
//! nobody types or copies a shared secret.
//!
//! - `POST /secrets/generate`: a new random secret for a form field (`token`, `hex16`, `hex8`,
//!   `hex6`). Nothing is stored; the answer is not cached and not audit-logged.
//! - `POST /tokens`: a new API token; the server makes it, stores only its hash in
//!   `api_tokens` and answers the token once.
//! - `GET /pairing/codes`, `DELETE /pairing/codes/{id}`: the join codes of this node.
//! - `POST /cluster/secret/rotate`, `GET /cluster/secret/rotation`,
//!   `POST /cluster/secret/rotation/force`, `DELETE /cluster/secret/rotation`: the rotation of
//!   the cluster secret ([`crate::cluster::rotation`]).
//! - `POST /link/peers/{id}/rotate`, `POST /link/upstreams/{id}/rotate`: the rotation of a
//!   link key ([`crate::link::rotation`]).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::MutationError;
use gammity_config::model::{ApiToken, Role};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ApiState;
use crate::pairing::cluster::{no_store, parse};
use crate::pairing::{CodeView, now_ms};
use crate::router::{fail, ok};
use crate::routes::mutate;
use crate::secrets::SecretFormat;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateBody {
    #[serde(default)]
    format: SecretFormat,
}

/// `POST /secrets/generate`.
pub(crate) async fn generate(State(api): State<ApiState>, body: Bytes) -> Response {
    let body: GenerateBody = match parse(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match body.format.generate() {
        Some(secret) => no_store(ok(&api, &json!({ "secret": secret.as_str() }))),
        None => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_randomness",
            "no random bytes available",
            &[],
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    #[serde(default)]
    name: Option<String>,
    role: Role,
}

/// What `POST /tokens` answers.
#[derive(Debug, Serialize)]
struct TokenCreated {
    name: String,
    role: Role,
    /// The token, shown once: only its hash is stored.
    token: String,
}

/// `POST /tokens`: a new API token made by the server.
pub(crate) async fn create_token(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut value = match mutate::json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revision = match mutate::revision_of(&headers, Some(&mut value)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let body: TokenBody = match serde_json::from_value(value) {
        Ok(b) => b,
        Err(e) => return fail(StatusCode::BAD_REQUEST, "bad_request", &e.to_string(), &[]),
    };
    let config = api.config().config();
    let name = match body.name.filter(|n| !n.is_empty()) {
        Some(n) => n,
        None => gammity_config::ids::numbered_id(
            "token",
            config.api_tokens.iter().map(|t| t.name.as_str()),
        ),
    };
    if name.len() > 128 {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "the token name must have 1 to 128 characters",
            &[],
        );
    }
    let Some((token, token_hash)) = crate::auth::new_api_token() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_randomness",
            "no random bytes available",
            &[],
        );
    };
    let role = body.role;
    let created = TokenCreated {
        name: name.clone(),
        role,
        token,
    };
    no_store(
        mutate::run(
            &api,
            revision,
            move |c| {
                if c.api_tokens.iter().any(|t| t.name == name) {
                    return Err(MutationError::rejected(
                        409,
                        "token_exists",
                        format!("a token named '{name}' exists already"),
                    ));
                }
                c.api_tokens.push(ApiToken {
                    name,
                    token_hash,
                    role,
                });
                Ok(())
            },
            move |_| created,
        )
        .await,
    )
}

/// `GET /pairing/codes`.
pub(crate) async fn codes(State(api): State<ApiState>) -> Response {
    let list: Vec<CodeView> = api
        .pairing()
        .store(&api)
        .list(now_ms())
        .into_iter()
        .map(CodeView::from)
        .collect();
    ok(&api, &list)
}

/// `DELETE /pairing/codes/{id}`.
pub(crate) async fn revoke_code(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let who = mutate::actor_label().unwrap_or_else(|| "admin".to_owned());
    let (api2, id2) = (api.clone(), id.clone());
    let revoked = tokio::task::spawn_blocking(move || {
        api2.pairing()
            .store(&api2)
            .revoke(&id2, &format!("revoked by {who}"), now_ms())
    })
    .await
    .unwrap_or_else(|_| Err("the code could not be revoked".to_owned()));
    match revoked {
        Ok(true) => ok(&api, &json!({ "id": id, "state": "revoked" })),
        Ok(false) => fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "no pending join code with this id",
            &[],
        ),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, "not_stored", &e, &[]),
    }
}

fn no_cluster() -> Response {
    fail(
        StatusCode::CONFLICT,
        "no_cluster",
        "this server is not a cluster member",
        &[],
    )
}

/// `GET /cluster/secret/rotation`.
pub(crate) async fn rotation(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    ok(&api, &c.rotation().view(c))
}

/// `POST /cluster/secret/rotate`.
pub(crate) async fn rotate_cluster(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster().cloned() else {
        return no_cluster();
    };
    match c.rotation().start(&api, &c).await {
        Ok(_) => ok(&api, &c.rotation().view(&c)),
        Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
    }
}

/// `POST /cluster/secret/rotation/force`.
pub(crate) async fn force_rotation(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster().cloned() else {
        return no_cluster();
    };
    match c.rotation().force(&c).await {
        Ok(state) => {
            api.audit().event(
                "cluster.secret_rotation_forced",
                None,
                json!({ "rotation": state.id, "skipped": state.skipped }),
                false,
                None,
            );
            ok(&api, &c.rotation().view(&c))
        }
        Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
    }
}

/// `POST /cluster/secret/rotation/reset`: drops a `next_secret` or `previous_secret` of this
/// node that no rotation of its own explains.
pub(crate) async fn reset_rotation(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster().cloned() else {
        return no_cluster();
    };
    match c.rotation().reset_local(&api, &c).await {
        Ok(()) => ok(&api, &c.rotation().view(&c)),
        Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
    }
}

/// `DELETE /cluster/secret/rotation`.
pub(crate) async fn abort_rotation(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster() else {
        return no_cluster();
    };
    match c.rotation().abort(&c.current()) {
        Ok(_) => ok(&api, &c.rotation().view(c)),
        Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
    }
}

/// `POST /link/peers/{id}/rotate`.
pub(crate) async fn rotate_peer(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match crate::link::rotation::rotate_peer(&api, &id).await {
        Ok(()) => ok(&api, &json!({ "peer": id, "rotating": true })),
        Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
    }
}

/// `POST /link/upstreams/{id}/rotate`.
pub(crate) async fn rotate_upstream(
    State(api): State<ApiState>,
    Path(id): Path<String>,
) -> Response {
    match crate::link::rotation::rotate_upstream(&api, &id).await {
        Ok(()) => {
            let rotating = api
                .config()
                .config()
                .link
                .upstream(&id)
                .is_some_and(|u| u.previous_key.is_some());
            ok(&api, &json!({ "upstream": id, "rotating": rotating }))
        }
        Err(e) => fail(StatusCode::CONFLICT, "rotation_refused", &e, &[]),
    }
}
