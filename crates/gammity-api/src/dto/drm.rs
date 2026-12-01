//! DRM key providers (AD-67): `GET /drm/providers` and `POST /drm/providers/{id}/test`.
//! Never a key or a credential.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One key provider and how it is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DrmProviderInfo {
    /// The provider id.
    pub id: String,
    /// `static`, `cpix`, `widevine` or `playready`.
    #[serde(rename = "type")]
    pub kind: String,
    /// `idle` (not asked yet), `ok` (the last request succeeded), `error` (the last request
    /// failed), or `invalid` (the provider cannot be set up: `error` says why).
    pub state: String,
    /// The last failure, or why the provider cannot be set up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When the last failure happened, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_ms: Option<u64>,
    /// When the provider last answered, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<u64>,
    /// Requests sent.
    pub requests: u64,
    /// Failed requests (after their retries).
    pub failures: u64,
    /// Keys received.
    pub keys: u64,
    /// Key periods that went on with the previous key because the provider was late
    /// (within `max_stale_s`).
    pub stale_uses: u64,
    /// Content ids being fetched for running outputs.
    pub sources: u64,
}

/// Answer of `GET /drm/providers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DrmProviders {
    /// The providers, in configuration order.
    pub providers: Vec<DrmProviderInfo>,
}

/// Body of `POST /drm/providers/{id}/test` (optional).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct DrmProviderTestRequest {
    /// The systems to ask signalling data for (`widevine`, `playready`, `fairplay`).
    /// Default: every system of the provider except FairPlay.
    #[serde(default)]
    pub systems: Vec<gammity_config::model::DrmSystem>,
}

/// Answer of `POST /drm/providers/{id}/test`: one key request for the content id
/// `gammity-test`. The key itself is never shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DrmProviderTestResult {
    /// The provider answered a usable key.
    pub ok: bool,
    /// What happened, for people.
    pub message: String,
    /// How long it took, milliseconds.
    pub duration_ms: u64,
    /// The key id of the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// The systems whose signalling data (pssh, key URI) came back.
    pub systems: Vec<String>,
}
