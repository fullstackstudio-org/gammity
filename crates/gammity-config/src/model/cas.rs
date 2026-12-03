//! Conditional access: softcam definitions, descrambling of inputs, BISS output scrambling and
//! the handling of CA signalling (`processing.ca`).

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use super::defaults::{self as d, is_default};
use crate::secret::Secret;

/// A conditional access system id (CAID), four hex digits such as `0B00`.
///
/// Serialized as exactly four uppercase hex digits; parsing accepts either case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Caid(pub u16);

impl Caid {
    /// The numeric value.
    #[must_use]
    pub const fn value(self) -> u16 {
        self.0
    }

    /// Parse exactly four hex digits (either case).
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() == 4 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            u16::from_str_radix(text, 16)
                .map(Self)
                .map_err(|e| e.to_string())
        } else {
            Err(format!(
                "{text:?} is not a CAID: use exactly four hex digits, for example 0B00"
            ))
        }
    }
}

impl std::fmt::Display for Caid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04X}", self.0)
    }
}

impl Serialize for Caid {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Caid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(de::Error::custom)
    }
}

impl JsonSchema for Caid {
    fn schema_name() -> Cow<'static, str> {
        "Caid".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^[0-9A-Fa-f]{4}$",
            "description": "Conditional access system id: exactly four hex digits, for example `0B00`."
        })
    }
}

/// The newcamd DES key used when a softcam has no `des_key`: the standard key
/// `01 02 03 04 05 06 07 08 09 10 11 12 13 14` (the bytes are written as hex digits, so the
/// key reads `0102030405060708091011121314`).
pub const DEFAULT_NEWCAMD_DES_KEY: &str = "0102030405060708091011121314";

/// The kind of softcam server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoftcamType {
    /// A newcamd server.
    #[default]
    Newcamd,
}

/// A softcam server that supplies control words for descrambling.
///
/// Descrambling is only lawful for content you hold the rights to or have the provider's
/// permission for; see docs/cas.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Softcam {
    /// Softcam id, unique in the config; `descramble.cams` refers to it.
    pub id: String,
    /// Free-form display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Disabled softcams are not connected to.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Server protocol; only `newcamd` exists. Default: `newcamd`.
    #[serde(rename = "type", default)]
    pub kind: SoftcamType,
    /// Server host name or IP address.
    pub host: String,
    /// Server TCP port.
    #[schemars(range(min = 1))]
    pub port: u16,
    /// User name.
    pub user: String,
    /// Password.
    pub password: Secret,
    /// The 14-byte DES key of the connection: 28 hex digits, spaces allowed. Leave it empty for
    /// the standard newcamd key `01 02 03 04 05 06 07 08 09 10 11 12 13 14` that Astra and most
    /// newcamd clients and servers use when none is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub des_key: Option<Secret>,
    /// Only use this CAID. Default: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caid: Option<Caid>,
    /// Connection and login timeout in seconds. Default: 8.
    #[serde(
        default = "d::softcam_timeout_s::get",
        skip_serializing_if = "d::softcam_timeout_s::is"
    )]
    #[schemars(transform = d::softcam_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How long to wait for an answer to an ECM request, in milliseconds. Default: 3000.
    #[serde(
        default = "d::softcam_ecm_timeout_ms::get",
        skip_serializing_if = "d::softcam_ecm_timeout_ms::is"
    )]
    #[schemars(transform = d::softcam_ecm_timeout_ms::schema)]
    #[schemars(range(min = 100))]
    pub ecm_timeout_ms: u32,
    /// Seconds to wait before reconnecting after the connection was lost. Default: 5.
    #[serde(
        default = "d::softcam_reconnect_delay_s::get",
        skip_serializing_if = "d::softcam_reconnect_delay_s::is"
    )]
    #[schemars(transform = d::softcam_reconnect_delay_s::schema)]
    pub reconnect_delay_s: u32,
    /// Open a connection of its own for every input that uses this softcam, instead of one
    /// shared connection.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub split_cam: bool,
    /// Also forward EMMs to the server.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub emm: bool,
    /// Default `shift_ms` of the inputs that use this softcam first: the stream is delayed by
    /// this many milliseconds so a slow softcam answers in time. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 10000), transform = d::default_schema::<u32>)]
    pub shift_ms: u32,
    /// Default `skip_ecm` of the inputs that use this softcam first: the first N ECMs after an
    /// input goes on air are not sent. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 100), transform = d::default_schema::<u32>)]
    pub skip_ecm: u32,
    /// Most ECM requests per second over one connection, across every input that uses it. A
    /// safety cap that protects the card: requests beyond it wait (the newest ECM of a key
    /// slot replaces an older one that still waits; new ECMs of working channels go before
    /// probes and retries). Size it at about twice the programs on the connection divided by
    /// their crypto period in seconds (100 programs at 10 s: 20); start-up and reconnects ask
    /// every program at once. Default: 50.
    #[serde(
        default = "d::softcam_max_ecm_per_s::get",
        skip_serializing_if = "d::softcam_max_ecm_per_s::is"
    )]
    #[schemars(transform = d::softcam_max_ecm_per_s::schema)]
    #[schemars(range(min = 1, max = 1000))]
    pub max_ecm_per_s: u32,
}

/// How the checksum bytes of a BISS session word are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BissChecksum {
    /// A 12-digit key gets its checksum bytes computed; a 16-digit key is used as written.
    #[default]
    Auto,
    /// The key is used as written.
    None,
}

/// What to do with the data of an encrypted packet when no control word is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnMissingKey {
    /// Drop the packet (no garbage reaches the outputs).
    #[default]
    Drop,
    /// Pass the scrambled packet on.
    Pass,
}

/// BISS descrambling with a fixed session word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BissDescramble {
    /// The session word: 12 hex digits (the checksum is added) or 16 hex digits.
    pub key: Secret,
    /// Checksum handling. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<BissChecksum>)]
    pub checksum: BissChecksum,
    /// What to do with packets that cannot be descrambled. Default: `drop`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnMissingKey>)]
    pub on_missing_key: OnMissingKey,
}

/// BISS mode E descrambling: the encrypted session word given by the provider, decrypted
/// (DES) with the injected identifier of the receiver.
///
/// BISS mode E (EBU Tech 3292); not verified against hardware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BissEDescramble {
    /// The encrypted session word (ESW): 16 hex digits.
    pub esw: Secret,
    /// The injected identifier: 14 or 16 hex digits.
    pub id: Secret,
    /// What to do with packets that cannot be descrambled. Default: `drop`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnMissingKey>)]
    pub on_missing_key: OnMissingKey,
}

/// How the softcams of a `cam` descrambling share the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CamMode {
    /// Ask the first connected softcam only; the next one takes over after `failover_after`
    /// failures in a row or a lost connection, and an earlier one is used again once it has
    /// been healthy for `return_after_s`.
    #[default]
    Failover,
    /// Ask the first two connected softcams at once for every new ECM and use the first valid
    /// control word: faster zaps, and a slow or silent server costs nothing. Both requests
    /// count against the `max_ecm_per_s` cap of their connection. Failover rules still apply
    /// to the pair (a softcam that keeps failing drops out of it).
    Parallel,
}

/// Descrambling with control words from one or more softcams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CamDescramble {
    /// Ids of the softcams (`softcam[].id`) to ask, in order of preference: the first is the
    /// primary softcam, the others are backups.
    #[schemars(length(min = 1))]
    pub cams: Vec<String>,
    /// `failover` (default): backups take over when the primary fails. `parallel`: the first
    /// two connected softcams are asked at once, the first valid control word wins.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CamMode>)]
    pub mode: CamMode,
    /// Failures in a row (time-outs or empty answers) after which the next softcam takes over.
    /// A lost connection switches at once. Default: 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100))]
    #[schemars(extend("default" = 3))]
    pub failover_after: Option<u32>,
    /// Seconds an earlier softcam must be connected and healthy before it takes over again
    /// (also how long a failing softcam is left out). Default: 30; at least 10, so a softcam
    /// that keeps failing cannot flap the input back and forth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 10, max = 3600))]
    #[schemars(extend("default" = 30))]
    pub return_after_s: Option<u32>,
    /// Only use ECMs of this CAID. Default: the first CAID the softcams accept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caid: Option<Caid>,
    /// Use the ECMs on this PID. Default: the PID found in the PMT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 32, max = 8190))]
    pub ecm_pid: Option<u16>,
    /// Override the softcam's `shift_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 10000))]
    pub shift_ms: Option<u32>,
    /// Override the softcam's `skip_ecm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 100))]
    pub skip_ecm: Option<u32>,
    /// What to do with packets that cannot be descrambled. Default: `drop`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnMissingKey>)]
    pub on_missing_key: OnMissingKey,
}

/// Descrambling by the common interface (CI) module of a DVB adapter. No settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiDescramble {}

/// How an input is descrambled. The `type` key selects the variant.
///
/// Descrambling is only lawful for content you hold the rights to or have the provider's
/// permission for; see docs/cas.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Descramble {
    /// BISS with a fixed session word.
    Biss(BissDescramble),
    /// BISS mode E (EBU Tech 3292); not verified against hardware.
    BissE(BissEDescramble),
    /// Control words from softcam servers.
    Cam(CamDescramble),
    /// The CI module of a DVB adapter.
    Ci(CiDescramble),
    /// No descrambling: ends the inheritance (input, then adapter, then the global default), so
    /// an input or adapter can opt out of a default set further up.
    #[serde(rename = "none")]
    Off(NoDescramble),
}

/// No descrambling: ends the chain here, whatever is set further up.
///
/// Written as `{ "type": "none" }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoDescramble {}

/// Where the descrambling in force for an input comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescrambleSource {
    /// The input's own `descramble`.
    Input,
    /// The default of the adapter with this id (`adapters[].descramble`, or the CI module of a
    /// `ci` adapter).
    Adapter(String),
    /// The global default (`descramble` at the top of the config).
    Global,
}

impl DescrambleSource {
    /// `input`, `adapter` or `global`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Adapter(_) => "adapter",
            Self::Global => "global",
        }
    }
}

/// The descrambling in force for an input and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveDescramble<'a> {
    /// The descrambling (never [`Descramble::Off`]).
    pub descramble: &'a Descramble,
    /// Where it is set.
    pub source: DescrambleSource,
}

/// The descrambling in force for `input`, the one place that decides it. The chain is the
/// input's own `descramble`, then (for a `dvb` input) the default of its adapter, then the
/// global default; the first that is set wins, and `{ "type": "none" }` ends the chain with no
/// descrambling. The global default skips what makes no sense for the input: `ci` needs a
/// `dvb` input.
#[must_use]
pub fn effective_descramble<'a>(
    input: &'a super::Input,
    adapters: &'a [super::Adapter],
    global: Option<&'a Descramble>,
) -> Option<EffectiveDescramble<'a>> {
    let (descramble, source) = if let Some(own) = input.descramble() {
        (own, DescrambleSource::Input)
    } else if let super::Input::Dvb(dvb) = input
        && let Some(adapter) = adapters.iter().find(|a| a.id == dvb.adapter)
        && let Some(default) = adapter.default_descramble()
    {
        (default, DescrambleSource::Adapter(adapter.id.clone()))
    } else if let Some(g) = global
        && input.takes_global_descramble()
        && (!matches!(g, Descramble::Ci(_)) || matches!(input, super::Input::Dvb(_)))
    {
        (g, DescrambleSource::Global)
    } else {
        return None;
    };
    (!matches!(descramble, Descramble::Off(_)))
        .then_some(EffectiveDescramble { descramble, source })
}

impl Descramble {
    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Biss(_) => "biss",
            Self::BissE(_) => "biss_e",
            Self::Cam(_) => "cam",
            Self::Ci(_) => "ci",
            Self::Off(_) => "none",
        }
    }
}

/// Which PIDs of the output are scrambled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScramblePids {
    /// The audio and video elementary streams of the PMT.
    #[default]
    Av,
    /// Every elementary stream of the PMT.
    All,
}

/// BISS scrambling of an output with a fixed session word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BissScramble {
    /// The session word: 12 hex digits (the checksum is added) or 16 hex digits.
    pub key: Secret,
    /// Checksum handling. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<BissChecksum>)]
    pub checksum: BissChecksum,
    /// Which PIDs to scramble. Default: `av`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ScramblePids>)]
    pub pids: ScramblePids,
}

/// How an output is scrambled. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputScramble {
    /// BISS with a fixed session word.
    Biss(BissScramble),
}

/// What to do with the CA signalling (CA descriptors, ECM, EMM, CAT) of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaMode {
    /// `strip` when the input on air has `descramble`, otherwise `pass`.
    #[default]
    Auto,
    /// Remove the CA descriptors from the PMT and drop the ECM and EMM PIDs and the CAT.
    Strip,
    /// Forward the CA descriptors, the ECM PIDs, the CAT and the EMM PIDs.
    Pass,
}

/// A Simulcrypt `super_CAS_id`: eight hex digits, the `CA_system_id` (first four) followed by
/// the `CA_subsystem_id`.
///
/// Serialized as exactly eight uppercase hex digits; parsing accepts either case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SuperCasId(pub u32);

impl SuperCasId {
    /// The numeric value.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }

    /// The `CA_system_id` (the CAID in the CA descriptors).
    #[must_use]
    pub const fn ca_system_id(self) -> u16 {
        (self.0 >> 16) as u16
    }

    /// Parse exactly eight hex digits (either case).
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() == 8 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            u32::from_str_radix(text, 16)
                .map(Self)
                .map_err(|e| e.to_string())
        } else {
            Err(format!(
                "{text:?} is not a super_cas_id: use exactly eight hex digits, for example 7F010000"
            ))
        }
    }
}

impl std::fmt::Display for SuperCasId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:08X}", self.0)
    }
}

impl Serialize for SuperCasId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SuperCasId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(de::Error::custom)
    }
}

impl JsonSchema for SuperCasId {
    fn schema_name() -> Cow<'static, str> {
        "SuperCasId".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^[0-9A-Fa-f]{8}$",
            "description": "Simulcrypt super_CAS_id: exactly eight hex digits (CA_system_id and CA_subsystem_id), for example `7F010000`."
        })
    }
}

/// What a Simulcrypt service does when no ECM can be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CasFail {
    /// Scramble anyway with a control word nobody knows: viewers see nothing, nothing leaks.
    #[default]
    Closed,
    /// Send in clear until the ECM generator has answered once.
    Open,
}

/// The connection to the ECM generator (ECMG) of a CA system: ETSI TS 103 197 ECMG <=> SCS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ecmg {
    /// ECMG host name or IP address.
    pub host: String,
    /// ECMG TCP port.
    #[schemars(range(min = 1))]
    pub port: u16,
    /// `ECM_channel_id` of the channel gammity opens.
    pub channel_id: u16,
    /// `ECM_stream_id` of the first scrambled service (0 or 1); the next services count up.
    /// Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 1), transform = d::default_schema::<u16>)]
    pub first_stream_id: u16,
    /// Crypto period in seconds (at least the ECMG's `min_CP_duration`). Default: 10.
    #[serde(default = "d::cas_cp_s::get", skip_serializing_if = "d::cas_cp_s::is")]
    #[schemars(transform = d::cas_cp_s::schema)]
    #[schemars(range(min = 1, max = 3600))]
    pub cp_s: u32,
    /// Protocol version (2 or 3). Default: 3.
    #[serde(
        default = "d::cas_protocol_version::get",
        skip_serializing_if = "d::cas_protocol_version::is"
    )]
    #[schemars(transform = d::cas_protocol_version::schema)]
    #[schemars(range(min = 2, max = 3))]
    pub protocol_version: u8,
    /// Timeout of connecting and of every answer, in seconds. Default: 5.
    #[serde(
        default = "d::cas_timeout_s::get",
        skip_serializing_if = "d::cas_timeout_s::is"
    )]
    #[schemars(transform = d::cas_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
}

/// How an EMM generator delivers its `data_provision` messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmmgProtocol {
    /// Over the TCP connection of the channel.
    #[default]
    Tcp,
    /// As UDP datagrams to the same address and port.
    Udp,
}

/// Where gammity accepts the EMM generator (EMMG/PDG) of a CA system: ETSI TS 103 197
/// EMMG/PDG <=> MUX. The protocol has no authentication: keep it on a trusted network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Emmg {
    /// Address and port to listen on, for example `10.0.0.5:4001`. There is no default.
    pub listen: String,
    /// Delivery of `data_provision`. Default: `tcp`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EmmgProtocol>)]
    pub protocol: EmmgProtocol,
    /// Networks EMM generators may connect from. Empty: only loopback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<super::Cidr>,
    /// EMM PID in the output. Default: one from the range 0x1F00..=0x1FFE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 32, max = 8190))]
    pub pid: Option<u16>,
    /// Private data of the CA descriptor in the CAT, as hex. Default: none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub private_data: String,
    /// Most EMM bitrate taken from this generator, in kbit/s. Default: 100.
    #[serde(
        default = "d::cas_emm_max_kbps::get",
        skip_serializing_if = "d::cas_emm_max_kbps::is"
    )]
    #[schemars(transform = d::cas_emm_max_kbps::schema)]
    #[schemars(range(min = 1))]
    pub max_kbps: u32,
}

/// A conditional access system for DVB Simulcrypt scrambling: its ECM generator and,
/// optionally, its EMM generator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cas {
    /// CA system id, unique in the config; `scramble.cas[].id` refers to it.
    pub id: String,
    /// Free-form display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Disabled CA systems are not connected to; services that name one get no ECMs from it
    /// (and stay scrambled: fail-closed, or clear with `fail: "open"`).
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `super_CAS_id`: eight hex digits.
    pub super_cas_id: SuperCasId,
    /// Without ECMs: `closed` (default) scrambles with an unknown control word, `open` sends in
    /// clear.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CasFail>)]
    pub fail: CasFail,
    /// The ECM generator.
    pub ecmg: Ecmg,
    /// The EMM generator. Default: no EMMs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emmg: Option<Emmg>,
}

/// The scrambling algorithm of a Simulcrypt service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScrambleAlgorithm {
    /// DVB-CSA2.
    #[default]
    Csa,
}

/// One CA system of a Simulcrypt service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScrambleCas {
    /// Id of the CA system (`cas[].id`).
    pub id: String,
    /// ECM PID in the output. Default: one from the range 0x1F00..=0x1FFE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 32, max = 8190))]
    pub ecm_pid: Option<u16>,
    /// Access criteria passed to the ECMG with every control word, as hex. Default: none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub access_criteria: String,
    /// Private data of the CA descriptor in the PMT, as hex. Default: none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ecm_private_data: String,
}

/// DVB Simulcrypt scrambling of everything a stream (or a multiplex service) sends: CSA with
/// control words that change every crypto period, ECMs from the ECM generator of every CA
/// system, CA descriptors in the PMT and, with `emm`, EMMs and a CAT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scramble {
    /// Algorithm. Default: `csa` (the only value).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ScrambleAlgorithm>)]
    pub algorithm: ScrambleAlgorithm,
    /// Which elementary streams are scrambled. Default: `av`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ScramblePids>)]
    pub pids: ScramblePids,
    /// Also send the EMMs of the CA systems that have an EMM generator, with a CAT.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub emm: bool,
    /// The CA systems (Simulcrypt: every one gets the same control words and its own ECM
    /// PID).
    #[schemars(length(min = 1))]
    pub cas: Vec<ScrambleCas>,
}

/// Parses a hex string of whole bytes (either case); `None` when it is not one.
#[must_use]
pub fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}
