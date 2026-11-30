//! From config to DVB API v5 properties: the pure part of tuning.
//!
//! [`prepare`] turns an [`Adapter`] into [`Prepared`]: the ordered [`DtvProp`] list for
//! `FE_SET_PROPERTY` (units as the kernel wants them), and for satellites the LNB setup
//! ([`SatSetup`]) that the DiSEqC sequence is built from. Nothing here touches a device.

use gammity_config::model::{
    Adapter, AdapterType, Annex, CableModulation, Diseqc, DvbcTune, Dvbs2Tune, DvbsTune, Dvbt2Tune,
    DvbtTune, Fec, GuardInterval, Hierarchy, IF_MAX_MHZ, IF_MIN_MHZ, Lnb, LnbTone, LnbVoltage,
    PLS_CODE_MAX, Pilot, Pls, PlsMode, Polarization, Rolloff, SatModulation, TerrModulation,
    TransmissionMode, Tune,
};
use serde::{Deserialize, Serialize};

use crate::backend::{SecStep, Voltage};
use crate::{diseqc, unicable::Plan as UnicablePlan};

/// The delivery system of the frontend (`DTV_DELIVERY_SYSTEM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DeliverySystem {
    /// DVB-S.
    #[serde(rename = "dvbs")]
    DvbS,
    /// DVB-S2.
    #[serde(rename = "dvbs2")]
    DvbS2,
    /// DVB-T.
    #[serde(rename = "dvbt")]
    DvbT,
    /// DVB-T2.
    #[serde(rename = "dvbt2")]
    DvbT2,
    /// DVB-C, ITU-T J.83 annex A.
    #[serde(rename = "dvbc_annex_a")]
    DvbCAnnexA,
    /// DVB-C, annex B.
    #[serde(rename = "dvbc_annex_b")]
    DvbCAnnexB,
    /// DVB-C, annex C.
    #[serde(rename = "dvbc_annex_c")]
    DvbCAnnexC,
}

impl DeliverySystem {
    /// Every delivery system.
    pub const ALL: [Self; 7] = [
        Self::DvbS,
        Self::DvbS2,
        Self::DvbT,
        Self::DvbT2,
        Self::DvbCAnnexA,
        Self::DvbCAnnexB,
        Self::DvbCAnnexC,
    ];

    /// Whether this is a satellite system (frequencies are intermediate frequencies in kHz).
    #[must_use]
    pub fn is_satellite(self) -> bool {
        matches!(self, Self::DvbS | Self::DvbS2)
    }

    /// The system a config tuning needs.
    #[must_use]
    pub fn of(tune: &Tune) -> Self {
        match tune {
            Tune::Dvbs(_) => Self::DvbS,
            Tune::Dvbs2(_) => Self::DvbS2,
            Tune::Dvbt(_) => Self::DvbT,
            Tune::Dvbt2(_) => Self::DvbT2,
            Tune::Dvbc(t) => match t.annex {
                Annex::A => Self::DvbCAnnexA,
                Annex::B => Self::DvbCAnnexB,
                Annex::C => Self::DvbCAnnexC,
            },
        }
    }
}

/// `DTV_MODULATION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modulation {
    /// Detect automatically (`QAM_AUTO`).
    Auto,
    /// QPSK.
    Qpsk,
    /// 8PSK.
    Psk8,
    /// 16APSK.
    Apsk16,
    /// 32APSK.
    Apsk32,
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

/// `DTV_INVERSION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inversion {
    /// Detect automatically.
    Auto,
}

/// One DVB API v5 property, in the unit the kernel takes.
///
/// A tune is `DTV_CLEAR`, then these in order, then `DTV_TUNE`; the backend adds the first and
/// last. Properties at their kernel default after `DTV_CLEAR` are left out (no stream id, no
/// bandwidth: automatic).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DtvProp {
    /// `DTV_DELIVERY_SYSTEM`.
    DeliverySystem(DeliverySystem),
    /// `DTV_FREQUENCY`: kHz and the intermediate frequency (after the LNB) for satellite,
    /// Hz for terrestrial and cable.
    Frequency(u32),
    /// `DTV_SYMBOL_RATE` in symbols per second.
    SymbolRate(u32),
    /// `DTV_INNER_FEC`.
    InnerFec(Fec),
    /// `DTV_MODULATION`.
    Modulation(Modulation),
    /// `DTV_ROLLOFF`.
    Rolloff(Rolloff),
    /// `DTV_PILOT`.
    Pilot(Pilot),
    /// `DTV_INVERSION`.
    Inversion(Inversion),
    /// `DTV_STREAM_ID`: the DVB-S2 input stream id or the DVB-T2 PLP id.
    StreamId(u32),
    /// `DTV_SCRAMBLING_SEQUENCE_INDEX`: the DVB-S2 PLS gold code.
    ScramblingSequenceIndex(u32),
    /// `DTV_BANDWIDTH_HZ`.
    BandwidthHz(u32),
    /// `DTV_TRANSMISSION_MODE`.
    TransmissionMode(TransmissionMode),
    /// `DTV_GUARD_INTERVAL`.
    GuardInterval(GuardInterval),
    /// `DTV_HIERARCHY`.
    Hierarchy(Hierarchy),
    /// `DTV_CODE_RATE_HP`.
    CodeRateHp(Fec),
    /// `DTV_CODE_RATE_LP`.
    CodeRateLp(Fec),
}

/// What to tune to, as handed to [`crate::Tuner::tune`].
#[derive(Debug, Clone, PartialEq)]
pub struct TuneProps {
    /// The delivery system.
    pub system: DeliverySystem,
    /// The properties to set, in order.
    pub props: Vec<DtvProp>,
    /// The frequency as configured, in kHz: the transponder downlink for satellite (before the
    /// LNB), the channel frequency for terrestrial and cable. Backends that cannot use the
    /// intermediate frequency (SAT>IP) and the fake backend use this.
    pub transponder_khz: u32,
    /// The polarization of a satellite tuning.
    pub polarization: Option<Polarization>,
}

impl TuneProps {
    /// The value of the first property that matches `pick`.
    fn find<T>(&self, pick: impl Fn(&DtvProp) -> Option<T>) -> Option<T> {
        self.props.iter().find_map(pick)
    }

    /// The `DTV_FREQUENCY` value.
    #[must_use]
    pub fn frequency(&self) -> Option<u32> {
        self.find(|p| match p {
            DtvProp::Frequency(f) => Some(*f),
            _ => None,
        })
    }

    /// The `DTV_SCRAMBLING_SEQUENCE_INDEX` value.
    #[must_use]
    pub fn scrambling_sequence_index(&self) -> Option<u32> {
        self.find(|p| match p {
            DtvProp::ScramblingSequenceIndex(v) => Some(*v),
            _ => None,
        })
    }
}

/// The LNB side of a satellite tune.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SatSetup {
    /// The intermediate frequency in kHz, as sent to the frontend.
    pub if_khz: u32,
    /// Whether the high band is used.
    pub high_band: bool,
    /// The polarization.
    pub polarization: Polarization,
    /// The supply voltage to set.
    pub voltage: Voltage,
    /// Whether the 22 kHz tone is on after the DiSEqC commands.
    pub tone: bool,
    /// Whether to add 1 V to the supply voltage.
    pub high_voltage: bool,
}

/// An adapter ready to tune: the properties and, for satellites, the SEC setup.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// What to tune to.
    pub props: TuneProps,
    /// The LNB setup (satellite systems only).
    pub sat: Option<SatSetup>,
    /// The DiSEqC settings (satellite systems only).
    pub diseqc: Option<Diseqc>,
    /// The Unicable plan, when the LNB is a Unicable one (replaces the DiSEqC sequence).
    pub unicable: Option<UnicablePlan>,
}

impl Prepared {
    /// The steps to run before the tune (empty for terrestrial and cable). `first_tune` is
    /// true for the first tune after the frontend was opened: switches need longer to settle.
    #[must_use]
    pub fn sec_sequence(&self, first_tune: bool) -> Vec<SecStep> {
        let Some(sat) = self.sat.as_ref() else {
            return Vec::new();
        };
        match &self.unicable {
            Some(plan) => plan.sec_sequence(sat.high_voltage),
            None => diseqc::sec_sequence(sat, self.diseqc.as_ref(), first_tune),
        }
    }
}

/// Why an adapter cannot be turned into properties. Validated configs never hit these.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ParamError {
    /// A single LNB without `lof1`.
    #[error("the LNB has no lof1")]
    NoLof,
    /// The intermediate frequency is outside what the tuner accepts.
    #[error("intermediate frequency {if_mhz} MHz is outside {IF_MIN_MHZ}-{IF_MAX_MHZ} MHz")]
    IntermediateFrequency {
        /// The computed intermediate frequency in MHz.
        if_mhz: f64,
    },
    /// The frequency is not a positive, finite number.
    #[error("invalid frequency {0} MHz")]
    Frequency(f64),
    /// A PLS root code outside 1..=262143 (root 0 does not exist).
    #[error("PLS root code {0} does not exist")]
    PlsRoot(u32),
    /// A PLS code above 262143.
    #[error("PLS code {0} is out of range")]
    PlsCode(u32),
    /// An unusable bandwidth.
    #[error("invalid bandwidth {0} MHz")]
    Bandwidth(f64),
    /// The adapter has no tuning (a `ci` adapter).
    #[error("the adapter has no tuning")]
    NoTune,
    /// The Unicable command does not fit the configured version.
    #[error("Unicable: {0}")]
    Unicable(#[from] crate::unicable::CommandError),
}

/// Builds the properties and the SEC setup for `adapter`.
///
/// # Errors
///
/// Returns a [`ParamError`] for values a validated config cannot contain.
pub fn prepare(adapter: &Adapter) -> Result<Prepared, ParamError> {
    let tune = adapter.tune.as_ref().ok_or(ParamError::NoTune)?;
    let system = DeliverySystem::of(tune);
    let transponder_khz =
        to_u32(tune.frequency_mhz() * 1000.0).ok_or(ParamError::Frequency(tune.frequency_mhz()))?;
    // A SAT>IP server drives the LNB and the switches itself: no SEC sequence, and the
    // properties carry the transponder frequency (the backend builds a query from them).
    let remote_lnb = adapter.kind == AdapterType::Satip;
    let mut unicable = None;
    let (props, sat, diseqc) = match tune {
        Tune::Dvbs(t) if remote_lnb => (dvbs_props(t, transponder_khz), None, None),
        Tune::Dvbs2(t) if remote_lnb => (dvbs2_props(t, transponder_khz)?, None, None),
        Tune::Dvbs(t) => {
            let lnb = adapter.lnb_or_default();
            let sat = sat_setup(t.frequency_mhz, t.polarization, &lnb)?;
            unicable = unicable_plan(&lnb, &sat)?;
            let if_khz = unicable.map_or(sat.if_khz, |p| p.user_band_khz);
            (dvbs_props(t, if_khz), Some(sat), adapter.diseqc.clone())
        }
        Tune::Dvbs2(t) => {
            let lnb = adapter.lnb_or_default();
            let sat = sat_setup(t.frequency_mhz, t.polarization, &lnb)?;
            unicable = unicable_plan(&lnb, &sat)?;
            let if_khz = unicable.map_or(sat.if_khz, |p| p.user_band_khz);
            (dvbs2_props(t, if_khz)?, Some(sat), adapter.diseqc.clone())
        }
        Tune::Dvbt(t) => (dvbt_props(t)?, None, None),
        Tune::Dvbt2(t) => (dvbt2_props(t)?, None, None),
        Tune::Dvbc(t) => (dvbc_props(t, system)?, None, None),
    };
    Ok(Prepared {
        props: TuneProps {
            system,
            props,
            transponder_khz,
            polarization: tune.polarization(),
        },
        sat,
        diseqc,
        unicable,
    })
}

/// The Unicable plan of a satellite tune, when the LNB has a `unicable` section.
fn unicable_plan(lnb: &Lnb, sat: &SatSetup) -> Result<Option<UnicablePlan>, ParamError> {
    lnb.unicable
        .as_ref()
        .map(|u| UnicablePlan::new(u, sat))
        .transpose()
        .map_err(ParamError::from)
}

/// The LNB arithmetic for a transponder: band, intermediate frequency, voltage and tone.
///
/// The high band starts at the LNB's switch frequency (inclusive). The intermediate frequency
/// is `|frequency - lof|`, so a C-band LNB (LOF above the signal) gives the inverted spectrum
/// without further ado. Voltage is 13 V for vertical and circular right, 18 V for horizontal
/// and circular left, unless the LNB config forces it.
///
/// # Errors
///
/// [`ParamError::NoLof`] for a single LNB without `lof1`,
/// [`ParamError::IntermediateFrequency`] outside 950-2150 MHz.
pub fn sat_setup(
    frequency_mhz: f64,
    polarization: Polarization,
    lnb: &Lnb,
) -> Result<SatSetup, ParamError> {
    if !frequency_mhz.is_finite() || frequency_mhz <= 0.0 {
        return Err(ParamError::Frequency(frequency_mhz));
    }
    let bands = lnb.bands().ok_or(ParamError::NoLof)?;
    let choice = bands.select(frequency_mhz);
    if choice.if_mhz < IF_MIN_MHZ || choice.if_mhz > IF_MAX_MHZ {
        return Err(ParamError::IntermediateFrequency {
            if_mhz: choice.if_mhz,
        });
    }
    let voltage = match lnb.voltage {
        LnbVoltage::Auto if polarization.is_high_voltage() => Voltage::V18,
        LnbVoltage::Auto | LnbVoltage::V13 => Voltage::V13,
        LnbVoltage::V18 => Voltage::V18,
        LnbVoltage::Off => Voltage::Off,
    };
    let tone = match lnb.tone {
        LnbTone::Auto => choice.high_band,
        LnbTone::On => true,
        LnbTone::Off => false,
    };
    Ok(SatSetup {
        if_khz: to_u32(choice.if_mhz * 1000.0).ok_or(ParamError::Frequency(choice.if_mhz))?,
        high_band: choice.high_band,
        polarization,
        voltage,
        tone,
        high_voltage: lnb.high_voltage,
    })
}

fn dvbs_props(t: &DvbsTune, if_khz: u32) -> Vec<DtvProp> {
    vec![
        DtvProp::DeliverySystem(DeliverySystem::DvbS),
        DtvProp::Frequency(if_khz),
        DtvProp::SymbolRate(symbol_rate(t.symbol_rate)),
        DtvProp::InnerFec(t.fec),
        DtvProp::Modulation(Modulation::Qpsk),
        DtvProp::Inversion(Inversion::Auto),
    ]
}

fn dvbs2_props(t: &Dvbs2Tune, if_khz: u32) -> Result<Vec<DtvProp>, ParamError> {
    let mut props = vec![
        DtvProp::DeliverySystem(DeliverySystem::DvbS2),
        DtvProp::Frequency(if_khz),
        DtvProp::SymbolRate(symbol_rate(t.symbol_rate)),
        DtvProp::InnerFec(t.fec),
        DtvProp::Modulation(match t.modulation {
            SatModulation::Auto => Modulation::Auto,
            SatModulation::Qpsk => Modulation::Qpsk,
            SatModulation::Psk8 => Modulation::Psk8,
            SatModulation::Apsk16 => Modulation::Apsk16,
            SatModulation::Apsk32 => Modulation::Apsk32,
        }),
        DtvProp::Rolloff(t.rolloff),
        DtvProp::Pilot(t.pilot),
        DtvProp::Inversion(Inversion::Auto),
    ];
    if let Some(id) = t.stream_id {
        props.push(DtvProp::StreamId(id.into()));
    }
    if let Some(pls) = &t.pls {
        props.push(DtvProp::ScramblingSequenceIndex(pls_gold_code(pls)?));
    }
    Ok(props)
}

/// The properties shared by DVB-T and DVB-T2, after the system and the frequency.
fn ofdm_props(
    props: &mut Vec<DtvProp>,
    bandwidth_mhz: Option<f64>,
    modulation: TerrModulation,
    fec: Fec,
    (mode, guard, hierarchy): (TransmissionMode, GuardInterval, Hierarchy),
) -> Result<(), ParamError> {
    props.push(DtvProp::Modulation(match modulation {
        TerrModulation::Auto => Modulation::Auto,
        TerrModulation::Qpsk => Modulation::Qpsk,
        TerrModulation::Qam16 => Modulation::Qam16,
        TerrModulation::Qam64 => Modulation::Qam64,
        TerrModulation::Qam256 => Modulation::Qam256,
    }));
    props.push(DtvProp::Inversion(Inversion::Auto));
    if let Some(bw) = bandwidth_mhz {
        let hz = to_u32(bw * 1_000_000.0)
            .filter(|hz| *hz > 0)
            .ok_or(ParamError::Bandwidth(bw))?;
        props.push(DtvProp::BandwidthHz(hz));
    }
    props.push(DtvProp::TransmissionMode(mode));
    props.push(DtvProp::GuardInterval(guard));
    props.push(DtvProp::Hierarchy(hierarchy));
    props.push(DtvProp::CodeRateHp(fec));
    props.push(DtvProp::CodeRateLp(fec));
    Ok(())
}

fn dvbt_props(t: &DvbtTune) -> Result<Vec<DtvProp>, ParamError> {
    let mut props = vec![
        DtvProp::DeliverySystem(DeliverySystem::DvbT),
        DtvProp::Frequency(hz(t.frequency_mhz)?),
    ];
    ofdm_props(
        &mut props,
        t.bandwidth_mhz,
        t.modulation,
        t.fec,
        (t.transmission_mode, t.guard_interval, t.hierarchy),
    )?;
    Ok(props)
}

fn dvbt2_props(t: &Dvbt2Tune) -> Result<Vec<DtvProp>, ParamError> {
    let mut props = vec![
        DtvProp::DeliverySystem(DeliverySystem::DvbT2),
        DtvProp::Frequency(hz(t.frequency_mhz)?),
    ];
    ofdm_props(
        &mut props,
        t.bandwidth_mhz,
        t.modulation,
        t.fec,
        (t.transmission_mode, t.guard_interval, t.hierarchy),
    )?;
    if let Some(plp) = t.plp_id {
        props.push(DtvProp::StreamId(plp.into()));
    }
    Ok(props)
}

fn dvbc_props(t: &DvbcTune, system: DeliverySystem) -> Result<Vec<DtvProp>, ParamError> {
    Ok(vec![
        DtvProp::DeliverySystem(system),
        DtvProp::Frequency(hz(t.frequency_mhz)?),
        DtvProp::SymbolRate(symbol_rate(t.symbol_rate)),
        DtvProp::InnerFec(t.fec),
        DtvProp::Modulation(match t.modulation {
            CableModulation::Auto => Modulation::Auto,
            CableModulation::Qam16 => Modulation::Qam16,
            CableModulation::Qam32 => Modulation::Qam32,
            CableModulation::Qam64 => Modulation::Qam64,
            CableModulation::Qam128 => Modulation::Qam128,
            CableModulation::Qam256 => Modulation::Qam256,
        }),
        DtvProp::Inversion(Inversion::Auto),
    ])
}

/// kSym/s to symbols per second.
fn symbol_rate(ksym: u32) -> u32 {
    ksym.saturating_mul(1000)
}

/// MHz to Hz.
fn hz(mhz: f64) -> Result<u32, ParamError> {
    to_u32(mhz * 1_000_000.0).ok_or(ParamError::Frequency(mhz))
}

/// A non-negative, finite number rounded to `u32`; `None` when it does not fit.
fn to_u32(value: f64) -> Option<u32> {
    let rounded = value.round();
    if rounded.is_finite() && (0.0..=f64::from(u32::MAX)).contains(&rounded) {
        // The range check makes the cast exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(rounded as u32)
    } else {
        None
    }
}

/// The gold code the kernel wants (`DTV_SCRAMBLING_SEQUENCE_INDEX`) for a configured PLS.
///
/// # Errors
///
/// A code above 262143, or the root code 0 (which no gold code maps to).
pub fn pls_gold_code(pls: &Pls) -> Result<u32, ParamError> {
    if pls.code > PLS_CODE_MAX {
        return Err(ParamError::PlsCode(pls.code));
    }
    match pls.mode {
        PlsMode::Gold => Ok(pls.code),
        PlsMode::Root => root_to_gold(pls.code),
    }
}

/// Converts a PLS root code to the gold code: the number of shifts of the 18-bit LFSR of
/// the DVB-S2 scrambler (`x(i+18) = x(i+7) + x(i)`) from its initial state (1) to the root.
///
/// # Errors
///
/// [`ParamError::PlsRoot`] for 0 and for values above 262143: no gold code leads to them.
pub fn root_to_gold(root: u32) -> Result<u32, ParamError> {
    let mut state: u32 = 1;
    for gold in 0..=PLS_CODE_MAX {
        if state == root {
            return Ok(gold);
        }
        state = (((state ^ (state >> 7)) & 1) << 17) | (state >> 1);
    }
    Err(ParamError::PlsRoot(root))
}

/// The root code of a gold code (the inverse of [`root_to_gold`]).
#[must_use]
pub fn gold_to_root(gold: u32) -> u32 {
    let mut state: u32 = 1;
    for _ in 0..gold.min(PLS_CODE_MAX) {
        state = (((state ^ (state >> 7)) & 1) << 17) | (state >> 1);
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_config::model::{LnbType, parse_hex_command};

    fn adapter(json: &str) -> Adapter {
        serde_json::from_str(json).expect("adapter json")
    }

    fn sat(freq: f64, pol: Polarization, lnb: &Lnb) -> SatSetup {
        sat_setup(freq, pol, lnb).expect("valid setup")
    }

    fn universal() -> Lnb {
        Lnb::default()
    }

    // -- LNB arithmetic ---------------------------------------------------------------------

    #[test]
    fn universal_lnb_band_if_voltage_and_tone() {
        // (frequency MHz, polarization, high band, IF kHz, voltage, tone)
        let table = [
            // 10744 H: low band, IF = 10744 - 9750.
            (
                10744.0,
                Polarization::H,
                false,
                994_000,
                Voltage::V18,
                false,
            ),
            // 11778 V: high band, IF = 11778 - 10600.
            (
                11778.0,
                Polarization::V,
                true,
                1_178_000,
                Voltage::V13,
                true,
            ),
            // The switch frequency itself is the high band.
            (
                11700.0,
                Polarization::V,
                true,
                1_100_000,
                Voltage::V13,
                true,
            ),
            (
                11699.0,
                Polarization::H,
                false,
                1_949_000,
                Voltage::V18,
                false,
            ),
            // Circular: L is high voltage, R is low.
            (
                12188.0,
                Polarization::L,
                true,
                1_588_000,
                Voltage::V18,
                true,
            ),
            (
                12188.0,
                Polarization::R,
                true,
                1_588_000,
                Voltage::V13,
                true,
            ),
            // Fractional MHz.
            (
                10921.5,
                Polarization::V,
                false,
                1_171_500,
                Voltage::V13,
                false,
            ),
        ];
        for (freq, pol, high, if_khz, voltage, tone) in table {
            let s = sat(freq, pol, &universal());
            assert_eq!(s.high_band, high, "{freq} {pol:?}");
            assert_eq!(s.if_khz, if_khz, "{freq} {pol:?}");
            assert_eq!(s.voltage, voltage, "{freq} {pol:?}");
            assert_eq!(s.tone, tone, "{freq} {pol:?}");
            assert!(!s.high_voltage);
        }
    }

    #[test]
    fn c_band_gives_an_inverted_intermediate_frequency() {
        let lnb = Lnb {
            kind: LnbType::CBand,
            ..Lnb::default()
        };
        // 3840 MHz with LOF 5150: IF = 1310 MHz (spectrum inverted), never the high band.
        let s = sat(3840.0, Polarization::H, &lnb);
        assert_eq!(s.if_khz, 1_310_000);
        assert!(!s.high_band);
        assert!(!s.tone);
        assert_eq!(s.voltage, Voltage::V18);
        // Band edges: 4200 MHz -> 950, 3000 MHz -> 2150.
        assert_eq!(sat(4200.0, Polarization::V, &lnb).if_khz, 950_000);
        assert_eq!(sat(3000.0, Polarization::V, &lnb).if_khz, 2_150_000);
    }

    #[test]
    fn single_and_custom_lnbs() {
        let single = Lnb {
            kind: LnbType::Single,
            lof1: Some(9750.0),
            ..Lnb::default()
        };
        // A single LNB has no high band, whatever the frequency.
        let s = sat(11500.0, Polarization::V, &single);
        assert!(!s.high_band);
        assert_eq!(s.if_khz, 1_750_000);

        // A single LNB without lof1 cannot compute anything.
        let broken = Lnb {
            kind: LnbType::Single,
            ..Lnb::default()
        };
        assert_eq!(
            sat_setup(11500.0, Polarization::V, &broken),
            Err(ParamError::NoLof)
        );

        // Explicit LOFs override the universal ones (a Ku LNB with a lower switch).
        let custom = Lnb {
            lof1: Some(9750.0),
            lof2: Some(10600.0),
            slof: Some(11000.0),
            ..Lnb::default()
        };
        let s = sat(12000.0, Polarization::V, &custom);
        assert!(s.high_band);
        assert_eq!(s.if_khz, 1_400_000);
        // Below the custom switch frequency it is the low band.
        let s = sat(10900.0, Polarization::V, &custom);
        assert!(!s.high_band);
        assert_eq!(s.if_khz, 1_150_000);
    }

    #[test]
    fn out_of_range_intermediate_frequencies_are_errors() {
        // 10600 low band: IF 850.
        let err = sat_setup(10600.0, Polarization::V, &universal()).unwrap_err();
        assert_eq!(err, ParamError::IntermediateFrequency { if_mhz: 850.0 });
        // 12800 high band: IF 2200.
        assert!(matches!(
            sat_setup(12800.0, Polarization::V, &universal()),
            Err(ParamError::IntermediateFrequency { .. })
        ));
        assert!(matches!(
            sat_setup(-1.0, Polarization::V, &universal()),
            Err(ParamError::Frequency(_))
        ));
        assert!(matches!(
            sat_setup(f64::NAN, Polarization::V, &universal()),
            Err(ParamError::Frequency(_))
        ));
    }

    #[test]
    fn voltage_and_tone_overrides() {
        let mut lnb = universal();
        lnb.voltage = LnbVoltage::V18;
        lnb.tone = LnbTone::Off;
        lnb.high_voltage = true;
        let s = sat(11778.0, Polarization::V, &lnb);
        assert_eq!(s.voltage, Voltage::V18);
        assert!(!s.tone);
        assert!(s.high_voltage);

        lnb.voltage = LnbVoltage::V13;
        lnb.tone = LnbTone::On;
        let s = sat(10744.0, Polarization::H, &lnb);
        assert_eq!(s.voltage, Voltage::V13);
        assert!(s.tone);

        // Behind a multiswitch: no voltage, no tone.
        lnb.voltage = LnbVoltage::Off;
        lnb.tone = LnbTone::Off;
        let s = sat(11778.0, Polarization::V, &lnb);
        assert_eq!(s.voltage, Voltage::Off);
        assert!(!s.tone);
    }

    // -- PLS --------------------------------------------------------------------------------

    #[test]
    fn pls_root_to_gold() {
        // The initial state of the scrambler is root 1, which is gold 0 (no scrambling).
        assert_eq!(root_to_gold(1), Ok(0));
        // One shift moves the single 1 bit from bit 0 to bit 17.
        assert_eq!(root_to_gold(0x2_0000), Ok(1));
        // The next shifts follow the recurrence: 0x20000 -> 0x10000 -> 0x08000.
        assert_eq!(root_to_gold(0x1_0000), Ok(2));
        assert_eq!(root_to_gold(0x0_8000), Ok(3));
        assert_eq!(root_to_gold(0), Err(ParamError::PlsRoot(0)));
        assert_eq!(root_to_gold(262_144), Err(ParamError::PlsRoot(262_144)));
    }

    #[test]
    fn pls_conversion_roundtrips() {
        for gold in [0, 1, 2, 17, 18, 19, 1000, 65_535, 131_071, 262_142] {
            let root = gold_to_root(gold);
            assert_eq!(root_to_gold(root), Ok(gold), "gold {gold}");
        }
        // The sequence has period 262143, so that gold code wraps around to the first.
        assert_eq!(gold_to_root(PLS_CODE_MAX), 1);
        assert_eq!(root_to_gold(1), Ok(0));
        // Every root of a sample of gold codes is distinct (the sequence has full period).
        let a = gold_to_root(5_000);
        let b = gold_to_root(5_001);
        assert_ne!(a, b);
    }

    #[test]
    fn pls_gold_code_by_mode() {
        let gold = Pls {
            mode: PlsMode::Gold,
            code: 12_345,
        };
        assert_eq!(pls_gold_code(&gold), Ok(12_345));
        let root = Pls {
            mode: PlsMode::Root,
            code: gold_to_root(12_345),
        };
        assert_eq!(pls_gold_code(&root), Ok(12_345));
        let too_big = Pls {
            mode: PlsMode::Gold,
            code: PLS_CODE_MAX + 1,
        };
        assert_eq!(
            pls_gold_code(&too_big),
            Err(ParamError::PlsCode(PLS_CODE_MAX + 1))
        );
    }

    // -- properties per system -------------------------------------------------------------

    #[test]
    fn dvbs2_properties_and_units() {
        let a = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
                 "polarization": "v", "symbol_rate": 27500, "fec": "3/4",
                 "modulation": "8psk", "rolloff": "25", "pilot": "on", "stream_id": 7,
                 "pls": { "mode": "gold", "code": 99 } } }"#,
        );
        let p = prepare(&a).unwrap();
        assert_eq!(p.props.system, DeliverySystem::DvbS2);
        assert_eq!(p.props.transponder_khz, 11_778_000);
        assert_eq!(p.props.polarization, Some(Polarization::V));
        assert_eq!(
            p.props.props,
            [
                DtvProp::DeliverySystem(DeliverySystem::DvbS2),
                // Intermediate frequency in kHz: 11778 - 10600 MHz.
                DtvProp::Frequency(1_178_000),
                // kSym/s -> symbols per second.
                DtvProp::SymbolRate(27_500_000),
                DtvProp::InnerFec(Fec::R3_4),
                DtvProp::Modulation(Modulation::Psk8),
                DtvProp::Rolloff(Rolloff::R25),
                DtvProp::Pilot(Pilot::On),
                DtvProp::Inversion(Inversion::Auto),
                DtvProp::StreamId(7),
                DtvProp::ScramblingSequenceIndex(99),
            ]
        );
        let sat = p.sat.unwrap();
        assert!(sat.high_band && sat.tone);
        assert_eq!(sat.voltage, Voltage::V13);
    }

    #[test]
    fn dvbs2_defaults_leave_out_stream_id_and_pls() {
        let a = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 10744,
                 "polarization": "h", "symbol_rate": 22000 } }"#,
        );
        let p = prepare(&a).unwrap().props;
        assert_eq!(
            p.props,
            [
                DtvProp::DeliverySystem(DeliverySystem::DvbS2),
                DtvProp::Frequency(994_000),
                DtvProp::SymbolRate(22_000_000),
                DtvProp::InnerFec(Fec::Auto),
                DtvProp::Modulation(Modulation::Auto),
                DtvProp::Rolloff(Rolloff::Auto),
                DtvProp::Pilot(Pilot::Auto),
                DtvProp::Inversion(Inversion::Auto),
            ]
        );
        assert_eq!(p.scrambling_sequence_index(), None);
    }

    #[test]
    fn pls_root_codes_become_gold_codes() {
        let root = gold_to_root(1234);
        let a = adapter(&format!(
            r#"{{ "id": "a1", "tune": {{ "system": "dvbs2", "frequency_mhz": 11778,
                 "polarization": "v", "symbol_rate": 27500,
                 "pls": {{ "mode": "root", "code": {root} }} }} }}"#
        ));
        let p = prepare(&a).unwrap().props;
        assert_eq!(p.scrambling_sequence_index(), Some(1234));
    }

    #[test]
    fn dvbs_properties() {
        let a = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs", "frequency_mhz": 10744,
                 "polarization": "h", "symbol_rate": 22000, "fec": "5/6" } }"#,
        );
        let p = prepare(&a).unwrap();
        assert_eq!(
            p.props.props,
            [
                DtvProp::DeliverySystem(DeliverySystem::DvbS),
                DtvProp::Frequency(994_000),
                DtvProp::SymbolRate(22_000_000),
                DtvProp::InnerFec(Fec::R5_6),
                DtvProp::Modulation(Modulation::Qpsk),
                DtvProp::Inversion(Inversion::Auto),
            ]
        );
        let sat = p.sat.unwrap();
        assert!(!sat.high_band);
        assert_eq!(sat.voltage, Voltage::V18);
    }

    #[test]
    fn dvbt_properties_use_hertz() {
        let a = adapter(
            r#"{ "id": "t1", "tune": { "system": "dvbt", "frequency_mhz": 474.0,
                 "bandwidth_mhz": 8, "modulation": "qam64", "fec": "2/3",
                 "transmission_mode": "8k", "guard_interval": "1/8", "hierarchy": "none" } }"#,
        );
        let p = prepare(&a).unwrap();
        assert!(p.sat.is_none() && p.diseqc.is_none());
        assert_eq!(p.props.transponder_khz, 474_000);
        assert_eq!(p.props.polarization, None);
        assert_eq!(
            p.props.props,
            [
                DtvProp::DeliverySystem(DeliverySystem::DvbT),
                DtvProp::Frequency(474_000_000),
                DtvProp::Modulation(Modulation::Qam64),
                DtvProp::Inversion(Inversion::Auto),
                DtvProp::BandwidthHz(8_000_000),
                DtvProp::TransmissionMode(TransmissionMode::K8),
                DtvProp::GuardInterval(GuardInterval::G1_8),
                DtvProp::Hierarchy(Hierarchy::None),
                DtvProp::CodeRateHp(Fec::R2_3),
                DtvProp::CodeRateLp(Fec::R2_3),
            ]
        );
        assert!(p.sec_sequence(true).is_empty());
    }

    #[test]
    fn dvbt2_adds_the_plp_and_automatic_bandwidth_is_left_out() {
        let a = adapter(
            r#"{ "id": "t1", "tune": { "system": "dvbt2", "frequency_mhz": 498.5, "plp_id": 3 } }"#,
        );
        let p = prepare(&a).unwrap().props;
        assert_eq!(p.system, DeliverySystem::DvbT2);
        assert_eq!(p.frequency(), Some(498_500_000));
        assert!(!p.props.iter().any(|x| matches!(x, DtvProp::BandwidthHz(_))));
        assert_eq!(p.props.last(), Some(&DtvProp::StreamId(3)));

        let a = adapter(
            r#"{ "id": "t1", "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 1.7 } }"#,
        );
        let p = prepare(&a).unwrap().props;
        assert!(p.props.contains(&DtvProp::BandwidthHz(1_700_000)));
        assert!(!p.props.iter().any(|x| matches!(x, DtvProp::StreamId(_))));
    }

    #[test]
    fn dvbc_properties_and_annex() {
        for (annex, system) in [
            ("a", DeliverySystem::DvbCAnnexA),
            ("b", DeliverySystem::DvbCAnnexB),
            ("c", DeliverySystem::DvbCAnnexC),
        ] {
            let a = adapter(&format!(
                r#"{{ "id": "c1", "tune": {{ "system": "dvbc", "frequency_mhz": 346,
                     "symbol_rate": 6875, "modulation": "qam256", "annex": "{annex}" }} }}"#
            ));
            let p = prepare(&a).unwrap().props;
            assert_eq!(p.system, system);
            assert_eq!(
                p.props,
                [
                    DtvProp::DeliverySystem(system),
                    DtvProp::Frequency(346_000_000),
                    DtvProp::SymbolRate(6_875_000),
                    DtvProp::InnerFec(Fec::Auto),
                    DtvProp::Modulation(Modulation::Qam256),
                    DtvProp::Inversion(Inversion::Auto),
                ]
            );
        }
    }

    #[test]
    fn prepare_reports_unusable_values() {
        let a = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 10600,
                 "polarization": "v", "symbol_rate": 27500 } }"#,
        );
        assert!(matches!(
            prepare(&a),
            Err(ParamError::IntermediateFrequency { .. })
        ));
        let a = adapter(
            r#"{ "id": "t1", "tune": { "system": "dvbt", "frequency_mhz": 474, "bandwidth_mhz": 0 } }"#,
        );
        assert_eq!(prepare(&a), Err(ParamError::Bandwidth(0.0)));
        let a = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
                 "polarization": "v", "symbol_rate": 27500, "pls": { "mode": "root", "code": 0 } } }"#,
        );
        assert_eq!(prepare(&a), Err(ParamError::PlsRoot(0)));
    }

    #[test]
    fn prepare_carries_the_diseqc_config_into_the_sequence() {
        let a = adapter(
            r#"{ "id": "a1", "tune": { "system": "dvbs2", "frequency_mhz": 11778,
                 "polarization": "v", "symbol_rate": 27500 }, "diseqc": { "committed": 2 } }"#,
        );
        let p = prepare(&a).unwrap();
        let steps = p.sec_sequence(false);
        let commands: Vec<Vec<u8>> = steps
            .iter()
            .filter_map(|s| match s {
                SecStep::Command(c) => Some(c.as_bytes().to_vec()),
                _ => None,
            })
            .collect();
        // Port 2, vertical, high band: F0 | 1 << 2 | 0 << 1 | 1.
        assert_eq!(commands, [parse_hex_command("E0 10 38 F5").unwrap()]);
    }

    #[test]
    fn delivery_system_names_roundtrip() {
        for system in DeliverySystem::ALL {
            let text = serde_json::to_string(&system).unwrap();
            assert_eq!(
                serde_json::from_str::<DeliverySystem>(&text).unwrap(),
                system
            );
        }
        assert_eq!(
            serde_json::to_string(&DeliverySystem::DvbS2).unwrap(),
            "\"dvbs2\""
        );
    }
}
