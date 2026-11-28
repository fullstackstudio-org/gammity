//! Validation of `cas[]` and of `scramble` on streams and multiplex services (DVB Simulcrypt).

use std::collections::HashMap;
use std::net::SocketAddr;

use super::{ID_RULE, NOT_SUPPORTED, Validator, valid_id};
use crate::model::{Cas, Config, Output, PsiMode, Scramble, Stream, hex_bytes};

/// Valid ECM and EMM PIDs.
const PID_MIN: u64 = 0x20;
const PID_MAX: u64 = 0x1FFE;

impl Validator {
    pub(super) fn cas_systems(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut listens: HashMap<SocketAddr, usize> = HashMap::new();
        for (i, cas) in c.cas.iter().enumerate() {
            let base = format!("cas[{i}]");
            if !valid_id(&cas.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&cas.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("CA system id {:?} also appears in cas[{first}]", cas.id),
                );
            }
            self.cas_system(&base, cas, &mut listens, i);
        }
    }

    fn cas_system(
        &mut self,
        base: &str,
        cas: &Cas,
        listens: &mut HashMap<SocketAddr, usize>,
        index: usize,
    ) {
        let e = &cas.ecmg;
        let eb = format!("{base}.ecmg");
        if e.host.trim().is_empty() {
            self.error(&format!("{eb}.host"), "must not be empty");
        }
        if e.port == 0 {
            self.error(&format!("{eb}.port"), "port 0 is not allowed");
        }
        self.range(
            &format!("{eb}.first_stream_id"),
            e.first_stream_id.into(),
            0,
            1,
        );
        self.range(&format!("{eb}.cp_s"), e.cp_s.into(), 1, 3600);
        self.range(
            &format!("{eb}.protocol_version"),
            e.protocol_version.into(),
            2,
            3,
        );
        self.min(&format!("{eb}.timeout_s"), e.timeout_s, 1);
        let Some(m) = &cas.emmg else {
            return;
        };
        let mb = format!("{base}.emmg");
        match m.listen.parse::<SocketAddr>() {
            Err(_) => self.error(
                &format!("{mb}.listen"),
                "must be an address with a port, for example 10.0.0.5:4001",
            ),
            Ok(addr) => {
                if addr.port() == 0 {
                    self.error(&format!("{mb}.listen"), "port 0 is not allowed");
                }
                if addr.ip().is_unspecified() && m.allow.is_empty() {
                    self.error(
                        &format!("{mb}.allow"),
                        "listening on every interface needs an allow list: the EMMG protocol \
                         has no authentication",
                    );
                }
                if let Some(first) = listens.insert(addr, index) {
                    self.error(
                        &format!("{mb}.listen"),
                        format!("{addr} is also the emmg.listen of cas[{first}]"),
                    );
                }
            }
        }
        if let Some(pid) = m.pid {
            self.range(&format!("{mb}.pid"), pid.into(), PID_MIN, PID_MAX);
        }
        self.hex(&format!("{mb}.private_data"), &m.private_data);
        self.min(&format!("{mb}.max_kbps"), m.max_kbps, 1);
    }

    fn hex(&mut self, path: &str, text: &str) {
        if hex_bytes(text).is_none() {
            self.error(path, "must be hex digits, two per byte");
        }
    }

    /// `scramble` of every stream and multiplex service.
    pub(super) fn scrambles(&mut self, c: &Config) {
        for (i, s) in c.streams.iter().enumerate() {
            if let Some(scramble) = &s.scramble {
                let base = format!("streams[{i}]");
                self.stream_scramble(c, &base, s, scramble);
            }
        }
        for (i, m) in c.multiplexes.iter().enumerate() {
            for (j, svc) in m.services.iter().enumerate() {
                let base = format!("multiplexes[{i}].services[{j}]");
                if let Some(scramble) = &svc.scramble {
                    self.scramble(c, &format!("{base}.scramble"), scramble, &[]);
                    self.error(
                        &format!("{base}.scramble"),
                        format!(
                            "scrambling a multiplex service is {NOT_SUPPORTED}: scramble the \
                             stream instead and send it on its own"
                        ),
                    );
                }
                if let Some(st) = c.stream(&svc.stream)
                    && st.scramble.is_some()
                {
                    self.error(
                        &format!("{base}.stream"),
                        format!(
                            "stream {:?} is scrambled with Simulcrypt: its ECMs and CA \
                             descriptors do not pass a multiplex, and a scrambled service must \
                             not be scrambled twice",
                            svc.stream
                        ),
                    );
                }
            }
        }
    }

    fn stream_scramble(&mut self, c: &Config, base: &str, s: &Stream, scramble: &Scramble) {
        let path = format!("{base}.scramble");
        let taken: Vec<u16> = s.processing.pid_map.iter().map(|m| m.to).collect();
        self.scramble(c, &path, scramble, &taken);
        if s.processing.psi.mode == PsiMode::Passthrough {
            self.error(
                &format!("{base}.processing.psi.mode"),
                "scramble needs the regenerated PSI (mode \"regenerate\"): the CA descriptors \
                 go into the PMT",
            );
        }
        for (k, o) in s.outputs.iter().enumerate() {
            let kind = match o {
                Output::Hls(_) => "hls",
                Output::Dash(_) => "dash",
                Output::Preview(_) => "preview",
                Output::Udp(u) if u.scramble.is_some() => {
                    self.error(
                        &format!("{base}.outputs[{k}].scramble"),
                        "the stream is already scrambled with Simulcrypt: no BISS on top",
                    );
                    continue;
                }
                Output::Srt(o) if o.scramble.is_some() => {
                    self.error(
                        &format!("{base}.outputs[{k}].scramble"),
                        "the stream is already scrambled with Simulcrypt: no BISS on top",
                    );
                    continue;
                }
                _ => continue,
            };
            self.error(
                &format!("{base}.outputs[{k}]"),
                format!(
                    "a {kind} output cannot carry a stream scrambled with Simulcrypt (every \
                     output of the stream is scrambled)"
                ),
            );
        }
    }

    /// One `scramble` at `path`; `taken` are output PIDs the publisher already uses.
    fn scramble(&mut self, c: &Config, path: &str, scramble: &Scramble, taken: &[u16]) {
        if scramble.cas.is_empty() {
            self.error(&format!("{path}.cas"), "at least one CA system is required");
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut pids: HashMap<u16, String> = HashMap::new();
        for to in taken {
            pids.insert(*to, "a processing.pid_map target".to_owned());
        }
        let mut claim = |v: &mut Self, at: &str, pid: u16, what: String| {
            if let Some(other) = pids.get(&pid) {
                v.error(at, format!("PID {pid} is also {other}"));
            } else {
                pids.insert(pid, what);
            }
        };
        let mut with_emm = 0;
        for (j, sc) in scramble.cas.iter().enumerate() {
            let cb = format!("{path}.cas[{j}]");
            if let Some(first) = seen.insert(&sc.id, j) {
                self.error(
                    &format!("{cb}.id"),
                    format!(
                        "CA system {:?} is already listed in {path}.cas[{first}]",
                        sc.id
                    ),
                );
                continue;
            }
            let system = c.cas_system(&sc.id);
            match system {
                None => self.error(
                    &format!("{cb}.id"),
                    format!("CA system {:?} does not exist in cas", sc.id),
                ),
                Some(s) if !s.enabled => self.warn(
                    &format!("{cb}.id"),
                    format!(
                        "CA system {:?} is disabled: the service gets no ECMs from it",
                        sc.id
                    ),
                ),
                Some(_) => {}
            }
            if let Some(pid) = sc.ecm_pid {
                let at = format!("{cb}.ecm_pid");
                self.range(&at, pid.into(), PID_MIN, PID_MAX);
                claim(self, &at, pid, format!("the ECM PID of {cb}"));
            }
            self.hex(&format!("{cb}.access_criteria"), &sc.access_criteria);
            self.hex(&format!("{cb}.ecm_private_data"), &sc.ecm_private_data);
            if scramble.emm
                && let Some(emmg) = system.and_then(|s| s.emmg.as_ref())
            {
                with_emm += 1;
                if let Some(pid) = emmg.pid {
                    claim(
                        self,
                        &format!("{cb}.id"),
                        pid,
                        format!("the EMM PID of {:?}", sc.id),
                    );
                }
            }
        }
        if scramble.emm && with_emm == 0 {
            self.warn(
                &format!("{path}.emm"),
                "none of the CA systems has an emmg: no EMMs are sent",
            );
        }
    }
}
