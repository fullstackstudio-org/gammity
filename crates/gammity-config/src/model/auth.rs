//! Authentication, users, API tokens and stream access policy.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    defaults::{self as d, is_default},
    net::IpRule,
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
    /// How many days "Keep me signed in" keeps a dashboard login, counted from its last use:
    /// a browser that comes back within that time gets a new session without the password
    /// (and without the second factor it gave at the login). `0` turns the option off and
    /// ends every remembered login at its next use.
    #[serde(skip_serializing_if = "d::remember_days::is")]
    #[schemars(transform = d::remember_days::schema)]
    #[schemars(range(max = 365))]
    pub remember_days: u32,
    /// Default access policy for stream delivery; a stream can override it.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlayPolicy>)]
    pub play: PlayPolicy,
    /// Default access policy for senders that publish to SRT listener inputs; an input can
    /// override it with its own `publish`. Only `allow` and `backend` apply.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlayPolicy>)]
    pub publish: PlayPolicy,
    /// Access backends that a `play` or `publish` policy can name in `backend`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<AuthBackend>,
    /// Who has to sign in with a second step from an authenticator app. Optional lets every
    /// user set it up; a user who has to but has not set it up yet can only do so after signing in.
    ///
    /// Written as `false` (optional), `"admins"` or `"all"`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Require2fa>)]
    pub require_2fa: Require2fa,
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            session_ttl_s: d::session_ttl_s::get(),
            login_rate_limit: d::login_rate_limit::get(),
            remember_days: d::remember_days::get(),
            play: PlayPolicy::default(),
            publish: PlayPolicy::default(),
            backends: Vec::new(),
            require_2fa: Require2fa::Off,
        }
    }
}

/// Who must use two-factor authentication (`auth.require_2fa`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Require2fa {
    /// Nobody is forced (JSON `false`).
    #[default]
    Off,
    /// Users with the admin role (JSON `"admins"`).
    Admins,
    /// Every user with dashboard access (JSON `"all"`; not the stream role).
    All,
}

impl Require2fa {
    /// Whether a user with `role` must use two-factor authentication.
    #[must_use]
    pub fn applies_to(self, role: Role) -> bool {
        match self {
            Self::Off => false,
            Self::Admins => role == Role::Admin,
            // The stream role has no dashboard to set it up in.
            Self::All => role != Role::Stream,
        }
    }
}

impl Serialize for Require2fa {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => s.serialize_bool(false),
            Self::Admins => s.serialize_str("admins"),
            Self::All => s.serialize_str("all"),
        }
    }
}

impl<'de> Deserialize<'de> for Require2fa {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Require2fa;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("false, \"admins\" or \"all\"")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Require2fa, E> {
                if v {
                    Err(E::invalid_value(serde::de::Unexpected::Bool(true), &self))
                } else {
                    Ok(Require2fa::Off)
                }
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Require2fa, E> {
                match v {
                    "admins" => Ok(Require2fa::Admins),
                    "all" => Ok(Require2fa::All),
                    _ => Err(E::invalid_value(serde::de::Unexpected::Str(v), &self)),
                }
            }
        }
        d.deserialize_any(Visitor)
    }
}

impl JsonSchema for Require2fa {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Require2fa".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "Who must use two-factor authentication: `false` (nobody is forced), `\"admins\"` or `\"all\"`.",
            "anyOf": [
                { "type": "boolean", "const": false },
                { "type": "string", "enum": ["admins", "all"] }
            ]
        })
    }
}

/// What a client must present to receive a stream (besides the allow list and the backend).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlayRequire {
    /// Anyone who passes the allow list, without signing in.
    #[default]
    None,
    /// Only users who are signed in.
    User,
}

/// Access policy for stream delivery. The checks run in this order and the first refusal
/// wins: the `allow` list, `require`, then the `backend`. See `docs/auth-backend.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct PlayPolicy {
    /// Addresses that may connect: single addresses, networks (`10.0.0.0/24`) and ranges
    /// (`10.0.0.5-10.0.0.20`), IPv4 and IPv6. Empty means everyone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<IpRule>,
    /// Whether the client must be signed in, or anyone may connect.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlayRequire>)]
    pub require: PlayRequire,
    /// A second check: this access backend must also let the client in. It is asked after the
    /// allow list and the sign-in requirement.
    ///
    /// The id of an entry in `auth.backends`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

impl Default for PlayPolicy {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            require: PlayRequire::None,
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
    pub allow: Vec<IpRule>,
    /// The user has to choose a new password at the next login; until then the session can
    /// only change the password. Set for the default `admin` account created at the first
    /// start and by `gammity user reset-password`.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub must_change_password: bool,
    /// Two-factor authentication (TOTP) of the user, set up from the dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp: Option<UserTotp>,
}

/// The TOTP second factor of a user (RFC 6238: SHA-1, 6 digits, 30-second steps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserTotp {
    /// The shared secret, base32 (RFC 4648, at least 16 bytes once decoded).
    pub secret: Secret,
    /// SHA-256 hashes (64 hexadecimal characters) of the unused one-time recovery codes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovery_codes: Vec<String>,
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
    /// Signed, expiring viewer tokens: middleware or a CMS signs a token with a key of this
    /// backend and gammity checks it offline. See `docs/viewer-tokens.md`.
    Signed(SignedAuthBackend),
}

impl AuthBackend {
    /// The backend id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Http(b) => &b.id,
            Self::Static(b) => &b.id,
            Self::Signed(b) => &b.id,
        }
    }

    /// Seconds between re-checks of running sessions (0 = off).
    #[must_use]
    pub fn recheck_s(&self) -> u32 {
        match self {
            Self::Http(b) => b.recheck_s,
            Self::Static(b) => b.recheck_s,
            Self::Signed(b) => b.recheck_s,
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

/// An HTTP access backend: 200 admits and any 4xx refuses (the client gets 401, 403, 404 or
/// 429 as sent, every other 4xx is a 403). A 5xx, a redirect, any other 2xx, an unreadable JSON
/// body, a transport error or no answer within `timeout_ms` follows `on_error`.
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
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the request, so the receiver can check that gammity sent it. Optional;
    /// see docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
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
    /// Streams this token is valid for. Empty: all streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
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
    /// Streams this user may access. Empty: all streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
    /// Expiry as Unix time in seconds; from then on the user is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
}

/// Signing algorithm of a viewer token key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SigningAlg {
    /// HMAC-SHA256 with a shared secret (JWT `HS256`): whoever signs also holds the secret.
    #[default]
    Hs256,
    /// Ed25519 signatures (JWT `EdDSA`): gammity only needs the public key to check them.
    Ed25519,
}

/// A key of a signed backend. Tokens name the key that signed them in their `kid` header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SigningKey {
    /// Key id: letters, digits, `.`, `_` and `-`, at most 64 characters; unique in the backend.
    pub kid: String,
    /// The algorithm of the key.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SigningAlg>)]
    pub alg: SigningAlg,
    /// `hs256`: the shared secret (at least 32 characters; its UTF-8 bytes are the HMAC key).
    /// `ed25519`: the private key, its 32-byte seed in base64url. An `ed25519` key without it
    /// only checks tokens (set `public_key`); gammity cannot sign with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// `ed25519`: the public key, 32 bytes in base64url. Derived from `secret` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// When the key was created, Unix time in seconds (informational).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
    /// From this Unix time (seconds) the key no longer checks tokens: the end of the overlap
    /// window after a rotation. Absent: the key stays valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retire_at: Option<u64>,
}

/// What happens when a viewer opens more streams than its limit allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnViewerLimit {
    /// The oldest sessions of the viewer end ("last one wins"), with the reason
    /// `replaced_by_newer_session`.
    #[default]
    KillOldest,
    /// The new session is refused (HTTP 429), the running ones go on.
    Refuse,
    /// The oldest sessions switch to `notice_stream` for `notice_s` seconds and then end
    /// (HTTP-TS; other protocols end them as `kill_oldest` does).
    Notice,
}

/// The per-viewer concurrent stream limit of a signed backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct ViewerLimits {
    /// Most streams one viewer (the token's `sub`) may watch at the same time, over all
    /// streams and protocols, for tokens without their own `max_streams` claim. `0`: no limit.
    #[serde(skip_serializing_if = "is_default")]
    pub max_streams: u32,
    /// What happens when a viewer goes over the limit.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnViewerLimit>)]
    pub on_limit: OnViewerLimit,
    /// The stream a session over the limit switches to with `on_limit: "notice"` (for example
    /// a looping file saying "You are watching on another device").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_stream: Option<String>,
    /// How long the notice plays before the session ends, in seconds.
    #[serde(skip_serializing_if = "d::notice_s::is")]
    #[schemars(transform = d::notice_s::schema)]
    #[schemars(range(min = 1, max = 86400))]
    pub notice_s: u32,
}

impl Default for ViewerLimits {
    fn default() -> Self {
        Self {
            max_streams: 0,
            on_limit: OnViewerLimit::KillOldest,
            notice_stream: None,
            notice_s: d::notice_s::get(),
        }
    }
}

/// A signed backend: viewer tokens (JWT, `HS256` or `EdDSA`) signed with one of its keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SignedAuthBackend {
    /// Unique backend id.
    pub id: String,
    /// The keys. New tokens are signed with the last key that can sign and is not retiring;
    /// every key that is not retired checks tokens, so tokens signed before a rotation stay
    /// valid until the old key's `retire_at`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<SigningKey>,
    /// Revoked token ids (the `jti` claim): refused, and running sessions end at their next
    /// re-check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked: Vec<String>,
    /// Clock skew allowed on `exp` and `nbf`, in seconds.
    #[serde(
        default = "d::token_leeway_s::get",
        skip_serializing_if = "d::token_leeway_s::is"
    )]
    #[schemars(transform = d::token_leeway_s::schema)]
    #[schemars(range(max = 3600))]
    pub leeway_s: u32,
    /// Tokens must carry a viewer id (`sub`).
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub require_viewer: bool,
    /// End a running session when its token expires. When off, `exp` only limits when a
    /// session may start.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub close_at_expiry: bool,
    /// Seconds between re-checks of running sessions: a token that was revoked or whose key
    /// retired ends them with `access_revoked` (0 = off).
    #[serde(
        default = "d::signed_recheck_s::get",
        skip_serializing_if = "d::signed_recheck_s::is"
    )]
    #[schemars(transform = d::signed_recheck_s::schema)]
    pub recheck_s: u32,
    /// The per-viewer concurrent stream limit.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ViewerLimits>)]
    pub limits: ViewerLimits,
}

impl SignedAuthBackend {
    /// A backend with `id` and these keys, everything else at its default.
    #[must_use]
    pub fn new(id: impl Into<String>, keys: Vec<SigningKey>) -> Self {
        Self {
            id: id.into(),
            keys,
            revoked: Vec::new(),
            leeway_s: d::token_leeway_s::get(),
            require_viewer: false,
            close_at_expiry: false,
            recheck_s: d::signed_recheck_s::get(),
            limits: ViewerLimits::default(),
        }
    }
}
