//! Network information table (NIT), `table_id` 0x40 (actual) / 0x41 (other) on PID 0x10.

use crate::descriptor::{Descriptor, KnownDescriptor, LcnEntry, ServiceListEntry};
use crate::psi::{
    PsiError, SectionParts, TABLE_ID_NIT_ACTUAL, TABLE_ID_NIT_OTHER, chunk_by_size, loop_len_field,
    ordered_sections, take_descriptor_loop,
};
use crate::section::{CRC_LEN, LONG_HEADER_LEN, LongSection, MAX_PSI_SECTION_LENGTH};

/// Room for the network descriptor loop plus transport stream loop in one section
/// (the two 2-byte loop length fields are already subtracted).
const LOOPS_BUDGET: usize = MAX_PSI_SECTION_LENGTH + 3 - LONG_HEADER_LEN - CRC_LEN - 4;

/// One transport stream entry of a NIT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NitTransportStream {
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// Transport descriptors (service list, delivery system, LCN, ...), raw.
    pub descriptors: Vec<Descriptor>,
}

impl NitTransportStream {
    fn encoded_len(&self) -> usize {
        6 + Descriptor::loop_len(&self.descriptors)
    }

    /// All entries of the service list descriptors.
    #[must_use]
    pub fn service_list(&self) -> Vec<ServiceListEntry> {
        self.descriptors
            .iter()
            .filter_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::ServiceList(e))) => Some(e),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// All entries of the logical channel descriptors.
    #[must_use]
    pub fn logical_channels(&self) -> Vec<LcnEntry> {
        self.descriptors
            .iter()
            .filter_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::LogicalChannel(e))) => Some(e),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

/// One section of a network information table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nit {
    /// `true` for NIT actual (0x40), `false` for NIT other (0x41).
    pub actual: bool,
    /// `network_id`.
    pub network_id: u16,
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number`.
    pub section_number: u8,
    /// `last_section_number`.
    pub last_section_number: u8,
    /// Network descriptors (network name, ...), raw.
    pub network_descriptors: Vec<Descriptor>,
    /// Transport streams in wire order.
    pub transport_streams: Vec<NitTransportStream>,
}

impl SectionParts for Nit {
    fn section_number(&self) -> u8 {
        self.section_number
    }
    fn last_section_number(&self) -> u8 {
        self.last_section_number
    }
    fn same_table(&self, other: &Self) -> bool {
        self.actual == other.actual
            && self.network_id == other.network_id
            && self.version == other.version
            && self.current_next == other.current_next
    }
}

impl Nit {
    /// The `table_id` of this section.
    #[must_use]
    pub fn table_id(&self) -> u8 {
        if self.actual {
            TABLE_ID_NIT_ACTUAL
        } else {
            TABLE_ID_NIT_OTHER
        }
    }

    /// Parses one complete NIT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let s = LongSection::parse(section)?;
        let actual = match s.table_id {
            TABLE_ID_NIT_ACTUAL => true,
            TABLE_ID_NIT_OTHER => false,
            other => return Err(PsiError::UnexpectedTableId(other)),
        };
        let (network_descriptors, rest) = take_descriptor_loop(s.body)?;
        let (len, mut ts_loop) = rest.split_at_checked(2).ok_or(PsiError::Truncated)?;
        let ts_len = crate::psi::len12(
            len.first().copied().unwrap_or(0),
            len.get(1).copied().unwrap_or(0),
        );
        if ts_loop.len() != ts_len {
            return Err(PsiError::Malformed("NIT transport stream loop length"));
        }
        let mut transport_streams = Vec::new();
        while !ts_loop.is_empty() {
            let (hdr, r) = ts_loop.split_at_checked(4).ok_or(PsiError::Truncated)?;
            let [a, b, c, d] = <[u8; 4]>::try_from(hdr).map_err(|_| PsiError::Truncated)?;
            let (descriptors, r) = take_descriptor_loop(r)?;
            transport_streams.push(NitTransportStream {
                transport_stream_id: u16::from_be_bytes([a, b]),
                original_network_id: u16::from_be_bytes([c, d]),
                descriptors,
            });
            ts_loop = r;
        }
        Ok(Self {
            actual,
            network_id: s.table_id_extension,
            version: s.version,
            current_next: s.current_next,
            section_number: s.section_number,
            last_section_number: s.last_section_number,
            network_descriptors,
            transport_streams,
        })
    }

    /// Appends the serialized section (with CRC) to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let mut body = Vec::with_capacity(64);
        body.extend_from_slice(&loop_len_field(
            Descriptor::loop_len(&self.network_descriptors),
            0x0FFF,
        )?);
        Descriptor::write_loop(&self.network_descriptors, &mut body)?;
        let ts_len: usize = self
            .transport_streams
            .iter()
            .map(NitTransportStream::encoded_len)
            .sum();
        body.extend_from_slice(&loop_len_field(ts_len, 0x0FFF)?);
        for ts in &self.transport_streams {
            body.extend_from_slice(&ts.transport_stream_id.to_be_bytes());
            body.extend_from_slice(&ts.original_network_id.to_be_bytes());
            body.extend_from_slice(&loop_len_field(
                Descriptor::loop_len(&ts.descriptors),
                0x0FFF,
            )?);
            Descriptor::write_loop(&ts.descriptors, &mut body)?;
        }
        LongSection {
            table_id: self.table_id(),
            private_indicator: true,
            table_id_extension: self.network_id,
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

    /// Serializes the whole table as one or more sections. The network descriptors go into
    /// the first section and the transport stream loop is split over as many sections as
    /// needed. `section_number` and `last_section_number` of `self` are ignored.
    pub fn to_sections(&self) -> Result<Vec<Vec<u8>>, PsiError> {
        let network_len = Descriptor::loop_len(&self.network_descriptors);
        let first_budget = LOOPS_BUDGET
            .checked_sub(network_len)
            .ok_or(PsiError::TooLong(network_len))?;
        // Split everything with the smaller first-section budget, then let the first
        // section keep only what fits next to the network descriptors.
        let first = chunk_by_size(
            &self.transport_streams,
            first_budget,
            NitTransportStream::encoded_len,
        )
        .ok()
        .and_then(|c| c.first().copied())
        .unwrap_or_default();
        let rest = self
            .transport_streams
            .get(first.len()..)
            .unwrap_or_default();
        let mut chunks = vec![first];
        if !rest.is_empty() {
            chunks.extend(chunk_by_size(
                rest,
                LOOPS_BUDGET,
                NitTransportStream::encoded_len,
            )?);
        }
        let last = u8::try_from(chunks.len() - 1).map_err(|_| PsiError::TooLong(chunks.len()))?;
        chunks
            .iter()
            .zip(0u8..)
            .map(|(chunk, number)| {
                Self {
                    section_number: number,
                    last_section_number: last,
                    network_descriptors: if number == 0 {
                        self.network_descriptors.clone()
                    } else {
                        Vec::new()
                    },
                    transport_streams: chunk.to_vec(),
                    ..self.clone()
                }
                .to_section()
            })
            .collect()
    }

    /// Merges the sections of one table version (any order, each exactly once) into a single
    /// NIT; network descriptors and transport streams are concatenated in section order.
    pub fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        let ordered = ordered_sections(sections, "NIT sections")?;
        let first = ordered.first().ok_or(PsiError::Truncated)?;
        Ok(Self {
            section_number: 0,
            last_section_number: 0,
            network_descriptors: ordered
                .iter()
                .flat_map(|s| s.network_descriptors.iter().cloned())
                .collect(),
            transport_streams: ordered
                .iter()
                .flat_map(|s| s.transport_streams.iter().cloned())
                .collect(),
            ..(*first).clone()
        })
    }

    /// The decoded network name, if a network name descriptor is present.
    #[must_use]
    pub fn network_name(&self) -> Option<String> {
        self.network_descriptors
            .iter()
            .find_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::NetworkName(n))) => Some(n.decode()),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{Charset, DvbString};

    fn sample(streams: u16) -> Nit {
        Nit {
            actual: true,
            network_id: 0x3001,
            version: 2,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            network_descriptors: vec![
                KnownDescriptor::NetworkName(DvbString::encode("gammity net", Charset::Iso6937))
                    .to_descriptor()
                    .expect("descriptor"),
            ],
            transport_streams: (0..streams)
                .map(|i| NitTransportStream {
                    transport_stream_id: i,
                    original_network_id: 0x3001,
                    descriptors: vec![
                        KnownDescriptor::ServiceList(vec![ServiceListEntry {
                            service_id: 100 + i,
                            service_type: 1,
                        }])
                        .to_descriptor()
                        .expect("descriptor"),
                        KnownDescriptor::LogicalChannel(vec![LcnEntry {
                            service_id: 100 + i,
                            visible: true,
                            lcn: i + 1,
                        }])
                        .to_descriptor()
                        .expect("descriptor"),
                    ],
                })
                .collect(),
        }
    }

    #[test]
    fn roundtrip() {
        let nit = sample(3);
        let bytes = nit.to_section().expect("serialize");
        let back = Nit::parse(&bytes).expect("parse");
        assert_eq!(back, nit);
        assert_eq!(back.network_name().as_deref(), Some("gammity net"));
        let ts = &back.transport_streams[2];
        assert_eq!(ts.service_list()[0].service_id, 102);
        assert_eq!(ts.logical_channels()[0].lcn, 3);

        let other = Nit {
            actual: false,
            ..nit
        };
        let bytes = other.to_section().expect("serialize");
        assert_eq!(bytes[0], TABLE_ID_NIT_OTHER);
        assert_eq!(Nit::parse(&bytes).expect("parse"), other);
    }

    #[test]
    fn split_and_merge() {
        let nit = sample(80);
        let sections = nit.to_sections().expect("split");
        assert!(sections.len() > 1);
        let parsed: Vec<Nit> = sections
            .iter()
            .map(|s| {
                assert!(s.len() <= 1024);
                Nit::parse(s).expect("parse")
            })
            .collect();
        assert!(parsed[1].network_descriptors.is_empty());
        assert_eq!(Nit::merge(&parsed).expect("merge"), nit);
    }
}
