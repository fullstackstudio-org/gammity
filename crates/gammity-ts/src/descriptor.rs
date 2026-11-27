//! Descriptors: raw tag/length/data triples plus typed views of the common ones.
//!
//! Tables keep descriptors as raw [`Descriptor`] values so that parse/serialize is byte-exact
//! for any descriptor, known or not. [`Descriptor::known`] decodes the descriptors gammity
//! needs to understand into a [`KnownDescriptor`], and [`KnownDescriptor::to_descriptor`]
//! turns a typed value back into raw form for tables that gammity generates itself.

use std::fmt;

use crate::psi::PsiError;

/// Descriptor tags used in this crate.
pub mod tag {
    /// ISO/IEC 13818-1 registration_descriptor.
    pub const REGISTRATION: u8 = 0x05;
    /// ISO/IEC 13818-1 CA_descriptor.
    pub const CA: u8 = 0x09;
    /// ISO/IEC 13818-1 ISO_639_language_descriptor.
    pub const ISO_639_LANGUAGE: u8 = 0x0A;
    /// ETSI EN 300 468 teletext_descriptor.
    pub const TELETEXT: u8 = 0x56;
    /// ETSI EN 300 468 subtitling_descriptor.
    pub const SUBTITLING: u8 = 0x59;
    /// ETSI EN 300 468 AC-3_descriptor.
    pub const AC3: u8 = 0x6A;
    /// ETSI EN 300 468 enhanced_AC-3_descriptor.
    pub const EAC3: u8 = 0x7A;
    /// ETSI EN 300 468 DTS_descriptor.
    pub const DTS: u8 = 0x7B;
    /// ETSI EN 300 468 AAC_descriptor.
    pub const AAC: u8 = 0x7C;
    /// ATSC A/52 AC-3 audio descriptor (used with stream type 0x81).
    pub const ATSC_AC3: u8 = 0x81;
    /// ETSI EN 300 468 VBI_teletext_descriptor.
    pub const VBI_TELETEXT: u8 = 0x46;
}

/// A raw descriptor: tag plus up to 255 bytes of data.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Descriptor {
    /// `descriptor_tag`.
    pub tag: u8,
    /// The descriptor payload (without tag and length bytes).
    pub data: Vec<u8>,
}

impl Descriptor {
    /// Creates a descriptor, rejecting payloads longer than 255 bytes.
    pub fn new(tag: u8, data: Vec<u8>) -> Result<Self, PsiError> {
        if data.len() > usize::from(u8::MAX) {
            return Err(PsiError::TooLong(data.len()));
        }
        Ok(Self { tag, data })
    }

    /// Size on the wire (tag + length + data).
    #[must_use]
    pub fn encoded_len(&self) -> usize {
        2 + self.data.len()
    }

    /// Parses a descriptor loop that fills `bytes` exactly.
    pub fn parse_loop(mut bytes: &[u8]) -> Result<Vec<Self>, PsiError> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let (&tag, rest) = bytes.split_first().ok_or(PsiError::Truncated)?;
            let (&len, rest) = rest.split_first().ok_or(PsiError::Truncated)?;
            let (data, rest) = rest
                .split_at_checked(usize::from(len))
                .ok_or(PsiError::Truncated)?;
            out.push(Self {
                tag,
                data: data.to_vec(),
            });
            bytes = rest;
        }
        Ok(out)
    }

    /// Total encoded size of a descriptor loop.
    #[must_use]
    pub fn loop_len(descriptors: &[Self]) -> usize {
        descriptors.iter().map(Self::encoded_len).sum()
    }

    /// Writes a descriptor loop (without a length prefix).
    ///
    /// Descriptors built through the public fields can exceed 255 bytes of data; those are
    /// rejected with [`PsiError::TooLong`] and nothing is written for them.
    pub fn write_loop(descriptors: &[Self], out: &mut Vec<u8>) -> Result<(), PsiError> {
        for d in descriptors {
            let len = u8::try_from(d.data.len()).map_err(|_| PsiError::TooLong(d.data.len()))?;
            out.push(d.tag);
            out.push(len);
            out.extend_from_slice(&d.data);
        }
        Ok(())
    }

    /// Decodes this descriptor if its tag is one gammity knows.
    ///
    /// Returns `Ok(None)` for unknown tags and an error if a known descriptor is malformed.
    pub fn known(&self) -> Result<Option<KnownDescriptor>, PsiError> {
        KnownDescriptor::parse(self.tag, &self.data)
    }
}

/// A three-letter ISO 639-2 language code as carried in descriptors.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Language(pub [u8; 3]);

impl Language {
    /// The code as a string, if it is valid UTF-8 (normally lowercase ASCII).
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &b in &self.0 {
            let c = if b.is_ascii_graphic() { b as char } else { '?' };
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Language(\"{self}\")")
    }
}

/// One entry of an ISO 639 language descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Iso639Entry {
    /// Language code.
    pub language: Language,
    /// `audio_type` (0 undefined, 1 clean effects, 2 hearing impaired, 3 visual impaired commentary).
    pub audio_type: u8,
}

/// CA descriptor contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaDescriptor {
    /// `CA_system_ID`.
    pub ca_system_id: u16,
    /// PID carrying ECMs (in a PMT) or EMMs (in a CAT).
    pub ca_pid: u16,
    /// Remaining private data bytes.
    pub private_data: Vec<u8>,
}

/// DVB AC-3 descriptor contents (tag 0x6A).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ac3Descriptor {
    /// `component_type`, if present.
    pub component_type: Option<u8>,
    /// `bsid`, if present.
    pub bsid: Option<u8>,
    /// `mainid`, if present.
    pub mainid: Option<u8>,
    /// `asvc`, if present.
    pub asvc: Option<u8>,
    /// `additional_info` bytes.
    pub additional_info: Vec<u8>,
}

/// DVB enhanced AC-3 descriptor contents (tag 0x7A).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Eac3Descriptor {
    /// `component_type`, if present.
    pub component_type: Option<u8>,
    /// `bsid`, if present.
    pub bsid: Option<u8>,
    /// `mainid`, if present.
    pub mainid: Option<u8>,
    /// `asvc`, if present.
    pub asvc: Option<u8>,
    /// `mixinfoexists`.
    pub mix_info_exists: bool,
    /// `substream1`, if present.
    pub substream1: Option<u8>,
    /// `substream2`, if present.
    pub substream2: Option<u8>,
    /// `substream3`, if present.
    pub substream3: Option<u8>,
    /// `additional_info` bytes.
    pub additional_info: Vec<u8>,
}

/// One entry of a teletext descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeletextEntry {
    /// Language code.
    pub language: Language,
    /// 5-bit `teletext_type` (1 initial page, 2 subtitle page, 5 subtitle for hearing impaired, ...).
    pub teletext_type: u8,
    /// 3-bit `teletext_magazine_number`.
    pub magazine: u8,
    /// `teletext_page_number` (two BCD digits).
    pub page: u8,
}

/// One entry of a DVB subtitling descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitlingEntry {
    /// Language code.
    pub language: Language,
    /// `subtitling_type`.
    pub subtitling_type: u8,
    /// `composition_page_id`.
    pub composition_page_id: u16,
    /// `ancillary_page_id`.
    pub ancillary_page_id: u16,
}

/// Typed form of the descriptors gammity understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownDescriptor {
    /// Registration descriptor (tag 0x05).
    Registration {
        /// `format_identifier`, e.g. `b"HEVC"`, `b"AC-3"`.
        format_identifier: [u8; 4],
        /// `additional_identification_info`.
        additional: Vec<u8>,
    },
    /// CA descriptor (tag 0x09).
    Ca(CaDescriptor),
    /// ISO 639 language descriptor (tag 0x0A).
    Iso639(Vec<Iso639Entry>),
    /// DVB AC-3 descriptor (tag 0x6A).
    Ac3(Ac3Descriptor),
    /// DVB enhanced AC-3 descriptor (tag 0x7A).
    Eac3(Eac3Descriptor),
    /// Teletext descriptor (tag 0x56).
    Teletext(Vec<TeletextEntry>),
    /// DVB subtitling descriptor (tag 0x59).
    Subtitling(Vec<SubtitlingEntry>),
}

/// Reads optional fields in flag order from `data`, advancing it.
fn take_optional(present: bool, data: &mut &[u8]) -> Result<Option<u8>, PsiError> {
    if !present {
        return Ok(None);
    }
    let (&b, rest) = data.split_first().ok_or(PsiError::Truncated)?;
    *data = rest;
    Ok(Some(b))
}

impl KnownDescriptor {
    /// Decodes a descriptor payload for `tag`. Returns `Ok(None)` for unknown tags.
    pub fn parse(tag: u8, data: &[u8]) -> Result<Option<Self>, PsiError> {
        let parsed = match tag {
            tag::REGISTRATION => {
                let (id, additional) = data.split_at_checked(4).ok_or(PsiError::Truncated)?;
                Self::Registration {
                    format_identifier: id.try_into().map_err(|_| PsiError::Truncated)?,
                    additional: additional.to_vec(),
                }
            }
            tag::CA => {
                let (head, private) = data.split_at_checked(4).ok_or(PsiError::Truncated)?;
                let [a, b, c, d] = <[u8; 4]>::try_from(head).map_err(|_| PsiError::Truncated)?;
                Self::Ca(CaDescriptor {
                    ca_system_id: u16::from_be_bytes([a, b]),
                    ca_pid: u16::from_be_bytes([c & 0x1F, d]),
                    private_data: private.to_vec(),
                })
            }
            tag::ISO_639_LANGUAGE => {
                if !data.len().is_multiple_of(4) {
                    return Err(PsiError::Malformed("ISO 639 descriptor length"));
                }
                Self::Iso639(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&[a, b, c, audio_type]| Iso639Entry {
                            language: Language([a, b, c]),
                            audio_type,
                        })
                        .collect(),
                )
            }
            tag::TELETEXT => {
                if !data.len().is_multiple_of(5) {
                    return Err(PsiError::Malformed("teletext descriptor length"));
                }
                Self::Teletext(
                    data.as_chunks::<5>()
                        .0
                        .iter()
                        .map(|&[a, b, c, tm, page]| TeletextEntry {
                            language: Language([a, b, c]),
                            teletext_type: tm >> 3,
                            magazine: tm & 0x07,
                            page,
                        })
                        .collect(),
                )
            }
            tag::SUBTITLING => {
                if !data.len().is_multiple_of(8) {
                    return Err(PsiError::Malformed("subtitling descriptor length"));
                }
                Self::Subtitling(
                    data.as_chunks::<8>()
                        .0
                        .iter()
                        .map(
                            |&[a, b, c, subtitling_type, c0, c1, a0, a1]| SubtitlingEntry {
                                language: Language([a, b, c]),
                                subtitling_type,
                                composition_page_id: u16::from_be_bytes([c0, c1]),
                                ancillary_page_id: u16::from_be_bytes([a0, a1]),
                            },
                        )
                        .collect(),
                )
            }
            tag::AC3 => {
                let (&flags, mut rest) = data.split_first().ok_or(PsiError::Truncated)?;
                let component_type = take_optional(flags & 0x80 != 0, &mut rest)?;
                let bsid = take_optional(flags & 0x40 != 0, &mut rest)?;
                let mainid = take_optional(flags & 0x20 != 0, &mut rest)?;
                let asvc = take_optional(flags & 0x10 != 0, &mut rest)?;
                Self::Ac3(Ac3Descriptor {
                    component_type,
                    bsid,
                    mainid,
                    asvc,
                    additional_info: rest.to_vec(),
                })
            }
            tag::EAC3 => {
                let (&flags, mut rest) = data.split_first().ok_or(PsiError::Truncated)?;
                let component_type = take_optional(flags & 0x80 != 0, &mut rest)?;
                let bsid = take_optional(flags & 0x40 != 0, &mut rest)?;
                let mainid = take_optional(flags & 0x20 != 0, &mut rest)?;
                let asvc = take_optional(flags & 0x10 != 0, &mut rest)?;
                let substream1 = take_optional(flags & 0x04 != 0, &mut rest)?;
                let substream2 = take_optional(flags & 0x02 != 0, &mut rest)?;
                let substream3 = take_optional(flags & 0x01 != 0, &mut rest)?;
                Self::Eac3(Eac3Descriptor {
                    component_type,
                    bsid,
                    mainid,
                    asvc,
                    mix_info_exists: flags & 0x08 != 0,
                    substream1,
                    substream2,
                    substream3,
                    additional_info: rest.to_vec(),
                })
            }
            _ => return Ok(None),
        };
        Ok(Some(parsed))
    }

    /// The descriptor tag of this value.
    #[must_use]
    pub fn tag(&self) -> u8 {
        match self {
            Self::Registration { .. } => tag::REGISTRATION,
            Self::Ca(_) => tag::CA,
            Self::Iso639(_) => tag::ISO_639_LANGUAGE,
            Self::Ac3(_) => tag::AC3,
            Self::Eac3(_) => tag::EAC3,
            Self::Teletext(_) => tag::TELETEXT,
            Self::Subtitling(_) => tag::SUBTITLING,
        }
    }

    /// Encodes the value as a raw descriptor (reserved bits set to 1).
    pub fn to_descriptor(&self) -> Result<Descriptor, PsiError> {
        let mut d = Vec::new();
        match self {
            Self::Registration {
                format_identifier,
                additional,
            } => {
                d.extend_from_slice(format_identifier);
                d.extend_from_slice(additional);
            }
            Self::Ca(ca) => {
                d.extend_from_slice(&ca.ca_system_id.to_be_bytes());
                d.extend_from_slice(&(0xE000 | (ca.ca_pid & 0x1FFF)).to_be_bytes());
                d.extend_from_slice(&ca.private_data);
            }
            Self::Iso639(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.language.0);
                    d.push(e.audio_type);
                }
            }
            Self::Teletext(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.language.0);
                    d.push(((e.teletext_type & 0x1F) << 3) | (e.magazine & 0x07));
                    d.push(e.page);
                }
            }
            Self::Subtitling(entries) => {
                for e in entries {
                    d.extend_from_slice(&e.language.0);
                    d.push(e.subtitling_type);
                    d.extend_from_slice(&e.composition_page_id.to_be_bytes());
                    d.extend_from_slice(&e.ancillary_page_id.to_be_bytes());
                }
            }
            Self::Ac3(a) => {
                let fields = [a.component_type, a.bsid, a.mainid, a.asvc];
                let flags = fields
                    .iter()
                    .zip([0x80u8, 0x40, 0x20, 0x10])
                    .filter(|(f, _)| f.is_some())
                    .fold(0x0F, |acc, (_, bit)| acc | bit);
                d.push(flags);
                d.extend(fields.iter().flatten());
                d.extend_from_slice(&a.additional_info);
            }
            Self::Eac3(e) => {
                let fields = [
                    (e.component_type, 0x80u8),
                    (e.bsid, 0x40),
                    (e.mainid, 0x20),
                    (e.asvc, 0x10),
                    (e.substream1, 0x04),
                    (e.substream2, 0x02),
                    (e.substream3, 0x01),
                ];
                let mut flags = if e.mix_info_exists { 0x08 } else { 0 };
                for (f, bit) in fields {
                    if f.is_some() {
                        flags |= bit;
                    }
                }
                d.push(flags);
                d.extend(fields.iter().filter_map(|(f, _)| *f));
                d.extend_from_slice(&e.additional_info);
            }
        }
        Descriptor::new(self.tag(), d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(k: &KnownDescriptor) {
        let raw = k.to_descriptor().expect("encode");
        assert_eq!(raw.known().expect("decode").as_ref(), Some(k));
    }

    #[test]
    fn loop_parse_and_write() {
        let bytes = [
            0x0A, 4, b'n', b'l', b'd', 0, 0xFE, 0, 0x05, 4, b'H', b'E', b'V', b'C',
        ];
        let descs = Descriptor::parse_loop(&bytes).expect("parse");
        assert_eq!(descs.len(), 3);
        assert_eq!(descs[1].tag, 0xFE);
        assert!(descs[1].data.is_empty());
        assert_eq!(Descriptor::loop_len(&descs), bytes.len());
        let mut out = Vec::new();
        Descriptor::write_loop(&descs, &mut out).expect("write");
        assert_eq!(out, bytes);
    }

    #[test]
    fn truncated_loop_is_error() {
        assert_eq!(Descriptor::parse_loop(&[0x0A]), Err(PsiError::Truncated));
        assert_eq!(
            Descriptor::parse_loop(&[0x0A, 4, 1, 2]),
            Err(PsiError::Truncated)
        );
    }

    #[test]
    fn oversized_descriptor_rejected() {
        assert!(Descriptor::new(1, vec![0; 256]).is_err());
        let bad = Descriptor {
            tag: 1,
            data: vec![0; 300],
        };
        assert!(Descriptor::write_loop(&[bad], &mut Vec::new()).is_err());
    }

    #[test]
    fn iso639() {
        let d = Descriptor {
            tag: tag::ISO_639_LANGUAGE,
            data: b"eng\x00deu\x03".to_vec(),
        };
        let Some(KnownDescriptor::Iso639(entries)) = d.known().expect("ok") else {
            panic!("not iso639");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].language.as_str(), Some("eng"));
        assert_eq!(entries[1].audio_type, 3);
        assert_eq!(entries[1].language.to_string(), "deu");
        roundtrip(&KnownDescriptor::Iso639(entries));
        let bad = Descriptor {
            tag: tag::ISO_639_LANGUAGE,
            data: vec![1, 2, 3],
        };
        assert!(bad.known().is_err());
    }

    #[test]
    fn registration_and_ca() {
        roundtrip(&KnownDescriptor::Registration {
            format_identifier: *b"AC-3",
            additional: vec![1, 2],
        });
        roundtrip(&KnownDescriptor::Ca(CaDescriptor {
            ca_system_id: 0x2600,
            ca_pid: 0x1234,
            private_data: vec![9, 9],
        }));
        let ca = Descriptor {
            tag: tag::CA,
            data: vec![0x06, 0x04, 0xFF, 0xFF],
        };
        let Some(KnownDescriptor::Ca(c)) = ca.known().expect("ok") else {
            panic!("not CA");
        };
        assert_eq!(c.ca_system_id, 0x0604);
        assert_eq!(c.ca_pid, 0x1FFF);
        assert!(
            Descriptor {
                tag: tag::CA,
                data: vec![1, 2]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn ac3_and_eac3() {
        roundtrip(&KnownDescriptor::Ac3(Ac3Descriptor::default()));
        roundtrip(&KnownDescriptor::Ac3(Ac3Descriptor {
            component_type: Some(0x42),
            bsid: None,
            mainid: Some(1),
            asvc: None,
            additional_info: vec![7],
        }));
        roundtrip(&KnownDescriptor::Eac3(Eac3Descriptor {
            component_type: Some(1),
            bsid: Some(16),
            mix_info_exists: true,
            substream2: Some(5),
            ..Eac3Descriptor::default()
        }));
        // Flag set without the byte.
        assert!(
            Descriptor {
                tag: tag::AC3,
                data: vec![0x80]
            }
            .known()
            .is_err()
        );
        assert!(
            Descriptor {
                tag: tag::EAC3,
                data: vec![]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn teletext_and_subtitling() {
        let t = Descriptor {
            tag: tag::TELETEXT,
            data: vec![b'n', b'l', b'd', 2 << 3, 0x88],
        };
        let Some(KnownDescriptor::Teletext(entries)) = t.known().expect("ok") else {
            panic!("not teletext");
        };
        assert_eq!(entries[0].teletext_type, 2);
        assert_eq!(entries[0].magazine, 0);
        assert_eq!(entries[0].page, 0x88);
        roundtrip(&KnownDescriptor::Teletext(entries));

        roundtrip(&KnownDescriptor::Subtitling(vec![SubtitlingEntry {
            language: Language(*b"fra"),
            subtitling_type: 0x10,
            composition_page_id: 1,
            ancillary_page_id: 2,
        }]));
        assert!(
            Descriptor {
                tag: tag::SUBTITLING,
                data: vec![0; 7]
            }
            .known()
            .is_err()
        );
    }

    #[test]
    fn unknown_tag() {
        assert_eq!(
            Descriptor {
                tag: 0xF0,
                data: vec![]
            }
            .known(),
            Ok(None)
        );
    }
}
