//! `timeline`: a continuous output timeline across input switches
//! (`processing.timestamps: continuous`).
//!
//! Every input has its own clock, so without this stage PCR, PTS and DTS jump on every switch
//! and receivers, players and the HLS segmenter have to deal with a discontinuity. The stage
//! adds an offset to every PCR (27 MHz, wraps at 2^33 * 300) and every PTS/DTS (90 kHz, wraps
//! at 2^33) that passes. The offset is zero for the first input; on a switch it is chosen so
//! the new input continues where the old one stopped:
//!
//! - **PTS/DTS**: the first picture of the new input (the keyframe the switch spliced at, see
//!   [`crate::stream::splice`]) gets the DTS of the old input's last picture plus one frame
//!   duration (measured from the old input's DTS steps), and at least the old input's
//!   highest PTS plus one frame, so no picture is shown twice.
//! - **PCR**: the distance between the DTS and the PCR (the decoder buffer delay) of the old
//!   output is kept, so the PCR continues without a jump too. Only when the new input needs
//!   much more delay (the old one is less than three quarters of its own) is its own delay
//!   kept and the timestamps move on by the difference instead (a short hold of the last
//!   picture rather than a decoder buffer underflow).
//! - Without splice information (a hard cut, or a restart of the stream task) the offset is
//!   taken from the first timestamp of the new input.
//! - Right after a switch the first PCR is never allowed to go backwards.
//!
//! Audio: the old input's audio usually ends before its last picture (audio is muxed up to a
//! second behind the video), so the switch lets the new input's audio start up to 1.5 s before
//! the keyframe ([`crate::Pipeline::audio_lead`]) and this stage drops the new audio frames
//! (whole PES) until the first one that starts where the old audio ended. For inputs carrying
//! the same programme that makes the audio gapless across the switch. Audio the old input
//! sent before its own timeline jumped back (a looping file) trims nothing.
//!
//! SCTE-35 sections that start and end in one packet get their `pts_adjustment` shifted by
//! the same offset ([`gammity_ts::scte35::adjust_pts`]), so splice times stay right. Subtitle
//! and teletext cues are timed by their PES PTS, which moves with everything else.
//!
//! The **ledger** ([`StageCtx::timeline_ledger`]): whenever the PTS offset may have changed (a
//! switch, a new stage), the next picture of the clock stream is recorded as `(output PTS,
//! offset)`. From that picture on, source PTS = output PTS minus that offset. After a spliced
//! switch the recorded picture is the keyframe the switch spliced at, so the offset changes
//! exactly there; the playout buffer of an aligned stream reads the ledger in stream order.
//! The **PCR ledger** ([`StageCtx::timeline_pcr_ledger`]) does the same for the PCR offset:
//! `(output PCR, offset)` at the first PCR after a change (after a switch that is the first
//! PCR of the new input, with the offset it settled on), for the streams an aligned buffer keys
//! by their PCR (radio, channels passed on scrambled).
//!
//! **Joins** (aligned streams, [`SpliceInfo::join`]): a switch between two inputs on the same
//! timeline that the stream task joined at the same keyframe keeps the offsets as they are
//! (the new keyframe has the PTS the old input's next picture would have had) and trims the
//! new audio to where the old audio ended, as above; a packet join (the same transport, joined
//! at a PCR packet both carry) keeps the offsets and trims nothing, as every PES goes on where
//! the old input left it.
//!
//! A source discontinuity inside one input (a looping file) is passed on unchanged: the
//! offset stays, the source's own `discontinuity_indicator` tells receivers. With
//! `processing.timestamps: passthrough` this stage is not in the pipeline and `cc_fix` flags
//! every switch with a `discontinuity_indicator` instead.

use std::fmt;

use gammity_ts::packet::{TS_PACKET_SIZE, set_pcr};
use gammity_ts::pes::{encode_timestamp, stream_id};
use gammity_ts::{Pcr, Pmt, StreamKind, TsPacket};

use crate::batch::TsBatch;
use crate::stream::splice::{JoinKind, SpliceInfo, pcr_add, pcr_diff, pts_add, pts_diff};
use crate::stream::stages::plan;
use crate::stream::{PacketStage, StageCtx};

/// Frame duration assumed until one is measured (25 fps).
const DEFAULT_FRAME: u64 = 3600;
/// DTS steps above this (100 ms) are not frame durations.
const MAX_FRAME: u64 = 9000;
/// The clock stream going back more than this (90 kHz, 1 s) is a jump of the input's
/// timeline, not reordering.
const CLOCK_JUMP_BACK: i64 = 90_000;
/// A decoder buffer delay outside 0..=10 s is not believed.
const MAX_DELAY_27: i64 = 10 * 27_000_000;

/// The offsets in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Offsets {
    /// Added to PTS and DTS (90 kHz ticks, may be negative).
    pub pts: i64,
    /// Added to PCR (27 MHz ticks, may be negative).
    pub pcr: i64,
}

/// What the old output looked like at the moment of a switch (output time base).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OldTimeline {
    /// DTS (or PTS) of the last picture.
    pub last_dts: u64,
    /// Highest PTS of the clock stream sent.
    pub max_pts: Option<u64>,
    /// Frame duration, 90 kHz.
    pub frame: u64,
    /// DTS minus PCR at the last picture, 27 MHz.
    pub delay: Option<u64>,
}

/// The offsets that make the new input continue the old timeline (pure; see the module docs).
#[must_use]
pub fn splice_offsets(old: &OldTimeline, new: &SpliceInfo) -> Option<Offsets> {
    let dts = new.dts.or(new.pts)?;
    // The first picture follows the last one by one frame...
    let mut pts_off = pts_diff(old.last_dts, dts) + old.frame as i64;
    // ...and is not shown before the last one that was shown.
    if let (Some(max), Some(pts)) = (old.max_pts, new.pts) {
        let need = pts_diff(max, pts) + old.frame as i64;
        pts_off = pts_off.max(need);
    }
    let new_delay = new
        .pcr
        .map(|pcr| pcr_diff(dts * 300, pcr))
        .filter(|d| (0..=MAX_DELAY_27).contains(d));
    let old_delay = old
        .delay
        .map(|d| d as i64)
        .filter(|d| (0..=MAX_DELAY_27).contains(d));
    let pcr_off = match (new_delay, old_delay) {
        // The new input needs much more buffer than the old output has (less than three
        // quarters of its own delay would be left).
        (Some(new_d), Some(old_d)) if old_d * 4 < new_d * 3 => {
            // The new input needs more buffer: keep its delay, the pictures wait.
            pts_off += (new_d - old_d + 299) / 300;
            pts_off * 300
        }
        // Keep the old delay: the PCR runs on without a jump. When the new input's own delay
        // is a little longer, its pictures arrive that much closer to their decoding time,
        // which the decoder buffer absorbs.
        (Some(new_d), Some(old_d)) => pts_off * 300 + new_d - old_d,
        _ => pts_off * 300,
    };
    Some(Offsets {
        pts: pts_off,
        pcr: pcr_off,
    })
}

/// One audio stream of the output.
#[derive(Debug, Clone, Copy)]
struct AudioTrack {
    pid: u16,
    /// PTS of the last PES sent (output time base).
    last_pts: Option<u64>,
    /// PTS step between two PES (the duration of one).
    step: u64,
    /// `clock_epoch` of the stage when `last_pts` was sent.
    epoch: u64,
    /// After a switch: new PES that start before this are dropped.
    trim_until: Option<u64>,
    /// The PES being dropped.
    dropping: bool,
}

/// What is still open after a switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    /// Nothing.
    None,
    /// The offsets come from the first timestamp of the new input.
    FirstTimestamp,
    /// The offsets are set; the first PCR must not go backwards.
    FirstPcr,
}

/// The `timeline` stage. See the module docs.
pub struct Timeline {
    offsets: Offsets,
    pending: Pending,
    /// Generation of the plan the PIDs below were taken from.
    plan_generation: Option<u64>,
    /// The stream whose pictures define the timeline: the video, else the first audio.
    clock_pid: Option<u16>,
    /// SCTE-35 PIDs of the output.
    scte35_pids: Vec<u16>,
    /// Audio streams of the output.
    audio: Vec<AudioTrack>,
    /// Last DTS (or PTS) of the clock stream sent.
    last_dts: Option<u64>,
    /// Counts the times the clock stream of the input on air jumped back (a looping file
    /// starting over).
    clock_epoch: u64,
    max_pts: Option<u64>,
    frame: u64,
    /// Packets seen (position for the PCR estimate).
    position: u64,
    /// The last two PCRs sent: `(position, pcr)`.
    pcrs: [Option<(u64, u64)>; 2],
    /// DTS minus PCR at the last picture.
    delay: Option<u64>,
    /// The PTS offset may have changed since the last picture (a switch, or a new stage): the
    /// next picture of the clock stream goes into the ledger with the offset in force.
    ledger_due: bool,
    /// Ledger entries of the current batch, handed to the context at the end of it.
    ledger: Vec<(u64, i64)>,
    /// The PCR offset may have changed since the last PCR: the next PCR goes into the PCR
    /// ledger with the offset in force.
    pcr_ledger_due: bool,
    /// PCR ledger entries of the current batch.
    pcr_ledger: Vec<(u64, i64)>,
}

impl fmt::Debug for Timeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Timeline")
            .field("offsets", &self.offsets)
            .field("pending", &self.pending)
            .field("last_dts", &self.last_dts)
            .field("frame", &self.frame)
            .finish_non_exhaustive()
    }
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    /// Creates the stage (offsets zero).
    pub fn new() -> Self {
        Self {
            offsets: Offsets::default(),
            pending: Pending::None,
            plan_generation: None,
            clock_pid: None,
            scte35_pids: Vec::new(),
            audio: Vec::new(),
            last_dts: None,
            clock_epoch: 0,
            max_pts: None,
            frame: DEFAULT_FRAME,
            position: 0,
            pcrs: [None, None],
            delay: None,
            ledger_due: true,
            ledger: Vec::new(),
            pcr_ledger_due: true,
            pcr_ledger: Vec::new(),
        }
    }

    /// The offsets in force.
    pub fn offsets(&self) -> Offsets {
        self.offsets
    }

    fn update_plan(&mut self, ctx: &StageCtx) {
        let Some(plan) = plan(ctx) else { return };
        if self.plan_generation == Some(plan.generation) {
            return;
        }
        self.plan_generation = Some(plan.generation);
        let pmt: Option<&Pmt> = plan
            .output
            .as_ref()
            .map(|o| &o.pmt)
            .or_else(|| plan.input.as_ref().map(|i| &i.pmt));
        let Some(pmt) = pmt else { return };
        let first = |k: StreamKind| pmt.streams.iter().find(|s| s.kind() == k).map(|s| s.pid);
        self.clock_pid = first(StreamKind::Video).or_else(|| first(StreamKind::Audio));
        self.scte35_pids = pmt
            .streams
            .iter()
            .filter(|s| gammity_ts::scte35::is_scte35_stream(s))
            .map(|s| s.pid)
            .collect();
        let old = std::mem::take(&mut self.audio);
        self.audio = pmt
            .streams
            .iter()
            .filter(|s| s.kind() == StreamKind::Audio)
            .map(|s| {
                old.iter()
                    .find(|a| a.pid == s.pid)
                    .copied()
                    .unwrap_or(AudioTrack {
                        pid: s.pid,
                        last_pts: None,
                        step: 0,
                        epoch: 0,
                        trim_until: None,
                        dropping: false,
                    })
            })
            .collect();
    }

    /// Follows an audio packet; returns false when it is dropped (new audio from before the
    /// end of the old audio, after a switch). `pts`: its rebased PTS when it starts a PES.
    fn keep_audio(&mut self, k: usize, pusi: bool, pts: Option<u64>) -> bool {
        let epoch = self.clock_epoch;
        let a = &mut self.audio[k];
        if pusi {
            if let Some(until) = a.trim_until {
                // Any overlap would be audio the old input already played, and make the audio
                // timestamps go backwards.
                let early = pts.is_some_and(|p| pts_diff(p, until) < 0);
                a.dropping = early;
                if !early {
                    a.trim_until = None;
                }
            }
            if !a.dropping
                && let Some(p) = pts
            {
                if let Some(last) = a.last_pts {
                    let step = pts_diff(p, last);
                    if step > 0 && step <= 90_000 {
                        a.step = step as u64;
                    }
                }
                a.last_pts = Some(p);
                a.epoch = epoch;
            }
        }
        !a.dropping
    }

    /// The PCR (output time base) at the current position, extrapolated from the last two.
    fn pcr_now(&self) -> Option<u64> {
        let [Some(a), Some(b)] = self.pcrs else {
            return self.pcrs[1].map(|p| p.1);
        };
        let span = b.0.checked_sub(a.0).filter(|&s| s > 0)?;
        let ticks = pcr_diff(b.1, a.1);
        if !(0..=27_000_000).contains(&ticks) {
            return Some(b.1);
        }
        let rel = self.position.saturating_sub(b.0);
        let delta = ticks as i128 * rel as i128 / span as i128;
        Some(pcr_add(b.1, delta as i64))
    }

    fn rewrite_pcr(&mut self, p: &mut [u8; TS_PACKET_SIZE]) {
        let Some(pcr) = TsPacket::new(p).pcr() else {
            return;
        };
        let input = pcr.to_27mhz();
        if self.pending == Pending::FirstTimestamp {
            // A hard cut that starts with a PCR: continue from the last PCR sent.
            if let Some((_, last)) = self.pcrs[1] {
                let step = self.frame as i64 * 300;
                self.offsets.pcr = pcr_diff(pcr_add(last, step), input);
                self.offsets.pts = self.offsets.pcr.div_euclid(300);
            }
            self.pending = Pending::None;
        }
        let mut out = pcr_add(input, self.offsets.pcr);
        if self.pending == Pending::FirstPcr {
            self.pending = Pending::None;
            if let Some((_, last)) = self.pcrs[1]
                && pcr_diff(out, last) < 0
            {
                // Never backwards right after a switch.
                self.offsets.pcr += pcr_diff(last, out) + 1;
                out = pcr_add(input, self.offsets.pcr);
            }
        }
        if self.offsets.pcr != 0 {
            let _ = set_pcr(p, Pcr::from_27mhz(out));
        }
        if std::mem::take(&mut self.pcr_ledger_due) {
            // The offset is final here: a pending switch resolves at its first PCR.
            self.pcr_ledger.push((out, self.offsets.pcr));
        }
        self.pcrs = [self.pcrs[1], Some((self.position, out))];
    }

    /// Rebases the PTS/DTS of a PES start; returns its new PTS.
    fn rewrite_pes(&mut self, pid: u16, p: &mut [u8; TS_PACKET_SIZE]) -> Option<u64> {
        let packet = TsPacket::new(p);
        if !packet.pusi() {
            return None;
        }
        let payload = packet.payload()?;
        let start = TS_PACKET_SIZE - payload.len();
        let h = &payload[..payload.len().min(19)];
        if h.len() < 9 || h[..3] != [0, 0, 1] || !stream_id::has_optional_header(h[3]) {
            return None;
        }
        let flags = h[7] >> 6;
        let has_dts = match flags {
            0b10 => false,
            0b11 => true,
            _ => return None,
        };
        let need = if has_dts { 19 } else { 14 };
        if h.len() < need || usize::from(h[8]) < need - 9 {
            return None;
        }
        let read = |at: usize| -> u64 {
            let b = &h[at..at + 5];
            (u64::from(b[0] >> 1 & 0x07) << 30)
                | (u64::from(b[1]) << 22)
                | (u64::from(b[2] >> 1) << 15)
                | (u64::from(b[3]) << 7)
                | u64::from(b[4] >> 1)
        };
        let pts_in = read(9);
        let dts_in = has_dts.then(|| read(14));
        if self.pending == Pending::FirstTimestamp {
            if let Some(last) = self.last_dts {
                let first = dts_in.unwrap_or(pts_in);
                self.offsets.pts = pts_diff(last, first) + self.frame as i64;
                self.offsets.pcr = self.offsets.pts * 300;
            }
            self.pending = Pending::FirstPcr;
        }
        let pts = pts_add(pts_in, self.offsets.pts);
        let dts = dts_in.map(|d| pts_add(d, self.offsets.pts));
        if self.offsets.pts != 0 {
            let prefix = if has_dts { 3 } else { 2 };
            p[start + 9..start + 14].copy_from_slice(&encode_timestamp(prefix, pts));
            if let Some(d) = dts {
                p[start + 14..start + 19].copy_from_slice(&encode_timestamp(1, d));
            }
        }
        if Some(pid) != self.clock_pid {
            return Some(pts);
        }
        if std::mem::take(&mut self.ledger_due) {
            self.ledger.push((pts, self.offsets.pts));
        }
        let clock = dts.unwrap_or(pts);
        if let Some(last) = self.last_dts {
            let step = pts_diff(clock, last);
            if step > 0 && step <= MAX_FRAME as i64 {
                self.frame = step as u64;
            }
            if step < -CLOCK_JUMP_BACK {
                self.clock_epoch += 1;
            }
        }
        self.last_dts = Some(clock);
        self.max_pts = Some(match self.max_pts {
            Some(m) if pts_diff(m, pts) > 0 && pts_diff(m, pts) < 90_000 => m,
            _ => pts,
        });
        self.delay = self
            .pcr_now()
            .map(|pcr| pcr_diff(clock * 300, pcr))
            .filter(|d| (0..=MAX_DELAY_27).contains(d))
            .map(|d| d as u64);
        Some(pts)
    }

    fn adjust_scte35(&self, p: &mut [u8; TS_PACKET_SIZE]) {
        let packet = TsPacket::new(p);
        if !packet.pusi() {
            return;
        }
        let Some(payload) = packet.payload() else {
            return;
        };
        let start = TS_PACKET_SIZE - payload.len();
        let pointer = usize::from(payload[0]);
        let at = start + 1 + pointer;
        if at + 3 > TS_PACKET_SIZE {
            return;
        }
        let len = 3 + ((usize::from(p[at + 1] & 0x0F) << 8) | usize::from(p[at + 2]));
        if at + len > TS_PACKET_SIZE {
            // A section over several packets: left alone (rare for SCTE-35).
            tracing::debug!("SCTE-35 section spans packets; pts_adjustment not shifted");
            return;
        }
        let _ = gammity_ts::scte35::adjust_pts(&mut p[at..at + len], self.offsets.pts);
    }
}

impl PacketStage for Timeline {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        self.update_plan(ctx);
        let trimming = self
            .audio
            .iter()
            .any(|a| a.trim_until.is_some() || a.dropping);
        let mut keep: Vec<bool> = Vec::new();
        for p in batch.iter_mut() {
            self.position += 1;
            let packet = TsPacket::new(p);
            let (pid, pusi) = (packet.pid(), packet.pusi());
            self.rewrite_pcr(p);
            let pts = self.rewrite_pes(pid, p);
            if self.offsets.pts != 0 && self.scte35_pids.contains(&pid) {
                self.adjust_scte35(p);
            }
            let kept = match self.audio.iter().position(|a| a.pid == pid) {
                Some(k) => self.keep_audio(k, pusi, pts),
                None => true,
            };
            if trimming {
                keep.push(kept);
            }
        }
        if trimming && keep.contains(&false) {
            let mut k = 0;
            batch.retain(|_| {
                let kept = keep.get(k).copied().unwrap_or(true);
                k += 1;
                kept
            });
        }
        ctx.timeline_ledger.append(&mut self.ledger);
        ctx.timeline_pcr_ledger.append(&mut self.pcr_ledger);
    }

    fn trims_audio_on_switch(&self) -> bool {
        true
    }

    fn on_input_switch(&mut self, ctx: &mut StageCtx) {
        let Some(last_dts) = self.last_dts else {
            // Nothing was sent yet: the new input keeps its own clock.
            return;
        };
        let old = OldTimeline {
            last_dts,
            max_pts: self.max_pts,
            frame: self.frame,
            delay: self.delay,
        };
        self.ledger_due = true;
        self.pcr_ledger_due = true;
        let join = ctx.splice.as_ref().and_then(|s| s.join);
        if join == Some(JoinKind::Packet) {
            // The new input continues the old one packet for packet: same clock, every PES
            // goes on where the old input left it.
            for a in &mut self.audio {
                a.trim_until = None;
                a.dropping = false;
            }
            self.pending = Pending::None;
            tracing::debug!(?self.offsets, "timeline kept: the new input continues the old one");
            return;
        }
        for a in &mut self.audio {
            // Audio sent before the old input's timeline jumped back (a loop) is on the old
            // timeline: trimming up to it would drop seconds of the new input's audio.
            a.trim_until = a
                .last_pts
                .filter(|_| a.epoch == self.clock_epoch)
                .map(|p| pts_add(p, a.step as i64));
            a.dropping = false;
        }
        if join == Some(JoinKind::Keyframe) {
            // Same timeline, joined at the keyframe the old input stopped before: the offsets
            // stay, the audio is trimmed to where the old audio ended.
            self.pending = Pending::None;
            tracing::debug!(?self.offsets, "timeline kept: the new input joins the old one at a keyframe");
            return;
        }
        match ctx.splice.as_ref().and_then(|s| splice_offsets(&old, s)) {
            Some(offsets) => {
                self.offsets = offsets;
                self.pending = Pending::FirstPcr;
            }
            None => self.pending = Pending::FirstTimestamp,
        }
        tracing::debug!(?self.offsets, ?self.pending, "timeline rebased on input switch");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::splice::PTS_WRAP;
    use crate::stream::stages::{PidTable, ProgramPlan, PsiMode};
    use gammity_ts::pcr::PCR_WRAP;
    use gammity_ts::{PesHeader, PmtStream};
    use std::sync::Arc;
    use tokio::time::Instant;

    const VIDEO: u16 = 0x100;
    const AUDIO: u16 = 0x101;
    const SCTE: u16 = 0x1F0;

    fn ctx() -> StageCtx {
        ctx_with(false)
    }

    /// A context for a program of video, audio and SCTE-35, or of audio only.
    fn ctx_with(audio_only: bool) -> StageCtx {
        let mut c = StageCtx::new(Instant::now(), 0);
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: VIDEO,
            program_descriptors: Vec::new(),
            streams: vec![
                PmtStream {
                    stream_type: 0x1B,
                    pid: VIDEO,
                    descriptors: Vec::new(),
                },
                PmtStream {
                    stream_type: 0x0F,
                    pid: AUDIO,
                    descriptors: Vec::new(),
                },
                PmtStream {
                    stream_type: 0x86,
                    pid: SCTE,
                    descriptors: Vec::new(),
                },
            ],
        };
        let mut pmt = pmt;
        if audio_only {
            pmt.streams.retain(|st| st.pid == AUDIO);
            pmt.pcr_pid = AUDIO;
        }
        c.program = Some(Arc::new(ProgramPlan {
            generation: 1,
            mode: PsiMode::Passthrough,
            table: PidTable::identity(),
            input: Some(crate::stream::stages::InputProgram {
                transport_stream_id: 1,
                pmt_pid: 0x1000,
                pmt,
            }),
            output: None,
            pcr_pid: Some(VIDEO),
            input_service: None,
            ca_mode: crate::stream::stages::CaMode::Pass,
            ca: None,
            ca_pids: Vec::new(),
        }));
        c
    }

    /// A video PES start with PTS/DTS and optionally a PCR.
    fn video(pts: u64, dts: u64, pcr: Option<u64>) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = 0x40 | (VIDEO >> 8) as u8;
        p[2] = VIDEO as u8;
        let mut at = 4;
        match pcr {
            Some(pcr) => {
                p[3] = 0x30;
                p[4] = 7;
                p[5] = 0x10;
                p[6..12].copy_from_slice(&Pcr::from_27mhz(pcr).to_bytes());
                at = 12;
            }
            None => p[3] = 0x10,
        }
        let mut h = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0xC0, 10];
        h.extend_from_slice(&encode_timestamp(3, pts));
        h.extend_from_slice(&encode_timestamp(1, dts));
        p[at..at + h.len()].copy_from_slice(&h);
        p
    }

    fn audio(pts: u64) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = 0x40 | (AUDIO >> 8) as u8;
        p[2] = AUDIO as u8;
        p[3] = 0x10;
        let mut h = vec![0, 0, 1, 0xC0, 0, 0, 0x80, 0x80, 5];
        h.extend_from_slice(&encode_timestamp(2, pts));
        p[4..4 + h.len()].copy_from_slice(&h);
        p
    }

    fn run(stage: &mut Timeline, ctx: &mut StageCtx, pkts: &[[u8; 188]]) -> Vec<[u8; 188]> {
        let mut b = TsBatch::new();
        for p in pkts {
            b.extend_from_packets(p).expect("aligned");
        }
        stage.process(&mut b, ctx);
        b.iter().copied().collect()
    }

    fn times(p: &[u8; 188]) -> (Option<u64>, Option<u64>, Option<u64>) {
        let t = TsPacket::new(p);
        let h = t.payload().and_then(|pl| PesHeader::parse(pl).ok());
        (
            h.and_then(|h| h.pts),
            h.and_then(|h| h.dts),
            t.pcr().map(|p| p.to_27mhz()),
        )
    }

    #[test]
    fn splice_offsets_continue_dts_and_pcr() {
        // Old: last DTS 900_000, PTS up to 907_200, 40 ms frames, 500 ms buffer delay.
        let old = OldTimeline {
            last_dts: 900_000,
            max_pts: Some(907_200),
            frame: 3600,
            delay: Some(500 * 27_000),
        };
        // New: keyframe PTS 50_000 / DTS 46_400, its PCR 300 ms before the DTS.
        let new = SpliceInfo {
            pts: Some(50_000),
            dts: Some(46_400),
            pcr: Some(46_400 * 300 - 300 * 27_000),
            aligned: true,
            join: None,
        };
        let off = splice_offsets(&old, &new).expect("offsets");
        // DTS' = 903_600; PTS' = 907_200 would repeat the last shown picture: one more frame.
        assert_eq!(pts_add(50_000, off.pts), 907_200 + 3600);
        let dts_out = pts_add(46_400, off.pts);
        // The old buffer delay (500 ms) is kept: PCR' = DTS' - 500 ms.
        let pcr_out = pcr_add(46_400 * 300 - 300 * 27_000, off.pcr);
        assert_eq!(pcr_diff(dts_out * 300, pcr_out), 500 * 27_000);
    }

    #[test]
    fn a_longer_new_delay_moves_the_pictures_on() {
        let old = OldTimeline {
            last_dts: 900_000,
            max_pts: None,
            frame: 3600,
            delay: Some(200 * 27_000),
        };
        let new = SpliceInfo {
            pts: Some(100_000),
            dts: Some(100_000),
            pcr: Some(100_000 * 300 - 700 * 27_000),
            aligned: true,
            join: None,
        };
        let off = splice_offsets(&old, &new).expect("offsets");
        // 500 ms more delay: the DTS moves on by 45_000 ticks beyond one frame.
        assert_eq!(pts_add(100_000, off.pts), 900_000 + 3600 + 45_000);
        let dts_out = pts_add(100_000, off.pts);
        let pcr_out = pcr_add(100_000 * 300 - 700 * 27_000, off.pcr);
        assert_eq!(pcr_diff(dts_out * 300, pcr_out), 700 * 27_000);
        // The PCR still continues: old PCR at the last picture was 900_000*300 - 200 ms.
        let old_pcr = 900_000 * 300 - 200 * 27_000;
        let step = pcr_diff(pcr_out, old_pcr);
        assert_eq!(step, 3600 * 300);
    }

    #[test]
    fn a_slightly_longer_new_delay_keeps_the_timeline() {
        let old = OldTimeline {
            last_dts: 900_000,
            max_pts: None,
            frame: 3600,
            delay: Some(600 * 27_000),
        };
        let new = SpliceInfo {
            pts: Some(100_000),
            dts: Some(100_000),
            pcr: Some(100_000 * 300 - 680 * 27_000),
            aligned: true,
            join: None,
        };
        let off = splice_offsets(&old, &new).expect("offsets");
        assert_eq!(pts_add(100_000, off.pts), 903_600, "one frame on");
        let pcr_out = pcr_add(100_000 * 300 - 680 * 27_000, off.pcr);
        assert_eq!(
            pcr_diff(903_600 * 300, pcr_out),
            600 * 27_000,
            "old delay kept"
        );
    }

    #[test]
    fn splice_offsets_wrap_at_33_bits() {
        let old = OldTimeline {
            last_dts: PTS_WRAP - 1800,
            max_pts: None,
            frame: 3600,
            delay: None,
        };
        let new = SpliceInfo {
            pts: Some(PTS_WRAP - 10),
            dts: Some(PTS_WRAP - 10),
            pcr: None,
            aligned: true,
            join: None,
        };
        let off = splice_offsets(&old, &new).expect("offsets");
        assert_eq!(pts_add(PTS_WRAP - 10, off.pts), 1800);
        assert_eq!(pcr_add((PTS_WRAP - 10) * 300, off.pcr), 1800 * 300);
        assert!(pcr_add((PTS_WRAP - 10) * 300, off.pcr) < PCR_WRAP);
    }

    #[test]
    fn the_stage_rebases_pes_pcr_and_scte35_after_a_switch() {
        let mut s = Timeline::new();
        let mut c = ctx();
        // Old input: two pictures 40 ms apart, PCR 500 ms behind the DTS.
        run(
            &mut s,
            &mut c,
            &[
                video(
                    907_200,
                    900_000 - 3600,
                    Some((900_000 - 3600) * 300 - 13_500_000),
                ),
                video(910_800, 900_000, Some(900_000 * 300 - 13_500_000)),
            ],
        );
        assert_eq!(s.offsets(), Offsets::default());
        // Switch to an input whose clock is near the wrap.
        let kf_dts = PTS_WRAP - 3600;
        c.splice = Some(SpliceInfo {
            pts: Some(kf_dts + 7200),
            dts: Some(kf_dts),
            pcr: Some(kf_dts * 300 - 13_500_000),
            aligned: true,
            join: None,
        });
        s.on_input_switch(&mut c);
        c.splice = None;
        let mut section = gammity_ts::scte35::SpliceInfoSection::new(
            gammity_ts::scte35::SpliceCommand::TimeSignal(Some(1000)),
        )
        .to_bytes()
        .expect("section");
        let mut scte = [0xFFu8; 188];
        scte[..5].copy_from_slice(&[0x47, 0x40 | (SCTE >> 8) as u8, SCTE as u8, 0x10, 0]);
        scte[5..5 + section.len()].copy_from_slice(&section);
        let out = run(
            &mut s,
            &mut c,
            &[
                audio(kf_dts + 7200),
                video(kf_dts + 7200, kf_dts, Some(kf_dts * 300 - 13_500_000)),
                scte,
            ],
        );
        let (pts, dts, pcr) = times(&out[1]);
        // The old input reorders three frames, the new one two: the keyframe is shown one
        // frame after the last shown picture, so its DTS is two frames after the last DTS.
        assert_eq!(pts, Some(910_800 + 3600), "after the last shown picture");
        assert_eq!(dts, Some(907_200));
        assert_eq!(
            pcr_diff(907_200 * 300, pcr.expect("pcr")),
            13_500_000,
            "the buffer delay continues"
        );
        assert_eq!(times(&out[0]).0, pts, "audio moves with the video");
        // The cue's pts_adjustment moved by the PTS offset.
        let len = section.len();
        section.copy_from_slice(&out[2][5..5 + len]);
        let cue = gammity_ts::scte35::SpliceInfoSection::parse(&section).expect("valid CRC");
        assert_eq!(cue.pts_adjustment, pts_add(0, s.offsets().pts));
    }

    #[test]
    fn the_ledger_records_the_offset_at_the_spliced_keyframe() {
        let mut s = Timeline::new();
        let mut c = ctx();
        // The first picture of a new stage is recorded with offset zero.
        let before = [
            video(907_200, 900_000 - 3600, Some(800_000 * 300)),
            video(910_800, 900_000, Some(803_600 * 300)),
        ];
        run(&mut s, &mut c, &before);
        assert_eq!(c.timeline_ledger, vec![(907_200, 0)]);
        c.timeline_ledger.clear();
        // A spliced switch: the audio that leads the keyframe is not the clock stream, the
        // keyframe is, and it carries the new offset; the pictures after it add nothing.
        let kf_dts = 5_000_000;
        c.splice = Some(SpliceInfo {
            pts: Some(kf_dts + 7200),
            dts: Some(kf_dts),
            pcr: Some(kf_dts * 300 - 13_500_000),
            aligned: true,
            join: None,
        });
        s.on_input_switch(&mut c);
        c.splice = None;
        let out = run(
            &mut s,
            &mut c,
            &[
                audio(kf_dts + 3600),
                video(kf_dts + 7200, kf_dts, Some(kf_dts * 300 - 13_500_000)),
                video(kf_dts + 10_800, kf_dts + 3600, None),
            ],
        );
        let keyframe_out = times(&out[1]).0.expect("pts");
        let offset = s.offsets().pts;
        assert_eq!(c.timeline_ledger, vec![(keyframe_out, offset)]);
        // Source PTS = output PTS - offset, for the keyframe and what follows it.
        assert_eq!(pts_add(keyframe_out, -offset), kf_dts + 7200);
        assert_eq!(
            pts_add(times(&out[2]).0.expect("pts"), -offset),
            kf_dts + 10_800
        );
        // A hard cut records the offset found from the first timestamp.
        c.timeline_ledger.clear();
        s.on_input_switch(&mut c);
        let out = run(&mut s, &mut c, &[video(42_000, 38_400, None)]);
        let out_pts = times(&out[0]).0.expect("pts");
        assert_eq!(c.timeline_ledger, vec![(out_pts, s.offsets().pts)]);
        assert_eq!(pts_add(out_pts, -s.offsets().pts), 42_000);
    }

    #[test]
    fn the_pcr_ledger_records_the_pcr_offset_at_the_first_pcr_after_a_switch() {
        let mut s = Timeline::new();
        let mut c = ctx();
        run(
            &mut s,
            &mut c,
            &[
                video(907_200, 900_000 - 3600, Some(800_000 * 300)),
                video(910_800, 900_000, Some(803_600 * 300)),
            ],
        );
        // The first PCR of a new stage, with offset zero.
        assert_eq!(c.timeline_pcr_ledger, vec![(800_000 * 300, 0)]);
        c.timeline_pcr_ledger.clear();
        // A spliced switch whose new input needs a longer decoder delay: the PCR offset is not
        // the PTS offset times 300, and the first PCR of the new input carries it.
        let kf_dts = 5_000_000;
        let pcr_in = kf_dts * 300 - 13_500_000 - 1234;
        c.splice = Some(SpliceInfo {
            pts: Some(kf_dts + 7200),
            dts: Some(kf_dts),
            pcr: Some(pcr_in),
            aligned: true,
            join: None,
        });
        s.on_input_switch(&mut c);
        c.splice = None;
        let out = run(
            &mut s,
            &mut c,
            &[
                audio(kf_dts + 3600),
                video(kf_dts + 7200, kf_dts, Some(pcr_in)),
                video(kf_dts + 10_800, kf_dts + 3600, Some(pcr_in + 3600 * 300)),
            ],
        );
        let pcr_out = times(&out[1]).2.expect("pcr");
        let offset = s.offsets().pcr;
        assert_ne!(offset, s.offsets().pts * 300);
        assert_eq!(c.timeline_pcr_ledger, vec![(pcr_out, offset)]);
        // Source PCR = output PCR - offset, for that PCR and the ones after it.
        assert_eq!(pcr_add(pcr_out, -offset), pcr_in);
        assert_eq!(
            pcr_add(times(&out[2]).2.expect("pcr"), -offset),
            pcr_in + 3600 * 300
        );
    }

    #[test]
    fn a_hard_cut_continues_from_the_first_timestamp() {
        let mut s = Timeline::new();
        let mut c = ctx();
        run(
            &mut s,
            &mut c,
            &[video(3600, 0, Some(0)), video(7200, 3600, Some(3600 * 300))],
        );
        s.on_input_switch(&mut c);
        let out = run(
            &mut s,
            &mut c,
            &[audio(500_000), video(500_000, 500_000, None)],
        );
        assert_eq!(times(&out[0]).0, Some(7200));
        assert_eq!(times(&out[1]).1, Some(7200));
        // A later PCR that would go backwards is moved forward.
        let out = run(&mut s, &mut c, &[video(503_600, 503_600, Some(1))]);
        let pcr = times(&out[0]).2.expect("pcr");
        assert!(pcr_diff(pcr, 3600 * 300) > 0);
    }

    #[test]
    fn new_audio_continues_where_the_old_audio_ended() {
        let mut s = Timeline::new();
        let mut c = ctx();
        // Old input: the last picture has DTS 900_000, but its audio ended at 846_000 + 1920
        // (muxed behind the video).
        run(
            &mut s,
            &mut c,
            &[
                audio(844_080),
                video(903_600, 896_400, None),
                audio(846_000),
                video(907_200, 900_000, None),
            ],
        );
        // New input: the keyframe is shown after the old input's last picture (PTS 910_800),
        // so the offset is 407_200.
        c.splice = Some(SpliceInfo {
            pts: Some(503_600),
            dts: Some(500_000),
            pcr: None,
            aligned: true,
            join: None,
        });
        s.on_input_switch(&mut c);
        c.splice = None;
        let out = run(
            &mut s,
            &mut c,
            &[
                audio(438_560),
                audio(440_480),
                audio(442_400),
                video(503_600, 500_000, None),
                audio(444_320),
            ],
        );
        let audio_pts: Vec<u64> = out
            .iter()
            .filter(|p| TsPacket::new(p).pid() == AUDIO)
            .filter_map(|p| times(p).0)
            .collect();
        // 845_760 and 847_680 would repeat audio the old input played (it ends at 847_920).
        assert_eq!(audio_pts, vec![849_600, 851_520]);
    }

    #[test]
    fn audio_only_input_that_looped_still_trims_its_own_audio() {
        let mut s = Timeline::new();
        // An audio-only program: the audio is the clock.
        let mut c = ctx_with(true);
        // The old input loops: its audio goes back 5 s and goes on.
        run(
            &mut s,
            &mut c,
            &[
                audio(898_000),
                audio(899_920),
                audio(450_000),
                audio(451_920),
            ],
        );
        c.splice = Some(SpliceInfo {
            pts: Some(100_000),
            dts: None,
            pcr: None,
            aligned: true,
            join: None,
        });
        s.on_input_switch(&mut c);
        c.splice = None;
        // The new input starts one frame after the old audio (offset 353_840); its frame
        // before that would repeat the old input's last frame and is trimmed.
        let out = run(
            &mut s,
            &mut c,
            &[audio(98_080), audio(100_000), audio(101_920)],
        );
        let pts: Vec<u64> = out.iter().filter_map(|p| times(p).0).collect();
        assert_eq!(pts, vec![453_840, 455_760]);
    }

    #[test]
    fn audio_from_before_a_loop_of_the_old_input_trims_nothing() {
        let mut s = Timeline::new();
        let mut c = ctx();
        // Old input: a looping file. Its last audio frame went out before the loop (PTS about
        // 10 s); after the loop only pictures (PTS about 5 s) went out before the switch.
        run(
            &mut s,
            &mut c,
            &[
                video(903_600, 896_400, None),
                audio(898_000),
                video(907_200, 900_000, None),
                video(453_600, 446_400, None),
                video(457_200, 450_000, None),
            ],
        );
        c.splice = Some(SpliceInfo {
            pts: Some(103_600),
            dts: Some(100_000),
            pcr: None,
            aligned: true,
            join: None,
        });
        s.on_input_switch(&mut c);
        c.splice = None;
        // The new input's keyframe is shown right after the old input's last shown picture
        // (PTS 457_200), so its DTS is 457_200; its audio starts with it.
        let out = run(
            &mut s,
            &mut c,
            &[
                audio(103_600),
                video(103_600, 100_000, None),
                audio(105_520),
            ],
        );
        let picture = out
            .iter()
            .find(|p| TsPacket::new(p).pid() == VIDEO)
            .expect("the keyframe");
        assert_eq!(times(picture).1, Some(457_200));
        let audio_pts: Vec<u64> = out
            .iter()
            .filter(|p| TsPacket::new(p).pid() == AUDIO)
            .filter_map(|p| times(p).0)
            .collect();
        // Trimmed up to the audio of the old pass (898_000), seconds of new audio were lost.
        assert_eq!(audio_pts.len(), 2, "{audio_pts:?}");
    }
}
