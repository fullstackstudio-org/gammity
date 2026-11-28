//! Following the PSI of a transport stream to find the elementary streams that get
//! scrambled, and the CA signalling (PMT CA descriptors, CAT) Simulcrypt adds to a service.

use gammity_config::model::ScramblePids;
use gammity_ts::descriptor::CaDescriptor;
use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE};
use gammity_ts::{Descriptor, KnownDescriptor, Pat, Pmt, SectionAssembler, StreamKind, TsPacket};

/// Number of PIDs.
const PIDS: usize = 0x2000;
/// First PID that is not reserved for PSI/SI.
const FIRST_ES_PID: u16 = 0x20;

/// Whether an elementary stream of `kind` is scrambled under `pids`.
#[must_use]
pub fn scrambles_kind(pids: ScramblePids, kind: StreamKind) -> bool {
    match pids {
        ScramblePids::All => true,
        ScramblePids::Av => matches!(kind, StreamKind::Video | StreamKind::Audio),
    }
}

/// The PIDs of the elementary streams of `pmt` that `pids` selects.
pub fn es_pids(pmt: &Pmt, pids: ScramblePids) -> impl Iterator<Item = u16> + '_ {
    pmt.streams
        .iter()
        .filter(move |s| scrambles_kind(pids, s.kind()))
        .map(|s| s.pid)
}

/// Follows PAT and PMTs in a multi-program transport stream (the bus of a stream or a
/// multiplex) and answers per packet whether it belongs to an elementary stream to scramble.
///
/// Until the PAT and every PMT it names have been seen, the elementary streams are unknown:
/// [`PesTracker::ready`] is `false`, and the caller must not let packets of unknown PIDs out
/// in clear.
#[derive(Debug)]
pub struct PesTracker {
    pids: ScramblePids,
    pat: SectionAssembler,
    /// PMT PIDs of the current PAT with their assembler and the ES PIDs last seen in them
    /// (`None`: PMT not seen yet).
    pmts: Vec<(u16, SectionAssembler, Option<Vec<u16>>)>,
    /// Per PID: scramble it.
    scramble: Box<[bool; PIDS]>,
    /// Per PID: named by the current PAT as a PMT PID.
    is_pmt: Box<[bool; PIDS]>,
    pat_seen: bool,
}

impl PesTracker {
    /// A tracker that selects the elementary streams `pids` names.
    #[must_use]
    pub fn new(pids: ScramblePids) -> Self {
        Self {
            pids,
            pat: SectionAssembler::new(),
            pmts: Vec::new(),
            scramble: Box::new([false; PIDS]),
            is_pmt: Box::new([false; PIDS]),
            pat_seen: false,
        }
    }

    /// Forgets everything (after a gap in the input).
    pub fn reset(&mut self) {
        *self = Self::new(self.pids);
    }

    /// Whether the PAT and every PMT of it are known.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.pat_seen && self.pmts.iter().all(|(_, _, es)| es.is_some())
    }

    /// Whether packets of `pid` are scrambled.
    #[must_use]
    #[inline]
    pub fn scrambles(&self, pid: u16) -> bool {
        self.scramble[usize::from(pid & 0x1FFF)]
    }

    /// Whether `pid` may go out while the PSI is not complete yet: PSI/SI, PMTs and null.
    #[must_use]
    #[inline]
    pub fn is_signalling(&self, pid: u16) -> bool {
        pid < FIRST_ES_PID || pid == PID_NULL || self.is_pmt[usize::from(pid & 0x1FFF)]
    }

    /// Feeds one packet (PAT and PMT PIDs are parsed, everything else is ignored).
    pub fn observe(&mut self, packet: &[u8; TS_PACKET_SIZE]) {
        let p = TsPacket::new(packet);
        let pid = p.pid();
        if pid == 0 {
            let mut pat = None;
            self.pat.push(&p, |s| {
                if let Ok(t) = Pat::parse(s)
                    && t.current_next
                {
                    pat = Some(t);
                }
            });
            if let Some(pat) = pat {
                self.on_pat(&pat);
            }
        } else if self.is_pmt[usize::from(pid)] {
            let Some(index) = self.pmts.iter().position(|(p, _, _)| *p == pid) else {
                return;
            };
            let mut pmts = Vec::new();
            self.pmts[index].1.push(&p, |s| {
                if let Ok(t) = Pmt::parse(s)
                    && t.current_next
                {
                    pmts.push(t);
                }
            });
            for pmt in pmts {
                let es: Vec<u16> = es_pids(&pmt, self.pids).collect();
                self.pmts[index].2 = Some(es);
                self.rebuild();
            }
        }
    }

    fn on_pat(&mut self, pat: &Pat) {
        self.pat_seen = true;
        let mut wanted: Vec<u16> = pat
            .entries
            .iter()
            .filter(|e| e.program_number != 0)
            .map(|e| e.pid)
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        let current: Vec<u16> = {
            let mut c: Vec<u16> = self.pmts.iter().map(|(p, _, _)| *p).collect();
            c.sort_unstable();
            c
        };
        if current == wanted {
            return;
        }
        let mut old = std::mem::take(&mut self.pmts);
        for pid in wanted {
            match old.iter().position(|(p, _, _)| *p == pid) {
                Some(i) => self.pmts.push(old.swap_remove(i)),
                None => self.pmts.push((pid, SectionAssembler::new(), None)),
            }
        }
        self.is_pmt.fill(false);
        for (pid, _, _) in &self.pmts {
            self.is_pmt[usize::from(*pid)] = true;
        }
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.scramble.fill(false);
        for (_, _, es) in &self.pmts {
            for pid in es.iter().flatten() {
                if *pid >= FIRST_ES_PID && *pid != PID_NULL && !self.is_pmt[usize::from(*pid)] {
                    self.scramble[usize::from(*pid)] = true;
                }
            }
        }
    }
}

/// One CA system of a scrambled service: what goes into its CA descriptors.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaSignal {
    /// `CA_system_ID` (the upper 16 bits of the `super_CAS_id`).
    pub caid: u16,
    /// ECM PID in the output.
    pub ecm_pid: u16,
    /// Private data of the PMT CA descriptor.
    pub ecm_private: Vec<u8>,
    /// EMM PID and private data of the CAT CA descriptor, when this CA system sends EMMs in
    /// the service.
    pub emm: Option<(u16, Vec<u8>)>,
}

fn ca_descriptor(caid: u16, pid: u16, private: &[u8]) -> Option<Descriptor> {
    KnownDescriptor::Ca(CaDescriptor {
        ca_system_id: caid,
        ca_pid: pid,
        private_data: private.to_vec(),
    })
    .to_descriptor()
    .ok()
}

/// Replaces every CA descriptor of `pmt` (program and elementary-stream level) with one
/// program-level CA descriptor per entry of `cas`.
pub fn set_pmt_ca_descriptors(pmt: &mut Pmt, cas: &[CaSignal]) {
    let is_ca = |d: &Descriptor| d.tag == 0x09;
    pmt.program_descriptors.retain(|d| !is_ca(d));
    for s in &mut pmt.streams {
        s.descriptors.retain(|d| !is_ca(d));
    }
    let mut ours: Vec<Descriptor> = cas
        .iter()
        .filter_map(|c| ca_descriptor(c.caid, c.ecm_pid, &c.ecm_private))
        .collect();
    ours.append(&mut pmt.program_descriptors);
    pmt.program_descriptors = ours;
}

/// The CAT of a scrambled service: one CA descriptor per CA system with EMM, `None` when no
/// CA system sends EMMs.
#[must_use]
pub fn cat_section(cas: &[CaSignal], version: u8) -> Option<Vec<u8>> {
    let descriptors: Vec<Descriptor> = cas
        .iter()
        .filter_map(|c| {
            let (pid, private) = c.emm.as_ref()?;
            ca_descriptor(c.caid, *pid, private)
        })
        .collect();
    if descriptors.is_empty() {
        return None;
    }
    gammity_ts::Cat::new(version, descriptors).to_section().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::{PatEntry, PmtStream, SectionPacketizer};

    fn packets(pid: u16, section: &[u8]) -> Vec<[u8; 188]> {
        let mut out = Vec::new();
        SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, 0, &mut out);
        out.as_chunks::<188>().0.to_vec()
    }

    fn pmt(program: u16, streams: &[(u8, u16)]) -> Pmt {
        Pmt {
            program_number: program,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: streams[0].1,
            program_descriptors: Vec::new(),
            streams: streams
                .iter()
                .map(|&(stream_type, pid)| PmtStream {
                    stream_type,
                    pid,
                    descriptors: Vec::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn follows_pat_and_every_pmt() {
        let mut t = PesTracker::new(ScramblePids::Av);
        assert!(!t.ready());
        let pat = Pat::new(
            1,
            0,
            vec![
                PatEntry {
                    program_number: 1,
                    pid: 0x100,
                },
                PatEntry {
                    program_number: 2,
                    pid: 0x200,
                },
            ],
        );
        for p in packets(0, &pat.to_section().expect("pat")) {
            t.observe(&p);
        }
        assert!(!t.ready());
        assert!(t.is_signalling(0x100) && t.is_signalling(0x200) && !t.is_signalling(0x101));
        let one = pmt(1, &[(0x02, 0x101), (0x03, 0x102), (0x06, 0x103)]);
        for p in packets(0x100, &one.to_section().expect("pmt")) {
            t.observe(&p);
        }
        assert!(!t.ready());
        let two = pmt(2, &[(0x1B, 0x201)]);
        for p in packets(0x200, &two.to_section().expect("pmt")) {
            t.observe(&p);
        }
        assert!(t.ready());
        assert!(t.scrambles(0x101) && t.scrambles(0x102) && t.scrambles(0x201));
        assert!(!t.scrambles(0x103), "private data is not av");
        assert!(!t.scrambles(0x100) && !t.scrambles(0));

        let mut all = PesTracker::new(ScramblePids::All);
        for p in packets(0, &pat.to_section().expect("pat"))
            .into_iter()
            .chain(packets(0x100, &one.to_section().expect("pmt")))
            .chain(packets(0x200, &two.to_section().expect("pmt")))
        {
            all.observe(&p);
        }
        assert!(all.scrambles(0x103));
    }

    #[test]
    fn ca_descriptors_replace_the_old_ones() {
        let mut p = pmt(1, &[(0x02, 0x101)]);
        p.program_descriptors
            .push(ca_descriptor(0x0100, 0x300, &[]).expect("desc"));
        p.streams[0]
            .descriptors
            .push(ca_descriptor(0x0100, 0x301, &[]).expect("desc"));
        let cas = [
            CaSignal {
                caid: 0x7F01,
                ecm_pid: 0x1F00,
                ecm_private: vec![1, 2],
                emm: Some((0x1F10, vec![9])),
            },
            CaSignal {
                caid: 0x7F02,
                ecm_pid: 0x1F01,
                ecm_private: Vec::new(),
                emm: None,
            },
        ];
        set_pmt_ca_descriptors(&mut p, &cas);
        assert!(p.streams[0].descriptors.is_empty());
        let found: Vec<CaDescriptor> = p
            .program_descriptors
            .iter()
            .filter_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::Ca(c))) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].ca_system_id, found[0].ca_pid), (0x7F01, 0x1F00));
        assert_eq!(found[0].private_data, vec![1, 2]);
        assert_eq!((found[1].ca_system_id, found[1].ca_pid), (0x7F02, 0x1F01));

        let cat = gammity_ts::Cat::parse(&cat_section(&cas, 3).expect("cat")).expect("parse");
        assert_eq!(cat.ca_descriptors().len(), 1);
        assert_eq!(cat_section(&cas[1..], 0), None);
    }
}
