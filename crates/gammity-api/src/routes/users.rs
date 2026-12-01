//! Dashboard users: list (without hashes), create, update, delete, set a password (admin),
//! and change one's own password (any logged-in user).
//!
//! Passwords are hashed server-side with argon2id on the blocking pool before the mutation
//! starts; plain passwords are never stored or logged. At least one enabled admin must
//! remain (`409 last_admin`), so the dashboard cannot lock itself out; the last user cannot
//! be deleted either.
//!
//! A password a user chooses for themselves (`POST /auth/password`, also the forced change
//! of the default account) must have at least 12 characters (a passphrase of a few words
//! qualifies), must differ from the current one and must not be `gammity`, `admin` or the
//! user name (case-insensitive). Passwords an admin sets for somebody else only have to be
//! non-empty; `must_change_password` makes them temporary.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use gammity_config::model::{Config, Role, User};
use gammity_config::{MutationError, Revision};

use super::mutate;
use crate::ApiState;
use std::net::SocketAddr;

use axum::extract::ConnectInfo;

use crate::auth::handlers::{OwnSession, complete_own_change};
use crate::auth::{AuthState, ClientIp, Principal, Via, password};
use crate::dto::{
    ChangePasswordRequest, CreateUserRequest, SetPasswordRequest, UpdateUserRequest, UserInfo,
    UserWrite,
};
use crate::router::{fail, ok};

/// Longest accepted password (bytes); longer ones only cost hashing time.
const MAX_PASSWORD: usize = 1024;
/// Longest accepted user name.
const MAX_NAME: usize = 128;
/// Shortest password a user may choose for themselves (characters).
const MIN_OWN_PASSWORD: usize = 12;

fn user_write(name: String) -> impl FnOnce(&Revision) -> UserWrite {
    move |revision| UserWrite {
        name,
        revision: revision.short().to_owned(),
    }
}

impl From<&User> for UserInfo {
    fn from(u: &User) -> Self {
        Self {
            name: u.name.clone(),
            role: u.role,
            enabled: u.enabled,
            allow: u.allow.clone(),
            must_change_password: u.must_change_password,
            two_factor: u.totp.is_some(),
        }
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

/// The rules for a password a user chooses for themselves (see the module docs): the ready
/// `400 weak_password` response when `new` breaks one. `current` is the verified current
/// password.
fn check_own_password(user: &str, new: &str, current: &str) -> Result<(), Response> {
    let weak = |message: &str| fail(StatusCode::BAD_REQUEST, "weak_password", message, &[]);
    if new.chars().count() < MIN_OWN_PASSWORD {
        return Err(weak(
            "the new password must have at least 12 characters (a few words make a good one)",
        ));
    }
    let lower = new.trim().to_lowercase();
    if lower == crate::auth::DEFAULT_PASSWORD
        || lower == crate::auth::DEFAULT_USER
        || lower == user.to_lowercase()
    {
        return Err(weak(
            "the new password must not be gammity, admin or the user name",
        ));
    }
    if new == current {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "same_password",
            "the new password must differ from the current one",
            &[],
        ));
    }
    Ok(())
}

/// At least one enabled admin must remain (which also keeps the last user).
pub(super) fn keeps_an_admin(config: &Config) -> Result<(), MutationError> {
    if config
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
    let (req, revision) = match parse_with_revision::<CreateUserRequest>(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // A request without a name gets `user-1`, `user-2`, ... (the first not in use). The pick is made
    // from the config as it is now; a concurrent create that takes it first makes this one a 409.
    let name = match req.name.clone() {
        Some(name) => name,
        None => {
            let config = api.config().config();
            gammity_config::ids::id_from_name(None, "user", config.users.iter().map(|u| &u.name))
        }
    };
    if name.is_empty() || name.len() > MAX_NAME {
        return bad_request("the user name must have 1 to 128 characters");
    }
    if let Err(r) = check_password(&req.password) {
        return r;
    }
    let password_hash = match hash(req.password).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    let created = name.clone();
    mutate::run(
        &api,
        revision,
        move |config| {
            if config.users.iter().any(|u| u.name == name) {
                return Err(MutationError::rejected(
                    409,
                    "user_exists",
                    format!("user '{name}' already exists"),
                ));
            }
            config.users.push(User {
                name,
                password_hash,
                role: req.role,
                enabled: req.enabled.unwrap_or(true),
                allow: req.allow.unwrap_or_default(),
                must_change_password: req.must_change_password.unwrap_or(false),
                totp: None,
            });
            keeps_an_admin(config)
        },
        user_write(created),
    )
    .await
}

/// `PUT /users/{name}`: changes role, enabled, allow and/or the password (all optional).
pub(crate) async fn update(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    tls: Option<Extension<crate::tls::ListenerTls>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse_with_revision::<UpdateUserRequest>(&headers, &body) {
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
    let own = own_session_of(
        &api,
        principal.as_deref(),
        &name,
        tls.is_some(),
        connect,
        &headers,
    );
    let expect = expectation(&api, own.as_ref());
    let target = name.clone();
    let response = mutate::run(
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
            if let Some(flag) = req.must_change_password {
                user.must_change_password = flag;
            }
            if let Some((auth, token)) = &expect {
                auth.expect_own_change(token, user);
            }
            keeps_an_admin(config)
        },
        user_write(name.clone()),
    )
    .await;
    finish_own(&api, own, response)
}

/// The own session of the caller when an admin changes their own user through the user
/// routes: that session stays logged in (rotated), every other session of the user ends.
fn own_session_of(
    api: &ApiState,
    principal: Option<&Principal>,
    name: &str,
    tls: bool,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> Option<OwnSession> {
    principal
        .filter(|p| p.user.as_deref() == Some(name))
        .and_then(|p| OwnSession::of(api, p, tls, connect.map(|c| c.0.0), headers))
}

/// What the mutation needs to expect an own change.
fn expectation(api: &ApiState, own: Option<&OwnSession>) -> Option<(AuthState, String)> {
    own.map(|o| (api.auth().clone(), o.token.clone()))
}

fn finish_own(api: &ApiState, own: Option<OwnSession>, response: Response) -> Response {
    match own {
        Some(o) => complete_own_change(api, &o.token, o.secure, response),
        None => response,
    }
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
    principal: Option<Extension<Principal>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    tls: Option<Extension<crate::tls::ListenerTls>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (req, revision) = match parse_with_revision::<SetPasswordRequest>(&headers, &body) {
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
    let own = own_session_of(
        &api,
        principal.as_deref(),
        &name,
        tls.is_some(),
        connect,
        &headers,
    );
    let expect = expectation(&api, own.as_ref());
    let target = name.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            let user = find(config, &target)?;
            user.password_hash = password_hash;
            user.must_change_password = req.must_change_password.unwrap_or(false);
            if let Some((auth, token)) = &expect {
                auth.expect_own_change(token, user);
            }
            Ok(())
        },
        user_write(name.clone()),
    )
    .await;
    finish_own(&api, own, response)
}

/// `POST /auth/password`: a logged-in user changes their own password, proving the current
/// one. Only for dashboard sessions (API tokens have no password). The new password must
/// follow the rules of the module docs; a successful change also clears
/// `must_change_password`. The revision is optional here: without it the running revision is
/// used, so an unrelated config change in the meantime does not get in the way.
pub(crate) async fn change_own(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    tls: Option<Extension<crate::tls::ListenerTls>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (user, caller) = match principal {
        Some(Extension(
            p @ Principal {
                user: Some(_),
                via: Via::Session { .. },
                ..
            },
        )) => (p.user.clone().unwrap_or_default(), p),
        _ => {
            return bad_request(
                "only a user logged in to the dashboard can change their own password",
            );
        }
    };
    let (req, revision) = match parse::<ChangePasswordRequest>(&headers, &body) {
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
    let (key, reserved) = match crate::auth::handlers::reserve_password_check(&api, &user, ip) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let right = req.current_password.len() <= MAX_PASSWORD
        && password::verify(req.current_password.clone(), Some(stored.clone())).await;
    crate::auth::handlers::finish_password_check(&api, key, reserved, right);
    if !right {
        return fail(
            StatusCode::FORBIDDEN,
            "wrong_password",
            "the current password is not correct",
            &[],
        );
    }
    if let Err(r) = check_own_password(&user, &req.new_password, &req.current_password) {
        return r;
    }
    let new_hash = match hash(req.new_password).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    let own = OwnSession::of(
        &api,
        &caller,
        tls.is_some(),
        connect.map(|c| c.0.0),
        &headers,
    );
    let expect = expectation(&api, own.as_ref());
    let name = user.clone();
    let response = mutate::run(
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
            entry.must_change_password = false;
            // This session stays logged in (with a new cookie); every other one ends.
            if let Some((auth, token)) = &expect {
                auth.expect_own_change(token, entry);
            }
            Ok(())
        },
        user_write(name),
    )
    .await;
    finish_own(&api, own, response)
}
