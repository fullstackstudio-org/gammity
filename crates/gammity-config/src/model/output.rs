//! Stream outputs.

use std::net::IpAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    defaults::{self as d, is_default, is_false},
    input::SrtMode,
};
use crate::secret::Secret;

/// One output of a stream. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Output {
    /// UDP or RTP over UDP.
    Udp(UdpOutput),
    /// MPEG-TS over HTTP.
    HttpTs(HttpTsOutput),
    /// HLS.
    Hls(HlsOutput),
    /// DASH.
    Dash(DashOutput),
    /// SRT, as caller or listener.
    Srt(SrtOutput),
    /// JPEG preview images.
    Preview(PreviewOutput),
}

impl Output {
    /// The output id, unique within its stream.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Udp(o) => &o.id,
            Self::HttpTs(o) => &o.id,
            Self::Hls(o) => &o.id,
            Self::Dash(o) => &o.id,
            Self::Srt(o) => &o.id,
            Self::Preview(o) => &o.id,
        }
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Udp(_) => "udp",
            Self::HttpTs(_) => "http_ts",
            Self::Hls(_) => "hls",
            Self::Dash(_) => "dash",
            Self::Srt(_) => "srt",
            Self::Preview(_) => "preview",
        }
    }

    /// Whether the output is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        match self {
            Self::Udp(o) => o.enabled,
            Self::HttpTs(o) => o.enabled,
            Self::Hls(o) => o.enabled,
            Self::Dash(o) => o.enabled,
            Self::Srt(o) => o.enabled,
            Self::Preview(o) => o.enabled,
        }
    }

    /// The HTTP path this output is served on, for the output types that have one.
    /// A `{id}` placeholder (the default) is replaced by `stream_id`.
    #[must_use]
    pub fn http_path(&self, stream_id: &str) -> Option<String> {
        let (path, default) = match self {
            Self::HttpTs(o) => (&o.path, "/play/{id}"),
            Self::Hls(o) => (&o.path, "/hls/{id}"),
            Self::Dash(o) => (&o.path, "/dash/{id}"),
            Self::Preview(o) => (&o.path, "/preview/{id}.jpg"),
            Self::Udp(_) | Self::Srt(_) => return None,
        };
        let template = path.as_deref().unwrap_or(default);
        Some(template.replace("{id}", stream_id))
    }
}

/// UDP or RTP output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UdpOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Destination address (unicast or multicast).
    pub address: IpAddr,
    /// Destination port.
    pub port: u16,
    /// Network interface (name or IP address) to send from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Multicast TTL.
    #[serde(default = "d::udp_ttl::get", skip_serializing_if = "d::udp_ttl::is")]
    #[schemars(transform = d::udp_ttl::schema)]
    #[schemars(range(min = 1))]
    pub ttl: u8,
    /// Wrap the packets in RTP.
    #[serde(default, skip_serializing_if = "is_false")]
    pub rtp: bool,
    /// TS packets per datagram (1 to 7).
    #[serde(
        default = "d::udp_packets_per_datagram::get",
        skip_serializing_if = "d::udp_packets_per_datagram::is"
    )]
    #[schemars(transform = d::udp_packets_per_datagram::schema)]
    #[schemars(range(min = 1, max = 7))]
    pub packets_per_datagram: u8,
    /// Constant bitrate in kbit/s (pads with null packets). Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub cbr_kbps: Option<u32>,
    /// Socket send buffer in KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub socket_buffer_kb: Option<u32>,
}

/// MPEG-TS over HTTP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpTsOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// URL path. Default: `/play/{id}` with the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Maximum number of simultaneous clients. Default: unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_clients: Option<u32>,
    /// Buffer per client in KiB. Default: built-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub client_buffer_kb: Option<u32>,
    /// Access policy for this output; replaces the stream's `play` and `auth.play`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
}

/// Segment container of an HLS output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HlsContainer {
    /// MPEG-TS segments.
    #[default]
    Ts,
    /// Fragmented MP4 (CMAF) segments, one file per track: the same files a DASH output
    /// serves, with a multivariant playlist.
    Fmp4,
}

/// HLS output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// URL path. Default: `/hls/{id}` with the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Target segment duration in seconds.
    #[serde(
        default = "d::segment_s::get",
        skip_serializing_if = "d::segment_s::is"
    )]
    #[schemars(transform = d::segment_s::schema)]
    #[schemars(range(min = 1))]
    pub segment_s: u32,
    /// Number of segments in the playlist.
    #[serde(
        default = "d::hls_window::get",
        skip_serializing_if = "d::hls_window::is"
    )]
    #[schemars(transform = d::hls_window::schema)]
    #[schemars(range(min = 1))]
    pub window: u32,
    /// Segment container.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<HlsContainer>)]
    pub container: HlsContainer,
}

/// DASH output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DashOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// URL path. Default: `/dash/{id}` with the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Target segment duration in seconds.
    #[serde(
        default = "d::segment_s::get",
        skip_serializing_if = "d::segment_s::is"
    )]
    #[schemars(transform = d::segment_s::schema)]
    #[schemars(range(min = 1))]
    pub segment_s: u32,
    /// Number of segments in the manifest.
    #[serde(
        default = "d::hls_window::get",
        skip_serializing_if = "d::hls_window::is"
    )]
    #[schemars(transform = d::hls_window::schema)]
    #[schemars(range(min = 1))]
    pub window: u32,
}

/// SRT output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SrtOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `caller` connects to `host`, `listener` waits on `port`.
    pub mode: SrtMode,
    /// Remote host (caller) or local address to bind (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener).
    pub port: u16,
    /// Local network interface (name or IP address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Latency in milliseconds.
    #[serde(
        default = "d::srt_latency_ms::get",
        skip_serializing_if = "d::srt_latency_ms::is"
    )]
    #[schemars(transform = d::srt_latency_ms::schema)]
    pub latency_ms: u32,
    /// Encryption passphrase (10 to 79 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<Secret>,
    /// Key length in bytes: 16, 24 or 32. Only valid together with `passphrase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 32))]
    pub pbkeylen: Option<u8>,
    /// SRT stream id (access control string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamid: Option<String>,
    /// Connection timeout in seconds.
    #[serde(
        default = "d::srt_connect_timeout_s::get",
        skip_serializing_if = "d::srt_connect_timeout_s::is"
    )]
    #[schemars(transform = d::srt_connect_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub connect_timeout_s: u32,
    /// Maximum number of simultaneous callers (listener mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_clients: Option<u32>,
    /// Access policy for callers of this listener; replaces the stream's `play` and
    /// `auth.play`. `allow`, `deny` and `backend` apply to SRT; `require` does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
}

/// When preview images are produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    /// No preview.
    Disabled,
    /// Generate on request and cache for `cache_s` seconds.
    OnDemand,
    /// Generate every `interval_s` seconds in the background; requests get the cached image.
    #[default]
    Enabled,
}

/// JPEG preview output (requires ffmpeg).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// When images are produced.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PreviewMode>)]
    pub mode: PreviewMode,
    /// Seconds between images (mode `enabled` only).
    #[serde(
        default = "d::preview_interval_s::get",
        skip_serializing_if = "d::preview_interval_s::is"
    )]
    #[schemars(transform = d::preview_interval_s::schema)]
    #[schemars(range(min = 1))]
    pub interval_s: u32,
    /// Seconds a generated image stays valid (mode `on_demand` only).
    #[serde(
        default = "d::preview_cache_s::get",
        skip_serializing_if = "d::preview_cache_s::is"
    )]
    #[schemars(transform = d::preview_cache_s::schema)]
    pub cache_s: u32,
    /// URL path. Default: `/preview/{id}.jpg` with the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Image width in pixels.
    #[serde(
        default = "d::preview_width::get",
        skip_serializing_if = "d::preview_width::is"
    )]
    #[schemars(transform = d::preview_width::schema)]
    #[schemars(range(min = 16, max = 4096))]
    pub width: u32,
    /// JPEG quality as an ffmpeg `-q:v` value (1 best, 31 worst).
    #[serde(
        default = "d::preview_quality::get",
        skip_serializing_if = "d::preview_quality::is"
    )]
    #[schemars(transform = d::preview_quality::schema)]
    #[schemars(range(min = 1, max = 31))]
    pub quality: u8,
}
