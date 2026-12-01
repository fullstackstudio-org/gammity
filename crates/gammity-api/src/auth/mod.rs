//! Authentication and authorization of the API, the UI and the play routes.
//!
//! - Dashboard users log in with `POST /api/v1/auth/login`; the server keeps the session in
//!   memory ([`session`]) and the browser holds a random token in the `gammity_session`
//!   cookie (`HttpOnly; SameSite=Strict; Path=/`, plus `Secure` when the request arrived over
//!   HTTPS through a trusted proxy).
//! - A user with two-factor authentication ([`totp`]) sends the code of the authenticator
//!   app (or a recovery code) with the password in the same login request; without it the
//!   login answers `401 two_factor_required` once the password is right (the usual pattern:
//!   only someone who knows the password learns that it is right). Codes and passwords share
//!   the login rate limit.
//! - A session can be *pending* ([`Pending`]): the user must first choose a new password
//!   (`must_change_password`, set for the default `admin` account) or set up two-factor
//!   authentication (`auth.require_2fa`). Until then the session may only read `GET /auth/me`,
//!   do that one step and log out; every other API route answers 403
//!   (`password_change_required` / `two_factor_setup_required`) and play routes treat it as
//!   not logged in.
//! - Scripts use API tokens: `Authorization: Bearer <token>`, checked against the SHA-256
//!   hashes in `api_tokens[]` ([`AuthState::identify`]). Tokens are never pending.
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
//! - There is no anonymous access. A config without users gets the default account
//!   [`DEFAULT_USER`] / [`DEFAULT_PASSWORD`] at the first start (written by `gammity run`);
//!   while a config has no users at all the API and the UI additionally only serve loopback
//!   clients (see the router).
//! - Stream access (play routes, SRT listener outputs, SRT publishers) goes through the
//!   [`gammity_core::AccessGate`]; [`play_policy::PolicyDecider`] is the policy, which asks
//!   the access backends of `auth.backends` ([`backend`]) when a policy names one.

pub mod backend;
pub mod crypto;
pub(crate) mod handlers;
pub mod password;
pub mod play_policy;
pub mod rate_limit;
pub mod refusal;
pub mod roles;
pub mod session;
pub mod totp;
pub(crate) mod two_factor;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, header};
use gammity_config::ConfigStore;
use gammity_config::model::{Config, IpRule, Role, User};

use crate::dto::UserRole;
use crate::play::forwarded_client;

pub use play_policy::PolicyDecider;

/// Name of the session cookie.
pub const SESSION_COOKIE: &str = "gammity_session";
/// Header carrying the CSRF token.
pub const CSRF_HEADER: &str = "x-csrf-token";
/// The account created at the first start of a config without users.
pub const DEFAULT_USER: &str = "admin";
/// The initial password of [`DEFAULT_USER`]; it must be changed at the first login.
pub const DEFAULT_PASSWORD: &str = "gammity";
/// How long a started two-factor setup waits for its confirmation.
const ENROLMENT_TTL: Duration = Duration::from_secs(600);
/// Upper bound of remembered entries per in-memory table (setups, used codes, hash checks).
const MAX_ENTRIES: usize = 10_000;

/// How a request was authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Via {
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

/// What a session must do before it may use the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    /// Choose a new password (`must_change_password`).
    PasswordChange,
    /// Set up two-factor authentication (`auth.require_2fa`).
    TwoFactorSetup,
}

impl Pending {
    /// The error code of a refused request.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::PasswordChange => "password_change_required",
            Self::TwoFactorSetup => "two_factor_setup_required",
        }
    }

    /// The message of a refused request.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::PasswordChange => "set a new password first (POST /api/v1/auth/password)",
            Self::TwoFactorSetup => {
                "set up two-factor authentication first (POST /api/v1/auth/2fa/setup)"
            }
        }
    }

    /// Whether a pending session may call `method` `path` (relative to `/api/v1`) besides the
    /// public routes.
    #[must_use]
    pub fn allows(self, method: &axum::http::Method, path: &str) -> bool {
        if method != axum::http::Method::POST {
            return false;
        }
        match self {
            Self::PasswordChange => path == "/auth/password",
            Self::TwoFactorSetup => path == "/auth/2fa/setup" || path == "/auth/2fa/confirm",
        }
    }
}

/// The authenticated caller of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// User or token name.
    pub user: Option<String>,
    /// Role.
    pub role: Role,
    /// How the caller was authenticated.
    pub via: Via,
    /// What the session must do first; always `None` for API tokens.
    pub pending: Option<Pending>,
}

impl Principal {
    /// The CSRF token, for session logins.
    #[must_use]
    pub fn csrf(&self) -> Option<&str> {
        match &self.via {
            Via::Session { csrf, .. } => Some(csrf),
            Via::ApiToken => None,
        }
    }
}

/// What a session of `user` must do first under `config`. Users with the stream role have no
/// dashboard, so nothing is forced on them.
#[must_use]
pub fn pending_of(config: &Config, user: &User) -> Option<Pending> {
    if user.role == Role::Stream {
        None
    } else if user.must_change_password {
        Some(Pending::PasswordChange)
    } else if user.totp.is_none() && config.auth.require_2fa.applies_to(user.role) {
        Some(Pending::TwoFactorSetup)
    } else {
        None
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

/// A started two-factor setup: the secret waits here until a code confirms it.
#[derive(Debug)]
struct Enrolment {
    secret: zeroize::Zeroizing<Vec<u8>>,
    started: Instant,
}

#[derive(Debug, Default)]
struct TwoFactorState {
    /// Started setups per user name.
    enrolments: HashMap<String, Enrolment>,
    /// The last TOTP step each user logged in (or confirmed a setup) with: a code of that
    /// step or an earlier one is refused (replay). In memory only: after a restart a code
    /// that was used in the last minute could be used once more.
    used_steps: HashMap<String, u64>,
}

#[derive(Debug)]
struct Inner {
    config: ConfigStore,
    sessions: session::SessionStore,
    limiter: rate_limit::LoginLimiter,
    two_factor: Mutex<TwoFactorState>,
    /// Whether a password hash is one of [`DEFAULT_PASSWORD`] (argon2 is slow, so every
    /// hash is checked once).
    default_hashes: Mutex<HashMap<String, bool>>,
}

/// Login sessions, the login rate limit and credential checks. Cheap to clone; clones share
/// state.
#[derive(Debug, Clone)]
pub struct AuthState {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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
                two_factor: Mutex::new(TwoFactorState::default()),
                default_hashes: Mutex::new(HashMap::new()),
            }),
        }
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

    /// Whether the config has users. Without users nobody can log in (API tokens still work)
    /// and the API and the UI are loopback-only.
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
    /// an invalid Bearer token is an error so scripts learn about it. A session that still
    /// has to change its password or set up two-factor authentication comes back with
    /// [`Principal::pending`] set.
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
                pending: pending_of(&config, user),
            })),
            Some(_) => Ok(None),
            None => {
                self.inner.sessions.remove(token);
                Ok(None)
            }
        }
    }

    /// [`Self::identify`] for stream delivery: a pending session counts as not logged in,
    /// and an invalid token as no credentials.
    #[must_use]
    pub fn identify_for_play(&self, headers: &HeaderMap, ip: Option<IpAddr>) -> Option<Principal> {
        self.identify(headers, ip)
            .ok()
            .flatten()
            .filter(|p| p.pending.is_none())
    }

    /// Whether `principal` is still valid under the current config (for long-lived
    /// connections such as the WebSocket).
    #[must_use]
    pub fn still_valid(&self, principal: &Principal) -> bool {
        let config = self.inner.config.config();
        match &principal.via {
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
                        active_user(&config, &s.user).is_some_and(|u| {
                            u.role == principal.role && pending_of(&config, u).is_none()
                        })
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
        let mut state = lock(&self.inner.two_factor);
        state
            .enrolments
            .retain(|user, _| active_user(&config, user).is_some());
        state
            .used_steps
            .retain(|user, _| active_user(&config, user).is_some_and(|u| u.totp.is_some()));
    }

    /// Starts (or restarts) the two-factor setup of `user` with `secret`.
    pub(crate) fn start_enrolment(&self, user: &str, secret: Vec<u8>) {
        let now = Instant::now();
        let mut state = lock(&self.inner.two_factor);
        state
            .enrolments
            .retain(|_, e| now.duration_since(e.started) < ENROLMENT_TTL);
        if state.enrolments.len() >= MAX_ENTRIES {
            return;
        }
        state.enrolments.insert(
            user.to_owned(),
            Enrolment {
                secret: zeroize::Zeroizing::new(secret),
                started: now,
            },
        );
    }

    /// The secret of the started setup of `user` when `code` is valid for it; the setup
    /// ends and the step counts as used. `Err(true)` when there is no (live) setup,
    /// `Err(false)` for a wrong code.
    pub(crate) fn confirm_enrolment(
        &self,
        user: &str,
        code: &str,
        now_step: u64,
    ) -> Result<Vec<u8>, bool> {
        let mut state = lock(&self.inner.two_factor);
        let live = state
            .enrolments
            .get(user)
            .filter(|e| e.started.elapsed() < ENROLMENT_TTL);
        let Some(enrolment) = live else {
            state.enrolments.remove(user);
            return Err(true);
        };
        let Some(step) = totp::verify(&enrolment.secret, code, now_step, None) else {
            return Err(false);
        };
        let secret = enrolment.secret.to_vec();
        state.enrolments.remove(user);
        record_step(&mut state, user, step);
        Ok(secret)
    }

    /// Checks a TOTP `code` of `user` against `key` and, when valid and not used before,
    /// records its step (atomically, so two parallel logins cannot both use one code).
    pub(crate) fn accept_totp(&self, user: &str, key: &[u8], code: &str, now_step: u64) -> bool {
        let mut state = lock(&self.inner.two_factor);
        let last = state.used_steps.get(user).copied();
        match totp::verify(key, code, now_step, last) {
            Some(step) => {
                record_step(&mut state, user, step);
                true
            }
            None => false,
        }
    }

    /// Forgets the used steps and the started setup of `user` (2FA turned off or reset).
    pub(crate) fn forget_two_factor(&self, user: &str) {
        let mut state = lock(&self.inner.two_factor);
        state.used_steps.remove(user);
        state.enrolments.remove(user);
    }

    /// Whether an enabled user still has to replace the initial [`DEFAULT_PASSWORD`]: a
    /// user flagged `must_change_password` whose hash verifies the default password. Each
    /// hash is verified once and remembered.
    pub async fn default_password_in_use(&self) -> bool {
        let candidates: Vec<String> = self
            .inner
            .config
            .config()
            .users
            .iter()
            .filter(|u| u.enabled && u.must_change_password)
            .map(|u| u.password_hash.clone())
            .collect();
        for hash in candidates {
            let known = lock(&self.inner.default_hashes).get(&hash).copied();
            let is_default = match known {
                Some(v) => v,
                None => {
                    let v = password::verify(DEFAULT_PASSWORD.to_owned(), Some(hash.clone())).await;
                    let mut memo = lock(&self.inner.default_hashes);
                    if memo.len() >= MAX_ENTRIES {
                        memo.clear();
                    }
                    memo.insert(hash, v);
                    v
                }
            };
            if is_default {
                return true;
            }
        }
        false
    }
}

fn record_step(state: &mut TwoFactorState, user: &str, step: u64) {
    if state.used_steps.len() >= MAX_ENTRIES && !state.used_steps.contains_key(user) {
        state.used_steps.clear();
    }
    let entry = state.used_steps.entry(user.to_owned()).or_insert(step);
    *entry = (*entry).max(step);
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
pub(crate) fn allowed_from(allow: &[IpRule], ip: Option<IpAddr>) -> bool {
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
        pending: None,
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
        let allow: Vec<IpRule> = vec!["10.0.0.0/8".parse().unwrap()];
        assert!(allowed_from(&[], None));
        assert!(allowed_from(&allow, Some("10.1.1.1".parse().unwrap())));
        assert!(!allowed_from(&allow, Some("192.0.2.1".parse().unwrap())));
        assert!(!allowed_from(&allow, None));
    }
}
