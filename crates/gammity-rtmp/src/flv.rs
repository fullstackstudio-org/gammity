//! FLV audio and video tag bodies as carried in RTMP audio (8) and video (9) messages.
//!
//! Audio: AAC (sound format 10) sequence headers and raw frames, and enhanced RTMP audio
//! (`ExAudioTagHeader`, sound format 9) with FourCC `mp4a` (AAC); other enhanced audio
//! codecs (Opus, AC-3, E-AC-3, FLAC, MP3) parse to [`AudioPacket::Enhanced`] so callers can
//! name them. Video: legacy AVC (codec id 7) and enhanced RTMP (`ExVideoTagHeader`, the
//! Veovera "E-RTMP" extension) with FourCC `avc1`, `hvc1`, `av01` or `vp09`, packet types
//! SequenceStart, CodedFrames, CodedFramesX, SequenceEnd and MPEG2TSSequenceStart. ModEx
//! prefixes (v2) are skipped. Only AVC and HEVC CodedFrames carry a composition time; AV1
//! and VP9 frames have none. Everything else (metadata, command frames, multitrack, unknown
//! FourCCs) parses to an `Unsupported` value so callers can report or ignore it.

use bytes::Bytes;

use crate::error::RtmpError;

const SOUND_FORMAT_AAC: u8 = 10;
const SOUND_FORMAT_EX_HEADER: u8 = 9;
const CODEC_ID_AVC: u8 = 7;
const FOURCC_AVC: [u8; 4] = *b"avc1";
const FOURCC_HEVC: [u8; 4] = *b"hvc1";
const FOURCC_AV1: [u8; 4] = *b"av01";
const FOURCC_VP9: [u8; 4] = *b"vp09";
const FOURCC_AAC: [u8; 4] = *b"mp4a";

/// Enhanced packet types (video and audio share the values that matter here).
mod packet_type {
    pub(super) const SEQUENCE_START: u8 = 0;
    pub(super) const CODED_FRAMES: u8 = 1;
    pub(super) const SEQUENCE_END: u8 = 2;
    /// Video: CodedFramesX (composition time zero, not sent).
    pub(super) const CODED_FRAMES_X: u8 = 3;
    /// Video: MPEG2TSSequenceStart (the codec's MPEG-2 TS descriptor).
    pub(super) const MPEG2TS_SEQUENCE_START: u8 = 5;
    /// Video: Multitrack.
    pub(super) const VIDEO_MULTITRACK: u8 = 6;
    /// Audio: Multitrack.
    pub(super) const AUDIO_MULTITRACK: u8 = 5;
    /// Both: ModEx (a modifier extension in front of the real packet type).
    pub(super) const MOD_EX: u8 = 7;
}

/// Skips the ModEx prefixes at `*pos` while `*kind` is ModEx; leaves `*kind` at the real
/// packet type.
fn skip_mod_ex(data: &[u8], pos: &mut usize, kind: &mut u8) -> Result<(), RtmpError> {
    const TRUNCATED: RtmpError = RtmpError::InvalidFlv("truncated ModEx");
    // Each round consumes at least two bytes, so this ends.
    while *kind == packet_type::MOD_EX {
        let mut size = usize::from(*data.get(*pos).ok_or(TRUNCATED)?) + 1;
        *pos += 1;
        if size == 256 {
            let b = data.get(*pos..*pos + 2).ok_or(TRUNCATED)?;
            size = usize::from(u16::from_be_bytes([b[0], b[1]])) + 1;
            *pos += 2;
        }
        *pos += size;
        // modExType (upper nibble, e.g. TimestampOffsetNano, ignored) and the next type.
        *kind = *data.get(*pos).ok_or(TRUNCATED)? & 0x0f;
        *pos += 1;
    }
    Ok(())
}

fn fourcc_at(data: &[u8], pos: usize) -> Result<[u8; 4], RtmpError> {
    data.get(pos..pos + 4)
        .and_then(|b| b.try_into().ok())
        .ok_or(RtmpError::InvalidFlv("truncated FourCC"))
}

/// An FLV audio tag body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioPacket {
    /// AAC sequence header: the AudioSpecificConfig.
    AacSequenceHeader(Bytes),
    /// One raw AAC frame (no ADTS header).
    AacRaw(Bytes),
    /// A legacy sound format this crate does not handle.
    Unsupported {
        /// The FLV sound format (upper four bits of the first byte).
        sound_format: u8,
    },
    /// Enhanced RTMP audio this crate does not turn into frames: another codec, or a packet
    /// without a frame (sequence end, multichannel config) of `mp4a`.
    Enhanced {
        /// The audio FourCC (`Opus`, `ac-3`, `ec-3`, `fLaC`, `.mp3`, `mp4a`); `None` for
        /// multitrack audio.
        fourcc: Option<[u8; 4]>,
        /// The audio packet type.
        packet_type: u8,
    },
}

impl AudioPacket {
    /// Parses an audio tag body. `data` is sliced, not copied.
    pub fn parse(data: &Bytes) -> Result<Self, RtmpError> {
        let b0 = *data
            .first()
            .ok_or(RtmpError::InvalidFlv("empty audio tag"))?;
        let sound_format = b0 >> 4;
        if sound_format == SOUND_FORMAT_EX_HEADER {
            return Self::parse_enhanced(b0, data);
        }
        if sound_format != SOUND_FORMAT_AAC {
            return Ok(Self::Unsupported { sound_format });
        }
        let packet_type = *data
            .get(1)
            .ok_or(RtmpError::InvalidFlv("truncated AAC tag"))?;
        let body = data.slice(2..);
        match packet_type {
            0 => Ok(Self::AacSequenceHeader(body)),
            1 => Ok(Self::AacRaw(body)),
            _ => Err(RtmpError::InvalidFlv("AAC packet type")),
        }
    }

    fn parse_enhanced(b0: u8, data: &Bytes) -> Result<Self, RtmpError> {
        let mut kind = b0 & 0x0f;
        let mut pos = 1;
        skip_mod_ex(data, &mut pos, &mut kind)?;
        if kind == packet_type::AUDIO_MULTITRACK {
            return Ok(Self::Enhanced {
                fourcc: None,
                packet_type: kind,
            });
        }
        let fourcc = fourcc_at(data, pos)?;
        let body = data.slice(pos + 4..);
        Ok(match (fourcc, kind) {
            (FOURCC_AAC, packet_type::SEQUENCE_START) => Self::AacSequenceHeader(body),
            (FOURCC_AAC, packet_type::CODED_FRAMES) => Self::AacRaw(body),
            _ => Self::Enhanced {
                fourcc: Some(fourcc),
                packet_type: kind,
            },
        })
    }

    /// Appends the tag body to `out` (AAC in the legacy layout). `Unsupported` and
    /// `Enhanced` cannot be written.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        // AAC: format 10, 44 kHz, 16-bit, stereo flags (fixed for AAC by the FLV spec).
        let (packet_type, body) = match self {
            Self::AacSequenceHeader(b) => (0u8, b),
            Self::AacRaw(b) => (1u8, b),
            Self::Unsupported { .. } | Self::Enhanced { .. } => {
                return Err(RtmpError::InvalidFlv("cannot write unsupported audio"));
            }
        };
        out.reserve(2 + body.len());
        out.push(0xaf);
        out.push(packet_type);
        out.extend_from_slice(body);
        Ok(())
    }

    /// The tag body as a new buffer.
    pub fn to_vec(&self) -> Result<Vec<u8>, RtmpError> {
        let mut out = Vec::new();
        self.write(&mut out)?;
        Ok(out)
    }
}

/// Video codec of a supported video packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264 / AVC.
    Avc,
    /// H.265 / HEVC.
    Hevc,
    /// AV1.
    Av1,
    /// VP9.
    Vp9,
}

impl VideoCodec {
    /// The enhanced RTMP FourCC.
    #[must_use]
    pub fn fourcc(self) -> [u8; 4] {
        match self {
            Self::Avc => FOURCC_AVC,
            Self::Hevc => FOURCC_HEVC,
            Self::Av1 => FOURCC_AV1,
            Self::Vp9 => FOURCC_VP9,
        }
    }

    /// The codec of an enhanced RTMP FourCC.
    #[must_use]
    pub fn from_fourcc(fourcc: [u8; 4]) -> Option<Self> {
        match fourcc {
            FOURCC_AVC => Some(Self::Avc),
            FOURCC_HEVC => Some(Self::Hevc),
            FOURCC_AV1 => Some(Self::Av1),
            FOURCC_VP9 => Some(Self::Vp9),
            _ => None,
        }
    }

    /// The FourCC as text (`hvc1`, `av01`, ...).
    #[must_use]
    pub fn fourcc_str(self) -> &'static str {
        match self {
            Self::Avc => "avc1",
            Self::Hevc => "hvc1",
            Self::Av1 => "av01",
            Self::Vp9 => "vp09",
        }
    }

    /// A readable name (`H.265`, `AV1`, ...).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Avc => "H.264",
            Self::Hevc => "H.265",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
        }
    }

    /// Whether CodedFrames of this codec carry a composition time (AVC and HEVC; AV1 and
    /// VP9 have no B-frame reordering at the container level).
    #[must_use]
    pub fn has_composition_time(self) -> bool {
        matches!(self, Self::Avc | Self::Hevc)
    }
}

/// FLV video frame type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFrameType {
    /// Key frame (seekable).
    Key,
    /// Inter frame.
    Inter,
    /// Disposable inter frame.
    DisposableInter,
    /// Generated key frame (server use).
    GeneratedKey,
    /// Video info / command frame.
    Command,
    /// Reserved value.
    Other(u8),
}

impl VideoFrameType {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Key,
            2 => Self::Inter,
            3 => Self::DisposableInter,
            4 => Self::GeneratedKey,
            5 => Self::Command,
            other => Self::Other(other),
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Key => 1,
            Self::Inter => 2,
            Self::DisposableInter => 3,
            Self::GeneratedKey => 4,
            Self::Command => 5,
            Self::Other(v) => v & 0x07,
        }
    }

    /// Whether this is a key frame.
    pub fn is_key(self) -> bool {
        matches!(self, Self::Key | Self::GeneratedKey)
    }
}

/// An FLV video tag body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoPacket {
    /// Decoder configuration: AVCDecoderConfigurationRecord, HEVCDecoderConfigurationRecord,
    /// AV1CodecConfigurationRecord or VPCodecConfigurationRecord.
    SequenceStart {
        /// Codec.
        codec: VideoCodec,
        /// The configuration record.
        config: Bytes,
    },
    /// MPEG2TSSequenceStart: the codec's MPEG-2 TS descriptor instead of a configuration
    /// record (defined for AV1: the AV1 video descriptor; the sequence header comes in-band).
    Mpeg2TsSequenceStart {
        /// Codec.
        codec: VideoCodec,
        /// The descriptor as sent.
        descriptor: Bytes,
    },
    /// Coded frames: length-prefixed NAL units (AVC/HEVC), the OBUs of one temporal unit
    /// (AV1) or a VP9 frame.
    CodedFrames {
        /// Codec.
        codec: VideoCodec,
        /// Frame type.
        frame_type: VideoFrameType,
        /// Composition time offset (PTS - DTS) in milliseconds; always 0 for codecs without
        /// one ([`VideoCodec::has_composition_time`]).
        composition_time_ms: i32,
        /// The frame data.
        data: Bytes,
    },
    /// End of sequence.
    SequenceEnd {
        /// Codec.
        codec: VideoCodec,
    },
    /// A codec, packet type or frame type this crate does not handle (metadata, command
    /// frames, multitrack, unknown FourCCs).
    Unsupported {
        /// Legacy codec id (lower four bits of the first byte) when not enhanced.
        codec_id: Option<u8>,
        /// FourCC when enhanced and present (command frames and multitrack have none here).
        fourcc: Option<[u8; 4]>,
        /// Enhanced packet type or legacy AVC packet type, when known.
        packet_type: Option<u8>,
    },
}

impl VideoPacket {
    /// Parses a video tag body. `data` is sliced, not copied.
    pub fn parse(data: &Bytes) -> Result<Self, RtmpError> {
        let b0 = *data
            .first()
            .ok_or(RtmpError::InvalidFlv("empty video tag"))?;
        if b0 & 0x80 != 0 {
            return Self::parse_enhanced(b0, data);
        }
        let frame_type = VideoFrameType::from_u8(b0 >> 4);
        let codec_id = b0 & 0x0f;
        if codec_id != CODEC_ID_AVC || frame_type == VideoFrameType::Command {
            return Ok(Self::Unsupported {
                codec_id: Some(codec_id),
                fourcc: None,
                packet_type: None,
            });
        }
        if data.len() < 5 {
            return Err(RtmpError::InvalidFlv("truncated AVC tag"));
        }
        let packet_type = data[1];
        let cts = si24(&data[2..5]);
        let body = data.slice(5..);
        Ok(match packet_type {
            0 => Self::SequenceStart {
                codec: VideoCodec::Avc,
                config: body,
            },
            1 => Self::CodedFrames {
                codec: VideoCodec::Avc,
                frame_type,
                composition_time_ms: cts,
                data: body,
            },
            2 => Self::SequenceEnd {
                codec: VideoCodec::Avc,
            },
            other => Self::Unsupported {
                codec_id: Some(codec_id),
                fourcc: None,
                packet_type: Some(other),
            },
        })
    }

    fn parse_enhanced(b0: u8, data: &Bytes) -> Result<Self, RtmpError> {
        use self::packet_type as pt;
        let frame_type = VideoFrameType::from_u8((b0 >> 4) & 0x07);
        let mut kind = b0 & 0x0f;
        let mut pos = 1;
        skip_mod_ex(data, &mut pos, &mut kind)?;
        // A command frame (other than metadata) carries a command byte, no FourCC; multitrack
        // carries several tracks: neither is handled.
        if (frame_type == VideoFrameType::Command && kind != 4) || kind == pt::VIDEO_MULTITRACK {
            return Ok(Self::Unsupported {
                codec_id: None,
                fourcc: None,
                packet_type: Some(kind),
            });
        }
        let fourcc = fourcc_at(data, pos)?;
        pos += 4;
        let unsupported = Self::Unsupported {
            codec_id: None,
            fourcc: Some(fourcc),
            packet_type: Some(kind),
        };
        let Some(codec) = VideoCodec::from_fourcc(fourcc) else {
            return Ok(unsupported);
        };
        Ok(match kind {
            pt::SEQUENCE_START => Self::SequenceStart {
                codec,
                config: data.slice(pos..),
            },
            pt::CODED_FRAMES if codec.has_composition_time() => {
                let cts = data
                    .get(pos..pos + 3)
                    .ok_or(RtmpError::InvalidFlv("truncated CodedFrames"))?;
                Self::CodedFrames {
                    codec,
                    frame_type,
                    composition_time_ms: si24(cts),
                    data: data.slice(pos + 3..),
                }
            }
            pt::CODED_FRAMES | pt::CODED_FRAMES_X => Self::CodedFrames {
                codec,
                frame_type,
                composition_time_ms: 0,
                data: data.slice(pos..),
            },
            pt::SEQUENCE_END => Self::SequenceEnd { codec },
            pt::MPEG2TS_SEQUENCE_START => Self::Mpeg2TsSequenceStart {
                codec,
                descriptor: data.slice(pos..),
            },
            // Metadata (4) and reserved values.
            _ => unsupported,
        })
    }

    /// Appends the tag body to `out`.
    ///
    /// AVC is written in the legacy layout unless `enhanced` is set; HEVC, AV1 and VP9 always
    /// use the enhanced layout. Enhanced AVC/HEVC coded frames with a zero composition time
    /// use CodedFramesX. A composition time on a codec without one, an MPEG2TSSequenceStart in
    /// the legacy layout and `Unsupported` cannot be written.
    pub fn write(&self, enhanced: bool, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        use self::packet_type as pt;
        // (codec, frame type, enhanced packet type, composition time, body)
        let (codec, frame_type, kind, cts, body): (VideoCodec, VideoFrameType, u8, i32, &[u8]) =
            match self {
                Self::SequenceStart { codec, config } => {
                    (*codec, VideoFrameType::Key, pt::SEQUENCE_START, 0, config)
                }
                Self::Mpeg2TsSequenceStart { codec, descriptor } => (
                    *codec,
                    VideoFrameType::Key,
                    pt::MPEG2TS_SEQUENCE_START,
                    0,
                    descriptor,
                ),
                Self::CodedFrames {
                    codec,
                    frame_type,
                    composition_time_ms,
                    data,
                } => (
                    *codec,
                    *frame_type,
                    pt::CODED_FRAMES,
                    *composition_time_ms,
                    data,
                ),
                Self::SequenceEnd { codec } => {
                    (*codec, VideoFrameType::Key, pt::SEQUENCE_END, 0, &[])
                }
                Self::Unsupported { .. } => {
                    return Err(RtmpError::InvalidFlv("cannot write unsupported video"));
                }
            };
        if cts != 0 && !codec.has_composition_time() {
            return Err(RtmpError::InvalidFlv("this codec has no composition time"));
        }
        let cts_bytes = si24_bytes(cts)?;
        out.reserve(8 + body.len());
        if codec == VideoCodec::Avc && !enhanced {
            if kind == pt::MPEG2TS_SEQUENCE_START {
                return Err(RtmpError::InvalidFlv(
                    "legacy AVC has no MPEG2TSSequenceStart",
                ));
            }
            out.push((frame_type.to_u8() << 4) | CODEC_ID_AVC);
            out.push(kind);
            out.extend_from_slice(&cts_bytes);
            out.extend_from_slice(body);
            return Ok(());
        }
        let with_cts = kind == pt::CODED_FRAMES && codec.has_composition_time();
        let kind = if with_cts && cts == 0 {
            pt::CODED_FRAMES_X
        } else {
            kind
        };
        out.push(0x80 | (frame_type.to_u8() << 4) | kind);
        out.extend_from_slice(&codec.fourcc());
        if with_cts && kind == pt::CODED_FRAMES {
            out.extend_from_slice(&cts_bytes);
        }
        out.extend_from_slice(body);
        Ok(())
    }

    /// The tag body as a new buffer (see [`write`](Self::write)).
    pub fn to_vec(&self, enhanced: bool) -> Result<Vec<u8>, RtmpError> {
        let mut out = Vec::new();
        self.write(enhanced, &mut out)?;
        Ok(out)
    }
}

fn si24(b: &[u8]) -> i32 {
    let v = (i32::from(b[0]) << 16) | (i32::from(b[1]) << 8) | i32::from(b[2]);
    // Sign-extend from 24 bits.
    (v << 8) >> 8
}

fn si24_bytes(v: i32) -> Result<[u8; 3], RtmpError> {
    if !(-0x80_0000..0x80_0000).contains(&v) {
        return Err(RtmpError::InvalidFlv("composition time out of range"));
    }
    let b = v.to_be_bytes();
    Ok([b[1], b[2], b[3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn b(v: &[u8]) -> Bytes {
        Bytes::copy_from_slice(v)
    }

    #[test]
    fn aac_packets() {
        let seq = AudioPacket::parse(&b(&[0xaf, 0x00, 0x12, 0x10])).expect("parse");
        assert_eq!(seq, AudioPacket::AacSequenceHeader(b(&[0x12, 0x10])));
        let raw = AudioPacket::parse(&b(&[0xaf, 0x01, 1, 2, 3])).expect("parse");
        assert_eq!(raw, AudioPacket::AacRaw(b(&[1, 2, 3])));
        assert_eq!(seq.to_vec().expect("write"), vec![0xaf, 0x00, 0x12, 0x10]);
        assert_eq!(
            AudioPacket::parse(&b(&[0x2f, 0xff])).expect("parse"),
            AudioPacket::Unsupported { sound_format: 2 }
        );
        assert!(AudioPacket::parse(&b(&[])).is_err());
        assert!(AudioPacket::parse(&b(&[0xaf])).is_err());
    }

    #[test]
    fn legacy_avc_packets() {
        let seq = VideoPacket::parse(&b(&[0x17, 0, 0, 0, 0, 1, 0x64])).expect("parse");
        assert_eq!(
            seq,
            VideoPacket::SequenceStart {
                codec: VideoCodec::Avc,
                config: b(&[1, 0x64])
            }
        );
        let nalu =
            VideoPacket::parse(&b(&[0x27, 1, 0xff, 0xff, 0xd8, 0, 0, 0, 1, 0x41])).expect("parse");
        assert_eq!(
            nalu,
            VideoPacket::CodedFrames {
                codec: VideoCodec::Avc,
                frame_type: VideoFrameType::Inter,
                composition_time_ms: -40,
                data: b(&[0, 0, 0, 1, 0x41])
            }
        );
        assert_eq!(
            VideoPacket::parse(&b(&[0x17, 2, 0, 0, 0])).expect("parse"),
            VideoPacket::SequenceEnd {
                codec: VideoCodec::Avc
            }
        );
        assert_eq!(
            nalu.to_vec(false).expect("write"),
            vec![0x27, 1, 0xff, 0xff, 0xd8, 0, 0, 0, 1, 0x41]
        );
        assert!(matches!(
            VideoPacket::parse(&b(&[0x12, 0])).expect("parse"),
            VideoPacket::Unsupported {
                codec_id: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn enhanced_hevc_packets() {
        let mut seq = vec![0x90];
        seq.extend_from_slice(b"hvc1");
        seq.extend_from_slice(&[1, 2, 3]);
        assert_eq!(
            VideoPacket::parse(&b(&seq)).expect("parse"),
            VideoPacket::SequenceStart {
                codec: VideoCodec::Hevc,
                config: b(&[1, 2, 3])
            }
        );
        let mut coded = vec![0x91];
        coded.extend_from_slice(b"hvc1");
        coded.extend_from_slice(&[0, 0, 80, 9, 9]);
        let p = VideoPacket::parse(&b(&coded)).expect("parse");
        assert_eq!(
            p,
            VideoPacket::CodedFrames {
                codec: VideoCodec::Hevc,
                frame_type: VideoFrameType::Key,
                composition_time_ms: 80,
                data: b(&[9, 9])
            }
        );
        assert_eq!(p.to_vec(true).expect("write"), coded);
        let mut x = vec![0xa3];
        x.extend_from_slice(b"hvc1");
        x.push(7);
        assert_eq!(
            VideoPacket::parse(&b(&x)).expect("parse"),
            VideoPacket::CodedFrames {
                codec: VideoCodec::Hevc,
                frame_type: VideoFrameType::Inter,
                composition_time_ms: 0,
                data: b(&[7])
            }
        );
        let mut end = vec![0x92];
        end.extend_from_slice(b"hvc1");
        assert_eq!(
            VideoPacket::parse(&b(&end)).expect("parse"),
            VideoPacket::SequenceEnd {
                codec: VideoCodec::Hevc
            }
        );
        let mut vvc = vec![0x90];
        vvc.extend_from_slice(b"vvc1");
        assert!(matches!(
            VideoPacket::parse(&b(&vvc)).expect("parse"),
            VideoPacket::Unsupported {
                fourcc: Some(f),
                ..
            } if &f == b"vvc1"
        ));
    }

    /// Tag bodies as ffmpeg 9 writes them for libsvtav1 (`-f flv`): the sequence start with
    /// `av1C`, then CodedFrames without a composition time.
    #[test]
    fn enhanced_av1_packets_as_ffmpeg_sends_them() {
        let seq = hex("906176303181000c000a0b020000051da7ec805f0008");
        assert_eq!(
            VideoPacket::parse(&b(&seq)).expect("parse"),
            VideoPacket::SequenceStart {
                codec: VideoCodec::Av1,
                config: b(&seq[5..])
            }
        );
        assert_eq!(
            VideoPacket::SequenceStart {
                codec: VideoCodec::Av1,
                config: b(&seq[5..])
            }
            .to_vec(false)
            .expect("write"),
            seq
        );
        let key = hex("916176303112000a0b");
        let p = VideoPacket::parse(&b(&key)).expect("parse");
        assert_eq!(
            p,
            VideoPacket::CodedFrames {
                codec: VideoCodec::Av1,
                frame_type: VideoFrameType::Key,
                composition_time_ms: 0,
                data: b(&[0x12, 0x00, 0x0a, 0x0b])
            }
        );
        // AV1 frames are always CodedFrames (1), never with a composition time.
        assert_eq!(p.to_vec(true).expect("write"), key);
        let inter = hex("a16176303112001a01e8");
        assert!(matches!(
            VideoPacket::parse(&b(&inter)).expect("parse"),
            VideoPacket::CodedFrames {
                codec: VideoCodec::Av1,
                frame_type: VideoFrameType::Inter,
                ..
            }
        ));
        // Metadata (frame type command, packet type 4) is not a frame.
        let meta = hex("d461763031020009");
        assert!(matches!(
            VideoPacket::parse(&b(&meta)).expect("parse"),
            VideoPacket::Unsupported { fourcc: Some(f), packet_type: Some(4), .. } if &f == b"av01"
        ));
        // A composition time cannot be written for AV1.
        assert!(
            VideoPacket::CodedFrames {
                codec: VideoCodec::Av1,
                frame_type: VideoFrameType::Inter,
                composition_time_ms: 40,
                data: b(&[1]),
            }
            .to_vec(true)
            .is_err()
        );
    }

    #[test]
    fn mpeg2ts_sequence_start_vp9_and_command_frames() {
        let mut ts = vec![0x95];
        ts.extend_from_slice(b"av01");
        ts.extend_from_slice(&[0x81, 0, 0x0c, 0xc0]);
        let p = VideoPacket::parse(&b(&ts)).expect("parse");
        assert_eq!(
            p,
            VideoPacket::Mpeg2TsSequenceStart {
                codec: VideoCodec::Av1,
                descriptor: b(&[0x81, 0, 0x0c, 0xc0])
            }
        );
        assert_eq!(p.to_vec(true).expect("write"), ts);
        let mut vp9 = vec![0x91];
        vp9.extend_from_slice(b"vp09");
        vp9.extend_from_slice(&[0x82, 0x49]);
        assert_eq!(
            VideoPacket::parse(&b(&vp9)).expect("parse"),
            VideoPacket::CodedFrames {
                codec: VideoCodec::Vp9,
                frame_type: VideoFrameType::Key,
                composition_time_ms: 0,
                data: b(&[0x82, 0x49])
            }
        );
        // An enhanced command frame carries a command byte, not a FourCC.
        assert_eq!(
            VideoPacket::parse(&b(&[0xd1, 0x00])).expect("parse"),
            VideoPacket::Unsupported {
                codec_id: None,
                fourcc: None,
                packet_type: Some(1)
            }
        );
        assert!(
            VideoPacket::Mpeg2TsSequenceStart {
                codec: VideoCodec::Avc,
                descriptor: b(&[1]),
            }
            .to_vec(false)
            .is_err()
        );
        assert!(VideoPacket::parse(&b(&[0x91, b'a', b'v'])).is_err());
    }

    #[test]
    fn mod_ex_prefixes_are_skipped() {
        // ModEx (7) with 3 bytes of TimestampOffsetNano, then CodedFrames of HEVC.
        let mut v = vec![0x97, 0x02, 0, 0, 5, 0x01];
        v.extend_from_slice(b"hvc1");
        v.extend_from_slice(&[0, 0, 40, 9]);
        assert_eq!(
            VideoPacket::parse(&b(&v)).expect("parse"),
            VideoPacket::CodedFrames {
                codec: VideoCodec::Hevc,
                frame_type: VideoFrameType::Key,
                composition_time_ms: 40,
                data: b(&[9])
            }
        );
        // A 16-bit ModEx size (UI8 255, then UI16).
        let mut long = vec![0x97, 0xff, 0x00, 0x01];
        long.extend_from_slice(&[0xaa; 2]);
        long.push(0x00);
        long.extend_from_slice(b"av01");
        long.extend_from_slice(&[0x81, 0, 0, 0]);
        assert!(matches!(
            VideoPacket::parse(&b(&long)).expect("parse"),
            VideoPacket::SequenceStart {
                codec: VideoCodec::Av1,
                ..
            }
        ));
        assert!(VideoPacket::parse(&b(&[0x97, 0x05, 0])).is_err());
        // Audio: ModEx, then a CodedFrames of `mp4a`.
        let mut a = vec![0x97, 0x02, 0, 0, 5, 0x01];
        a.extend_from_slice(b"mp4a");
        a.push(0x21);
        assert_eq!(
            AudioPacket::parse(&b(&a)).expect("parse"),
            AudioPacket::AacRaw(b(&[0x21]))
        );
    }

    #[test]
    fn enhanced_audio_packets() {
        let mut seq = vec![0x90];
        seq.extend_from_slice(b"mp4a");
        seq.extend_from_slice(&[0x12, 0x10]);
        assert_eq!(
            AudioPacket::parse(&b(&seq)).expect("parse"),
            AudioPacket::AacSequenceHeader(b(&[0x12, 0x10]))
        );
        let mut opus = vec![0x91];
        opus.extend_from_slice(b"Opus");
        opus.push(1);
        assert_eq!(
            AudioPacket::parse(&b(&opus)).expect("parse"),
            AudioPacket::Enhanced {
                fourcc: Some(*b"Opus"),
                packet_type: 1
            }
        );
        assert_eq!(
            AudioPacket::parse(&b(&[0x95, 0x00])).expect("parse"),
            AudioPacket::Enhanced {
                fourcc: None,
                packet_type: 5
            }
        );
        assert!(AudioPacket::parse(&b(&[0x91, b'O'])).is_err());
        assert!(
            AudioPacket::Enhanced {
                fourcc: Some(*b"Opus"),
                packet_type: 1
            }
            .to_vec()
            .is_err()
        );
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    #[test]
    fn enhanced_avc_round_trips() {
        let p = VideoPacket::CodedFrames {
            codec: VideoCodec::Avc,
            frame_type: VideoFrameType::Key,
            composition_time_ms: 0,
            data: b(&[0, 0, 0, 1, 0x65]),
        };
        let bytes = p.to_vec(true).expect("write");
        assert_eq!(&bytes[1..5], b"avc1");
        assert_eq!(VideoPacket::parse(&Bytes::from(bytes)).expect("parse"), p);
    }

    fn arb_video() -> impl Strategy<Value = VideoPacket> {
        let codec = prop_oneof![
            Just(VideoCodec::Avc),
            Just(VideoCodec::Hevc),
            Just(VideoCodec::Av1),
            Just(VideoCodec::Vp9)
        ];
        let frame = prop_oneof![
            Just(VideoFrameType::Key),
            Just(VideoFrameType::Inter),
            Just(VideoFrameType::DisposableInter),
        ];
        let data = prop::collection::vec(any::<u8>(), 0..64).prop_map(Bytes::from);
        prop_oneof![
            (codec.clone(), data.clone())
                .prop_map(|(codec, config)| VideoPacket::SequenceStart { codec, config }),
            (codec.clone(), frame, -0x80_0000i32..0x80_0000, data.clone()).prop_map(
                |(codec, frame_type, cts, data)| VideoPacket::CodedFrames {
                    codec,
                    frame_type,
                    composition_time_ms: if codec.has_composition_time() { cts } else { 0 },
                    data
                }
            ),
            data.prop_map(|descriptor| VideoPacket::Mpeg2TsSequenceStart {
                codec: VideoCodec::Av1,
                descriptor
            }),
            codec.prop_map(|codec| VideoPacket::SequenceEnd { codec }),
        ]
    }

    proptest! {
        #[test]
        fn video_round_trips(p in arb_video(), enhanced in any::<bool>()) {
            let bytes = p.to_vec(enhanced).expect("write");
            prop_assert_eq!(VideoPacket::parse(&Bytes::from(bytes)).expect("parse"), p);
        }

        #[test]
        fn audio_round_trips(raw in any::<bool>(), data in prop::collection::vec(any::<u8>(), 0..64)) {
            let p = if raw {
                AudioPacket::AacRaw(Bytes::from(data))
            } else {
                AudioPacket::AacSequenceHeader(Bytes::from(data))
            };
            let bytes = p.to_vec().expect("write");
            prop_assert_eq!(AudioPacket::parse(&Bytes::from(bytes)).expect("parse"), p);
        }

        #[test]
        fn random_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
            let data = Bytes::from(bytes);
            let _ = AudioPacket::parse(&data);
            let _ = VideoPacket::parse(&data);
        }
    }
}
