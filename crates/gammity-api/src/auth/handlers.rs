//! `POST /auth/login`, `POST /auth/logout`, `GET /auth/me`.

use std::time::Instant;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::net::SocketAddr;

use super::{
    ClientIp, Principal, SESSION_COOKIE, Via, active_user, allowed_from, password, user_role,
};
use crate::ApiState;
use crate::dto::{LoginRequest, MeInfo};
use crate::router::{fail, ok};

/// Longest accepted user name and password (bytes).
const MAX_FIELD: usize = 1024;

fn me_info(api: &ApiState, principal: &Principal) -> MeInfo {
    MeInfo {
        user: principal.user.clone(),
        role: user_role(principal.role),
        csrf_token: principal.csrf().map(str::to_owned),
        auth_enabled: api.auth().enabled(),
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
        Some(Extension(p)) => ok(&api, &me_info(&api, &p)),
        None => fail(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "login required",
            &[],
        ),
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
    if config.users.is_empty() {
        return fail(
            StatusCode::CONFLICT,
            "auth_disabled",
            "no users are configured; the dashboard is open on localhost",
            &[],
        );
    }
    // Requests without a known address share one bucket.
    let key = ip.unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    // The attempt counts from here on (see `rate_limit`), so parallel requests cannot all
    // pass while the password checks run.
    let limit = config.auth.login_rate_limit;
    let reserved = auth.limiter().reserve(key, limit, Instant::now());
    let reserved = match reserved {
        Ok(at) => at,
        Err(retry) => {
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
            return r;
        }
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
    if request.user.len() > MAX_FIELD || request.password.len() > MAX_FIELD {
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
    let Some(user) = user.filter(|_| verified) else {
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
    let principal = Principal {
        user: Some(user.name.clone()),
        role: user.role,
        via: Via::Session {
            token: login.token.clone(),
            csrf: login.csrf,
        },
    };
    // `Secure` when the listener speaks TLS itself or a trusted proxy says it did.
    let secure = if tls.is_some() || auth.forwarded_https(connect.map(|c| c.0.0), &headers) {
        "; Secure"
    } else {
        ""
    };
    let mut response = ok(&api, &me_info(&api, &principal));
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
