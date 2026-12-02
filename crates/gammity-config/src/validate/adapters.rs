//! Validation of `adapters[]` and of the `adapter` reference of `dvb` inputs.

use std::collections::HashMap;

use super::{ID_RULE, Validator, mhz, valid_id};
use crate::model::{
    Adapter, AdapterType, Config, Diseqc, DvbInput, DvbcTune, Dvbs2Tune, DvbsTune, Dvbt2Tune,
    DvbtTune, Fec, GuardInterval, IF_MAX_MHZ, IF_MIN_MHZ, Lnb, LnbTone, LnbType, LnbVoltage,
    PLS_CODE_MAX, PidFilterMode, PlsMode, T2MI_PID_MAX, T2MI_PID_MIN, T2mi, TerrModulation,
    TransmissionMode, Tune, Unicable, UnicableLetter, UnicablePosition, parse_hex_command,
};

impl Validator {
    /// A `dvb` input must refer to an existing adapter.
    pub(super) fn dvb_input(&mut self, base: &str, i: &DvbInput) {
        match self.adapter_ids.iter().find(|(id, _)| *id == i.adapter) {
            None => {
                let ids: Vec<&str> = self.adapter_ids.iter().map(|(id, _)| id.as_str()).collect();
                let message =
                    super::unknown_reference(&i.adapter, "a DVB adapter", "Adapters", &ids);
                self.error(&format!("{base}.adapter"), message);
            }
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

    /// `t2mi` of an adapter or a network or file input: the PID must be usable for T2-MI.
    pub(super) fn t2mi(&mut self, base: &str, t: &T2mi) {
        if !t.pid_in_range() {
            self.error(
                &format!("{base}.pid"),
                format!(
                    "must be between {T2MI_PID_MIN} and {T2MI_PID_MAX} (got {})",
                    t.pid
                ),
            );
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
            self.adapter_ci(&base, c, a);
            if a.enabled {
                self.adapter_conflict(&base, c, i);
            }
        }
    }

    /// Two enabled adapters of the same type must not use the same frontend (CI card) or
    /// the same card.
    fn adapter_conflict(&mut self, base: &str, c: &Config, i: usize) {
        let a = &c.adapters[i];
        for (j, other) in c.adapters[..i].iter().enumerate() {
            if !other.enabled || other.kind != a.kind {
                continue;
            }
            if a.kind == AdapterType::Ci {
                let (x, y) = (
                    a.ci.clone().unwrap_or_default(),
                    other.ci.clone().unwrap_or_default(),
                );
                if a.adapter == other.adapter
                    && x.device == y.device
                    && a.device_path == other.device_path
                    && a.device_index == other.device_index
                {
                    self.error(
                        &format!("{base}.ci.device"),
                        format!(
                            "CI card adapter {} device {} is already used by adapters[{j}]",
                            a.adapter, x.device
                        ),
                    );
                }
                continue;
            }
            match (&a.device_path, &other.device_path) {
                // One card can carry several adapters (a multi-tuner card): they share the
                // path and differ in `device_index`, or else in the adapter number that picks
                // one of the card's adapters. A mix of both can only be checked against the
                // hardware, at start-up.
                (Some(x), Some(y)) if x == y => match (a.device_index, other.device_index) {
                    (Some(n), Some(m)) if n == m => self.error(
                        &format!("{base}.device_index"),
                        format!(
                            "device_path {x:?} with device_index {n} is already used by \
                             adapters[{j}]"
                        ),
                    ),
                    (None, None) if a.adapter == other.adapter => self.error(
                        &format!("{base}.device_path"),
                        format!(
                            "device_path {x:?} with adapter {} is already used by adapters[{j}]; \
                             set device_index to pick another adapter of the card",
                            a.adapter
                        ),
                    ),
                    _ => {}
                },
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
        if let Some(index) = a.device_index {
            self.range(&format!("{base}.device_index"), index.into(), 0, 63);
            if a.device_path.is_none() {
                self.error(
                    &format!("{base}.device_index"),
                    "requires device_path (it counts the adapters of that card)",
                );
            }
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

        if let Some(t) = &a.t2mi {
            self.t2mi(&format!("{base}.t2mi"), t);
            if a.kind == AdapterType::Ci {
                self.error(
                    &format!("{base}.t2mi"),
                    "is not allowed on a ci adapter (it reads a multiplex, not a transponder)",
                );
            }
        }

        let tbase = format!("{base}.tune");
        match (&a.tune, a.kind) {
            (Some(_), AdapterType::Ci) => {
                self.error(
                    &tbase,
                    "is not allowed on a ci adapter (it reads a multiplex)",
                );
            }
            (None, AdapterType::Linux | AdapterType::Satip) => self.error(&tbase, "is required"),
            (None, AdapterType::Ci) => {}
            (Some(Tune::Dvbs(t)), _) => self.dvbs_tune(&tbase, a, t),
            (Some(Tune::Dvbs2(t)), _) => self.dvbs2_tune(&tbase, a, t),
            (Some(Tune::Dvbt(t)), _) => self.dvbt_tune(&tbase, t),
            (Some(Tune::Dvbt2(t)), _) => self.dvbt2_tune(&tbase, t),
            (Some(Tune::Dvbc(t)), _) => self.dvbc_tune(&tbase, t),
        }

        self.satip(base, a);

        if a.kind == AdapterType::Satip {
            // The server drives the LNB and the switches: the settings are not used.
            for (name, present) in [("lnb", a.lnb.is_some()), ("diseqc", a.diseqc.is_some())] {
                if present {
                    self.warn(
                        &format!("{base}.{name}"),
                        "is ignored on a satip adapter: the SAT>IP server controls the LNB, \
                         Unicable and the switches (use satip.source to pick the satellite \
                         position)",
                    );
                }
            }
        } else if a.is_satellite() {
            let lnb = a.lnb_or_default();
            self.lnb(&format!("{base}.lnb"), &lnb);
            if let Some(u) = &lnb.unicable {
                self.unicable(&format!("{base}.lnb"), u, &lnb, a.diseqc.is_some());
            }
            if let Some(d) = &a.diseqc {
                self.diseqc(&format!("{base}.diseqc"), d, lnb.voltage);
            }
        } else {
            for (name, present) in [("lnb", a.lnb.is_some()), ("diseqc", a.diseqc.is_some())] {
                if present {
                    self.error(
                        &format!("{base}.{name}"),
                        match &a.tune {
                            Some(t) => {
                                format!("is only allowed with dvbs and dvbs2, not {}", t.system())
                            }
                            None => "is only allowed with dvbs and dvbs2".to_owned(),
                        },
                    );
                }
            }
        }
    }

    /// The `satip` section: required on a `satip` adapter, not allowed elsewhere.
    fn satip(&mut self, base: &str, a: &Adapter) {
        let sbase = format!("{base}.satip");
        let Some(s) = &a.satip else {
            if a.kind == AdapterType::Satip {
                self.error(&sbase, "is required on a satip adapter");
            }
            return;
        };
        if a.kind != AdapterType::Satip {
            self.error(&sbase, "is only allowed on a satip adapter");
            return;
        }
        let host = s.host.as_str();
        if host.is_empty()
            || host.len() > 253
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
        {
            self.error(
                &format!("{sbase}.host"),
                "must be a host name or an IP address (letters, digits, `.`, `-`, `:`)",
            );
        }
        self.range(&format!("{sbase}.port"), s.port.into(), 1, 65_535);
        self.range(&format!("{sbase}.source"), s.source.into(), 1, 255);
        if let Some(fe) = s.fe {
            self.range(&format!("{sbase}.fe"), fe.into(), 1, 8);
        }
        self.range(&format!("{sbase}.timeout_s"), s.timeout_s.into(), 1, 60);
        if s.source != 1 && !a.is_satellite() {
            self.warn(
                &format!("{sbase}.source"),
                "is ignored: only satellite tunings use a source",
            );
        }
        if s.password.is_some() && s.username.is_none() {
            self.error(
                &format!("{sbase}.username"),
                "is required when a password is set",
            );
        }
        if let Some(user) = &s.username
            && (user.is_empty() || user.chars().any(char::is_control) || user.len() > 256)
        {
            self.error(
                &format!("{sbase}.username"),
                "must not be empty or contain control characters",
            );
        }
        if let Some(password) = &s.password {
            self.secret(&format!("{sbase}.password"), password);
        }
    }

    /// The `ci` section, and what a `ci` adapter needs (multiplex, bitrate).
    fn adapter_ci(&mut self, base: &str, c: &Config, a: &Adapter) {
        if a.kind == AdapterType::Satip {
            if a.ci.is_some() {
                self.error(
                    &format!("{base}.ci"),
                    "is not allowed on a satip adapter (the CAM sits in the server)",
                );
            }
            for (name, present) in [
                ("multiplex", a.multiplex.is_some()),
                ("bitrate_mbps", a.bitrate_mbps.is_some()),
            ] {
                if present {
                    self.error(&format!("{base}.{name}"), "is only allowed on a ci adapter");
                }
            }
            if a.device_path.is_some() {
                self.warn(
                    &format!("{base}.device_path"),
                    "is ignored on a satip adapter",
                );
            }
            if a.device_index.is_some() {
                self.warn(
                    &format!("{base}.device_index"),
                    "is ignored on a satip adapter",
                );
            }
            return;
        }
        if let Some(ci) = &a.ci {
            let cbase = format!("{base}.ci");
            self.range(&format!("{cbase}.device"), ci.device.into(), 0, 15);
            if let Some(max) = ci.max_services {
                self.range(&format!("{cbase}.max_services"), max.into(), 1, 64);
            }
            self.range(&format!("{cbase}.ca_delay_s"), ci.ca_delay_s.into(), 0, 60);
            if ci.ts_node.is_some() && a.kind != AdapterType::Ci {
                self.error(
                    &format!("{cbase}.ts_node"),
                    "is only allowed on a ci adapter",
                );
            }
        }
        if a.kind == AdapterType::Linux {
            for (name, present) in [
                ("multiplex", a.multiplex.is_some()),
                ("bitrate_mbps", a.bitrate_mbps.is_some()),
            ] {
                if present {
                    self.error(&format!("{base}.{name}"), "is only allowed on a ci adapter");
                }
            }
            return;
        }
        for (name, present) in [("lnb", a.lnb.is_some()), ("diseqc", a.diseqc.is_some())] {
            if present {
                self.error(&format!("{base}.{name}"), "is not allowed on a ci adapter");
            }
        }
        if a.ci.as_ref().is_some_and(|ci| !ci.enabled) {
            self.warn(
                &format!("{base}.ci.enabled"),
                "is false: the multiplex goes through the card but no ca_pmt is sent",
            );
        }
        let bitrate = a.bitrate_mbps;
        if let Some(b) = bitrate
            && (!b.is_finite() || !(1.0..=1000.0).contains(&b))
        {
            self.error(
                &format!("{base}.bitrate_mbps"),
                "must be between 1 and 1000",
            );
        }
        let Some(id) = &a.multiplex else {
            self.error(&format!("{base}.multiplex"), "is required on a ci adapter");
            return;
        };
        let Some(mux) = c.multiplexes.iter().find(|m| &m.id == id) else {
            let ids: Vec<&str> = c.multiplexes.iter().map(|m| m.id.as_str()).collect();
            self.error(
                &format!("{base}.multiplex"),
                super::unknown_reference(id, "a multiplex", "Multiplexes", &ids),
            );
            return;
        };
        if !mux.enabled {
            self.warn(
                &format!("{base}.multiplex"),
                format!("multiplex {id:?} is disabled: the CI card receives nothing"),
            );
        }
        match bitrate {
            Some(limit) if f64::from(mux.bitrate_kbps) / 1000.0 > limit => self.error(
                &format!("{base}.bitrate_mbps"),
                format!(
                    "multiplex {id:?} runs at {} Mbit/s, above the {} Mbit/s of the CI card",
                    mhz(f64::from(mux.bitrate_kbps) / 1000.0),
                    mhz(limit)
                ),
            ),
            Some(_) => {}
            None => self.warn(
                &format!("{base}.bitrate_mbps"),
                "is not set: nothing checks that the multiplex fits the CI card",
            ),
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
        // The server of a SAT>IP adapter does the LNB arithmetic itself.
        if a.kind == AdapterType::Satip {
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
        } else if let Some(u) = a.lnb.as_ref().and_then(|l| l.unicable.as_ref())
            && u.frequency_mhz.is_finite()
        {
            // The tuning word must fit its field: 10 bits (version 1) or 11 bits (version 2).
            let fits = if u.version == 2 {
                (choice.if_mhz.round() - 100.0) <= 2047.0
            } else {
                let t = ((choice.if_mhz + u.frequency_mhz) / 4.0).round() - 350.0;
                (0.0..=1023.0).contains(&t)
            };
            if !fits {
                self.error(
                    &format!("{base}.frequency_mhz"),
                    format!(
                        "intermediate frequency {} MHz does not fit the Unicable tuning word",
                        mhz(choice.if_mhz)
                    ),
                );
            }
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

    /// `lnb.unicable`: ranges per version, and the exclusions (the sequencer owns voltage and
    /// tone, and DiSEqC switches cannot sit behind the single cable).
    fn unicable(&mut self, lnb_base: &str, u: &Unicable, lnb: &Lnb, has_diseqc: bool) {
        let base = format!("{lnb_base}.unicable");
        self.range(&format!("{base}.version"), u.version.into(), 1, 2);
        let (max_scr, max_pos) = match u.version {
            2 => (32, 64),
            _ => (8, 2),
        };
        self.range(&format!("{base}.scr"), u.scr.into(), 1, max_scr);
        match u.position {
            UnicablePosition::Number(n) => {
                self.range(&format!("{base}.position"), n.into(), 1, max_pos);
            }
            UnicablePosition::Letter(UnicableLetter::A | UnicableLetter::B) => {}
        }
        if !u.frequency_mhz.is_finite()
            || u.frequency_mhz < IF_MIN_MHZ
            || u.frequency_mhz > IF_MAX_MHZ
        {
            self.error(
                &format!("{base}.frequency_mhz"),
                format!(
                    "the user band frequency must be {IF_MIN_MHZ:.0}-{IF_MAX_MHZ:.0} MHz (got {} MHz)",
                    mhz(u.frequency_mhz)
                ),
            );
        }
        if has_diseqc {
            self.error(
                &base,
                "cannot be combined with diseqc: Unicable has its own command",
            );
        }
        if lnb.voltage != LnbVoltage::Auto {
            self.error(
                &format!("{lnb_base}.voltage"),
                "cannot be combined with unicable: the Unicable sequence sets the voltage",
            );
        }
        if lnb.tone != LnbTone::Auto {
            self.error(
                &format!("{lnb_base}.tone"),
                "cannot be combined with unicable: the tone is off on a Unicable cable",
            );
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
