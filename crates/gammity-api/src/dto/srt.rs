//! The shared SRT port of the API: `GET /srt` (the listener, its bound addresses and the
//! outputs on it). Passphrases never appear here, only whether one is needed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Answer of `GET /srt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SrtSharedOverview {
    /// Whether the config wants the listener (an `srt` output has `shared: true`).
    pub enabled: bool,
    /// Whether the listener is bound.
    pub running: bool,
    /// The port (`srt.port`, default 8891).
    pub port: u16,
    /// The interface it listens on (`srt.interface`); none: all IPv4 addresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// The bound addresses.
    pub addresses: Vec<String>,
    /// Why it is not bound (retried every 10 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The name callers without a stream id get (`srt.default_stream`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_stream: Option<String>,
    /// The running outputs on the port.
    pub routes: Vec<SrtSharedRouteInfo>,
    /// Callers refused since start because their stream id named no output.
    pub not_found: u64,
}

/// One output on the shared SRT port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SrtSharedRouteInfo {
    /// The name callers put in their stream id (`#!::r=<name>`).
    pub name: String,
    /// Stream.
    pub stream: String,
    /// Output.
    pub output: String,
    /// Whether callers need a passphrase.
    pub passphrase: bool,
    /// Connected callers.
    pub peers: u64,
}
