//! Custom PSI/SI tables (`processing.psi.custom_tables[]` of a stream, `custom_tables[]` of a
//! multiplex): tables the operator defines and gammity injects next to (or instead of) the
//! tables it generates.
//!
//! A table is given in one of three forms: `table`, a JSON model that maps 1:1 onto the table
//! syntax of ISO/IEC 13818-1, EN 300 468 and TS 102 809 (field names are the syntax names in
//! lower case); `hex` or `base64`, complete binary sections. The CRC is always computed by
//! gammity and the version is owned by gammity: it moves on whenever the content changes.
//! Encoding and decoding live in [`crate::custom_table`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::is_default;

fn yes() -> bool {
    true
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if signature"
)]
fn is_true(v: &bool) -> bool {
    *v
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if signature"
)]
fn is_false(v: &bool) -> bool {
    !*v
}

fn pid_null() -> u16 {
    0x1FFF
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if signature"
)]
fn is_pid_null(v: &u16) -> bool {
    *v == 0x1FFF
}

fn ext_ffff() -> u16 {
    0xFFFF
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if signature"
)]
fn is_ext_ffff(v: &u16) -> bool {
    *v == 0xFFFF
}

fn nibble_f() -> u8 {
    0x0F
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if signature"
)]
fn is_nibble_f(v: &u8) -> bool {
    *v == 0x0F
}

/// Whether a custom table is sent next to the generated tables or instead of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CustomTableMode {
    /// Send the table next to the generated tables. A table with the same `table_id` and
    /// extension as a generated one is refused: say `replace` to send yours instead.
    #[default]
    Add,
    /// Send this table instead of the generated table with the same `table_id` (and the same
    /// extension for PMT and EIT).
    Replace,
}

/// One custom table. Give exactly one of `table`, `hex` or `base64`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomTable {
    /// A name for the dashboard and the logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Off: the table is kept in the config but not sent.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// The PID the table is sent on (0..8190). Empty: the standard PID of the table type
    /// (PAT 0, CAT 1, NIT 16, SDT and BAT 17, EIT 18, TDT and TOT 20). Required for PMT, AIT,
    /// generic and binary tables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 8190))]
    pub pid: Option<u16>,
    /// How often the table is repeated, in milliseconds (25..60000). Empty: the usual
    /// interval of the table type (PAT and PMT 100, SDT actual 500, TDT and TOT 5000, EIT
    /// schedule 10000, the rest 2000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 25, max = 60000))]
    pub interval_ms: Option<u32>,
    /// `add` sends the table next to the generated ones; `replace` sends it instead of the
    /// generated table with the same `table_id` (and extension for PMT and EIT).
    #[serde(default, skip_serializing_if = "is_default")]
    pub mode: CustomTableMode,
    /// The table as JSON, field by field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TableDef>,
    /// The table as complete binary sections in hexadecimal, one string per section. Spaces
    /// are ignored; the CRC is recomputed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hex: Vec<String>,
    /// The table as complete binary sections in base64, one string per section. The CRC is
    /// recomputed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base64: Vec<String>,
}

/// A table, by type. Field names follow the table syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TableDef {
    /// Program association table (table_id 0x00).
    Pat(PatDef),
    /// Program map table (table_id 0x02).
    Pmt(PmtDef),
    /// Conditional access table (table_id 0x01).
    Cat(CatDef),
    /// Network information table (table_id 0x40 actual, 0x41 other).
    Nit(NitDef),
    /// Bouquet association table (table_id 0x4A).
    Bat(BatDef),
    /// Service description table (table_id 0x42 actual, 0x46 other).
    Sdt(SdtDef),
    /// Event information table (table_id 0x4E/0x4F present/following, 0x50.. schedule).
    Eit(EitDef),
    /// Time and date table (table_id 0x70).
    Tdt(TdtDef),
    /// Time offset table (table_id 0x73).
    Tot(TotDef),
    /// Application information table (table_id 0x74, TS 102 809).
    Ait(AitDef),
    /// Any long section table, with the payload of each section in hexadecimal.
    GenericLong(GenericLongDef),
    /// Any short section table, with its payload in hexadecimal.
    GenericShort(GenericShortDef),
}

/// One program of the PAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatProgram {
    /// `program_number` (service id); 0 is the network PID entry, use `network_pid` for it.
    pub program_number: u16,
    /// `program_map_PID`.
    #[schemars(range(min = 0, max = 8191))]
    pub program_map_pid: u16,
}

/// PAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatDef {
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `network_PID` (program 0). Empty: no NIT entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 8191))]
    pub network_pid: Option<u16>,
    /// The programs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub programs: Vec<PatProgram>,
}

/// One elementary stream of the PMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PmtStreamDef {
    /// `stream_type`.
    pub stream_type: u8,
    /// `elementary_PID`.
    #[schemars(range(min = 0, max = 8191))]
    pub elementary_pid: u16,
    /// ES info descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// PMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PmtDef {
    /// `program_number`.
    pub program_number: u16,
    /// `PCR_PID`. Default: 0x1FFF (no PCR).
    #[serde(default = "pid_null", skip_serializing_if = "is_pid_null")]
    #[schemars(extend("default" = 8191))]
    #[schemars(range(min = 0, max = 8191))]
    pub pcr_pid: u16,
    /// Program info descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
    /// The elementary streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<PmtStreamDef>,
}

/// CAT.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatDef {
    /// The descriptors (usually CA descriptors with the EMM PIDs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// One transport stream of a NIT or BAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TransportStreamDef {
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// Transport descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// NIT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NitDef {
    /// NIT actual (0x40) or other (0x41). Default: actual.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub actual: bool,
    /// `network_id`.
    pub network_id: u16,
    /// Network descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
    /// The transport streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transport_streams: Vec<TransportStreamDef>,
}

/// BAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BatDef {
    /// `bouquet_id`.
    pub bouquet_id: u16,
    /// Bouquet descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
    /// The transport streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transport_streams: Vec<TransportStreamDef>,
}

/// One service of the SDT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SdtServiceDef {
    /// `service_id`.
    pub service_id: u16,
    /// `EIT_schedule_flag`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub eit_schedule: bool,
    /// `EIT_present_following_flag`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub eit_present_following: bool,
    /// `running_status`: 0 undefined, 1 not running, 2 starts in a few seconds, 3 pausing,
    /// 4 running, 5 off-air.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 7))]
    pub running_status: u8,
    /// `free_CA_mode`: the service is scrambled.
    #[serde(default, skip_serializing_if = "is_false")]
    pub free_ca_mode: bool,
    /// Service descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// SDT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SdtDef {
    /// SDT actual (0x42) or other (0x46). Default: actual.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub actual: bool,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// The services.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<SdtServiceDef>,
}

/// One event of the EIT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EitEventDef {
    /// `event_id`.
    pub event_id: u16,
    /// `start_time` in UTC, `YYYY-MM-DD hh:mm:ss`.
    pub start_time: String,
    /// `duration`, `hh:mm:ss`.
    pub duration: String,
    /// `running_status` (0..7, see the SDT).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 7))]
    pub running_status: u8,
    /// `free_CA_mode`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub free_ca_mode: bool,
    /// Event descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// EIT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EitDef {
    /// EIT actual or other. Default: actual.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub actual: bool,
    /// Empty: present/following (0x4E, 0x4F); 0..15: the schedule table of that index
    /// (0x50.. actual, 0x60.. other).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 15))]
    pub schedule: Option<u8>,
    /// `service_id`.
    pub service_id: u16,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// `last_table_id`. Empty: the table's own `table_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_table_id: Option<u8>,
    /// The events. Present/following: the present event first, then the following one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<EitEventDef>,
}

/// TDT.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TdtDef {
    /// `UTC_time`, `YYYY-MM-DD hh:mm:ss`. Empty: the clock of the server at every repetition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_time: Option<String>,
}

/// TOT.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TotDef {
    /// `UTC_time`, `YYYY-MM-DD hh:mm:ss`. Empty: the clock of the server at every repetition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_time: Option<String>,
    /// The descriptors (usually one `local_time_offset`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// One application of the AIT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AitApplicationDef {
    /// `organisation_id`.
    pub organization_id: u32,
    /// `application_id`.
    pub application_id: u16,
    /// `application_control_code`: 1 autostart, 2 present, 3 destroy, 4 kill, ...
    pub application_control_code: u8,
    /// Application descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
}

/// AIT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AitDef {
    /// `application_type` (15 bits), 0x10 for HbbTV.
    #[schemars(range(min = 0, max = 32767))]
    pub application_type: u16,
    /// `test_application_flag`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub test_application_flag: bool,
    /// Common descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<DescriptorDef>,
    /// The applications.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applications: Vec<AitApplicationDef>,
}

/// A long section table given by its payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GenericLongDef {
    /// `table_id`.
    pub table_id: u8,
    /// `table_id_extension`. Default: 0xFFFF.
    #[serde(default = "ext_ffff", skip_serializing_if = "is_ext_ffff")]
    #[schemars(extend("default" = 65535))]
    pub table_id_extension: u16,
    /// The bit after `section_syntax_indicator`: false for MPEG tables, true for DVB and
    /// private tables. Default: true.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    #[schemars(extend("default" = true))]
    pub private_indicator: bool,
    /// The payload of each section (between `last_section_number` and the CRC) in
    /// hexadecimal; one string per section.
    pub sections: Vec<String>,
}

/// A short section table given by its payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GenericShortDef {
    /// `table_id`.
    pub table_id: u8,
    /// The bit after `section_syntax_indicator`. Default: true.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    #[schemars(extend("default" = true))]
    pub private_indicator: bool,
    /// The payload (after `section_length`) in hexadecimal.
    #[serde(default)]
    pub payload: String,
}

// ---------------------------------------------------------------------------------------
// Descriptors

/// `language` entry of an ISO 639 language descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LanguageEntryDef {
    /// `ISO_639_language_code`, three letters.
    pub code: String,
    /// `audio_type`.
    #[serde(default, skip_serializing_if = "is_default")]
    pub audio_type: u8,
}

/// `service` entry of a service list descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceListEntryDef {
    /// `service_id`.
    pub service_id: u16,
    /// `service_type`.
    pub service_type: u8,
}

/// `item` of an extended event descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtendedEventItemDef {
    /// `item_description`.
    pub description: String,
    /// `item`.
    pub name: String,
}

/// One entry of a content descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContentEntryDef {
    /// `content_nibble_level_1`.
    #[schemars(range(min = 0, max = 15))]
    pub content_nibble_level_1: u8,
    /// `content_nibble_level_2`.
    #[schemars(range(min = 0, max = 15))]
    pub content_nibble_level_2: u8,
    /// `user_byte`.
    #[serde(default, skip_serializing_if = "is_default")]
    pub user_byte: u8,
}

/// One country of a parental rating descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParentalRatingDef {
    /// `country_code`, three letters.
    pub country_code: String,
    /// `rating` (minimum age minus 3 for 0x01..0x0F).
    pub rating: u8,
}

/// One region of a local time offset descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalTimeOffsetRegionDef {
    /// `country_code`, three letters.
    pub country_code: String,
    /// `country_region_id` (0..63).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 63))]
    pub country_region_id: u8,
    /// `local_time_offset` in minutes, signed (east of UTC is positive).
    pub local_time_offset: i16,
    /// `time_of_change` in UTC, `YYYY-MM-DD hh:mm:ss`.
    pub time_of_change: String,
    /// `next_time_offset` in minutes, signed.
    pub next_time_offset: i16,
}

/// One service of a logical channel number descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LcnEntryDef {
    /// `service_id`.
    pub service_id: u16,
    /// `logical_channel_number` (0..1023).
    #[schemars(range(min = 0, max = 1023))]
    pub logical_channel_number: u16,
    /// `visible_service_flag`. Default: true.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    #[schemars(extend("default" = true))]
    pub visible_service: bool,
}

/// One profile of an application descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppProfileDef {
    /// `application_profile`.
    pub application_profile: u16,
    /// The version as major, minor and micro number, for example `1.1.1`.
    pub version: String,
}

/// One name of an application name descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppNameDef {
    /// `ISO_639_language_code`.
    pub language_code: String,
    /// `application_name`.
    pub application_name: String,
}

/// One URL of an HTTP transport protocol descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpUrlDef {
    /// `URL_base`.
    pub base: String,
    /// `URL_extension`s.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
}

/// A descriptor, by type. `generic` takes any descriptor as its tag and payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DescriptorDef {
    /// Any descriptor: `descriptor_tag` and its payload in hexadecimal.
    Generic {
        /// `descriptor_tag`.
        tag: u8,
        /// The payload (after `descriptor_length`) in hexadecimal.
        #[serde(default)]
        data: String,
    },
    /// Registration descriptor (0x05).
    Registration {
        /// `format_identifier`, for example 0x48455643 (`HEVC`).
        format_identifier: u32,
        /// `additional_identification_info` in hexadecimal.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        additional_identification_info: String,
    },
    /// CA descriptor (0x09).
    Ca {
        /// `CA_system_ID`.
        ca_system_id: u16,
        /// `CA_PID`.
        #[schemars(range(min = 0, max = 8191))]
        ca_pid: u16,
        /// `private_data_byte`s in hexadecimal.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        private_data: String,
    },
    /// ISO 639 language descriptor (0x0A).
    #[serde(rename = "iso_639_language")]
    Iso639Language {
        /// The languages.
        languages: Vec<LanguageEntryDef>,
    },
    /// Network name descriptor (0x40).
    NetworkName {
        /// The name.
        network_name: String,
    },
    /// Service list descriptor (0x41).
    ServiceList {
        /// The services.
        services: Vec<ServiceListEntryDef>,
    },
    /// Satellite delivery system descriptor (0x43). Codes as in EN 300 468.
    SatelliteDeliverySystem {
        /// `frequency` in Hz (sent in 10 kHz steps).
        frequency: u64,
        /// `orbital_position` in degrees, for example `19.2`.
        orbital_position: String,
        /// `west_east_flag`: true for east.
        east: bool,
        /// `polarization`: 0 horizontal, 1 vertical, 2 left, 3 right.
        #[schemars(range(min = 0, max = 3))]
        polarization: u8,
        /// `roll_off`: 0 = 0.35, 1 = 0.25, 2 = 0.20 (DVB-S2 only).
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 3))]
        roll_off: u8,
        /// `modulation_system`: 0 DVB-S, 1 DVB-S2.
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 1))]
        modulation_system: u8,
        /// `modulation_type`: 0 auto, 1 QPSK, 2 8PSK, 3 16-QAM.
        #[schemars(range(min = 0, max = 3))]
        modulation_type: u8,
        /// `symbol_rate` in symbols per second (sent in 100 symbol/s steps).
        symbol_rate: u64,
        /// `FEC_inner`: 1 = 1/2, 2 = 2/3, 3 = 3/4, 4 = 5/6, 5 = 7/8, 6 = 8/9, 7 = 3/5,
        /// 8 = 4/5, 9 = 9/10, 15 none.
        #[schemars(range(min = 0, max = 15))]
        fec_inner: u8,
    },
    /// Cable delivery system descriptor (0x44). Codes as in EN 300 468.
    CableDeliverySystem {
        /// `frequency` in Hz (sent in 100 Hz steps).
        frequency: u64,
        /// `FEC_outer`: 0 undefined, 1 none, 2 RS(204/188).
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 15))]
        fec_outer: u8,
        /// `modulation`: 1 16-QAM, 2 32-QAM, 3 64-QAM, 4 128-QAM, 5 256-QAM.
        modulation: u8,
        /// `symbol_rate` in symbols per second (sent in 100 symbol/s steps).
        symbol_rate: u64,
        /// `FEC_inner` (see the satellite descriptor).
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 15))]
        fec_inner: u8,
    },
    /// Bouquet name descriptor (0x47).
    BouquetName {
        /// The name.
        bouquet_name: String,
    },
    /// Service descriptor (0x48).
    Service {
        /// `service_type`: 1 TV, 2 radio, 25 HD TV, ...
        service_type: u8,
        /// `service_provider_name`.
        #[serde(default)]
        service_provider_name: String,
        /// `service_name`.
        #[serde(default)]
        service_name: String,
    },
    /// Short event descriptor (0x4D).
    ShortEvent {
        /// `ISO_639_language_code`.
        language_code: String,
        /// `event_name`.
        #[serde(default)]
        event_name: String,
        /// `text`.
        #[serde(default)]
        text: String,
    },
    /// Extended event descriptor (0x4E).
    ExtendedEvent {
        /// `descriptor_number` (0..15).
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 15))]
        descriptor_number: u8,
        /// `last_descriptor_number` (0..15).
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 15))]
        last_descriptor_number: u8,
        /// `ISO_639_language_code`.
        language_code: String,
        /// The items.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        items: Vec<ExtendedEventItemDef>,
        /// `text`.
        #[serde(default)]
        text: String,
    },
    /// Stream identifier descriptor (0x52).
    StreamIdentifier {
        /// `component_tag`.
        component_tag: u8,
    },
    /// Content descriptor (0x54).
    Content {
        /// The genres.
        contents: Vec<ContentEntryDef>,
    },
    /// Parental rating descriptor (0x55).
    ParentalRating {
        /// The countries.
        countries: Vec<ParentalRatingDef>,
    },
    /// Component descriptor (0x50).
    Component {
        /// `stream_content_ext` (0..15). Default: 15.
        #[serde(default = "nibble_f", skip_serializing_if = "is_nibble_f")]
        #[schemars(extend("default" = 15))]
        #[schemars(range(min = 0, max = 15))]
        stream_content_ext: u8,
        /// `stream_content` (0..15).
        #[schemars(range(min = 0, max = 15))]
        stream_content: u8,
        /// `component_type`.
        component_type: u8,
        /// `component_tag`.
        #[serde(default, skip_serializing_if = "is_default")]
        component_tag: u8,
        /// `ISO_639_language_code`.
        language_code: String,
        /// `text`.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
    },
    /// Local time offset descriptor (0x58).
    LocalTimeOffset {
        /// The regions.
        regions: Vec<LocalTimeOffsetRegionDef>,
    },
    /// Terrestrial delivery system descriptor (0x5A). Codes as in EN 300 468.
    TerrestrialDeliverySystem {
        /// `centre_frequency` in Hz (sent in 10 Hz steps).
        centre_frequency: u64,
        /// `bandwidth`: 0 = 8 MHz, 1 = 7 MHz, 2 = 6 MHz, 3 = 5 MHz.
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 7))]
        bandwidth: u8,
        /// `priority`: true for HP.
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        priority: bool,
        /// `Time_Slicing_indicator`: true when time slicing is not used.
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        time_slicing_indicator: bool,
        /// `MPE-FEC_indicator`: true when MPE-FEC is not used.
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        mpe_fec_indicator: bool,
        /// `constellation`: 0 QPSK, 1 16-QAM, 2 64-QAM.
        #[schemars(range(min = 0, max = 3))]
        constellation: u8,
        /// `hierarchy_information` (0..7).
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 7))]
        hierarchy_information: u8,
        /// `code_rate-HP_stream`: 0 = 1/2, 1 = 2/3, 2 = 3/4, 3 = 5/6, 4 = 7/8.
        #[schemars(range(min = 0, max = 7))]
        code_rate_hp_stream: u8,
        /// `code_rate-LP_stream`.
        #[serde(default, skip_serializing_if = "is_default")]
        #[schemars(range(min = 0, max = 7))]
        code_rate_lp_stream: u8,
        /// `guard_interval`: 0 = 1/32, 1 = 1/16, 2 = 1/8, 3 = 1/4.
        #[schemars(range(min = 0, max = 3))]
        guard_interval: u8,
        /// `transmission_mode`: 0 = 2k, 1 = 8k, 2 = 4k.
        #[schemars(range(min = 0, max = 3))]
        transmission_mode: u8,
        /// `other_frequency_flag`.
        #[serde(default, skip_serializing_if = "is_false")]
        other_frequency_flag: bool,
    },
    /// Private data specifier descriptor (0x5F).
    PrivateDataSpecifier {
        /// `private_data_specifier`, for example 0x28 (EACEM) or 0x29 (NorDig).
        private_data_specifier: u32,
    },
    /// Data broadcast id descriptor (0x66).
    DataBroadcastId {
        /// `data_broadcast_id`.
        data_broadcast_id: u16,
        /// `id_selector_byte`s in hexadecimal.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        selector_bytes: String,
    },
    /// Logical channel number descriptor (0x83, EACEM; send a `private_data_specifier` of
    /// 0x28 before it).
    LogicalChannelNumber {
        /// The services.
        services: Vec<LcnEntryDef>,
    },
    /// Application descriptor (AIT, 0x00).
    Application {
        /// The profiles.
        profiles: Vec<AppProfileDef>,
        /// `service_bound_flag`.
        #[serde(default, skip_serializing_if = "is_false")]
        service_bound: bool,
        /// `visibility` (0..3).
        #[schemars(range(min = 0, max = 3))]
        visibility: u8,
        /// `application_priority`.
        #[serde(default, skip_serializing_if = "is_default")]
        application_priority: u8,
        /// `transport_protocol_label`s.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        transport_protocol_labels: Vec<u8>,
    },
    /// Application name descriptor (AIT, 0x01).
    ApplicationName {
        /// The names.
        names: Vec<AppNameDef>,
    },
    /// Transport protocol descriptor (AIT, 0x02). With `protocol_id` 3 (HTTP) give `urls`;
    /// any other protocol takes its `selector_bytes` in hexadecimal.
    TransportProtocol {
        /// `protocol_id`: 1 object carousel, 3 HTTP.
        protocol_id: u16,
        /// `transport_protocol_label`.
        transport_protocol_label: u8,
        /// HTTP URLs (`protocol_id` 3).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        urls: Vec<HttpUrlDef>,
        /// `selector_byte`s in hexadecimal (other protocols).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        selector_bytes: String,
    },
    /// Simple application location descriptor (AIT, 0x15).
    SimpleApplicationLocation {
        /// `initial_path_bytes`.
        initial_path: String,
    },
}
