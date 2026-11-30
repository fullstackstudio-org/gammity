//! Stream inputs.

use std::{collections::BTreeMap, net::IpAddr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    cas::Descramble,
    defaults::{self as d, is_default},
    net::RtpMode,
    t2mi::T2mi,
};
use crate::secret::Secret;

/// One input of a stream. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    /// UDP or RTP over UDP, unicast or multicast.
    Udp(UdpInput),
    /// MPEG-TS over HTTP(S).
    Http(HttpInput),
    /// HLS playlist.
    Hls(HlsInput),
    /// SRT, as caller or listener.
    Srt(SrtInput),
    /// RTSP (IP cameras): MPEG-TS or H.264/H.265 and AAC over RTP, muxed into TS.
    Rtsp(RtspInput),
    /// RTMP: a publisher (OBS, an encoder) sends H.264/H.265 and AAC to the RTMP server,
    /// muxed into TS.
    Rtmp(RtmpInput),
    /// A local TS file.
    File(FileInput),
    /// A DVB adapter.
    Dvb(DvbInput),
    /// A still image (PNG or JPEG) turned into a low-bitrate TS: a "no signal" slate.
    Image(ImageInput),
    /// The output of another stream. Reserved for a later phase.
    Stream(StreamInput),
    /// One rendition of a transcoder (`transcoders[]`): the transcoded stream.
    Transcode(TranscodeInput),
}

impl Input {
    /// The input id, unique within its stream.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Udp(i) => &i.id,
            Self::Http(i) => &i.id,
            Self::Hls(i) => &i.id,
            Self::Srt(i) => &i.id,
            Self::Rtsp(i) => &i.id,
            Self::Rtmp(i) => &i.id,
            Self::File(i) => &i.id,
            Self::Dvb(i) => &i.id,
            Self::Image(i) => &i.id,
            Self::Stream(i) => &i.id,
            Self::Transcode(i) => &i.id,
        }
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Udp(_) => "udp",
            Self::Http(_) => "http",
            Self::Hls(_) => "hls",
            Self::Srt(_) => "srt",
            Self::Rtsp(_) => "rtsp",
            Self::Rtmp(_) => "rtmp",
            Self::File(_) => "file",
            Self::Dvb(_) => "dvb",
            Self::Image(_) => "image",
            Self::Stream(_) => "stream",
            Self::Transcode(_) => "transcode",
        }
    }

    /// Whether the input is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        match self {
            Self::Udp(i) => i.enabled,
            Self::Http(i) => i.enabled,
            Self::Hls(i) => i.enabled,
            Self::Srt(i) => i.enabled,
            Self::Rtsp(i) => i.enabled,
            Self::Rtmp(i) => i.enabled,
            Self::File(i) => i.enabled,
            Self::Dvb(i) => i.enabled,
            Self::Image(i) => i.enabled,
            Self::Stream(i) => i.enabled,
            Self::Transcode(i) => i.enabled,
        }
    }

    /// The program number to select from a multi-program source, if set.
    #[must_use]
    pub fn pnr(&self) -> Option<u16> {
        match self {
            Self::Udp(i) => i.pnr,
            Self::Http(i) => i.pnr,
            Self::Hls(i) => i.pnr,
            Self::Srt(i) => i.pnr,
            Self::Rtsp(i) => i.pnr,
            Self::Rtmp(_) => None,
            Self::File(i) => i.pnr,
            Self::Dvb(i) => i.pnr,
            Self::Image(_) => None,
            Self::Stream(i) => i.pnr,
            Self::Transcode(i) => i.pnr,
        }
    }

    /// The input's own descrambling, if configured. For a `dvb` input the default of its
    /// adapter is not included; see `Config::input_descramble`.
    #[must_use]
    pub fn descramble(&self) -> Option<&Descramble> {
        match self {
            Self::Udp(i) => i.descramble.as_ref(),
            Self::Http(i) => i.descramble.as_ref(),
            Self::Hls(i) => i.descramble.as_ref(),
            Self::Srt(i) => i.descramble.as_ref(),
            Self::Rtsp(i) => i.descramble.as_ref(),
            Self::Rtmp(_) => None,
            Self::File(i) => i.descramble.as_ref(),
            Self::Dvb(i) => i.descramble.as_ref(),
            Self::Image(_) => None,
            Self::Stream(i) => i.descramble.as_ref(),
            Self::Transcode(_) => None,
        }
    }

    /// The T2-MI decapsulation of a network or file input, if configured.
    #[must_use]
    pub fn t2mi(&self) -> Option<&T2mi> {
        match self {
            Self::Udp(i) => i.t2mi.as_ref(),
            Self::Http(i) => i.t2mi.as_ref(),
            Self::Srt(i) => i.t2mi.as_ref(),
            Self::File(i) => i.t2mi.as_ref(),
            _ => None,
        }
    }

    /// The configured failover priority, if set (1 = highest).
    #[must_use]
    pub fn priority(&self) -> Option<u32> {
        match self {
            Self::Udp(i) => i.priority,
            Self::Http(i) => i.priority,
            Self::Hls(i) => i.priority,
            Self::Srt(i) => i.priority,
            Self::Rtsp(i) => i.priority,
            Self::Rtmp(i) => i.priority,
            Self::File(i) => i.priority,
            Self::Dvb(i) => i.priority,
            Self::Image(i) => i.priority,
            Self::Stream(i) => i.priority,
            Self::Transcode(i) => i.priority,
        }
    }

    /// Seconds without data before the input counts as failed, if set.
    #[must_use]
    pub fn timeout_s(&self) -> Option<u32> {
        match self {
            Self::Udp(i) => i.timeout_s,
            Self::Http(i) => i.timeout_s,
            Self::Hls(i) => i.timeout_s,
            Self::Srt(i) => i.timeout_s,
            Self::Rtsp(i) => i.timeout_s,
            Self::Rtmp(i) => i.timeout_s,
            Self::File(i) => i.timeout_s,
            Self::Dvb(i) => i.timeout_s,
            Self::Image(i) => i.timeout_s,
            Self::Stream(i) => i.timeout_s,
            Self::Transcode(i) => i.timeout_s,
        }
    }
}

/// UDP or RTP input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::url_options::url_shorthand_schema)]
pub struct UdpInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Multicast group or unicast address to receive on.
    pub address: IpAddr,
    /// UDP port.
    #[serde(default = "d::udp_port::get", skip_serializing_if = "d::udp_port::is")]
    #[schemars(transform = d::udp_port::schema)]
    pub port: u16,
    /// Network interface (name or IP address) used for the multicast join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Source address for source-specific multicast (SSM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<IpAddr>,
    /// RTP handling: `auto`, `true` or `false`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RtpMode>)]
    pub rtp: RtpMode,
    /// Socket receive buffer in KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub socket_buffer_kb: Option<u32>,
    /// Re-send the IGMP join every this many seconds. Default: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub igmp_renew_s: Option<u32>,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Take the inner transport stream out of a T2-MI feed on this input. Untested on real
    /// feeds; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
}

/// MPEG-TS over HTTP(S).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// `http://` or `https://` URL.
    pub url: String,
    /// Extra request headers. Values may be secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Value of the `User-Agent` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Connection timeout in seconds.
    #[serde(
        default = "d::http_connect_timeout_s::get",
        skip_serializing_if = "d::http_connect_timeout_s::is"
    )]
    #[schemars(transform = d::http_connect_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub connect_timeout_s: u32,
    /// Seconds to wait before reconnecting.
    #[serde(
        default = "d::http_reconnect_delay_s::get",
        skip_serializing_if = "d::http_reconnect_delay_s::is"
    )]
    #[schemars(transform = d::http_reconnect_delay_s::schema)]
    pub reconnect_delay_s: u32,
    /// Verify the server certificate.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub tls_verify: bool,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Take the inner transport stream out of a T2-MI feed on this input. Untested on real
    /// feeds; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
}

/// Named HLS variant choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HlsVariantName {
    /// The variant with the highest bandwidth.
    #[default]
    Highest,
    /// The variant with the lowest bandwidth.
    Lowest,
}

/// Pick the best variant up to a bandwidth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsMaxBandwidth {
    /// Maximum bandwidth in bits per second.
    #[schemars(range(min = 1))]
    pub max_bandwidth: u64,
}

/// Pick a variant by its position in the master playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsIndex {
    /// Zero-based index in the master playlist.
    pub index: u32,
}

/// Which variant of a master playlist to play.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum HlsVariant {
    /// `"highest"` or `"lowest"`.
    Named(HlsVariantName),
    /// `{ "max_bandwidth": <bits/s> }`.
    MaxBandwidth(HlsMaxBandwidth),
    /// `{ "index": <n> }`.
    Index(HlsIndex),
}

impl Default for HlsVariant {
    fn default() -> Self {
        Self::Named(HlsVariantName::Highest)
    }
}

/// HLS input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HlsInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// `http://` or `https://` URL of the playlist.
    pub url: String,
    /// Variant to play when the URL is a master playlist.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<HlsVariant>)]
    pub variant: HlsVariant,
    /// Extra request headers. Values may be secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Value of the `User-Agent` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Timeout for fetching one segment, in seconds.
    #[serde(
        default = "d::hls_segment_timeout_s::get",
        skip_serializing_if = "d::hls_segment_timeout_s::is"
    )]
    #[schemars(transform = d::hls_segment_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub segment_timeout_s: u32,
    /// How many segments from the live edge to start at.
    #[serde(
        default = "d::hls_live_edge_segments::get",
        skip_serializing_if = "d::hls_live_edge_segments::is"
    )]
    #[schemars(transform = d::hls_live_edge_segments::schema)]
    #[schemars(range(min = 1))]
    pub live_edge_segments: u32,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
}

/// SRT connection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SrtMode {
    /// Connect to a remote listener.
    Caller,
    /// Wait for a remote caller.
    Listener,
}

/// SRT input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::url_options::url_shorthand_schema)]
pub struct SrtInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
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
    /// Receive latency in milliseconds.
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
    /// Access policy for senders publishing to this listener; replaces `auth.publish`. Only
    /// `allow`, `deny` and `backend` apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PlayPolicy>,
    /// libsrt packet filter (`SRTO_PACKETFILTER`), for example `fec,cols:10,rows:5` for
    /// forward error correction. The peer must support the same filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packetfilter: Option<String>,
    /// Log the libsrt statistics of the connection every this many seconds as one JSON line
    /// (log target `gammity::srt::stats`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub statsout_s: Option<u32>,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Take the inner transport stream out of a T2-MI feed on this input. Untested on real
    /// feeds; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
}

/// How an RTMP input gets its stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RtmpMode {
    /// A publisher connects to the RTMP server (`rtmp.listeners`) and publishes `name`.
    Listener,
    /// gammity connects to an RTMP server (`url`) and plays a stream from it.
    Caller,
}

/// RTMP input. In `listener` mode the input registers its publish `name` on the shared RTMP
/// server; a publisher sends to `rtmp://host/<rtmp.app>/<name>?key=<key>` (OBS: server
/// `rtmp://host/<rtmp.app>`, stream key `<name>?key=<key>`). In `caller` mode gammity
/// connects to the RTMP(S) server at `url` and plays the stream it names. H.264 or H.265
/// (enhanced RTMP) and AAC are muxed into an SPTS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtmpInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// `listener`: wait for a publisher on the RTMP server. `caller`: play a stream from the
    /// server at `url`.
    pub mode: RtmpMode,
    /// `caller`: the stream to play, `rtmp://host[:port]/app/stream[?query]` or `rtmps://...`
    /// (default ports 1935 and 443). Credentials of the server belong in the query of the
    /// stream name (`?key=...`); the query is masked in the API and in logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Publish name (the last part of the RTMP URL). Default: the stream id. Letters, digits,
    /// `.`, `_` and `-`; unique over all RTMP listener inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub name: Option<String>,
    /// Stream key the publisher must send as `?key=` (compared in constant time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Secret>,
    /// Access policy for publishers of this input; replaces `auth.publish`. Only `allow`,
    /// `deny` and `backend` apply; `token`, `user` and `password` of the stream key's query
    /// reach the backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PlayPolicy>,
}

impl RtmpInput {
    /// The publish name: `name`, else the stream id.
    #[must_use]
    pub fn publish_name<'a>(&'a self, stream_id: &'a str) -> &'a str {
        self.name.as_deref().unwrap_or(stream_id)
    }
}

/// How RTP is carried from an RTSP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RtspTransport {
    /// RTP interleaved in the RTSP TCP connection: works through NAT and firewalls.
    #[default]
    Tcp,
    /// RTP and RTCP on separate UDP ports (unicast).
    Udp,
}

/// Which media of an RTSP session to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RtspTracks {
    /// Video and audio.
    #[default]
    All,
    /// Only the video track.
    Video,
    /// Only the audio track.
    Audio,
}

/// RTSP input (IP cameras, encoders). MPEG-TS payloads (RTP payload type 33) pass through;
/// H.264, H.265 and AAC payloads are muxed into an SPTS by gammity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtspInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed, and the RTSP response
    /// timeout. Default: 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// `rtsp://` or `rtsps://` URL. Credentials may be given as user info
    /// (`rtsp://user:pass@host/path`); prefer `username` and `password` for secrets.
    pub url: String,
    /// User name for Basic or Digest authentication; overrides the user info of the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password for Basic or Digest authentication; overrides the user info of the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// `tcp` (RTP interleaved in the RTSP connection) or `udp`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RtspTransport>)]
    pub transport: RtspTransport,
    /// Which media to receive: `all`, `video` or `audio`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RtspTracks>)]
    pub tracks: RtspTracks,
    /// Value of the `User-Agent` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Connection timeout in seconds.
    #[serde(
        default = "d::rtsp_connect_timeout_s::get",
        skip_serializing_if = "d::rtsp_connect_timeout_s::is"
    )]
    #[schemars(transform = d::rtsp_connect_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub connect_timeout_s: u32,
    /// Seconds to wait before reconnecting; doubles on repeated failures (up to 30 s).
    #[serde(
        default = "d::http_reconnect_delay_s::get",
        skip_serializing_if = "d::http_reconnect_delay_s::is"
    )]
    #[schemars(transform = d::http_reconnect_delay_s::schema)]
    pub reconnect_delay_s: u32,
    /// Verify the server certificate of an `rtsps://` URL.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub tls_verify: bool,
    /// Descramble this input (MPEG-TS payloads only). Descrambling is only lawful for content
    /// you hold the rights to or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
}

/// Pacing of a file input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FilePace {
    /// Pace on the PCR timestamps in the file.
    #[default]
    Pcr,
}

/// A local TS file, for tests and slates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Path of the TS file.
    pub path: String,
    /// Start over at the end of the file.
    #[serde(
        rename = "loop",
        default = "d::yes::get",
        skip_serializing_if = "d::yes::is"
    )]
    #[schemars(transform = d::yes::schema)]
    pub looped: bool,
    /// How playback is paced.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<FilePace>)]
    pub pace: FilePace,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Take the inner transport stream out of a T2-MI feed on this input. Untested on real
    /// feeds; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
}

/// A DVB adapter input: a program of the transponder an adapter is tuned to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvbInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Id of the adapter (`adapters[].id`) to receive from. Without `pnr` the whole
    /// transponder is taken as a multi-program stream.
    pub adapter: String,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
}

/// Audio codec of the silent track of an image input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageAudioCodec {
    /// MPEG-1 Layer II, 48 kHz stereo, 64 kbit/s.
    #[default]
    Mp2,
    /// AAC-LC, 48 kHz stereo, 64 kbit/s.
    Aac,
}

/// A still image turned into a transport stream: H.264 video of the picture (with an optional
/// text line) and optionally a silent audio track. `ffmpeg` renders a short loop once when the
/// input starts; gammity then plays that loop with a continuous clock. Typical use: the last
/// input of a stream (lowest priority) as a "no signal" slate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Path of a PNG or JPEG file. Exactly one of `path` and `url` is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `http://` or `https://` URL of a PNG or JPEG picture, fetched when the input starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Video width in pixels (even). The picture is scaled to fit and padded.
    #[serde(
        default = "d::image_width::get",
        skip_serializing_if = "d::image_width::is"
    )]
    #[schemars(transform = d::image_width::schema)]
    #[schemars(range(min = 16, max = 3840))]
    pub width: u32,
    /// Video height in pixels (even).
    #[serde(
        default = "d::image_height::get",
        skip_serializing_if = "d::image_height::is"
    )]
    #[schemars(transform = d::image_height::schema)]
    #[schemars(range(min = 16, max = 2160))]
    pub height: u32,
    /// Frames per second.
    #[serde(
        default = "d::image_fps::get",
        skip_serializing_if = "d::image_fps::is"
    )]
    #[schemars(transform = d::image_fps::schema)]
    #[schemars(range(min = 1, max = 60))]
    pub fps: u32,
    /// Video bitrate in kbit/s. A still picture needs little.
    #[serde(
        default = "d::image_video_bitrate_kbps::get",
        skip_serializing_if = "d::image_video_bitrate_kbps::is"
    )]
    #[schemars(transform = d::image_video_bitrate_kbps::schema)]
    #[schemars(range(min = 50, max = 20000))]
    pub video_bitrate_kbps: u32,
    /// Add a silent audio track (players and some receivers expect audio).
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub audio: bool,
    /// Codec of the silent audio track.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ImageAudioCodec>)]
    pub audio_codec: ImageAudioCodec,
    /// One line of text drawn over the bottom of the picture, for example "No signal".
    /// Needs an ffmpeg with the `drawtext` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// The output of another stream as input. Reserved: validation rejects it for now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Id of the stream to take as input. Reserved.
    pub stream: String,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
}

/// One rendition of a transcoder as an input (AD-35). The rendition becomes an ordinary stream:
/// analyzer, failover, outputs and access work as for any other input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TranscodeInput {
    /// Input id, unique within the stream.
    pub id: String,
    /// Disabled inputs are ignored.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Program number to select from a multi-program source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest. Default: the position in the stream's input list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed. Default: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// Id of the transcoder (`transcoders[]`).
    pub transcoder: String,
    /// Id of the rendition of that transcoder.
    pub rendition: String,
}
