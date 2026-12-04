//! Transport stream to access units for RTSP play.
//!
//! [`MediaReader`] follows the PAT/PMT ([`PsiTracker`]), reassembles the PES packets of the
//! first video stream and of every AAC and Opus stream ([`PesDemux`]) and hands out
//! [`Frame`]s, one per access unit:
//!
//! - **Video** (H.264, H.265): the NAL units of the access unit, each with a 4-byte length
//!   in front. Access unit delimiters, end-of-sequence NAL units and filler are left out; the
//!   parameter sets are collected (they go into the SDP) and a keyframe that does not carry
//!   them gets the latest ones in front, so a player that joins at it can decode.
//! - **AV1** (WebRTC only; AOM "Carriage of AV1 in MPEG-2 TS"): the OBUs of the temporal unit
//!   in the low-overhead format (section 5 of the AV1 specification, each OBU with its size
//!   field), without temporal delimiters. A key frame that does not carry the sequence header
//!   gets the latest one in front, like the parameter sets above.
//! - **Audio**: AAC frames without their ADTS header, Opus packets without the control
//!   header of "Opus in MPEG-TS". Frame times follow the first PES time stamp plus the
//!   samples since (a PES may hold several frames).
//! - **Time**: presentation time stamps on one 90 kHz timeline for all tracks (the timeline
//!   of the RTMP converter: wraps and input switches are smoothed, the offset between the
//!   tracks is kept). It starts at the first video keyframe (the first audio frame for a
//!   stream without video); what comes before it is dropped.
//! - **Description**: [`MediaReader::desc`] says what the SDP needs: the codec and
//!   parameter sets of the video, the sampling rate, channels and AudioSpecificConfig of
//!   each audio track. Track ids are fixed: 0 is the video, `1 + n` the n-th audio track.
//! - **Unsupported codecs**: video the carrier cannot send (RTSP: H.264 and H.265; WebRTC:
//!   H.264, H.265 and AV1), or a program without video and without AAC or Opus, make
//!   [`MediaReader::readiness`] say [`Readiness::Unsupported`].
//!
//! Nothing here does I/O or panics on broken input; damaged PES packets are dropped.

use bytes::Bytes;
use gammity_segment::cmaf::audio::{AudioCodec as ParseCodec, AudioConfig, Parsed, parse_frame};
use gammity_segment::cmaf::h264::{self, AvcParams};
use gammity_segment::cmaf::hevc::{self, HevcParams};
use gammity_segment::cmaf::nal::split_annex_b;
use gammity_segment::demux::{Pes, PesDemux};
use gammity_segment::psi::PsiTracker;
use gammity_ts::av1::{self, SequenceHeader};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Codec, Pmt, StreamKind};

use crate::rtmp::convert::{Clock, signed33};

/// Largest video PES accepted.
const MAX_VIDEO_PES: usize = 16 << 20;
/// Largest audio PES accepted.
const MAX_AUDIO_PES: usize = 1 << 20;
/// Most audio tracks offered.
pub(crate) const MAX_AUDIO_TRACKS: usize = 8;

/// The video codecs RTSP and WebRTC play send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    H264,
    H265,
    /// WebRTC only.
    Av1,
}

impl VideoCodec {
    /// The name of the codec in messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265 (HEVC)",
            Self::Av1 => "AV1",
        }
    }
}

/// The audio codecs RTSP play sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioCodec {
    Aac,
    Opus,
}

/// The parameter sets of the video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VideoDesc {
    pub(crate) codec: VideoCodec,
    /// H.265 only.
    pub(crate) vps: Vec<Vec<u8>>,
    /// AV1: the sequence header OBU (with its size field).
    pub(crate) sps: Vec<Vec<u8>>,
    pub(crate) pps: Vec<Vec<u8>>,
}

/// What an audio track needs in the SDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AudioDesc {
    pub(crate) codec: AudioCodec,
    pub(crate) rate: u32,
    pub(crate) channels: u16,
    /// AAC: the AudioSpecificConfig.
    pub(crate) asc: Option<[u8; 2]>,
}

/// What the SDP of the stream says, as far as it is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MediaDesc {
    /// The PMT has a video track (its parameters may not be known yet).
    pub(crate) has_video: bool,
    /// Track 0.
    pub(crate) video: Option<VideoDesc>,
    /// Tracks `1..`: one entry per audio track of the PMT (`None` until its first frame).
    pub(crate) audio: Vec<Option<AudioDesc>>,
    /// Where each entry of `audio` sits in the PMT (same length), for `?tracks=` and
    /// `?alang=`.
    pub(crate) audio_slots: Vec<AudioSlot>,
}

/// The place of an audio track in the PMT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioSlot {
    /// Counted from 0 over every audio stream of the PMT (also those RTSP cannot carry), as
    /// `?tracks=aN` counts.
    pub(crate) index: u32,
    /// The language of its ISO 639 descriptor.
    pub(crate) lang: Option<[u8; 3]>,
}

impl MediaDesc {
    /// Every track of the PMT is described.
    pub(crate) fn complete(&self) -> bool {
        (!self.has_video || self.video.is_some()) && self.audio.iter().all(Option::is_some)
    }

    /// At least one track can be offered.
    pub(crate) fn usable(&self) -> bool {
        self.video.is_some() || self.audio.iter().any(Option::is_some)
    }
}

/// One access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    /// Track id: 0 video, `1 + n` audio track n.
    pub(crate) track: u8,
    /// Presentation time on the shared 90 kHz timeline (not negative).
    pub(crate) pts: i64,
    /// A video keyframe (always true for audio).
    pub(crate) key: bool,
    /// Video: length-prefixed NAL units. Audio: one raw frame.
    pub(crate) data: Bytes,
}

/// Whether the stream can be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Readiness {
    Unknown,
    Unsupported(String),
    Supported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plan {
    video: Option<(u16, VideoCodec)>,
    audio: [Option<(u16, AudioCodec, AudioSlot)>; MAX_AUDIO_TRACKS],
}

#[derive(Debug)]
struct VideoState {
    pid: u16,
    codec: VideoCodec,
    avc: AvcParams,
    hevc: HevcParams,
    /// AV1: the latest sequence header OBU and its fields.
    av1: Option<(Vec<u8>, SequenceHeader)>,
}

#[derive(Debug)]
struct AudioState {
    pid: u16,
    codec: AudioCodec,
    carry: Vec<u8>,
    anchor: Option<(u64, u64)>,
}

/// Who the frames are for: the codecs it can carry and its name in messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Carrier {
    /// RTSP play: H.264 and H.265 video, AAC and Opus audio.
    Rtsp,
    /// WebRTC (WHEP): H.264, H.265 and AV1 video, Opus audio (AAC tracks are still
    /// described, so the output can say why there is no sound).
    WebRtc,
}

/// Turns TS into frames; see the module docs.
#[derive(Debug)]
pub(crate) struct MediaReader {
    carrier: Carrier,
    psi: PsiTracker,
    demux: PesDemux,
    pmt: Option<Pmt>,
    readiness: Readiness,
    plan: Option<Plan>,
    video: Option<VideoState>,
    audio: Vec<AudioState>,
    desc: MediaDesc,
    /// The description changed since [`Self::take_desc_change`] was last asked.
    desc_changed: bool,
    clock: Clock,
    started: bool,
    /// PES are reassembled (otherwise only the PAT and PMT are followed).
    active: bool,
    pes: Vec<Pes>,
    /// Frames handed out since creation.
    pub(crate) frames: u64,
}

impl Default for MediaReader {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaReader {
    pub(crate) fn new() -> Self {
        Self::for_carrier(Carrier::Rtsp)
    }

    /// A reader for `carrier`.
    pub(crate) fn for_carrier(carrier: Carrier) -> Self {
        Self {
            carrier,
            psi: PsiTracker::new(),
            demux: PesDemux::new(),
            pmt: None,
            readiness: Readiness::Unknown,
            plan: None,
            video: None,
            audio: Vec::new(),
            desc: MediaDesc::default(),
            desc_changed: false,
            clock: Clock::default(),
            started: false,
            active: true,
            pes: Vec::new(),
            frames: 0,
        }
    }

    pub(crate) fn readiness(&self) -> &Readiness {
        &self.readiness
    }

    /// The codecs the PMT announces for the tracks: the video (track 0) and the audio tracks
    /// RTSP can carry, in track order. `None` until a PMT RTSP can send was seen.
    pub(crate) fn codecs(&self) -> Option<(Option<VideoCodec>, Vec<AudioCodec>)> {
        let plan = self.plan.as_ref()?;
        Some((
            plan.video.map(|(_, codec)| codec),
            plan.audio
                .iter()
                .flatten()
                .map(|&(_, codec, _)| codec)
                .collect(),
        ))
    }

    /// The current description.
    pub(crate) fn desc(&self) -> &MediaDesc {
        &self.desc
    }

    /// The codec of the video track the reader follows, known from the PMT (before its
    /// parameters are).
    pub(crate) fn video_codec(&self) -> Option<VideoCodec> {
        self.video.as_ref().map(|v| v.codec)
    }

    /// Whether the program has an audio stream of any codec.
    pub(crate) fn has_any_audio(&self) -> bool {
        self.pmt
            .as_ref()
            .is_some_and(|p| p.streams.iter().any(|s| s.kind() == StreamKind::Audio))
    }

    /// Whether the description changed since the last call.
    pub(crate) fn take_desc_change(&mut self) -> bool {
        std::mem::take(&mut self.desc_changed)
    }

    /// Follows only the PAT and PMT (nobody needs frames, the description is known).
    pub(crate) fn idle(&mut self) {
        if self.active {
            self.active = false;
            self.started = false;
            self.demux.reset();
            for a in &mut self.audio {
                a.carry.clear();
                a.anchor = None;
            }
        }
    }

    /// Reassembles PES again, on a new timeline that starts at the next keyframe.
    pub(crate) fn activate(&mut self) {
        if !self.active {
            self.active = true;
            self.started = false;
            self.clock = Clock::default();
        }
    }

    /// Feeds whole TS packets; frames that became ready are appended to `out`.
    pub(crate) fn push(&mut self, data: &[u8], out: &mut Vec<Frame>) {
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
            if self.psi.is_psi_pid(pid) {
                self.psi.push(raw);
                if self.psi.pmt() != self.pmt.as_ref() {
                    self.on_pmt();
                }
                continue;
            }
            if self.plan.is_none() || !self.active {
                continue;
            }
            self.demux.push(raw, &mut self.pes);
            self.drain(out);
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
        let mut problem = None;
        let mut video = None;
        if let Some(v) = pmt
            .streams
            .iter()
            .find(|s| s.kind() == StreamKind::Video || s.is_av1())
        {
            match (v.codec(), self.carrier) {
                (Codec::H264, _) => video = Some((v.pid, VideoCodec::H264)),
                (Codec::Hevc, _) => video = Some((v.pid, VideoCodec::H265)),
                (_, Carrier::WebRtc) if v.is_av1() => video = Some((v.pid, VideoCodec::Av1)),
                (_, Carrier::Rtsp) if v.is_av1() => {
                    problem = Some(
                        "AV1 video cannot be sent over RTSP (H.264 and H.265 only)".to_owned(),
                    );
                }
                (other, Carrier::Rtsp) => {
                    problem = Some(format!(
                        "{other:?} video cannot be sent over RTSP (H.264 and H.265 only)"
                    ));
                }
                (other, Carrier::WebRtc) => {
                    problem = Some(format!(
                        "{other:?} video cannot be sent over WebRTC, which plays H.264, H.265 \
                         and AV1 only (gammity does not transcode for it): add an H.264 \
                         rendition with inline transcoding and bind this output to it"
                    ));
                }
            }
        }
        let mut audio = [None; MAX_AUDIO_TRACKS];
        let supported = pmt
            .streams
            .iter()
            .filter(|s| s.kind() == StreamKind::Audio)
            .zip(0u32..)
            .filter_map(|(s, index)| {
                let codec = match s.codec() {
                    Codec::AacAdts => AudioCodec::Aac,
                    Codec::Opus => AudioCodec::Opus,
                    _ => return None,
                };
                let lang = s.language().map(|l| l.0);
                Some((s.pid, codec, AudioSlot { index, lang }))
            });
        for (slot, track) in audio.iter_mut().zip(supported) {
            *slot = Some(track);
        }
        let opus = audio.iter().flatten().any(|a| a.1 == AudioCodec::Opus);
        if problem.is_none() && video.is_none() && audio[0].is_none() {
            problem = Some(match self.carrier {
                Carrier::Rtsp => "the program has no video or audio that RTSP can carry \
                                  (H.264, H.265, AAC, Opus)"
                    .to_owned(),
                Carrier::WebRtc => "the program has no video or audio that WebRTC can carry \
                                    (H.264, H.265, AV1, Opus)"
                    .to_owned(),
            });
        } else if problem.is_none() && video.is_none() && !opus && self.carrier == Carrier::WebRtc {
            problem = Some(
                "the program has no video WebRTC can carry and its audio is not Opus, the \
                 only audio WebRTC plays: add an Opus audio track with inline transcoding"
                    .to_owned(),
            );
        }
        if let Some(problem) = problem {
            self.readiness = Readiness::Unsupported(problem);
            self.plan = None;
            self.video = None;
            self.audio.clear();
            self.started = false;
            self.set_desc(MediaDesc::default());
            self.demux.set_pids(&[]);
            return;
        }
        self.readiness = Readiness::Supported;
        let plan = Plan { video, audio };
        if self.plan == Some(plan) {
            return;
        }
        self.plan = Some(plan);
        self.video = video.map(|(pid, codec)| VideoState {
            pid,
            codec,
            avc: AvcParams::default(),
            hevc: HevcParams::default(),
            av1: None,
        });
        self.audio = audio
            .iter()
            .flatten()
            .map(|&(pid, codec, _)| AudioState {
                pid,
                codec,
                carry: Vec::new(),
                anchor: None,
            })
            .collect();
        self.started = false;
        self.set_desc(MediaDesc {
            has_video: video.is_some(),
            video: None,
            audio: vec![None; self.audio.len()],
            audio_slots: audio.iter().flatten().map(|&(_, _, slot)| slot).collect(),
        });
        let mut pids = Vec::new();
        if let Some((pid, _)) = video {
            pids.push((pid, MAX_VIDEO_PES));
        }
        for a in &self.audio {
            pids.push((a.pid, MAX_AUDIO_PES));
        }
        self.demux.set_pids(&pids);
        self.demux.reset();
    }

    fn set_desc(&mut self, desc: MediaDesc) {
        if self.desc != desc {
            self.desc = desc;
            self.desc_changed = true;
        }
    }

    fn drain(&mut self, out: &mut Vec<Frame>) {
        if self.pes.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pes);
        for pes in &batch {
            if self.video.as_ref().is_some_and(|v| v.pid == pes.pid) {
                self.video_pes(pes, out);
            } else if let Some(n) = self.audio.iter().position(|a| a.pid == pes.pid) {
                self.audio_pes(n, pes, out);
            }
        }
        self.pes = batch;
        self.pes.clear();
    }

    fn video_pes(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let Some(v) = &mut self.video else { return };
        let Some(dts_raw) = pes.dts.or(pes.pts) else {
            return;
        };
        let pts_raw = pes.pts.unwrap_or(dts_raw);
        if v.codec == VideoCodec::Av1 {
            let Some((body, key)) = av1_unit(&pes.data, &mut v.av1) else {
                return;
            };
            let desc = v.av1.as_ref().map(|(obu, _)| VideoDesc {
                codec: VideoCodec::Av1,
                vps: Vec::new(),
                sps: vec![obu.clone()],
                pps: Vec::new(),
            });
            self.video_frame(body, key, desc, dts_raw, pts_raw, out);
            return;
        }
        let mut body = Vec::with_capacity(pes.data.len() + 64);
        let mut key = false;
        let mut has_params = false;
        for nal in split_annex_b(&pes.data) {
            if nal.is_empty() {
                continue;
            }
            match v.codec {
                VideoCodec::H264 => match h264::nal_type(nal) {
                    h264::nal_type::SPS | h264::nal_type::PPS => {
                        v.avc.push(nal);
                        has_params = true;
                        push_nal(&mut body, nal);
                    }
                    h264::nal_type::AUD | h264::nal_type::FILLER | 10 | 11 => {}
                    t => {
                        key |= t == h264::nal_type::IDR;
                        push_nal(&mut body, nal);
                    }
                },
                VideoCodec::H265 => match hevc::nal_type(nal) {
                    hevc::nal_type::VPS | hevc::nal_type::SPS | hevc::nal_type::PPS => {
                        v.hevc.push(nal);
                        has_params = true;
                        push_nal(&mut body, nal);
                    }
                    hevc::nal_type::AUD | 36 | 37 | hevc::nal_type::FILLER => {}
                    t => {
                        key |=
                            (hevc::nal_type::IRAP_FIRST..=hevc::nal_type::IRAP_LAST).contains(&t);
                        push_nal(&mut body, nal);
                    }
                },
                VideoCodec::Av1 => {}
            }
        }
        if body.is_empty() {
            return;
        }
        key |= pes.random_access;
        let desc = match v.codec {
            VideoCodec::H264 => v.avc.config().map(|c| VideoDesc {
                codec: VideoCodec::H264,
                vps: Vec::new(),
                sps: c.sps,
                pps: c.pps,
            }),
            VideoCodec::H265 => v.hevc.config().map(|c| VideoDesc {
                codec: VideoCodec::H265,
                vps: c.vps,
                sps: c.sps,
                pps: c.pps,
            }),
            VideoCodec::Av1 => None,
        };
        if key
            && !has_params
            && let Some(d) = &desc
        {
            // A keyframe without its parameter sets: put the latest ones in front.
            let mut with = Vec::with_capacity(body.len() + 256);
            for nal in d.vps.iter().chain(&d.sps).chain(&d.pps) {
                push_nal(&mut with, nal);
            }
            with.extend_from_slice(&body);
            body = with;
        }
        self.video_frame(body, key, desc, dts_raw, pts_raw, out);
    }

    /// Hands out one video access unit: updates the description at a keyframe and starts the
    /// timeline at the first keyframe whose parameters are known.
    fn video_frame(
        &mut self,
        body: Vec<u8>,
        key: bool,
        desc: Option<VideoDesc>,
        dts_raw: u64,
        pts_raw: u64,
        out: &mut Vec<Frame>,
    ) {
        let known = desc.is_some();
        if key
            && let Some(d) = desc
            && self.desc.video.as_ref() != Some(&d)
        {
            let mut next = self.desc.clone();
            next.video = Some(d);
            self.set_desc(next);
        }
        if !self.started {
            if !(key && known) {
                return;
            }
            self.clock.start(dts_raw);
            self.started = true;
        }
        let dts = self.clock.place(0, dts_raw);
        let pts = dts + signed33(pts_raw.wrapping_sub(dts_raw)).max(0);
        if pts < 0 {
            return;
        }
        self.frames += 1;
        out.push(Frame {
            track: 0,
            pts,
            key,
            data: Bytes::from(body),
        });
    }

    fn audio_pes(&mut self, n: usize, pes: &Pes, out: &mut Vec<Frame>) {
        let has_video = self.video.is_some();
        let Some(a) = self.audio.get_mut(n) else {
            return;
        };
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
        let codec = match a.codec {
            AudioCodec::Aac => ParseCodec::Aac,
            AudioCodec::Opus => ParseCodec::Opus,
        };
        let mut at = 0;
        let mut described: Option<AudioDesc> = None;
        loop {
            match parse_frame(codec, &a.carry[at..]) {
                Parsed::Frame(f) => {
                    let frame_at = at;
                    at += f.len;
                    let asc = match &f.config {
                        AudioConfig::Aac { asc, .. } => Some(*asc),
                        AudioConfig::Opus { .. } => None,
                        _ => continue,
                    };
                    described = Some(AudioDesc {
                        codec: a.codec,
                        rate: f.sample_rate,
                        channels: f.channels,
                        asc,
                    });
                    let Some((anchor, samples)) = &mut a.anchor else {
                        continue;
                    };
                    let raw =
                        anchor.wrapping_add(*samples * 90_000 / u64::from(f.sample_rate.max(1)));
                    *samples += u64::from(f.samples);
                    if !self.started {
                        if has_video {
                            // Audio starts with the first video keyframe.
                            continue;
                        }
                        self.clock.start(raw);
                        self.started = true;
                    }
                    let pts = self.clock.place(1, raw);
                    if pts < 0 {
                        continue;
                    }
                    let payload = &a.carry[frame_at + f.strip..frame_at + f.len];
                    self.frames += 1;
                    out.push(Frame {
                        track: u8::try_from(n + 1).unwrap_or(u8::MAX),
                        pts,
                        key: true,
                        data: Bytes::copy_from_slice(payload),
                    });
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
        if let Some(d) = described
            && self
                .desc
                .audio
                .get(n)
                .is_some_and(|cur| cur.as_ref() != Some(&d))
        {
            let mut next = self.desc.clone();
            next.audio[n] = Some(d);
            self.set_desc(next);
        }
    }
}

/// One AV1 temporal unit of a PES (the start-code format of the AOM specification, or
/// section 5 OBUs as some muxers write them) as section 5 OBUs with size fields, without
/// temporal delimiters, and whether it is a key frame. Updates the stored sequence header;
/// a key frame without one gets the stored one in front. `None` for a damaged or empty unit.
fn av1_unit(
    payload: &[u8],
    stored: &mut Option<(Vec<u8>, SequenceHeader)>,
) -> Option<(Vec<u8>, bool)> {
    let mut body = Vec::with_capacity(payload.len() + 32);
    if av1::is_start_code_format(payload) {
        if !av1::from_start_code(payload, &mut body) {
            return None;
        }
    } else {
        for obu in av1::parse_obus(payload)?
            .iter()
            .filter(|o| o.obu_type != av1::OBU_TEMPORAL_DELIMITER)
        {
            av1::write_obu(obu.header, obu.payload, &mut body);
        }
    }
    let obus = av1::parse_obus(&body)?;
    if obus.is_empty() {
        return None;
    }
    let found = av1::find_sequence_header(&obus);
    let has_header = found.is_some();
    if let Some(found) = found {
        *stored = Some(found);
    }
    let reduced = stored
        .as_ref()
        .is_some_and(|(_, seq)| seq.reduced_still_picture_header);
    let key = av1::is_key_frame(&obus, reduced);
    drop(obus);
    if key
        && !has_header
        && let Some((header, _)) = stored
    {
        let mut with = Vec::with_capacity(header.len() + body.len());
        with.extend_from_slice(header);
        with.extend_from_slice(&body);
        body = with;
    }
    Some((body, key))
}

/// Appends a NAL unit with its 4-byte length.
fn push_nal(body: &mut Vec<u8>, nal: &[u8]) {
    body.extend_from_slice(&u32::try_from(nal.len()).unwrap_or(u32::MAX).to_be_bytes());
    body.extend_from_slice(nal);
}

/// The NAL units of a [`Frame`] of the video track.
pub(crate) fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (len, after) = rest.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
        if after.len() < len {
            rest = &[];
            return None;
        }
        let (nal, tail) = after.split_at(len);
        rest = tail;
        Some(nal)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_units_are_read_back_and_truncation_stops() {
        let mut body = Vec::new();
        push_nal(&mut body, &[0x65, 1, 2]);
        push_nal(&mut body, &[0x41]);
        let nals: Vec<&[u8]> = nal_units(&body).collect();
        assert_eq!(nals, vec![&[0x65, 1, 2][..], &[0x41][..]]);
        body.truncate(body.len() - 1);
        assert_eq!(nal_units(&body).count(), 1);
        assert_eq!(nal_units(&[0, 0]).count(), 0);
    }

    #[test]
    fn descriptions_know_when_they_are_complete() {
        let mut d = MediaDesc {
            has_video: true,
            video: None,
            audio: vec![None],
            audio_slots: vec![AudioSlot {
                index: 0,
                lang: None,
            }],
        };
        assert!(!d.complete() && !d.usable());
        d.audio[0] = Some(AudioDesc {
            codec: AudioCodec::Aac,
            rate: 48_000,
            channels: 2,
            asc: Some([0x11, 0x90]),
        });
        assert!(!d.complete() && d.usable());
        d.video = Some(VideoDesc {
            codec: VideoCodec::H264,
            vps: Vec::new(),
            sps: vec![vec![0x67, 0x64, 0, 0x1f]],
            pps: vec![vec![0x68]],
        });
        assert!(d.complete());
    }

    #[test]
    fn garbage_never_panics() {
        let mut r = MediaReader::new();
        let mut out = Vec::new();
        let mut seed = 0x1234_5678_u32;
        let mut data = vec![0u8; TS_PACKET_SIZE * 64];
        for b in &mut data {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *b = seed as u8;
        }
        for chunk in data.chunks_mut(TS_PACKET_SIZE) {
            chunk[0] = 0x47;
        }
        r.push(&data, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn av1_key_frames_get_the_sequence_header_in_front() {
        // The sequence header ffmpeg's libsvtav1 writes for 160x90 (section 5, with size).
        const SEQ: [u8; 13] = [
            0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
        ];
        let frame = |first: u8| {
            let mut tu = Vec::new();
            av1::write_obu(&[av1::OBU_TEMPORAL_DELIMITER << 3], &[], &mut tu);
            av1::write_obu(&[av1::OBU_FRAME << 3], &[first, 0, 0, 1, 0], &mut tu);
            tu
        };
        let mut stored = None;
        // A key frame before any sequence header: no header to put in front.
        let (body, key) = av1_unit(&frame(0x10), &mut stored).unwrap();
        assert!(key);
        assert_eq!(av1::parse_obus(&body).unwrap()[0].obu_type, av1::OBU_FRAME);
        // A key frame with its header, in the start-code format of the AOM mapping: the
        // temporal delimiter is gone, the header is stored.
        let mut tu = SEQ.to_vec();
        tu.extend_from_slice(&frame(0x10));
        let obus = av1::parse_obus(&tu).unwrap();
        let mut ts = Vec::new();
        av1::to_start_code(&obus, &mut ts);
        let (body, key) = av1_unit(&ts, &mut stored).unwrap();
        assert!(key && stored.is_some());
        let types: Vec<u8> = av1::parse_obus(&body)
            .unwrap()
            .iter()
            .map(|o| o.obu_type)
            .collect();
        assert_eq!(types, [av1::OBU_SEQUENCE_HEADER, av1::OBU_FRAME]);
        // A later key frame without it gets the stored one; an inter frame does not.
        let (body, _) = av1_unit(&frame(0x10), &mut stored).unwrap();
        assert!(body.starts_with(&SEQ));
        let (body, key) = av1_unit(&frame(0x30), &mut stored).unwrap();
        assert!(!key && !body.starts_with(&SEQ));
        // Garbage is refused.
        assert!(av1_unit(&[0xFF, 0xFF, 0xFF], &mut stored).is_none());
    }
}
