//! Synthetic transport streams for tests: PAT/PMT, H.264-like video PES with IDR or non-IDR
//! pictures, audio PES and PCRs, with correct continuity counters.
//!
//! The video "pictures" are only a PES header plus an H.264 NAL header (enough for the
//! keyframe scanner), padded with filler packets to reach a chosen bitrate.

#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

use std::collections::HashMap;

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::pes::encode_timestamp;
use gammity_ts::psi::pmt::stream_type;
use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer};

/// One PAT packet for a single program.
#[must_use]
pub fn pat_packet(program: u16, pmt_pid: u16, cc: u8) -> [u8; TS_PACKET_SIZE] {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: program,
            pid: pmt_pid,
        }],
    );
    single(0, &pat.to_section().unwrap(), cc)
}

/// One PMT packet: video with `video_type` on `pcr_pid` (if any) and audio (ADTS AAC) on
/// `audio_pid` (if any). The PCR PID is `pcr_pid`.
#[must_use]
pub fn pmt_packet(
    program: u16,
    pmt_pid: u16,
    pcr_pid: u16,
    video_type: Option<u8>,
    audio_pid: Option<u16>,
    cc: u8,
) -> [u8; TS_PACKET_SIZE] {
    let mut streams = Vec::new();
    if let Some(t) = video_type {
        streams.push(PmtStream {
            stream_type: t,
            pid: pcr_pid,
            descriptors: Vec::new(),
        });
    }
    if let Some(a) = audio_pid {
        streams.push(PmtStream {
            stream_type: stream_type::AAC_ADTS,
            pid: a,
            descriptors: Vec::new(),
        });
    }
    let pmt = Pmt {
        program_number: program,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid,
        program_descriptors: Vec::new(),
        streams,
    };
    single(pmt_pid, &pmt.to_section().unwrap(), cc)
}

/// One PMT packet like [`pmt_packet`] with `extra` streams after video and audio.
#[must_use]
pub fn pmt_packet_with(
    program: u16,
    pmt_pid: u16,
    pcr_pid: u16,
    video_type: Option<u8>,
    audio_pid: Option<u16>,
    extra: Vec<PmtStream>,
    cc: u8,
) -> [u8; TS_PACKET_SIZE] {
    let mut streams = Vec::new();
    if let Some(t) = video_type {
        streams.push(PmtStream {
            stream_type: t,
            pid: pcr_pid,
            descriptors: Vec::new(),
        });
    }
    if let Some(a) = audio_pid {
        streams.push(PmtStream {
            stream_type: stream_type::AAC_ADTS,
            pid: a,
            descriptors: Vec::new(),
        });
    }
    streams.extend(extra);
    let pmt = Pmt {
        program_number: program,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid,
        program_descriptors: Vec::new(),
        streams,
    };
    single(pmt_pid, &pmt.to_section().unwrap(), cc)
}

fn single(pid: u16, section: &[u8], cc: u8) -> [u8; TS_PACKET_SIZE] {
    let mut out = Vec::new();
    SectionPacketizer::new(pid)
        .unwrap()
        .packetize(section, cc, &mut out);
    assert_eq!(out.len(), TS_PACKET_SIZE, "section must fit in one packet");
    out.try_into().unwrap()
}

/// PID layout of [`Synth`].
pub const PMT_PID: u16 = 0x1000;
/// Video PID (also the PCR PID when there is video).
pub const VIDEO_PID: u16 = 0x100;
/// Audio PID (the PCR PID of a radio stream).
pub const AUDIO_PID: u16 = 0x101;

/// Teletext PID of [`Synth`] with `subtitles` (page 888, Dutch).
pub const TELETEXT_PID: u16 = 0x102;
/// DVB subtitle PID of [`Synth`] with `subtitles` (passed through, never decoded).
pub const DVBSUB_PID: u16 = 0x103;

/// The PMT streams [`Synth`] adds with `subtitles`: teletext page 888 (`nld`, subtitle
/// page) and DVB subtitles (`nld`, composition page 1).
#[must_use]
pub fn subtitle_streams() -> Vec<PmtStream> {
    use gammity_ts::descriptor::{Descriptor, tag};
    vec![
        PmtStream {
            stream_type: stream_type::PRIVATE_PES,
            pid: TELETEXT_PID,
            descriptors: vec![
                Descriptor::new(tag::TELETEXT, vec![b'n', b'l', b'd', 0x02 << 3, 0x88]).unwrap(),
            ],
        },
        PmtStream {
            stream_type: stream_type::PRIVATE_PES,
            pid: DVBSUB_PID,
            descriptors: vec![
                Descriptor::new(tag::SUBTITLING, vec![b'n', b'l', b'd', 0x10, 0, 1, 0, 1]).unwrap(),
            ],
        },
    ]
}

/// A synthetic stream generator, one frame (and one audio PES) at a time.
#[derive(Debug, Clone)]
pub struct Synth {
    /// Frames per second.
    pub fps: u32,
    /// A keyframe every `gop` frames.
    pub gop: u32,
    /// Video present (else a radio stream with PCR on the audio PID).
    pub video: bool,
    /// Packets per video frame (including the first one).
    pub video_packets: usize,
    /// PAT/PMT every this many frames.
    pub psi_every: u32,
    /// PTS of the next frame.
    pub pts: u64,
    /// Frames generated so far.
    pub frame: u64,
    /// The next PCR packet gets `discontinuity_indicator`.
    pub flag_discontinuity: bool,
    /// Adds teletext and DVB subtitle PIDs to the PMT ([`subtitle_streams`]); a DVB
    /// subtitle PES goes out with every keyframe.
    pub subtitles: bool,
    /// Teletext PES packets to send: (frame number, complete PES).
    pub teletext: Vec<(u64, Vec<u8>)>,
    /// CEA-608 field 1 byte pairs; up to two go into the SEI of every video frame.
    pub captions: std::collections::VecDeque<[u8; 2]>,
    /// Video with B-frames: in each GOP the frames come in decode order I P B B P B B ...
    /// with a DTS (the frame clock, `pts`) and a PTS in display order, a frame later. Set it
    /// with a `gop` of 3n+1 frames.
    pub b_frames: bool,
    cc: HashMap<u16, u8>,
}

impl Synth {
    /// Video at `fps` with a keyframe every `gop` frames.
    #[must_use]
    pub fn video(fps: u32, gop: u32) -> Self {
        Self {
            fps,
            gop,
            video: true,
            video_packets: 4,
            psi_every: 5,
            pts: 900_000,
            frame: 0,
            flag_discontinuity: false,
            subtitles: false,
            teletext: Vec::new(),
            captions: std::collections::VecDeque::new(),
            b_frames: false,
            cc: HashMap::new(),
        }
    }

    /// Audio only, `fps` audio PES per second.
    #[must_use]
    pub fn radio(fps: u32) -> Self {
        Self {
            video: false,
            ..Self::video(fps, 1)
        }
    }

    /// 90 kHz ticks per frame.
    #[must_use]
    pub fn frame_ticks(&self) -> u64 {
        90_000 / u64::from(self.fps)
    }

    fn next_cc(&mut self, pid: u16) -> u8 {
        let cc = self.cc.entry(pid).or_insert(15);
        *cc = (*cc + 1) & 0x0F;
        *cc
    }

    fn pcr_pid(&self) -> u16 {
        if self.video { VIDEO_PID } else { AUDIO_PID }
    }

    /// Jumps the timeline by `ticks` and flags a discontinuity on the next PCR (an input
    /// switch as the stream task signals it).
    pub fn jump(&mut self, ticks: u64) {
        self.pts = (self.pts + ticks) & ((1 << 33) - 1);
        self.flag_discontinuity = true;
    }

    /// The packets of the next frame.
    pub fn next_frame(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.frame.is_multiple_of(u64::from(self.psi_every)) {
            let cc = self.next_cc(0);
            out.extend_from_slice(&pat_packet(1, PMT_PID, cc));
            let cc = self.next_cc(PMT_PID);
            let video = self.video.then_some(stream_type::H264);
            if self.subtitles {
                out.extend_from_slice(&pmt_packet_with(
                    1,
                    PMT_PID,
                    self.pcr_pid(),
                    video,
                    Some(AUDIO_PID),
                    subtitle_streams(),
                    cc,
                ));
            } else {
                out.extend_from_slice(&pmt_packet(
                    1,
                    PMT_PID,
                    self.pcr_pid(),
                    video,
                    Some(AUDIO_PID),
                    cc,
                ));
            }
        }
        let pts = self.pts;
        let keyframe = self.frame.is_multiple_of(u64::from(self.gop));
        if self.video {
            let nal = if keyframe { 0x65 } else { 0x41 };
            let mut es = Vec::new();
            let pairs: Vec<[u8; 2]> = (0..2).filter_map(|_| self.captions.pop_front()).collect();
            if !pairs.is_empty() {
                es.extend(gammity_ts::cea608::encode::h264_sei(&pairs));
            }
            es.extend_from_slice(&[0, 0, 0, 1, nal, 0x88]);
            if self.b_frames {
                // Decode index k in the GOP to display index: I0 P3 B1 B2 P6 B4 B5 ...
                let k = self.frame % u64::from(self.gop);
                let display = match k {
                    0 => 0,
                    _ => {
                        let (g, r) = ((k - 1) / 3, (k - 1) % 3);
                        3 * g + [3, 1, 2][r as usize]
                    }
                };
                let shown = (pts + (display + 1) * self.frame_ticks() - k * self.frame_ticks())
                    & ((1 << 33) - 1);
                self.pes_with_dts(&mut out, VIDEO_PID, 0xE0, shown, Some(pts), &es);
            } else {
                self.pes(&mut out, VIDEO_PID, 0xE0, pts, &es);
            }
            for _ in 1..self.video_packets {
                let cc = self.next_cc(VIDEO_PID);
                let mut p = [0xAAu8; TS_PACKET_SIZE];
                p[..4].copy_from_slice(&[0x47, (VIDEO_PID >> 8) as u8, VIDEO_PID as u8, 0x10 | cc]);
                out.extend_from_slice(&p);
            }
        }
        self.pes(&mut out, AUDIO_PID, 0xC0, pts, &[0xFF, 0xF1, 0x50, 0x80]);
        let frame = self.frame;
        let due: Vec<Vec<u8>> = self
            .teletext
            .iter()
            .filter(|(f, _)| *f == frame)
            .map(|(_, p)| p.clone())
            .collect();
        for pes in due {
            self.pes_packets(&mut out, TELETEXT_PID, &pes);
        }
        if self.subtitles && keyframe {
            // A minimal DVB subtitle PES (data_identifier 0x20, end of display set).
            let mut pes = vec![0, 0, 1, 0xBD, 0, 0, 0x80, 0x80, 5];
            pes.extend_from_slice(&encode_timestamp(0x2, pts));
            pes.extend_from_slice(&[0x20, 0x00, 0x0F, 0x80, 0x00, 0x01, 0x00, 0x00, 0xFF]);
            let len = (pes.len() - 6) as u16;
            pes[4..6].copy_from_slice(&len.to_be_bytes());
            self.pes_packets(&mut out, DVBSUB_PID, &pes);
        }
        self.pts = (self.pts + self.frame_ticks()) & ((1 << 33) - 1);
        self.frame += 1;
        out
    }

    /// `n` frames as one buffer.
    pub fn frames(&mut self, n: usize) -> Vec<u8> {
        (0..n).flat_map(|_| self.next_frame()).collect()
    }

    /// A complete PES packet on `pid`, split over packets (the last one padded with an
    /// adaptation field).
    pub fn pes_packets(&mut self, out: &mut Vec<u8>, pid: u16, pes: &[u8]) {
        for (i, chunk) in pes.chunks(TS_PACKET_SIZE - 4).enumerate() {
            let cc = self.next_cc(pid);
            let pusi = if i == 0 { 0x40 } else { 0 };
            let mut p = vec![0x47, pusi | (pid >> 8) as u8, pid as u8];
            if chunk.len() == TS_PACKET_SIZE - 4 {
                p.push(0x10 | cc);
            } else {
                p.push(0x30 | cc);
                let af_len = TS_PACKET_SIZE - 5 - chunk.len();
                p.push(af_len as u8);
                if af_len > 0 {
                    p.push(0);
                    p.extend(std::iter::repeat_n(0xFF, af_len - 1));
                }
            }
            p.extend_from_slice(chunk);
            assert_eq!(p.len(), TS_PACKET_SIZE);
            out.extend_from_slice(&p);
        }
    }

    /// One PES packet with a PTS; the PCR PID also carries a PCR (PTS - 0.5 s).
    fn pes(&mut self, out: &mut Vec<u8>, pid: u16, stream_id: u8, pts: u64, es: &[u8]) {
        self.pes_with_dts(out, pid, stream_id, pts, None, es);
    }

    /// [`Self::pes`] with a DTS as well (the PCR then follows the DTS).
    fn pes_with_dts(
        &mut self,
        out: &mut Vec<u8>,
        pid: u16,
        stream_id: u8,
        pts: u64,
        dts: Option<u64>,
        es: &[u8],
    ) {
        let cc = self.next_cc(pid);
        let mut p = vec![0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x30 | cc];
        let pcr = pid == self.pcr_pid();
        let mut af = vec![0u8];
        if pcr {
            let disc = if self.flag_discontinuity { 0x80 } else { 0 };
            self.flag_discontinuity = false;
            af[0] = 0x10 | disc;
            let base = dts.unwrap_or(pts).wrapping_sub(45_000) & ((1 << 33) - 1);
            af.extend_from_slice(&gammity_ts::Pcr::from_27mhz(base * 300).to_bytes());
        }
        let mut pes = match dts {
            None => {
                let mut h = vec![0, 0, 1, stream_id, 0, 0, 0x80, 0x80, 5];
                h.extend_from_slice(&encode_timestamp(0x2, pts));
                h
            }
            Some(dts) => {
                let mut h = vec![0, 0, 1, stream_id, 0, 0, 0x80, 0xC0, 10];
                h.extend_from_slice(&encode_timestamp(0x3, pts));
                h.extend_from_slice(&encode_timestamp(0x1, dts));
                h
            }
        };
        pes.extend_from_slice(es);
        let stuffing = TS_PACKET_SIZE - 4 - 1 - af.len() - pes.len();
        af.extend(std::iter::repeat_n(0xFF, stuffing));
        p.push(af.len() as u8);
        p.extend_from_slice(&af);
        p.extend_from_slice(&pes);
        assert_eq!(p.len(), TS_PACKET_SIZE);
        out.extend_from_slice(&p);
    }
}

/// Splits a buffer of packets into chunks of at most 7 packets, like the stream bus.
#[must_use]
pub fn chunks(data: &[u8]) -> Vec<Bytes> {
    let all = Bytes::copy_from_slice(data);
    (0..data.len())
        .step_by(7 * TS_PACKET_SIZE)
        .map(|at| all.slice(at..(at + 7 * TS_PACKET_SIZE).min(all.len())))
        .collect()
}

/// `data` (a TS file of `pass_90k` duration, PCR and PTS/DTS in the packet headers) played
/// `passes` times on one continuous timeline from `start_90k`: every pass is shifted (PCR,
/// PTS, DTS) and the continuity counters go on.
#[must_use]
pub fn looped(data: &[u8], passes: u64, pass_90k: u64, start_90k: u64) -> Vec<u8> {
    let mut cc: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for n in 0..passes {
        let shift = start_90k + n * pass_90k;
        let mut pass = data.to_vec();
        for p in pass.chunks_mut(188) {
            let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
            let afc = (p[3] >> 4) & 3;
            if afc & 1 != 0 && pid != 0x1FFF {
                let c = cc
                    .entry(pid)
                    .or_insert((p[3] & 0x0F).wrapping_sub(1) & 0x0F);
                *c = (*c + 1) & 0x0F;
                p[3] = (p[3] & 0xF0) | *c;
            }
            let mut at = 4;
            if afc & 2 != 0 {
                let len = p[4] as usize;
                if len > 0 && p[5] & 0x10 != 0 {
                    let base = (u64::from(p[6]) << 25)
                        | (u64::from(p[7]) << 17)
                        | (u64::from(p[8]) << 9)
                        | (u64::from(p[9]) << 1)
                        | u64::from(p[10] >> 7);
                    let b = (base + shift) & ((1 << 33) - 1);
                    p[6] = (b >> 25) as u8;
                    p[7] = (b >> 17) as u8;
                    p[8] = (b >> 9) as u8;
                    p[9] = (b >> 1) as u8;
                    p[10] = (p[10] & 0x7F) | (((b & 1) as u8) << 7);
                }
                at = 5 + len;
            }
            if p[1] & 0x40 != 0 && at + 14 <= 188 && p[at..at + 3] == [0, 0, 1] {
                let flags = p[at + 7] >> 6;
                let ts = |q: &[u8]| {
                    (u64::from(q[0] & 0x0E) << 29)
                        | (u64::from(q[1]) << 22)
                        | (u64::from(q[2] & 0xFE) << 14)
                        | (u64::from(q[3]) << 7)
                        | u64::from(q[4] >> 1)
                };
                if flags & 2 != 0 {
                    let o = at + 9;
                    let v = (ts(&p[o..o + 5]) + shift) & ((1 << 33) - 1);
                    let prefix = if flags == 3 { 0x3 } else { 0x2 };
                    p[o..o + 5].copy_from_slice(&encode_timestamp(prefix, v));
                }
                if flags == 3 {
                    let o = at + 14;
                    let v = (ts(&p[o..o + 5]) + shift) & ((1 << 33) - 1);
                    p[o..o + 5].copy_from_slice(&encode_timestamp(0x1, v));
                }
            }
        }
        out.extend(pass);
    }
    out
}
