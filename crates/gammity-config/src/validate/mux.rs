//! Validation of `multiplexes[]`.

use std::collections::HashMap;

use crate::model::{
    Config, Delivery, LcnMode, Multiplex, MuxSatModulation as SatModulation, MuxService, NitMode,
    NitScope, Output, PidMode, PsiMode, RollOff, SatelliteDelivery, ServiceEit,
};

use super::{ID_RULE, Validator, valid_id};

/// Highest PID an automatic or explicit PID block may reach (0x1EFF); 0x1F00..=0x1FFE is kept
/// for ECM/EMM PIDs.
const LAST_BLOCK_PID: u32 = 0x1EFF;
/// First PID of the range that is kept for ECM/EMM PIDs.
const RESERVED_PID_START: u32 = 0x1F00;
/// The fixed SI of a multiplex may use at most this share of its bitrate.
const MAX_SI_SHARE: f64 = 0.20;
/// Services under this bitrate (per service) give a warning.
const MIN_KBPS_PER_SERVICE: u64 = 2000;

impl Validator {
    pub(super) fn multiplexes(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, m) in c.multiplexes.iter().enumerate() {
            let base = format!("multiplexes[{i}]");
            if !valid_id(&m.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&m.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "multiplex id {:?} also appears in multiplexes[{first}]",
                        m.id
                    ),
                );
            }
            if c.streams.iter().any(|s| s.id == m.id) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "{:?} is also a stream id: streams and multiplexes share one id namespace",
                        m.id
                    ),
                );
            }
            self.multiplex(c, &base, m);
        }
        self.multiplex_identities(c);
        self.multiplex_lcns(c);
    }

    fn multiplex(&mut self, c: &Config, base: &str, m: &Multiplex) {
        self.min(&format!("{base}.tsid"), m.tsid, 1);
        self.min(&format!("{base}.onid"), m.onid, 1);
        self.range(
            &format!("{base}.bitrate_kbps"),
            m.bitrate_kbps.into(),
            1000,
            1_000_000,
        );
        self.range(&format!("{base}.delay_ms"), m.delay_ms.into(), 100, 2000);
        if let Some(id) = m.network_id {
            self.min(&format!("{base}.network_id"), id, 1);
        }
        if let Some(name) = &m.network_name {
            if name.is_empty() {
                self.error(&format!("{base}.network_name"), "must not be empty");
            } else if name.len() > 250 {
                self.error(
                    &format!("{base}.network_name"),
                    "is too long (at most 250 bytes)",
                );
            }
        }
        if m.provider.as_deref().is_some_and(str::is_empty) {
            self.error(&format!("{base}.provider"), "must not be empty");
        }
        if m.nit.mode == NitMode::Generate {
            if m.network_id.is_none() {
                self.error(
                    &format!("{base}.network_id"),
                    "is required when nit.mode = \"generate\"",
                );
            }
            if m.network_name.is_none() {
                self.error(
                    &format!("{base}.network_name"),
                    "is required when nit.mode = \"generate\"",
                );
            }
        }

        self.mux_si(base, m);
        self.mux_nit(base, m);
        self.mux_time(base, m);
        self.mux_services(c, base, m);
        self.mux_pids(base, m);
        self.mux_outputs(base, m);
        self.mux_custom_tables(base, m);
        self.mux_load(c, base, m);
        if let Some(play) = &m.play {
            self.play_policy(&format!("{base}.play"), play);
        }
    }

    fn mux_si(&mut self, base: &str, m: &Multiplex) {
        for (name, value) in [
            ("pat_interval_ms", m.si.pat_interval_ms),
            ("pmt_interval_ms", m.si.pmt_interval_ms),
            ("sdt_interval_ms", m.si.sdt_interval_ms),
            ("nit_interval_ms", m.si.nit_interval_ms),
        ] {
            self.range(&format!("{base}.si.{name}"), value.into(), 10, 10_000);
        }
        self.min(&format!("{base}.eit.max_kbps"), m.eit.max_kbps, 1);
    }

    fn mux_nit(&mut self, base: &str, m: &Multiplex) {
        if let Some(delivery) = &m.nit.delivery {
            let dbase = format!("{base}.nit.delivery");
            self.delivery(&dbase, delivery);
            if m.nit.mode == NitMode::Off {
                self.warn(&dbase, "is ignored when nit.mode = \"off\"");
            }
        }
        for (k, text) in m.nit.descriptors.iter().enumerate() {
            if let Some(problem) = raw_descriptor_problem(text) {
                self.error(&format!("{base}.nit.descriptors[{k}]"), problem);
            }
        }
    }

    fn delivery(&mut self, base: &str, d: &Delivery) {
        match d {
            Delivery::DvbC(x) => {
                self.range(
                    &format!("{base}.frequency_khz"),
                    x.frequency_khz.into(),
                    1,
                    9_999_999,
                );
                self.range(
                    &format!("{base}.symbol_rate_kbd"),
                    x.symbol_rate_kbd.into(),
                    1,
                    999_999,
                );
            }
            Delivery::DvbS(x) => {
                self.mux_satellite(base, x);
                if !matches!(x.modulation, SatModulation::Auto | SatModulation::Qpsk) {
                    self.error(
                        &format!("{base}.modulation"),
                        "DVB-S supports only auto and qpsk; use type \"dvb_s2\" for 8psk",
                    );
                }
                if x.roll_off != RollOff::R0_35 {
                    self.error(
                        &format!("{base}.roll_off"),
                        "DVB-S always uses 0.35; use type \"dvb_s2\" for other roll-offs",
                    );
                }
            }
            Delivery::DvbS2(x) => {
                self.mux_satellite(base, x);
                if x.modulation == SatModulation::Qam16 {
                    self.error(
                        &format!("{base}.modulation"),
                        "DVB-S2 supports auto, qpsk and 8psk",
                    );
                }
            }
            Delivery::DvbT(x) => {
                self.range(
                    &format!("{base}.frequency_khz"),
                    x.frequency_khz.into(),
                    1,
                    4_294_967,
                );
                if !(5..=8).contains(&x.bandwidth_mhz) {
                    self.error(
                        &format!("{base}.bandwidth_mhz"),
                        format!("must be 5, 6, 7 or 8 (got {})", x.bandwidth_mhz),
                    );
                }
            }
        }
    }

    fn mux_satellite(&mut self, base: &str, x: &SatelliteDelivery) {
        self.range(
            &format!("{base}.frequency_khz"),
            x.frequency_khz.into(),
            10,
            999_999_990,
        );
        if !x.frequency_khz.is_multiple_of(10) {
            self.error(
                &format!("{base}.frequency_khz"),
                "must be a multiple of 10 (the descriptor has a resolution of 10 kHz)",
            );
        }
        self.range(
            &format!("{base}.symbol_rate_kbd"),
            x.symbol_rate_kbd.into(),
            1,
            999_999,
        );
        let tenths = x.orbital_position * 10.0;
        if !(0.0..=1800.0).contains(&tenths) || (tenths - tenths.round()).abs() > 1e-6 {
            self.error(
                &format!("{base}.orbital_position"),
                format!(
                    "must be between 0 and 180 degrees in steps of 0.1 (got {})",
                    x.orbital_position
                ),
            );
        }
    }

    fn mux_time(&mut self, base: &str, m: &Multiplex) {
        let Some(tot) = &m.time.tot else {
            return;
        };
        let tbase = format!("{base}.time.tot");
        if tot.country.len() != 3 || !tot.country.bytes().all(|b| b.is_ascii_uppercase()) {
            self.error(
                &format!("{tbase}.country"),
                "must be an ISO 3166-1 alpha-3 country code of 3 uppercase letters, for example NLD",
            );
        }
        if jiff::tz::TimeZone::get(&tot.timezone).is_err() {
            self.error(
                &format!("{tbase}.timezone"),
                format!(
                    "unknown time zone {:?}: use an IANA name such as Europe/Amsterdam",
                    tot.timezone
                ),
            );
        }
        self.range(&format!("{tbase}.region_id"), tot.region_id.into(), 0, 63);
    }

    fn mux_services(&mut self, c: &Config, base: &str, m: &Multiplex) {
        if m.services.is_empty() {
            self.error(
                &format!("{base}.services"),
                "at least one service is required",
            );
        }
        let mut ids: HashMap<u16, usize> = HashMap::new();
        let mut programs: HashMap<(&str, Option<u16>), usize> = HashMap::new();
        for (j, s) in m.services.iter().enumerate() {
            let sbase = format!("{base}.services[{j}]");
            self.min(&format!("{sbase}.service_id"), s.service_id, 1);
            if let Some(first) = ids.insert(s.service_id, j) {
                self.error(
                    &format!("{sbase}.service_id"),
                    format!(
                        "service_id {} also appears in {base}.services[{first}]",
                        s.service_id
                    ),
                );
            }
            if let Some(pnr) = s.pnr {
                self.min(&format!("{sbase}.pnr"), pnr, 1);
            }
            if let Some(first) = programs.insert((&s.stream, s.pnr), j) {
                let pnr = s.pnr.map_or_else(
                    || "its first program".to_owned(),
                    |p| format!("program {p}"),
                );
                self.error(
                    &format!("{sbase}.stream"),
                    format!(
                        "stream {:?} ({pnr}) is already used by {base}.services[{first}]",
                        s.stream
                    ),
                );
            }
            match c.streams.iter().find(|st| st.id == s.stream) {
                None => {
                    let message = self.unknown_stream(&s.stream);
                    self.error(&format!("{sbase}.stream"), message);
                }
                Some(st) => {
                    if !st.enabled {
                        self.warn(
                            &format!("{sbase}.stream"),
                            format!("stream {:?} is disabled: the service will wait", s.stream),
                        );
                    }
                    if (st.processing.psi.mode == PsiMode::Passthrough || st.auto_psi_passthrough())
                        && s.pnr.is_none()
                    {
                        self.warn(
                            &format!("{sbase}.pnr"),
                            format!(
                                "stream {:?} passes its PSI through and may carry several \
                                 programs: set pnr to pick one",
                                s.stream
                            ),
                        );
                    }
                }
            }
            if s.name.as_deref().is_some_and(str::is_empty) {
                self.error(&format!("{sbase}.name"), "must not be empty");
            }
            if s.provider.as_deref().is_some_and(str::is_empty) {
                self.error(&format!("{sbase}.provider"), "must not be empty");
            }
            self.mux_lcn_range(&sbase, m, s);
        }
        let per_service = m.bitrate_kbps as u64 / (m.services.len().max(1) as u64);
        if !m.services.is_empty() && per_service < MIN_KBPS_PER_SERVICE {
            self.warn(
                &format!("{base}.bitrate_kbps"),
                format!(
                    "{} kbit/s for {} services leaves less than {MIN_KBPS_PER_SERVICE} kbit/s \
                     per service",
                    m.bitrate_kbps,
                    m.services.len()
                ),
            );
        }
    }

    /// The range of `lcn` for the LCN flavour, and a warning when it is not broadcast.
    fn mux_lcn_range(&mut self, sbase: &str, m: &Multiplex, s: &MuxService) {
        let Some(lcn) = s.lcn else {
            return;
        };
        let path = format!("{sbase}.lcn");
        let max = match m.nit.lcn {
            LcnMode::Eacem | LcnMode::NordigV2 => 1023,
            LcnMode::NordigV1 | LcnMode::None => 16_383,
        };
        self.range(&path, lcn.into(), 1, max);
        if m.nit.lcn == LcnMode::None {
            self.warn(&path, "is not broadcast: nit.lcn = \"none\"");
        } else if m.nit.mode == NitMode::Off {
            self.warn(&path, "is not broadcast: nit.mode = \"off\"");
        }
    }

    fn mux_pids(&mut self, base: &str, m: &Multiplex) {
        let p = &m.pids;
        let block = u32::from(p.block);
        let start = u32::from(p.start);
        self.range(&format!("{base}.pids.start"), start.into(), 0x20, 0x1EFF);
        let block_ok = matches!(block, 16 | 32 | 64);
        if !block_ok {
            self.error(
                &format!("{base}.pids.block"),
                format!("must be 16, 32 or 64 (got {block})"),
            );
        }
        if p.mode == PidMode::Preserve {
            for (j, s) in m.services.iter().enumerate() {
                if s.pid_base.is_some() {
                    self.warn(
                        &format!("{base}.services[{j}].pid_base"),
                        "is ignored when pids.mode = \"preserve\"",
                    );
                }
            }
            return;
        }
        if !block_ok {
            return;
        }
        let mut explicit: Vec<(usize, u32)> = Vec::new();
        for (j, s) in m.services.iter().enumerate() {
            let Some(pid_base) = s.pid_base else {
                continue;
            };
            let path = format!("{base}.services[{j}].pid_base");
            let pid_base = u32::from(pid_base);
            if !(0x20..=LAST_BLOCK_PID).contains(&pid_base) {
                self.error(
                    &path,
                    format!("must be between 32 and {LAST_BLOCK_PID} (got {pid_base})"),
                );
                continue;
            }
            if pid_base + block > RESERVED_PID_START {
                self.error(
                    &path,
                    format!(
                        "a block of {block} PIDs from {pid_base} would reach \
                         {RESERVED_PID_START}, which is kept for ECM/EMM PIDs"
                    ),
                );
                continue;
            }
            if let Some(&(k, other)) = explicit
                .iter()
                .find(|&&(_, o)| o.abs_diff(pid_base) < block)
            {
                self.error(
                    &path,
                    format!(
                        "block {pid_base}..{} overlaps the block of {base}.services[{k}] \
                         (pid_base {other})",
                        pid_base + block - 1
                    ),
                );
                continue;
            }
            explicit.push((j, pid_base));
        }
        let auto = m.services.iter().filter(|s| s.pid_base.is_none()).count();
        let mut free = 0usize;
        let mut pid = start;
        while pid + block <= RESERVED_PID_START {
            if !explicit.iter().any(|&(_, o)| o.abs_diff(pid) < block) {
                free += 1;
            }
            pid += block;
        }
        if auto > free {
            self.error(
                &format!("{base}.services"),
                format!(
                    "{auto} services need an automatic PID block but only {free} blocks of \
                     {block} PIDs fit between {start} and {LAST_BLOCK_PID}"
                ),
            );
        }
    }

    fn mux_outputs(&mut self, base: &str, m: &Multiplex) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (j, output) in m.outputs.iter().enumerate() {
            let obase = format!("{base}.outputs[{j}]");
            if !valid_id(output.id()) {
                self.error(&format!("{obase}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(output.id(), j) {
                self.error(
                    &format!("{obase}.id"),
                    format!(
                        "output id {:?} also appears in {base}.outputs[{first}]",
                        output.id()
                    ),
                );
            }
            match output {
                Output::Udp(u) => {
                    if u.cbr_kbps.is_some() {
                        self.error(
                            &format!("{obase}.cbr_kbps"),
                            "is not allowed in a multiplex: its bitrate_kbps sets the pace",
                        );
                    }
                }
                Output::HttpTs(_) | Output::Srt(_) | Output::Rist(_) => {}
                other => {
                    self.error(
                        &format!("{obase}.type"),
                        format!(
                            "output type {:?} is not supported in a multiplex: use udp, http_ts, \
                             srt or rist",
                            other.kind()
                        ),
                    );
                    continue;
                }
            }
            let inserts = match output {
                Output::Udp(o) => !o.subtitles.is_empty(),
                Output::HttpTs(o) => !o.subtitles.is_empty(),
                Output::Srt(o) => !o.subtitles.is_empty(),
                _ => false,
            };
            if inserts {
                self.error(
                    &format!("{obase}.subtitles"),
                    "is not supported in a multiplex: insert subtitles in the outputs of a stream",
                );
            }
            if output.resolve().is_some() {
                // A multiplex is no stream: there is no output.resolve binding, so the hook
                // would never be asked and the configured destination used silently.
                self.error(
                    &format!("{obase}.resolve"),
                    "is not supported in a multiplex: its outputs use their configured \
                     destination; use resolve on the outputs of a stream",
                );
                continue;
            }
            self.output(&obase, &m.id, output);
        }
    }

    /// The fixed SI plus the EIT budget must stay under 20% of the bitrate.
    fn mux_load(&mut self, c: &Config, base: &str, m: &Multiplex) {
        if m.bitrate_kbps == 0 || m.services.is_empty() {
            return;
        }
        let overhead = si_overhead_kbps(c, m);
        let limit = f64::from(m.bitrate_kbps) * MAX_SI_SHARE;
        if overhead > limit {
            self.error(
                &format!("{base}.bitrate_kbps"),
                format!(
                    "the fixed SI (PAT, PMT, SDT, NIT, TDT/TOT, custom tables: about {overhead:.0} kbit/s with \
                     eit.max_kbps included) exceeds {:.0}% of {} kbit/s: raise bitrate_kbps or \
                     lower eit.max_kbps",
                    MAX_SI_SHARE * 100.0,
                    m.bitrate_kbps
                ),
            );
        }
    }

    /// `(onid, tsid)` is unique over all multiplexes; a `network_id` has one name.
    fn multiplex_identities(&mut self, c: &Config) {
        let mut pairs: HashMap<(u16, u16), usize> = HashMap::new();
        let mut networks: HashMap<u16, usize> = HashMap::new();
        for (i, m) in c.multiplexes.iter().enumerate() {
            if let Some(first) = pairs.insert((m.onid, m.tsid), i) {
                self.error(
                    &format!("multiplexes[{i}].tsid"),
                    format!(
                        "onid {} with tsid {} is already used by multiplexes[{first}]",
                        m.onid, m.tsid
                    ),
                );
            }
            let (Some(id), Some(name)) = (m.network_id, m.network_name.as_deref()) else {
                continue;
            };
            match networks.get(&id) {
                None => {
                    networks.insert(id, i);
                }
                Some(&first) => {
                    let other = c.multiplexes[first].network_name.as_deref();
                    if other != Some(name) {
                        self.error(
                            &format!("multiplexes[{i}].network_name"),
                            format!(
                                "network_id {id} is named {:?} in multiplexes[{first}]: a network \
                                 has one name",
                                other.unwrap_or_default()
                            ),
                        );
                    }
                }
            }
        }
    }

    /// Logical channel numbers are unique within a network (all enabled multiplexes with the
    /// same `network_id`); a multiplex without `network_id` is a network of its own.
    fn multiplex_lcns(&mut self, c: &Config) {
        let mut used: HashMap<(Option<u16>, usize, u16), String> = HashMap::new();
        for (i, m) in c.multiplexes.iter().enumerate() {
            if !m.enabled {
                continue;
            }
            let scope = if m.network_id.is_some() { 0 } else { i };
            for (j, s) in m.services.iter().enumerate() {
                let Some(lcn) = s.lcn else {
                    continue;
                };
                let here = format!("multiplexes[{i}].services[{j}]");
                if let Some(first) = used.insert((m.network_id, scope, lcn), here) {
                    self.error(
                        &format!("multiplexes[{i}].services[{j}].lcn"),
                        format!("logical channel number {lcn} is already used by {first}"),
                    );
                }
            }
        }
    }
}

/// What is wrong with a raw descriptor given as hexadecimal text, if anything.
fn raw_descriptor_problem(text: &str) -> Option<String> {
    let hex: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if hex.is_empty() {
        return Some("must not be empty".to_owned());
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some("must be hexadecimal text (0-9, a-f)".to_owned());
    }
    if !hex.len().is_multiple_of(2) {
        return Some("must have an even number of hexadecimal digits".to_owned());
    }
    let bytes = hex.len() / 2;
    if bytes < 2 {
        return Some("must contain at least the tag and length bytes".to_owned());
    }
    // The second byte is the length of the rest.
    let length = u8::from_str_radix(&hex[2..4], 16).map_or(0, usize::from);
    if bytes != 2 + length {
        return Some(format!(
            "length byte says {length} bytes of data but {} follow",
            bytes - 2
        ));
    }
    None
}

/// Estimated bitrate of the fixed SI of a multiplex in kbit/s: PAT, PMT, SDT, NIT, TDT/TOT and
/// the EIT budget. One packet is 188 bytes; sections are sized from typical descriptor sizes.
fn si_overhead_kbps(c: &Config, m: &Multiplex) -> f64 {
    const PAYLOAD: usize = 184;
    let kbps = |packets: usize, interval_ms: u32| {
        packets as f64 * 188.0 * 8.0 / f64::from(interval_ms.max(1))
    };
    let n = m.services.len();
    let mut total = kbps(
        (8 + 4 * (n + 1) + 4).div_ceil(PAYLOAD),
        m.si.pat_interval_ms,
    );
    total += kbps(n, m.si.pmt_interval_ms);
    total += kbps((11 + n * 48 + 4).div_ceil(PAYLOAD), m.si.sdt_interval_ms);
    if m.nit.mode == NitMode::Generate {
        // The multiplexes the NIT lists: this one, plus the rest of the network.
        let listed: Vec<&Multiplex> = match (m.nit.scope, m.network_id) {
            (NitScope::Network, Some(id)) => c
                .multiplexes
                .iter()
                .filter(|o| (o.enabled && o.network_id == Some(id)) || std::ptr::eq(*o, m))
                .collect(),
            _ => vec![m],
        };
        let mut bytes = 16 + 2 + m.network_name.as_ref().map_or(0, String::len);
        for o in listed {
            let services = o.services.len();
            bytes += 6 + (2 + 3 * services) + 13 + (2 + 4 * services + 6);
            bytes += o.nit.descriptors.iter().map(|d| d.len() / 2).sum::<usize>();
        }
        total += kbps(bytes.div_ceil(PAYLOAD), m.si.nit_interval_ms);
    }
    // TDT, and a TOT, every 5 seconds.
    if m.time.tdt {
        total += kbps(1 + usize::from(m.time.tot.is_some()), 5000);
    }
    if m.services.iter().any(|s| s.eit != ServiceEit::Off) {
        total += f64::from(m.eit.max_kbps);
    }
    total + super::custom_tables::custom_tables_kbps(&m.custom_tables)
}
