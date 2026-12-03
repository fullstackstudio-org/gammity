//! What a link peer reads: the wire types of
//! `GET /link/v1/streams/{id}`, `/catalogue` and `/watch`.
//!
//! They are built field by field from runtime state (see `link::descriptor`), never from a
//! config struct, and none has a field of a secret, input, output or play-policy type. The
//! reading side (the subscriber) ignores unknown fields, so a newer publisher can add some.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

fn is_false(b: &bool) -> bool {
    !*b
}

/// Answer of `GET /link/v1/streams/{id}`: everything a peer may know about one stream, at
/// most 64 KiB. A block is absent when the stream does not have the facility or the peer's
/// share does not cover it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkDescriptor {
    /// Descriptor format version (1).
    pub v: u32,
    /// Moves on every change of anything in the document except `state.bitrate_kbps` and
    /// `state.since`.
    pub generation: u64,
    /// Instance id of the publisher.
    pub instance: String,
    /// Instance ids the stream passed through, the publisher's own last.
    pub via: Vec<String>,
    /// Identity and metadata (without the `meta` share: the id only).
    pub stream: LinkStreamMeta,
    /// What the stream is doing now.
    pub state: LinkStateBlock,
    /// The service in the transport stream (with the `ts` share).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<LinkService>,
    /// Timing facts for a consumer (with the `ts` share).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hints: Option<LinkHints>,
    /// Where the transport stream can be pulled (with the `ts` share).
    pub transports: Vec<LinkTransportOffer>,
    /// The programme guide of the stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epg: Option<LinkEpgBlock>,
    /// The preview picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<LinkPreviewBlock>,
    /// The archive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dvr: Option<LinkDvrBlock>,
    /// The component filter the publisher applies to this peer's transport stream (with the
    /// `ts` share; absent: nothing is removed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<LinkFilterBlock>,
}

/// What the publisher removes from the transport stream it sends this peer: the
/// filter of the stream's `link` output and the peer's own, by type. It applies to the live
/// transport stream (`/ts`) only: the archive (`dvr`, `dvr_mirror`) is served unfiltered.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkFilterBlock {
    /// What the filter applies to: always `ts` (the live transport stream of `/ts`). The
    /// archive and the other facilities are not filtered.
    pub scope: String,
    /// The rules, every one applied (a component arrives only when each lets it through):
    /// `{ "drop": [...] }` or `{ "keep": [...] }` with the component names of the config.
    pub rules: Vec<LinkFilterRule>,
    /// The table kinds that never arrive (`eit_pf`, `eit_schedule`, `sdt`, `nit`, `tdt`,
    /// `tot`, `ca`): a subscriber that needs one (EIT, say) generates it itself.
    pub removed_tables: Vec<String>,
}

/// One rule of a [`LinkFilterBlock`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkFilterRule {
    /// Components that are removed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop: Vec<String>,
    /// The only components that arrive.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keep: Vec<String>,
}

/// Identity and metadata of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkStreamMeta {
    /// Stream id on the publisher.
    pub id: String,
    /// Display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Guide id for playlists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvg_id: Option<String>,
    /// Logo, only as an absolute `http(s)` URL (a file path never travels).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo_url: Option<String>,
}

/// What a stream is doing now.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkStateBlock {
    /// The stream is on air.
    pub on_air: bool,
    /// The stream runs only while someone pulls it.
    pub on_demand: bool,
    /// Unix seconds since when it has been on air without a break (volatile).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// Bitrate of the moment, kbit/s (volatile).
    pub bitrate_kbps: u32,
    /// The processing stage that produces the stream, when the publisher is a cluster stage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

/// The service in the transport stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkService {
    /// Program number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pnr: Option<u16>,
    /// Service name from the SDT.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Service provider from the SDT.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Transport stream id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tsid: Option<u16>,
    /// Original network id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onid: Option<u16>,
    /// The service is scrambled.
    pub scrambled: bool,
    /// Video, audio and subtitle tracks (at most 32).
    pub tracks: Vec<LinkTrack>,
}

/// One track of the service.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkTrack {
    /// `video`, `audio`, `subtitle` or `teletext`.
    pub kind: String,
    /// Codec, lower case (`h264`, `hevc`, `aac`, ...).
    pub codec: String,
    /// Picture width, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Picture height, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Frames per second, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    /// ISO 639 language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Timing facts a consumer needs. Applied by the subscriber only where its own config leaves
/// the value unset.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkHints {
    /// The stream is constant bitrate, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cbr: Option<bool>,
    /// The highest bitrate seen since the stream came on air, rounded up to 250 kbit/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bitrate_kbps: Option<u32>,
    /// The segment target of the stream's first HLS output (its cutter cuts at the first
    /// keyframe after it); absent without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyframe_interval_ms: Option<u32>,
    /// Seconds an on-demand stream may need to come up (0 for a stream that always runs).
    pub start_s: u32,
    /// Suggested seconds without data before a pull is given up.
    pub timeout_s: u32,
    /// SRT latency the publisher offers, in milliseconds.
    pub srt_latency_ms: u32,
    /// The publisher offers SRT through its streams' own SRT outputs (`link.srt: outputs`)
    /// and this stream has none: a subscriber asked to pull over SRT takes HTTP-TS.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub srt_http_fallback: bool,
    /// Segment length of the archive (or of the HLS output), in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_s: Option<u32>,
}

/// One way to pull the transport stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkTransportOffer {
    /// `http_ts`, `srt` (the listener of the link, a caller signs with its link key) or
    /// `srt_output` (the stream's own SRT output in listener mode, an ordinary caller).
    #[serde(rename = "type")]
    pub kind: String,
    /// Path under the link base URL (`http_ts`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// UDP port of the SRT listener (`srt`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// SRT latency in milliseconds (`srt`, `srt_output`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    /// The caller needs the publisher's link SRT passphrase (`srt`, `srt_output`). Only that
    /// it is needed: the passphrase itself never travels over the link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<bool>,
}

/// The programme guide of a stream: the channel id in `epg.xml.gz` is the stream id.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkEpgBlock {
    /// Changes when the programmes of the channel change.
    pub revision: String,
    /// Channel id in the publisher's XMLTV document.
    pub channel: String,
    /// Language of the guide.
    pub language: String,
    /// Character set of the generated EIT.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charset: Option<String>,
    /// Days of schedule the publisher offers.
    pub days: u32,
    /// The pulled transport stream already carries EIT for the service.
    pub eit_in_ts: bool,
    /// The pulled transport stream carries TOT/TDT.
    pub tot_in_ts: bool,
}

/// The preview picture of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkPreviewBlock {
    /// Seconds between pictures.
    pub interval_s: u32,
    /// Picture width in pixels.
    pub width: u32,
    /// Path under the link base URL.
    pub path: String,
}

/// The archive of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkDvrBlock {
    /// `recording`, `paused`, `disk_full`, `error`, `starting` or `disabled`.
    pub state: String,
    /// Moves (at most once per 10 s) when the recorded ranges change.
    pub ranges_generation: u64,
    /// Recorded ranges as `[start, end]` Unix seconds, oldest first, at most 256 (older ones
    /// are merged across small gaps).
    pub ranges: Vec<(u64, u64)>,
    /// Retention in hours, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_h: Option<u32>,
    /// Segment length in seconds.
    pub segment_s: u32,
    /// Thumbnails are recorded.
    pub thumbnails: bool,
    /// The peer may copy the raw archive (`dvr_mirror` share).
    pub mirror: bool,
    /// Path prefix of the catch-up and archive routes.
    pub base: String,
}

/// Answer of `GET /link/v1/catalogue`: one page of the streams a peer may see.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkCataloguePage {
    /// Moves when the peer's catalogue changed in any way.
    pub catalogue_generation: u64,
    /// The cursor to start `GET /link/v1/watch` from (take the one of the first page).
    pub cursor: u64,
    /// Revision of the publisher's guide data.
    pub epg_revision: String,
    /// The entries of this page, ordered by id.
    pub streams: Vec<LinkCatalogueEntry>,
    /// Pass as `cursor` to get the next page; absent on the last one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// One stream of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkCatalogueEntry {
    /// Stream id.
    pub id: String,
    /// Generation of its descriptor.
    pub generation: u64,
    /// On air now.
    pub on_air: bool,
    /// Name (with the `meta` share).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Category (with the `meta` share).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Tags (with the `meta` share).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The peer may read the guide of the stream.
    pub epg: bool,
    /// The peer may read the preview picture.
    pub preview: bool,
    /// The peer may read the archive.
    pub dvr: bool,
    /// Codecs of the video and audio tracks (with the `ts` share; for stream pickers).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub codecs: Vec<String>,
}

/// Answer of `GET /link/v1/watch`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkWatchAnswer {
    /// Resend as `cursor` next time.
    pub cursor: u64,
    /// The cursor is older than the publisher remembers (or from another run): read the
    /// catalogue again.
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
    /// Streams that changed after the cursor (the newest state of each).
    pub streams: Vec<LinkWatchEntry>,
    /// There are more changes: ask again at once with the new cursor.
    #[serde(skip_serializing_if = "is_false")]
    pub more: bool,
    /// Moves when the peer's catalogue changed in any way.
    pub catalogue_generation: u64,
    /// Revision of the publisher's guide data.
    pub epg_revision: String,
}

/// One changed stream of a watch answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LinkWatchEntry {
    /// Stream id.
    pub id: String,
    /// The new generation of its descriptor (absent when `removed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// The stream left the peer's grant or is gone.
    #[serde(skip_serializing_if = "is_false")]
    pub removed: bool,
}
