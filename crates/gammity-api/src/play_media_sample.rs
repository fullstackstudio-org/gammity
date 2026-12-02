//! Samples the media of a running stream for `/{stream}/media_info.json` (see
//! [`super::flussonic`]): what the PSI tables and the per-PID counters of the analyzer cannot
//! tell, namely the picture size, profile and level, the frame rate, the length of a GOP and
//! the format of the audio.
//!
//! The stream is read for a moment through a subscriber of its bus, the way a viewer would,
//! and the first picture parameter set, a few seconds of presentation time stamps, the
//! keyframes and the header of the first audio frame of every audio stream are looked at.
//! The result is cached ([`MediaCache`]) per stream, so a poller that asks every few seconds
//! costs one sample every [`FULL_TTL`]; concurrent requests for the same stream share one
//! sample. Nothing is decoded: PES packets are reassembled ([`PesDemux`]) and only parameter
//! sets, slice types and audio headers are parsed.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_core::StreamBusTx;
use gammity_segment::cmaf::audio::{AudioCodec, Parsed, parse_frame};
use gammity_segment::cmaf::{h264, hevc, nal};
use gammity_segment::demux::{Pes, PesDemux};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::pmt::{Codec, Pmt, StreamKind};

/// How long a complete sample is kept. The properties of a stream rarely change, and a change
/// of the PMT (which tracks there are) invalidates the sample at once.
pub(super) const FULL_TTL: Duration = Duration::from_secs(300);
/// How long a sample that lacks something (the stream had just started, no keyframe came) is
/// kept.
const PARTIAL_TTL: Duration = Duration::from_secs(5);
/// The longest one sample reads a stream.
pub(super) const SAMPLE_FOR: Duration = Duration::from_secs(4);
/// Pictures needed for a frame rate.
const MIN_FRAMES: usize = 12;
/// Most pictures kept for the frame rate (the sample stops reading well before).
const MAX_FRAMES: usize = 256;
/// Largest video PES accepted (a keyframe of a high bit rate stream).
const MAX_VIDEO_PES: usize = 4 << 20;
/// Largest audio PES accepted.
const MAX_AUDIO_PES: usize = 256 << 10;
/// Bytes of a video PES scanned for NAL units (the parameter sets and the first slice come
/// first).
const SCAN_BYTES: usize = 64 << 10;

/// What the picture of the video stream looks like.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct VideoSample {
    /// Displayed width in pixels.
    pub width: Option<u32>,
    /// Displayed height in pixels.
    pub height: Option<u32>,
    /// `Main`, `High`, ...
    pub profile: Option<String>,
    /// `4.1`, ...
    pub level: Option<String>,
    /// ffmpeg's name of the pixel format (`yuv420p`).
    pub pix_fmt: Option<String>,
    /// Sample aspect ratio.
    pub sar: Option<(u16, u16)>,
    /// The picture is progressive (H.264 and MPEG-2; other codecs do not tell).
    pub progressive: Option<bool>,
    /// `max_num_ref_frames` (H.264 only).
    pub num_ref_frames: Option<u32>,
    /// Pictures per second, from the presentation time stamps.
    pub fps: Option<f64>,
    /// Pictures from the keyframe before the last one to that keyframe.
    pub last_gop: Option<u32>,
    /// Mean length of the GOPs seen, in pictures.
    pub avg_gop: Option<u32>,
    /// Most consecutive pictures that are shown before a picture decoded earlier.
    pub bframes: Option<u32>,
}

/// What the first frame of an audio stream tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AudioSample {
    /// Sampling rate in Hz.
    pub sample_rate: u32,
    /// Channels.
    pub channels: u16,
    /// Samples per channel in one frame (1024 for AAC), the basis of the frame rate.
    pub frame_samples: u32,
    /// `Some(3)` for an MPEG audio layer III stream, `Some(2)` for II, `Some(1)` for I.
    pub layer: Option<u8>,
}

/// What was learned from one reading of a stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Sample {
    /// The video stream (its PID) and what its pictures look like.
    pub video: Option<(u16, VideoSample)>,
    /// Audio streams by PID.
    pub audio: HashMap<u16, AudioSample>,
    /// Everything that could be known was: no stream lacked its parameters when the reading
    /// ended (the GOP is not counted: a stream with a long GOP never completes it in time).
    pub complete: bool,
}

/// The PIDs of the program that the sampler looks at.
#[derive(Debug, Clone, Default)]
pub(super) struct Targets {
    /// The first video stream: PID and codec.
    pub video: Option<(u16, Codec)>,
    /// The audio streams: PID and codec.
    pub audio: Vec<(u16, Codec)>,
}

impl Targets {
    /// The streams of `pmt` that are sampled: its first video stream and every audio stream.
    pub(super) fn of(pmt: &Pmt) -> Self {
        let mut t = Self::default();
        for s in &pmt.streams {
            let codec = s.codec();
            match codec.kind() {
                StreamKind::Video if t.video.is_none() => t.video = Some((s.pid, codec)),
                StreamKind::Audio => t.audio.push((s.pid, codec)),
                _ => {}
            }
        }
        t
    }

    /// A number that changes when the PMT's streams (their PIDs and types) change.
    pub(super) fn signature(pmt: &Pmt) -> u64 {
        let mut h = DefaultHasher::new();
        pmt.program_number.hash(&mut h);
        for s in &pmt.streams {
            (s.pid, s.stream_type).hash(&mut h);
        }
        h.finish()
    }
}

/// The audio codec the header parser reads, if there is one for `codec`.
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

#[derive(Debug)]
struct VideoState {
    pid: u16,
    codec: Codec,
    out: VideoSample,
    /// Presentation time stamps in decode order.
    pts: Vec<u64>,
    /// Pictures seen (decode order).
    frames: u32,
    /// The picture numbers (decode order) of the keyframes.
    keyframes: Vec<u32>,
}

#[derive(Debug)]
struct AudioState {
    pid: u16,
    codec: Codec,
    found: Option<AudioSample>,
}

/// Reads parameters out of the TS packets of one program, see the module documentation.
#[derive(Debug)]
pub(super) struct Sampler {
    demux: PesDemux,
    video: Option<VideoState>,
    audio: Vec<AudioState>,
    out: Vec<Pes>,
}

impl Sampler {
    /// A sampler for `targets`.
    pub(super) fn new(targets: &Targets) -> Self {
        let mut pids: Vec<(u16, usize)> = Vec::new();
        let video = targets.video.map(|(pid, codec)| {
            pids.push((pid, MAX_VIDEO_PES));
            VideoState {
                pid,
                codec,
                out: VideoSample::default(),
                pts: Vec::new(),
                frames: 0,
                keyframes: Vec::new(),
            }
        });
        let audio: Vec<AudioState> = targets
            .audio
            .iter()
            .filter(|(_, c)| audio_codec(*c).is_some())
            .map(|&(pid, codec)| {
                pids.push((pid, MAX_AUDIO_PES));
                AudioState {
                    pid,
                    codec,
                    found: None,
                }
            })
            .collect();
        let mut demux = PesDemux::new();
        demux.set_pids(&pids);
        Self {
            demux,
            video,
            audio,
            out: Vec::new(),
        }
    }

    /// Feeds TS packets (a whole number of them).
    pub(super) fn push(&mut self, data: &[u8]) {
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            self.demux.push(raw, &mut self.out);
        }
        let pes = std::mem::take(&mut self.out);
        for p in &pes {
            self.take(p);
        }
        self.out = pes;
        self.out.clear();
    }

    /// The stream was interrupted (the receiver lagged): what is in progress is dropped.
    pub(super) fn gap(&mut self) {
        self.demux.reset();
    }

    fn take(&mut self, pes: &Pes) {
        if let Some(v) = self.video.as_mut().filter(|v| v.pid == pes.pid) {
            v.picture(pes);
        } else if let Some(a) = self.audio.iter_mut().find(|a| a.pid == pes.pid) {
            a.frame(pes);
        }
    }

    /// Everything that can be known is known, so reading on cannot add to it.
    pub(super) fn done(&self) -> bool {
        let video = self.video.as_ref().is_none_or(|v| {
            v.out.width.is_some() && v.pts.len() >= MIN_FRAMES && v.keyframes.len() >= 2
        });
        video && self.audio.iter().all(|a| a.found.is_some())
    }

    /// What was learned.
    pub(super) fn finish(self) -> Sample {
        let audio_ok = self.audio.iter().all(|a| a.found.is_some());
        let audio = self
            .audio
            .iter()
            .filter_map(|a| a.found.map(|f| (a.pid, f)))
            .collect();
        let video = self.video.map(|v| {
            let complete = v.out.width.is_some() && v.pts.len() >= MIN_FRAMES;
            (v.pid, v.finish(), complete)
        });
        Sample {
            complete: audio_ok && video.as_ref().is_none_or(|v| v.2),
            video: video.map(|v| (v.0, v.1)),
            audio,
        }
    }
}

impl VideoState {
    fn picture(&mut self, pes: &Pes) {
        let number = self.frames;
        self.frames = self.frames.saturating_add(1);
        if let Some(pts) = pes.pts
            && self.pts.len() < MAX_FRAMES
        {
            self.pts.push(pts);
        }
        let scan = &pes.data[..pes.data.len().min(SCAN_BYTES)];
        let key = match self.codec {
            Codec::H264 => self.scan_h264(scan),
            Codec::Hevc => self.scan_hevc(scan),
            Codec::Mpeg1Video | Codec::Mpeg2Video => self.scan_mpeg2(scan),
            _ => pes.random_access,
        };
        if key && self.keyframes.last() != Some(&number) && self.keyframes.len() < MAX_FRAMES {
            self.keyframes.push(number);
        }
    }

    fn scan_h264(&mut self, scan: &[u8]) -> bool {
        let mut key = false;
        for n in nal::split_annex_b(scan) {
            match h264::nal_type(n) {
                h264::nal_type::IDR => key = true,
                h264::nal_type::SPS if self.out.width.is_none() => {
                    if let Some(sps) = h264::parse_sps(n) {
                        self.apply_avc(&sps);
                    }
                }
                _ => {}
            }
        }
        key
    }

    fn apply_avc(&mut self, sps: &h264::AvcSps) {
        let o = &mut self.out;
        o.width = Some(sps.width);
        o.height = Some(sps.height);
        o.profile = avc_profile(sps.profile, sps.constraints).map(str::to_owned);
        o.level = Some(avc_level(sps.level));
        o.pix_fmt = Some(pix_fmt(sps.chroma_format, sps.bit_depth_luma_minus8 + 8));
        o.sar = Some(sps.sar);
        o.progressive = Some(!sps.interlaced);
        o.num_ref_frames = Some(sps.num_ref_frames);
    }

    fn scan_hevc(&mut self, scan: &[u8]) -> bool {
        let mut key = false;
        for n in nal::split_annex_b(scan) {
            let t = hevc::nal_type(n);
            if (hevc::nal_type::IRAP_FIRST..=hevc::nal_type::IRAP_LAST).contains(&t) {
                key = true;
            } else if t == hevc::nal_type::SPS
                && self.out.width.is_none()
                && let Some(sps) = hevc::parse_sps(n)
            {
                let o = &mut self.out;
                o.width = Some(sps.width);
                o.height = Some(sps.height);
                o.profile = hevc_profile(sps.profile_idc).map(str::to_owned);
                o.level = Some(hevc_level(sps.level));
                o.pix_fmt = Some(pix_fmt(sps.chroma_format, sps.bit_depth_luma_minus8 + 8));
            }
        }
        key
    }

    /// Sequence header (size) and picture header (type) of MPEG-1/2 video.
    fn scan_mpeg2(&mut self, scan: &[u8]) -> bool {
        let mut key = false;
        let mut i = 0;
        while i + 4 <= scan.len() {
            if scan[i] != 0 || scan[i + 1] != 0 || scan[i + 2] != 1 {
                i += 1;
                continue;
            }
            match scan[i + 3] {
                0xB3 => {
                    if self.out.width.is_none()
                        && let Some(h) = scan.get(i + 4..i + 7)
                    {
                        let width = (u32::from(h[0]) << 4) | u32::from(h[1] >> 4);
                        let height = (u32::from(h[1] & 0x0F) << 8) | u32::from(h[2]);
                        if width > 0 && height > 0 {
                            self.out.width = Some(width);
                            self.out.height = Some(height);
                        }
                    }
                    i += 4;
                }
                // Sequence extension (extension id 1): progressive_sequence is the bit after the
                // eight bits of profile and level. Only the extension of the first sequence.
                0xB5 if self.out.progressive.is_none() => {
                    if let Some(h) = scan.get(i + 4..i + 6)
                        && h[0] >> 4 == 1
                    {
                        self.out.progressive = Some(h[1] & 0x08 != 0);
                    }
                    i += 4;
                }
                0x00 => {
                    if let Some(h) = scan.get(i + 4..i + 6) {
                        // temporal_reference (10 bits), picture_coding_type (3 bits).
                        key |= (h[1] >> 3) & 0x07 == 1;
                    }
                    // The first picture of the PES decides, like the keyframe scanner.
                    break;
                }
                _ => i += 4,
            }
        }
        key
    }

    fn finish(mut self) -> VideoSample {
        let mut out = std::mem::take(&mut self.out);
        out.fps = frame_rate(&self.pts);
        let gops: Vec<u32> = self.keyframes.windows(2).map(|w| w[1] - w[0]).collect();
        if let Some(&last) = gops.last() {
            out.last_gop = Some(last);
            let sum: u64 = gops.iter().map(|&g| u64::from(g)).sum();
            out.avg_gop = u32::try_from((sum + gops.len() as u64 / 2) / gops.len() as u64).ok();
        }
        // After the first keyframe, so pictures that belong to an earlier GOP do not count.
        let start = self.keyframes.first().copied().unwrap_or(0) as usize;
        if self.pts.len() >= MIN_FRAMES && start < self.pts.len() {
            out.bframes = Some(reordered_run(&self.pts[start..]));
        }
        out
    }
}

impl AudioState {
    fn frame(&mut self, pes: &Pes) {
        if self.found.is_some() {
            return;
        }
        let Some(codec) = audio_codec(self.codec) else {
            return;
        };
        // The first frame normally starts the PES; a few bytes of slack resynchronise.
        for skip in 0..pes.data.len().min(64) {
            let Some(data) = pes.data.get(skip..) else {
                break;
            };
            match parse_frame(codec, data) {
                Parsed::Frame(f) => {
                    let layer = (codec == AudioCodec::Mpeg)
                        .then(|| data.get(1).map(|b| 4 - ((b >> 1) & 0x03)))
                        .flatten()
                        .filter(|l| (1..=3).contains(l));
                    self.found = Some(AudioSample {
                        sample_rate: f.sample_rate,
                        channels: f.channels,
                        frame_samples: f.samples,
                        layer,
                    });
                    return;
                }
                Parsed::Incomplete => return,
                Parsed::Invalid => {}
            }
        }
    }
}

/// Pictures per second from presentation time stamps (90 kHz) given in decode order: the
/// median distance between neighbouring pictures in presentation order, so B-frames do not
/// matter. `None` with too few pictures or without a spacing.
pub(super) fn frame_rate(pts: &[u64]) -> Option<f64> {
    if pts.len() < MIN_FRAMES {
        return None;
    }
    let mut sorted = pts.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    // A wrap of the 33-bit counter inside the sample makes one huge gap: not a spacing.
    let mut gaps: Vec<u64> = sorted
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| *g > 0 && *g < (1 << 31))
        .collect();
    if gaps.len() < MIN_FRAMES - 2 {
        return None;
    }
    gaps.sort_unstable();
    let median = gaps[gaps.len() / 2];
    let fps = 90_000.0 / median as f64;
    // Two decimals, like the nominal rates (23.98, 29.97, 59.94).
    Some((fps * 100.0).round() / 100.0)
}

/// The longest run of pictures that are shown before one decoded earlier (the B-frames
/// between two anchors), from presentation time stamps in decode order.
pub(super) fn reordered_run(pts: &[u64]) -> u32 {
    let mut max_seen: Option<u64> = None;
    let (mut run, mut longest) = (0u32, 0u32);
    for &p in pts {
        match max_seen {
            Some(m) if p < m && m - p < (1 << 31) => {
                run += 1;
                longest = longest.max(run);
            }
            _ => {
                run = 0;
                max_seen = Some(p);
            }
        }
    }
    longest
}

/// The profile of an H.264 `profile_idc`.
pub(super) fn avc_profile(idc: u8, constraints: u8) -> Option<&'static str> {
    Some(match idc {
        66 if constraints & 0x40 != 0 => "Constrained Baseline",
        66 => "Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        110 => "High 10",
        122 => "High 4:2:2",
        244 => "High 4:4:4 Predictive",
        44 => "CAVLC 4:4:4 Intra",
        _ => return None,
    })
}

/// The level of an H.264 `level_idc` as `4.1`.
pub(super) fn avc_level(idc: u8) -> String {
    if idc == 9 {
        return "1b".to_owned();
    }
    format!("{}.{}", idc / 10, idc % 10)
}

fn hevc_profile(idc: u8) -> Option<&'static str> {
    Some(match idc {
        1 => "Main",
        2 => "Main 10",
        3 => "Main Still Picture",
        4 => "Rext",
        _ => return None,
    })
}

/// The level of an HEVC `general_level_idc` (30 times the level) as `4.1`.
fn hevc_level(idc: u8) -> String {
    format!("{}.{}", idc / 30, (idc % 30) / 3)
}

/// ffmpeg's name of the pixel format of `chroma_format` (the `chroma_format_idc`) at `depth`.
pub(super) fn pix_fmt(chroma_format: u32, depth: u32) -> String {
    let base = match chroma_format {
        0 => "gray",
        2 => "yuv422p",
        3 => "yuv444p",
        _ => "yuv420p",
    };
    if depth > 8 {
        format!("{base}{depth}le")
    } else {
        base.to_owned()
    }
}

/// A cached sample and when it was made.
#[derive(Debug)]
struct Cached {
    at: Instant,
    signature: u64,
    sample: Arc<Sample>,
}

impl Cached {
    fn fresh(&self, signature: u64) -> bool {
        let ttl = if self.sample.complete {
            FULL_TTL
        } else {
            PARTIAL_TTL
        };
        self.signature == signature && self.at.elapsed() < ttl
    }
}

/// One stream's slot: holding its lock is reading the stream, so one request reads and the
/// others wait for its result.
#[derive(Debug, Default)]
struct Slot {
    cached: tokio::sync::Mutex<Option<Cached>>,
}

/// The samples of the streams, shared by all clones of the play state.
#[derive(Debug, Default)]
pub(crate) struct MediaCache {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl MediaCache {
    /// The sample of `stream`: the cached one while it is fresh and describes the same
    /// streams (`signature`, see [`Targets::signature`]), else a new reading of `bus`.
    pub(super) async fn sample(
        &self,
        stream: &str,
        signature: u64,
        targets: &Targets,
        bus: &StreamBusTx,
        limit: Duration,
    ) -> Arc<Sample> {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(slots.entry(stream.to_owned()).or_default())
        };
        let mut cached = slot.cached.lock().await;
        if let Some(c) = cached.as_ref().filter(|c| c.fresh(signature)) {
            return Arc::clone(&c.sample);
        }
        let sample = Arc::new(collect(bus, targets, limit).await);
        *cached = Some(Cached {
            at: Instant::now(),
            signature,
            sample: Arc::clone(&sample),
        });
        sample
    }
}

/// Reads `bus` for at most `limit` or until [`Sampler::done`].
pub(super) async fn collect(bus: &StreamBusTx, targets: &Targets, limit: Duration) -> Sample {
    use gammity_core::RecvError;
    let mut sampler = Sampler::new(targets);
    let mut rx = bus.subscribe();
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(chunk)) => {
                sampler.push(chunk.data());
                if sampler.done() {
                    break;
                }
            }
            Ok(Err(RecvError::Lagged(_))) => sampler.gap(),
            Ok(Err(RecvError::Closed)) | Err(_) => break,
        }
    }
    sampler.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads a whole fixture file through a sampler for `targets`.
    fn sample_of(file: &[u8], targets: &Targets) -> Sample {
        let mut sampler = Sampler::new(targets);
        sampler.push(file);
        sampler.finish()
    }

    #[test]
    fn hevc_and_dolby_audio_fixture() {
        let file = include_bytes!("../../../tests/fixtures/hevc_ac3_spts.ts");
        let targets = Targets {
            video: Some((0xFB0, Codec::Hevc)),
            audio: vec![(0xFB1, Codec::Ac3), (0xFB2, Codec::Eac3)],
        };
        let s = sample_of(file, &targets);
        eprintln!("{s:?}");
        let (pid, v) = s.video.unwrap();
        assert_eq!(pid, 0xFB0);
        assert!(v.width.unwrap() > 0 && v.height.unwrap() > 0, "{v:?}");
        assert!(v.profile.is_some() && v.level.is_some());
        assert!(v.fps.is_some_and(|f| f > 1.0), "{v:?}");
        let ac3 = s.audio[&0xFB1];
        assert_eq!(ac3.frame_samples, 1536);
        assert!(ac3.sample_rate >= 32000 && ac3.channels >= 1);
        assert_eq!(s.audio[&0xFB2].frame_samples % 256, 0);
    }

    #[test]
    fn mpeg2_sequence_extension_tells_the_scan_type() {
        let file = include_bytes!("../../../tests/fixtures/mpeg2_mp2_spts.ts");
        let targets = Targets {
            video: Some((0x210, Codec::Mpeg2Video)),
            audio: vec![(0x211, Codec::Mpeg2Audio)],
        };
        let (_, v) = sample_of(file, &targets).video.unwrap();
        assert!(v.width.is_some() && v.height.is_some(), "{v:?}");
        // ffmpeg's mpeg2video encoder writes a progressive sequence for a progressive source.
        assert_eq!(v.progressive, Some(true), "{v:?}");
    }

    #[test]
    fn opus_and_h264_fixture() {
        let file = include_bytes!("../../../tests/fixtures/h264_opus_spts.ts");
        let targets = Targets {
            video: Some((0x100, Codec::H264)),
            audio: vec![(0x101, Codec::Opus)],
        };
        let s = sample_of(file, &targets);
        eprintln!("{s:?}");
        let (_, v) = s.video.unwrap();
        assert!(v.width.is_some() && v.fps == Some(25.0), "{v:?}");
        let opus = s.audio[&0x101];
        assert_eq!(opus.sample_rate, 48000);
        assert_eq!(opus.channels, 2);
    }

    #[test]
    fn a_stream_without_the_sampled_pids_gives_an_incomplete_empty_sample() {
        let file = include_bytes!("../../../tests/fixtures/h264_aac_spts.ts");
        let targets = Targets {
            video: Some((0x555, Codec::H264)),
            audio: vec![(0x556, Codec::AacAdts)],
        };
        let s = sample_of(file, &targets);
        assert!(!s.complete);
        assert!(s.audio.is_empty());
        let (_, v) = s.video.unwrap();
        assert_eq!(v, VideoSample::default());
    }

    #[test]
    fn garbage_does_not_panic() {
        let targets = Targets {
            video: Some((0x100, Codec::H264)),
            audio: vec![(0x101, Codec::AacAdts)],
        };
        let mut sampler = Sampler::new(&targets);
        let mut seed = 0x9E37_79B9u32;
        let mut data = vec![0u8; TS_PACKET_SIZE * 400];
        for (i, b) in data.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *b = if i % TS_PACKET_SIZE == 0 {
                0x47
            } else {
                (seed >> 16) as u8
            };
        }
        for p in data.chunks_mut(TS_PACKET_SIZE) {
            p[1] = (p[1] & 0xE0) | 0x01;
            p[2] = if p[3] & 1 == 0 { 0x00 } else { 0x01 };
        }
        sampler.push(&data);
        sampler.gap();
        let _ = sampler.finish();
    }

    #[test]
    fn frame_rate_ignores_the_reordering_of_b_frames() {
        // Decode order I P B B P B B at 25 Hz: presentation 0, 3, 1, 2, 6, 4, 5, ...
        let mut pts = Vec::new();
        for gop in 0..4u64 {
            let b = gop * 3 * 3600;
            pts.extend([b, b + 3 * 3600, b + 3600, b + 2 * 3600]);
        }
        let fps = frame_rate(&pts).unwrap();
        assert!((fps - 25.0).abs() < 1e-9, "{fps}");
        assert_eq!(reordered_run(&pts), 2);
    }

    #[test]
    fn ntsc_rates_keep_two_decimals_and_short_samples_give_none() {
        let pts: Vec<u64> = (0..20).map(|i| i * 3003).collect();
        assert_eq!(frame_rate(&pts), Some(29.97));
        assert_eq!(frame_rate(&pts[..5]), None);
        assert_eq!(reordered_run(&pts), 0);
    }

    #[test]
    fn names_follow_ffmpeg() {
        assert_eq!(avc_profile(77, 0), Some("Main"));
        assert_eq!(avc_profile(66, 0x40), Some("Constrained Baseline"));
        assert_eq!(avc_profile(1, 0), None);
        assert_eq!(avc_level(41), "4.1");
        assert_eq!(avc_level(30), "3.0");
        assert_eq!(avc_level(9), "1b");
        assert_eq!(hevc_level(123), "4.1");
        assert_eq!(hevc_level(93), "3.1");
        assert_eq!(pix_fmt(1, 8), "yuv420p");
        assert_eq!(pix_fmt(2, 10), "yuv422p10le");
    }
}
