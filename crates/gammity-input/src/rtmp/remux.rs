//! FLV audio and video tag bodies (as RTMP carries them) to an SPTS (AD-24).
//!
//! [`FlvRemux`] takes the media messages of one RTMP connection and turns them into TS with
//! [`EsMuxer`]:
//!
//! - **Sequence headers.** The AVCDecoderConfigurationRecord or HEVCDecoderConfigurationRecord
//!   gives the NAL length size and the parameter sets (put in front of every keyframe that
//!   lacks them, [`es_mux::annex_b`]); the AudioSpecificConfig gives the [`AacConfig`] for the
//!   ADTS headers. The muxer is built once both tracks have their header, or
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
//! - **Unsupported codecs** (MP3, VP6, AV1, ...) are reported once per connection and that
//!   track is ignored. Packet types of supported codecs that carry no frames (the enhanced
//!   RTMP metadata ffmpeg sends after an HEVC header, command frames) are skipped quietly.
//!
//! Nothing here does I/O; the caller feeds [`FlvRemux::media`], calls [`FlvRemux::poll`]
//! when [`FlvRemux::next_wake`] says so (and every [`TICK`] to keep the PCR running), and
//! publishes [`FlvRemux::take_output`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_rtmp::{AudioPacket, MediaKind, VideoCodec, VideoPacket};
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

/// Video codec as stored in [`PublisherStats`]: 0 none, 1 H.264, 2 H.265.
pub(crate) const VIDEO_H264: u8 = 1;
pub(crate) const VIDEO_H265: u8 = 2;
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
struct VideoState {
    codec: VideoCodec,
    nal_length_size: usize,
    params: Vec<Vec<u8>>,
}

impl VideoState {
    fn nal_codec(&self) -> NalCodec {
        match self.codec {
            VideoCodec::Avc => NalCodec::H264,
            VideoCodec::Hevc => NalCodec::H265,
        }
    }

    fn es_codec(&self) -> EsCodec {
        match self.codec {
            VideoCodec::Avc => EsCodec::H264,
            VideoCodec::Hevc => EsCodec::H265,
        }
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
            VideoPacket::SequenceStart { codec, config } => {
                let parsed = match codec {
                    VideoCodec::Avc => parse_avcc(&config),
                    VideoCodec::Hevc => parse_hvcc(&config),
                };
                match parsed {
                    Ok((nal_length_size, params)) => {
                        let state = VideoState {
                            codec,
                            nal_length_size,
                            params,
                        };
                        if self.video.as_ref() != Some(&state) {
                            self.stats.video_codec.store(
                                match codec {
                                    VideoCodec::Avc => VIDEO_H264,
                                    VideoCodec::Hevc => VIDEO_H265,
                                },
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            self.video = Some(state);
                            self.first_header.get_or_insert(now);
                        }
                        None
                    }
                    Err(what) => self.notice_video(Notice::BadHeader(what)),
                }
            }
            VideoPacket::CodedFrames {
                codec,
                frame_type,
                composition_time_ms,
                data,
            } => {
                let state = self.video.as_ref().filter(|v| v.codec == codec)?;
                let nal_codec = state.nal_codec();
                self.nals.clear();
                if !split_nals(&data, state.nal_length_size, &mut self.nals) {
                    self.stats.malformed.inc();
                    return None;
                }
                let nals: Vec<&[u8]> = self.nals.iter().map(|&(a, b)| &data[a..b]).collect();
                let params: Vec<&[u8]> = state.params.iter().map(Vec::as_slice).collect();
                let mut au = Vec::with_capacity(data.len() + 64);
                let idr = es_mux::annex_b(nal_codec, &nals, &params, &mut au);
                let keyframe = idr || frame_type.is_key();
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
                codec_id, fourcc, ..
            } => {
                let supported = matches!(codec_id, Some(7))
                    || matches!(fourcc, Some(f) if &f == b"avc1" || &f == b"hvc1");
                if supported {
                    // Metadata, command frames and other packet types without a frame.
                    None
                } else {
                    let name = match (codec_id, fourcc) {
                        (_, Some(f)) => fourcc_name(f),
                        (Some(id), None) => legacy_video_name(id),
                        (None, None) => "unknown".to_owned(),
                    };
                    self.notice_video(Notice::UnsupportedVideo(name))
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
        }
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
        b"av01" => "AV1 (av01)".to_owned(),
        b"vp09" => "VP9 (vp09)".to_owned(),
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
}
