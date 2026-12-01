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
    let own_name = user.map(|u| u.name.clone());
    drop(config);
    // Who still has the default password is for admins; anybody else only learns it about
    // their own account.
    let defaults = api.auth().default_password_users().await;
    let default_password = if principal.role == gammity_config::model::Role::Admin {
        !defaults.is_empty()
    } else {
        own_name.is_some_and(|n| defaults.contains(&n))
    };
    MeInfo {
        user: principal.user.clone(),
        role: user_role(principal.role),
        csrf_token: principal.csrf().map(str::to_owned),
        auth_enabled: api.auth().enabled(),
        must_change_password: principal.pending == Some(Pending::PasswordChange),
        two_factor_setup_required: principal.pending == Some(Pending::TwoFactorSetup),
        two_factor_enabled,
        default_password,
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
            shared: gammity_config::SharedTag::default(),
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
    rate_limited_with(retry, "too many failed logins; try again later")
}

fn rate_limited_with(retry: std::time::Duration, message: &str) -> Response {
    let mut r = fail(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message, &[]);
    let secs = retry.as_secs().max(1).to_string();
    if let Ok(v) = HeaderValue::from_str(&secs) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

/// The key of the in-session password checks of `user` from `ip`.
pub(crate) type PasswordCheckKey = (String, std::net::IpAddr);

/// Starts a password (or code) check inside a session: own password change, turning 2FA
/// off. Limited like logins, per user and address bucket. On success the key and the
/// reservation, to hand to `failure` or `success` of [`super::AuthState::password_limiter`].
#[allow(
    clippy::result_large_err,
    reason = "the error is a ready HTTP response handed straight back to axum"
)]
pub(crate) fn reserve_password_check(
    api: &ApiState,
    user: &str,
    ip: Option<std::net::IpAddr>,
) -> Result<(PasswordCheckKey, Instant), Response> {
    let key = (
        user.to_owned(),
        super::rate_limit::bucket(
            ip.unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)),
        ),
    );
    let limit = api.config().config().auth.login_rate_limit;
    match api
        .auth()
        .password_limiter()
        .reserve(key.clone(), limit, Instant::now())
    {
        Ok(at) => Ok((key, at)),
        Err(retry) => Err(rate_limited_with(
            retry,
            "too many wrong passwords or codes; try again later",
        )),
    }
}

/// Ends a check of [`reserve_password_check`]: a failure counts, a success clears the record.
pub(crate) fn finish_password_check(
    api: &ApiState,
    key: PasswordCheckKey,
    reserved: Instant,
    passed: bool,
) {
    let limiter = api.auth().password_limiter();
    if passed {
        limiter.success(&key);
    } else {
        let limit = api.config().config().auth.login_rate_limit;
        limiter.failure(key, limit, reserved, Instant::now());
    }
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
    // Requests without a known address share one bucket; IPv6 counts per /64.
    let key = super::rate_limit::bucket(
        ip.unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)),
    );
    // The attempt counts from here on (see `rate_limit`), so parallel requests cannot all
    // pass while the password checks run.
    let limit = config.auth.login_rate_limit;
    let reserved = match auth.limiter().reserve(key, limit, Instant::now()) {
        Ok(at) => at,
        Err(retry) => return rate_limited(retry),
    };
    let Ok(request) = serde_json::from_slice::<LoginRequest>(&body) else {
        auth.limiter().release(&key, reserved);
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
        auth.limiter().release(&key, reserved);
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "field too long",
            &[],
        );
    }
    let user = active_user(&config, &request.user).filter(|u| allowed_from(&u.allow, ip));
    let hash = user.map(|u| u.password_hash.clone());
    let default_password = request.password == super::DEFAULT_PASSWORD;
    let verified = password::verify(request.password, hash).await;
    // The default password only counts from a local network: an instance reachable from the
    // internet must not be taken over with it before its owner changed it.
    let remote_default = verified && default_password && !ip.is_some_and(super::is_local_network);
    if remote_default {
        tracing::warn!(
            client = ?ip,
            "login with the default password refused: it is only accepted from local networks \
             (loopback, private and link-local addresses); change it from there first"
        );
    }
    let Some(user) = user.filter(|_| verified && !remote_default).cloned() else {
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
    // A locked account answers like a wrong password (no hint that the password was right);
    // the lock is only logged.
    if let Some(retry) = auth.codes_locked(&user.name)
        && user.totp.is_some()
    {
        auth.limiter().failure(key, limit, reserved, Instant::now());
        tracing::warn!(
            user = %user.name,
            client = ?ip,
            retry_s = retry.as_secs(),
            "failed login: the second-factor codes of the account are locked after too many \
             wrong ones"
        );
        api.audit().login_failed(&user.name, ip);
        return fail(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "invalid user name or password",
            &[],
        );
    }
    match second_factor(&api, &user, request.code.as_deref()).await {
        SecondFactor::Passed => {}
        SecondFactor::Missing => {
            // Not a failed attempt: the client asks for the code and sends both again.
            auth.limiter().release(&key, reserved);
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
            if auth.code_failed(&user.name) {
                tracing::warn!(
                    user = %user.name,
                    client = ?ip,
                    "too many wrong second-factor codes: the codes of the account are refused \
                     for {} minutes",
                    super::CODE_LOCK.as_secs() / 60
                );
                api.audit().two_factor_locked(&user.name, ip);
            }
            return fail(
                StatusCode::UNAUTHORIZED,
                "invalid_code",
                "the code is not correct or was used already",
                &[],
            );
        }
        SecondFactor::Unavailable => {
            auth.limiter().release(&key, reserved);
            return fail(
                StatusCode::FORBIDDEN,
                "config_read_only",
                "recovery codes cannot be used while the configuration is read-only; use the \
                 code of the authenticator app or `gammity user reset-2fa`",
                &[],
            );
        }
    }
    auth.limiter().success(&key);
    if user.totp.is_some() {
        auth.code_passed(&user.name);
    }
    let ttl = auth.session_ttl();
    // A new login in this browser replaces the remembered login it had (of whichever user).
    let replaced = auth.revoke_device_of(&headers);
    if let Some(old) = &replaced {
        api.audit().remember(
            &crate::audit::Who::of(None, ip),
            "auth.remember_revoked",
            &old.user,
            serde_json::json!({ "id": old.id, "label": old.label, "reason": "new login" }),
        );
    }
    // No remembered login for a session that must first change its password or set up the
    // second factor, nor for an account that signed in with the default password: it would
    // outlive the step the session is waiting for.
    let pending_now = pending_of(&auth.config().config(), &user).is_some();
    let issued = if request.remember && !pending_now && !default_password {
        let agent = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok());
        auth.remember_login(&user, agent)
    } else {
        None
    };
    let Some(login) = auth.create_session(&user, issued.as_ref().map(|i| i.selector.clone()))
    else {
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
    let secure = cookie_secure(&api, tls.is_some(), connect.map(|c| c.0.0), &headers);
    let mut response = ok(&api, &me_info(&api, &principal).await);
    set_cookie(
        &mut response,
        &session_cookie_value(&login.token, ttl, secure),
    );
    if let Some(issued) = issued {
        auth.note_remember_cookie(secure);
        tracing::info!(user = %user.name, client = ?ip, "remembered login created");
        api.audit().remember(
            &crate::audit::Who::of(Some(&principal), ip),
            "auth.remember_created",
            &user.name,
            remember_detail(&issued.id, auth.devices(&user.name).iter()),
        );
        set_cookie(
            &mut response,
            &remember_cookie_value(&issued.token, auth.remember_lifetime_ms(), secure),
        );
    } else if super::remember_cookie(&headers).is_some() {
        clear_remember(&mut response);
    }
    response
}

/// The audit detail of the remembered login `id`: its id and label.
fn remember_detail<'a>(
    id: &str,
    mut records: impl Iterator<Item = &'a super::remember::Record>,
) -> serde_json::Value {
    let label = records
        .find(|r| r.id == id)
        .map(|r| r.label.clone())
        .unwrap_or_default();
    serde_json::json!({ "id": id, "label": label })
}

/// The `Set-Cookie` value of a remember cookie that lives `lifetime_ms`: `__Host-` prefixed
/// when it is `Secure`.
pub(crate) fn remember_cookie_value(token: &str, lifetime_ms: u64, secure: bool) -> String {
    if secure {
        format!(
            "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}; Secure",
            super::remember::REMEMBER_COOKIE_SECURE,
            lifetime_ms / 1000,
        )
    } else {
        format!(
            "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
            super::remember::REMEMBER_COOKIE,
            lifetime_ms / 1000,
        )
    }
}

/// The `Set-Cookie` values that remove the remember cookie, under both of its names.
pub(crate) fn clear_remember_cookies() -> [String; 2] {
    [
        format!(
            "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0",
            super::remember::REMEMBER_COOKIE
        ),
        format!(
            "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure",
            super::remember::REMEMBER_COOKIE_SECURE
        ),
    ]
}

fn clear_remember(response: &mut Response) {
    for cookie in clear_remember_cookies() {
        set_cookie(response, &cookie);
    }
}

/// The `Set-Cookie` value that removes the session cookie.
pub(crate) fn clear_session_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Whether the session cookie gets `Secure`: the listener speaks TLS itself or a trusted proxy
/// says it did.
pub(crate) fn cookie_secure(
    api: &ApiState,
    tls: bool,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> bool {
    tls || api.auth().forwarded_https(peer, headers)
}

pub(crate) fn session_cookie_value(token: &str, ttl: std::time::Duration, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        ttl.as_secs(),
        if secure { "; Secure" } else { "" }
    )
}

/// Completes an own credential change of the session `token` (prepared with
/// [`super::AuthState::expect_own_change`] inside the mutation): after a successful write the
/// session is rotated and `response` carries the new cookie (the client reads the new CSRF
/// token from `GET /auth/me`); after a failure the expectation is dropped.
pub(crate) fn complete_own_change(
    api: &ApiState,
    token: &str,
    secure: bool,
    mut response: Response,
) -> Response {
    let written = response.status().is_success();
    if let Some(rotated) = api.auth().finish_own_change(token, written) {
        set_cookie(
            &mut response,
            &session_cookie_value(&rotated.login.token, api.auth().session_ttl(), secure),
        );
        if let Some(remember) = rotated.remember {
            api.auth().note_remember_cookie(secure);
            set_cookie(
                &mut response,
                &remember_cookie_value(&remember, api.auth().remember_lifetime_ms(), secure),
            );
        }
    }
    response
}

/// The facts an own credential change needs from its request: the session token and whether
/// the new cookie is `Secure`.
pub(crate) struct OwnSession {
    /// The cookie value of the calling session.
    pub(crate) token: String,
    /// Whether a new cookie gets `Secure`.
    pub(crate) secure: bool,
}

impl OwnSession {
    /// The own session of `principal` (a dashboard session), with the cookie flags of the
    /// request.
    pub(crate) fn of(
        api: &ApiState,
        principal: &Principal,
        tls: bool,
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
    ) -> Option<Self> {
        match &principal.via {
            Via::Session { token, .. } => Some(Self {
                token: token.clone(),
                secure: cookie_secure(api, tls, peer, headers),
            }),
            Via::ApiToken => None,
        }
    }
}

pub(crate) async fn logout(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    ip: Option<Extension<ClientIp>>,
    headers: HeaderMap,
) -> Response {
    // End the session named by the cookie even when it is no longer valid for this client.
    if let Some(token) = super::session_cookie(&headers) {
        api.auth().sessions().remove(token);
    }
    let principal = principal.map(|Extension(p)| p);
    if let Some(p) = &principal
        && let Some(user) = &p.user
        && matches!(p.via, Via::Session { .. })
    {
        tracing::info!(user = %user, "logout");
    }
    // The remembered login of this browser ends too.
    let ip = ip.and_then(|Extension(ClientIp(ip))| ip);
    if let Some(record) = api.auth().revoke_device_of(&headers) {
        api.audit().remember(
            &crate::audit::Who::of(principal.as_ref(), ip),
            "auth.remember_revoked",
            &record.user,
            serde_json::json!({ "id": record.id, "label": record.label, "reason": "logout" }),
        );
    }
    let mut response = ok(&api, &serde_json::json!({ "logged_out": true }));
    set_cookie(&mut response, &clear_session_cookie());
    if super::remember_cookie(&headers).is_some() {
        clear_remember(&mut response);
    }
    response.into_response()
}

/// `GET /auth/options`: what the login page offers.
pub(crate) async fn options(State(api): State<ApiState>) -> Response {
    let remember_days = api.config().config().auth.remember_days;
    ok(&api, &crate::dto::AuthOptions { remember_days })
}

/// The user of a dashboard session, or the ready refusal.
#[allow(
    clippy::result_large_err,
    reason = "the error is a ready HTTP response handed straight back to axum"
)]
fn device_owner(principal: Option<&Extension<Principal>>) -> Result<(String, Principal), Response> {
    match principal {
        Some(Extension(
            p @ Principal {
                user: Some(name),
                via: Via::Session { .. },
                ..
            },
        )) => Ok((name.clone(), p.clone())),
        _ => Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "only a user logged in to the dashboard has signed-in devices",
            &[],
        )),
    }
}

/// Marks the audit context of the request as recorded (the handler wrote its own record).
fn audit_handled() {
    if let Some(request) = crate::audit::context::current() {
        request.mark_handled();
    }
}

/// `GET /auth/devices`: the remembered logins of the caller.
pub(crate) async fn devices(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
) -> Response {
    let (user, _) = match device_owner(principal.as_ref()) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let current = api.auth().device_of(&headers).map(|r| r.id);
    let devices = api
        .auth()
        .devices(&user)
        .into_iter()
        .map(|r| crate::dto::RememberedDevice {
            current: current.as_deref() == Some(r.id.as_str()),
            id: r.id,
            label: r.label,
            created_ms: r.created_ms,
            last_used_ms: r.last_used_ms,
            expires_ms: r.expires_ms,
        })
        .collect();
    ok(
        &api,
        &crate::dto::RememberedDevices {
            devices,
            remember_days: api.config().config().auth.remember_days,
        },
    )
}

/// `DELETE /auth/devices/{id}`: the caller signs out one of their remembered logins (and the
/// session it brought in).
pub(crate) async fn revoke_device(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let (user, caller) = match device_owner(principal.as_ref()) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(record) = api.auth().revoke_device(&user, &id) else {
        return fail(
            StatusCode::NOT_FOUND,
            "device_not_found",
            "no such signed-in device",
            &[],
        );
    };
    tracing::info!(user = %user, "remembered login signed out");
    api.audit().remember(
        &crate::audit::Who::of(Some(&caller), ip),
        "auth.remember_revoked",
        &user,
        serde_json::json!({ "id": record.id, "label": record.label, "reason": "signed out" }),
    );
    audit_handled();
    ok(&api, &crate::dto::DevicesRevoked { user, revoked: 1 })
}

/// `DELETE /auth/devices`: the caller signs out everywhere: every remembered login and every
/// session, this one included.
pub(crate) async fn revoke_devices(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
) -> Response {
    let (user, caller) = match device_owner(principal.as_ref()) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let revoked = api.auth().revoke_all_devices(&user);
    tracing::info!(user = %user, devices = revoked.len(), "signed out everywhere");
    api.audit().remember(
        &crate::audit::Who::of(Some(&caller), ip),
        "auth.remember_revoked",
        &user,
        serde_json::json!({ "count": revoked.len(), "reason": "signed out everywhere" }),
    );
    audit_handled();
    let mut response = ok(
        &api,
        &crate::dto::DevicesRevoked {
            user,
            revoked: revoked.len(),
        },
    );
    set_cookie(&mut response, &clear_session_cookie());
    clear_remember(&mut response);
    response
}

/// `DELETE /users/{name}/devices`: an admin signs out every remembered login and every session
/// of a user.
pub(crate) async fn revoke_user_devices(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    let known = api.config().config().users.iter().any(|u| u.name == name);
    if !known {
        return fail(
            StatusCode::NOT_FOUND,
            "user_not_found",
            &format!("user '{name}' does not exist"),
            &[],
        );
    }
    let revoked = api.auth().revoke_all_devices(&name);
    tracing::info!(user = %name, devices = revoked.len(), "all devices of the user signed out");
    api.audit().remember(
        &crate::audit::Who::of(principal.as_deref(), ip),
        "auth.remember_revoked",
        &name,
        serde_json::json!({ "count": revoked.len(), "reason": "signed out by an admin" }),
    );
    audit_handled();
    let mut response = ok(
        &api,
        &crate::dto::DevicesRevoked {
            user: name.clone(),
            revoked: revoked.len(),
        },
    );
    // An admin who signs out themselves loses this session as well.
    if principal.as_deref().is_some_and(|p| {
        p.user.as_deref() == Some(name.as_str()) && matches!(p.via, Via::Session { .. })
    }) {
        set_cookie(&mut response, &clear_session_cookie());
        clear_remember(&mut response);
    }
    response
}
