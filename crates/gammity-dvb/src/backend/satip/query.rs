//! The SAT>IP tuning query (SAT>IP specification 1.2.2, section 3.5): the typed tune
//! parameters of an adapter as the `?src=..&freq=..` part of the RTSP `SETUP` URL, and the
//! `pids=` / `addpids=` / `delpids=` parameters of `PLAY`.
//!
//! Pure: no I/O. The parameter order follows the examples of the specification (`src`, `fe`,
//! `freq`, `pol`, `ro`, `msys`, `mtype`, `plts`, `sr`, `fec` for DVB-S/S2; `fe`, `freq`,
//! `bw`, `msys`, `tmode`, `mtype`, `gi`, `fec`, `plp` for DVB-T/T2; `fe`, `freq`, `msys`,
//! `mtype`, `sr`, `c2tft`, `ds`, `plp` for DVB-C/C2).

use std::collections::BTreeSet;

use gammity_config::model::{Fec, GuardInterval, Pilot, Polarization, Rolloff, TransmissionMode};

use crate::{
    backend::FilterPlan,
    params::{DeliverySystem, DtvProp, Modulation, TuneProps},
};

/// Why a tuning cannot be expressed as a SAT>IP query.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// The SAT>IP specification has no parameter value for something that is configured.
    #[error("SAT>IP cannot express {0}")]
    Unsupported(String),
    /// The properties do not hold what the delivery system needs.
    #[error("the tuning has no {0}")]
    Missing(&'static str),
}

/// The tuning part of a SAT>IP URL: ordered `name=value` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pairs: Vec<(&'static str, String)>,
}

impl Query {
    /// The query for `props`. `source` is the satellite position (`src`, satellite systems
    /// only), `fe` the frontend to use, if the server should not pick one.
    ///
    /// # Errors
    ///
    /// [`QueryError`] for a tuning SAT>IP 1.2.2 has no parameter for: DVB-C annex B and C,
    /// code rates 1/3, 1/4 and 2/5, multistream (`stream_id`, `pls`) on DVB-S2, an unusual
    /// bandwidth.
    pub fn from_props(props: &TuneProps, source: u8, fe: Option<u8>) -> Result<Self, QueryError> {
        let mut q = Self { pairs: Vec::new() };
        let sat = props.system.is_satellite();
        if sat {
            q.push("src", source.to_string());
        }
        if let Some(fe) = fe {
            q.push("fe", fe.to_string());
        }
        q.push("freq", mhz(props.transponder_khz));
        match props.system {
            DeliverySystem::DvbS | DeliverySystem::DvbS2 => q.satellite(props)?,
            DeliverySystem::DvbT | DeliverySystem::DvbT2 => q.terrestrial(props)?,
            DeliverySystem::DvbCAnnexA => q.cable(props)?,
            DeliverySystem::DvbCAnnexB | DeliverySystem::DvbCAnnexC => {
                return Err(QueryError::Unsupported(
                    "DVB-C annex B or C (only annex A exists)".to_owned(),
                ));
            }
        }
        Ok(q)
    }

    /// A DVB-C2 query (the config has no DVB-C2 tuning yet; the builder exists so that the
    /// query for it is defined and tested). `c2tft` is the data slice tuning type, `ds` the
    /// data slice, `plp` the physical layer pipe.
    #[must_use]
    pub fn dvbc2(
        frequency_khz: u32,
        modulation: &'static str,
        symbol_rate_ksym: u32,
        (c2tft, ds, plp): (u8, u8, u8),
        fe: Option<u8>,
    ) -> Self {
        let mut q = Self { pairs: Vec::new() };
        if let Some(fe) = fe {
            q.push("fe", fe.to_string());
        }
        q.push("freq", mhz(frequency_khz));
        q.push("msys", "dvbc2".to_owned());
        q.push("mtype", modulation.to_owned());
        q.push("sr", symbol_rate_ksym.to_string());
        q.push("c2tft", c2tft.to_string());
        q.push("ds", ds.to_string());
        q.push("plp", plp.to_string());
        q
    }

    fn push(&mut self, name: &'static str, value: String) {
        self.pairs.push((name, value));
    }

    fn satellite(&mut self, props: &TuneProps) -> Result<(), QueryError> {
        let pol = props
            .polarization
            .ok_or(QueryError::Missing("polarization"))?;
        self.push("pol", polarization(pol).to_owned());
        let dvbs2 = props.system == DeliverySystem::DvbS2;
        if dvbs2 {
            if props.find_stream_id().is_some() || props.scrambling_sequence_index().is_some() {
                return Err(QueryError::Unsupported(
                    "multistream (stream_id, pls) on DVB-S2".to_owned(),
                ));
            }
            if let Some(ro) = props.find_rolloff().and_then(rolloff) {
                self.push("ro", ro.to_owned());
            }
        }
        self.push("msys", if dvbs2 { "dvbs2" } else { "dvbs" }.to_owned());
        if dvbs2 && let Some(m) = props.find_modulation().and_then(sat_modulation) {
            self.push("mtype", m.to_owned());
        }
        if dvbs2 && let Some(p) = props.find_pilot().and_then(pilot) {
            self.push("plts", p.to_owned());
        }
        self.push(
            "sr",
            props
                .find_symbol_rate()
                .ok_or(QueryError::Missing("symbol rate"))?
                .div_ceil(1000)
                .to_string(),
        );
        if let Some(fec) = props.find_fec().map(code_rate).transpose()?.flatten() {
            self.push("fec", fec.to_owned());
        }
        Ok(())
    }

    fn terrestrial(&mut self, props: &TuneProps) -> Result<(), QueryError> {
        if let Some(hz) = props.find_bandwidth() {
            self.push("bw", bandwidth(hz)?);
        }
        let t2 = props.system == DeliverySystem::DvbT2;
        self.push("msys", if t2 { "dvbt2" } else { "dvbt" }.to_owned());
        if let Some(mode) = props.find_transmission_mode().and_then(transmission_mode) {
            self.push("tmode", mode.to_owned());
        }
        if let Some(m) = props.find_modulation().and_then(qam_modulation) {
            self.push("mtype", m.to_owned());
        }
        if let Some(gi) = props.find_guard_interval().and_then(guard_interval) {
            self.push("gi", gi.to_owned());
        }
        if let Some(fec) = props
            .find_code_rate_hp()
            .map(code_rate)
            .transpose()?
            .flatten()
        {
            self.push("fec", fec.to_owned());
        }
        if t2 && let Some(plp) = props.find_stream_id() {
            self.push("plp", plp.to_string());
        }
        Ok(())
    }

    fn cable(&mut self, props: &TuneProps) -> Result<(), QueryError> {
        self.push("msys", "dvbc".to_owned());
        if let Some(m) = props.find_modulation().and_then(qam_modulation) {
            self.push("mtype", m.to_owned());
        }
        self.push(
            "sr",
            props
                .find_symbol_rate()
                .ok_or(QueryError::Missing("symbol rate"))?
                .div_ceil(1000)
                .to_string(),
        );
        Ok(())
    }

    /// The value of parameter `name`, if the query has it.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    /// `name=value&name=value`, in the specification's order.
    #[must_use]
    pub fn render(&self) -> String {
        self.pairs
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// The `pids=` value for `plan`: `all` for the whole transport stream, `none` for nothing,
/// otherwise the PIDs in ascending order.
#[must_use]
pub fn pids_value(plan: &FilterPlan) -> String {
    match plan {
        FilterPlan::WholeTs => "all".to_owned(),
        FilterPlan::Pids(set) if set.is_empty() => "none".to_owned(),
        FilterPlan::Pids(set) => list(set),
    }
}

fn list(set: &BTreeSet<u16>) -> String {
    set.iter().map(u16::to_string).collect::<Vec<_>>().join(",")
}

/// The parameters that take a running stream from the PIDs of `from` to those of `to`.
/// `pids=` replaces the list (also when the whole TS is involved); between two PID sets
/// only the difference travels as `addpids=` and `delpids=` (the new ones first on the
/// wire, so a running stream sees no gap). `None` when nothing changes.
#[must_use]
pub fn pids_change(from: &FilterPlan, to: &FilterPlan) -> Option<String> {
    if from == to {
        return None;
    }
    match (from, to) {
        (FilterPlan::Pids(old), FilterPlan::Pids(new)) if !old.is_empty() && !new.is_empty() => {
            let add: BTreeSet<u16> = new.difference(old).copied().collect();
            let del: BTreeSet<u16> = old.difference(new).copied().collect();
            let mut parts = Vec::new();
            if !add.is_empty() {
                parts.push(format!("addpids={}", list(&add)));
            }
            if !del.is_empty() {
                parts.push(format!("delpids={}", list(&del)));
            }
            Some(parts.join("&"))
        }
        _ => Some(format!("pids={}", pids_value(to))),
    }
}

/// kHz as MHz with up to three decimals, trailing zeros dropped (`11361`, `11361.5`).
fn mhz(khz: u32) -> String {
    let (whole, frac) = (khz / 1000, khz % 1000);
    if frac == 0 {
        whole.to_string()
    } else {
        let frac = format!("{frac:03}");
        format!("{whole}.{}", frac.trim_end_matches('0'))
    }
}

fn polarization(p: Polarization) -> &'static str {
    match p {
        Polarization::H => "h",
        Polarization::V => "v",
        Polarization::L => "l",
        Polarization::R => "r",
    }
}

fn rolloff(r: Rolloff) -> Option<&'static str> {
    match r {
        Rolloff::Auto => None,
        Rolloff::R35 => Some("0.35"),
        Rolloff::R25 => Some("0.25"),
        Rolloff::R20 => Some("0.20"),
    }
}

fn pilot(p: Pilot) -> Option<&'static str> {
    match p {
        Pilot::Auto => None,
        Pilot::On => Some("on"),
        Pilot::Off => Some("off"),
    }
}

fn sat_modulation(m: Modulation) -> Option<&'static str> {
    match m {
        Modulation::Qpsk => Some("qpsk"),
        Modulation::Psk8 => Some("8psk"),
        Modulation::Apsk16 => Some("16apsk"),
        Modulation::Apsk32 => Some("32apsk"),
        _ => None,
    }
}

fn qam_modulation(m: Modulation) -> Option<&'static str> {
    match m {
        Modulation::Qpsk => Some("qpsk"),
        Modulation::Qam16 => Some("16qam"),
        Modulation::Qam32 => Some("32qam"),
        Modulation::Qam64 => Some("64qam"),
        Modulation::Qam128 => Some("128qam"),
        Modulation::Qam256 => Some("256qam"),
        _ => None,
    }
}

/// The `fec` value: `Ok(None)` for automatic (the parameter is left out).
fn code_rate(fec: Fec) -> Result<Option<&'static str>, QueryError> {
    Ok(Some(match fec {
        Fec::Auto | Fec::None => return Ok(None),
        Fec::R1_2 => "12",
        Fec::R2_3 => "23",
        Fec::R3_4 => "34",
        Fec::R5_6 => "56",
        Fec::R7_8 => "78",
        Fec::R8_9 => "89",
        Fec::R3_5 => "35",
        Fec::R4_5 => "45",
        Fec::R9_10 => "910",
        Fec::R1_3 | Fec::R1_4 | Fec::R2_5 => {
            return Err(QueryError::Unsupported(format!(
                "code rate {}",
                fec.as_str()
            )));
        }
    }))
}

fn bandwidth(hz: u32) -> Result<String, QueryError> {
    Ok(match hz {
        1_712_000 => "1.712".to_owned(),
        5_000_000 => "5".to_owned(),
        6_000_000 => "6".to_owned(),
        7_000_000 => "7".to_owned(),
        8_000_000 => "8".to_owned(),
        10_000_000 => "10".to_owned(),
        other => {
            return Err(QueryError::Unsupported(format!(
                "a bandwidth of {} MHz",
                f64::from(other) / 1e6
            )));
        }
    })
}

fn transmission_mode(m: TransmissionMode) -> Option<&'static str> {
    match m {
        TransmissionMode::Auto => None,
        TransmissionMode::K1 => Some("1k"),
        TransmissionMode::K2 => Some("2k"),
        TransmissionMode::K4 => Some("4k"),
        TransmissionMode::K8 => Some("8k"),
        TransmissionMode::K16 => Some("16k"),
        TransmissionMode::K32 => Some("32k"),
    }
}

fn guard_interval(g: GuardInterval) -> Option<&'static str> {
    match g {
        GuardInterval::Auto => None,
        GuardInterval::G1_32 => Some("132"),
        GuardInterval::G1_16 => Some("116"),
        GuardInterval::G1_8 => Some("18"),
        GuardInterval::G1_4 => Some("14"),
        GuardInterval::G1_128 => Some("1128"),
        GuardInterval::G19_128 => Some("19128"),
        GuardInterval::G19_256 => Some("19256"),
    }
}

/// Looking up single properties of a [`TuneProps`].
trait PropLookup {
    fn find_symbol_rate(&self) -> Option<u32>;
    fn find_fec(&self) -> Option<Fec>;
    fn find_code_rate_hp(&self) -> Option<Fec>;
    fn find_modulation(&self) -> Option<Modulation>;
    fn find_rolloff(&self) -> Option<Rolloff>;
    fn find_pilot(&self) -> Option<Pilot>;
    fn find_stream_id(&self) -> Option<u32>;
    fn find_bandwidth(&self) -> Option<u32>;
    fn find_transmission_mode(&self) -> Option<TransmissionMode>;
    fn find_guard_interval(&self) -> Option<GuardInterval>;
}

impl PropLookup for TuneProps {
    fn find_symbol_rate(&self) -> Option<u32> {
        self.props.iter().find_map(|p| match p {
            DtvProp::SymbolRate(v) => Some(*v),
            _ => None,
        })
    }

    fn find_fec(&self) -> Option<Fec> {
        self.props.iter().find_map(|p| match p {
            DtvProp::InnerFec(v) => Some(*v),
            _ => None,
        })
    }

    fn find_code_rate_hp(&self) -> Option<Fec> {
        self.props.iter().find_map(|p| match p {
            DtvProp::CodeRateHp(v) => Some(*v),
            _ => None,
        })
    }

    fn find_modulation(&self) -> Option<Modulation> {
        self.props.iter().find_map(|p| match p {
            DtvProp::Modulation(v) => Some(*v),
            _ => None,
        })
    }

    fn find_rolloff(&self) -> Option<Rolloff> {
        self.props.iter().find_map(|p| match p {
            DtvProp::Rolloff(v) => Some(*v),
            _ => None,
        })
    }

    fn find_pilot(&self) -> Option<Pilot> {
        self.props.iter().find_map(|p| match p {
            DtvProp::Pilot(v) => Some(*v),
            _ => None,
        })
    }

    fn find_stream_id(&self) -> Option<u32> {
        self.props.iter().find_map(|p| match p {
            DtvProp::StreamId(v) => Some(*v),
            _ => None,
        })
    }

    fn find_bandwidth(&self) -> Option<u32> {
        self.props.iter().find_map(|p| match p {
            DtvProp::BandwidthHz(v) => Some(*v),
            _ => None,
        })
    }

    fn find_transmission_mode(&self) -> Option<TransmissionMode> {
        self.props.iter().find_map(|p| match p {
            DtvProp::TransmissionMode(v) => Some(*v),
            _ => None,
        })
    }

    fn find_guard_interval(&self) -> Option<GuardInterval> {
        self.props.iter().find_map(|p| match p {
            DtvProp::GuardInterval(v) => Some(*v),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use gammity_config::model::{Adapter, AdapterType};

    use super::*;
    use crate::params::prepare;

    /// The query of an adapter given as JSON (a satip adapter, so the frequency stays the
    /// transponder frequency).
    #[allow(clippy::needless_pass_by_value)]
    fn query_of(tune: serde_json::Value) -> Result<String, QueryError> {
        let adapter: Adapter = serde_json::from_value(serde_json::json!({
            "id": "a", "type": "satip", "satip": { "host": "192.0.2.1" }, "tune": tune,
        }))
        .unwrap();
        assert_eq!(adapter.kind, AdapterType::Satip);
        let prepared = prepare(&adapter).unwrap();
        assert!(prepared.sat.is_none(), "the server drives the LNB");
        Query::from_props(&prepared.props, 1, None).map(|q| q.render())
    }

    #[test]
    fn dvbs_matches_the_specification_example() {
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbs", "frequency_mhz": 11362, "polarization": "v",
                "symbol_rate": 22000, "fec": "5/6",
            }))
            .unwrap(),
            "src=1&freq=11362&pol=v&msys=dvbs&sr=22000&fec=56"
        );
    }

    #[test]
    fn dvbs2_has_rolloff_modulation_and_pilots() {
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbs2", "frequency_mhz": 11361.5, "polarization": "h",
                "symbol_rate": 27500, "fec": "2/3", "modulation": "8psk",
                "rolloff": "35", "pilot": "on",
            }))
            .unwrap(),
            "src=1&freq=11361.5&pol=h&ro=0.35&msys=dvbs2&mtype=8psk&plts=on&sr=27500&fec=23"
        );
        // Automatic values are left out: the server detects them.
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbs2", "frequency_mhz": 12188, "polarization": "r",
                "symbol_rate": 27500,
            }))
            .unwrap(),
            "src=1&freq=12188&pol=r&msys=dvbs2&sr=27500"
        );
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbs2", "frequency_mhz": 10714.25, "polarization": "l",
                "symbol_rate": 30000, "fec": "9/10", "modulation": "32apsk",
                "rolloff": "20", "pilot": "off",
            }))
            .unwrap(),
            "src=1&freq=10714.25&pol=l&ro=0.20&msys=dvbs2&mtype=32apsk&plts=off&sr=30000&fec=910"
        );
    }

    #[test]
    fn the_source_and_the_frontend_lead_the_query() {
        let adapter: Adapter = serde_json::from_value(serde_json::json!({
            "id": "a", "type": "satip", "satip": { "host": "h" },
            "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v",
                      "symbol_rate": 27500, "modulation": "qpsk" },
        }))
        .unwrap();
        let props = prepare(&adapter).unwrap().props;
        assert_eq!(
            Query::from_props(&props, 2, Some(3)).unwrap().render(),
            "src=2&fe=3&freq=11778&pol=v&msys=dvbs2&mtype=qpsk&sr=27500"
        );
    }

    #[test]
    fn dvbt_matches_the_specification_example() {
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbt", "frequency_mhz": 490, "bandwidth_mhz": 8,
                "modulation": "qam64", "fec": "2/3", "transmission_mode": "8k",
                "guard_interval": "1/16",
            }))
            .unwrap(),
            "freq=490&bw=8&msys=dvbt&tmode=8k&mtype=64qam&gi=116&fec=23"
        );
    }

    #[test]
    fn dvbt2_has_the_plp() {
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbt2", "frequency_mhz": 538, "bandwidth_mhz": 8,
                "modulation": "qam256", "fec": "3/5", "transmission_mode": "32k",
                "guard_interval": "19/128", "plp_id": 2,
            }))
            .unwrap(),
            "freq=538&bw=8&msys=dvbt2&tmode=32k&mtype=256qam&gi=19128&fec=35&plp=2"
        );
        assert_eq!(
            query_of(serde_json::json!({ "system": "dvbt2", "frequency_mhz": 474 })).unwrap(),
            "freq=474&msys=dvbt2"
        );
    }

    #[test]
    fn guard_intervals_and_bandwidths() {
        for (gi, text) in [
            ("1/32", "132"),
            ("1/16", "116"),
            ("1/8", "18"),
            ("1/4", "14"),
            ("1/128", "1128"),
            ("19/128", "19128"),
            ("19/256", "19256"),
        ] {
            let q = query_of(serde_json::json!({
                "system": "dvbt2", "frequency_mhz": 500, "guard_interval": gi,
            }))
            .unwrap();
            assert!(q.contains(&format!("gi={text}")), "{gi}: {q}");
        }
        for (bw, text) in [(5.0, "5"), (6.0, "6"), (7.0, "7"), (8.0, "8"), (10.0, "10")] {
            let q = query_of(serde_json::json!({
                "system": "dvbt2", "frequency_mhz": 500, "bandwidth_mhz": bw,
            }))
            .unwrap();
            assert!(q.contains(&format!("bw={text}&")), "{bw}: {q}");
        }
        let q = query_of(serde_json::json!({
            "system": "dvbt2", "frequency_mhz": 500, "bandwidth_mhz": 1.712,
        }))
        .unwrap();
        assert!(q.contains("bw=1.712&"), "{q}");
        assert!(matches!(
            query_of(serde_json::json!({
                "system": "dvbt", "frequency_mhz": 500, "bandwidth_mhz": 9,
            })),
            Err(QueryError::Unsupported(_))
        ));
    }

    #[test]
    fn dvbc_matches_the_specification_example() {
        assert_eq!(
            query_of(serde_json::json!({
                "system": "dvbc", "frequency_mhz": 330, "symbol_rate": 6900,
                "modulation": "qam256",
            }))
            .unwrap(),
            "freq=330&msys=dvbc&mtype=256qam&sr=6900"
        );
        assert!(matches!(
            query_of(serde_json::json!({
                "system": "dvbc", "frequency_mhz": 330, "symbol_rate": 6900, "annex": "b",
            })),
            Err(QueryError::Unsupported(_))
        ));
    }

    #[test]
    fn dvbc2_has_the_slice_parameters() {
        assert_eq!(
            Query::dvbc2(450_000, "4096qam", 0, (1, 2, 3), Some(1)).render(),
            "fe=1&freq=450&msys=dvbc2&mtype=4096qam&sr=0&c2tft=1&ds=2&plp=3"
        );
    }

    #[test]
    fn what_the_specification_lacks_is_refused() {
        assert!(matches!(
            query_of(serde_json::json!({
                "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v",
                "symbol_rate": 27500, "fec": "1/4",
            })),
            Err(QueryError::Unsupported(_))
        ));
        assert!(matches!(
            query_of(serde_json::json!({
                "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v",
                "symbol_rate": 27500, "stream_id": 3,
            })),
            Err(QueryError::Unsupported(_))
        ));
    }

    #[test]
    fn frequencies_keep_their_decimals() {
        assert_eq!(mhz(11_361_000), "11361");
        assert_eq!(mhz(11_361_500), "11361.5");
        assert_eq!(mhz(474_167), "474.167");
        assert_eq!(mhz(10_714_250), "10714.25");
        assert_eq!(mhz(50_005), "50.005");
    }

    #[test]
    fn pid_lists() {
        let set = |v: &[u16]| FilterPlan::from_pids(v.iter().copied());
        assert_eq!(pids_value(&FilterPlan::WholeTs), "all");
        assert_eq!(pids_value(&FilterPlan::none()), "none");
        assert_eq!(pids_value(&set(&[0x100, 0, 0x11])), "0,17,256");
    }

    #[test]
    fn pid_changes_send_the_difference() {
        let set = |v: &[u16]| FilterPlan::from_pids(v.iter().copied());
        assert_eq!(pids_change(&set(&[0, 17]), &set(&[0, 17])), None);
        assert_eq!(
            pids_change(&set(&[0, 17]), &set(&[0, 17, 100, 101])).as_deref(),
            Some("addpids=100,101")
        );
        assert_eq!(
            pids_change(&set(&[0, 17, 100]), &set(&[0, 200])).as_deref(),
            Some("addpids=200&delpids=17,100")
        );
        assert_eq!(
            pids_change(&set(&[0, 17, 100]), &set(&[0, 17])).as_deref(),
            Some("delpids=100")
        );
        // From and to the whole TS, from and to nothing: the list is replaced.
        assert_eq!(
            pids_change(&set(&[0, 17]), &FilterPlan::WholeTs).as_deref(),
            Some("pids=all")
        );
        assert_eq!(
            pids_change(&FilterPlan::WholeTs, &set(&[0, 17])).as_deref(),
            Some("pids=0,17")
        );
        assert_eq!(
            pids_change(&FilterPlan::none(), &set(&[0])).as_deref(),
            Some("pids=0")
        );
        assert_eq!(
            pids_change(&set(&[0]), &FilterPlan::none()).as_deref(),
            Some("pids=none")
        );
    }
}
