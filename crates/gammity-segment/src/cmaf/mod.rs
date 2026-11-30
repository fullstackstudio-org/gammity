//! TS-to-CMAF remux (AD-6): turns the TS [`Segment`]s of the [`Cutter`](crate::Cutter) into
//! fragmented MP4, one track per file, for DASH and HLS-fMP4.
//!
//! The [`Packager`] is fed the TS segments in order. For every segment it:
//!
//! 1. demuxes the PES packets of the first video stream and of every supported audio
//!    stream of the program ([`crate::demux`]); a PES that runs over the end of a segment
//!    is finished in the next one (only video PES are closed at the segment end: the cut
//!    is made at the next video PES start);
//! 2. turns them into samples: H.264/HEVC access units become length-prefixed NAL units
//!    (parameter sets, access unit delimiters and filler data are left out; the parameter
//!    sets go into `avcC`/`hvcC`), audio PES are split into frames (ADTS headers removed);
//! 3. maps the 33-bit PTS/DTS to one continuous 90 kHz timeline: wraps are unwrapped, and
//!    after a discontinuity (input switch, lost data) the new timestamps are shifted so the
//!    new segment starts where the previous one ended (one offset for all tracks, so A/V sync
//!    is kept). If the source was away for longer than a couple of segments, the timeline
//!    jumps ahead to the wall clock instead, so the live edge of a player stays right;
//! 4. writes one media segment per track (`styp` + `moof` + `mdat`, `tfdt` with the decode
//!    time, `trun` with durations, sizes, flags and composition offsets). Composition
//!    offsets are the source's PTS minus DTS, so they are never negative and no edit list
//!    is needed: every player (and `ffprobe`) then presents a picture at the PTS it had in
//!    the source, which keeps A/V sync exact for streams with B-frames;
//! 5. groups segments in [`Period`]s: a new period starts when the set of tracks or the
//!    decoder configuration of a track changes (another encoder after an input switch, a new
//!    SPS), or when the timeline jumped to the wall clock. Otherwise a discontinuity just
//!    continues the period.
//!
//! MPEG-1/2 and MPEG-4 part 2 video cannot be played by DASH players: the packager then
//! reports [`Packaged::Unsupported`] and produces nothing. Audio tracks in codecs it does not
//! handle (AAC-LATM, DTS) and subtitles/teletext are left out. Audio-only programs work.
//!
//! Nothing here panics on broken input; damaged PES packets and frames are dropped.

pub mod audio;
pub mod boxes;
pub mod h264;
pub mod hevc;
pub mod nal;
pub mod store;
pub mod thumb;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Codec, Pmt, StreamKind};

use self::audio::{AudioCodec, AudioConfig, Parsed, parse_frame};
use self::boxes::{
    FLAGS_NON_SYNC, FLAGS_SYNC, SampleEntry, SampleInfo, init_segment, media_segment,
};
use self::h264::AvcParams;
use self::hevc::HevcParams;
use self::nal::split_annex_b;
use crate::cutter::{PTS_HZ, Segment};
use crate::demux::{Pes, PesDemux};
use crate::psi::PsiTracker;

pub use self::store::{CmafStore, CmafStoreConfig};

/// PTS/DTS values wrap at 2^33.
const WRAP: u64 = 1 << 33;
/// Largest video PES accepted (a 4K intra picture fits easily).
const MAX_VIDEO_PES: usize = 16 << 20;
/// Largest audio PES accepted.
const MAX_AUDIO_PES: usize = 1 << 20;
/// Most audio tracks remuxed.
const MAX_AUDIO_TRACKS: usize = 8;
/// Decode time of the first segment on the timeline. Leaves room for audio that starts
/// before the video: broadcast multiplexes carry audio up to a few seconds ahead of the
/// pictures it belongs with, so the first segment's audio can start that much earlier.
const TIMELINE_START: u64 = 10 * PTS_HZ;
/// A timeline that moves more than this ahead of where the previous segment ended is
/// treated as a discontinuity even when the cutter did not flag one.
const MAX_GAP_90K: i64 = 5 * PTS_HZ as i64;
/// The same for a timeline that moves back (a little overlap is normal for audio).
const MAX_OVERLAP_90K: i64 = PTS_HZ as i64 / 2;

/// Media type of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// Video.
    Video,
    /// Audio.
    Audio,
}

impl TrackKind {
    /// `video` or `audio`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }
}

/// A track of a period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    /// Logical name, stable over periods: `video`, `audio0`, `audio1`, ...
    pub name: String,
    /// Path element of the track's files (`{name}_{period id}`), unique over periods and
    /// output restarts.
    pub key: String,
    /// Media type.
    pub kind: TrackKind,
    /// The PID it was remuxed from.
    pub pid: u16,
    /// RFC 6381 codecs string.
    pub codecs: String,
    /// Timescale of the track (90 kHz for video, the sampling rate for audio).
    pub timescale: u32,
    /// ISO 639-2 language from the PMT.
    pub language: Option<String>,
    /// The sample entry (decoder configuration).
    pub entry: SampleEntry,
    /// Typical frame duration in timescale units (video), 0 when unknown.
    pub frame_duration: u32,
    /// The init segment (`ftyp` + `moov`).
    pub init: Bytes,
}

impl TrackInfo {
    /// Sampling rate, for audio.
    pub fn sample_rate(&self) -> Option<u32> {
        match &self.entry {
            SampleEntry::Audio { sample_rate, .. } => Some(*sample_rate),
            _ => None,
        }
    }

    /// Channels, for audio.
    pub fn channels(&self) -> Option<u16> {
        match &self.entry {
            SampleEntry::Audio { channels, .. } => Some(*channels),
            _ => None,
        }
    }
}

/// A run of segments with the same tracks and decoder configurations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    /// Id: the sequence number of its first segment.
    pub id: u64,
    /// Counts the periods of this packager from 0 (HLS discontinuity sequence).
    pub ordinal: u64,
    /// Presentation time of its start on the 90 kHz timeline.
    pub start_90k: u64,
    /// Its tracks: the video track first, then the audio tracks in PMT order.
    pub tracks: Vec<TrackInfo>,
}

impl Period {
    /// The track with this key.
    pub fn track(&self, key: &str) -> Option<(usize, &TrackInfo)> {
        self.tracks.iter().enumerate().find(|(_, t)| t.key == key)
    }

    /// The track with this logical name.
    pub fn track_named(&self, name: &str) -> Option<(usize, &TrackInfo)> {
        self.tracks.iter().enumerate().find(|(_, t)| t.name == name)
    }

    /// The start in seconds on the timeline.
    pub fn start_secs(&self) -> f64 {
        self.start_90k as f64 / PTS_HZ as f64
    }

    /// The start in `timescale` units (the `presentationTimeOffset` of a track).
    pub fn start_in(&self, timescale: u32) -> u64 {
        rescale(self.start_90k, PTS_HZ as u32, timescale)
    }
}

/// The media segment of one track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackFragment {
    /// The file: `styp` + `moof` + `mdat`.
    pub data: Bytes,
    /// `tfdt` (decode time of the first sample) in timescale units.
    pub base_time: u64,
    /// Sum of the sample durations in timescale units.
    pub duration: u64,
    /// Number of samples.
    pub samples: u32,
    /// Raw 33-bit DTS (PTS for audio) of the first sample in the source, matching `base_time` (diagnostics and tests).
    pub source_dts: u64,
}

impl TrackFragment {
    /// End time (`base_time + duration`).
    pub fn end(&self) -> u64 {
        self.base_time + self.duration
    }
}

/// One remuxed segment: a media segment for every track of its period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmafSegment {
    /// Sequence number (same numbering as the TS segments).
    pub sequence: u64,
    /// The period it belongs to.
    pub period: Arc<Period>,
    /// One fragment per track of the period, in the same order.
    pub fragments: Vec<TrackFragment>,
    /// Presentation start on the 90 kHz timeline.
    pub start_90k: u64,
    /// Duration on the 90 kHz clock (of the first track).
    pub duration_90k: u64,
    /// Wall-clock time that corresponds to timeline 0 (`availabilityStartTime`).
    pub availability_start: SystemTime,
    /// The HLS key period when the media segments were encrypted by an encrypting
    /// [`CmafStore`] (the fragments then hold the ciphertext; init segments stay clear).
    pub key_period: Option<u64>,
}

impl CmafSegment {
    /// The fragment of the track with this key.
    pub fn fragment(&self, key: &str) -> Option<&TrackFragment> {
        let (i, _) = self.period.track(key)?;
        self.fragments.get(i)
    }

    /// Total bytes.
    pub fn len(&self) -> usize {
        self.fragments.iter().map(|f| f.data.len()).sum()
    }

    /// True when it holds no data.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The duration in seconds.
    pub fn duration_secs(&self) -> f64 {
        self.duration_90k as f64 / PTS_HZ as f64
    }

    /// Approximate memory held.
    pub fn memory(&self) -> usize {
        self.len() + self.fragments.capacity() * std::mem::size_of::<TrackFragment>() + 128
    }
}

/// What [`Packager::push`] made of a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packaged {
    /// A remuxed segment.
    Segment(CmafSegment),
    /// The program cannot be remuxed (unsupported video codec, no supported track); the
    /// reason is for the output status.
    Unsupported(String),
    /// Not enough known yet (no PMT, no parameter sets): nothing to publish for this segment.
    Pending,
}

/// The elementary stream of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    H264,
    Hevc,
    Audio(AudioCodec),
}

#[derive(Debug)]
struct Sample {
    /// Raw 33-bit DTS (90 kHz).
    dts: u64,
    /// Raw 33-bit PTS.
    pts: u64,
    sync: bool,
    /// Duration in timescale units (audio only; video durations come from the DTS).
    duration: u32,
    data: Vec<u8>,
}

#[derive(Debug)]
struct Track {
    pid: u16,
    name: String,
    source: Source,
    language: Option<String>,
    avc: AvcParams,
    hevc: HevcParams,
    /// Audio configuration from the latest frame header: config, rate, channels.
    audio: Option<(AudioConfig, u32, u16)>,
    /// Bytes of an audio frame that continues in the next PES.
    remainder: Vec<u8>,
    /// PTS base and samples counted from it, for the next audio frame.
    audio_clock: Option<(u64, u64)>,
    samples: Vec<Sample>,
    /// End of the previous fragment in timescale units.
    next_time: Option<u64>,
    /// Typical video frame duration (90 kHz).
    frame_90k: u64,
}

impl Track {
    fn new(pid: u16, name: String, source: Source, language: Option<String>) -> Self {
        Self {
            pid,
            name,
            source,
            language,
            avc: AvcParams::default(),
            hevc: HevcParams::default(),
            audio: None,
            remainder: Vec::new(),
            audio_clock: None,
            samples: Vec::new(),
            next_time: None,
            frame_90k: 0,
        }
    }

    fn kind(&self) -> TrackKind {
        match self.source {
            Source::Audio(_) => TrackKind::Audio,
            _ => TrackKind::Video,
        }
    }

    fn entry(&self) -> Option<SampleEntry> {
        match self.source {
            Source::H264 => self.avc.config().map(SampleEntry::Avc),
            Source::Hevc => self.hevc.config().map(SampleEntry::Hevc),
            Source::Audio(_) => {
                self.audio
                    .as_ref()
                    .map(|(config, sample_rate, channels)| SampleEntry::Audio {
                        config: config.clone(),
                        sample_rate: *sample_rate,
                        channels: *channels,
                    })
            }
        }
    }

    fn timescale(&self) -> u32 {
        match &self.audio {
            Some((_, rate, _)) if self.kind() == TrackKind::Audio => (*rate).max(1),
            _ => PTS_HZ as u32,
        }
    }

    /// Forgets data that cannot be continued after a discontinuity.
    fn break_stream(&mut self) {
        self.remainder.clear();
        self.audio_clock = None;
    }

    fn push_pes(&mut self, pes: &Pes) {
        match self.source {
            Source::H264 | Source::Hevc => self.push_video(pes),
            Source::Audio(codec) => self.push_audio(codec, pes),
        }
    }

    fn push_video(&mut self, pes: &Pes) {
        let hevc = self.source == Source::Hevc;
        let nals = split_annex_b(&pes.data);
        let mut data = Vec::with_capacity(pes.data.len() + 16);
        let mut sync = false;
        for nal in nals {
            let keep = if hevc {
                let t = hevc::nal_type(nal);
                if matches!(
                    t,
                    hevc::nal_type::VPS | hevc::nal_type::SPS | hevc::nal_type::PPS
                ) {
                    self.hevc.push(nal);
                }
                sync |= (hevc::nal_type::IRAP_FIRST..=hevc::nal_type::IRAP_LAST).contains(&t);
                !matches!(
                    t,
                    hevc::nal_type::VPS
                        | hevc::nal_type::SPS
                        | hevc::nal_type::PPS
                        | hevc::nal_type::AUD
                        | hevc::nal_type::FILLER
                )
            } else {
                let t = h264::nal_type(nal);
                if matches!(t, h264::nal_type::SPS | h264::nal_type::PPS) {
                    self.avc.push(nal);
                }
                sync |= t == h264::nal_type::IDR;
                !matches!(
                    t,
                    h264::nal_type::SPS
                        | h264::nal_type::PPS
                        | h264::nal_type::AUD
                        | h264::nal_type::FILLER
                )
            };
            if keep {
                data.extend_from_slice(&u32::try_from(nal.len()).unwrap_or(0).to_be_bytes());
                data.extend_from_slice(nal);
            }
        }
        match (pes.pts, pes.dts.or(pes.pts)) {
            (Some(pts), Some(dts)) => {
                if data.is_empty() {
                    return;
                }
                self.samples.push(Sample {
                    dts,
                    pts,
                    sync,
                    duration: 0,
                    data,
                });
            }
            _ => {
                // A PES without timestamps continues the previous access unit.
                if let Some(last) = self.samples.last_mut() {
                    last.data.extend_from_slice(&data);
                    last.sync |= sync;
                }
            }
        }
    }

    fn push_audio(&mut self, codec: AudioCodec, pes: &Pes) {
        let mut buf = std::mem::take(&mut self.remainder);
        let boundary = buf.len();
        buf.extend_from_slice(&pes.data);
        let mut pes_pts = pes.pts;
        let mut at = 0;
        while at < buf.len() {
            let Some(rest) = buf.get(at..) else { break };
            match parse_frame(codec, rest) {
                Parsed::Frame(frame) => {
                    if at >= boundary
                        && let Some(pts) = pes_pts.take()
                    {
                        self.audio_clock = Some((pts, 0));
                    }
                    let Some(bytes) = rest.get(frame.strip..frame.len) else {
                        at += 1;
                        continue;
                    };
                    if frame.dependent {
                        if let Some(last) = self.samples.last_mut() {
                            last.data.extend_from_slice(bytes);
                        }
                        at += frame.len;
                        continue;
                    }
                    let rate = frame.sample_rate.max(1);
                    if let Some((base, count)) = self.audio_clock {
                        let pts = (base + count * PTS_HZ / u64::from(rate)) % WRAP;
                        self.samples.push(Sample {
                            dts: pts,
                            pts,
                            sync: true,
                            duration: frame.samples,
                            data: bytes.to_vec(),
                        });
                        self.audio_clock = Some((base, count + u64::from(frame.samples)));
                    }
                    self.audio = Some((frame.config, frame.sample_rate, frame.channels));
                    at += frame.len;
                }
                Parsed::Incomplete => break,
                Parsed::Invalid => at += 1,
            }
        }
        if at < buf.len() && buf.len() - at <= 1 << 16 {
            self.remainder = buf.split_off(at);
            // The PES timestamp belongs to the incomplete frame when that frame started in
            // this PES; it is finished (and timed) with the next PES.
            if at >= boundary
                && let Some(pts) = pes_pts
            {
                self.audio_clock = Some((pts, 0));
            }
        }
    }
}

/// Unwraps 33-bit timestamps and maps them onto the continuous timeline.
#[derive(Debug, Default)]
struct Clock {
    last_raw: Option<u64>,
    last_unwrapped: i64,
    offset: i64,
}

impl Clock {
    /// The unwrapped value of `raw`, relative to the previous one.
    fn unwrap(&mut self, raw: u64) -> i64 {
        let raw = raw % WRAP;
        let u = match self.last_raw {
            None => (raw + WRAP) as i64,
            Some(last) => {
                let d = raw.wrapping_sub(last) % WRAP;
                let d = if d >= WRAP / 2 {
                    d as i64 - WRAP as i64
                } else {
                    d as i64
                };
                self.last_unwrapped + d
            }
        };
        self.last_raw = Some(raw);
        self.last_unwrapped = u;
        u
    }

    /// Timeline time of `raw`.
    fn map(&mut self, raw: u64) -> i64 {
        self.unwrap(raw) + self.offset
    }

    /// Starts a new timeline on which `raw` is at `at`.
    fn rebase(&mut self, raw: u64, at: i64) {
        self.last_raw = None;
        let u = self.unwrap(raw);
        self.offset = at - u;
    }
}

fn rescale(v: u64, from: u32, to: u32) -> u64 {
    if from == to || from == 0 {
        return v;
    }
    ((u128::from(v) * u128::from(to) + u128::from(from) / 2) / u128::from(from)) as u64
}

fn rescale_i(v: i64, from: u32, to: u32) -> i64 {
    if v < 0 {
        -(rescale(v.unsigned_abs(), from, to) as i64)
    } else {
        rescale(v as u64, from, to) as i64
    }
}

/// The audio codec the remuxer handles for a PMT codec.
fn audio_codec(codec: Codec) -> Option<AudioCodec> {
    match codec {
        Codec::AacAdts => Some(AudioCodec::Aac),
        Codec::Ac3 => Some(AudioCodec::Ac3),
        Codec::Eac3 => Some(AudioCodec::Eac3),
        Codec::Opus => Some(AudioCodec::Opus),
        Codec::Mpeg1Audio | Codec::Mpeg2Audio => Some(AudioCodec::Mpeg),
        _ => None,
    }
}

fn codec_name(codec: Codec) -> String {
    match codec {
        Codec::Mpeg1Video => "MPEG-1 video".to_owned(),
        Codec::Mpeg2Video => "MPEG-2 video".to_owned(),
        Codec::Mpeg4Video => "MPEG-4 part 2 video".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Settings of a [`Packager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackagerConfig {
    /// Target segment duration (the cutter's).
    pub target: Duration,
}

/// The part of a [`Packager`]'s state that survives a restart of the output; see
/// [`Packager::with_resume`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackagerResume {
    /// Availability start time of the dynamic manifest (must not change while players poll).
    pub availability_start: Option<SystemTime>,
    /// End of the last segment on the timeline (90 kHz).
    pub timeline_end: Option<i64>,
    /// Number of periods made so far (the ordinal of the next one).
    pub periods: u64,
}

/// Remuxes TS segments to CMAF; see the module documentation.
#[derive(Debug)]
pub struct Packager {
    cfg: PackagerConfig,
    psi: PsiTracker,
    pmt: Option<Pmt>,
    demux: PesDemux,
    tracks: Vec<Track>,
    unsupported: Option<String>,
    clock: Clock,
    /// Rebase the clock at the next segment.
    rebase: bool,
    period: Option<Arc<Period>>,
    periods: u64,
    availability_start: Option<SystemTime>,
    pes: Vec<Pes>,
    /// Duration of the segment being remuxed, as the cutter measured it (90 kHz).
    segment_90k: i64,
    /// End of the previous segment on the timeline (90 kHz).
    timeline_end: Option<i64>,
}

impl Packager {
    /// A packager with the given settings.
    pub fn new(cfg: PackagerConfig) -> Self {
        Self {
            cfg,
            psi: PsiTracker::new(),
            pmt: None,
            demux: PesDemux::new(),
            tracks: Vec::new(),
            unsupported: None,
            clock: Clock::default(),
            rebase: true,
            period: None,
            periods: 0,
            availability_start: None,
            pes: Vec::new(),
            segment_90k: 0,
            timeline_end: None,
        }
    }

    /// Continues the timeline of an earlier packager (an output that stopped and started
    /// again): the availability start time and the period numbering carry on, and the first
    /// segment starts a new period placed where the wall clock says the live edge is.
    #[must_use]
    pub fn with_resume(mut self, resume: PackagerResume) -> Self {
        self.availability_start = resume.availability_start;
        self.timeline_end = resume.timeline_end;
        self.periods = resume.periods;
        self
    }

    /// What a later packager needs to continue this one's timeline.
    pub fn resume_state(&self) -> PackagerResume {
        PackagerResume {
            availability_start: self.availability_start,
            timeline_end: self.timeline_end,
            periods: self.periods,
        }
    }

    /// Why the program cannot be remuxed, if it cannot.
    pub fn unsupported(&self) -> Option<&str> {
        self.unsupported.as_deref()
    }

    /// The current period.
    pub fn period(&self) -> Option<&Arc<Period>> {
        self.period.as_ref()
    }

    /// Bytes held between segments (PES in progress, audio remainders).
    pub fn pending_bytes(&self) -> usize {
        self.demux.pending_bytes()
            + self
                .tracks
                .iter()
                .map(|t| t.remainder.len() + t.samples.iter().map(|s| s.data.len()).sum::<usize>())
                .sum::<usize>()
    }

    /// Remuxes the next TS segment, numbered `sequence`, finished at `now`.
    pub fn push(&mut self, segment: &Segment, sequence: u64, now: SystemTime) -> Packaged {
        if segment.discontinuity {
            self.demux.reset();
            for t in &mut self.tracks {
                t.break_stream();
            }
            self.rebase = true;
        }
        for part in &segment.parts {
            for raw in part.as_chunks::<TS_PACKET_SIZE>().0 {
                let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
                if self.psi.is_psi_pid(pid) {
                    self.psi.push(raw);
                    if self.psi.pmt() != self.pmt.as_ref() {
                        self.on_pmt();
                    }
                    continue;
                }
                self.demux.push(raw, &mut self.pes);
                self.route();
            }
        }
        if let Some(video) = self.tracks.iter().find(|t| t.kind() == TrackKind::Video) {
            let pid = video.pid;
            self.demux.flush(pid, &mut self.pes);
            self.route();
        }
        if let Some(reason) = &self.unsupported {
            let reason = reason.clone();
            for t in &mut self.tracks {
                t.samples.clear();
            }
            return Packaged::Unsupported(reason);
        }
        self.segment_90k = i64::try_from(segment.duration_90k).unwrap_or(0);
        let result = self.build(segment, sequence, now);
        for t in &mut self.tracks {
            t.samples.clear();
        }
        result
    }

    fn route(&mut self) {
        for pes in self.pes.drain(..) {
            if let Some(t) = self.tracks.iter_mut().find(|t| t.pid == pes.pid) {
                t.push_pes(&pes);
            }
        }
    }

    /// The PMT changed: rebuilds the track list (tracks that stay keep their state).
    fn on_pmt(&mut self) {
        self.pmt = self.psi.pmt().cloned();
        let Some(pmt) = &self.pmt else {
            self.tracks.clear();
            self.demux.set_pids(&[]);
            return;
        };
        self.unsupported = None;
        let mut wanted: Vec<(u16, String, Source, Option<String>)> = Vec::new();
        if let Some(v) = pmt.streams.iter().find(|s| s.kind() == StreamKind::Video) {
            match v.codec() {
                Codec::H264 => wanted.push((v.pid, "video".into(), Source::H264, None)),
                Codec::Hevc => wanted.push((v.pid, "video".into(), Source::Hevc, None)),
                other => {
                    self.unsupported = Some(format!(
                        "{} cannot be remuxed to CMAF (H.264 and HEVC only)",
                        codec_name(other)
                    ));
                }
            }
        }
        let audio = pmt
            .streams
            .iter()
            .filter(|s| s.kind() == StreamKind::Audio)
            .filter_map(|s| audio_codec(s.codec()).map(|c| (s, c)))
            .take(MAX_AUDIO_TRACKS);
        for (i, (s, codec)) in audio.enumerate() {
            let lang = s
                .language()
                .and_then(|l| l.as_str().map(str::to_ascii_lowercase))
                .filter(|l| l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()));
            wanted.push((s.pid, format!("audio{i}"), Source::Audio(codec), lang));
        }
        if wanted.is_empty() && self.unsupported.is_none() {
            self.unsupported =
                Some("the program has no H.264/HEVC video and no supported audio".into());
        }
        let before: Vec<(u16, Source)> = self.tracks.iter().map(|t| (t.pid, t.source)).collect();
        let mut old = std::mem::take(&mut self.tracks);
        for (pid, name, source, language) in wanted {
            let track = match old.iter().position(|t| t.pid == pid && t.source == source) {
                Some(i) => {
                    let mut t = old.swap_remove(i);
                    t.name = name;
                    t.language = language;
                    t
                }
                None => Track::new(pid, name, source, language),
            };
            self.tracks.push(track);
        }
        let pids: Vec<(u16, usize)> = self
            .tracks
            .iter()
            .map(|t| {
                let max = if t.kind() == TrackKind::Video {
                    MAX_VIDEO_PES
                } else {
                    MAX_AUDIO_PES
                };
                (t.pid, max)
            })
            .collect();
        self.demux.set_pids(&pids);
        let after: Vec<(u16, Source)> = self.tracks.iter().map(|t| (t.pid, t.source)).collect();
        if after != before {
            // Other elementary streams: their timestamps need not continue the old ones.
            self.rebase = true;
        }
    }

    fn build(&mut self, segment: &Segment, sequence: u64, now: SystemTime) -> Packaged {
        if self.pmt.is_none() {
            return Packaged::Pending;
        }
        let has_video = self.tracks.iter().any(|t| t.kind() == TrackKind::Video);
        // The tracks that can be published: a decoder configuration and samples.
        let ready: Vec<usize> = (0..self.tracks.len())
            .filter(|&i| {
                let t = &self.tracks[i];
                !t.samples.is_empty() && t.entry().is_some()
            })
            .collect();
        let video = ready
            .iter()
            .copied()
            .find(|&i| self.tracks[i].kind() == TrackKind::Video);
        if ready.is_empty() || (has_video && video.is_none()) {
            return Packaged::Pending;
        }
        // The timeline is anchored on the decode time of the first video picture (the
        // first audio frame for radio).
        let anchor = video.unwrap_or(ready[0]);
        let anchor_dts = self.tracks[anchor].samples[0].dts;

        // 1. Timeline.
        let mut force_period = false;
        let previous_end_90k = {
            let t = &self.tracks[anchor];
            t.next_time
                .map(|n| rescale(n, t.timescale(), PTS_HZ as u32) as i64)
                .or(self.timeline_end)
        };
        if !self.rebase
            && let Some(end) = previous_end_90k
        {
            let mut probe = Clock {
                last_raw: self.clock.last_raw,
                last_unwrapped: self.clock.last_unwrapped,
                offset: self.clock.offset,
            };
            let d = probe.map(anchor_dts) - end;
            if !(-MAX_OVERLAP_90K..=MAX_GAP_90K).contains(&d) {
                self.rebase = true;
            }
        }
        // Where the segment would start if the timeline followed the wall clock. When the
        // timeline falls behind it by more than two segments (the source was away, or its
        // clock is slow), it jumps ahead in a new period: players compute the live edge
        // from the wall clock, so segments must not become available later than that.
        if let (Some(ast), Some(end)) = (self.availability_start, previous_end_90k) {
            let wall = now.duration_since(ast).map_or(0, |d| {
                (d.as_micros() * u128::from(PTS_HZ) / 1_000_000) as i64
            });
            let expected = wall - segment.duration_90k as i64;
            let slack = (2 * self.cfg.target.as_millis() as i64 * PTS_HZ as i64 / 1000)
                .max(2 * PTS_HZ as i64);
            if expected > end + slack {
                self.clock.rebase(anchor_dts, expected);
                self.rebase = false;
                force_period = true;
            }
        }
        if self.rebase {
            self.clock.rebase(
                anchor_dts,
                previous_end_90k.unwrap_or(TIMELINE_START as i64),
            );
            self.rebase = false;
        }

        // 2. Period.
        let entries: Vec<(usize, SampleEntry)> = ready
            .iter()
            .filter_map(|&i| self.tracks[i].entry().map(|e| (i, e)))
            .collect();
        let same_period = !force_period
            && self.period.as_ref().is_some_and(|p| {
                p.tracks.len() == entries.len()
                    && p.tracks.iter().zip(&entries).all(|(t, (i, e))| {
                        t.name == self.tracks[*i].name
                            && t.pid == self.tracks[*i].pid
                            && t.entry == *e
                            && t.language == self.tracks[*i].language
                    })
            });
        // 3. Fragments.
        let mut fragments = Vec::with_capacity(entries.len());
        for &(i, _) in &entries {
            let fragment = if self.tracks[i].kind() == TrackKind::Video {
                self.video_fragment(i, sequence, segment.keyframe)
            } else {
                self.audio_fragment(i, sequence)
            };
            fragments.push(fragment);
        }
        let anchor_index = entries.iter().position(|(i, _)| *i == anchor).unwrap_or(0);
        let anchor_track = &self.tracks[anchor];
        let ts = anchor_track.timescale();
        let start_90k = rescale(fragments[anchor_index].base_time, ts, PTS_HZ as u32);
        let duration_90k = rescale(fragments[anchor_index].duration, ts, PTS_HZ as u32);

        let period = if same_period {
            self.period.clone()
        } else {
            None
        };
        let period = match period {
            Some(p) => p,
            None => {
                let tracks = entries
                    .iter()
                    .map(|(i, entry)| {
                        let t = &self.tracks[*i];
                        let timescale = t.timescale();
                        TrackInfo {
                            name: t.name.clone(),
                            key: format!("{}_{sequence}", t.name),
                            kind: t.kind(),
                            pid: t.pid,
                            codecs: entry.codecs(),
                            timescale,
                            language: t.language.clone(),
                            entry: entry.clone(),
                            frame_duration: u32::try_from(t.frame_90k).unwrap_or(0),
                            init: Bytes::from(init_segment(
                                entry,
                                timescale,
                                t.language.as_deref(),
                            )),
                        }
                    })
                    .collect();
                let p = Arc::new(Period {
                    id: sequence,
                    ordinal: self.periods,
                    start_90k,
                    tracks,
                });
                self.periods += 1;
                self.period = Some(Arc::clone(&p));
                p
            }
        };
        self.timeline_end = Some((start_90k + duration_90k) as i64);
        let availability_start = *self.availability_start.get_or_insert_with(|| {
            let end = Duration::from_micros((start_90k + duration_90k) * 1_000_000 / PTS_HZ);
            now.checked_sub(end).unwrap_or(now)
        });
        Packaged::Segment(CmafSegment {
            sequence,
            period,
            fragments,
            start_90k,
            duration_90k,
            availability_start,
            key_period: None,
        })
    }

    /// `keyframe`: the cutter started the segment at a random access point (an IDR, or an
    /// I picture with a recovery point as broadcasters send in open GOPs).
    fn video_fragment(&mut self, i: usize, sequence: u64, keyframe: bool) -> TrackFragment {
        let segment_90k = self.segment_90k;
        let clock = &mut self.clock;
        let t = &mut self.tracks[i];
        let mut samples = std::mem::take(&mut t.samples);
        if keyframe && let Some(first) = samples.first_mut() {
            first.sync = true;
        }
        // Decode and presentation times on the timeline.
        let times: Vec<(i64, i64)> = samples
            .iter()
            .map(|s| {
                let dts = clock.map(s.dts);
                let pts = clock.map(s.pts);
                (dts, pts)
            })
            .collect();
        let mut deltas: Vec<i64> = times.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let typical = {
            let mut sorted: Vec<i64> = deltas
                .iter()
                .copied()
                .filter(|d| *d > 0 && *d < PTS_HZ as i64)
                .collect();
            sorted.sort_unstable();
            sorted.get(sorted.len() / 2).copied()
        };
        if let Some(d) = typical {
            t.frame_90k = d as u64;
        }
        let frame = if t.frame_90k > 0 {
            t.frame_90k as i64
        } else {
            3600
        };
        for d in &mut deltas {
            if *d <= 0 || *d > 10 * PTS_HZ as i64 {
                *d = frame;
            }
        }
        // The last picture lasts until the next segment starts: the cutter measured the
        // segment from the PTS of its first picture to the PTS of the next keyframe, which
        // is the same span in decode times (both keyframes have the same PTS-DTS offset).
        let first_dts = times[0].0;
        let last_dts = times[times.len() - 1].0;
        let last = first_dts + segment_90k - last_dts;
        let last = if last >= frame / 4 && last <= 4 * frame {
            last
        } else {
            frame
        };
        deltas.push(last);

        let ideal = times[0].0;
        let base = match t.next_time.map(|n| n as i64) {
            Some(n) if (ideal - n).abs() <= frame || ideal < n => n,
            _ => ideal,
        }
        .max(0) as u64;
        let mut infos = Vec::with_capacity(samples.len());
        let mut data = Vec::with_capacity(samples.iter().map(|s| s.data.len()).sum());
        for ((s, (dts, pts)), d) in samples.iter().zip(&times).zip(&deltas) {
            infos.push(SampleInfo {
                duration: u32::try_from(*d).unwrap_or(u32::MAX),
                size: u32::try_from(s.data.len()).unwrap_or(u32::MAX),
                flags: if s.sync { FLAGS_SYNC } else { FLAGS_NON_SYNC },
                cts_offset: i32::try_from(pts - dts).unwrap_or(0),
            });
            data.extend_from_slice(&s.data);
        }
        let duration: u64 = deltas.iter().map(|d| *d as u64).sum();
        t.next_time = Some(base + duration);
        TrackFragment {
            source_dts: samples[0].dts,
            data: Bytes::from(media_segment(sequence as u32, base, &infos, &data, true)),
            base_time: base,
            duration,
            samples: u32::try_from(infos.len()).unwrap_or(u32::MAX),
        }
    }

    fn audio_fragment(&mut self, i: usize, sequence: u64) -> TrackFragment {
        let clock = &mut self.clock;
        let t = &mut self.tracks[i];
        let ts = t.timescale();
        let mut samples = std::mem::take(&mut t.samples);
        let ideal_of =
            |clock: &mut Clock, s: &Sample| rescale_i(clock.map(s.pts), PTS_HZ as u32, ts);
        let mut ideal = ideal_of(clock, &samples[0]);
        if let Some(n) = t.next_time.map(|n| n as i64) {
            // Drop frames that overlap the previous fragment by more than half a frame.
            let mut drop = 0;
            while drop + 1 < samples.len() {
                let half = i64::from(samples[drop].duration) / 2;
                let at = ideal_of(clock, &samples[drop]);
                if at >= n - half {
                    break;
                }
                drop += 1;
            }
            if drop > 0 {
                samples.drain(..drop);
                ideal = ideal_of(clock, &samples[0]);
            }
        }
        let half = i64::from(samples[0].duration) / 2;
        let base = match t.next_time.map(|n| n as i64) {
            Some(n) if ideal - n <= half => n,
            _ => ideal,
        }
        .max(0) as u64;
        let mut infos = Vec::with_capacity(samples.len());
        let mut data = Vec::with_capacity(samples.iter().map(|s| s.data.len()).sum());
        for s in &samples {
            infos.push(SampleInfo {
                duration: s.duration,
                size: u32::try_from(s.data.len()).unwrap_or(u32::MAX),
                flags: FLAGS_SYNC,
                cts_offset: 0,
            });
            data.extend_from_slice(&s.data);
        }
        let duration: u64 = samples.iter().map(|s| u64::from(s.duration)).sum();
        t.next_time = Some(base + duration);
        TrackFragment {
            source_dts: samples[0].dts,
            data: Bytes::from(media_segment(sequence as u32, base, &infos, &data, false)),
            base_time: base,
            duration,
            samples: u32::try_from(infos.len()).unwrap_or(u32::MAX),
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
