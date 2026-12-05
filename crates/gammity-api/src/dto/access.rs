//! Types of the signed viewer token endpoints (`/access/signed/...`, see
//! `docs/viewer-tokens.md`).

use gammity_config::model::SigningAlg;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The state of a key at the moment of the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SigningKeyState {
    /// New tokens are signed with it.
    Signing,
    /// It checks tokens (and can sign) but is not the key new tokens get.
    Active,
    /// It checks tokens until its `retire_at`, then no longer.
    Retiring,
    /// It no longer checks tokens; it can be removed.
    Retired,
}

/// A key of a signed backend, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SigningKeyInfo {
    /// Key id (the `kid` header of the tokens it signs).
    pub kid: String,
    /// The algorithm.
    pub alg: SigningAlg,
    /// The JWT `alg` of its tokens: `HS256` or `EdDSA`.
    pub jwt_alg: String,
    /// Where the key stands now.
    pub state: SigningKeyState,
    /// Whether gammity holds the secret (or private key) and can sign with it.
    pub can_sign: bool,
    /// The Ed25519 public key, base64url (absent for `hs256`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub public_key: Option<String>,
    /// Created, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub created: Option<u64>,
    /// From this Unix time (seconds) the key no longer checks tokens.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub retire_at: Option<u64>,
}

/// A signed backend as `GET /access/signed` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignedBackendInfo {
    /// Backend id.
    pub id: String,
    /// Its keys, in config order.
    pub keys: Vec<SigningKeyInfo>,
    /// Number of revoked token ids.
    pub revoked: usize,
    /// Why the backend cannot be used, when it cannot (for example an unresolvable secret):
    /// every client is then refused.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub problem: Option<String>,
    /// The policies that use it (`auth.play`, `streams[news].play`, ...).
    pub used_by: Vec<String>,
}

/// Body of `POST /access/signed`: a new signed backend with a generated key.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSignedBackend {
    /// Backend id; default `viewers` (or `viewers-2`, ... when taken).
    #[serde(default)]
    pub id: Option<String>,
    /// Algorithm of the first key; default `hs256`.
    #[serde(default)]
    pub alg: Option<SigningAlg>,
    /// Also make it the backend of the default play policy (`auth.play.backend`).
    #[serde(default)]
    pub use_for_play: bool,
}

/// Body of `POST /access/signed/{id}/keys`: a key rotation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateSigningKey {
    /// Algorithm of the new key; default that of the current signing key.
    #[serde(default)]
    pub alg: Option<SigningAlg>,
    /// How long the keys in use until now keep checking tokens, in seconds (default 86400, at
    /// most 31536000). Make it at least the lifetime of the tokens you issue; `0` retires them
    /// at once (every issued token stops working).
    #[serde(default)]
    pub overlap_s: Option<u64>,
}

/// Answer of a key change: the backend as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignedBackendWrite {
    /// The backend.
    pub backend: SignedBackendInfo,
    /// The new short config revision.
    pub revision: String,
}

/// Answer of `POST /access/signed/{id}/keys/{kid}/secret`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SigningKeySecret {
    /// Key id.
    pub kid: String,
    /// The algorithm.
    pub alg: SigningAlg,
    /// `hs256`: the shared secret (its UTF-8 bytes are the HMAC key). `ed25519`: the private
    /// key, the 32-byte seed in base64url. A key kept in the environment is shown as its
    /// `${env:NAME}` reference, never as the value (and without `private_key_pem`).
    pub secret: String,
    /// `ed25519`: the private key as PKCS#8 PEM, for libraries that read PEM (PHP sodium
    /// takes the seed, PyJWT and openssl take PEM).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub private_key_pem: Option<String>,
}

/// Body of `POST /access/signed/{id}/sign`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SignTokenRequest {
    /// The viewer id (`sub`).
    #[serde(default)]
    pub viewer: Option<String>,
    /// The streams the token opens (ids, `*`, or prefixes like `sport-*`); absent: all.
    #[serde(default)]
    pub streams: Option<Vec<String>>,
    /// Lifetime in seconds (default 3600, at most 31536000).
    #[serde(default)]
    pub ttl_s: Option<u64>,
    /// Bind the token to this client address, network or range.
    #[serde(default)]
    pub ip: Option<String>,
    /// Most streams the viewer may watch at once.
    #[serde(default)]
    pub max_streams: Option<u32>,
    /// Bind the token to one play session (claim `bind: "session"`): the first session binds
    /// it to its client and every other client is refused.
    #[serde(default)]
    pub bind_session: Option<bool>,
    /// Token id (`jti`) for revocation; default a random one.
    #[serde(default)]
    pub jti: Option<String>,
}

/// Answer of `POST /access/signed/{id}/sign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignedToken {
    /// The token: put it in `?token=` (HTTP, RTMP, RTSP) or in the `s` field of an SRT stream
    /// id.
    pub token: String,
    /// The key that signed it.
    pub kid: String,
    /// Expiry, Unix seconds.
    pub expires: u64,
    /// The token id.
    pub jti: String,
}

/// Body of `POST /access/signed/{id}/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeToken {
    /// The token id (`jti`) to refuse from now on.
    pub jti: String,
}
