//! The RTSP playback server (`rtsp`, AD-69) and the `rtsp` output that registers a stream on
//! it: players, set-top boxes and recorders open `rtsp://host:port/<name>`.

use std::net::SocketAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::auth::PlayPolicy;
use super::defaults as d;
use super::settings::Tls;

/// The RTSP server. Off until `listeners` has an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtspConfig {
    /// Addresses the server accepts players on, for example `0.0.0.0:8554`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<RtspListener>,
    /// Most connections at the same time over all listeners.
    #[serde(
        default = "d::rtsp_max_connections::get",
        skip_serializing_if = "d::rtsp_max_connections::is"
    )]
    #[schemars(transform = d::rtsp_max_connections::schema)]
    #[schemars(range(min = 1))]
    pub max_connections: u32,
    /// Most connections at the same time from one client address.
    #[serde(
        default = "d::rtsp_max_connections_per_ip::get",
        skip_serializing_if = "d::rtsp_max_connections_per_ip::is"
    )]
    #[schemars(transform = d::rtsp_max_connections_per_ip::schema)]
    #[schemars(range(min = 1))]
    pub max_connections_per_ip: u32,
    /// First UDP port of the pool the server sends RTP over UDP from (one even/odd pair per
    /// track of a player that asks for UDP).
    #[serde(
        default = "d::rtsp_udp_port_min::get",
        skip_serializing_if = "d::rtsp_udp_port_min::is"
    )]
    #[schemars(transform = d::rtsp_udp_port_min::schema)]
    #[schemars(range(min = 1024))]
    pub udp_port_min: u16,
    /// Last UDP port of that pool.
    #[serde(
        default = "d::rtsp_udp_port_max::get",
        skip_serializing_if = "d::rtsp_udp_port_max::is"
    )]
    #[schemars(transform = d::rtsp_udp_port_max::schema)]
    #[schemars(range(min = 1025))]
    pub udp_port_max: u16,
    /// Seconds a session lives without a request or an RTCP report from the player; the
    /// server announces it in the `Session` header.
    #[serde(
        default = "d::rtsp_session_timeout_s::get",
        skip_serializing_if = "d::rtsp_session_timeout_s::is"
    )]
    #[schemars(transform = d::rtsp_session_timeout_s::schema)]
    #[schemars(range(min = 10, max = 3600))]
    pub session_timeout_s: u32,
}

impl Default for RtspConfig {
    fn default() -> Self {
        Self {
            listeners: Vec::new(),
            max_connections: d::rtsp_max_connections::get(),
            max_connections_per_ip: d::rtsp_max_connections_per_ip::get(),
            udp_port_min: d::rtsp_udp_port_min::get(),
            udp_port_max: d::rtsp_udp_port_max::get(),
            session_timeout_s: d::rtsp_session_timeout_s::get(),
        }
    }
}

/// One RTSP listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtspListener {
    /// Address and port to bind, for example `0.0.0.0:8554` (554 is the standard port and
    /// needs privileges).
    pub bind: SocketAddr,
    /// TLS certificate and key: the listener speaks RTSPS (`rtsps://`, media interleaved in
    /// the TLS connection). Without it, plain RTSP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<Tls>,
}

/// RTSP output: registers the stream on the RTSP server (`rtsp.listeners`); players open
/// `rtsp://host:port/<name>`. H.264 and H.265 video, AAC and Opus audio are sent (RTP over
/// the RTSP connection or over UDP); a stream with other codecs (MPEG-2 video, MP2 or AC-3
/// only) shows the output status `unsupported_codec`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtspOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with (AD-48): `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `deliver`. Only for streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the primary (first)
    /// rendition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`, AD-56): `active_only` serves players only
    /// on the active node, `always` on both. Default: `always`. Without `cluster.standby` it
    /// has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// The path of the stream on the RTSP server: `rtsp://host:port/<name>`. Default: the
    /// stream id. Letters, digits, `.`, `_` and `-`; unique over all RTSP outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub name: Option<String>,
    /// Maximum number of simultaneous players. Default: unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_clients: Option<u32>,
    /// Access policy for players of this output; replaces the stream's `play` and
    /// `auth.play`. `allow` and `backend` apply (`require: "user"` cannot be met: there is no
    /// dashboard login over RTSP). The backend gets the token from `?token=` in the URL, a
    /// user name and password from `?user=&password=` or from RTSP Basic authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
}

impl RtspOutput {
    /// The path name of the output: `name`, else the stream id.
    #[must_use]
    pub fn path_name<'a>(&'a self, stream_id: &'a str) -> &'a str {
        self.name.as_deref().unwrap_or(stream_id)
    }
}
