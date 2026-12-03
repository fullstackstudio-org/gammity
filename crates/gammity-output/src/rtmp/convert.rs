//! Transport stream to FLV tags for the RTMP output (AD-24).
//!
//! [`Converter`] follows the PAT/PMT of the stream ([`PsiTracker`]), reassembles the PES
//! packets of the first video stream and of the first AAC stream ([`PesDemux`]) and turns them
//! into the tag bodies RTMP carries:
//!
//! - **Video** (H.264, H.265): access units arrive in Annex B form. Parameter sets, access
//!   unit delimiters, end-of-sequence NAL units and filler are taken out and collected; the
//!   decoder configuration record (`avcC` or `hvcC`, from `gammity_segment::cmaf`) goes into
//!   a sequence header, the rest of the access unit becomes length-prefixed NAL units
//!   (4-byte lengths) with a composition time. H.264 uses the classic FLV layout, H.265 the
//!   enhanced RTMP layout. A changed configuration (new SPS or PPS at a keyframe, another
//!   encoder after an input switch) sends a new sequence header in front of the keyframe.
//! - **AV1** (stream type 0x06 with the `AV01` registration descriptor, start-code format of
//!   the AOM specification, [`gammity_ts::av1`]): start codes and emulation prevention bytes
//!   come out, every OBU gets its size field and a temporal delimiter goes first (as ffmpeg
//!   and OBS send it). The sequence header OBU gives the `av1C` sequence header (enhanced
//!   RTMP `av01`), sent again when it changes. AV1 frames carry no composition time.
//! - **Audio**: ADTS frames become raw AAC frames; the AudioSpecificConfig of the ADTS header
//!   goes into a sequence header, again whenever it changes.
//! - **Start**: nothing is sent before the first video keyframe that has a complete decoder
//!   configuration (for streams without video: the first AAC frame); audio that comes before
//!   it is dropped. The first tags are `onMetaData`, the sequence headers and the keyframe.
//! - **Time**: the decode time stamps (33 bits, 90 kHz) are unwrapped per track onto one
//!   timeline in milliseconds that starts at zero. A step of more than 10 s forward or 1 s
//!   back on either track (an input switch) starts a new timeline for both tracks: it goes
//!   on one frame after the end of the old one, with the jumped time stamp as its origin, so
//!   the offset between audio and video of the new input is kept (lip sync). Late frames of
//!   the old timeline (the other track has not switched yet) stay on the old one. Every
//!   track's time stamps never decrease, which is all RTMP asks.
//! - **Cue points**: with [`Converter::with_cues`], every SCTE-35 cue of the stream
//!   ([`CueTracker`]) that arrives after the start becomes a [`Tag::Cue`] in front of the
//!   frames of the same chunk: an `onCuePoint` data message (name `scte35`) with the splice
//!   time on the timeline of the frames and the section in base64.
//! - **Unsupported codecs**: video other than H.264/H.265/AV1 and audio other than AAC
//!   (MPEG-2, MP2, AC-3, ...) make [`Converter::readiness`] return [`Readiness::Unsupported`]; nothing
//!   is converted until the PMT changes.
//!
//! Nothing here does I/O or panics on broken input; damaged PES packets are dropped.

use bytes::Bytes;
use gammity_rtmp::{Amf0Value, AudioPacket, DataMessage, VideoCodec, VideoFrameType, VideoPacket};
use gammity_segment::cmaf::audio::{AudioCodec, AudioConfig, Parsed, parse_frame};
use gammity_segment::cmaf::h264::{self, AvcConfig, AvcParams};
use gammity_segment::cmaf::hevc::{self, HevcConfig, HevcParams};
use gammity_segment::cmaf::nal::split_annex_b;
use gammity_segment::demux::{Pes, PesDemux};
use gammity_segment::psi::PsiTracker;
use gammity_segment::scte35::{CueTracker, SegmentCue, base64};
use gammity_ts::av1::{self, SequenceHeader};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::scte35::Cue;
use gammity_ts::{Codec, Pmt, StreamKind};

/// Largest video PES accepted (an I frame of a high-bitrate stream).
const MAX_VIDEO_PES: usize = 16 << 20;
/// Largest audio PES accepted.
const MAX_AUDIO_PES: usize = 1 << 20;
/// The mask of a 33-bit time stamp.
const MASK_33: u64 = (1 << 33) - 1;
/// A forward step of the time stamps beyond this is a jump (90 kHz: 10 s).
const JUMP_FORWARD: i64 = 900_000;
/// A backward step beyond this is a jump (90 kHz: 1 s).
const JUMP_BACK: i64 = -90_000;
/// What a jump is replaced by (90 kHz: 40 ms).
const JUMP_FILL: i64 = 3_600;
/// Largest composition time FLV can carry (signed 24 bits), in milliseconds.
const MAX_CTS_MS: i64 = 0x7F_FFFF;
/// The FourCC of HEVC, as OBS puts it in `videocodecid` of the metadata of enhanced RTMP.
const FOURCC_HVC1: f64 = 0x6876_6331 as f64;
/// The FourCC of AV1 in `videocodecid` (enhanced RTMP: the FourCC as a big-endian number).
const FOURCC_AV01: f64 = 0x6176_3031 as f64;
/// The temporal delimiter OBU that starts every AV1 frame sent.
const AV1_TEMPORAL_DELIMITER: [u8; 2] = [0x12, 0x00];

/// One message to send, in the order to send it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tag {
    /// `@setDataFrame("onMetaData", ...)`.
    Metadata(Amf0Value),
    /// A video tag body at `ts` milliseconds.
    Video { ts: u32, body: Vec<u8> },
    /// An audio tag body at `ts` milliseconds.
    Audio { ts: u32, body: Vec<u8> },
    /// An SCTE-35 cue (`onCuePoint`), sent after the frames up to `ts` milliseconds.
    Cue { ts: u32, cue: CuePoint },
}

/// What a cue is for an ad break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CueKind {
    /// A break starts.
    Out,
    /// A break ends.
    In,
    /// Neither (a time signal for something else).
    Other,
}

/// An SCTE-35 cue, ready to be sent as an `onCuePoint` data message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CuePoint {
    /// The splice time on the timeline of the frames, in milliseconds.
    pub(crate) time_ms: u32,
    /// The event id of the cue, if it has one.
    pub(crate) event_id: Option<u32>,
    pub(crate) kind: CueKind,
    /// The planned duration of a break that starts, in milliseconds.
    pub(crate) duration_ms: Option<u32>,
    /// The cue had no splice time and applies now.
    pub(crate) immediate: bool,
    /// The raw `splice_info_section`.
    pub(crate) section: Vec<u8>,
}

impl CuePoint {
    /// The data message: `onCuePoint({ name: "scte35", type: "event", time: <seconds>,
    /// parameters: { ... } })`. `rebase_ms` is subtracted from the time (a player that joined
    /// later counts from its own start).
    pub(crate) fn data(&self, rebase_ms: u32) -> DataMessage {
        let time = f64::from(self.time_ms.saturating_sub(rebase_ms)) / 1000.0;
        let mut parameters: Vec<(String, Amf0Value)> = Vec::new();
        if let Some(id) = self.event_id {
            parameters.push(("event_id".into(), Amf0Value::Number(f64::from(id))));
        }
        parameters.push((
            "cue".into(),
            Amf0Value::string(match self.kind {
                CueKind::Out => "out",
                CueKind::In => "in",
                CueKind::Other => "other",
            }),
        ));
        if let Some(ms) = self.duration_ms {
            parameters.push(("duration".into(), Amf0Value::Number(f64::from(ms) / 1000.0)));
        }
        parameters.push(("immediate".into(), Amf0Value::Boolean(self.immediate)));
        parameters.push(("scte35".into(), Amf0Value::string(base64(&self.section))));
        DataMessage::Other {
            name: "onCuePoint".into(),
            values: vec![Amf0Value::Object(vec![
                ("name".into(), Amf0Value::string("scte35")),
                ("type".into(), Amf0Value::string("event")),
                ("time".into(), Amf0Value::Number(time)),
                ("parameters".into(), Amf0Value::Object(parameters)),
            ])],
        }
    }
}

/// Whether the stream can be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Readiness {
    /// No PMT seen yet.
    Unknown,
    /// The stream has codecs RTMP cannot carry.
    Unsupported(String),
    /// H.264/H.265/AV1 and/or AAC.
    Supported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoKind {
    H264,
    H265,
    Av1,
}

impl VideoKind {
    fn flv(self) -> VideoCodec {
        match self {
            Self::H264 => VideoCodec::Avc,
            Self::H265 => VideoCodec::Hevc,
            Self::Av1 => VideoCodec::Av1,
        }
    }

    /// Whether the tag bodies use the enhanced RTMP layout.
    fn enhanced(self) -> bool {
        self != Self::H264
    }
}

/// The tracks the PMT asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plan {
    video: Option<(u16, VideoKind)>,
    audio: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Config {
    Avc(AvcConfig),
    Hevc(HevcConfig),
    /// The `av1C` record and the fields of its sequence header.
    Av1(Vec<u8>, SequenceHeader),
}

#[derive(Debug)]
struct VideoState {
    pid: u16,
    kind: VideoKind,
    avc: AvcParams,
    hevc: HevcParams,
    /// AV1: the newest sequence header OBU (section 5 layout) and its fields.
    av1: Option<(Vec<u8>, SequenceHeader)>,
    /// The configuration the last sequence header carried.
    sent: Option<Config>,
}

impl VideoState {
    fn new(pid: u16, kind: VideoKind) -> Self {
        Self {
            pid,
            kind,
            avc: AvcParams::default(),
            hevc: HevcParams::default(),
            av1: None,
            sent: None,
        }
    }

    fn config(&self) -> Option<Config> {
        match self.kind {
            VideoKind::H264 => self.avc.config().map(Config::Avc),
            VideoKind::H265 => self.hevc.config().map(Config::Hevc),
            VideoKind::Av1 => self
                .av1
                .as_ref()
                .map(|(obu, seq)| Config::Av1(av1::av1c(obu, seq), *seq)),
        }
    }
}

#[derive(Debug)]
struct AudioState {
    pid: u16,
    /// Bytes of the frame that continues in the next PES.
    carry: Vec<u8>,
    /// PTS (raw) of the first frame of `carry`'s PES and the samples sent since.
    anchor: Option<(u64, u64)>,
    /// The AudioSpecificConfig the last sequence header carried.
    sent: Option<[u8; 2]>,
}

/// Maps the 33-bit time stamps of the tracks onto one timeline (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct Clock {
    /// The raw time stamp that is zero on the timeline (before `base`).
    origin: u64,
    /// 90 kHz offset of the origin: where the previous timeline ended, plus a frame.
    base: i64,
    /// Per track (0 video, 1 audio): the last raw time stamp and its place on the timeline.
    tracks: [Option<(u64, i64)>; 2],
    /// Per track: where it was on the previous timeline, for its late frames after the
    /// other track started a new one.
    previous: [Option<(u64, i64)>; 2],
    /// The largest place handed out.
    end: i64,
    /// Last millisecond value handed out per track.
    last_ms: [i64; 2],
    jumps: u64,
}

pub(crate) fn signed33(delta: u64) -> i64 {
    let d = delta & MASK_33;
    if d >= 1 << 32 {
        d as i64 - (1 << 33)
    } else {
        d as i64
    }
}

/// Whether a step between two time stamps is media time, not a jump.
fn is_step(step: i64) -> bool {
    (JUMP_BACK..=JUMP_FORWARD).contains(&step)
}

impl Clock {
    /// Starts a timeline whose zero is `raw`, continuing after what was sent before.
    pub(crate) fn start(&mut self, raw: u64) {
        self.origin = raw & MASK_33;
        self.base = if self.end > 0 {
            self.end + JUMP_FILL
        } else {
            0
        };
        self.tracks = [None, None];
        self.previous = [None, None];
    }

    /// Starts a new timeline for both tracks at `raw` (a jump of one of them), keeping
    /// where each track was on the old one for its late frames.
    fn rebase(&mut self, raw: u64) {
        let tracks = self.tracks;
        self.start(raw);
        self.previous = tracks;
    }

    /// The place of `raw` of track `t` on the timeline (90 kHz).
    pub(crate) fn place(&mut self, t: usize, raw: u64) -> i64 {
        let raw = raw & MASK_33;
        let ext = match self.tracks[t] {
            None => {
                let from_origin = signed33(raw.wrapping_sub(self.origin));
                match self.previous[t] {
                    // Not on the new timeline but close to where the track was on the old
                    // one: a late frame from before the switch.
                    Some((last_raw, last_ext))
                        if !is_step(from_origin)
                            && is_step(signed33(raw.wrapping_sub(last_raw))) =>
                    {
                        let ext = last_ext + signed33(raw.wrapping_sub(last_raw));
                        self.previous[t] = Some((raw, ext));
                        self.end = self.end.max(ext);
                        return ext;
                    }
                    _ => self.base + from_origin,
                }
            }
            Some((last_raw, last_ext)) => {
                let step = signed33(raw.wrapping_sub(last_raw));
                if is_step(step) {
                    last_ext + step
                } else {
                    // An input switch: a new timeline for both tracks from this time stamp,
                    // so the other track keeps its offset to this one.
                    self.jumps += 1;
                    self.rebase(raw);
                    self.base
                }
            }
        };
        self.tracks[t] = Some((raw, ext));
        self.previous[t] = None;
        self.end = self.end.max(ext);
        ext
    }

    /// The millisecond value of the 90 kHz time stamp `raw` on the timeline of the frames
    /// (extrapolated from the latest frame of the video, else the audio track).
    fn splice_ms(&self, raw: u64) -> Option<u32> {
        let (last_raw, last_ext) = self.tracks[0].or(self.tracks[1])?;
        let ext = last_ext + signed33(raw.wrapping_sub(last_raw));
        Some(u32::try_from(ext.max(0) / 90).unwrap_or(u32::MAX))
    }

    /// The largest millisecond value handed out so far.
    fn now_ms(&self) -> u32 {
        u32::try_from(self.last_ms.into_iter().max().unwrap_or(0).max(0)).unwrap_or(u32::MAX)
    }

    /// The millisecond value of a place, never smaller than the track's previous one.
    fn ms(&mut self, t: usize, ext: i64) -> u32 {
        let ms = (ext.max(0) / 90).max(self.last_ms[t]);
        self.last_ms[t] = ms;
        (ms as u64 & 0xFFFF_FFFF) as u32
    }
}

/// Turns TS into FLV tags; see the module docs.
#[derive(Debug)]
pub(crate) struct Converter {
    psi: PsiTracker,
    demux: PesDemux,
    pmt: Option<Pmt>,
    readiness: Readiness,
    plan: Option<Plan>,
    video: Option<VideoState>,
    audio: Option<AudioState>,
    clock: Clock,
    /// The first tag was sent: from here, frames go out.
    started: bool,
    /// Only the PAT and PMT are followed (no connection to send to).
    idle: bool,
    pes: Vec<Pes>,
    /// Finds the SCTE-35 cues of the stream (set with [`Self::with_cues`]).
    cues: Option<CueTracker>,
    cue_buf: Vec<SegmentCue>,
    /// Video frames converted since creation.
    pub(crate) video_frames: u64,
    /// Audio frames converted since creation.
    pub(crate) audio_frames: u64,
    /// Sequence headers sent since creation.
    pub(crate) sequence_headers: u64,
}

impl Default for Converter {
    fn default() -> Self {
        Self::new()
    }
}

impl Converter {
    pub(crate) fn new() -> Self {
        Self {
            psi: PsiTracker::new(),
            demux: PesDemux::new(),
            pmt: None,
            readiness: Readiness::Unknown,
            plan: None,
            video: None,
            audio: None,
            clock: Clock::default(),
            started: false,
            idle: false,
            pes: Vec::new(),
            cues: None,
            cue_buf: Vec::new(),
            video_frames: 0,
            audio_frames: 0,
            sequence_headers: 0,
        }
    }

    /// The same converter, sending the SCTE-35 cues of the stream as [`Tag::Cue`].
    #[must_use]
    pub(crate) fn with_cues(mut self, on: bool) -> Self {
        self.cues = on.then(CueTracker::new);
        self
    }

    /// Whether the stream can be sent, as far as the PMT says.
    pub(crate) fn readiness(&self) -> &Readiness {
        &self.readiness
    }

    /// The video codec that will be sent, once the PMT is known.
    pub(crate) fn video_codec(&self) -> Option<VideoCodec> {
        self.plan.and_then(|p| p.video).map(|(_, kind)| kind.flv())
    }

    /// Follows only the PAT and PMT from now on, until [`Self::restart`]: nothing is
    /// converted while there is no connection to send to.
    pub(crate) fn idle(&mut self) {
        self.idle = true;
        self.started = false;
        self.demux.reset();
    }

    /// Starts over for a new connection: the next tags are the metadata, the sequence
    /// headers and a keyframe (what the PMT said is kept).
    pub(crate) fn restart(&mut self) {
        self.idle = false;
        self.started = false;
        self.demux.reset();
        if let Some(v) = &mut self.video {
            v.sent = None;
            v.avc = AvcParams::default();
            v.hevc = HevcParams::default();
            v.av1 = None;
        }
        if let Some(a) = &mut self.audio {
            a.carry.clear();
            a.anchor = None;
            a.sent = None;
        }
        // A new connection starts its time stamps at zero again.
        self.clock = Clock::default();
    }

    /// Feeds whole TS packets; the tags that became ready are appended to `out`.
    pub(crate) fn push(&mut self, data: &[u8], out: &mut Vec<Tag>) {
        if let Some(tracker) = &mut self.cues {
            tracker.push(data, &mut self.cue_buf);
            if !self.cue_buf.is_empty() {
                let cues = std::mem::take(&mut self.cue_buf);
                if self.started && !self.idle {
                    let ts = self.clock.now_ms();
                    for cue in &cues {
                        out.push(Tag::Cue {
                            ts,
                            cue: self.cue_point(cue),
                        });
                    }
                }
                self.cue_buf = cues;
                self.cue_buf.clear();
            }
        }
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
            if self.psi.is_psi_pid(pid) {
                self.psi.push(raw);
                if self.psi.pmt() != self.pmt.as_ref() {
                    self.on_pmt();
                }
                continue;
            }
            if self.plan.is_none() || self.idle {
                continue;
            }
            self.demux.push(raw, &mut self.pes);
            self.drain(out);
        }
    }

    fn cue_point(&self, cue: &SegmentCue) -> CuePoint {
        let (kind, duration_ms) = match cue.kind {
            Some(Cue::Out { duration }) => (
                CueKind::Out,
                duration.map(|d| u32::try_from(d / 90).unwrap_or(u32::MAX)),
            ),
            Some(Cue::In) => (CueKind::In, None),
            None => (CueKind::Other, None),
        };
        CuePoint {
            time_ms: self
                .clock
                .splice_ms(cue.pts)
                .unwrap_or_else(|| self.clock.now_ms()),
            event_id: cue.event_id,
            kind,
            duration_ms,
            immediate: cue.immediate,
            section: cue.raw.clone(),
        }
    }

    fn on_pmt(&mut self) {
        self.pmt = self.psi.pmt().cloned();
        let Some(pmt) = &self.pmt else {
            self.plan = None;
            self.readiness = Readiness::Unknown;
            self.demux.set_pids(&[]);
            return;
        };
        let mut problem: Option<String> = None;
        let mut video = None;
        if let Some(v) = pmt
            .streams
            .iter()
            .find(|s| s.kind() == StreamKind::Video || s.is_av1())
        {
            match v.codec() {
                _ if v.is_av1() => video = Some((v.pid, VideoKind::Av1)),
                Codec::H264 => video = Some((v.pid, VideoKind::H264)),
                Codec::Hevc => video = Some((v.pid, VideoKind::H265)),
                other => {
                    problem = Some(format!(
                        "{} video cannot be sent over RTMP (H.264, H.265 and AV1 only)",
                        codec_name(other)
                    ));
                }
            }
        }
        let audio = pmt
            .streams
            .iter()
            .find(|s| s.codec() == Codec::AacAdts)
            .map(|s| s.pid);
        if audio.is_none()
            && problem.is_none()
            && let Some(a) = pmt.streams.iter().find(|s| s.kind() == StreamKind::Audio)
        {
            problem = Some(format!(
                "{} audio cannot be sent over RTMP (AAC only)",
                codec_name(a.codec())
            ));
        }
        if video.is_none() && audio.is_none() && problem.is_none() {
            problem = Some("the program has no video or audio that RTMP can carry".to_owned());
        }
        if let Some(problem) = problem {
            self.readiness = Readiness::Unsupported(problem);
            self.plan = None;
            self.video = None;
            self.audio = None;
            self.started = false;
            self.demux.set_pids(&[]);
            return;
        }
        self.readiness = Readiness::Supported;
        let plan = Plan { video, audio };
        if self.plan == Some(plan) {
            return;
        }
        // Other tracks than before: start over at the next keyframe, on a timeline that goes
        // on after the one that was sent.
        let had_started = self.started;
        self.plan = Some(plan);
        self.video = video.map(|(pid, kind)| VideoState::new(pid, kind));
        self.audio = audio.map(|pid| AudioState {
            pid,
            carry: Vec::new(),
            anchor: None,
            sent: None,
        });
        self.started = false;
        self.clock.tracks = [None, None];
        let mut pids = Vec::new();
        if let Some((pid, _)) = video {
            pids.push((pid, MAX_VIDEO_PES));
        }
        if let Some(pid) = audio {
            pids.push((pid, MAX_AUDIO_PES));
        }
        self.demux.set_pids(&pids);
        if had_started {
            self.demux.reset();
        }
    }

    fn drain(&mut self, out: &mut Vec<Tag>) {
        if self.pes.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pes);
        for pes in &batch {
            if self.video.as_ref().is_some_and(|v| v.pid == pes.pid) {
                self.video_pes(pes, out);
            } else if self.audio.as_ref().is_some_and(|a| a.pid == pes.pid) {
                self.audio_pes(pes, out);
            }
        }
        // Keep the allocation.
        self.pes = batch;
        self.pes.clear();
    }

    fn video_pes(&mut self, pes: &Pes, out: &mut Vec<Tag>) {
        let Some(v) = &mut self.video else { return };
        let Some(dts_raw) = pes.dts.or(pes.pts) else {
            return;
        };
        let pts_raw = pes.pts.unwrap_or(dts_raw);
        let mut body = Vec::with_capacity(pes.data.len() + 16);
        let mut idr = false;
        if v.kind == VideoKind::Av1 {
            match av1_frame(&pes.data, &mut v.av1) {
                Some((frame, key)) => {
                    body = frame;
                    idr = key;
                }
                None => return,
            }
        }
        for nal in split_annex_b(&pes.data) {
            match v.kind {
                // Converted above.
                VideoKind::Av1 => break,
                VideoKind::H264 => match h264::nal_type(nal) {
                    h264::nal_type::SPS | h264::nal_type::PPS => v.avc.push(nal),
                    h264::nal_type::AUD | h264::nal_type::FILLER => {}
                    t => {
                        idr |= t == h264::nal_type::IDR;
                        push_nal(&mut body, nal);
                    }
                },
                VideoKind::H265 => match hevc::nal_type(nal) {
                    hevc::nal_type::VPS | hevc::nal_type::SPS | hevc::nal_type::PPS => {
                        v.hevc.push(nal);
                    }
                    // AUD, end of sequence, end of bitstream and filler data.
                    hevc::nal_type::AUD | 36 | 37 | hevc::nal_type::FILLER => {}
                    t => {
                        idr |=
                            (hevc::nal_type::IRAP_FIRST..=hevc::nal_type::IRAP_LAST).contains(&t);
                        push_nal(&mut body, nal);
                    }
                },
            }
        }
        if body.is_empty() {
            return;
        }
        let keyframe = idr || pes.random_access;
        let config = if keyframe || v.sent.is_none() {
            v.config()
        } else {
            None
        };
        if !self.started {
            // Start at a keyframe whose decoder configuration is complete.
            if !(keyframe && config.is_some()) {
                return;
            }
            self.clock.start(dts_raw);
            self.started = true;
            let metadata = metadata(config.as_ref(), self.audio.is_some());
            out.push(Tag::Metadata(metadata));
        }
        let dts = self.clock.place(0, dts_raw);
        let pts = dts + signed33(pts_raw.wrapping_sub(dts_raw)).max(0);
        let ts = self.clock.ms(0, dts);
        if keyframe
            && let Some(config) = config
            && v.sent.as_ref() != Some(&config)
        {
            let header = match &config {
                Config::Avc(c) => VideoPacket::SequenceStart {
                    codec: VideoCodec::Avc,
                    config: Bytes::from(c.avcc()),
                },
                Config::Hevc(c) => VideoPacket::SequenceStart {
                    codec: VideoCodec::Hevc,
                    config: Bytes::from(c.hvcc()),
                },
                Config::Av1(record, _) => VideoPacket::SequenceStart {
                    codec: VideoCodec::Av1,
                    config: Bytes::from(record.clone()),
                },
            };
            if let Ok(body) = header.to_vec(v.kind.enhanced()) {
                out.push(Tag::Video { ts, body });
                self.sequence_headers += 1;
                v.sent = Some(config);
            }
        }
        if v.sent.is_none() {
            // A frame without a sequence header in front of it cannot be decoded.
            return;
        }
        let cts = if v.kind.flv().has_composition_time() {
            ((pts - dts) / 90).clamp(0, MAX_CTS_MS)
        } else {
            0
        };
        let frame = VideoPacket::CodedFrames {
            codec: v.kind.flv(),
            frame_type: if keyframe {
                VideoFrameType::Key
            } else {
                VideoFrameType::Inter
            },
            composition_time_ms: cts as i32,
            data: Bytes::from(body),
        };
        if let Ok(body) = frame.to_vec(v.kind.enhanced()) {
            out.push(Tag::Video { ts, body });
            self.video_frames += 1;
        }
    }

    fn audio_pes(&mut self, pes: &Pes, out: &mut Vec<Tag>) {
        let has_video = self.video.is_some();
        let Some(a) = &mut self.audio else { return };
        if has_video && !self.started {
            // Audio starts with the first video keyframe.
            a.carry.clear();
            a.anchor = None;
            return;
        }
        if a.carry.is_empty()
            && let Some(pts) = pes.pts
        {
            a.anchor = Some((pts, 0));
        }
        a.carry.extend_from_slice(&pes.data);
        if a.carry.len() > MAX_AUDIO_PES {
            a.carry.clear();
            a.anchor = None;
            return;
        }
        let mut at = 0;
        loop {
            match parse_frame(AudioCodec::Aac, &a.carry[at..]) {
                Parsed::Frame(f) => {
                    let frame_at = at;
                    at += f.len;
                    let (Some((anchor, samples)), AudioConfig::Aac { asc, .. }) =
                        (&mut a.anchor, &f.config)
                    else {
                        continue;
                    };
                    let raw =
                        anchor.wrapping_add(*samples * 90_000 / u64::from(f.sample_rate.max(1)));
                    *samples += u64::from(f.samples);
                    if !self.started {
                        // Audio only: this frame starts the stream.
                        self.clock.start(raw);
                        self.started = true;
                        out.push(Tag::Metadata(metadata(None, true)));
                    }
                    let ext = self.clock.place(1, raw);
                    if ext < 0 {
                        // Before the first video frame.
                        continue;
                    }
                    let ts = self.clock.ms(1, ext);
                    if a.sent != Some(*asc)
                        && let Ok(body) =
                            AudioPacket::AacSequenceHeader(Bytes::copy_from_slice(asc)).to_vec()
                    {
                        out.push(Tag::Audio { ts, body });
                        self.sequence_headers += 1;
                        a.sent = Some(*asc);
                    }
                    let payload = &a.carry[frame_at + f.strip..frame_at + f.len];
                    if let Ok(body) = AudioPacket::AacRaw(Bytes::copy_from_slice(payload)).to_vec()
                    {
                        out.push(Tag::Audio { ts, body });
                        self.audio_frames += 1;
                    }
                }
                Parsed::Incomplete => break,
                Parsed::Invalid => {
                    at += 1;
                    if at >= a.carry.len() {
                        break;
                    }
                }
            }
        }
        a.carry.drain(..at.min(a.carry.len()));
    }
}

/// One AV1 temporal unit from a PES (start-code format, or section 5 as some muxers write
/// it) as enhanced RTMP sends it: a temporal delimiter, then the OBUs with size fields.
/// Updates the stored sequence header; returns the body and whether it is a key frame.
/// `None` for a damaged or empty unit.
fn av1_frame(
    payload: &[u8],
    stored: &mut Option<(Vec<u8>, SequenceHeader)>,
) -> Option<(Vec<u8>, bool)> {
    let mut body = AV1_TEMPORAL_DELIMITER.to_vec();
    if av1::is_start_code_format(payload) {
        if !av1::from_start_code(payload, &mut body) {
            return None;
        }
    } else {
        let obus = av1::parse_obus(payload)?;
        for obu in obus
            .iter()
            .filter(|o| o.obu_type != av1::OBU_TEMPORAL_DELIMITER)
        {
            av1::write_obu(obu.header, obu.payload, &mut body);
        }
    }
    let obus = av1::parse_obus(&body[AV1_TEMPORAL_DELIMITER.len()..])?;
    if obus.is_empty() {
        return None;
    }
    if let Some(found) = av1::find_sequence_header(&obus) {
        *stored = Some(found);
    }
    let reduced = stored
        .as_ref()
        .is_some_and(|(_, seq)| seq.reduced_still_picture_header);
    let key = av1::is_key_frame(&obus, reduced);
    Some((body, key))
}

/// Appends a NAL unit with its 4-byte length.
fn push_nal(body: &mut Vec<u8>, nal: &[u8]) {
    body.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    body.extend_from_slice(nal);
}

/// The `onMetaData` value: size and codecs (the frame rate is not known up front).
fn metadata(config: Option<&Config>, audio: bool) -> Amf0Value {
    let mut fields: Vec<(String, Amf0Value)> = vec![
        ("duration".into(), Amf0Value::Number(0.0)),
        ("encoder".into(), Amf0Value::string("gammity")),
    ];
    match config {
        Some(Config::Avc(c)) => {
            fields.push(("width".into(), Amf0Value::Number(f64::from(c.info.width))));
            fields.push(("height".into(), Amf0Value::Number(f64::from(c.info.height))));
            fields.push(("videocodecid".into(), Amf0Value::Number(7.0)));
        }
        Some(Config::Hevc(c)) => {
            fields.push(("width".into(), Amf0Value::Number(f64::from(c.info.width))));
            fields.push(("height".into(), Amf0Value::Number(f64::from(c.info.height))));
            fields.push(("videocodecid".into(), Amf0Value::Number(FOURCC_HVC1)));
        }
        Some(Config::Av1(_, seq)) => {
            fields.push(("width".into(), Amf0Value::Number(f64::from(seq.max_width))));
            fields.push((
                "height".into(),
                Amf0Value::Number(f64::from(seq.max_height)),
            ));
            fields.push(("videocodecid".into(), Amf0Value::Number(FOURCC_AV01)));
        }
        None => {}
    }
    if audio {
        fields.push(("audiocodecid".into(), Amf0Value::Number(10.0)));
    }
    Amf0Value::EcmaArray(fields)
}

fn codec_name(codec: Codec) -> String {
    match codec {
        Codec::Mpeg1Video => "MPEG-1".to_owned(),
        Codec::Mpeg2Video => "MPEG-2".to_owned(),
        Codec::Mpeg4Video => "MPEG-4 part 2".to_owned(),
        Codec::Mpeg1Audio => "MPEG-1 audio layer".to_owned(),
        Codec::Mpeg2Audio => "MP2".to_owned(),
        Codec::AacLatm => "AAC-LATM".to_owned(),
        Codec::Ac3 => "AC-3".to_owned(),
        Codec::Eac3 => "E-AC-3".to_owned(),
        Codec::Dts => "DTS".to_owned(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    fn convert(name: &str) -> (Converter, Vec<Tag>) {
        let mut c = Converter::new();
        let mut out = Vec::new();
        c.push(&fixture(name), &mut out);
        (c, out)
    }

    #[test]
    fn scte35_cues_become_cue_points_on_the_timeline_of_the_frames() {
        let mut c = Converter::new().with_cues(true);
        let mut tags = Vec::new();
        // The fixture is cut into small pieces, as the bus delivers it.
        let data = fixture("scte35_spts.ts");
        for piece in data.chunks(7 * TS_PACKET_SIZE) {
            c.push(piece, &mut tags);
        }
        let cues: Vec<&CuePoint> = tags
            .iter()
            .filter_map(|t| match t {
                Tag::Cue { cue, .. } => Some(cue),
                _ => None,
            })
            .collect();
        assert!(!cues.is_empty());
        let find = |id: u32, kind: CueKind| {
            cues.iter()
                .find(|c| c.event_id == Some(id) && c.kind == kind)
                .copied()
        };
        let (Some(cue_in), Some(cue_out)) = (find(100, CueKind::In), find(200, CueKind::Out))
        else {
            panic!("{cues:?}");
        };
        // The splice points of the fixture: 667920 and 847920 on the 90 kHz clock.
        assert_eq!(cue_out.time_ms - cue_in.time_ms, 2000);
        assert_eq!(cue_out.duration_ms, Some(2000));
        assert!(!cue_out.immediate);
        // The data message carries the time in seconds, rebased for a later player.
        let DataMessage::Other { name, values } = cue_out.data(1000) else {
            panic!("data message");
        };
        assert_eq!(name, "onCuePoint");
        let Amf0Value::Object(o) = &values[0] else {
            panic!("{values:?}");
        };
        let time = o
            .iter()
            .find(|(k, _)| k == "time")
            .unwrap()
            .1
            .as_number()
            .unwrap();
        assert!((time - (f64::from(cue_out.time_ms) - 1000.0) / 1000.0).abs() < 1e-9);
        // Cues come after the frames that were converted before them: the tag order is
        // the order of the stream, and nothing is sent before the start.
        let first_cue = tags
            .iter()
            .position(|t| matches!(t, Tag::Cue { .. }))
            .unwrap();
        let first_video = tags
            .iter()
            .position(|t| matches!(t, Tag::Video { .. }))
            .unwrap();
        assert!(first_video < first_cue);
        // Without `with_cues` there are none.
        let mut plain = Converter::new();
        let mut tags = Vec::new();
        plain.push(&data, &mut tags);
        assert!(!tags.iter().any(|t| matches!(t, Tag::Cue { .. })));
    }

    #[test]
    fn h264_and_aac_become_headers_then_frames() {
        let (c, tags) = convert("h264_aac_spts.ts");
        assert_eq!(c.readiness(), &Readiness::Supported);
        assert!(matches!(tags.first(), Some(Tag::Metadata(_))));
        // A video sequence header comes before the first video frame, an audio one before
        // the first audio frame.
        let parse_video = |t: &Tag| match t {
            Tag::Video { body, .. } => VideoPacket::parse(&Bytes::copy_from_slice(body)).ok(),
            _ => None,
        };
        let first_video = tags.iter().find_map(parse_video).unwrap();
        assert!(matches!(
            first_video,
            VideoPacket::SequenceStart {
                codec: VideoCodec::Avc,
                ..
            }
        ));
        let second_video = tags.iter().filter_map(parse_video).nth(1).unwrap();
        assert!(matches!(
            second_video,
            VideoPacket::CodedFrames {
                frame_type: VideoFrameType::Key,
                ..
            }
        ));
        let audio: Vec<AudioPacket> = tags
            .iter()
            .filter_map(|t| match t {
                Tag::Audio { body, .. } => AudioPacket::parse(&Bytes::copy_from_slice(body)).ok(),
                _ => None,
            })
            .collect();
        assert!(matches!(audio[0], AudioPacket::AacSequenceHeader(_)));
        assert!(
            audio
                .iter()
                .skip(1)
                .all(|a| matches!(a, AudioPacket::AacRaw(_)))
        );
        assert!(
            c.video_frames > 10 && c.audio_frames > 10,
            "{} {}",
            c.video_frames,
            c.audio_frames
        );
        assert_eq!(c.sequence_headers, 2);
        // The time stamps of a track never decrease and start near zero.
        for kind in [true, false] {
            let ts: Vec<u32> = tags
                .iter()
                .filter_map(|t| match (t, kind) {
                    (Tag::Video { ts, .. }, true) | (Tag::Audio { ts, .. }, false) => Some(*ts),
                    _ => None,
                })
                .collect();
            assert!(ts.windows(2).all(|w| w[0] <= w[1]), "video={kind}: {ts:?}");
            assert!(ts[0] < 1000, "{ts:?}");
        }
    }

    #[test]
    fn mpeg2_and_ac3_streams_are_unsupported() {
        for (name, what) in [
            ("mpeg2_mp2_spts.ts", "MPEG-2"),
            ("hevc_ac3_spts.ts", "AC-3"),
        ] {
            let (c, tags) = convert(name);
            match c.readiness() {
                Readiness::Unsupported(reason) => assert!(reason.contains(what), "{reason}"),
                other => panic!("{name}: {other:?}"),
            }
            assert!(tags.is_empty());
        }
    }

    #[test]
    fn restart_sends_the_headers_again() {
        let data = fixture("h264_aac_spts.ts");
        let mut c = Converter::new();
        let mut out = Vec::new();
        c.push(&data, &mut out);
        let first = out.len();
        let headers = c.sequence_headers;
        c.restart();
        out.clear();
        c.push(&data, &mut out);
        assert!(!out.is_empty() && first > 0);
        assert!(matches!(out.first(), Some(Tag::Metadata(_))));
        assert_eq!(c.sequence_headers, 2 * headers);
        // A new connection starts its time stamps at zero again.
        let ts = out.iter().find_map(|t| match t {
            Tag::Video { ts, .. } => Some(*ts),
            _ => None,
        });
        assert!(ts.unwrap() < 1000);
    }

    #[test]
    fn broken_input_never_panics() {
        let mut data = fixture("h264_aac_spts.ts");
        for (i, b) in data.iter_mut().enumerate() {
            if i % 97 == 3 {
                *b = b.wrapping_add(i as u8);
            }
        }
        let mut c = Converter::new();
        let mut out = Vec::new();
        c.push(&data, &mut out);
        c.push(&data[5..], &mut out);
    }

    #[test]
    fn clock_unwraps_and_folds_jumps() {
        let mut clock = Clock::default();
        clock.start(MASK_33 - 90_000);
        assert_eq!(clock.place(0, MASK_33 - 90_000), 0);
        // Across the wrap of the 33-bit counter.
        assert_eq!(clock.place(0, 90_000), 180_001);
        // A jump of an hour is one frame.
        assert_eq!(clock.place(0, 90_000 + 90_000 * 3600), 180_001 + JUMP_FILL);
        assert_eq!(clock.jumps, 1);
        assert_eq!(clock.ms(0, 90_000), 1000);
        assert_eq!(clock.ms(0, 45_000), 1000, "never back");
    }

    #[test]
    fn an_input_switch_keeps_the_offset_between_audio_and_video() {
        let mut clock = Clock::default();
        // The first input: audio 20 ms (1800 ticks) after video, 40 ms frames.
        let (v0, a0) = (1_000_000u64, 1_001_800u64);
        clock.start(v0);
        for i in 0..50 {
            assert_eq!(clock.place(0, v0 + i * 3600), (i * 3600) as i64);
            assert_eq!(clock.place(1, a0 + i * 3600), (i * 3600 + 1800) as i64);
        }
        let end = clock.end;
        // The second input starts an hour later with audio 100 ms (9000 ticks) after video.
        // Video switches first; one late audio frame of the old input follows, then the
        // audio of the new input.
        let (v1, a1) = (v0 + 90_000 * 3600, v0 + 90_000 * 3600 + 9000);
        let v_new = clock.place(0, v1);
        assert_eq!(v_new, end + JUMP_FILL);
        let late = clock.place(1, a0 + 50 * 3600);
        assert_eq!(
            late,
            50 * 3600 + 1800,
            "a late frame stays on the old timeline"
        );
        let mut prev = (v_new, 0);
        for i in 0..50 {
            let v = clock.place(0, v1 + i * 3600);
            let a = clock.place(1, a1 + i * 3600);
            assert_eq!(a - v, 9000, "frame {i}: the new offset is kept");
            assert!(v >= prev.0 && a >= prev.1);
            prev = (v, a);
        }
        assert_eq!(clock.jumps, 1, "one switch, not one per track");
        // In milliseconds too.
        let v = clock.place(0, v1 + 50 * 3600);
        let a = clock.place(1, a1 + 50 * 3600);
        assert_eq!(i64::from(clock.ms(1, a)) - i64::from(clock.ms(0, v)), 100);
    }

    /// The sequence header OBU ffmpeg's libsvtav1 writes for 160x90.
    const AV1_SEQ: [u8; 13] = [
        0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
    ];

    /// An AV1 + AAC program as gammity's RTMP input muxes it: the sequence header in front
    /// of key frames, start-code format. Key frames every 10 frames, 40 ms apart.
    fn av1_ts(frames: u64) -> Vec<u8> {
        use gammity_ts::es_mux::{AacConfig, EsCodec, EsFrame, EsMuxer, adts};
        let aac = AacConfig::lc(48_000, 2).unwrap();
        let mut mux = EsMuxer::new(&[
            EsCodec::Av1 {
                descriptor: [0x81, 0x00, 0x0c, 0xC0],
            },
            EsCodec::Aac(aac),
        ])
        .unwrap();
        let mut out = Vec::new();
        for i in 0..frames {
            let key = i % 10 == 0;
            let mut tu = Vec::new();
            if key {
                tu.extend_from_slice(&AV1_SEQ);
            }
            // A frame whose payload ends in a zero byte and holds a start-code-like run.
            let first = if key { 0x10 } else { 0x30 };
            av1::write_obu(&[av1::OBU_FRAME << 3], &[first, 0, 0, 1, 0, 0, 0], &mut tu);
            let obus = av1::parse_obus(&tu).unwrap();
            let mut payload = Vec::new();
            av1::to_start_code(&obus, &mut payload);
            let ts = 900_000 + i * 3600;
            mux.write(
                &EsFrame {
                    track: 0,
                    pts: ts,
                    dts: ts,
                    keyframe: key,
                    data: &payload,
                },
                i * 3600,
                &mut out,
            );
            let mut a = Vec::new();
            adts(&aac, &[0x21; 40], &mut a);
            mux.write(
                &EsFrame {
                    track: 1,
                    pts: ts,
                    dts: ts,
                    keyframe: true,
                    data: &a,
                },
                i * 3600,
                &mut out,
            );
        }
        out
    }

    #[test]
    fn av1_becomes_enhanced_rtmp_av01() {
        let mut c = Converter::new();
        let mut tags = Vec::new();
        // In small pieces, as the bus delivers it.
        for piece in av1_ts(25).chunks(188 * 3) {
            c.push(piece, &mut tags);
        }
        assert_eq!(c.readiness(), &Readiness::Supported);
        assert_eq!(c.video_codec(), Some(VideoCodec::Av1));
        let Some(Tag::Metadata(meta)) = tags.first() else {
            panic!("metadata first: {tags:?}");
        };
        assert_eq!(
            meta.get("videocodecid").and_then(Amf0Value::as_number),
            Some(f64::from(u32::from_be_bytes(*b"av01")))
        );
        assert_eq!(
            meta.get("width").and_then(Amf0Value::as_number),
            Some(160.0)
        );
        assert_eq!(
            meta.get("height").and_then(Amf0Value::as_number),
            Some(90.0)
        );
        let videos: Vec<VideoPacket> = tags
            .iter()
            .filter_map(|t| match t {
                Tag::Video { body, .. } => {
                    Some(VideoPacket::parse(&Bytes::copy_from_slice(body)).unwrap())
                }
                _ => None,
            })
            .collect();
        // The av1C ffmpeg writes for this sequence header.
        let mut av1c = vec![0x81, 0x00, 0x0c, 0x00];
        av1c.extend_from_slice(&AV1_SEQ);
        assert_eq!(
            videos[0],
            VideoPacket::SequenceStart {
                codec: VideoCodec::Av1,
                config: Bytes::from(av1c)
            }
        );
        let VideoPacket::CodedFrames {
            codec: VideoCodec::Av1,
            frame_type: VideoFrameType::Key,
            composition_time_ms: 0,
            data,
        } = &videos[1]
        else {
            panic!("key frame: {:?}", videos[1]);
        };
        // A temporal delimiter, the sequence header and the frame with its zero byte, without
        // emulation prevention.
        let mut expected = vec![0x12, 0x00];
        expected.extend_from_slice(&AV1_SEQ);
        av1::write_obu(
            &[av1::OBU_FRAME << 3],
            &[0x10, 0, 0, 1, 0, 0, 0],
            &mut expected,
        );
        assert_eq!(data.as_ref(), expected.as_slice());
        assert!(matches!(
            &videos[2],
            VideoPacket::CodedFrames {
                frame_type: VideoFrameType::Inter,
                ..
            }
        ));
        assert_eq!(c.sequence_headers, 2);
        assert!(c.video_frames >= 20, "{}", c.video_frames);
        // Every frame body is valid in the enhanced RTMP layout.
        for v in &videos {
            assert!(v.to_vec(true).is_ok());
        }
    }
}
