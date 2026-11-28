//! Dashboard users: list (without hashes), create, update, delete, set a password (admin),
//! and change one's own password (any logged-in user).
//!
//! Passwords are hashed server-side with argon2id on the blocking pool before the mutation
//! starts; plain passwords are never stored or logged. When users remain, at least one of
//! them must be an enabled admin (`409 last_admin`), so the dashboard cannot lock itself out.
//! Removing the last user switches the API back to loopback-only mode.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::model::{Cidr, Config, Role, User};
use gammity_config::{MutationError, Revision};
use serde::{Deserialize, Serialize};

use super::mutate;
use crate::ApiState;
use crate::auth::{Principal, Via, password};
use crate::router::{fail, ok};

/// Longest accepted password (bytes); longer ones only cost hashing time.
const MAX_PASSWORD: usize = 1024;
/// Longest accepted user name.
const MAX_NAME: usize = 128;

/// A user as the API shows it (never the hash).
#[derive(Debug, Serialize)]
struct UserInfo {
    name: String,
    role: Role,
    enabled: bool,
    allow: Vec<Cidr>,
}

impl From<&User> for UserInfo {
    fn from(u: &User) -> Self {
        Self {
            name: u.name.clone(),
            role: u.role,
            enabled: u.enabled,
            allow: u.allow.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateUser {
    name: String,
    password: String,
    role: Role,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    allow: Option<Vec<Cidr>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateUser {
    #[serde(default)]
    role: Option<Role>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    allow: Option<Vec<Cidr>>,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPassword {
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeOwnPassword {
    current_password: String,
    new_password: String,
}

#[derive(Debug, Serialize)]
struct UserWrite {
    name: String,
    revision: String,
}

fn user_write(name: String) -> impl FnOnce(&Revision) -> UserWrite {
    move |revision| UserWrite {
        name,
        revision: revision.short().to_owned(),
    }
}

fn bad_request(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// The revision of a request, or the ready `428` response when it has none.
type RevisionOf = Result<String, Response>;

/// Parses the body into `T` after taking the revision out of it.
fn parse<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(T, RevisionOf), Response> {
    let mut value = mutate::json_body(body)?;
    let revision = mutate::revision_of(headers, Some(&mut value));
    let parsed = serde_json::from_value::<T>(value).map_err(|e| bad_request(&e.to_string()))?;
    Ok((parsed, revision))
}

/// Parses the body into `T` and requires a revision.
fn parse_with_revision<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(T, String), Response> {
    let (parsed, revision) = parse(headers, body)?;
    Ok((parsed, revision?))
}

fn check_password(password: &str) -> Result<(), Response> {
    if password.is_empty() {
        Err(bad_request("the password must not be empty"))
    } else if password.len() > MAX_PASSWORD {
        Err(bad_request("the password is too long"))
    } else {
        Ok(())
    }
}

async fn hash(password: String) -> Result<String, Response> {
    password::hash(password).await.ok_or_else(|| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "hashing the password failed",
            &[],
        )
    })
}

fn not_found(name: &str) -> MutationError {
    MutationError::rejected(
        404,
        "user_not_found",
        format!("user '{name}' does not exist"),
    )
}

fn find<'a>(config: &'a mut Config, name: &str) -> Result<&'a mut User, MutationError> {
    config
        .users
        .iter_mut()
        .find(|u| u.name == name)
        .ok_or_else(|| not_found(name))
}

/// With users left, at least one must be an enabled admin.
fn keeps_an_admin(config: &Config) -> Result<(), MutationError> {
    if config.users.is_empty()
        || config
            .users
            .iter()
            .any(|u| u.enabled && u.role == Role::Admin)
    {
        Ok(())
    } else {
        Err(MutationError::rejected(
            409,
            "last_admin",
            "at least one enabled admin user must remain",
        ))
    }
}

/// `GET /users`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let config = api.config().config();
    let users: Vec<UserInfo> = config.users.iter().map(UserInfo::from).collect();
    ok(&api, &users)
}

/// `POST /users`.
pub(crate) async fn create(
    State(api): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse_with_revision::<CreateUser>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if req.name.is_empty() || req.name.len() > MAX_NAME {
        return bad_request("the user name must have 1 to 128 characters");
    }
    if let Err(r) = check_password(&req.password) {
        return r;
    }
    let password_hash = match hash(req.password).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    let name = req.name.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            if config.users.iter().any(|u| u.name == req.name) {
                return Err(MutationError::rejected(
                    409,
                    "user_exists",
                    format!("user '{}' already exists", req.name),
                ));
            }
            config.users.push(User {
                name: req.name,
                password_hash,
                role: req.role,
                enabled: req.enabled.unwrap_or(true),
                allow: req.allow.unwrap_or_default(),
            });
            keeps_an_admin(config)
        },
        user_write(name),
    )
    .await
}

/// `PUT /users/{name}`: changes role, enabled, allow and/or the password (all optional).
pub(crate) async fn update(
    State(api): State<ApiState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse_with_revision::<UpdateUser>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let password_hash = match req.password {
        Some(p) => {
            if let Err(r) = check_password(&p) {
                return r;
            }
            match hash(p).await {
                Ok(h) => Some(h),
                Err(r) => return r,
            }
        }
        None => None,
    };
    let target = name.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            let user = find(config, &target)?;
            if let Some(role) = req.role {
                user.role = role;
            }
            if let Some(enabled) = req.enabled {
                user.enabled = enabled;
            }
            if let Some(allow) = req.allow {
                user.allow = allow;
            }
            if let Some(h) = password_hash {
                user.password_hash = h;
            }
            keeps_an_admin(config)
        },
        user_write(name),
    )
    .await
}

/// `DELETE /users/{name}`.
pub(crate) async fn delete(
    State(api): State<ApiState>,
    Path(name): Path<String>,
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
    let target = name.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            let before = config.users.len();
            config.users.retain(|u| u.name != target);
            if config.users.len() == before {
                return Err(not_found(&target));
            }
            keeps_an_admin(config)
        },
        user_write(name),
    )
    .await
}

/// `POST /users/{name}/password`: an admin sets a user's password.
pub(crate) async fn set_password(
    State(api): State<ApiState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse_with_revision::<SetPassword>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Err(r) = check_password(&req.password) {
        return r;
    }
    let password_hash = match hash(req.password).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    let target = name.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            find(config, &target)?.password_hash = password_hash;
            Ok(())
        },
        user_write(name),
    )
    .await
}

/// `POST /auth/password`: a logged-in user changes their own password, proving the current
/// one. Only for dashboard sessions (API tokens and the anonymous localhost admin have no
/// password). The revision is optional here: without it the running revision is used, so an
/// unrelated config change in the meantime does not get in the way.
pub(crate) async fn change_own(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let user = match principal {
        Some(Extension(Principal {
            user: Some(user),
            via: Via::Session { .. },
            ..
        })) => user,
        _ => {
            return bad_request(
                "only a user logged in to the dashboard can change their own password",
            );
        }
    };
    let (req, revision) = match parse::<ChangeOwnPassword>(&headers, &body) {
        Ok((req, revision)) => (req, revision.ok()),
        Err(r) => return r,
    };
    if let Err(r) = check_password(&req.new_password) {
        return r;
    }
    let config = api.config().config();
    let Some(stored) = config
        .users
        .iter()
        .find(|u| u.name == user && u.enabled)
        .map(|u| u.password_hash.clone())
    else {
        return fail(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "login required",
            &[],
        );
    };
    let revision = revision.unwrap_or_else(|| api.config().revision().as_str().to_owned());
    drop(config);
    if req.current_password.len() > MAX_PASSWORD
        || !password::verify(req.current_password, Some(stored.clone())).await
    {
        return fail(
            StatusCode::FORBIDDEN,
            "wrong_password",
            "the current password is not correct",
            &[],
        );
    }
    let new_hash = match hash(req.new_password).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    let name = user.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            let entry = find(config, &user)?;
            // The password was checked against this hash; refuse if it changed meanwhile.
            if entry.password_hash != stored {
                return Err(MutationError::rejected(
                    409,
                    "password_changed",
                    "the password was changed in the meantime; try again",
                ));
            }
            entry.password_hash = new_hash;
            Ok(())
        },
        user_write(name),
    )
    .await
}
