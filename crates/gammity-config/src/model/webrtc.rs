//! WebRTC playback over WHEP (AD-66): the shared UDP port of the WebRTC server (`webrtc`) and
//! the `webrtc` output that offers a stream on it. Browsers `POST` an SDP offer to
//! `{path}/whep` and receive the stream with sub-second latency.

use std::net::{IpAddr, SocketAddr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::auth::PlayPolicy;
use super::defaults as d;

/// The WebRTC server: one UDP port shared by every viewer of every `webrtc` output. It runs
/// while at least one stream has a `webrtc` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebRtcConfig {
    /// UDP address the media leaves from and the viewers' ICE checks arrive at. Default:
    /// `0.0.0.0:8189`. Open this UDP port in the firewall.
    #[serde(
        default = "d::webrtc_listen::get",
        skip_serializing_if = "d::webrtc_listen::is"
    )]
    #[schemars(transform = d::webrtc_listen::schema)]
    pub listen: SocketAddr,
    /// Addresses announced to viewers as ICE host candidates (with the port of `listen`): the
    /// public addresses of this machine, or of the NAT in front of it (1:1 NAT, cloud
    /// instances). Default: the address the viewer's own request reached, as the routing
    /// table of this machine sees it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_ips: Vec<IpAddr>,
    /// A STUN server (`host:port`) gammity asks for the public address of `listen`, offered
    /// to viewers as a server-reflexive candidate. Only needed behind a NAT whose public
    /// address is not known in advance; it must keep the port (a full-cone or port-preserving
    /// NAT), else forward the port and use `public_ips`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 3, max = 255))]
    pub stun_server: Option<String>,
    /// Most viewers at the same time over all `webrtc` outputs.
    #[serde(
        default = "d::webrtc_max_sessions::get",
        skip_serializing_if = "d::webrtc_max_sessions::is"
    )]
    #[schemars(transform = d::webrtc_max_sessions::schema)]
    #[schemars(range(min = 1))]
    pub max_sessions: u32,
    /// Most viewers at the same time from one client address.
    #[serde(
        default = "d::webrtc_max_sessions_per_ip::get",
        skip_serializing_if = "d::webrtc_max_sessions_per_ip::is"
    )]
    #[schemars(transform = d::webrtc_max_sessions_per_ip::schema)]
    #[schemars(range(min = 1))]
    pub max_sessions_per_ip: u32,
}

impl Default for WebRtcConfig {
    fn default() -> Self {
        Self {
            listen: d::webrtc_listen::get(),
            public_ips: Vec::new(),
            stun_server: None,
            max_sessions: d::webrtc_max_sessions::get(),
            max_sessions_per_ip: d::webrtc_max_sessions_per_ip::get(),
        }
    }
}

/// WebRTC output (WHEP): browsers play the stream with sub-second latency by sending an SDP
/// offer to `{path}/whep`. H.264 video is sent as it is (no transcoding); audio must be Opus
/// (a stream with only AAC or MP2 audio plays without sound: add an Opus audio track with
/// inline transcoding). Video other than H.264 shows the output status `unsupported_codec`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebRtcOutput {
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
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `deliver`. Only for streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the primary (first)
    /// rendition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` serves viewers only
    /// on the active node, `always` on both. Default: `always`. Without `cluster.standby` it
    /// has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// URL path of the output; the WHEP endpoint is `{path}/whep`. Default: `/webrtc/{id}`
    /// with the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Maximum number of simultaneous viewers. Default: unlimited (`webrtc.max_sessions`
    /// still applies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_clients: Option<u32>,
    /// Access policy for viewers of this output; replaces the stream's `play` and
    /// `auth.play`. The backend gets the token from `?token=` of the WHEP address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
}
