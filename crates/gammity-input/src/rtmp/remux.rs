//! FLV audio and video tag bodies (as RTMP carries them) to an SPTS (AD-24).
//!
//! [`FlvRemux`] takes the media messages of one RTMP connection and turns them into TS with
//! [`EsMuxer`]:
//!
//! - **Sequence headers.** The AVCDecoderConfigurationRecord or HEVCDecoderConfigurationRecord
//!   gives the NAL length size and the parameter sets (put in front of every keyframe that
//!   lacks them, [`es_mux::annex_b`]); the AV1CodecConfigurationRecord (or the AV1 video
//!   descriptor of an MPEG2TSSequenceStart) gives the TS descriptor and the sequence header
//!   OBU (put in front of every key frame that lacks it; AV1 goes into the TS in the AOM
//!   start-code format, [`gammity_ts::av1`]); the AudioSpecificConfig gives the [`AacConfig`]
//!   for the ADTS headers. The muxer is built once both tracks have their header, or
//!   [`HEADER_WAIT`] after the first header (audio-only and video-only publishers). A header
//!   that changes the set of codecs rebuilds the muxer with [`EsMuxer::continuing`]
//!   (continuity counters go on, a new PMT version, `discontinuity_indicator`); new parameter
//!   sets of the same codec are only stored.
//! - **Timestamps.** RTMP timestamps are 32-bit milliseconds. They are unwrapped onto one
//!   extended timeline that starts at the first message; a jump of more than [`JUMP_MS`]
//!   (an encoder that restarted its clock) is folded away, so the output timeline keeps
//!   running. The composition time offset of a video frame gives its PTS. 90 kHz values sit
//!   on [`TIMELINE_BASE_MS`] so they never go negative.
//! - **Pacing.** Frames are released at the pace of their timestamps (anchored at the first
//!   frame released): a publisher that sends faster than real time (ffmpeg without `-re`) is
//!   not passed on in bursts. Once the frames waiting span more than [`MAX_BACKLOG`], the
//!   queue drops everything before the newest video keyframe (the newest frame for
//!   audio-only) and anchors again, so nothing is buffered without bound. When that keyframe
//!   is the oldest frame waiting (a GOP longer than the backlog), the whole queue goes and
//!   video waits for the next keyframe. After a stall of
//!   the publisher, frames that are late go out at once, but at most [`LATE_REANCHOR`] worth;
//!   the pace is anchored again from there.
//! - **Unsupported codecs** (MP3, VP6, VP9, Opus, ...) are reported once per connection and
//!   that track is ignored. VP9 has no standard MPEG-TS mapping, so it cannot be turned into
//!   TS. Packet types of supported codecs that carry no frames (the enhanced RTMP metadata
//!   ffmpeg sends after an HEVC or AV1 header, command frames) are skipped quietly.
//!
//! Nothing here does I/O; the caller feeds [`FlvRemux::media`], calls [`FlvRemux::poll`]
//! when [`FlvRemux::next_wake`] says so (and every [`TICK`] to keep the PCR running), and
//! publishes [`FlvRemux::take_output`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_rtmp::{AudioPacket, MediaKind, VideoCodec, VideoPacket};
use gammity_ts::av1;
use gammity_ts::es_mux::{self, AacConfig, EsCodec, EsFrame, EsMuxer, NalCodec};

use super::PublisherStats;

/// Longest wait for the sequence header of the second track after the first one arrived.
pub(crate) const HEADER_WAIT: Duration = Duration::from_secs(2);
/// Largest span of queued frames before the queue drops to the newest keyframe.
pub(crate) const MAX_BACKLOG: Duration = Duration::from_secs(5);
/// A frame this late re-anchors the pacing.
pub(crate) const LATE_REANCHOR: Duration = Duration::from_secs(1);
/// How often the muxer should be ticked to keep the PCR running.
pub(crate) const TICK: Duration = Duration::from_millis(20);
/// Offset of the extended timeline: the first message is at this many milliseconds.
pub(crate) const TIMELINE_BASE_MS: i64 = 10_000;
/// A timestamp step larger than this (either way) is a jump, not media time.
pub(crate) const JUMP_MS: i64 = 10_000;
/// Gap put in place of a timestamp jump (about one frame).
const JUMP_FILL_MS: i64 = 40;
/// Most bytes queued for pacing, whatever their timestamps say.
const MAX_QUEUE_BYTES: usize = 64 * 1024 * 1024;
/// Most parameter sets kept from one decoder configuration record.
const MAX_PARAMETER_SETS: usize = 32;

const MAX_BACKLOG_90K: u64 = MAX_BACKLOG.as_secs() * 90_000;
const LATE_REANCHOR_90K: u64 = LATE_REANCHOR.as_secs() * 90_000;

/// Video codec as stored in [`PublisherStats`]: 0 none, 1 H.264, 2 H.265, 3 AV1.
pub(crate) const VIDEO_H264: u8 = 1;
pub(crate) const VIDEO_H265: u8 = 2;
pub(crate) const VIDEO_AV1: u8 = 3;
/// Audio codec as stored in [`PublisherStats`]: 0 none, 1 AAC.
pub(crate) const AUDIO_AAC: u8 = 1;

/// What the caller should log once (a codec the remuxer ignores).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The video track uses a codec that is not supported; it is ignored.
    UnsupportedVideo(String),
    /// The audio track uses a codec that is not supported; it is ignored.
    UnsupportedAudio(String),
    /// A sequence header could not be parsed; the track is ignored until a valid one.
    BadHeader(&'static str),
}

impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVideo(c) => {
                write!(
                    f,
                    "video codec {c} is not supported; the video track is ignored"
                )
            }
            Self::UnsupportedAudio(c) => {
                write!(
                    f,
                    "audio codec {c} is not supported; the audio track is ignored"
                )
            }
            Self::BadHeader(what) => write!(f, "invalid {what}; the track is ignored"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VideoState {
    /// H.264 or H.265: length-prefixed NAL units.
    Nal {
        codec: VideoCodec,
        nal_length_size: usize,
        params: Vec<Vec<u8>>,
    },
    /// AV1: section 5 OBUs.
    Av1 {
        /// The AV1 video descriptor of the PMT.
        descriptor: [u8; 4],
        /// The newest sequence header OBU (section 5 layout), from the configuration record
        /// or in-band.
        sequence_header: Option<Vec<u8>>,
        /// `reduced_still_picture_header` of that sequence header.
        reduced_still_picture_header: bool,
    },
}

impl VideoState {
    fn codec(&self) -> VideoCodec {
        match self {
            Self::Nal { codec, .. } => *codec,
            Self::Av1 { .. } => VideoCodec::Av1,
        }
    }

    fn es_codec(&self) -> EsCodec {
        match self {
            Self::Nal {
                codec: VideoCodec::Hevc,
                ..
            } => EsCodec::H265,
            Self::Nal { .. } => EsCodec::H264,
            Self::Av1 { descriptor, .. } => EsCodec::Av1 {
                descriptor: *descriptor,
            },
        }
    }

    /// The state of an AV1CodecConfigurationRecord.
    fn from_av1c(record: &[u8]) -> Result<Self, &'static str> {
        const WHAT: &str = "AV1 configuration record";
        let (head, config_obus) = av1::parse_av1c(record).ok_or(WHAT)?;
        let obus = av1::parse_obus(config_obus).ok_or(WHAT)?;
        let found = av1::find_sequence_header(&obus);
        Ok(Self::Av1 {
            descriptor: av1::ts_descriptor(head),
            reduced_still_picture_header: found
                .as_ref()
                .is_some_and(|(_, seq)| seq.reduced_still_picture_header),
            sequence_header: found.map(|(obu, _)| obu),
        })
    }

    /// The state of an MPEG2TSSequenceStart: the AV1 video descriptor, with or without its
    /// tag and length. The sequence header comes in-band.
    fn from_av1_descriptor(d: &[u8]) -> Result<Self, &'static str> {
        const WHAT: &str = "AV1 video descriptor";
        let body = match d {
            [av1::VIDEO_DESCRIPTOR_TAG, len, rest @ ..] if *len >= 4 => rest,
            _ => d,
        };
        let descriptor: [u8; 4] = body.get(..4).and_then(|b| b.try_into().ok()).ok_or(WHAT)?;
        // marker 1, version 1
        if descriptor[0] != 0x81 {
            return Err(WHAT);
        }
        Ok(Self::Av1 {
            descriptor,
            sequence_header: None,
            reduced_still_picture_header: false,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Track {
    Video,
    Audio,
}

#[derive(Debug)]
struct Queued {
    track: Track,
    dts: u64,
    pts: u64,
    keyframe: bool,
    data: Vec<u8>,
}

/// Unwraps 32-bit millisecond timestamps onto one extended timeline (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct Timeline {
    last_raw: Option<u32>,
    /// Extended milliseconds of the last message.
    last: i64,
    jumps: u64,
}

impl Timeline {
    /// The extended time of `raw` in milliseconds (0 for the first message).
    pub(crate) fn map(&mut self, raw: u32) -> i64 {
        let Some(prev) = self.last_raw.replace(raw) else {
            return 0;
        };
        // The signed distance handles the wrap at 2^32 and slightly earlier messages of the
        // other track.
        let step = i64::from(raw.wrapping_sub(prev) as i32);
        let step = if step.abs() > JUMP_MS {
            self.jumps += 1;
            JUMP_FILL_MS
        } else {
            step
        };
        self.last += step;
        self.last
    }

    /// Jumps folded away so far.
    pub(crate) fn jumps(&self) -> u64 {
        self.jumps
    }
}

/// Turns the media of one RTMP publisher into TS; see the module docs.
#[derive(Debug)]
pub(crate) struct FlvRemux {
    start: Instant,
    timeline: Timeline,
    jumps_counted: u64,
    video: Option<VideoState>,
    audio: Option<AacConfig>,
    first_header: Option<Instant>,
    mux: Option<EsMuxer>,
    mux_codecs: Vec<EsCodec>,
    video_track: Option<usize>,
    audio_track: Option<usize>,
    /// Video frames are dropped until the first keyframe (after a codec change too).
    waiting_for_keyframe: bool,
    queue: VecDeque<Queued>,
    queue_bytes: usize,
    /// Timestamp (90 kHz) and moment the pacing is anchored at.
    anchor: Option<(u64, Instant)>,
    out: Vec<u8>,
    video_notice: bool,
    audio_notice: bool,
    stats: Arc<PublisherStats>,
    nals: Vec<(usize, usize)>,
}

impl FlvRemux {
    pub(crate) fn new(stats: Arc<PublisherStats>, now: Instant) -> Self {
        Self {
            start: now,
            timeline: Timeline::default(),
            jumps_counted: 0,
            video: None,
            audio: None,
            first_header: None,
            mux: None,
            mux_codecs: Vec::new(),
            video_track: None,
            audio_track: None,
            waiting_for_keyframe: true,
            queue: VecDeque::new(),
            queue_bytes: 0,
            anchor: None,
            out: Vec::with_capacity(64 * 1024),
            video_notice: false,
            audio_notice: false,
            stats,
            nals: Vec::new(),
        }
    }

    /// Whether a muxer is running (both headers, or one after [`HEADER_WAIT`]).
    #[cfg(test)]
    pub(crate) fn is_muxing(&self) -> bool {
        self.mux.is_some()
    }

    /// Handles one media message. Returns a notice to log (at most once per kind and
    /// connection).
    pub(crate) fn media(
        &mut self,
        kind: MediaKind,
        timestamp_ms: u32,
        data: &Bytes,
        now: Instant,
    ) -> Option<Notice> {
        self.stats.bytes.add(data.len() as u64);
        let ms = self.timeline.map(timestamp_ms);
        if self.timeline.jumps() != self.jumps_counted {
            self.jumps_counted = self.timeline.jumps();
            self.stats.discontinuities.inc();
        }
        let notice = match kind {
            MediaKind::Video => self.video_message(ms, data, now),
            MediaKind::Audio => self.audio_message(ms, data, now),
        };
        self.poll(now);
        notice
    }

    fn video_message(&mut self, ms: i64, data: &Bytes, now: Instant) -> Option<Notice> {
        let packet = match VideoPacket::parse(data) {
            Ok(p) => p,
            Err(_) => {
                self.stats.malformed.inc();
                return None;
            }
        };
        match packet {
            VideoPacket::SequenceStart {
                codec: VideoCodec::Vp9,
                ..
            }
            | VideoPacket::Mpeg2TsSequenceStart {
                codec: VideoCodec::Vp9,
                ..
            }
            | VideoPacket::CodedFrames {
                codec: VideoCodec::Vp9,
                ..
            } => self.notice_video(Notice::UnsupportedVideo(VP9_NAME.to_owned())),
            VideoPacket::SequenceStart { codec, config } => {
                let parsed = match codec {
                    VideoCodec::Avc => parse_avcc(&config),
                    VideoCodec::Hevc => parse_hvcc(&config),
                    VideoCodec::Av1 => {
                        return self.video_header(VideoState::from_av1c(&config), now);
                    }
                    VideoCodec::Vp9 => return None,
                };
                let state = parsed.map(|(nal_length_size, params)| VideoState::Nal {
                    codec,
                    nal_length_size,
                    params,
                });
                self.video_header(state, now)
            }
            VideoPacket::Mpeg2TsSequenceStart { codec, descriptor } => {
                if codec == VideoCodec::Av1 {
                    self.video_header(VideoState::from_av1_descriptor(&descriptor), now)
                } else {
                    // Defined for AV1 only.
                    None
                }
            }
            VideoPacket::CodedFrames {
                codec,
                frame_type,
                composition_time_ms,
                data,
            } => {
                let (au, idr) = match self.video.as_mut().filter(|v| v.codec() == codec)? {
                    VideoState::Nal {
                        codec,
                        nal_length_size,
                        params,
                    } => {
                        let nal_codec = if *codec == VideoCodec::Hevc {
                            NalCodec::H265
                        } else {
                            NalCodec::H264
                        };
                        self.nals.clear();
                        if !split_nals(&data, *nal_length_size, &mut self.nals) {
                            self.stats.malformed.inc();
                            return None;
                        }
                        let nals: Vec<&[u8]> =
                            self.nals.iter().map(|&(a, b)| &data[a..b]).collect();
                        let params: Vec<&[u8]> = params.iter().map(Vec::as_slice).collect();
                        let mut au = Vec::with_capacity(data.len() + 64);
                        let idr = es_mux::annex_b(nal_codec, &nals, &params, &mut au);
                        (au, idr)
                    }
                    VideoState::Av1 {
                        sequence_header,
                        reduced_still_picture_header,
                        ..
                    } => {
                        let Some(au) = av1_access_unit(
                            &data,
                            frame_type.is_key(),
                            sequence_header,
                            reduced_still_picture_header,
                        ) else {
                            self.stats.malformed.inc();
                            return None;
                        };
                        au
                    }
                };
                if au.is_empty() {
                    return None;
                }
                let keyframe = idr || (codec != VideoCodec::Av1 && frame_type.is_key());
                if self.waiting_for_keyframe {
                    if !keyframe {
                        return None;
                    }
                    self.waiting_for_keyframe = false;
                }
                if keyframe {
                    self.stats.keyframes.inc();
                }
                self.stats.video_frames.inc();
                let dts = to_90k(ms);
                let pts = to_90k(ms + i64::from(composition_time_ms)).max(dts);
                self.enqueue(Queued {
                    track: Track::Video,
                    dts,
                    pts,
                    keyframe,
                    data: au,
                });
                None
            }
            // The end of a sequence carries no frame; a new header may follow.
            VideoPacket::SequenceEnd { .. } => None,
            VideoPacket::Unsupported {
                codec_id,
                fourcc,
                packet_type,
            } => {
                let supported = matches!(codec_id, Some(7))
                    || matches!(fourcc, Some(f) if matches!(&f, b"avc1" | b"hvc1" | b"av01"));
                match (codec_id, fourcc) {
                    // Metadata and other packet types of a supported codec without a frame.
                    _ if supported => None,
                    // Enhanced RTMP without a FourCC: multitrack video, or a command frame.
                    (None, None) if packet_type == Some(6) => self.notice_video(
                        Notice::UnsupportedVideo("multitrack enhanced RTMP video".to_owned()),
                    ),
                    (None, None) => None,
                    (_, Some(f)) => self.notice_video(Notice::UnsupportedVideo(fourcc_name(f))),
                    (Some(id), None) => {
                        self.notice_video(Notice::UnsupportedVideo(legacy_video_name(id)))
                    }
                }
            }
        }
    }

    fn audio_message(&mut self, ms: i64, data: &Bytes, now: Instant) -> Option<Notice> {
        let packet = match AudioPacket::parse(data) {
            Ok(p) => p,
            Err(_) => {
                self.stats.malformed.inc();
                return None;
            }
        };
        match packet {
            AudioPacket::AacSequenceHeader(asc) => match AacConfig::parse(&asc) {
                Some(config) => {
                    if self.audio != Some(config) {
                        self.audio = Some(config);
                        self.stats
                            .audio_codec
                            .store(AUDIO_AAC, std::sync::atomic::Ordering::Relaxed);
                        self.first_header.get_or_insert(now);
                    }
                    None
                }
                None => self.notice_audio(Notice::BadHeader("AAC AudioSpecificConfig")),
            },
            AudioPacket::AacRaw(frame) => {
                let config = self.audio?;
                // With a video track, audio starts with the first keyframe.
                if self.video.is_some() && self.waiting_for_keyframe {
                    return None;
                }
                let mut adts = Vec::with_capacity(frame.len() + 7);
                if !es_mux::adts(&config, &frame, &mut adts) {
                    self.stats.malformed.inc();
                    return None;
                }
                self.stats.audio_frames.inc();
                let ts = to_90k(ms);
                self.enqueue(Queued {
                    track: Track::Audio,
                    dts: ts,
                    pts: ts,
                    keyframe: true,
                    data: adts,
                });
                None
            }
            AudioPacket::Unsupported { sound_format } => {
                self.notice_audio(Notice::UnsupportedAudio(sound_format_name(sound_format)))
            }
            // AAC packets without a frame (sequence end, ...).
            AudioPacket::Enhanced {
                fourcc: Some(f), ..
            } if &f == b"mp4a" => None,
            AudioPacket::Enhanced { fourcc, .. } => {
                let name = match fourcc {
                    Some(f) => audio_fourcc_name(f),
                    None => "multitrack enhanced RTMP audio".to_owned(),
                };
                self.notice_audio(Notice::UnsupportedAudio(name))
            }
        }
    }

    /// Takes over a parsed video sequence header (or reports a broken one).
    fn video_header(
        &mut self,
        state: Result<VideoState, &'static str>,
        now: Instant,
    ) -> Option<Notice> {
        let state = match state {
            Ok(state) => state,
            Err(what) => return self.notice_video(Notice::BadHeader(what)),
        };
        if self.video.as_ref() != Some(&state) {
            let code = match state.codec() {
                VideoCodec::Hevc => VIDEO_H265,
                VideoCodec::Av1 => VIDEO_AV1,
                _ => VIDEO_H264,
            };
            self.stats
                .video_codec
                .store(code, std::sync::atomic::Ordering::Relaxed);
            self.video = Some(state);
            self.first_header.get_or_insert(now);
        }
        None
    }

    fn notice_video(&mut self, notice: Notice) -> Option<Notice> {
        (!std::mem::replace(&mut self.video_notice, true)).then_some(notice)
    }

    fn notice_audio(&mut self, notice: Notice) -> Option<Notice> {
        (!std::mem::replace(&mut self.audio_notice, true)).then_some(notice)
    }

    fn enqueue(&mut self, frame: Queued) {
        self.queue_bytes += frame.data.len();
        self.queue.push_back(frame);
        let span = match (self.queue.front(), self.queue.back()) {
            (Some(a), Some(b)) => b.dts.saturating_sub(a.dts),
            _ => 0,
        };
        if span > MAX_BACKLOG_90K || self.queue_bytes > MAX_QUEUE_BYTES {
            self.drop_backlog();
        }
    }

    /// Drops the queue up to the newest video keyframe (or the newest frame without video).
    ///
    /// When that keyframe is the oldest frame waiting, keeping it would keep the whole
    /// backlog (and drop nothing on every later frame): the queue is dropped entirely and
    /// video waits for the next keyframe.
    fn drop_backlog(&mut self) {
        let keep_from = if self.video.is_some() {
            self.queue
                .iter()
                .rposition(|f| f.track == Track::Video && f.keyframe)
                .filter(|&i| i > 0)
        } else {
            self.queue.len().checked_sub(1)
        };
        let keep_from = match keep_from {
            Some(i) => i,
            None => {
                // No later keyframe to start from: wait for the next one.
                self.waiting_for_keyframe = true;
                self.queue.len()
            }
        };
        let dropped = self.queue.drain(..keep_from).count();
        if dropped == 0 {
            return;
        }
        self.queue_bytes = self.queue.iter().map(|f| f.data.len()).sum();
        self.stats.dropped_frames.add(dropped as u64);
        self.anchor = None;
    }

    /// Builds or rebuilds the muxer when due, releases the frames whose time has come and
    /// keeps the PCR running.
    pub(crate) fn poll(&mut self, now: Instant) {
        self.update_mux(now);
        let Some(mux) = self.mux.as_mut() else {
            return;
        };
        let clock = clock_90k(self.start, now);
        while let Some(front) = self.queue.front() {
            let (at, since) = *self.anchor.get_or_insert((front.dts, now));
            let due = at + clock_90k(since, now);
            if front.dts > due {
                break;
            }
            if due - front.dts > LATE_REANCHOR_90K {
                // The publisher stalled: catch up by at most `LATE_REANCHOR` at once, pace
                // the rest again.
                self.anchor = Some((front.dts + LATE_REANCHOR_90K, now));
            }
            let Some(frame) = self.queue.pop_front() else {
                break;
            };
            self.queue_bytes -= frame.data.len();
            let track = match frame.track {
                Track::Video => self.video_track,
                Track::Audio => self.audio_track,
            };
            if let Some(track) = track {
                mux.write(
                    &EsFrame {
                        track,
                        pts: frame.pts,
                        dts: frame.dts,
                        keyframe: frame.keyframe,
                        data: &frame.data,
                    },
                    clock,
                    &mut self.out,
                );
            }
        }
        mux.tick(clock, &mut self.out);
    }

    fn update_mux(&mut self, now: Instant) {
        let mut codecs = Vec::with_capacity(2);
        let video = self.video.as_ref().map(VideoState::es_codec);
        if let Some(v) = &video {
            codecs.push(v.clone());
        }
        if let Some(a) = self.audio {
            codecs.push(EsCodec::Aac(a));
        }
        if codecs.is_empty() || codecs == self.mux_codecs {
            return;
        }
        let both = self.video.is_some() && self.audio.is_some();
        let waited = self
            .first_header
            .is_some_and(|t| now.saturating_duration_since(t) >= HEADER_WAIT);
        if self.mux.is_none() && !both && !waited {
            return;
        }
        let built = match &self.mux {
            Some(previous) => EsMuxer::continuing(&codecs, previous),
            None => EsMuxer::new(&codecs),
        };
        let Ok(mux) = built else { return };
        let video_changed = self.mux_codecs.first().filter(|c| c.is_video()) != video.as_ref();
        if self.mux.is_some() {
            self.stats.discontinuities.inc();
            if video_changed && video.is_some() {
                self.waiting_for_keyframe = true;
                self.queue.retain(|f| f.track != Track::Video);
                self.queue_bytes = self.queue.iter().map(|f| f.data.len()).sum();
            }
        }
        self.video_track = video.as_ref().map(|_| 0);
        self.audio_track = self.audio.map(|_| usize::from(video.is_some()));
        self.mux = Some(mux);
        self.mux_codecs = codecs;
    }

    /// When [`poll`](Self::poll) should run next for a queued frame or the header wait;
    /// `None` when only the regular tick is due.
    pub(crate) fn next_wake(&self) -> Option<Instant> {
        if self.mux.is_none() {
            return self.first_header.map(|t| t + HEADER_WAIT);
        }
        let front = self.queue.front()?;
        let (at, since) = self.anchor?;
        let ahead = front.dts.saturating_sub(at);
        Some(since + Duration::from_micros(ahead * 100 / 9))
    }

    /// The TS written since the last call.
    pub(crate) fn take_output(&mut self) -> Option<Bytes> {
        if self.out.is_empty() {
            return None;
        }
        Some(Bytes::from(std::mem::replace(
            &mut self.out,
            Vec::with_capacity(64 * 1024),
        )))
    }

    /// Frames waiting for their time.
    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.queue.len()
    }
}

/// Milliseconds on the extended timeline to 90 kHz ticks.
fn to_90k(ms: i64) -> u64 {
    u64::try_from(ms + TIMELINE_BASE_MS).unwrap_or(0) * 90
}

/// 90 kHz ticks between `since` and `now`.
fn clock_90k(since: Instant, now: Instant) -> u64 {
    let us = now.saturating_duration_since(since).as_micros();
    u64::try_from(us * 9 / 100).unwrap_or(u64::MAX)
}

/// Splits length-prefixed NAL units (AVCC/HVCC layout) into `(start, end)` ranges. `false`
/// when a length runs past the end.
fn split_nals(data: &[u8], len_size: usize, out: &mut Vec<(usize, usize)>) -> bool {
    let mut pos = 0;
    while pos < data.len() {
        let Some(header) = data.get(pos..pos + len_size) else {
            return false;
        };
        let len = header
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
        pos += len_size;
        let Some(end) = pos.checked_add(len).filter(|&e| e <= data.len()) else {
            return false;
        };
        if len > 0 {
            out.push((pos, end));
        }
        pos = end;
    }
    true
}

/// Reads `count` 16-bit-length-prefixed NAL units at `pos`.
fn read_nal_list(
    b: &[u8],
    pos: &mut usize,
    count: usize,
    keep: bool,
    out: &mut Vec<Vec<u8>>,
) -> Result<(), &'static str> {
    for _ in 0..count {
        let len_bytes = b.get(*pos..*pos + 2).ok_or("truncated parameter set")?;
        let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        let nal = b
            .get(*pos + 2..*pos + 2 + len)
            .ok_or("truncated parameter set")?;
        *pos += 2 + len;
        if keep && !nal.is_empty() {
            if out.len() >= MAX_PARAMETER_SETS {
                return Err("too many parameter sets");
            }
            out.push(nal.to_vec());
        }
    }
    Ok(())
}

/// Parses an AVCDecoderConfigurationRecord: the NAL length size and the SPS and PPS.
pub(crate) fn parse_avcc(b: &[u8]) -> Result<(usize, Vec<Vec<u8>>), &'static str> {
    const WHAT: &str = "H.264 decoder configuration";
    if b.len() < 7 || b[0] != 1 {
        return Err(WHAT);
    }
    let nal_length_size = usize::from(b[4] & 0x03) + 1;
    if nal_length_size == 3 {
        return Err(WHAT);
    }
    let mut params = Vec::new();
    let mut pos = 6;
    read_nal_list(b, &mut pos, usize::from(b[5] & 0x1F), true, &mut params).map_err(|_| WHAT)?;
    let pps = usize::from(*b.get(pos).ok_or(WHAT)?);
    pos += 1;
    read_nal_list(b, &mut pos, pps, true, &mut params).map_err(|_| WHAT)?;
    if params.is_empty() {
        return Err(WHAT);
    }
    Ok((nal_length_size, params))
}

/// Parses an HEVCDecoderConfigurationRecord: the NAL length size and the VPS, SPS and PPS.
pub(crate) fn parse_hvcc(b: &[u8]) -> Result<(usize, Vec<Vec<u8>>), &'static str> {
    const WHAT: &str = "H.265 decoder configuration";
    if b.len() < 23 || b[0] != 1 {
        return Err(WHAT);
    }
    let nal_length_size = usize::from(b[21] & 0x03) + 1;
    if nal_length_size == 3 {
        return Err(WHAT);
    }
    let mut params = Vec::new();
    let mut pos = 23;
    for _ in 0..b[22] {
        let head = b.get(pos..pos + 3).ok_or(WHAT)?;
        let nal_type = head[0] & 0x3F;
        let count = usize::from(u16::from_be_bytes([head[1], head[2]]));
        pos += 3;
        // VPS, SPS and PPS; SEI and others in the record are not needed.
        let keep = matches!(nal_type, 32..=34);
        read_nal_list(b, &mut pos, count, keep, &mut params).map_err(|_| WHAT)?;
    }
    if params.is_empty() {
        return Err(WHAT);
    }
    Ok((nal_length_size, params))
}

/// What the notice calls VP9.
const VP9_NAME: &str = "VP9 (vp09), which has no standard MPEG-TS mapping,";

/// One AV1 temporal unit (section 5 OBUs, as enhanced RTMP carries them) in the TS
/// start-code format, with the sequence header in front of a key frame that lacks it.
/// Returns the payload and whether it is a key frame; `None` when the OBUs are malformed.
///
/// An in-band sequence header replaces the stored one. A key frame without any known
/// sequence header cannot be decoded and does not count as a key frame.
fn av1_access_unit(
    data: &[u8],
    flv_key: bool,
    sequence_header: &mut Option<Vec<u8>>,
    reduced_still_picture_header: &mut bool,
) -> Option<(Vec<u8>, bool)> {
    let obus = av1::parse_obus(data)?;
    let in_band = av1::find_sequence_header(&obus);
    if let Some((obu, seq)) = &in_band {
        *sequence_header = Some(obu.clone());
        *reduced_still_picture_header = seq.reduced_still_picture_header;
    }
    let key = flv_key || av1::is_key_frame(&obus, *reduced_still_picture_header);
    let mut au = Vec::with_capacity(data.len() + 64);
    if !key || in_band.is_some() {
        av1::to_start_code(&obus, &mut au);
        return Some((au, key));
    }
    let Some(stored) = sequence_header.as_deref() else {
        av1::to_start_code(&obus, &mut au);
        return Some((au, false));
    };
    let mut with_header = av1::parse_obus(stored)?;
    with_header.extend(obus);
    av1::to_start_code(&with_header, &mut au);
    Some((au, true))
}

fn audio_fourcc_name(f: [u8; 4]) -> String {
    match &f {
        b"Opus" => "Opus (enhanced RTMP)".to_owned(),
        b"ac-3" => "AC-3 (enhanced RTMP)".to_owned(),
        b"ec-3" => "E-AC-3 (enhanced RTMP)".to_owned(),
        b"fLaC" => "FLAC (enhanced RTMP)".to_owned(),
        b".mp3" => "MP3 (enhanced RTMP)".to_owned(),
        _ => format!("enhanced RTMP audio {}", fourcc_name(f)),
    }
}

fn fourcc_name(f: [u8; 4]) -> String {
    let text: String = f
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() {
                char::from(b)
            } else {
                '?'
            }
        })
        .collect();
    match &f {
        b"vp09" => VP9_NAME.to_owned(),
        b"vvc1" => "H.266 (vvc1)".to_owned(),
        b"vp08" => "VP8 (vp08)".to_owned(),
        _ => format!("FourCC {text}"),
    }
}

fn legacy_video_name(id: u8) -> String {
    match id {
        2 => "Sorenson H.263".to_owned(),
        3 => "Screen video".to_owned(),
        4 => "VP6".to_owned(),
        5 => "VP6 with alpha".to_owned(),
        6 => "Screen video v2".to_owned(),
        12 => {
            "HEVC with the non-standard codec id 12 (use an encoder with enhanced RTMP)".to_owned()
        }
        other => format!("FLV codec id {other}"),
    }
}

fn sound_format_name(format: u8) -> String {
    match format {
        0 | 3 => "PCM".to_owned(),
        1 => "ADPCM".to_owned(),
        2 | 14 => "MP3".to_owned(),
        4..=6 => "Nellymoser".to_owned(),
        7 => "G.711 A-law".to_owned(),
        8 => "G.711 mu-law".to_owned(),
        9 => "enhanced RTMP audio (Opus, FLAC, AC-3, ...)".to_owned(),
        11 => "Speex".to_owned(),
        other => format!("FLV sound format {other}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    pub(crate) fn avcc() -> Vec<u8> {
        // version 1, profile 66, compat 0, level 30, NAL length size 4, one SPS, one PPS.
        vec![
            1, 66, 0, 30, 0xFF, 0xE1, 0, 4, 0x67, 66, 0, 30, 1, 0, 2, 0x68, 0xCE,
        ]
    }

    fn video_tag(packet: &VideoPacket) -> Bytes {
        Bytes::from(packet.to_vec(false).unwrap())
    }

    fn avc_frame(key: bool, cts: i32) -> Bytes {
        let nal: &[u8] = if key { &[0x65, 1, 2, 3] } else { &[0x41, 4, 5] };
        let mut data = (nal.len() as u32).to_be_bytes().to_vec();
        data.extend_from_slice(nal);
        video_tag(&VideoPacket::CodedFrames {
            codec: VideoCodec::Avc,
            frame_type: if key {
                gammity_rtmp::VideoFrameType::Key
            } else {
                gammity_rtmp::VideoFrameType::Inter
            },
            composition_time_ms: cts,
            data: Bytes::from(data),
        })
    }

    fn aac_header() -> Bytes {
        Bytes::from(
            AudioPacket::AacSequenceHeader(Bytes::from_static(&[0x12, 0x10]))
                .to_vec()
                .unwrap(),
        )
    }

    fn aac_frame() -> Bytes {
        Bytes::from(
            AudioPacket::AacRaw(Bytes::from_static(&[0x21; 50]))
                .to_vec()
                .unwrap(),
        )
    }

    fn avc_header() -> Bytes {
        video_tag(&VideoPacket::SequenceStart {
            codec: VideoCodec::Avc,
            config: Bytes::from(avcc()),
        })
    }

    #[test]
    fn timeline_unwraps_and_folds_jumps() {
        let mut t = Timeline::default();
        assert_eq!(t.map(u32::MAX - 10), 0);
        assert_eq!(t.map(5), 16); // across the wrap
        assert_eq!(t.map(1), 12); // slightly earlier message of the other track
        assert_eq!(t.map(1_000_000), 12 + JUMP_FILL_MS); // encoder clock restart
        assert_eq!(t.map(1_000_040), 52 + JUMP_FILL_MS);
        assert_eq!(t.jumps(), 1);
    }

    #[test]
    fn configuration_records() {
        let (len, params) = parse_avcc(&avcc()).unwrap();
        assert_eq!(len, 4);
        assert_eq!(params, vec![vec![0x67, 66, 0, 30], vec![0x68, 0xCE]]);
        assert!(parse_avcc(&avcc()[..10]).is_err());
        assert!(parse_avcc(&[]).is_err());
        let mut hvcc = vec![1u8; 22];
        hvcc[21] = 0x03;
        hvcc.push(3);
        for (t, nal) in [(32u8, &[0x40u8, 1][..]), (33, &[0x42, 1]), (34, &[0x44, 1])] {
            hvcc.extend_from_slice(&[0x80 | t, 0, 1, 0, nal.len() as u8]);
            hvcc.extend_from_slice(nal);
        }
        let (len, params) = parse_hvcc(&hvcc).unwrap();
        assert_eq!((len, params.len()), (4, 3));
        assert!(parse_hvcc(&hvcc[..30]).is_err());
    }

    #[test]
    fn nal_splitting_is_bounded() {
        let mut out = Vec::new();
        assert!(split_nals(&[0, 0, 0, 2, 9, 9, 0, 0, 0, 1, 7], 4, &mut out));
        assert_eq!(out, vec![(4, 6), (10, 11)]);
        out.clear();
        assert!(!split_nals(&[0, 0, 0, 9, 1], 4, &mut out));
        assert!(!split_nals(&[0, 0], 4, &mut out));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        use proptest::prelude::*;
        proptest!(|(data in proptest::collection::vec(any::<u8>(), 0..512), video in any::<bool>())| {
            let now = Instant::now();
            let mut r = FlvRemux::new(Arc::default(), now);
            r.media(MediaKind::Video, 0, &avc_header(), now);
            r.media(MediaKind::Audio, 0, &aac_header(), now);
            let kind = if video { MediaKind::Video } else { MediaKind::Audio };
            r.media(kind, 40, &Bytes::from(data.clone()), now);
            let _ = parse_avcc(&data);
            let _ = parse_hvcc(&data);
            r.poll(now + Duration::from_secs(1));
        });
    }

    #[test]
    fn waits_for_both_headers_then_paces_frames() {
        let t0 = Instant::now();
        let stats = Arc::new(PublisherStats::default());
        let mut r = FlvRemux::new(Arc::clone(&stats), t0);
        r.media(MediaKind::Video, 0, &avc_header(), t0);
        assert!(!r.is_muxing(), "waits for the audio header");
        r.media(MediaKind::Audio, 0, &aac_header(), t0);
        assert!(r.is_muxing());
        // Before the first keyframe, video and audio are dropped.
        r.media(MediaKind::Video, 0, &avc_frame(false, 0), t0);
        r.media(MediaKind::Audio, 0, &aac_frame(), t0);
        assert_eq!(r.queued(), 0);
        // A whole second of media arrives at once: only the first frame is due.
        for i in 0..25u32 {
            r.media(MediaKind::Video, i * 40, &avc_frame(i == 0, 80), t0);
            r.media(MediaKind::Audio, i * 40, &aac_frame(), t0);
        }
        assert!(r.queued() >= 48, "{}", r.queued());
        assert!(r.take_output().is_some());
        r.poll(t0 + Duration::from_millis(500));
        let left = r.queued();
        assert!((20..=30).contains(&left), "{left}");
        let wake = r.next_wake().unwrap();
        assert!(wake > t0 + Duration::from_millis(500));
        r.poll(t0 + Duration::from_secs(2));
        assert_eq!(r.queued(), 0);
        assert_eq!(stats.video_frames.get(), 25);
        assert_eq!(stats.keyframes.get(), 1);
        assert_eq!(stats.dropped_frames.get(), 0);
    }

    #[test]
    fn a_fast_publisher_drops_to_the_newest_keyframe() {
        let t0 = Instant::now();
        let stats = Arc::new(PublisherStats::default());
        let mut r = FlvRemux::new(Arc::clone(&stats), t0);
        r.media(MediaKind::Video, 0, &avc_header(), t0);
        r.media(MediaKind::Audio, 0, &aac_header(), t0);
        // Ten seconds of media in an instant, a keyframe every second.
        for i in 0..250u32 {
            r.media(MediaKind::Video, i * 40, &avc_frame(i % 25 == 0, 0), t0);
        }
        assert!(
            stats.dropped_frames.get() > 100,
            "{}",
            stats.dropped_frames.get()
        );
        // Never more than the backlog limit waits.
        assert!(r.queued() <= 5 * 25 + 1, "{}", r.queued());
    }

    #[test]
    fn a_gop_longer_than_the_backlog_is_dropped_whole() {
        let t0 = Instant::now();
        let stats = Arc::new(PublisherStats::default());
        let mut r = FlvRemux::new(Arc::clone(&stats), t0);
        // Video only, within the header wait: nothing is released, so the only keyframe of
        // a 10 s GOP stays the oldest frame waiting.
        r.media(MediaKind::Video, 0, &avc_header(), t0);
        for i in 0..250u32 {
            r.media(MediaKind::Video, i * 40, &avc_frame(i == 0, 0), t0);
        }
        // Once it spanned more than 5 s the backlog went whole (it used to drop nothing and
        // re-anchor the pacing on every later frame); the rest waits for the next keyframe.
        assert_eq!(stats.dropped_frames.get(), 127);
        assert_eq!(r.queued(), 0);
        // The next keyframe starts video again.
        r.media(MediaKind::Video, 10_000, &avc_frame(true, 0), t0);
        r.media(MediaKind::Video, 10_040, &avc_frame(false, 0), t0);
        assert_eq!(r.queued(), 2);
        assert_eq!(stats.keyframes.get(), 2);
    }

    #[test]
    fn audio_only_after_the_header_wait_and_unsupported_video_is_reported_once() {
        let t0 = Instant::now();
        let mut r = FlvRemux::new(Arc::default(), t0);
        let vp6 = Bytes::from_static(&[0x14, 1, 2, 3]);
        assert!(matches!(
            r.media(MediaKind::Video, 0, &vp6, t0),
            Some(Notice::UnsupportedVideo(_))
        ));
        assert_eq!(r.media(MediaKind::Video, 40, &vp6, t0), None);
        r.media(MediaKind::Audio, 0, &aac_header(), t0);
        r.media(MediaKind::Audio, 23, &aac_frame(), t0);
        assert!(!r.is_muxing());
        assert_eq!(r.next_wake(), Some(t0 + HEADER_WAIT));
        r.poll(t0 + HEADER_WAIT);
        assert!(r.is_muxing());
        assert!(r.take_output().is_some());
        // The enhanced RTMP metadata packet of an HEVC stream is skipped quietly.
        let meta = Bytes::from_static(&[0x84, b'h', b'v', b'c', b'1', 0]);
        assert_eq!(r.media(MediaKind::Video, 60, &meta, t0), None);
    }

    /// The `av1C` ffmpeg 9 writes for libsvtav1 160x90 (main profile, 8-bit 4:2:0).
    const AV1C: [u8; 17] = [
        0x81, 0x00, 0x0c, 0x00, 0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f,
        0x00, 0x08,
    ];

    fn av1_tag(packet: &VideoPacket) -> Bytes {
        Bytes::from(packet.to_vec(true).unwrap())
    }

    /// A temporal unit: a temporal delimiter and a frame OBU (key or inter frame header).
    fn av1_frame(key: bool) -> Bytes {
        let mut tu = vec![0x12, 0x00];
        let first = if key { 0x10 } else { 0x30 };
        av1::write_obu(&[av1::OBU_FRAME << 3], &[first, 0, 0, 0, 0x55], &mut tu);
        av1_tag(&VideoPacket::CodedFrames {
            codec: VideoCodec::Av1,
            frame_type: if key {
                gammity_rtmp::VideoFrameType::Key
            } else {
                gammity_rtmp::VideoFrameType::Inter
            },
            composition_time_ms: 0,
            data: Bytes::from(tu),
        })
    }

    fn pmt_of(ts: &[u8]) -> gammity_ts::Pmt {
        let mut pmt = None;
        let mut asm = gammity_ts::SectionAssembler::new();
        for raw in ts.chunks(188) {
            let p = gammity_ts::TsPacket::from_slice(raw).unwrap();
            if p.pid() == es_mux::PMT_PID {
                asm.push(&p, |s| pmt = Some(gammity_ts::Pmt::parse(s).unwrap()));
            }
        }
        pmt.unwrap()
    }

    #[test]
    fn av1_becomes_aom_ts_with_the_sequence_header_in_front_of_key_frames() {
        let t0 = Instant::now();
        let stats = Arc::new(PublisherStats::default());
        let mut r = FlvRemux::new(Arc::clone(&stats), t0);
        let header = av1_tag(&VideoPacket::SequenceStart {
            codec: VideoCodec::Av1,
            config: Bytes::from_static(&AV1C),
        });
        assert_eq!(r.media(MediaKind::Video, 0, &header, t0), None);
        assert_eq!(stats.video_codec(), Some("av1"));
        r.media(MediaKind::Audio, 0, &aac_header(), t0);
        assert!(r.is_muxing());
        // Inter frames before the first key frame are dropped.
        r.media(MediaKind::Video, 0, &av1_frame(false), t0);
        assert_eq!(r.queued(), 0);
        for i in 0..5u32 {
            r.media(MediaKind::Video, i * 40, &av1_frame(i == 0), t0);
            r.media(MediaKind::Audio, i * 40, &aac_frame(), t0);
        }
        r.poll(t0 + Duration::from_secs(1));
        let ts = r.take_output().unwrap();
        assert_eq!(stats.keyframes.get(), 1);
        assert_eq!(stats.video_frames.get(), 5);

        let pmt = pmt_of(&ts);
        let video = &pmt.streams[0];
        assert!(video.is_av1(), "{video:?}");
        assert_eq!(video.descriptors[1].data, vec![0x81, 0x00, 0x0c, 0xC0]);
        assert_eq!(pmt.streams[1].stream_type, 0x0F);
        // The sequence header went in front of the key frame (start-code format), the
        // temporal delimiter was left out.
        let sh = [0, 0, 1, 0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05];
        assert_eq!(ts.windows(sh.len()).filter(|w| *w == sh).count(), 1);
        assert!(!ts.windows(5).any(|w| w == [0, 0, 1, 0x12, 0x00]));
    }

    #[test]
    fn av1_from_an_mpeg2ts_sequence_start_waits_for_an_in_band_sequence_header() {
        let t0 = Instant::now();
        let stats = Arc::new(PublisherStats::default());
        let mut r = FlvRemux::new(Arc::clone(&stats), t0);
        let header = av1_tag(&VideoPacket::Mpeg2TsSequenceStart {
            codec: VideoCodec::Av1,
            descriptor: Bytes::from_static(&[0x80, 4, 0x81, 0x00, 0x0c, 0xC0]),
        });
        assert_eq!(r.media(MediaKind::Video, 0, &header, t0), None);
        r.poll(t0 + HEADER_WAIT);
        assert!(r.is_muxing());
        // No sequence header known: a key frame cannot start the stream.
        r.media(MediaKind::Video, 0, &av1_frame(true), t0);
        assert_eq!(stats.video_frames.get(), 0);
        // A key frame with its sequence header in-band does.
        let mut tu = AV1C[4..].to_vec();
        av1::write_obu(&[av1::OBU_FRAME << 3], &[0x10, 0, 0x55], &mut tu);
        let key = av1_tag(&VideoPacket::CodedFrames {
            codec: VideoCodec::Av1,
            frame_type: gammity_rtmp::VideoFrameType::Key,
            composition_time_ms: 0,
            data: Bytes::from(tu),
        });
        r.media(MediaKind::Video, 40, &key, t0);
        // Later key frames without it get the stored one.
        r.media(MediaKind::Video, 80, &av1_frame(true), t0);
        assert_eq!(stats.video_frames.get(), 2);
        assert_eq!(stats.keyframes.get(), 2);
        // Broken descriptors and OBUs are reported or counted, never a panic.
        let bad = av1_tag(&VideoPacket::Mpeg2TsSequenceStart {
            codec: VideoCodec::Av1,
            descriptor: Bytes::from_static(&[1, 2]),
        });
        let mut r2 = FlvRemux::new(Arc::default(), t0);
        assert!(matches!(
            r2.media(MediaKind::Video, 0, &bad, t0),
            Some(Notice::BadHeader(_))
        ));
        let garbage = av1_tag(&VideoPacket::CodedFrames {
            codec: VideoCodec::Av1,
            frame_type: gammity_rtmp::VideoFrameType::Key,
            composition_time_ms: 0,
            data: Bytes::from_static(&[0x32, 0x09, 1]),
        });
        r.media(MediaKind::Video, 120, &garbage, t0);
        assert_eq!(stats.malformed.get(), 1);
    }

    #[test]
    fn vp9_and_enhanced_audio_codecs_are_reported_once() {
        let t0 = Instant::now();
        let mut r = FlvRemux::new(Arc::default(), t0);
        let vp9 = av1_tag(&VideoPacket::SequenceStart {
            codec: VideoCodec::Vp9,
            config: Bytes::from_static(&[1, 0, 0, 0]),
        });
        let Some(Notice::UnsupportedVideo(name)) = r.media(MediaKind::Video, 0, &vp9, t0) else {
            panic!("VP9 is reported");
        };
        assert!(name.contains("no standard MPEG-TS mapping"), "{name}");
        assert_eq!(r.media(MediaKind::Video, 0, &vp9, t0), None);
        let mut opus = vec![0x90];
        opus.extend_from_slice(b"Opus");
        let Some(Notice::UnsupportedAudio(name)) =
            r.media(MediaKind::Audio, 0, &Bytes::from(opus), t0)
        else {
            panic!("Opus is reported");
        };
        assert!(name.starts_with("Opus"), "{name}");
        // Enhanced AAC (`mp4a`) is AAC.
        let mut r = FlvRemux::new(Arc::default(), t0);
        let mut seq = vec![0x90];
        seq.extend_from_slice(b"mp4a");
        seq.extend_from_slice(&[0x12, 0x10]);
        assert_eq!(r.media(MediaKind::Audio, 0, &Bytes::from(seq), t0), None);
        r.poll(t0 + HEADER_WAIT);
        assert!(r.is_muxing());
    }
}
