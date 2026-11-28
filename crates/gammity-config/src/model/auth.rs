//! Authentication, users, API tokens and stream access policy.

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
    /// Reserved for external authentication backends. Must be absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<serde_json::Value>,
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            session_ttl_s: d::session_ttl_s::get(),
            login_rate_limit: d::login_rate_limit::get(),
            play: PlayPolicy::default(),
            backend: None,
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
