//! WebRTC playback over WHEP (AD-66): the shared UDP port of the WebRTC server (`webrtc`) and
//! the `webrtc` output that offers a stream on it. Browsers `POST` an SDP offer to
//! `{path}/whep` and receive the stream with sub-second latency.

use std::net::{IpAddr, SocketAddr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::auth::PlayPolicy;
use super::defaults as d;
use crate::secret::Secret;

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
    /// TCP address for ICE over TCP (RFC 6544): viewers whose network blocks UDP connect here
    /// instead (passive TCP candidates, announced with the same addresses as the UDP ones).
    /// Off when not set. Media over TCP stalls on packet loss, so UDP stays the first choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_listen: Option<SocketAddr>,
    /// STUN and TURN servers handed to viewers (WHEP `Link` headers), for viewers whose
    /// network lets nothing through to `listen` but a relay. gammity does not relay itself:
    /// run a TURN server such as coturn or eturnal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ice_servers: Vec<IceServer>,
}

impl Default for WebRtcConfig {
    fn default() -> Self {
        Self {
            listen: d::webrtc_listen::get(),
            public_ips: Vec::new(),
            stun_server: None,
            max_sessions: d::webrtc_max_sessions::get(),
            max_sessions_per_ip: d::webrtc_max_sessions_per_ip::get(),
            tcp_listen: None,
            ice_servers: Vec::new(),
        }
    }
}

/// A STUN or TURN server for viewers. A TURN server needs credentials: a fixed
/// `username` and `password`, or the `secret` it shares with gammity for short-lived
/// credentials (the TURN REST API of coturn's `use-auth-secret` and eturnal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IceServer {
    /// `stun:`, `turn:` or `turns:` URLs of one server, for example
    /// `turn:turn.example.net:3478?transport=udp` and `turns:turn.example.net:443?transport=tcp`.
    #[schemars(length(min = 1, max = 8))]
    pub urls: Vec<String>,
    /// Fixed TURN user name (with `password`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 255))]
    pub username: Option<String>,
    /// Fixed TURN password (with `username`). Every viewer sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// The shared secret of the TURN server (`static-auth-secret` in coturn): every viewer
    /// gets its own credentials that expire after `credential_ttl_s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// How long credentials made from `secret` stay valid, in seconds. A TURN session ends
    /// when they expire, so this is also the longest a relayed viewer can watch. Default:
    /// 86400 (one day).
    #[serde(
        default = "d::webrtc_credential_ttl_s::get",
        skip_serializing_if = "d::webrtc_credential_ttl_s::is"
    )]
    #[schemars(transform = d::webrtc_credential_ttl_s::schema)]
    #[schemars(range(min = 60, max = 604_800))]
    pub credential_ttl_s: u32,
}

/// WebRTC output (WHEP): browsers play the stream with sub-second latency by sending an SDP
/// offer to `{path}/whep`. Video is sent as it is (no transcoding): H.264 to every browser,
/// H.265 and AV1 to browsers that offer them (Safari plays H.265, Chromium and Firefox AV1).
/// Audio must be Opus (a stream with only AAC or MP2 audio plays without sound: add an Opus
/// audio track with inline transcoding). Other video shows the output status
/// `unsupported_codec`.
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
