//! [`PsiTracker`]: follows the PAT and PMTs of a stream and keeps their latest raw packets.
//!
//! Every segment starts with a copy of these packets, so a player that joins at any segment
//! learns the program layout at once. The packets are kept exactly as they were sent
//! (continuity counter included): a copy placed before the next real PAT/PMT packet of the
//! stream is then a legal duplicate of the previous one, so the counters stay consistent both
//! inside a segment and across a segment boundary without rewriting anything.
//!
//! The tracker also tells the cutter which elementary streams matter: the video PID and codec
//! of the first program (for keyframe detection), its first audio PID (radio streams are cut
//! on time) and its PCR PID (discontinuity detection).

use bytes::{BufMut, Bytes, BytesMut};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Pat, Pmt, StreamKind, VideoCodec};

/// PID of the PAT.
const PAT_PID: u16 = 0;
/// Most programs whose PMT is followed (a PAT of an MPTS can be long; HLS is for one program,
/// the others only travel along).
const MAX_PROGRAMS: usize = 16;
/// Largest section accepted (PSI sections are at most 1024 bytes).
const MAX_SECTION: usize = 4096;

/// The elementary streams of the program that is segmented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProgramInfo {
    /// Program number.
    pub program_number: u16,
    /// First video stream and its codec, when the scanner supports the codec.
    pub video: Option<(u16, VideoCodec)>,
    /// PID of the first video stream, also when its codec is not supported by the scanner.
    pub video_pid: Option<u16>,
    /// First audio stream.
    pub audio_pid: Option<u16>,
    /// PCR PID (`None` for `0x1FFF`).
    pub pcr_pid: Option<u16>,
}

/// Reassembles one section from the packets of one PID and keeps those packets.
#[derive(Debug, Default)]
struct Collector {
    packets: Vec<u8>,
    section: Vec<u8>,
    need: usize,
    last_cc: u8,
    active: bool,
}

impl Collector {
    fn reset(&mut self) {
        self.active = false;
        self.packets.clear();
        self.section.clear();
        self.need = 0;
    }

    /// Feeds one packet; returns `(section, packets)` when a section completed.
    fn push(&mut self, packet: &[u8; TS_PACKET_SIZE]) -> Option<(Vec<u8>, Vec<u8>)> {
        // Transport error or scrambled: not usable.
        if packet[1] & 0x80 != 0 || packet[3] & 0xC0 != 0 {
            self.reset();
            return None;
        }
        let pusi = packet[1] & 0x40 != 0;
        let afc = (packet[3] >> 4) & 0x03;
        let cc = packet[3] & 0x0F;
        if afc & 0x01 == 0 {
            return None;
        }
        let mut start = 4;
        if afc & 0x02 != 0 {
            start += 1 + usize::from(packet[4]);
        }
        let payload = packet.get(start..)?;
        if pusi {
            self.reset();
            let pointer = usize::from(*payload.first()?);
            let section = payload.get(1 + pointer..)?;
            let len = (usize::from(*section.get(1)? & 0x0F) << 8) | usize::from(*section.get(2)?);
            let need = 3 + len;
            if need > MAX_SECTION {
                return None;
            }
            self.need = need;
            self.active = true;
            self.last_cc = cc;
            self.packets.extend_from_slice(packet);
            self.take(section)
        } else if self.active {
            if cc != (self.last_cc + 1) & 0x0F {
                self.reset();
                return None;
            }
            self.last_cc = cc;
            self.packets.extend_from_slice(packet);
            self.take(payload)
        } else {
            None
        }
    }

    fn take(&mut self, data: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let missing = self.need - self.section.len();
        self.section
            .extend_from_slice(&data[..missing.min(data.len())]);
        if self.section.len() < self.need {
            return None;
        }
        self.active = false;
        Some((
            std::mem::take(&mut self.section),
            std::mem::take(&mut self.packets),
        ))
    }
}

#[derive(Debug)]
struct PmtSlot {
    program_number: u16,
    pid: u16,
    collector: Collector,
    packets: Bytes,
    pmt: Option<Pmt>,
}

/// Follows PAT and PMTs (see the module documentation).
#[derive(Debug, Default)]
pub struct PsiTracker {
    pat: Collector,
    pat_packets: Bytes,
    pat_section: Vec<u8>,
    pmts: Vec<PmtSlot>,
    program: Option<ProgramInfo>,
    /// PAT + PMT packets, rebuilt when one of them changes.
    packets: Bytes,
}

impl PsiTracker {
    /// An empty tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `pid` carries the PAT or one of the tracked PMTs.
    #[must_use]
    pub fn is_psi_pid(&self, pid: u16) -> bool {
        pid == PAT_PID || self.pmts.iter().any(|s| s.pid == pid)
    }

    /// The program being segmented, once its PMT is known.
    #[must_use]
    pub fn program(&self) -> Option<&ProgramInfo> {
        self.program.as_ref()
    }

    /// The PMT of the segmented program (the first one of the PAT), once known.
    #[must_use]
    pub fn pmt(&self) -> Option<&Pmt> {
        self.pmts.first().and_then(|s| s.pmt.as_ref())
    }

    /// The latest PAT packets followed by the latest packets of every known PMT. Empty until
    /// both the PAT and the PMT of the segmented program are known.
    #[must_use]
    pub fn packets(&self) -> Bytes {
        self.packets.clone()
    }

    /// Feeds one packet of the stream. Returns true when the segmented program changed (other
    /// PIDs or codecs); a changed PAT/PMT version alone only refreshes [`Self::packets`].
    pub fn push(&mut self, packet: &[u8; TS_PACKET_SIZE]) -> bool {
        let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
        if pid == PAT_PID {
            if let Some((section, raw)) = self.pat.push(packet) {
                return self.on_pat(section, raw);
            }
            return false;
        }
        let Some(i) = self.pmts.iter().position(|s| s.pid == pid) else {
            return false;
        };
        let Some((section, raw)) = self.pmts[i].collector.push(packet) else {
            return false;
        };
        let Ok(pmt) = Pmt::parse(&section) else {
            return false;
        };
        let slot = &mut self.pmts[i];
        if pmt.program_number != slot.program_number {
            return false;
        }
        let raw = Bytes::from(raw);
        let same = slot.packets == raw;
        slot.packets = raw;
        slot.pmt = Some(pmt);
        if same {
            return false;
        }
        self.rebuild()
    }

    fn on_pat(&mut self, section: Vec<u8>, raw: Vec<u8>) -> bool {
        if section == self.pat_section {
            // Same table; only the continuity counter may differ: keep the newest packets.
            self.pat_packets = Bytes::from(raw);
            self.rebuild_packets();
            return false;
        }
        let Ok(pat) = Pat::parse(&section) else {
            return false;
        };
        if pat.section_number != 0 || pat.last_section_number != 0 {
            // Multi-section PATs are not followed; the layout would be incomplete.
            return false;
        }
        self.pat_section = section;
        self.pat_packets = Bytes::from(raw);
        let mut slots = Vec::new();
        for entry in pat.programs().take(MAX_PROGRAMS) {
            let existing = self
                .pmts
                .iter()
                .position(|s| s.program_number == entry.program_number && s.pid == entry.pid);
            match existing {
                Some(i) => slots.push(self.pmts.swap_remove(i)),
                None => slots.push(PmtSlot {
                    program_number: entry.program_number,
                    pid: entry.pid,
                    collector: Collector::default(),
                    packets: Bytes::new(),
                    pmt: None,
                }),
            }
        }
        self.pmts = slots;
        self.rebuild()
    }

    /// Recomputes the program info and the packets; true when the program info changed.
    fn rebuild(&mut self) -> bool {
        self.rebuild_packets();
        let program = self
            .pmts
            .first()
            .and_then(|s| s.pmt.as_ref())
            .map(program_info);
        let changed = program != self.program;
        self.program = program;
        changed
    }

    fn rebuild_packets(&mut self) {
        let first_known = self.pmts.first().is_some_and(|s| !s.packets.is_empty());
        if self.pat_packets.is_empty() || !first_known {
            self.packets = Bytes::new();
            return;
        }
        let len = self.pat_packets.len() + self.pmts.iter().map(|s| s.packets.len()).sum::<usize>();
        let mut out = BytesMut::with_capacity(len);
        out.put_slice(&self.pat_packets);
        for slot in &self.pmts {
            out.put_slice(&slot.packets);
        }
        self.packets = out.freeze();
    }
}

fn program_info(pmt: &Pmt) -> ProgramInfo {
    // AV1 (private PES with the AV01 registration) is video too.
    let video = pmt
        .streams
        .iter()
        .find(|s| s.kind() == StreamKind::Video || s.is_av1());
    ProgramInfo {
        program_number: pmt.program_number,
        video: video.and_then(|s| VideoCodec::from_stream(s).map(|c| (s.pid, c))),
        video_pid: video.map(|s| s.pid),
        audio_pid: pmt
            .streams
            .iter()
            .find(|s| s.kind() == StreamKind::Audio)
            .map(|s| s.pid),
        pcr_pid: (pmt.pcr_pid != 0x1FFF).then_some(pmt.pcr_pid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{pat_packet, pmt_packet};

    #[test]
    fn learns_program_and_keeps_raw_packets() {
        let mut t = PsiTracker::new();
        assert!(t.packets().is_empty());
        let pat = pat_packet(1, 0x1000, 3);
        assert!(!t.push(&pat));
        assert!(t.is_psi_pid(0x1000));
        assert!(t.packets().is_empty(), "no PMT yet");
        let pmt = pmt_packet(1, 0x1000, 0x100, Some(0x1B), Some(0x101), 7);
        assert!(t.push(&pmt));
        let p = t.program().unwrap();
        assert_eq!(p.video, Some((0x100, VideoCodec::H264)));
        assert_eq!(p.audio_pid, Some(0x101));
        assert_eq!(p.pcr_pid, Some(0x100));
        let raw = t.packets();
        assert_eq!(&raw[..188], &pat[..]);
        assert_eq!(&raw[188..], &pmt[..]);

        // A repetition with the next counter replaces the packet but is no change.
        let pat2 = pat_packet(1, 0x1000, 4);
        assert!(!t.push(&pat2));
        assert_eq!(&t.packets()[..188], &pat2[..]);
    }

    #[test]
    fn radio_program_has_no_video() {
        let mut t = PsiTracker::new();
        t.push(&pat_packet(5, 0x200, 0));
        assert!(t.push(&pmt_packet(5, 0x200, 0x201, None, Some(0x201), 0)));
        let p = t.program().unwrap();
        assert_eq!(p.video, None);
        assert_eq!(p.audio_pid, Some(0x201));
    }

    #[test]
    fn corrupt_section_is_ignored() {
        let mut t = PsiTracker::new();
        let mut pat = pat_packet(1, 0x1000, 0);
        pat[10] ^= 0xFF;
        assert!(!t.push(&pat));
        assert!(!t.is_psi_pid(0x1000));
    }
}
