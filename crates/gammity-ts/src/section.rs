//! PSI/SI sections: reassembly from packets, packetization, and the generic long-form header.
//!
//! - [`SectionAssembler`] rebuilds complete sections from the packets of one PID.
//! - [`SectionPacketizer`] splits sections into TS packets.
//! - [`LongSection`] parses and writes the `section_syntax_indicator = 1` header and CRC that
//!   PAT, PMT and most SI tables share.

use crate::crc::crc32_mpeg2;
use crate::packet::{PID_MAX, PacketError, SYNC_BYTE, TS_PACKET_SIZE, TsPacket};
use crate::psi::PsiError;

/// Largest `section_length` value allowed for private sections (total size 4096 bytes).
pub const MAX_SECTION_LENGTH: usize = 4093;
/// Largest `section_length` value allowed for PSI tables such as PAT and PMT.
pub const MAX_PSI_SECTION_LENGTH: usize = 1021;
/// Size of the short section header (`table_id` + flags/length).
pub const SHORT_HEADER_LEN: usize = 3;
/// Size of the long section header (short header + extension, version, section numbers).
pub const LONG_HEADER_LEN: usize = 8;
/// Size of the trailing CRC.
pub const CRC_LEN: usize = 4;

/// Reads the 12-bit `section_length` from the first three bytes of a section.
#[must_use]
pub fn section_length(header: &[u8]) -> Option<usize> {
    let hi = *header.get(1)?;
    let lo = *header.get(2)?;
    Some((usize::from(hi & 0x0F) << 8) | usize::from(lo))
}

/// Reassembles PSI/SI sections from the TS packets of a single PID.
///
/// Handles the `pointer_field`, several sections in one packet, sections that span several
/// packets, `0xFF` stuffing after the last section, duplicate packets and continuity-counter
/// breaks (which discard a partially collected section). Emitted sections are complete
/// (`table_id` up to and including the CRC, if any) but their CRC is not checked here; use
/// [`LongSection::parse`] or a table parser for that.
#[derive(Debug)]
pub struct SectionAssembler {
    buf: Vec<u8>,
    /// Whether `buf` holds the beginning of a section that is not complete yet.
    active: bool,
    last_cc: Option<u8>,
    discontinuities: u64,
    errors: u64,
}

impl Default for SectionAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl SectionAssembler {
    /// Creates an empty assembler. Does not allocate: the 4 KiB section buffer is reserved
    /// once, when the first section starts, so idle assemblers (programs that never send a
    /// PMT) cost nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            active: false,
            last_cc: None,
            discontinuities: 0,
            errors: 0,
        }
    }

    /// Number of continuity-counter breaks seen.
    #[must_use]
    pub fn discontinuities(&self) -> u64 {
        self.discontinuities
    }

    /// Number of malformed packets or sections that were discarded.
    #[must_use]
    pub fn errors(&self) -> u64 {
        self.errors
    }

    /// Discards any partial section and forgets the continuity counter.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.active = false;
        self.last_cc = None;
    }

    fn drop_partial(&mut self) {
        self.buf.clear();
        self.active = false;
    }

    /// Feeds one packet of this PID and calls `emit` for every section it completes.
    pub fn push<F: FnMut(&[u8])>(&mut self, packet: &TsPacket<'_>, mut emit: F) {
        if packet.tei() || packet.is_scrambled() {
            self.drop_partial();
            return;
        }
        // Packets without payload do not advance the continuity counter.
        let Some(payload) = packet.payload() else {
            return;
        };

        let cc = packet.cc();
        let discontinuity = packet.discontinuity();
        if let Some(last) = self.last_cc {
            if cc == last && !discontinuity {
                // Duplicate packet: ignore.
                return;
            }
            if cc != (last + 1) & 0x0F && !discontinuity {
                self.discontinuities += 1;
                self.drop_partial();
            }
        }
        self.last_cc = Some(cc);

        if !packet.pusi() {
            if self.active {
                // A section never starts in a packet without PUSI; the rest is stuffing.
                self.feed(payload, &mut emit);
            }
            return;
        }

        let Some((&pointer, rest)) = payload.split_first() else {
            return;
        };
        let Some((tail, mut cur)) = rest.split_at_checked(usize::from(pointer)) else {
            self.errors += 1;
            self.drop_partial();
            return;
        };
        if self.active {
            self.feed(tail, &mut emit);
            if self.active {
                // The previous section ended before it was complete.
                self.errors += 1;
                self.drop_partial();
            }
        }
        while let Some(&first) = cur.first() {
            if first == 0xFF {
                break; // stuffing
            }
            if self.buf.capacity() == 0 {
                // One allocation for the life of the assembler; the buffer never grows past it.
                self.buf
                    .reserve_exact(SHORT_HEADER_LEN + MAX_SECTION_LENGTH);
            }
            self.buf.clear();
            self.active = true;
            let used = self.feed(cur, &mut emit);
            cur = cur.get(used..).unwrap_or_default();
            if self.active {
                break; // continues in the next packet
            }
        }
    }

    /// Appends bytes to the current section; returns how many bytes of `bytes` were used.
    fn feed<F: FnMut(&[u8])>(&mut self, bytes: &[u8], emit: &mut F) -> usize {
        let mut used = 0;
        if self.buf.len() < SHORT_HEADER_LEN {
            let n = (SHORT_HEADER_LEN - self.buf.len()).min(bytes.len());
            self.buf
                .extend_from_slice(bytes.get(..n).unwrap_or_default());
            used = n;
            if self.buf.len() < SHORT_HEADER_LEN {
                return used;
            }
        }
        let Some(len) = section_length(&self.buf).filter(|&l| l <= MAX_SECTION_LENGTH) else {
            // Unusable length: we cannot know where the next section starts.
            self.errors += 1;
            self.drop_partial();
            return bytes.len();
        };
        let total = SHORT_HEADER_LEN + len;
        let remaining = bytes.get(used..).unwrap_or_default();
        let n = total.saturating_sub(self.buf.len()).min(remaining.len());
        self.buf
            .extend_from_slice(remaining.get(..n).unwrap_or_default());
        used += n;
        if self.buf.len() == total {
            emit(&self.buf);
            self.active = false;
        }
        used
    }
}

/// Splits sections into TS packets for one PID.
///
/// Every section starts in a new packet (with `pointer_field = 0`); the unused part of the
/// last packet of a section is filled with `0xFF`. The caller supplies the continuity counter
/// to start with and gets the counter for the next packet back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionPacketizer {
    pid: u16,
}

impl SectionPacketizer {
    /// Creates a packetizer for `pid`.
    pub fn new(pid: u16) -> Result<Self, PacketError> {
        if pid > PID_MAX {
            return Err(PacketError::InvalidPid(pid));
        }
        Ok(Self { pid })
    }

    /// The PID packets are written on.
    #[must_use]
    pub fn pid(&self) -> u16 {
        self.pid
    }

    /// Number of packets needed for a section of `len` bytes.
    #[must_use]
    pub fn packet_count(len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        // One pointer byte plus the section, spread over 184-byte payloads.
        (len + 1).div_ceil(TS_PACKET_SIZE - 4)
    }

    /// Appends the packets for `section` to `out` and returns the next continuity counter.
    ///
    /// An empty section produces no packets.
    pub fn packetize(&self, section: &[u8], cc: u8, out: &mut Vec<u8>) -> u8 {
        let mut cc = cc & 0x0F;
        let mut rest = section;
        let mut first = true;
        out.reserve(Self::packet_count(section.len()) * TS_PACKET_SIZE);
        while !rest.is_empty() {
            let pusi = if first { 0x40 } else { 0x00 };
            out.extend_from_slice(&[
                SYNC_BYTE,
                pusi | ((self.pid >> 8) as u8 & 0x1F),
                self.pid as u8,
                0x10 | cc,
            ]);
            let mut room = TS_PACKET_SIZE - 4;
            if first {
                out.push(0x00); // pointer_field
                room -= 1;
                first = false;
            }
            let (now, later) = rest.split_at(room.min(rest.len()));
            out.extend_from_slice(now);
            out.resize(out.len() + (room - now.len()), 0xFF);
            rest = later;
            cc = (cc + 1) & 0x0F;
        }
        cc
    }

    /// Packetizes several sections in order; returns the next continuity counter.
    pub fn packetize_all<'s, I>(&self, sections: I, cc: u8, out: &mut Vec<u8>) -> u8
    where
        I: IntoIterator<Item = &'s [u8]>,
    {
        sections
            .into_iter()
            .fold(cc, |cc, section| self.packetize(section, cc, out))
    }
}

/// A parsed long-form section (`section_syntax_indicator = 1`) with a verified CRC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongSection<'a> {
    /// `table_id`.
    pub table_id: u8,
    /// The bit after `section_syntax_indicator` (`'0'` for PSI, `private_indicator` otherwise).
    pub private_indicator: bool,
    /// `table_id_extension` (transport_stream_id for PAT, program_number for PMT, ...).
    pub table_id_extension: u16,
    /// 5-bit `version_number`.
    pub version: u8,
    /// `current_next_indicator`.
    pub current_next: bool,
    /// `section_number`.
    pub section_number: u8,
    /// `last_section_number`.
    pub last_section_number: u8,
    /// Table-specific bytes between the header and the CRC.
    pub body: &'a [u8],
}

impl<'a> LongSection<'a> {
    /// Parses a complete section. `section` must be exactly `3 + section_length` bytes long
    /// (trailing bytes are rejected) and the CRC must match.
    pub fn parse(section: &'a [u8]) -> Result<Self, PsiError> {
        let len = section_length(section).ok_or(PsiError::Truncated)?;
        let total = SHORT_HEADER_LEN + len;
        if section.len() < total {
            return Err(PsiError::Truncated);
        }
        if section.len() > total {
            return Err(PsiError::LengthMismatch);
        }
        if section.get(1).is_some_and(|b1| b1 & 0x80 == 0) {
            return Err(PsiError::NotLongSection);
        }
        if total < LONG_HEADER_LEN + CRC_LEN {
            return Err(PsiError::Truncated);
        }
        let header = section.get(..LONG_HEADER_LEN).ok_or(PsiError::Truncated)?;
        let [
            table_id,
            b1,
            _,
            ext_hi,
            ext_lo,
            b5,
            section_number,
            last_section_number,
        ] = <[u8; LONG_HEADER_LEN]>::try_from(header).map_err(|_| PsiError::Truncated)?;
        let (data, crc_bytes) = section.split_at(total - CRC_LEN);
        let stored = u32::from_be_bytes(
            <[u8; CRC_LEN]>::try_from(crc_bytes).map_err(|_| PsiError::Truncated)?,
        );
        let computed = crc32_mpeg2(data);
        if stored != computed {
            return Err(PsiError::CrcMismatch { stored, computed });
        }
        Ok(Self {
            table_id,
            private_indicator: b1 & 0x40 != 0,
            table_id_extension: u16::from_be_bytes([ext_hi, ext_lo]),
            version: (b5 >> 1) & 0x1F,
            current_next: b5 & 0x01 != 0,
            section_number,
            last_section_number,
            body: data.get(LONG_HEADER_LEN..).unwrap_or_default(),
        })
    }

    /// Writes the section (header, body, CRC) to `out`, with all reserved bits set to 1.
    ///
    /// Fails if the resulting `section_length` exceeds `max_section_length`.
    pub fn write(&self, max_section_length: usize, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let section_length = LONG_HEADER_LEN - SHORT_HEADER_LEN + self.body.len() + CRC_LEN;
        if section_length > max_section_length.min(MAX_SECTION_LENGTH) {
            return Err(PsiError::TooLong(section_length));
        }
        let start = out.len();
        let ext = self.table_id_extension.to_be_bytes();
        out.extend_from_slice(&[
            self.table_id,
            0x80 | (u8::from(self.private_indicator) << 6) | 0x30 | (section_length >> 8) as u8,
            section_length as u8,
            ext[0],
            ext[1],
            0xC0 | ((self.version & 0x1F) << 1) | u8::from(self.current_next),
            self.section_number,
            self.last_section_number,
        ]);
        out.extend_from_slice(self.body);
        let crc = crc32_mpeg2(out.get(start..).unwrap_or_default());
        out.extend_from_slice(&crc.to_be_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_section(table_id: u8, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        LongSection {
            table_id,
            private_indicator: false,
            table_id_extension: 0x1234,
            version: 3,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            body,
        }
        .write(MAX_SECTION_LENGTH, &mut out)
        .expect("write");
        out
    }

    fn assemble(packets: &[u8]) -> (Vec<Vec<u8>>, SectionAssembler) {
        let mut asm = SectionAssembler::new();
        let mut out = Vec::new();
        for chunk in packets.as_chunks::<TS_PACKET_SIZE>().0.iter() {
            let pkt = TsPacket::from_slice(chunk).expect("packet");
            asm.push(&pkt, |s| out.push(s.to_vec()));
        }
        (out, asm)
    }

    fn raw_packet(pid: u16, cc: u8, pusi: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![
            SYNC_BYTE,
            (if pusi { 0x40 } else { 0 }) | (pid >> 8) as u8,
            pid as u8,
            0x10 | (cc & 0xF),
        ];
        p.extend_from_slice(payload);
        p.resize(TS_PACKET_SIZE, 0xFF);
        p
    }

    #[test]
    fn assembler_allocates_only_when_a_section_starts() {
        let asm = SectionAssembler::new();
        assert_eq!(asm.buf.capacity(), 0);
        // A packet without PUSI on an idle assembler starts nothing.
        let (out, asm) = assemble(&raw_packet(0x100, 0, false, &[1, 2, 3]));
        assert!(out.is_empty());
        assert_eq!(asm.buf.capacity(), 0);
        let s = long_section(0x42, &[1, 2, 3]);
        let mut payload = vec![0];
        payload.extend_from_slice(&s);
        let (out, asm) = assemble(&raw_packet(0x100, 0, true, &payload));
        assert_eq!(out, vec![s]);
        assert!(asm.buf.capacity() >= SHORT_HEADER_LEN + MAX_SECTION_LENGTH);
    }

    #[test]
    fn long_section_roundtrip() {
        let s = long_section(0x42, &[1, 2, 3, 4, 5]);
        let parsed = LongSection::parse(&s).expect("parse");
        assert_eq!(parsed.table_id, 0x42);
        assert_eq!(parsed.table_id_extension, 0x1234);
        assert_eq!(parsed.version, 3);
        assert!(parsed.current_next);
        assert_eq!(parsed.body, &[1, 2, 3, 4, 5]);
        let mut again = Vec::new();
        parsed.write(MAX_SECTION_LENGTH, &mut again).expect("write");
        assert_eq!(again, s);
    }

    #[test]
    fn long_section_rejects_bad_input() {
        let mut s = long_section(0x02, &[9; 10]);
        assert_eq!(LongSection::parse(&s[..5]), Err(PsiError::Truncated));
        let mut longer = s.clone();
        longer.push(0);
        assert_eq!(LongSection::parse(&longer), Err(PsiError::LengthMismatch));
        let last = s.len() - 1;
        s[last] ^= 0x01;
        assert!(matches!(
            LongSection::parse(&s),
            Err(PsiError::CrcMismatch { .. })
        ));
        // Short-form section.
        let short = [0x70, 0x30, 0x05, 1, 2, 3, 4, 5];
        assert_eq!(LongSection::parse(&short), Err(PsiError::NotLongSection));
    }

    #[test]
    fn single_packet_section() {
        let s = long_section(0x02, &[0xAA; 20]);
        let mut pkts = Vec::new();
        let next = SectionPacketizer::new(0x100)
            .expect("pid")
            .packetize(&s, 14, &mut pkts);
        assert_eq!(next, 15);
        assert_eq!(pkts.len(), TS_PACKET_SIZE);
        assert!(pkts[5 + s.len()..].iter().all(|&b| b == 0xFF));
        let (sections, asm) = assemble(&pkts);
        assert_eq!(sections, vec![s]);
        assert_eq!(asm.errors(), 0);
    }

    #[test]
    fn multi_packet_section_and_cc_wrap() {
        let body: Vec<u8> = (0..900u32).map(|i| (i % 251) as u8).collect();
        let s = long_section(0x02, &body);
        let mut pkts = Vec::new();
        let next = SectionPacketizer::new(0x1FFE)
            .expect("pid")
            .packetize(&s, 14, &mut pkts);
        let count = SectionPacketizer::packet_count(s.len());
        assert_eq!(pkts.len(), count * TS_PACKET_SIZE);
        assert_eq!(next, ((14 + count) % 16) as u8);
        let (sections, asm) = assemble(&pkts);
        assert_eq!(sections, vec![s]);
        assert_eq!(asm.discontinuities(), 0);
    }

    #[test]
    fn several_sections_in_one_packet() {
        let a = long_section(0x02, &[1; 10]);
        let b = long_section(0x02, &[2; 12]);
        let mut payload = vec![0u8];
        payload.extend_from_slice(&a);
        payload.extend_from_slice(&b);
        let (sections, _) = assemble(&raw_packet(0x20, 0, true, &payload));
        assert_eq!(sections, vec![a, b]);
    }

    #[test]
    fn pointer_field_completes_previous_section() {
        let a = long_section(0x02, &[7; 300]);
        let b = long_section(0x02, &[8; 30]);
        // First packet: start of `a`.
        let first_len = TS_PACKET_SIZE - 5;
        let mut p1 = vec![0u8];
        p1.extend_from_slice(&a[..first_len]);
        // Second packet: PUSI with pointer to the end of `a`, then `b`.
        let tail = &a[first_len..];
        let mut p2 = vec![tail.len() as u8];
        p2.extend_from_slice(tail);
        p2.extend_from_slice(&b);
        let mut pkts = raw_packet(0x20, 5, true, &p1);
        pkts.extend(raw_packet(0x20, 6, true, &p2));
        let (sections, asm) = assemble(&pkts);
        assert_eq!(sections, vec![a, b]);
        assert_eq!(asm.errors(), 0);
    }

    #[test]
    fn cc_break_discards_partial_section() {
        let body = vec![0x11; 400];
        let s = long_section(0x02, &body);
        let mut pkts = Vec::new();
        let p = SectionPacketizer::new(0x30).expect("pid");
        p.packetize(&s, 0, &mut pkts);
        // Drop the second packet of three.
        let mut broken = pkts[..TS_PACKET_SIZE].to_vec();
        broken.extend_from_slice(&pkts[2 * TS_PACKET_SIZE..]);
        // Followed by an intact copy.
        p.packetize(&s, 3, &mut broken);
        let (sections, asm) = assemble(&broken);
        assert_eq!(sections, vec![s]);
        assert_eq!(asm.discontinuities(), 1);
    }

    #[test]
    fn duplicate_packets_are_ignored() {
        let s = long_section(0x02, &[0x22; 250]);
        let mut pkts = Vec::new();
        SectionPacketizer::new(0x30)
            .expect("pid")
            .packetize(&s, 0, &mut pkts);
        let mut dup = pkts[..TS_PACKET_SIZE].to_vec();
        dup.extend_from_slice(&pkts[..TS_PACKET_SIZE]);
        dup.extend_from_slice(&pkts[TS_PACKET_SIZE..]);
        let (sections, asm) = assemble(&dup);
        assert_eq!(sections, vec![s]);
        assert_eq!(asm.discontinuities(), 0);
    }

    #[test]
    fn bad_pointer_and_length_are_errors() {
        let (sections, asm) = assemble(&raw_packet(0x20, 0, true, &[200, 1, 2, 3]));
        assert!(sections.is_empty());
        assert_eq!(asm.errors(), 1);

        // section_length 0xFFF > 4093
        let (sections, asm) = assemble(&raw_packet(0x20, 0, true, &[0, 0x02, 0xBF, 0xFF, 1]));
        assert!(sections.is_empty());
        assert_eq!(asm.errors(), 1);
    }

    #[test]
    fn joins_mid_section_and_ignores_until_pusi() {
        let s = long_section(0x02, &[0x33; 400]);
        let mut pkts = Vec::new();
        SectionPacketizer::new(0x30)
            .expect("pid")
            .packetize(&s, 0, &mut pkts);
        let (sections, _) = assemble(&pkts[TS_PACKET_SIZE..]);
        assert!(sections.is_empty());
    }

    #[test]
    fn packetize_all_and_empty() {
        let p = SectionPacketizer::new(0).expect("pid");
        let mut out = Vec::new();
        assert_eq!(p.packetize(&[], 7, &mut out), 7);
        assert!(out.is_empty());
        let a = long_section(0, &[1]);
        let b = long_section(0, &[2]);
        let next = p.packetize_all([a.as_slice(), b.as_slice()], 15, &mut out);
        assert_eq!(next, 1);
        assert_eq!(assemble(&out).0, vec![a, b]);
        assert!(SectionPacketizer::new(0x2000).is_err());
    }
}
