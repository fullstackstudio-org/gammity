//! DRM (AD-67): common encryption of HLS-fMP4 and DASH outputs with keys from a key
//! provider. gammity never issues licences; the ClearKey licence endpoint
//! (`settings.clearkey_licence`) is for tests.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use super::net::Cidr;
use crate::secret::Secret;

/// Top-level `drm`: the key providers that outputs with `drm` name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrmConfig {
    /// Key providers. Ids are unique; an output's `drm.provider` names one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<DrmProvider>,
}

/// A key provider. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DrmProvider {
    /// Keys written in the configuration (ClearKey tests, simple setups with a DRM service
    /// that was given the same keys).
    Static(StaticDrmProvider),
    /// A key server that speaks CPIX (DASH-IF Content Protection Information Exchange,
    /// version 2.3), plain or as SPEKE v2: BuyDRM KeyOS, Axinom, EZDRM, DRMtoday, PallyCon,
    /// Irdeto, Verimatrix and others. Content keys, Widevine and PlayReady `pssh` data and
    /// FairPlay key URIs come from its answer.
    Cpix(CpixDrmProvider),
    /// The Widevine Common Encryption key API (signed JSON requests): Widevine keys and
    /// `pssh` data only.
    Widevine(WidevineDrmProvider),
    /// PlayReady keys derived from a key seed (the PlayReady key seed algorithm): no
    /// network; the PlayReady header names the licence server.
    Playready(PlayreadyDrmProvider),
}

impl DrmProvider {
    /// The provider id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Static(p) => &p.id,
            Self::Cpix(p) => &p.id,
            Self::Widevine(p) => &p.id,
            Self::Playready(p) => &p.id,
        }
    }

    /// The type name (`static`, `cpix`, `widevine`, `playready`).
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Static(_) => "static",
            Self::Cpix(_) => "cpix",
            Self::Widevine(_) => "widevine",
            Self::Playready(_) => "playready",
        }
    }

    /// The DRM systems an output can signal with keys of this provider.
    #[must_use]
    pub fn systems(&self) -> &'static [DrmSystem] {
        match self {
            Self::Static(_) => &[
                DrmSystem::Clearkey,
                DrmSystem::Widevine,
                DrmSystem::Playready,
            ],
            Self::Cpix(_) => &[
                DrmSystem::Widevine,
                DrmSystem::Playready,
                DrmSystem::Fairplay,
            ],
            Self::Widevine(_) => &[DrmSystem::Widevine],
            Self::Playready(_) => &[DrmSystem::Playready],
        }
    }
}

/// How a key provider that is asked over the network is asked: timeouts, retries and how
/// long the last key may be used when it does not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyFetch {
    /// Timeout of one request in seconds. Default: 10.
    #[serde(
        default = "d::drm_timeout_s::get",
        skip_serializing_if = "d::drm_timeout_s::is"
    )]
    #[schemars(transform = d::drm_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// Retries of a failed request (connection errors, timeouts, 429 and 5xx), with a
    /// growing pause. Default: 2.
    #[serde(
        default = "d::drm_retries::get",
        skip_serializing_if = "d::drm_retries::is"
    )]
    #[schemars(transform = d::drm_retries::schema)]
    pub retries: u32,
    /// While the provider fails, the last key it gave is used for new key periods for at
    /// most this many seconds after its last answer; then the output stops publishing (fail
    /// closed) until the provider answers again. Default: 600.
    #[serde(
        default = "d::drm_max_stale_s::get",
        skip_serializing_if = "d::drm_max_stale_s::is"
    )]
    #[schemars(transform = d::drm_max_stale_s::schema)]
    pub max_stale_s: u32,
}

impl Default for KeyFetch {
    fn default() -> Self {
        Self {
            timeout_s: d::drm_timeout_s::get(),
            retries: d::drm_retries::get(),
            max_stale_s: d::drm_max_stale_s::get(),
        }
    }
}

/// The dialect of a CPIX key server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CpixPreset {
    /// SPEKE v2: a CPIX 2.3 document `POST`ed with `X-Speke-Version: 2.0`.
    #[default]
    Speke,
    /// BuyDRM KeyOS: CPIX 2.3 to `https://cpix.keyos.com/api/v4/getKeysNoEncryption` with
    /// the KeyOS JSON web token as the `auth-token` query parameter (`token`).
    Buydrm,
    /// A plain CPIX 2.3 document without SPEKE headers.
    Cpix,
}

impl CpixPreset {
    /// The name in the configuration.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Speke => "speke",
            Self::Buydrm => "buydrm",
            Self::Cpix => "cpix",
        }
    }

    /// The key server address of the preset, when it has a fixed one.
    #[must_use]
    pub fn default_url(self) -> Option<&'static str> {
        match self {
            Self::Buydrm => Some("https://cpix.keyos.com/api/v4/getKeysNoEncryption"),
            Self::Speke | Self::Cpix => None,
        }
    }
}

/// TLS of the connection to a key server: an extra trust anchor and a client certificate
/// (mutual TLS). File paths (PEM).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderTls {
    /// A CA certificate (PEM file) that the server certificate must chain to, instead of the
    /// system's trust store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
    /// The client certificate chain (PEM file) for mutual TLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert: Option<String>,
    /// The client certificate's private key (PEM file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// A `cpix` key provider (CPIX 2.3 / SPEKE v2 over HTTPS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CpixDrmProvider {
    /// Provider id.
    pub id: String,
    /// The dialect: `speke` (SPEKE v2), `buydrm` (BuyDRM KeyOS) or `cpix`. Default: `speke`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CpixPreset>)]
    pub preset: CpixPreset,
    /// The key server endpoint (`https://` only). Default: the preset's (BuyDRM:
    /// `https://cpix.keyos.com/api/v4/getKeysNoEncryption`); required otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The content id sent to the key server: `{stream}` and `{output}` are replaced by the
    /// stream and output ids. Key ids are derived from it, the key period and the provider
    /// id, so two outputs (or two nodes) with the same content id use the same keys.
    /// Default: `{stream}`.
    #[serde(
        default = "d::drm_content_id::get",
        skip_serializing_if = "d::drm_content_id::is"
    )]
    #[schemars(transform = d::drm_content_id::schema)]
    pub content_id: String,
    /// BuyDRM: the KeyOS JSON web token (`auth-token`); other presets:
    /// `Authorization: Bearer <token>`. Shown as `***` by the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// HTTP basic authentication: the user name (with `password`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// HTTP basic authentication: the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Extra request headers (an API key header, ...). Values may be secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// TLS: a CA and a client certificate (mutual TLS). Default: the system's trust store,
    /// no client certificate.
    #[serde(default, skip_serializing_if = "is_default")]
    pub tls: ProviderTls,
    /// Timeouts, retries and the stale limit.
    #[serde(flatten)]
    pub fetch: KeyFetch,
}

/// A `widevine` key provider: the Widevine Common Encryption key API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WidevineDrmProvider {
    /// Provider id.
    pub id: String,
    /// The key API endpoint (`https://` only), for example
    /// `https://license.uat.widevine.com/cenc/getcontentkey/<signer>`.
    pub url: String,
    /// The signer (provider) name Widevine gave you.
    pub signer: String,
    /// The AES request signing key: 32 or 64 hex digits (AES-128 or AES-256). Shown as `***`.
    pub signing_key: Secret,
    /// The AES request signing IV: 32 hex digits. Shown as `***`.
    pub signing_iv: Secret,
    /// The content id (`{stream}`, `{output}` replaced). Default: `{stream}`.
    #[serde(
        default = "d::drm_content_id::get",
        skip_serializing_if = "d::drm_content_id::is"
    )]
    #[schemars(transform = d::drm_content_id::schema)]
    pub content_id: String,
    /// The Widevine track type whose key encrypts every track of the output (`SD`, `HD`,
    /// `UHD1`, `UHD2`, `AUDIO`): the packager uses one key for all tracks, and the
    /// licence policy of that type applies to them. Default: `SD`.
    #[serde(
        default = "d::widevine_track_type::get",
        skip_serializing_if = "d::widevine_track_type::is"
    )]
    #[schemars(transform = d::widevine_track_type::schema)]
    pub track_type: String,
    /// The licence policy name sent with the request. Default: empty (the default policy).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub policy: String,
    /// Timeouts, retries and the stale limit.
    #[serde(flatten)]
    pub fetch: KeyFetch,
}

/// A `playready` key provider: keys derived from a key seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayreadyDrmProvider {
    /// Provider id.
    pub id: String,
    /// The key seed (base64, at least 30 bytes; the first 30 are used), the secret that the
    /// PlayReady licence server shares. Shown as `***`.
    pub key_seed: Secret,
    /// The licence acquisition URL written into the PlayReady header (`LA_URL`).
    pub la_url: String,
    /// The content id from which key ids are derived (`{stream}`, `{output}` replaced).
    /// Default: `{stream}`.
    #[serde(
        default = "d::drm_content_id::get",
        skip_serializing_if = "d::drm_content_id::is"
    )]
    #[schemars(transform = d::drm_content_id::schema)]
    pub content_id: String,
}

/// A `static` key provider: content keys and their key ids in the configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticDrmProvider {
    /// Provider id.
    pub id: String,
    /// The content keys, at least one. An output with `rotate_s` uses them in turn (key
    /// period `p` uses key `p` modulo their number); otherwise only the first one.
    pub keys: Vec<StaticKey>,
    /// System-specific `pssh` data that the DRM service made for these keys (base64 of the
    /// data inside the `pssh` box: a Widevine `WidevinePsshData`, a PlayReady object). An
    /// output that signals `widevine` or `playready` needs the data of that system.
    #[serde(default, skip_serializing_if = "is_default")]
    pub pssh: PsshData,
}

/// One content key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticKey {
    /// The key id: 32 hex digits, or a UUID (`8-4-4-4-12`).
    pub key_id: String,
    /// The AES-128 content key: 32 hex digits (or an `${env:NAME}` reference). Shown as
    /// `***` by the API.
    pub key: Secret,
}

/// `pssh` data per system (base64).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PsshData {
    /// Widevine `pssh` data (base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widevine: Option<String>,
    /// PlayReady `pssh` data: the PlayReady object (base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playready: Option<String>,
}

/// Common encryption of an HLS (fMP4) or DASH output (AD-67).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputDrm {
    /// Id of the key provider (`drm.providers[].id`).
    pub provider: String,
    /// The protection scheme. Default: `cenc`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<DrmScheme>)]
    pub scheme: DrmScheme,
    /// The DRM systems signalled in the manifest or playlists. Default: `["clearkey"]`.
    #[serde(
        default = "default_systems",
        skip_serializing_if = "is_default_systems"
    )]
    #[schemars(extend("default" = ["clearkey"]))]
    pub systems: Vec<DrmSystem>,
    /// A new key every `rotate_s` seconds of media (needs a provider with more than one
    /// key); 0 keeps one key. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(extend("default" = 0))]
    pub rotate_s: u32,
}

fn default_systems() -> Vec<DrmSystem> {
    vec![DrmSystem::Clearkey]
}

#[allow(clippy::ptr_arg)]
fn is_default_systems(v: &Vec<DrmSystem>) -> bool {
    *v == default_systems()
}

/// The protection scheme of common encryption (ISO/IEC 23001-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DrmScheme {
    /// AES-128-CTR (`SAMPLE-AES-CTR` in HLS): Widevine, PlayReady, ClearKey in DASH.
    #[default]
    Cenc,
    /// AES-128-CBC with a 1:9 pattern (`SAMPLE-AES` in HLS): FairPlay, and Widevine and
    /// PlayReady on newer devices.
    Cbcs,
}

impl DrmScheme {
    /// The name (`cenc`, `cbcs`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cenc => "cenc",
            Self::Cbcs => "cbcs",
        }
    }
}

/// A DRM system that an output signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DrmSystem {
    /// W3C ClearKey: the key itself from the ClearKey licence endpoint
    /// (`settings.clearkey_licence`). For tests.
    Clearkey,
    /// Google Widevine (needs the provider's Widevine `pssh` data).
    Widevine,
    /// Microsoft PlayReady (needs the provider's PlayReady object).
    Playready,
    /// Apple FairPlay (needs a `cpix` key provider that returns `skd://` key URIs, and the
    /// `cbcs` scheme).
    Fairplay,
}

impl DrmSystem {
    /// The name in the configuration.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clearkey => "clearkey",
            Self::Widevine => "widevine",
            Self::Playready => "playready",
            Self::Fairplay => "fairplay",
        }
    }
}

/// `settings.clearkey_licence`: the ClearKey licence endpoint of the HLS and DASH outputs
/// with `drm` (`{path}/clearkey`, and `{path}/drm/{kid}.key` for HLS). It hands out the
/// content keys in the clear: for tests and players under your control only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClearKeyLicence {
    /// Networks whose clients get keys (after the output's own access check). Default:
    /// loopback only (`127.0.0.0/8`, `::1`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<Cidr>,
}
