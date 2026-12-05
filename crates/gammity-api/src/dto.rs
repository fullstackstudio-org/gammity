//! Data types of the API: REST responses and WebSocket messages.
//!
//! Every type derives [`JsonSchema`]; [`api_schema`] bundles them in one schema document from
//! which `scripts/gen-ui-types.sh` generates `ui/src/lib/api-types.ts`. The envelope around
//! REST responses (`{ "ok": true, "data": ..., "revision": ... }`) is built in the router and
//! documented in the plan; it is not modelled here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod access;
mod cas;
mod cluster;
mod drm;
mod dvr;
mod geoip;
mod hooks;
mod link;
mod link_wire;
mod media;
mod media_library;
mod monitoring;
mod mux;
mod nodes;
mod packet_capture;
mod provisioning;
mod rtmp;
mod scte35;
mod srt;
mod stats;
mod testing;
mod tr101290;
mod transcode;
pub use access::*;
pub use cas::*;
pub use cluster::*;
pub use drm::*;
pub use dvr::*;
pub use geoip::*;
pub use hooks::*;
pub use link::*;
pub use link_wire::*;
pub use media::*;
pub use media_library::*;
pub use monitoring::*;
pub use mux::*;
pub use nodes::*;
pub use packet_capture::*;
pub use provisioning::*;
pub use rtmp::*;
pub use scte35::*;
pub use srt::*;
pub use stats::*;
pub use testing::*;
pub use tr101290::*;
pub use transcode::*;

pub use crate::audit::record::{AuditActor, AuditChange, AuditRecord, AuditRecords, AuditStatus};

/// Overall state of a stream, as shown in the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    /// Delivering a valid transport stream.
    Onair,
    /// Enabled but not delivering (no signal, failed input or output problem).
    Error,
    /// Disabled in the config.
    Off,
    /// Just started or applied; no data yet.
    Starting,
    /// An on-demand stream that is stopped because nobody is watching; it starts with the
    /// next viewer.
    Idle,
    /// Enabled but without any input and without a fallback: off air until an input is
    /// added. Not an error.
    NoInput,
}

/// A reference to one input of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputRef {
    /// Input id.
    pub id: String,
    /// Input type (`udp`, `http`, `file`, ...).
    pub kind: String,
}

/// When the preview pictures of a stream are made (`mode` of the preview output).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    /// No pictures.
    Disabled,
    /// A picture is made when someone asks for it.
    OnDemand,
    /// A picture is made every few seconds in the background.
    Enabled,
}

/// How the preview of a stream is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewState {
    /// Mode `disabled`: there is no preview.
    Disabled,
    /// `ffmpeg` is not installed (or not found): previews are not supported here.
    Unavailable,
    /// No picture yet.
    Waiting,
    /// A picture can be fetched.
    Ready,
    /// The last attempt failed and there is no picture.
    Error,
}

/// The preview of a stream; only present when the stream has an enabled preview output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewInfo {
    /// Id of the preview output.
    pub output: String,
    /// When pictures are made.
    pub mode: PreviewMode,
    /// How it is doing.
    pub state: PreviewState,
    /// Why it is in the `error` state.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    /// Entity tag of the latest picture, when there is one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub etag: Option<String>,
    /// When the latest picture was made, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub time_ms: Option<u64>,
}

/// A new preview picture exists (`stream.preview`, topic `streams`). Fetch it from
/// `/api/v1/streams/{stream}/preview.jpg`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamPreview {
    /// Stream id.
    pub stream: String,
    /// Entity tag of the picture.
    pub etag: String,
    /// When the picture was made, Unix milliseconds.
    pub time_ms: u64,
}

/// One row of the stream table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamRow {
    /// Stream id.
    pub id: String,
    /// Display name (the id when the config has no name).
    pub name: String,
    /// Free-form description from the config.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    /// Tags from the config.
    pub tags: Vec<String>,
    /// Category from the config (`category`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub category: Option<String>,
    /// Where the dashboard loads the picture of the stream (`image` in the config) from: the
    /// configured `http(s)://` URL, or `/api/v1/streams/{id}/image` for a local file.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub image: Option<String>,
    /// Whether the stream is enabled in the config.
    pub enabled: bool,
    /// Overall state.
    pub status: StreamState,
    /// Short reason when the state is `error` or `no_input`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub issue: Option<String>,
    /// The input the stream currently uses.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub active_input: Option<InputRef>,
    /// Number of configured inputs.
    pub inputs_total: u32,
    /// Number of inputs that deliver a signal.
    pub inputs_up: u32,
    /// Number of configured outputs.
    pub outputs_total: u32,
    /// Number of outputs that run.
    pub outputs_running: u32,
    /// Bitrate of the outgoing transport stream, bits per second.
    pub bitrate_bps: u64,
    /// Bitrate of the active input, bits per second.
    pub input_bitrate_bps: u64,
    /// Continuity errors since the stream was applied (active input).
    pub cc_errors: u64,
    /// Continuity errors in the last 60 seconds.
    pub cc_errors_1m: u64,
    /// A scrambled packet was seen in the last second.
    pub scrambled: bool,
    /// The outgoing stream carries subtitles (teletext subtitle pages, DVB subtitles or
    /// closed captions).
    #[serde(default)]
    pub subtitles: bool,
    /// Conditional access at a glance, while the stream has an input on air.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ca: Option<CaBadge>,
    /// Number of client sessions.
    pub sessions: u32,
    /// Times the stream task restarted after a failure.
    pub restarts: u64,
    /// Codec of the first video stream in the outgoing PMT (`H.264`, ...), when known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub video_codec: Option<String>,
    /// Unix milliseconds since when the stream has been on air without a break, only while it
    /// is on air. It stays constant while on air, so it does not make rows change every tick.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub online_since_ms: Option<u64>,
    /// Bitrate history in kbit/s, one sample per second (oldest first). Only in snapshots.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub spark: Option<Vec<u32>>,
    /// The preview picture of the stream, when it has a preview output.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub preview: Option<PreviewInfo>,
    /// Picture and audio quality at a glance, when the stream is monitored.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub quality: Option<QualityBadge>,
    /// The DVR archive of the stream, when it records or has recorded.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub dvr: Option<DvrBadge>,
    /// Set when the whole stream is derived (a mirror rule of the gammity link): it is not in
    /// the config file and cannot be edited or deleted.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub origin: Option<DerivedOrigin>,
    /// Parts of the stream that are derived (outputs, sections, metadata taken over from an
    /// upstream): read-only, never in the config file.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub derived: Vec<DerivedPartInfo>,
    /// The transcoding of a stream that is transcoded inline (`streams[].transcode`): its
    /// input fields come from the part before the transcoder, its output fields from the
    /// primary rendition.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub transcode: Option<StreamTranscodeBadge>,
    /// Only in `GET /streams?parts=true`: the stream a part of a stream that is transcoded
    /// inline belongs to.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub part_of: Option<String>,
    /// Only with `part_of`: `source` or `rendition`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub role: Option<String>,
}

/// Where a derived stream or part comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DerivedOrigin {
    /// What derived it: `link` (the gammity link).
    pub origin: String,
    /// Why, in operator words (for example `mirror rule "all"`).
    pub reason: String,
    /// The upstreams that provide it, best first.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub providers: Vec<String>,
    /// The mirror rule that derived it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rule: Option<String>,
}

impl From<&gammity_config::Origin> for DerivedOrigin {
    fn from(o: &gammity_config::Origin) -> Self {
        Self {
            origin: o.origin.clone(),
            reason: o.reason.clone(),
            providers: o.providers.clone(),
            rule: o.rule.clone(),
        }
    }
}

/// One derived part of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DerivedPartInfo {
    /// `output`, `epg`, `dvr` or `meta`.
    pub kind: String,
    /// The output id; for `meta` the filled fields, comma-separated; else the section.
    pub id: String,
    /// Where it comes from.
    pub origin: DerivedOrigin,
}

impl From<&gammity_config::PartMarker> for DerivedPartInfo {
    fn from(p: &gammity_config::PartMarker) -> Self {
        Self {
            kind: p.kind.to_owned(),
            id: p.id.clone(),
            origin: (&p.origin).into(),
        }
    }
}

/// Broad role of a PID, for the PID table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PidKind {
    /// Video elementary stream.
    Video,
    /// Audio elementary stream.
    Audio,
    /// DVB subtitles.
    Subtitle,
    /// Teletext.
    Teletext,
    /// Other data.
    Data,
    /// PSI/SI tables (PAT, PMT, SDT, ...).
    Psi,
    /// Null packets.
    Null,
    /// Not described by the PSI seen so far.
    Unknown,
}

/// One row of the per-PID table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PidRow {
    /// The PID.
    pub pid: u16,
    /// What it carries, for example `H.264 video`, `PMT (program 1)`, `PAT`.
    pub label: String,
    /// Broad role.
    pub kind: PidKind,
    /// Bitrate over the last second, bits per second.
    pub bitrate_bps: u64,
    /// Packets since the analyzer started.
    pub packets: u64,
    /// Continuity errors since the analyzer started.
    pub cc_errors: u64,
    /// A scrambled packet was seen in the last second.
    pub scrambled: bool,
    /// Program (service id) whose PMT lists this PID.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub program: Option<u16>,
    /// The PMT `stream_type` of this PID.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stream_type: Option<u8>,
    /// Codec name from the PMT (`H.264`, `AAC`, ...).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub codec: Option<String>,
    /// ISO 639 language from the PMT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// PES unit starts without a valid PES header, since the analyzer started.
    pub pes_start_errors: u64,
    /// PES packets whose payload did not match `PES_packet_length`, since the start.
    pub pes_length_errors: u64,
    /// PCR numbers, when this PID carries PCRs.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pcr: Option<PcrInfo>,
}

/// PCR numbers of one PID. Interval and jitter cover the last second.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PcrInfo {
    /// PCRs in the last second.
    pub window_pcrs: u32,
    /// Largest PCR interval in the last second, microseconds.
    pub interval_max_us: u64,
    /// Average PCR interval in the last second, microseconds.
    pub interval_avg_us: u64,
    /// Peak-to-peak spread of arrival time against PCR time in the last second,
    /// microseconds. An estimate: it includes network jitter and the granularity of the
    /// arrival timestamps.
    pub jitter_us: u64,
    /// PCRs since the analyzer started.
    pub pcrs: u64,
    /// PCR jumps without `discontinuity_indicator` (more than 100 ms forward, or backward).
    pub discontinuities: u64,
    /// PCR intervals above 40 ms.
    pub repetition_errors: u64,
}

/// What a detected subtitle track is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleKind {
    /// A teletext subtitle page.
    Teletext,
    /// A CEA-608 caption channel in the video.
    Cea608,
    /// CEA-708 caption data in the video (detected, not converted).
    Cea708,
    /// DVB bitmap subtitles (passed through; text by OCR when the models are installed).
    DvbSubtitle,
}

/// OCR of a DVB subtitle track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OcrInfo {
    /// `active` (an output reads it), `off` (no output asks for it), or
    /// `unavailable: ...` with the reason (`run gammity models fetch`).
    pub status: String,
    /// The last line(s) recognised.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_text: Option<String>,
    /// Time the last recognition took, microseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_us: Option<u64>,
    /// Average recognition time, microseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub average_us: Option<u64>,
    /// Subtitles recognised.
    pub events: u64,
    /// Subtitles answered from the cache or repeated.
    pub reused: u64,
    /// Subtitles skipped because every OCR worker was busy.
    pub skipped: u64,
}

/// A subtitle track found in a stream: teletext subtitle pages and DVB subtitles from the
/// PMT, closed captions from the video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubtitleTrackRow {
    /// What it is.
    pub kind: SubtitleKind,
    /// Program (service id) it belongs to.
    pub program: u16,
    /// The PID that carries it (the video PID for captions).
    pub pid: u16,
    /// Teletext page (`888`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub page: Option<u16>,
    /// Caption channel 1..=4 (CC1..CC4).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub channel: Option<u8>,
    /// ISO 639 language from the PMT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// Subtitles for the hard of hearing.
    pub hearing_impaired: bool,
    /// HLS and DASH outputs can offer it as text (teletext and CEA-608; DVB subtitles when
    /// the OCR models are installed).
    pub convertible: bool,
    /// DVB subtitles: the composition page.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub composition_page: Option<u16>,
    /// DVB subtitles: OCR status, last recognised text and timing.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ocr: Option<OcrInfo>,
}

/// One elementary stream in a PMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EsRow {
    /// Elementary PID.
    pub pid: u16,
    /// The `stream_type` byte.
    pub stream_type: u8,
    /// Codec name (`H.264`, `AAC`, ...).
    pub codec: String,
    /// Broad role.
    pub kind: PidKind,
    /// ISO 639 language, when the PMT has one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
}

/// One program of the PAT with its PMT (when received).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramRow {
    /// `program_number` (service id).
    pub program_number: u16,
    /// PID of the PMT.
    pub pmt_pid: u16,
    /// Whether the PMT was received.
    pub pmt_seen: bool,
    /// PMT version.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub version: Option<u8>,
    /// PCR PID.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pcr_pid: Option<u16>,
    /// Elementary streams.
    pub streams: Vec<EsRow>,
}

/// The PAT/PMT model of one analyzer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PsiTree {
    /// `transport_stream_id` of the PAT.
    pub transport_stream_id: u16,
    /// PAT version.
    pub version: u8,
    /// Network PID from the PAT, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub network_pid: Option<u16>,
    /// Programs in PAT order.
    pub programs: Vec<ProgramRow>,
}

/// Numbers of one analyzer (an input or the outgoing stream).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnalyzerInfo {
    /// Packets analyzed.
    pub packets: u64,
    /// Total bitrate over the last second, bits per second.
    pub bitrate_bps: u64,
    /// Continuity errors over all PIDs.
    pub cc_errors: u64,
    /// Packets without the sync byte.
    pub sync_errors: u64,
    /// Packets with the transport error indicator.
    pub tei_errors: u64,
    /// PES unit starts without a valid PES header.
    pub pes_start_errors: u64,
    /// PES packets whose payload did not match their declared length.
    pub pes_length_errors: u64,
    /// PCR jumps without `discontinuity_indicator`, over all PIDs.
    pub pcr_discontinuities: u64,
    /// PCR intervals above 40 ms, over all PIDs.
    pub pcr_repetition_errors: u64,
    /// Largest PCR jitter of any PID in the last second, microseconds.
    pub pcr_jitter_us: u64,
    /// Time from the TDT/TOT of this stream, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stream_time_ms: Option<i64>,
    /// Data arrives and PAT plus PMT are known.
    pub onair: bool,
    /// A scrambled packet was seen in the last second.
    pub scrambled: bool,
    /// Per-PID table, sorted by PID.
    pub pids: Vec<PidRow>,
    /// Subtitle tracks found: teletext pages, DVB subtitles, closed captions.
    #[serde(default)]
    pub subtitles: Vec<SubtitleTrackRow>,
    /// PAT/PMT model, if received.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub psi: Option<PsiTree>,
}

/// One decoded field of a descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescriptorField {
    /// Field name (`language`, `service_name`, ...).
    pub name: String,
    /// Value as text (texts from the stream are plain text).
    pub value: String,
}

/// One descriptor of a PSI/SI table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescriptorInfo {
    /// Descriptor tag.
    pub tag: u8,
    /// Descriptor name (`ISO 639 language`, `service`, ...), or `tag 0xNN`.
    pub name: String,
    /// Payload length in bytes.
    pub length: u16,
    /// Decoded fields, for the descriptors gammity understands.
    pub fields: Vec<DescriptorField>,
    /// The payload as hex (at most 64 bytes), for descriptors without decoded fields.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hex: Option<String>,
}

/// One program of the PAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatProgram {
    /// `program_number`.
    pub program_number: u16,
    /// PMT PID.
    pub pmt_pid: u16,
}

/// The PAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatInfo {
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// Version.
    pub version: u8,
    /// Network PID (program 0), if listed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub network_pid: Option<u16>,
    /// Programs in PAT order.
    pub programs: Vec<PatProgram>,
}

/// One elementary stream of a PMT, with its descriptors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PmtStreamInfo {
    /// Elementary PID.
    pub pid: u16,
    /// `stream_type`.
    pub stream_type: u8,
    /// Codec name.
    pub codec: String,
    /// Broad role.
    pub kind: PidKind,
    /// ISO 639 language, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// ES descriptors.
    pub descriptors: Vec<DescriptorInfo>,
}

/// A PMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PmtInfo {
    /// `program_number`.
    pub program_number: u16,
    /// PID the PMT was received on.
    pub pmt_pid: u16,
    /// Version.
    pub version: u8,
    /// PCR PID.
    pub pcr_pid: u16,
    /// Program descriptors.
    pub descriptors: Vec<DescriptorInfo>,
    /// Elementary streams.
    pub streams: Vec<PmtStreamInfo>,
}

/// The CAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CatInfo {
    /// Version.
    pub version: u8,
    /// Descriptors (CA descriptors name the EMM PIDs).
    pub descriptors: Vec<DescriptorInfo>,
}

/// One transport stream in a NIT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NitTransportInfo {
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// Descriptors (service list, logical channels, delivery system).
    pub descriptors: Vec<DescriptorInfo>,
}

/// A NIT (actual or other).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NitInfo {
    /// NIT actual (`0x40`) or other (`0x41`).
    pub actual: bool,
    /// `network_id`.
    pub network_id: u16,
    /// Version.
    pub version: u8,
    /// Network name, from the network name descriptor.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    /// Network descriptors.
    pub descriptors: Vec<DescriptorInfo>,
    /// Transport streams.
    pub transport_streams: Vec<NitTransportInfo>,
}

/// One service in an SDT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SdtServiceInfo {
    /// `service_id` (the program number).
    pub service_id: u16,
    /// Service name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    /// Provider name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provider: Option<String>,
    /// `service_type` from the service descriptor.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub service_type: Option<u8>,
    /// `running_status` as a word (`running`, `not running`, ...).
    pub running_status: String,
    /// `free_CA_mode`: the service is scrambled.
    pub free_ca_mode: bool,
    /// EIT schedule announced.
    pub eit_schedule: bool,
    /// EIT present/following announced.
    pub eit_present_following: bool,
    /// Service descriptors.
    pub descriptors: Vec<DescriptorInfo>,
}

/// An SDT (actual or other).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SdtInfo {
    /// SDT actual (`0x42`) or other (`0x46`).
    pub actual: bool,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// Version.
    pub version: u8,
    /// Services.
    pub services: Vec<SdtServiceInfo>,
}

/// One EIT event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EitEventInfo {
    /// `event_id`.
    pub event_id: u16,
    /// Start, Unix milliseconds (absent when undefined).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub start_ms: Option<i64>,
    /// Duration in seconds (absent when undefined).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub duration_s: Option<u32>,
    /// `running_status` as a word.
    pub running_status: String,
    /// Title from the short event descriptor.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub title: Option<String>,
    /// Short description from the short event descriptor.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub text: Option<String>,
    /// Language of the short event descriptor.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// Event descriptors.
    pub descriptors: Vec<DescriptorInfo>,
}

/// Present and following event of one service (EIT p/f).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EitPfInfo {
    /// EIT actual (`0x4E`) or other (`0x4F`).
    pub actual: bool,
    /// `service_id`.
    pub service_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// Version.
    pub version: u8,
    /// The event running now.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub present: Option<EitEventInfo>,
    /// The next event.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub following: Option<EitEventInfo>,
}

/// The TOT (its descriptors; the time itself is in `PsiDetail::time_ms`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TotInfo {
    /// Descriptors (local time offsets).
    pub descriptors: Vec<DescriptorInfo>,
}

/// The full PSI/SI tree of one analyzer (`GET /streams/{id}/psi`, `stream.psi`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PsiDetail {
    /// Changes whenever a section of the tree changes.
    pub revision: u64,
    /// The PAT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pat: Option<PatInfo>,
    /// PMTs received, in PAT order.
    pub pmts: Vec<PmtInfo>,
    /// The CAT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cat: Option<CatInfo>,
    /// NIT actual.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub nit_actual: Option<NitInfo>,
    /// NIT other.
    pub nit_other: Vec<NitInfo>,
    /// SDT actual.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sdt_actual: Option<SdtInfo>,
    /// SDT other.
    pub sdt_other: Vec<SdtInfo>,
    /// EIT present/following, actual first.
    pub eit_pf: Vec<EitPfInfo>,
    /// The TOT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tot: Option<TotInfo>,
    /// TDT/TOT time when the tree was built, Unix milliseconds. Live updates of the time
    /// come with `stream.detail` (`stream_time_ms` of the analyzer).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub time_ms: Option<i64>,
}

/// `GET /streams/{id}/psi[?input=<id>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PsiResponse {
    /// Stream id.
    pub stream: String,
    /// The input analyzed; absent for the outgoing stream.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The tree; absent until a table was received (or while the input does not run).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tree: Option<PsiDetail>,
}

/// `GET /streams/{id}/pids[?input=<id>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PidsResponse {
    /// Stream id.
    pub stream: String,
    /// The input analyzed; absent for the outgoing stream.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// Numbers and per-PID table (without the PAT/PMT model).
    pub analyzer: AnalyzerInfo,
}

/// `GET /streams/{id}/pids/select`: the elementary streams of the program an input delivers,
/// in the vocabulary of PID selectors, and which of them a selector picks. Selectors in
/// `processing.drop_pids`, `keep_pids` and `pid_map[].from` resolve against exactly this
/// program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PidSelectResponse {
    /// Stream id.
    pub stream: String,
    /// The input whose program is shown (the one on air unless `?input=` names one); absent
    /// while no input runs.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// Program number; absent until a PMT was received.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub program: Option<u16>,
    /// PMT PID of the program (what `pmt` selects).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pmt_pid: Option<u16>,
    /// PCR PID of the program (what `pcr` selects).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pcr_pid: Option<u16>,
    /// The elementary streams in PMT order.
    pub streams: Vec<SelectablePid>,
    /// `?select=` in its canonical spelling (`audio:aac:nl` becomes `audio:aac:nld`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub select: Option<String>,
    /// The PIDs the selector matches, in PMT order: what `drop_pids` drops and `keep_pids`
    /// keeps. Empty without `?select=`.
    pub matched: Vec<u16>,
    /// The PID a `pid_map` entry with this selector as `from` maps: the first match. Absent
    /// when nothing matches (the entry is then inactive).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resolved: Option<u16>,
    /// The alternatives of the selector in order of preference (`audio:aac:nld | audio#0` has
    /// two; a selector without `|` one). Empty without `?select=`.
    #[serde(default)]
    pub alternatives: Vec<SelectAlternative>,
    /// Index into `alternatives` of the one in use: the first that matches a PID of the
    /// program now (the last when none does but it names a PID number). Absent without
    /// `?select=` or when nothing matches.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub alternative: Option<u32>,
    /// The text of the alternative in use (canonical spelling).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub alternative_select: Option<String>,
}

/// One alternative of the selector of [`PidSelectResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectAlternative {
    /// The alternative in its canonical spelling (`audio:nld`).
    pub select: String,
    /// Whether it matches at least one PID of the program now.
    pub matches: bool,
    /// The PIDs of the program it matches on its own, in PMT order.
    pub pids: Vec<u16>,
}

/// One elementary stream of [`PidSelectResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectablePid {
    /// The input PID.
    pub pid: u16,
    /// Selector kind: `video`, `audio`, `subtitle`, `teletext`, `data` or `scte35`.
    pub kind: String,
    /// Selector codec name (`h264`, `aac`, `mp2`, ...); absent for a codec selectors cannot
    /// name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub codec: Option<String>,
    /// The PMT `stream_type`.
    pub stream_type: u8,
    /// ISO 639 language from the PMT, as the PMT carries it (lowercase).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// Position among the streams of the same kind, counted from 0 (`audio#1` is the second
    /// audio stream).
    pub position: u32,
    /// Bitrate over the last second, bits per second.
    pub bitrate_bps: u64,
    /// The shortest compound selector that picks exactly this stream (kind, then codec, then
    /// language, then position as needed), for example `audio:eac3` or `audio:mp2:nld#1`.
    pub selector: String,
    /// Whether `?select=` matches this stream.
    pub matched: bool,
}

/// `stream.detail`: the numbers of one stream, once per second to clients subscribed to
/// `stream:<id>`. The analyzers carry no PSI model here; that comes with `stream.psi`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamDetail {
    /// Stream id.
    pub stream: String,
    /// Server time, Unix milliseconds.
    pub time_ms: u64,
    /// Everything about the stream, as `GET /streams/{id}/status` returns it.
    pub status: StreamStatus,
}

/// `stream.psi`: the PSI/SI tree of one side of a stream changed (or was first sent after
/// subscribing to `stream:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamPsi {
    /// Stream id.
    pub stream: String,
    /// The input; absent for the outgoing stream.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The tree; absent when it was cleared (input stopped, stream gone).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tree: Option<PsiDetail>,
}

/// One input of a stream, in the stream detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputInfo {
    /// Input id.
    pub id: String,
    /// Input type.
    pub kind: String,
    /// Address, URL (without credentials) or path.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target: Option<String>,
    /// The adapter a `dvb` input reads from.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub adapter: Option<String>,
    /// Enabled in the config.
    pub enabled: bool,
    /// Failover priority, 1 = highest (configured, or the position in the list).
    pub priority: u32,
    /// The input is on air (the stream task is fed from it).
    pub active: bool,
    /// The input runs: it is subscribed and analyzed (active, standby or higher priority kept
    /// for the return).
    pub running: bool,
    /// Health as the failover controller sees it.
    pub health: InputHealth,
    /// Why the input is unhealthy (`no_data`, `no_psi`, `scrambled`, `cc_errors`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub health_reason: Option<String>,
    /// Seconds in the current health (healthy or unhealthy), when known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub health_since_s: Option<u64>,
    /// Data arrives on this input.
    pub signal: bool,
    /// Why the input cannot be used.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// Numbers of the raw TS of this input.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub analyzer: Option<AnalyzerInfo>,
    /// Descrambling of this input, when it has `descramble`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub descramble: Option<DescrambleInfo>,
    /// T2-MI decapsulation of this input, when it has `t2mi`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub t2mi: Option<T2miInfo>,
    /// Stable mode of this input (delay buffer, redundant sources), when it has `stable`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stable: Option<StableInfo>,
    /// Fetch figures of an HLS or HTTP input (segments, retries, mirrors).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fetch: Option<FetchInfo>,
    /// What the hook of `resolve` made of the address of this input (`input.resolve`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resolve: Option<ResolveInfo>,
    /// The device state of a `capture` input.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub capture: Option<CaptureInfo>,
    /// The local addresses an SRT listener input is bound to right now (`ip:port`; every
    /// address of the interface with `interface`); absent when it does not listen.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub listening: Vec<String>,
    /// Link figures of a transport with retransmission (a `rist` input); absent for others.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub transport: Option<TransportInfo>,
    /// The paths of a bonded SRT input (`bonding`); absent for every other input.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bonding: Option<BondingInfo>,
}

/// Link figures of a transport with retransmission (RIST): how the link below the transport
/// stream is doing. Counters run since the input or output was created; the others describe
/// the link right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TransportInfo {
    /// The protocol: `rist`.
    pub protocol: String,
    /// Peers connected right now.
    pub peers: u64,
    /// Round-trip time in microseconds (0 = unknown or no peer).
    pub rtt_us: u64,
    /// Bitrate on the wire in bit/s, retransmissions included.
    pub bitrate_bps: u64,
    /// Data packets received (input) or sent (output).
    pub packets: u64,
    /// Input: packets detected missing (each later recovered or lost).
    pub missing: u64,
    /// Input: missing packets recovered by a retransmission.
    pub recovered: u64,
    /// Input: packets lost for good (not recovered within the buffer).
    pub lost: u64,
    /// Output: packets retransmitted. Input: retransmissions requested.
    pub retransmitted: u64,
    /// Input: average time packets spent in the recovery buffer, milliseconds.
    pub buffer_ms: u64,
    /// Link quality of the last second in hundredths of a percent (10000 = nothing missing
    /// or resent).
    pub quality_hundredths: u64,
}

/// The paths of a bonded SRT input or output (docs/srt-bonding.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BondingInfo {
    /// `broadcast` or `backup`.
    pub mode: String,
    /// Every configured path, in config order.
    pub paths: Vec<BondingPathInfo>,
}

/// One path of a bonded SRT connection. The counters are those of the path's current link,
/// since it connected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BondingPathInfo {
    /// The path as configured (`host:port`; `*:port` for a listener on all addresses).
    pub address: String,
    /// The local network interface of the path.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub interface: Option<String>,
    /// `active` (carries the stream), `standby` (up, waiting: backup bonding), `connecting`,
    /// `broken` (the link just broke) or `down` (no link).
    pub state: String,
    /// The peer of the link.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub peer: Option<String>,
    /// Round-trip time in microseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rtt_us: Option<u64>,
    /// Current rate in kbit/s (received for an input, sent for an output).
    pub rate_kbps: u64,
    /// Data packets (received or sent), retransmissions included.
    pub packets: u64,
    /// Packets lost (input: detected; output: reported by the peer).
    pub lost: u64,
    /// Packets retransmitted.
    pub retransmitted: u64,
    /// Packets dropped as too late.
    pub dropped: u64,
    /// Bytes (received or sent).
    pub bytes: u64,
}

/// The state and figures of a `capture` input: the device, what it negotiated and how
/// the worker is doing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureInfo {
    /// `idle` (no demand, the device is not opened), `queued`, `starting`, `running`,
    /// `backoff`, `failed`, `unavailable`, `disabled`, or `waiting_for_device`: the device is
    /// missing or held by something else and is looked for every second.
    pub state: String,
    /// Why the input is in this state.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    /// The configured video device.
    pub video_device: String,
    /// The node a by-id path points at.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resolved_device: Option<String>,
    /// The kernel's name for the device.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub device_name: Option<String>,
    /// The configured ALSA device.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub audio_device: Option<String>,
    /// The negotiated video format; known after the first start.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub video: Option<CaptureVideoInfo>,
    /// The negotiated audio format.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub audio: Option<CaptureAudioInfo>,
    /// Frames dropped since the worker started (it could not keep up with the device).
    pub dropped_frames: u64,
    /// Frames duplicated since the worker started.
    pub duplicated_frames: u64,
    /// How far the audio and video timestamps moved apart since the worker started, in
    /// milliseconds (positive: the audio runs ahead).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub av_drift_ms: Option<i64>,
    /// Worker starts after the first one.
    pub restarts: u64,
    /// The video encoder (`null` for a passthrough).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub encoder: Option<String>,
    /// The hardware pipeline of the encode (`nvenc`, `qsv`, `vaapi`, `amf`), if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hw: Option<String>,
    /// When the next attempt is due, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub retry_at_ms: Option<u64>,
}

/// The video format a capture device negotiated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureVideoInfo {
    /// `yuyv`, `mjpeg`, `nv12`, `h264` or ffmpeg's name of another format.
    pub format: String,
    /// Width in pixels.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub width: Option<u32>,
    /// Height in pixels.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub height: Option<u32>,
    /// Frames per second.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fps: Option<f64>,
}

// `fps` is a finite number read from ffmpeg's log, never NaN.
impl Eq for CaptureVideoInfo {}
impl Eq for CaptureInfo {}

/// The audio format of the ALSA device of a capture input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureAudioInfo {
    /// Sample rate in Hz.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sample_rate: Option<u32>,
    /// Number of channels.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub channels: Option<u32>,
}

/// Playout state of a stable input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StableState {
    /// Filling the buffer to the delay.
    Filling,
    /// Playing behind live.
    Playing,
    /// The buffer ran dry; holding until it holds half the delay again.
    Holding,
}

/// The stable mode of an input: its delay buffer and, with redundant sources, the merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StableInfo {
    /// Playout state.
    pub state: StableState,
    /// Target delay, in milliseconds.
    pub delay_ms: u64,
    /// Media held ahead of playout, in milliseconds (the current delay).
    pub buffer_ms: u64,
    /// Bytes held by the buffer.
    pub buffer_bytes: u64,
    /// The most the buffer may hold (`max_delay_s` times the bit-rate cap).
    pub max_bytes: u64,
    /// Times the buffer ran dry while playing.
    pub underruns: u64,
    /// Seconds spent holding after underruns.
    pub stall_s: u64,
    /// Times the buffer skipped forward to the delay after an outage.
    pub skips: u64,
    /// GOPs missing on every source.
    pub gaps: u64,
    /// Damaged GOPs played because no source had a clean one.
    pub damaged: u64,
    /// Hot-standby switches to a source whose timestamps do not line up.
    pub standby_switches: u64,
    /// Index into `sources` of the source of the GOP played last.
    pub chosen: u32,
    /// The bit rate is above `max_bitrate_mbps`: the buffer holds less than the delay.
    pub capped: bool,
    /// Packets timed by the estimated bit rate because the source sent no usable PCR.
    pub untimed_packets: u64,
    /// The sources: the input itself first, then its redundant partners.
    pub sources: Vec<StableSourceInfo>,
}

/// One source of a stable input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StableSourceInfo {
    /// The source (URL without credentials).
    pub label: String,
    /// The source delivers.
    pub running: bool,
    /// `aligned` (its GOPs line up with the others), `unaligned` (hot standby only) or
    /// `unknown`.
    pub alignment: String,
    /// GOPs that arrived.
    pub units: u64,
    /// GOPs that went to the output.
    pub won: u64,
    /// Continuity errors on the way in.
    pub cc_errors: u64,
    /// Fetch figures of this source (HLS or HTTP), including its mirrors.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fetch: Option<FetchInfo>,
}

/// Fetch figures of an HLS or HTTP input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FetchInfo {
    /// Segments (HLS) or connections (HTTP) that delivered.
    pub segments: u64,
    /// Segments given up after their retries.
    pub segment_failures: u64,
    /// Requests repeated after a failure.
    pub retries: u64,
    /// Playlists fetched again out of turn (stuck playlist, expired token).
    pub refetches: u64,
    /// Times the playlist did not advance in time.
    pub stuck_playlists: u64,
    /// Reconnects of the whole input.
    pub reconnects: u64,
    /// Variant changes of the adaptive choice.
    pub variant_switches: u64,
    /// The URL and its mirrors, as scored.
    pub mirrors: Vec<MirrorInfo>,
}

/// One URL (the main URL or a mirror) of an input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorInfo {
    /// Host and port.
    pub host: String,
    /// Usable (not in its penalty time).
    pub up: bool,
    /// Health score, 0 to 100.
    pub score: u32,
    /// Requests that succeeded.
    pub successes: u64,
    /// Requests that failed.
    pub failures: u64,
    /// The last request went here.
    pub active: bool,
}

/// The T2-MI decapsulation of a source (an adapter or a udp, http, srt or file input with a
/// `t2mi` setting): the counters since the source started and the PLPs seen in the feed.
/// Untested on real feeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct T2miInfo {
    /// The PID of the outer stream that carries the T2-MI packets.
    pub pid: u16,
    /// The PLP that is extracted.
    pub plp: u8,
    /// The PLPs seen in baseband frames, sorted by id. When `plp` is not among them, the
    /// setting is wrong.
    pub plps: Vec<T2miPlp>,
    /// Packets of the T2-MI PID received.
    pub ts_packets: u64,
    /// Packets of the T2-MI PID dropped (continuity jump, transport error).
    pub ts_errors: u64,
    /// T2-MI packets that passed the CRC-32.
    pub t2mi_packets: u64,
    /// T2-MI packets whose CRC-32 failed.
    pub crc_errors: u64,
    /// Times the T2-MI packet counter did not continue.
    pub count_gaps: u64,
    /// T2-MI packets lost, as the packet counter jumps tell.
    pub lost_packets: u64,
    /// Baseband frames of the selected PLP that were decoded.
    pub frames: u64,
    /// Baseband frames dropped for a header error or an unsupported format.
    pub bad_frames: u64,
    /// Inner transport stream packets delivered.
    pub inner_packets: u64,
}

/// A PLP seen in a T2-MI feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct T2miPlp {
    /// PLP id.
    pub plp: u8,
    /// Baseband frames seen.
    pub frames: u64,
}

/// Health of an input as the failover controller sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputHealth {
    /// Not running (cold standby, disabled or unusable).
    Stopped,
    /// Running, not healthy yet, within its initial delay.
    Starting,
    /// Running and none of the `fail_on` conditions holds.
    Healthy,
    /// Running and failing.
    Unhealthy,
}

/// How a stream chooses its active input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupModeInfo {
    /// Priority failover with automatic return.
    Active,
    /// Cycle to the next input on failure; no automatic return.
    Passive,
    /// Manual switching only.
    Disabled,
}

/// The last switch of the input on air.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SwitchInfo {
    /// Previous input.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from: Option<String>,
    /// New input.
    pub to: String,
    /// Why, for people.
    pub reason: String,
    /// When, Unix milliseconds.
    pub at_ms: u64,
    /// How the switch went (absent while inputs are being tried after all of them failed).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub measured: Option<SwitchMeasured>,
}

/// How an input switch went, as measured by the stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SwitchMeasured {
    /// `start`, `failover`, `return`, `manual` or `recovered`.
    pub cause: String,
    /// Milliseconds between the last packet of the old input and the first packet of the new
    /// one in the output (rounded up); absent for the first input of the stream. For an input
    /// that died it includes the time until the failure was detected.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub gap_ms: Option<u64>,
    /// The new input started at a keyframe, every elementary stream at a PES start.
    pub keyframe_aligned: bool,
    /// Milliseconds from the decision to switch until the switch (warming up the new input).
    pub wait_ms: u64,
}

/// Failover state of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupInfo {
    /// Mode in force (`settings.failover` merged with the stream's `backup`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mode: Option<BackupModeInfo>,
    /// Automatic input selection (no manual selection).
    pub automatic: bool,
    /// Input selected by hand, when not automatic.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub manual: Option<String>,
    /// The input the controller chose.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub active: Option<String>,
    /// The input on air; differs from `active` while a switch waits for the new input's
    /// PAT/PMT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub on_air: Option<String>,
    /// Every input has failed.
    pub all_failed: bool,
    /// Standby inputs were started because the active input is unavailable.
    pub preparing: bool,
    /// The inputs avoided because their source is a cluster node in maintenance
    /// ([maintenance.md](../docs/maintenance.md)).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub avoided: Vec<String>,
    /// The input the stream is moving to because the source of its active input is in
    /// maintenance.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub maintenance_target: Option<String>,
    /// The last switch.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_switch: Option<SwitchInfo>,
    /// The fallback in force: the stream's own, its `backup.fallback`, the global
    /// `settings.failover.fallback`, or none. Absent for a stream that is not configured.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fallback: Option<FallbackInfo>,
    /// What a hook asks of the failover right now: a preference of an `input_select` hook, or
    /// an ad break of a `scte35_decide` hook (a break outranks a preference). Absent when no
    /// hook has a say.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub external: Option<BackupExternal>,
}

/// The external layer of the failover of a stream: what a hook asked for and until when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupExternal {
    /// `select` (an `input_select` advice) or `scte35` (an ad break decided by a
    /// `scte35_decide` hook).
    pub source: BackupExternalSource,
    /// The endpoint that asked; absent when the label of the request names none.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hook: Option<String>,
    /// The input put on air: the preferred input of a `select` advice, the input the break
    /// switched to for `scte35`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub prefer: Option<String>,
    /// The inputs used only as a last resort (`select` only).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub avoid: Vec<String>,
    /// For `scte35`: when the break starts, Unix milliseconds (a break that was scheduled
    /// ahead of the splice point is not on air yet).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from_ms: Option<u64>,
    /// When it lapses, Unix milliseconds.
    pub until_ms: u64,
    /// The stream is on the input the hook asked for now.
    pub on_air: bool,
}

/// Which hook point a [`BackupExternal`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupExternalSource {
    /// An `input_select` advice.
    Select,
    /// An ad break (`scte35_decide`).
    Scte35,
}

/// Where the fallback of a stream comes from and what it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FallbackInfo {
    /// `own` (the stream's last input is its fallback), `stream` (`backup.fallback` of the
    /// stream), `global` (`settings.failover.fallback`) or `none`.
    pub origin: String,
    /// What it is: `image`, `file`, `stream` or `gammity`; absent for `none`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kind: Option<String>,
    /// The id of the input that is the fallback: the stream's own input, or the input the
    /// runtime appends (it is listed in `inputs` like the others, but is not in the config).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The picture or clip (path or URL), the stream id, or `<from>/<stream>` of a stream of
    /// another server.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target: Option<String>,
    /// A line of text drawn over a picture.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub text: Option<String>,
    /// Why a configured fallback does not apply to this stream (it is the fallback stream
    /// itself, the fallback stream reads it, it is a rendition of a transcoder).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub skipped: Option<String>,
}

/// `POST /streams/{id}/input`: select an input by hand, or return to automatic selection with
/// `{ "input": null }` or `{ "auto": true }`. Runtime state only; nothing is written to the
/// config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectInputRequest {
    /// Input id to put on air; `null` returns to automatic selection.
    #[serde(default)]
    pub input: Option<String>,
    /// `true` returns to automatic selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
}

/// An event of one stream (`stream.event`): input switches with their reason, inputs that go
/// down or come back, all inputs failed, manual selections, SCTE-35 cues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamEventInfo {
    /// Stream id. For a stream that is transcoded inline this is the stream, never one of its
    /// internal parts (see `part`).
    pub stream: String,
    /// Only for a stream that is transcoded inline: the part the event is about, `source`
    /// (before the transcoder), a rendition id, or `transcode` (the transcoder).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub part: Option<String>,
    /// `input_switch`, `input_down`, `input_up`, `all_failed`, `stopped`, `manual` or
    /// `scte35`; `ad_break_start` and `ad_break_end` when a `scte35_decide` hook takes over the
    /// stream for an ad break and gives it back; for descrambling inputs also `bad_key`, `cw_timeout`, `cam_down`,
    /// `softcam_failover` and `softcam_recovered`; for quality monitoring `black_start`, `black_end`, `freeze_start`,
    /// `freeze_end`, `silence_start`, `silence_end`, `loudness_out_of_range` and
    /// `loudness_in_range`; for RTMP listener inputs `rtmp_publish_start` and
    /// `rtmp_publish_end`.
    pub kind: String,
    /// The input concerned (the new input of a switch).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// The previous input of a switch.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub from: Option<String>,
    /// Why, for people.
    pub reason: String,
    /// When, Unix milliseconds.
    pub at_ms: u64,
    /// The cue of a `scte35` event.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scte35: Option<Box<Scte35CueInfo>>,
    /// For an `input_switch`: how it went.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub switch: Option<SwitchMeasured>,
}

/// State of an output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputState {
    /// Created, not started yet.
    Idle,
    /// Opening its socket.
    Starting,
    /// Delivering data.
    Running,
    /// The last attempt failed; it is retried.
    Failed,
    /// Stopped.
    Stopped,
    /// Cannot work here (a preview output without ffmpeg); the rest of the stream runs.
    Unavailable,
    /// The stream's codecs cannot be delivered by this output (MPEG-2 video on DASH); the
    /// output waits for other codecs and the rest of the stream runs.
    UnsupportedCodec,
    /// Disabled in the config.
    Disabled,
}

/// One output of a stream, in the stream detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputInfo {
    /// Output id.
    pub id: String,
    /// On a stream that is transcoded inline: the rendition the output sends (`source` for
    /// the stream before the transcoder) when it is not the primary rendition or the ladder.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rendition: Option<String>,
    /// Output type.
    pub kind: String,
    /// Destination address or path.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target: Option<String>,
    /// State.
    pub state: OutputState,
    /// Why it failed or could not start.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    /// Bytes taken from the stream bus.
    pub bytes: u64,
    /// Chunks missed because the output lagged.
    pub dropped_chunks: u64,
    /// Times the output task failed.
    pub failures: u64,
    /// Client sessions on this output.
    pub sessions: u32,
    /// Segment encryption of an HLS output with `encryption` (never any key material).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub encryption: Option<OutputEncryption>,
    /// The state of the HTTP push of an `http_push` output or of an HLS or DASH output with
    /// `push` (never a URL or a credential).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub push: Option<OutputPush>,
    /// What the hook of `resolve` made of the destination of this output (`output.resolve`);
    /// absent for an output without `resolve` and before its first request. Never the
    /// address or a credential.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resolve: Option<ResolveInfo>,
    /// Low-latency HLS figures of a running HLS output with `low_latency`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub low_latency: Option<OutputLowLatency>,
    /// For a push output of a placed stream in a cluster: whether its send gate
    /// is open (`true`) or closed (`false`: the node's fence or table holds it, it sends
    /// nothing). Absent for every other output.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub gate_open: Option<bool>,
    /// The local addresses an SRT or RIST listener output is bound to right now
    /// (`ip:port`); absent when it does not listen (outputs on the shared SRT port: see
    /// `GET /srt`).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub listening: Vec<String>,
    /// Link figures of a transport with retransmission (a `rist` output); absent for others.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub transport: Option<TransportInfo>,
    /// The paths of a bonded SRT output (`bonding`; a listener shows its first caller);
    /// absent for every other output.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bonding: Option<BondingInfo>,
}

/// The state of an HTTP push, in the stream detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputPush {
    /// Files uploaded (HLS and DASH).
    pub uploaded: u64,
    /// Requests that failed for good, after their retries.
    pub failed: u64,
    /// Uploads dropped because the destination was too slow (queue full).
    pub dropped: u64,
    /// Attempts repeated after a failure.
    pub retried: u64,
    /// Files deleted from the destination.
    pub deleted: u64,
    /// Bytes sent.
    pub bytes: u64,
    /// Requests waiting (HLS and DASH) or chunks waiting for the connection (`http_push`).
    pub queued: u64,
    /// Milliseconds the latest finished upload waited and took.
    pub lag_ms: u64,
    /// Unix time in milliseconds of the last successful request.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_success_ms: Option<u64>,
    /// Unix time in milliseconds of the last failure.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_failure_ms: Option<u64>,
    /// The last failure, without URLs or credentials.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
}

/// The low-latency HLS state of a running output, in the stream detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputLowLatency {
    /// The `PART-TARGET` the playlist announces now, in milliseconds: the configured part
    /// length, or the longest listed part when that is longer (a part ends at the first
    /// frame at or after the target).
    pub part_target_ms: u64,
    /// Estimated latency of a player that keeps the `PART-HOLD-BACK` of the playlist
    /// (three part targets) behind the live edge, plus the one part that is always in
    /// progress, in milliseconds.
    pub latency_ms: u64,
}

/// The segment encryption of an output, in the stream detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputEncryption {
    /// The method: `aes-128`.
    pub method: String,
    /// Seconds per key (0: one key).
    pub rotate_s: u32,
    /// The key period new segments use now (`floor(now / rotate_s)`; 0 with one key).
    pub key_period: u64,
}

/// Datapath counters of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamCounters {
    /// Packets received from the active input.
    pub input_packets: u64,
    /// Packets published on the stream bus.
    pub output_packets: u64,
    /// Input chunks missed because the stream task lagged.
    pub input_lagged_chunks: u64,
    /// Times the stream task was started.
    pub starts: u64,
    /// Restarts after a failure.
    pub restarts: u64,
    /// Panics of the stream task.
    pub panics: u64,
}

/// One query parameter of the request that opened a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionParam {
    /// Parameter name.
    pub key: String,
    /// Value as sent; the value of a credential-like parameter (`token`, `password`, ...) is
    /// replaced by `***`.
    pub value: String,
}

/// A client session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfo {
    /// Session id.
    pub id: u64,
    /// Stream being watched. For a stream that is transcoded inline this is the stream, also
    /// when the client watches one of its other renditions (see `rendition`).
    pub stream: String,
    /// Only for a stream that is transcoded inline: the part the client watches when it is
    /// not the stream's own (primary) rendition, a rendition id or `source`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rendition: Option<String>,
    /// Output serving the client.
    pub output: String,
    /// How the client receives the stream: `http_ts`, `hls`, `dash`, `srt` or `rtmp`.
    pub protocol: String,
    /// Client address, without the port when it is not known (behind a trusted proxy).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub remote: Option<String>,
    /// Client IP address, after `trusted_proxies` handling.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ip: Option<String>,
    /// Name of the known client the address belongs to (`settings.known_clients`), for
    /// example `transcoder80`. Absent for an address that is not listed. Follows the config
    /// live: changing the list relabels sessions that are already open.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client: Option<String>,
    /// The name the client gives itself, when it does: the `u` field of an SRT stream id
    /// (`#!::u=transcoder99`) or a `client` query parameter. Never checked: anybody can claim
    /// any name, it plays no part in access, and the dashboard shows it as "claimed". The
    /// admitted user is left out when it is the same name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client_claimed: Option<String>,
    /// The application the caller names, as sent: the `a` field of an SRT stream id (Flussonic
    /// sends `v26.11-0-release`). Informational only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub client_app: Option<String>,
    /// Country of the client address, ISO 3166-1 alpha-2 (`NL`), from the GeoIP database
    /// (`settings.geoip`). Absent for a private or unknown address, and when GeoIP is off.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub country: Option<String>,
    /// The player: the name given with a `player` query parameter (or SRT stream id field),
    /// else the first `settings.known_players` entry whose texts occur in the user agent.
    /// Informational only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub player: Option<String>,
    /// Client `User-Agent` (HTTP protocols).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user_agent: Option<String>,
    /// Protocol specific peer details, such as the SRT stream id and peer version.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub peer_info: Option<String>,
    /// Authenticated user, if known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user: Option<String>,
    /// The viewer id of the signed token that admitted the session (`sub`): the per-viewer
    /// stream limit counts sessions by it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub viewer: Option<String>,
    /// Query parameters of the request, with credentials redacted.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub query: Vec<SessionParam>,
    /// Start time, Unix milliseconds.
    pub started_at_ms: u64,
    /// Seconds since the start, as of the moment this object was built.
    pub age_s: u64,
    /// Bytes delivered.
    pub bytes_sent: u64,
    /// Current delivery rate in bits per second (bytes of the last second).
    pub bitrate_bps: u64,
    /// Lag episodes.
    pub lag_events: u64,
    /// Chunks dropped.
    pub dropped_chunks: u64,
}

/// Everything about one stream (`GET /streams/{id}/status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamStatus {
    /// The table row of this stream.
    pub summary: StreamRow,
    /// Config fields this build ignores.
    pub warnings: Vec<String>,
    /// All inputs, in config order (each carries its priority).
    pub inputs: Vec<InputInfo>,
    /// Failover state.
    pub backup: BackupInfo,
    /// All outputs.
    pub outputs: Vec<OutputInfo>,
    /// Numbers and PSI of the outgoing transport stream.
    pub output_analyzer: AnalyzerInfo,
    /// Datapath counters.
    pub counters: StreamCounters,
    /// Client sessions of this stream.
    pub sessions: Vec<SessionInfo>,
    /// Simulcrypt scrambling, when the stream has `scramble`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scramble: Option<ScrambleInfo>,
    /// Picture and audio quality monitoring, when the stream is monitored.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub quality: Option<QualityInfo>,
    /// The DVR archive of the stream, when it records or has recorded.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub dvr: Option<DvrStatus>,
    /// The transcoding of a stream that is transcoded inline.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub transcode: Option<StreamTranscodeBadge>,
    /// The parts of a stream that is transcoded inline: primary rendition, source, the other
    /// renditions. Their ids are accepted read-only by `?part=` and in the path.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub parts: Vec<StreamPartInfo>,
    /// How the stream holds the plan of its align group, when it has `align` and runs here.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub align: Option<StreamAlign>,
}

/// Network interface rates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NetRate {
    /// Interface name.
    pub name: String,
    /// Bytes received per second.
    pub rx_bps: u64,
    /// Bytes sent per second.
    pub tx_bps: u64,
    /// Bytes received since boot.
    pub rx_bytes: u64,
    /// Bytes sent since boot.
    pub tx_bytes: u64,
}

/// Live numbers of the host and the process (`system.stats`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SystemStats {
    /// Process CPU use as a percentage of the whole machine; absent where not measurable.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cpu_percent: Option<f32>,
    /// CPU use of the whole host in percent.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub host_cpu_percent: Option<f32>,
    /// Resident memory of the process.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rss_bytes: Option<u64>,
    /// Threads of the process.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub threads: Option<u32>,
    /// Load average over 1 minute.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub load_1: Option<f32>,
    /// Load average over 5 minutes.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub load_5: Option<f32>,
    /// Load average over 15 minutes.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub load_15: Option<f32>,
    /// Memory of the host.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mem_total_bytes: Option<u64>,
    /// Memory available to programs.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mem_available_bytes: Option<u64>,
    /// Network interfaces (without loopback).
    pub net: Vec<NetRate>,
    /// Seconds since gammity started.
    pub uptime_s: u64,
    /// Configured streams.
    pub streams_total: u32,
    /// Streams on air.
    pub streams_onair: u32,
    /// Streams in error.
    pub streams_error: u32,
    /// Client sessions.
    pub sessions: u32,
    /// Fleet inbound bit rate now: the sum of the active inputs, bits per second.
    pub in_bps: u64,
    /// Fleet outbound bit rate now, bits per second (same counting as `HistoryFleet::out_bps`).
    pub out_bps: u64,
    /// A newer gammity release, when the update check (`settings.update_check`) found one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub update: Option<UpdateNotice>,
}

/// A newer gammity release than the running one (the dashboard's "update available" notice).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateNotice {
    /// Tag of the newer release, `vX.Y.Z`.
    pub latest: String,
    /// Web page of the release (release notes).
    pub url: String,
}

/// `GET /system/update`: the result of the background update check. Nothing is ever installed
/// automatically; updating is `gammity update` on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateStatus {
    /// Whether the check is on (`settings.update_check`).
    pub enabled: bool,
    /// Running version.
    pub current: String,
    /// Newest published release, `vX.Y.Z`, once a check succeeded.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub latest: Option<String>,
    /// Whether `latest` is newer than `current`.
    pub update_available: bool,
    /// Web page of `latest`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub url: Option<String>,
    /// Time of the last successful check, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub checked_at_ms: Option<u64>,
    /// Why the last check failed, when it did.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// The command that installs the update on the host.
    pub command: String,
    /// Updates started from the API (`POST /system/update`): whether they are possible and how
    /// the last one went.
    #[serde(default)]
    pub api: ApiUpdateInfo,
}

/// `GET /system/update` `api`: updates started from the API and the dashboard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApiUpdateInfo {
    /// `settings.update.api`.
    pub enabled: bool,
    /// Whether the update helper of the host was found (its systemd units or its status file).
    pub helper: bool,
    /// The last update started from the API, as the helper reports it; absent before the first.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub run: Option<gammity_update::status::UpdateStatusFile>,
    /// Why the status file could not be read, when it could not.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

/// `POST /system/update` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SystemUpdateRequest {
    /// `"latest"` or a release tag `vX.Y.Z`.
    pub version: String,
}

/// `POST /system/update` answer (202): the request the helper will pick up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemUpdateAccepted {
    /// Id of the request (also in the status).
    pub id: String,
    /// The running version.
    pub from: String,
    /// The release that will be installed.
    pub to: String,
    /// Always `requested`; follow `GET /system/update` `api.run`.
    pub state: gammity_update::status::UpdateState,
}

impl UpdateStatus {
    /// The status before any check ran.
    #[must_use]
    pub fn initial(enabled: bool) -> Self {
        Self {
            enabled,
            current: env!("CARGO_PKG_VERSION").to_owned(),
            latest: None,
            update_available: false,
            url: None,
            checked_at_ms: None,
            error: None,
            command: "sudo gammity update".to_owned(),
            api: ApiUpdateInfo::default(),
        }
    }

    /// The notice for the dashboard, when an update is available.
    #[must_use]
    pub fn notice(&self) -> Option<UpdateNotice> {
        if !self.enabled || !self.update_available {
            return None;
        }
        Some(UpdateNotice {
            latest: self.latest.clone()?,
            url: self.url.clone().unwrap_or_default(),
        })
    }
}

/// `GET /system`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SystemInfo {
    /// gammity version.
    pub version: String,
    /// Operating system.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// Host name, where known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hostname: Option<String>,
    /// Logical CPU cores.
    pub cpu_cores: u32,
    /// CPU model name (first `model name` line of `/proc/cpuinfo`), where known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cpu_model: Option<String>,
    /// The disk that holds the data directory, where it can be read.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub data_dir_disk: Option<DataDirDisk>,
    /// Start time, Unix milliseconds.
    pub started_at_ms: u64,
    /// Whether an `ffmpeg` executable was found in `PATH`.
    pub ffmpeg: bool,
    /// Where `ffmpeg` was found.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ffmpeg_path: Option<String>,
    /// The live numbers.
    pub stats: SystemStats,
}

/// The file system that holds the data directory (`SystemInfo.data_dir_disk`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DataDirDisk {
    /// The data directory (`settings.data_dir`, resolved).
    pub path: String,
    /// Size of the file system in bytes.
    pub total_bytes: u64,
    /// Bytes available to this process.
    pub free_bytes: u64,
}

/// Log level, most severe first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    /// Errors.
    Error,
    /// Warnings.
    Warn,
    /// Normal operation.
    Info,
    /// Debugging detail.
    Debug,
    /// Very detailed.
    Trace,
}

/// One log line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LogLine {
    /// Increasing id; unique within one process run.
    pub id: u64,
    /// Time, Unix milliseconds.
    pub ts_ms: u64,
    /// Level.
    pub level: LogLevel,
    /// Module path of the log call.
    pub target: String,
    /// Stream the line belongs to, when it has a `stream` field. For a part of a stream that
    /// is transcoded inline this is the stream the operator knows (see `part`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stream: Option<String>,
    /// Only for a part of a stream that is transcoded inline: the internal id the line was
    /// logged with (`tv~source`, `tv~sd`), which is the truth for the engine.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub part: Option<String>,
    /// The message with its fields (`key=value`).
    pub message: String,
}

/// A problem found in the config file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigProblem {
    /// Where (`streams[2].outputs[0].port`); empty for the whole file.
    pub path: String,
    /// What is wrong.
    pub message: String,
    /// 1-based line (syntax errors only).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub line: Option<u32>,
    /// 1-based column (syntax errors only).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub column: Option<u32>,
}

/// Whether the file on disk is in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigStatus {
    /// The running config is the file on disk.
    pub valid: bool,
    /// Revision of the running config.
    pub revision: String,
    /// Revision of the rejected file, when the file is invalid.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rejected_revision: Option<String>,
    /// Why the file was rejected.
    pub problems: Vec<ConfigProblem>,
}

/// `GET /config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigView {
    /// The running config with secrets redacted.
    pub config: serde_json::Value,
    /// State of the file on disk.
    pub status: ConfigStatus,
    /// Whether the API may write the config file.
    pub writable: bool,
    /// Settings that only take effect after a restart.
    pub restart_required: Vec<String>,
    /// Validation warnings of the running config.
    pub warnings: Vec<ConfigProblem>,
}

/// How much a config version changed compared with the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigVersionSummary {
    /// Streams that were added, removed or changed.
    pub streams: u32,
    /// Multiplexes that were added, removed or changed.
    pub multiplexes: u32,
    /// DVB adapters that were added, removed or changed.
    pub adapters: u32,
    /// Global sections that changed (settings, http, auth, ...).
    pub sections: u32,
}

/// One saved version of the config file (`GET /config/history`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigVersion {
    /// When it was saved, RFC 3339 in UTC with milliseconds.
    pub time: String,
    /// The short revision of the version (the id in the paths of the version routes).
    pub revision: String,
    /// What caused it: `start`, `api`, `file`, `restore`, `cluster`, `provision`, `import` (an
    /// imported config saved with `PUT /config?origin=import`), or `unknown` (found as a file
    /// without index line).
    pub source: String,
    /// Who: a user or token name, `loopback`, `file` or `system`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub actor: Option<String>,
    /// What changed compared with the version before it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub summary: Option<ConfigVersionSummary>,
    /// The revision of the shared cluster config (`<term>.<seq>`) the version carries.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub shared: Option<String>,
    /// This version is the running config.
    pub current: bool,
}

/// `GET /config/history`: the saved versions, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigVersions {
    /// The versions, newest first.
    pub versions: Vec<ConfigVersion>,
    /// The revision of the running config.
    pub current_revision: String,
    /// `settings.config_history.keep`: `0` means no new versions are saved.
    pub keep: u32,
}

/// `GET /config/history/{rev}`: one version.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ConfigVersionContent {
    /// The version.
    pub version: ConfigVersion,
    /// The config of the version as JSON, in the form `GET /config` shows (defaults left
    /// out). A version that no longer loads (an older schema) is shown as it is in the file.
    pub config: serde_json::Value,
    /// Secrets are shown as `***` (the default); `?secrets=1` shows them.
    pub redacted: bool,
    /// Whether restoring this version is possible: it loads and validates with this
    /// gammity.
    pub restorable: bool,
    /// Why it cannot be restored.
    pub problems: Vec<ConfigIssue>,
}

/// One side of a [`ConfigVersionDiff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigVersionSide {
    /// `current` for the running config, else `version`.
    pub kind: String,
    /// The short revision.
    pub revision: String,
}

/// `GET /config/history/{rev}/diff`: what differs between a version and another one (or the
/// running config).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigVersionDiff {
    /// The version of the path: the "before" of every change.
    pub from: ConfigVersionSide,
    /// What it is compared with (`?against=`): the "after" of every change.
    pub against: ConfigVersionSide,
    /// The changes from `from` to `against`; secrets are never shown (a secret that changed
    /// has `changed: true`).
    pub changes: Vec<AuditChange>,
    /// There were more changes than are listed.
    pub truncated: bool,
}

/// What `POST /config/reload` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReloadResult {
    /// The file was already processed.
    Unchanged,
    /// A new config is running.
    Changed,
}

/// `POST /config/reload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReloadResponse {
    /// What happened.
    pub result: ReloadResult,
    /// The running revision.
    pub revision: String,
    /// Streams that changed.
    pub streams: Vec<String>,
}

/// A setting the config leaves out whose default changed in a release (`GET /config/changed-defaults`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangedDefaultView {
    /// The setting, with list positions: `settings.update.api`.
    pub path: String,
    /// The default before the change, as written in the config.
    pub from: String,
    /// The default now.
    pub to: String,
    /// The release that changed it.
    pub since: String,
    /// What the change means for a config that leaves the setting out.
    pub effect: String,
    /// The finding as one sentence, with how to keep the old value.
    pub message: String,
}

/// `GET /config/changed-defaults`: the settings the config file leaves out although their default
/// changed in a release. Setting a value (the old one to keep the old behaviour, or the new one)
/// ends the finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangedDefaultsView {
    /// The findings; empty when the config is not exposed to a changed default.
    pub changed: Vec<ChangedDefaultView>,
    /// Set when the last change had to rewrite the config file in canonical form, so values
    /// written down that equal their default were lost: what happened and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewritten: Option<String>,
}

/// Detail of an error response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorDetail {
    /// Where.
    pub path: String,
    /// What.
    pub message: String,
}

/// Body of an error response (`{ "ok": false, "error": ... }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApiError {
    /// Machine-readable code (`not_found`, `config_invalid`, ...).
    pub code: String,
    /// For people.
    pub message: String,
    /// Per-field details.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub details: Vec<ErrorDetail>,
}

/// Snapshot of all streams (`streams.snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamsSnapshot {
    /// Sequence number; updates with a lower or equal number are already included.
    pub seq: u64,
    /// All streams in config order, with their bitrate history.
    pub streams: Vec<StreamRow>,
}

/// All client sessions (`sessions.snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionsSnapshot {
    /// Sequence number; updates with a lower or equal number are already included.
    pub seq: u64,
    /// All sessions, oldest first.
    pub sessions: Vec<SessionInfo>,
}

/// Sessions that appeared, changed or ended since the previous tick (`sessions.update`).
/// Only sent when something changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionsUpdate {
    /// Sequence number.
    pub seq: u64,
    /// Sessions that were opened.
    pub added: Vec<SessionInfo>,
    /// Sessions whose numbers changed (bytes, bitrate, lag).
    pub updated: Vec<SessionInfo>,
    /// Ids of sessions that ended.
    pub removed: Vec<u64>,
}

/// Changed streams since the previous tick (`streams.update`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamsUpdate {
    /// Sequence number.
    pub seq: u64,
    /// Full rows of the streams that changed, without history.
    pub changed: Vec<StreamRow>,
    /// Ids of streams that no longer exist.
    pub removed: Vec<String>,
    /// All stream ids in config order, only when the order or the set changed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub order: Option<Vec<String>>,
}

/// First message of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Hello {
    /// gammity version.
    pub version: String,
    /// Running config revision.
    pub revision: String,
    /// Server time, Unix milliseconds.
    pub server_time_ms: u64,
    /// Role of this connection.
    pub role: String,
    /// State of the config file.
    pub config: ConfigStatus,
}

/// A batch of log lines (`log`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LogBatch {
    /// The lines, oldest first.
    pub lines: Vec<LogLine>,
    /// Lines that were dropped because this client was too slow.
    pub dropped: u64,
    /// True for the history sent right after subscribing; the client replaces its buffer.
    pub backlog: bool,
}

/// A new config is running (`config.changed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigChanged {
    /// The new revision.
    pub revision: String,
    /// `file` for a change of the config file.
    pub source: String,
    /// Streams whose config changed.
    pub streams: Vec<String>,
    /// Multiplexes whose config changed.
    #[serde(default)]
    pub multiplexes: Vec<String>,
}

/// The config file was rejected (`config.invalid`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigInvalid {
    /// Revision of the rejected file.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision: Option<String>,
    /// Why.
    pub problems: Vec<ConfigProblem>,
}

/// A protocol error (`error`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WsError {
    /// Machine-readable code.
    pub code: String,
    /// For people.
    pub message: String,
}

/// Messages from the server to the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum ServerMessage {
    /// First message after connecting.
    #[serde(rename = "hello")]
    Hello(Hello),
    /// All streams; sent after subscribing to `streams` and after a resync.
    #[serde(rename = "streams.snapshot")]
    StreamsSnapshot(StreamsSnapshot),
    /// Changed streams, once per second.
    #[serde(rename = "streams.update")]
    StreamsUpdate(StreamsUpdate),
    /// All client sessions; sent after subscribing to `sessions` and after a resync.
    #[serde(rename = "sessions.snapshot")]
    SessionsSnapshot(SessionsSnapshot),
    /// Changed client sessions, once per second while something changed.
    #[serde(rename = "sessions.update")]
    SessionsUpdate(SessionsUpdate),
    /// Host and process numbers, once per second.
    #[serde(rename = "system.stats")]
    SystemStats(SystemStats),
    /// Log lines.
    #[serde(rename = "log")]
    Log(LogBatch),
    /// A new config is running.
    #[serde(rename = "config.changed")]
    ConfigChanged(ConfigChanged),
    /// The config file was rejected.
    #[serde(rename = "config.invalid")]
    ConfigInvalid(ConfigInvalid),
    /// A protocol error.
    #[serde(rename = "error")]
    Error(WsError),
    /// A failover event of a stream (topic `streams`).
    #[serde(rename = "stream.event")]
    StreamEvent(StreamEventInfo),
    /// A new preview picture (topic `streams`).
    #[serde(rename = "stream.preview")]
    StreamPreview(StreamPreview),
    /// Numbers of one stream, once per second (topic `stream:<id>`).
    #[serde(rename = "stream.detail")]
    StreamDetail(Box<StreamDetail>),
    /// The PSI/SI tree of one side of a stream changed (topic `stream:<id>`).
    #[serde(rename = "stream.psi")]
    StreamPsi(Box<StreamPsi>),
    /// The ETSI TR 101 290 report of one side of a stream changed (topic `stream:<id>`).
    #[serde(rename = "stream.tr101290")]
    StreamTr101290(Box<StreamTr101290>),
    /// All multiplexes; sent after subscribing to `multiplexes` and after a resync.
    #[serde(rename = "multiplexes.snapshot")]
    MuxesSnapshot(MuxesSnapshot),
    /// Changed multiplexes, once per second.
    #[serde(rename = "multiplexes.update")]
    MuxesUpdate(MuxesUpdate),
    /// Numbers of one multiplex, once per second (topic `multiplex:<id>`).
    #[serde(rename = "multiplex.detail")]
    MuxDetail(Box<MuxDetail>),
    /// The PSI/SI tree of a multiplex changed (topic `multiplex:<id>`).
    #[serde(rename = "multiplex.psi")]
    MuxPsi(Box<MuxPsi>),
    /// A minute of history was closed, once per minute (topic `history`).
    #[serde(rename = "history.tick")]
    HistoryTick(HistoryBucket),
    /// All DVB adapters; sent after subscribing to `adapters` and after a resync.
    #[serde(rename = "adapters.snapshot")]
    AdaptersSnapshot(AdaptersSnapshot),
    /// Changed adapters, once per second while something changed (topic `adapters`).
    #[serde(rename = "adapters.update")]
    AdaptersUpdate(AdaptersUpdate),
    /// Everything about one adapter, once per second (topic `adapter:<id>`).
    #[serde(rename = "adapter.detail")]
    AdapterDetail(Box<AdapterDetail>),
    /// Something happened to an adapter, at once (topics `adapters` and `adapter:<id>`).
    #[serde(rename = "adapter.event")]
    AdapterEvent(AdapterEventInfo),
    /// All softcams; sent after subscribing to `cas` and after a resync.
    #[serde(rename = "cas.snapshot")]
    CasSnapshot(CasSnapshot),
    /// All softcams, once per second while something changed (topic `cas`).
    #[serde(rename = "cas.update")]
    CasUpdate(CasSnapshot),
    /// The gammity link (what `GET /link` answers); sent after subscribing to `link`.
    #[serde(rename = "link.snapshot")]
    LinkSnapshot(Box<LinkOverview>),
    /// The gammity link, once per second while something changed (topic `link`); "latest
    /// wins": a dropped message is replaced by the next one.
    #[serde(rename = "link.update")]
    LinkUpdate(Box<LinkOverview>),
    /// The cluster (overview, jobs, DVR, balancer); sent after subscribing to `cluster`.
    #[serde(rename = "cluster.snapshot")]
    ClusterSnapshot(Box<ClusterLive>),
    /// The cluster, once per second while something changed (topic `cluster`); "latest wins".
    #[serde(rename = "cluster.update")]
    ClusterUpdate(Box<ClusterLive>),
    /// The aligned streams of this server and their sets (what `GET /cluster/align` answers);
    /// sent after subscribing to `align`.
    #[serde(rename = "align.snapshot")]
    AlignSnapshot(Box<ClusterAlign>),
    /// The same, once per second while something changed (topic `align`); "latest wins".
    #[serde(rename = "align.update")]
    AlignUpdate(Box<ClusterAlign>),
    /// A provisioning source changed its state or its pending proposal (topic
    /// `provisioning`); the client fetches `GET /provisioning` again. Sent once after
    /// subscribing and whenever something changed since the last message; "latest wins": a
    /// burst of changes can arrive as one message.
    #[serde(rename = "provisioning.changed")]
    ProvisioningChanged(ProvisioningChanged),
    /// The other servers (what `GET /nodes` answers); sent after subscribing to `nodes`.
    #[serde(rename = "nodes.snapshot")]
    NodesSnapshot(Box<NodesOverview>),
    /// The other servers, once per second while something changed (topic `nodes`); "latest
    /// wins": a dropped message is replaced by the next one.
    #[serde(rename = "nodes.update")]
    NodesUpdate(Box<NodesOverview>),
    /// Progress of a scan of an adapter, at once (topic `adapter:<id>`).
    #[serde(rename = "adapter.scan")]
    AdapterScan(Box<AdapterScan>),
    /// Answer to `ping`.
    #[serde(rename = "pong")]
    Pong,
}

/// Fleet totals of one minute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryFleet {
    /// Streams on air at the end of the minute.
    pub onair: u32,
    /// Highest number of streams in error during the minute.
    pub errors: u32,
    /// Average number of client sessions.
    pub clients: u32,
    /// Average inbound bit rate: the sum of the active inputs, bits per second.
    pub in_bps: u64,
    /// Average outbound bit rate, bits per second. UDP and SRT outputs count the bytes taken
    /// from the stream bus, HTTP outputs the bytes delivered to each client session; HLS, DASH
    /// and preview outputs are not counted.
    pub out_bps: u64,
}

/// What one stream did during one minute. Only streams with a problem have a row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryStream {
    /// Continuity errors in this minute.
    pub cc_errors: u32,
    /// Seconds the stream was in the `error` state.
    pub no_signal_seconds: u32,
    /// Average outgoing bit rate over the minute, bits per second.
    pub avg_bitrate_bps: u64,
}

/// One minute of history (`history.tick` and the buckets of `GET /history`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryBucket {
    /// Start of the minute, Unix milliseconds.
    pub ts_ms: u64,
    /// Seconds that went into this bucket (60 for a full minute).
    pub seconds: u32,
    /// Fleet totals.
    pub fleet: HistoryFleet,
    /// Streams with continuity errors or signal loss in this minute, by id. Clean streams are
    /// left out.
    pub streams: std::collections::BTreeMap<String, HistoryStream>,
}

/// `GET /history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryResponse {
    /// Seconds per bucket.
    pub interval_s: u32,
    /// Closed minutes, oldest first.
    pub buckets: Vec<HistoryBucket>,
}

/// Messages from the client to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum ClientMessage {
    /// Start receiving topics: `streams`, `multiplexes`, `system`, `sessions`, `logs`,
    /// `history`, `stream:<id>` for the detail of one stream (`stream.detail` every second and
    /// `stream.psi` when a PSI/SI tree changes), or `multiplex:<id>` for one multiplex
    /// (`multiplex.detail` and `multiplex.psi`).
    #[serde(rename = "subscribe")]
    Subscribe {
        /// The topics.
        topics: Vec<String>,
    },
    /// Stop receiving topics.
    #[serde(rename = "unsubscribe")]
    Unsubscribe {
        /// The topics.
        topics: Vec<String>,
    },
    /// Liveness check; answered with `pong`.
    #[serde(rename = "ping")]
    Ping,
}

/// A text with an optional language tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgText {
    /// Language tag as given by the source, for example `nl`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lang: Option<String>,
    /// The text.
    pub text: String,
}

/// The type of an EPG source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpgSourceKind {
    /// An XMLTV file or URL.
    Xmltv,
    /// EIT read from the signal of a stream.
    Eit,
    /// A guide delivered by a hook endpoint (`hooks.endpoints` of type `epg_fetch`).
    Hook,
}

/// How the last refresh of an EPG source went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpgSourceState {
    /// No refresh has finished yet.
    Pending,
    /// The last refresh succeeded.
    Ok,
    /// The last refresh failed; the data of the last success (if any) is still served.
    Error,
}

/// `GET /epg/sources`: one EPG source and its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgSourceStatus {
    /// Source id.
    pub id: String,
    /// Source type.
    pub kind: EpgSourceKind,
    /// URL (without credentials and query string) or file path; for `eit` the stream (and
    /// input) it reads, as `stream <id>` or `stream <id>, input <id>`.
    pub location: String,
    /// Outcome of the last refresh.
    pub state: EpgSourceState,
    /// A refresh is running now.
    pub refreshing: bool,
    /// Refresh interval in seconds (for `eit`: the most frequent publication).
    pub refresh_s: u32,
    /// RFC 3339 time the last refresh started.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_attempt: Option<String>,
    /// RFC 3339 time of the last refresh that succeeded.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_success: Option<String>,
    /// Message of the last failure; absent after a success.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
    /// RFC 3339 time of the last failure.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error_at: Option<String>,
    /// RFC 3339 time the next refresh is planned.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next_refresh: Option<String>,
    /// Channels in the data currently served.
    pub channels: u64,
    /// Programmes in the data currently served (only channels in use keep programmes).
    pub events: u64,
    /// Times new data was loaded.
    pub loads: u64,
    /// Notes about the data currently served.
    pub warnings: Vec<String>,
    /// The hook endpoint a `hook` source takes its guide from.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hook: Option<String>,
    /// Collection state of an `eit` source.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub eit: Option<EpgEitStatus>,
}

/// Collection state of an `eit` source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgEitStatus {
    /// Id of the input the EIT is read from, while one is tapped.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub input: Option<String>,
    /// Services with EIT data.
    pub services: u64,
    /// Services that have schedule tables.
    pub services_with_schedule: u64,
    /// Services whose schedule is complete (every segment received).
    pub schedule_complete: u64,
    /// Events held while collecting (before the `days` window and the event limit).
    pub stored_events: u64,
    /// New sections stored.
    pub sections: u64,
    /// Malformed sections (bad CRC, truncated).
    pub invalid_sections: u64,
    /// Sections lost because collection fell behind, or dropped by a limit.
    pub dropped_sections: u64,
    /// RFC 3339 time the last new section arrived.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_section: Option<String>,
}

/// `GET /epg/channels`: one channel of one source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgChannelInfo {
    /// Id of the source.
    pub source: String,
    /// Channel id, after the id maps of the source.
    pub id: String,
    /// Display names.
    pub names: Vec<EpgText>,
    /// URL of the channel icon.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub icon: Option<String>,
    /// Programmes kept for this channel (0 when no stream or export uses it).
    pub events: u64,
    /// The programme on air now, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub now: Option<EpgBrief>,
    /// The programme after it, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next: Option<EpgBrief>,
}

/// A programme in short: what a channel list shows as now and next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgBrief {
    /// The first title.
    pub title: String,
    /// RFC 3339 start time (UTC).
    pub start: String,
    /// RFC 3339 end time (UTC).
    pub stop: String,
}

/// A rating or an episode number: a value in a named system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgSystemValue {
    /// The system (`kijkwijzer`, `xmltv_ns`, ...).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub system: Option<String>,
    /// The value.
    pub value: String,
}

/// One programme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgProgramme {
    /// RFC 3339 start time (UTC).
    pub start: String,
    /// RFC 3339 end time (UTC).
    pub stop: String,
    /// Titles.
    pub titles: Vec<EpgText>,
    /// Sub-titles.
    pub sub_titles: Vec<EpgText>,
    /// Descriptions.
    pub descs: Vec<EpgText>,
    /// Categories.
    pub categories: Vec<EpgText>,
    /// Age rating.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rating: Option<EpgSystemValue>,
    /// Episode numbers.
    pub episode_nums: Vec<EpgSystemValue>,
}

/// `GET /epg/channels/{id}/now`: what is on air and what follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgNowNext {
    /// Id of the source the channel was found in.
    pub source: String,
    /// Channel id.
    pub channel: String,
    /// RFC 3339 time the answer is for.
    pub at: String,
    /// The programme on air, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub now: Option<EpgProgramme>,
    /// The next programme, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next: Option<EpgProgramme>,
}

/// How the last build of an EPG export went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpgExportState {
    /// Nothing built yet (waiting for the sources).
    Pending,
    /// The last build and file write succeeded.
    Ok,
    /// The last build or file write failed; the last good document is still served.
    Error,
}

/// `GET /epg/exports`: one XMLTV export and its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EpgExportStatus {
    /// Export id.
    pub id: String,
    /// Outcome of the last build.
    pub state: EpgExportState,
    /// Ids of the sources the export reads.
    pub sources: Vec<String>,
    /// Days of programmes in the document.
    pub days: u32,
    /// The file the export writes, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub file: Option<String>,
    /// Whether the file is gzip-compressed.
    pub gzip: bool,
    /// Whether the export is served on the play listeners at `url_xml` and `url_gz`.
    pub http: bool,
    /// Path of the plain document on the play listeners (present with `http`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub url_xml: Option<String>,
    /// Path of the gzip document on the play listeners (present with `http`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub url_gz: Option<String>,
    /// API path of the plain document for logged-in users.
    pub api_xml: String,
    /// RFC 3339 time of the last build.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_build: Option<String>,
    /// RFC 3339 time the content last changed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_change: Option<String>,
    /// RFC 3339 time the file was last written.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_write: Option<String>,
    /// Message of the last failure; absent after a success.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error: Option<String>,
    /// RFC 3339 time of the last failure.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_error_at: Option<String>,
    /// Channels in the document.
    pub channels: u64,
    /// Programmes in the document.
    pub programmes: u64,
    /// Size of the uncompressed document in bytes.
    pub bytes: u64,
    /// Size of the gzip document in bytes.
    pub gz_bytes: u64,
    /// ETag of the document (without quotes).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub etag: Option<String>,
    /// Builds so far.
    pub builds: u64,
    /// File writes so far.
    pub writes: u64,
    /// Notes about the current document: channel id conflicts, sources without data.
    pub warnings: Vec<String>,
}

/// Role of a dashboard user or API token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    /// Everything.
    Admin,
    /// Read access plus stream actions (restart, switch input, close sessions).
    Operator,
    /// Read-only.
    Observer,
    /// Stream delivery only; no API access.
    Stream,
}

/// `POST /auth/login` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    /// User name.
    pub user: String,
    /// Password.
    pub password: String,
    /// The second factor of a user with two-factor authentication: the 6-digit code of the
    /// authenticator app or one of the recovery codes. Without it such a login answers
    /// `401 two_factor_required` (only when the password is right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// "Keep me signed in": the login also gets a remember cookie that brings the browser back
    /// in without the password for `auth.remember_days` after its last use, also after a
    /// restart. Ignored while `auth.remember_days` is 0.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remember: bool,
}

/// `GET /auth/options`: what the login page offers (public).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthOptions {
    /// `auth.remember_days`: how long "Keep me signed in" keeps a login after its last use;
    /// 0 when the option is off.
    pub remember_days: u32,
}

/// One remembered login ("Keep me signed in") of the user, in `GET /auth/devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RememberedDevice {
    /// Id, for `DELETE /auth/devices/{id}`.
    pub id: String,
    /// Browser and system, from the `User-Agent` of the login (for example "Firefox on Linux").
    pub label: String,
    /// When the login was made (Unix milliseconds).
    pub created_ms: u64,
    /// When the browser last came back with it (Unix milliseconds).
    pub last_used_ms: u64,
    /// When it ends unless used before (Unix milliseconds).
    pub expires_ms: u64,
    /// It is the browser that asked.
    pub current: bool,
}

/// `GET /auth/devices`: the remembered logins of the user, most recently used first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RememberedDevices {
    /// The remembered logins.
    pub devices: Vec<RememberedDevice>,
    /// `auth.remember_days` (0: "Keep me signed in" is off).
    pub remember_days: u32,
}

/// `DELETE /auth/devices[/{id}]` and `DELETE /users/{name}/devices`: what was signed out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DevicesRevoked {
    /// The user.
    pub user: String,
    /// How many remembered logins were signed out.
    pub revoked: usize,
}

/// `GET /auth/me` and `POST /auth/login`: who the client is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeInfo {
    /// User (or API token) name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user: Option<String>,
    /// Role.
    pub role: UserRole,
    /// Token to send in `X-CSRF-Token` on mutating requests (session logins only).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub csrf_token: Option<String>,
    /// Whether the config has users (always true once the default account exists).
    pub auth_enabled: bool,
    /// The session must set a new password first (`POST /auth/password`); every other route
    /// answers `403 password_change_required` until then.
    #[serde(default)]
    pub must_change_password: bool,
    /// The session must set up two-factor authentication first (`auth.require_2fa`); every
    /// other route answers `403 two_factor_setup_required` until then.
    #[serde(default)]
    pub two_factor_setup_required: bool,
    /// The logged-in user has two-factor authentication.
    #[serde(default)]
    pub two_factor_enabled: bool,
    /// An account still has the initial password of the first start (`admin` / `gammity`).
    #[serde(default)]
    pub default_password: bool,
}

/// `POST /auth/2fa/setup`: what the authenticator app needs. Nothing is stored before
/// `POST /auth/2fa/confirm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TwoFactorSetupInfo {
    /// The secret in base32, for typing it into the app.
    pub secret: String,
    /// The `otpauth://totp/...` URI (the content of the QR code).
    pub otpauth_uri: String,
    /// The QR code of the URI as an SVG document.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub qr_svg: Option<String>,
    /// Digits of a code.
    pub digits: u32,
    /// Seconds per code.
    pub period_s: u32,
}

/// `POST /auth/2fa/confirm` request body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TwoFactorConfirmRequest {
    /// A current code of the authenticator app.
    pub code: String,
}

/// `POST /auth/2fa/confirm`: two-factor authentication is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TwoFactorConfirmed {
    /// The user name.
    pub name: String,
    /// The new short revision.
    pub revision: String,
    /// The one-time recovery codes, shown only now (the server keeps their hashes).
    pub recovery_codes: Vec<String>,
}

/// `POST /auth/2fa/disable` request body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TwoFactorDisableRequest {
    /// The current password.
    pub password: String,
    /// A current code of the authenticator app, or a recovery code.
    pub code: String,
}

/// A dashboard user as `GET /users` shows it (never the password hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct UserInfo {
    /// User name.
    pub name: String,
    /// Role.
    pub role: gammity_config::model::Role,
    /// Disabled users cannot log in.
    pub enabled: bool,
    /// Client networks the user may log in from; empty means anywhere.
    pub allow: Vec<gammity_config::model::IpRule>,
    /// The user must choose a new password at the next login.
    pub must_change_password: bool,
    /// The user has two-factor authentication (TOTP).
    pub two_factor: bool,
}

/// `POST /users` request body. The password is hashed on the server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateUserRequest {
    /// User name (1 to 128 characters). Left out, the server picks `user-1`, `user-2`, ... (the
    /// first not in use); the answer carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Plain password; hashed with argon2id, never stored.
    pub password: String,
    /// Role.
    pub role: gammity_config::model::Role,
    /// Default `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Networks the user may log in from. Default: anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<gammity_config::model::IpRule>>,
    /// The user must choose a new password at the first login. Default `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub must_change_password: Option<bool>,
}

/// `PUT /users/{name}` request body: every field is optional.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateUserRequest {
    /// New role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<gammity_config::model::Role>,
    /// Enable or disable the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Replace the allowed networks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<gammity_config::model::IpRule>>,
    /// New plain password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Require (or stop requiring) a new password at the next login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub must_change_password: Option<bool>,
}

/// `POST /users/{name}/password` request body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetPasswordRequest {
    /// New plain password.
    pub password: String,
    /// The user must replace it at the next login (a temporary password). Default `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub must_change_password: Option<bool>,
}

/// `POST /auth/password` request body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangePasswordRequest {
    /// The current password.
    pub current_password: String,
    /// The new password.
    pub new_password: String,
}

/// Data of a successful user mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct UserWrite {
    /// The user name.
    pub name: String,
    /// The new short revision.
    pub revision: String,
}

/// One entry of `GET /servers`: another gammity instance of `ui.servers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiServerInfo {
    /// Display name.
    pub name: String,
    /// Base URL of its API (no trailing slash).
    pub url: String,
    /// Whether the config holds an API token for it.
    pub has_token: bool,
    /// The API token, only for callers with the admin role.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub token: Option<String>,
}

/// One server on the "All servers" page (`GET /servers/overview`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServerOverview {
    /// Name from `ui.servers`; `null` for this server.
    pub name: Option<String>,
    /// Base URL; empty for this server.
    pub url: String,
    /// This server.
    pub local: bool,
    /// The server answered.
    pub reachable: bool,
    /// Why it did not answer.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// gammity version.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub version: Option<String>,
    /// Host name.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hostname: Option<String>,
    /// Process uptime in seconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub uptime_s: Option<u64>,
    /// Configured streams.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub streams_total: Option<u32>,
    /// Streams on air.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub streams_onair: Option<u32>,
    /// Streams with an error.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub streams_error: Option<u32>,
    /// Client sessions.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sessions: Option<u32>,
    /// When it was asked, Unix milliseconds.
    pub checked_at_ms: u64,
}

/// Data of a successful stream mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StreamWrite {
    /// The stream id.
    pub id: String,
    /// The new short revision.
    pub revision: String,
}

/// Body of `POST /bulk/{entity}` and `POST /bulk/{entity}/plan`: one action on many entities.
///
/// The revision the change is based on goes in `If-Match` (or a `"revision"` field), as for
/// every config change; the actions on sessions need none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkRequest {
    /// What to do. Streams: `enable`, `disable`, `delete`, `set_tags`, `add_tags`,
    /// `remove_tags`, `set_category`, `edit`, `set_fallback`. Multiplexes and adapters: `enable`, `disable`, `delete`.
    /// Users: `enable`, `disable`, `delete`. Sessions: `disconnect`.
    pub action: String,
    /// The ids (user names for users; session ids may also be sent as numbers). Must not be
    /// empty; an id that does not exist refuses the whole change, except for sessions, where
    /// every id gets its own result.
    #[serde(deserialize_with = "ids_from_strings_or_numbers")]
    pub ids: Vec<String>,
    /// The tags of `set_tags`, `add_tags` and `remove_tags`.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The category of `set_category`; absent, `null` or empty clears it.
    #[serde(default)]
    pub category: Option<String>,
    /// The operations of `edit` (streams), applied to every id in one config change.
    #[serde(default)]
    pub operations: Vec<BulkOp>,
    /// The fallback of `set_fallback` (streams): a picture or video of the media library, or
    /// none.
    #[serde(default)]
    pub fallback: Option<BulkFallback>,
    /// With `edit`: what to do for a stream where a targeted operation finds no input or
    /// output to change (`skip`, the default: reported in the plan; or `error`: refuse the
    /// whole change).
    #[serde(default)]
    pub on_missing: BulkMissing,
}

/// What `edit` does for a stream where a targeted operation matches nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkMissing {
    /// Leave that stream as it is for this operation and report it in the plan.
    #[default]
    Skip,
    /// Refuse the whole change, naming the streams.
    Error,
}

/// What an operation of `edit` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkOpKind {
    /// Sets `path` to `value`.
    Set,
    /// Removes the setting at `path` (back to its default).
    Unset,
    /// Appends the item `value` to `target` (needs `target`).
    Add,
    /// Removes the items of `target` that `match` selects (needs `target` and a `match`).
    Remove,
}

/// Which list of the stream a targeted operation works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkTarget {
    /// `streams[].inputs`.
    Inputs,
    /// `streams[].outputs`.
    Outputs,
}

/// One operation of the `edit` action of `POST /bulk/streams`.
///
/// Without `target` the operation works on the stream (`path` such as `processing.psi.tot`);
/// with `target` it works on every input or output that `match` selects (all of them without
/// `match`), where `path` is relative to the item. String values may hold `{stream.id}`,
/// `{stream.name}`, `{n}` (0-based position in `ids`) and sums such as `{5000+n}`, resolved
/// per stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkOp {
    /// `set`, `unset`, `add` or `remove`.
    pub op: BulkOpKind,
    /// The list the operation works on; absent: the stream itself.
    #[serde(default)]
    pub target: Option<BulkTarget>,
    /// Selects items of `target`: every key must equal the item's value (`{ "type": "udp" }`,
    /// `{ "id": "mc" }`, `{ "type": "dvb" }`).
    #[serde(default, rename = "match")]
    pub matches: Option<serde_json::Map<String, serde_json::Value>>,
    /// Dotted path of the setting (`set`, `unset`). Checked against the config schema.
    #[serde(default)]
    pub path: Option<String>,
    /// The value (`set`) or the item (`add`, with `type` and `id`).
    pub value: Option<serde_json::Value>,
}

/// An operation of a bulk `edit` that did nothing for one stream, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BulkSkip {
    /// The stream.
    pub id: String,
    /// Index of the operation in `operations`.
    pub operation: usize,
    /// Why nothing happened.
    pub message: String,
}

fn ids_from_strings_or_numbers<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    Vec::<serde_json::Value>::deserialize(deserializer)?
        .into_iter()
        .map(|v| match v {
            serde_json::Value::String(s) => Ok(s),
            serde_json::Value::Number(n) if n.is_u64() => Ok(n.to_string()),
            other => Err(D::Error::custom(format!(
                "ids must be strings or whole numbers, got {other}"
            ))),
        })
        .collect()
}

/// Data of a successful bulk change of the config (streams, multiplexes, adapters, users).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BulkWrite {
    /// The action that was applied.
    pub action: String,
    /// The ids it was applied to, each once, in the order given.
    pub ids: Vec<String>,
    /// How many entities that is.
    pub count: usize,
    /// The new short revision.
    pub revision: String,
    /// With `edit`: operations that did nothing for a stream (nothing matched).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<BulkSkip>,
}

/// The outcome for one entity of a bulk action that is not a config change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BulkItemResult {
    /// The id the action was asked for.
    pub id: String,
    /// Whether it worked.
    pub ok: bool,
    /// What went wrong, when it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

/// Data of `POST /bulk/sessions`: one result per session id; the request itself succeeds even
/// when some of them do not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BulkSessionsResult {
    /// The action (`disconnect`).
    pub action: String,
    /// The outcome per id, in the order given.
    pub results: Vec<BulkItemResult>,
    /// How many worked.
    pub done: usize,
    /// How many did not.
    pub failed: usize,
}

/// Data of a successful `PUT /config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct WriteResult {
    /// The new short revision.
    pub revision: String,
    /// Secrets the server generated because the body left them out (a new link peer
    /// without `key`, a new cluster section without `secret`): shown in this
    /// answer only, never again by a GET.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated: Vec<GeneratedSecret>,
}

/// A secret the server generated for a write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct GeneratedSecret {
    /// Config path, for example `link.peers[2].key`.
    pub path: String,
    /// The value.
    pub secret: String,
}

/// One problem found in a config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ConfigIssue {
    /// Config path, for example `streams[2].outputs[0].port`.
    pub path: String,
    /// What is wrong.
    pub message: String,
    /// Line in the file, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Column in the file, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

/// Result of `POST /config/validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ValidationResult {
    /// True when the config could be applied.
    pub valid: bool,
    /// Errors (empty when valid), with config paths.
    pub problems: Vec<ConfigIssue>,
    /// Warnings.
    pub warnings: Vec<ConfigIssue>,
}

// -- Change plans ----------------------------------------------------------------------------

/// How far a config change reaches, from nothing to a process restart. Ordered: the top-level
/// severity of a plan is the largest of its items.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PlanSeverity {
    /// Nothing changes.
    None,
    /// Only settings that apply live change (names, tags, access policy of one stream,
    /// logging, ...); nothing restarts, reconnects or is interrupted.
    Meta,
    /// Only the edited stream(s), multiplex(es) or adapter(s) restart or reconcile their
    /// outputs; no other channel is touched.
    Local,
    /// Other channels are touched too: streams on a retuned adapter, the services of a
    /// restarted multiplex, streams that use a reconnected softcam or CA system, multiplexes
    /// fed by a restarted stream, ...
    Wide,
    /// Everything is touched: every stream restarts, the HTTP listeners are rebound, or the
    /// default access policy of every stream changes.
    Global,
    /// Part of the change only takes effect after the process is restarted.
    ProcessRestart,
}

/// What a plan item is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemKind {
    /// A stream (`streams[]`).
    Stream,
    /// A multiplex (`multiplexes[]`).
    Multiplex,
    /// One service of a multiplex; the id is `<multiplex>/<service_id>`.
    Service,
    /// A DVB adapter (`adapters[]`).
    Adapter,
    /// A global section (`settings`, `http`, `auth`, `softcam`, `cas`, ...).
    Section,
}

/// One thing a config change does at runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanItem {
    /// What it is about.
    pub kind: PlanItemKind,
    /// The id of the stream, multiplex, adapter or `<multiplex>/<service_id>`, or the section
    /// name.
    pub id: String,
    /// The action of the config diff: for streams `update_meta`, `reconcile_outputs`,
    /// `restart`, `add`, `remove`, `rename` (a new id, see `POST /streams/{id}/rename`) or
    /// `restart_transcoder` (a stream that is transcoded inline whose transcoder worker alone
    /// restarts); for
    /// multiplexes `update_meta`, `reconcile_outputs`,
    /// `update_live`, `restart`, `added` or `removed`; for services `added`, `removed`,
    /// `replaced` or `updated_si`; for adapters `added`, `removed`, `live`, `retune` or
    /// `restart`; for sections `live`, `rebind_listeners`, `restart_streams`,
    /// `process_restart_required`, `reconnect_cam`, `reconnect_cas`, `restart_rtmp_server`,
    /// `restart_rtsp_server` or `restart_webrtc_server`.
    pub action: String,
    /// How far this item reaches.
    pub severity: PlanSeverity,
    /// What happens, in plain English for operators.
    pub description: String,
    /// Whether viewers or receivers of some output see a gap or are disconnected.
    pub interrupts: bool,
    /// Other streams (not the item itself) that this item touches.
    pub affected_streams: Vec<String>,
    /// Multiplexes (not the item itself) that this item touches.
    pub affected_multiplexes: Vec<String>,
    /// The changed config fields, as paths such as `streams[a].outputs[u]` or
    /// `settings.flush_ms`.
    pub fields: Vec<String>,
}

/// What a config change does at runtime: answer of the `.../plan` routes (a dry run, nothing
/// is written) and `plan` of every successful config write (what was applied).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChangePlan {
    /// The short revision the plan was computed against (for a write: the revision before it).
    pub base_revision: String,
    /// The largest severity of the items (`none` without items).
    pub severity: PlanSeverity,
    /// One plain English sentence for the confirm dialog.
    pub summary: String,
    /// What happens, most severe first.
    pub items: Vec<PlanItem>,
    /// Validation of the changed config, like `POST /config/validate`. When it is not valid
    /// there are no items and nothing could be applied.
    pub validation: ValidationResult,
    /// What the change means for the shared config of the cluster; absent on a
    /// node that shares no config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<PlanCluster>,
    /// Bulk `edit` only: operations that did nothing for a stream (nothing matched).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<BulkSkip>,
}

/// What a change means for the shared config of the cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanCluster {
    /// The change touches shared config.
    pub shared: bool,
    /// Where it takes effect: `cluster` (the controller distributes it to every node that
    /// shares the parts) or `local` (this node only).
    pub scope: String,
    /// Refused on this node: shared config is changed on the controller.
    pub not_controller: bool,
    /// The controller this node knows, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
}

/// Result of `POST /custom-tables/preview`: the table as gammity sends it (version 0; the
/// carousel moves it on when the content changes).
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct CustomTablePreview {
    /// `table_id` of the sections.
    pub table_id: u8,
    /// Readable name of the table (`SDT actual`, `BAT`, ...).
    pub table_name: String,
    /// `table_id_extension` (long sections).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension: Option<u16>,
    /// The PID it goes out on (the standard PID when none is given; empty when the table
    /// type has none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    /// The repetition interval in milliseconds (the default of the table type when none is
    /// given).
    pub interval_ms: u32,
    /// Bitrate of the table at that interval, in bit/s.
    pub bitrate_bps: u64,
    /// A TDT or TOT whose time is the clock of the server.
    pub live_time: bool,
    /// The sections decoded into the JSON model (absent when they do not decode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoded: Option<gammity_config::model::TableDef>,
    /// Every section: numbering, size, CRC and the bytes in hexadecimal.
    pub sections: Vec<gammity_config::custom_table::DecodedSection>,
}

/// Result of `POST /custom-tables/import/tsduck`. Nothing is saved.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct CustomTableImport {
    /// One custom table per table of the file.
    pub tables: Vec<gammity_config::model::CustomTable>,
    /// What was left out (unknown descriptors and tables).
    pub warnings: Vec<String>,
}

/// Result of `POST /import/{platform}`. Nothing is saved.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ImportResponse {
    /// The source platform (`astra`).
    pub platform: String,
    /// The converted config (canonical form). It validates on its own; its secrets are the
    /// ones of the uploaded file, as plain text.
    pub config: serde_json::Value,
    /// What was converted approximately, left out or not understood.
    pub report: Vec<gammity_import::ReportItem>,
    /// With `?merge=`: the running config combined with the import, ready for `PUT /config`.
    /// The running config's secrets are `***` (they are kept on save).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged: Option<serde_json::Value>,
    /// With `?merge=`: errors of the combined config (empty when it can be saved).
    pub merge_problems: Vec<ConfigIssue>,
    /// With `?merge=`: warnings of the combined config.
    pub merge_warnings: Vec<ConfigIssue>,
}

// -- DVB adapters ----------------------------------------------------------------------------

/// State of a DVB adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdapterRunState {
    /// Disabled in the config.
    Disabled,
    /// The device is not there (or was lost).
    NoDevice,
    /// Opening, running the DiSEqC sequence or waiting for lock.
    Tuning,
    /// Locked on the transponder.
    Locked,
    /// No lock: the lock timeout passed, or lock was lost.
    NoLock,
    /// A scan has the adapter.
    Scanning,
    /// The device cannot be used (permission, unsupported platform, repeated ioctl errors).
    Error,
}

/// How the demux of an adapter filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdapterFilterMode {
    /// Nothing is filtered (the device is closed).
    None,
    /// One hardware filter per PID.
    Pids,
    /// The whole transport stream.
    WholeTs,
}

/// The signal of a frontend at the last reading. A value the driver does not report is `null`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterSignal {
    /// The frontend has lock.
    pub lock: bool,
    /// The status bits that are set (`signal`, `carrier`, `viterbi`, `sync`, `lock`).
    pub bits: Vec<String>,
    /// Signal strength in dBm.
    pub signal_dbm: Option<f64>,
    /// Signal strength in percent.
    pub signal_pct: Option<f64>,
    /// Signal-to-noise ratio in dB.
    pub snr_db: Option<f64>,
    /// Signal-to-noise ratio in percent.
    pub snr_pct: Option<f64>,
    /// Bit error rate over the last interval.
    pub ber: Option<f64>,
    /// Uncorrected blocks in the last interval.
    pub unc: Option<u64>,
    /// Uncorrected blocks since the adapter started (over retunes).
    pub unc_total: Option<u64>,
}

/// The status of one adapter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterStatusInfo {
    /// The state.
    pub state: AdapterRunState,
    /// When the state was entered, in milliseconds since the Unix epoch.
    pub since_ms: u64,
    /// Why, for `error`, `no_device` and `no_lock`.
    pub error: Option<String>,
    /// The signal at the last reading; `null` while the device is closed.
    pub signal: Option<AdapterSignal>,
    /// Bitrate read from the device over the last second.
    pub bitrate_bps: u64,
    /// How the demux filters.
    pub filter_mode: AdapterFilterMode,
    /// The number of demux filters.
    pub filter_count: u32,
    /// Sources attached to the adapter (all streams of an adapter share one source).
    pub subscribers: u64,
    /// Retunes since the adapter started (the first tune after opening is not one).
    pub retunes: u64,
    /// Restarts (everything closed and opened again).
    pub restarts: u64,
    /// Times the kernel buffer of the device overflowed.
    pub dvr_overflows: u64,
    /// The CI module, for adapters with an enabled `ci` section and `ci` adapters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<AdapterCi>,
    /// The T2-MI decapsulation, for adapters with a `t2mi` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2miInfo>,
    /// The Unicable setup, for adapters behind a Unicable LNB or multiswitch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unicable: Option<AdapterUnicable>,
}

/// What an adapter behind a Unicable LNB or multiswitch is doing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterUnicable {
    /// 1 (EN 50494) or 2 (EN 50607).
    pub version: u8,
    /// The user band (SCR) number, from 1.
    pub scr: u8,
    /// The user band frequency in MHz, where the frontend tunes.
    pub user_band_mhz: f64,
    /// The last channel change command sent, as hex bytes; `null` before the first one.
    pub last_command: Option<String>,
}

/// The state of a CI slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiSlotState {
    /// No module in the slot.
    NoModule,
    /// The slot is reset or the module starts up.
    Resetting,
    /// Transport connection and sessions are being set up.
    Initialising,
    /// The module takes `ca_pmt`.
    Ready,
    /// The CA device cannot be used.
    Error,
}

/// What happens to one program in the CI module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiProgramStateInfo {
    /// Waiting for the module, the PMT or `ca_delay_s`.
    Waiting,
    /// Sent to the module with `ok_descrambling`.
    Descrambling,
    /// Beyond `max_services`: not sent.
    CiLimit,
}

/// One program a `ci` input wants descrambled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterCiProgram {
    /// `program_number`.
    pub pnr: u16,
    /// What happens to it.
    pub state: CiProgramStateInfo,
}

/// The CI module of an adapter (DVB-CI). Only names, ids and counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterCi {
    /// The slot state.
    pub state: CiSlotState,
    /// Why, for `error` (or the last problem).
    pub error: Option<String>,
    /// The application name the module reports.
    pub module: Option<String>,
    /// `application_manufacturer` of the module.
    pub manufacturer: Option<u16>,
    /// `manufacturer_code` of the module.
    pub manufacturer_code: Option<u16>,
    /// The CA system ids the module reports, as four hex digits.
    pub caids: Vec<String>,
    /// The programs that streams want descrambled by this module.
    pub programs: Vec<AdapterCiProgram>,
    /// Slot resets (module reset, removal, timeouts).
    pub resets: u64,
    /// `ca_pmt` objects sent.
    pub ca_pmts: u64,
    /// Date-time answers sent.
    pub date_times: u64,
    /// MMI menus and messages that were closed.
    pub mmi_closed: u64,
}

/// One adapter in a list: what the config says plus the status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterRow {
    /// Adapter id.
    pub id: String,
    /// Display name.
    pub name: Option<String>,
    /// Enabled in the config.
    pub enabled: bool,
    /// The delivery system of the tuning (`dvbs`, `dvbs2`, `dvbt`, `dvbt2`, `dvbc`).
    pub system: String,
    /// A short description of the transponder, for example `11778 V 27500`.
    pub tune: String,
    /// The adapter number of the device (0 for a `satip` adapter).
    pub adapter: u32,
    /// The frontend number of the device (0 for a `satip` adapter).
    pub frontend: u32,
    /// The backend: `linux`, `ci` or `satip`.
    pub kind: String,
    /// The SAT>IP server of a `satip` adapter as `host:port`; no passwords.
    pub server: Option<String>,
    /// The status.
    pub status: AdapterStatusInfo,
}

/// One event of an adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterEventInfo {
    /// Counts events of all adapters since the server started.
    pub seq: u64,
    /// The adapter id.
    pub adapter: String,
    /// `lock`, `lock_lost`, `retune`, `restart`, `device_lost` or `filter_fallback`.
    pub kind: String,
    /// Why, when there is a reason.
    pub reason: Option<String>,
    /// When, in milliseconds since the Unix epoch.
    pub time_ms: u64,
}

/// One second of an adapter: the signal and the bitrate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterSample {
    /// When, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    /// The frontend had lock.
    pub lock: bool,
    /// SNR in dB.
    pub snr_db: Option<f64>,
    /// SNR in percent.
    pub snr_pct: Option<f64>,
    /// Signal strength in dBm.
    pub signal_dbm: Option<f64>,
    /// Signal strength in percent.
    pub signal_pct: Option<f64>,
    /// Bit error rate.
    pub ber: Option<f64>,
    /// Uncorrected blocks in the interval.
    pub unc: Option<u64>,
    /// Bitrate read from the device.
    pub bitrate_bps: u64,
}

/// Samples of the last five minutes, one per second.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterHistory {
    /// Seconds between samples.
    pub interval_s: u32,
    /// The samples are the whole ring (REST, and the first `adapter.detail` after
    /// subscribing). When false they are only the samples since the previous message: append
    /// them.
    pub full: bool,
    /// The samples, oldest first.
    pub samples: Vec<AdapterSample>,
}

/// The demux filters that are applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterFilters {
    /// How the demux filters.
    pub mode: AdapterFilterMode,
    /// The PIDs that are filtered; empty for the whole transport stream.
    pub pids: Vec<u16>,
}

/// An elementary stream of a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterEs {
    /// The PID.
    pub pid: u16,
    /// `stream_type` of the PMT.
    pub stream_type: u8,
    /// What it carries.
    pub kind: PidKind,
}

/// One service of the transponder an adapter is tuned to. Names come from the air: show them
/// as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterService {
    /// `program_number`.
    pub pnr: u16,
    /// The PMT PID.
    pub pmt_pid: u16,
    /// Service name from the SDT.
    pub name: Option<String>,
    /// Provider name from the SDT.
    pub provider: Option<String>,
    /// `service_type` from the SDT.
    pub service_type: Option<u8>,
    /// The service is scrambled.
    pub scrambled: bool,
    /// CA system ids of its PMT.
    pub ca_system_ids: Vec<u16>,
    /// The PCR PID, once the PMT was seen.
    pub pcr_pid: Option<u16>,
    /// The elementary streams, once the PMT was seen.
    pub streams: Vec<AdapterEs>,
}

/// What is known about the transponder an adapter is tuned to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterServicesInfo {
    /// `transport_stream_id` from the PAT.
    pub transport_stream_id: Option<u16>,
    /// `original_network_id` from the SDT.
    pub original_network_id: Option<u16>,
    /// The services, by program number.
    pub services: Vec<AdapterService>,
}

/// A stream input that reads from an adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterUser {
    /// Stream id.
    pub stream: String,
    /// Input id.
    pub input: String,
    /// The program the input selects, or `null` for the whole transponder.
    pub pnr: Option<u16>,
}

/// Everything about one adapter (`GET /adapters/{id}` and the `adapter.detail` message).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterDetail {
    /// The row of the adapter.
    #[serde(flatten)]
    pub row: AdapterRow,
    /// The configuration of the adapter, as in the config file.
    pub config: serde_json::Value,
    /// The demux filters that are applied.
    pub filters: AdapterFilters,
    /// The services of the transponder.
    pub services: AdapterServicesInfo,
    /// The stream inputs that read from the adapter.
    pub streams: Vec<AdapterUser>,
    /// Signal, SNR and bitrate of the last five minutes.
    pub history: AdapterHistory,
    /// Recent events, oldest first: the backlog in REST and in the first `adapter.detail`
    /// after subscribing. Later messages carry none; events arrive as `adapter.event`.
    pub events: Vec<AdapterEventInfo>,
}

/// A frontend found on this machine (`GET /adapters/devices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterDevice {
    /// The adapter number (`/dev/dvb/adapterN`).
    pub adapter: u32,
    /// The frontend number.
    pub frontend: u32,
    /// The name the driver reports.
    pub name: String,
    /// The delivery systems it supports.
    pub systems: Vec<String>,
    /// Lowest frequency in kHz (satellite: the intermediate frequency).
    pub frequency_min_khz: u64,
    /// Highest frequency in kHz.
    pub frequency_max_khz: u64,
    /// A stable sysfs path of the card, when known.
    pub device_path: Option<String>,
    /// The device nodes can be opened by this process.
    pub accessible: bool,
    /// Why not, when `accessible` is false.
    pub access_error: Option<String>,
    /// The id of the adapter that uses this frontend.
    pub used_by: Option<String>,
    /// Further adapters whose settings name this frontend too: a conflict (only one can have
    /// it; the others report it as in use).
    #[serde(default)]
    pub also_wanted_by: Vec<String>,
    /// Which adapter of its card this is, counted from 0 in adapter-number order: the
    /// `device_index` that goes with `device_path`.
    #[serde(default)]
    pub device_index: Option<u32>,
    /// How many adapters the card has; more than one is a multi-tuner card.
    #[serde(default = "one")]
    pub card_adapters: u32,
    /// Other processes that hold the frontend open (`name (pid)`), as far as visible.
    #[serde(default)]
    pub held_by: Vec<String>,
    /// The last driver error of the frontend since gammity started (a failed open, tune or
    /// status read).
    #[serde(default)]
    pub last_error: Option<String>,
    /// When that was, in ms since the Unix epoch.
    #[serde(default)]
    pub last_error_ms: Option<u64>,
}

fn one() -> u32 {
    1
}

/// All adapters; sent after subscribing to `adapters` and after a resync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdaptersSnapshot {
    /// Every configured adapter.
    pub adapters: Vec<AdapterRow>,
}

/// Changed adapters, once per second while something changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdaptersUpdate {
    /// Adapters whose row changed, or that are new.
    pub changed: Vec<AdapterRow>,
    /// Ids of adapters that are gone.
    pub removed: Vec<String>,
}

/// Data of a successful adapter mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct AdapterWrite {
    /// The adapter id.
    pub id: String,
    /// The new short revision.
    pub revision: String,
}

// -- DVB scans -------------------------------------------------------------------------------

/// What a scan does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanModeName {
    /// The tuned transponder only, without a retune; never interrupts streams.
    #[default]
    Current,
    /// The configured transponder and every transponder its NIT (actual and other) points
    /// at. Interrupts streams.
    Nit,
    /// The given tunings and/or a frequency band. Interrupts streams.
    List,
}

/// A frequency band stepped through (terrestrial and cable), with the adapter's tuning as the
/// template for everything but the frequency.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanBand {
    /// First frequency in MHz.
    pub from_mhz: f64,
    /// Last frequency in MHz.
    pub to_mhz: f64,
    /// Step in MHz.
    pub step_mhz: f64,
}

fn default_scan_timeout() -> u32 {
    gammity_dvb::scan::DEFAULT_TIMEOUT_S
}

/// Body of `POST /adapters/{id}/scan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanRequestBody {
    /// The mode (default `current`).
    #[serde(default)]
    pub mode: ScanModeName,
    /// `list`: the tunings to visit (the shape of `adapters[].tune`).
    #[serde(default)]
    pub transponders: Vec<gammity_config::model::Tune>,
    /// `list`: a band to step through (terrestrial and cable).
    #[serde(default)]
    pub band: Option<ScanBand>,
    /// Allow `nit` and `list` while streams read from the adapter (they lose their input
    /// for the duration). Without it such a scan is refused with `409 adapter_in_use`.
    #[serde(default)]
    pub interrupt: bool,
    /// Seconds to wait for the tables of one transponder (default 15, at most 300).
    #[serde(default = "default_scan_timeout")]
    pub timeout_s: u32,
}

/// Answer to `POST /adapters/{id}/scan` (`202 Accepted`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScanStarted {
    /// The id of the scan.
    pub scan_id: u64,
}

/// Where a scan is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanStateName {
    /// Running.
    Running,
    /// Every transponder was visited.
    Completed,
    /// Cancelled (or the adapter stopped).
    Cancelled,
    /// Could not run (see `error`).
    Failed,
}

/// Why a transponder is in a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanOrigin {
    /// The adapter's configured transponder.
    Configured,
    /// Announced in a NIT.
    Nit,
    /// From the request.
    List,
}

/// One service found by a scan. Names come from the air: show them as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScanServiceInfo {
    /// `program_number` / `service_id` (the `pnr` of a `dvb` input).
    pub pnr: u16,
    /// The PMT PID.
    pub pmt_pid: u16,
    /// Service name (SDT).
    pub name: Option<String>,
    /// Provider name (SDT).
    pub provider: Option<String>,
    /// `service_type` (SDT): 1 TV, 2 radio, 0x19 HD TV, ...
    pub service_type: Option<u8>,
    /// Scrambled: `free_CA_mode` or CA descriptors in the PMT.
    pub scrambled: bool,
    /// CA system ids of the PMT.
    pub ca_system_ids: Vec<u16>,
    /// Logical channel number (NIT), if announced.
    pub lcn: Option<u16>,
    /// Video streams.
    pub video: u32,
    /// Audio streams.
    pub audio: u32,
}

/// One transponder visited by a scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScanTransponderInfo {
    /// The tuning (the shape of `adapters[].tune`).
    pub tune: gammity_config::model::Tune,
    /// Short description, e.g. `11778 V 27500` or `474 MHz`.
    pub summary: String,
    /// Why it was visited.
    pub origin: ScanOrigin,
    /// It is the adapter's configured transponder.
    pub configured: bool,
    /// The frontend locked.
    pub locked: bool,
    /// PAT, every PMT, SDT actual and NIT actual were complete in time.
    pub complete: bool,
    /// Why nothing (or not everything) was found.
    pub error: Option<String>,
    /// The signal at lock.
    pub signal: Option<AdapterSignal>,
    /// `transport_stream_id`.
    pub transport_stream_id: Option<u16>,
    /// `original_network_id`.
    pub original_network_id: Option<u16>,
    /// `network_id` of the NIT actual.
    pub network_id: Option<u16>,
    /// Network name of the NIT actual.
    pub network_name: Option<String>,
    /// The services, by program number.
    pub services: Vec<ScanServiceInfo>,
}

/// A transponder a NIT announces, listed by a `current` scan without visiting it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnnouncedTransponderInfo {
    /// The tuning from the delivery system descriptor (the shape of `adapters[].tune`:
    /// frequency, symbol rate, modulation, polarization, FEC, ...).
    pub tune: gammity_config::model::Tune,
    /// Short description, e.g. `11778 V 27500` or `474 MHz`.
    pub summary: String,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `network_id` of the NIT that announces it.
    pub network_id: u16,
    /// Network name of that NIT.
    pub network_name: Option<String>,
    /// Announced by a NIT actual (`false`: by a NIT other).
    pub actual: bool,
    /// The adapter whose configured tuning is this transponder (this one included), if any.
    pub in_use_by: Option<String>,
}

/// A scan as it runs, and its result (`GET /adapters/{id}/scan`, `adapter.scan`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterScan {
    /// The id of the scan.
    pub scan_id: u64,
    /// The adapter.
    pub adapter: String,
    /// The mode.
    pub mode: ScanModeName,
    /// Where it is.
    pub state: ScanStateName,
    /// Start, milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// End, milliseconds since the Unix epoch.
    pub finished_ms: Option<u64>,
    /// The transponder being visited, counting from 1.
    pub current: u32,
    /// The transponders known so far (visited and queued).
    pub total: u32,
    /// The tuning being visited.
    pub transponder: Option<gammity_config::model::Tune>,
    /// Services found so far.
    pub services_found: u32,
    /// The transponders visited, in order.
    pub transponders: Vec<ScanTransponderInfo>,
    /// `current` mode: the transponders the NITs of the tuned transponder announce (actual and
    /// other), listed without retuning. Empty in the other modes.
    #[serde(default)]
    pub announced: Vec<AnnouncedTransponderInfo>,
    /// Why the scan failed.
    pub error: Option<String>,
}

/// Body of `POST /adapters/{id}/scan/streams`: stream configs for services of the last scan.
/// Without `write` nothing is changed (a preview); with it the streams are added in one
/// config change (revision required, like every mutation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanStreamsRequest {
    /// Id of a saved scan (`GET /scans`) to make the streams from, instead of the last scan of
    /// the adapter. Which transponder is the configured one is judged by the adapter's tuning
    /// now, not by the one at the time of the scan.
    #[serde(default)]
    pub scan: Option<String>,
    /// Index of the transponder in the scan result (default: the configured one).
    #[serde(default)]
    pub transponder: Option<u32>,
    /// Program numbers to make streams for (default: every service of the transponder).
    #[serde(default)]
    pub services: Option<Vec<u16>>,
    /// Required (true) for a transponder other than the configured one: the adapter is
    /// retuned to it in the same change.
    #[serde(default)]
    pub apply_tune: bool,
    /// Put before every generated stream id.
    #[serde(default)]
    pub id_prefix: String,
    /// Output templates for every stream. Strings may hold `{id}`, `{pnr}`, `{name}` and
    /// `{index}` (0, 1, ... in the order of the streams).
    #[serde(default)]
    pub outputs: Vec<serde_json::Value>,
    /// Added to every `port` of the output templates per stream (0: the same port).
    #[serde(default)]
    pub port_step: u16,
    /// Write the streams (default false: preview).
    #[serde(default)]
    pub write: bool,
}

/// Answer of `POST /adapters/{id}/scan/streams`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScanStreamsResult {
    /// The stream configs (written, or what would be written).
    pub streams: Vec<serde_json::Value>,
    /// The tuning the adapter gets (with `apply_tune`), else `null`.
    pub adapter_tune: Option<gammity_config::model::Tune>,
    /// Whether the streams were written.
    pub written: bool,
}

/// What the list of saved scans (`GET /scans`) says about one scan; the whole result is
/// `GET /scans/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavedScanMeta {
    /// The id (the name of the file below `<data_dir>/scans`, without `.json`): the adapter id
    /// and the UTC time the scan ended, e.g. `tuner1-20261203T101500Z`.
    pub id: String,
    /// The adapter that was scanned.
    pub adapter: String,
    /// The display name of the adapter when it was scanned.
    pub adapter_name: Option<String>,
    /// The device: `/dev/dvb/adapter0/frontend0`, `satip host:port` or `ci`.
    pub device: String,
    /// The delivery system of the first transponder that held services (`dvbs`, `dvbs2`,
    /// `dvbt`, `dvbt2`, `dvbc`); empty for none.
    pub delivery_system: String,
    /// The mode of the scan.
    pub mode: ScanModeName,
    /// How the scan ended.
    pub state: ScanStateName,
    /// Lowest frequency visited, in MHz.
    pub frequency_min_mhz: Option<f64>,
    /// Highest frequency visited, in MHz.
    pub frequency_max_mhz: Option<f64>,
    /// Start, milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// End, milliseconds since the Unix epoch.
    pub finished_ms: u64,
    /// Transponders visited.
    pub transponders: u32,
    /// Transponders that held at least one service.
    pub transponders_with_services: u32,
    /// Services found.
    pub services: u32,
}

/// A saved scan: its metadata and the whole result (`GET /scans/{id}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavedScan {
    /// What the list shows.
    pub meta: SavedScanMeta,
    /// The result, as `GET /adapters/{id}/scan` answered when the scan ended.
    pub scan: AdapterScan,
}

/// All API types in one struct, only to bundle their schemas ([`api_schema`]).
#[derive(Debug, Serialize, JsonSchema)]
#[allow(dead_code)]
struct ApiTypes {
    stream_row: StreamRow,
    stream_status: StreamStatus,
    psi: PsiResponse,
    pids: PidsResponse,
    tr101290: Tr101290Response,
    pid_select: PidSelectResponse,
    stream_media: StreamMedia,
    stream_quality: StreamQualityReport,
    session: SessionInfo,
    signed_backends: Vec<SignedBackendInfo>,
    signed_backend_write: SignedBackendWrite,
    signing_key_secret: SigningKeySecret,
    signed_token: SignedToken,
    create_signed_backend: CreateSignedBackend,
    rotate_signing_key: RotateSigningKey,
    sign_token_request: SignTokenRequest,
    revoke_token: RevokeToken,
    system: SystemInfo,
    optimize_report: crate::optimize::Report,
    update_status: UpdateStatus,
    system_update_request: SystemUpdateRequest,
    system_update_accepted: SystemUpdateAccepted,
    log_line: LogLine,
    config_view: ConfigView,
    config_status: ConfigStatus,
    reload: ReloadResponse,
    changed_defaults: ChangedDefaultsView,
    error: ApiError,
    history: HistoryResponse,
    server_message: ServerMessage,
    client_message: ClientMessage,
    epg_source: EpgSourceStatus,
    epg_channel: EpgChannelInfo,
    epg_now_next: EpgNowNext,
    epg_export: EpgExportStatus,
    select_input: SelectInputRequest,
    login_request: LoginRequest,
    auth_options: AuthOptions,
    remembered_devices: RememberedDevices,
    devices_revoked: DevicesRevoked,
    me: MeInfo,
    user_info: UserInfo,
    create_user: CreateUserRequest,
    update_user: UpdateUserRequest,
    set_password: SetPasswordRequest,
    change_password: ChangePasswordRequest,
    two_factor_setup: TwoFactorSetupInfo,
    two_factor_confirm: TwoFactorConfirmRequest,
    two_factor_confirmed: TwoFactorConfirmed,
    two_factor_disable: TwoFactorDisableRequest,
    user_write: UserWrite,
    stream_write: StreamWrite,
    bulk_request: BulkRequest,
    bulk_write: BulkWrite,
    bulk_fallback: BulkFallback,
    media_library: MediaLibrary,
    packet_capture: PacketCapture,
    packet_capture_start: PacketCaptureStart,
    packet_capture_list: PacketCaptureList,
    media_file: MediaFile,
    media_uploaded: MediaUploaded,
    media_rename: MediaRename,
    media_deleted: MediaDeleted,
    media_variant_create: MediaVariantCreate,
    bulk_op: BulkOp,
    bulk_skip: BulkSkip,
    bulk_sessions: BulkSessionsResult,
    adapter_row: AdapterRow,
    adapter_detail: AdapterDetail,
    adapter_services: AdapterServicesInfo,
    adapter_device: AdapterDevice,
    adapter_write: AdapterWrite,
    scan_request: ScanRequestBody,
    scan_started: ScanStarted,
    adapter_scan: AdapterScan,
    saved_scan: SavedScan,
    saved_scan_meta: SavedScanMeta,
    scan_streams_request: ScanStreamsRequest,
    scan_streams_result: ScanStreamsResult,
    mux_row: MuxRow,
    mux_status: MuxStatus,
    mux_psi: MuxPsiResponse,
    mux_pids: MuxPidsResponse,
    mux_write: MuxWrite,
    write_result: WriteResult,
    validation: ValidationResult,
    change_plan: ChangePlan,
    import: ImportResponse,
    custom_table_preview: CustomTablePreview,
    custom_table_import: CustomTableImport,
    softcam: SoftcamInfo,
    cas_snapshot: CasSnapshot,
    ui_server: UiServerInfo,
    server_overview: ServerOverview,
    cas_system: CasSystemInfo,
    scramble_info: ScrambleInfo,
    session_records: SessionRecords,
    audit_records: AuditRecords,
    config_versions: ConfigVersions,
    config_version_content: ConfigVersionContent,
    config_version_diff: ConfigVersionDiff,
    session_summary: SessionSummary,
    geoip_status: GeoIpStatus,
    scte35_insert: Scte35InsertRequest,
    scte35_insert_result: Scte35InsertResult,
    scte35: Scte35Response,
    rtmp: RtmpOverview,
    srt_shared: SrtSharedOverview,
    dvr_overview: DvrOverview,
    stream_dvr: StreamDvrInfo,
    dvr_deleted: DvrDeleted,
    dvr_urls_request: DvrUrlsRequest,
    dvr_urls: DvrUrls,
    dvr_programmes: DvrProgrammes,
    monitoring_status: MonitoringStatus,
    exporter_test: ExporterTestResult,
    hooks_status: HooksStatus,
    hook_test: HookTestResponse,
    provisioning_overview: ProvisioningOverview,
    provisioning_proposal: ProvisioningProposal,
    provisioning_apply_request: ProvisioningApplyRequest,
    provisioning_apply_result: ProvisioningApplyResult,
    drm_providers: DrmProviders,
    drm_provider_test_request: DrmProviderTestRequest,
    drm_provider_test: DrmProviderTestResult,
    test_response: TestResponse,
    probe_response: ProbeResponse,
    stream_ecm: StreamEcm,
    multicast_suggestion: MulticastSuggestion,
    net_interfaces: NetInterfaces,
    transcoding_capabilities: TranscodingCapabilities,
    transcode_profiles: TranscodeProfilesView,
    effective_transcode: EffectiveTranscode,
    capture_devices: gammity_transcode::capture::discovery::CaptureDevices,
    cluster: ClusterOverview,
    cluster_live: ClusterLive,
    cluster_jobs: ClusterJobs,
    cluster_align: ClusterAlign,
    stream_align_set: StreamAlignSet,
    align_retarget_request: AlignRetargetRequest,
    align_retarget_result: AlignRetargetResult,
    cluster_balancer: ClusterBalancer,
    cluster_moves: ClusterMoves,
    cluster_standby: StandbyView,
    cluster_streams: ClusterStreams,
    link: LinkOverview,
    nodes: NodesOverview,
    node_detail: NodeDetail,
    nodes_convert: NodesConvertResult,
    link_descriptor: LinkDescriptor,
    link_catalogue: LinkCataloguePage,
    link_watch: LinkWatchAnswer,
    link_upstream_catalogue: LinkUpstreamCatalogue,
    source_catalogue: SourceCatalogue,
}

/// `GET /transcoding/capabilities`: the cached probe plus the live GPU table.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TranscodingCapabilities {
    /// What the probe found.
    #[serde(flatten)]
    pub capabilities: gammity_transcode::Capabilities,
    /// Every GPU with its limits, the sessions gammity reserved on it, the measured use and
    /// whether it is degraded (empty without GPUs or without a transcoder manager).
    pub gpus: Vec<gammity_transcode::GpuStatus>,
    /// Whether the separate-streams model (`transcoders[]`) is offered next to transcoding a
    /// stream itself.
    pub separate_streams: SeparateStreamsInfo,
}

/// The JSON schema of all API types (REST data and WebSocket messages).
#[must_use]
pub fn api_schema() -> serde_json::Value {
    let mut value = serde_json::to_value(schemars::schema_for!(ApiTypes)).unwrap_or_default();
    if let Some(obj) = value.as_object_mut() {
        obj.insert("title".to_owned(), "gammity API".into());
    }
    // Keys in a fixed order, however the generator built the objects.
    gammity_config::document::sort_keys(&mut value);
    value
}

/// [`api_schema`] as pretty-printed text with a trailing newline (the content of
/// `schema/gammity-api.schema.json`).
#[must_use]
pub fn api_schema_pretty() -> String {
    let mut text = serde_json::to_string_pretty(&api_schema()).unwrap_or_default();
    text.push('\n');
    text
}

/// Overall picture and audio quality of a stream, most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QualityState {
    /// Monitoring cannot run (no ffmpeg, no data, nothing to check, ffmpeg failing).
    Unavailable,
    /// The picture is black.
    Black,
    /// The picture is frozen.
    Frozen,
    /// An audio track is silent.
    Silent,
    /// An audio track is louder than the target range.
    Loud,
    /// An audio track is quieter than the target range.
    Quiet,
    /// Nothing wrong.
    Ok,
}

/// The quality of a stream in the stream table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QualityBadge {
    /// Overall state.
    pub state: QualityState,
    /// Since when (Unix milliseconds) the state holds, for every state but `ok` and
    /// `unavailable`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub since_ms: Option<u64>,
}

/// Incidents per kind since the monitor was first started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct QualityCounts {
    /// Black picture.
    pub black: u64,
    /// Frozen picture.
    pub freeze: u64,
    /// Silence.
    pub silence: u64,
    /// Loudness out of range.
    pub loudness: u64,
}

/// One checked audio track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QualityTrack {
    /// PID.
    pub pid: u16,
    /// ISO 639 language from the PMT.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// Codec (`aac`, `mp2`, `ac3`, ...).
    pub codec: String,
    /// Silent since, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub silent_since_ms: Option<u64>,
    /// Momentary loudness (400 ms), LUFS, rounded to 0.1. Absent without a measurement.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub momentary_lufs: Option<f64>,
    /// Short-term loudness (3 s), LUFS.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub short_term_lufs: Option<f64>,
    /// Integrated loudness since the monitor started, LUFS.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub integrated_lufs: Option<f64>,
    /// Highest true peak since the monitor started, dBTP.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub true_peak_dbtp: Option<f64>,
    /// `in_range`, `loud` or `quiet`.
    pub loudness: String,
    /// Out of range since, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub loudness_since_ms: Option<u64>,
}

// The loudness values are finite (rounded measurements), so equality is total.
impl Eq for QualityTrack {}

/// Quality monitoring of a stream (in the stream status and `stream.detail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QualityInfo {
    /// Overall state.
    pub state: QualityState,
    /// Why monitoring is unavailable, for people.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    /// How the picture is checked: `off`, `keyframes` or `full`.
    pub video: String,
    /// How the audio is checked: `off`, `silence` or `loudness`.
    pub audio: String,
    /// The video PID being checked.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub video_pid: Option<u16>,
    /// Black since, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub black_since_ms: Option<u64>,
    /// Frozen since, Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub frozen_since_ms: Option<u64>,
    /// Silent since (the earliest silent track), Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub silent_since_ms: Option<u64>,
    /// Loudness out of range since (the earliest track), Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub loudness_since_ms: Option<u64>,
    /// The checked audio tracks.
    pub tracks: Vec<QualityTrack>,
    /// Incidents per kind since the monitor was first started.
    pub incidents_total: QualityCounts,
    /// Chunks the monitor dropped because ffmpeg did not keep up (the stream itself is not
    /// affected).
    pub dropped_chunks: u64,
    /// Times the monitor's ffmpeg restarted after it exited.
    pub restarts: u64,
}

/// One incident of the quality history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QualityIncident {
    /// `black`, `freeze`, `silence` or `loudness`.
    pub kind: String,
    /// The audio PID, for audio incidents.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pid: Option<u16>,
    /// For `loudness`: `loud` or `quiet`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub loudness: Option<String>,
    /// Began, Unix milliseconds.
    pub started_ms: u64,
    /// Ended, Unix milliseconds; absent while it lasts.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ended_ms: Option<u64>,
    /// What happened, for people.
    pub detail: String,
}

/// One second of short-term loudness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LufsPoint {
    /// Unix milliseconds.
    pub at_ms: u64,
    /// Short-term loudness, LUFS; absent without a measurement (silence, start).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lufs: Option<f64>,
}

/// The short-term loudness history of one track (the last five minutes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LufsSeries {
    /// PID.
    pub pid: u16,
    /// One point per second, oldest first.
    pub points: Vec<LufsPoint>,
}

/// `GET /streams/{id}/quality`: the quality state with the incident history and the
/// loudness history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamQualityReport {
    /// Stream id.
    pub stream: String,
    /// The current state.
    pub quality: QualityInfo,
    /// The last incidents, newest first (at most 50).
    pub incidents: Vec<QualityIncident>,
    /// Short-term loudness per track.
    pub loudness_history: Vec<LufsSeries>,
    /// Target loudness, LUFS.
    pub target_lufs: f64,
    /// Allowed distance from the target, LU.
    pub tolerance_lu: f64,
}
