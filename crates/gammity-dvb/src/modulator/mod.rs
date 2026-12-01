//! DVB modulator cards as output devices (experimental; see `docs/modulators.md`).
//!
//! A modulator takes an MPEG transport stream and puts it on a cable or antenna output. The
//! drivers differ completely from card to card, so everything above them goes through two
//! small traits:
//!
//! - [`ModulatorBackend`] knows one driver family: it checks whether the device exists on
//!   this host, applies the settings of [`ModulatorParams`] and opens the device;
//! - [`ModulatorDevice`] is the opened device: it accepts transport stream bytes (blocking
//!   until the card has room: the card's own clock paces the stream) and reports a status.
//!
//! A host without the device is not an error of the stream: [`ModulatorError::NotSupported`]
//! makes the output report itself as unavailable and it is not retried.
//!
//! Backends:
//!
//! - [`digital_devices`]: the generic Linux DVB modulator API of the Digital Devices
//!   `ddbridge` driver (`/dev/dvb/adapterN/modM`, `FE_SET_PROPERTY` with `MODULATOR_*`
//!   properties and the legacy `DVB_MOD_SET` ioctls). Written from the driver's public
//!   header and documentation; **never run against hardware**.
//! - HiDes IT950x and TBS: [`UnimplementedBackend`]; the output is reported unavailable.

use std::fmt;
use std::sync::Arc;

use gammity_config::model::{
    ModulatorBackendKind, ModulatorModulation, ModulatorOutput, ModulatorStandard,
};

pub mod digital_devices;
mod unimplemented;

pub use digital_devices::DigitalDevicesBackend;
pub use unimplemented::UnimplementedBackend;

/// Why a modulator could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ModulatorError {
    /// This host cannot run the output (no device, wrong platform, driver not implemented).
    /// Nothing is wrong with the stream; the output is not retried.
    #[error("not supported on this host: {0}")]
    NotSupported(String),
    /// The settings cannot be applied to this card.
    #[error("invalid modulator settings: {0}")]
    Invalid(String),
    /// The device exists but an operation on it failed (permissions, driver error); worth a
    /// retry.
    #[error("modulator i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// The settings of a modulator output in the units the drivers use.
#[derive(Debug, Clone, PartialEq)]
pub struct ModulatorParams {
    /// Device node of the modulator channel.
    pub device: String,
    /// Broadcast standard.
    pub standard: ModulatorStandard,
    /// Output channel centre frequency in Hz.
    pub frequency_hz: u32,
    /// Constellation.
    pub modulation: ModulatorModulation,
    /// DVB-C symbol rate in symbols per second.
    pub symbol_rate: u32,
    /// DVB-T channel bandwidth in MHz.
    pub bandwidth_mhz: u8,
    /// Output gain (0 to 255, 0.125 dB per step).
    pub gain: Option<u8>,
    /// Output attenuation in dB (0 to 31).
    pub attenuation_db: Option<u8>,
    /// Bitrate of the incoming stream in bit/s.
    pub input_bitrate_bps: Option<u64>,
}

/// Default DVB-C symbol rate in kBd.
pub const DEFAULT_SYMBOL_RATE_KBD: u32 = 6900;
/// Default DVB-T bandwidth in MHz.
pub const DEFAULT_BANDWIDTH_MHZ: u8 = 8;

impl ModulatorParams {
    /// The settings of `o`, checked again (the config validation reports the same problems
    /// with paths; this keeps a backend safe when it is used on its own).
    ///
    /// # Errors
    ///
    /// [`ModulatorError::Invalid`] for a setting that no card accepts.
    pub fn from_config(o: &ModulatorOutput) -> Result<Self, ModulatorError> {
        let invalid = |m: &str| Err(ModulatorError::Invalid(m.to_owned()));
        if !(o.device.starts_with("/dev/") && !o.device.contains("..")) {
            return invalid("the device must be a node under /dev");
        }
        if !o.frequency_mhz.is_finite() || !(47.0..=1002.0).contains(&o.frequency_mhz) {
            return invalid("the frequency must be between 47 and 1002 MHz");
        }
        let qam = matches!(
            o.modulation,
            ModulatorModulation::Qam16
                | ModulatorModulation::Qam32
                | ModulatorModulation::Qam64
                | ModulatorModulation::Qam128
                | ModulatorModulation::Qam256
        );
        match o.standard {
            ModulatorStandard::DvbC if !qam => return invalid("DVB-C needs a QAM modulation"),
            ModulatorStandard::DvbT
                if o.modulation == ModulatorModulation::Qam32
                    || o.modulation == ModulatorModulation::Qam128
                    || o.modulation == ModulatorModulation::Qam256 =>
            {
                return invalid("DVB-T needs qpsk, qam16 or qam64");
            }
            _ => {}
        }
        let bandwidth_mhz = o.bandwidth_mhz.unwrap_or(DEFAULT_BANDWIDTH_MHZ);
        if !matches!(bandwidth_mhz, 6..=8) {
            return invalid("the bandwidth must be 6, 7 or 8 MHz");
        }
        let symbol_rate_kbd = o.symbol_rate_kbd.unwrap_or(DEFAULT_SYMBOL_RATE_KBD);
        if !(1000..=7100).contains(&symbol_rate_kbd) {
            return invalid("the symbol rate must be between 1000 and 7100 kBd");
        }
        if o.attenuation_db.is_some_and(|a| a > 31) {
            return invalid("the attenuation must be 0 to 31 dB");
        }
        // Rounded to whole Hz; the range check above keeps it far below u32::MAX.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let frequency_hz = (o.frequency_mhz * 1_000_000.0).round() as u32;
        Ok(Self {
            device: o.device.clone(),
            standard: o.standard,
            frequency_hz,
            modulation: o.modulation,
            symbol_rate: symbol_rate_kbd * 1000,
            bandwidth_mhz,
            gain: o.gain,
            attenuation_db: o.attenuation_db,
            input_bitrate_bps: o.input_bitrate_kbps.map(|k| u64::from(k) * 1000),
        })
    }
}

/// What a modulator reports about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModulatorStatus {
    /// The raw status word of the driver (backend specific).
    pub raw: u32,
    /// The synthesiser lost its lock since the last read (sticky).
    pub lock_lost: bool,
    /// The card reports over-temperature (it needs a reboot to recover).
    pub over_temperature: bool,
}

/// An opened, configured modulator channel.
pub trait ModulatorDevice: Send {
    /// Writes transport stream bytes (a whole number of 188-byte packets), blocking until the
    /// card has room; returns how many bytes were accepted.
    ///
    /// # Errors
    ///
    /// The device refused the write.
    fn write(&mut self, ts: &[u8]) -> std::io::Result<usize>;

    /// The card's health, when the driver can tell.
    ///
    /// # Errors
    ///
    /// The driver cannot report a status (not an error of the stream).
    fn status(&mut self) -> Result<ModulatorStatus, ModulatorError>;

    /// Takes the RF carrier off (`true`) or puts it back, when the driver can. Returns
    /// whether it did; the default can not (the carrier then follows what the driver does
    /// when the device is closed).
    ///
    /// # Errors
    ///
    /// The driver refused.
    fn mute(&mut self, on: bool) -> Result<bool, ModulatorError> {
        let _ = on;
        Ok(false)
    }
}

/// One modulator driver family.
pub trait ModulatorBackend: Send + Sync + fmt::Debug {
    /// Name of the backend (the `backend` value of the config).
    fn name(&self) -> &'static str;

    /// Applies `params` and opens the device for writing. Blocking: call it from a blocking
    /// task.
    ///
    /// # Errors
    ///
    /// [`ModulatorError::NotSupported`] when this host has no such device or the platform or
    /// driver is not supported; other errors are worth a retry.
    fn open(&self, params: &ModulatorParams) -> Result<Box<dyn ModulatorDevice>, ModulatorError>;
}

/// The backend for `kind`.
#[must_use]
pub fn backend_for(kind: ModulatorBackendKind) -> Arc<dyn ModulatorBackend> {
    match kind {
        ModulatorBackendKind::DigitalDevices => Arc::new(DigitalDevicesBackend),
        ModulatorBackendKind::Hides => Arc::new(UnimplementedBackend::new(
            "hides",
            "the HiDes IT950x modulator interface is not implemented yet",
        )),
        ModulatorBackendKind::Tbs => Arc::new(UnimplementedBackend::new(
            "tbs",
            "the TBS modulator interface is not implemented yet",
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use super::*;

    fn output(extra: serde_json::Value) -> ModulatorOutput {
        let mut v = serde_json::json!({
            "id": "m", "device": "/dev/dvb/adapter1/mod0", "frequency_mhz": 114.0
        });
        for (k, val) in extra.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn params_use_the_driver_units() {
        let p = ModulatorParams::from_config(&output(serde_json::json!({
            "symbol_rate_kbd": 6875, "gain": 100, "attenuation_db": 3, "input_bitrate_kbps": 50870
        })))
        .unwrap();
        assert_eq!(p.frequency_hz, 114_000_000);
        assert_eq!(p.symbol_rate, 6_875_000);
        assert_eq!(p.modulation, ModulatorModulation::Qam256);
        assert_eq!(p.input_bitrate_bps, Some(50_870_000));
        assert_eq!((p.gain, p.attenuation_db), (Some(100), Some(3)));
        // Defaults.
        let p = ModulatorParams::from_config(&output(serde_json::json!({}))).unwrap();
        assert_eq!((p.symbol_rate, p.bandwidth_mhz), (6_900_000, 8));
    }

    #[test]
    fn bad_settings_are_refused() {
        for extra in [
            serde_json::json!({ "device": "adapter0" }),
            serde_json::json!({ "device": "/dev/../etc/passwd" }),
            serde_json::json!({ "frequency_mhz": 5.0 }),
            serde_json::json!({ "frequency_mhz": 5000.0 }),
            serde_json::json!({ "modulation": "qpsk" }),
            serde_json::json!({ "standard": "dvb_t", "modulation": "qam256" }),
            serde_json::json!({ "standard": "dvb_t", "modulation": "qam64", "bandwidth_mhz": 5 }),
            serde_json::json!({ "symbol_rate_kbd": 10 }),
            serde_json::json!({ "attenuation_db": 32 }),
        ] {
            assert!(
                matches!(
                    ModulatorParams::from_config(&output(extra.clone())),
                    Err(ModulatorError::Invalid(_))
                ),
                "{extra}"
            );
        }
        assert!(
            ModulatorParams::from_config(&output(
                serde_json::json!({ "standard": "dvb_t", "modulation": "qam64" })
            ))
            .is_ok()
        );
    }

    #[test]
    fn unimplemented_backends_are_not_supported() {
        let params = ModulatorParams::from_config(&output(serde_json::json!({}))).unwrap();
        for kind in [ModulatorBackendKind::Hides, ModulatorBackendKind::Tbs] {
            let backend = backend_for(kind);
            let Err(ModulatorError::NotSupported(reason)) = backend.open(&params) else {
                panic!("{} must be NotSupported", backend.name());
            };
            assert!(reason.contains("not implemented"), "{reason}");
        }
    }
}
