//! Validation of `adapters[]` and of the `adapter` reference of `dvb` inputs.

use std::collections::HashMap;

use super::{ID_RULE, Validator, mhz, valid_id};
use crate::model::{
    Adapter, AdapterType, Config, Diseqc, DvbInput, DvbcTune, Dvbs2Tune, DvbsTune, Dvbt2Tune,
    DvbtTune, Fec, GuardInterval, IF_MAX_MHZ, IF_MIN_MHZ, Lnb, LnbType, LnbVoltage, PLS_CODE_MAX,
    PidFilterMode, PlsMode, TerrModulation, TransmissionMode, Tune, parse_hex_command,
};

impl Validator {
    /// A `dvb` input must refer to an existing adapter.
    pub(super) fn dvb_input(&mut self, base: &str, i: &DvbInput) {
        match self.adapter_ids.iter().find(|(id, _)| *id == i.adapter) {
            None => self.error(
                &format!("{base}.adapter"),
                format!("adapter {:?} does not exist in adapters", i.adapter),
            ),
            Some((_, false)) => self.warn(
                &format!("{base}.adapter"),
                format!(
                    "adapter {:?} is disabled: this input receives nothing",
                    i.adapter
                ),
            ),
            Some(_) => {}
        }
    }

    pub(super) fn adapters(&mut self, c: &Config) {
        self.adapter_ids = c
            .adapters
            .iter()
            .map(|a| (a.id.clone(), a.enabled))
            .collect();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, a) in c.adapters.iter().enumerate() {
            let base = format!("adapters[{i}]");
            if !valid_id(&a.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&a.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("adapter id {:?} also appears in adapters[{first}]", a.id),
                );
            }
            self.adapter(&base, a);
            if a.enabled && a.kind == AdapterType::Linux {
                self.adapter_conflict(&base, c, i);
            }
        }
    }

    /// Two enabled linux adapters must not use the same frontend or the same card.
    fn adapter_conflict(&mut self, base: &str, c: &Config, i: usize) {
        let a = &c.adapters[i];
        for (j, other) in c.adapters[..i].iter().enumerate() {
            if !other.enabled || other.kind != AdapterType::Linux {
                continue;
            }
            match (&a.device_path, &other.device_path) {
                (Some(x), Some(y)) if x == y => self.error(
                    &format!("{base}.device_path"),
                    format!("device_path {x:?} is already used by adapters[{j}]"),
                ),
                // With a device_path the card number is decided at start-up, so the numbers
                // say nothing about a conflict.
                (None, None) if a.adapter == other.adapter && a.frontend == other.frontend => {
                    self.error(
                        &format!("{base}.frontend"),
                        format!(
                            "adapter {} frontend {} is already used by adapters[{j}]",
                            a.adapter, a.frontend
                        ),
                    );
                }
                _ => {}
            }
        }
    }

    fn adapter(&mut self, base: &str, a: &Adapter) {
        if a.name.as_deref().is_some_and(str::is_empty) {
            self.error(&format!("{base}.name"), "must not be empty");
        }
        self.range(&format!("{base}.adapter"), a.adapter.into(), 0, 63);
        self.range(&format!("{base}.frontend"), a.frontend.into(), 0, 63);
        if let Some(path) = &a.device_path
            && (!path.starts_with('/') || path.chars().any(char::is_control) || path.len() > 1024)
        {
            self.error(
                &format!("{base}.device_path"),
                "must be an absolute sysfs path without control characters",
            );
        }
        self.range(&format!("{base}.max_filters"), a.max_filters.into(), 1, 256);
        self.range(
            &format!("{base}.dvr_buffer_kb"),
            a.dvr_buffer_kb.into(),
            64,
            65_536,
        );
        self.range(
            &format!("{base}.lock_timeout_s"),
            a.lock_timeout_s.into(),
            1,
            600,
        );
        self.range(
            &format!("{base}.relock_grace_s"),
            a.relock_grace_s.into(),
            0,
            600,
        );
        self.range(
            &format!("{base}.no_data_restart_s"),
            a.no_data_restart_s.into(),
            1,
            3600,
        );
        if a.pid_filter == PidFilterMode::Off && a.max_filters != 64 {
            self.warn(
                &format!("{base}.max_filters"),
                "is ignored: pid_filter is \"off\"",
            );
        }

        let tbase = format!("{base}.tune");
        match &a.tune {
            Tune::Dvbs(t) => self.dvbs_tune(&tbase, a, t),
            Tune::Dvbs2(t) => self.dvbs2_tune(&tbase, a, t),
            Tune::Dvbt(t) => self.dvbt_tune(&tbase, t),
            Tune::Dvbt2(t) => self.dvbt2_tune(&tbase, t),
            Tune::Dvbc(t) => self.dvbc_tune(&tbase, t),
        }

        if a.is_satellite() {
            let lnb = a.lnb_or_default();
            self.lnb(&format!("{base}.lnb"), &lnb);
            if let Some(d) = &a.diseqc {
                self.diseqc(&format!("{base}.diseqc"), d, lnb.voltage);
            }
        } else {
            for (name, present) in [("lnb", a.lnb.is_some()), ("diseqc", a.diseqc.is_some())] {
                if present {
                    self.error(
                        &format!("{base}.{name}"),
                        format!(
                            "is only allowed with dvbs and dvbs2, not {}",
                            a.tune.system()
                        ),
                    );
                }
            }
        }
    }

    fn dvbs_tune(&mut self, base: &str, a: &Adapter, t: &DvbsTune) {
        self.satellite(base, a, t.frequency_mhz, t.symbol_rate);
        self.fec(&format!("{base}.fec"), t.fec, "dvbs");
    }

    fn dvbs2_tune(&mut self, base: &str, a: &Adapter, t: &Dvbs2Tune) {
        self.satellite(base, a, t.frequency_mhz, t.symbol_rate);
        self.fec(&format!("{base}.fec"), t.fec, "dvbs2");
        if let Some(pls) = &t.pls {
            if pls.code > PLS_CODE_MAX {
                self.error(
                    &format!("{base}.pls.code"),
                    format!("must be between 0 and {PLS_CODE_MAX} (got {})", pls.code),
                );
            } else if pls.mode == PlsMode::Root && pls.code == 0 {
                self.error(
                    &format!("{base}.pls.code"),
                    "the root code 0 does not exist: use 1 to 262143 (root 1 is gold 0)",
                );
            }
        }
    }

    /// Symbol rate and intermediate frequency of a satellite tuning.
    fn satellite(&mut self, base: &str, a: &Adapter, frequency_mhz: f64, symbol_rate: u32) {
        self.range(
            &format!("{base}.symbol_rate"),
            symbol_rate.into(),
            1000,
            72_000,
        );
        if !frequency_mhz.is_finite() || frequency_mhz <= 0.0 {
            self.error(
                &format!("{base}.frequency_mhz"),
                "must be a positive number",
            );
            return;
        }
        // A `single` LNB without lof1 is reported at the LNB; nothing to compute here.
        let Some(bands) = a.lnb_or_default().bands() else {
            return;
        };
        let choice = bands.select(frequency_mhz);
        if choice.if_mhz < IF_MIN_MHZ || choice.if_mhz > IF_MAX_MHZ {
            self.error(
                &format!("{base}.frequency_mhz"),
                format!(
                    "intermediate frequency {} MHz is outside {IF_MIN_MHZ:.0}-{IF_MAX_MHZ:.0} MHz \
                     (frequency {} MHz, LOF {} MHz, {} band)",
                    mhz(choice.if_mhz),
                    mhz(frequency_mhz),
                    mhz(choice.lof_mhz),
                    if choice.high_band { "high" } else { "low" },
                ),
            );
        }
    }

    fn dvbt_tune(&mut self, base: &str, t: &DvbtTune) {
        self.terrestrial(
            base,
            "dvbt",
            (t.frequency_mhz, t.bandwidth_mhz),
            t.modulation,
            t.fec,
        );
        self.ofdm(base, "dvbt", t.transmission_mode, t.guard_interval);
    }

    fn dvbt2_tune(&mut self, base: &str, t: &Dvbt2Tune) {
        self.terrestrial(
            base,
            "dvbt2",
            (t.frequency_mhz, t.bandwidth_mhz),
            t.modulation,
            t.fec,
        );
        self.ofdm(base, "dvbt2", t.transmission_mode, t.guard_interval);
    }

    fn terrestrial(
        &mut self,
        base: &str,
        system: &str,
        (frequency_mhz, bandwidth_mhz): (f64, Option<f64>),
        modulation: TerrModulation,
        fec: Fec,
    ) {
        self.frequency_range(&format!("{base}.frequency_mhz"), frequency_mhz, 42.0, 870.0);
        let allowed: &[f64] = if system == "dvbt2" {
            &[1.7, 5.0, 6.0, 7.0, 8.0, 10.0]
        } else {
            &[5.0, 6.0, 7.0, 8.0]
        };
        if let Some(bw) = bandwidth_mhz
            && !allowed.iter().any(|v| (v - bw).abs() < 1e-9)
        {
            let list: Vec<String> = allowed.iter().map(|v| mhz(*v)).collect();
            self.error(
                &format!("{base}.bandwidth_mhz"),
                format!(
                    "must be one of {} for {system} (got {})",
                    list.join(", "),
                    mhz(bw)
                ),
            );
        }
        if modulation == TerrModulation::Qam256 && system == "dvbt" {
            self.error(
                &format!("{base}.modulation"),
                "qam256 is only available with dvbt2",
            );
        }
        self.fec(&format!("{base}.fec"), fec, system);
    }

    fn ofdm(&mut self, base: &str, system: &str, mode: TransmissionMode, guard: GuardInterval) {
        if !mode.valid_for(system) {
            self.error(
                &format!("{base}.transmission_mode"),
                format!("is not available with {system}"),
            );
        }
        if !guard.valid_for(system) {
            self.error(
                &format!("{base}.guard_interval"),
                format!("is not available with {system}"),
            );
        }
    }

    fn dvbc_tune(&mut self, base: &str, t: &DvbcTune) {
        self.frequency_range(
            &format!("{base}.frequency_mhz"),
            t.frequency_mhz,
            42.0,
            1002.0,
        );
        self.range(
            &format!("{base}.symbol_rate"),
            t.symbol_rate.into(),
            870,
            7200,
        );
        self.fec(&format!("{base}.fec"), t.fec, "dvbc");
    }

    fn frequency_range(&mut self, path: &str, value: f64, min: f64, max: f64) {
        if !value.is_finite() || value < min || value > max {
            self.error(
                path,
                format!(
                    "must be between {} and {} MHz (got {})",
                    mhz(min),
                    mhz(max),
                    mhz(value)
                ),
            );
        }
    }

    fn fec(&mut self, path: &str, fec: Fec, system: &str) {
        if !fec.valid_for(system) {
            self.error(
                path,
                format!("{:?} is not available with {system}", fec.as_str()),
            );
        }
    }

    fn lnb(&mut self, base: &str, lnb: &Lnb) {
        for (name, value) in [("lof1", lnb.lof1), ("lof2", lnb.lof2), ("slof", lnb.slof)] {
            if let Some(v) = value
                && (!v.is_finite() || v <= 0.0)
            {
                self.error(
                    &format!("{base}.{name}"),
                    "must be a positive number of MHz",
                );
            }
        }
        if lnb.kind == LnbType::Single && lnb.lof1.is_none() {
            self.error(&format!("{base}.lof1"), "is required for a single LNB");
        }
        if lnb.kind != LnbType::Universal {
            for (name, value) in [("lof2", lnb.lof2), ("slof", lnb.slof)] {
                if value.is_some() {
                    self.error(
                        &format!("{base}.{name}"),
                        "a high band needs a universal LNB",
                    );
                }
            }
        }
    }

    fn diseqc(&mut self, base: &str, d: &Diseqc, voltage: LnbVoltage) {
        if let Some(port) = d.committed {
            self.range(&format!("{base}.committed"), port.into(), 1, 4);
        }
        if let Some(port) = d.uncommitted {
            self.range(&format!("{base}.uncommitted"), port.into(), 1, 16);
        }
        self.range(&format!("{base}.repeats"), d.repeats.into(), 0, 3);
        for (k, raw) in d.raw.iter().enumerate() {
            if let Err(message) = parse_hex_command(raw) {
                self.error(&format!("{base}.raw[{k}]"), message);
            }
        }
        if !d.raw.is_empty() {
            for (name, set) in [
                ("committed", d.committed.is_some()),
                ("uncommitted", d.uncommitted.is_some()),
            ] {
                if set {
                    self.error(
                        &format!("{base}.{name}"),
                        "cannot be combined with raw: raw commands replace the computed ones",
                    );
                }
            }
            if d.repeats > 0 {
                self.warn(
                    &format!("{base}.repeats"),
                    "is ignored with raw: raw commands are sent exactly once, as given",
                );
            }
        }
        if voltage == LnbVoltage::Off {
            self.error(
                base,
                "DiSEqC needs power: it cannot be combined with lnb.voltage \"off\"",
            );
        }
    }
}
