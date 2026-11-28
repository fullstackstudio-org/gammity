//! Validation of `modulator` outputs (DVB modulator cards).

use super::Validator;
use crate::model::{ModulatorBackendKind, ModulatorModulation, ModulatorOutput, ModulatorStandard};

/// Lowest and highest output frequency any supported card can produce, in MHz.
const FREQUENCY_MHZ: (f64, f64) = (47.0, 1002.0);
/// Digital Devices FSM cards: channels at 114 MHz + N * 8 MHz up to 874 MHz.
const DD_FSM_MHZ: (f64, f64) = (114.0, 874.0);

impl Validator {
    pub(super) fn modulator_output(&mut self, base: &str, o: &ModulatorOutput) {
        if !(o.device.starts_with("/dev/") && !o.device.chars().any(|c| c.is_control())) {
            self.error(
                &format!("{base}.device"),
                "must be a device node under /dev, for example /dev/dvb/adapter1/mod0",
            );
        }
        if o.device.contains("..") {
            self.error(&format!("{base}.device"), "must not contain `..`");
        }
        if !(FREQUENCY_MHZ.0..=FREQUENCY_MHZ.1).contains(&o.frequency_mhz) {
            self.error(
                &format!("{base}.frequency_mhz"),
                format!(
                    "must be between {} and {} MHz (got {})",
                    FREQUENCY_MHZ.0, FREQUENCY_MHZ.1, o.frequency_mhz
                ),
            );
        } else if o.backend == ModulatorBackendKind::DigitalDevices
            && o.standard == ModulatorStandard::DvbC
        {
            // The FSM cards only tune their fixed channel raster; an off-raster value is
            // refused by the driver at run time, so say it now.
            let step = (o.frequency_mhz - DD_FSM_MHZ.0) / 8.0;
            let on_raster = (DD_FSM_MHZ.0..=DD_FSM_MHZ.1).contains(&o.frequency_mhz)
                && (step - step.round()).abs() < 1e-9;
            if !on_raster {
                self.warn(
                    &format!("{base}.frequency_mhz"),
                    "Digital Devices FSM cards only produce 114 MHz + N x 8 MHz up to 874 MHz; \
                     other cards may accept this value",
                );
            }
        }

        match o.standard {
            ModulatorStandard::DvbC => {
                if !matches!(
                    o.modulation,
                    ModulatorModulation::Qam16
                        | ModulatorModulation::Qam32
                        | ModulatorModulation::Qam64
                        | ModulatorModulation::Qam128
                        | ModulatorModulation::Qam256
                ) {
                    self.error(
                        &format!("{base}.modulation"),
                        "DVB-C needs qam16, qam32, qam64, qam128 or qam256",
                    );
                }
                if o.bandwidth_mhz.is_some() {
                    self.error(
                        &format!("{base}.bandwidth_mhz"),
                        "is for DVB-T; DVB-C uses symbol_rate_kbd",
                    );
                }
                if let Some(rate) = o.symbol_rate_kbd {
                    self.range(&format!("{base}.symbol_rate_kbd"), rate.into(), 1000, 7100);
                }
            }
            ModulatorStandard::DvbT => {
                self.warn(
                    &format!("{base}.standard"),
                    "no modulator driver implements DVB-T yet: the output will report itself as \
                     unavailable",
                );
                if !matches!(
                    o.modulation,
                    ModulatorModulation::Qpsk
                        | ModulatorModulation::Qam16
                        | ModulatorModulation::Qam64
                ) {
                    self.error(
                        &format!("{base}.modulation"),
                        "DVB-T needs qpsk, qam16 or qam64",
                    );
                }
                if o.symbol_rate_kbd.is_some() {
                    self.error(
                        &format!("{base}.symbol_rate_kbd"),
                        "is for DVB-C; DVB-T uses bandwidth_mhz",
                    );
                }
                if o.input_bitrate_kbps.is_some() {
                    self.warn(
                        &format!("{base}.input_bitrate_kbps"),
                        "has no effect on DVB-T modulators: write a steady stream instead",
                    );
                }
                if let Some(bw) = o.bandwidth_mhz
                    && !matches!(bw, 6..=8)
                {
                    self.error(&format!("{base}.bandwidth_mhz"), "must be 6, 7 or 8");
                }
            }
        }
        if let Some(att) = o.attenuation_db {
            self.range(&format!("{base}.attenuation_db"), att.into(), 0, 31);
        }
        if let Some(rate) = o.input_bitrate_kbps {
            self.min(&format!("{base}.input_bitrate_kbps"), rate, 1);
        }
        if o.backend != ModulatorBackendKind::DigitalDevices {
            self.warn(
                &format!("{base}.backend"),
                "this modulator driver is not implemented yet: the output will report itself as \
                 unavailable",
            );
        }
    }
}
