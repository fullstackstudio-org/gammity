//! Authentication, users, API tokens and stream access policy.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    defaults::{self as d, is_default, is_false},
    net::Cidr,
};
use crate::secret::Secret;

/// Authentication and default stream access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Auth {
    /// Lifetime of a dashboard session in seconds.
    #[serde(skip_serializing_if = "d::session_ttl_s::is")]
    #[schemars(transform = d::session_ttl_s::schema)]
    #[schemars(range(min = 1))]
    pub session_ttl_s: u32,
    /// Maximum login attempts per minute per IP address.
    #[serde(skip_serializing_if = "d::login_rate_limit::is")]
    #[schemars(transform = d::login_rate_limit::schema)]
    #[schemars(range(min = 1))]
    pub login_rate_limit: u32,
    /// Default access policy for stream delivery; a stream can override it.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlayPolicy>)]
    pub play: PlayPolicy,
    /// Default access policy for senders that publish to SRT listener inputs; an input can
    /// override it with its own `publish`. Only `allow`, `deny` and `backend` apply.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlayPolicy>)]
    pub publish: PlayPolicy,
    /// Access backends that a `play` or `publish` policy can name in `backend`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<AuthBackend>,
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            session_ttl_s: d::session_ttl_s::get(),
            login_rate_limit: d::login_rate_limit::get(),
            play: PlayPolicy::default(),
            publish: PlayPolicy::default(),
            backends: Vec::new(),
        }
    }
}

/// What a client must present to receive a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlayRequire {
    /// Nothing beyond the allow/deny lists.
    #[default]
    None,
    /// A valid signed token in the URL.
    Token,
    /// A logged-in user.
    User,
}

/// Access policy for stream delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct PlayPolicy {
    /// Networks that may play. Empty means everyone (subject to `deny` and `require`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<Cidr>,
    /// Networks that may never play. Wins over `allow`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<Cidr>,
    /// What the client must present.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlayRequire>)]
    pub require: PlayRequire,
    /// HMAC secret for tokens (required when `require` is `token`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_secret: Option<Secret>,
    /// Lifetime of a token in seconds.
    #[serde(skip_serializing_if = "d::token_ttl_s::is")]
    #[schemars(transform = d::token_ttl_s::schema)]
    #[schemars(range(min = 1))]
    pub token_ttl_s: u32,
    /// Bind tokens to the client IP address.
    #[serde(skip_serializing_if = "is_false")]
    pub token_bind_ip: bool,
    /// Id of an entry in `auth.backends` that must also admit the client. It is asked after
    /// the address lists and `require` admitted the client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

impl Default for PlayPolicy {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            deny: Vec::new(),
            require: PlayRequire::None,
            token_secret: None,
            token_ttl_s: d::token_ttl_s::get(),
            token_bind_ip: false,
            backend: None,
        }
    }
}

/// Role of a user or API token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Full access.
    Admin,
    /// Read access plus stream actions (restart, switch input, close sessions, refresh EPG);
    /// no config or user changes.
    Operator,
    /// Read-only access; secrets are redacted.
    Observer,
    /// Access to stream delivery only (play routes with `require: "user"`); no API.
    Stream,
}

/// A dashboard/API user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct User {
    /// Unique user name.
    pub name: String,
    /// Argon2id hash in PHC format; create one with `gammity hash-password`.
    pub password_hash: String,
    /// Role of the user.
    pub role: Role,
    /// Disabled users cannot log in.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Networks the user may log in from. Empty means anywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<Cidr>,
}

/// An API token for scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiToken {
    /// Unique token name.
    pub name: String,
    /// SHA-256 of the token, as 64 hexadecimal characters.
    pub token_hash: String,
    /// Role of the token.
    pub role: Role,
}

/// An access backend. The `type` key selects the variant. See `docs/auth-backend.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthBackend {
    /// Asks an HTTP endpoint (for example a PHP script) about every client.
    Http(HttpAuthBackend),
    /// A fixed list of tokens and users in the config.
    Static(StaticAuthBackend),
}

impl AuthBackend {
    /// The backend id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Http(b) => &b.id,
            Self::Static(b) => &b.id,
        }
    }

    /// Seconds between re-checks of running sessions (0 = off).
    #[must_use]
    pub fn recheck_s(&self) -> u32 {
        match self {
            Self::Http(b) => b.recheck_s,
            Self::Static(b) => b.recheck_s,
        }
    }
}

/// HTTP method of an HTTP access backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum AuthMethod {
    /// Fields in the query string.
    #[default]
    Get,
    /// Fields in the body (see `format`).
    Post,
}

/// Body format of a `POST` to an HTTP access backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthFormat {
    /// `application/x-www-form-urlencoded` (PHP `$_POST`).
    #[default]
    Form,
    /// A JSON object with string values.
    Json,
}

/// What a client gets when an HTTP access backend cannot be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthOnError {
    /// Refuse the client (fail closed).
    #[default]
    Deny,
    /// Admit the client (fail open).
    Allow,
}

/// An HTTP access backend: 200 admits, 401/403 refuse, anything else (or no answer within
/// `timeout_ms`) follows `on_error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpAuthBackend {
    /// Unique backend id.
    pub id: String,
    /// `http://` or `https://` URL of the endpoint.
    pub url: String,
    /// HTTP method.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AuthMethod>)]
    pub method: AuthMethod,
    /// Body format for `POST`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AuthFormat>)]
    pub format: AuthFormat,
    /// How long to wait for an answer, in milliseconds.
    #[serde(
        default = "d::auth_timeout_ms::get",
        skip_serializing_if = "d::auth_timeout_ms::is"
    )]
    #[schemars(transform = d::auth_timeout_ms::schema)]
    #[schemars(range(min = 1, max = 60000))]
    pub timeout_ms: u32,
    /// Seconds an admission is remembered (0 = ask on every connection).
    #[serde(
        default = "d::auth_cache_s::get",
        skip_serializing_if = "d::auth_cache_s::is"
    )]
    #[schemars(transform = d::auth_cache_s::schema)]
    pub cache_s: u32,
    /// Seconds a refusal is remembered (0 = ask on every connection).
    #[serde(
        default = "d::auth_deny_cache_s::get",
        skip_serializing_if = "d::auth_deny_cache_s::is"
    )]
    #[schemars(transform = d::auth_deny_cache_s::schema)]
    pub deny_cache_s: u32,
    /// What happens when the backend fails or does not answer in time.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AuthOnError>)]
    pub on_error: AuthOnError,
    /// Extra request headers (for example `Authorization`); the values are secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Seconds between re-checks of running sessions; a refusal closes the session with the
    /// reason `access_revoked` (0 = off).
    #[serde(default, skip_serializing_if = "is_default")]
    pub recheck_s: u32,
    /// Most requests to this backend in flight at the same time; further clients wait.
    #[serde(
        default = "d::auth_max_concurrency::get",
        skip_serializing_if = "d::auth_max_concurrency::is"
    )]
    #[schemars(transform = d::auth_max_concurrency::schema)]
    #[schemars(range(min = 1, max = 1024))]
    pub max_concurrency: u32,
}

/// A static access backend: tokens and users listed in the config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticAuthBackend {
    /// Unique backend id.
    pub id: String,
    /// Named groups of stream ids that tokens and users can refer to.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packages: BTreeMap<String, Vec<String>>,
    /// Accepted tokens (`?token=` on HTTP, `s=` in an SRT stream id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<StaticToken>,
    /// Accepted users: a gammity user (dashboard session or API token) of this name, or a
    /// client presenting the name and password (`?user=&password=` on HTTP, `u=` and `s=` in
    /// an SRT stream id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<StaticUser>,
    /// Seconds between re-checks of running sessions, so that an entry that expired or was
    /// removed closes them (0 = off).
    #[serde(default, skip_serializing_if = "is_default")]
    pub recheck_s: u32,
}

/// A token of a static access backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticToken {
    /// The token value.
    pub token: Secret,
    /// User name recorded in the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Streams this token is valid for. With `packages` also empty: all streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
    /// Packages (of the backend) this token is valid for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Expiry as Unix time in seconds; from then on the token is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
}

/// A user of a static access backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticUser {
    /// User name.
    pub name: String,
    /// Password for clients that log in with name and password. Without it only a gammity
    /// user of this name (dashboard session or API token) matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Streams this user may access. With `packages` also empty: all streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
    /// Packages (of the backend) this user may access.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Expiry as Unix time in seconds; from then on the user is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
}
