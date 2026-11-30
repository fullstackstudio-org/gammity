//! Authentication and authorization of the API, the UI and the play routes.
//!
//! - Dashboard users log in with `POST /api/v1/auth/login`; the server keeps the session in
//!   memory ([`session`]) and the browser holds a random token in the `gammity_session`
//!   cookie (`HttpOnly; SameSite=Strict; Path=/`, plus `Secure` when the request arrived over
//!   HTTPS through a trusted proxy).
//! - Scripts use API tokens: `Authorization: Bearer <token>`, checked against the SHA-256
//!   hashes in `api_tokens[]` ([`AuthState::identify`]).
//! - Roles are enforced per route by the router's guard with the matrix in [`roles`].
//! - CSRF: mutating requests must pass the `Origin` check (same host or loopback, see the
//!   router) and, when authenticated by the session cookie, carry the session's CSRF token in
//!   `X-CSRF-Token`. `SameSite=Strict` already keeps the cookie off cross-site requests; the
//!   header is a second, independent line of defence (it also covers same-site attackers on
//!   sibling hosts). Bearer-token requests carry no ambient credentials and need no CSRF
//!   token.
//! - Sessions are checked against the *current* config on every request: a user that was
//!   removed, disabled or whose `allow` list no longer contains the client loses access at
//!   the next request after a reload; [`AuthState::prune`] also frees their memory.
//! - Stream access (play routes, SRT listener outputs, SRT publishers) goes through the
//!   [`gammity_core::AccessGate`]; [`play_policy::PolicyDecider`] is the policy, which asks
//!   the access backends of `auth.backends` ([`backend`]) when a policy names one.

pub mod backend;
pub mod crypto;
pub(crate) mod handlers;
pub mod password;
pub mod play_policy;
pub mod rate_limit;
pub mod roles;
pub mod session;
pub mod subscriber;
pub mod token_format;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, header};
use gammity_config::ConfigStore;
use gammity_config::model::{Cidr, Config, Role};

use crate::dto::UserRole;
use crate::play::forwarded_client;

pub use play_policy::{PolicyDecider, sign_play_token};

/// Name of the session cookie.
pub const SESSION_COOKIE: &str = "gammity_session";
/// Header carrying the CSRF token.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// How a request was authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Via {
    /// No users are configured and the client is on localhost: anonymous administrator.
    Loopback,
    /// Dashboard session cookie.
    Session {
        /// The cookie value (needed to log out).
        token: String,
        /// The session's CSRF token.
        csrf: String,
    },
    /// API token.
    ApiToken,
}

/// The authenticated caller of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// User or token name; `None` for [`Via::Loopback`].
    pub user: Option<String>,
    /// Role.
    pub role: Role,
    /// How the caller was authenticated.
    pub via: Via,
}

impl Principal {
    /// The anonymous localhost administrator of the no-users mode.
    #[must_use]
    pub fn loopback() -> Self {
        Self {
            user: None,
            role: Role::Admin,
            via: Via::Loopback,
        }
    }

    /// The CSRF token, for session logins.
    #[must_use]
    pub fn csrf(&self) -> Option<&str> {
        match &self.via {
            Via::Session { csrf, .. } => Some(csrf),
            _ => None,
        }
    }
}

/// The client address of a request (after trusted-proxy handling), stored as a request
/// extension by the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientIp(pub Option<IpAddr>);

/// A request that presented credentials that are not valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// `Authorization` is present but not a valid API token.
    InvalidToken,
}

/// The API-facing role name of a config role.
#[must_use]
pub fn user_role(role: Role) -> UserRole {
    match role {
        Role::Admin => UserRole::Admin,
        Role::Operator => UserRole::Operator,
        Role::Observer => UserRole::Observer,
        Role::Stream => UserRole::Stream,
    }
}

#[derive(Debug)]
struct Inner {
    config: ConfigStore,
    sessions: session::SessionStore,
    limiter: rate_limit::LoginLimiter,
    subscribers: subscriber::SubscriberAccess,
}

/// Login sessions, the login rate limit and credential checks. Cheap to clone; clones share
/// state.
#[derive(Debug, Clone)]
pub struct AuthState {
    inner: Arc<Inner>,
}

impl AuthState {
    /// Authentication over the users and tokens of `config`.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                sessions: session::SessionStore::default(),
                limiter: rate_limit::LoginLimiter::default(),
                subscribers: subscriber::SubscriberAccess::new(),
            }),
        }
    }

    /// The state of the `subscribers` access backend (connection limits, denial counters).
    /// It refuses every subscriber until [`subscriber::SubscriberAccess::attach`] connects it
    /// to the store and the sessions.
    #[must_use]
    pub fn subscriber_access(&self) -> &subscriber::SubscriberAccess {
        &self.inner.subscribers
    }

    pub(crate) fn sessions(&self) -> &session::SessionStore {
        &self.inner.sessions
    }

    pub(crate) fn limiter(&self) -> &rate_limit::LoginLimiter {
        &self.inner.limiter
    }

    pub(crate) fn config(&self) -> &ConfigStore {
        &self.inner.config
    }

    /// The session lifetime of the current config.
    #[must_use]
    pub fn session_ttl(&self) -> Duration {
        Duration::from_secs(u64::from(self.inner.config.config().auth.session_ttl_s))
    }

    /// Whether login is in effect (the config has users). Without users the API and the UI
    /// are loopback-only and the localhost client is an anonymous administrator.
    #[must_use]
    pub fn enabled(&self) -> bool {
        !self.inner.config.config().users.is_empty()
    }

    /// The client address of a request: the TCP peer, or the forwarded client when the peer
    /// is in `http.trusted_proxies`.
    #[must_use]
    pub fn client_ip(&self, peer: Option<SocketAddr>, headers: &HeaderMap) -> Option<IpAddr> {
        let config = self.inner.config.config();
        forwarded_client(peer, headers, &config.http.trusted_proxies).map(|a| a.ip().to_canonical())
    }

    /// Whether the request arrived over HTTPS at a trusted proxy (`X-Forwarded-Proto`).
    #[must_use]
    pub fn forwarded_https(&self, peer: Option<SocketAddr>, headers: &HeaderMap) -> bool {
        let config = self.inner.config.config();
        let trusted = peer.is_some_and(|p| {
            config
                .http
                .trusted_proxies
                .iter()
                .any(|c| c.contains(p.ip().to_canonical()))
        });
        trusted
            && headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
    }

    /// The caller of a request from its credentials: a Bearer API token or the session
    /// cookie, checked against the current config. `Ok(None)` without (valid) credentials;
    /// an invalid Bearer token is an error so scripts learn about it. Does not apply the
    /// no-users loopback rule (see [`Principal::loopback`]).
    pub fn identify(
        &self,
        headers: &HeaderMap,
        ip: Option<IpAddr>,
    ) -> Result<Option<Principal>, AuthError> {
        let config = self.inner.config.config();
        if let Some(value) = headers.get(header::AUTHORIZATION) {
            let token = value
                .to_str()
                .ok()
                .and_then(|v| {
                    v.strip_prefix("Bearer ")
                        .or_else(|| v.strip_prefix("bearer "))
                })
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or(AuthError::InvalidToken)?;
            return api_token(&config, token)
                .map(Some)
                .ok_or(AuthError::InvalidToken);
        }
        let Some(token) = session_cookie(headers) else {
            return Ok(None);
        };
        let ttl = Duration::from_secs(u64::from(config.auth.session_ttl_s));
        let Some(session) = self.inner.sessions.touch(token, ttl, Instant::now()) else {
            return Ok(None);
        };
        match active_user(&config, &session.user) {
            Some(user) if allowed_from(&user.allow, ip) => Ok(Some(Principal {
                user: Some(user.name.clone()),
                role: user.role,
                via: Via::Session {
                    token: token.to_owned(),
                    csrf: session.csrf,
                },
            })),
            Some(_) => Ok(None),
            None => {
                self.inner.sessions.remove(token);
                Ok(None)
            }
        }
    }

    /// Whether `principal` is still valid under the current config (for long-lived
    /// connections such as the WebSocket).
    #[must_use]
    pub fn still_valid(&self, principal: &Principal) -> bool {
        let config = self.inner.config.config();
        match &principal.via {
            Via::Loopback => config.users.is_empty(),
            Via::ApiToken => principal.user.as_deref().is_some_and(|name| {
                config
                    .api_tokens
                    .iter()
                    .any(|t| t.name == name && t.role == principal.role)
            }),
            Via::Session { token, .. } => {
                // Peek without extending: an open WebSocket alone does not keep a session
                // alive.
                self.inner
                    .sessions
                    .peek(token, Instant::now())
                    .is_some_and(|s| {
                        active_user(&config, &s.user).is_some_and(|u| u.role == principal.role)
                    })
            }
        }
    }

    /// Drops expired sessions and those of users that are gone or disabled. Call after a
    /// config reload.
    pub fn prune(&self) {
        let config = self.inner.config.config();
        self.inner
            .sessions
            .retain(Instant::now(), |user| active_user(&config, user).is_some());
    }
}

/// The enabled user called `name`. Every user is compared (in constant time per name), so
/// the time taken does not reveal which user matched.
pub(crate) fn active_user<'a>(
    config: &'a Config,
    name: &str,
) -> Option<&'a gammity_config::model::User> {
    let mut found = None;
    for user in &config.users {
        if crypto::ct_eq(user.name.as_bytes(), name.as_bytes()) && found.is_none() {
            found = Some(user);
        }
    }
    found.filter(|u| u.enabled)
}

/// Whether `ip` is inside `allow` (an empty list allows everyone).
pub(crate) fn allowed_from(allow: &[Cidr], ip: Option<IpAddr>) -> bool {
    allow.is_empty() || ip.is_some_and(|ip| allow.iter().any(|c| c.contains(ip.to_canonical())))
}

fn api_token(config: &Config, token: &str) -> Option<Principal> {
    let hash = crypto::sha256_hex(token.as_bytes());
    let mut found = None;
    for t in &config.api_tokens {
        let stored = t.token_hash.to_ascii_lowercase();
        if crypto::ct_eq(stored.as_bytes(), hash.as_bytes()) && found.is_none() {
            found = Some(t);
        }
    }
    found.map(|t| Principal {
        user: Some(t.name.clone()),
        role: t.role,
        via: Via::ApiToken,
    })
}

/// The value of the session cookie, if the request has one.
#[must_use]
pub fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.trim())
        .filter(|v| !v.is_empty())
}

/// A new random API token (shown once) and the SHA-256 hash to store in `api_tokens[]`.
/// `None` when the OS has no randomness.
#[must_use]
pub fn new_api_token() -> Option<(String, String)> {
    let token = format!("gmt_{}", crypto::random_hex(32)?);
    let hash = crypto::sha256_hex(token.as_bytes());
    Some((token, hash))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; gammity_session=abc ; b=2"),
        );
        assert_eq!(session_cookie(&h), Some("abc"));
        h.insert(header::COOKIE, HeaderValue::from_static("gammity_session="));
        assert_eq!(session_cookie(&h), None);
    }

    #[test]
    fn api_tokens_are_matched_by_hash() {
        let (token, hash) = new_api_token().unwrap();
        assert!(token.starts_with("gmt_"));
        let config: Config = gammity_config::parse_str(&format!(
            r#"{{ "version": 1, "api_tokens": [{{ "name": "ci", "role": "operator", "token_hash": "{hash}" }}] }}"#
        ))
        .unwrap();
        let p = api_token(&config, &token).unwrap();
        assert_eq!(p.user.as_deref(), Some("ci"));
        assert_eq!(p.role, Role::Operator);
        assert!(api_token(&config, "gmt_wrong").is_none());
    }

    #[test]
    fn allow_lists() {
        let allow: Vec<Cidr> = vec!["10.0.0.0/8".parse().unwrap()];
        assert!(allowed_from(&[], None));
        assert!(allowed_from(&allow, Some("10.1.1.1".parse().unwrap())));
        assert!(!allowed_from(&allow, Some("192.0.2.1".parse().unwrap())));
        assert!(!allowed_from(&allow, None));
    }
}
