//! A small MPEG-TS muxer for elementary streams (one program): H.264, H.265, AV1, AAC and
//! Opus.
//!
//! Inputs that receive elementary streams instead of a transport stream (RTSP cameras send
//! H.264/H.265 and AAC over RTP) use [`EsMuxer`] to turn access units into an SPTS that the
//! rest of gammity handles like any other source:
//!
//! - PAT (program 1) and PMT (PID [`PMT_PID`]) at the start, before every keyframe and at least
//!   every [`PSI_INTERVAL`] ticks;
//! - one PES per access unit with PTS (and DTS when it differs), written as 33-bit values so
//!   the 90 kHz timeline may run past the wrap;
//! - a PCR on the first track (the video track when there is one), derived from the
//!   timestamps and the caller's monotonic clock, never going backwards, at most
//!   [`PCR_INTERVAL`] apart while the caller keeps calling [`EsMuxer::tick`];
//! - continuity counters per PID and `random_access_indicator` on keyframes.
//!
//! The ES helpers [`annex_b`] (AUD plus parameter sets before IDR/IRAP pictures) and [`adts`]
//! build the payloads the PMT stream types promise (`0x1B`, `0x24`, `0x0F`).
//!
//! All timestamps are 90 kHz ticks on one extended (unwrapped) timeline that the caller
//! maintains; the muxer only masks them to 33 bits when writing.

use crate::descriptor::Descriptor;
use crate::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use crate::pcr::Pcr;
use crate::psi::pat::{Pat, PatEntry};
use crate::psi::pmt::{Pmt, PmtStream};
use crate::section::SectionPacketizer;

/// PID of the PMT.
pub const PMT_PID: u16 = 0x1000;
/// PID of the first elementary stream; the next tracks follow.
pub const FIRST_ES_PID: u16 = 0x0100;
/// Program number of the single program.
pub const PROGRAM_NUMBER: u16 = 1;
/// Largest distance between two PCRs (90 kHz ticks: 30 ms), as long as the clock advances.
pub const PCR_INTERVAL: u64 = 2_700;
/// Largest distance between two PAT/PMT pairs (90 kHz ticks: 100 ms).
pub const PSI_INTERVAL: u64 = 9_000;
/// How far the PCR runs behind the newest timestamp (90 kHz ticks: 800 ms). This is the room
/// a decoder gets for buffering, and what absorbs the skew between tracks.
pub const PCR_DELAY: u64 = 72_000;
/// How far the PCR may run on with the caller's clock after the newest access unit (90 kHz
/// ticks: 400 ms), so frame rates down to 2.5 fps leave no long gaps between PCR values.
const PCR_EXTRAPOLATION: u64 = 36_000;
/// Most tracks in one program.
pub const MAX_TRACKS: usize = 16;
/// 33-bit timestamp mask.
const TS_MASK: u64 = (1 << 33) - 1;

/// The codec of one track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EsCodec {
    /// H.264 / AVC (stream type 0x1B), Annex B byte stream.
    H264,
    /// H.265 / HEVC (stream type 0x24), Annex B byte stream.
    H265,
    /// AAC in ADTS frames (stream type 0x0F).
    Aac(AacConfig),
    /// AV1 in the start-code format of the AOM specification (stream type 0x06 with the
    /// `AV01` registration descriptor and the AV1 video descriptor, `stream_id` 0xBD); see
    /// [`crate::av1`]. Carries the payload of the AV1 video descriptor.
    Av1 {
        /// The AV1 video descriptor payload (4 bytes).
        descriptor: [u8; 4],
    },
    /// Opus as the "Opus in MPEG-TS" mapping defines it (stream type 0x06 with the
    /// `Opus` registration descriptor and the Opus audio descriptor, `stream_id` 0xBD). The
    /// frames are access units with their control headers ([`opus_access_unit`]).
    Opus {
        /// `channel_config_code` of the Opus audio descriptor: the channel count for 1 or 2.
        channel_config_code: u8,
    },
}

impl EsCodec {
    /// The PMT `stream_type`.
    #[must_use]
    pub fn stream_type(&self) -> u8 {
        match self {
            Self::H264 => 0x1B,
            Self::H265 => 0x24,
            Self::Aac(_) => 0x0F,
            Self::Av1 { .. } | Self::Opus { .. } => 0x06,
        }
    }

    /// Whether this is a video codec.
    #[must_use]
    pub fn is_video(&self) -> bool {
        matches!(self, Self::H264 | Self::H265 | Self::Av1 { .. })
    }

    /// The ES descriptors of the PMT entry.
    #[must_use]
    pub fn descriptors(&self) -> Vec<Descriptor> {
        match self {
            Self::Av1 { descriptor } => vec![
                Descriptor {
                    tag: crate::descriptor::tag::REGISTRATION,
                    data: crate::av1::REGISTRATION.to_vec(),
                },
                Descriptor {
                    tag: crate::av1::VIDEO_DESCRIPTOR_TAG,
                    data: descriptor.to_vec(),
                },
            ],
            Self::Opus {
                channel_config_code,
            } => vec![
                Descriptor {
                    tag: crate::descriptor::tag::REGISTRATION,
                    data: b"Opus".to_vec(),
                },
                Descriptor {
                    tag: crate::descriptor::tag::EXTENSION,
                    data: vec![crate::descriptor::EXT_TAG_OPUS_AUDIO, *channel_config_code],
                },
            ],
            _ => Vec::new(),
        }
    }
}

/// Why a muxer cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EsMuxError {
    /// No tracks, or more than [`MAX_TRACKS`].
    TrackCount(usize),
}

impl std::fmt::Display for EsMuxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TrackCount(n) => write!(f, "a program needs 1 to {MAX_TRACKS} tracks, got {n}"),
        }
    }
}

impl std::error::Error for EsMuxError {}

/// One access unit handed to [`EsMuxer::write`].
#[derive(Debug, Clone, Copy)]
pub struct EsFrame<'a> {
    /// Index of the track (order of the codecs given to [`EsMuxer::new`]).
    pub track: usize,
    /// Presentation time, 90 kHz, extended timeline.
    pub pts: u64,
    /// Decoding time, 90 kHz, extended timeline; at most `pts`.
    pub dts: u64,
    /// A random access point (IDR/IRAP picture; every audio frame).
    pub keyframe: bool,
    /// The ES bytes: an Annex B access unit or one or more ADTS frames.
    pub data: &'a [u8],
}

#[derive(Debug)]
struct Track {
    pid: u16,
    stream_id: u8,
    video: bool,
    cc: u8,
    /// The next packet of this PID sets `discontinuity_indicator` (see
    /// [`EsMuxer::continuing`]).
    discontinuity: bool,
}

/// Muxes access units of up to [`MAX_TRACKS`] elementary streams into one SPTS.
#[derive(Debug)]
pub struct EsMuxer {
    tracks: Vec<Track>,
    pat: Vec<u8>,
    pmt: Vec<u8>,
    pat_cc: u8,
    pmt_cc: u8,
    /// Clock value (caller ticks) of the last PAT/PMT.
    last_psi: Option<u64>,
    /// Newest DTS written and the caller's clock when it was seen.
    newest: Option<(u64, u64)>,
    /// Last PCR written, in 90 kHz ticks plus the 27 MHz extension (extended timeline).
    last_pcr: Option<u64>,
    /// 90 kHz ticks: last PCR value as base (for interval checks).
    last_pcr_base: u64,
    /// The last DTS per track, to keep each track monotonic.
    last_dts: Vec<Option<u64>>,
    /// PMT `version_number`.
    pmt_version: u8,
}

impl EsMuxer {
    /// A muxer for `codecs`; track `i` goes on PID `FIRST_ES_PID + i`. The PCR is carried by
    /// the first video track, or by track 0 when there is no video.
    pub fn new(codecs: &[EsCodec]) -> Result<Self, EsMuxError> {
        Self::with_pmt_version(codecs, 0)
    }

    /// A muxer for `codecs` that takes over from `previous` (the codecs of a source changed
    /// mid-stream): the continuity counters of PAT, PMT and every PID that stays go on, the
    /// PMT gets the next version, the PCR never goes back and the first packet of every
    /// elementary stream PID carries `discontinuity_indicator`. The caller keeps its
    /// timestamps on the same extended timeline.
    pub fn continuing(codecs: &[EsCodec], previous: &EsMuxer) -> Result<Self, EsMuxError> {
        let mut next = Self::with_pmt_version(codecs, (previous.pmt_version + 1) & 0x1F)?;
        next.pat_cc = previous.pat_cc;
        next.pmt_cc = previous.pmt_cc;
        for track in &mut next.tracks {
            if let Some(old) = previous.tracks.iter().find(|t| t.pid == track.pid) {
                track.cc = old.cc;
            }
            track.discontinuity = true;
        }
        next.newest = previous.newest;
        next.last_pcr = previous.last_pcr;
        next.last_pcr_base = previous.last_pcr_base;
        Ok(next)
    }

    fn with_pmt_version(codecs: &[EsCodec], pmt_version: u8) -> Result<Self, EsMuxError> {
        if codecs.is_empty() || codecs.len() > MAX_TRACKS {
            return Err(EsMuxError::TrackCount(codecs.len()));
        }
        let mut video_ids = 0xE0u8;
        let mut audio_ids = 0xC0u8;
        let mut tracks: Vec<Track> = Vec::with_capacity(codecs.len());
        for (i, codec) in codecs.iter().enumerate() {
            let stream_id = if matches!(codec, EsCodec::Av1 { .. } | EsCodec::Opus { .. }) {
                // private_stream_1
                0xBD
            } else if codec.is_video() {
                video_ids = video_ids.wrapping_add(1);
                video_ids - 1
            } else {
                audio_ids = audio_ids.wrapping_add(1);
                audio_ids - 1
            };
            tracks.push(Track {
                pid: FIRST_ES_PID + i as u16,
                stream_id,
                video: codec.is_video(),
                cc: 0,
                discontinuity: false,
            });
        }
        let pcr_index = codecs.iter().position(EsCodec::is_video).unwrap_or(0);
        // The PCR track goes first so `tracks[0]` is always the PCR carrier.
        tracks.swap(0, pcr_index);
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: PROGRAM_NUMBER,
                pid: PMT_PID,
            }],
        )
        .to_section()
        .unwrap_or_default();
        let pmt = Pmt {
            program_number: PROGRAM_NUMBER,
            version: pmt_version,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: tracks[0].pid,
            program_descriptors: Vec::new(),
            streams: codecs
                .iter()
                .enumerate()
                .map(|(i, codec)| PmtStream {
                    stream_type: codec.stream_type(),
                    pid: FIRST_ES_PID + i as u16,
                    descriptors: codec.descriptors(),
                })
                .collect(),
        }
        .to_section()
        .unwrap_or_default();
        Ok(Self {
            last_dts: vec![None; codecs.len()],
            tracks,
            pat,
            pmt,
            pat_cc: 0,
            pmt_cc: 0,
            last_psi: None,
            newest: None,
            last_pcr: None,
            last_pcr_base: 0,
            pmt_version,
        })
    }

    /// The PID of track `track` (order of [`EsMuxer::new`]).
    #[must_use]
    pub fn pid(&self, track: usize) -> Option<u16> {
        (track < self.last_dts.len()).then_some(FIRST_ES_PID + track as u16)
    }

    /// The PID that carries the PCR.
    #[must_use]
    pub fn pcr_pid(&self) -> u16 {
        self.tracks[0].pid
    }

    fn track_mut(&mut self, track: usize) -> Option<&mut Track> {
        let pid = self.pid(track)?;
        self.tracks.iter_mut().find(|t| t.pid == pid)
    }

    /// Writes one access unit; `now` is the caller's monotonic clock in 90 kHz ticks.
    /// Frames of an unknown track, empty frames and frames whose DTS would go back on their
    /// track are dropped (returns `false`).
    pub fn write(&mut self, frame: &EsFrame<'_>, now: u64, out: &mut Vec<u8>) -> bool {
        let Some(pid) = self.pid(frame.track) else {
            return false;
        };
        if frame.data.is_empty() {
            return false;
        }
        let dts = frame.dts.min(frame.pts);
        if self.last_dts[frame.track].is_some_and(|last| dts <= last) {
            return false;
        }
        self.last_dts[frame.track] = Some(dts);
        match self.newest {
            Some((newest, _)) if newest >= dts => {}
            _ => self.newest = Some((dts, now)),
        }

        let keyframe = frame.keyframe;
        let video = self.tracks.iter().any(|t| t.pid == pid && t.video);
        if self
            .last_psi
            .is_none_or(|t| now.saturating_sub(t) >= PSI_INTERVAL)
            || (keyframe && video)
        {
            self.write_psi(now, out);
        }

        let is_pcr_track = pid == self.pcr_pid();
        let pcr = if is_pcr_track {
            self.next_pcr(now, true)
        } else {
            if let Some(pcr) = self.next_pcr(now, false) {
                self.write_pcr_packet(pcr, out);
            }
            None
        };

        let mut pes = Vec::with_capacity(frame.data.len() + 19);
        let stream_id = self
            .tracks
            .iter()
            .find(|t| t.pid == pid)
            .map_or(0xE0, |t| t.stream_id);
        // Only video stream ids may use the unbounded PES length; AV1 (private_stream_1)
        // carries its length whenever it fits.
        let unbounded = video && stream_id & 0xF0 == 0xE0;
        write_pes_header(
            stream_id,
            frame.pts,
            dts,
            unbounded,
            frame.data.len(),
            &mut pes,
        );
        pes.extend_from_slice(frame.data);

        let Some(track) = self.track_mut(frame.track) else {
            return false;
        };
        let mut rest = pes.as_slice();
        let mut first = true;
        while !rest.is_empty() {
            let flags = PacketFlags {
                pcr: if first { pcr } else { None },
                rai: first && keyframe,
                discontinuity: first && std::mem::take(&mut track.discontinuity),
            };
            let used = write_packet(out, pid, first, track.cc, flags, rest);
            track.cc = (track.cc + 1) & 0x0F;
            rest = &rest[used..];
            first = false;
        }
        true
    }

    /// Keeps the PCR (and the PSI repetition) going between access units: call it every 10
    /// to 20 ms with the caller's clock.
    pub fn tick(&mut self, now: u64, out: &mut Vec<u8>) {
        if self.newest.is_none() {
            return;
        }
        if self
            .last_psi
            .is_some_and(|t| now.saturating_sub(t) >= PSI_INTERVAL)
        {
            self.write_psi(now, out);
        }
        if let Some(pcr) = self.next_pcr(now, false) {
            self.write_pcr_packet(pcr, out);
        }
    }

    fn write_psi(&mut self, now: u64, out: &mut Vec<u8>) {
        if let Ok(p) = SectionPacketizer::new(0) {
            self.pat_cc = p.packetize(&self.pat, self.pat_cc, out);
        }
        if let Ok(p) = SectionPacketizer::new(PMT_PID) {
            self.pmt_cc = p.packetize(&self.pmt, self.pmt_cc, out);
        }
        self.last_psi = Some(now);
    }

    /// The PCR to write now (27 MHz, extended), if one is due. With `always`, any advance
    /// (or the very first PCR) is due; otherwise only an advance of [`PCR_INTERVAL`].
    fn next_pcr(&mut self, now: u64, always: bool) -> Option<u64> {
        let (newest, seen) = self.newest?;
        let extrapolated = now.saturating_sub(seen).min(PCR_EXTRAPOLATION);
        let target = (newest + extrapolated).saturating_sub(PCR_DELAY);
        match self.last_pcr {
            None => {}
            Some(_) if target <= self.last_pcr_base => return None,
            Some(_) if !always && target - self.last_pcr_base < PCR_INTERVAL => return None,
            Some(_) => {}
        }
        self.last_pcr_base = target;
        let pcr = target * 300;
        self.last_pcr = Some(pcr);
        Some(pcr)
    }

    fn write_pcr_packet(&mut self, pcr: u64, out: &mut Vec<u8>) {
        let pid = self.pcr_pid();
        let cc = self.tracks[0].cc.wrapping_sub(1) & 0x0F;
        let flags = PacketFlags {
            pcr: Some(pcr),
            rai: false,
            discontinuity: false,
        };
        write_packet(out, pid, false, cc, flags, &[]);
    }
}

/// Appends a PES header for an access unit of `len` payload bytes. Video PES use the
/// unbounded length 0; audio PES carry their length when it fits.
fn write_pes_header(stream_id: u8, pts: u64, dts: u64, video: bool, len: usize, out: &mut Vec<u8>) {
    let with_dts = dts != pts;
    let header_data = if with_dts { 10 } else { 5 };
    let total = 3 + header_data + len;
    let packet_length = if video {
        0
    } else {
        u16::try_from(total).unwrap_or(0)
    };
    out.extend_from_slice(&[0x00, 0x00, 0x01, stream_id]);
    out.extend_from_slice(&packet_length.to_be_bytes());
    out.push(0x84); // '10', not scrambled, data_alignment_indicator
    out.push(if with_dts { 0xC0 } else { 0x80 });
    out.push(header_data as u8);
    if with_dts {
        out.extend_from_slice(&crate::pes::encode_timestamp(0x3, pts & TS_MASK));
        out.extend_from_slice(&crate::pes::encode_timestamp(0x1, dts & TS_MASK));
    } else {
        out.extend_from_slice(&crate::pes::encode_timestamp(0x2, pts & TS_MASK));
    }
}

/// The adaptation field flags of one packet.
#[derive(Debug, Clone, Copy)]
struct PacketFlags {
    /// PCR (27 MHz, extended: written modulo the PCR wrap).
    pcr: Option<u64>,
    /// `random_access_indicator`.
    rai: bool,
    /// `discontinuity_indicator`.
    discontinuity: bool,
}

/// Appends one TS packet carrying as much of `payload` as fits; returns the bytes taken. The
/// adaptation field carries the [`PacketFlags`] and the stuffing of a short last packet. An
/// empty payload makes an adaptation-only packet.
fn write_packet(
    out: &mut Vec<u8>,
    pid: u16,
    pusi: bool,
    cc: u8,
    flags: PacketFlags,
    payload: &[u8],
) -> usize {
    let PacketFlags {
        pcr,
        rai,
        discontinuity,
    } = flags;
    let flags_needed = pcr.is_some() || rai || discontinuity;
    let af_min = if flags_needed {
        2 + if pcr.is_some() { 6 } else { 0 }
    } else {
        0
    };
    let room = TS_PACKET_SIZE - 4 - af_min;
    let take = payload.len().min(room);
    let af_len = TS_PACKET_SIZE - 4 - take; // total adaptation field bytes incl. length byte
    let afc: u8 = match (af_len > 0, take > 0) {
        (true, true) => 0x30,
        (true, false) => 0x20,
        _ => 0x10,
    };
    let start = out.len();
    out.extend_from_slice(&[
        SYNC_BYTE,
        (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F),
        pid as u8,
        afc | (cc & 0x0F),
    ]);
    if af_len > 0 {
        out.push((af_len - 1) as u8);
        if af_len > 1 {
            let mut flags = 0u8;
            if discontinuity {
                flags |= 0x80;
            }
            if rai {
                flags |= 0x40;
            }
            if pcr.is_some() {
                flags |= 0x10;
            }
            out.push(flags);
            if let Some(pcr) = pcr {
                let wrapped = pcr % crate::pcr::PCR_WRAP;
                out.extend_from_slice(&Pcr::from_27mhz(wrapped).to_bytes());
            }
            out.resize(start + 4 + af_len, 0xFF);
        }
    }
    out.extend_from_slice(&payload[..take]);
    debug_assert_eq!(out.len() - start, TS_PACKET_SIZE);
    take
}

/// The parameters of an AAC stream that an ADTS header needs, from an AudioSpecificConfig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacConfig {
    /// Audio object type of the core codec (1 = Main, 2 = LC, 3 = SSR, 4 = LTP).
    pub object_type: u8,
    /// Sampling frequency index (0..=12).
    pub frequency_index: u8,
    /// Channel configuration (1..=7).
    pub channels: u8,
}

/// Sampling frequencies by ADTS/ASC index.
const AAC_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

impl AacConfig {
    /// Parses an AudioSpecificConfig (ISO/IEC 14496-3 1.6.2.1). Explicit SBR/PS signalling
    /// (object types 5 and 29) is reduced to the core codec, which ADTS carries with implicit
    /// signalling. Returns `None` for what ADTS cannot express: object types above 4, explicit
    /// frequencies that are not in the index table, and channel configuration 0 (PCE).
    #[must_use]
    pub fn parse(asc: &[u8]) -> Option<Self> {
        let mut r = BitReader::new(asc);
        let mut object_type = read_object_type(&mut r)?;
        // With explicit SBR/PS signalling this is still the core sampling rate.
        let frequency_index = read_frequency_index(&mut r)?;
        let channels = r.bits(4)? as u8;
        if object_type == 5 || object_type == 29 {
            // The extension sampling frequency, then the core object type.
            read_frequency_index(&mut r)?;
            object_type = read_object_type(&mut r)?;
        }
        if !(1..=4).contains(&object_type) || !(1..=7).contains(&channels) {
            return None;
        }
        (frequency_index <= 12).then_some(Self {
            object_type,
            frequency_index,
            channels,
        })
    }

    /// The sampling rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        AAC_RATES
            .get(usize::from(self.frequency_index))
            .copied()
            .unwrap_or(0)
    }

    /// A config from a sampling rate and channel count (AAC-LC); `None` for a rate without
    /// an index.
    #[must_use]
    pub fn lc(sample_rate: u32, channels: u8) -> Option<Self> {
        let frequency_index = AAC_RATES.iter().position(|&r| r == sample_rate)? as u8;
        (1..=7).contains(&channels).then_some(Self {
            object_type: 2,
            frequency_index,
            channels,
        })
    }
}

fn read_object_type(r: &mut BitReader<'_>) -> Option<u8> {
    let t = r.bits(5)? as u8;
    if t == 31 {
        Some(32 + r.bits(6)? as u8)
    } else {
        Some(t)
    }
}

fn read_frequency_index(r: &mut BitReader<'_>) -> Option<u8> {
    let i = r.bits(4)? as u8;
    if i == 15 {
        let rate = r.bits(24)?;
        Some(
            AAC_RATES
                .iter()
                .position(|&x| x == rate)
                .map_or(0xFF, |p| p as u8),
        )
    } else {
        Some(i)
    }
}

/// Largest AAC frame an ADTS header can describe (13-bit length including the header).
pub const ADTS_MAX_PAYLOAD: usize = 8191 - 7;

/// Appends one ADTS frame (7-byte header without CRC, then `frame`). Returns `false` (and
/// writes nothing) when the frame is empty or too long for ADTS.
pub fn adts(config: &AacConfig, frame: &[u8], out: &mut Vec<u8>) -> bool {
    if frame.is_empty() || frame.len() > ADTS_MAX_PAYLOAD {
        return false;
    }
    let len = frame.len() + 7;
    let profile = config.object_type.saturating_sub(1) & 0x03;
    out.extend_from_slice(&[
        0xFF,
        0xF1, // MPEG-4, layer 0, no CRC
        (profile << 6) | ((config.frequency_index & 0x0F) << 2) | ((config.channels >> 2) & 0x01),
        ((config.channels & 0x03) << 6) | ((len >> 11) as u8 & 0x03),
        (len >> 3) as u8,
        ((len as u8 & 0x07) << 5) | 0x1F,
        0xFC, // buffer fullness 0x7FF (VBR), one raw data block
    ]);
    out.extend_from_slice(frame);
    true
}

/// Appends one Opus packet as an "Opus in MPEG-TS" access unit: the control header (the
/// 11-bit prefix `0x3FF`, no trim or extension fields, the packet size as a run of `0xFF`
/// bytes and a final byte below 255), then the packet. Returns `false` (and writes nothing)
/// for an empty packet.
pub fn opus_access_unit(packet: &[u8], out: &mut Vec<u8>) -> bool {
    if packet.is_empty() {
        return false;
    }
    out.extend_from_slice(&[0x7F, 0xE0]);
    let mut size = packet.len();
    while size >= 255 {
        out.push(0xFF);
        size -= 255;
    }
    out.push(size as u8);
    out.extend_from_slice(packet);
    true
}

/// Which video codec a NAL unit list belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalCodec {
    /// H.264.
    H264,
    /// H.265.
    H265,
}

impl NalCodec {
    /// The NAL unit type of a NAL unit (first header byte(s)); `None` when empty.
    #[must_use]
    pub fn nal_type(self, nal: &[u8]) -> Option<u8> {
        let b = *nal.first()?;
        Some(match self {
            Self::H264 => b & 0x1F,
            Self::H265 => (b >> 1) & 0x3F,
        })
    }

    /// Whether a NAL unit type is a parameter set (SPS/PPS, or VPS/SPS/PPS).
    #[must_use]
    pub fn is_parameter_set(self, t: u8) -> bool {
        match self {
            Self::H264 => t == 7 || t == 8,
            Self::H265 => (32..=34).contains(&t),
        }
    }

    /// Whether a NAL unit type starts a random access point (IDR, or IRAP for H.265).
    #[must_use]
    pub fn is_keyframe(self, t: u8) -> bool {
        match self {
            Self::H264 => t == 5,
            Self::H265 => (16..=21).contains(&t),
        }
    }

    /// Whether a NAL unit type is a coded slice (VCL).
    #[must_use]
    pub fn is_vcl(self, t: u8) -> bool {
        match self {
            Self::H264 => (1..=5).contains(&t),
            Self::H265 => t < 32,
        }
    }

    fn is_aud(self, t: u8) -> bool {
        match self {
            Self::H264 => t == 9,
            Self::H265 => t == 35,
        }
    }

    fn aud(self) -> &'static [u8] {
        match self {
            // primary_pic_type 7 (any slice type) + stop bit.
            Self::H264 => &[0x09, 0xF0],
            // nal_unit_type 35, layer 0, tid 1; pic_type 2 + stop bit.
            Self::H265 => &[0x46, 0x01, 0x50],
        }
    }
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Appends an Annex B access unit: an access unit delimiter, then `params` (the stored
/// parameter sets) when the access unit holds a keyframe but no parameter set of its own,
/// then the NAL units of the access unit (without their own delimiters). Returns whether the
/// access unit is a keyframe.
pub fn annex_b(codec: NalCodec, nals: &[&[u8]], params: &[&[u8]], out: &mut Vec<u8>) -> bool {
    let types = || nals.iter().filter_map(|n| codec.nal_type(n));
    let keyframe = types().any(|t| codec.is_keyframe(t));
    let has_params = types().any(|t| codec.is_parameter_set(t));
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(codec.aud());
    if keyframe && !has_params {
        // Right after the delimiter: SEI and slices may refer to them.
        for p in params.iter().filter(|p| !p.is_empty()) {
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(p);
        }
    }
    for nal in nals {
        let Some(t) = codec.nal_type(nal) else {
            continue;
        };
        if codec.is_aud(t) {
            continue;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
    }
    keyframe
}

/// Reads bits MSB first; `None` past the end.
#[derive(Debug)]
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - (self.pos % 8))) & 1;
            v = (v << 1) | u32::from(bit);
            self.pos += 1;
        }
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::TsPacket;
    use crate::pes::PesHeader;
    use crate::section::SectionAssembler;

    fn packets(data: &[u8]) -> Vec<TsPacket<'_>> {
        assert_eq!(data.len() % TS_PACKET_SIZE, 0);
        data.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .map(TsPacket::new)
            .collect()
    }

    fn aac() -> AacConfig {
        AacConfig::parse(&[0x11, 0x88]).unwrap()
    }

    #[test]
    fn audio_specific_config() {
        // 0x1188: LC, 48 kHz, mono (what ffmpeg puts in the SDP).
        assert_eq!(
            aac(),
            AacConfig {
                object_type: 2,
                frequency_index: 3,
                channels: 1
            }
        );
        assert_eq!(aac().sample_rate(), 48_000);
        // 0x1210: LC, 44.1 kHz, stereo.
        assert_eq!(AacConfig::parse(&[0x12, 0x10]).unwrap().frequency_index, 4);
        // HE-AAC explicit: object type 5, 24 kHz core, ext 48 kHz, core LC.
        let he = AacConfig::parse(&[0x2B, 0x09, 0x88]).unwrap();
        assert_eq!((he.object_type, he.frequency_index), (2, 6));
        // Channel config 0 (PCE) and nonsense are rejected without panicking.
        assert!(AacConfig::parse(&[0x11, 0x80]).is_none());
        assert!(AacConfig::parse(&[]).is_none());
        assert!(AacConfig::parse(&[0xFF]).is_none());
        assert_eq!(AacConfig::lc(44_100, 2).unwrap().frequency_index, 4);
        assert!(AacConfig::lc(12_345, 2).is_none());
    }

    #[test]
    fn adts_header_fields() {
        let mut out = Vec::new();
        assert!(adts(&aac(), &[1, 2, 3], &mut out));
        assert_eq!(out.len(), 10);
        assert_eq!(&out[..2], &[0xFF, 0xF1]);
        let profile = out[2] >> 6;
        let freq = (out[2] >> 2) & 0x0F;
        let channels = ((out[2] & 1) << 2) | (out[3] >> 6);
        let len =
            (usize::from(out[3] & 3) << 11) | (usize::from(out[4]) << 3) | usize::from(out[5] >> 5);
        assert_eq!((profile, freq, channels, len), (1, 3, 1, 10));
        assert!(!adts(&aac(), &[], &mut out));
        assert!(!adts(&aac(), &vec![0; 9000], &mut out));
        assert_eq!(out.len(), 10);
    }

    #[test]
    fn annex_b_inserts_aud_and_parameter_sets_before_idr() {
        let sps: &[u8] = &[0x67, 1, 2];
        let pps: &[u8] = &[0x68, 3];
        let idr: &[u8] = &[0x65, 9, 9];
        let aud: &[u8] = &[0x09, 0x10];
        let mut out = Vec::new();
        assert!(annex_b(NalCodec::H264, &[aud, idr], &[sps, pps], &mut out));
        assert_eq!(
            out,
            [
                0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1,
                0x65, 9, 9
            ]
        );
        // In-band parameter sets: not doubled.
        let mut out = Vec::new();
        annex_b(NalCodec::H264, &[sps, pps, idr], &[sps, pps], &mut out);
        assert_eq!(out.windows(2).filter(|w| *w == [1, 0x67]).count(), 1);
        // Non-IDR: no parameter sets.
        let mut out = Vec::new();
        assert!(!annex_b(
            NalCodec::H264,
            &[&[0x41, 7]],
            &[sps, pps],
            &mut out
        ));
        assert_eq!(out, [0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1, 0x41, 7]);
        // H.265 CRA (type 21) is a keyframe; VPS/SPS/PPS go in front of it.
        let mut out = Vec::new();
        let cra: &[u8] = &[21 << 1, 1, 0xAA];
        assert!(annex_b(
            NalCodec::H265,
            &[cra],
            &[&[32 << 1, 1], &[33 << 1, 1], &[34 << 1, 1]],
            &mut out
        ));
        assert_eq!(&out[..7], &[0, 0, 0, 1, 0x46, 0x01, 0x50]);
        assert_eq!(out.windows(4).filter(|w| *w == START_CODE).count(), 5);
    }

    /// Reassembles the PES packets of `pid` and returns (pts, dts, payload).
    fn pes_of(data: &[u8], pid: u16) -> Vec<(u64, Option<u64>, Vec<u8>)> {
        fn finish(buf: &[u8], out: &mut Vec<(u64, Option<u64>, Vec<u8>)>) {
            let h = PesHeader::parse(buf).unwrap();
            out.push((h.pts.unwrap(), h.dts, buf[h.payload_offset..].to_vec()));
        }
        let mut out: Vec<(u64, Option<u64>, Vec<u8>)> = Vec::new();
        let mut cur: Option<Vec<u8>> = None;
        for p in packets(data) {
            if p.pid() != pid {
                continue;
            }
            let Some(payload) = p.payload() else {
                continue;
            };
            if p.pusi() {
                if let Some(buf) = cur.take() {
                    finish(&buf, &mut out);
                }
                cur = Some(payload.to_vec());
            } else if let Some(buf) = cur.as_mut() {
                buf.extend_from_slice(payload);
            }
        }
        if let Some(buf) = cur.take() {
            finish(&buf, &mut out);
        }
        out
    }

    #[test]
    fn av1_tracks_carry_the_aom_descriptors_and_private_stream_id() {
        let descriptor = [0x81, 0x00, 0x0c, 0xC0];
        let mut mux = EsMuxer::new(&[EsCodec::Av1 { descriptor }, EsCodec::Aac(aac())]).unwrap();
        let mut out = Vec::new();
        let mut tu = Vec::new();
        crate::av1::write_obu(&[crate::av1::OBU_FRAME << 3], &[0x10; 300], &mut tu);
        let obus = crate::av1::parse_obus(&tu).unwrap();
        let mut payload = Vec::new();
        crate::av1::to_start_code(&obus, &mut payload);
        assert!(mux.write(
            &EsFrame {
                track: 0,
                pts: 93_600,
                dts: 90_000,
                keyframe: true,
                data: &payload,
            },
            0,
            &mut out
        ));
        let mut pmt = None;
        let mut asm = SectionAssembler::new();
        for p in packets(&out) {
            if p.pid() == PMT_PID {
                asm.push(&p, |s| pmt = Some(Pmt::parse(s).unwrap()));
            }
        }
        let pmt = pmt.unwrap();
        let s = &pmt.streams[0];
        assert_eq!(s.stream_type, 0x06);
        assert!(s.is_av1());
        assert_eq!(s.descriptors[0].tag, crate::descriptor::tag::REGISTRATION);
        assert_eq!(s.descriptors[1].tag, 0x80);
        assert_eq!(s.descriptors[1].data, descriptor);
        assert!(!pmt.streams[1].is_av1());
        assert_eq!(pmt.pcr_pid, 0x100);
        let pes = pes_of(&out, 0x100);
        assert_eq!(pes.len(), 1);
        assert_eq!(pes[0].0, 93_600);
        assert_eq!(pes[0].1, Some(90_000));
        assert_eq!(pes[0].2, payload);
        // private_stream_1 with a bounded PES length.
        let first = packets(&out)
            .into_iter()
            .find(|p| p.pid() == 0x100 && p.pusi())
            .unwrap();
        let head = first.payload().unwrap();
        assert_eq!(head[3], 0xBD);
        assert_ne!(u16::from_be_bytes([head[4], head[5]]), 0);
    }

    #[test]
    fn muxes_a_program_that_the_parsers_accept() {
        let mut mux = EsMuxer::new(&[EsCodec::H264, EsCodec::Aac(aac())]).unwrap();
        assert_eq!(mux.pcr_pid(), 0x100);
        let mut out = Vec::new();
        let base = (1u64 << 33) + 100_000; // past the 33-bit wrap: written masked
        let mut now = 0u64;
        let mut au = Vec::new();
        annex_b(
            NalCodec::H264,
            &[&[0x65; 500]],
            &[&[0x67, 1], &[0x68, 2]],
            &mut au,
        );
        let mut frames = 0;
        for i in 0..50u64 {
            let ts = base + i * 3600;
            let keyframe = i % 25 == 0;
            assert!(mux.write(
                &EsFrame {
                    track: 0,
                    pts: ts,
                    dts: ts,
                    keyframe,
                    data: &au,
                },
                now,
                &mut out
            ));
            let mut adts_frame = Vec::new();
            adts(&aac(), &[0x21; 200], &mut adts_frame);
            assert!(mux.write(
                &EsFrame {
                    track: 1,
                    pts: ts + 100,
                    dts: ts + 100,
                    keyframe: true,
                    data: &adts_frame,
                },
                now,
                &mut out
            ));
            now += 3600;
            mux.tick(now, &mut out);
            frames += 1;
        }
        assert_eq!(frames, 50);

        // PAT and PMT parse and describe the two tracks.
        let mut pat = None;
        let mut pmt = None;
        let mut pat_asm = SectionAssembler::new();
        let mut pmt_asm = SectionAssembler::new();
        let mut last_cc: std::collections::HashMap<u16, u8> = Default::default();
        let mut last_pcr = None;
        let mut pcr_count = 0;
        let mut rai_count = 0;
        for p in packets(&out) {
            if p.pid() == 0 {
                pat_asm.push(&p, |s| pat = Some(Pat::parse(s).unwrap()));
            } else if p.pid() == PMT_PID {
                pmt_asm.push(&p, |s| pmt = Some(Pmt::parse(s).unwrap()));
            }
            if p.has_payload()
                && let Some(prev) = last_cc.insert(p.pid(), p.cc())
            {
                assert_eq!(p.cc(), (prev + 1) & 0x0F, "CC on PID {:#x}", p.pid());
            }
            if let Some(pcr) = p.pcr() {
                assert_eq!(p.pid(), 0x100);
                let v = pcr.to_27mhz();
                if let Some(prev) = last_pcr {
                    assert!(v > prev, "PCR monotonic");
                    assert!(v - prev <= PCR_INTERVAL * 300 * 2, "PCR gap {}", v - prev);
                }
                last_pcr = Some(v);
                pcr_count += 1;
            }
            if p.adaptation_field().is_some_and(|af| af.random_access()) {
                rai_count += 1;
            }
        }
        let pat = pat.unwrap();
        assert_eq!(pat.pmt_pid(PROGRAM_NUMBER), Some(PMT_PID));
        let pmt = pmt.unwrap();
        assert_eq!(pmt.pcr_pid, 0x100);
        assert_eq!(
            pmt.streams
                .iter()
                .map(|s| (s.pid, s.stream_type))
                .collect::<Vec<_>>(),
            [(0x100, 0x1B), (0x101, 0x0F)]
        );
        assert!(pcr_count >= 50);
        // Two video keyframes plus every audio frame.
        assert_eq!(rai_count, 2 + 50);

        let video = pes_of(&out, 0x100);
        assert_eq!(video.len(), 50);
        assert_eq!(video[0].0, 100_000); // base & mask
        assert_eq!(video[1].0, 103_600);
        assert_eq!(video[0].1, None, "DTS = PTS is left out");
        assert_eq!(video[0].2, au);
        let audio = pes_of(&out, 0x101);
        assert_eq!(audio.len(), 50);
        assert_eq!(audio[0].2.len(), 207);
    }

    #[test]
    fn dts_is_written_when_it_differs_and_backward_frames_are_dropped() {
        let mut mux = EsMuxer::new(&[EsCodec::H265]).unwrap();
        let mut out = Vec::new();
        let frame = |pts, dts| EsFrame {
            track: 0,
            pts,
            dts,
            keyframe: false,
            data: &[1, 2, 3],
        };
        assert!(mux.write(&frame(90_000 + 7200, 90_000), 0, &mut out));
        assert!(!mux.write(&frame(90_000 + 3600, 90_000), 0, &mut out));
        assert!(!mux.write(
            &EsFrame {
                track: 3,
                ..frame(1, 1)
            },
            0,
            &mut out
        ));
        let pes = pes_of(&out, 0x100);
        assert_eq!(pes, vec![(97_200, Some(90_000), vec![1, 2, 3])]);
    }

    #[test]
    fn pcr_keeps_running_between_slow_frames() {
        // 5 fps video: without ticks the PCR would jump 200 ms per frame.
        let mut mux = EsMuxer::new(&[EsCodec::H264]).unwrap();
        let mut out = Vec::new();
        let mut now = 0;
        for i in 0..20u64 {
            let ts = 900_000 + i * 18_000;
            mux.write(
                &EsFrame {
                    track: 0,
                    pts: ts,
                    dts: ts,
                    keyframe: i == 0,
                    data: &[0; 40],
                },
                now,
                &mut out,
            );
            for _ in 0..20 {
                now += 900; // 10 ms
                mux.tick(now, &mut out);
            }
        }
        let pcrs: Vec<u64> = packets(&out)
            .iter()
            .filter_map(|p| p.pcr().map(Pcr::to_27mhz))
            .collect();
        assert!(pcrs.len() > 60, "{}", pcrs.len());
        let gaps: Vec<u64> = pcrs.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|&g| g > 0), "monotonic");
        // After the start-up, no gap exceeds 40 ms.
        let max = gaps[3..].iter().max().copied().unwrap_or(0);
        assert!(max <= 40 * 27_000, "max gap {max}");
    }

    #[test]
    fn a_continuing_muxer_keeps_counters_and_bumps_the_pmt_version() {
        let mut first = EsMuxer::new(&[EsCodec::H264, EsCodec::Aac(aac())]).unwrap();
        let mut out = Vec::new();
        let frame = |track, ts: u64, keyframe| EsFrame {
            track,
            pts: ts,
            dts: ts,
            keyframe,
            data: &[0x55; 300],
        };
        for i in 0..5u64 {
            first.write(&frame(0, 90_000 + i * 3600, i == 0), i * 3600, &mut out);
            first.write(&frame(1, 90_000 + i * 3600, true), i * 3600, &mut out);
        }
        // The video codec changes (H.264 to H.265); audio stays on its PID.
        let mut next = EsMuxer::continuing(&[EsCodec::H265, EsCodec::Aac(aac())], &first).unwrap();
        for i in 5..10u64 {
            next.write(&frame(0, 90_000 + i * 3600, i == 5), i * 3600, &mut out);
            next.write(&frame(1, 90_000 + i * 3600, true), i * 3600, &mut out);
        }
        let mut last_cc: std::collections::HashMap<u16, u8> = Default::default();
        let mut last_pcr = 0;
        let mut versions = Vec::new();
        let mut asm = SectionAssembler::new();
        let mut discontinuities = Vec::new();
        for p in packets(&out) {
            if p.has_payload()
                && let Some(prev) = last_cc.insert(p.pid(), p.cc())
            {
                assert_eq!(p.cc(), (prev + 1) & 0x0F, "CC on PID {:#x}", p.pid());
            }
            if let Some(pcr) = p.pcr() {
                assert!(pcr.to_27mhz() > last_pcr, "PCR monotonic");
                last_pcr = pcr.to_27mhz();
            }
            if p.discontinuity() {
                discontinuities.push(p.pid());
            }
            if p.pid() == PMT_PID {
                asm.push(&p, |s| {
                    let pmt = Pmt::parse(s).unwrap();
                    if versions.last() != Some(&pmt.version) {
                        versions.push(pmt.version);
                    }
                    assert_eq!(
                        pmt.streams[0].stream_type,
                        if pmt.version == 0 { 0x1B } else { 0x24 }
                    );
                });
            }
        }
        assert_eq!(versions, [0, 1]);
        assert_eq!(discontinuities, [0x100, 0x101]);
    }

    #[test]
    fn rejects_bad_track_counts() {
        assert_eq!(EsMuxer::new(&[]).unwrap_err(), EsMuxError::TrackCount(0));
        assert!(EsMuxer::new(&vec![EsCodec::H264; 17]).is_err());
    }

    #[test]
    fn audio_only_program_carries_its_pcr_on_the_audio_pid() {
        let mut mux = EsMuxer::new(&[EsCodec::Aac(aac())]).unwrap();
        let mut out = Vec::new();
        let mut f = Vec::new();
        adts(&aac(), &[7; 100], &mut f);
        for i in 0..10u64 {
            mux.write(
                &EsFrame {
                    track: 0,
                    pts: 100_000 + i * 1920,
                    dts: 100_000 + i * 1920,
                    keyframe: true,
                    data: &f,
                },
                i * 1920,
                &mut out,
            );
        }
        assert!(
            packets(&out)
                .iter()
                .any(|p| p.pid() == 0x100 && p.pcr().is_some())
        );
    }

    #[test]
    fn opus_tracks_carry_the_opus_descriptors_and_control_headers() {
        let mut au = Vec::new();
        assert!(!opus_access_unit(&[], &mut au));
        assert!(opus_access_unit(&[0xFC; 300], &mut au));
        // Prefix, 300 = 255 + 45.
        assert_eq!(&au[..4], &[0x7F, 0xE0, 0xFF, 45]);
        assert_eq!(au.len(), 4 + 300);
        let mut mux = EsMuxer::new(&[EsCodec::Opus {
            channel_config_code: 2,
        }])
        .unwrap();
        let mut out = Vec::new();
        assert!(mux.write(
            &EsFrame {
                track: 0,
                pts: 90_000,
                dts: 90_000,
                keyframe: true,
                data: &au,
            },
            0,
            &mut out,
        ));
        let mut pmt = None;
        let mut asm = SectionAssembler::new();
        for p in packets(&out) {
            if p.pid() == PMT_PID {
                asm.push(&p, |s| pmt = Some(Pmt::parse(s).unwrap()));
            }
        }
        let pmt = pmt.unwrap();
        assert_eq!(pmt.streams[0].stream_type, 0x06);
        assert_eq!(pmt.streams[0].codec(), crate::Codec::Opus);
        let pes = pes_of(&out, 0x100);
        assert_eq!(pes.len(), 1);
        assert_eq!(pes[0].2, au);
    }
}
