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
    /// Server protocol; only `newcamd` exists.
    #[serde(rename = "type")]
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
    /// The 14-byte DES key of the connection: 28 hex digits. There is no default key.
    pub des_key: Secret,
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

/// Descrambling with control words from one or more softcams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CamDescramble {
    /// Ids of the softcams (`softcam[].id`) to ask, in order of preference.
    #[schemars(length(min = 1))]
    pub cams: Vec<String>,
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
