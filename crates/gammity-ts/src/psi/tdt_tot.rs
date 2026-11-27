//! Time and date table (TDT, `table_id` 0x70) and time offset table (TOT, 0x73) on PID 0x14,
//! plus the MJD/BCD time types that DVB SI uses.

use std::fmt;

use crate::crc::crc32_mpeg2;
use crate::descriptor::{Descriptor, KnownDescriptor, LocalTimeOffsetEntry, bcd_byte, to_bcd};
use crate::psi::{PsiError, TABLE_ID_TDT, TABLE_ID_TOT};
use crate::section::{CRC_LEN, MAX_PSI_SECTION_LENGTH, SHORT_HEADER_LEN, section_length};

/// Modified Julian Date of 1970-01-01.
const MJD_UNIX_EPOCH: i64 = 40_587;
const SECS_PER_DAY: i64 = 86_400;

/// A 40-bit DVB UTC time: 16-bit Modified Julian Date plus `hhmmss` in BCD.
///
/// The raw bytes are kept so that tables roundtrip exactly, also for the "undefined" value
/// (all bits set) and invalid BCD.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct UtcTime(pub [u8; 5]);

impl UtcTime {
    /// The "undefined" value (all bits set), used e.g. for an EIT event without start time.
    pub const UNDEFINED: Self = Self([0xFF; 5]);

    /// Converts Unix seconds (UTC). Returns `None` before 1970 or after the 16-bit MJD range
    /// ends (2038-04-22).
    #[must_use]
    pub fn from_unix(secs: i64) -> Option<Self> {
        if secs < 0 {
            return None;
        }
        let mjd = u16::try_from(secs / SECS_PER_DAY + MJD_UNIX_EPOCH).ok()?;
        let tod = secs % SECS_PER_DAY;
        let [m0, m1] = mjd.to_be_bytes();
        Some(Self([
            m0,
            m1,
            to_bcd((tod / 3600) as u8),
            to_bcd((tod / 60 % 60) as u8),
            to_bcd((tod % 60) as u8),
        ]))
    }

    /// The time as Unix seconds, or `None` for the undefined value or invalid BCD.
    #[must_use]
    pub fn to_unix(self) -> Option<i64> {
        if self == Self::UNDEFINED {
            return None;
        }
        let [m0, m1, h, m, s] = self.0;
        let (h, m, s) = (bcd_byte(h)?, bcd_byte(m)?, bcd_byte(s)?);
        if h > 23 || m > 59 || s > 60 {
            return None;
        }
        let mjd = i64::from(u16::from_be_bytes([m0, m1]));
        Some(
            (mjd - MJD_UNIX_EPOCH) * SECS_PER_DAY
                + i64::from(h) * 3600
                + i64::from(m) * 60
                + i64::from(s),
        )
    }

    /// The 16-bit Modified Julian Date.
    #[must_use]
    pub fn mjd(self) -> u16 {
        u16::from_be_bytes([self.0[0], self.0[1]])
    }
}

impl fmt::Debug for UtcTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.to_unix() {
            Some(t) => write!(f, "UtcTime({t})"),
            None => write!(f, "UtcTime({:02x?})", self.0),
        }
    }
}

/// A 24-bit DVB duration: `hhmmss` in BCD.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BcdDuration(pub [u8; 3]);

impl BcdDuration {
    /// Converts seconds; durations of 100 hours or more are clamped to 99:59:59.
    #[must_use]
    pub fn from_secs(secs: u32) -> Self {
        let secs = secs.min(99 * 3600 + 59 * 60 + 59);
        Self([
            to_bcd((secs / 3600) as u8),
            to_bcd((secs / 60 % 60) as u8),
            to_bcd((secs % 60) as u8),
        ])
    }

    /// The duration in seconds, or `None` for invalid BCD.
    #[must_use]
    pub fn to_secs(self) -> Option<u32> {
        let [h, m, s] = self.0;
        let (h, m, s) = (bcd_byte(h)?, bcd_byte(m)?, bcd_byte(s)?);
        (m < 60 && s < 60).then(|| u32::from(h) * 3600 + u32::from(m) * 60 + u32::from(s))
    }
}

impl fmt::Debug for BcdDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.to_secs() {
            Some(s) => write!(f, "BcdDuration({s}s)"),
            None => write!(f, "BcdDuration({:02x?})", self.0),
        }
    }
}

/// Checks the short-form header of a TDT/TOT section and returns the bytes after it.
fn short_body(section: &[u8], table_id: u8) -> Result<&[u8], PsiError> {
    let len = section_length(section).ok_or(PsiError::Truncated)?;
    let total = SHORT_HEADER_LEN + len;
    if section.len() < total {
        return Err(PsiError::Truncated);
    }
    if section.len() > total {
        return Err(PsiError::LengthMismatch);
    }
    let id = section.first().copied().ok_or(PsiError::Truncated)?;
    if id != table_id {
        return Err(PsiError::UnexpectedTableId(id));
    }
    Ok(section.get(SHORT_HEADER_LEN..).unwrap_or_default())
}

/// A time and date section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tdt {
    /// `UTC_time`.
    pub utc: UtcTime,
}

impl Tdt {
    /// Parses a TDT section (no CRC).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let body = short_body(section, TABLE_ID_TDT)?;
        let utc = <[u8; 5]>::try_from(body).map_err(|_| PsiError::Malformed("TDT length"))?;
        Ok(Self { utc: UtcTime(utc) })
    }

    /// Appends the serialized section to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[TABLE_ID_TDT, 0x70, 0x05]);
        out.extend_from_slice(&self.utc.0);
    }

    /// Serializes into a new buffer.
    #[must_use]
    pub fn to_section(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8);
        self.serialize(&mut out);
        out
    }
}

/// A time offset section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tot {
    /// `UTC_time`.
    pub utc: UtcTime,
    /// Descriptors (normally local time offset descriptors), raw.
    pub descriptors: Vec<Descriptor>,
}

impl Tot {
    /// Parses a TOT section (CRC included and verified).
    pub fn parse(section: &[u8]) -> Result<Self, PsiError> {
        let body = short_body(section, TABLE_ID_TOT)?;
        let data_len = section
            .len()
            .checked_sub(CRC_LEN)
            .ok_or(PsiError::Truncated)?;
        let (data, crc_bytes) = section.split_at(data_len);
        let stored = u32::from_be_bytes(
            <[u8; CRC_LEN]>::try_from(crc_bytes).map_err(|_| PsiError::Truncated)?,
        );
        let computed = crc32_mpeg2(data);
        if stored != computed {
            return Err(PsiError::CrcMismatch { stored, computed });
        }
        let body = body
            .get(..body.len().saturating_sub(CRC_LEN))
            .ok_or(PsiError::Truncated)?;
        let (utc, rest) = body.split_at_checked(5).ok_or(PsiError::Truncated)?;
        let (len, rest) = rest.split_at_checked(2).ok_or(PsiError::Truncated)?;
        let loop_len = (usize::from(len[0] & 0x0F) << 8) | usize::from(len[1]);
        if rest.len() != loop_len {
            return Err(PsiError::Malformed("TOT descriptor loop length"));
        }
        Ok(Self {
            utc: UtcTime(utc.try_into().map_err(|_| PsiError::Truncated)?),
            descriptors: Descriptor::parse_loop(rest)?,
        })
    }

    /// Appends the serialized section (with CRC) to `out`.
    pub fn serialize(&self, out: &mut Vec<u8>) -> Result<(), PsiError> {
        let loop_len = Descriptor::loop_len(&self.descriptors);
        let section_length = 5 + 2 + loop_len + CRC_LEN;
        if loop_len > 0x0FFF || section_length > MAX_PSI_SECTION_LENGTH {
            return Err(PsiError::TooLong(section_length));
        }
        let start = out.len();
        out.extend_from_slice(&[
            TABLE_ID_TOT,
            0x70 | (section_length >> 8) as u8,
            section_length as u8,
        ]);
        out.extend_from_slice(&self.utc.0);
        out.extend_from_slice(&(0xF000 | loop_len as u16).to_be_bytes());
        if let Err(e) = Descriptor::write_loop(&self.descriptors, out) {
            out.truncate(start);
            return Err(e);
        }
        let crc = crc32_mpeg2(out.get(start..).unwrap_or_default());
        out.extend_from_slice(&crc.to_be_bytes());
        Ok(())
    }

    /// Serializes into a new buffer.
    pub fn to_section(&self) -> Result<Vec<u8>, PsiError> {
        let mut out = Vec::new();
        self.serialize(&mut out)?;
        Ok(out)
    }

    /// All entries of the local time offset descriptors (malformed descriptors are skipped).
    #[must_use]
    pub fn local_time_offsets(&self) -> Vec<LocalTimeOffsetEntry> {
        self.descriptors
            .iter()
            .filter_map(|d| match d.known() {
                Ok(Some(KnownDescriptor::LocalTimeOffset(e))) => Some(e),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mjd_example_from_en_300_468() {
        // Annex C example: 93-10-13 12:45:00 is coded as 0xC079124500.
        let t = UtcTime([0xC0, 0x79, 0x12, 0x45, 0x00]);
        assert_eq!(t.mjd(), 49_273);
        assert_eq!(t.to_unix(), Some(750_516_300));
        assert_eq!(UtcTime::from_unix(750_516_300), Some(t));
        assert_eq!(UtcTime::UNDEFINED.to_unix(), None);
        assert_eq!(UtcTime([0xC0, 0x79, 0x1A, 0, 0]).to_unix(), None);
        assert_eq!(UtcTime::from_unix(-1), None);
        // 2038-04-23 is past the last MJD.
        assert_eq!(UtcTime::from_unix(2_155_939_200), None);
    }

    #[test]
    fn durations() {
        let d = BcdDuration([0x01, 0x45, 0x30]);
        assert_eq!(d.to_secs(), Some(6330));
        assert_eq!(BcdDuration::from_secs(6330), d);
        assert_eq!(BcdDuration::from_secs(u32::MAX).0, [0x99, 0x59, 0x59]);
        assert_eq!(BcdDuration([0x00, 0x6A, 0x00]).to_secs(), None);
    }

    #[test]
    fn tdt_roundtrip() {
        let bytes = [0x70, 0x70, 0x05, 0xC0, 0x79, 0x12, 0x45, 0x00];
        let tdt = Tdt::parse(&bytes).expect("parse");
        assert_eq!(tdt.utc.to_unix(), Some(750_516_300));
        assert_eq!(tdt.to_section(), bytes);
        assert_eq!(Tdt::parse(&bytes[..7]), Err(PsiError::Truncated));
        assert_eq!(
            Tdt::parse(&[0x70, 0x70, 0x04, 0, 0, 0, 0]),
            Err(PsiError::Malformed("TDT length"))
        );
        assert_eq!(
            Tdt::parse(&[0x73, 0x70, 0x05, 0, 0, 0, 0, 0]),
            Err(PsiError::UnexpectedTableId(0x73))
        );
    }

    #[test]
    fn tot_roundtrip_with_local_time_offset() {
        let lto = KnownDescriptor::LocalTimeOffset(vec![LocalTimeOffsetEntry {
            country: *b"NLD",
            region_id: 0,
            negative: false,
            offset_minutes: 60,
            time_of_change: UtcTime::from_unix(1_774_746_000).expect("time"),
            next_offset_minutes: 120,
        }]);
        let tot = Tot {
            utc: UtcTime::from_unix(1_764_288_000).expect("time"),
            descriptors: vec![lto.to_descriptor().expect("descriptor")],
        };
        let bytes = tot.to_section().expect("serialize");
        assert_eq!(&bytes[..3], &[0x73, 0x70, 0x1A]);
        let back = Tot::parse(&bytes).expect("parse");
        assert_eq!(back, tot);
        let offsets = back.local_time_offsets();
        assert_eq!(offsets.len(), 1);
        assert_eq!(offsets[0].offset(), 60);
        assert_eq!(offsets[0].next_offset(), 120);

        let mut bad = bytes;
        bad[4] ^= 1;
        assert!(matches!(
            Tot::parse(&bad),
            Err(PsiError::CrcMismatch { .. })
        ));
    }
}
