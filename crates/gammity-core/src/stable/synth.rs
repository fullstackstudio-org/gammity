//! A small synthetic transport stream for tests: one program with H.264 video (PCR on the
//! video PID) and one audio PID, 25 frames per second, a keyframe every `gop` frames.
//!
//! Every frame is one video PES (the first packet carries the PCR and the PES header with the
//! PTS; a keyframe starts with SPS, PPS and an IDR slice) followed by one audio PES packet.
//! The payload bytes after the slice header carry the frame number, so tests can check what
//! arrived. PAT and PMT precede every keyframe.

use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer, TsPacket};

/// Video PID.
pub const VIDEO_PID: u16 = 0x100;
/// Audio PID.
pub const AUDIO_PID: u16 = 0x101;
/// PMT PID.
pub const PMT_PID: u16 = 0x1000;
/// Frame duration in 90 kHz ticks (25 fps).
pub const FRAME_90K: u64 = 3600;
/// PCR runs this far (90 kHz ticks) ahead of the PTS of a frame.
const PCR_LEAD_90K: u64 = 9000;

/// Generator state; see the module documentation.
#[derive(Debug, Clone)]
pub struct SynthTs {
    gop: u64,
    packets_per_frame: usize,
    pts_base: u64,
    frame: u64,
    cc_pat: u8,
    cc_pmt: u8,
    cc_video: u8,
    cc_audio: u8,
}

impl SynthTs {
    /// A generator with a keyframe every `gop` frames and `packets_per_frame` video packets
    /// per frame (at least 1).
    #[must_use]
    pub fn new(gop: u64, packets_per_frame: usize) -> Self {
        Self {
            gop: gop.max(1),
            packets_per_frame: packets_per_frame.max(1),
            pts_base: 900_000,
            frame: 0,
            cc_pat: 0,
            cc_pmt: 0,
            cc_video: 0,
            cc_audio: 0,
        }
    }

    /// Moves the timestamps of every frame by `base` (90 kHz ticks): another encoder.
    #[must_use]
    pub fn with_pts_base(mut self, base: u64) -> Self {
        self.pts_base = base;
        self
    }

    /// The number of the next frame.
    #[must_use]
    pub fn next_frame(&self) -> u64 {
        self.frame
    }

    /// Jumps to frame `n` (as if the frames in between were generated and lost).
    pub fn seek(&mut self, n: u64) {
        self.frame = n;
    }

    /// PTS of frame `n`.
    #[must_use]
    pub fn pts_of(&self, n: u64) -> u64 {
        (self.pts_base + n * FRAME_90K) & ((1 << 33) - 1)
    }

    /// The next `n` frames.
    pub fn frames(&mut self, n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..n {
            self.frame_into(&mut out);
        }
        out
    }

    fn frame_into(&mut self, out: &mut Vec<u8>) {
        let n = self.frame;
        self.frame += 1;
        let key = n.is_multiple_of(self.gop);
        if key {
            self.psi(out);
        }
        let pts = self.pts_of(n);
        let pcr = pts.wrapping_sub(PCR_LEAD_90K) & ((1 << 33) - 1);
        let fill = 2 + (n % 200) as u8;
        // First video packet: adaptation field with PCR, PES header, NAL units.
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x40 | (VIDEO_PID >> 8) as u8;
        p[2] = VIDEO_PID as u8;
        p[3] = 0x30 | self.cc_video;
        self.cc_video = (self.cc_video + 1) & 0x0F;
        p[4] = 7;
        p[5] = 0x10 | if key { 0x40 } else { 0 };
        let base = pcr;
        p[6] = (base >> 25) as u8;
        p[7] = (base >> 17) as u8;
        p[8] = (base >> 9) as u8;
        p[9] = (base >> 1) as u8;
        p[10] = ((base & 1) << 7) as u8 | 0x7E;
        p[11] = 0;
        let mut at = 12;
        let pes = pes_header(0xE0, pts);
        p[at..at + pes.len()].copy_from_slice(&pes);
        at += pes.len();
        let es: &[u8] = if key {
            &[
                0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E, 0, 0, 0, 1, 0x68, 0xCE, 0, 0, 0, 1, 0x65, 0x88,
            ]
        } else {
            &[0, 0, 0, 1, 0x41, 0x9A]
        };
        p[at..at + es.len()].copy_from_slice(es);
        at += es.len();
        p[at..].fill(fill);
        out.extend_from_slice(&p);
        for _ in 1..self.packets_per_frame {
            let mut q = [fill; TS_PACKET_SIZE];
            q[0] = 0x47;
            q[1] = (VIDEO_PID >> 8) as u8;
            q[2] = VIDEO_PID as u8;
            q[3] = 0x10 | self.cc_video;
            self.cc_video = (self.cc_video + 1) & 0x0F;
            out.extend_from_slice(&q);
        }
        // One audio packet.
        let mut a = [fill; TS_PACKET_SIZE];
        a[0] = 0x47;
        a[1] = 0x40 | (AUDIO_PID >> 8) as u8;
        a[2] = AUDIO_PID as u8;
        a[3] = 0x10 | self.cc_audio;
        self.cc_audio = (self.cc_audio + 1) & 0x0F;
        let pes = pes_header(0xC0, pts);
        a[4..4 + pes.len()].copy_from_slice(&pes);
        out.extend_from_slice(&a);
    }

    fn psi(&mut self, out: &mut Vec<u8>) {
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: PMT_PID,
            }],
        );
        if let (Ok(section), Ok(packetizer)) = (pat.to_section(), SectionPacketizer::new(0)) {
            self.cc_pat = packetizer.packetize(&section, self.cc_pat, out);
        }
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: VIDEO_PID,
            program_descriptors: Vec::new(),
            streams: vec![
                PmtStream {
                    stream_type: 0x1B,
                    pid: VIDEO_PID,
                    descriptors: Vec::new(),
                },
                PmtStream {
                    stream_type: 0x03,
                    pid: AUDIO_PID,
                    descriptors: Vec::new(),
                },
            ],
        };
        if let (Ok(section), Ok(packetizer)) = (pmt.to_section(), SectionPacketizer::new(PMT_PID)) {
            self.cc_pmt = packetizer.packetize(&section, self.cc_pmt, out);
        }
    }
}

fn pes_header(stream_id: u8, pts: u64) -> [u8; 14] {
    [
        0,
        0,
        1,
        stream_id,
        0,
        0,
        0x80,
        0x80,
        5,
        0x21 | ((pts >> 29) & 0x0E) as u8,
        (pts >> 22) as u8,
        0x01 | ((pts >> 14) & 0xFE) as u8,
        (pts >> 7) as u8,
        0x01 | ((pts << 1) & 0xFE) as u8,
    ]
}

/// The frame number a synthetic video packet carries (its fill byte minus 2, modulo 200), or
/// `None` for other packets.
#[must_use]
pub fn frame_tag(packet: &[u8]) -> Option<u8> {
    let view = TsPacket::from_slice(packet)?;
    (view.pid() == VIDEO_PID).then(|| packet[TS_PACKET_SIZE - 1].wrapping_sub(2))
}

/// Continuity errors in `data`: payload packets of a PID whose counter neither continues nor
/// repeats the previous one.
#[must_use]
pub fn cc_errors(data: &[u8]) -> usize {
    let mut last = [0xFFu8; 8192];
    let mut errors = 0;
    for p in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let v = TsPacket::new(p);
        let pid = usize::from(v.pid());
        if pid == 0x1FFF || !v.has_payload() {
            continue;
        }
        let cc = v.cc();
        if last[pid] != 0xFF && cc != (last[pid] + 1) & 0x0F && cc != last[pid] {
            errors += 1;
        }
        last[pid] = cc;
    }
    errors
}

/// The PCR values (27 MHz) of the video PID in `data`, in order.
#[must_use]
pub fn pcrs(data: &[u8]) -> Vec<u64> {
    data.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter_map(|p| {
            let v = TsPacket::new(p);
            (v.pid() == VIDEO_PID)
                .then(|| v.pcr().map(gammity_ts::Pcr::to_27mhz))
                .flatten()
        })
        .collect()
}
