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

pub mod archive;
pub mod audio;
pub mod av1;
pub mod boxes;
pub mod encrypt;
pub mod h264;
pub mod hevc;
pub mod mp4file;
pub mod nal;
pub mod slice_header;
pub mod store;
pub mod thumb;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Codec, Pmt, StreamKind};

use self::audio::{AudioCodec, AudioConfig, Parsed, parse_frame};
use self::boxes::{
    FLAGS_NON_SYNC, FLAGS_SYNC, FragmentProtection, SampleEntry, SampleInfo, chunk_protected,
    init_segment_protected,
};
use self::encrypt::{Encryptor, SampleCodec, SharedEncryptor};
use self::h264::AvcParams;
use self::hevc::HevcParams;
use self::nal::split_annex_b;
use crate::cutter::{PTS_HZ, Part, Segment};
use crate::demux::{Pes, PesDemux};
use crate::psi::PsiTracker;

pub use self::store::{CmafChunk, CmafPartWindow, CmafSegmentParts, CmafStore, CmafStoreConfig};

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
pub const TIMELINE_START: u64 = 10 * PTS_HZ;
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
    /// The common encryption of its tracks (AD-67), when the output encrypts.
    pub drm: Option<SharedEncryptor>,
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
    /// The URI of the HLS key when an external key server serves it
    /// (`encryption.keyserver`); `None`: gammity's own key route.
    pub key_uri: Option<Arc<str>>,
    /// The key period of the common encryption (AD-67) of its fragments, when the period
    /// encrypts ([`Period::drm`]).
    pub drm_period: Option<u64>,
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
    /// The DRM key of the segment's key period is not available (AD-67): nothing is
    /// published for it (fail closed); the reason is for the output status.
    KeyUnavailable(encrypt::KeyMissing),
}

/// One CMAF chunk (`moof` + `mdat`) of a track: its samples in one part (LL-HLS, AD-28).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackChunk {
    /// Index of the chunk among the chunks of its track in the segment, from 0. The first
    /// one starts with `styp`; the track's media segment is its chunks one after the other.
    pub index: u32,
    /// The bytes: (`styp` +) `moof` + `mdat`.
    pub data: Bytes,
    /// `tfdt` in timescale units.
    pub base_time: u64,
    /// Sum of the sample durations in timescale units.
    pub duration: u64,
    /// Number of samples.
    pub samples: u32,
    /// The chunk starts with a sync sample (audio: always).
    pub independent: bool,
    /// Raw 33-bit DTS (PTS for audio) of the first sample in the source.
    pub source_dts: u64,
}

/// One packaged part (LL-HLS, AD-28): a chunk for each track of the period that has samples
/// in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmafPart {
    /// Sequence number of the segment the part belongs to.
    pub sequence: u64,
    /// Index of the part within its segment, from 0.
    pub index: u32,
    /// The period of the segment.
    pub period: Arc<Period>,
    /// One entry per track of the period, in the same order: its chunk, or `None` when the
    /// part has no sample of the track.
    pub chunks: Vec<Option<TrackChunk>>,
    /// Start of the segment on the 90 kHz timeline (the anchor track's).
    pub segment_start_90k: u64,
    /// Duration of the anchor track's chunk on the 90 kHz clock.
    pub duration_90k: u64,
    /// The key period of the common encryption (AD-67) of the segment, when it encrypts.
    pub drm_period: Option<u64>,
}

impl CmafPart {
    /// Total bytes.
    pub fn len(&self) -> usize {
        self.chunks.iter().flatten().map(|c| c.data.len()).sum()
    }

    /// True when it holds no data.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What [`Packager::push_part`] made of a part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartOutcome {
    /// The chunks of the part.
    Part(CmafPart),
    /// The program cannot be remuxed; the reason.
    Unsupported(String),
    /// Nothing to publish for this part (no PMT or parameter sets yet, or its segment could
    /// not start).
    Pending,
    /// The DRM key of the segment's key period is not available (AD-67): the segment is not
    /// started and nothing is published (fail closed); the reason.
    KeyUnavailable(encrypt::KeyMissing),
}

/// The result of [`Packager::push_part`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartPackaged {
    /// With [`Self::closed`]: the last part of the closed segment, the samples of this part
    /// before the keyframe where the new configuration starts.
    pub tail: Option<CmafPart>,
    /// The segment in progress, closed before this part because its period cannot go on
    /// (a new decoder configuration): the part (from its keyframe on) then starts the next
    /// segment.
    pub closed: Option<CmafSegment>,
    /// The part.
    pub outcome: PartOutcome,
}

/// The segment being packaged part by part.
#[derive(Debug)]
struct OpenSegment {
    sequence: u64,
    period: Arc<Period>,
    /// Index of the anchor track in the period.
    anchor: usize,
    /// Start on the 90 kHz timeline.
    start_90k: u64,
    /// The chunks so far, per track of the period.
    chunks: Vec<Vec<TrackChunk>>,
    /// Parts so far.
    parts: u32,
    /// The key period of the common encryption of the segment (AD-67).
    drm_period: Option<u64>,
}

/// The elementary stream of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    H264,
    Hevc,
    Av1,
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
    /// AV1: the newest sequence header.
    av1: Option<av1::Av1Config>,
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
    /// The parameter sets of the track as slice headers need them (AD-67), with the sample
    /// entry they were made from.
    slice_params: Option<(SampleEntry, Arc<slice_header::SliceParams>)>,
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
            av1: None,
            audio: None,
            remainder: Vec::new(),
            audio_clock: None,
            samples: Vec::new(),
            next_time: None,
            frame_90k: 0,
            slice_params: None,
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
            Source::Av1 => self.av1.clone().map(SampleEntry::Av1),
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

    /// The parameter sets of the track for measuring slice headers (video), made again when
    /// the decoder configuration changed.
    fn slice_params(&mut self) -> Option<Arc<slice_header::SliceParams>> {
        let entry = self.entry()?;
        if let Some((cached, params)) = &self.slice_params
            && *cached == entry
        {
            return Some(Arc::clone(params));
        }
        let params = Arc::new(match &entry {
            SampleEntry::Avc(c) => slice_header::SliceParams::avc(&c.sps, &c.pps),
            SampleEntry::Hevc(c) => slice_header::SliceParams::hevc(&c.sps, &c.pps),
            SampleEntry::Av1(_) | SampleEntry::Audio { .. } => return None,
        });
        self.slice_params = Some((entry, Arc::clone(&params)));
        Some(params)
    }

    /// The track as common encryption sees it.
    fn codec(&self) -> SampleCodec {
        match self.source {
            Source::H264 => SampleCodec::Avc,
            Source::Hevc => SampleCodec::Hevc,
            // Never encrypted: a protected output refuses AV1 (see `on_pmt`).
            Source::Av1 => SampleCodec::Audio,
            Source::Audio(_) => SampleCodec::Audio,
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
            Source::Av1 => self.push_av1(pes),
            Source::Audio(codec) => self.push_audio(codec, pes),
        }
    }

    /// An AV1 temporal unit in the TS start-code format (or, from a source that does not
    /// follow the AOM specification, section 5 OBUs): the sample is the OBUs in section 5
    /// layout without temporal delimiters.
    fn push_av1(&mut self, pes: &Pes) {
        let mut section5 = Vec::with_capacity(pes.data.len());
        let data: &[u8] = if gammity_ts::av1::is_start_code_format(&pes.data) {
            if !gammity_ts::av1::from_start_code(&pes.data, &mut section5) {
                return;
            }
            &section5
        } else {
            &pes.data
        };
        let Some(obus) = gammity_ts::av1::parse_obus(data) else {
            return;
        };
        if let Some((obu, seq)) = gammity_ts::av1::find_sequence_header(&obus) {
            self.av1 = Some(av1::Av1Config {
                sequence_header: obu,
                seq,
            });
        }
        let reduced = self
            .av1
            .as_ref()
            .is_some_and(|c| c.seq.reduced_still_picture_header);
        let sync = gammity_ts::av1::is_key_frame(&obus, reduced);
        let mut sample = Vec::with_capacity(data.len());
        for o in obus
            .iter()
            .filter(|o| o.obu_type != gammity_ts::av1::OBU_TEMPORAL_DELIMITER)
        {
            gammity_ts::av1::write_obu(o.header, o.payload, &mut sample);
        }
        match (pes.pts, pes.dts.or(pes.pts)) {
            (Some(pts), Some(dts)) if !sample.is_empty() => self.samples.push(Sample {
                dts,
                pts,
                sync,
                duration: 0,
                data: sample,
            }),
            (None, _) | (_, None) => {
                if let Some(last) = self.samples.last_mut() {
                    last.data.extend_from_slice(&sample);
                    last.sync |= sync;
                }
            }
            _ => {}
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

/// The timeline shared by the packagers of the members of an ABR ladder (AD-36); see
/// [`Packager::with_anchor`]. Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct TimelineAnchor(Arc<std::sync::Mutex<AnchorPoints>>);

/// Epochs whose mapping a [`TimelineAnchor`] keeps (members that lag behind a worker restart
/// still find theirs).
const ANCHOR_EPOCHS: usize = 8;

impl TimelineAnchor {
    fn lock(&self) -> std::sync::MutexGuard<'_, AnchorPoints> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The shared availability start time, once a member finished a segment.
    pub fn availability_start(&self) -> Option<SystemTime> {
        self.lock().availability_start
    }
}

#[derive(Debug, Default)]
struct AnchorPoints {
    /// The mapping of the newest epochs.
    epochs: Vec<AnchorPoint>,
    availability_start: Option<SystemTime>,
}

impl AnchorPoints {
    /// The place on the timeline of raw DTS `dts` of `epoch`, if that epoch is known. The
    /// reference moves on to the newest placed timestamp, so two timestamps are never
    /// compared over more than the distance between members (not over the whole epoch,
    /// which may run for longer than half the 33-bit clock).
    fn follow(&mut self, epoch: u64, dts: u64) -> Option<i64> {
        let p = self.epochs.iter_mut().find(|p| p.epoch == epoch)?;
        let target = p.at + wrap_delta(dts, p.dts);
        if target > p.at {
            p.dts = dts;
            p.at = target;
        }
        Some(target)
    }

    /// Adds the mapping of a new epoch, forgetting the lowest epoch beyond
    /// [`ANCHOR_EPOCHS`].
    fn insert(&mut self, point: AnchorPoint) {
        if self.epochs.len() >= ANCHOR_EPOCHS
            && let Some(i) = self
                .epochs
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| p.epoch)
                .map(|(i, _)| i)
        {
            self.epochs.remove(i);
        }
        self.epochs.push(point);
    }
}

/// Where a source timestamp of one epoch lies on the shared timeline.
#[derive(Debug, Clone, Copy)]
struct AnchorPoint {
    epoch: u64,
    /// Raw 33-bit DTS.
    dts: u64,
    /// Its place on the timeline (90 kHz).
    at: i64,
}

/// `to - from` on the 33-bit clock, within half the clock range either way.
fn wrap_delta(to: u64, from: u64) -> i64 {
    let d = to.wrapping_sub(from) % WRAP;
    if d >= WRAP / 2 {
        d as i64 - WRAP as i64
    } else {
        d as i64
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

    /// A copy to try mappings on without moving this clock's unwrap state.
    fn probe(&self) -> Self {
        Self {
            last_raw: self.last_raw,
            last_unwrapped: self.last_unwrapped,
            offset: self.offset,
        }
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
    /// Low latency: the segment being packaged part by part.
    open: Option<OpenSegment>,
    /// Low latency: the `mfhd` sequence number of the latest part's chunks.
    chunk_number: u32,
    /// The timeline shared with the other packagers of an ABR ladder.
    anchor: Option<TimelineAnchor>,
    /// The ladder epoch of the segments being packaged ([`Self::set_epoch`]).
    epoch: u64,
    /// The epoch of the last segment placed on the timeline.
    seen_epoch: Option<u64>,
    /// The next segment starts a new period ([`Self::force_period`]).
    force_next_period: bool,
    /// Common encryption of the samples (AD-67).
    drm: Option<Arc<Encryptor>>,
    /// The `cenc` IV counter (AD-67): one for all tracks (they share the key), from the
    /// encryptor's random seed, one up per sample.
    iv_counter: u64,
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
            open: None,
            chunk_number: 0,
            anchor: None,
            epoch: 0,
            seen_epoch: None,
            force_next_period: false,
            drm: None,
            iv_counter: 0,
        }
    }

    /// Encrypts every fragment with common encryption (AD-67): the init segments of its
    /// periods describe the protection and the fragments carry `senc`/`saiz`/`saio`. The
    /// key period of a segment follows from its start on the media timeline, so the members
    /// of an ABR ladder (one shared timeline) change keys at the same segment.
    #[must_use]
    pub fn with_encryption(mut self, encryptor: Option<Arc<Encryptor>>) -> Self {
        self.iv_counter = encryptor.as_ref().map_or(0, |e| e.iv_start());
        self.drm = encryptor;
        self
    }

    /// The common encryption of the fragments, if any.
    pub fn encryption(&self) -> Option<&Arc<Encryptor>> {
        self.drm.as_ref()
    }

    /// The key period of a segment that starts at `start_90k` and lasts `duration_90k`,
    /// when encrypting. Keys of a key provider follow the wall clock (AD-67): the segment's
    /// program time (the availability start of the timeline plus its start; the ladder's
    /// shared one, or, before the first segment, the one it will get) in UTC seconds divided
    /// by `rotate_s`, so periods never repeat across restarts and agree between nodes.
    fn drm_period(&self, start_90k: u64, duration_90k: u64, now: SystemTime) -> Option<u64> {
        let enc = self.drm.as_ref()?;
        if !enc.has_source() {
            return Some(enc.key_period(start_90k));
        }
        let ast = self
            .availability_start
            .or_else(|| {
                self.anchor
                    .as_ref()
                    .and_then(TimelineAnchor::availability_start)
            })
            .unwrap_or_else(|| {
                let end = Duration::from_micros(
                    start_90k
                        .saturating_add(duration_90k)
                        .saturating_mul(1_000_000)
                        / PTS_HZ,
                );
                now.checked_sub(end).unwrap_or(now)
            });
        let wall = ast + Duration::from_micros(start_90k.saturating_mul(1_000_000) / PTS_HZ);
        let unix_s = wall
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Some(enc.wall_key_period(unix_s))
    }

    /// Makes the next segment start a new period: the output left media out before it (an
    /// ABR ladder member catching up with the shared numbering), which a player must see as
    /// a break.
    pub fn force_period(&mut self) {
        self.force_next_period = true;
    }

    /// Shares the timeline (and the availability start time) with the other packagers of
    /// an ABR ladder (AD-36): segments that start at the same source timestamps get the same
    /// decode times in every member, so their media segments line up for HLS and DASH.
    #[must_use]
    pub fn with_anchor(mut self, anchor: TimelineAnchor) -> Self {
        self.anchor = Some(anchor);
        self
    }

    /// The ladder epoch of the next segments (it moves on when the transcoder's worker
    /// restarts); a new epoch starts a new period, at the same segment in every member.
    pub fn set_epoch(&mut self, epoch: u64) {
        self.epoch = epoch;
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
            self.discontinuity();
        }
        self.feed(&segment.parts, false);
        if let Some(reason) = &self.unsupported {
            let reason = reason.clone();
            self.clear_samples();
            return Packaged::Unsupported(reason);
        }
        self.segment_90k = i64::try_from(segment.duration_90k).unwrap_or(0);
        let result = self.build(segment, sequence, now);
        self.clear_samples();
        result
    }

    /// The timeline breaks (the cutter flagged a discontinuity): PES in progress, partial
    /// audio frames and samples not yet written are dropped, and the clock is rebased.
    fn discontinuity(&mut self) {
        self.demux.reset();
        for t in &mut self.tracks {
            t.break_stream();
            t.samples.clear();
        }
        self.rebase = true;
    }

    fn clear_samples(&mut self) {
        for t in &mut self.tracks {
            t.samples.clear();
        }
    }

    /// Demuxes whole TS packets into samples. The video PES in progress is complete at the
    /// end (the cutter cuts segments and parts right before a video PES start); with
    /// `audio_clock` (parts of a radio program) the same holds for the audio PID the cutter
    /// times parts by: the first audio stream of the PMT.
    fn feed<B: AsRef<[u8]>>(&mut self, data: &[B], audio_clock: bool) {
        for part in data {
            for raw in part.as_ref().as_chunks::<TS_PACKET_SIZE>().0 {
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
        let flush = match self.tracks.iter().find(|t| t.kind() == TrackKind::Video) {
            Some(video) => Some(video.pid),
            None if audio_clock => self
                .pmt
                .as_ref()
                .and_then(|p| p.streams.iter().find(|s| s.kind() == StreamKind::Audio))
                .map(|s| s.pid)
                .filter(|pid| self.tracks.iter().any(|t| t.pid == *pid)),
            None => None,
        };
        if let Some(pid) = flush {
            self.demux.flush(pid, &mut self.pes);
            self.route();
        }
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
        if let Some(v) = pmt
            .streams
            .iter()
            .find(|s| s.kind() == StreamKind::Video || s.is_av1())
        {
            match v.codec() {
                Codec::H264 => wanted.push((v.pid, "video".into(), Source::H264, None)),
                Codec::Hevc => wanted.push((v.pid, "video".into(), Source::Hevc, None)),
                _ if v.is_av1() && self.drm.is_some() => {
                    self.unsupported = Some(
                        "AV1 cannot be encrypted (common encryption of AV1 is not supported): \
                         leave drm out or encode H.264 or HEVC"
                            .into(),
                    );
                }
                _ if v.is_av1() => wanted.push((v.pid, "video".into(), Source::Av1, None)),
                other => {
                    self.unsupported = Some(format!(
                        "{} cannot be remuxed to CMAF (H.264, HEVC and AV1 only)",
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
                Some("the program has no H.264/HEVC/AV1 video and no supported audio".into());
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

    /// The tracks that can start a segment (a decoder configuration and samples) and the
    /// anchor among them (the video track; radio: the first audio track). `None` when
    /// nothing can be published yet.
    fn ready_tracks(&self) -> Option<(Vec<usize>, usize)> {
        self.pmt.as_ref()?;
        let has_video = self.tracks.iter().any(|t| t.kind() == TrackKind::Video);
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
            return None;
        }
        // The timeline is anchored on the decode time of the first video picture (the
        // first audio frame for radio).
        let anchor = video.unwrap_or(ready[0]);
        Some((ready, anchor))
    }

    /// Places the segment that starts with the anchor's first sample on the timeline: rebases
    /// the clock after a discontinuity or a jump in the timestamps, and jumps ahead to the
    /// wall clock when the timeline fell behind it. `first_90k` is how long the segment (or
    /// its first part) lasts, `now` when it ended. Returns true when the timeline jumped to
    /// the wall clock (a new period is due).
    ///
    /// With a shared [`TimelineAnchor`] (ABR ladders) the timeline of every packager of the
    /// ladder is the same function of the source timestamps: the first packager to place a
    /// segment of an epoch decides as above and publishes the mapping; every other one (and
    /// every later segment of that epoch) follows it. A new epoch starts a new period.
    fn place_timeline(&mut self, anchor: usize, first_90k: u64, now: SystemTime) -> bool {
        let forced = std::mem::take(&mut self.force_next_period);
        self.place_shared_timeline(anchor, first_90k, now) || forced
    }

    fn place_shared_timeline(&mut self, anchor: usize, first_90k: u64, now: SystemTime) -> bool {
        let Some(shared) = self.anchor.clone() else {
            return self.place_own_timeline(anchor, first_90k, now);
        };
        let anchor_dts = self.tracks[anchor].samples[0].dts;
        let new_epoch = self.seen_epoch.is_some_and(|e| e != self.epoch);
        self.seen_epoch = Some(self.epoch);
        let mut points = shared.lock();
        if let Some(ast) = points.availability_start {
            self.availability_start = Some(ast);
        }
        if let Some(target) = points.follow(self.epoch, anchor_dts) {
            let mut probe = self.clock.probe();
            if self.rebase || probe.map(anchor_dts) != target {
                self.clock.rebase(anchor_dts, target);
                self.rebase = false;
            }
            return new_epoch;
        }
        let force = self.place_own_timeline(anchor, first_90k, now) || new_epoch;
        let at = self.clock.probe().map(anchor_dts);
        points.insert(AnchorPoint {
            epoch: self.epoch,
            dts: anchor_dts,
            at,
        });
        force
    }

    fn place_own_timeline(&mut self, anchor: usize, first_90k: u64, now: SystemTime) -> bool {
        let anchor_dts = self.tracks[anchor].samples[0].dts;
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
            let expected = wall - first_90k as i64;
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
        force_period
    }

    /// The decoder configurations of `ready`, and whether they continue the current period.
    fn period_entries(
        &self,
        ready: &[usize],
        force_period: bool,
    ) -> (Vec<(usize, SampleEntry)>, bool) {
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
        (entries, same_period)
    }

    /// Starts a new period (numbered `sequence`, starting at `start_90k`) with the tracks of
    /// `entries` and makes it the current one.
    fn new_period(
        &mut self,
        entries: &[(usize, SampleEntry)],
        sequence: u64,
        start_90k: u64,
        drm_period: Option<u64>,
    ) -> Arc<Period> {
        let drm_period = drm_period.unwrap_or(0);
        let tracks = entries
            .iter()
            .map(|(i, entry)| {
                let t = &self.tracks[*i];
                let timescale = t.timescale();
                // The key period was prepared before (`prepare_key`): its key is known.
                let protection = self
                    .drm
                    .as_ref()
                    .and_then(|e| e.init_protection(t.codec(), drm_period));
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
                    init: Bytes::from(init_segment_protected(
                        entry,
                        timescale,
                        t.language.as_deref(),
                        protection.as_ref(),
                    )),
                }
            })
            .collect();
        let p = Arc::new(Period {
            id: sequence,
            ordinal: self.periods,
            start_90k,
            tracks,
            drm: self.drm.clone().map(SharedEncryptor),
        });
        self.periods += 1;
        self.period = Some(Arc::clone(&p));
        p
    }

    /// Notes the end of a finished segment and returns the availability start time.
    fn segment_done(&mut self, start_90k: u64, duration_90k: u64, now: SystemTime) -> SystemTime {
        self.timeline_end = Some((start_90k + duration_90k) as i64);
        let ast = *self.availability_start.get_or_insert_with(|| {
            let end = Duration::from_micros((start_90k + duration_90k) * 1_000_000 / PTS_HZ);
            now.checked_sub(end).unwrap_or(now)
        });
        if let Some(shared) = &self.anchor {
            // The first availability start of the ladder is the one of every member.
            let ast = *shared.lock().availability_start.get_or_insert(ast);
            self.availability_start = Some(ast);
            return ast;
        }
        ast
    }

    fn build(&mut self, segment: &Segment, sequence: u64, now: SystemTime) -> Packaged {
        let Some((ready, anchor)) = self.ready_tracks() else {
            return Packaged::Pending;
        };
        // 1. Timeline.
        let force_period = self.place_timeline(anchor, segment.duration_90k, now);
        // 2. Period.
        let (entries, same_period) = self.period_entries(&ready, force_period);
        // 3. Fragments: timed first, so the start (and the key period) is known, then
        //    encrypted and written.
        let mut runs = Vec::with_capacity(entries.len());
        for &(i, _) in &entries {
            let samples = std::mem::take(&mut self.tracks[i].samples);
            let run = if self.tracks[i].kind() == TrackKind::Video {
                // `keyframe`: the cutter started the segment at a random access point (an
                // IDR, or an I picture with a recovery point as broadcasters send in open
                // GOPs).
                self.video_run(i, samples, self.segment_90k, segment.keyframe)
            } else {
                self.audio_run(i, samples)
            };
            runs.push((i, run));
        }
        let anchor_index = entries.iter().position(|(i, _)| *i == anchor).unwrap_or(0);
        let ts = self.tracks[anchor].timescale();
        let start_90k = rescale(runs[anchor_index].1.base, ts, PTS_HZ as u32);
        let duration_90k = rescale(runs[anchor_index].1.duration, ts, PTS_HZ as u32);
        let drm_period = self.drm_period(start_90k, duration_90k, now);
        if let Err(reason) = self.prepare_key(drm_period) {
            return Packaged::KeyUnavailable(reason);
        }
        let fragments: Vec<TrackFragment> = runs
            .into_iter()
            .map(|(i, mut run)| {
                let video = self.tracks[i].kind() == TrackKind::Video;
                let protection = self.protect(i, &mut run, drm_period);
                run.fragment(sequence as u32, video, protection.as_ref())
            })
            .collect();

        let period = match self.period.clone().filter(|_| same_period) {
            Some(p) => p,
            None => self.new_period(&entries, sequence, start_90k, drm_period),
        };
        let availability_start = self.segment_done(start_90k, duration_90k, now);
        Packaged::Segment(CmafSegment {
            sequence,
            period,
            fragments,
            start_90k,
            duration_90k,
            availability_start,
            key_period: None,
            key_uri: None,
            drm_period,
        })
    }

    /// Makes sure the key of `drm_period` is known (with keys from a key provider: pinned)
    /// before anything of a segment is encrypted or published.
    fn prepare_key(&self, drm_period: Option<u64>) -> Result<(), encrypt::KeyMissing> {
        match (&self.drm, drm_period) {
            (Some(enc), Some(period)) => enc.prepare(period),
            _ => Ok(()),
        }
    }

    /// Encrypts the samples of `run` (of track `i`) in place with the key of `drm_period`
    /// and returns what its boxes need; `None` without encryption.
    fn protect(
        &mut self,
        i: usize,
        run: &mut Run,
        drm_period: Option<u64>,
    ) -> Option<FragmentProtection> {
        let (Some(enc), Some(period)) = (self.drm.as_ref(), drm_period) else {
            return None;
        };
        let t = &mut self.tracks[i];
        let codec = t.codec();
        let params = t.slice_params();
        let mut data: Vec<Vec<u8>> = run
            .samples
            .iter_mut()
            .map(|s| std::mem::take(&mut s.data))
            .collect();
        let protection = enc.protect(
            period,
            codec,
            &mut data,
            &mut self.iv_counter,
            params.as_deref(),
        );
        let Some(protection) = protection else {
            // The key period was not prepared (cannot happen: segments prepare their key
            // first). Never publish the clear samples of a protected output.
            tracing::error!(
                period,
                "DRM: no key for a prepared key period; samples dropped"
            );
            for (s, mut d) in run.samples.iter_mut().zip(data) {
                d.fill(0);
                s.data = d;
            }
            return None;
        };
        for (s, d) in run.samples.iter_mut().zip(data) {
            s.data = d;
        }
        Some(protection)
    }

    /// Times the video samples (not empty) of a fragment or chunk that lasts `span_90k` (as
    /// the cutter measured it, from its first picture to the next segment or part).
    fn video_run(
        &mut self,
        i: usize,
        mut samples: Vec<Sample>,
        span_90k: i64,
        keyframe: bool,
    ) -> Run {
        let clock = &mut self.clock;
        let t = &mut self.tracks[i];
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
        // Parts are measured on the decode clock directly.
        let first_dts = times[0].0;
        let last_dts = times[times.len() - 1].0;
        let last = first_dts + span_90k - last_dts;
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
        for ((s, (dts, pts)), d) in samples.iter().zip(&times).zip(&deltas) {
            infos.push(SampleInfo {
                duration: u32::try_from(*d).unwrap_or(u32::MAX),
                size: u32::try_from(s.data.len()).unwrap_or(u32::MAX),
                flags: if s.sync { FLAGS_SYNC } else { FLAGS_NON_SYNC },
                cts_offset: i32::try_from(pts - dts).unwrap_or(0),
            });
        }
        let duration: u64 = deltas.iter().map(|d| *d as u64).sum();
        t.next_time = Some(base + duration);
        Run {
            infos,
            samples,
            base,
            duration,
        }
    }

    /// Times the audio samples (not empty) of a fragment or chunk. Frames that overlap the
    /// previous one by more than half a frame are dropped (never the last one).
    fn audio_run(&mut self, i: usize, mut samples: Vec<Sample>) -> Run {
        let clock = &mut self.clock;
        let t = &mut self.tracks[i];
        let ts = t.timescale();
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
        let infos: Vec<SampleInfo> = samples
            .iter()
            .map(|s| SampleInfo {
                duration: s.duration,
                size: u32::try_from(s.data.len()).unwrap_or(u32::MAX),
                flags: FLAGS_SYNC,
                cts_offset: 0,
            })
            .collect();
        let duration: u64 = samples.iter().map(|s| u64::from(s.duration)).sum();
        t.next_time = Some(base + duration);
        Run {
            infos,
            samples,
            base,
            duration,
        }
    }

    // --- Low latency: one CMAF chunk per part and track (AD-28) ---

    /// Packages the next part of the segment in progress (LL-HLS, AD-28), as the cutter
    /// reports it ([`Cutter::push_cuts`](crate::Cutter::push_cuts)); `sequence` is the
    /// number of the segment in progress, `now` when the part closed. Every track of the
    /// segment's period gets one CMAF chunk (`moof` + `mdat`; the first chunk of a track in
    /// a segment starts with `styp`) of its samples in the part: all video samples of the
    /// part, and the audio samples that start before the part ends on the timeline, so
    /// audio parts line up with the video parts by time (later frames wait for the next
    /// part). A track without such samples has no chunk in this part.
    ///
    /// The timeline and the period are decided when a segment starts (its first part). When
    /// a track's decoder configuration changes within a segment (or the PMT changes), the
    /// segment in progress is closed first ([`PartPackaged::closed`]) and the part starts a
    /// new segment, numbered `sequence + 1`, in a new period.
    ///
    /// [`Self::finish_segment`] closes the segment after its last part. Use either this pair
    /// or [`Self::push`] on one packager, not both.
    pub fn push_part(&mut self, part: &Part, sequence: u64, now: SystemTime) -> PartPackaged {
        if part.index == 0 {
            if part.discontinuity {
                self.discontinuity();
            }
            // A segment whose end never came is dropped.
            self.open = None;
        }
        self.feed(&part.parts, true);
        if let Some(reason) = &self.unsupported {
            let reason = reason.clone();
            self.open = None;
            self.clear_samples();
            return PartPackaged {
                tail: None,
                closed: None,
                outcome: PartOutcome::Unsupported(reason),
            };
        }
        let mut tail = None;
        let mut closed = None;
        let mut sequence = sequence;
        let mut span = part.duration_90k;
        let mut keyframe = part.independent;
        if part.index > 0 {
            let Some(open) = &self.open else {
                // The segment could not start (nothing to publish yet): skipped.
                self.clear_samples();
                return PartPackaged {
                    tail,
                    closed,
                    outcome: PartOutcome::Pending,
                };
            };
            if self.period_changed(open) {
                let open_sequence = open.sequence;
                let split = self.split_point(open);
                sequence = open_sequence + 1;
                // The new configuration starts at a keyframe, which need not start the
                // part: the pictures before it end the old segment.
                if let Some((k, before)) = split {
                    self.next_chunk_number(open_sequence);
                    tail = self.tail_part(k, before, part.independent);
                    span = span.saturating_sub(before);
                    keyframe = true;
                }
                closed = self.close_open(now);
            }
        }
        self.next_chunk_number(sequence);
        let outcome = if self.open.is_some() {
            self.next_part(part)
        } else {
            self.first_part(sequence, span, keyframe, now)
        };
        if matches!(
            outcome,
            PartOutcome::Pending | PartOutcome::KeyUnavailable(_)
        ) {
            self.clear_samples();
        }
        PartPackaged {
            tail,
            closed,
            outcome,
        }
    }

    /// The `mfhd` sequence number of the next chunks: one more than the last, and at least
    /// the segment's sequence number.
    fn next_chunk_number(&mut self, sequence: u64) {
        self.chunk_number = self.chunk_number.wrapping_add(1).max(sequence as u32);
    }

    /// Where the anchor's samples of this part reach a sync sample after the first one: its
    /// index and the time from the part's start to it (90 kHz).
    fn split_point(&self, open: &OpenSegment) -> Option<(usize, u64)> {
        let t = &self.tracks[self.track_of(&open.period.tracks[open.anchor])?];
        if t.kind() != TrackKind::Video {
            return None;
        }
        let k = t.samples.iter().position(|s| s.sync).filter(|k| *k > 0)?;
        let before = t.samples[k].dts.wrapping_sub(t.samples[0].dts) % WRAP;
        (before < PTS_HZ * 10).then_some((k, before))
    }

    /// The last part of the segment in progress when a new period starts within a part: the
    /// anchor's first `k` samples (lasting `span_90k`) and what the other tracks have up to
    /// there. The samples from the `k`-th on stay for the next segment.
    fn tail_part(&mut self, k: usize, span_90k: u64, keyframe: bool) -> Option<CmafPart> {
        let open = self.open.as_ref()?;
        let slots: Vec<Option<usize>> = open
            .period
            .tracks
            .iter()
            .map(|info| self.track_of(info))
            .collect();
        let drm = open.drm_period;
        let counts = Self::counts(open);
        let anchor_slot = open.anchor;
        let anchor = slots[anchor_slot]?;
        let rest = self.tracks[anchor].samples.split_off(k);
        let mut chunks: Vec<Option<TrackChunk>> = vec![None; slots.len()];
        let span = i64::try_from(span_90k).unwrap_or(0);
        chunks[anchor_slot] = self.chunk_of(anchor, span, keyframe, None, counts[anchor_slot], drm);
        self.tracks[anchor].samples = rest;
        self.other_chunks(&slots, anchor_slot, &mut chunks, &counts);
        match self.record(chunks) {
            PartOutcome::Part(p) => Some(p),
            _ => None,
        }
    }

    /// The number of chunks of every track of the segment in progress.
    fn counts(open: &OpenSegment) -> Vec<u32> {
        open.chunks
            .iter()
            .map(|c| u32::try_from(c.len()).unwrap_or(u32::MAX))
            .collect()
    }

    /// Closes the segment in progress after its last part (the cutter reported the segment,
    /// numbered `sequence`). The media segment of every track is the concatenation of its
    /// chunks.
    pub fn finish_segment(&mut self, sequence: u64, now: SystemTime) -> Packaged {
        if let Some(reason) = &self.unsupported {
            self.open = None;
            return Packaged::Unsupported(reason.clone());
        }
        match self.open.as_ref().map(|o| o.sequence) {
            Some(s) if s == sequence => self
                .close_open(now)
                .map_or(Packaged::Pending, Packaged::Segment),
            _ => {
                self.open = None;
                Packaged::Pending
            }
        }
    }

    /// The packager track of a period track.
    fn track_of(&self, info: &TrackInfo) -> Option<usize> {
        self.tracks
            .iter()
            .position(|t| t.pid == info.pid && t.kind() == info.kind)
    }

    /// Whether the segment in progress cannot go on in its period: a track's decoder
    /// configuration changed, or the elementary streams changed (a rebase is due).
    fn period_changed(&self, open: &OpenSegment) -> bool {
        self.rebase
            || open.period.tracks.iter().any(|info| {
                self.track_of(info)
                    .and_then(|i| self.tracks[i].entry())
                    .is_some_and(|e| e != info.entry)
            })
    }

    /// The first part of a segment: places it on the timeline and decides its period.
    /// The anchor's samples last `span_90k` and start with a sync sample when `keyframe`.
    fn first_part(
        &mut self,
        sequence: u64,
        span_90k: u64,
        keyframe: bool,
        now: SystemTime,
    ) -> PartOutcome {
        let Some((ready, anchor)) = self.ready_tracks() else {
            return PartOutcome::Pending;
        };
        let force_period = self.place_timeline(anchor, span_90k, now);
        let (entries, same_period) = self.period_entries(&ready, force_period);
        let slots: Vec<Option<usize>> = entries.iter().map(|(i, _)| Some(*i)).collect();
        let anchor_slot = entries.iter().position(|(i, _)| *i == anchor).unwrap_or(0);
        let span = i64::try_from(span_90k).unwrap_or(0);
        let Some(mut anchor_run) = self.run_of(anchor, span, keyframe, None) else {
            return PartOutcome::Pending;
        };
        let ts = self.tracks[anchor].timescale();
        let start_90k = rescale(anchor_run.base, ts, PTS_HZ as u32);
        let drm_period = self.drm_period(start_90k, span_90k, now);
        if let Err(reason) = self.prepare_key(drm_period) {
            return PartOutcome::KeyUnavailable(reason);
        }
        let anchor_chunk = self.finish_chunk(anchor, &mut anchor_run, 0, drm_period);
        let period = match self.period.clone().filter(|_| same_period) {
            Some(p) => p,
            None => self.new_period(&entries, sequence, start_90k, drm_period),
        };
        let mut chunks: Vec<Option<TrackChunk>> = vec![None; slots.len()];
        chunks[anchor_slot] = Some(anchor_chunk);
        self.open = Some(OpenSegment {
            sequence,
            period,
            anchor: anchor_slot,
            start_90k,
            chunks: vec![Vec::new(); slots.len()],
            parts: 0,
            drm_period,
        });
        let counts = vec![0u32; slots.len()];
        self.other_chunks(&slots, anchor_slot, &mut chunks, &counts);
        self.record(chunks)
    }

    /// A later part of the segment in progress.
    fn next_part(&mut self, part: &Part) -> PartOutcome {
        let Some(open) = &self.open else {
            return PartOutcome::Pending;
        };
        let slots: Vec<Option<usize>> = open
            .period
            .tracks
            .iter()
            .map(|info| self.track_of(info))
            .collect();
        let counts = Self::counts(open);
        let anchor_slot = open.anchor;
        let span = i64::try_from(part.duration_90k).unwrap_or(0);
        let drm = open.drm_period;
        let mut chunks: Vec<Option<TrackChunk>> = vec![None; slots.len()];
        if let Some(anchor) = slots[anchor_slot] {
            chunks[anchor_slot] = self.chunk_of(
                anchor,
                span,
                part.independent,
                None,
                counts[anchor_slot],
                drm,
            );
        }
        self.other_chunks(&slots, anchor_slot, &mut chunks, &counts);
        self.record(chunks)
    }

    /// The chunks of the tracks other than the anchor: their samples that start before the
    /// anchor's part ends on the timeline. Samples of tracks outside the period are dropped.
    fn other_chunks(
        &mut self,
        slots: &[Option<usize>],
        anchor_slot: usize,
        chunks: &mut [Option<TrackChunk>],
        counts: &[u32],
    ) {
        let drm = self.open.as_ref().and_then(|o| o.drm_period);
        let end_90k = slots[anchor_slot].and_then(|a| {
            let t = &self.tracks[a];
            t.next_time
                .map(|n| rescale(n, t.timescale(), PTS_HZ as u32) as i64)
        });
        for (slot, track) in slots.iter().enumerate() {
            if slot == anchor_slot {
                continue;
            }
            if let Some(i) = *track {
                chunks[slot] = match end_90k {
                    Some(end) => self.chunk_of(i, 0, false, Some(end), counts[slot], drm),
                    None => None,
                };
            }
        }
        for i in 0..self.tracks.len() {
            if !slots.contains(&Some(i)) {
                self.tracks[i].samples.clear();
            }
        }
    }

    /// The chunk of track `i`: all its samples, or (an audio track with `until_90k`) those
    /// that start before that time on the timeline. A video chunk lasts `span_90k` and
    /// starts with a sync sample when `keyframe` is set (see [`Self::video_run`]). `count`
    /// chunks of the track were made for the segment before (the first one gets `styp`).
    /// With encryption the samples are encrypted with the key of `drm_period`.
    fn chunk_of(
        &mut self,
        i: usize,
        span_90k: i64,
        keyframe: bool,
        until_90k: Option<i64>,
        count: u32,
        drm_period: Option<u64>,
    ) -> Option<TrackChunk> {
        let mut run = self.run_of(i, span_90k, keyframe, until_90k)?;
        Some(self.finish_chunk(i, &mut run, count, drm_period))
    }

    /// Encrypts (with `drm_period`) and writes chunk number `count` of track `i`.
    fn finish_chunk(
        &mut self,
        i: usize,
        run: &mut Run,
        count: u32,
        drm_period: Option<u64>,
    ) -> TrackChunk {
        let video = self.tracks[i].kind() == TrackKind::Video;
        let protection = self.protect(i, run, drm_period);
        run.chunk(count, self.chunk_number, video, protection.as_ref())
    }

    /// The timed samples of the chunk of track `i` (see [`Self::chunk_of`]); `None` when it
    /// has none.
    fn run_of(
        &mut self,
        i: usize,
        span_90k: i64,
        keyframe: bool,
        until_90k: Option<i64>,
    ) -> Option<Run> {
        let video = self.tracks[i].kind() == TrackKind::Video;
        let samples: Vec<Sample> = match until_90k.filter(|_| !video) {
            None => std::mem::take(&mut self.tracks[i].samples),
            Some(until) => {
                let ts = self.tracks[i].timescale();
                let until = rescale_i(until, PTS_HZ as u32, ts);
                // Frames far beyond the end have broken timestamps: they do not wait.
                let far = until + i64::from(ts) * 10;
                let clock = &mut self.clock;
                let t = &mut self.tracks[i];
                let n = t
                    .samples
                    .iter()
                    .position(|s| {
                        let at = rescale_i(clock.map(s.pts), PTS_HZ as u32, ts);
                        at >= until && at < far
                    })
                    .unwrap_or(t.samples.len());
                t.samples.drain(..n).collect()
            }
        };
        if samples.is_empty() {
            return None;
        }
        Some(if video {
            self.video_run(i, samples, span_90k, keyframe)
        } else {
            self.audio_run(i, samples)
        })
    }

    /// Adds the chunks of a part to the segment in progress.
    fn record(&mut self, chunks: Vec<Option<TrackChunk>>) -> PartOutcome {
        let Some(open) = &mut self.open else {
            return PartOutcome::Pending;
        };
        let ts = open.period.tracks[open.anchor].timescale;
        let duration_90k = chunks[open.anchor]
            .as_ref()
            .map_or(0, |c| rescale(c.duration, ts, PTS_HZ as u32));
        for (list, chunk) in open.chunks.iter_mut().zip(&chunks) {
            if let Some(c) = chunk {
                list.push(c.clone());
            }
        }
        let index = open.parts;
        open.parts += 1;
        PartOutcome::Part(CmafPart {
            sequence: open.sequence,
            index,
            period: Arc::clone(&open.period),
            chunks,
            segment_start_90k: open.start_90k,
            duration_90k,
            drm_period: open.drm_period,
        })
    }

    /// Closes the segment in progress: the media segment of every track is the
    /// concatenation of its chunks (one copy of the data, as much as writing a one-piece
    /// fragment costs). A track that got no chunk in the whole segment gets one of what it
    /// has waiting.
    fn close_open(&mut self, now: SystemTime) -> Option<CmafSegment> {
        let open = self.open.take()?;
        let mut fragments = Vec::with_capacity(open.chunks.len());
        for (slot, mut chunks) in open.chunks.into_iter().enumerate() {
            if chunks.is_empty()
                && let Some(i) = self.track_of(&open.period.tracks[slot])
            {
                chunks.extend(self.chunk_of(i, 0, false, None, 0, open.drm_period));
            }
            fragments.push(concat(&chunks));
        }
        let ts = open.period.tracks[open.anchor].timescale;
        let anchor = &fragments[open.anchor];
        let start_90k = if anchor.samples > 0 {
            rescale(anchor.base_time, ts, PTS_HZ as u32)
        } else {
            open.start_90k
        };
        let duration_90k = rescale(anchor.duration, ts, PTS_HZ as u32);
        let availability_start = self.segment_done(start_90k, duration_90k, now);
        Some(CmafSegment {
            sequence: open.sequence,
            period: open.period,
            fragments,
            start_90k,
            duration_90k,
            availability_start,
            key_period: None,
            key_uri: None,
            drm_period: open.drm_period,
        })
    }
}

/// The media segment of a track made of `chunks` (empty when there are none).
fn concat(chunks: &[TrackChunk]) -> TrackFragment {
    let data = match chunks {
        [one] => one.data.clone(),
        _ => {
            let mut v = Vec::with_capacity(chunks.iter().map(|c| c.data.len()).sum());
            for c in chunks {
                v.extend_from_slice(&c.data);
            }
            Bytes::from(v)
        }
    };
    TrackFragment {
        data,
        base_time: chunks.first().map_or(0, |c| c.base_time),
        duration: chunks.iter().map(|c| c.duration).sum(),
        samples: chunks.iter().map(|c| c.samples).sum(),
        source_dts: chunks.first().map_or(0, |c| c.source_dts),
    }
}

/// Timed samples of one fragment or chunk of a track.
struct Run {
    infos: Vec<SampleInfo>,
    samples: Vec<Sample>,
    base: u64,
    duration: u64,
}

impl Run {
    fn write(
        &self,
        styp: bool,
        sequence: u32,
        video: bool,
        protection: Option<&FragmentProtection>,
    ) -> Vec<u8> {
        let data: Vec<&[u8]> = self.samples.iter().map(|s| s.data.as_slice()).collect();
        chunk_protected(
            styp,
            sequence,
            self.base,
            &self.infos,
            &data,
            video,
            protection,
        )
    }

    /// A whole media segment (`styp` + `moof` + `mdat`).
    fn fragment(
        &self,
        sequence: u32,
        video: bool,
        protection: Option<&FragmentProtection>,
    ) -> TrackFragment {
        TrackFragment {
            source_dts: self.samples[0].dts,
            data: Bytes::from(self.write(true, sequence, video, protection)),
            base_time: self.base,
            duration: self.duration,
            samples: u32::try_from(self.infos.len()).unwrap_or(u32::MAX),
        }
    }

    /// Chunk number `index` of its track in the segment (the first starts with `styp`).
    fn chunk(
        &self,
        index: u32,
        sequence: u32,
        video: bool,
        protection: Option<&FragmentProtection>,
    ) -> TrackChunk {
        TrackChunk {
            index,
            data: Bytes::from(self.write(index == 0, sequence, video, protection)),
            base_time: self.base,
            duration: self.duration,
            samples: u32::try_from(self.infos.len()).unwrap_or(u32::MAX),
            independent: self.infos.first().is_some_and(|i| i.flags == FLAGS_SYNC),
            source_dts: self.samples[0].dts,
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "anchor_tests.rs"]
mod anchor_tests;
