//! Program map table (PMT), `table_id` 0x02, plus elementary stream classification.

use crate::descriptor::{Descriptor, KnownDescriptor, Language, tag};
use crate::psi::{PsiError, TABLE_ID_PMT};
use crate::section::{LongSection, MAX_PSI_SECTION_LENGTH};

/// Well-known `stream_type` values.
pub mod stream_type {
    /// ISO/IEC 11172-2 (MPEG-1) video.
    pub const MPEG1_VIDEO: u8 = 0x01;
    /// ISO/IEC 13818-2 (MPEG-2) video.
    pub const MPEG2_VIDEO: u8 = 0x02;
    /// ISO/IEC 11172-3 (MPEG-1) audio.
    pub const MPEG1_AUDIO: u8 = 0x03;
    /// ISO/IEC 13818-3 (MPEG-2) audio.
    pub const MPEG2_AUDIO: u8 = 0x04;
    /// Private sections.
    pub const PRIVATE_SECTIONS: u8 = 0x05;
    /// PES packets with private data (DVB AC-3, subtitles, teletext, ...).
    pub const PRIVATE_PES: u8 = 0x06;
    /// AAC with ADTS transport syntax.
    pub const AAC_ADTS: u8 = 0x0F;
    /// MPEG-4 part 2 video.
    pub const MPEG4_VIDEO: u8 = 0x10;
    /// AAC with LATM transport syntax.
    pub const AAC_LATM: u8 = 0x11;
    /// H.264 / AVC video.
    pub const H264: u8 = 0x1B;
    /// H.265 / HEVC video.
    pub const HEVC: u8 = 0x24;
    /// ATSC AC-3 audio.
    pub const ATSC_AC3: u8 = 0x81;
    /// ATSC E-AC-3 audio.
    pub const ATSC_EAC3: u8 = 0x87;
}

/// Broad role of an elementary stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    /// Video.
    Video,
    /// Audio.
    Audio,
    /// DVB subtitles.
    Subtitle,
    /// Teletext (possibly carrying subtitles).
    Teletext,
    /// Anything else (private data, metadata, unknown).
    Data,
}

/// Codec of an elementary stream as far as the PMT tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// MPEG-1 video.
    Mpeg1Video,
    /// MPEG-2 video.
    Mpeg2Video,
    /// MPEG-4 part 2 video.
    Mpeg4Video,
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
    /// MPEG-1 audio (layer 1/2/3).
    Mpeg1Audio,
    /// MPEG-2 audio.
    Mpeg2Audio,
    /// AAC in ADTS.
    AacAdts,
    /// AAC in LATM.
    AacLatm,
    /// AC-3.
    Ac3,
    /// E-AC-3.
    Eac3,
    /// DTS.
    Dts,
    /// Opus ("Opus in MPEG-TS": private PES with the `Opus` registration descriptor).
    Opus,
    /// DVB subtitles.
    DvbSubtitle,
    /// Teletext.
    Teletext,
    /// Not recognised; carries the `stream_type`.
    Other(u8),
}

impl Codec {
    /// The broad role of this codec.
    #[must_use]
    pub fn kind(self) -> StreamKind {
        match self {
            Self::Mpeg1Video | Self::Mpeg2Video | Self::Mpeg4Video | Self::H264 | Self::Hevc => {
                StreamKind::Video
            }
            Self::Mpeg1Audio
            | Self::Mpeg2Audio
            | Self::AacAdts
            | Self::AacLatm
            | Self::Ac3
            | Self::Eac3
            | Self::Opus
            | Self::Dts => StreamKind::Audio,
            Self::DvbSubtitle => StreamKind::Subtitle,
            Self::Teletext => StreamKind::Teletext,
            Self::Other(_) => StreamKind::Data,
        }
    }

    /// Classifies a stream from its `stream_type` and ES descriptors.
    ///
    /// Private PES streams (0x06) are identified by their DVB descriptors (AC-3, E-AC-3, DTS,
    /// AAC, subtitling, teletext) or a registration descriptor.
    #[must_use]
    pub fn classify(stype: u8, descriptors: &[Descriptor]) -> Self {
        use self::stream_type as st;
        match stype {
            st::MPEG1_VIDEO => Self::Mpeg1Video,
            st::MPEG2_VIDEO => Self::Mpeg2Video,
            st::MPEG4_VIDEO => Self::Mpeg4Video,
            st::H264 => Self::H264,
            st::HEVC => Self::Hevc,
            st::MPEG1_AUDIO => Self::Mpeg1Audio,
            st::MPEG2_AUDIO => Self::Mpeg2Audio,
            st::AAC_ADTS => Self::AacAdts,
            st::AAC_LATM => Self::AacLatm,
            st::ATSC_AC3 => Self::Ac3,
            st::ATSC_EAC3 => Self::Eac3,
            st::PRIVATE_PES => Self::classify_private(descriptors),
            other => Self::Other(other),
        }
    }

    fn classify_private(descriptors: &[Descriptor]) -> Self {
        for d in descriptors {
            match d.tag {
                tag::AC3 => return Self::Ac3,
                tag::EAC3 => return Self::Eac3,
                tag::DTS => return Self::Dts,
                tag::AAC => return Self::AacAdts,
                tag::SUBTITLING => return Self::DvbSubtitle,
                tag::TELETEXT | tag::VBI_TELETEXT => return Self::Teletext,
                _ => {}
            }
        }
        for d in descriptors {
            if d.tag == tag::REGISTRATION {
                match d.data.get(..4) {
                    Some(b"AC-3") => return Self::Ac3,
                    Some(b"EAC3") => return Self::Eac3,
                    Some(b"Opus") => return Self::Opus,
                    Some(b"DTS1" | b"DTS2" | b"DTS3") => return Self::Dts,
                    Some(b"HEVC") => return Self::Hevc,
                    _ => {}
                }
            }
        }
        Self::Other(stream_type::PRIVATE_PES)
    }
}

/// One elementary stream entry of a PMT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmtStream {
    /// `stream_type`.
    pub stream_type: u8,
    /// `elementary_PID`.
    pub pid: u16,
    /// ES info descriptors, raw.
    pub descriptors: Vec<Descriptor>,
}

impl PmtStream {
    /// The codec, derived from the stream type and descriptors.
    #[must_use]
    pub fn codec(&self) -> Codec {
        Codec::classify(self.stream_type, &self.descriptors)
    }

    /// Whether this is AV1 as the AOM specification "Carriage of AV1 in MPEG-2 TS" defines it:
    /// private PES (0x06) with the `AV01` registration descriptor. [`Codec`] does not name
    /// AV1: such a stream classifies as `Codec::Other(0x06)`.
    #[must_use]
    pub fn is_av1(&self) -> bool {
        self.stream_type == stream_type::PRIVATE_PES
            && self.descriptors.iter().any(|d| {
                d.tag == tag::REGISTRATION && d.data.get(..4) == Some(&crate::av1::REGISTRATION[..])
            })
    }

    /// The broad role of the stream.
    #[must_use]
    pub fn kind(&self) -> StreamKind {
        self.codec().kind()
    }

    /// The first language found in an ISO 639, subtitling or teletext descriptor.
    #[must_use]
    pub fn language(&self) -> Option<Language> {
        self.descriptors.iter().find_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::Iso639(e))) => e.first().map(|e| e.language),
            Ok(Some(KnownDescriptor::Subtitling(e))) => e.first().map(|e| e.language),
            Ok(Some(KnownDescriptor::Teletext(e))) => e.first().map(|e| e.language),
            _ => None,
        })
    }
}

/// One section of a program map table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pmt {
    /// `program_number`.
    pub program_number: u16,
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number` (always 0 for a conforming PMT, kept for byte-exact roundtrips).
    pub section_number: u8,
    /// `last_section_number` (always 0 for a conforming PMT).
    pub last_section_number: u8,
    /// `PCR_PID` (`0x1FFF` if the program has no PCR).
    pub pcr_pid: u16,
    /// Program info descriptors, raw.
    pub program_descriptors: Vec<Descriptor>,
    /// Elementary streams in wire order.
    pub streams: Vec<PmtStream>,
}

/// Reads a 12-bit length that follows 4 reserved bits.
fn len12(hi: u8, lo: u8) -> usize {
    (usize::from(hi & 0x0F) << 8) | usize::from(lo)
}

impl Pmt {
    /// Parses one complete PMT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let s = LongSection::parse(section)?;
        if s.table_id != TABLE_ID_PMT {
            return Err(PsiError::UnexpectedTableId(s.table_id));
        }
        let (head, rest) = s.body.split_at_checked(4).ok_or(PsiError::Truncated)?;
        let [p0, p1, l0, l1] = <[u8; 4]>::try_from(head).map_err(|_| PsiError::Truncated)?;
        let (info, mut es) = rest
            .split_at_checked(len12(l0, l1))
            .ok_or(PsiError::Truncated)?;
        let program_descriptors = Descriptor::parse_loop(info)?;

        let mut streams = Vec::new();
        while !es.is_empty() {
            let (hdr, rest) = es.split_at_checked(5).ok_or(PsiError::Truncated)?;
            let [stream_type, a, b, c, d] =
                <[u8; 5]>::try_from(hdr).map_err(|_| PsiError::Truncated)?;
            let (info, rest) = rest
                .split_at_checked(len12(c, d))
                .ok_or(PsiError::Truncated)?;
            streams.push(PmtStream {
                stream_type,
                pid: u16::from_be_bytes([a & 0x1F, b]),
                descriptors: Descriptor::parse_loop(info)?,
            });
            es = rest;
        }

        Ok(Self {
            program_number: s.table_id_extension,
            version: s.version,
            current_next: s.current_next,
            section_number: s.section_number,
            last_section_number: s.last_section_number,
            pcr_pid: u16::from_be_bytes([p0 & 0x1F, p1]),
            program_descriptors,
            streams,
        })
    }

    /// Appends the serialized section (with CRC) to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let mut body = Vec::with_capacity(64);
        body.extend_from_slice(&(0xE000 | (self.pcr_pid & 0x1FFF)).to_be_bytes());
        let info_len = Descriptor::loop_len(&self.program_descriptors);
        let info_len16 = u16::try_from(info_len)
            .ok()
            .filter(|&l| l <= 0x03FF)
            .ok_or(PsiError::TooLong(info_len))?;
        body.extend_from_slice(&(0xF000 | info_len16).to_be_bytes());
        Descriptor::write_loop(&self.program_descriptors, &mut body)?;
        for s in &self.streams {
            let es_len = Descriptor::loop_len(&s.descriptors);
            let es_len16 = u16::try_from(es_len)
                .ok()
                .filter(|&l| l <= 0x03FF)
                .ok_or(PsiError::TooLong(es_len))?;
            body.push(s.stream_type);
            body.extend_from_slice(&(0xE000 | (s.pid & 0x1FFF)).to_be_bytes());
            body.extend_from_slice(&(0xF000 | es_len16).to_be_bytes());
            Descriptor::write_loop(&s.descriptors, &mut body)?;
        }
        LongSection {
            table_id: TABLE_ID_PMT,
            private_indicator: false,
            table_id_extension: self.program_number,
            version: self.version,
            current_next: self.current_next,
            section_number: self.section_number,
            last_section_number: self.last_section_number,
            body: &body,
        }
        .write(MAX_PSI_SECTION_LENGTH, out)
    }

    /// Serializes into a new buffer.
    pub fn to_section(&self) -> Result<Vec<u8>, PsiError> {
        let mut out = Vec::new();
        self.serialize(&mut out)?;
        Ok(out)
    }

    /// The elementary stream on `pid`, if any.
    #[must_use]
    pub fn stream(&self, pid: u16) -> Option<&PmtStream> {
        self.streams.iter().find(|s| s.pid == pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Pmt {
        Pmt {
            program_number: 0x0102,
            version: 4,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x0210,
            program_descriptors: vec![Descriptor {
                tag: tag::CA,
                data: vec![0x06, 0x04, 0xE1, 0x23],
            }],
            streams: vec![
                PmtStream {
                    stream_type: stream_type::H264,
                    pid: 0x0210,
                    descriptors: vec![],
                },
                PmtStream {
                    stream_type: stream_type::PRIVATE_PES,
                    pid: 0x0211,
                    descriptors: vec![
                        Descriptor {
                            tag: tag::AC3,
                            data: vec![0x00],
                        },
                        Descriptor {
                            tag: tag::ISO_639_LANGUAGE,
                            data: b"nld\x00".to_vec(),
                        },
                    ],
                },
                PmtStream {
                    stream_type: stream_type::PRIVATE_PES,
                    pid: 0x0212,
                    descriptors: vec![Descriptor {
                        tag: tag::SUBTITLING,
                        data: vec![b'n', b'l', b'd', 0x10, 0, 1, 0, 1],
                    }],
                },
            ],
        }
    }

    #[test]
    fn roundtrip() {
        let pmt = sample();
        let bytes = pmt.to_section().expect("serialize");
        let parsed = Pmt::parse(&bytes).expect("parse");
        assert_eq!(parsed, pmt);
        assert_eq!(parsed.to_section().expect("serialize"), bytes);
        assert_eq!(
            parsed.stream(0x0211).map(PmtStream::codec),
            Some(Codec::Ac3)
        );
    }

    #[test]
    fn classification() {
        let pmt = sample();
        let kinds: Vec<_> = pmt.streams.iter().map(PmtStream::kind).collect();
        assert_eq!(
            kinds,
            vec![StreamKind::Video, StreamKind::Audio, StreamKind::Subtitle]
        );
        assert_eq!(pmt.streams[1].language().map(|l| l.0), Some(*b"nld"));
        assert_eq!(pmt.streams[2].language().map(|l| l.0), Some(*b"nld"));

        let cases: [(u8, &[Descriptor], Codec); 12] = [
            (0x02, &[], Codec::Mpeg2Video),
            (0x1B, &[], Codec::H264),
            (0x24, &[], Codec::Hevc),
            (0x03, &[], Codec::Mpeg1Audio),
            (0x04, &[], Codec::Mpeg2Audio),
            (0x0F, &[], Codec::AacAdts),
            (0x11, &[], Codec::AacLatm),
            (0x81, &[], Codec::Ac3),
            (0x87, &[], Codec::Eac3),
            (0x06, &[], Codec::Other(0x06)),
            (0xC0, &[], Codec::Other(0xC0)),
            (0x01, &[], Codec::Mpeg1Video),
        ];
        for (st, d, codec) in cases {
            assert_eq!(Codec::classify(st, d), codec, "stream_type {st:#x}");
        }
        let eac3 = [Descriptor {
            tag: tag::EAC3,
            data: vec![0],
        }];
        assert_eq!(Codec::classify(0x06, &eac3), Codec::Eac3);
        let reg = [Descriptor {
            tag: tag::REGISTRATION,
            data: b"AC-3".to_vec(),
        }];
        assert_eq!(Codec::classify(0x06, &reg), Codec::Ac3);
        let opus = [Descriptor {
            tag: tag::REGISTRATION,
            data: b"Opus".to_vec(),
        }];
        assert_eq!(Codec::classify(0x06, &opus), Codec::Opus);
        assert_eq!(Codec::Opus.kind(), StreamKind::Audio);
        let ttx = [Descriptor {
            tag: tag::TELETEXT,
            data: vec![],
        }];
        assert_eq!(Codec::classify(0x06, &ttx).kind(), StreamKind::Teletext);
        assert_eq!(Codec::Other(0x06).kind(), StreamKind::Data);
    }

    #[test]
    fn truncated_es_loop() {
        let mut body = vec![0xE1, 0x00, 0xF0, 0x00];
        body.extend_from_slice(&[0x1B, 0xE1, 0x00, 0xF0, 0x05, 0x0A]); // claims 5 bytes, has 1
        let mut buf = Vec::new();
        LongSection {
            table_id: TABLE_ID_PMT,
            private_indicator: false,
            table_id_extension: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body: &body,
        }
        .write(1021, &mut buf)
        .expect("write");
        assert_eq!(Pmt::parse(&buf), Err(PsiError::Truncated));
    }

    #[test]
    fn too_large_is_error() {
        let mut pmt = sample();
        pmt.streams = (0..300u16)
            .map(|i| PmtStream {
                stream_type: 0x1B,
                pid: 0x100 + i,
                descriptors: vec![],
            })
            .collect();
        assert!(matches!(pmt.to_section(), Err(PsiError::TooLong(_))));
    }
}
