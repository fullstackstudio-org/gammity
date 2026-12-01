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
//!   the next request after a reload; [`AuthState::prune`] also frees their memory. A session
//!   also ends once its user's credentials changed since its login ([`credential_fingerprint`]),
//!   except the session that changed them itself.
//! - The default password is only accepted from local networks ([`is_local_network`]); wrong
//!   second-factor codes are also limited per user ([`MAX_CODE_FAILURES`]).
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
use std::sync::atomic::{AtomicBool, Ordering};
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
/// Consecutive wrong second-factor codes of one user (from any address) before the user's
/// codes are refused for [`CODE_LOCK`].
pub const MAX_CODE_FAILURES: u32 = 10;
/// How long the codes of a user are refused after [`MAX_CODE_FAILURES`].
pub const CODE_LOCK: Duration = Duration::from_secs(300);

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

/// The credential fingerprint of a user: SHA-256 over the password hash, the TOTP secret
/// (or its absence) and `must_change_password`. A session keeps the fingerprint of its login;
/// when any of these changes, by whoever, the session ends (see [`session`]). The recovery
/// codes are not part of it, so using one does not end other sessions.
#[must_use]
pub fn credential_fingerprint(user: &User) -> [u8; 32] {
    let mut data = Vec::with_capacity(160);
    data.extend_from_slice(user.password_hash.as_bytes());
    data.push(0);
    match &user.totp {
        Some(t) => {
            data.push(1);
            data.extend_from_slice(t.secret.raw().as_bytes());
        }
        None => data.push(0),
    }
    data.push(0);
    data.push(u8::from(user.must_change_password));
    crypto::sha256(&data)
}

/// Whether `ip` is on a local network: loopback, private IPv4 (RFC 1918), link-local or an
/// IPv6 unique local address. The default password is only accepted from such addresses.
#[must_use]
pub fn is_local_network(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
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
    /// Consecutive wrong codes per user, and until when the user's codes are refused.
    failed_codes: HashMap<String, (u32, Option<Instant>)>,
}

#[derive(Debug)]
struct Inner {
    config: ConfigStore,
    sessions: session::SessionStore,
    limiter: rate_limit::LoginLimiter,
    /// Password checks inside a session (own password change, turning 2FA off), per user
    /// and address bucket.
    password_limiter: rate_limit::LoginLimiter<(String, IpAddr)>,
    two_factor: Mutex<TwoFactorState>,
    /// Whether a password hash is one of [`DEFAULT_PASSWORD`] (argon2 is slow, so every
    /// hash is checked once).
    default_hashes: Mutex<HashMap<String, bool>>,
    /// [`AuthState::note_forwarding`] warned already.
    forwarding_warned: AtomicBool,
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
                password_limiter: rate_limit::LoginLimiter::default(),
                two_factor: Mutex::new(TwoFactorState::default()),
                default_hashes: Mutex::new(HashMap::new()),
                forwarding_warned: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn sessions(&self) -> &session::SessionStore {
        &self.inner.sessions
    }

    pub(crate) fn limiter(&self) -> &rate_limit::LoginLimiter {
        &self.inner.limiter
    }

    pub(crate) fn password_limiter(&self) -> &rate_limit::LoginLimiter<(String, IpAddr)> {
        &self.inner.password_limiter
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
    /// [`Principal::pending`] set. A session whose user changed credentials since it started
    /// ([`credential_fingerprint`]) is ended.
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
            Some(user) if !accepts(&session, &credential_fingerprint(user)) => {
                self.inner.sessions.remove(token);
                Ok(None)
            }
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
                            u.role == principal.role
                                && pending_of(&config, u).is_none()
                                && accepts(&s, &credential_fingerprint(u))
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
            .retain(Instant::now(), |user, fingerprint| {
                active_user(&config, user)
                    .is_some_and(|u| credential_fingerprint(u) == *fingerprint)
            });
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

    /// The secret of the started setup of `user` and the step of `code` when `code` is valid
    /// for it. Nothing changes yet: [`Self::finish_enrolment`] ends the setup once the secret
    /// is stored. `Err(true)` when there is no (live) setup, `Err(false)` for a wrong code.
    pub(crate) fn check_enrolment(
        &self,
        user: &str,
        code: &str,
        now_step: u64,
    ) -> Result<(Vec<u8>, u64), bool> {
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
        Ok((enrolment.secret.to_vec(), step))
    }

    /// Ends the setup of `user` after its secret was stored; the confirming step counts as
    /// used.
    pub(crate) fn finish_enrolment(&self, user: &str, step: u64) {
        let mut state = lock(&self.inner.two_factor);
        state.enrolments.remove(user);
        record_step(&mut state, user, step);
    }

    /// `Some(retry_after)` while the second-factor codes of `user` are refused after too
    /// many wrong ones.
    pub(crate) fn codes_locked(&self, user: &str) -> Option<Duration> {
        let now = Instant::now();
        lock(&self.inner.two_factor)
            .failed_codes
            .get(user)
            .and_then(|(_, until)| *until)
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    /// Counts a wrong code of `user`; true when this one locked the user's codes.
    pub(crate) fn code_failed(&self, user: &str) -> bool {
        let mut state = lock(&self.inner.two_factor);
        if state.failed_codes.len() >= MAX_ENTRIES && !state.failed_codes.contains_key(user) {
            let now = Instant::now();
            state
                .failed_codes
                .retain(|_, (_, until)| until.is_some_and(|u| u > now));
        }
        let entry = state
            .failed_codes
            .entry(user.to_owned())
            .or_insert((0, None));
        entry.0 += 1;
        if entry.0 >= MAX_CODE_FAILURES {
            *entry = (0, Some(Instant::now() + CODE_LOCK));
            true
        } else {
            false
        }
    }

    /// A correct code of `user` clears the count of wrong ones.
    pub(crate) fn code_passed(&self, user: &str) {
        lock(&self.inner.two_factor).failed_codes.remove(user);
    }

    /// An own change of the credentials of `user` is about to be written from the session
    /// `token`: the session accepts the fingerprint of the changed `user` too (call inside the
    /// mutation, with the user as the mutation leaves it).
    pub(crate) fn expect_own_change(&self, token: &str, user: &User) {
        self.inner
            .sessions
            .set_next(token, credential_fingerprint(user));
    }

    /// Ends an own change: when it was `written` the session is replaced by a new one with the
    /// expected fingerprint (the new cookie value and CSRF token are returned), otherwise the
    /// expectation is dropped. Every other session of the user ends with the change.
    pub(crate) fn finish_own_change(
        &self,
        token: &str,
        written: bool,
    ) -> Option<session::NewLogin> {
        if written {
            self.inner
                .sessions
                .rotate(token, self.session_ttl(), Instant::now())
        } else {
            self.inner.sessions.clear_next(token);
            None
        }
    }

    /// Warns once when a request comes from a loopback peer that is not a trusted proxy but
    /// carries `X-Forwarded-For` while an account still has to change its initial password: a
    /// reverse proxy on the same host makes every client look local, so the "default password
    /// only from local networks" rule does not hold until the proxy is in
    /// `http.trusted_proxies`.
    pub fn note_forwarding(&self, peer: Option<SocketAddr>, headers: &HeaderMap) {
        if self.inner.forwarding_warned.load(Ordering::Relaxed)
            || !headers.contains_key("x-forwarded-for")
        {
            return;
        }
        let Some(peer) = peer.map(|p| p.ip().to_canonical()) else {
            return;
        };
        let config = self.inner.config.config();
        let trusted = config.http.trusted_proxies.iter().any(|c| c.contains(peer));
        let flagged = config
            .users
            .iter()
            .any(|u| u.enabled && u.must_change_password);
        if peer.is_loopback()
            && !trusted
            && flagged
            && !self.inner.forwarding_warned.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                %peer,
                "a request through a local reverse proxy (X-Forwarded-For from a loopback peer \
                 that is not in http.trusted_proxies) while an account still has its initial \
                 password: every client looks local, so the default password is accepted from \
                 anywhere; add the proxy to http.trusted_proxies and change the password"
            );
        }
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

    /// The enabled users that still have to replace the initial [`DEFAULT_PASSWORD`]: users
    /// flagged `must_change_password` whose hash verifies the default password. Each hash is
    /// verified once and remembered.
    pub async fn default_password_users(&self) -> Vec<String> {
        let candidates: Vec<(String, String)> = self
            .inner
            .config
            .config()
            .users
            .iter()
            .filter(|u| u.enabled && u.must_change_password)
            .map(|u| (u.name.clone(), u.password_hash.clone()))
            .collect();
        let mut found = Vec::new();
        for (name, hash) in candidates {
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
                found.push(name);
            }
        }
        found
    }
}

/// Whether a session counts for a user with credential fingerprint `fingerprint`: its own,
/// or the one an own change in progress is about to produce.
fn accepts(session: &session::LoginSession, fingerprint: &[u8; 32]) -> bool {
    session.fingerprint == *fingerprint || session.next_fingerprint == Some(*fingerprint)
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
