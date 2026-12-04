//! Multiplexes: several streams combined into one constant-bitrate MPTS with generated DVB SI.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    defaults::{self as d, is_default},
    epg::EpgCharset,
    output::Output,
};

/// One multiplex: an MPTS built from the streams in `services`, with its own outputs. Its `id`
/// shares the namespace of the stream ids (a multiplex is played at `/play/{id}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Multiplex {
    /// Unique id (`a-z`, `0-9`, `_`, `-`, at most 64 characters); appears in URLs and must
    /// differ from every stream id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Free-form description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Free-form tags for grouping and filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Disabled multiplexes are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The number that identifies this multiplex (its transport stream ID). Receivers tell
    /// multiplexes apart by it, so a value another network already uses causes clashes: there is
    /// no default.
    #[schemars(range(min = 1, max = 65535))]
    pub tsid: u16,
    /// The number of the network this multiplex originally comes from (its original network ID).
    #[schemars(range(min = 1, max = 65535))]
    pub onid: u16,
    /// `network_id` of the NIT. Required while `nit.mode` is `generate`. Multiplexes with the
    /// same `network_id` form one network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub network_id: Option<u16>,
    /// Network name of the NIT. Required while `nit.mode` is `generate`; all multiplexes of a
    /// network use the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    /// Default service provider name for the SDT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Text encoding of the names in SDT and NIT.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EpgCharset>)]
    pub charset: EpgCharset,
    /// The constant bitrate of the multiplex in kbit/s. The services must fit; nothing is
    /// transcoded.
    #[schemars(range(min = 1000, max = 1_000_000))]
    pub bitrate_kbps: u32,
    /// How long packets wait in the multiplexer to smooth input jitter, in milliseconds.
    #[serde(
        default = "d::mux_delay_ms::get",
        skip_serializing_if = "d::mux_delay_ms::is"
    )]
    #[schemars(transform = d::mux_delay_ms::schema)]
    #[schemars(range(min = 100, max = 2000))]
    pub delay_ms: u32,
    /// Output PID assignment.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MuxPids>)]
    pub pids: MuxPids,
    /// Repetition intervals of the generated tables.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MuxSi>)]
    pub si: MuxSi,
    /// The network information table.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MuxNit>)]
    pub nit: MuxNit,
    /// The event information table.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MuxEit>)]
    pub eit: MuxEit,
    /// Time tables.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MuxTime>)]
    pub time: MuxTime,
    /// The services; at least one.
    #[schemars(length(min = 1))]
    pub services: Vec<MuxService>,
    /// Your own tables, sent next to the generated ones or instead of one (expert). Each
    /// is given as JSON, as hexadecimal or as base64 sections; gammity computes the CRC and
    /// moves the version on when the content changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_tables: Vec<super::CustomTable>,
    /// Outputs: only `udp`, `http_ts` and `srt` (the multiplexer sets the pace, so `cbr_kbps`
    /// is not allowed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    /// Access policy for this multiplex; replaces `auth.play`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
    /// In a cluster: the node that runs the multiplex (`nodes` with exactly one node id; on
    /// every other node it is kept but not started). It is not a job of the scheduler and its
    /// outputs are not fenced: one node can never be a second sender. It does not move when
    /// that node fails (use `placement` for that). Exclusive with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<super::StreamCluster>,
    /// In a cluster: the group whose nodes may run the multiplex; the controller's scheduler
    /// picks one and moves it when that node fails. Exclusive with `cluster.nodes`
    /// and with a hot-standby pair (`cluster.standby`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<super::MuxPlacement>,
}

impl Multiplex {
    /// Whether this multiplex puts the other multiplexes of its network in its NIT.
    #[must_use]
    pub fn lists_network(&self) -> bool {
        self.nit.mode == NitMode::Generate && self.nit.scope == NitScope::Network
    }
}

/// How output PIDs are assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PidMode {
    /// Every service gets a fixed block of PIDs starting at `pids.start`.
    #[default]
    Auto,
    /// Keep the PIDs of the streams; a clash between services is a runtime error.
    Preserve,
}

/// PID assignment of a multiplex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MuxPids {
    /// Auto-assign blocks or keep the PIDs of the streams.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PidMode>)]
    pub mode: PidMode,
    /// First PID of the first block (32..=7935, default 256).
    #[serde(skip_serializing_if = "d::mux_pid_start::is")]
    #[schemars(transform = d::mux_pid_start::schema)]
    #[schemars(range(min = 32, max = 7935))]
    pub start: u16,
    /// PIDs per service: 16, 32 or 64.
    #[serde(skip_serializing_if = "d::mux_pid_block::is")]
    #[schemars(transform = d::mux_pid_block::schema)]
    pub block: u16,
}

impl Default for MuxPids {
    fn default() -> Self {
        Self {
            mode: PidMode::default(),
            start: d::mux_pid_start::get(),
            block: d::mux_pid_block::get(),
        }
    }
}

/// Repetition intervals of the tables a multiplex generates, in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MuxSi {
    /// PAT interval.
    #[serde(skip_serializing_if = "d::pat_interval_ms::is")]
    #[schemars(transform = d::pat_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pat_interval_ms: u32,
    /// PMT interval.
    #[serde(skip_serializing_if = "d::pmt_interval_ms::is")]
    #[schemars(transform = d::pmt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pmt_interval_ms: u32,
    /// SDT interval.
    #[serde(skip_serializing_if = "d::sdt_interval_ms::is")]
    #[schemars(transform = d::sdt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub sdt_interval_ms: u32,
    /// NIT interval.
    #[serde(skip_serializing_if = "d::mux_nit_interval_ms::is")]
    #[schemars(transform = d::mux_nit_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub nit_interval_ms: u32,
}

impl Default for MuxSi {
    fn default() -> Self {
        Self {
            pat_interval_ms: d::pat_interval_ms::get(),
            pmt_interval_ms: d::pmt_interval_ms::get(),
            sdt_interval_ms: d::sdt_interval_ms::get(),
            nit_interval_ms: d::mux_nit_interval_ms::get(),
        }
    }
}

/// Whether the NIT is generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NitMode {
    /// Generate the NIT (and refer to it from the PAT).
    #[default]
    Generate,
    /// No NIT.
    Off,
}

/// Which transport streams the NIT lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NitScope {
    /// Every enabled multiplex with the same `network_id` (a "network search").
    #[default]
    Network,
    /// Only this multiplex.
    #[serde(rename = "self")]
    Own,
}

/// Flavour of the logical channel numbers in the NIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LcnMode {
    /// EACEM: descriptor 0x83, private data specifier 0x00000028, numbers 1..=1023.
    #[default]
    Eacem,
    /// NorDig v1: descriptor 0x83, private data specifier 0x00000029, numbers 1..=16383.
    NordigV1,
    /// NorDig v2: descriptor 0x87 (one channel list), numbers 1..=1023.
    NordigV2,
    /// No logical channel numbers.
    None,
}

/// The NIT of a multiplex.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MuxNit {
    /// Generate or omit the NIT.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<NitMode>)]
    pub mode: NitMode,
    /// Which multiplexes the NIT lists.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<NitScope>)]
    pub scope: NitScope,
    /// Logical channel number flavour.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LcnMode>)]
    pub lcn: LcnMode,
    /// The delivery system descriptor of this multiplex in the NIT.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// Extra raw descriptors for the transport stream loop of this multiplex, each one a
    /// complete descriptor (tag, length and data) as hexadecimal text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<String>,
}

/// A delivery system descriptor. The `type` key selects the variant; ranges follow
/// ETSI EN 300 468.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delivery {
    /// DVB-C (descriptor 0x44).
    DvbC(CableDelivery),
    /// DVB-S (descriptor 0x43, QPSK, roll-off 0.35).
    DvbS(SatelliteDelivery),
    /// DVB-S2 (descriptor 0x43).
    DvbS2(SatelliteDelivery),
    /// DVB-T (descriptor 0x5A).
    DvbT(TerrestrialDelivery),
}

impl Delivery {
    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::DvbC(_) => "dvb_c",
            Self::DvbS(_) => "dvb_s",
            Self::DvbS2(_) => "dvb_s2",
            Self::DvbT(_) => "dvb_t",
        }
    }
}

/// Cable modulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CableModulation {
    /// 16-QAM.
    Qam16,
    /// 32-QAM.
    Qam32,
    /// 64-QAM.
    Qam64,
    /// 128-QAM.
    Qam128,
    /// 256-QAM.
    #[default]
    Qam256,
}

/// Inner forward error correction (`FEC_inner`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum FecInner {
    /// Not defined.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// 1/2.
    #[serde(rename = "1/2")]
    R1_2,
    /// 2/3.
    #[serde(rename = "2/3")]
    R2_3,
    /// 3/4.
    #[serde(rename = "3/4")]
    R3_4,
    /// 5/6.
    #[serde(rename = "5/6")]
    R5_6,
    /// 7/8.
    #[serde(rename = "7/8")]
    R7_8,
    /// 8/9.
    #[serde(rename = "8/9")]
    R8_9,
    /// 3/5.
    #[serde(rename = "3/5")]
    R3_5,
    /// 4/5.
    #[serde(rename = "4/5")]
    R4_5,
    /// 9/10.
    #[serde(rename = "9/10")]
    R9_10,
    /// No convolutional coding.
    #[serde(rename = "none")]
    None,
}

/// DVB-C delivery parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CableDelivery {
    /// Centre frequency in kHz (1..=9 999 999).
    #[schemars(range(min = 1, max = 9_999_999))]
    pub frequency_khz: u32,
    /// Symbol rate in kBd (1..=999 999).
    #[schemars(range(min = 1, max = 999_999))]
    pub symbol_rate_kbd: u32,
    /// Modulation. Default: `qam256`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CableModulation>)]
    pub modulation: CableModulation,
    /// Inner FEC. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<FecInner>)]
    pub fec_inner: FecInner,
}

/// Satellite polarization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Polarization {
    /// Linear horizontal.
    #[default]
    Horizontal,
    /// Linear vertical.
    Vertical,
    /// Circular left.
    Left,
    /// Circular right.
    Right,
}

/// Orbital position side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WestEast {
    /// West.
    West,
    /// East.
    #[default]
    East,
}

/// Satellite modulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum SatModulation {
    /// Not defined.
    #[serde(rename = "auto")]
    Auto,
    /// QPSK.
    #[default]
    #[serde(rename = "qpsk")]
    Qpsk,
    /// 8PSK (DVB-S2 only).
    #[serde(rename = "8psk")]
    Psk8,
    /// 16-QAM.
    #[serde(rename = "16qam")]
    Qam16,
}

/// Satellite roll-off factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum RollOff {
    /// 0.35.
    #[default]
    #[serde(rename = "0.35")]
    R0_35,
    /// 0.25.
    #[serde(rename = "0.25")]
    R0_25,
    /// 0.20.
    #[serde(rename = "0.20")]
    R0_20,
}

/// DVB-S and DVB-S2 delivery parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SatelliteDelivery {
    /// Downlink frequency in kHz; a multiple of 10 (1..=999 999 990).
    #[schemars(range(min = 10, max = 999_999_990))]
    pub frequency_khz: u32,
    /// Orbital position in degrees, in steps of 0.1 (0..=180).
    #[schemars(range(min = 0.0, max = 180.0))]
    pub orbital_position: f64,
    /// West or east of Greenwich. Default: `east`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<WestEast>)]
    pub west_east: WestEast,
    /// Polarization. Default: `horizontal`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Polarization>)]
    pub polarization: Polarization,
    /// Symbol rate in kBd (1..=999 999).
    #[schemars(range(min = 1, max = 999_999))]
    pub symbol_rate_kbd: u32,
    /// Modulation. Default: `qpsk`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SatModulation>)]
    pub modulation: SatModulation,
    /// Roll-off (only 0.35 for DVB-S). Default: `0.35`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<RollOff>)]
    pub roll_off: RollOff,
    /// Inner FEC. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<FecInner>)]
    pub fec_inner: FecInner,
}

/// Terrestrial constellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum Constellation {
    /// QPSK.
    #[serde(rename = "qpsk")]
    Qpsk,
    /// 16-QAM.
    #[serde(rename = "16qam")]
    Qam16,
    /// 64-QAM.
    #[default]
    #[serde(rename = "64qam")]
    Qam64,
}

/// Terrestrial code rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum CodeRate {
    /// 1/2.
    #[serde(rename = "1/2")]
    R1_2,
    /// 2/3.
    #[default]
    #[serde(rename = "2/3")]
    R2_3,
    /// 3/4.
    #[serde(rename = "3/4")]
    R3_4,
    /// 5/6.
    #[serde(rename = "5/6")]
    R5_6,
    /// 7/8.
    #[serde(rename = "7/8")]
    R7_8,
}

/// Terrestrial guard interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum GuardInterval {
    /// 1/32.
    #[serde(rename = "1/32")]
    G1_32,
    /// 1/16.
    #[serde(rename = "1/16")]
    G1_16,
    /// 1/8.
    #[default]
    #[serde(rename = "1/8")]
    G1_8,
    /// 1/4.
    #[serde(rename = "1/4")]
    G1_4,
}

/// Terrestrial transmission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum TransmissionMode {
    /// 2k.
    #[serde(rename = "2k")]
    M2k,
    /// 8k.
    #[default]
    #[serde(rename = "8k")]
    M8k,
    /// 4k.
    #[serde(rename = "4k")]
    M4k,
}

/// DVB-T delivery parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerrestrialDelivery {
    /// Centre frequency in kHz (1..=4 294 967).
    #[schemars(range(min = 1, max = 4_294_967))]
    pub frequency_khz: u32,
    /// Channel bandwidth in MHz: 5, 6, 7 or 8.
    #[schemars(range(min = 5, max = 8))]
    pub bandwidth_mhz: u8,
    /// Constellation. Default: `64qam`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Constellation>)]
    pub constellation: Constellation,
    /// Code rate. Default: `2/3`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CodeRate>)]
    pub code_rate: CodeRate,
    /// Guard interval. Default: `1/8`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GuardInterval>)]
    pub guard_interval: GuardInterval,
    /// Transmission mode. Default: `8k`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TransmissionMode>)]
    pub transmission_mode: TransmissionMode,
}

/// The event information table of a multiplex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MuxEit {
    /// Upper bound of the EIT bitrate in kbit/s; schedule sections are delayed above it.
    #[serde(skip_serializing_if = "d::mux_eit_max_kbps::is")]
    #[schemars(transform = d::mux_eit_max_kbps::schema)]
    #[schemars(range(min = 1))]
    pub max_kbps: u32,
}

impl Default for MuxEit {
    fn default() -> Self {
        Self {
            max_kbps: d::mux_eit_max_kbps::get(),
        }
    }
}

/// The time tables of a multiplex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MuxTime {
    /// Generate a TDT from the system clock. Default: true.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub tdt: bool,
    /// Generate a TOT with a local time offset descriptor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tot: Option<MuxTot>,
}

impl Default for MuxTime {
    fn default() -> Self {
        Self {
            tdt: true,
            tot: None,
        }
    }
}

/// The local time offset of a TOT. Daylight saving changes follow the time zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MuxTot {
    /// ISO 3166-1 alpha-3 country code, for example `NLD`.
    #[schemars(regex(pattern = r"^[A-Z]{3}$"))]
    pub country: String,
    /// IANA time zone, for example `Europe/Amsterdam`.
    pub timezone: String,
    /// The region within the country, 0 to 63. Default: 0.
    #[serde(default, skip_serializing_if = "d::is_zero_u8")]
    #[schemars(range(min = 0, max = 63))]
    #[schemars(extend("default" = 0))]
    pub region_id: u8,
}

/// How the EIT of a service is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceEit {
    /// The generator of the stream when it has an `epg`, otherwise `pass`.
    #[default]
    Auto,
    /// Pass the EIT actual of the stream through (rewritten to this multiplex).
    Pass,
    /// No EIT for this service.
    Off,
}

/// One service of a multiplex: a program of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MuxService {
    /// Id of the stream that supplies the service. A stream may appear in several
    /// multiplexes.
    pub stream: String,
    /// Program number to take from the stream when it carries several. Default: the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub pnr: Option<u16>,
    /// `service_id` in this multiplex; unique within it.
    #[schemars(range(min = 1, max = 65535))]
    pub service_id: u16,
    /// Logical channel number; unique within the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 16383))]
    pub lcn: Option<u16>,
    /// Whether receivers list the channel in their channel list. Default: yes.
    ///
    /// This is the `visible_service_flag` of the logical channel number.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub visible: bool,
    /// Service name. Default: the name in the stream's SDT, then the stream's `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Service provider name. Default: the multiplex `provider`, then the stream's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// DVB service type (same values as `processing.service.type` of a stream).
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub service_type: Option<u8>,
    /// First PID of this service's block, instead of an automatic one (32..=7935).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 32, max = 7935))]
    pub pid_base: Option<u16>,
    /// How the EIT of this service is produced.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ServiceEit>)]
    pub eit: ServiceEit,
    /// DVB Simulcrypt scrambling of this service in the multiplex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scramble: Option<super::cas::Scramble>,
}
