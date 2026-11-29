//! FLV audio and video tag bodies as carried in RTMP audio (8) and video (9) messages.
//!
//! Audio: AAC (sound format 10) sequence headers and raw frames. Video: legacy AVC (codec id 7)
//! and enhanced RTMP (`ExVideoTagHeader`) with FourCC `hvc1` or `avc1`, packet types
//! SequenceStart, CodedFrames, CodedFramesX and SequenceEnd. Everything else parses to an
//! `Unsupported` value so callers can report and ignore it.

use bytes::Bytes;

use crate::error::RtmpError;

const SOUND_FORMAT_AAC: u8 = 10;
const CODEC_ID_AVC: u8 = 7;
const FOURCC_AVC: [u8; 4] = *b"avc1";
const FOURCC_HEVC: [u8; 4] = *b"hvc1";

/// An FLV audio tag body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioPacket {
    /// AAC sequence header: the AudioSpecificConfig.
    AacSequenceHeader(Bytes),
    /// One raw AAC frame (no ADTS header).
    AacRaw(Bytes),
    /// A sound format this crate does not handle.
    Unsupported {
        /// The FLV sound format (upper four bits of the first byte).
        sound_format: u8,
    },
}

impl AudioPacket {
    /// Parses an audio tag body. `data` is sliced, not copied.
    pub fn parse(data: &Bytes) -> Result<Self, RtmpError> {
        let b0 = *data
            .first()
            .ok_or(RtmpError::InvalidFlv("empty audio tag"))?;
        let sound_format = b0 >> 4;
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

    /// Appends the tag body to `out`. `Unsupported` cannot be written.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        // AAC: format 10, 44 kHz, 16-bit, stereo flags (fixed for AAC by the FLV spec).
        let (packet_type, body) = match self {
            Self::AacSequenceHeader(b) => (0u8, b),
            Self::AacRaw(b) => (1u8, b),
            Self::Unsupported { .. } => {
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
    /// Decoder configuration: AVCDecoderConfigurationRecord or HEVCDecoderConfigurationRecord.
    SequenceStart {
        /// Codec.
        codec: VideoCodec,
        /// The configuration record.
        config: Bytes,
    },
    /// Coded frames: length-prefixed NAL units (AVCC/HVCC layout).
    CodedFrames {
        /// Codec.
        codec: VideoCodec,
        /// Frame type.
        frame_type: VideoFrameType,
        /// Composition time offset (PTS - DTS) in milliseconds.
        composition_time_ms: i32,
        /// NAL units, each prefixed with its length.
        data: Bytes,
    },
    /// End of sequence.
    SequenceEnd {
        /// Codec.
        codec: VideoCodec,
    },
    /// A codec, packet type or frame type this crate does not handle.
    Unsupported {
        /// Legacy codec id (lower four bits of the first byte) when not enhanced.
        codec_id: Option<u8>,
        /// FourCC when enhanced.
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
        let frame_type = VideoFrameType::from_u8((b0 >> 4) & 0x07);
        let packet_type = b0 & 0x0f;
        if data.len() < 5 {
            return Err(RtmpError::InvalidFlv("truncated enhanced video tag"));
        }
        let fourcc = [data[1], data[2], data[3], data[4]];
        let unsupported = Self::Unsupported {
            codec_id: None,
            fourcc: Some(fourcc),
            packet_type: Some(packet_type),
        };
        let codec = match fourcc {
            FOURCC_AVC => VideoCodec::Avc,
            FOURCC_HEVC => VideoCodec::Hevc,
            _ => return Ok(unsupported),
        };
        // Packet type 4 (metadata), 5 (MPEG-2 TS sequence start), 6 (multitrack) and 7 (ModEx)
        // are not handled. A command frame carries no video payload.
        if frame_type == VideoFrameType::Command {
            return Ok(unsupported);
        }
        Ok(match packet_type {
            0 => Self::SequenceStart {
                codec,
                config: data.slice(5..),
            },
            1 => {
                if data.len() < 8 {
                    return Err(RtmpError::InvalidFlv("truncated CodedFrames"));
                }
                Self::CodedFrames {
                    codec,
                    frame_type,
                    composition_time_ms: si24(&data[5..8]),
                    data: data.slice(8..),
                }
            }
            2 => Self::SequenceEnd { codec },
            3 => Self::CodedFrames {
                codec,
                frame_type,
                composition_time_ms: 0,
                data: data.slice(5..),
            },
            _ => unsupported,
        })
    }

    /// Appends the tag body to `out`.
    ///
    /// AVC is written in the legacy layout unless `enhanced` is set; HEVC always uses the
    /// enhanced layout. Enhanced coded frames with a zero composition time use CodedFramesX.
    /// `Unsupported` cannot be written.
    pub fn write(&self, enhanced: bool, out: &mut Vec<u8>) -> Result<(), RtmpError> {
        // (codec, frame type, packet kind 0=start 1=frames 2=end, composition time, body)
        let (codec, frame_type, kind, cts, body): (VideoCodec, VideoFrameType, u8, i32, &[u8]) =
            match self {
                Self::SequenceStart { codec, config } => {
                    (*codec, VideoFrameType::Key, 0, 0, config)
                }
                Self::CodedFrames {
                    codec,
                    frame_type,
                    composition_time_ms,
                    data,
                } => (*codec, *frame_type, 1, *composition_time_ms, data),
                Self::SequenceEnd { codec } => (*codec, VideoFrameType::Key, 2, 0, &[]),
                Self::Unsupported { .. } => {
                    return Err(RtmpError::InvalidFlv("cannot write unsupported video"));
                }
            };
        let cts_bytes = si24_bytes(cts)?;
        out.reserve(8 + body.len());
        if codec == VideoCodec::Avc && !enhanced {
            out.push((frame_type.to_u8() << 4) | CODEC_ID_AVC);
            out.push(kind);
            out.extend_from_slice(&cts_bytes);
            out.extend_from_slice(body);
            return Ok(());
        }
        let fourcc = match codec {
            VideoCodec::Avc => FOURCC_AVC,
            VideoCodec::Hevc => FOURCC_HEVC,
        };
        // Enhanced packet types: 0 SequenceStart, 1 CodedFrames, 2 SequenceEnd, 3 CodedFramesX.
        let packet_type = if kind == 1 && cts == 0 { 3 } else { kind };
        out.push(0x80 | (frame_type.to_u8() << 4) | packet_type);
        out.extend_from_slice(&fourcc);
        if packet_type == 1 {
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
        let mut av1 = vec![0x90];
        av1.extend_from_slice(b"av01");
        assert!(matches!(
            VideoPacket::parse(&b(&av1)).expect("parse"),
            VideoPacket::Unsupported {
                fourcc: Some(f),
                ..
            } if &f == b"av01"
        ));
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
        let codec = prop_oneof![Just(VideoCodec::Avc), Just(VideoCodec::Hevc)];
        let frame = prop_oneof![
            Just(VideoFrameType::Key),
            Just(VideoFrameType::Inter),
            Just(VideoFrameType::DisposableInter),
        ];
        let data = prop::collection::vec(any::<u8>(), 0..64).prop_map(Bytes::from);
        prop_oneof![
            (codec.clone(), data.clone())
                .prop_map(|(codec, config)| VideoPacket::SequenceStart { codec, config }),
            (codec.clone(), frame, -0x80_0000i32..0x80_0000, data).prop_map(
                |(codec, frame_type, composition_time_ms, data)| VideoPacket::CodedFrames {
                    codec,
                    frame_type,
                    composition_time_ms,
                    data
                }
            ),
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
