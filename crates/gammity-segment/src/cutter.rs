//! [`Cutter`]: cuts the outgoing transport stream of a stream into segments (AD-5).
//!
//! The cutter is fed the chunks of the stream bus in order and hands out finished
//! [`Segment`]s:
//!
//! - With video, a segment ends at the first video keyframe (IDR, IRAP, MPEG-2 I picture or a
//!   PES with `random_access_indicator`) once the segment is at least the target duration
//!   long. Without a keyframe the segment is cut at the next video PES start once it reaches
//!   the hard limit (twice the target).
//! - Without video (radio) a segment ends at the first audio PES start once it is at least the
//!   target duration long.
//! - Durations come from the PTS of the frames the segments start with, falling back to the
//!   PCR and, as a last resort, the arrival time of the chunks.
//! - Every segment starts with the latest PAT and PMT packets of the stream (see
//!   [`crate::psi`]), so it can be decoded on its own.
//! - A source discontinuity (`discontinuity_indicator` on the PCR PID, which the stream task
//!   sets on an input switch, or a jump of the PCR or PTS) closes the segment in progress;
//!   the next segment starts at the next keyframe of the new timeline and is flagged as
//!   discontinuous.
//!
//! - In grid mode ([`CutterConfig::with_grid`], ABR ladders, AD-36) a segment ends at the
//!   first video keyframe whose PTS lies in a later cell of the grid of `target` long cells
//!   on the 33-bit PTS timeline (cell = PTS / target), instead of "target after the previous
//!   cut". Renditions of one transcoder have their keyframes at the same PTS, so they are cut
//!   at the same points whatever chunks they were fed in. The grid restarts at the PTS wrap
//!   (every 26.5 hours): the segment over the wrap is shorter, in every rendition alike.
//!
//! Segment data are zero-copy slices of the bus chunks (`Bytes`); only the PSI header of a
//! segment is a separate buffer, shared by all segments until the PAT/PMT change.
//!
//! The cutter is reusable: the DASH packager can remux the same segments (same cut points),
//! and the preview can take the latest keyframe fragment ([`Cutter::keyframe_fragment`]).

use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{FrameInfo, KeyframeScanner, Pcr, PesHeader, TsPacket};

use crate::psi::{ProgramInfo, PsiTracker};

/// Ticks per second of the PTS clock.
pub const PTS_HZ: u64 = 90_000;
/// PTS values wrap at 2^33.
const PTS_MASK: u64 = (1 << 33) - 1;
/// PCR values wrap at 2^33 * 300.
const PCR_WRAP: u64 = (1 << 33) * 300;
/// A PCR that moves more than this between two PCR packets is a timeline jump (PCRs come at
/// least every 100 ms in a conforming stream).
const PCR_JUMP_27MHZ: u64 = 2 * 27_000_000;
/// A clock PTS/DTS that moves forward more than this from the previous one is a jump.
const PTS_JUMP_FORWARD: u64 = 5 * PTS_HZ;
/// A clock PTS/DTS that moves backward more than this is a jump (B-frame reordering moves
/// the PTS back by a few frames only, and the DTS is used when present).
const PTS_JUMP_BACKWARD: u64 = PTS_HZ;
/// Slack when comparing a segment's length with the target (5 ms).
const TOLERANCE_90K: u64 = 450;
/// A keyframe this close to a split point (SCTE-35 splice point) is cut at (250 ms).
const SPLIT_TOLERANCE_90K: u64 = 22_500;
/// A split never leaves a segment shorter than this (1 s).
const SPLIT_MIN_90K: u64 = PTS_HZ;
/// Split points kept at most.
const MAX_SPLIT_POINTS: usize = 16;
/// Grid mode: a keyframe this little before a grid line counts as on it (timestamp rounding
/// of frame rates such as 30000/1001; 5 ms).
const GRID_SLACK_90K: u64 = 450;

/// Settings of a [`Cutter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutterConfig {
    /// Target segment duration.
    pub target: Duration,
    /// Target part duration (LL-HLS, AD-28); `None` cuts no parts. Parts only change what
    /// [`Cutter::push_cuts`] reports, never where segments are cut.
    pub part: Option<Duration>,
    /// Grid mode (ABR ladders, AD-36): cut at the first keyframe in a later cell of the
    /// `target` grid on the PTS timeline (see the module documentation).
    pub grid: bool,
}

impl CutterConfig {
    /// A cutter aiming at `target` long segments.
    #[must_use]
    pub fn new(target: Duration) -> Self {
        Self {
            target,
            part: None,
            grid: false,
        }
    }

    /// The same settings in grid mode (see [`Self::grid`]).
    #[must_use]
    pub fn with_grid(self) -> Self {
        Self { grid: true, ..self }
    }

    /// The grid cell of `pts` (grid mode).
    fn grid_cell(&self, pts: u64) -> u64 {
        ((pts & PTS_MASK) + GRID_SLACK_90K).min(PTS_MASK) / self.target_90k()
    }

    /// The same settings with parts of (at least) `part` each.
    #[must_use]
    pub fn with_part(self, part: Duration) -> Self {
        Self {
            part: Some(part),
            ..self
        }
    }

    fn target_90k(&self) -> u64 {
        duration_to_90k(self.target).max(1)
    }

    fn part_90k(&self) -> Option<u64> {
        self.part.map(|p| duration_to_90k(p).max(1))
    }

    /// Segments without a keyframe are cut at the next video PES start after this.
    fn hard_limit_90k(&self) -> u64 {
        self.target_90k() * 2
    }

    /// Last resort when the cut points never come (video PID silent, broken timestamps):
    /// cut at a packet boundary after this much stream or wall-clock time.
    fn emergency_90k(&self) -> u64 {
        self.target_90k() * 4
    }
}

/// A finished segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The data: the PAT/PMT packets first, then the stream packets. Whole TS packets.
    pub parts: Vec<Bytes>,
    /// Total length in bytes.
    pub len: usize,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u64,
    /// PTS of the first frame (video, or audio for radio), if known.
    pub start_pts: Option<u64>,
    /// The segment starts a new timeline (input switch, source discontinuity, lost data).
    pub discontinuity: bool,
    /// The segment starts with a video keyframe (false for radio and forced cuts).
    pub keyframe: bool,
}

impl Segment {
    /// The duration.
    #[must_use]
    pub fn duration(&self) -> Duration {
        Duration::from_micros(self.duration_90k * 1_000_000 / PTS_HZ)
    }

    /// The duration in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        self.duration_90k as f64 / PTS_HZ as f64
    }

    /// Number of TS packets.
    #[must_use]
    pub fn packet_count(&self) -> usize {
        self.len / TS_PACKET_SIZE
    }

    /// Copies the segment into one contiguous buffer (tests, small consumers).
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.len);
        for p in &self.parts {
            v.extend_from_slice(p);
        }
        v
    }
}

/// A part of the segment in progress (LL-HLS, AD-28), reported by [`Cutter::push_cuts`] as it
/// closes.
///
/// A part closes at the first video access-unit start (a PES start on the video PID) at or
/// after the part target (radio: the first audio PES start), and always with its segment.
/// Its data are zero-copy slices of the same buffers the segment holds; the parts of a
/// segment, concatenated in order, are exactly the segment's bytes (part 0 starts with the
/// PAT/PMT header), and their durations add up to the segment's duration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Index of the part within its segment, from 0.
    pub index: u32,
    /// The data: whole TS packets.
    pub parts: Vec<Bytes>,
    /// Total length in bytes.
    pub len: usize,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u64,
    /// The part starts with a video keyframe (radio: always true, every audio frame
    /// decodes on its own).
    pub independent: bool,
    /// The segment of this part starts a new timeline (its `discontinuity` flag), known
    /// from its first part on.
    pub discontinuity: bool,
    /// PTS of the first frame of the part's segment (its `start_pts`), if known: the same in
    /// every part of a segment, so the segment can be numbered at its first part.
    pub segment_start_pts: Option<u64>,
}

impl Part {
    /// Copies the part into one contiguous buffer (tests, small consumers).
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.len);
        for p in &self.parts {
            v.extend_from_slice(p);
        }
        v
    }
}

/// What [`Cutter::push_cuts`] reports, in stream order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cut {
    /// A part of the segment in progress closed.
    Part(Part),
    /// A segment closed (after its last part).
    Segment(Segment),
}

/// Where the cutter reports what it cut. Implemented for `Vec<Segment>` (segments only:
/// the part logic compiles away) and `Vec<Cut>`.
trait Sink {
    /// Whether this sink takes parts.
    const PARTS: bool;
    fn segment(&mut self, segment: Segment);
    fn part(&mut self, part: Part);
}

impl Sink for Vec<Segment> {
    const PARTS: bool = false;
    fn segment(&mut self, segment: Segment) {
        self.push(segment);
    }
    fn part(&mut self, _part: Part) {}
}

impl Sink for Vec<Cut> {
    const PARTS: bool = true;
    fn segment(&mut self, segment: Segment) {
        self.push(Cut::Segment(segment));
    }
    fn part(&mut self, part: Part) {
        self.push(Cut::Part(part));
    }
}

/// A moment on the stream's clocks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TimePoint {
    /// PTS (90 kHz).
    pts: Option<u64>,
    /// PCR (27 MHz).
    pcr: Option<u64>,
    /// Arrival time.
    recv: Option<Instant>,
}

/// Forward distance from `a` to `b` on the 90 kHz clock, using the best clock both share.
/// `None` when the best shared clock goes backwards.
fn span(a: &TimePoint, b: &TimePoint) -> Option<u64> {
    if let (Some(x), Some(y)) = (a.pts, b.pts) {
        let d = y.wrapping_sub(x) & PTS_MASK;
        return (d < 1 << 32).then_some(d);
    }
    if let (Some(x), Some(y)) = (a.pcr, b.pcr) {
        let d = (y + PCR_WRAP - x) % PCR_WRAP;
        return (d < PCR_WRAP / 2).then_some(d / 300);
    }
    if let (Some(x), Some(y)) = (a.recv, b.recv) {
        return Some(duration_to_90k(y.saturating_duration_since(x)));
    }
    None
}

fn duration_to_90k(d: Duration) -> u64 {
    u64::try_from(d.as_micros() * u128::from(PTS_HZ) / 1_000_000).unwrap_or(u64::MAX)
}

/// The segment being built.
#[derive(Debug, Default)]
struct Builder {
    /// Stream packets (no PSI header), slices of bus chunks.
    parts: Vec<Bytes>,
    len: usize,
    /// PAT/PMT packets the segment will start with.
    psi: Bytes,
    started: bool,
    start: TimePoint,
    /// Highest PTS on the clock PID since the start, as distance from `start.pts`.
    max_pts_offset: Option<u64>,
    keyframe: bool,
    discontinuity: bool,
    /// Wall-clock time during which data arrived since the start (gaps of a second or more
    /// in the input are left out, so a stalled source does not count).
    active_90k: u64,
    /// Parts (only when they are reported): offset in `parts` where the current part starts.
    part_offset: usize,
    /// Where the current part starts on the clocks.
    part_start: TimePoint,
    /// Index of the current part.
    part_index: u32,
    /// The current part starts with a keyframe (or the stream is radio).
    part_independent: bool,
    /// Sum of the durations of the parts reported for this segment.
    parts_90k: u64,
}

impl Builder {
    fn push(&mut self, data: Bytes) {
        self.len += data.len();
        self.parts.push(data);
    }

    /// Removes and returns the parts from byte `at` on (zero-copy).
    fn split_off(&mut self, at: usize) -> Vec<Bytes> {
        let at = at.min(self.len);
        let mut acc = 0;
        let mut index = self.parts.len();
        for (i, part) in self.parts.iter_mut().enumerate() {
            if acc + part.len() > at {
                if at > acc {
                    let tail = part.split_off(at - acc);
                    let mut rest = self.parts.split_off(i + 1);
                    rest.insert(0, tail);
                    self.len = at;
                    return rest;
                }
                index = i;
                break;
            }
            acc += part.len();
        }
        let rest = self.parts.split_off(index);
        self.len = at;
        rest
    }

    /// The bytes `from..to` as zero-copy slices.
    fn slice(&self, from: usize, to: usize) -> Vec<Bytes> {
        let mut out = Vec::new();
        let mut acc = 0;
        for part in &self.parts {
            let end = acc + part.len();
            if end > from && acc < to {
                let a = from.saturating_sub(acc);
                let b = (to - acc).min(part.len());
                out.push(part.slice(a..b));
            }
            if end >= to {
                break;
            }
            acc = end;
        }
        out
    }

    /// The parts from byte `at` on, without removing them.
    fn slice_from(&self, at: usize) -> Vec<Bytes> {
        let mut out = Vec::new();
        let mut acc = 0;
        for part in &self.parts {
            let end = acc + part.len();
            if end > at {
                out.push(part.slice(at.saturating_sub(acc)..));
            }
            acc = end;
        }
        out
    }
}

/// A video PES start that may become a cut point once the scanner has judged it.
#[derive(Debug, Clone)]
struct Candidate {
    offset: usize,
    at: TimePoint,
    psi: Bytes,
}

/// Cuts a stream into segments; see the module documentation.
#[derive(Debug)]
pub struct Cutter {
    cfg: CutterConfig,
    psi: PsiTracker,
    program: Option<ProgramInfo>,
    scanner: Option<KeyframeScanner>,
    cur: Builder,
    /// The next segment that starts gets the discontinuity flag.
    pending_discontinuity: bool,
    last_pcr: Option<Pcr>,
    /// Latest values of the clocks.
    now: TimePoint,
    /// Latest DTS (or PTS) on the clock PID, for jump detection.
    last_clock: Option<u64>,
    /// Estimated duration of one frame (or audio PES) on the clock PID.
    frame_90k: u64,
    candidate: Option<Candidate>,
    /// Offset in `cur` of the latest keyframe PES start.
    keyframe_offset: Option<usize>,
    /// A segment was started at least once (a discontinuity before that is not flagged).
    started_once: bool,
    /// PTS values to cut at when a keyframe is there (SCTE-35 splice points).
    split_points: Vec<u64>,
}

impl Cutter {
    /// A cutter with the given settings.
    #[must_use]
    pub fn new(cfg: CutterConfig) -> Self {
        Self {
            cfg,
            psi: PsiTracker::new(),
            program: None,
            scanner: None,
            cur: Builder::default(),
            pending_discontinuity: false,
            last_pcr: None,
            now: TimePoint::default(),
            last_clock: None,
            frame_90k: 0,
            candidate: None,
            keyframe_offset: None,
            started_once: false,
            split_points: Vec::new(),
        }
    }

    /// Asks for a cut at `pts` (an SCTE-35 splice point): the first keyframe within 250 ms
    /// of it starts a new segment, even before the target duration, as long as the segment
    /// in progress is at least one second long. Without a keyframe there no cut is made.
    pub fn add_split_point(&mut self, pts: u64) {
        let pts = pts & PTS_MASK;
        if self.split_points.contains(&pts) {
            return;
        }
        if self.split_points.len() == MAX_SPLIT_POINTS {
            self.split_points.remove(0);
        }
        self.split_points.push(pts);
    }

    /// Whether a keyframe at `pts` is a split point; forgets the split points it reached
    /// or passed.
    fn split_due(&mut self, pts: Option<u64>) -> bool {
        let Some(pts) = pts else {
            return false;
        };
        let mut due = false;
        self.split_points.retain(|&s| {
            let ahead = s.wrapping_sub(pts) & PTS_MASK; // split point after the keyframe
            let behind = pts.wrapping_sub(s) & PTS_MASK; // split point before it
            if ahead <= SPLIT_TOLERANCE_90K || behind <= SPLIT_TOLERANCE_90K {
                due = true;
                return false;
            }
            // Keep points that are still ahead (within half the clock range).
            ahead < 1 << 32
        });
        due
    }

    /// The settings.
    #[must_use]
    pub fn config(&self) -> &CutterConfig {
        &self.cfg
    }

    /// The program being segmented, once its PMT was seen.
    #[must_use]
    pub fn program(&self) -> Option<&ProgramInfo> {
        self.program.as_ref()
    }

    /// The latest PAT and PMT packets (empty until both are known).
    #[must_use]
    pub fn psi_packets(&self) -> Bytes {
        self.psi.packets()
    }

    /// Bytes held by the segment in progress (including the data before its first keyframe).
    #[must_use]
    pub fn pending_bytes(&self) -> usize {
        self.cur.len
    }

    /// The latest keyframe and everything after it that has arrived so far, preceded by the
    /// PAT/PMT packets: enough for a decoder to produce one picture (the JPEG preview). At
    /// most `max_bytes` of stream data are returned. All PIDs are included; filter on
    /// [`ProgramInfo::video_pid`] if needed. `None` until a keyframe was seen in the segment
    /// in progress.
    #[must_use]
    pub fn keyframe_fragment(&self, max_bytes: usize) -> Option<Vec<Bytes>> {
        let offset = self.keyframe_offset?;
        if !self.cur.started || self.cur.psi.is_empty() {
            return None;
        }
        let mut out = vec![self.cur.psi.clone()];
        let mut budget = max_bytes - max_bytes % TS_PACKET_SIZE;
        for part in self.cur.slice_from(offset) {
            if budget == 0 {
                break;
            }
            let take = part.len().min(budget);
            budget -= take;
            out.push(part.slice(..take));
        }
        Some(out)
    }

    /// Feeds the next chunk of the stream (whole TS packets) that arrived at `recv`. Finished
    /// segments are appended to `finished`. No parts are reported, even with
    /// [`CutterConfig::part`] set (use [`Self::push_cuts`] for those).
    pub fn push(&mut self, data: &Bytes, recv: Instant, finished: &mut Vec<Segment>) {
        self.push_into(data, recv, finished);
    }

    /// [`Self::push`] that also reports the parts (LL-HLS, AD-28) when [`CutterConfig::part`]
    /// is set: every part is appended as it closes, and the last part of a segment comes
    /// right before the segment itself. Without a part target only segments are appended.
    /// Use either this or [`Self::push`] on one cutter, not both.
    pub fn push_cuts(&mut self, data: &Bytes, recv: Instant, out: &mut Vec<Cut>) {
        self.push_into(data, recv, out);
    }

    fn push_into<O: Sink>(&mut self, data: &Bytes, recv: Instant, finished: &mut O) {
        let data = data.slice(..data.len() - data.len() % TS_PACKET_SIZE);
        if data.is_empty() {
            return;
        }
        let base = self.cur.len;
        self.cur.push(data.clone());
        if let Some(prev) = self.now.recv {
            let gap = recv.saturating_duration_since(prev);
            if gap < Duration::from_secs(1) && self.cur.started {
                self.cur.active_90k += duration_to_90k(gap);
            }
        }
        self.now.recv = Some(recv);
        // Bytes removed from the front of the segment in progress while handling this chunk.
        let mut shift = 0;
        for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
            shift += self.packet(raw, base + i * TS_PACKET_SIZE - shift, finished);
        }
        if !self.cur.started && self.candidate.is_none() {
            // Nothing to start from yet: do not keep data that can never be used.
            self.cur.split_off(0);
            self.cur = Builder::default();
        }
    }

    /// Signals a gap in the input (the bus dropped chunks): the segment in progress is
    /// closed where it is and the next one starts at a keyframe with the discontinuity flag.
    pub fn discontinuity(&mut self, finished: &mut Vec<Segment>) {
        let end = self.cur.len;
        self.break_timeline(end, finished);
    }

    /// [`Self::discontinuity`] for a cutter fed with [`Self::push_cuts`]: the last part of the
    /// segment in progress is reported before the segment.
    pub fn discontinuity_cuts(&mut self, out: &mut Vec<Cut>) {
        let end = self.cur.len;
        self.break_timeline(end, out);
    }

    /// Handles one packet at byte `offset` of the segment in progress. Returns how many bytes
    /// were removed from the front of the segment in progress (by a cut or a trim).
    fn packet<O: Sink>(
        &mut self,
        raw: &[u8; TS_PACKET_SIZE],
        start_offset: usize,
        finished: &mut O,
    ) -> usize {
        let mut offset = start_offset;
        let packet = TsPacket::new(raw);
        let pid = packet.pid();
        if self.psi.is_psi_pid(pid) && self.psi.push(raw) {
            self.on_program_change();
        }

        // Timeline breaks: the discontinuity flag on the PCR PID, or a PCR jump.
        if self.program.is_some_and(|p| p.pcr_pid == Some(pid)) {
            let flagged = packet.discontinuity();
            if flagged {
                offset -= self.break_timeline(offset, finished);
            }
            if let Some(pcr) = packet.pcr() {
                if !flagged
                    && let Some(last) = self.last_pcr
                    && pcr.ticks_since(last) > PCR_JUMP_27MHZ
                {
                    offset -= self.break_timeline(offset, finished);
                }
                self.last_pcr = Some(pcr);
                self.now.pcr = Some(pcr.to_27mhz() % PCR_WRAP);
            }
        }
        let Some(program) = self.program else {
            return start_offset - offset;
        };

        let clock_pid = program.video_pid.or(program.audio_pid);
        let mut pes_pts = None;
        if packet.pusi() && Some(pid) == clock_pid {
            let header = packet.payload().and_then(|p| PesHeader::parse(p).ok());
            pes_pts = header.as_ref().and_then(|h| h.pts);
            if let Some(clock) = header.as_ref().and_then(|h| h.dts.or(h.pts)) {
                offset -= self.on_clock(clock, offset, finished);
            }
            if let Some(pts) = pes_pts {
                self.now.pts = Some(pts);
                self.track_max_pts(pts);
            }
        }

        if Some(pid) == program.video_pid {
            offset -= self.video_packet(&packet, pes_pts, offset, finished);
        } else if program.video_pid.is_none() && Some(pid) == program.audio_pid && packet.pusi() {
            offset -= self.time_candidate(pes_pts, offset, finished);
            self.part_boundary(pes_pts, offset, finished);
        }
        offset -= self.emergency(offset, finished);
        start_offset - offset
    }

    fn on_program_change(&mut self) {
        self.program = self.psi.program().copied();
        let codec = self.program.and_then(|p| p.video).map(|(_, c)| c);
        if self.scanner.as_ref().map(KeyframeScanner::codec) != codec {
            self.scanner = codec.map(KeyframeScanner::new);
        }
        self.candidate = None;
        self.last_clock = None;
    }

    /// A new DTS/PTS on the clock PID: detects jumps and estimates the frame duration.
    fn on_clock<O: Sink>(&mut self, clock: u64, offset: usize, finished: &mut O) -> usize {
        let mut removed = 0;
        if let Some(last) = self.last_clock {
            let forward = clock.wrapping_sub(last) & PTS_MASK;
            let backward = last.wrapping_sub(clock) & PTS_MASK;
            if forward > PTS_JUMP_FORWARD && backward > PTS_JUMP_BACKWARD {
                removed = self.break_timeline(offset, finished);
            } else if forward > 0 && forward < PTS_HZ {
                self.frame_90k = forward;
            }
        }
        self.last_clock = Some(clock);
        removed
    }

    fn track_max_pts(&mut self, pts: u64) {
        if !self.cur.started {
            return;
        }
        if let Some(start) = self.cur.start.pts {
            let d = pts.wrapping_sub(start) & PTS_MASK;
            if d < 1 << 32 {
                self.cur.max_pts_offset = Some(self.cur.max_pts_offset.map_or(d, |m| m.max(d)));
            }
        }
    }

    fn at(&self, pts: Option<u64>) -> TimePoint {
        TimePoint {
            pts,
            pcr: self.now.pcr,
            recv: self.now.recv,
        }
    }

    /// A packet of the video PID.
    fn video_packet<O: Sink>(
        &mut self,
        packet: &TsPacket<'_>,
        pes_pts: Option<u64>,
        offset: usize,
        finished: &mut O,
    ) -> usize {
        let mut removed = 0;
        if packet.pusi() {
            if self.scanner.is_none() {
                // A codec the scanner does not know: cut on time at PES starts.
                let removed = self.time_candidate(pes_pts, offset, finished);
                self.part_boundary(pes_pts, offset - removed, finished);
                return removed;
            }
            let at = self.at(pes_pts);
            if self.cur.started {
                if let Some(elapsed) = span(&self.cur.start, &at)
                    && elapsed >= self.cfg.hard_limit_90k()
                {
                    let psi = self.psi.packets();
                    removed = self.cut(offset, Some((at, false, psi)), elapsed, finished);
                }
            } else {
                // Waiting for the first keyframe: only keep data from this PES start on.
                removed = self.trim(offset);
            }
            self.candidate = Some(Candidate {
                offset: offset - removed,
                at,
                psi: self.psi.packets(),
            });
            // Before the scanner judges this PES: a keyframe found in its first packet must
            // see the part that starts here.
            self.part_boundary(pes_pts, offset - removed, finished);
        }
        if let Some(scanner) = &mut self.scanner
            && let Some(info) = scanner.push(packet)
            && is_cut_point(&info)
        {
            removed += self.on_keyframe(finished);
        }
        removed
    }

    /// The scanner judged the current video PES to be a keyframe.
    fn on_keyframe<O: Sink>(&mut self, finished: &mut O) -> usize {
        let Some(c) = self.candidate.take() else {
            return 0;
        };
        if c.psi.is_empty() {
            return 0;
        }
        if !self.cur.started {
            let removed = self.trim(c.offset);
            self.start(c.at, true, c.psi);
            self.keyframe_offset = Some(0);
            return removed;
        }
        let split = self.split_due(c.at.pts);
        let due = |elapsed: u64| match (self.cfg.grid, self.cur.start.pts, c.at.pts) {
            (true, Some(start), Some(pts)) => self.cfg.grid_cell(pts) != self.cfg.grid_cell(start),
            _ => elapsed + TOLERANCE_90K >= self.cfg.target_90k(),
        };
        let removed = match span(&self.cur.start, &c.at) {
            Some(elapsed) if due(elapsed) => {
                self.cut(c.offset, Some((c.at, true, c.psi)), elapsed, finished)
            }
            Some(elapsed) if split && elapsed >= SPLIT_MIN_90K => {
                self.cut(c.offset, Some((c.at, true, c.psi)), elapsed, finished)
            }
            Some(_) => {
                self.keyframe_offset = Some(c.offset);
                if c.offset == self.cur.part_offset {
                    self.cur.part_independent = true;
                }
                return 0;
            }
            None => {
                // The PTS went backwards without any flag: a new timeline.
                let duration = self.fallback_duration();
                self.pending_discontinuity = true;
                self.cut(c.offset, Some((c.at, true, c.psi)), duration, finished)
            }
        };
        self.keyframe_offset = Some(0);
        removed
    }

    /// A PES start where a radio stream (or video the scanner cannot judge) may be cut.
    fn time_candidate<O: Sink>(
        &mut self,
        pes_pts: Option<u64>,
        offset: usize,
        finished: &mut O,
    ) -> usize {
        let psi = self.psi.packets();
        if psi.is_empty() {
            return 0;
        }
        let at = self.at(pes_pts);
        if !self.cur.started {
            let removed = self.trim(offset);
            self.start(at, false, psi);
            return removed;
        }
        match span(&self.cur.start, &at) {
            Some(elapsed) if elapsed + TOLERANCE_90K >= self.cfg.target_90k() => {
                self.cut(offset, Some((at, false, psi)), elapsed, finished)
            }
            _ => 0,
        }
    }

    /// Cuts at the current packet when no regular cut point came for far too long.
    fn emergency<O: Sink>(&mut self, offset: usize, finished: &mut O) -> usize {
        if !self.cur.started {
            return 0;
        }
        let pcr_only = |t: &TimePoint| TimePoint { pts: None, ..*t };
        let by_pcr = span(&pcr_only(&self.cur.start), &pcr_only(&self.now))
            .filter(|_| self.cur.start.pcr.is_some() && self.now.pcr.is_some());
        let by_wall = self.cur.active_90k;
        let limit = self.cfg.emergency_90k();
        if by_pcr.unwrap_or(0) < limit && by_wall < limit {
            return 0;
        }
        let psi = self.psi.packets();
        let at = self.at(None);
        self.cut(
            offset,
            Some((at, false, psi)),
            by_pcr.unwrap_or(by_wall),
            finished,
        )
    }

    /// Ends the current timeline at `offset`: the segment in progress is closed there and
    /// the next segment (from the next keyframe) is flagged as discontinuous.
    fn break_timeline<O: Sink>(&mut self, offset: usize, finished: &mut O) -> usize {
        let removed = if self.cur.started {
            let duration = self.fallback_duration();
            self.cut(offset, None, duration, finished)
        } else {
            self.trim(offset)
        };
        if self.started_once {
            self.pending_discontinuity = true;
        }
        self.last_pcr = None;
        self.last_clock = None;
        self.now.pts = None;
        removed
    }

    /// The duration of the segment in progress when it ends without a known next start:
    /// up to the end of its last frame, else by PCR or arrival time.
    fn fallback_duration(&self) -> u64 {
        if let Some(max) = self.cur.max_pts_offset {
            return max + self.frame_90k;
        }
        let no_pts = |t: &TimePoint| TimePoint { pts: None, ..*t };
        span(&no_pts(&self.cur.start), &no_pts(&self.now)).unwrap_or(0)
    }

    /// Starts the segment in progress (which must hold the data from the cut point on).
    fn start(&mut self, at: TimePoint, keyframe: bool, psi: Bytes) {
        self.cur.started = true;
        self.cur.start = at;
        self.cur.keyframe = keyframe;
        self.cur.psi = psi;
        self.cur.discontinuity = std::mem::take(&mut self.pending_discontinuity);
        self.cur.max_pts_offset = at.pts.map(|_| 0);
        self.cur.part_offset = 0;
        self.cur.part_start = self.decode_point(at);
        self.cur.part_index = 0;
        self.cur.part_independent = keyframe || self.radio();
        self.cur.parts_90k = 0;
        self.started_once = true;
    }

    /// `at` on the decode clock: parts are timed by the DTS of the frames they start with
    /// (frames come in decode order; with B-frames the PTS jumps back and forth). Only for a
    /// point at a PES start (one with a PTS): its DTS (or PTS) is then `last_clock`.
    fn decode_point(&self, at: TimePoint) -> TimePoint {
        TimePoint {
            pts: at.pts.and(self.last_clock),
            ..at
        }
    }

    /// The program has no video: every audio frame decodes on its own.
    fn radio(&self) -> bool {
        self.program.is_some_and(|p| p.video_pid.is_none())
    }

    /// A PES start on the clock PID at `offset` of the started segment in progress: closes
    /// the current part there once it is at least the part target long. Only when parts are
    /// reported; never changes the segment cut decisions.
    fn part_boundary<O: Sink>(&mut self, pes_pts: Option<u64>, offset: usize, out: &mut O) {
        if !O::PARTS || !self.cur.started || offset <= self.cur.part_offset {
            return;
        }
        let Some(target) = self.cfg.part_90k() else {
            return;
        };
        let at = self.decode_point(self.at(pes_pts));
        let Some(elapsed) = span(&self.cur.part_start, &at) else {
            return;
        };
        if elapsed + TOLERANCE_90K < target {
            return;
        }
        let part = self.part_until(offset, elapsed);
        out.part(part);
        self.cur.parts_90k += elapsed;
        self.cur.part_index += 1;
        self.cur.part_offset = offset;
        self.cur.part_start = at;
        self.cur.part_independent = self.radio();
    }

    /// The current part of the segment in progress, up to byte `end`, lasting `duration`.
    fn part_until(&self, end: usize, duration: u64) -> Part {
        let b = &self.cur;
        let mut parts = Vec::with_capacity(4);
        let mut len = end - b.part_offset;
        if b.part_index == 0 {
            parts.push(b.psi.clone());
            len += b.psi.len();
        }
        parts.extend(b.slice(b.part_offset, end));
        Part {
            index: b.part_index,
            parts,
            len,
            duration_90k: duration,
            independent: b.part_independent,
            discontinuity: b.discontinuity,
            segment_start_pts: b.start.pts,
        }
    }

    /// Drops the data before `at` from the (not yet started) segment in progress.
    fn trim(&mut self, at: usize) -> usize {
        let tail = self.cur.split_off(at);
        self.cur.parts = tail;
        self.cur.len = self.cur.parts.iter().map(Bytes::len).sum();
        self.candidate = None;
        self.keyframe_offset = None;
        at
    }

    /// Closes the segment in progress at byte `at` with `duration`, and continues with the
    /// rest, started at `next` when given.
    fn cut<O: Sink>(
        &mut self,
        at: usize,
        next: Option<(TimePoint, bool, Bytes)>,
        duration: u64,
        finished: &mut O,
    ) -> usize {
        let end = at.min(self.cur.len);
        if O::PARTS
            && self.cfg.part.is_some()
            && self.cur.started
            && !self.cur.psi.is_empty()
            && end > self.cur.part_offset
        {
            // The last part closes with the segment (nothing is left when the previous
            // part closed exactly here).
            let duration = duration.saturating_sub(self.cur.parts_90k);
            let part = self.part_until(end, duration);
            finished.part(part);
        }
        let tail = self.cur.split_off(at);
        let mut old = std::mem::take(&mut self.cur);
        self.cur.len = tail.iter().map(Bytes::len).sum();
        self.cur.parts = tail;
        self.candidate = None;
        self.keyframe_offset = None;
        if old.started && old.len > 0 && !old.psi.is_empty() {
            let mut parts = Vec::with_capacity(old.parts.len() + 1);
            parts.push(old.psi.clone());
            parts.append(&mut old.parts);
            finished.segment(Segment {
                parts,
                len: old.psi.len() + old.len,
                duration_90k: duration,
                start_pts: old.start.pts,
                discontinuity: old.discontinuity,
                keyframe: old.keyframe,
            });
        }
        if let Some((point, keyframe, psi)) = next
            && !psi.is_empty()
        {
            self.start(point, keyframe, psi);
        }
        at
    }
}

fn is_cut_point(info: &FrameInfo) -> bool {
    info.is_random_access_point() || info.random_access_indicator
}

#[cfg(test)]
#[path = "cutter_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cutter_grid_tests.rs"]
mod grid_tests;
