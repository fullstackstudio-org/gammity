//! SCTE-35 ad markers for the segmented outputs (HLS and DASH).
//!
//! - [`CueTracker`] reads the outgoing TS next to the [`Cutter`](crate::Cutter): it follows
//!   the PMT, reassembles the sections of the SCTE-35 PIDs and hands out every new cue
//!   ([`SegmentCue`]) with its splice PTS. An immediate cue (no splice time) takes the PTS of
//!   the latest picture. Repeats of a section are handed out once.
//! - [`CueTimeline`] places the cues on the finished segments: a cue belongs to the first
//!   segment, from the one in progress when the cue arrived on, whose PTS range holds the
//!   splice point. (Looking only forward from the arrival keeps a looping or restarted
//!   source, whose PTS values repeat, from matching an older segment.) It keeps an ad break
//!   state across segments and renders, per segment:
//!   - `cue` style: `#EXT-X-CUE-OUT:<duration>` on the segment with the out point,
//!     `#EXT-X-CUE-OUT-CONT:<elapsed>/<duration>` on the following ones, `#EXT-X-CUE-IN` on
//!     the segment with the in point (or, without an in cue, the first segment after the
//!     planned duration);
//!   - `daterange` style (RFC 8216bis section 4.4.5.1): `#EXT-X-PROGRAM-DATE-TIME` on every
//!     segment, `#EXT-X-DATERANGE` with `START-DATE`, `PLANNED-DURATION` and `SCTE35-OUT` at
//!     the out point, the same `ID` again with `DURATION` and `SCTE35-IN` at the in point,
//!     and `SCTE35-CMD` for cues that neither start nor end a break.
//! - [`event_stream`] renders the cues of a DASH period as an `EventStream` with the scheme
//!   `urn:scte:scte35:2014:xml+bin` (SCTE 214-1): one `Event` per cue, its presentation time
//!   on the period's timeline, the section in base64 inside `Signal`/`Binary`. The section's
//!   `pts_adjustment` is corrected so that its splice time is the event time on the CMAF
//!   timeline (the remux moves the timeline; see `gammity_ts::scte35::adjust_pts`).
//!
//! Program date-times are the wall clock of a segment's start: the first segment gets the
//! time it was finished minus its duration, every later segment its predecessor's time plus
//! its predecessor's duration, so they do not jitter with the arrival times; a
//! discontinuity starts over from the wall clock.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::scte35::{self, Cue, PTS_MASK, SpliceInfoSection};
use gammity_ts::{PesHeader, SectionAssembler, TsPacket};

use crate::cmaf::{CmafSegment, Period, TrackKind};
use crate::cutter::{PTS_HZ, Segment};
use crate::mpd::xs_datetime;
use crate::psi::PsiTracker;

/// Scheme of the DASH event stream.
pub const DASH_SCHEME: &str = "urn:scte:scte35:2014:xml+bin";
/// Sections compared for repeats.
const REPEAT_DEPTH: usize = 8;
/// Cues waiting for their segment at most.
const MAX_PENDING: usize = 32;
/// A cue that found no segment within this many segments after its arrival is dropped.
const PENDING_SEGMENTS: u64 = 64;

/// HLS marker styles (`ad_markers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HlsMarkers {
    /// None.
    #[default]
    None,
    /// `EXT-X-DATERANGE` with `SCTE35-*` attributes.
    Daterange,
    /// `EXT-X-CUE-OUT` / `-CONT` / `-IN`.
    Cue,
    /// Both.
    Both,
}

impl HlsMarkers {
    /// Whether this style writes `EXT-X-DATERANGE` tags.
    #[must_use]
    pub fn daterange(self) -> bool {
        matches!(self, Self::Daterange | Self::Both)
    }

    fn cue(self) -> bool {
        matches!(self, Self::Cue | Self::Both)
    }
}

/// A cue seen in the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentCue {
    /// Splice PTS (with `pts_adjustment`), or the PTS of the latest picture for an
    /// immediate cue.
    pub pts: u64,
    /// The cue had no splice time.
    pub immediate: bool,
    /// Out, in, or neither.
    pub kind: Option<Cue>,
    /// Event id.
    pub event_id: Option<u32>,
    /// The raw section.
    pub raw: Vec<u8>,
}

/// Finds the SCTE-35 cues in a TS; see the module docs.
#[derive(Debug, Default)]
pub struct CueTracker {
    psi: PsiTracker,
    pids: Vec<(u16, SectionAssembler)>,
    clock_pid: Option<u16>,
    last_pts: Option<u64>,
    repeats: VecDeque<Vec<u8>>,
}

impl CueTracker {
    /// A tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds whole TS packets; new cues are appended to `out`.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<SegmentCue>) {
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let packet = TsPacket::new(raw);
            let pid = packet.pid();
            if self.psi.is_psi_pid(pid) {
                if self.psi.push(raw) {
                    self.on_program_change();
                }
                continue;
            }
            if Some(pid) == self.clock_pid && packet.pusi() {
                if let Some(pts) = packet
                    .payload()
                    .and_then(|p| PesHeader::parse(p).ok())
                    .and_then(|h| h.pts)
                {
                    self.last_pts = Some(pts);
                }
                continue;
            }
            let Some((_, asm)) = self.pids.iter_mut().find(|(p, _)| *p == pid) else {
                continue;
            };
            let mut sections = Vec::new();
            asm.push(&packet, |s| sections.push(s.to_vec()));
            for s in sections {
                if let Some(cue) = self.section(s) {
                    out.push(cue);
                }
            }
        }
    }

    fn on_program_change(&mut self) {
        let pids: Vec<u16> = self.psi.pmt().map(scte35::pids).unwrap_or_default();
        self.pids.retain(|(p, _)| pids.contains(p));
        for p in pids {
            if !self.pids.iter().any(|(q, _)| *q == p) {
                self.pids.push((p, SectionAssembler::new()));
            }
        }
        self.clock_pid = self.psi.program().and_then(|p| p.video_pid.or(p.audio_pid));
    }

    fn section(&mut self, raw: Vec<u8>) -> Option<SegmentCue> {
        if self.repeats.contains(&raw) {
            return None;
        }
        let section = SpliceInfoSection::parse(&raw).ok()?;
        if self.repeats.len() == REPEAT_DEPTH {
            self.repeats.pop_front();
        }
        self.repeats.push_back(raw.clone());
        let timed = matches!(
            section.command(),
            Some(scte35::SpliceCommand::Insert(_) | scte35::SpliceCommand::TimeSignal(_))
        );
        if !timed {
            return None;
        }
        if let Some(scte35::SpliceCommand::Insert(i)) = section.command()
            && i.cancel
        {
            return None;
        }
        let (pts, immediate) = match section.splice_pts() {
            Some(p) => (p, false),
            None => (self.last_pts?, true),
        };
        Some(SegmentCue {
            pts,
            immediate,
            kind: section.cue(),
            event_id: section.event_id(),
            raw,
        })
    }
}

/// A cue placed in a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedCue {
    /// The cue.
    pub cue: SegmentCue,
    /// Distance of the splice point from the segment's start, 90 kHz.
    pub offset_90k: u64,
    /// For an in cue that ends a break: the break's id (`ID` of the DATERANGE), its start
    /// date and the duration from the out point.
    pub ends: Option<(String, SystemTime, u64)>,
    /// For an out cue: the DATERANGE `ID`.
    pub id: String,
}

/// What [`CueTimeline`] knows about one segment.
#[derive(Debug, Clone)]
pub struct SegmentMarks {
    /// Sequence number.
    pub sequence: u64,
    /// PTS of the segment's first frame.
    pub start_pts: Option<u64>,
    /// Duration, 90 kHz.
    pub duration_90k: u64,
    /// Wall clock of its start (`EXT-X-PROGRAM-DATE-TIME`).
    pub pdt: SystemTime,
    /// Cues whose splice point is in this segment, in order.
    pub cues: Vec<PlacedCue>,
    /// `cue` style lines before the segment.
    pub cue_tags: String,
    /// `EXT-X-DATERANGE` lines before the segment.
    pub daterange_tags: String,
}

impl SegmentMarks {
    /// The lines that go before this segment's `#EXTINF` for `style`.
    #[must_use]
    pub fn hls_lines(&self, style: HlsMarkers) -> String {
        let mut out = String::new();
        if style.daterange() {
            let _ = writeln!(out, "#EXT-X-PROGRAM-DATE-TIME:{}", xs_datetime(self.pdt));
            out.push_str(&self.daterange_tags);
        }
        if style.cue() {
            out.push_str(&self.cue_tags);
        }
        out
    }
}

/// An ad break in progress.
#[derive(Debug, Clone)]
struct Break {
    id: String,
    start: SystemTime,
    duration: Option<u64>,
    /// Timeline position of the out point.
    start_pos: u64,
}

/// A break whose planned duration is over by less than this still ends (rounding of
/// segment durations), 90 kHz.
const DURATION_SLACK: u64 = 9_000;

/// Places cues on segments and renders markers; see the module docs.
#[derive(Debug)]
pub struct CueTimeline {
    capacity: usize,
    marks: VecDeque<Arc<SegmentMarks>>,
    /// Cues not placed yet, with the sequence of the segment in progress at their arrival.
    pending: VecDeque<(SegmentCue, u64)>,
    next_sequence: Option<u64>,
    active: Option<Break>,
    /// Position of the next segment's start on the current timeline, 90 kHz.
    pos: u64,
}

/// Seconds with three decimals, as HLS writes durations.
fn secs(ticks: u64) -> String {
    let ms = (ticks * 1000 + PTS_HZ / 2) / PTS_HZ;
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

fn plus(t: SystemTime, ticks: u64) -> SystemTime {
    t + Duration::from_micros(ticks * 1_000_000 / PTS_HZ)
}

impl CueTimeline {
    /// A timeline keeping marks for the last `capacity` segments.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            marks: VecDeque::new(),
            pending: VecDeque::new(),
            next_sequence: None,
            active: None,
            pos: 0,
        }
    }

    /// Adds a cue that just arrived.
    pub fn add_cue(&mut self, cue: SegmentCue) {
        let seq = self.next_sequence.unwrap_or(0);
        if self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((cue, seq));
    }

    /// Registers a finished segment with sequence number `sequence`, finished at `now`, and
    /// places the cues that fall in it.
    pub fn on_segment(&mut self, sequence: u64, segment: &Segment, now: SystemTime) {
        if self.next_sequence.is_none() {
            // Cues that came before the first segment was finished belong to it or later.
            for (_, from) in &mut self.pending {
                *from = sequence;
            }
        }
        let duration = segment.duration_90k;
        let pdt = match self.marks.back() {
            Some(prev) if !segment.discontinuity && prev.sequence + 1 == sequence => {
                plus(prev.pdt, prev.duration_90k)
            }
            _ => now
                .checked_sub(Duration::from_micros(duration * 1_000_000 / PTS_HZ))
                .unwrap_or(now),
        };
        if segment.discontinuity || self.next_sequence.is_some_and(|n| n != sequence) {
            self.active = None;
            self.pos = 0;
        }
        let mut cues = Vec::new();
        if let Some(start) = segment.start_pts {
            let mut i = 0;
            while i < self.pending.len() {
                let (cue, from) = &self.pending[i];
                let offset = cue.pts.wrapping_sub(start) & PTS_MASK;
                if sequence + 1 >= *from && offset < duration.max(1) {
                    let (cue, _) = self.pending.remove(i).unwrap_or_else(|| unreachable!());
                    cues.push((cue, offset));
                } else if sequence > from + PENDING_SEGMENTS {
                    self.pending.remove(i);
                } else {
                    i += 1;
                }
            }
        }
        cues.sort_by_key(|(_, o)| *o);

        let mut cue_tags = String::new();
        let mut daterange_tags = String::new();
        let mut placed = Vec::new();
        let pos = self.pos;
        // The break in progress continues, or ends here by its planned duration (an in or
        // out cue in this segment ends it below).
        let ends_here = cues.iter().any(|(c, _)| c.kind.is_some());
        if let Some(b) = &self.active
            && !ends_here
        {
            let elapsed = pos.saturating_sub(b.start_pos);
            if b.duration.is_some_and(|d| elapsed + DURATION_SLACK >= d) {
                cue_tags.push_str("#EXT-X-CUE-IN\n");
                self.active = None;
            } else {
                let _ = writeln!(
                    cue_tags,
                    "#EXT-X-CUE-OUT-CONT:{}/{}",
                    secs(elapsed),
                    b.duration.map_or_else(|| "0.000".to_owned(), secs)
                );
            }
        }
        for (cue, offset) in cues {
            let at = plus(pdt, offset);
            let hex = scte35::hex(&cue.raw);
            let mut entry = PlacedCue {
                cue,
                offset_90k: offset,
                ends: None,
                id: String::new(),
            };
            match entry.cue.kind {
                Some(Cue::Out { duration: d }) => {
                    if self.active.take().is_some() {
                        cue_tags.push_str("#EXT-X-CUE-IN\n");
                    }
                    let id = format!("{}-{}", entry.cue.event_id.unwrap_or(0), entry.cue.pts);
                    let _ = match d {
                        Some(d) => writeln!(cue_tags, "#EXT-X-CUE-OUT:{}", secs(d)),
                        None => writeln!(cue_tags, "#EXT-X-CUE-OUT"),
                    };
                    let _ = write!(
                        daterange_tags,
                        "#EXT-X-DATERANGE:ID=\"{id}\",START-DATE=\"{}\"",
                        xs_datetime(at)
                    );
                    if let Some(d) = d {
                        let _ = write!(daterange_tags, ",PLANNED-DURATION={}", secs(d));
                    }
                    let _ = writeln!(daterange_tags, ",SCTE35-OUT={hex}");
                    self.active = Some(Break {
                        id: id.clone(),
                        start: at,
                        duration: d,
                        start_pos: pos + offset,
                    });
                    entry.id = id;
                }
                Some(Cue::In) => {
                    if let Some(b) = self.active.take() {
                        let length = (pos + offset).saturating_sub(b.start_pos);
                        cue_tags.push_str("#EXT-X-CUE-IN\n");
                        let _ = writeln!(
                            daterange_tags,
                            "#EXT-X-DATERANGE:ID=\"{}\",START-DATE=\"{}\",DURATION={},SCTE35-IN={hex}",
                            b.id,
                            xs_datetime(b.start),
                            secs(length)
                        );
                        entry.ends = Some((b.id, b.start, length));
                    }
                }
                None => {
                    let id = format!("cmd-{}-{}", entry.cue.event_id.unwrap_or(0), entry.cue.pts);
                    let _ = writeln!(
                        daterange_tags,
                        "#EXT-X-DATERANGE:ID=\"{id}\",START-DATE=\"{}\",SCTE35-CMD={hex}",
                        xs_datetime(at)
                    );
                    entry.id = id;
                }
            }
            placed.push(entry);
        }
        self.pos = pos + duration;
        self.marks.push_back(Arc::new(SegmentMarks {
            sequence,
            start_pts: segment.start_pts,
            duration_90k: duration,
            pdt,
            cues: placed,
            cue_tags,
            daterange_tags,
        }));
        while self.marks.len() > self.capacity {
            self.marks.pop_front();
        }
        self.next_sequence = Some(sequence + 1);
    }

    /// The marks of segment `sequence`, while kept.
    #[must_use]
    pub fn marks(&self, sequence: u64) -> Option<Arc<SegmentMarks>> {
        let first = self.marks.front()?.sequence;
        let i = usize::try_from(sequence.checked_sub(first)?).ok()?;
        self.marks
            .get(i)
            .filter(|m| m.sequence == sequence)
            .cloned()
    }

    /// The splice points of the cues still waiting for their segment (for
    /// [`Cutter::add_split_point`](crate::Cutter::add_split_point)).
    pub fn pending_points(&self) -> impl Iterator<Item = u64> + '_ {
        self.pending.iter().map(|(c, _)| c.pts)
    }
}

/// Encodes `data` as standard base64 with padding.
#[must_use]
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The `EventStream` of a DASH period (see the module docs), or an empty string when no cue
/// falls in its segments. `segments` are the period's listed segments; `marks` looks up the
/// marks of a sequence number.
pub fn event_stream(
    period: &Period,
    segments: &[&Arc<CmafSegment>],
    marks: &dyn Fn(u64) -> Option<Arc<SegmentMarks>>,
) -> String {
    let anchor = period
        .tracks
        .iter()
        .position(|t| t.kind == TrackKind::Video)
        .unwrap_or(0);
    let Some(track) = period.tracks.get(anchor) else {
        return String::new();
    };
    let ts = u64::from(track.timescale.max(1));
    let mut events = String::new();
    for s in segments {
        let Some(m) = marks(s.sequence) else { continue };
        let Some(f) = s.fragments.get(anchor) else {
            continue;
        };
        let (Some(start_pts), false) = (m.start_pts, m.cues.is_empty()) else {
            continue;
        };
        // The CMAF timeline position of the segment's first presented frame.
        let base_90k = f.base_time * PTS_HZ / ts;
        let first = base_90k + (start_pts.wrapping_sub(f.source_dts) & PTS_MASK);
        for p in &m.cues {
            let t = first + p.offset_90k;
            let mut raw = p.cue.raw.clone();
            if !p.cue.immediate {
                // Splice time = event time on the CMAF timeline.
                let delta = (t as i64) - (p.cue.pts as i64);
                let _ = scte35::adjust_pts(&mut raw, delta);
            }
            // The section's CRC tells distinct cues apart (players drop events with an id
            // they already have).
            let id = raw.len().checked_sub(4).map_or(0, |n| {
                u32::from_be_bytes([raw[n], raw[n + 1], raw[n + 2], raw[n + 3]])
            });
            let _ = write!(events, "      <Event presentationTime=\"{t}\" id=\"{id}\"");
            if let Some(Cue::Out { duration: Some(d) }) = p.cue.kind {
                let _ = write!(events, " duration=\"{d}\"");
            }
            let _ = writeln!(
                events,
                "><Signal xmlns=\"http://www.scte.org/schemas/35/2016\"><Binary>{}</Binary></Signal></Event>",
                base64(&raw)
            );
        }
    }
    if events.is_empty() {
        return events;
    }
    format!(
        "    <EventStream schemeIdUri=\"{DASH_SCHEME}\" timescale=\"{PTS_HZ}\" presentationTimeOffset=\"{}\">\n{events}    </EventStream>\n",
        period.start_90k
    )
}

#[cfg(test)]
#[path = "scte35_tests.rs"]
mod tests;
