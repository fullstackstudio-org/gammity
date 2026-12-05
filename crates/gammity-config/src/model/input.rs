//! Stream inputs.

use std::{collections::BTreeMap, net::IpAddr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    cas::Descramble,
    defaults::{self as d, is_default},
    hooks::InputResolve,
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
    /// RIST (simple, main or advanced profile), as caller or listener.
    Rist(super::RistInput),
    /// RTSP (IP cameras): MPEG-TS or H.264/H.265 and AAC over RTP, muxed into TS.
    Rtsp(RtspInput),
    /// RTMP: a publisher (OBS, an encoder) sends H.264/H.265 and AAC to the RTMP server,
    /// muxed into TS.
    Rtmp(RtmpInput),
    /// A local TS file.
    File(FileInput),
    /// A capture file (pcap or pcapng) replayed on its timestamps: the TS of one UDP or RTP
    /// flow in it.
    Pcap(PcapInput),
    /// A DVB adapter.
    Dvb(DvbInput),
    /// A local capture device: a V4L2 camera or capture card, with optional ALSA audio. Linux
    /// only; encoded by a supervised ffmpeg worker.
    Capture(CaptureInput),
    /// A still image (PNG or JPEG) turned into a low-bitrate TS: a "no signal" slate.
    Image(ImageInput),
    /// The output of another stream of this server (after its processing), in process.
    Stream(StreamInput),
    /// One rendition of a transcoder (`transcoders[]`): the transcoded stream.
    Transcode(TranscodeInput),
    /// A stream of another gammity, pulled over the signed gammity link (`link.upstreams`).
    Gammity(GammityInput),
    /// Internal: the fallback of one rendition of a stream that is transcoded
    /// inline, rendered independently of the transcoder. Only the lowering makes it; a config
    /// file cannot name it.
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    Fallback(FallbackInput),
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
            Self::Rist(i) => &i.id,
            Self::Rtsp(i) => &i.id,
            Self::Rtmp(i) => &i.id,
            Self::File(i) => &i.id,
            Self::Pcap(i) => &i.id,
            Self::Dvb(i) => &i.id,
            Self::Capture(i) => &i.id,
            Self::Image(i) => &i.id,
            Self::Stream(i) => &i.id,
            Self::Transcode(i) => &i.id,
            Self::Gammity(i) => &i.id,
            Self::Fallback(i) => &i.id,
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
            Self::Rist(_) => "rist",
            Self::Rtsp(_) => "rtsp",
            Self::Rtmp(_) => "rtmp",
            Self::File(_) => "file",
            Self::Pcap(_) => "pcap",
            Self::Dvb(_) => "dvb",
            Self::Capture(_) => "capture",
            Self::Image(_) => "image",
            Self::Stream(_) => "stream",
            Self::Transcode(_) => "transcode",
            Self::Gammity(_) => "gammity",
            Self::Fallback(_) => "fallback",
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
            Self::Rist(i) => i.enabled,
            Self::Rtsp(i) => i.enabled,
            Self::Rtmp(i) => i.enabled,
            Self::File(i) => i.enabled,
            Self::Pcap(i) => i.enabled,
            Self::Dvb(i) => i.enabled,
            Self::Capture(i) => i.enabled,
            Self::Image(i) => i.enabled,
            Self::Stream(i) => i.enabled,
            Self::Transcode(i) => i.enabled,
            Self::Gammity(i) => i.enabled,
            Self::Fallback(i) => i.enabled,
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
            Self::Rist(i) => i.pnr,
            Self::Rtsp(i) => i.pnr,
            Self::Rtmp(_) => None,
            Self::File(i) => i.pnr,
            Self::Pcap(i) => i.pnr,
            Self::Dvb(i) => i.pnr,
            Self::Capture(_) => None,
            Self::Image(_) => None,
            Self::Stream(i) => i.pnr,
            Self::Transcode(i) => i.pnr,
            Self::Gammity(i) => i.pnr,
            Self::Fallback(_) => None,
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
            Self::Rist(i) => i.descramble.as_ref(),
            Self::Rtsp(i) => i.descramble.as_ref(),
            Self::Rtmp(_) => None,
            Self::File(i) => i.descramble.as_ref(),
            Self::Pcap(_) => None,
            Self::Dvb(i) => i.descramble.as_ref(),
            Self::Capture(_) => None,
            Self::Image(_) => None,
            Self::Stream(i) => i.descramble.as_ref(),
            Self::Transcode(_) => None,
            Self::Gammity(_) | Self::Fallback(_) => None,
        }
    }

    /// Whether the global default `descramble` applies to this kind of input: the inputs that
    /// have a `descramble` setting of their own and read a raw source. A `stream` input reads
    /// a local stream that is descrambled already, and the other kinds (rtmp, image,
    /// transcode, gammity) have no `descramble`.
    #[must_use]
    pub fn takes_global_descramble(&self) -> bool {
        matches!(
            self,
            Self::Udp(_)
                | Self::Http(_)
                | Self::Hls(_)
                | Self::Srt(_)
                | Self::Rist(_)
                | Self::Rtsp(_)
                | Self::File(_)
                | Self::Dvb(_)
        )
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

    /// The stable mode (delay buffer, redundant sources) of a network input, if configured.
    #[must_use]
    pub fn stable(&self) -> Option<&StableMode> {
        match self {
            Self::Udp(i) => i.stable.as_ref(),
            Self::Http(i) => i.stable.as_ref(),
            Self::Hls(i) => i.stable.as_ref(),
            Self::Srt(i) => i.stable.as_ref(),
            _ => None,
        }
    }

    /// The stable mode of the input, to change it.
    pub fn stable_mut(&mut self) -> Option<&mut StableMode> {
        match self {
            Self::Udp(i) => i.stable.as_mut(),
            Self::Http(i) => i.stable.as_mut(),
            Self::Hls(i) => i.stable.as_mut(),
            Self::Srt(i) => i.stable.as_mut(),
            _ => None,
        }
    }

    /// The hook that gives the input its address, if bound (`http`, `hls`, `rtsp`, and `rtmp`
    /// and `srt` in caller mode).
    #[must_use]
    pub fn resolve(&self) -> Option<&InputResolve> {
        match self {
            Self::Http(i) => i.resolve.as_ref(),
            Self::Hls(i) => i.resolve.as_ref(),
            Self::Rtsp(i) => i.resolve.as_ref(),
            Self::Rtmp(i) => i.resolve.as_ref(),
            Self::Srt(i) => i.resolve.as_ref(),
            _ => None,
        }
    }

    /// The address guard of the input, if set (`http`, `hls`, `rtsp`, `rtmp`, `srt`).
    #[must_use]
    pub fn guard(&self) -> Option<&InputGuard> {
        match self {
            Self::Http(i) => i.guard.as_ref(),
            Self::Hls(i) => i.guard.as_ref(),
            Self::Rtsp(i) => i.guard.as_ref(),
            Self::Rtmp(i) => i.guard.as_ref(),
            Self::Srt(i) => i.guard.as_ref(),
            _ => None,
        }
    }

    /// Sets the address guard of an input that can have one (`http`, `hls`, `rtsp`, `rtmp`,
    /// `srt`); other types are left alone.
    pub fn set_guard(&mut self, guard: Option<InputGuard>) {
        match self {
            Self::Http(i) => i.guard = guard,
            Self::Hls(i) => i.guard = guard,
            Self::Rtsp(i) => i.guard = guard,
            Self::Rtmp(i) => i.guard = guard,
            Self::Srt(i) => i.guard = guard,
            _ => {}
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
            Self::Rist(i) => i.priority,
            Self::Rtsp(i) => i.priority,
            Self::Rtmp(i) => i.priority,
            Self::File(i) => i.priority,
            Self::Pcap(i) => i.priority,
            Self::Dvb(i) => i.priority,
            Self::Capture(i) => i.priority,
            Self::Image(i) => i.priority,
            Self::Stream(i) => i.priority,
            Self::Transcode(i) => i.priority,
            Self::Gammity(i) => i.priority,
            Self::Fallback(i) => i.priority,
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
            Self::Rist(i) => i.timeout_s,
            Self::Rtsp(i) => i.timeout_s,
            Self::Rtmp(i) => i.timeout_s,
            Self::File(i) => i.timeout_s,
            Self::Pcap(i) => i.timeout_s,
            Self::Dvb(i) => i.timeout_s,
            Self::Capture(i) => i.timeout_s,
            Self::Image(i) => i.timeout_s,
            Self::Stream(i) => i.timeout_s,
            Self::Transcode(i) => i.timeout_s,
            Self::Gammity(i) => i.timeout_s,
            Self::Fallback(_) => None,
        }
    }
}

/// The address guard of an input (`guard`): set by provisioning on the inputs a
/// `source.discover` hook wrote, with the `allowed_hosts` of the hook's endpoint at that time.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputGuard {
    /// Hosts whose addresses are not restricted: exact names, `*.example.com` or IP
    /// addresses. Every other host may not resolve to (or be) a loopback, link-local,
    /// unspecified or multicast address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

/// UDP or RTP input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::url_options::url_shorthand_schema)]
pub struct UdpInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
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
    /// Stable mode for an unstable source: a delay buffer between the input and the stream,
    /// paced by the source's PCR, and optionally redundant sources merged with this one. See
    /// docs/inputs.md, "Stable mode".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable: Option<StableMode>,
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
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
    /// Alternate URLs with the same content (other CDN edges or hosts). A failing request
    /// moves to the next healthy one; the URLs are scored by their recent results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    /// Stable mode for an unstable source: a delay buffer between the input and the stream,
    /// paced by the source's PCR, and optionally redundant sources merged with this one. See
    /// docs/inputs.md, "Stable mode".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable: Option<StableMode>,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Take the inner transport stream out of a T2-MI feed on this input. Untested on real
    /// feeds; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
    /// Ask a hook for the address (and credentials) of this input every time it connects,
    /// for example a signed CDN URL that expires. The configured address stays the fallback
    /// (`on_error: "configured"`) and what the dashboard shows. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<InputResolve>,
    /// The address guard of an input a `source.discover` hook wrote (set by provisioning): every
    /// address it connects to, including redirects and HLS playlists and segments, is checked
    /// when it connects, and loopback, link-local, unspecified and multicast addresses are
    /// refused unless the host is listed in `allowed_hosts`. See docs/hooks-source-discover.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<InputGuard>,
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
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
    /// Alternate URLs with the same content (other CDN edges or hosts). A failing request
    /// moves to the next healthy one; the URLs are scored by their recent results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    /// Adaptive variant choice: when segments download at less than 1.2 times real time for
    /// three segments in a row, play the next lower variant of the master playlist; go back
    /// up after a healthy minute. Off by default (the configured `variant` is kept).
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub abr: bool,
    /// When the playlist is stuck, also add a `_gammity=<n>` query parameter to its URL to get
    /// past a cache. Never done to a URL that has a query (it may be signed). Off by default.
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub cache_buster: bool,
    /// Stable mode for an unstable source: a delay buffer between the input and the stream,
    /// paced by the source's PCR, and optionally redundant sources merged with this one. See
    /// docs/inputs.md, "Stable mode".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable: Option<StableMode>,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Ask a hook for the address (and credentials) of this input every time it connects,
    /// for example a signed CDN URL that expires. The configured address stays the fallback
    /// (`on_error: "configured"`) and what the dashboard shows. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<InputResolve>,
    /// The address guard of an input a `source.discover` hook wrote (set by provisioning): every
    /// address it connects to, including redirects and HLS playlists and segments, is checked
    /// when it connects, and loopback, link-local, unspecified and multicast addresses are
    /// refused unless the host is listed in `allowed_hosts`. See docs/hooks-source-discover.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<InputGuard>,
}

/// Refill level of a stable input after its buffer ran dry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StableRefill {
    /// Half the delay.
    #[default]
    Half,
    /// The whole delay.
    Full,
}

/// Stable mode of a network input (`stable`): the output runs `delay_s` behind the source,
/// paced by the source's own PCR, so stalls, slow segments and short outages are absorbed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StableMode {
    /// How far (seconds) the output runs behind the source: the size of the buffer that
    /// absorbs stalls.
    #[serde(
        default = "d::stable_delay_s::get",
        skip_serializing_if = "d::stable_delay_s::is"
    )]
    #[schemars(transform = d::stable_delay_s::schema)]
    #[schemars(range(min = 10, max = 60))]
    pub delay_s: u32,
    /// When the buffer holds more than this (seconds), after an outage, it skips forward to
    /// `delay_s` at a keyframe. Default: twice `delay_s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 11, max = 300))]
    pub max_delay_s: Option<u32>,
    /// Seconds without output when the buffer runs dry, before the input counts as failed
    /// and the normal failover takes over.
    #[serde(
        default = "d::stable_hold_s::get",
        skip_serializing_if = "d::stable_hold_s::is"
    )]
    #[schemars(transform = d::stable_hold_s::schema)]
    #[schemars(range(min = 1, max = 60))]
    pub hold_s: u32,
    /// Bit-rate cap (Mbit/s) that bounds the memory of the buffer: it never holds more than
    /// `max_delay_s` times this rate; beyond it the oldest data is dropped at a keyframe.
    #[serde(
        default = "d::stable_max_bitrate_mbps::get",
        skip_serializing_if = "d::stable_max_bitrate_mbps::is"
    )]
    #[schemars(transform = d::stable_max_bitrate_mbps::schema)]
    #[schemars(range(min = 1, max = 200))]
    pub max_bitrate_mbps: u32,
    /// How far the buffer refills after it ran dry before the output continues: `half` (half
    /// the delay, a short pause) or `full` (the whole delay, full protection again).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<StableRefill>)]
    pub refill: StableRefill,
    /// Other inputs of this stream (ids) with the same programme, fetched at the same time
    /// and merged with this one per GOP: the first complete, error-free GOP wins, so a loss
    /// on one source does not reach the output. Sources whose timestamps do not line up
    /// (different encoders) are used as a hot standby instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redundant: Vec<String>,
}

impl Default for StableMode {
    fn default() -> Self {
        Self {
            delay_s: d::stable_delay_s::get(),
            max_delay_s: None,
            hold_s: d::stable_hold_s::get(),
            max_bitrate_mbps: d::stable_max_bitrate_mbps::get(),
            refill: StableRefill::default(),
            redundant: Vec::new(),
        }
    }
}

impl StableMode {
    /// The effective `max_delay_s`: the configured value or twice `delay_s`.
    #[must_use]
    pub fn max_delay_s(&self) -> u32 {
        self.max_delay_s.unwrap_or(self.delay_s.saturating_mul(2))
    }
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// `caller` connects to `host`, `listener` waits on `port`.
    pub mode: SrtMode,
    /// Remote host (caller) or local address to bind (listener).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener). Not set for a bonded input (`paths`).
    #[serde(default, skip_serializing_if = "d::is_zero_u16")]
    pub port: u16,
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
    /// Stable mode for an unstable source: a delay buffer between the input and the stream,
    /// paced by the source's PCR, and optionally redundant sources merged with this one. See
    /// docs/inputs.md, "Stable mode".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable: Option<StableMode>,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Take the inner transport stream out of a T2-MI feed on this input. Untested on real
    /// feeds; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
    /// `caller` mode only: ask a hook for the address (host, port) and the stream id and
    /// passphrase of this input every time it connects. The configured address stays the
    /// fallback (`on_error: "configured"`) and what the dashboard shows. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<InputResolve>,
    /// The address guard of an input a `source.discover` hook wrote (set by provisioning): every
    /// address it connects to, including redirects and HLS playlists and segments, is checked
    /// when it connects, and loopback, link-local, unspecified and multicast addresses are
    /// refused unless the host is listed in `allowed_hosts`. See docs/hooks-source-discover.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<InputGuard>,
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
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
    /// `caller` mode only: ask a hook for the address and the stream name and key of this
    /// input every time it connects. The configured address stays the fallback
    /// (`on_error: "configured"`) and what the dashboard shows. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<InputResolve>,
    /// The address guard of an input a `source.discover` hook wrote (set by provisioning): every
    /// address it connects to, including redirects and HLS playlists and segments, is checked
    /// when it connects, and loopback, link-local, unspecified and multicast addresses are
    /// refused unless the host is listed in `allowed_hosts`. See docs/hooks-source-discover.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<InputGuard>,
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the input counts as failed, and the RTSP response
    /// timeout. Default: 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 10))]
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
    /// Ask a hook for the address (and credentials) of this input every time it connects,
    /// for example a signed CDN URL that expires. The configured address stays the fallback
    /// (`on_error: "configured"`) and what the dashboard shows. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<InputResolve>,
    /// The address guard of an input a `source.discover` hook wrote (set by provisioning): every
    /// address it connects to, including redirects and HLS playlists and segments, is checked
    /// when it connects, and loopback, link-local, unspecified and multicast addresses are
    /// refused unless the host is listed in `allowed_hosts`. See docs/hooks-source-discover.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<InputGuard>,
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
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

/// A capture file replayed as an input: the TS of one UDP or RTP flow in a pcap or pcapng file,
/// paced on the capture timestamps. See docs/pcap.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PcapInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// Path of the capture file (pcap or pcapng).
    pub path: String,
    /// The flow to replay, as the destination `address:port` of its datagrams (for example
    /// `239.1.1.1:5000` or `[ff02::1]:5000`). Empty: the first flow in the file that carries
    /// transport stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    /// Start over at the end of the file.
    #[serde(
        rename = "loop",
        default = "d::yes::get",
        skip_serializing_if = "d::yes::is"
    )]
    #[schemars(transform = d::yes::schema)]
    pub looped: bool,
}

impl PcapInput {
    /// The configured flow as a socket address; `Ok(None)` when none is set.
    pub fn flow_addr(&self) -> Result<Option<std::net::SocketAddr>, String> {
        let Some(flow) = self
            .flow
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        else {
            return Ok(None);
        };
        flow.parse().map(Some).map_err(|_| {
            format!(
                "`{flow}` is not an address:port (for example 239.1.1.1:5000 or [ff02::1]:5000)"
            )
        })
    }
}

/// A DVB adapter input: a program of the transponder an adapter is tuned to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvbInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// The DVB adapter (tuner) this input receives from. Without a program number the whole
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
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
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

/// The output of another stream of this server as input: what its outputs get, after its
/// processing, read in process (no network). An on-demand stream is started by the first
/// reader. The input counts as failed by the normal `fail_on` rules while the other stream
/// delivers nothing; a restart of the other stream is survived like a reconnect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// Id of the stream to take as input (another stream of this server).
    pub stream: String,
    /// Descramble this input. Descrambling is only lawful for content you hold the rights to
    /// or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
}

/// One rendition of a transcoder as an input. The rendition becomes an ordinary stream:
/// analyzer, failover, outputs and access work as for any other input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TranscodeInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// Id of the transcoder (`transcoders[]`).
    pub transcoder: String,
    /// Id of the rendition of that transcoder.
    pub rendition: String,
}

/// The fallback of one rendition of a stream transcoded inline (internal: made by the
/// lowering only). The transcoder's manager renders `source` once in the rendition's codec,
/// size, GOP, PIDs and bitrate, without the live worker, and the input plays that loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FallbackInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    pub enabled: bool,
    /// Failover priority (after the transcoder's rendition).
    pub priority: Option<u32>,
    /// The transcoder of the stream.
    pub transcoder: String,
    /// The rendition this input stands in for.
    pub rendition: String,
    /// What is rendered: the stream's fallback input.
    pub source: FallbackSource,
}

/// The input a fallback is rendered from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FallbackSource {
    /// A still picture (an `image` input).
    Image(ImageInput),
    /// A clip (a looping `file` input).
    File(FileInput),
}

/// Format requested from a capture device (`format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormat {
    /// Let the driver pick (ffmpeg's default for the device).
    #[default]
    Auto,
    /// Raw packed YUV 4:2:2 (`yuyv422`). Cheap for the CPU but heavy on USB bandwidth, so
    /// usually limited to low frame rates at high resolutions.
    Yuyv,
    /// Motion-JPEG: what most USB webcams and capture sticks send at 720p and up.
    Mjpeg,
    /// Raw semi-planar YUV 4:2:0 (`nv12`).
    Nv12,
    /// H.264 produced by the device itself (UVC cameras with an encoder). Passed through
    /// without re-encoding unless an encode is configured.
    H264,
}

impl CaptureFormat {
    /// The `snake_case` name used in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Yuyv => "yuyv",
            Self::Mjpeg => "mjpeg",
            Self::Nv12 => "nv12",
            Self::H264 => "h264",
        }
    }
}

/// A local capture device: a V4L2 video device (USB webcam, HDMI-to-USB capture
/// stick, PCIe capture card) with an optional ALSA audio device. The picture and sound are
/// encoded (or passed through for an H.264 device) by a supervised ffmpeg worker that only
/// runs while the stream has demand; its output is the input of the stream.
///
/// One device feeds one capture input only. Linux only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaptureInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// How long the input may deliver no data before it counts as failed. Default: 5 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    #[schemars(extend("default" = 5))]
    pub timeout_s: Option<u32>,
    /// The V4L2 video device: `/dev/videoN`, or a stable `/dev/v4l/by-id/...` or
    /// `/dev/v4l/by-path/...` path (preferred: the `videoN` numbers change with the plug
    /// order).
    pub video_device: String,
    /// The ALSA capture device that carries the sound, for example `hw:1,0`, `plughw:1,0` or
    /// `hw:CARD=Device,DEV=0` (see `GET /api/v1/capture/devices`). Without it the stream has
    /// no audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<String>,
    /// Format requested from the device. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CaptureFormat>)]
    pub format: CaptureFormat,
    /// Capture width in pixels; set together with `height`. Default: the device's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 8192))]
    pub width: Option<u32>,
    /// Capture height in pixels; set together with `width`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 16, max = 8192))]
    pub height: Option<u32>,
    /// Capture frame rate. Default: the device's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 120))]
    pub fps: Option<u32>,
    /// Id of a `transcode_profiles[]` entry that supplies every encode setting this input
    /// does not set itself. A profile with renditions lends the video of its first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Hardware pipeline for the encode. Default: `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub hw: Option<super::HwKind>,
    /// GPU: `auto`, an index (`0`) or a render node (`/dev/dri/renderD128`). Default: `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub device: Option<String>,
    /// The video of the output: `"copy"` or an encoder setup, as for a transcoder rendition.
    /// Default: H.264 (`"copy"` for `format: "h264"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<super::Video>,
    /// Audio encoding. Default: AAC 128 kbit/s at 48 kHz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<super::AudioProfile>,
    /// Keyframe interval in seconds. Default: 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.1, max = 20.0))]
    #[schemars(extend("default" = 2))]
    pub gop_s: Option<f64>,
}

/// Video bitrate of a capture input that sets no `video` (kbit/s).
pub const DEFAULT_CAPTURE_BITRATE_KBPS: u32 = 4000;

/// Id of the single rendition of the transcoder behind a capture input.
pub const CAPTURE_RENDITION: &str = "main";

impl CaptureInput {
    /// The id the transcoder manager runs this input under: `capture:<stream>:<input>`.
    #[must_use]
    pub fn transcoder_id(stream: &str, input: &str) -> String {
        format!("capture:{stream}:{input}")
    }

    /// The transcoder this input stands for: one rendition (`main`) with the video and audio
    /// of the input, its profile and its hardware settings. `source` is the owning stream (it
    /// only names the stream in events); the capture device is the real source.
    #[must_use]
    pub fn as_transcoder(&self, stream: &str, config: &super::Config) -> super::Transcoder {
        use super::{PassThrough, Rendition, Transcoder, Video, VideoCodec, VideoEncode};
        let profile = self
            .profile
            .as_deref()
            .and_then(|p| config.transcode_profile(p));
        let video = self
            .video
            .clone()
            .or_else(|| {
                profile
                    .and_then(|p| p.renditions.first())
                    .map(|r| r.video.clone())
            })
            .unwrap_or_else(|| {
                if self.format == CaptureFormat::H264 {
                    Video::copy()
                } else {
                    // 4 Mbit/s is a sound H.264 default for 720p to 1080p webcam pictures.
                    let mut encode = VideoEncode::new(VideoCodec::H264);
                    encode.bitrate_kbps = Some(DEFAULT_CAPTURE_BITRATE_KBPS);
                    Video::Encode(Box::new(encode))
                }
            });
        Transcoder {
            id: Self::transcoder_id(stream, &self.id),
            enabled: self.enabled,
            source: stream.to_owned(),
            profile: self.profile.clone(),
            rendition_overrides: Vec::new(),
            placement: None,
            hw: self.hw,
            device: self.device.clone(),
            decode: None,
            deinterlace: None,
            deinterlace_rate: None,
            crop: None,
            gop_s: self.gop_s,
            gop_frames: None,
            open_gop: None,
            fps: None,
            logo: None,
            burn: Vec::new(),
            on_full: None,
            audio: self.audio.clone(),
            audio_tracks: Vec::new(),
            // A capture device has no teletext, subtitle or data tracks.
            subtitles: Some(PassThrough::Drop),
            data: Some(PassThrough::Drop),
            renditions: vec![Rendition {
                id: CAPTURE_RENDITION.to_owned(),
                video,
                audio: None,
            }],
        }
    }
}

/// What happens to the catch-up archive of a stream that arrives over the gammity link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GammityDvrMirror {
    /// Catch-up is relayed from the upstream (this server keeps no archive).
    #[default]
    Proxy,
    /// A byte-identical copy of the upstream's archive is kept (needs the `dvr_mirror` share).
    Mirror,
    /// No catch-up from the upstream.
    Off,
}

/// Which facilities of the upstream's stream this server takes over. An
/// explicit local setting of the stream always wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GammityMirror {
    /// Fill name, description, category, tags, guide id and logo that the stream leaves
    /// unset.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub meta: bool,
    /// Take over the programme guide of the stream.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub epg: bool,
    /// Take over the preview picture.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub preview: bool,
    /// What to do with the catch-up archive. Default: `proxy`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GammityDvrMirror>)]
    pub dvr: GammityDvrMirror,
}

impl Default for GammityMirror {
    fn default() -> Self {
        Self {
            meta: true,
            epg: true,
            preview: true,
            dvr: GammityDvrMirror::Proxy,
        }
    }
}

/// A stream of another gammity, pulled over the signed gammity link. Either names the
/// upstreams in `from` (`link.upstreams[]`, tried in the given order, with failover), or is
/// given the one upstream inline with `url`, `peer` and `key`. The facilities of the stream
/// (guide, preview, catch-up) follow with a later version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GammityInput {
    /// A short name for this input, unique within the stream. Logs, alerts and the failover
    /// history use it.
    pub id: String,
    /// Use this input. Off: the input is kept in the list but never started or switched to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The program (service) to take from a source that carries several. Empty: the source
    /// is taken as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// The failover order: 1 is tried first, higher numbers are backups. Empty: the position
    /// in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub priority: Option<u32>,
    /// Seconds without data before the provider counts as failed and the next one is used.
    /// Default: what the upstream suggests (its `hints`), else 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_s: Option<u32>,
    /// The upstreams (ids of `link.upstreams`) that provide the stream, best first. Exactly
    /// one of `from` and the inline `url` is given.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<String>,
    /// The id of the stream at the upstream. Default: the id of this stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// Inside a cluster, when `from` names nodes or groups: pull only from a node that runs
    /// this stage of the stream (`ingest`, `transcode`, `local` for a stream of the node's own
    /// config), or from any node that has it (`any`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// How the transport stream is pulled: `http` (HTTP-TS), `srt` (the publisher's
    /// `link.srt_port`), or `auto` (the upstream entry's `transport`, which is HTTP-TS unless
    /// it says otherwise). Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<super::link::LinkPull>)]
    pub transport: super::link::LinkPull,
    /// SRT latency in milliseconds (only for the SRT transport); the pull uses the larger
    /// of this and what the upstream offers. Default: what the upstream offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 20, max = 10_000))]
    pub latency_ms: Option<u32>,
    /// Which facilities of the stream to take over.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GammityMirror>)]
    pub mirror: GammityMirror,
    /// Which components of the pulled stream this server accepts, by type; the rest is
    /// removed before the stream's analyzer and processing see it.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// Inline form: base URL of the other server's link listener, instead of `from`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Inline form: the id this server has at the other one (its `link.peers[].id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// Inline form: the key of that peer entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Secret>,
    /// Inline form: the key before a rotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_key: Option<Secret>,
    /// Inline form: the link id of the other server. Default: `inline`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "inline"))]
    #[schemars(extend("x-applies-when" = {"url": ["*"]}))]
    pub publisher: Option<String>,
    /// Inline form: allow an `http://` URL.
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("x-applies-when" = {"url": ["*"]}))]
    pub allow_plaintext: bool,
    /// Inline form: a PEM file with the CA certificates to trust for this upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
}

/// The id of the anonymous upstream of an inline `gammity` input: `@<stream>/<input>`. No
/// configured id can look like this (ids start with a letter or digit).
#[must_use]
pub fn inline_upstream_id(stream: &str, input: &str) -> String {
    format!("@{stream}/{input}")
}

impl GammityInput {
    /// Whether the upstream is given inline (`url`) instead of by `from`.
    #[must_use]
    pub fn is_inline(&self) -> bool {
        self.url.is_some()
    }

    /// The id of the stream at the upstream.
    #[must_use]
    pub fn upstream_stream<'a>(&'a self, own_stream: &'a str) -> &'a str {
        self.stream.as_deref().unwrap_or(own_stream)
    }

    /// The upstream ids this input pulls from, best first: `from`, or the anonymous upstream
    /// of the inline form.
    #[must_use]
    pub fn providers(&self, own_stream: &str) -> Vec<String> {
        if self.is_inline() {
            vec![inline_upstream_id(own_stream, &self.id)]
        } else {
            self.from.clone()
        }
    }

    /// [`GammityInput::providers`] with the cluster groups of `config` replaced by their
    /// member nodes (in the group's order, without this node and without repeats). Outside
    /// a cluster it is `providers`.
    #[must_use]
    pub fn providers_in(&self, own_stream: &str, config: &super::Config) -> Vec<String> {
        let providers = self.providers(own_stream);
        let Some(cluster) = &config.cluster else {
            return providers;
        };
        let mut out: Vec<String> = Vec::with_capacity(providers.len());
        for p in providers {
            match cluster.groups.iter().find(|g| g.id == p) {
                Some(group) => {
                    for node in &group.nodes {
                        if *node != cluster.id && !out.contains(node) {
                            out.push(node.clone());
                        }
                    }
                }
                None => {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    /// Whether `from` names a node or a group of the cluster of `config`.
    #[must_use]
    pub fn names_cluster(&self, config: &super::Config) -> bool {
        config.cluster.as_ref().is_some_and(|c| {
            self.from
                .iter()
                .any(|p| c.node(p).is_some() || c.groups.iter().any(|g| g.id == *p))
        })
    }

    /// The anonymous upstream of the inline form, as an upstream entry.
    #[must_use]
    pub fn inline_upstream(&self, own_stream: &str) -> Option<super::link::LinkUpstream> {
        Some(super::link::LinkUpstream {
            id: inline_upstream_id(own_stream, &self.id),
            url: self.url.clone()?,
            peer: self.peer.clone().unwrap_or_default(),
            key: self.key.clone().unwrap_or_else(|| Secret::new("")),
            previous_key: self.previous_key.clone(),
            publisher: Some(
                self.publisher
                    .clone()
                    .unwrap_or_else(|| "inline".to_owned()),
            ),
            transport: self.transport,
            srt_latency_ms: None,
            srt_port: None,
            srt_passphrase: None,
            allow_plaintext: self.allow_plaintext,
            ca: self.ca.clone(),
            fingerprint: None,
            enabled: true,
            take: None,
            mirror: super::MirrorCeiling::default(),
            manage: None,
            node: super::NodeMark::default(),
        })
    }
}
