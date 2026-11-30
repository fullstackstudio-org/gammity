//! `dvb_tune` -> `adapters[]`.

use gammity_config::model::Fec;
use serde_json::{Map, Value, json};

use super::{Conv, Entry};
use crate::value::{as_bool, as_f64, as_text, as_u64, show};

/// Keys read by [`Conv::adapter`]; anything else is reported.
const KNOWN: &[&str] = &[
    "id",
    "name",
    "enable",
    "adapter",
    "device",
    "type",
    "tp",
    "frequency",
    "polarization",
    "symbolrate",
    "lnb",
    "lof1",
    "lof2",
    "slof",
    "tone",
    "lnb_sharing",
    "diseqc",
    "diseqc_mode",
    "modulation",
    "fec",
    "rolloff",
    "pilot",
    "stream_id",
    "plp_id",
    "pls_code",
    "pls_mode",
    "bandwidth",
    "guardinterval",
    "guard_interval",
    "transmitmode",
    "transmission_mode",
    "hierarchy",
    "budget",
    "biss",
    "ca_pmt_delay",
    "ca_delay",
    "timeout",
    "no_event",
    "raw_signal",
    "log_signal",
    "dvb_api_v3",
    "buffer_size",
    "virtual",
    "satip",
    "mac",
    "unicable",
    "uni_scr",
    "uni_frequency",
    "uni_mode",
    "uni_pos",
    "uni_pin",
];

/// Keys whose effect gammity has built in or does not need.
const IGNORED: &[(&str, &str)] = &[
    ("no_event", "gammity always monitors adapters"),
    (
        "raw_signal",
        "gammity reports signal values in dB and percent",
    ),
    (
        "log_signal",
        "gammity shows the signal in the dashboard and the metrics",
    ),
    ("dvb_api_v3", "gammity uses the DVB API v5"),
    (
        "buffer_size",
        "the DVR buffer is `dvr_buffer_kb` (default 4096 KiB)",
    ),
    (
        "timeout",
        "gammity uses `lock_timeout_s` and `no_data_restart_s`; check them",
    ),
];

impl Conv {
    pub(super) fn adapter(&mut self, entry: &Entry) {
        let path = entry.path.as_str();
        let source_id = entry
            .get("id")
            .and_then(as_text)
            .or_else(|| entry.var.clone())
            .or_else(|| entry.get("name").and_then(as_text))
            .unwrap_or_default();
        match self.adapter_object(entry, &source_id) {
            Ok(value) => {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                for alias in [Some(source_id.clone()), entry.var.clone()]
                    .into_iter()
                    .flatten()
                {
                    self.adapter_map.insert(alias, id.clone());
                }
                Conv::push_item(&mut self.out.adapters, value, path);
            }
            Err(reason) => {
                self.report
                    .unsupported(path, format!("adapter not imported: {reason}"));
                self.adapters_skipped
                    .insert(source_id.clone(), reason.clone());
                if let Some(var) = &entry.var {
                    self.adapters_skipped.insert(var.clone(), reason);
                }
            }
        }
    }

    /// Astra's `unicable`, `uni_scr`, `uni_frequency`, `uni_mode`, `uni_pos` and `uni_pin` as
    /// `lnb.unicable`. `unicable` may also be written `scr:frequency`. `None` when the adapter
    /// does not use Unicable, or when it cannot be converted (reported).
    fn unicable<'a>(
        &mut self,
        path: &str,
        get: impl Fn(&str) -> Option<&'a Value>,
    ) -> Option<Value> {
        let flag = get("unicable");
        let off = flag.and_then(as_bool) == Some(false) && get("uni_scr").is_none();
        if (flag.is_none() && get("uni_scr").is_none()) || off {
            return None;
        }
        let text = flag
            .and_then(as_text)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mode = get("uni_mode")
            .and_then(as_text)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let version: u8 = if [&text, &mode]
            .iter()
            .any(|t| *t == "2" || t.contains("50607") || t.contains("jess"))
        {
            2
        } else {
            1
        };
        let mut scr = get("uni_scr").and_then(as_u64);
        let mut frequency = get("uni_frequency").and_then(as_f64);
        if let Some((a, b)) = text.split_once(':') {
            scr = scr.or_else(|| a.trim().parse().ok());
            frequency = frequency.or_else(|| b.trim().replace(',', ".").parse().ok());
        }
        let (Some(scr), Some(frequency)) = (scr, frequency) else {
            self.report
                .unsupported(path, "Unicable without `uni_scr` and `uni_frequency`")
                .hint("set `lnb.unicable` by hand (version, scr, frequency_mhz, position)");
            return None;
        };
        let position = match get("uni_pos").and_then(as_text) {
            Some(p) if p.eq_ignore_ascii_case("b") => json!("b"),
            Some(p) => p
                .trim()
                .parse::<u64>()
                .map_or_else(|_| json!("a"), |n| json!(n)),
            None => json!("a"),
        };
        let mut unicable = json!({
            "version": version,
            "scr": scr,
            "frequency_mhz": frequency,
            "position": position,
        });
        if let Some(pin) = get("uni_pin").and_then(as_u64) {
            unicable["pin"] = json!(pin);
        }
        self.report.warn(
            path,
            format!(
                "Unicable converted as version {version}, user band {scr} at {frequency} MHz:                  gammity counts user bands from 1; check the number against the installation"
            ),
        );
        Some(unicable)
    }

    fn adapter_object(&mut self, entry: &Entry, source_id: &str) -> Result<Value, String> {
        let path = entry.path.as_str();
        if let Some(v) = entry.get("virtual").and_then(as_text) {
            return Err(match v.as_str() {
                "ci" => "a virtual CI adapter (external CI) has no direct counterpart; gammity's `ci` adapter type works on a multiplex, see docs/cas.md".to_owned(),
                other => format!("virtual adapters of type `{other}` are not supported"),
            });
        }
        if entry.get("satip").is_some() || entry.get("mac").is_some() {
            return Err("network tuners are not converted: add a SAT>IP server as an adapter of type `satip` by hand (see docs/dvb.md); MAC address tuners are not supported".to_owned());
        }
        let kind = entry
            .get("type")
            .and_then(as_text)
            .unwrap_or_else(|| "S2".to_owned())
            .to_ascii_lowercase();
        let (system, annex) = match kind.as_str() {
            "s" | "dvbs" | "dvb-s" => ("dvbs", None),
            "s2" | "dvbs2" | "dvb-s2" => ("dvbs2", None),
            "t" | "dvbt" | "dvb-t" => ("dvbt", None),
            "t2" | "dvbt2" | "dvb-t2" => ("dvbt2", None),
            "c" | "c/a" | "c/ac" | "dvbc" | "dvb-c" => ("dvbc", None),
            "c/b" => ("dvbc", Some("b")),
            "c/c" => ("dvbc", Some("c")),
            "atsc" | "isdbt" | "isdb-t" => {
                return Err(format!(
                    "delivery system `{kind}` is not supported by gammity"
                ));
            }
            other => return Err(format!("unknown delivery system `{other}`")),
        };

        // `tp` = frequency:polarization:symbolrate, `lnb` = lof1:lof2:slof.
        let mut fields = entry.value.clone();
        if let Some(tp) = entry.get("tp").and_then(as_text) {
            let parts: Vec<&str> = tp.split(':').collect();
            for (key, part) in ["frequency", "polarization", "symbolrate"]
                .iter()
                .zip(parts)
            {
                if !part.is_empty() {
                    fields.entry((*key).to_owned()).or_insert(json!(part));
                }
            }
        }
        if let Some(lnb) = entry.get("lnb").and_then(as_text) {
            let parts: Vec<&str> = lnb.split(':').collect();
            for (key, part) in ["lof1", "lof2", "slof"].iter().zip(parts) {
                if !part.is_empty() {
                    fields.entry((*key).to_owned()).or_insert(json!(part));
                }
            }
        }
        let get = |k: &str| fields.get(k).filter(|v| !v.is_null());

        let mut out = Map::new();
        if let Some(name) = get("name").and_then(as_text) {
            out.insert("name".into(), json!(name));
        }
        if get("enable").and_then(as_bool) == Some(false) {
            out.insert("enabled".into(), json!(false));
        }
        // `adapter` may be "N.M" (adapter N, frontend M).
        let (number, frontend) = match get("adapter") {
            Some(Value::String(s)) if s.contains('.') => {
                let (a, f) = s.split_once('.').unwrap_or((s, "0"));
                (a.trim().parse::<u64>().ok(), f.trim().parse::<u64>().ok())
            }
            Some(v) => (as_u64(v), None),
            None => (Some(0), None),
        };
        let number = number
            .filter(|n| *n <= 63)
            .ok_or("`adapter` must be 0 to 63")?;
        let frontend = frontend
            .or_else(|| get("device").and_then(as_u64))
            .unwrap_or(0);
        if frontend > 63 {
            return Err("`device` must be 0 to 63".to_owned());
        }
        if number != 0 {
            out.insert("adapter".into(), json!(number));
        }
        if frontend != 0 {
            out.insert("frontend".into(), json!(frontend));
        }

        let frequency = get("frequency").and_then(as_f64).ok_or("no frequency")?;
        let mut tune = Map::new();
        tune.insert("system".into(), json!(system));
        let satellite = system.starts_with("dvbs");
        // Astra takes MHz; values that only make sense in kHz are converted.
        let frequency_mhz =
            if (satellite && frequency > 100_000.0) || (!satellite && frequency > 10_000.0) {
                frequency / 1000.0
            } else {
                frequency
            };
        tune.insert("frequency_mhz".into(), json!(frequency_mhz));

        if satellite {
            let pol = get("polarization")
                .and_then(as_text)
                .ok_or("no polarization")?
                .to_ascii_lowercase();
            let pol = match pol.as_str() {
                "h" | "horizontal" => "h",
                "v" | "vertical" => "v",
                "l" | "left" => "l",
                "r" | "right" => "r",
                other => return Err(format!("unknown polarization `{other}`")),
            };
            tune.insert("polarization".into(), json!(pol));
            tune.insert("symbol_rate".into(), json!(symbol_rate(get("symbolrate"))?));
            self.fec(path, system, get("fec"), &mut tune);
            if system == "dvbs2" {
                if let Some(m) = get("modulation").and_then(as_text) {
                    match m.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
                        "auto" | "none" => {}
                        "qpsk" => {
                            tune.insert("modulation".into(), json!("qpsk"));
                        }
                        "psk8" | "8psk" => {
                            tune.insert("modulation".into(), json!("8psk"));
                        }
                        "apsk16" | "16apsk" => {
                            tune.insert("modulation".into(), json!("16apsk"));
                        }
                        "apsk32" | "32apsk" => {
                            tune.insert("modulation".into(), json!("32apsk"));
                        }
                        other => {
                            self.report.warn(
                                path,
                                format!("modulation `{other}` is not known; `auto` is used"),
                            );
                        }
                    }
                }
                if let Some(r) = get("rolloff").and_then(as_text) {
                    let r = r.trim_start_matches("0.").to_ascii_lowercase();
                    match r.as_str() {
                        "35" | "25" | "20" => {
                            tune.insert("rolloff".into(), json!(r));
                        }
                        "auto" => {}
                        other => {
                            self.report.warn(
                                path,
                                format!("roll-off `{other}` is not known; `auto` is used"),
                            );
                        }
                    }
                }
                if let Some(p) = get("pilot").and_then(as_text) {
                    let p = p.to_ascii_lowercase();
                    if p == "on" || p == "off" {
                        tune.insert("pilot".into(), json!(p));
                    }
                }
                if let Some(sid) = get("stream_id").and_then(as_u64) {
                    if sid <= 255 {
                        tune.insert("stream_id".into(), json!(sid));
                    } else {
                        self.report
                            .warn(path, format!("stream_id {sid} is above 255; left out"));
                    }
                }
                if let Some(code) = get("pls_code").and_then(as_u64) {
                    let mode = get("pls_mode")
                        .and_then(as_text)
                        .map(|m| m.to_ascii_lowercase())
                        .unwrap_or_else(|| "root".to_owned());
                    if (mode == "root" || mode == "gold") && code <= 262_143 {
                        tune.insert("pls".into(), json!({ "mode": mode, "code": code }));
                    } else {
                        self.report
                            .warn(path, "PLS settings not understood; left out");
                    }
                }
            } else if get("modulation").is_some() || get("rolloff").is_some() {
                self.report.info(
                    path,
                    "modulation and roll-off do not apply to DVB-S; use type S2 for those",
                );
            }
            let mut lnb = Map::new();
            let lof = |k: &str| get(k).and_then(as_f64).filter(|f| *f > 0.0);
            match (lof("lof1"), lof("lof2"), lof("slof")) {
                (None, None, None) => {}
                (Some(l1), Some(l2), Some(s)) => {
                    if (l1, l2, s) != (9750.0, 10600.0, 11700.0) {
                        lnb.insert("lof1".into(), json!(l1));
                        lnb.insert("lof2".into(), json!(l2));
                        lnb.insert("slof".into(), json!(s));
                    }
                }
                (Some(l1), None, None) => {
                    lnb.insert("type".into(), json!("single"));
                    lnb.insert("lof1".into(), json!(l1));
                }
                _ => {
                    self.report.warn(
                        path,
                        "LNB with lof2 or slof but not all three values; a universal LNB is assumed",
                    );
                }
            }
            if get("tone").and_then(as_bool) == Some(true) {
                lnb.insert("tone".into(), json!("on"));
            }
            if get("lnb_sharing").and_then(as_bool) == Some(true) {
                lnb.insert("voltage".into(), json!("off"));
                self.report.warn(
                    path,
                    "LNB sharing: the LNB voltage is switched off; another receiver must power the LNB and select the band",
                );
            }
            let unicable = self.unicable(path, |k| get(k));
            if let Some(unicable) = &unicable {
                // Unicable owns voltage, tone and the switch commands.
                let tone = lnb.remove("tone").is_some();
                let voltage = lnb.remove("voltage").is_some();
                if tone || voltage {
                    self.report.warn(
                        path,
                        "tone and LNB sharing do not apply with Unicable; left out",
                    );
                }
                lnb.insert("unicable".into(), unicable.clone());
            }
            if !lnb.is_empty() {
                out.insert("lnb".into(), Value::Object(lnb));
            }
            if unicable.is_some() && get("diseqc").is_some() {
                self.report
                    .warn(path, "diseqc does not apply with Unicable; left out");
            } else if let Some(port) = get("diseqc").and_then(as_u64).filter(|p| *p > 0) {
                let mode = get("diseqc_mode")
                    .and_then(as_text)
                    .unwrap_or_else(|| "1.0".to_owned())
                    .to_ascii_lowercase();
                match (mode.as_str(), port) {
                    ("1.0" | "", 1..=4) => {
                        out.insert("diseqc".into(), json!({ "committed": port }));
                    }
                    ("1.1", 1..=16) => {
                        out.insert("diseqc".into(), json!({ "uncommitted": port }));
                    }
                    ("toneburst", 1 | 2) => {
                        let burst = if port == 1 { "a" } else { "b" };
                        out.insert("diseqc".into(), json!({ "tone_burst": burst }));
                    }
                    _ => {
                        self.report
                            .unsupported(path, format!("DiSEqC mode `{mode}` port {port} is not converted"))
                            .hint("set `diseqc` (committed, uncommitted, tone_burst or raw commands) by hand");
                    }
                }
            }
        } else {
            match system {
                "dvbt" | "dvbt2" => {
                    if let Some(bw) = get("bandwidth").and_then(as_text) {
                        let text = bw.to_ascii_lowercase().replace("mhz", "").replace(',', ".");
                        match text.trim() {
                            "auto" | "" => {}
                            t => match t.parse::<f64>() {
                                Ok(v) => {
                                    let mhz = if v > 100.0 { v / 1000.0 } else { v };
                                    tune.insert("bandwidth_mhz".into(), json!(mhz));
                                }
                                Err(_) => {
                                    self.report.warn(
                                        path,
                                        format!("bandwidth `{bw}` not understood; automatic"),
                                    );
                                }
                            },
                        }
                    }
                    if let Some(m) = get("modulation").and_then(as_text) {
                        let m = m.to_ascii_lowercase().replace(['-', '_', '/'], "");
                        match m.as_str() {
                            "qpsk" | "qam16" | "qam64" | "qam256" => {
                                tune.insert("modulation".into(), json!(m));
                            }
                            "auto" => {}
                            other => {
                                self.report.warn(
                                    path,
                                    format!("modulation `{other}` is not known; `auto` is used"),
                                );
                            }
                        }
                    }
                    self.fec(path, system, get("fec"), &mut tune);
                    let gi = get("guardinterval").or_else(|| get("guard_interval"));
                    if let Some(g) = gi.and_then(as_text) {
                        let g = g.to_ascii_lowercase();
                        if ["1/32", "1/16", "1/8", "1/4", "1/128", "19/128", "19/256"]
                            .contains(&g.as_str())
                        {
                            tune.insert("guard_interval".into(), json!(g));
                        }
                    }
                    let tm = get("transmitmode").or_else(|| get("transmission_mode"));
                    if let Some(t) = tm.and_then(as_text) {
                        let t = t.to_ascii_lowercase();
                        if ["1k", "2k", "4k", "8k", "16k", "32k"].contains(&t.as_str()) {
                            tune.insert("transmission_mode".into(), json!(t));
                        }
                    }
                    if let Some(h) = get("hierarchy").and_then(as_text) {
                        let h = h.to_ascii_lowercase();
                        if ["none", "1", "2", "4"].contains(&h.as_str()) {
                            tune.insert("hierarchy".into(), json!(h));
                        }
                    }
                    if system == "dvbt2"
                        && let Some(plp) =
                            get("plp_id").or_else(|| get("stream_id")).and_then(as_u64)
                    {
                        if plp <= 255 {
                            tune.insert("plp_id".into(), json!(plp));
                        } else {
                            self.report
                                .warn(path, format!("PLP id {plp} is above 255; left out"));
                        }
                    }
                }
                _ => {
                    // DVB-C.
                    tune.insert("symbol_rate".into(), json!(symbol_rate(get("symbolrate"))?));
                    if let Some(m) = get("modulation").and_then(as_text) {
                        let m = m.to_ascii_lowercase().replace(['-', '_', '/'], "");
                        match m.as_str() {
                            "qam16" | "qam32" | "qam64" | "qam128" | "qam256" => {
                                tune.insert("modulation".into(), json!(m));
                            }
                            "auto" => {}
                            other => {
                                self.report.warn(
                                    path,
                                    format!("modulation `{other}` is not known; `auto` is used"),
                                );
                            }
                        }
                    }
                    self.fec(path, system, get("fec"), &mut tune);
                    if let Some(a) = annex {
                        tune.insert("annex".into(), json!(a));
                    }
                }
            }
        }
        out.insert("tune".into(), Value::Object(tune));

        if get("budget").and_then(as_bool) == Some(true) {
            out.insert("pid_filter".into(), json!("off"));
        }
        if let Some(key) = get("biss").and_then(as_text) {
            out.insert("descramble".into(), json!({ "type": "biss", "key": key }));
        }
        if let Some(delay) = get("ca_pmt_delay")
            .or_else(|| get("ca_delay"))
            .and_then(as_u64)
        {
            out.insert("ci".into(), json!({ "ca_delay_s": delay.min(60) }));
            if delay > 60 {
                self.report.warn(
                    path,
                    format!("CA delay {delay} s is above gammity's 60 s; 60 is used"),
                );
            }
        }
        for (key, value) in &entry.value {
            if !KNOWN.contains(&key.as_str()) {
                self.report.unsupported(
                    &format!("{path}.{key}"),
                    format!("adapter option `{key}` ({}) is not converted", show(value)),
                );
            } else if let Some((_, note)) = IGNORED.iter().find(|(k, _)| k == key) {
                self.report
                    .info(&format!("{path}.{key}"), format!("not converted: {note}"));
            }
        }
        let id = self.adapter_ids.claim(source_id, "adapter");
        self.note_id(path, "adapter", source_id, &id);
        out.insert("id".into(), json!(id));
        Ok(Value::Object(out))
    }

    fn fec(
        &mut self,
        path: &str,
        system: &str,
        value: Option<&Value>,
        tune: &mut Map<String, Value>,
    ) {
        let Some(text) = value.and_then(as_text) else {
            return;
        };
        let mut fec = text.to_ascii_lowercase();
        if fec.len() == 2 && fec.bytes().all(|b| b.is_ascii_digit()) {
            fec = format!("{}/{}", &fec[..1], &fec[1..]);
        } else if fec == "910" {
            fec = "9/10".to_owned();
        }
        match serde_json::from_value::<Fec>(json!(fec)) {
            Ok(Fec::Auto) => {}
            Ok(f) if f.valid_for(system) => {
                tune.insert("fec".into(), json!(f.as_str()));
            }
            _ => {
                self.report.warn(
                    path,
                    format!("FEC `{text}` does not apply to {system}; `auto` is used"),
                );
            }
        }
    }
}

/// Symbol rate in kSym/s; Astra takes kBaud, values that only make sense in Baud are
/// converted.
fn symbol_rate(value: Option<&Value>) -> Result<u64, String> {
    let rate = value.and_then(as_f64).ok_or("no symbol rate")?;
    let ksym = if rate > 100_000.0 {
        rate / 1000.0
    } else {
        rate
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(ksym.round() as u64)
}
