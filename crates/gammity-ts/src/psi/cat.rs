//! Conditional access table (CAT), `table_id` 0x01 on PID 1.

use crate::descriptor::{CaDescriptor, Descriptor, KnownDescriptor};
use crate::psi::{PsiError, SectionParts, TABLE_ID_CAT, chunk_by_size, ordered_sections};
use crate::section::{CRC_LEN, LONG_HEADER_LEN, LongSection, MAX_PSI_SECTION_LENGTH};

/// Room for descriptors in one CAT section.
const DESCRIPTOR_BUDGET: usize = MAX_PSI_SECTION_LENGTH + 3 - LONG_HEADER_LEN - CRC_LEN;

/// One section of a conditional access table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cat {
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number`.
    pub section_number: u8,
    /// `last_section_number`.
    pub last_section_number: u8,
    /// Descriptors (normally CA descriptors pointing at EMM PIDs), raw.
    pub descriptors: Vec<Descriptor>,
}

impl SectionParts for Cat {
    fn section_number(&self) -> u8 {
        self.section_number
    }
    fn last_section_number(&self) -> u8 {
        self.last_section_number
    }
    fn same_table(&self, other: &Self) -> bool {
        self.version == other.version && self.current_next == other.current_next
    }
}

impl Cat {
    /// Creates a single-section, current CAT.
    #[must_use]
    pub fn new(version: u8, descriptors: Vec<Descriptor>) -> Self {
        Self {
            version: version & 0x1F,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            descriptors,
        }
    }

    /// Parses one complete CAT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let s = LongSection::parse(section)?;
        if s.table_id != TABLE_ID_CAT {
            return Err(PsiError::UnexpectedTableId(s.table_id));
        }
        Ok(Self {
            version: s.version,
            current_next: s.current_next,
            section_number: s.section_number,
            last_section_number: s.last_section_number,
            descriptors: Descriptor::parse_loop(s.body)?,
        })
    }

    /// Appends the serialized section (with CRC) to `out`. The reserved table id extension
    /// is written as `0xFFFF`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let mut body = Vec::with_capacity(Descriptor::loop_len(&self.descriptors));
        Descriptor::write_loop(&self.descriptors, &mut body)?;
        LongSection {
            table_id: TABLE_ID_CAT,
            private_indicator: false,
            table_id_extension: 0xFFFF,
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

    /// Serializes the whole table as one or more sections, splitting the descriptor loop.
    pub fn to_sections(&self) -> Result<Vec<Vec<u8>>, PsiError> {
        let chunks = chunk_by_size(
            &self.descriptors,
            DESCRIPTOR_BUDGET,
            Descriptor::encoded_len,
        )?;
        let last = u8::try_from(chunks.len() - 1).map_err(|_| PsiError::TooLong(chunks.len()))?;
        chunks
            .iter()
            .zip(0u8..)
            .map(|(chunk, number)| {
                Self {
                    section_number: number,
                    last_section_number: last,
                    descriptors: chunk.to_vec(),
                    ..self.clone()
                }
                .to_section()
            })
            .collect()
    }

    /// Merges the sections of one table version into a single CAT.
    pub fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        let ordered = ordered_sections(sections, "CAT sections")?;
        let first = ordered.first().ok_or(PsiError::Truncated)?;
        Ok(Self {
            section_number: 0,
            last_section_number: 0,
            descriptors: ordered
                .iter()
                .flat_map(|s| s.descriptors.iter().cloned())
                .collect(),
            ..(*first).clone()
        })
    }

    /// The well-formed CA descriptors (CA system id + EMM PID).
    #[must_use]
    pub fn ca_descriptors(&self) -> Vec<CaDescriptor> {
        self.descriptors
            .iter()
            .filter_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::Ca(ca))) => Some(ca),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_split() {
        let cat = Cat::new(
            1,
            (0..100)
                .map(|i| {
                    KnownDescriptor::Ca(CaDescriptor {
                        ca_system_id: 0x0B00 + i,
                        ca_pid: 0x1000 + i,
                        private_data: vec![0xAB; 6],
                    })
                    .to_descriptor()
                    .expect("descriptor")
                })
                .collect(),
        );
        let single = Cat::new(1, cat.descriptors[..3].to_vec());
        let bytes = single.to_section().expect("serialize");
        assert_eq!(&bytes[3..5], &[0xFF, 0xFF]);
        let back = Cat::parse(&bytes).expect("parse");
        assert_eq!(back, single);
        assert_eq!(back.ca_descriptors()[2].ca_pid, 0x1002);

        assert!(cat.to_section().is_err());
        let parsed: Vec<Cat> = cat
            .to_sections()
            .expect("split")
            .iter()
            .map(|s| Cat::parse(s).expect("parse"))
            .collect();
        assert!(parsed.len() > 1);
        assert_eq!(Cat::merge(&parsed).expect("merge"), cat);
    }
}
