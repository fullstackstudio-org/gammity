//! The Digital Devices modulator API (`ddbridge` driver, `/dev/dvb/adapterN/modM`).
//!
//! Sources: the public driver tree (`include/linux/dvb/mod.h`, `docs/modulator`,
//! `ddbridge/ddbridge-modulator.c`, `apps/setmod2.c`). Nothing here has run against a card.
//!
//! How the driver is used:
//!
//! - every modulator channel is a device node `modM` of the adapter; transport stream bytes are
//!   written to it with `write(2)` (188-byte packets; the call blocks while the card's FIFO is
//!   full, which is what paces the stream);
//! - settings are applied with `FE_SET_PROPERTY` on the same node, with the `MODULATOR_*`
//!   commands of [`uapi`] instead of `DTV_*` ones;
//! - `MODULATOR_INFO` (`FE_GET_PROPERTY`) returns the card generation: 2 for the FSM cards
//!   (DVB-C, 114 MHz + N x 8 MHz); the first generation does not answer it and is configured
//!   with the legacy `DVB_MOD_SET` and `DVB_MOD_CHANNEL_SET` ioctls; 16 and up are SDR type
//!   cards that are configured through the MCI command interface, which is not implemented
//!   here;
//! - `MODULATOR_INPUT_BITRATE` is a 64-bit value in units of 2^-32 Hz at the start of the
//!   property's value union, and must be set last.
//!
//! The documentation and the driver disagree on the meaning of status bit 0 (the document
//! says 1 = locked, the driver sets it when the lock is *lost*) and on the PCIe link bit, so
//! only the two bits both agree on are decoded: bit 1 (sticky lock loss) and bit 2
//! (over-temperature). The raw word is always kept.

use super::{
    ModulatorBackend, ModulatorDevice, ModulatorError, ModulatorModulation, ModulatorParams,
    ModulatorStandard, ModulatorStatus,
};
use crate::uapi::iow;

/// The kernel ABI of the modulator API (`include/linux/dvb/mod.h` of the driver tree).
pub mod uapi {
    use super::iow;

    /// `MODULATOR_START`.
    pub const MODULATOR_START: u32 = 1;
    /// `MODULATOR_STOP`.
    pub const MODULATOR_STOP: u32 = 2;
    /// `MODULATOR_FREQUENCY`: output frequency in Hz.
    pub const MODULATOR_FREQUENCY: u32 = 3;
    /// `MODULATOR_MODULATION`: an `fe_modulation` value.
    pub const MODULATOR_MODULATION: u32 = 4;
    /// `MODULATOR_SYMBOL_RATE`: in Hz.
    pub const MODULATOR_SYMBOL_RATE: u32 = 5;
    /// `MODULATOR_BASE_FREQUENCY`.
    pub const MODULATOR_BASE_FREQUENCY: u32 = 6;
    /// `MODULATOR_ATTENUATOR`: 0 to 31 dB.
    pub const MODULATOR_ATTENUATOR: u32 = 32;
    /// `MODULATOR_INPUT_BITRATE`: a 64-bit value in units of 2^-32 Hz.
    pub const MODULATOR_INPUT_BITRATE: u32 = 33;
    /// `MODULATOR_PCR_MODE`.
    pub const MODULATOR_PCR_MODE: u32 = 34;
    /// `MODULATOR_GAIN`: 0 to 255, 0.125 dB per step.
    pub const MODULATOR_GAIN: u32 = 35;
    /// `MODULATOR_RESET`.
    pub const MODULATOR_RESET: u32 = 36;
    /// `MODULATOR_STATUS`.
    pub const MODULATOR_STATUS: u32 = 37;
    /// `MODULATOR_INFO`: the card generation.
    pub const MODULATOR_INFO: u32 = 38;
    /// `MODULATOR_OUTPUT_ARI`.
    pub const MODULATOR_OUTPUT_ARI: u32 = 64;
    /// `MODULATOR_OUTPUT_RATE`.
    pub const MODULATOR_OUTPUT_RATE: u32 = 65;

    /// `QPSK` of `enum fe_modulation`.
    pub const FE_QPSK: u32 = 0;
    /// `QAM_16`.
    pub const FE_QAM_16: u32 = 1;
    /// `QAM_32`.
    pub const FE_QAM_32: u32 = 2;
    /// `QAM_64`.
    pub const FE_QAM_64: u32 = 3;
    /// `QAM_128`.
    pub const FE_QAM_128: u32 = 4;
    /// `QAM_256`.
    pub const FE_QAM_256: u32 = 5;

    /// `struct dvb_mod_params`.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct DvbModParams {
        /// `base_frequency` in Hz.
        pub base_frequency: u32,
        /// `attenuator` in dB.
        pub attenuator: u32,
    }

    /// `struct dvb_mod_channel_params`. The two `reserved` fields are the padding the C
    /// compiler inserts (after the 4-byte enum and after the trailing `int`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct DvbModChannelParams {
        /// `modulation`: an `fe_modulation` value.
        pub modulation: u32,
        /// Padding.
        pub reserved: u32,
        /// `input_bitrate` in units of 2^-32 Hz.
        pub input_bitrate: u64,
        /// `pcr_correction`.
        pub pcr_correction: i32,
        /// Padding.
        pub reserved2: u32,
    }

    /// `DVB_MOD_SET`.
    pub const DVB_MOD_SET: u32 = iow::<DvbModParams>(b'o', 208);
    /// `DVB_MOD_CHANNEL_SET`.
    pub const DVB_MOD_CHANNEL_SET: u32 = iow::<DvbModChannelParams>(b'o', 209);
}

use uapi::{
    DvbModChannelParams, DvbModParams, FE_QAM_16, FE_QAM_32, FE_QAM_64, FE_QAM_128, FE_QAM_256,
    FE_QPSK, MODULATOR_ATTENUATOR, MODULATOR_FREQUENCY, MODULATOR_GAIN, MODULATOR_INPUT_BITRATE,
    MODULATOR_MODULATION, MODULATOR_SYMBOL_RATE,
};

/// The value of a modulator property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropValue {
    /// A 32-bit value (`u.data`).
    U32(u32),
    /// A 64-bit value at the start of the union.
    U64(u64),
}

/// The generation of a card, from `MODULATOR_INFO`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// The first generation: it does not answer `MODULATOR_INFO`.
    Legacy,
    /// FSM cards (DVB-C): `MODULATOR_INFO` is 2.
    Fsm,
    /// SDR type cards (`MODULATOR_INFO` 16 and up): configured through MCI commands.
    Sdr(u32),
}

impl Generation {
    /// The generation for the answer of `MODULATOR_INFO` (`None` when it failed).
    #[must_use]
    pub fn from_info(info: Option<u32>) -> Self {
        match info {
            Some(v) if v >= 16 => Self::Sdr(v),
            Some(2) => Self::Fsm,
            _ => Self::Legacy,
        }
    }
}

/// How the settings are applied to a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// `FE_SET_PROPERTY` with these properties, in this order.
    Properties(Vec<(u32, PropValue)>),
    /// The legacy ioctls of the first generation.
    Legacy {
        /// `DVB_MOD_SET`.
        base: DvbModParams,
        /// `DVB_MOD_CHANNEL_SET`.
        channel: DvbModChannelParams,
    },
}

/// The `enum fe_modulation` value of `m`.
#[must_use]
pub fn fe_modulation(m: ModulatorModulation) -> u32 {
    match m {
        ModulatorModulation::Qpsk => FE_QPSK,
        ModulatorModulation::Qam16 => FE_QAM_16,
        ModulatorModulation::Qam32 => FE_QAM_32,
        ModulatorModulation::Qam64 => FE_QAM_64,
        ModulatorModulation::Qam128 => FE_QAM_128,
        ModulatorModulation::Qam256 => FE_QAM_256,
    }
}

/// The input bitrate in the driver's unit of 2^-32 Hz.
#[must_use]
pub fn input_bitrate_units(bps: u64) -> u64 {
    bps.saturating_mul(1 << 32)
}

/// The calls that apply `params` to a card of `generation`.
///
/// # Errors
///
/// [`ModulatorError::NotSupported`] for card generations and standards this backend does not
/// implement (SDR cards, DVB-T), [`ModulatorError::Invalid`] for settings the generation
/// cannot do.
pub fn plan(params: &ModulatorParams, generation: Generation) -> Result<Plan, ModulatorError> {
    if params.standard != ModulatorStandard::DvbC {
        return Err(ModulatorError::NotSupported(
            "DVB-T modulators of the Digital Devices family are not implemented".to_owned(),
        ));
    }
    let bitrate = params.input_bitrate_bps.map(input_bitrate_units);
    match generation {
        Generation::Sdr(version) => Err(ModulatorError::NotSupported(format!(
            "this card (generation {version}) is configured through the MCI command interface, \
             which is not implemented"
        ))),
        Generation::Fsm => {
            let mut props = vec![
                (
                    MODULATOR_MODULATION,
                    PropValue::U32(fe_modulation(params.modulation)),
                ),
                (MODULATOR_SYMBOL_RATE, PropValue::U32(params.symbol_rate)),
                (MODULATOR_FREQUENCY, PropValue::U32(params.frequency_hz)),
            ];
            if let Some(att) = params.attenuation_db {
                props.push((MODULATOR_ATTENUATOR, PropValue::U32(att.into())));
            }
            if let Some(gain) = params.gain {
                props.push((MODULATOR_GAIN, PropValue::U32(gain.into())));
            }
            // "This property should be set last" (driver documentation).
            if let Some(bitrate) = bitrate {
                props.push((MODULATOR_INPUT_BITRATE, PropValue::U64(bitrate)));
            }
            Ok(Plan::Properties(props))
        }
        Generation::Legacy => {
            if params.symbol_rate != 6_900_000 {
                return Err(ModulatorError::Invalid(
                    "first generation cards only support a symbol rate of 6900 kBd".to_owned(),
                ));
            }
            if params.gain.is_some() {
                return Err(ModulatorError::Invalid(
                    "first generation cards have no gain control; use attenuation_db".to_owned(),
                ));
            }
            Ok(Plan::Legacy {
                base: DvbModParams {
                    base_frequency: params.frequency_hz,
                    attenuator: params.attenuation_db.map_or(0, u32::from),
                },
                channel: DvbModChannelParams {
                    modulation: fe_modulation(params.modulation),
                    input_bitrate: bitrate.unwrap_or(0),
                    ..DvbModChannelParams::default()
                },
            })
        }
    }
}

/// Decodes the `MODULATOR_STATUS` word (see the module documentation for what is decoded).
#[must_use]
pub fn decode_status(raw: u32) -> ModulatorStatus {
    ModulatorStatus {
        raw,
        lock_lost: raw & 2 != 0,
        over_temperature: raw & 4 != 0,
    }
}

/// The Digital Devices modulator driver.
#[derive(Debug, Clone, Copy, Default)]
pub struct DigitalDevicesBackend;

impl ModulatorBackend for DigitalDevicesBackend {
    fn name(&self) -> &'static str {
        "digital_devices"
    }

    fn open(&self, params: &ModulatorParams) -> Result<Box<dyn ModulatorDevice>, ModulatorError> {
        #[cfg(target_os = "linux")]
        {
            linux::open(params)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = params;
            Err(ModulatorError::NotSupported(
                "modulator cards are only supported on Linux".to_owned(),
            ))
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsFd, OwnedFd};

    use super::{
        Generation, Plan, PropValue, decode_status, plan,
        uapi::{MODULATOR_INFO, MODULATOR_STATUS},
    };
    use crate::modulator::{ModulatorDevice, ModulatorError, ModulatorParams, ModulatorStatus};
    use crate::{sys, uapi::DtvProperty};

    pub(super) fn open(
        params: &ModulatorParams,
    ) -> Result<Box<dyn ModulatorDevice>, ModulatorError> {
        let path = CString::new(params.device.as_str())
            .map_err(|_| ModulatorError::Invalid("the device path contains a NUL".to_owned()))?;
        let fd = match sys::open(&path, libc::O_WRONLY) {
            Ok(fd) => fd,
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOENT | libc::ENODEV | libc::ENXIO)
                ) =>
            {
                return Err(ModulatorError::NotSupported(format!(
                    "{}: {e}; this host has no such modulator device",
                    params.device
                )));
            }
            Err(e) => return Err(e.into()),
        };
        let info = read_info(&fd);
        let generation = Generation::from_info(info);
        match plan(params, generation)? {
            Plan::Properties(props) => {
                let mut props: Vec<DtvProperty> = props
                    .into_iter()
                    .map(|(cmd, value)| match value {
                        PropValue::U32(v) => DtvProperty::new(cmd, v),
                        PropValue::U64(v) => DtvProperty::new_u64(cmd, v),
                    })
                    .collect();
                sys::fe_set_property(fd.as_fd(), &mut props)?;
            }
            Plan::Legacy { base, channel } => {
                sys::dvb_mod_set(fd.as_fd(), &base)?;
                sys::dvb_mod_channel_set(fd.as_fd(), &channel)?;
            }
        }
        Ok(Box::new(Device { fd, generation }))
    }

    /// `MODULATOR_INFO`, `None` when the card does not answer.
    fn read_info(fd: &OwnedFd) -> Option<u32> {
        let mut props = [DtvProperty::query(MODULATOR_INFO)];
        sys::fe_get_property(fd.as_fd(), &mut props).ok()?;
        Some(props[0].data())
    }

    struct Device {
        fd: OwnedFd,
        generation: Generation,
    }

    impl ModulatorDevice for Device {
        fn write(&mut self, ts: &[u8]) -> io::Result<usize> {
            sys::write(self.fd.as_fd(), ts)
        }

        fn status(&mut self) -> Result<ModulatorStatus, ModulatorError> {
            if self.generation != Generation::Fsm {
                return Err(ModulatorError::NotSupported(
                    "only FSM cards report a status".to_owned(),
                ));
            }
            let mut props = [DtvProperty::query(MODULATOR_STATUS)];
            sys::fe_get_property(self.fd.as_fd(), &mut props)?;
            Ok(decode_status(props[0].data()))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use std::mem::{offset_of, size_of};

    use gammity_config::model::ModulatorOutput;

    use super::uapi::*;
    use super::*;

    fn params(extra: serde_json::Value) -> ModulatorParams {
        let mut v = serde_json::json!({
            "id": "m", "device": "/dev/dvb/adapter1/mod0", "frequency_mhz": 122.0
        });
        for (k, val) in extra.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        let o: ModulatorOutput = serde_json::from_value(v).unwrap();
        ModulatorParams::from_config(&o).unwrap()
    }

    #[test]
    fn struct_layouts_match_the_kernel_header() {
        // struct dvb_mod_params { __u32 base_frequency; __u32 attenuator; }
        assert_eq!(size_of::<DvbModParams>(), 8);
        assert_eq!(offset_of!(DvbModParams, attenuator), 4);
        // struct dvb_mod_channel_params { enum fe_modulation; __u64 input_bitrate; int pcr; }
        assert_eq!(size_of::<DvbModChannelParams>(), 24);
        assert_eq!(offset_of!(DvbModChannelParams, modulation), 0);
        assert_eq!(offset_of!(DvbModChannelParams, input_bitrate), 8);
        assert_eq!(offset_of!(DvbModChannelParams, pcr_correction), 16);
        assert_eq!(align_of_val(&DvbModChannelParams::default()), 8);
    }

    fn align_of_val<T>(_: &T) -> usize {
        std::mem::align_of::<T>()
    }

    #[test]
    fn ioctl_numbers_match_the_kernel_header() {
        // _IOW('o', 208, 8 bytes) and _IOW('o', 209, 24 bytes).
        assert_eq!(DVB_MOD_SET, 0x4008_6FD0);
        assert_eq!(DVB_MOD_CHANNEL_SET, 0x4018_6FD1);
    }

    #[test]
    fn property_commands_match_the_kernel_header() {
        assert_eq!(MODULATOR_FREQUENCY, 3);
        assert_eq!(MODULATOR_MODULATION, 4);
        assert_eq!(MODULATOR_SYMBOL_RATE, 5);
        assert_eq!(MODULATOR_ATTENUATOR, 32);
        assert_eq!(MODULATOR_INPUT_BITRATE, 33);
        assert_eq!(MODULATOR_GAIN, 35);
        assert_eq!(MODULATOR_STATUS, 37);
        assert_eq!(MODULATOR_INFO, 38);
        assert_eq!(fe_modulation(ModulatorModulation::Qam256), 5);
        assert_eq!(fe_modulation(ModulatorModulation::Qam16), 1);
    }

    #[test]
    fn generations_follow_modulator_info() {
        assert_eq!(Generation::from_info(None), Generation::Legacy);
        assert_eq!(Generation::from_info(Some(2)), Generation::Fsm);
        assert_eq!(Generation::from_info(Some(16)), Generation::Sdr(16));
    }

    #[test]
    fn fsm_plan_sets_the_bitrate_last() {
        let p = params(serde_json::json!({
            "modulation": "qam64", "symbol_rate_kbd": 6875, "attenuation_db": 2, "gain": 90,
            "input_bitrate_kbps": 38000
        }));
        let Plan::Properties(props) = plan(&p, Generation::Fsm).unwrap() else {
            panic!("FSM cards use properties");
        };
        assert_eq!(
            props,
            vec![
                (MODULATOR_MODULATION, PropValue::U32(3)),
                (MODULATOR_SYMBOL_RATE, PropValue::U32(6_875_000)),
                (MODULATOR_FREQUENCY, PropValue::U32(122_000_000)),
                (MODULATOR_ATTENUATOR, PropValue::U32(2)),
                (MODULATOR_GAIN, PropValue::U32(90)),
                // 38 Mbit/s in 2^-32 Hz.
                (
                    MODULATOR_INPUT_BITRATE,
                    PropValue::U64(38_000_000 * (1u64 << 32))
                ),
            ]
        );
        // Without the optional settings only the three required ones remain.
        let Plan::Properties(props) =
            plan(&params(serde_json::json!({})), Generation::Fsm).unwrap()
        else {
            panic!();
        };
        assert_eq!(props.len(), 3);
    }

    #[test]
    fn legacy_plan_uses_the_old_ioctls() {
        let p = params(serde_json::json!({ "attenuation_db": 5, "input_bitrate_kbps": 50870 }));
        let Plan::Legacy { base, channel } = plan(&p, Generation::Legacy).unwrap() else {
            panic!("first generation cards use the legacy ioctls");
        };
        assert_eq!(base.base_frequency, 122_000_000);
        assert_eq!(base.attenuator, 5);
        assert_eq!(channel.modulation, FE_QAM_256);
        assert_eq!(channel.input_bitrate, 50_870_000 * (1u64 << 32));
        // Only 6900 kBd, and no gain control.
        assert!(matches!(
            plan(
                &params(serde_json::json!({ "symbol_rate_kbd": 6875 })),
                Generation::Legacy
            ),
            Err(ModulatorError::Invalid(_))
        ));
        assert!(matches!(
            plan(
                &params(serde_json::json!({ "gain": 10 })),
                Generation::Legacy
            ),
            Err(ModulatorError::Invalid(_))
        ));
    }

    #[test]
    fn unsupported_cards_and_standards_are_not_supported() {
        let dvbc = params(serde_json::json!({}));
        assert!(matches!(
            plan(&dvbc, Generation::Sdr(16)),
            Err(ModulatorError::NotSupported(_))
        ));
        let dvbt = params(serde_json::json!({ "standard": "dvb_t", "modulation": "qam64" }));
        assert!(matches!(
            plan(&dvbt, Generation::Fsm),
            Err(ModulatorError::NotSupported(_))
        ));
    }

    #[test]
    fn status_decodes_the_bits_both_sources_agree_on() {
        let ok = decode_status(0);
        assert!(!ok.lock_lost && !ok.over_temperature);
        let hot = decode_status(0b110);
        assert!(hot.lock_lost && hot.over_temperature);
        assert_eq!(hot.raw, 6);
    }

    #[test]
    fn a_missing_device_is_not_supported() {
        let p = params(serde_json::json!({ "device": "/dev/dvb/adapter99/mod0" }));
        let Err(ModulatorError::NotSupported(reason)) = DigitalDevicesBackend.open(&p) else {
            panic!("a host without the device must report NotSupported");
        };
        assert!(!reason.is_empty());
    }
}
