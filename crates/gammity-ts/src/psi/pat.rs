//! Program association table (PAT), `table_id` 0x00 on PID 0.

use crate::psi::{PsiError, TABLE_ID_PAT};
use crate::section::{LongSection, MAX_PSI_SECTION_LENGTH};

/// Bytes of a PAT section besides the program loop (long header + CRC).
const PAT_OVERHEAD: usize = 8 + 4;
/// Largest number of program entries that fits in one PAT section.
pub const MAX_ENTRIES_PER_SECTION: usize = (MAX_PSI_SECTION_LENGTH + 3 - PAT_OVERHEAD) / 4;

/// One entry of the PAT program loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PatEntry {
    /// `program_number`; 0 means the entry points at the network PID (NIT).
    pub program_number: u16,
    /// PMT PID for the program, or the network PID for program number 0.
    pub pid: u16,
}

/// One section of a program association table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pat {
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number`.
    pub section_number: u8,
    /// `last_section_number`.
    pub last_section_number: u8,
    /// Program loop entries in wire order (including a program 0 / network PID entry).
    pub entries: Vec<PatEntry>,
}

impl Pat {
    /// Creates a single-section, current PAT.
    #[must_use]
    pub fn new(transport_stream_id: u16, version: u8, entries: Vec<PatEntry>) -> Self {
        Self {
            transport_stream_id,
            version: version & 0x1F,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            entries,
        }
    }

    /// Parses one complete PAT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let s = LongSection::parse(section)?;
        if s.table_id != TABLE_ID_PAT {
            return Err(PsiError::UnexpectedTableId(s.table_id));
        }
        if !s.body.len().is_multiple_of(4) {
            return Err(PsiError::Malformed("PAT program loop length"));
        }
        let entries = s
            .body
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[a, b, p, q]| PatEntry {
                program_number: u16::from_be_bytes([a, b]),
                pid: u16::from_be_bytes([p & 0x1F, q]),
            })
            .collect();
        Ok(Self {
            transport_stream_id: s.table_id_extension,
            version: s.version,
            current_next: s.current_next,
            section_number: s.section_number,
            last_section_number: s.last_section_number,
            entries,
        })
    }

    /// Appends the serialized section (with CRC) to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let mut body = Vec::with_capacity(self.entries.len() * 4);
        for e in &self.entries {
            body.extend_from_slice(&e.program_number.to_be_bytes());
            body.extend_from_slice(&(0xE000 | (e.pid & 0x1FFF)).to_be_bytes());
        }
        LongSection {
            table_id: TABLE_ID_PAT,
            private_indicator: false,
            table_id_extension: self.transport_stream_id,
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

    /// Program entries (excluding the network PID entry).
    pub fn programs(&self) -> impl Iterator<Item = &PatEntry> {
        self.entries.iter().filter(|e| e.program_number != 0)
    }

    /// The network PID (program number 0), if listed.
    #[must_use]
    pub fn network_pid(&self) -> Option<u16> {
        self.entries
            .iter()
            .find(|e| e.program_number == 0)
            .map(|e| e.pid)
    }

    /// The PMT PID of `program_number`, if listed.
    #[must_use]
    pub fn pmt_pid(&self, program_number: u16) -> Option<u16> {
        self.programs()
            .find(|e| e.program_number == program_number)
            .map(|e| e.pid)
    }

    /// Serializes the whole table as one or more sections, splitting the program loop so
    /// that each section stays within the PSI size limit. `section_number` and
    /// `last_section_number` of `self` are ignored and set per section.
    pub fn to_sections(&self) -> Result<Vec<Vec<u8>>, PsiError> {
        let chunks: Vec<&[PatEntry]> = if self.entries.is_empty() {
            vec![&[]]
        } else {
            self.entries.chunks(MAX_ENTRIES_PER_SECTION).collect()
        };
        let last = u8::try_from(chunks.len() - 1).map_err(|_| PsiError::TooLong(chunks.len()))?;
        chunks
            .iter()
            .enumerate()
            .map(|(i, chunk)| {
                let section = Self {
                    section_number: u8::try_from(i).map_err(|_| PsiError::TooLong(i))?,
                    last_section_number: last,
                    entries: chunk.to_vec(),
                    ..self.clone()
                };
                section.to_section()
            })
            .collect()
    }

    /// Merges the sections of one table version into a single PAT.
    ///
    /// The sections may come in any order but must all be present exactly once, agree on
    /// transport stream id, version, current/next and `last_section_number`. The result has
    /// `section_number = last_section_number = 0` and the entries in section order.
    pub fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        let first = sections.first().ok_or(PsiError::Truncated)?;
        let count = usize::from(first.last_section_number) + 1;
        if sections.len() != count {
            return Err(PsiError::Malformed("PAT section count"));
        }
        let mut ordered: Vec<Option<&Self>> = vec![None; count];
        for s in sections {
            if s.transport_stream_id != first.transport_stream_id
                || s.version != first.version
                || s.current_next != first.current_next
                || s.last_section_number != first.last_section_number
            {
                return Err(PsiError::Malformed("PAT sections disagree"));
            }
            let slot = ordered
                .get_mut(usize::from(s.section_number))
                .ok_or(PsiError::Malformed("PAT section_number"))?;
            if slot.replace(s).is_some() {
                return Err(PsiError::Malformed("duplicate PAT section"));
            }
        }
        let mut entries = Vec::new();
        for s in ordered.into_iter().flatten() {
            entries.extend_from_slice(&s.entries);
        }
        Ok(Self {
            section_number: 0,
            last_section_number: 0,
            entries,
            ..first.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // PAT written by ffmpeg defaults: tsid 1, program 1 -> PMT PID 0x1000.
    const FFMPEG_PAT: [u8; 16] = [
        0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xF0, 0x00, 0x2A, 0xB1, 0x04,
        0xB2,
    ];

    #[test]
    fn parse_known_section() {
        let pat = Pat::parse(&FFMPEG_PAT).expect("parse");
        assert_eq!(pat.transport_stream_id, 1);
        assert_eq!(pat.version, 0);
        assert!(pat.current_next);
        assert_eq!(
            pat.entries,
            vec![PatEntry {
                program_number: 1,
                pid: 0x1000
            }]
        );
        assert_eq!(pat.pmt_pid(1), Some(0x1000));
        assert_eq!(pat.network_pid(), None);
        assert_eq!(pat.to_section().expect("serialize"), FFMPEG_PAT);
    }

    #[test]
    fn network_pid_entry() {
        let pat = Pat::new(
            7,
            3,
            vec![
                PatEntry {
                    program_number: 0,
                    pid: 0x10,
                },
                PatEntry {
                    program_number: 5,
                    pid: 0x100,
                },
            ],
        );
        let parsed = Pat::parse(&pat.to_section().expect("ser")).expect("parse");
        assert_eq!(parsed, pat);
        assert_eq!(parsed.network_pid(), Some(0x10));
        assert_eq!(parsed.programs().count(), 1);
    }

    #[test]
    fn rejects_wrong_table_and_bad_loop() {
        let mut other = FFMPEG_PAT;
        other[0] = 0x02;
        assert!(matches!(
            Pat::parse(&other),
            Err(PsiError::CrcMismatch { .. })
        ));
        let mut buf = Vec::new();
        LongSection {
            table_id: 0x02,
            private_indicator: false,
            table_id_extension: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body: &[0, 1, 0xE1, 0],
        }
        .write(1021, &mut buf)
        .expect("write");
        assert_eq!(Pat::parse(&buf), Err(PsiError::UnexpectedTableId(0x02)));

        buf.clear();
        LongSection {
            table_id: 0x00,
            private_indicator: false,
            table_id_extension: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body: &[0, 1, 0xE1],
        }
        .write(1021, &mut buf)
        .expect("write");
        assert!(matches!(Pat::parse(&buf), Err(PsiError::Malformed(_))));
    }

    #[test]
    fn multi_section_split_and_merge() {
        let entries: Vec<PatEntry> = (1..=600u16)
            .map(|n| PatEntry {
                program_number: n,
                pid: 0x100 + n,
            })
            .collect();
        let pat = Pat::new(0x42, 9, entries);
        assert!(pat.to_section().is_err(), "too large for one section");
        let sections = pat.to_sections().expect("split");
        assert_eq!(sections.len(), 3);
        let mut parsed: Vec<Pat> = sections
            .iter()
            .map(|s| Pat::parse(s).expect("parse"))
            .collect();
        assert!(parsed.iter().all(|p| p.last_section_number == 2));
        assert_eq!(parsed[1].section_number, 1);
        parsed.reverse();
        assert_eq!(Pat::merge(&parsed).expect("merge"), pat);

        assert!(Pat::merge(&parsed[..2]).is_err());
        let mut dup = parsed.clone();
        dup[0] = dup[1].clone();
        assert!(Pat::merge(&dup).is_err());
        assert!(Pat::merge(&[]).is_err());
    }

    #[test]
    fn empty_pat_is_one_section() {
        let pat = Pat::new(1, 0, Vec::new());
        let sections = pat.to_sections().expect("split");
        assert_eq!(sections.len(), 1);
        assert_eq!(Pat::parse(&sections[0]).expect("parse"), pat);
    }
}
