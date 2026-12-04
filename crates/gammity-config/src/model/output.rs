//! Stream outputs.

use std::net::IpAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    cas::OutputScramble,
    defaults::{self as d, is_default, is_false},
    hooks::OutputResolve,
    input::SrtMode,
    link::LinkOutput,
    push::{HttpPush, HttpPushOutput},
    rtsp::RtspOutput,
    webrtc::WebRtcOutput,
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
    /// Internet radio: the audio of the stream over HTTP with ICY metadata (Icecast and
    /// SHOUTcast players).
    Icecast(IcecastOutput),
    /// SRT, as caller or listener.
    Srt(SrtOutput),
    /// RIST (simple, main or advanced profile), as caller or listener.
    Rist(super::RistOutput),
    /// JPEG preview images.
    Preview(PreviewOutput),
    /// RTMP(S) push to a server (YouTube, Twitch, another gammity).
    Rtmp(RtmpOutput),
    /// RTSP playback from the RTSP server of gammity (`rtsp.listeners`).
    Rtsp(RtspOutput),
    /// WebRTC playback over WHEP from the WebRTC server of gammity (`webrtc`).
    #[serde(rename = "webrtc")]
    WebRtc(WebRtcOutput),
    /// A DVB modulator card (experimental, see `docs/modulators.md`).
    Modulator(ModulatorOutput),
    /// MPEG-TS pushed over one long HTTP request to a server (`POST` or `PUT`).
    HttpPush(HttpPushOutput),
    /// Offers the stream to the peers of the gammity link (`link.peers`). Starts no
    /// task: the stream is read only while a peer pulls it.
    Link(LinkOutput),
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
            Self::Icecast(o) => &o.id,
            Self::Srt(o) => &o.id,
            Self::Rist(o) => &o.id,
            Self::Preview(o) => &o.id,
            Self::Rtmp(o) => &o.id,
            Self::Rtsp(o) => &o.id,
            Self::WebRtc(o) => &o.id,
            Self::Modulator(o) => &o.id,
            Self::HttpPush(o) => &o.id,
            Self::Link(o) => &o.id,
        }
    }

    /// The component filter of the output (empty when it has none).
    #[must_use]
    pub fn filter(&self) -> &super::ComponentFilter {
        match self {
            Self::Udp(o) => &o.filter,
            Self::HttpTs(o) => &o.filter,
            Self::Hls(o) => &o.filter,
            Self::Dash(o) => &o.filter,
            Self::Icecast(o) => &o.filter,
            Self::Srt(o) => &o.filter,
            Self::Rist(o) => &o.filter,
            Self::Preview(o) => &o.filter,
            Self::Rtmp(o) => &o.filter,
            Self::Rtsp(o) => &o.filter,
            Self::WebRtc(o) => &o.filter,
            Self::Modulator(o) => &o.filter,
            Self::HttpPush(o) => &o.filter,
            Self::Link(o) => &o.filter,
        }
    }

    /// Whether the output carries a transport stream (a component filter applies to it).
    #[must_use]
    pub fn carries_ts(&self) -> bool {
        !matches!(self, Self::Preview(_))
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Udp(_) => "udp",
            Self::HttpTs(_) => "http_ts",
            Self::Hls(_) => "hls",
            Self::Dash(_) => "dash",
            Self::Icecast(_) => "icecast",
            Self::Srt(_) => "srt",
            Self::Rist(_) => "rist",
            Self::Preview(_) => "preview",
            Self::Rtmp(_) => "rtmp",
            Self::Rtsp(_) => "rtsp",
            Self::WebRtc(_) => "webrtc",
            Self::Modulator(_) => "modulator",
            Self::HttpPush(_) => "http_push",
            Self::Link(_) => "link",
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
            Self::Icecast(o) => o.enabled,
            Self::Srt(o) => o.enabled,
            Self::Rist(o) => o.enabled,
            Self::Preview(o) => o.enabled,
            Self::Rtmp(o) => o.enabled,
            Self::Rtsp(o) => o.enabled,
            Self::WebRtc(o) => o.enabled,
            Self::Modulator(o) => o.enabled,
            Self::HttpPush(o) => o.enabled,
            Self::Link(o) => o.enabled,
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
            Self::Icecast(o) => (&o.path, "/radio/{id}"),
            Self::Preview(o) => (&o.path, "/preview/{id}.jpg"),
            Self::WebRtc(o) => (&o.path, "/webrtc/{id}"),
            Self::Udp(_)
            | Self::Srt(_)
            | Self::Rist(_)
            | Self::Rtmp(_)
            | Self::Rtsp(_)
            | Self::Modulator(_)
            | Self::HttpPush(_)
            | Self::Link(_) => return None,
        };
        let template = path.as_deref().unwrap_or(default);
        Some(template.replace("{id}", stream_id))
    }
}

impl Output {
    /// Whether the output pushes to a destination of its own (`udp`, `modulator`, an `srt`
    /// caller, a `rist` output with a caller path, `rtmp` in `push` mode, `http_push`, and `hls`/`dash` with `push`, which upload
    /// to an origin, CDN or object store): two copies of it on two nodes would send twice.
    #[must_use]
    pub fn is_push(&self) -> bool {
        match self {
            Self::Udp(_) | Self::Modulator(_) | Self::HttpPush(_) => true,
            Self::Rtmp(r) => r.mode == RtmpOutputMode::Push,
            Self::Srt(s) => s.mode == SrtMode::Caller,
            Self::Rist(r) => r.is_push(),
            Self::Hls(h) => h.push.is_some(),
            Self::Dash(d) => d.push.is_some(),
            _ => false,
        }
    }

    /// The hook that gives the output its destination and credentials, if bound: `resolve` of
    /// an `rtmp` push, `srt` caller or `http_push` output, and `push.resolve` of an `hls` or
    /// `dash` output.
    #[must_use]
    pub fn resolve(&self) -> Option<&OutputResolve> {
        match self {
            Self::Rtmp(o) => o.resolve.as_ref(),
            Self::Srt(o) => o.resolve.as_ref(),
            Self::HttpPush(o) => o.resolve.as_ref(),
            Self::Hls(o) => o.push.as_ref().and_then(|p| p.resolve.as_ref()),
            Self::Dash(o) => o.push.as_ref().and_then(|p| p.resolve.as_ref()),
            _ => None,
        }
    }

    /// The `stage` key as written.
    #[must_use]
    pub fn stage_setting(&self) -> Option<OutputStage> {
        match self {
            Self::Udp(o) => o.stage,
            Self::HttpTs(o) => o.stage,
            Self::Hls(o) => o.stage,
            Self::Dash(o) => o.stage,
            Self::Icecast(o) => o.stage,
            Self::Srt(o) => o.stage,
            Self::Rist(o) => o.stage,
            Self::Preview(o) => o.stage,
            Self::Rtmp(o) => o.stage,
            Self::Rtsp(o) => o.stage,
            Self::WebRtc(o) => o.stage,
            Self::Modulator(o) => o.stage,
            Self::HttpPush(o) => o.stage,
            Self::Link(o) => o.stage,
        }
    }

    /// The `rendition` key as written.
    #[must_use]
    pub fn rendition_setting(&self) -> Option<&str> {
        self.rendition_slot().as_deref()
    }

    /// Sets (or clears) the `rendition` key.
    pub fn set_rendition(&mut self, rendition: Option<String>) {
        *self.rendition_slot_mut() = rendition;
    }

    fn rendition_slot(&self) -> &Option<String> {
        match self {
            Self::Udp(o) => &o.rendition,
            Self::HttpTs(o) => &o.rendition,
            Self::Hls(o) => &o.rendition,
            Self::Dash(o) => &o.rendition,
            Self::Icecast(o) => &o.rendition,
            Self::Srt(o) => &o.rendition,
            Self::Rist(o) => &o.rendition,
            Self::Preview(o) => &o.rendition,
            Self::Rtmp(o) => &o.rendition,
            Self::Rtsp(o) => &o.rendition,
            Self::WebRtc(o) => &o.rendition,
            Self::Modulator(o) => &o.rendition,
            Self::HttpPush(o) => &o.rendition,
            Self::Link(o) => &o.rendition,
        }
    }

    fn rendition_slot_mut(&mut self) -> &mut Option<String> {
        match self {
            Self::Udp(o) => &mut o.rendition,
            Self::HttpTs(o) => &mut o.rendition,
            Self::Hls(o) => &mut o.rendition,
            Self::Dash(o) => &mut o.rendition,
            Self::Icecast(o) => &mut o.rendition,
            Self::Srt(o) => &mut o.rendition,
            Self::Rist(o) => &mut o.rendition,
            Self::Preview(o) => &mut o.rendition,
            Self::Rtmp(o) => &mut o.rendition,
            Self::Rtsp(o) => &mut o.rendition,
            Self::WebRtc(o) => &mut o.rendition,
            Self::Modulator(o) => &mut o.rendition,
            Self::HttpPush(o) => &mut o.rendition,
            Self::Link(o) => &mut o.rendition,
        }
    }

    /// The `variants` of an `hls` or `dash` output (empty for the other types).
    #[must_use]
    pub fn variants(&self) -> &[String] {
        match self {
            Self::Hls(o) => &o.variants,
            Self::Dash(o) => &o.variants,
            _ => &[],
        }
    }

    /// The `path` key as written, for the output types that have one.
    #[must_use]
    pub fn path_setting(&self) -> Option<&str> {
        match self {
            Self::HttpTs(o) => o.path.as_deref(),
            Self::Hls(o) => o.path.as_deref(),
            Self::Dash(o) => o.path.as_deref(),
            Self::Icecast(o) => o.path.as_deref(),
            Self::Preview(o) => o.path.as_deref(),
            _ => None,
        }
    }

    /// The stage of a placed stream this output runs with: the `stage` key, else
    /// `ingest` for push outputs and previews (the picture is made once, where the stream is
    /// ingested; deliver nodes relay it over the link), `deliver` for the others.
    #[must_use]
    pub fn stage(&self) -> OutputStage {
        self.stage_setting()
            .unwrap_or(if self.is_push() || matches!(self, Self::Preview(_)) {
                OutputStage::Ingest
            } else {
                OutputStage::Deliver
            })
    }
}

impl Output {
    /// The `standby` key as written (`None` for `link`, which has none).
    #[must_use]
    pub fn standby_setting(&self) -> Option<OutputStandby> {
        match self {
            Self::Udp(o) => o.standby,
            Self::HttpTs(o) => o.standby,
            Self::Hls(o) => o.standby,
            Self::Dash(o) => o.standby,
            Self::Icecast(o) => o.standby,
            Self::Srt(o) => o.standby,
            Self::Rist(o) => o.standby,
            Self::Preview(o) => o.standby,
            Self::Rtmp(o) => o.standby,
            Self::Rtsp(o) => o.standby,
            Self::WebRtc(o) => o.standby,
            Self::Modulator(o) => o.standby,
            Self::HttpPush(o) => o.standby,
            Self::Link(_) => None,
        }
    }

    /// Whether the output sends only on the active node of a hot-standby pair: the
    /// `standby` key, else `active_only` for push outputs and `always` for the others.
    #[must_use]
    pub fn active_only(&self) -> bool {
        match self.standby_setting() {
            Some(OutputStandby::ActiveOnly) => true,
            Some(OutputStandby::Always) => false,
            None => self.is_push(),
        }
    }
}

/// `outputs[].standby`: whether an output sends on both nodes of a hot-standby pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputStandby {
    /// Only on the active node: the output is built on both, and the passive one sends
    /// nothing.
    ActiveOnly,
    /// On both nodes.
    Always,
}

impl OutputStandby {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActiveOnly => "active_only",
            Self::Always => "always",
        }
    }
}

/// `outputs[].stage`: which stage of a placed stream an output runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputStage {
    /// On the one node that ingests the stream.
    Ingest,
    /// On every node of the stream's deliver groups.
    Deliver,
}

impl OutputStage {
    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::Deliver => "deliver",
        }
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
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// Destination address (unicast or multicast).
    pub address: IpAddr,
    /// Destination port.
    pub port: u16,
    /// Network interface (name or IP address) to send from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Source address of the datagrams: the socket is bound to it (receivers of
    /// source-specific multicast accept only the source they joined). In a hot-standby pair
    /// use the virtual address keepalived moves to the active node, and set
    /// `net.ipv4.ip_nonlocal_bind = 1` (`net.ipv6.ip_nonlocal_bind` for IPv6) on both nodes
    /// so the passive node can open its socket before the address is on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_address: Option<IpAddr>,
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
    /// Constant bitrate in kbit/s of the transport stream (188-byte packets): the output is
    /// paced, padded with null packets and its PCRs are restamped. Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub cbr_kbps: Option<u32>,
    /// With a constant bit rate: how long packets may wait when the stream runs above the
    /// target before they are dropped. Default: 200 ms.
    ///
    /// Only used together with `cbr_kbps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 10, max = 5000))]
    #[schemars(extend("default" = 200))]
    pub cbr_buffer_ms: Option<u32>,
    /// Socket send buffer in KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub socket_buffer_kb: Option<u32>,
    /// Bytes per TS packet on the wire: 188, or 204 (each packet followed by 16 zero bytes,
    /// for ISDB-T equipment that expects 204-byte packets).
    #[serde(
        default = "d::udp_ts_size::get",
        skip_serializing_if = "d::udp_ts_size::is"
    )]
    #[schemars(transform = d::udp_ts_size::schema)]
    #[schemars(range(min = 188, max = 204))]
    pub ts_size: u16,
    /// Announce the stream with SAP/SDP (RFC 2974) on 224.2.127.254:9875 (IPv4) or
    /// `ff0e::2:7ffe` (IPv6), with the stream name as session name. Multicast only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sap: bool,
    /// Join the destination multicast group on the sending socket, for switches that only
    /// forward a group with a member on the port. Multicast only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub join: bool,
    /// Re-create the output socket every day at this local time, `HH:MM` (24 hours).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^([01][0-9]|2[0-3]):[0-5][0-9]$"))]
    pub reload: Option<String>,
    /// DSCP value (0 to 63) of the outgoing packets; written as the upper six bits of the
    /// IPv4 TOS byte or the IPv6 traffic class (46 = EF, 34 = AF41).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 63))]
    pub dscp: Option<u8>,
    /// Scramble the output with BISS. Not supported yet by the runtime: validation rejects it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scramble: Option<OutputScramble>,
    /// Subtitle PIDs to add (teletext or DVB subtitles re-encoded from a subtitle track).
    #[serde(default, skip_serializing_if = "TsSubtitles::is_empty")]
    pub subtitles: TsSubtitles,
}

impl UdpOutput {
    /// The `reload` time as `(hour, minute)`; `Ok(None)` when not set.
    pub fn reload_time(&self) -> Result<Option<(u8, u8)>, String> {
        self.reload.as_deref().map(parse_hhmm).transpose()
    }
}

/// Parses `HH:MM` (24-hour clock, leading zeros required).
pub fn parse_hhmm(value: &str) -> Result<(u8, u8), String> {
    let invalid = || format!("`{value}` is not a time of day as HH:MM");
    let (h, m) = value.split_once(':').ok_or_else(invalid)?;
    if h.len() != 2 || m.len() != 2 {
        return Err(invalid());
    }
    let hour: u8 = h.parse().map_err(|_| invalid())?;
    let minute: u8 = m.parse().map_err(|_| invalid())?;
    if hour > 23 || minute > 59 {
        return Err(invalid());
    }
    Ok((hour, minute))
}

/// Checks the syntax of an SRT packet filter string (`SRTO_PACKETFILTER`), for example
/// `fec,cols:10,rows:5`: a filter type followed by `key:value` pairs. libsrt checks the
/// values itself when the socket is configured.
pub fn check_packetfilter(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 512 {
        return Err("must be 1 to 512 characters long".into());
    }
    let mut parts = value.split(',');
    let kind = parts.next().unwrap_or_default();
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("must start with a filter type such as `fec`".into());
    }
    for part in parts {
        let Some((key, val)) = part.split_once(':') else {
            return Err(format!("`{part}` is not a key:value pair"));
        };
        let token = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        };
        if !token(key) || !token(val) {
            return Err(format!("`{part}` is not a key:value pair"));
        }
    }
    Ok(())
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
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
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
    /// Subtitle PIDs to add (teletext or DVB subtitles re-encoded from a subtitle track).
    #[serde(default, skip_serializing_if = "TsSubtitles::is_empty")]
    pub subtitles: TsSubtitles,
}

/// Internet radio output: the audio elementary stream of the stream (ADTS AAC as
/// `audio/aac`, MPEG audio as `audio/mpeg`) over HTTP with ICY headers, for Icecast and
/// SHOUTcast players. The audio is passed on as it is (no re-encoding); a stream whose
/// audio is AC-3, E-AC-3, DTS or Opus shows the output status `unsupported_codec` (use a
/// transcoder profile that produces AAC). The same stream is also answered at
/// `/{stream id}/shoutcast`. A client that sends `Icy-MetaData: 1` gets `StreamTitle`
/// metadata: the programme on air from the EPG, else the stream name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IcecastOutput {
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
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// URL path. Default: `/radio/{id}` with the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Maximum number of simultaneous listeners. Default: unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_clients: Option<u32>,
    /// Station name sent as `icy-name`. Default: the name of the stream, else its id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Genre sent as `icy-genre`. Default: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Audio language to serve (ISO 639-2, for example `nld`): the first audio track with
    /// this language that the output can carry. Default (or when no track has the
    /// language): the first audio track that can be carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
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

/// Which subtitle tracks a segmented output (HLS, DASH) offers, and in which formats.
///
/// Shorthands: `"auto"` (the default: every teletext subtitle page of the PMT plus CC1
/// when the video carries it), `"off"`, or a list of tracks. The long form
/// `{ "tracks": ..., "formats": [...] }` also names the output formats (`webvtt`, `ttml`
/// and `srt`, see [`SubtitleFormat`]; the shorthands mean `["webvtt"]`). DVB bitmap
/// subtitles are never converted (that would need OCR); in TS outputs and HLS with TS
/// segments their PID passes through untouched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Subtitles {
    /// `"auto"` or `"off"`.
    Mode(SubtitleMode),
    /// These tracks, in this order.
    Tracks(Vec<SubtitleTrack>),
    /// Tracks and formats.
    Full(SubtitleConfig),
}

impl Default for Subtitles {
    fn default() -> Self {
        Self::Mode(SubtitleMode::Auto)
    }
}

impl Subtitles {
    /// The track selection, whatever the form.
    #[must_use]
    pub fn tracks(&self) -> SubtitleTracks {
        match self {
            Self::Mode(m) => SubtitleTracks::Mode(*m),
            Self::Tracks(t) => SubtitleTracks::List(t.clone()),
            Self::Full(c) => c.tracks.clone(),
        }
    }

    /// The output formats, whatever the form.
    #[must_use]
    pub fn formats(&self) -> Vec<SubtitleFormat> {
        match self {
            Self::Full(c) => c.formats.clone(),
            _ => vec![SubtitleFormat::Webvtt],
        }
    }

    /// Subtitle PIDs to insert into TS segments (the long form only).
    #[must_use]
    pub fn insert(&self) -> &[SubtitleInsert] {
        match self {
            Self::Full(c) => &c.insert,
            _ => &[],
        }
    }

    /// Whether subtitles are switched off.
    #[must_use]
    pub fn is_off(&self) -> bool {
        matches!(self.tracks(), SubtitleTracks::Mode(SubtitleMode::Off))
            || self.formats().is_empty()
    }
}

/// `auto` or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleMode {
    /// Every teletext subtitle page of the PMT, plus CC1 when present.
    #[default]
    Auto,
    /// No subtitles.
    Off,
}

/// The track part of [`Subtitles`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SubtitleTracks {
    /// `"auto"` or `"off"`.
    Mode(SubtitleMode),
    /// These tracks, in this order.
    List(Vec<SubtitleTrack>),
}

impl Default for SubtitleTracks {
    fn default() -> Self {
        Self::Mode(SubtitleMode::Auto)
    }
}

/// The long form of [`Subtitles`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubtitleConfig {
    /// `"auto"`, `"off"` or a list of tracks. Default: `"auto"`.
    #[serde(default)]
    pub tracks: SubtitleTracks,
    /// Output formats; each at most once. Default: `["webvtt"]`. An empty list turns
    /// subtitles off.
    #[serde(default = "default_subtitle_formats")]
    pub formats: Vec<SubtitleFormat>,
    /// Subtitle PIDs to add to the TS segments (HLS with TS segments only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insert: Vec<SubtitleInsert>,
}

/// The `subtitles` setting of TS outputs (UDP, HTTP-TS, SRT).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TsSubtitles {
    /// Subtitle PIDs to add to the stream, re-encoded from a subtitle track of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insert: Vec<SubtitleInsert>,
}

impl TsSubtitles {
    /// Whether nothing is inserted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.insert.is_empty()
    }
}

/// A subtitle PID added to a TS output, re-encoded from a subtitle track of the stream.
/// The `as` key selects the format. The PMT gets the PID with its descriptor (0x56 for
/// teletext, 0x59 for DVB subtitles).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubtitleInsert {
    /// EBU teletext subtitles (EN 300 706), for receivers that only read teletext.
    Teletext {
        /// Teletext page, 100 to 899. Default: 888.
        #[serde(
            default = "default_insert_page",
            skip_serializing_if = "is_default_insert_page"
        )]
        #[schemars(extend("default" = 888))]
        page: u16,
        /// The track to read the text from (teletext, CEA-608, or DVB subtitles with OCR).
        from: SubtitleTrack,
        /// ISO 639-2 language for the descriptor and the character set. Default: the
        /// language of the source track, else `und`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        /// PID to send it on. Default: the first free PID after the program's streams.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(range(min = 32, max = 8190))]
        pid: Option<u16>,
    },
    /// DVB bitmap subtitles (EN 300 743), rendered with an embedded font.
    Dvb {
        /// The track to read the text from (teletext or CEA-608).
        from: SubtitleTrack,
        /// ISO 639-2 language for the descriptor. Default: the language of the source
        /// track, else `und`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        /// PID to send it on. Default: the first free PID after the program's streams.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(range(min = 32, max = 8190))]
        pid: Option<u16>,
    },
}

impl SubtitleInsert {
    /// The source track.
    #[must_use]
    pub fn from(&self) -> &SubtitleTrack {
        match self {
            Self::Teletext { from, .. } | Self::Dvb { from, .. } => from,
        }
    }

    /// The configured PID.
    #[must_use]
    pub fn pid(&self) -> Option<u16> {
        match self {
            Self::Teletext { pid, .. } | Self::Dvb { pid, .. } => *pid,
        }
    }

    /// The configured language.
    #[must_use]
    pub fn language(&self) -> Option<&str> {
        match self {
            Self::Teletext { language, .. } | Self::Dvb { language, .. } => language.as_deref(),
        }
    }
}

fn default_insert_page() -> u16 {
    888
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_insert_page(page: &u16) -> bool {
    *page == 888
}

fn default_subtitle_formats() -> Vec<SubtitleFormat> {
    vec![SubtitleFormat::Webvtt]
}

/// A subtitle output format. Formats are chosen per output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleFormat {
    /// WebVTT: segments with `X-TIMESTAMP-MAP` for HLS, WebVTT in fMP4 (`wvtt`) for DASH.
    Webvtt,
    /// TTML (IMSC1 text profile) in fMP4 (`stpp`) for DASH, next to or instead of WebVTT.
    /// HLS has no TTML rendition in this version and ignores it.
    Ttml,
    /// SRT: `{base}/sub0.srt` downloads the cues of the last minutes (`?minutes=N`, 1 to
    /// 30, default 5) as a SubRip file. Offered by HLS and DASH outputs.
    Srt,
}

/// One subtitle track. The `source` key selects the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubtitleTrack {
    /// A teletext subtitle page.
    Teletext {
        /// Page number, 100 to 899 (usually 888).
        page: u16,
        /// ISO 639-2 language to announce (three lowercase letters). Default: the
        /// language of the page in the PMT.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// CEA-608 closed captions from the video (ATSC A/53 user data).
    Cea608 {
        /// Caption channel 1 to 4 (CC1..CC4).
        channel: u8,
        /// ISO 639-2 language to announce (three lowercase letters).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// DVB bitmap subtitles (EN 300 743), read with OCR. Needs the OCR models
    /// (`gammity models fetch`); without them the track stays empty.
    Dvb {
        /// The subtitle PID. Default: the first DVB subtitle PID of the PMT.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u16>,
        /// ISO 639-2 language to announce (three lowercase letters). Default: the
        /// language of the subtitling descriptor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        /// Read the bitmaps with OCR. Must be `true` (the default) for a text track.
        #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
        #[schemars(transform = d::yes::schema)]
        ocr: bool,
    },
}

impl SubtitleTrack {
    /// The configured language.
    #[must_use]
    pub fn language(&self) -> Option<&str> {
        match self {
            Self::Teletext { language, .. }
            | Self::Cea608 { language, .. }
            | Self::Dvb { language, .. } => language.as_deref(),
        }
    }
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
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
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
    /// Subtitle renditions (WebVTT). Default: `"auto"`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(extend("default" = "auto"))]
    pub subtitles: Subtitles,
    /// SCTE-35 ad markers in the media playlists. Default: `none`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<HlsAdMarkers>)]
    pub ad_markers: HlsAdMarkers,
    /// Cut a segment at the splice point of an SCTE-35 cue when a keyframe is there (within
    /// a quarter second), so ad boundaries fall on segment boundaries. Never cuts without a
    /// keyframe; segments stay at least one second long.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub split_at_cues: bool,
    /// Run the segmenter only while someone watches: it starts at the first request for the
    /// playlist or a segment (which waits for the first segments) and stops, freeing every
    /// segment, after `idle_s` seconds without a request. For outputs that are played only
    /// now and then. Default: off (the segmenter always runs).
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub on_demand: bool,
    /// With `on_demand`: seconds without a request after which the segmenter stops.
    /// Default: 120.
    #[serde(
        default = "d::segmented_idle_s::get",
        skip_serializing_if = "d::segmented_idle_s::is"
    )]
    #[schemars(transform = d::segmented_idle_s::schema)]
    #[schemars(range(min = 1))]
    pub idle_s: u32,
    /// AES-128 encryption of the segments, with the key served at `{path}/key/{period}.key`
    /// after the same access check as a segment. Stops casual copying, not a determined
    /// client; serve the play listener over HTTPS. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<HlsEncryption>,
    /// DRM: common encryption (`cenc` or `cbcs`) of the fMP4 segments with keys from
    /// a key provider (`drm.providers`), signalled with `EXT-X-KEY` (`SAMPLE-AES-CTR` /
    /// `SAMPLE-AES`) per system. Needs `container: "fmp4"`; cannot be combined with
    /// `encryption`. See docs/drm.md. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm: Option<super::OutputDrm>,
    /// Also upload the output to a server (origin, CDN ingest, S3-compatible store): see
    /// `docs/push.md`. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<HttpPush>,
    /// Low-latency HLS (partial segments): present enables it, with TS and fMP4 segments;
    /// cannot be combined with `encryption`. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_latency: Option<HlsLowLatency>,
    /// ABR ladder: ids of streams whose HLS output (same container) is offered in this
    /// output's multivariant playlist next to this stream's own rendition, ordered by
    /// measured bandwidth. Their playlists and segments are served below this output's path
    /// (`{path}/v/{stream}/...`) with this output's access check and session. Meant for the
    /// renditions of one transcoder, whose keyframes and segments are aligned; another
    /// stream (the untranscoded source) is allowed but not aligned. Default: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
}

/// Low-latency HLS of an output: every segment is also offered as parts of about
/// `part_ms` milliseconds (`{sequence}.{part}.ts`; fMP4: one CMAF chunk per track,
/// `{track}/{sequence}.{part}.m4s`), listed with `EXT-X-PART` in a version 9 playlist, so a
/// player can stay a few parts behind the live edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsLowLatency {
    /// Target part duration in milliseconds (200 to 2000): a part ends at the first video
    /// frame at or after it (radio: the first audio frame). At most half of `segment_s`.
    /// Default: 500.
    #[serde(
        default = "d::hls_part_ms::get",
        skip_serializing_if = "d::hls_part_ms::is"
    )]
    #[schemars(transform = d::hls_part_ms::schema)]
    #[schemars(range(min = 200, max = 2000))]
    pub part_ms: u32,
}

/// AES-128 encryption of an HLS output: whole segments (TS, or the fMP4 media
/// segments; init and WebVTT segments stay clear), AES-128-CBC with the media sequence
/// number as IV. The keys are derived from the secret in `<data_dir>/keys/hls.key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsEncryption {
    /// The method: `aes-128`.
    pub method: HlsEncryptionMethod,
    /// A new key every `rotate_s` seconds (the period of a segment is its start time divided
    /// by `rotate_s`); 0 keeps one key forever. Default: 3600.
    #[serde(
        default = "d::hls_rotate_s::get",
        skip_serializing_if = "d::hls_rotate_s::is"
    )]
    #[schemars(transform = d::hls_rotate_s::schema)]
    pub rotate_s: u32,
    /// Keys from an external key server instead of the installation secret: gammity fetches
    /// the 16 key bytes of every key period from `keyserver.url` and the playlists name
    /// `keyserver.publish` as the key URI (players fetch the key there, not from gammity).
    /// See docs/hls.md. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyserver: Option<HlsKeyServer>,
}

/// An external key server of an AES-128 HLS output (`encryption.keyserver`). In `url` and
/// `publish`, `{stream}`, `{output}` and `{period}` (the key period: the segment's start in
/// UTC seconds divided by `rotate_s`, 0 without rotation) are replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsKeyServer {
    /// Where gammity fetches a key (`GET`, `https://` only): the answer is the 16 key bytes.
    pub url: String,
    /// The key URI the playlists name (`EXT-X-KEY` `URI`): an `http(s)://` address where
    /// players get the same key (with the key server's own authorisation).
    pub publish: String,
    /// `Authorization: Bearer <token>` on the key requests. Shown as `***` by the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// Extra request headers; values are secrets.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, Secret>,
    /// TLS: a CA and a client certificate (mutual TLS). Default: the system's trust store.
    #[serde(default, skip_serializing_if = "super::defaults::is_default")]
    pub tls: super::ProviderTls,
    /// Timeouts, retries and the stale limit (as for DRM key providers).
    #[serde(flatten)]
    pub fetch: super::KeyFetch,
}

/// Encryption method of an HLS output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HlsEncryptionMethod {
    /// AES-128-CBC with PKCS#7 padding over whole segments (`#EXT-X-KEY:METHOD=AES-128`).
    #[serde(rename = "aes-128")]
    Aes128,
}

impl HlsEncryptionMethod {
    /// The name in the configuration and the status (`aes-128`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aes128 => "aes-128",
        }
    }
}

/// How an HLS output marks SCTE-35 ad breaks in its media playlists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HlsAdMarkers {
    /// No markers.
    #[default]
    None,
    /// `#EXT-X-DATERANGE` with `SCTE35-OUT`/`SCTE35-IN`/`SCTE35-CMD` (RFC 8216bis), plus
    /// `#EXT-X-PROGRAM-DATE-TIME` on every segment.
    Daterange,
    /// `#EXT-X-CUE-OUT`, `#EXT-X-CUE-OUT-CONT` and `#EXT-X-CUE-IN`.
    Cue,
    /// Both.
    Both,
}

/// How a DASH output carries SCTE-35 ad cues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DashAdMarkers {
    /// No events.
    #[default]
    None,
    /// An `EventStream` per period with scheme `urn:scte:scte35:2014:xml+bin` (the section,
    /// base64, in a `Signal`/`Binary` element).
    EventStream,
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
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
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
    /// Subtitle adaptation sets (WebVTT in fMP4). Default: `"auto"`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(extend("default" = "auto"))]
    pub subtitles: Subtitles,
    /// SCTE-35 ad cues in the manifest. Default: `none`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<DashAdMarkers>)]
    pub ad_markers: DashAdMarkers,
    /// Cut a segment at the splice point of an SCTE-35 cue when a keyframe is there (see the
    /// HLS output).
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub split_at_cues: bool,
    /// Run the segmenter only while someone watches: it starts at the first request for the
    /// manifest or a segment (which waits for the first segments) and stops, freeing every
    /// segment, after `idle_s` seconds without a request. For outputs that are played only
    /// now and then. Default: off (the segmenter always runs).
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub on_demand: bool,
    /// With `on_demand`: seconds without a request after which the segmenter stops.
    /// Default: 120.
    #[serde(
        default = "d::segmented_idle_s::get",
        skip_serializing_if = "d::segmented_idle_s::is"
    )]
    #[schemars(transform = d::segmented_idle_s::schema)]
    #[schemars(range(min = 1))]
    pub idle_s: u32,
    /// DRM: common encryption (`cenc` or `cbcs`) of the segments with keys from a key
    /// provider (`drm.providers`), signalled with `ContentProtection` elements per system.
    /// See docs/drm.md. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm: Option<super::OutputDrm>,
    /// Also upload the output to a server (origin, CDN ingest, S3-compatible store): see
    /// `docs/push.md`. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<HttpPush>,
    /// ABR ladder: ids of streams whose DASH output is offered as further representations
    /// of this manifest's video adaptation set (`{path}/v/{stream}/...`, this output's access
    /// check and session). They and this stream must be renditions of the same transcoder.
    /// Default: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
}

/// How an RTMP output delivers the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RtmpOutputMode {
    /// gammity connects to an RTMP(S) server (`url`) and publishes the stream to it.
    #[default]
    Push,
    /// Players connect to the shared RTMP server (`rtmp.listeners`) and play `name`:
    /// `rtmp://host/<rtmp.app>/<name>?token=...`.
    Listener,
}

/// How an RTMP output carries SCTE-35 ad cues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RtmpAdMarkers {
    /// No cue points.
    #[default]
    None,
    /// An `onCuePoint` data message per SCTE-35 cue (name `scte35`, the section in base64 in
    /// its parameters).
    CuePoint,
}

/// RTMP output. In `push` mode (the default) gammity connects to an RTMP(S) server and
/// publishes the stream to it. In `listener` mode players connect to the shared RTMP server
/// and play it. H.264 and H.265 (enhanced RTMP) video and AAC audio can be sent; a stream in
/// another codec (MPEG-2 video, MP2, AC-3) shows the output status `unsupported_codec`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtmpOutput {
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
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// `push` (the default): publish to the server at `url`. `listener`: wait for players on
    /// the RTMP server of gammity (`rtmp.listeners`).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RtmpOutputMode>)]
    pub mode: RtmpOutputMode,
    /// `push`: where to publish, `rtmp://host[:port]/app` or `rtmps://...` (default ports
    /// 1935 and 443), for example `rtmp://a.rtmp.youtube.com/live2`. With `key` the URL names
    /// no stream; without `key` it ends in the stream name (and its query).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// `push`: the stream key, sent as the stream name (YouTube and Twitch call it that). To publish
    /// to a gammity listener with a key, use `<name>?key=<key>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Secret>,
    /// Seconds to wait before reconnecting after the connection was lost or refused; the
    /// wait doubles up to 30 seconds (or this value, if larger) while the server stays
    /// unavailable. Default: 5.
    #[serde(
        default = "d::rtmp_reconnect_s::get",
        skip_serializing_if = "d::rtmp_reconnect_s::is"
    )]
    #[schemars(transform = d::rtmp_reconnect_s::schema)]
    #[schemars(range(min = 1))]
    pub reconnect_s: u32,
    /// `listener`: the play name, the last part of the RTMP URL. Default: the stream id.
    /// Letters, digits, `.`, `_` and `-`; unique over all RTMP listener outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub name: Option<String>,
    /// `listener`: maximum number of simultaneous players. Default: unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_clients: Option<u32>,
    /// `listener`: access policy for players of this output; replaces the stream's `play` and
    /// `auth.play`. `allow`, `deny`, `backend` and `require` (`token`) apply to RTMP players;
    /// the token comes from `?token=` (and `&expires=`) in the stream name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
    /// SCTE-35 ad cues as `onCuePoint` data messages, to players and to the server a push
    /// output publishes to. Default: `none`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RtmpAdMarkers>)]
    pub ad_markers: RtmpAdMarkers,
    /// Ask a hook for the destination and the stream key every time the output connects, for
    /// example a key from a vault. Push mode only. The configured `url` stays required: it
    /// is the fallback and the host the answer is checked against. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<OutputResolve>,
}

impl RtmpOutput {
    /// The play name of a listener output: `name`, else the stream id.
    #[must_use]
    pub fn play_name<'a>(&'a self, stream_id: &'a str) -> &'a str {
        self.name.as_deref().unwrap_or(stream_id)
    }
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
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// `caller` connects to `host`, `listener` waits on `port`.
    pub mode: SrtMode,
    /// Remote host (caller) or local address to bind (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener). Not set for an output on the shared SRT
    /// port (`shared`).
    #[serde(default, skip_serializing_if = "d::is_zero_u16")]
    pub port: u16,
    /// Listener only: serve the callers on the shared SRT port of the server (`srt.port`)
    /// instead of a port of its own. Callers pick this output with their stream id
    /// (`#!::r=<stream>` or just `<stream>`).
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub shared: bool,
    /// Local network interface (name or IP address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Listener on an interface name: which addresses of it to listen on (`v4`, `v6` or
    /// `both`). Default `v4`: only its IPv4 addresses, as before this setting existed. An
    /// IP address in `host` or `interface` decides by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "v4"))]
    pub ip_version: Option<super::SrtIpVersion>,
    /// Listener on an interface name with IPv6: also listen on the link-local address
    /// (`fe80::`, with the interface as scope). Callers must then use the scoped address.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub link_local: bool,
    /// Bond several network paths into one connection (SRT socket groups): `broadcast`
    /// sends every packet over every path, `backup` uses one path and switches when it
    /// fails. Needs `paths`; the peer must support bonding. See docs/srt-bonding.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bonding: Option<super::SrtBonding>,
    /// With `bonding`: the network paths (2 to 8), each with its own `host`, `port` and
    /// optional `interface` and `weight`. They take the place of `host`, `port` and
    /// `interface`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<super::SrtPath>,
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
    /// SRT stream id (access control string) that a caller sends. On the shared SRT port: the
    /// name callers ask for in their stream id instead of the stream id.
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
    /// libsrt packet filter (`SRTO_PACKETFILTER`), for example `fec,cols:10,rows:5` for
    /// forward error correction. The peer must support the same filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packetfilter: Option<String>,
    /// Maximum send bandwidth in kbit/s, retransmissions included (`SRTO_MAXBW`).
    /// Default: libsrt's (1 Gbit/s in live mode), or relative to the input rate when
    /// `inputbw_kbps` or `oheadbw` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub maxbw_kbps: Option<u64>,
    /// Expected input rate in kbit/s (`SRTO_INPUTBW`); the bandwidth limit is this rate plus
    /// `oheadbw` percent. Default: libsrt measures the input rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub inputbw_kbps: Option<u64>,
    /// Bandwidth for retransmissions in percent above the input rate, 5 to 100
    /// (`SRTO_OHEADBW`; libsrt default 25). Not together with `maxbw_kbps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 5, max = 100))]
    pub oheadbw: Option<u8>,
    /// Log the libsrt statistics of every connection every this many seconds as one JSON
    /// line (log target `gammity::srt::stats`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub statsout_s: Option<u32>,
    /// Scramble the output with BISS. Not supported yet by the runtime: validation rejects it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scramble: Option<OutputScramble>,
    /// Subtitle PIDs to add (teletext or DVB subtitles re-encoded from a subtitle track).
    #[serde(default, skip_serializing_if = "TsSubtitles::is_empty")]
    pub subtitles: TsSubtitles,
    /// Ask a hook for the destination, the stream id and the passphrase every time the
    /// output connects. Caller mode only. The configured `host` and `port` stay required:
    /// they are the fallback and what the answer is checked against. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<OutputResolve>,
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

/// Where the picture of a preview output comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSource {
    /// Decoded here from the stream with ffmpeg.
    #[default]
    Decode,
    /// Relayed from the gammity upstream the stream is pulled from (a `gammity` input over the
    /// link): no ffmpeg runs, and `mode`, `width` and `quality` do not apply.
    Link,
}

/// JPEG preview output (requires ffmpeg, except with `source: "link"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewOutput {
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
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// Where the picture comes from: decoded here (`decode`) or relayed from the gammity
    /// upstream of the stream (`link`, needs a `gammity` input; the picture is fetched when a
    /// viewer asks for it).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PreviewSource>)]
    pub source: PreviewSource,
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

/// Which modulator driver an output uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModulatorBackendKind {
    /// Digital Devices modulator cards (`/dev/dvb/adapterN/modM`, the `ddbridge` driver).
    #[default]
    DigitalDevices,
    /// HiDes IT950x USB modulators. Not implemented yet: the output reports itself as
    /// unavailable.
    Hides,
    /// TBS modulator cards. Not implemented yet: the output reports itself as unavailable.
    Tbs,
}

/// Broadcast standard of a modulator output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModulatorStandard {
    /// DVB-C (QAM, with a symbol rate).
    #[default]
    DvbC,
    /// DVB-T (OFDM, with a channel bandwidth).
    DvbT,
}

/// Constellation of a modulator output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModulatorModulation {
    /// QPSK (DVB-T only).
    Qpsk,
    /// 16-QAM.
    Qam16,
    /// 32-QAM (DVB-C only).
    Qam32,
    /// 64-QAM.
    Qam64,
    /// 128-QAM (DVB-C only).
    Qam128,
    /// 256-QAM (DVB-C only).
    #[default]
    Qam256,
}

/// A DVB modulator output: the stream is written to a modulator card that puts it on a cable
/// or antenna output (experimental; the Digital Devices driver is the only one implemented, and
/// nothing here has run against hardware yet). See `docs/modulators.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModulatorOutput {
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
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// The modulator driver.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ModulatorBackendKind>)]
    pub backend: ModulatorBackendKind,
    /// Device node of the modulator channel, for example `/dev/dvb/adapter1/mod0`. When the
    /// node does not exist on this host the output reports itself as unavailable and is not
    /// retried until the configuration changes or gammity restarts.
    pub device: String,
    /// Broadcast standard.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ModulatorStandard>)]
    pub standard: ModulatorStandard,
    /// Centre frequency of the output channel in MHz. Digital Devices FSM cards: 114 to 874 in
    /// steps of 8 MHz.
    #[schemars(range(min = 47.0, max = 1002.0))]
    pub frequency_mhz: f64,
    /// Constellation.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ModulatorModulation>)]
    pub modulation: ModulatorModulation,
    /// DVB-C symbol rate in kilo-symbols per second. Default 6900. Digital Devices cards of the
    /// first generation only support 6900.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1000, max = 7100))]
    #[schemars(extend("default" = 6900))]
    #[schemars(extend("x-applies-when" = {"standard": ["dvb_c"]}))]
    pub symbol_rate_kbd: Option<u32>,
    /// DVB-T channel bandwidth in MHz (6, 7 or 8). Default 8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 8))]
    #[schemars(extend("x-applies-when" = {"standard": ["dvb_t"]}))]
    pub bandwidth_mhz: Option<u8>,
    /// Output gain of the variable gain amplifier, 0 to 255 in steps of 0.125 dB (cards that
    /// have one). High values clip the output amplifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<u8>,
    /// Output attenuation in dB, 0 to 31 (switched resistor network).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 31))]
    pub attenuation_db: Option<u8>,
    /// Bitrate of the incoming transport stream in kbit/s. The card inserts extra null packets
    /// for the difference with the channel's bitrate (DVB-C only). Set it when the stream is
    /// constant bitrate; leave it out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub input_bitrate_kbps: Option<u32>,
}
