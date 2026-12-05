//! Seamless input switching: warming up the target, readiness and the keyframe splice.
//!
//! A switch is "make before break". When the failover controller picks another input, the
//! stream task subscribes to that input early (a *preroll*) and keeps what arrives in a
//! [`SpliceBuffer`] while the old input stays on air. The buffer finds the random access
//! points of the target (IDR/IRAP/I pictures through [`KeyframeScanner`], or the PES starts of
//! the first audio stream when there is no video) and only keeps data from about one second
//! before the newest of them, so its size stays around one GOP.
//!
//! The target is *ready* ([`SpliceBuffer::ready`]) when its PAT/PMT are known, data has been
//! flowing for the settle time and it delivered a random access point. The cut is then made at
//! such a point; [`SpliceBuffer::splice`] returns the packets from there plus a [`SpliceGate`]
//! that keeps filtering the live packets until every elementary stream started cleanly:
//!
//! - video starts at the random access point itself; leading pictures of an open GOP (PES
//!   with a PTS before the keyframe's) are dropped, a PCR they carry is kept in an
//!   adaptation-field-only packet;
//! - audio starts at the first PES whose PTS is at or after the keyframe's PTS, so no audio
//!   from before the cut reaches the output (it may come before the keyframe in the mux);
//! - subtitles, teletext and other elementary streams start at their next PES start after the
//!   cut; PSI and other PIDs pass from the cut on.
//!
//! The functions here are pure (no I/O, no clock reads); the stream task drives them.

use std::collections::VecDeque;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::pcr::PCR_WRAP;
use gammity_ts::{FrameInfo, KeyframeScanner, PesHeader, StreamKind, TsPacket, VideoCodec};
use tokio::time::Instant;

use crate::analyzer::PsiSnapshot;
use crate::chunk::TsChunk;

/// PTS/DTS values wrap at 2^33.
pub(crate) const PTS_WRAP: u64 = 1 << 33;
/// Mask of a 33-bit timestamp.
pub(crate) const PTS_MASK: u64 = PTS_WRAP - 1;

/// Data kept before the newest random access point, so audio that is muxed ahead of the video
/// can still start at the keyframe's PTS.
const AUDIO_MARGIN: Duration = Duration::from_secs(1);
/// An audio frame muxed before the cut starts the new input's audio only if it is at most this
/// long (90 kHz, 1 s) after the cut's picture; one further after it belongs to another timeline
/// (a loop in the input). Frames from the cut on are not limited.
const AUDIO_START_LIMIT: i64 = 90_000;
/// A video picture shown at most this many frame durations before the highest held picture
/// belongs to the held group (reordering with B-pictures); one further back means the
/// timeline jumped back. Clamped to [`HOLD_REORDER_MIN`]..=[`HOLD_REORDER_MAX`].
const HOLD_REORDER_FRAMES: u64 = 16;
/// Bounds of the reorder window (90 kHz: 0.5 s and 2 s).
const HOLD_REORDER_MIN: u64 = 45_000;
const HOLD_REORDER_MAX: u64 = 180_000;
/// Frame duration assumed until one is measured (90 kHz, 25 fps).
const HOLD_DEFAULT_FRAME: u64 = 3600;
/// DTS steps above this (90 kHz, 100 ms) are not frame durations.
const HOLD_MAX_FRAME: i64 = 9000;
/// Upper bound of a splice buffer (a target that never delivers a random access point).
const MAX_BUFFER_BYTES: usize = 24 << 20;
/// Random access points kept per buffer.
const MAX_POINTS: usize = 64;
/// PCR samples kept per buffer (for the PCR at the cut).
const MAX_PCR_SAMPLES: usize = 64;
/// Grid packets kept per buffer (two a second: a minute).
const MAX_GRID_POINTS: usize = 120;
/// The grid of a [`JoinKind::Packet`] join: the first PCR packet at or after every half second
/// of PCR time (27 MHz).
const GRID_TICKS: u64 = 13_500_000;
/// The target counts as flowing while its last chunk is at most this old.
const FLOWING: Duration = Duration::from_secs(1);
/// After this many packets past the cut the gate passes everything, also streams that never
/// started cleanly (about 10 s at 15 Mbit/s).
const GATE_LIMIT_PACKETS: u64 = 100_000;

/// `a - b` on the 33-bit timestamp circle, as a signed value.
pub(crate) fn pts_diff(a: u64, b: u64) -> i64 {
    let d = a.wrapping_sub(b) & PTS_MASK;
    if d >= PTS_WRAP / 2 {
        d as i64 - PTS_WRAP as i64
    } else {
        d as i64
    }
}

/// `a + d` on the 33-bit timestamp circle.
pub(crate) fn pts_add(a: u64, d: i64) -> u64 {
    (a as i64).wrapping_add(d).rem_euclid(PTS_WRAP as i64) as u64
}

/// Whether `a` is at or after `b` on the 33-bit timestamp circle.
pub(crate) fn pts_at_or_after(a: u64, b: u64) -> bool {
    pts_diff(a, b) >= 0
}

/// `a - b` on the PCR circle (27 MHz, wraps at 2^33 * 300), as a signed value.
pub(crate) fn pcr_diff(a: u64, b: u64) -> i64 {
    let d = (a + PCR_WRAP - b % PCR_WRAP) % PCR_WRAP;
    if d >= PCR_WRAP / 2 {
        d as i64 - PCR_WRAP as i64
    } else {
        d as i64
    }
}

/// `a + d` on the PCR circle.
pub(crate) fn pcr_add(a: u64, d: i64) -> u64 {
    (a as i64).wrapping_add(d).rem_euclid(PCR_WRAP as i64) as u64
}

/// The elementary streams of the selected program of an input, as far as the splice needs
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EsPlan {
    /// The first video stream.
    pub video: Option<u16>,
    /// Its codec, when the keyframe scanner understands it.
    pub codec: Option<VideoCodec>,
    /// Audio streams.
    pub audio: Vec<u16>,
    /// Subtitles, teletext and other elementary streams (start at their next PES start).
    pub other: Vec<u16>,
    /// The PCR PID.
    pub pcr_pid: Option<u16>,
}

impl EsPlan {
    /// The plan of program `pnr` (or the first program of the PAT), once its PMT is known.
    pub(crate) fn from_psi(psi: &PsiSnapshot, pnr: Option<u16>) -> Option<Self> {
        let pat = psi.pat.as_ref()?;
        let number = match pnr {
            Some(n) => n,
            None => {
                pat.entries
                    .iter()
                    .find(|e| e.program_number != 0)?
                    .program_number
            }
        };
        let pmt = &psi.pmt(number)?.pmt;
        let mut plan = Self {
            video: None,
            codec: None,
            audio: Vec::new(),
            other: Vec::new(),
            pcr_pid: (pmt.pcr_pid != 0x1FFF).then_some(pmt.pcr_pid),
        };
        for s in &pmt.streams {
            match s.kind() {
                StreamKind::Video if plan.video.is_none() => {
                    plan.video = Some(s.pid);
                    plan.codec = VideoCodec::from_codec(s.codec());
                }
                StreamKind::Audio => plan.audio.push(s.pid),
                _ => plan.other.push(s.pid),
            }
        }
        Some(plan)
    }

    /// The PID whose PES starts are the cut points: the video, else the first audio stream.
    fn clock_pid(&self) -> Option<u16> {
        self.video.or_else(|| self.audio.first().copied())
    }

    /// Whether the cut must wait for a keyframe (video the scanner understands).
    fn needs_keyframe(&self) -> bool {
        self.video.is_some() && self.codec.is_some()
    }
}

/// A place the output can switch to: a random access point of the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CutPoint {
    /// Index of the packet that starts the PES (counting every packet of the preroll).
    pub index: u64,
    /// PTS of the PES.
    pub pts: Option<u64>,
    /// DTS of the PES.
    pub dts: Option<u64>,
    /// The picture is a keyframe (always true for an audio cut point).
    pub keyframe: bool,
    /// When the chunk that carried the PES start was buffered.
    pub at: Instant,
}

/// How a switch between two inputs on the same timeline joins their content (aligned streams,
/// see [`JoinWatch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    /// The old input ended right before a keyframe and the new one starts at the same keyframe
    /// (same PTS): the timestamps go on unchanged; the new audio is trimmed to where the old
    /// audio ended.
    Keyframe,
    /// The new input continues the old one packet for packet from a PCR packet both carry
    /// (the same transport): nothing is changed, trimmed or gated.
    Packet,
}

/// What the timestamp stage needs to know about a keyframe splice (see
/// [`crate::StageCtx::splice`]). Values are in the time base of the new input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpliceInfo {
    /// PTS of the first picture (or audio frame) of the new input.
    pub pts: Option<u64>,
    /// Its DTS.
    pub dts: Option<u64>,
    /// The PCR of the new input at that picture (27 MHz), estimated from the PCRs around it.
    pub pcr: Option<u64>,
    /// The cut is at a random access point.
    pub aligned: bool,
    /// The new input joins the content of the old one exactly (same timeline): the offsets
    /// stay as they are.
    pub join: Option<JoinKind>,
}

/// The data of a target input that arrived before the cut; see the module docs.
#[derive(Debug)]
pub(crate) struct SpliceBuffer {
    plan: EsPlan,
    /// The buffered chunks and when each was buffered.
    chunks: VecDeque<(TsChunk, Instant)>,
    /// Index of the first packet in `chunks`.
    base: u64,
    /// Index of the packet after the last one in `chunks`.
    end: u64,
    bytes: usize,
    scanner: Option<KeyframeScanner>,
    /// The PES of the clock PID being scanned: its start point and the scanner's packet index.
    pes: Option<(CutPoint, u64)>,
    points: VecDeque<CutPoint>,
    /// `(index, pcr)` of the latest PCRs on the PCR PID.
    pcrs: VecDeque<(u64, u64)>,
    /// `(index, pcr)` of the grid packets (see [`is_grid_packet`]).
    grid: VecDeque<(u64, u64)>,
    /// The last PCR on the PCR PID.
    last_pcr: Option<u64>,
    /// Data from this packet on is kept (up to [`MAX_BUFFER_BYTES`]): the target of a join
    /// that leads the input on air, until the old input reaches the join point.
    hold_from: Option<u64>,
    first_data: Option<Instant>,
    last_data: Option<Instant>,
}

/// Clear video without a keyframe in this much buffered PCR grid (10 s, 27 MHz) is joined at
/// the grid instead: its keyframes are not found (scrambled, or a stream the scanner does not
/// understand).
const NO_KEYFRAME_TICKS: i64 = 10 * 27_000_000;

/// Whether a PCR packet with `pcr` is a grid packet, `last` being the PCR before it on its PID:
/// the first PCR at or after a multiple of half a second. Two inputs that carry the same
/// transport have the same grid.
pub(crate) fn is_grid_packet(last: Option<u64>, pcr: u64) -> bool {
    last.is_some_and(|l| l / GRID_TICKS != pcr / GRID_TICKS)
}

impl SpliceBuffer {
    /// An empty buffer for an input with the elementary streams of `plan`.
    pub(crate) fn new(plan: EsPlan) -> Self {
        let scanner = plan.video.and(plan.codec).map(KeyframeScanner::new);
        Self {
            plan,
            chunks: VecDeque::new(),
            base: 0,
            end: 0,
            bytes: 0,
            scanner,
            pes: None,
            points: VecDeque::new(),
            pcrs: VecDeque::new(),
            grid: VecDeque::new(),
            last_pcr: None,
            hold_from: None,
            first_data: None,
            last_data: None,
        }
    }

    /// The plan the buffer was made for.
    pub(crate) fn plan(&self) -> &EsPlan {
        &self.plan
    }

    /// Index of the packet after the last buffered one (where the live data continues).
    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    /// Bytes held.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Appends a chunk of the target that arrived at `now`.
    pub(crate) fn push(&mut self, chunk: TsChunk, now: Instant) {
        self.first_data.get_or_insert(now);
        self.last_data = Some(now);
        let clock = self.plan.clock_pid();
        for (k, raw) in chunk.packets().enumerate() {
            let index = self.end + k as u64;
            let p = TsPacket::new(raw);
            let pid = p.pid();
            if Some(pid) == self.plan.pcr_pid
                && let Some(pcr) = p.pcr()
            {
                if self.pcrs.len() == MAX_PCR_SAMPLES {
                    self.pcrs.pop_front();
                }
                let pcr = pcr.to_27mhz();
                self.pcrs.push_back((index, pcr));
                if is_grid_packet(self.last_pcr.replace(pcr), pcr) {
                    if self.grid.len() == MAX_GRID_POINTS {
                        self.grid.pop_front();
                    }
                    self.grid.push_back((index, pcr));
                }
            }
            if Some(pid) != clock {
                continue;
            }
            if p.pusi() {
                let header = p.payload().and_then(|pl| PesHeader::parse(pl).ok());
                let point = CutPoint {
                    index,
                    pts: header.and_then(|h| h.pts),
                    dts: header.and_then(|h| h.dts),
                    keyframe: false,
                    at: now,
                };
                match &self.scanner {
                    Some(scanner) => self.pes = Some((point, scanner.packets())),
                    // Audio cut points (no video), or video the scanner does not understand
                    // (cut at a PES start, not aligned).
                    None => self.add_point(CutPoint {
                        keyframe: self.plan.video.is_none(),
                        ..point
                    }),
                }
            }
            if let Some(scanner) = &mut self.scanner
                && let Some(frame) = scanner.push(&p)
                && frame.is_random_access_point()
                && let Some((point, at)) = self.pes
                && frame.pes_start_packet == at
            {
                self.add_point(CutPoint {
                    keyframe: true,
                    ..point
                });
            }
        }
        self.end += chunk.packet_count() as u64;
        self.bytes += chunk.len();
        self.chunks.push_back((chunk, now));
        self.trim();
    }

    fn add_point(&mut self, point: CutPoint) {
        if self.points.len() == MAX_POINTS {
            self.points.pop_front();
        }
        self.points.push_back(point);
    }

    /// Drops data that is no longer needed: everything more than [`AUDIO_MARGIN`] before the
    /// newest random access point, and the oldest data beyond [`MAX_BUFFER_BYTES`].
    fn trim(&mut self) {
        let newest = self.points.iter().rev().find(|p| p.keyframe).copied();
        while self.chunks.len() > 1 {
            let (front, at) = &self.chunks[0];
            let front_end = self.base + front.packet_count() as u64;
            let held = self.hold_from.is_some_and(|h| front_end > h);
            let stale = !held
                && newest.is_some_and(|kf| front_end <= kf.index && *at + AUDIO_MARGIN < kf.at);
            if !stale && self.bytes <= MAX_BUFFER_BYTES {
                break;
            }
            let (front, _) = self.chunks.pop_front().expect("len > 1");
            self.base = front_end;
            self.bytes -= front.len();
        }
        while self.points.front().is_some_and(|p| p.index < self.base) {
            self.points.pop_front();
        }
        while self.pcrs.front().is_some_and(|&(i, _)| i < self.base) {
            self.pcrs.pop_front();
        }
        while self.grid.front().is_some_and(|&(i, _)| i < self.base) {
            self.grid.pop_front();
        }
    }

    /// The kind of join this target allows: at a keyframe when its video has keyframes the
    /// scanner finds (clear video), else at a grid packet when it has a PCR (radio, video that
    /// is scrambled or that the scanner does not understand: no keyframe in
    /// [`NO_KEYFRAME_TICKS`] of buffered PCR grid). `None`: not known yet.
    pub(crate) fn join_kind(&self) -> Option<JoinKind> {
        if self.plan.needs_keyframe() && self.points.iter().any(|p| p.keyframe) {
            return Some(JoinKind::Keyframe);
        }
        self.plan.pcr_pid?;
        let span = match (self.grid.front(), self.grid.back()) {
            (Some(a), Some(b)) => pcr_diff(b.1, a.1),
            _ => return None,
        };
        (!self.plan.needs_keyframe() || span >= NO_KEYFRAME_TICKS).then_some(JoinKind::Packet)
    }

    /// The join points buffered for `kind`, oldest first: `(index, key)` where the key is the
    /// keyframe's PTS (90 kHz) or the grid packet's PCR (27 MHz).
    pub(crate) fn join_points(&self, kind: JoinKind) -> Vec<(u64, u64)> {
        match kind {
            JoinKind::Keyframe => self
                .points
                .iter()
                .filter(|p| p.keyframe)
                .filter_map(|p| Some((p.index, p.pts?)))
                .collect(),
            JoinKind::Packet => self.grid.iter().copied().collect(),
        }
    }

    /// Whether the target can be joined at `now`: data flows since at least `settle` and it
    /// delivered a join point of `kind`.
    pub(crate) fn ready_to_join(&self, kind: JoinKind, now: Instant, settle: Duration) -> bool {
        let settled = self
            .first_data
            .is_some_and(|t| now.saturating_duration_since(t) >= settle);
        let flowing = self
            .last_data
            .is_some_and(|t| now.saturating_duration_since(t) < FLOWING);
        settled && flowing && !self.join_points(kind).is_empty()
    }

    /// Keeps the data from packet `index` on (`None`: trim as usual).
    pub(crate) fn hold_from(&mut self, index: Option<u64>) {
        self.hold_from = index;
    }

    /// Keeps everything buffered now and what comes after it (the audio in front of a
    /// keyframe stays too).
    pub(crate) fn hold_all(&mut self) {
        self.hold_from = Some(self.base);
    }

    /// Joins the target at its join point `index` of `kind`. A keyframe join is a splice at
    /// that keyframe (marked as a join: the timestamps stay); a packet join hands out every
    /// packet from the grid packet on, with no gate. Audio may start `audio_lead` before a
    /// keyframe (see [`Self::splice`]).
    pub(crate) fn splice_join(
        &self,
        kind: JoinKind,
        index: u64,
        audio_lead: u64,
        audio_ends: &[(u16, u64)],
    ) -> Option<(Bytes, Option<SpliceGate>, SpliceInfo)> {
        match kind {
            JoinKind::Keyframe => {
                let point = self
                    .points
                    .iter()
                    .find(|p| p.index == index && p.keyframe)
                    .copied()?;
                let (data, gate, mut info) = self.splice_with(Some(point), audio_lead, audio_ends);
                info.join = Some(JoinKind::Keyframe);
                Some((data, Some(gate), info))
            }
            JoinKind::Packet => {
                let pcr = self.grid.iter().find(|g| g.0 == index)?.1;
                let mut out = BytesMut::new();
                let mut at = self.base;
                for (chunk, _) in &self.chunks {
                    for raw in chunk.packets() {
                        if at >= index {
                            out.extend_from_slice(raw);
                        }
                        at += 1;
                    }
                }
                let info = SpliceInfo {
                    pts: None,
                    dts: None,
                    pcr: Some(pcr),
                    aligned: true,
                    join: Some(JoinKind::Packet),
                };
                Some((out.freeze(), None, info))
            }
        }
    }

    /// Whether the target is ready to go on air at `now`: data flows since at least `settle`
    /// and a random access point was buffered (any PES start of the clock PID for video the
    /// keyframe scanner does not understand).
    pub(crate) fn ready(&self, now: Instant, settle: Duration) -> bool {
        let settled = self
            .first_data
            .is_some_and(|t| now.saturating_duration_since(t) >= settle);
        let flowing = self
            .last_data
            .is_some_and(|t| now.saturating_duration_since(t) < FLOWING);
        settled && flowing && self.latest_point().is_some()
    }

    /// The newest usable cut point.
    pub(crate) fn latest_point(&self) -> Option<CutPoint> {
        let need = self.plan.needs_keyframe();
        self.points
            .iter()
            .rev()
            .find(|p| p.keyframe || !need)
            .copied()
    }

    /// The first usable cut point at or after packet `index`.
    pub(crate) fn point_from(&self, index: u64) -> Option<CutPoint> {
        let need = self.plan.needs_keyframe();
        self.points
            .iter()
            .find(|p| p.index >= index && (p.keyframe || !need))
            .copied()
    }

    /// The PCR at packet `index`, interpolated between the PCRs around it (or extrapolated
    /// from the last two before it).
    fn pcr_at(&self, index: u64) -> Option<u64> {
        let before = self.pcrs.iter().rev().find(|&&(i, _)| i <= index).copied();
        let after = self.pcrs.iter().find(|&&(i, _)| i > index).copied();
        let (a, b) = match (before, after) {
            (Some(a), _) if a.0 == index => return Some(a.1),
            (Some(a), Some(b)) => (a, b),
            (Some(b), None) => {
                // The two latest PCRs before the point.
                let a = self.pcrs.iter().rev().find(|&&(i, _)| i < b.0).copied()?;
                (a, b)
            }
            (None, Some(a)) => {
                let b = self.pcrs.iter().find(|&&(i, _)| i > a.0).copied()?;
                (a, b)
            }
            (None, None) => return None,
        };
        let span = b.0.checked_sub(a.0).filter(|&s| s > 0)?;
        let ticks = pcr_diff(b.1, a.1);
        // More than 1 s between two PCRs: not a usable rate.
        if !(0..=27_000_000).contains(&ticks) {
            return None;
        }
        let rel = index as i64 - a.0 as i64;
        let delta = ticks as i128 * rel as i128 / span as i128;
        Some(pcr_add(a.1, delta as i64))
    }

    /// Splices at `point` (`None`: no random access point, a hard cut at the live edge). Audio
    /// starts `audio_lead` (90 kHz) before the cut's PTS, for a timestamp stage that trims it
    /// to where the old input's audio ended (0 without one). Returns the buffered packets that
    /// go out from the cut, the gate for the live packets that follow and what the timestamp
    /// stage needs.
    pub(crate) fn splice(
        &self,
        point: Option<CutPoint>,
        audio_lead: u64,
    ) -> (Bytes, SpliceGate, SpliceInfo) {
        self.splice_with(point, audio_lead, &[])
    }

    /// [`Self::splice`] for a keyframe join: the audio of the PIDs in `audio_ends` starts right
    /// after the PTS given there (where the old input's audio ended).
    fn splice_with(
        &self,
        point: Option<CutPoint>,
        audio_lead: u64,
        audio_ends: &[(u16, u64)],
    ) -> (Bytes, SpliceGate, SpliceInfo) {
        let mut gate = match point {
            Some(p) => SpliceGate::new(&self.plan, self.base, p.index, p.pts),
            None => SpliceGate::new(&self.plan, self.base, self.end, None),
        };
        gate.audio_from = gate
            .cut_pts
            .map(|c| pts_add(c, -i64::try_from(audio_lead).unwrap_or(0)));
        gate.audio_after = audio_ends.to_vec();
        let mut out = BytesMut::new();
        for (chunk, _) in &self.chunks {
            gate.filter_into(chunk.data(), &mut out);
        }
        let info = SpliceInfo {
            pts: point.and_then(|p| p.pts),
            dts: point.and_then(|p| p.dts),
            pcr: point.and_then(|p| self.pcr_at(p.index)),
            aligned: point.is_some_and(|p| p.keyframe),
            join: None,
        };
        (out.freeze(), gate, info)
    }
}

/// Where the video of a splice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoState {
    /// Before the cut point.
    Waiting,
    /// After the keyframe: leading pictures (PTS before the keyframe's) are dropped.
    Leading,
    /// Passing.
    Done,
}

/// Filters the packets of the new input after a cut until every elementary stream started;
/// see the module docs.
#[derive(Debug)]
pub(crate) struct SpliceGate {
    /// Index of the next packet.
    index: u64,
    /// Index of the cut packet.
    cut: u64,
    cut_pts: Option<u64>,
    /// Audio starts at the first PES at or after this PTS (the cut's PTS, or earlier).
    audio_from: Option<u64>,
    /// Per audio PID: the PTS of the last audio frame the old input sent, on the same timeline
    /// (a keyframe join): that audio starts at the first PES after it instead.
    audio_after: Vec<(u16, u64)>,
    video: Option<u16>,
    video_state: VideoState,
    /// The current video PES is a leading picture being dropped.
    dropping: bool,
    /// Continuity counter (as sent) of the last video packet with payload that passed.
    video_cc: Option<u8>,
    /// Added to the video continuity counters after leading pictures were dropped, so the
    /// counter stays continuous. Applies as long as the gate lives.
    cc_shift: u8,
    /// Audio PIDs and whether they started.
    audio: Vec<(u16, bool)>,
    /// Other elementary-stream PIDs and whether they started.
    other: Vec<(u16, bool)>,
}

impl SpliceGate {
    fn new(plan: &EsPlan, index: u64, cut: u64, cut_pts: Option<u64>) -> Self {
        // Without video the cut point is an audio PES start; that audio PID starts there.
        Self {
            index,
            cut,
            cut_pts,
            audio_from: cut_pts,
            audio_after: Vec::new(),
            video: plan.video,
            video_state: VideoState::Waiting,
            dropping: false,
            video_cc: None,
            cc_shift: 0,
            audio: plan.audio.iter().map(|&p| (p, false)).collect(),
            other: plan.other.iter().map(|&p| (p, false)).collect(),
        }
    }

    /// Whether every stream started (the gate can be removed).
    pub(crate) fn done(&self) -> bool {
        if self.cc_shift != 0 {
            // Renumbering the video continuity counters (after dropped leading pictures)
            // has to go on.
            return false;
        }
        if self.index > self.cut + GATE_LIMIT_PACKETS {
            return true;
        }
        let video = self.video.is_none() || self.video_state == VideoState::Done;
        video && self.audio.iter().all(|a| a.1) && self.other.iter().all(|o| o.1)
    }

    /// Filters a chunk of the live input; `None` when nothing of it passes.
    pub(crate) fn filter(&mut self, chunk: &TsChunk) -> Option<TsChunk> {
        let mut out = BytesMut::new();
        self.filter_into(chunk.data(), &mut out);
        (!out.is_empty()).then(|| TsChunk::new_unchecked(out.freeze(), chunk.recv()))
    }

    fn filter_into(&mut self, data: &[u8], out: &mut BytesMut) {
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let index = self.index;
            self.index += 1;
            let mut p = *raw;
            if self.keep(index, &mut p) {
                out.extend_from_slice(&p);
            }
        }
    }

    /// Decides one packet (which may be rewritten into an adaptation-field-only packet).
    fn keep(&mut self, index: u64, p: &mut [u8; TS_PACKET_SIZE]) -> bool {
        let packet = TsPacket::new(p);
        let pid = packet.pid();
        let pusi = packet.pusi();
        let at_cut = index >= self.cut;
        if index > self.cut + GATE_LIMIT_PACKETS {
            // Streams that never started cleanly pass from here on.
            self.audio.iter_mut().for_each(|a| a.1 = true);
            self.other.iter_mut().for_each(|o| o.1 = true);
        }
        if Some(pid) == self.video {
            return self.keep_video(index, p);
        }
        let pes_pts = || {
            TsPacket::new(p)
                .payload()
                .and_then(|pl| PesHeader::parse(pl).ok())
                .and_then(|h| h.pts)
        };
        if let Some(k) = self.audio.iter().position(|a| a.0 == pid) {
            if self.audio[k].1 {
                return true;
            }
            if !pusi {
                return false;
            }
            let after = self.audio_after.iter().find(|a| a.0 == pid).map(|a| a.1);
            let start = match (after, self.audio_from, pes_pts()) {
                // A keyframe join: the old input's audio ended at `last` on the same timeline;
                // the new audio goes on right after it (wherever it is in the mux), so it
                // neither repeats nor leaves out a frame, with or without a timestamp stage.
                (Some(last), _, Some(pts)) => {
                    pts_diff(pts, last) > 0
                        && (at_cut
                            || self
                                .cut_pts
                                .is_none_or(|c| pts_diff(pts, c) <= AUDIO_START_LIMIT))
                }
                (Some(_), _, None) => at_cut,
                (None, from, pts) => match (from, pts) {
                    // Audio may come before the keyframe in the mux: start at the first frame
                    // at or after the cut, wherever it is. A frame before the cut in the mux that
                    // is much later than the cut's picture is on another timeline (the last audio
                    // of a looping file's previous pass); from the cut on every frame counts.
                    (Some(from), Some(pts)) => {
                        pts_at_or_after(pts, from)
                            && (at_cut
                                || self
                                    .cut_pts
                                    .is_none_or(|c| pts_diff(pts, c) <= AUDIO_START_LIMIT))
                    }
                    _ => at_cut,
                },
            };
            if start {
                self.audio[k].1 = true;
            }
            return start;
        }
        if let Some(k) = self.other.iter().position(|o| o.0 == pid) {
            if self.other[k].1 {
                return true;
            }
            let start = pusi && at_cut;
            if start {
                self.other[k].1 = true;
            }
            return start;
        }
        at_cut
    }

    fn keep_video(&mut self, index: u64, p: &mut [u8; TS_PACKET_SIZE]) -> bool {
        let packet = TsPacket::new(p);
        let pusi = packet.pusi();
        let has_payload = packet.has_payload();
        let cc = packet.cc();
        match self.video_state {
            VideoState::Waiting => {
                if index < self.cut || !pusi {
                    return false;
                }
                self.video_state = if self.cut_pts.is_some() {
                    VideoState::Leading
                } else {
                    VideoState::Done
                };
            }
            VideoState::Leading if pusi => {
                let pts = packet
                    .payload()
                    .and_then(|pl| PesHeader::parse(pl).ok())
                    .and_then(|h| h.pts);
                let leading = matches!((pts, self.cut_pts), (Some(pts), Some(cut)) if !pts_at_or_after(pts, cut));
                if leading {
                    self.dropping = true;
                } else {
                    self.dropping = false;
                    self.video_state = VideoState::Done;
                }
            }
            VideoState::Leading | VideoState::Done => {}
        }
        if self.dropping {
            if has_payload {
                // The next packet takes this one's counter.
                self.cc_shift = self.cc_shift.wrapping_sub(1) & 0x0F;
            }
            // Keep the clock: a PCR on a dropped packet goes out without payload.
            if packet.pcr().is_some()
                && let Some(last) = self.video_cc
            {
                strip_payload(p, last);
                return true;
            }
            return false;
        }
        if self.cc_shift != 0 {
            p[3] = (p[3] & 0xF0) | (cc.wrapping_add(self.cc_shift) & 0x0F);
        }
        if has_payload {
            self.video_cc = Some(p[3] & 0x0F);
        }
        true
    }
}

/// Holds back the elementary-stream packets of the input on air (streams with a backup
/// input), so the input never ends in the middle of a picture or audio frame at a switch, also
/// when it dies abruptly: the packets of a PES go out only once the next PES on the PID starts
/// (proving the first one complete).
/// For video the pictures go out in display-closed groups: a group is released only when the
/// next anchor picture (one shown after every held picture) starts, so the old input ends
/// right before an anchor and every picture it sent is shown, with no gap in display order
/// (with B-pictures, an anchor sent without its B-pictures would leave one). A picture more
/// than the reorder window (16 frame durations, 0.5 to 2 s) before the held ones is a timeline
/// that jumped back (a looping
/// file): it releases what every PID holds, so the old timeline ends before the new one starts.
/// At a cut the held, incomplete PES are dropped. Costs one PES of delay per PID (up to a
/// group of pictures between two anchors for video with B-pictures, typically 40 to 120 ms).
#[derive(Debug)]
pub(crate) struct Holdback {
    pids: Vec<u16>,
    video: Option<u16>,
    /// Per PID in `pids`: the packets of its current PES (group of pictures for video).
    held: Vec<Vec<[u8; TS_PACKET_SIZE]>>,
    /// Highest PTS of the held video pictures.
    held_pts: Option<u64>,
    /// DTS (else PTS) of the last video picture, and the frame duration measured from it.
    last_dts: Option<u64>,
    frame: u64,
}

impl Holdback {
    /// Holds back the elementary streams of `plan`.
    pub(crate) fn new(plan: &EsPlan) -> Self {
        let pids: Vec<u16> = plan
            .video
            .into_iter()
            .chain(plan.audio.iter().copied())
            .chain(plan.other.iter().copied())
            .collect();
        let held = vec![Vec::new(); pids.len()];
        Self {
            pids,
            video: plan.video,
            held,
            held_pts: None,
            last_dts: None,
            frame: HOLD_DEFAULT_FRAME,
        }
    }

    /// Passes what is complete of `chunk`; `None` when nothing is.
    pub(crate) fn filter(&mut self, chunk: &TsChunk) -> Option<TsChunk> {
        let mut out = BytesMut::new();
        for raw in chunk.packets() {
            let p = TsPacket::new(raw);
            let Some(k) = self.pids.iter().position(|&pid| pid == p.pid()) else {
                out.extend_from_slice(raw);
                continue;
            };
            if p.pusi() {
                let mut release = true;
                if Some(p.pid()) == self.video {
                    let header = p.payload().and_then(|pl| PesHeader::parse(pl).ok());
                    let pts = header.and_then(|h| h.pts);
                    if let Some(dts) = header.and_then(|h| h.dts.or(h.pts)) {
                        if let Some(last) = self.last_dts {
                            let step = pts_diff(dts, last);
                            if step > 0 && step <= HOLD_MAX_FRAME {
                                self.frame = step.unsigned_abs();
                            }
                        }
                        self.last_dts = Some(dts);
                    }
                    let limit = (self.frame * HOLD_REORDER_FRAMES)
                        .clamp(HOLD_REORDER_MIN, HOLD_REORDER_MAX)
                        as i64;
                    // A picture shown before a held one belongs to the held group, unless it
                    // is so far before it that the timeline jumped back (a looping file
                    // starting over): holding it would hold the video until the timeline
                    // passed the old one again. Everything held then belongs to the old
                    // timeline and goes out first, also the last audio of every PID, so no
                    // packet of the old timeline follows one of the new.
                    let jumped = matches!((pts, self.held_pts),
                        (Some(pts), Some(max)) if pts_diff(max, pts) > limit);
                    if jumped {
                        for held in &mut self.held {
                            for packet in held.drain(..) {
                                out.extend_from_slice(&packet);
                            }
                        }
                    }
                    release = match (pts, self.held_pts) {
                        (Some(pts), Some(max)) => jumped || pts_at_or_after(pts, max),
                        _ => true,
                    };
                    self.held_pts = match (pts, self.held_pts) {
                        (Some(_), Some(max)) if !release => Some(max),
                        (pts, _) => pts,
                    };
                }
                if release {
                    for held in self.held[k].drain(..) {
                        out.extend_from_slice(&held);
                    }
                }
            }
            self.held[k].push(*raw);
        }
        (!out.is_empty()).then(|| TsChunk::new_unchecked(out.freeze(), chunk.recv()))
    }
}

impl Holdback {
    /// Hands out everything held, PID by PID (a [`JoinKind::Packet`] join: the new input
    /// continues every PES the old one started).
    pub(crate) fn release_all(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        for held in &mut self.held {
            for packet in held.drain(..) {
                out.extend_from_slice(&packet);
            }
        }
        self.held_pts = None;
        out
    }
}

/// What the input on air of a joining switch stops at (see [`JoinWatch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JoinWant {
    /// Only follow where the input is (its newest key).
    Follow,
    /// Stop at the first join point whose key is one of these: the target leads and has them
    /// buffered.
    Keys(Vec<u64>),
    /// Stop at the next join point: the target lags and delivers that point later.
    Next,
}

/// Watches the input on air of an aligned stream while a switch to an input on the same
/// timeline is pending, and stops it exactly at a join point so the new input can start at
/// the same point (no content repeated, none skipped):
///
/// - [`JoinKind::Keyframe`]: the join point is the PES start of a video keyframe, its key the
///   PTS. The input goes into the pipeline up to and including that PES start packet: the
///   [`Holdback`] holds that picture (it never goes out) and releases the pictures before it,
///   which are complete. Audio after it in the mux may go out; the timeline stage trims the
///   new input's audio to where the old audio ended.
/// - [`JoinKind::Packet`]: the join point is a grid packet (see [`is_grid_packet`]), its key the
///   PCR. The input goes into the pipeline up to the packet before it; what the holdback holds
///   is released, as the new input continues every PES from the grid packet on.
#[derive(Debug)]
pub(crate) struct JoinWatch {
    kind: JoinKind,
    video: Option<u16>,
    pcr_pid: Option<u16>,
    scanner: Option<KeyframeScanner>,
    want: JoinWant,
    /// The newest key seen: the highest video PTS of a PES start, or the last PCR.
    last: Option<u64>,
    last_pcr: Option<u64>,
    /// The key of the join point the input stopped at.
    stopped: Option<u64>,
    /// Per audio PID: the PTS of the last two PES starts that went in (the newer one is held
    /// by the [`Holdback`] and never goes out; the older one is the last audio that does).
    audio: Vec<(u16, Option<u64>, Option<u64>)>,
}

impl JoinWatch {
    /// A watch of the input on air with elementary streams `plan`, for joins of `kind`.
    pub(crate) fn new(plan: &EsPlan, kind: JoinKind) -> Self {
        let scanner = match kind {
            JoinKind::Keyframe => plan.video.and(plan.codec).map(KeyframeScanner::new),
            JoinKind::Packet => None,
        };
        Self {
            kind,
            video: plan.video,
            pcr_pid: plan.pcr_pid,
            scanner,
            want: JoinWant::Follow,
            last: None,
            last_pcr: None,
            stopped: None,
            audio: plan.audio.iter().map(|&pid| (pid, None, None)).collect(),
        }
    }

    pub(crate) fn kind(&self) -> JoinKind {
        self.kind
    }

    /// The newest key of the input on air.
    pub(crate) fn last(&self) -> Option<u64> {
        self.last
    }

    /// The key of the join point the input stopped at.
    pub(crate) fn stopped(&self) -> Option<u64> {
        self.stopped
    }

    pub(crate) fn set_want(&mut self, want: JoinWant) {
        self.want = want;
    }

    /// Per audio PID: the PTS of the last audio frame of the input on air that goes out (the
    /// frame after it is held back and dropped at the cut).
    pub(crate) fn audio_ends(&self) -> Vec<(u16, u64)> {
        self.audio
            .iter()
            .filter_map(|&(pid, _, released)| Some((pid, released?)))
            .collect()
    }

    /// Scans a chunk of the input on air: how many of its packets go into the pipeline (all of
    /// them unless the input stops inside it; none once it stopped).
    pub(crate) fn scan(&mut self, chunk: &TsChunk) -> usize {
        if self.stopped.is_some() {
            return 0;
        }
        for (k, raw) in chunk.packets().enumerate() {
            let p = TsPacket::new(raw);
            let pid = p.pid();
            if p.pusi()
                && let Some(a) = self.audio.iter_mut().find(|a| a.0 == pid)
                && let Some(pts) = p
                    .payload()
                    .and_then(|pl| PesHeader::parse(pl).ok())
                    .and_then(|h| h.pts)
            {
                a.2 = a.1.replace(pts);
            }
            match self.kind {
                JoinKind::Keyframe if Some(pid) == self.video => {
                    if p.pusi()
                        && let Some(pts) = p
                            .payload()
                            .and_then(|pl| PesHeader::parse(pl).ok())
                            .and_then(|h| h.pts)
                    {
                        self.follow(pts, HOLD_REORDER_MAX as i64);
                        if matches!(&self.want, JoinWant::Keys(keys) if keys.contains(&pts)) {
                            self.stopped = Some(pts);
                            return k + 1;
                        }
                    }
                    let frame = self.scanner.as_mut().and_then(|s| s.push(&p));
                    if self.want == JoinWant::Next
                        && let Some(f) = frame.filter(FrameInfo::is_random_access_point)
                        && let Some(pts) = f.pts
                    {
                        self.stopped = Some(pts);
                        return k + 1;
                    }
                }
                JoinKind::Packet if Some(pid) == self.pcr_pid => {
                    let Some(pcr) = p.pcr().map(|c| c.to_27mhz()) else {
                        continue;
                    };
                    let grid = is_grid_packet(self.last_pcr.replace(pcr), pcr);
                    self.last = Some(pcr);
                    let stop = grid
                        && match &self.want {
                            JoinWant::Follow => false,
                            JoinWant::Keys(keys) => keys.contains(&pcr),
                            JoinWant::Next => true,
                        };
                    if stop {
                        self.stopped = Some(pcr);
                        return k;
                    }
                }
                _ => {}
            }
        }
        chunk.packet_count()
    }

    /// Follows the newest video PTS: a PTS further back than `back` (90 kHz) is the timeline
    /// going back (a loop), not reordering.
    fn follow(&mut self, pts: u64, back: i64) {
        let newer = self.last.is_none_or(|l| {
            let d = pts_diff(pts, l);
            d > 0 || d < -back
        });
        if newer {
            self.last = Some(pts);
        }
    }
}

/// Turns a packet with an adaptation field into an adaptation-field-only packet that keeps
/// the fields (PCR) and gets continuity counter `cc` (that of the last payload packet, as the
/// standard wants for packets without payload).
fn strip_payload(p: &mut [u8; TS_PACKET_SIZE], cc: u8) {
    let af_len = usize::from(p[4]).min(183);
    // Stuff the rest of the packet into the adaptation field.
    for b in &mut p[5 + af_len..] {
        *b = 0xFF;
    }
    p[4] = 183;
    p[3] = (p[3] & 0xC0) | 0x20 | (cc & 0x0F);
    p[1] &= !0x40;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::pes::encode_timestamp;
    use gammity_ts::{Pat, PatEntry, Pmt, PmtStream};

    const VIDEO: u16 = 0x100;
    const AUDIO: u16 = 0x101;
    const SUBS: u16 = 0x102;

    fn plan() -> EsPlan {
        EsPlan {
            video: Some(VIDEO),
            codec: Some(VideoCodec::H264),
            audio: vec![AUDIO],
            other: vec![SUBS],
            pcr_pid: Some(VIDEO),
        }
    }

    /// A PES start packet on `pid` with PTS (and DTS) and the first bytes of `es`.
    fn pes(pid: u16, cc: u8, pts: u64, dts: Option<u64>, es: &[u8], pcr: Option<u64>) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = 0x40 | (pid >> 8) as u8;
        p[2] = pid as u8;
        let mut at = 4;
        if let Some(pcr) = pcr {
            p[3] = 0x30 | cc;
            p[4] = 7;
            p[5] = 0x10;
            let v = gammity_ts::Pcr::from_27mhz(pcr).to_bytes();
            p[6..12].copy_from_slice(&v);
            at = 12;
        } else {
            p[3] = 0x10 | cc;
        }
        let mut h = vec![0, 0, 1, if pid == VIDEO { 0xE0 } else { 0xC0 }, 0, 0, 0x80];
        match dts {
            Some(d) => {
                h.extend_from_slice(&[0xC0, 10]);
                h.extend_from_slice(&encode_timestamp(3, pts));
                h.extend_from_slice(&encode_timestamp(1, d));
            }
            None => {
                h.extend_from_slice(&[0x80, 5]);
                h.extend_from_slice(&encode_timestamp(2, pts));
            }
        }
        h.extend_from_slice(es);
        p[at..at + h.len()].copy_from_slice(&h);
        p
    }

    /// A continuation packet on `pid`.
    fn cont(pid: u16, cc: u8) -> [u8; 188] {
        let mut p = [0x00u8; 188];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | cc;
        p
    }

    const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 0x88];
    const P: &[u8] = &[0, 0, 0, 1, 0x41, 0x9A];
    const B: &[u8] = &[0, 0, 0, 1, 0x01, 0x9E];

    fn chunk(packets: &[[u8; 188]]) -> TsChunk {
        let data: Vec<u8> = packets.iter().flatten().copied().collect();
        TsChunk::new_unchecked(Bytes::from(data), std::time::Instant::now())
    }

    fn pids_and_pts(data: &[u8]) -> Vec<(u16, Option<u64>)> {
        data.as_chunks::<188>()
            .0
            .iter()
            .map(|r| {
                let p = TsPacket::new(r);
                let pts = p
                    .pusi()
                    .then(|| p.payload().and_then(|pl| PesHeader::parse(pl).ok()))
                    .flatten()
                    .and_then(|h| h.pts);
                (p.pid(), pts)
            })
            .collect()
    }

    #[test]
    fn timestamp_arithmetic_wraps() {
        assert_eq!(pts_diff(5, PTS_WRAP - 5), 10);
        assert_eq!(pts_diff(PTS_WRAP - 5, 5), -10);
        assert_eq!(pts_add(PTS_WRAP - 1, 2), 1);
        assert_eq!(pts_add(1, -2), PTS_WRAP - 1);
        assert!(pts_at_or_after(3, PTS_WRAP - 3));
        assert!(!pts_at_or_after(PTS_WRAP - 3, 3));
        assert_eq!(pcr_diff(10, PCR_WRAP - 10), 20);
        assert_eq!(pcr_add(PCR_WRAP - 1, 1), 0);
        assert_eq!(pcr_add(0, -1), PCR_WRAP - 1);
    }

    #[test]
    fn es_plan_from_the_pmt() {
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 5,
                pid: 0x1000,
            }],
        );
        let pmt = Pmt {
            program_number: 5,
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
                    pid: 0x1F0,
                    descriptors: Vec::new(),
                },
            ],
        };
        let psi = PsiSnapshot {
            pat: Some(pat),
            pmts: vec![crate::analyzer::psi::PmtEntry { pid: 0x1000, pmt }],
        };
        let plan = EsPlan::from_psi(&psi, None).expect("known");
        assert_eq!(plan.video, Some(VIDEO));
        assert_eq!(plan.codec, Some(VideoCodec::H264));
        assert_eq!(plan.audio, vec![AUDIO]);
        assert_eq!(plan.other, vec![0x1F0]);
        assert_eq!(plan.pcr_pid, Some(VIDEO));
        assert!(EsPlan::from_psi(&psi, Some(6)).is_none());
    }

    #[test]
    fn ready_needs_settle_flow_and_a_keyframe() {
        let t0 = Instant::now();
        let settle = Duration::from_millis(300);
        let mut b = SpliceBuffer::new(plan());
        assert!(!b.ready(t0, settle));
        // A P picture first: data flows but there is no random access point.
        b.push(chunk(&[pes(VIDEO, 0, 9000, Some(6000), P, None)]), t0);
        assert!(!b.ready(t0 + Duration::from_millis(400), settle));
        b.push(
            chunk(&[pes(VIDEO, 1, 12_600, Some(9600), IDR, None)]),
            t0 + Duration::from_millis(100),
        );
        // Keyframe, but not settled yet.
        assert!(!b.ready(t0 + Duration::from_millis(200), settle));
        assert!(b.ready(t0 + Duration::from_millis(400), settle));
        // The data stopped flowing.
        assert!(!b.ready(t0 + Duration::from_secs(3), settle));
        let kf = b.latest_point().expect("keyframe");
        assert_eq!((kf.index, kf.pts, kf.dts), (1, Some(12_600), Some(9600)));
        assert_eq!(b.point_from(2), None);
        assert_eq!(b.point_from(0).map(|p| p.index), Some(1));
    }

    #[test]
    fn i_picture_with_a_later_recovery_point_sei_is_a_keyframe_join() {
        // A cable feed that starts its GOPs with non-IDR I pictures: AUD, SPS, PPS, an SEI
        // with buffering_period first and recovery_point second, then an I slice. (No
        // random_access_indicator here, so only the recovery point makes it an entry point.)
        const I_WITH_RECOVERY_POINT: &[u8] = &[
            0, 0, 0, 1, 0x09, 0x10, // AUD
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, // SPS
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80, // PPS
            0, 0, 1, 0x06, 0x00, 0x04, 0x81, 0x2D, 0x5A, 0x40, 0x06, 0x01, 0x84, 0x80, // SEI
            0, 0, 1, 0x41, 0x88, 0x84, 0x21, // non-IDR I slice
        ];
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        b.push(
            chunk(&[
                pes(VIDEO, 0, 9000, Some(6000), P, Some(0)),
                pes(VIDEO, 1, 12_600, Some(9600), I_WITH_RECOVERY_POINT, None),
                pes(VIDEO, 2, 16_200, Some(13_200), P, None),
            ]),
            t0,
        );
        assert_eq!(b.join_kind(), Some(JoinKind::Keyframe));
        assert_eq!(b.join_points(JoinKind::Keyframe), vec![(1, 12_600)]);
        assert!(b.ready_to_join(
            JoinKind::Keyframe,
            t0 + Duration::from_millis(400),
            Duration::from_millis(300)
        ));
        let (data, gate, info) = b
            .splice_join(JoinKind::Keyframe, 1, 0, &[])
            .expect("keyframe join");
        assert!(gate.is_some());
        assert_eq!(info.join, Some(JoinKind::Keyframe));
        assert_eq!(info.pts, Some(12_600));
        assert_eq!(
            pids_and_pts(&data),
            vec![(VIDEO, Some(12_600)), (VIDEO, Some(16_200))]
        );
    }

    #[test]
    fn audio_from_before_a_loop_does_not_start_the_audio() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        // A looping file: the last audio frame of the old pass (PTS 5 s) comes right before
        // the first keyframe of the new pass (PTS 10_800). Its PTS is after the keyframe's,
        // but on the old timeline.
        let stale = 5 * 90_000;
        b.push(
            chunk(&[
                pes(VIDEO, 0, stale - 3600, Some(stale - 7200), P, Some(0)),
                pes(AUDIO, 0, stale, None, &[0xFF, 0xF1], None),
                pes(VIDEO, 1, 10_800, Some(7200), IDR, Some(1_080_000)),
                pes(AUDIO, 1, 10_800, None, &[0xFF, 0xF1], None),
                pes(VIDEO, 2, 14_400, Some(10_800), P, None),
            ]),
            t0,
        );
        let kf = b.latest_point().expect("keyframe");
        assert_eq!(kf.index, 2);
        let (data, _, _) = b.splice(Some(kf), 0);
        assert_eq!(
            pids_and_pts(&data),
            vec![
                (VIDEO, Some(10_800)),
                (AUDIO, Some(10_800)),
                (VIDEO, Some(14_400)),
            ]
        );
    }

    /// The audio PTS that go out after a cut at the keyframe (PTS 10_800) with `audio_lead`,
    /// when the source's audio runs `audio_delay` after its video.
    fn audio_after_cut(audio_lead: u64, audio_delay: u64) -> Vec<u64> {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        let a = |cc: u8, pts: u64| pes(AUDIO, cc, pts + audio_delay, None, &[0xFF, 0xF1], None);
        b.push(
            chunk(&[
                pes(VIDEO, 0, 7200, Some(3600), P, Some(0)),
                a(0, 3600),
                pes(VIDEO, 1, 10_800, Some(7200), IDR, Some(1_080_000)),
                a(1, 10_800),
                pes(VIDEO, 2, 14_400, Some(10_800), P, None),
                a(2, 12_720),
            ]),
            t0,
        );
        let kf = b.latest_point().expect("keyframe");
        let (data, mut gate, _) = b.splice(Some(kf), audio_lead);
        let mut out = pids_and_pts(&data);
        // Live packets after the buffer.
        let live = chunk(&[a(3, 14_640), pes(VIDEO, 3, 18_000, Some(14_400), P, None)]);
        if let Some(c) = gate.filter(&live) {
            out.extend(pids_and_pts(c.data()));
        }
        out.into_iter()
            .filter(|(pid, _)| *pid == AUDIO)
            .filter_map(|(_, pts)| pts)
            .collect()
    }

    #[test]
    fn audio_starts_at_the_cut_with_an_audio_lead() {
        // The lead lets audio start 1.5 s before the keyframe; audio after the cut later than
        // that is not refused.
        assert_eq!(
            audio_after_cut(135_000, 0),
            vec![3600, 10_800, 12_720, 14_640]
        );
        assert_eq!(audio_after_cut(0, 0), vec![10_800, 12_720, 14_640]);
    }

    #[test]
    fn audio_that_runs_seconds_after_the_video_starts_at_the_cut() {
        let delay = 3 * 90_000;
        assert_eq!(
            audio_after_cut(0, delay),
            vec![10_800 + delay, 12_720 + delay, 14_640 + delay]
        );
        assert_eq!(
            audio_after_cut(135_000, delay),
            vec![10_800 + delay, 12_720 + delay, 14_640 + delay]
        );
    }

    #[test]
    fn audio_only_cuts_at_audio_pes_starts() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(EsPlan {
            video: None,
            codec: None,
            audio: vec![AUDIO],
            other: vec![],
            pcr_pid: Some(AUDIO),
        });
        b.push(
            chunk(&[
                cont(AUDIO, 0),
                pes(AUDIO, 1, 1920, None, &[0xFF, 0xF1], None),
            ]),
            t0,
        );
        assert!(b.ready(t0 + Duration::from_millis(300), Duration::from_millis(300)));
        assert_eq!(b.latest_point().map(|p| p.index), Some(1));
    }

    #[test]
    fn splice_starts_every_stream_cleanly() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        // GOP before the cut, then audio muxed ahead of the keyframe.
        b.push(
            chunk(&[
                pes(VIDEO, 0, 3600, Some(0), P, Some(0)),
                cont(VIDEO, 1),
                pes(AUDIO, 0, 1000, None, &[0xFF, 0xF1], None),
                pes(SUBS, 0, 2000, None, &[0x20], None),
                // Audio at the keyframe's PTS, before the keyframe in the mux.
                pes(AUDIO, 1, 10_800, None, &[0xFF, 0xF1], None),
                cont(SUBS, 1),
                // The keyframe at index 6 (PTS 10800, DTS 7200), PCR 40 ms after the first.
                pes(VIDEO, 2, 10_800, Some(7200), IDR, Some(1_080_000)),
                cont(VIDEO, 3),
                cont(AUDIO, 2),
                cont(SUBS, 2),
                pes(SUBS, 3, 11_000, None, &[0x20], None),
                pes(VIDEO, 4, 14_400, Some(10_800), P, None),
            ]),
            t0,
        );
        let kf = b.latest_point().expect("keyframe");
        assert_eq!(kf.index, 6);
        let (data, gate, info) = b.splice(Some(kf), 0);
        assert_eq!(
            pids_and_pts(&data),
            vec![
                (AUDIO, Some(10_800)),
                (VIDEO, Some(10_800)),
                (VIDEO, None),
                (AUDIO, None),
                (SUBS, Some(11_000)),
                (VIDEO, Some(14_400)),
            ]
        );
        assert!(gate.done());
        assert_eq!(info.pts, Some(10_800));
        assert_eq!(info.dts, Some(7200));
        // The keyframe packet carries the PCR itself.
        assert_eq!(info.pcr, Some(1_080_000));
        assert!(info.aligned);
    }

    #[test]
    fn leading_pictures_are_dropped_but_their_pcr_is_kept() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(EsPlan {
            audio: vec![],
            other: vec![],
            ..plan()
        });
        b.push(
            chunk(&[
                pes(VIDEO, 0, 18_000, Some(10_800), IDR, Some(0)),
                cont(VIDEO, 1),
                // Two leading B pictures (open GOP), the second with a PCR.
                pes(VIDEO, 2, 10_800, None, B, None),
                cont(VIDEO, 3),
                pes(VIDEO, 4, 14_400, None, B, Some(1_080_000)),
                pes(VIDEO, 5, 32_400, Some(18_000), P, None),
            ]),
            t0,
        );
        let (data, gate, _) = b.splice(b.latest_point(), 0);
        let pkts = data.as_chunks::<188>().0;
        assert_eq!(pkts.len(), 4);
        // The PCR survived as an adaptation-field-only packet with the last counter.
        let af = TsPacket::new(&pkts[2]);
        assert!(!af.has_payload());
        assert_eq!(af.cc(), 1);
        assert_eq!(af.pcr().map(|p| p.to_27mhz()), Some(1_080_000));
        assert_eq!(pids_and_pts(&data)[3], (VIDEO, Some(32_400)));
        // The counters continue over the dropped packets: 0, 1, (1), 2.
        assert_eq!(TsPacket::new(&pkts[3]).cc(), 2);
        assert!(!gate.done(), "the renumbering goes on");
    }

    #[test]
    fn the_gate_keeps_filtering_live_data() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        b.push(
            chunk(&[pes(VIDEO, 0, 10_800, Some(7200), IDR, None), cont(SUBS, 0)]),
            t0,
        );
        let (data, mut gate, _) = b.splice(b.latest_point(), 0);
        assert_eq!(pids_and_pts(&data), vec![(VIDEO, Some(10_800))]);
        assert!(!gate.done(), "audio and subtitles have not started");
        // Live: audio from before the cut is dropped, the next frames start.
        let live = chunk(&[
            pes(AUDIO, 0, 9000, None, &[0xFF], None),
            cont(SUBS, 1),
            pes(AUDIO, 1, 10_900, None, &[0xFF], None),
            pes(SUBS, 2, 11_000, None, &[0x20], None),
            pes(VIDEO, 1, 14_400, Some(10_800), P, None),
        ]);
        let out = gate.filter(&live).expect("passes");
        assert_eq!(
            pids_and_pts(out.data()),
            vec![
                (AUDIO, Some(10_900)),
                (SUBS, Some(11_000)),
                (VIDEO, Some(14_400))
            ]
        );
        assert!(gate.done());
    }

    #[test]
    fn hard_cut_starts_at_the_next_pes_starts() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        b.push(chunk(&[pes(VIDEO, 0, 3600, Some(0), P, None)]), t0);
        let (data, mut gate, info) = b.splice(None, 0);
        assert!(data.is_empty());
        assert!(!info.aligned);
        let live = chunk(&[cont(VIDEO, 1), pes(VIDEO, 2, 7200, Some(3600), P, None)]);
        let out = gate.filter(&live).expect("passes");
        assert_eq!(pids_and_pts(out.data()), vec![(VIDEO, Some(7200))]);
    }

    #[test]
    fn buffer_keeps_about_one_gop() {
        let mut b = SpliceBuffer::new(EsPlan {
            audio: vec![],
            other: vec![],
            ..plan()
        });
        let t0 = Instant::now();
        let base = std::time::Instant::now();
        // 10 s of 25 fps video with a keyframe every second, 10 packets per frame.
        let mut cc = 0u8;
        for f in 0..250u64 {
            let es = if f % 25 == 0 { IDR } else { P };
            let mut pkts = vec![pes(VIDEO, cc, f * 3600 + 3600, Some(f * 3600), es, None)];
            for _ in 0..9 {
                cc = (cc + 1) & 0xF;
                pkts.push(cont(VIDEO, cc));
            }
            cc = (cc + 1) & 0xF;
            let data: Vec<u8> = pkts.iter().flatten().copied().collect();
            let recv = base + Duration::from_millis(f * 40);
            b.push(
                TsChunk::new_unchecked(Bytes::from(data), recv),
                t0 + Duration::from_millis(f * 40),
            );
        }
        // At most two seconds of data are kept (one GOP plus the audio margin).
        assert!(
            b.bytes() <= 2 * 25 * 10 * 188 + 10 * 188,
            "{} bytes",
            b.bytes()
        );
        assert_eq!(b.latest_point().map(|p| p.index), Some(225 * 10));
        assert_eq!(b.end(), 2500);
    }

    #[test]
    fn pcr_at_the_cut_is_interpolated() {
        let t0 = Instant::now();
        let mut b = SpliceBuffer::new(plan());
        b.push(
            chunk(&[
                pes(VIDEO, 0, 3600, Some(0), P, Some(27_000)),
                cont(VIDEO, 1),
                pes(VIDEO, 2, 7200, Some(3600), IDR, None),
                cont(VIDEO, 3),
                pes(VIDEO, 4, 10_800, Some(7200), P, Some(27_400)),
            ]),
            t0,
        );
        let (_, _, info) = b.splice(b.latest_point(), 0);
        assert_eq!(info.pcr, Some(27_200));
    }

    #[test]
    fn holdback_releases_only_complete_pes() {
        let mut h = Holdback::new(&plan());
        // A picture split over two chunks, PSI in between: nothing of the picture goes out
        // until the next picture starts.
        let out = h.filter(&chunk(&[pes(VIDEO, 0, 3600, Some(0), P, None), cont(0, 0)]));
        assert_eq!(pids_and_pts(out.expect("psi").data()), vec![(0, None)]);
        assert!(h.filter(&chunk(&[cont(VIDEO, 1)])).is_none());
        let out = h.filter(&chunk(&[pes(VIDEO, 2, 7200, Some(3600), P, None)]));
        assert_eq!(
            pids_and_pts(out.expect("complete").data()),
            vec![(VIDEO, Some(3600)), (VIDEO, None)]
        );
    }

    #[test]
    fn holdback_releases_video_in_display_closed_groups() {
        let mut h = Holdback::new(&EsPlan {
            audio: vec![],
            other: vec![],
            ..plan()
        });
        // Decode order I(2) B(0) B(1) P(5) B(3) B(4) P(8): groups end before each anchor.
        let f = |cc: u8, pts: u64| pes(VIDEO, cc, pts * 3600, None, P, None);
        assert!(h.filter(&chunk(&[f(0, 2), f(1, 0), f(2, 1)])).is_none());
        let out = h.filter(&chunk(&[f(3, 5), f(4, 3)])).expect("first group");
        assert_eq!(
            pids_and_pts(out.data())
                .iter()
                .map(|x| x.1)
                .collect::<Vec<_>>(),
            vec![Some(7200), Some(0), Some(3600)]
        );
        assert!(h.filter(&chunk(&[f(5, 4)])).is_none());
        let out = h.filter(&chunk(&[f(6, 8)])).expect("second group");
        assert_eq!(pids_and_pts(out.data()).len(), 3);
        // At a cut the held P(8) never goes out.
    }

    #[test]
    fn holdback_keeps_a_deep_reorder_within_the_window_as_one_group() {
        // 25 fps with a reorder of 14 frames (a long B-pyramid): every picture after the
        // anchor is shown before it, but within the window of 16 frames (0.64 s).
        let mut h = Holdback::new(&EsPlan {
            audio: vec![],
            other: vec![],
            ..plan()
        });
        let f = |cc: u8, pts: u64, dts: u64| pes(VIDEO, cc, pts * 3600, Some(dts * 3600), P, None);
        // Measure the frame duration first.
        assert!(h.filter(&chunk(&[f(0, 10, 10)])).is_none());
        assert!(h.filter(&chunk(&[f(1, 11, 11)])).is_some());
        // Anchor shown at 26 (decoded at 12), then pictures 12..=25 decoded after it.
        assert!(h.filter(&chunk(&[f(2, 26, 12)])).is_some());
        for (cc, frame) in (3..15).zip(12..) {
            assert!(
                h.filter(&chunk(&[f(cc, frame, frame + 1)])).is_none(),
                "picture {frame} belongs to the held group"
            );
        }
        let out = h.filter(&chunk(&[f(15, 40, 26)])).expect("the next anchor");
        assert_eq!(pids_and_pts(out.data()).len(), 13);
    }

    #[test]
    fn holdback_follows_a_loop_across_the_wrap() {
        // The held picture is just before the 33-bit wrap; the loop starts over far before
        // the picture after the wrap (the short way around), on the other side of the wrap.
        let mut h = Holdback::new(&EsPlan {
            audio: vec![],
            other: vec![],
            ..plan()
        });
        let f = |cc: u8, pts: u64| pes(VIDEO, cc, pts % PTS_WRAP, None, P, None);
        let near_wrap = PTS_WRAP - 3600;
        assert!(h.filter(&chunk(&[f(0, near_wrap)])).is_none());
        // Natural continuation across the wrap releases as usual.
        let out = h
            .filter(&chunk(&[f(1, PTS_WRAP + 3600)]))
            .expect("across the wrap");
        assert_eq!(pids_and_pts(out.data()), vec![(VIDEO, Some(near_wrap))]);
        // The loop: back 10 s from just after the wrap, so before the wrap again.
        let back = PTS_WRAP + 3600 - 10 * 90_000;
        let out = h.filter(&chunk(&[f(2, back)])).expect("the loop releases");
        assert_eq!(pids_and_pts(out.data()), vec![(VIDEO, Some(3600))]);
        let out = h.filter(&chunk(&[f(3, back + 3600)])).expect("and goes on");
        assert_eq!(pids_and_pts(out.data()), vec![(VIDEO, Some(back))]);
    }

    #[test]
    fn holdback_follows_a_timeline_that_jumps_back() {
        // A looping file on air: after 20 s the PTS starts over. The pictures of the new pass
        // are not part of the held group; holding them would hold the video (and the PCR on
        // its PID) until the PTS passes the old one again.
        let mut h = Holdback::new(&EsPlan {
            other: vec![],
            ..plan()
        });
        let f = |cc: u8, pts: u64| pes(VIDEO, cc, pts, None, P, Some(pts * 300));
        let a = |cc: u8, pts: u64| pes(AUDIO, cc, pts, None, P, None);
        let before = 20 * 90_000;
        assert!(h.filter(&chunk(&[f(0, before), a(0, before)])).is_none());
        // The old audio frame goes out with the old picture, before the new picture (whose
        // PCR would otherwise come before it).
        let out = h.filter(&chunk(&[f(1, 3600)])).expect("the old timeline");
        assert_eq!(
            pids_and_pts(out.data()),
            vec![(VIDEO, Some(before)), (AUDIO, Some(before))]
        );
        for (cc, frame) in (2..10).zip(2..) {
            let out = h
                .filter(&chunk(&[f(cc, frame * 3600)]))
                .expect("every new picture releases the one before");
            assert_eq!(
                pids_and_pts(out.data()),
                vec![(VIDEO, Some((frame - 1) * 3600))]
            );
        }
        // A forward jump releases as before.
        let out = h.filter(&chunk(&[f(10, before * 3)])).expect("forward");
        assert_eq!(pids_and_pts(out.data()), vec![(VIDEO, Some(9 * 3600))]);
    }
}
