//! DVB adapters: one entry of `adapters[]` is one frontend tuned to one transponder.
//!
//! The tuning lives in a nested [`Tune`] object tagged by `system`, so the schema enforces
//! the right fields per delivery system (`pls` only exists on `dvbs2`, `plp_id` only on
//! `dvbt2`). Frequencies are in MHz (decimals allowed), symbol rates in kSym/s.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    cas::{CiDescramble, Descramble},
    defaults::{self as d, is_default},
    t2mi::T2mi,
};
use crate::secret::Secret;

/// Generates `get()` / `is()` / `schema()` for one defaulted field, like `defaults.rs`.
macro_rules! default_value {
    ($name:ident: $ty:ty = $val:expr) => {
        mod $name {
            pub(super) fn get() -> $ty {
                $val
            }

            pub(super) fn is(v: &$ty) -> bool {
                *v == $val
            }

            pub(super) fn schema(schema: &mut schemars::Schema) {
                schema.insert("default".to_owned(), serde_json::json!($val));
            }
        }
    };
}

default_value!(max_filters: u32 = 64);
default_value!(dvr_buffer_kb: u32 = 4096);
default_value!(lock_timeout_s: u32 = 10);
default_value!(relock_grace_s: u32 = 5);
default_value!(no_data_restart_s: u32 = 10);
default_value!(ci_delay_s: u32 = 0);
default_value!(satip_port: u16 = 554);
default_value!(satip_source: u8 = 1);
default_value!(satip_timeout_s: u32 = 5);

/// Lowest and highest intermediate frequency (MHz) a satellite tuner accepts.
pub const IF_MIN_MHZ: f64 = 950.0;
/// See [`IF_MIN_MHZ`].
pub const IF_MAX_MHZ: f64 = 2150.0;
/// Highest PLS code (the code is 18 bits wide).
pub const PLS_CODE_MAX: u32 = 262_143;

/// One DVB adapter: a frontend that stays tuned to one transponder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    /// Adapter id, unique in the config; streams refer to it from their `dvb` inputs.
    pub id: String,
    /// Free-form display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Disabled adapters are ignored (and streams referring to them get a warning).
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Backend kind. Default: `linux` (the DVB API of the Linux kernel).
    #[serde(rename = "type", default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AdapterType>)]
    pub kind: AdapterType,
    /// Number N of `/dev/dvb/adapterN`. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 63), transform = d::default_schema::<u32>)]
    pub adapter: u32,
    /// Number M of `/dev/dvb/adapterN/frontendM`. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 63), transform = d::default_schema::<u32>)]
    pub frontend: u32,
    /// Stable sysfs path of the card (from the devices listing). When set, it decides the
    /// `adapter` number at start-up: USB cards change number between boots. It is only
    /// compared with sysfs, never opened. A card with several tuners has one path for all of
    /// them: `device_index` (or else `adapter`) says which of its adapters this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_path: Option<String>,
    /// Which adapter of the card at `device_path` this is, counted from 0 in the order of the
    /// adapter numbers (an eight-tuner card has 0 to 7). Without it, the `adapter` number must
    /// be one of the card's adapters when the card has more than one. Requires `device_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 63))]
    pub device_index: Option<u32>,
    /// What to tune to. Required for `linux` and `satip` adapters; not allowed on `ci`
    /// adapters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tune: Option<Tune>,
    /// The SAT>IP server to use. Required for `satip` adapters, not allowed on the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satip: Option<Satip>,
    /// The LNB, satellite systems only. Default: a universal LNB. Ignored on `satip`
    /// adapters (the server drives the LNB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lnb: Option<Lnb>,
    /// DiSEqC switches, satellite systems only. Ignored on `satip` adapters (the server
    /// drives the switches; `satip.source` selects the satellite position).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diseqc: Option<Diseqc>,
    /// Hardware PID filtering: `auto` filters per PID and falls back to the whole TS,
    /// `on` is like `auto` but logs the fallback as a warning, `off` always takes the whole TS
    /// (budget mode).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PidFilterMode>)]
    pub pid_filter: PidFilterMode,
    /// Most PID filters to open before falling back to the whole TS. Default: 64.
    #[serde(default = "max_filters::get", skip_serializing_if = "max_filters::is")]
    #[schemars(range(min = 1, max = 256), transform = max_filters::schema)]
    pub max_filters: u32,
    /// Size of the kernel DVR buffer in KiB. Default: 4096.
    #[serde(
        default = "dvr_buffer_kb::get",
        skip_serializing_if = "dvr_buffer_kb::is"
    )]
    #[schemars(range(min = 64, max = 65536), transform = dvr_buffer_kb::schema)]
    pub dvr_buffer_kb: u32,
    /// Seconds to wait for lock after a tune before the adapter counts as not locked. Default: 10.
    #[serde(
        default = "lock_timeout_s::get",
        skip_serializing_if = "lock_timeout_s::is"
    )]
    #[schemars(range(min = 1, max = 600), transform = lock_timeout_s::schema)]
    pub lock_timeout_s: u32,
    /// Seconds to wait after lock is lost before a full retune (the frontend searches by
    /// itself meanwhile). Default: 5.
    #[serde(
        default = "relock_grace_s::get",
        skip_serializing_if = "relock_grace_s::is"
    )]
    #[schemars(range(min = 0, max = 600), transform = relock_grace_s::schema)]
    pub relock_grace_s: u32,
    /// Seconds without data from a locked, filtered adapter before it is restarted. Default: 10.
    #[serde(
        default = "no_data_restart_s::get",
        skip_serializing_if = "no_data_restart_s::is"
    )]
    #[schemars(range(min = 1, max = 3600), transform = no_data_restart_s::schema)]
    pub no_data_restart_s: u32,
    /// Which key source unlocks the channels of this adapter that set none of their own.
    /// Choose None to switch the global default off for them.
    ///
    /// The default for the `dvb` inputs of this adapter that have no `descramble` of their own:
    /// `biss`, `biss_e`, `ci` or `cam` (a `cam` input without a `pnr` descrambles the program
    /// the stream takes). `{ "type": "none" }` switches the global default off for them.
    /// Descrambling is only lawful for content you hold the rights to or have the provider's
    /// permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// The common interface: a CAM in the CI slot of this card (`linux`), or the CI card of
    /// a `ci` adapter. Without it the CA device is never opened. CI Plus is not supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<AdapterCi>,
    /// `ci` adapters: the multiplex whose transport stream goes through the CI card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplex: Option<String>,
    /// `ci` adapters: the most the CI card takes, in Mbit/s; the multiplex must stay below it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1.0, max = 1000.0))]
    pub bitrate_mbps: Option<f64>,
    /// Take the inner transport stream out of a T2-MI feed: the tuned transponder carries T2-MI
    /// on `pid` and the adapter delivers the stream of PLP `plp`. Not allowed on `ci` adapters.
    /// Untested on real hardware; see docs/dvb.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2mi: Option<T2mi>,
}

/// The common interface of an adapter (DVB-CI, EN 50221).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdapterCi {
    /// Use the CI slot. Default: true.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Number M of the CA device `/dev/dvb/adapterN/caM` (and of the TS device of a `ci`
    /// adapter). Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 15), transform = d::default_schema::<u32>)]
    pub device: u32,
    /// Most programs the module descrambles at once; programs beyond it get the status
    /// `ci_limit`. Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 64))]
    pub max_services: Option<u32>,
    /// How long to wait after the module was detected before the first request to it, because
    /// some modules ignore an early one. Default: 0.
    ///
    /// The first request is the `ca_pmt`.
    #[serde(default = "ci_delay_s::get", skip_serializing_if = "ci_delay_s::is")]
    #[schemars(range(min = 0, max = 60), transform = ci_delay_s::schema)]
    pub ca_delay_s: u32,
    /// Which device the transport stream goes through on a CI card. The name depends on the
    /// driver and has to be confirmed on the card (see docs/cas.md). Default: `ci`.
    ///
    /// The device node is `/dev/dvb/adapterN/<ts_node>M`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "ci"))]
    pub ts_node: Option<CiTsNode>,
}

impl Default for AdapterCi {
    fn default() -> Self {
        Self {
            enabled: true,
            device: 0,
            max_services: None,
            ca_delay_s: ci_delay_s::get(),
            ts_node: None,
        }
    }
}

/// The TS device node of a CI card (driver dependent, unconfirmed without hardware).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiTsNode {
    /// `/dev/dvb/adapterN/ciM`.
    #[default]
    Ci,
    /// `/dev/dvb/adapterN/secM` (older drivers).
    Sec,
}

impl CiTsNode {
    /// The node name without its number.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ci => "ci",
            Self::Sec => "sec",
        }
    }
}

impl Adapter {
    /// Whether the tuning is a satellite system (`dvbs`, `dvbs2`).
    #[must_use]
    pub fn is_satellite(&self) -> bool {
        self.tune.as_ref().is_some_and(Tune::is_satellite)
    }

    /// The `ci` section when it is enabled.
    #[must_use]
    pub fn ci_enabled(&self) -> Option<&AdapterCi> {
        self.ci.as_ref().filter(|c| c.enabled)
    }

    /// The descrambling of the `dvb` inputs without their own `descramble`: the configured
    /// one, and on a `ci` adapter CI descrambling.
    #[must_use]
    pub fn default_descramble(&self) -> Option<&Descramble> {
        static CI: Descramble = Descramble::Ci(CiDescramble {});
        match (&self.descramble, self.kind) {
            (Some(d), _) => Some(d),
            (None, AdapterType::Ci) => Some(&CI),
            (None, AdapterType::Linux | AdapterType::Satip) => None,
        }
    }

    /// The configured LNB, or a universal LNB when none is given.
    #[must_use]
    pub fn lnb_or_default(&self) -> Lnb {
        self.lnb.clone().unwrap_or_default()
    }
}

/// The backend that provides the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdapterType {
    /// A frontend of the Linux DVB API (`/dev/dvb`).
    #[default]
    Linux,
    /// An external CI card: a multiplex is written through it and read back descrambled
    /// (Astra's "external CI"). Needs `multiplex`, has no `tune`.
    Ci,
    /// A frontend of a SAT>IP server on the network (RTSP + RTP). Needs `satip` and `tune`.
    Satip,
}

/// The SAT>IP server of a `satip` adapter, and how to reach it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Satip {
    /// Host name or IP address of the server (no discovery: gammity does not use SSDP).
    pub host: String,
    /// RTSP port. Default: 554.
    #[serde(default = "satip_port::get", skip_serializing_if = "satip_port::is")]
    #[schemars(range(min = 1, max = 65535), transform = satip_port::schema)]
    pub port: u16,
    /// Satellite position (`src`), 1 to 255: 1 is the first DiSEqC position of the server.
    /// Satellite tunings only. Default: 1.
    #[serde(
        default = "satip_source::get",
        skip_serializing_if = "satip_source::is"
    )]
    #[schemars(range(min = 1, max = 255), transform = satip_source::schema)]
    pub source: u8,
    /// Frontend of the server to use (`fe`), 1 to 8. Default: the server picks one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 8))]
    pub fe: Option<u8>,
    /// How the stream reaches gammity: `udp` (RTP on two UDP ports) or `tcp` (RTP
    /// interleaved in the RTSP connection). Default: `udp`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SatipTransport>)]
    pub transport: SatipTransport,
    /// User name for Basic or Digest authentication, when the server asks for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password for Basic or Digest authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Seconds to wait for an RTSP response or the connection. Default: 5.
    #[serde(
        default = "satip_timeout_s::get",
        skip_serializing_if = "satip_timeout_s::is"
    )]
    #[schemars(range(min = 1, max = 60), transform = satip_timeout_s::schema)]
    pub timeout_s: u32,
}

/// How the RTP stream of a SAT>IP server reaches gammity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SatipTransport {
    /// RTP and RTCP on two UDP ports chosen by gammity (accepted only from the server).
    #[default]
    Udp,
    /// RTP interleaved in the RTSP TCP connection.
    Tcp,
}

/// How hardware PID filters are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PidFilterMode {
    /// Filter per PID; the whole TS when needed.
    #[default]
    Auto,
    /// Filter per PID; the fallback to the whole TS is logged as a warning.
    On,
    /// Always the whole TS (budget mode).
    Off,
}

// -- tuning ---------------------------------------------------------------------------------

/// What an adapter tunes to. The `system` key selects the variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "system", rename_all = "lowercase")]
pub enum Tune {
    /// DVB-S.
    Dvbs(DvbsTune),
    /// DVB-S2 (also tunes DVB-S transponders).
    Dvbs2(Dvbs2Tune),
    /// DVB-T.
    Dvbt(DvbtTune),
    /// DVB-T2.
    Dvbt2(Dvbt2Tune),
    /// DVB-C.
    Dvbc(DvbcTune),
}

impl Tune {
    /// The value of the `system` key.
    #[must_use]
    pub fn system(&self) -> &'static str {
        match self {
            Self::Dvbs(_) => "dvbs",
            Self::Dvbs2(_) => "dvbs2",
            Self::Dvbt(_) => "dvbt",
            Self::Dvbt2(_) => "dvbt2",
            Self::Dvbc(_) => "dvbc",
        }
    }

    /// The transponder or channel frequency in MHz (satellite: the downlink, before the LNB).
    #[must_use]
    pub fn frequency_mhz(&self) -> f64 {
        match self {
            Self::Dvbs(t) => t.frequency_mhz,
            Self::Dvbs2(t) => t.frequency_mhz,
            Self::Dvbt(t) => t.frequency_mhz,
            Self::Dvbt2(t) => t.frequency_mhz,
            Self::Dvbc(t) => t.frequency_mhz,
        }
    }

    /// Whether this is `dvbs` or `dvbs2`.
    #[must_use]
    pub fn is_satellite(&self) -> bool {
        matches!(self, Self::Dvbs(_) | Self::Dvbs2(_))
    }

    /// The polarization of a satellite tuning.
    #[must_use]
    pub fn polarization(&self) -> Option<Polarization> {
        match self {
            Self::Dvbs(t) => Some(t.polarization),
            Self::Dvbs2(t) => Some(t.polarization),
            _ => None,
        }
    }
}

/// DVB-S tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvbsTune {
    /// Transponder downlink frequency in MHz.
    pub frequency_mhz: f64,
    /// Polarization: `h`, `v`, `l` or `r`.
    pub polarization: Polarization,
    /// Symbol rate in kSym/s (1000-72000).
    pub symbol_rate: u32,
    /// Inner FEC. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Fec>)]
    pub fec: Fec,
}

/// DVB-S2 tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dvbs2Tune {
    /// Transponder downlink frequency in MHz.
    pub frequency_mhz: f64,
    /// Polarization: `h`, `v`, `l` or `r`.
    pub polarization: Polarization,
    /// Symbol rate in kSym/s (1000-72000).
    pub symbol_rate: u32,
    /// Inner FEC. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Fec>)]
    pub fec: Fec,
    /// Modulation. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SatModulation>)]
    pub modulation: SatModulation,
    /// Roll-off. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Rolloff>)]
    pub rolloff: Rolloff,
    /// Pilot symbols. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Pilot>)]
    pub pilot: Pilot,
    /// Input stream id (multistream, 0-255).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<u8>,
    /// Physical layer scrambling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pls: Option<Pls>,
}

/// DVB-T tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvbtTune {
    /// Channel centre frequency in MHz (42-870).
    pub frequency_mhz: f64,
    /// Channel bandwidth in MHz: 5, 6, 7 or 8. Omit for automatic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_mhz: Option<f64>,
    /// Modulation. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TerrModulation>)]
    pub modulation: TerrModulation,
    /// Code rate (high priority stream). Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Fec>)]
    pub fec: Fec,
    /// Transmission mode. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TransmissionMode>)]
    pub transmission_mode: TransmissionMode,
    /// Guard interval. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GuardInterval>)]
    pub guard_interval: GuardInterval,
    /// Hierarchy. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Hierarchy>)]
    pub hierarchy: Hierarchy,
}

/// DVB-T2 tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dvbt2Tune {
    /// Channel centre frequency in MHz (42-870).
    pub frequency_mhz: f64,
    /// Channel bandwidth in MHz: 1.7, 5, 6, 7, 8 or 10. Omit for automatic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_mhz: Option<f64>,
    /// Modulation. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TerrModulation>)]
    pub modulation: TerrModulation,
    /// Code rate. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Fec>)]
    pub fec: Fec,
    /// Transmission mode. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TransmissionMode>)]
    pub transmission_mode: TransmissionMode,
    /// Guard interval. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GuardInterval>)]
    pub guard_interval: GuardInterval,
    /// Hierarchy. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Hierarchy>)]
    pub hierarchy: Hierarchy,
    /// Physical layer pipe id (0-255).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plp_id: Option<u8>,
}

/// DVB-C tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DvbcTune {
    /// Channel frequency in MHz (42-1002).
    pub frequency_mhz: f64,
    /// Symbol rate in kSym/s (870-7200).
    pub symbol_rate: u32,
    /// Modulation. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CableModulation>)]
    pub modulation: CableModulation,
    /// Inner FEC: `auto` or `none`. Default: `auto`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Fec>)]
    pub fec: Fec,
    /// ITU-T J.83 annex. Default: `a`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Annex>)]
    pub annex: Annex,
}

/// Physical layer scrambling of a DVB-S2 transponder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pls {
    /// Whether `code` is a root or a gold code.
    pub mode: PlsMode,
    /// The code, 0-262143.
    #[schemars(range(min = 0, max = 262143))]
    pub code: u32,
}

/// How a PLS code is expressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlsMode {
    /// A root code (converted to the gold code the kernel wants).
    Root,
    /// A gold code.
    Gold,
}

/// Polarization of a satellite signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Polarization {
    /// Horizontal.
    H,
    /// Vertical.
    V,
    /// Circular left.
    L,
    /// Circular right.
    R,
}

impl Polarization {
    /// Whether the LNB needs the high voltage (18 V) for this polarization: horizontal and
    /// circular left.
    #[must_use]
    pub fn is_high_voltage(self) -> bool {
        matches!(self, Self::H | Self::L)
    }
}

/// Inner FEC / code rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum Fec {
    /// Detect automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// No FEC.
    #[serde(rename = "none")]
    None,
    /// 1/2.
    #[serde(rename = "1/2")]
    R1_2,
    /// 1/3 (DVB-S2).
    #[serde(rename = "1/3")]
    R1_3,
    /// 1/4 (DVB-S2).
    #[serde(rename = "1/4")]
    R1_4,
    /// 2/3.
    #[serde(rename = "2/3")]
    R2_3,
    /// 2/5 (DVB-S2).
    #[serde(rename = "2/5")]
    R2_5,
    /// 3/4.
    #[serde(rename = "3/4")]
    R3_4,
    /// 3/5 (DVB-S2, DVB-T2).
    #[serde(rename = "3/5")]
    R3_5,
    /// 4/5 (DVB-S2, DVB-T2).
    #[serde(rename = "4/5")]
    R4_5,
    /// 5/6.
    #[serde(rename = "5/6")]
    R5_6,
    /// 7/8.
    #[serde(rename = "7/8")]
    R7_8,
    /// 8/9 (DVB-S2).
    #[serde(rename = "8/9")]
    R8_9,
    /// 9/10 (DVB-S2).
    #[serde(rename = "9/10")]
    R9_10,
}

impl Fec {
    /// The value as written in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::R1_2 => "1/2",
            Self::R1_3 => "1/3",
            Self::R1_4 => "1/4",
            Self::R2_3 => "2/3",
            Self::R2_5 => "2/5",
            Self::R3_4 => "3/4",
            Self::R3_5 => "3/5",
            Self::R4_5 => "4/5",
            Self::R5_6 => "5/6",
            Self::R7_8 => "7/8",
            Self::R8_9 => "8/9",
            Self::R9_10 => "9/10",
        }
    }

    /// Whether the code rate exists on `system` (one of [`Tune::system`]).
    #[must_use]
    pub fn valid_for(self, system: &str) -> bool {
        let classic = matches!(
            self,
            Self::Auto | Self::R1_2 | Self::R2_3 | Self::R3_4 | Self::R5_6 | Self::R7_8
        );
        match system {
            "dvbs" | "dvbt" => classic,
            "dvbs2" => self != Self::None,
            "dvbt2" => classic || matches!(self, Self::R3_5 | Self::R4_5),
            "dvbc" => matches!(self, Self::Auto | Self::None),
            _ => false,
        }
    }
}

/// Modulation of a DVB-S2 transponder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum SatModulation {
    /// Detect automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// QPSK.
    #[serde(rename = "qpsk")]
    Qpsk,
    /// 8PSK.
    #[serde(rename = "8psk")]
    Psk8,
    /// 16APSK.
    #[serde(rename = "16apsk")]
    Apsk16,
    /// 32APSK.
    #[serde(rename = "32apsk")]
    Apsk32,
}

/// Roll-off factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum Rolloff {
    /// Detect automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// 0.35.
    #[serde(rename = "35")]
    R35,
    /// 0.25.
    #[serde(rename = "25")]
    R25,
    /// 0.20.
    #[serde(rename = "20")]
    R20,
}

/// Pilot symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Pilot {
    /// Detect automatically.
    #[default]
    Auto,
    /// Pilots present.
    On,
    /// No pilots.
    Off,
}

/// Modulation of a terrestrial channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerrModulation {
    /// Detect automatically.
    #[default]
    Auto,
    /// QPSK.
    Qpsk,
    /// 16-QAM.
    Qam16,
    /// 64-QAM.
    Qam64,
    /// 256-QAM (DVB-T2 only).
    Qam256,
}

/// Modulation of a cable channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CableModulation {
    /// Detect automatically.
    #[default]
    Auto,
    /// 16-QAM.
    Qam16,
    /// 32-QAM.
    Qam32,
    /// 64-QAM.
    Qam64,
    /// 128-QAM.
    Qam128,
    /// 256-QAM.
    Qam256,
}

/// OFDM transmission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum TransmissionMode {
    /// Detect automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// 1k (DVB-T2).
    #[serde(rename = "1k")]
    K1,
    /// 2k.
    #[serde(rename = "2k")]
    K2,
    /// 4k (DVB-T).
    #[serde(rename = "4k")]
    K4,
    /// 8k.
    #[serde(rename = "8k")]
    K8,
    /// 16k (DVB-T2).
    #[serde(rename = "16k")]
    K16,
    /// 32k (DVB-T2).
    #[serde(rename = "32k")]
    K32,
}

impl TransmissionMode {
    /// Whether the mode exists on `system` (`dvbt` or `dvbt2`).
    #[must_use]
    pub fn valid_for(self, system: &str) -> bool {
        match self {
            Self::Auto => true,
            Self::K2 | Self::K8 => true,
            Self::K4 => system == "dvbt",
            Self::K1 | Self::K16 | Self::K32 => system == "dvbt2",
        }
    }
}

/// OFDM guard interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum GuardInterval {
    /// Detect automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// 1/32.
    #[serde(rename = "1/32")]
    G1_32,
    /// 1/16.
    #[serde(rename = "1/16")]
    G1_16,
    /// 1/8.
    #[serde(rename = "1/8")]
    G1_8,
    /// 1/4.
    #[serde(rename = "1/4")]
    G1_4,
    /// 1/128 (DVB-T2).
    #[serde(rename = "1/128")]
    G1_128,
    /// 19/128 (DVB-T2).
    #[serde(rename = "19/128")]
    G19_128,
    /// 19/256 (DVB-T2).
    #[serde(rename = "19/256")]
    G19_256,
}

impl GuardInterval {
    /// Whether the interval exists on `system` (`dvbt` or `dvbt2`).
    #[must_use]
    pub fn valid_for(self, system: &str) -> bool {
        match self {
            Self::Auto | Self::G1_32 | Self::G1_16 | Self::G1_8 | Self::G1_4 => true,
            Self::G1_128 | Self::G19_128 | Self::G19_256 => system == "dvbt2",
        }
    }
}

/// OFDM hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum Hierarchy {
    /// Detect automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// No hierarchy.
    #[serde(rename = "none")]
    None,
    /// Alpha 1.
    #[serde(rename = "1")]
    A1,
    /// Alpha 2.
    #[serde(rename = "2")]
    A2,
    /// Alpha 4.
    #[serde(rename = "4")]
    A4,
}

/// ITU-T J.83 annex of a cable channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Annex {
    /// Annex A (Europe).
    #[default]
    A,
    /// Annex B (North America).
    B,
    /// Annex C (Japan).
    C,
}

// -- LNB and DiSEqC ---------------------------------------------------------------------------

/// The LNB of a satellite adapter.
///
/// A `universal` LNB (9750/10600 MHz, switching at 11700 MHz) is the default; `lof1`, `lof2`
/// and `slof` override the values of the type. High band starts at `slof`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lnb {
    /// LNB type. Default: `universal`.
    #[serde(rename = "type", default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LnbType>)]
    pub kind: LnbType,
    /// Low band local oscillator frequency in MHz (required for `single`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lof1: Option<f64>,
    /// High band local oscillator frequency in MHz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lof2: Option<f64>,
    /// Frequency in MHz where the high band starts. Needs `lof2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slof: Option<f64>,
    /// LNB supply voltage. Default: `auto` (13 V for V and R, 18 V for H and L). `off` is for
    /// a multiswitch or a shared LNB.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LnbVoltage>)]
    pub voltage: LnbVoltage,
    /// 22 kHz tone. Default: `auto` (on in the high band).
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LnbTone>)]
    pub tone: LnbTone,
    /// Add 1 V to the supply voltage, to compensate losses on long cables.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub high_voltage: bool,
    /// Tune through a Unicable I (EN 50494) or Unicable II / JESS (EN 50607) LNB or multiswitch.
    /// Exclusive with `diseqc`, `voltage` and `tone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unicable: Option<Unicable>,
}

/// Unicable (single cable distribution) settings of an adapter.
///
/// The adapter asks the ODU (outdoor unit) to put a transponder on a user band, then tunes to
/// the user band frequency. Untested on hardware.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unicable {
    /// 1 for Unicable I (EN 50494), 2 for Unicable II / JESS (EN 50607).
    #[schemars(range(min = 1, max = 2))]
    pub version: u8,
    /// The user band (SCR) number given to this tuner: 1-8 for version 1, 1-32 for version 2.
    #[schemars(range(min = 1, max = 32))]
    pub scr: u8,
    /// The centre frequency of the user band in MHz (from the installation manual).
    pub frequency_mhz: f64,
    /// The satellite position: `"a"` or `"b"` (version 1), or 1-64 (version 2; 1 and 2 also
    /// work for version 1).
    pub position: UnicablePosition,
    /// The PIN of the user band, 0-255, if the ODU is protected with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 255))]
    pub pin: Option<u8>,
}

/// The satellite position of a Unicable tuner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum UnicablePosition {
    /// A position number, 1-64.
    Number(u8),
    /// Position A or B.
    Letter(UnicableLetter),
}

/// Position A or B of a Unicable I ODU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnicableLetter {
    /// Position A (number 1).
    A,
    /// Position B (number 2).
    B,
}

impl UnicablePosition {
    /// The position as a zero-based index (A and 1: 0, B and 2: 1).
    #[must_use]
    pub fn index(self) -> u8 {
        match self {
            Self::Number(n) => n.saturating_sub(1),
            Self::Letter(UnicableLetter::A) => 0,
            Self::Letter(UnicableLetter::B) => 1,
        }
    }
}

/// The kind of LNB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LnbType {
    /// Universal Ku-band LNB: 9750 / 10600 MHz, switching at 11700 MHz.
    #[default]
    Universal,
    /// C-band LNB: 5150 MHz, inverted spectrum.
    CBand,
    /// A single local oscillator: set `lof1`.
    Single,
}

/// LNB supply voltage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum LnbVoltage {
    /// 13 V for V and R, 18 V for H and L.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// Always 13 V.
    #[serde(rename = "13")]
    V13,
    /// Always 18 V.
    #[serde(rename = "18")]
    V18,
    /// No supply voltage.
    #[serde(rename = "off")]
    Off,
}

/// The 22 kHz tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LnbTone {
    /// On in the high band.
    #[default]
    Auto,
    /// Always on.
    On,
    /// Always off.
    Off,
}

/// The local oscillators of an LNB, resolved from its type and overrides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LnbBands {
    /// Low band local oscillator in MHz.
    pub lof1: f64,
    /// High band: local oscillator and the frequency where it starts, both in MHz.
    pub high: Option<(f64, f64)>,
}

/// Which band a frequency uses and the resulting intermediate frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BandChoice {
    /// The local oscillator in MHz.
    pub lof_mhz: f64,
    /// Whether the high band is used.
    pub high_band: bool,
    /// The intermediate frequency in MHz: `|frequency - lof|`.
    pub if_mhz: f64,
}

impl Lnb {
    /// The resolved local oscillators; `None` for a `single` LNB without `lof1`.
    #[must_use]
    pub fn bands(&self) -> Option<LnbBands> {
        let (lof1, lof2, slof) = match self.kind {
            LnbType::Universal => (Some(9750.0), Some(10600.0), Some(11700.0)),
            LnbType::CBand => (Some(5150.0), None, None),
            LnbType::Single => (None, None, None),
        };
        let lof1 = self.lof1.or(lof1)?;
        let high = match (self.lof2.or(lof2), self.slof.or(slof)) {
            (Some(lof2), Some(slof)) => Some((lof2, slof)),
            _ => None,
        };
        Some(LnbBands { lof1, high })
    }
}

impl LnbBands {
    /// The band and intermediate frequency for a transponder at `frequency_mhz`.
    #[must_use]
    pub fn select(&self, frequency_mhz: f64) -> BandChoice {
        let (lof_mhz, high_band) = match self.high {
            Some((lof2, slof)) if frequency_mhz >= slof => (lof2, true),
            _ => (self.lof1, false),
        };
        BandChoice {
            lof_mhz,
            high_band,
            if_mhz: (frequency_mhz - lof_mhz).abs(),
        }
    }
}

/// DiSEqC switches in front of the LNB.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Diseqc {
    /// Port of a committed (DiSEqC 1.0) switch, 1-4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 4))]
    pub committed: Option<u8>,
    /// Port of an uncommitted (DiSEqC 1.1) switch, 1-16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 16))]
    pub uncommitted: Option<u8>,
    /// Tone burst (mini-DiSEqC) satellite position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_burst: Option<ToneBurst>,
    /// Times each computed command is repeated. Default: 0.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(min = 0, max = 3), transform = d::default_schema::<u8>)]
    pub repeats: u8,
    /// Which switch is addressed first in a cascade. Default: `uncommitted_first`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<DiseqcOrder>)]
    pub order: DiseqcOrder,
    /// Raw commands as hex strings of 3 to 6 bytes (for example `"E0 10 38 F0"`), sent as
    /// given instead of the computed `committed`/`uncommitted` commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw: Vec<String>,
}

/// Tone burst position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToneBurst {
    /// Satellite A (unmodulated burst).
    A,
    /// Satellite B (modulated burst).
    B,
}

/// The order of the committed and uncommitted switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiseqcOrder {
    /// The uncommitted (1.1) switch first, then the committed (1.0) one.
    #[default]
    UncommittedFirst,
    /// The committed switch first.
    CommittedFirst,
}

/// Parses a raw DiSEqC command: hex digits, optionally separated by whitespace, 3 to 6 bytes.
///
/// # Errors
///
/// Returns a message when the text is not hex, has an odd number of digits or has the wrong
/// length.
pub fn parse_hex_command(text: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty() {
        return Err("must not be empty".to_owned());
    }
    if let Some(bad) = digits.iter().find(|c| !c.is_ascii_hexdigit()) {
        return Err(format!("{bad:?} is not a hex digit"));
    }
    if !digits.len().is_multiple_of(2) {
        return Err("needs an even number of hex digits".to_owned());
    }
    let bytes: Vec<u8> = digits
        .chunks(2)
        .filter_map(|pair| {
            let s: String = pair.iter().collect();
            u8::from_str_radix(&s, 16).ok()
        })
        .collect();
    if !(3..=6).contains(&bytes.len()) {
        return Err(format!(
            "must be 3 to 6 bytes (got {} byte{})",
            bytes.len(),
            if bytes.len() == 1 { "" } else { "s" }
        ));
    }
    Ok(bytes)
}

impl Diseqc {
    /// The raw commands as bytes. Entries that do not parse are skipped (validation reports
    /// them).
    #[must_use]
    pub fn raw_commands(&self) -> Vec<Vec<u8>> {
        self.raw
            .iter()
            .filter_map(|r| parse_hex_command(r).ok())
            .collect()
    }
}
