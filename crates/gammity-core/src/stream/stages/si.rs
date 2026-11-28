//! DVB SI of the input as seen by the selector: the SDT actual (to learn the service name,
//! provider, type and network id of the selected service) and the EIT (rewritten to the
//! outgoing ids when `psi.eit = "pass"`).
//!
//! Both work section by section, never per packet: a repeated SDT section costs a CRC
//! comparison; an EIT section is copied into a reused buffer, patched, and packetized into a
//! reused output buffer. Nothing allocates once the buffers have grown.

use gammity_ts::psi::{
    PID_EIT, TABLE_ID_EIT_PF_ACTUAL, TABLE_ID_EIT_SCHEDULE_ACTUAL, TABLE_ID_SDT_ACTUAL,
};
use gammity_ts::{Sdt, SectionAssembler, SectionPacketizer, TsPacket, crc32_mpeg2};

use crate::stream::stages::psi_builder::InputService;

/// Follows the SDT actual on PID 0x11 and remembers its sections (bounded by the SDT size).
#[derive(Debug, Default)]
pub(crate) struct SdtWatcher {
    asm: SectionAssembler,
    /// Per `section_number`: CRC and parsed section of the current table.
    sections: Vec<Option<(u32, Sdt)>>,
}

/// Most sections of one SDT that are remembered.
const MAX_SDT_SECTIONS: usize = 64;

impl SdtWatcher {
    /// Feeds one packet of PID 0x11. Returns true when a section changed.
    pub(crate) fn push(&mut self, pkt: &TsPacket<'_>) -> bool {
        let Self { asm, sections } = self;
        let mut changed = false;
        asm.push(pkt, |s| {
            if s.first() != Some(&TABLE_ID_SDT_ACTUAL) || s.len() < 12 {
                return;
            }
            let Some(crc_bytes) = s.last_chunk::<4>() else {
                return;
            };
            let crc = u32::from_be_bytes(*crc_bytes);
            let number = usize::from(s[6]);
            if number >= MAX_SDT_SECTIONS {
                return;
            }
            if sections
                .get(number)
                .and_then(Option::as_ref)
                .is_some_and(|(c, _)| *c == crc)
            {
                return;
            }
            let Ok(sdt) = Sdt::parse(s) else { return };
            let last = usize::from(sdt.last_section_number).min(MAX_SDT_SECTIONS - 1);
            sections.truncate(last + 1);
            if sections.len() <= number {
                sections.resize_with(number + 1, || None);
            }
            if let Some(slot) = sections.get_mut(number) {
                *slot = Some((crc, sdt));
            }
            changed = true;
        });
        changed
    }

    /// What the SDT says about `service_id`.
    pub(crate) fn service(&self, service_id: u16) -> Option<InputService> {
        self.sections
            .iter()
            .flatten()
            .find_map(|(_, sdt)| InputService::from_sdt(sdt, service_id))
    }

    /// Forgets everything (input switch).
    pub(crate) fn reset(&mut self) {
        self.asm.reset();
        self.sections.clear();
    }
}

/// The ids EIT sections of the selected service are rewritten to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EitIds {
    /// `service_id` of the selected program in the input.
    pub input_service: u16,
    /// Outgoing `service_id` (program number).
    pub service: u16,
    /// Outgoing `transport_stream_id`.
    pub tsid: u16,
    /// Outgoing `original_network_id`, when it is set.
    pub onid: Option<u16>,
}

/// True for EIT actual: present/following (0x4E) or schedule (0x50..=0x5F).
fn is_eit_actual(table_id: u8) -> bool {
    table_id == TABLE_ID_EIT_PF_ACTUAL
        || (TABLE_ID_EIT_SCHEDULE_ACTUAL..=TABLE_ID_EIT_SCHEDULE_ACTUAL + 0x0F).contains(&table_id)
}

/// Keeps only the EIT actual of the selected service and rewrites its ids. EIT other and EIT
/// of other services (an MPTS carries one per service) are dropped.
#[derive(Debug)]
pub(crate) struct EitRewriter {
    asm: SectionAssembler,
    packetizer: SectionPacketizer,
    cc: u8,
    section: Vec<u8>,
    out: Vec<u8>,
}

impl Default for EitRewriter {
    fn default() -> Self {
        Self {
            asm: SectionAssembler::new(),
            // PID 0x12 is always valid.
            packetizer: SectionPacketizer::new(PID_EIT)
                .unwrap_or_else(|_| unreachable!("PID 0x12 is valid")),
            cc: 0,
            section: Vec::new(),
            out: Vec::new(),
        }
    }
}

impl EitRewriter {
    /// Feeds one packet of PID 0x12 and returns the packets to send (possibly none).
    pub(crate) fn push(&mut self, pkt: &TsPacket<'_>, ids: EitIds) -> &[u8] {
        let Self {
            asm,
            packetizer,
            cc,
            section,
            out,
        } = self;
        out.clear();
        asm.push(pkt, |s| {
            // Header (14 bytes) plus CRC.
            if s.len() < 18 || !s.first().copied().is_some_and(is_eit_actual) {
                return;
            }
            if u16::from_be_bytes([s[3], s[4]]) != ids.input_service {
                return;
            }
            let body = s.len() - 4;
            if crc32_mpeg2(&s[..body]).to_be_bytes() != s[body..] {
                return;
            }
            section.clear();
            section.extend_from_slice(s);
            section[3..5].copy_from_slice(&ids.service.to_be_bytes());
            section[8..10].copy_from_slice(&ids.tsid.to_be_bytes());
            if let Some(onid) = ids.onid {
                section[10..12].copy_from_slice(&onid.to_be_bytes());
            }
            let crc = crc32_mpeg2(&section[..body]);
            section[body..].copy_from_slice(&crc.to_be_bytes());
            *cc = packetizer.packetize(section, *cc, out);
        });
        out
    }

    /// Forgets a partial section (input switch). The output counter keeps counting.
    pub(crate) fn reset(&mut self) {
        self.asm.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::TS_PACKET_SIZE;
    use gammity_ts::{Eit, EitEvent};

    fn eit(table_id: u8, service_id: u16) -> Vec<u8> {
        Eit {
            table_id,
            service_id,
            version: 3,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            transport_stream_id: 1,
            original_network_id: 2,
            segment_last_section_number: 0,
            last_table_id: table_id,
            events: vec![EitEvent::new(1_700_000_000, 1800, Vec::new())],
        }
        .to_section()
        .expect("eit")
    }

    fn feed(r: &mut EitRewriter, section: &[u8], ids: EitIds) -> Vec<Eit> {
        let mut packets = Vec::new();
        // Every call starts a new input counter at 0.
        r.reset();
        SectionPacketizer::new(PID_EIT)
            .unwrap()
            .packetize(section, 0, &mut packets);
        let mut out = Vec::new();
        for raw in packets.as_chunks::<TS_PACKET_SIZE>().0 {
            out.extend_from_slice(r.push(&TsPacket::new(raw), ids));
        }
        let mut asm = SectionAssembler::new();
        let mut eits = Vec::new();
        for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
            asm.push(&TsPacket::new(raw), |s| {
                eits.push(Eit::parse(s).expect("CRC"))
            });
        }
        eits
    }

    #[test]
    fn rewrites_own_service_and_drops_the_rest() {
        let ids = EitIds {
            input_service: 10,
            service: 77,
            tsid: 500,
            onid: Some(9),
        };
        let mut r = EitRewriter::default();
        let got = feed(&mut r, &eit(0x4E, 10), ids);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].service_id, got[0].transport_stream_id), (77, 500));
        assert_eq!(got[0].original_network_id, 9);
        assert_eq!(got[0].events.len(), 1);
        // Schedule actual passes too; other services and EIT other do not.
        assert_eq!(feed(&mut r, &eit(0x50, 10), ids).len(), 1);
        assert!(feed(&mut r, &eit(0x4E, 11), ids).is_empty());
        assert!(feed(&mut r, &eit(0x4F, 10), ids).is_empty());
        assert!(feed(&mut r, &eit(0x60, 10), ids).is_empty());
    }
}
