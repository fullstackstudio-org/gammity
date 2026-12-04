//! Validation of custom tables (`processing.psi.custom_tables[]` of a stream,
//! `custom_tables[]` of a multiplex).

use std::collections::HashMap;

use gammity_ts::psi::table_identity;

use crate::custom_table::{CompiledTable, compile, table_ids};
use crate::model::{
    CustomTable, CustomTableMode, Multiplex, NitMode, PassDrop, PidMode, PsiMode, Stream, TdtMode,
};

use super::Validator;

/// What gammity generates itself where the custom tables go: `(identity, what)`. An
/// identity with extension `None` matches every extension of that `table_id`.
struct Generated {
    tables: Vec<((u8, Option<u16>), &'static str)>,
}

impl Generated {
    fn find(&self, c: &CompiledTable) -> Option<&'static str> {
        let (tid, ext) = c.identity();
        self.tables
            .iter()
            .find(|((t, e), _)| *t == tid && e.is_none_or(|e| table_identity(tid, e).1 == ext))
            .map(|(_, what)| *what)
    }
}

/// A PID that must not carry a custom table, and why.
struct Busy {
    pid: u16,
    why: String,
}

/// Bounds of the repetition interval in milliseconds.
const MIN_INTERVAL_MS: u32 = 25;
const MAX_INTERVAL_MS: u32 = 60_000;

impl Validator {
    /// Checks one list of custom tables. Returns the compiled entries (with their index) that
    /// are valid, for the checks of the owner.
    fn custom_table_list(
        &mut self,
        base: &str,
        list: &[CustomTable],
        generated: &Generated,
        busy: &[Busy],
    ) -> Vec<(usize, CompiledTable)> {
        let mut ok = Vec::new();
        let mut identities: HashMap<(u8, u16), usize> = HashMap::new();
        for (i, t) in list.iter().enumerate() {
            let path = format!("{base}[{i}]");
            if let Some(ms) = t.interval_ms
                && !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&ms)
            {
                self.error(
                    &format!("{path}.interval_ms"),
                    format!("must be {MIN_INTERVAL_MS}..{MAX_INTERVAL_MS} ms (got {ms})"),
                );
            }
            if t.name.as_deref().is_some_and(|n| n.chars().count() > 100) {
                self.error(
                    &format!("{path}.name"),
                    "is too long (at most 100 characters)",
                );
            }
            let c = match compile(t) {
                Ok(c) => c,
                Err(e) => {
                    let at = if e.path.is_empty() {
                        path.clone()
                    } else {
                        format!("{path}.{}", e.path)
                    };
                    self.error(&at, e.message);
                    continue;
                }
            };
            if !t.enabled {
                continue;
            }
            if !self.custom_table_pid(&path, &c, busy) {
                continue;
            }
            if let Some(first) = identities.insert(c.identity(), i) {
                self.error(
                    &path,
                    format!(
                        "defines the same table (table_id {:#04x}, extension {}) as {base}[{first}]: \
                         one table per entry",
                        c.table_id, c.extension
                    ),
                );
                continue;
            }
            match (generated.find(&c), c.mode) {
                (Some(what), CustomTableMode::Add) => self.error(
                    &format!("{path}.mode"),
                    format!(
                        "gammity already sends {what} here: set mode to \"replace\" to send this \
                         table instead of it"
                    ),
                ),
                (None, CustomTableMode::Replace) => self.warn(
                    &format!("{path}.mode"),
                    format!(
                        "replaces nothing: gammity does not send a table with table_id {:#04x} \
                         here, so this one is sent as an extra table",
                        c.table_id
                    ),
                ),
                _ => {}
            }
            ok.push((i, c));
        }
        ok
    }

    /// The PID rules of one compiled table. Returns false after an error.
    fn custom_table_pid(&mut self, path: &str, c: &CompiledTable, busy: &[Busy]) -> bool {
        let at = format!("{path}.pid");
        let (pid, tid) = (c.pid, c.table_id);
        if tid == 0xFF {
            self.error(path, "table_id 0xff is forbidden (it marks stuffing)");
            return false;
        }
        let fixed = [
            (0x0000, table_ids::PAT, "PAT"),
            (0x0001, table_ids::CAT, "CAT"),
        ];
        for (fixed_pid, fixed_tid, name) in fixed {
            if pid == fixed_pid && tid != fixed_tid {
                self.error(
                    &at,
                    format!("PID {fixed_pid} carries only the {name} (table_id {fixed_tid:#04x}), not table_id {tid:#04x}"),
                );
                return false;
            }
            if tid == fixed_tid && pid != fixed_pid {
                self.error(&at, format!("the {name} is always sent on PID {fixed_pid}"));
                return false;
            }
        }
        if pid == 0x0014 && !matches!(tid, table_ids::TDT | table_ids::TOT | 0x72) {
            self.error(
                &at,
                format!(
                    "PID 20 carries only TDT, TOT and stuffing tables, not table_id {tid:#04x}"
                ),
            );
            return false;
        }
        if let Some(standard) = crate::custom_table::default_pid(tid)
            && standard != pid
        {
            self.warn(
                &at,
                format!(
                    "table_id {tid:#04x} is normally sent on PID {standard}; receivers will not \
                     look for it on PID {pid}"
                ),
            );
        }
        if (0x08..=0x37).contains(&tid) {
            self.warn(
                path,
                format!("table_id {tid:#04x} is reserved by MPEG (ISO/IEC 13818-1); receivers may ignore it"),
            );
        }
        if (0x0002..=0x000F).contains(&pid) {
            self.warn(&at, format!("PID {pid} is reserved by MPEG"));
        }
        if let Some(b) = busy.iter().find(|b| b.pid == pid) {
            self.error(&at, format!("PID {pid} {}", b.why));
            return false;
        }
        true
    }

    /// `processing.psi.custom_tables[]` of a stream.
    pub(super) fn stream_custom_tables(&mut self, stream_base: &str, s: &Stream) {
        let p = &s.processing;
        let list = &p.psi.custom_tables;
        if list.is_empty() {
            return;
        }
        let base = format!("{stream_base}.processing.psi.custom_tables");
        if p.psi.mode == PsiMode::Passthrough {
            self.error(
                &base,
                "custom tables need the regenerated PSI (processing.psi.mode \"regenerate\")",
            );
            return;
        }
        let has_epg = s
            .epg
            .as_ref()
            .is_some_and(crate::model::StreamEpg::generates_eit);
        let mut tables: Vec<((u8, Option<u16>), &'static str)> = vec![
            ((table_ids::PAT, None), "the PAT"),
            ((table_ids::PMT, p.set_pnr), "the PMT of the program"),
            ((table_ids::SDT_ACTUAL, None), "the SDT actual"),
        ];
        if p.psi.tdt == TdtMode::Generate {
            tables.push(((table_ids::TDT, None), "a generated TDT"));
            if p.psi.tot.is_some() {
                tables.push(((table_ids::TOT, None), "a generated TOT"));
            }
        }
        if has_epg {
            tables.push(((table_ids::EIT_PF_ACTUAL, p.set_pnr), "the EIT of the EPG"));
            for i in 0..16 {
                tables.push((
                    (table_ids::EIT_SCHEDULE_ACTUAL + i, p.set_pnr),
                    "the EIT of the EPG",
                ));
            }
        }
        let mut busy = Vec::new();
        let input = |what: &str, setting: &str| {
            format!(
                "also carries the {what} of the input ({setting} = \"pass\"): set it to \"drop\" first"
            )
        };
        if p.psi.nit == PassDrop::Pass {
            busy.push(Busy {
                pid: 0x10,
                why: input("NIT", "processing.psi.nit"),
            });
        }
        if p.psi.cat == PassDrop::Pass {
            busy.push(Busy {
                pid: 0x01,
                why: input("CAT", "processing.psi.cat"),
            });
        }
        if !has_epg && p.psi.eit_or_default(false) == PassDrop::Pass {
            busy.push(Busy {
                pid: 0x12,
                why: input("EIT", "processing.psi.eit"),
            });
        }
        if p.psi.tdt == TdtMode::Pass {
            busy.push(Busy {
                pid: 0x14,
                why: input("TDT and TOT", "processing.psi.tdt"),
            });
        }
        if let Some(scte) = &p.scte35 {
            busy.push(Busy {
                pid: scte.pid,
                why: "carries the SCTE-35 cues (processing.scte35.pid)".to_owned(),
            });
        }
        for m in &p.pid_map {
            busy.push(Busy {
                pid: m.to,
                why: "is the target of processing.pid_map".to_owned(),
            });
        }
        let ok = self.custom_table_list(&base, list, &Generated { tables }, &busy);
        // PMT replaced while the program number is not fixed: say what it takes.
        for (i, c) in &ok {
            if c.table_id == table_ids::PMT
                && c.mode == CustomTableMode::Replace
                && p.set_pnr.is_none()
            {
                self.warn(
                    &format!("{base}[{i}].mode"),
                    "replaces the generated PMT only when its program_number equals the program \
                     number of the input; set processing.set_pnr to be sure",
                );
            }
        }
    }

    /// `custom_tables[]` of a multiplex.
    pub(super) fn mux_custom_tables(&mut self, base: &str, m: &Multiplex) {
        if m.custom_tables.is_empty() {
            return;
        }
        let list_base = format!("{base}.custom_tables");
        let mut tables: Vec<((u8, Option<u16>), &'static str)> = vec![
            ((table_ids::PAT, None), "the PAT"),
            ((table_ids::SDT_ACTUAL, None), "the SDT actual"),
        ];
        for s in &m.services {
            tables.push((
                (table_ids::PMT, Some(s.service_id)),
                "the PMT of that service",
            ));
        }
        if m.nit.mode == NitMode::Generate {
            tables.push(((table_ids::NIT_ACTUAL, None), "the NIT actual"));
        }
        if m.time.tdt {
            tables.push(((table_ids::TDT, None), "the TDT"));
        }
        if m.time.tot.is_some() {
            tables.push(((table_ids::TOT, None), "the TOT"));
        }
        let mut busy = vec![Busy {
            pid: 0x12,
            why: "carries the merged EIT of the multiplex".to_owned(),
        }];
        let scrambled = m.services.iter().any(|s| s.scramble.is_some());
        if scrambled {
            busy.push(Busy {
                pid: 0x01,
                why: "carries the CAT of the scrambled services".to_owned(),
            });
        }
        let ok = self.custom_table_list(&list_base, &m.custom_tables, &Generated { tables }, &busy);
        let block = u32::from(m.pids.block).max(1);
        for (i, c) in &ok {
            let pid = u32::from(c.pid);
            let path = format!("{list_base}[{i}].pid");
            if scrambled && (0x1F00..=0x1FFE).contains(&pid) {
                self.error(
                    &path,
                    format!("PID {pid} is in the range kept for ECM and EMM PIDs"),
                );
                continue;
            }
            if m.pids.mode == PidMode::Auto {
                let start = u32::from(m.pids.start);
                let explicit = m.services.iter().filter_map(|s| s.pid_base).map(u32::from);
                let auto = m.services.iter().filter(|s| s.pid_base.is_none()).count() as u32;
                let in_auto = pid >= start && pid < start + block * auto;
                let in_explicit = explicit.clone().any(|b| pid >= b && pid < b + block);
                if in_auto || in_explicit {
                    self.error(
                        &path,
                        format!("PID {pid} is in the PID block of a service; pick a PID outside the blocks"),
                    );
                }
            } else if pid >= 0x20 {
                self.warn(
                    &path,
                    format!(
                        "with pids.mode \"preserve\" the services keep the PIDs of their streams; \
                         make sure none of them uses PID {pid}"
                    ),
                );
            }
        }
    }
}

/// Rough bitrate of the custom tables of a list, in kbit/s.
#[must_use]
pub(super) fn custom_tables_kbps(list: &[CustomTable]) -> f64 {
    list.iter()
        .filter(|t| t.enabled)
        .filter_map(|t| compile(t).ok())
        .map(|c| {
            let packets: usize = c.sections.iter().map(|s| (s.len() + 1).div_ceil(184)).sum();
            packets as f64 * 188.0 * 8.0 / f64::from(c.interval_ms.max(1))
        })
        .sum()
}
