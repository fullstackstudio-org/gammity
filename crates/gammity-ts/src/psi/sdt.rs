//! Service description table (SDT), `table_id` 0x42 (actual) / 0x46 (other) on PID 0x11.

use crate::descriptor::{Descriptor, KnownDescriptor, ServiceDescriptor};
use crate::psi::{
    PsiError, SectionParts, TABLE_ID_SDT_ACTUAL, TABLE_ID_SDT_OTHER, chunk_by_size, loop_len_field,
    ordered_sections, take_descriptor_loop,
};
use crate::section::{CRC_LEN, LONG_HEADER_LEN, LongSection, MAX_PSI_SECTION_LENGTH};

/// Fixed bytes of the SDT body before the service loop (`original_network_id` + reserved).
const SDT_BODY_HEADER: usize = 3;
/// Room for the service loop in one section.
const SERVICE_LOOP_BUDGET: usize =
    MAX_PSI_SECTION_LENGTH + 3 - LONG_HEADER_LEN - CRC_LEN - SDT_BODY_HEADER;

/// `running_status` values (EN 300 468 table 6).
pub mod running_status {
    /// Undefined.
    pub const UNDEFINED: u8 = 0;
    /// Not running.
    pub const NOT_RUNNING: u8 = 1;
    /// Starts in a few seconds.
    pub const STARTS_SOON: u8 = 2;
    /// Pausing.
    pub const PAUSING: u8 = 3;
    /// Running.
    pub const RUNNING: u8 = 4;
    /// Service off-air.
    pub const OFF_AIR: u8 = 5;
}

/// One service entry of an SDT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdtService {
    /// `service_id` (equals the program number in the PAT/PMT).
    pub service_id: u16,
    /// `EIT_schedule_flag`.
    pub eit_schedule: bool,
    /// `EIT_present_following_flag`.
    pub eit_present_following: bool,
    /// 3-bit `running_status`.
    pub running_status: u8,
    /// `free_CA_mode` (`true`: at least one component is scrambled).
    pub free_ca_mode: bool,
    /// Descriptors, raw.
    pub descriptors: Vec<Descriptor>,
}

impl SdtService {
    /// The first well-formed service descriptor, if any.
    #[must_use]
    pub fn service_descriptor(&self) -> Option<ServiceDescriptor> {
        self.descriptors.iter().find_map(|d| match d.known() {
            Ok(Some(KnownDescriptor::Service(s))) => Some(s),
            _ => None,
        })
    }

    /// The decoded service name from the service descriptor.
    #[must_use]
    pub fn name(&self) -> Option<String> {
        self.service_descriptor().map(|s| s.service_name.decode())
    }

    /// The decoded provider name from the service descriptor.
    #[must_use]
    pub fn provider(&self) -> Option<String> {
        self.service_descriptor().map(|s| s.provider_name.decode())
    }

    fn encoded_len(&self) -> usize {
        5 + Descriptor::loop_len(&self.descriptors)
    }
}

/// One section of a service description table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sdt {
    /// `true` for SDT actual (0x42), `false` for SDT other (0x46).
    pub actual: bool,
    /// `transport_stream_id`.
    pub transport_stream_id: u16,
    /// `original_network_id`.
    pub original_network_id: u16,
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number`.
    pub section_number: u8,
    /// `last_section_number`.
    pub last_section_number: u8,
    /// Services in wire order.
    pub services: Vec<SdtService>,
}

impl SectionParts for Sdt {
    fn section_number(&self) -> u8 {
        self.section_number
    }
    fn last_section_number(&self) -> u8 {
        self.last_section_number
    }
    fn same_table(&self, other: &Self) -> bool {
        self.actual == other.actual
            && self.transport_stream_id == other.transport_stream_id
            && self.original_network_id == other.original_network_id
            && self.version == other.version
            && self.current_next == other.current_next
    }
}

impl Sdt {
    /// The `table_id` of this section.
    #[must_use]
    pub fn table_id(&self) -> u8 {
        if self.actual {
            TABLE_ID_SDT_ACTUAL
        } else {
            TABLE_ID_SDT_OTHER
        }
    }

    /// Parses one complete SDT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let s = LongSection::parse(section)?;
        let actual = match s.table_id {
            TABLE_ID_SDT_ACTUAL => true,
            TABLE_ID_SDT_OTHER => false,
            other => return Err(PsiError::UnexpectedTableId(other)),
        };
        let (head, mut rest) = s
            .body
            .split_at_checked(SDT_BODY_HEADER)
            .ok_or(PsiError::Truncated)?;
        let original_network_id = u16::from_be_bytes([
            head.first().copied().unwrap_or(0),
            head.get(1).copied().unwrap_or(0),
        ]);
        let mut services = Vec::new();
        while !rest.is_empty() {
            let (hdr, r) = rest.split_at_checked(3).ok_or(PsiError::Truncated)?;
            let [a, b, flags] = <[u8; 3]>::try_from(hdr).map_err(|_| PsiError::Truncated)?;
            // The loop length bytes carry running_status and free_CA_mode in their top nibble.
            let len_hi = r.first().copied().unwrap_or(0);
            let (descriptors, r) = take_descriptor_loop(r)?;
            services.push(SdtService {
                service_id: u16::from_be_bytes([a, b]),
                eit_schedule: flags & 0x02 != 0,
                eit_present_following: flags & 0x01 != 0,
                running_status: len_hi >> 5,
                free_ca_mode: len_hi & 0x10 != 0,
                descriptors,
            });
            rest = r;
        }
        Ok(Self {
            actual,
            transport_stream_id: s.table_id_extension,
            original_network_id,
            version: s.version,
            current_next: s.current_next,
            section_number: s.section_number,
            last_section_number: s.last_section_number,
            services,
        })
    }

    /// Appends the serialized section (with CRC) to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let mut body = Vec::with_capacity(64);
        body.extend_from_slice(&self.original_network_id.to_be_bytes());
        body.push(0xFF);
        for s in &self.services {
            body.extend_from_slice(&s.service_id.to_be_bytes());
            body.push(0xFC | (u8::from(s.eit_schedule) << 1) | u8::from(s.eit_present_following));
            let [hi, lo] = loop_len_field(Descriptor::loop_len(&s.descriptors), 0x0FFF)?;
            body.push(
                ((s.running_status & 0x07) << 5) | (u8::from(s.free_ca_mode) << 4) | (hi & 0x0F),
            );
            body.push(lo);
            Descriptor::write_loop(&s.descriptors, &mut body)?;
        }
        LongSection {
            table_id: self.table_id(),
            private_indicator: true,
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

    /// Serializes the whole table as one or more sections, splitting the service loop so
    /// that each section stays within 1024 bytes. `section_number` and
    /// `last_section_number` of `self` are ignored and set per section.
    pub fn to_sections(&self) -> Result<Vec<Vec<u8>>, PsiError> {
        let chunks = chunk_by_size(&self.services, SERVICE_LOOP_BUDGET, SdtService::encoded_len)?;
        let last = u8::try_from(chunks.len() - 1).map_err(|_| PsiError::TooLong(chunks.len()))?;
        chunks
            .iter()
            .zip(0u8..)
            .map(|(chunk, number)| {
                Self {
                    section_number: number,
                    last_section_number: last,
                    services: chunk.to_vec(),
                    ..self.clone()
                }
                .to_section()
            })
            .collect()
    }

    /// Merges the sections of one table version (any order, each exactly once) into a single
    /// SDT with `section_number = last_section_number = 0`.
    pub fn merge(sections: &[Self]) -> Result<Self, PsiError> {
        let ordered = ordered_sections(sections, "SDT sections")?;
        let first = ordered.first().ok_or(PsiError::Truncated)?;
        Ok(Self {
            section_number: 0,
            last_section_number: 0,
            services: ordered
                .iter()
                .flat_map(|s| s.services.iter().cloned())
                .collect(),
            ..(*first).clone()
        })
    }

    /// The service with `service_id`, if listed.
    #[must_use]
    pub fn service(&self, service_id: u16) -> Option<&SdtService> {
        self.services.iter().find(|s| s.service_id == service_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Charset;

    // SDT written by ffmpeg defaults: tsid 1, onid 0xFF01, service 1, provider "FFmpeg",
    // name "Service01".
    const FFMPEG_SDT: &[u8] = &[
        0x42, 0xF0, 0x25, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xFF, 0x01, 0xFF, 0x00, 0x01, 0xFC, 0x80,
        0x14, 0x48, 0x12, 0x01, 0x06, 0x46, 0x46, 0x6D, 0x70, 0x65, 0x67, 0x09, 0x53, 0x65, 0x72,
        0x76, 0x69, 0x63, 0x65, 0x30, 0x31, 0x77, 0x7C, 0x43, 0xCA,
    ];

    fn service(id: u16, name: &str) -> SdtService {
        SdtService {
            service_id: id,
            eit_schedule: false,
            eit_present_following: true,
            running_status: running_status::RUNNING,
            free_ca_mode: false,
            descriptors: vec![
                KnownDescriptor::Service(ServiceDescriptor::new(
                    0x19,
                    "gammity",
                    name,
                    Charset::Utf8,
                ))
                .to_descriptor()
                .expect("descriptor"),
            ],
        }
    }

    #[test]
    fn ffmpeg_sdt_roundtrip() {
        let sdt = Sdt::parse(FFMPEG_SDT).expect("parse");
        assert!(sdt.actual);
        assert_eq!(sdt.transport_stream_id, 1);
        assert_eq!(sdt.original_network_id, 0xFF01);
        let s = &sdt.services[0];
        assert_eq!(s.service_id, 1);
        assert_eq!(s.running_status, running_status::RUNNING);
        assert!(!s.free_ca_mode);
        assert_eq!(s.name().as_deref(), Some("Service01"));
        assert_eq!(s.provider().as_deref(), Some("FFmpeg"));
        assert_eq!(sdt.to_section().expect("serialize"), FFMPEG_SDT);
    }

    #[test]
    fn other_and_flags_roundtrip() {
        let mut sdt = Sdt {
            actual: false,
            transport_stream_id: 7,
            original_network_id: 0x2210,
            version: 9,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            services: vec![service(5, "Één"), service(6, "Twee")],
        };
        sdt.services[1].free_ca_mode = true;
        sdt.services[1].eit_schedule = true;
        sdt.services[1].running_status = running_status::PAUSING;
        let bytes = sdt.to_section().expect("serialize");
        assert_eq!(bytes[0], TABLE_ID_SDT_OTHER);
        let back = Sdt::parse(&bytes).expect("parse");
        assert_eq!(back, sdt);
        assert_eq!(
            back.service(5).and_then(SdtService::name).as_deref(),
            Some("Één")
        );
    }

    #[test]
    fn split_and_merge() {
        let sdt = Sdt {
            actual: true,
            transport_stream_id: 1,
            original_network_id: 1,
            version: 3,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            services: (0..120)
                .map(|i| service(i, &format!("Channel number {i}")))
                .collect(),
        };
        let sections = sdt.to_sections().expect("split");
        assert!(sections.len() > 1);
        let parsed: Vec<Sdt> = sections
            .iter()
            .map(|s| {
                assert!(s.len() <= 1024);
                Sdt::parse(s).expect("parse")
            })
            .rev()
            .collect();
        assert_eq!(Sdt::merge(&parsed).expect("merge"), sdt);
        assert!(Sdt::merge(&parsed[1..]).is_err());
    }

    #[test]
    fn rejects_other_tables_and_truncation() {
        let mut pat_like = FFMPEG_SDT.to_vec();
        pat_like[0] = 0x00;
        assert!(matches!(
            Sdt::parse(&pat_like),
            Err(PsiError::CrcMismatch { .. })
        ));
        let body = LongSection {
            table_id: TABLE_ID_SDT_ACTUAL,
            private_indicator: true,
            table_id_extension: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body: &[0, 1, 0xFF, 0, 1, 0xFC, 0x80, 0x05, 0x48],
        };
        let mut out = Vec::new();
        body.write(MAX_PSI_SECTION_LENGTH, &mut out).expect("write");
        assert_eq!(Sdt::parse(&out), Err(PsiError::Truncated));
    }
}
