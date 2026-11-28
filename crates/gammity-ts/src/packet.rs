//! Zero-copy view on a single 188-byte TS packet, plus in-place mutators.
//!
//! [`TsPacket`] never allocates and never panics: accessors that depend on a well-formed
//! adaptation field return `Option`. The mutators work on `&mut [u8]` so they can be used
//! directly on a region of a larger buffer (for example a `BytesMut` slab).

use std::fmt;

use crate::pcr::Pcr;

/// Size of a TS packet in bytes.
pub const TS_PACKET_SIZE: usize = 188;
/// The sync byte every TS packet starts with.
pub const SYNC_BYTE: u8 = 0x47;
/// PID of the program association table.
pub const PID_PAT: u16 = 0x0000;
/// PID of the conditional access table.
pub const PID_CAT: u16 = 0x0001;
/// PID of null (stuffing) packets.
pub const PID_NULL: u16 = 0x1FFF;
/// Largest valid PID value.
pub const PID_MAX: u16 = 0x1FFF;

/// Error returned by the packet mutators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError {
    /// The buffer is shorter than one TS packet.
    TooShort,
    /// The PID is larger than `0x1FFF`.
    InvalidPid(u16),
}

impl fmt::Display for PacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "buffer shorter than a TS packet"),
            Self::InvalidPid(pid) => write!(f, "PID {pid:#06x} out of range"),
        }
    }
}

impl std::error::Error for PacketError {}

/// The two `adaptation_field_control` bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdaptationFieldControl {
    /// `00`: reserved; decoders discard such packets.
    Reserved,
    /// `01`: payload only.
    PayloadOnly,
    /// `10`: adaptation field only, no payload.
    AdaptationOnly,
    /// `11`: adaptation field followed by payload.
    AdaptationAndPayload,
}

impl AdaptationFieldControl {
    /// Decodes the two-bit field value.
    #[must_use]
    pub fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            0b01 => Self::PayloadOnly,
            0b10 => Self::AdaptationOnly,
            0b11 => Self::AdaptationAndPayload,
            _ => Self::Reserved,
        }
    }

    /// Whether an adaptation field is present.
    #[must_use]
    pub fn has_adaptation(self) -> bool {
        matches!(self, Self::AdaptationOnly | Self::AdaptationAndPayload)
    }

    /// Whether a payload is present.
    #[must_use]
    pub fn has_payload(self) -> bool {
        matches!(self, Self::PayloadOnly | Self::AdaptationAndPayload)
    }
}

/// Read-only view on one TS packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TsPacket<'a> {
    bytes: &'a [u8; TS_PACKET_SIZE],
}

impl<'a> TsPacket<'a> {
    /// Wraps a 188-byte array. Does not validate the sync byte; see [`TsPacket::has_sync`].
    #[must_use]
    pub fn new(bytes: &'a [u8; TS_PACKET_SIZE]) -> Self {
        Self { bytes }
    }

    /// Wraps the first 188 bytes of `bytes`, or returns `None` if it is too short.
    #[must_use]
    pub fn from_slice(bytes: &'a [u8]) -> Option<Self> {
        let head = bytes.get(..TS_PACKET_SIZE)?;
        let arr: &[u8; TS_PACKET_SIZE] = head.try_into().ok()?;
        Some(Self { bytes: arr })
    }

    /// The raw packet bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &'a [u8; TS_PACKET_SIZE] {
        self.bytes
    }

    /// Whether the first byte is the sync byte `0x47`.
    #[must_use]
    pub fn has_sync(&self) -> bool {
        self.bytes[0] == SYNC_BYTE
    }

    /// `transport_error_indicator`.
    #[must_use]
    pub fn tei(&self) -> bool {
        self.bytes[1] & 0x80 != 0
    }

    /// `payload_unit_start_indicator`.
    #[must_use]
    pub fn pusi(&self) -> bool {
        self.bytes[1] & 0x40 != 0
    }

    /// `transport_priority`.
    #[must_use]
    pub fn priority(&self) -> bool {
        self.bytes[1] & 0x20 != 0
    }

    /// The 13-bit PID.
    #[must_use]
    pub fn pid(&self) -> u16 {
        (u16::from(self.bytes[1] & 0x1F) << 8) | u16::from(self.bytes[2])
    }

    /// `transport_scrambling_control` (0 = not scrambled).
    #[must_use]
    pub fn scrambling(&self) -> u8 {
        self.bytes[3] >> 6
    }

    /// Whether the packet is marked as scrambled.
    #[must_use]
    pub fn is_scrambled(&self) -> bool {
        self.scrambling() != 0
    }

    /// `adaptation_field_control`.
    #[must_use]
    pub fn afc(&self) -> AdaptationFieldControl {
        AdaptationFieldControl::from_bits(self.bytes[3] >> 4)
    }

    /// The 4-bit `continuity_counter`.
    #[must_use]
    pub fn cc(&self) -> u8 {
        self.bytes[3] & 0x0F
    }

    /// Whether the header signals a payload (independent of adaptation field validity).
    #[must_use]
    pub fn has_payload(&self) -> bool {
        self.afc().has_payload()
    }

    /// The adaptation field, if signalled and its length is valid for the AFC value.
    #[must_use]
    pub fn adaptation_field(&self) -> Option<AdaptationField<'a>> {
        let afc = self.afc();
        if !afc.has_adaptation() {
            return None;
        }
        let len = usize::from(self.bytes[4]);
        let valid = match afc {
            AdaptationFieldControl::AdaptationOnly => len == 183,
            _ => len <= 182,
        };
        if !valid {
            return None;
        }
        let data = self.bytes.get(5..5 + len)?;
        Some(AdaptationField { data })
    }

    /// The payload bytes, if signalled and the adaptation field leaves room for them.
    ///
    /// For AFC `11` the adaptation field must be 0..=182 bytes long, so a returned payload is
    /// always at least one byte.
    #[must_use]
    pub fn payload(&self) -> Option<&'a [u8]> {
        match self.afc() {
            AdaptationFieldControl::PayloadOnly => self.bytes.get(4..),
            AdaptationFieldControl::AdaptationAndPayload => {
                let len = usize::from(self.bytes[4]);
                if len > 182 {
                    return None;
                }
                self.bytes.get(5 + len..)
            }
            _ => None,
        }
    }

    /// The PCR from the adaptation field, if present.
    #[must_use]
    pub fn pcr(&self) -> Option<Pcr> {
        self.adaptation_field()?.pcr()
    }

    /// Whether the adaptation field has `discontinuity_indicator` set.
    #[must_use]
    pub fn discontinuity(&self) -> bool {
        self.adaptation_field().is_some_and(|af| af.discontinuity())
    }
}

/// Read-only view on the adaptation field of a packet (the bytes after the length byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptationField<'a> {
    data: &'a [u8],
}

impl<'a> AdaptationField<'a> {
    /// `adaptation_field_length` (number of bytes after the length byte).
    #[must_use]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Whether the adaptation field is empty (length 0, only used for one-byte stuffing).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// The raw bytes after the length byte (starting with the flags byte, if any).
    #[must_use]
    pub fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    fn flags(&self) -> u8 {
        self.data.first().copied().unwrap_or(0)
    }

    /// `discontinuity_indicator`.
    #[must_use]
    pub fn discontinuity(&self) -> bool {
        self.flags() & 0x80 != 0
    }

    /// `random_access_indicator`.
    #[must_use]
    pub fn random_access(&self) -> bool {
        self.flags() & 0x40 != 0
    }

    /// `elementary_stream_priority_indicator`.
    #[must_use]
    pub fn es_priority(&self) -> bool {
        self.flags() & 0x20 != 0
    }

    /// `PCR_flag`.
    #[must_use]
    pub fn has_pcr(&self) -> bool {
        self.flags() & 0x10 != 0
    }

    /// `OPCR_flag`.
    #[must_use]
    pub fn has_opcr(&self) -> bool {
        self.flags() & 0x08 != 0
    }

    /// `splicing_point_flag`.
    #[must_use]
    pub fn has_splice_countdown(&self) -> bool {
        self.flags() & 0x04 != 0
    }

    /// The PCR, if flagged and complete.
    #[must_use]
    pub fn pcr(&self) -> Option<Pcr> {
        if !self.has_pcr() {
            return None;
        }
        let raw: &[u8; 6] = self.data.get(1..7)?.try_into().ok()?;
        Some(Pcr::from_bytes(raw))
    }

    /// The OPCR, if flagged and complete.
    #[must_use]
    pub fn opcr(&self) -> Option<Pcr> {
        if !self.has_opcr() {
            return None;
        }
        let start = if self.has_pcr() { 7 } else { 1 };
        let raw: &[u8; 6] = self.data.get(start..start + 6)?.try_into().ok()?;
        Some(Pcr::from_bytes(raw))
    }
}

fn header_mut(packet: &mut [u8]) -> Result<&mut [u8; TS_PACKET_SIZE], PacketError> {
    packet
        .get_mut(..TS_PACKET_SIZE)
        .and_then(|p| <&mut [u8; TS_PACKET_SIZE]>::try_from(p).ok())
        .ok_or(PacketError::TooShort)
}

/// Rewrites the PID of the packet at the start of `packet`.
pub fn set_pid(packet: &mut [u8], pid: u16) -> Result<(), PacketError> {
    if pid > PID_MAX {
        return Err(PacketError::InvalidPid(pid));
    }
    let p = header_mut(packet)?;
    p[1] = (p[1] & 0xE0) | ((pid >> 8) as u8 & 0x1F);
    p[2] = pid as u8;
    Ok(())
}

/// Rewrites the continuity counter (only the low 4 bits of `cc` are used).
pub fn set_cc(packet: &mut [u8], cc: u8) -> Result<(), PacketError> {
    let p = header_mut(packet)?;
    p[3] = (p[3] & 0xF0) | (cc & 0x0F);
    Ok(())
}

/// Sets or clears the `discontinuity_indicator` of an existing adaptation field.
///
/// Returns `Ok(false)` if the packet has no adaptation field with a flags byte, in which case
/// nothing is changed.
pub fn set_discontinuity(packet: &mut [u8], on: bool) -> Result<bool, PacketError> {
    let p = header_mut(packet)?;
    let afc = AdaptationFieldControl::from_bits(p[3] >> 4);
    if !afc.has_adaptation() || p[4] == 0 || p[4] > 183 {
        return Ok(false);
    }
    if on {
        p[5] |= 0x80;
    } else {
        p[5] &= 0x7F;
    }
    Ok(true)
}

/// Overwrites the PCR of a packet that already carries one.
///
/// Returns `Ok(false)` (and changes nothing) if the packet has no adaptation field with the
/// `PCR_flag` set.
pub fn set_pcr(packet: &mut [u8], pcr: Pcr) -> Result<bool, PacketError> {
    let p = header_mut(packet)?;
    if TsPacket::new(p)
        .adaptation_field()
        .is_none_or(|af| !af.has_pcr())
    {
        return Ok(false);
    }
    p[6..12].copy_from_slice(&pcr.to_bytes());
    Ok(true)
}

/// Builds a packet with only an adaptation field that has `discontinuity_indicator = 1`.
///
/// Such a packet carries no payload, so it does not advance the continuity counter: `cc` must
/// be the counter of the *previous* packet on this PID. The rest of the adaptation field is
/// stuffed with `0xFF`.
pub fn discontinuity_packet(pid: u16, cc: u8) -> Result<[u8; TS_PACKET_SIZE], PacketError> {
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    write_discontinuity_packet(&mut p, pid, cc)?;
    Ok(p)
}

/// Writes a discontinuity-only packet (see [`discontinuity_packet`]) into `packet`.
pub fn write_discontinuity_packet(packet: &mut [u8], pid: u16, cc: u8) -> Result<(), PacketError> {
    if pid > PID_MAX {
        return Err(PacketError::InvalidPid(pid));
    }
    let p = header_mut(packet)?;
    p[0] = SYNC_BYTE;
    p[1] = (pid >> 8) as u8 & 0x1F;
    p[2] = pid as u8;
    p[3] = 0x20 | (cc & 0x0F);
    p[4] = 183;
    p[5] = 0x80;
    p[6..].fill(0xFF);
    Ok(())
}

/// Writes a null packet (PID `0x1FFF`, payload of `0xFF`) into `packet`.
pub fn write_null_packet(packet: &mut [u8]) -> Result<(), PacketError> {
    let p = header_mut(packet)?;
    p[0] = SYNC_BYTE;
    p[1] = 0x1F;
    p[2] = 0xFF;
    p[3] = 0x10;
    p[4..].fill(0xFF);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_pcr_rewrites_only_pcr_packets() {
        // Adaptation field of 7 bytes: flags with PCR_flag, then the PCR.
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[..4].copy_from_slice(&[SYNC_BYTE, 0x01, 0x00, 0x30]);
        p[4] = 7;
        p[5] = 0x10;
        let pcr = Pcr::from_27mhz(123_456_789);
        assert!(set_pcr(&mut p, pcr).unwrap());
        assert_eq!(TsPacket::new(&p).pcr(), Some(pcr));

        let mut plain = [0xFFu8; TS_PACKET_SIZE];
        plain[..4].copy_from_slice(&[SYNC_BYTE, 0x01, 0x00, 0x10]);
        let before = plain;
        assert!(!set_pcr(&mut plain, pcr).unwrap());
        assert_eq!(plain, before);
    }

    fn payload_packet(pid: u16, cc: u8, pusi: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0u8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F);
        p[2] = pid as u8;
        p[3] = 0x10 | (cc & 0xF);
        for (i, b) in p[4..].iter_mut().enumerate() {
            *b = i as u8;
        }
        p
    }

    #[test]
    fn header_fields() {
        let p = payload_packet(0x1234, 7, true);
        let pkt = TsPacket::new(&p);
        assert!(pkt.has_sync());
        assert!(pkt.pusi());
        assert!(!pkt.tei());
        assert!(!pkt.priority());
        assert_eq!(pkt.pid(), 0x1234);
        assert_eq!(pkt.cc(), 7);
        assert_eq!(pkt.scrambling(), 0);
        assert_eq!(pkt.afc(), AdaptationFieldControl::PayloadOnly);
        assert_eq!(pkt.payload().map(<[u8]>::len), Some(184));
        assert!(pkt.adaptation_field().is_none());
        assert!(pkt.pcr().is_none());
    }

    #[test]
    fn adaptation_field_with_pcr() {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = 0x01;
        p[2] = 0x00;
        p[3] = 0x30 | 3;
        p[4] = 7;
        p[5] = 0x10 | 0x40;
        let pcr = Pcr {
            base: 123_456_789,
            extension: 42,
        };
        p[6..12].copy_from_slice(&pcr.to_bytes());
        let pkt = TsPacket::new(&p);
        let af = pkt.adaptation_field().expect("af");
        assert_eq!(af.len(), 7);
        assert!(af.random_access());
        assert!(!af.discontinuity());
        assert_eq!(pkt.pcr(), Some(pcr));
        assert!(af.opcr().is_none());
        assert_eq!(pkt.payload().map(<[u8]>::len), Some(188 - 12));
    }

    #[test]
    fn invalid_adaptation_lengths() {
        let mut p = [0u8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[3] = 0x30;
        p[4] = 183; // too long when a payload is also signalled
        let pkt = TsPacket::new(&p);
        assert!(pkt.adaptation_field().is_none());
        assert!(pkt.payload().is_none());

        p[3] = 0x20;
        p[4] = 100; // AF-only must have length 183
        let pkt = TsPacket::new(&p);
        assert!(pkt.adaptation_field().is_none());
        assert!(pkt.payload().is_none());

        p[3] = 0x00; // reserved AFC
        assert_eq!(TsPacket::new(&p).afc(), AdaptationFieldControl::Reserved);
        assert!(TsPacket::new(&p).payload().is_none());
    }

    #[test]
    fn pcr_flag_without_room_is_none() {
        let mut p = [0u8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[3] = 0x30;
        p[4] = 3;
        p[5] = 0x10;
        assert!(TsPacket::new(&p).pcr().is_none());
    }

    #[test]
    fn from_slice_checks_length() {
        assert!(TsPacket::from_slice(&[0x47; 187]).is_none());
        assert!(TsPacket::from_slice(&[0x47; 200]).is_some());
    }

    #[test]
    fn mutators() {
        let mut p = payload_packet(0x0100, 1, true);
        set_pid(&mut p, 0x1FFE).expect("set_pid");
        set_cc(&mut p, 0x1F).expect("set_cc");
        let pkt = TsPacket::new(&p);
        assert_eq!(pkt.pid(), 0x1FFE);
        assert_eq!(pkt.cc(), 0xF);
        assert!(pkt.pusi(), "PUSI must survive set_pid");
        assert_eq!(pkt.afc(), AdaptationFieldControl::PayloadOnly);

        assert_eq!(
            set_pid(&mut p, 0x2000),
            Err(PacketError::InvalidPid(0x2000))
        );
        assert_eq!(set_pid(&mut p[..10], 1), Err(PacketError::TooShort));
        assert_eq!(set_cc(&mut [], 1), Err(PacketError::TooShort));
    }

    #[test]
    fn discontinuity_only_packet() {
        let p = discontinuity_packet(0x0101, 9).expect("packet");
        let pkt = TsPacket::new(&p);
        assert!(pkt.has_sync());
        assert_eq!(pkt.pid(), 0x0101);
        assert_eq!(pkt.cc(), 9);
        assert_eq!(pkt.afc(), AdaptationFieldControl::AdaptationOnly);
        assert!(pkt.payload().is_none());
        assert!(pkt.discontinuity());
        let af = pkt.adaptation_field().expect("af");
        assert_eq!(af.len(), 183);
        assert!(af.as_bytes()[1..].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn set_discontinuity_on_existing_af() {
        let mut p = discontinuity_packet(1, 0).expect("packet");
        assert_eq!(set_discontinuity(&mut p, false), Ok(true));
        assert!(!TsPacket::new(&p).discontinuity());
        let mut q = payload_packet(1, 0, false);
        assert_eq!(set_discontinuity(&mut q, true), Ok(false));
    }

    #[test]
    fn null_packet() {
        let mut p = [0u8; TS_PACKET_SIZE];
        write_null_packet(&mut p).expect("null");
        let pkt = TsPacket::new(&p);
        assert_eq!(pkt.pid(), PID_NULL);
        assert!(
            pkt.payload()
                .is_some_and(|pl| pl.iter().all(|&b| b == 0xFF))
        );
    }
}
