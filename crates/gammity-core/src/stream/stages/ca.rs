//! Conditional access data of the selected program: which ECM and EMM PIDs belong to it, and
//! what happens to them and to the CA descriptors in the output (`processing.ca`).
//!
//! Core knows nothing about descrambling itself. It only offers three neutral hooks (CAS-AD-3):
//!
//! - [`CaSelect`] per input slot ([`ProcessingSpec::ca_select`](super::ProcessingSpec)): the
//!   input descrambles, so the selector builds a [`CaPlan`] (ECM streams from the PMT on program
//!   and elementary-stream level, EMM streams from the CAT, filtered on CAID) and copies those
//!   PIDs into the batch for a later stage, even when they do not reach the output.
//! - [`CaMode`]: `strip` removes CA descriptors, ECM, EMM and the CAT from the output; `pass`
//!   keeps the descriptors and forwards ECM PIDs (remapped consistently with the descriptors),
//!   the CAT and the EMM PIDs it names; `auto` is `strip` while the input on air descrambles and
//!   `pass` otherwise.
//! - A stage slot ([`StageSlot`](super::StageSlot)) where the descrambler plugs in.
//!
//! The CAT and EMM PIDs only follow `processing.ca` for a program that carries CA descriptors
//! (a scrambled program). For a clear program the CAT follows `processing.psi.cat` as before,
//! so the output of clear streams does not change.

use gammity_ts::descriptor::CaDescriptor;
use gammity_ts::packet::{PID_CAT, PID_NULL};
use gammity_ts::psi::TABLE_ID_CAT;
use gammity_ts::{Cat, Descriptor, KnownDescriptor, Pmt, SectionAssembler, TsPacket};

/// Descriptor tag of the CA descriptor.
const TAG_CA: u8 = 0x09;

/// Handling of CA data in the output (`processing.ca`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaMode {
    /// `strip` while the input on air descrambles, `pass` otherwise.
    #[default]
    Auto,
    /// CA descriptors, ECM, EMM and CAT are removed.
    Strip,
    /// CA descriptors stay, ECM and EMM PIDs and the CAT pass.
    Pass,
}

impl CaMode {
    /// The mode in force for an input: `Auto` resolves to `Strip` when the input descrambles.
    #[must_use]
    pub fn effective(self, descrambles: bool) -> Self {
        match self {
            Self::Auto if descrambles => Self::Strip,
            Self::Auto => Self::Pass,
            other => other,
        }
    }
}

/// What an input that descrambles needs from the CA data of its program.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CaSelect {
    /// CA system ids to keep; empty keeps every CA descriptor.
    pub caids: Vec<u16>,
    /// Forces this ECM PID (`descramble.ecm_pid`), whether or not the PMT names it.
    pub ecm_pid: Option<u16>,
    /// Also collect the EMM PIDs of the CAT (and copy the CAT and those PIDs).
    pub emm: bool,
}

impl CaSelect {
    fn wants(&self, caid: u16) -> bool {
        self.caids.is_empty() || self.caids.contains(&caid)
    }
}

/// One ECM stream of the selected program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcmStream {
    /// ECM PID (input PID).
    pub pid: u16,
    /// `CA_system_ID` of the descriptor.
    pub caid: u16,
    /// Private data of the CA descriptor (the provider id for many systems).
    pub private: Vec<u8>,
    /// Input PIDs of the elementary streams this ECM covers. A descriptor on
    /// elementary-stream level takes precedence over the program level for that stream.
    pub es_pids: Vec<u16>,
}

/// One EMM stream named by the CAT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmmStream {
    /// EMM PID.
    pub pid: u16,
    /// `CA_system_ID` of the descriptor.
    pub caid: u16,
    /// Private data of the CA descriptor.
    pub private: Vec<u8>,
}

/// The CA data of the selected program for an input that descrambles; built by the selector
/// on every PMT or CAT change and published in [`ProgramPlan::ca`](super::ProgramPlan).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CaPlan {
    /// ECM streams in PMT order (program level first, then per elementary stream).
    pub ecm: Vec<EcmStream>,
    /// EMM streams from the CAT (only with [`CaSelect::emm`]).
    pub emm: Vec<EmmStream>,
}

impl CaPlan {
    /// Builds the plan for `pmt` (and `cat`, for EMM) as `select` asks.
    #[must_use]
    pub fn build(pmt: &Pmt, cat: Option<&Cat>, select: &CaSelect) -> Self {
        let program: Vec<CaDescriptor> = ca_descriptors(&pmt.program_descriptors)
            .filter(|d| select.wants(d.ca_system_id))
            .collect();
        let mut ecm: Vec<EcmStream> = Vec::new();
        let mut add = |d: &CaDescriptor, es: u16| match ecm
            .iter_mut()
            .find(|e| e.pid == d.ca_pid && e.caid == d.ca_system_id)
        {
            Some(e) => {
                if !e.es_pids.contains(&es) {
                    e.es_pids.push(es);
                }
            }
            None => ecm.push(EcmStream {
                pid: d.ca_pid,
                caid: d.ca_system_id,
                private: d.private_data.clone(),
                es_pids: vec![es],
            }),
        };
        // Program level first, so its ECMs keep their PMT position.
        for d in &program {
            for s in &pmt.streams {
                let own = ca_descriptors(&s.descriptors).any(|d| select.wants(d.ca_system_id));
                if !own {
                    add(d, s.pid);
                }
            }
        }
        for s in &pmt.streams {
            for d in ca_descriptors(&s.descriptors).filter(|d| select.wants(d.ca_system_id)) {
                add(&d, s.pid);
            }
        }
        // Descriptors without any elementary stream still name an ECM PID.
        for d in &program {
            if !ecm.iter().any(|e| e.pid == d.ca_pid) {
                ecm.push(EcmStream {
                    pid: d.ca_pid,
                    caid: d.ca_system_id,
                    private: d.private_data.clone(),
                    es_pids: Vec::new(),
                });
            }
        }
        ecm.retain(|e| usable_ca_pid(e.pid));
        if let Some(forced) = select.ecm_pid {
            ecm.retain(|e| e.pid == forced);
            if ecm.is_empty() && usable_ca_pid(forced) {
                ecm.push(EcmStream {
                    pid: forced,
                    caid: select.caids.first().copied().unwrap_or(0),
                    private: Vec::new(),
                    es_pids: pmt.streams.iter().map(|s| s.pid).collect(),
                });
            }
        }
        let emm = if select.emm {
            cat.map(|c| {
                c.ca_descriptors()
                    .into_iter()
                    .filter(|d| select.wants(d.ca_system_id) && usable_ca_pid(d.ca_pid))
                    .map(|d| EmmStream {
                        pid: d.ca_pid,
                        caid: d.ca_system_id,
                        private: d.private_data,
                    })
                    .collect()
            })
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self { ecm, emm }
    }

    /// The PIDs the selector must copy for the stage: ECM PIDs, and with EMM the CAT and the
    /// EMM PIDs. Sorted, without duplicates.
    #[must_use]
    pub fn pids(&self) -> Vec<u16> {
        let mut pids: Vec<u16> = self.ecm.iter().map(|e| e.pid).collect();
        if !self.emm.is_empty() {
            pids.push(PID_CAT);
            pids.extend(self.emm.iter().map(|e| e.pid));
        }
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    /// Whether `pid` carries ECMs of this plan.
    #[must_use]
    pub fn is_ecm_pid(&self, pid: u16) -> bool {
        self.ecm.iter().any(|e| e.pid == pid)
    }
}

/// A CA PID must be a regular PID (not PSI/reserved, not null).
fn usable_ca_pid(pid: u16) -> bool {
    (0x0010..PID_NULL).contains(&pid)
}

/// The CA descriptors of a descriptor loop.
pub(crate) fn ca_descriptors(list: &[Descriptor]) -> impl Iterator<Item = CaDescriptor> + '_ {
    list.iter().filter_map(|d| match d.known() {
        Ok(Some(KnownDescriptor::Ca(ca))) => Some(ca),
        _ => None,
    })
}

/// Whether the program carries a CA descriptor on any level (a scrambled program).
#[must_use]
pub fn is_scrambled_program(pmt: &Pmt) -> bool {
    let has = |list: &[Descriptor]| list.iter().any(|d| d.tag == TAG_CA);
    has(&pmt.program_descriptors) || pmt.streams.iter().any(|s| has(&s.descriptors))
}

/// The ECM PIDs named by CA descriptors of `pmt`, in PMT order, without duplicates.
pub(crate) fn ecm_pids(pmt: &Pmt) -> Vec<u16> {
    let mut out = Vec::new();
    let all = ca_descriptors(&pmt.program_descriptors).chain(
        pmt.streams
            .iter()
            .flat_map(|s| ca_descriptors(&s.descriptors)),
    );
    for d in all {
        if usable_ca_pid(d.ca_pid) && !out.contains(&d.ca_pid) {
            out.push(d.ca_pid);
        }
    }
    out
}

/// Removes every CA descriptor from the program and elementary-stream loops of `pmt`.
pub(crate) fn strip_ca_descriptors(pmt: &mut Pmt) {
    pmt.program_descriptors.retain(|d| d.tag != TAG_CA);
    for s in &mut pmt.streams {
        s.descriptors.retain(|d| d.tag != TAG_CA);
    }
}

/// Rewrites the `CA_PID` of the CA descriptors in `pmt` through `map` (input PID to output
/// PID); a descriptor whose PID has no output is removed.
pub(crate) fn remap_ca_descriptors(pmt: &mut Pmt, map: impl Fn(u16) -> Option<u16>) {
    let rewrite = |list: &mut Vec<Descriptor>| {
        list.retain_mut(|d| {
            if d.tag != TAG_CA {
                return true;
            }
            let Ok(Some(KnownDescriptor::Ca(mut ca))) = d.known() else {
                return true;
            };
            match map(ca.ca_pid) {
                Some(out) if out == ca.ca_pid => true,
                Some(out) => {
                    ca.ca_pid = out;
                    if let Ok(new) = KnownDescriptor::Ca(ca).to_descriptor() {
                        *d = new;
                    }
                    true
                }
                None => false,
            }
        });
    };
    rewrite(&mut pmt.program_descriptors);
    for s in &mut pmt.streams {
        rewrite(&mut s.descriptors);
    }
}

/// Most sections of one CAT that are remembered.
const MAX_CAT_SECTIONS: usize = 16;

/// Follows the CAT of the input (PID 1) for the selector.
#[derive(Debug, Default)]
pub(crate) struct CatWatcher {
    asm: SectionAssembler,
    /// Per `section_number`: CRC and parsed section of the current table.
    sections: Vec<Option<(u32, Cat)>>,
}

impl CatWatcher {
    /// Feeds one packet of PID 1. Returns true when a section changed.
    pub(crate) fn push(&mut self, pkt: &TsPacket<'_>) -> bool {
        let Self { asm, sections } = self;
        let mut changed = false;
        asm.push(pkt, |s| {
            if s.first() != Some(&TABLE_ID_CAT) || s.len() < 12 {
                return;
            }
            let Some(crc_bytes) = s.last_chunk::<4>() else {
                return;
            };
            let crc = u32::from_be_bytes(*crc_bytes);
            let number = usize::from(s[6]);
            if number >= MAX_CAT_SECTIONS {
                return;
            }
            if sections
                .get(number)
                .and_then(Option::as_ref)
                .is_some_and(|(c, _)| *c == crc)
            {
                return;
            }
            let Ok(cat) = Cat::parse(s) else { return };
            if !cat.current_next {
                return;
            }
            let last = usize::from(cat.last_section_number).min(MAX_CAT_SECTIONS - 1);
            sections.truncate(last + 1);
            if sections.len() <= number {
                sections.resize_with(number + 1, || None);
            }
            if let Some(slot) = sections.get_mut(number) {
                *slot = Some((crc, cat));
            }
            changed = true;
        });
        changed
    }

    /// The known CAT, all sections merged into one (descriptors in section order).
    pub(crate) fn cat(&self) -> Option<Cat> {
        let mut known = self.sections.iter().flatten();
        let (_, first) = known.next()?;
        let mut cat = first.clone();
        for (_, more) in known {
            cat.descriptors.extend(more.descriptors.iter().cloned());
        }
        Some(cat)
    }

    /// Forgets everything (input switch).
    pub(crate) fn reset(&mut self) {
        self.asm.reset();
        self.sections.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::PmtStream;

    fn ca(caid: u16, pid: u16, private: &[u8]) -> Descriptor {
        KnownDescriptor::Ca(CaDescriptor {
            ca_system_id: caid,
            ca_pid: pid,
            private_data: private.to_vec(),
        })
        .to_descriptor()
        .unwrap()
    }

    fn pmt() -> Pmt {
        Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x100,
            program_descriptors: vec![ca(0x0B00, 0x500, &[1]), ca(0x0D00, 0x600, &[])],
            streams: vec![
                PmtStream {
                    stream_type: 0x1B,
                    pid: 0x100,
                    descriptors: Vec::new(),
                },
                PmtStream {
                    stream_type: 0x0F,
                    pid: 0x101,
                    // Own descriptor for 0x0B00: overrides the program level for that CAID.
                    descriptors: vec![ca(0x0B00, 0x510, &[2])],
                },
            ],
        }
    }

    #[test]
    fn plan_takes_program_and_es_level_and_filters_caid() {
        let all = CaPlan::build(&pmt(), None, &CaSelect::default());
        let summary: Vec<(u16, u16, Vec<u16>)> = all
            .ecm
            .iter()
            .map(|e| (e.pid, e.caid, e.es_pids.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0x500, 0x0B00, vec![0x100]),
                (0x600, 0x0D00, vec![0x100]),
                (0x510, 0x0B00, vec![0x101]),
            ]
        );
        let only_b = CaPlan::build(
            &pmt(),
            None,
            &CaSelect {
                caids: vec![0x0B00],
                ..CaSelect::default()
            },
        );
        let pids: Vec<u16> = only_b.ecm.iter().map(|e| e.pid).collect();
        assert_eq!(pids, vec![0x500, 0x510]);
        assert_eq!(only_b.ecm[0].private, vec![1]);
        // With only 0x0D00 wanted, the audio has no own matching descriptor and falls back to
        // the program level.
        let only_d = CaPlan::build(
            &pmt(),
            None,
            &CaSelect {
                caids: vec![0x0D00],
                ..CaSelect::default()
            },
        );
        assert_eq!(only_d.ecm.len(), 1);
        assert_eq!(only_d.ecm[0].es_pids, vec![0x100, 0x101]);
    }

    #[test]
    fn forced_ecm_pid_and_emm_from_cat() {
        let cat = Cat::new(0, vec![ca(0x0B00, 0x700, &[]), ca(0x0D00, 0x701, &[])]);
        let select = CaSelect {
            caids: vec![0x0B00],
            ecm_pid: Some(0x510),
            emm: true,
        };
        let plan = CaPlan::build(&pmt(), Some(&cat), &select);
        assert_eq!(plan.ecm.len(), 1);
        assert_eq!(plan.ecm[0].pid, 0x510);
        assert_eq!(plan.emm.len(), 1);
        assert_eq!(plan.emm[0].pid, 0x700);
        assert_eq!(plan.pids(), vec![PID_CAT, 0x510, 0x700]);
        // A forced PID the PMT does not name still makes an ECM stream for every ES.
        let forced = CaPlan::build(
            &pmt(),
            None,
            &CaSelect {
                ecm_pid: Some(0x1234),
                ..CaSelect::default()
            },
        );
        assert_eq!(forced.ecm[0].pid, 0x1234);
        assert_eq!(forced.ecm[0].es_pids, vec![0x100, 0x101]);
    }

    #[test]
    fn strip_and_remap_descriptors() {
        let mut p = pmt();
        assert!(is_scrambled_program(&p));
        assert_eq!(ecm_pids(&p), vec![0x500, 0x600, 0x510]);
        remap_ca_descriptors(&mut p, |pid| match pid {
            0x500 => Some(0x1F00),
            0x600 => None,
            other => Some(other),
        });
        assert_eq!(ecm_pids(&p), vec![0x1F00, 0x510]);
        strip_ca_descriptors(&mut p);
        assert!(!is_scrambled_program(&p));
    }

    #[test]
    fn auto_resolves_per_input() {
        assert_eq!(CaMode::Auto.effective(true), CaMode::Strip);
        assert_eq!(CaMode::Auto.effective(false), CaMode::Pass);
        assert_eq!(CaMode::Pass.effective(true), CaMode::Pass);
        assert_eq!(CaMode::Strip.effective(false), CaMode::Strip);
    }
}
