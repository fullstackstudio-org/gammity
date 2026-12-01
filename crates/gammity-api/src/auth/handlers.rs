//! `POST /auth/login`, `POST /auth/logout`, `GET /auth/me`.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::User;
use gammity_config::{MutationError, MutationMeta, VersionSource, base32};
use std::net::SocketAddr;

use super::{
    ClientIp, Pending, Principal, SESSION_COOKIE, Via, active_user, allowed_from, password,
    pending_of, totp, user_role,
};
use crate::ApiState;
use crate::dto::{LoginRequest, MeInfo};
use crate::router::{fail, ok};

/// Longest accepted user name, password and code (bytes).
const MAX_FIELD: usize = 1024;

/// The current TOTP step.
pub(crate) fn now_step() -> u64 {
    totp::step_of(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
}

async fn me_info(api: &ApiState, principal: &Principal) -> MeInfo {
    let config = api.auth().config().config();
    let user = principal
        .user
        .as_deref()
        .filter(|_| matches!(principal.via, Via::Session { .. }))
        .and_then(|name| active_user(&config, name));
    let two_factor_enabled = user.is_some_and(|u| u.totp.is_some());
    drop(config);
    MeInfo {
        user: principal.user.clone(),
        role: user_role(principal.role),
        csrf_token: principal.csrf().map(str::to_owned),
        auth_enabled: api.auth().enabled(),
        must_change_password: principal.pending == Some(Pending::PasswordChange),
        two_factor_setup_required: principal.pending == Some(Pending::TwoFactorSetup),
        two_factor_enabled,
        default_password: api.auth().default_password_in_use().await,
    }
}

fn set_cookie(response: &mut Response, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
}

pub(crate) async fn me(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    match principal {
        Some(Extension(p)) => ok(&api, &me_info(&api, &p).await),
        None => fail(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "login required",
            &[],
        ),
    }
}

/// How the second factor of a login turned out.
enum SecondFactor {
    /// Not needed, or a valid code.
    Passed,
    /// The user has two-factor authentication and sent no code.
    Missing,
    /// A wrong, used or malformed code.
    Wrong,
    /// A valid recovery code that could not be crossed out (read-only config).
    Unavailable,
}

/// Checks the second factor of `user`: a TOTP code, or a recovery code which is removed from
/// the config (in a mutation that only succeeds while the code is still stored, so a code
/// cannot be used twice in parallel).
async fn second_factor(api: &ApiState, user: &User, code: Option<&str>) -> SecondFactor {
    let Some(stored) = &user.totp else {
        return SecondFactor::Passed;
    };
    let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
        return SecondFactor::Missing;
    };
    if totp::looks_like_code(code) {
        let Some(key) = stored
            .secret
            .resolve()
            .ok()
            .and_then(|s| base32::decode(&s))
        else {
            tracing::warn!(user = %user.name, "the TOTP secret of the user cannot be read");
            return SecondFactor::Wrong;
        };
        return if api.auth().accept_totp(&user.name, &key, code, now_step()) {
            SecondFactor::Passed
        } else {
            SecondFactor::Wrong
        };
    }
    let Some(index) = totp::find_recovery_code(&stored.recovery_codes, code) else {
        return SecondFactor::Wrong;
    };
    let hash = stored.recovery_codes[index].clone();
    match consume_recovery_code(api, &user.name, &hash).await {
        Ok(()) => {
            tracing::info!(user = %user.name, "login with a recovery code");
            SecondFactor::Passed
        }
        Err(MutationError::ReadOnly) => SecondFactor::Unavailable,
        Err(err) => {
            tracing::info!(user = %user.name, error = %err, "recovery code not accepted");
            SecondFactor::Wrong
        }
    }
}

/// Removes the recovery code `hash` of `name`; refused when it is no longer stored. Retries
/// a few times when an unrelated change got in between.
pub(crate) async fn consume_recovery_code(
    api: &ApiState,
    name: &str,
    hash: &str,
) -> Result<(), MutationError> {
    let store = api.config().clone();
    let name = name.to_owned();
    let hash = hash.to_owned();
    tokio::task::spawn_blocking(move || {
        let meta = MutationMeta {
            actor: Some(name.clone()),
            source: VersionSource::Api,
        };
        let mut last = MutationError::Io("not attempted".to_owned());
        for _ in 0..3 {
            let revision = store.revision().as_str().to_owned();
            let result = store.apply_mutation_as(&meta, &revision, |config| {
                let codes = config
                    .users
                    .iter_mut()
                    .find(|u| u.name == name)
                    .and_then(|u| u.totp.as_mut())
                    .map(|t| &mut t.recovery_codes)
                    .ok_or_else(|| MutationError::rejected(409, "code_used", "no such code"))?;
                let before = codes.len();
                codes.retain(|c| !c.eq_ignore_ascii_case(&hash));
                if codes.len() == before {
                    return Err(MutationError::rejected(409, "code_used", "no such code"));
                }
                Ok(())
            });
            match result {
                Ok(_) => return Ok(()),
                Err(err @ MutationError::Conflict { .. }) => last = err,
                Err(err) => return Err(err),
            }
        }
        Err(last)
    })
    .await
    .unwrap_or_else(|e| Err(MutationError::Io(e.to_string())))
}

fn rate_limited(retry: std::time::Duration) -> Response {
    let mut r = fail(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "too many failed logins; try again later",
        &[],
    );
    let secs = retry.as_secs().max(1).to_string();
    if let Ok(v) = HeaderValue::from_str(&secs) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

pub(crate) async fn login(
    State(api): State<ApiState>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    tls: Option<Extension<crate::tls::ListenerTls>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let auth = api.auth().clone();
    let config = auth.config().config();
    // Requests without a known address share one bucket.
    let key = ip.unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    // The attempt counts from here on (see `rate_limit`), so parallel requests cannot all
    // pass while the password checks run.
    let limit = config.auth.login_rate_limit;
    let reserved = match auth.limiter().reserve(key, limit, Instant::now()) {
        Ok(at) => at,
        Err(retry) => return rate_limited(retry),
    };
    let Ok(request) = serde_json::from_slice::<LoginRequest>(&body) else {
        auth.limiter().release(key, reserved);
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected a JSON body { \"user\": ..., \"password\": ... }",
            &[],
        );
    };
    if request.user.len() > MAX_FIELD
        || request.password.len() > MAX_FIELD
        || request.code.as_ref().is_some_and(|c| c.len() > MAX_FIELD)
    {
        auth.limiter().release(key, reserved);
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "field too long",
            &[],
        );
    }
    let user = active_user(&config, &request.user).filter(|u| allowed_from(&u.allow, ip));
    let hash = user.map(|u| u.password_hash.clone());
    let verified = password::verify(request.password, hash).await;
    let Some(user) = user.filter(|_| verified).cloned() else {
        auth.limiter().failure(key, limit, reserved, Instant::now());
        // Neither the name nor the password is logged: users mistype one for the other.
        tracing::info!(client = ?ip, "failed login");
        api.audit().login_failed(&request.user, ip);
        return fail(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "invalid user name or password",
            &[],
        );
    };
    drop(config);
    match second_factor(&api, &user, request.code.as_deref()).await {
        SecondFactor::Passed => {}
        SecondFactor::Missing => {
            // Not a failed attempt: the client asks for the code and sends both again.
            auth.limiter().release(key, reserved);
            return fail(
                StatusCode::UNAUTHORIZED,
                "two_factor_required",
                "enter the code of your authenticator app or a recovery code",
                &[],
            );
        }
        SecondFactor::Wrong => {
            auth.limiter().failure(key, limit, reserved, Instant::now());
            tracing::info!(user = %user.name, client = ?ip, "failed login: wrong second factor");
            api.audit().login_failed(&user.name, ip);
            return fail(
                StatusCode::UNAUTHORIZED,
                "invalid_code",
                "the code is not correct or was used already",
                &[],
            );
        }
        SecondFactor::Unavailable => {
            auth.limiter().release(key, reserved);
            return fail(
                StatusCode::FORBIDDEN,
                "config_read_only",
                "recovery codes cannot be used while the configuration is read-only; use the \
                 code of the authenticator app or `gammity user reset-2fa`",
                &[],
            );
        }
    }
    auth.limiter().success(key);
    let ttl = auth.session_ttl();
    let Some(login) = auth.sessions().create(&user.name, ttl, Instant::now()) else {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "no randomness available",
            &[],
        );
    };
    tracing::info!(user = %user.name, client = ?ip, "login");
    api.audit()
        .login(&user.name, crate::audit::record::role_name(user.role), ip);
    let pending = pending_of(&auth.config().config(), &user);
    let principal = Principal {
        user: Some(user.name.clone()),
        role: user.role,
        via: Via::Session {
            token: login.token.clone(),
            csrf: login.csrf,
        },
        pending,
    };
    // `Secure` when the listener speaks TLS itself or a trusted proxy says it did.
    let secure = if tls.is_some() || auth.forwarded_https(connect.map(|c| c.0.0), &headers) {
        "; Secure"
    } else {
        ""
    };
    let mut response = ok(&api, &me_info(&api, &principal).await);
    set_cookie(
        &mut response,
        &format!(
            "{SESSION_COOKIE}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
            login.token,
            ttl.as_secs()
        ),
    );
    response
}

pub(crate) async fn logout(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
) -> Response {
    // End the session named by the cookie even when it is no longer valid for this client.
    if let Some(token) = super::session_cookie(&headers) {
        api.auth().sessions().remove(token);
    }
    if let Some(Extension(p)) = principal
        && let Some(user) = &p.user
        && matches!(p.via, Via::Session { .. })
    {
        tracing::info!(user = %user, "logout");
    }
    let mut response = ok(&api, &serde_json::json!({ "logged_out": true }));
    set_cookie(
        &mut response,
        &format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
    );
    response.into_response()
}
