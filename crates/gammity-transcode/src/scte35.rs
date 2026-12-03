//! SCTE-35 signalling of a rendition (restores what ffmpeg's MPEG-TS muxer cannot write).
//!
//! ffmpeg copies a SCTE-35 track as private data: the PMT says stream type `0x06` (no `CUEI`
//! registration anywhere) and every cue travels as a PES packet (`stream_id` `0xFC`, with a
//! PTS) whose payload is the `splice_info_section`. SCTE 35 wants the opposite: stream type
//! `0x86`, the sections directly in the TS payload (`pointer_field` and all), and a `CUEI`
//! registration descriptor in the program info loop. Consumers that look for that (the HLS
//! ad markers, the SCTE-35 monitor, downstream splicers, TSDuck) do not see the cues of a
//! plain ffmpeg output.
//!
//! [`Scte35Restorer`] sits between ffmpeg's output and the rendition's bus. The command
//! builder knows which output PIDs carry SCTE-35 (the PID of a copied track is kept, see
//! `command::mapping`), so the PIDs are given, never guessed from the stream type: teletext
//! and DVB subtitles are private PES streams too.
//!
//! - The PMT that lists such a PID is rewritten: stream type `0x86`, the `CUEI` registration
//!   in the program info (the descriptors of the stream and everything else stay as they
//!   are). The CRC is recomputed; the version is the version ffmpeg wrote and is bumped only
//!   when the rewritten content changes, so the repeats of the PMT keep one version.
//! - The PES packets of those PIDs are unwrapped into sections and written again as section
//!   packets with a continuity counter of their own.
//!
//! Everything else passes untouched. A PMT that cannot be parsed, or that lists none of the
//! PIDs, goes through unchanged. A rendition without SCTE-35 PIDs has no restorer.

use std::collections::HashMap;

use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::pes::PesHeader;
use gammity_ts::psi::pat::Pat;
use gammity_ts::psi::pmt::{Pmt, stream_type};
use gammity_ts::scte35;
use gammity_ts::section::{SectionAssembler, SectionPacketizer};

/// `table_id` of a `splice_info_section`.
const SPLICE_TABLE_ID: u8 = 0xFC;
/// `stream_type` of ISO/IEC 13818-1 metadata carried in PES packets.
const METADATA_PES: u8 = 0x15;
/// A PMT section is at most 1024 bytes: more packets than this are not one section.
pub(crate) const MAX_PMT_PACKETS: usize = 8;
/// A PES packet of a cue is a few dozen bytes; more than this is not one.
const MAX_PES_BYTES: usize = 64 * 1024;

/// What happens to the packets of one SCTE-35 PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The PMT has not named the PID yet: its packets are held back.
    Unknown,
    /// Private PES: unwrapped into sections.
    Unwrap,
    /// Already as it should be (or not ours to touch): passes untouched.
    Pass,
}

/// One SCTE-35 PID.
#[derive(Debug)]
struct Es {
    mode: Mode,
    /// Continuity counter of the next section packet.
    cc: u8,
    /// Counter of the last input packet.
    last_cc: Option<u8>,
    /// The PES packet being collected.
    buf: Vec<u8>,
    active: bool,
}

/// One PMT PID (also used by [`crate::av1ts`]).
#[derive(Debug, Default)]
pub(crate) struct PmtPid {
    pub(crate) asm: SectionAssembler,
    /// The packets of the section in flight, for a section that is passed on untouched.
    pub(crate) held: Vec<u8>,
    /// The PMT is written by us from the first rewrite on (own continuity counter).
    pub(crate) owned: bool,
    pub(crate) cc: u8,
    /// The rewritten content (with version 0) that went out last, and its version.
    pub(crate) last: Option<Vec<u8>>,
    pub(crate) version: u8,
}

/// Rewrites the PMT and the cue packets of one rendition (see the module docs).
#[derive(Debug)]
pub(crate) struct Scte35Restorer {
    pat: SectionAssembler,
    pmts: HashMap<u16, PmtPid>,
    es: HashMap<u16, Es>,
    /// Cue sections written.
    sections: u64,
}

impl Scte35Restorer {
    /// A restorer for the output PIDs `pids`; `None` when there are none.
    pub(crate) fn new(pids: &[u16]) -> Option<Self> {
        if pids.is_empty() {
            return None;
        }
        Some(Self {
            pat: SectionAssembler::new(),
            pmts: HashMap::new(),
            es: pids
                .iter()
                .map(|&pid| {
                    (
                        pid,
                        Es {
                            mode: Mode::Unknown,
                            cc: 0,
                            last_cc: None,
                            buf: Vec::new(),
                            active: false,
                        },
                    )
                })
                .collect(),
            sections: 0,
        })
    }

    /// The number of cue sections written so far.
    #[cfg(test)]
    pub(crate) fn sections(&self) -> u64 {
        self.sections
    }

    /// Passes whole packets through and appends the result to `out`. Bytes that are not a
    /// whole packet at the end are not looked at (the caller aligns the stream).
    pub(crate) fn process(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for raw in data.chunks(TS_PACKET_SIZE) {
            let Some(packet) = TsPacket::from_slice(raw).filter(TsPacket::has_sync) else {
                out.extend_from_slice(raw);
                continue;
            };
            let pid = packet.pid();
            if pid == 0 {
                let pmts = &mut self.pmts;
                self.pat.push(&packet, |section| {
                    if let Ok(pat) = Pat::parse(section) {
                        for e in pat.programs() {
                            pmts.entry(e.pid).or_default();
                        }
                    }
                });
                out.extend_from_slice(raw);
            } else if self.pmts.contains_key(&pid) {
                self.pmt_packet(pid, &packet, raw, out);
            } else if self.es.contains_key(&pid) {
                self.es_packet(pid, &packet, raw, out);
            } else {
                out.extend_from_slice(raw);
            }
        }
    }

    fn pmt_packet(&mut self, pid: u16, packet: &TsPacket<'_>, raw: &[u8], out: &mut Vec<u8>) {
        let Some(state) = self.pmts.get_mut(&pid) else {
            return;
        };
        if packet.pusi() && !state.held.is_empty() && !state.owned {
            // The section in flight never completed: it goes out as it came.
            out.append(&mut state.held);
        }
        if !state.owned {
            state.held.extend_from_slice(raw);
        }
        let mut done: Vec<Vec<u8>> = Vec::new();
        state
            .asm
            .push(packet, |section| done.push(section.to_vec()));
        if done.is_empty() {
            if state.owned {
                // Our own packets replace the ones of this PID: nothing goes out until the
                // section is complete.
                return;
            }
            if state.held.len() > MAX_PMT_PACKETS * TS_PACKET_SIZE {
                out.append(&mut state.held);
            }
            return;
        }
        let held = std::mem::take(&mut state.held);
        for section in done {
            self.rewrite_pmt(pid, &section, &held, out);
        }
    }

    /// Writes the PMT `section` (found on `pid`) rewritten, or the packets `held` as they
    /// came when it does not concern us.
    fn rewrite_pmt(&mut self, pid: u16, section: &[u8], held: &[u8], out: &mut Vec<u8>) {
        let Some(state) = self.pmts.get_mut(&pid) else {
            return;
        };
        let parsed = Pmt::parse(section).ok();
        let lists_ours = parsed
            .as_ref()
            .is_some_and(|p| p.streams.iter().any(|s| self.es.contains_key(&s.pid)));
        let Some(mut pmt) = parsed.filter(|_| lists_ours || state.owned) else {
            // Not ours, or not a PMT we can read.
            fall_back(pid, section, held, state, out);
            return;
        };
        let modes = mark_scte35(&mut pmt, |pid| self.es.contains_key(&pid));
        for (es_pid, mode) in modes {
            if let Some(es) = self.es.get_mut(&es_pid)
                && es.mode != mode
            {
                es.mode = mode;
                es.buf.clear();
                es.active = false;
            }
        }
        // The version follows the content: ffmpeg repeats one PMT with one version.
        pmt.version = 0;
        let Ok(key) = pmt.to_section() else {
            fall_back(pid, section, held, state, out);
            return;
        };
        if state.last.as_deref() != Some(&key) {
            state.version = match state.last {
                None => section_version(section),
                Some(_) => (state.version + 1) & 0x1F,
            };
            state.last = Some(key);
        }
        pmt.version = state.version;
        match pmt.to_section() {
            Ok(rewritten) => {
                state.owned = true;
                write_section(pid, &rewritten, &mut state.cc, out);
            }
            Err(_) => fall_back(pid, section, held, state, out),
        }
    }

    fn es_packet(&mut self, pid: u16, packet: &TsPacket<'_>, raw: &[u8], out: &mut Vec<u8>) {
        let Some(es) = self.es.get_mut(&pid) else {
            return;
        };
        match es.mode {
            Mode::Unknown => {}
            Mode::Pass => out.extend_from_slice(raw),
            Mode::Unwrap => {
                if packet.tei() || packet.is_scrambled() {
                    es.active = false;
                    es.buf.clear();
                    return;
                }
                let Some(payload) = packet.payload() else {
                    return;
                };
                let cc = packet.cc();
                if !packet.pusi() {
                    if es.last_cc == Some(cc) {
                        return; // a duplicate
                    }
                    if es.last_cc.is_some_and(|l| cc != (l + 1) & 0x0F) {
                        es.active = false;
                        es.buf.clear();
                    }
                }
                es.last_cc = Some(cc);
                if packet.pusi() {
                    // A PES packet without a length ends where the next one starts.
                    if es.active {
                        self.sections += unwrap_pes(pid, es, out);
                    }
                    es.buf.clear();
                    es.active = true;
                }
                if !es.active {
                    return;
                }
                es.buf.extend_from_slice(payload);
                if es.buf.len() > MAX_PES_BYTES {
                    es.buf.clear();
                    es.active = false;
                    return;
                }
                if pes_complete(&es.buf) {
                    self.sections += unwrap_pes(pid, es, out);
                    es.buf.clear();
                    es.active = false;
                }
            }
        }
    }
}

/// Whether `buf` holds a whole PES packet with a length.
fn pes_complete(buf: &[u8]) -> bool {
    let (Some(&hi), Some(&lo)) = (buf.get(4), buf.get(5)) else {
        return false;
    };
    let len = usize::from(u16::from_be_bytes([hi, lo]));
    len != 0 && buf.len() >= 6 + len
}

/// Writes the sections of the PES packet in `es.buf` as section packets; returns how many.
fn unwrap_pes(pid: u16, es: &mut Es, out: &mut Vec<u8>) -> u64 {
    let Ok(header) = PesHeader::parse(&es.buf) else {
        return 0;
    };
    let end = match header.payload_length() {
        Some(n) => (header.payload_offset + n).min(es.buf.len()),
        None => es.buf.len(),
    };
    let mut rest = es.buf.get(header.payload_offset..end).unwrap_or_default();
    let mut written = 0;
    while let Some(&table_id) = rest.first() {
        if table_id != SPLICE_TABLE_ID {
            break;
        }
        let Some(len) = gammity_ts::section::section_length(rest) else {
            break;
        };
        let Some((section, tail)) = rest.split_at_checked(3 + len) else {
            break;
        };
        write_section(pid, section, &mut es.cc, out);
        written += 1;
        rest = tail;
    }
    written
}

/// A section that is not rewritten goes on as it came: the packets it came in, or (once the
/// PMT PID is ours) the same bytes in packets of our own, which keeps the counter right.
pub(crate) fn fall_back(
    pid: u16,
    section: &[u8],
    held: &[u8],
    state: &mut PmtPid,
    out: &mut Vec<u8>,
) {
    if state.owned {
        write_section(pid, section, &mut state.cc, out);
    } else {
        out.extend_from_slice(held);
    }
}

/// Appends `section` as packets on `pid`, advancing the counter.
pub(crate) fn write_section(pid: u16, section: &[u8], cc: &mut u8, out: &mut Vec<u8>) {
    if let Ok(packetizer) = SectionPacketizer::new(pid) {
        *cc = packetizer.packetize(section, *cc, out);
    }
}

/// Marks the streams of `pmt` for which `is_cue` is true as SCTE-35 streams: stream type
/// `0x86` and the `CUEI` registration in the program info. Returns what to do with the
/// packets of each such PID: [`Mode::Unwrap`] when the stream was private PES, [`Mode::Pass`]
/// when it was a SCTE-35 stream already or something else that is not ours to change.
fn mark_scte35(pmt: &mut Pmt, is_cue: impl Fn(u16) -> bool) -> Vec<(u16, Mode)> {
    let mut modes = Vec::new();
    for s in pmt.streams.iter_mut().filter(|s| is_cue(s.pid)) {
        match s.stream_type {
            stream_type::PRIVATE_PES | METADATA_PES => {
                s.stream_type = scte35::STREAM_TYPE;
                modes.push((s.pid, Mode::Unwrap));
            }
            _ => modes.push((s.pid, Mode::Pass)),
        }
    }
    let has_cues = pmt
        .streams
        .iter()
        .any(|s| is_cue(s.pid) && s.stream_type == scte35::STREAM_TYPE);
    if has_cues && !scte35::has_cuei_registration(pmt) {
        pmt.program_descriptors.push(scte35::cuei_registration());
    }
    modes
}

/// The `version_number` of a long section.
pub(crate) fn section_version(section: &[u8]) -> u8 {
    section.get(5).map_or(0, |b| (b >> 1) & 0x1F)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::Descriptor;
    use gammity_ts::psi::pat::PatEntry;
    use gammity_ts::psi::pmt::PmtStream;

    const PMT_PID: u16 = 0x1000;
    const CUE_PID: u16 = 0x1F4;

    fn pmt(version: u8, cue_type: u8, extra: Vec<PmtStream>) -> Pmt {
        let mut streams = vec![
            PmtStream {
                stream_type: stream_type::H264,
                pid: 0x100,
                descriptors: Vec::new(),
            },
            PmtStream {
                stream_type: cue_type,
                pid: CUE_PID,
                descriptors: Vec::new(),
            },
        ];
        streams.extend(extra);
        Pmt {
            program_number: 1,
            version,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x100,
            program_descriptors: Vec::new(),
            streams,
        }
    }

    fn packets(pid: u16, section: &[u8], cc: &mut u8) -> Vec<u8> {
        let mut out = Vec::new();
        write_section(pid, section, cc, &mut out);
        out
    }

    fn pat_packets() -> Vec<u8> {
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: PMT_PID,
            }],
        )
        .to_section()
        .unwrap();
        packets(0, &pat, &mut 0)
    }

    /// The sections of the packets of `pid`.
    fn sections_of(data: &[u8], pid: u16) -> Vec<Vec<u8>> {
        let mut asm = SectionAssembler::new();
        let mut found = Vec::new();
        for raw in data.chunks(TS_PACKET_SIZE) {
            let p = TsPacket::from_slice(raw).unwrap();
            if p.pid() == pid {
                asm.push(&p, |s| found.push(s.to_vec()));
            }
        }
        found
    }

    /// A splice_null `splice_info_section` (CRC valid).
    fn cue(tier: u16) -> Vec<u8> {
        let mut s = vec![
            0xFC,
            0x30,
            0x11,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0xFF,
            0xF0 | (tier >> 8) as u8,
            tier as u8,
            0x00,
            0x00,
        ];
        // section_length counts everything after byte 2, CRC included.
        let len = s.len() - 3 + 4;
        s[2] = len as u8;
        let crc = gammity_ts::crc32_mpeg2(&s);
        s.extend_from_slice(&crc.to_be_bytes());
        s
    }

    /// The cue as ffmpeg writes it: a PES packet with a PTS, on 0xFC, in TS packets whose
    /// adaptation field fills the packet.
    fn pes_packets(pid: u16, section: &[u8], cc: &mut u8) -> Vec<u8> {
        let mut pes = vec![0x00, 0x00, 0x01, 0xFC, 0x00, 0x00, 0x84, 0x80, 0x05];
        pes.extend_from_slice(&gammity_ts::pes::encode_timestamp(2, 90_000));
        pes.extend_from_slice(section);
        let len = (pes.len() - 6) as u16;
        pes[4..6].copy_from_slice(&len.to_be_bytes());
        assert!(pes.len() <= 183 - 2);
        let mut p = vec![
            0x47,
            0x40 | (pid >> 8) as u8,
            pid as u8,
            0x30 | *cc,
            (183 - pes.len()) as u8,
            0x40,
        ];
        p.resize(5 + (183 - pes.len()), 0xFF);
        p.extend_from_slice(&pes);
        assert_eq!(p.len(), 188);
        *cc = (*cc + 1) & 0x0F;
        p
    }

    fn start(r: &mut Scte35Restorer, pmt: &Pmt, out: &mut Vec<u8>) {
        let mut cc = 0;
        r.process(&pat_packets(), out);
        r.process(&packets(PMT_PID, &pmt.to_section().unwrap(), &mut cc), out);
    }

    #[test]
    fn the_pmt_gets_the_scte35_type_and_the_cuei_registration() {
        let teletext = PmtStream {
            stream_type: stream_type::PRIVATE_PES,
            pid: 0x102,
            descriptors: vec![Descriptor::new(0x56, vec![b'n', b'l', b'd', 0x09, 0x00]).unwrap()],
        };
        let input = pmt(3, stream_type::PRIVATE_PES, vec![teletext.clone()]);
        let mut r = Scte35Restorer::new(&[CUE_PID]).unwrap();
        let mut out = Vec::new();
        start(&mut r, &input, &mut out);
        let got = sections_of(&out, PMT_PID);
        assert_eq!(got.len(), 1);
        let rewritten = Pmt::parse(&got[0]).expect("a valid CRC");
        assert_eq!(rewritten.stream(CUE_PID).unwrap().stream_type, 0x86);
        assert!(scte35::is_scte35_stream(rewritten.stream(CUE_PID).unwrap()));
        assert!(scte35::has_cuei_registration(&rewritten));
        assert_eq!(rewritten.program_descriptors.len(), 1);
        assert_eq!(scte35::pids(&rewritten), vec![CUE_PID]);
        // Teletext is private PES as well, but it is not a SCTE-35 PID: untouched.
        assert_eq!(rewritten.stream(0x102), Some(&teletext));
        assert_eq!(rewritten.stream(0x100), input.stream(0x100));
        assert_eq!(rewritten.pcr_pid, input.pcr_pid);
        assert_eq!(rewritten.program_number, input.program_number);
        // The version ffmpeg wrote is the first one.
        assert_eq!(rewritten.version, 3);
    }

    #[test]
    fn the_pmt_version_only_moves_when_the_content_does() {
        let mut r = Scte35Restorer::new(&[CUE_PID]).unwrap();
        let mut out = Vec::new();
        let a = pmt(0, stream_type::PRIVATE_PES, Vec::new());
        r.process(&pat_packets(), &mut out);
        let mut cc = 0;
        for _ in 0..3 {
            r.process(
                &packets(PMT_PID, &a.to_section().unwrap(), &mut cc),
                &mut out,
            );
        }
        let versions: Vec<u8> = sections_of(&out, PMT_PID)
            .iter()
            .map(|s| Pmt::parse(s).unwrap().version)
            .collect();
        assert_eq!(versions, vec![0, 0, 0]);
        // A new stream in the program: the version moves once and then stays.
        let b = pmt(
            0,
            stream_type::PRIVATE_PES,
            vec![PmtStream {
                stream_type: stream_type::PRIVATE_PES,
                pid: 0x102,
                descriptors: Vec::new(),
            }],
        );
        out.clear();
        for _ in 0..2 {
            r.process(
                &packets(PMT_PID, &b.to_section().unwrap(), &mut cc),
                &mut out,
            );
        }
        let versions: Vec<u8> = sections_of(&out, PMT_PID)
            .iter()
            .map(|s| Pmt::parse(s).unwrap().version)
            .collect();
        assert_eq!(versions, vec![1, 1]);
    }

    #[test]
    fn the_cue_packets_become_sections_with_their_own_counter() {
        let mut r = Scte35Restorer::new(&[CUE_PID]).unwrap();
        let mut out = Vec::new();
        // A cue before the PMT is not forwarded as private PES.
        let mut in_cc = 0;
        r.process(&pes_packets(CUE_PID, &cue(1), &mut in_cc), &mut out);
        assert!(out.is_empty());
        start(
            &mut r,
            &pmt(0, stream_type::PRIVATE_PES, Vec::new()),
            &mut out,
        );
        out.clear();
        let cues = [cue(2), cue(3), cue(4)];
        for c in &cues {
            r.process(&pes_packets(CUE_PID, c, &mut in_cc), &mut out);
        }
        assert_eq!(r.sections(), 3);
        assert_eq!(sections_of(&out, CUE_PID), cues);
        // The counter runs on the output, whatever the input did.
        let ccs: Vec<u8> = out
            .chunks(TS_PACKET_SIZE)
            .map(|p| TsPacket::from_slice(p).unwrap().cc())
            .collect();
        assert_eq!(ccs, vec![0, 1, 2]);
    }

    #[test]
    fn a_rendition_that_is_right_already_passes_unwrapped_packets_untouched() {
        let mut r = Scte35Restorer::new(&[CUE_PID]).unwrap();
        let mut out = Vec::new();
        start(&mut r, &pmt(0, 0x86, Vec::new()), &mut out);
        let got = Pmt::parse(&sections_of(&out, PMT_PID)[0]).unwrap();
        assert!(scte35::has_cuei_registration(&got));
        out.clear();
        let section_packets = packets(CUE_PID, &cue(5), &mut 7);
        r.process(&section_packets, &mut out);
        assert_eq!(out, section_packets);
    }

    #[test]
    fn other_streams_and_unrelated_pmts_pass_untouched() {
        let mut r = Scte35Restorer::new(&[CUE_PID]).unwrap();
        let mut out = Vec::new();
        let mut cc = 0;
        r.process(&pat_packets(), &mut out);
        // A PMT without the PID: byte for byte.
        let other = Pmt {
            streams: vec![PmtStream {
                stream_type: stream_type::H264,
                pid: 0x100,
                descriptors: Vec::new(),
            }],
            ..pmt(0, 0x06, Vec::new())
        };
        let input = packets(PMT_PID, &other.to_section().unwrap(), &mut cc);
        out.clear();
        r.process(&input, &mut out);
        assert_eq!(out, input);
        let media = [0x47, 0x01, 0x00, 0x10]
            .into_iter()
            .chain(std::iter::repeat_n(0xAB, 184))
            .collect::<Vec<u8>>();
        out.clear();
        r.process(&media, &mut out);
        assert_eq!(out, media);
        // No PIDs: no restorer.
        assert!(Scte35Restorer::new(&[]).is_none());
    }
}
