//! The shared RTMP server (`rtmp`): listeners that publishers (OBS, encoders, ffmpeg) connect
//! to. Inputs of type `rtmp` with `mode: "listener"` register a publish name on it (AD-23).

use std::net::SocketAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults as d;
use super::settings::Tls;

/// The RTMP server. Off until `listeners` has an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtmpConfig {
    /// Addresses the server accepts publishers on, for example `0.0.0.0:1935`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<RtmpListener>,
    /// Application name publishers connect to: `rtmp://host/<app>/<name>`.
    #[serde(default = "d::rtmp_app::get", skip_serializing_if = "d::rtmp_app::is")]
    #[schemars(transform = d::rtmp_app::schema)]
    pub app: String,
    /// Most connections at the same time over all listeners (publishing or not yet).
    #[serde(
        default = "d::rtmp_max_connections::get",
        skip_serializing_if = "d::rtmp_max_connections::is"
    )]
    #[schemars(transform = d::rtmp_max_connections::schema)]
    #[schemars(range(min = 1))]
    pub max_connections: u32,
    /// Most connections at the same time from one client address.
    #[serde(
        default = "d::rtmp_max_connections_per_ip::get",
        skip_serializing_if = "d::rtmp_max_connections_per_ip::is"
    )]
    #[schemars(transform = d::rtmp_max_connections_per_ip::schema)]
    #[schemars(range(min = 1))]
    pub max_connections_per_ip: u32,
}

impl Default for RtmpConfig {
    fn default() -> Self {
        Self {
            listeners: Vec::new(),
            app: d::rtmp_app::get(),
            max_connections: d::rtmp_max_connections::get(),
            max_connections_per_ip: d::rtmp_max_connections_per_ip::get(),
        }
    }
}

/// One RTMP listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtmpListener {
    /// Address and port to bind, for example `0.0.0.0:1935`.
    pub bind: SocketAddr,
    /// TLS certificate and key: the listener speaks RTMPS. Without it, plain RTMP (the
    /// stream key travels in clear text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<Tls>,
}
