//! DRM (AD-67): common encryption of HLS-fMP4 and DASH outputs with keys from a key
//! provider. gammity never issues licences; the ClearKey licence endpoint
//! (`settings.clearkey_licence`) is for tests.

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
}

impl DrmProvider {
    /// The provider id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Static(p) => &p.id,
        }
    }

    /// The type name (`static`).
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Static(_) => "static",
        }
    }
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
    pub systems: Vec<DrmSystem>,
    /// A new key every `rotate_s` seconds of media (needs a provider with more than one
    /// key); 0 keeps one key. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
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
    /// Apple FairPlay (needs a key provider that returns `skd://` key URIs; not available
    /// with the `static` provider).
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
