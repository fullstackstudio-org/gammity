//! Validation of `softcam[]`, of `descramble` (inputs and adapters) and of output `scramble`.

use std::collections::HashMap;

use super::{ID_RULE, Validator, valid_id};
use crate::{
    model::{
        BissDescramble, BissEDescramble, CamDescramble, CamMode, Config, Descramble,
        DescrambleSource, Input, OutputScramble, PsiMode, Softcam, Stream,
    },
    secret::{Secret, SecretKind},
};

/// Longest shift of the control word switch, in milliseconds.
const SHIFT_MAX_MS: u64 = 10_000;
/// Most ECMs that may be skipped.
const SKIP_ECM_MAX: u64 = 100;

impl Validator {
    pub(super) fn softcams(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, s) in c.softcam.iter().enumerate() {
            let base = format!("softcam[{i}]");
            if !valid_id(&s.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&s.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("softcam id {:?} also appears in softcam[{first}]", s.id),
                );
            }
            self.softcam(&base, s);
        }
    }

    fn softcam(&mut self, base: &str, s: &Softcam) {
        if s.host.trim().is_empty() {
            self.error(&format!("{base}.host"), "must not be empty");
        }
        if s.port == 0 {
            self.error(&format!("{base}.port"), "port 0 is not allowed");
        }
        self.secret(&format!("{base}.password"), &s.password);
        if let Some(key) = &s.des_key {
            self.des_key(&format!("{base}.des_key"), key);
        }
        self.min(&format!("{base}.timeout_s"), s.timeout_s, 1);
        self.min(&format!("{base}.ecm_timeout_ms"), s.ecm_timeout_ms, 100);
        self.range(
            &format!("{base}.max_ecm_per_s"),
            s.max_ecm_per_s.into(),
            1,
            1000,
        );
        self.cam_tunables(base, Some(s.shift_ms), Some(s.skip_ecm));
    }

    /// `shift_ms` and `skip_ecm`, shared by softcams and `cam` descrambling.
    fn cam_tunables(&mut self, base: &str, shift_ms: Option<u32>, skip_ecm: Option<u32>) {
        if let Some(v) = shift_ms {
            self.range(&format!("{base}.shift_ms"), v.into(), 0, SHIFT_MAX_MS);
        }
        if let Some(v) = skip_ecm {
            self.range(&format!("{base}.skip_ecm"), v.into(), 0, SKIP_ECM_MAX);
        }
    }

    /// The newcamd DES key: 14 bytes as 28 hex digits, spaces allowed (`01 02 ... 14`). An
    /// `${env:..}` reference is only checked for its form, as for [`Self::hex_secret`].
    fn des_key(&mut self, path: &str, secret: &Secret) {
        self.secret(path, secret);
        if let SecretKind::Literal = secret.kind() {
            let digits: String = secret.raw().chars().filter(|c| *c != ' ').collect();
            if digits.len() != 28 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                self.error(
                    path,
                    "must be 14 bytes as 28 hex digits (spaces allowed); leave it empty for the \
                     standard newcamd key 01 02 03 04 05 06 07 08 09 10 11 12 13 14",
                );
            }
        }
    }

    /// Check a secret that must be a hex string of one of `lengths` digits. An `${env:..}`
    /// reference is checked for presence only; the value is never part of a message.
    fn hex_secret(&mut self, path: &str, secret: &Secret, lengths: &[usize]) {
        self.secret(path, secret);
        if let SecretKind::Literal = secret.kind() {
            let text = secret.raw();
            let hex = text.bytes().all(|b| b.is_ascii_hexdigit());
            if !hex || !lengths.contains(&text.len()) {
                let wanted = lengths
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" or ");
                self.error(path, format!("must be {wanted} hex digits"));
            }
        }
    }

    /// The `descramble` of every adapter.
    pub(super) fn adapter_descrambles(&mut self, c: &Config) {
        // The global default: every type, `ci` for the dvb inputs only.
        if let Some(d) = &c.descramble {
            self.descramble(c, "descramble", d, true);
        }
        for (i, a) in c.adapters.iter().enumerate() {
            if let Some(d) = &a.descramble {
                let base = format!("adapters[{i}].descramble");
                // biss, biss_e, ci and cam are all allowed as the default of the dvb inputs.
                self.descramble(c, &base, d, true);
                if matches!(d, Descramble::Ci(_)) && !has_ci(a) {
                    self.warn(
                        &format!("{base}.type"),
                        "the adapter has no enabled ci section: its inputs are not descrambled",
                    );
                }
            }
        }
    }

    /// The descrambling of one input (its own, or the default of its adapter) in `stream`.
    pub(super) fn input_descramble(
        &mut self,
        c: &Config,
        base: &str,
        input: &Input,
        stream: &Stream,
    ) {
        if let Some(d) = input.descramble() {
            self.descramble(
                c,
                &format!("{base}.descramble"),
                d,
                matches!(input, Input::Dvb(_)),
            );
        }
        if let Input::Dvb(dvb) = input
            && let Some(e) = c.effective_descramble(input)
            && matches!(e.descramble, Descramble::Ci(_))
            && !matches!(e.source, DescrambleSource::Adapter(_))
            && let Some(a) = c.adapters.iter().find(|a| a.id == dvb.adapter)
            && !has_ci(a)
        {
            let path = if e.source == DescrambleSource::Input {
                format!("{base}.descramble.type")
            } else {
                format!("{base}.adapter")
            };
            self.warn(
                &path,
                format!(
                    "adapter {:?} has no enabled ci section: the input is not descrambled",
                    a.id
                ),
            );
        }
        // A softcam descrambles the program the stream takes (its ECMs and PMT), so an input
        // without a `pnr` that inherits a softcam from its adapter has no program to follow.
        if input.pnr().is_none()
            && let Some(e) = c.effective_descramble(input)
            && e.source != DescrambleSource::Input
            && matches!(e.descramble, Descramble::Cam(_))
        {
            let from = match &e.source {
                DescrambleSource::Adapter(id) => format!("adapter {id:?}"),
                _ => "the global setting".to_owned(),
            };
            // The setting that is inherited sits on the adapter of a dvb input; other inputs
            // inherit the global default, which is not a setting of the input: name the input.
            let path = match (&e.source, input) {
                (DescrambleSource::Adapter(_), Input::Dvb(_)) => format!("{base}.adapter"),
                _ => base.to_owned(),
            };
            self.warn(
                &path,
                format!(
                    "the softcam default of {from} descrambles one program per input: set a pnr \
                     on this input, or the program the stream takes is the only one descrambled"
                ),
            );
        }
        if let Some(d) = c.input_descramble(input)
            && stream.processing.psi.mode == PsiMode::Passthrough
        {
            let path = if input.descramble().is_some() {
                format!("{base}.descramble")
            } else {
                format!("{base}.adapter")
            };
            self.warn(
                &path,
                format!(
                    "{} descrambling with processing.psi.mode = \"passthrough\": the CA \
                     descriptors stay in the PMT",
                    d.kind()
                ),
            );
        }
    }

    fn descramble(&mut self, c: &Config, base: &str, d: &Descramble, ci_allowed: bool) {
        match d {
            Descramble::Biss(b) => self.biss_descramble(base, b),
            Descramble::BissE(b) => self.biss_e_descramble(base, b),
            Descramble::Cam(cam) => self.cam_descramble(c, base, cam),
            Descramble::Off(_) => {}
            Descramble::Ci(_) => {
                if !ci_allowed {
                    self.error(
                        &format!("{base}.type"),
                        "type \"ci\" is only allowed on a dvb input",
                    );
                }
            }
        }
    }

    fn biss_descramble(&mut self, base: &str, b: &BissDescramble) {
        self.hex_secret(&format!("{base}.key"), &b.key, &[12, 16]);
    }

    fn biss_e_descramble(&mut self, base: &str, b: &BissEDescramble) {
        self.hex_secret(&format!("{base}.esw"), &b.esw, &[16]);
        self.hex_secret(&format!("{base}.id"), &b.id, &[14, 16]);
    }

    fn cam_descramble(&mut self, c: &Config, base: &str, cam: &CamDescramble) {
        if cam.cams.is_empty() {
            self.error(&format!("{base}.cams"), "at least one softcam is required");
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (j, id) in cam.cams.iter().enumerate() {
            let path = format!("{base}.cams[{j}]");
            if let Some(first) = seen.insert(id, j) {
                self.error(
                    &path,
                    format!("softcam {id:?} is already listed in {base}.cams[{first}]"),
                );
                continue;
            }
            match c.softcam(id) {
                None => {
                    let ids: Vec<&str> = c.softcam.iter().map(|s| s.id.as_str()).collect();
                    self.error(
                        &path,
                        super::unknown_reference(
                            id,
                            "a softcam",
                            "Settings \u{2192} Conditional access",
                            &ids,
                        ),
                    );
                }
                Some(s) if !s.enabled => self.warn(
                    &path,
                    format!("softcam {id:?} is disabled: it is never asked for control words"),
                ),
                Some(_) => {}
            }
        }
        if let Some(pid) = cam.ecm_pid {
            self.range(&format!("{base}.ecm_pid"), pid.into(), 0x20, 0x1FFE);
        }
        self.cam_tunables(base, cam.shift_ms, cam.skip_ecm);
        if let Some(v) = cam.failover_after {
            self.range(&format!("{base}.failover_after"), v.into(), 1, 100);
        }
        if let Some(v) = cam.return_after_s {
            self.range(&format!("{base}.return_after_s"), v.into(), 10, 3600);
        }
        if cam.mode == CamMode::Parallel && cam.cams.len() < 2 {
            self.warn(
                &format!("{base}.mode"),
                "mode \"parallel\" needs a backup softcam: with one softcam it works like \"failover\"",
            );
        }
    }

    /// The `scramble` of an output at `base`.
    pub(super) fn output_scramble(&mut self, base: &str, scramble: &OutputScramble) {
        let base = format!("{base}.scramble");
        match scramble {
            OutputScramble::Biss(b) => self.hex_secret(&format!("{base}.key"), &b.key, &[12, 16]),
        }
    }
}

/// Whether `a` has a CI that can descramble: an enabled `ci` section, or a `ci` adapter.
fn has_ci(a: &crate::model::Adapter) -> bool {
    a.kind == crate::model::AdapterType::Ci || a.ci_enabled().is_some()
}
