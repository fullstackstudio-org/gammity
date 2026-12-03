//! The shared SRT port (`srt`): one UDP port of the server on which every `srt` output with
//! `shared: true` serves its callers, as Flussonic does. A caller picks the stream with its SRT
//! stream id (`#!::r=npo1` or just `npo1`). See docs/srt-shared-port.md.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::SrtOutput;
use super::defaults as d;

/// How an SRT connection uses several network paths at once (libsrt socket groups, "SRT
/// bonding"). Both ends must support bonding. See docs/srt-bonding.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SrtBonding {
    /// Every packet goes over every path; the receiver keeps the first copy. A path can fail
    /// without a single lost packet, at the price of the bandwidth times the number of paths.
    Broadcast,
    /// Main/backup: one path carries the stream, the others stand by and take over when it
    /// becomes unstable. The path with the highest `weight` is the main path.
    Backup,
}

/// Which IP versions a listener binds when it listens on a network interface by name.
/// Without an interface name (a `host`, or an IP address in `interface`) the address decides
/// and this setting has no effect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SrtIpVersion {
    /// Every IPv4 address of the interface (the behaviour before this setting existed).
    #[default]
    V4,
    /// Every global IPv6 address of the interface (see `link_local` for `fe80::`).
    V6,
    /// Both of the above.
    Both,
}

/// Most paths of one bonded SRT connection.
pub const MAX_SRT_PATHS: usize = 8;

/// Largest `weight` of an SRT path (libsrt's limit).
pub const MAX_SRT_PATH_WEIGHT: u16 = 32767;

/// One network path of a bonded SRT input or output.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SrtPath {
    /// Remote host (caller) or local address to bind (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener).
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Local network interface (name or IP address) this path leaves from (caller) or
    /// listens on (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// `backup` bonding, caller side: the priority of the path; the highest weight is the
    /// main path. Default 0 (the order of the list breaks ties).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 32767))]
    #[schemars(extend("default" = 0))]
    pub weight: Option<u16>,
}

impl SrtPath {
    /// `host:port` of the path (brackets around an IPv6 address), `*:port` without a host.
    #[must_use]
    pub fn address(&self) -> String {
        let host = self
            .host
            .as_deref()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']'));
        match host {
            Some(h) if h.contains(':') => format!("[{h}]:{}", self.port),
            Some(h) => format!("{h}:{}", self.port),
            None => format!("*:{}", self.port),
        }
    }
}

/// The shared SRT listener. It runs while at least one enabled `srt` output has `shared: true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SrtSharedConfig {
    /// UDP port of the shared listener (default 8891, next to the link's 8890).
    #[serde(
        default = "d::srt_shared_port::get",
        skip_serializing_if = "d::srt_shared_port::is"
    )]
    #[schemars(transform = d::srt_shared_port::schema)]
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Network interface to listen on: a name (every address of it, see `ip_version`) or one
    /// IP address. Default: all IPv4 addresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// With an interface name: which addresses of it to listen on. Default `v4`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "v4"))]
    pub ip_version: Option<SrtIpVersion>,
    /// With an interface name and IPv6: also listen on its link-local address (`fe80::`, with
    /// the interface as scope). Callers must then use the scoped address.
    #[serde(default, skip_serializing_if = "super::defaults::is_false")]
    pub link_local: bool,
    /// The stream a caller gets when its stream id names none (no stream id, or one with only
    /// options such as `tracks`). Default: such callers are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_stream: Option<String>,
}

impl Default for SrtSharedConfig {
    fn default() -> Self {
        Self {
            port: d::srt_shared_port::get(),
            interface: None,
            ip_version: None,
            link_local: false,
            default_stream: None,
        }
    }
}

/// The name a caller of the shared SRT port uses for `output` of stream `stream_id`: the
/// output's `streamid` when it has one, else the stream id.
#[must_use]
pub fn srt_route_key(stream_id: &str, output: &SrtOutput) -> String {
    match output.streamid.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => stream_id.to_owned(),
    }
}

impl SrtOutput {
    /// Whether this output serves its callers on the shared SRT port.
    #[must_use]
    pub fn on_shared_port(&self) -> bool {
        self.shared && self.mode == super::SrtMode::Listener
    }
}

impl super::Config {
    /// Whether the shared SRT listener is needed: an enabled `srt` output of an enabled stream
    /// or multiplex has `shared: true`.
    #[must_use]
    pub fn shared_srt_in_use(&self) -> bool {
        let stream_outputs = self
            .streams
            .iter()
            .filter(|s| s.enabled)
            .flat_map(|s| s.outputs.iter());
        let mux_outputs = self
            .multiplexes
            .iter()
            .filter(|m| m.enabled)
            .flat_map(|m| m.outputs.iter());
        stream_outputs
            .chain(mux_outputs)
            .any(|o| matches!(o, super::Output::Srt(s) if s.enabled && s.on_shared_port()))
    }
}
