//! A small synthetic transport stream for tests: one program with H.264 video (PCR on the
//! video PID) and one audio PID, 25 frames per second, a keyframe every `gop` frames.
//!
//! Every frame is one video PES (the first packet carries the PCR and the PES header with the
//! PTS; a keyframe starts with SPS, PPS and an IDR slice) followed by one audio PES packet.
//! The payload bytes after the slice header carry the frame number, so tests can check what
//! arrived. PAT and PMT precede every keyframe.
//!
//! Knobs for the awkward cases: where the PCR goes ([`PcrMode`]), a PCR only every n frames, a
//! `discontinuity_indicator` on the next PCR, other PIDs (a changed PMT), and the timestamp
//! base (wraps). [`SynthTs::audio_only`] makes a radio programme (no video, the PCR on the
//! audio PID); [`SynthTs::scrambled`] marks every video and audio packet as scrambled and
//! garbles its payload (the adaptation field with the PCR stays clear, as with DVB-CSA).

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
pub const PCR_LEAD_90K: u64 = 9000;
/// 33-bit mask.
const MASK33: u64 = (1 << 33) - 1;

/// Where the PCR goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PcrMode {
    /// On the video PID, as the PMT says.
    #[default]
    Video,
    /// On the audio PID, while the PMT names the video PID (a misplaced PCR).
    Audio,
    /// Nowhere.
    None,
}

/// Generator state; see the module documentation.
#[derive(Debug, Clone)]
pub struct SynthTs {
    gop: u64,
    packets_per_frame: usize,
    pts_base: u64,
    frame: u64,
    pcr_mode: PcrMode,
    pcr_every: u64,
    flag_next: bool,
    audio_only: bool,
    scrambled: bool,
    video_pid: u16,
    audio_pid: u16,
    pmt_pid: u16,
    pmt_version: u8,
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
            pcr_mode: PcrMode::Video,
            pcr_every: 1,
            flag_next: false,
            audio_only: false,
            scrambled: false,
            video_pid: VIDEO_PID,
            audio_pid: AUDIO_PID,
            pmt_pid: PMT_PID,
            pmt_version: 0,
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

    /// Where the PCR goes.
    #[must_use]
    pub fn with_pcr(mut self, mode: PcrMode) -> Self {
        self.pcr_mode = mode;
        self
    }

    /// A radio programme: no video, the PCR on the audio PID (unless [`PcrMode::None`]).
    #[must_use]
    pub fn audio_only(mut self) -> Self {
        self.audio_only = true;
        if self.pcr_mode == PcrMode::Video {
            self.pcr_mode = PcrMode::Audio;
        }
        self
    }

    /// Every video and audio packet scrambled (see the module documentation).
    #[must_use]
    pub fn scrambled(mut self) -> Self {
        self.scrambled = true;
        self
    }

    /// A PCR only every `n` frames.
    #[must_use]
    pub fn with_pcr_every(mut self, n: u64) -> Self {
        self.pcr_every = n.max(1);
        self
    }

    /// The next PCR carries the `discontinuity_indicator`.
    pub fn flag_next_pcr(&mut self) {
        self.flag_next = true;
    }

    /// Other PIDs from now on (a new PMT version), as after an encoder restart.
    pub fn change_pids(&mut self, video: u16, audio: u16, pmt: u16) {
        self.video_pid = video;
        self.audio_pid = audio;
        self.pmt_pid = pmt;
        self.pmt_version = (self.pmt_version + 1) & 0x1F;
        self.cc_video = 0;
        self.cc_audio = 0;
    }

    /// The video PID in use.
    #[must_use]
    pub fn video_pid(&self) -> u16 {
        self.video_pid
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
        (self.pts_base + n * FRAME_90K) & MASK33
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
        let pcr = pts.wrapping_sub(PCR_LEAD_90K) & MASK33;
        let with_pcr = n.is_multiple_of(self.pcr_every);
        let fill = 2 + (n % 200) as u8;
        let flag = if self.flag_next && with_pcr && self.pcr_mode != PcrMode::None {
            self.flag_next = false;
            0x80
        } else {
            0
        };
        if !self.audio_only {
            self.video_into(out, n, key, pts, pcr, with_pcr, flag, fill);
        }
        // One audio packet.
        let mut a = [fill; TS_PACKET_SIZE];
        let mut at = header(&mut a, self.audio_pid, true, &mut self.cc_audio);
        if with_pcr && self.pcr_mode == PcrMode::Audio {
            at = adaptation(&mut a, Some(pcr), false, flag);
        }
        let pes = pes_header(0xC0, pts);
        a[at..at + pes.len()].copy_from_slice(&pes);
        if self.scrambled {
            scramble(&mut a, n);
        }
        out.extend_from_slice(&a);
    }

    #[allow(clippy::too_many_arguments)]
    fn video_into(
        &mut self,
        out: &mut Vec<u8>,
        n: u64,
        key: bool,
        pts: u64,
        pcr: u64,
        with_pcr: bool,
        flag: u8,
        fill: u8,
    ) {
        // First video packet: adaptation field (PCR), PES header, NAL units.
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        let video_pcr = with_pcr && self.pcr_mode == PcrMode::Video;
        let mut at = header(&mut p, self.video_pid, true, &mut self.cc_video);
        if video_pcr || key {
            at = adaptation(
                &mut p,
                video_pcr.then_some(pcr),
                key,
                if video_pcr { flag } else { 0 },
            );
        }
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
        if self.scrambled {
            scramble(&mut p, n);
        }
        out.extend_from_slice(&p);
        for _ in 1..self.packets_per_frame {
            let mut q = [fill; TS_PACKET_SIZE];
            header(&mut q, self.video_pid, false, &mut self.cc_video);
            if self.scrambled {
                scramble(&mut q, n);
            }
            out.extend_from_slice(&q);
        }
    }

    fn psi(&mut self, out: &mut Vec<u8>) {
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: self.pmt_pid,
            }],
        );
        if let (Ok(section), Ok(packetizer)) = (pat.to_section(), SectionPacketizer::new(0)) {
            self.cc_pat = packetizer.packetize(&section, self.cc_pat, out);
        }
        let audio = PmtStream {
            stream_type: 0x03,
            pid: self.audio_pid,
            descriptors: Vec::new(),
        };
        let (pcr_pid, streams) = if self.audio_only {
            (self.audio_pid, vec![audio])
        } else {
            let video = PmtStream {
                stream_type: 0x1B,
                pid: self.video_pid,
                descriptors: Vec::new(),
            };
            (self.video_pid, vec![video, audio])
        };
        let pmt = Pmt {
            program_number: 1,
            version: self.pmt_version,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid,
            program_descriptors: Vec::new(),
            streams,
        };
        if let (Ok(section), Ok(packetizer)) =
            (pmt.to_section(), SectionPacketizer::new(self.pmt_pid))
        {
            self.cc_pmt = packetizer.packetize(&section, self.cc_pmt, out);
        }
    }
}

/// Writes a payload packet header; returns where the payload starts.
fn header(p: &mut [u8; TS_PACKET_SIZE], pid: u16, pusi: bool, cc: &mut u8) -> usize {
    p[0] = 0x47;
    p[1] = (if pusi { 0x40 } else { 0 }) | (pid >> 8) as u8;
    p[2] = pid as u8;
    p[3] = 0x10 | *cc;
    *cc = (*cc + 1) & 0x0F;
    4
}

/// Adds an adaptation field (with an optional PCR) to a packet written by [`header`]; returns
/// where the payload starts.
fn adaptation(p: &mut [u8; TS_PACKET_SIZE], pcr: Option<u64>, rai: bool, flags: u8) -> usize {
    p[3] |= 0x20;
    let mut f = flags | if rai { 0x40 } else { 0 };
    match pcr {
        Some(base) => {
            f |= 0x10;
            p[4] = 7;
            p[5] = f;
            p[6] = (base >> 25) as u8;
            p[7] = (base >> 17) as u8;
            p[8] = (base >> 9) as u8;
            p[9] = (base >> 1) as u8;
            p[10] = ((base & 1) << 7) as u8 | 0x7E;
            p[11] = 0;
            12
        }
        None => {
            p[4] = 1;
            p[5] = f;
            6
        }
    }
}

/// Marks a packet as scrambled (`transport_scrambling_control` 0b10) and garbles its payload
/// with a key stream of frame `n`; the TS header and the adaptation field stay clear.
fn scramble(p: &mut [u8; TS_PACKET_SIZE], n: u64) {
    p[3] |= 0x80;
    let start = if p[3] & 0x20 != 0 {
        5 + usize::from(p[4])
    } else {
        4
    };
    let mut k = (n as u8).wrapping_mul(31) ^ 0xA5;
    for b in p.iter_mut().skip(start) {
        *b ^= k;
        k = k.wrapping_mul(17).wrapping_add(29);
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
    frame_tag_on(packet, VIDEO_PID)
}

/// Like [`frame_tag`], for the video PID `pid`.
#[must_use]
pub fn frame_tag_on(packet: &[u8], pid: u16) -> Option<u8> {
    let view = TsPacket::from_slice(packet)?;
    (view.pid() == pid).then(|| packet[TS_PACKET_SIZE - 1].wrapping_sub(2))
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
