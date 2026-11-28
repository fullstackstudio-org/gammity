//! Program clock reference (PCR) value type.
//!
//! A PCR is a 42-bit timestamp on a 27 MHz clock, coded as a 33-bit base (90 kHz) and a
//! 9-bit extension (0..300): `pcr_27mhz = base * 300 + extension`.

/// Ticks per second of the 27 MHz system clock.
pub const PCR_HZ: u64 = 27_000_000;

/// Number of distinct 27 MHz values before the PCR wraps (`2^33 * 300`).
pub const PCR_WRAP: u64 = (1u64 << 33) * 300;

/// A decoded program clock reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pcr {
    /// 33-bit base on the 90 kHz clock.
    pub base: u64,
    /// 9-bit extension on the 27 MHz clock; valid values are `0..300`.
    pub extension: u16,
}

impl Pcr {
    /// Decodes the 6-byte PCR/OPCR field of an adaptation field.
    #[must_use]
    pub fn from_bytes(b: &[u8; 6]) -> Self {
        let base = (u64::from(b[0]) << 25)
            | (u64::from(b[1]) << 17)
            | (u64::from(b[2]) << 9)
            | (u64::from(b[3]) << 1)
            | (u64::from(b[4]) >> 7);
        let extension = (u16::from(b[4] & 0x01) << 8) | u16::from(b[5]);
        Self { base, extension }
    }

    /// Encodes the PCR into the 6-byte wire format (reserved bits set to 1).
    #[must_use]
    pub fn to_bytes(self) -> [u8; 6] {
        let base = self.base & 0x1_FFFF_FFFF;
        let ext = self.extension & 0x1FF;
        [
            (base >> 25) as u8,
            (base >> 17) as u8,
            (base >> 9) as u8,
            (base >> 1) as u8,
            (((base & 1) as u8) << 7) | 0x7E | ((ext >> 8) as u8 & 0x01),
            ext as u8,
        ]
    }

    /// Builds a PCR from a 27 MHz tick count (wrapped into the PCR range).
    #[must_use]
    pub fn from_27mhz(ticks: u64) -> Self {
        let ticks = ticks % PCR_WRAP;
        Self {
            base: ticks / 300,
            // `ticks % 300` is always < 300 and fits in u16.
            extension: (ticks % 300) as u16,
        }
    }

    /// The PCR as a 27 MHz tick count.
    #[must_use]
    pub fn to_27mhz(self) -> u64 {
        (self.base & 0x1_FFFF_FFFF) * 300 + u64::from(self.extension & 0x1FF)
    }

    /// Forward distance in 27 MHz ticks from `earlier` to `self`, taking one wrap into account.
    #[must_use]
    pub fn ticks_since(self, earlier: Pcr) -> u64 {
        let now = self.to_27mhz() % PCR_WRAP;
        let then = earlier.to_27mhz() % PCR_WRAP;
        (now + PCR_WRAP - then) % PCR_WRAP
    }

    /// Signed distance in 27 MHz ticks from `other` to `self`: the shorter way around the
    /// wrap, so a value just after a wrap counts as later.
    #[must_use]
    pub fn signed_ticks_since(self, other: Pcr) -> i64 {
        let forward = self.ticks_since(other);
        // PCR_WRAP < 2^42, so both values fit in an i64.
        if forward > PCR_WRAP / 2 {
            forward as i64 - PCR_WRAP as i64
        } else {
            forward as i64
        }
    }

    /// The PCR moved by `ticks` (may be negative), wrapped into the PCR range.
    #[must_use]
    pub fn wrapping_add(self, ticks: i64) -> Pcr {
        let wrap = PCR_WRAP as i64;
        let now = (self.to_27mhz() % PCR_WRAP) as i64;
        // rem_euclid of a positive modulus is never negative.
        Pcr::from_27mhz((now + ticks.rem_euclid(wrap)).rem_euclid(wrap) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_bytes() {
        let pcr = Pcr {
            base: 0x1_2345_6789,
            extension: 0x123,
        };
        assert_eq!(Pcr::from_bytes(&pcr.to_bytes()), pcr);
    }

    #[test]
    fn known_encoding() {
        // base 1, ext 0 -> bit pattern 00 00 00 00 FE 00 (reserved bits set).
        let pcr = Pcr {
            base: 1,
            extension: 0,
        };
        assert_eq!(pcr.to_bytes(), [0, 0, 0, 0, 0xFE, 0]);
        assert_eq!(Pcr::from_bytes(&[0xFF; 6]).base, 0x1_FFFF_FFFF);
        assert_eq!(Pcr::from_bytes(&[0xFF; 6]).extension, 0x1FF);
    }

    #[test]
    fn ticks_conversion_and_wrap() {
        let pcr = Pcr::from_27mhz(27_000_000);
        assert_eq!(pcr.base, 90_000);
        assert_eq!(pcr.extension, 0);
        assert_eq!(pcr.to_27mhz(), 27_000_000);

        let before = Pcr::from_27mhz(PCR_WRAP - 100);
        let after = Pcr::from_27mhz(200);
        assert_eq!(after.ticks_since(before), 300);
        assert_eq!(after.signed_ticks_since(before), 300);
        assert_eq!(before.signed_ticks_since(after), -300);
        assert_eq!(before.wrapping_add(300), after);
        assert_eq!(after.wrapping_add(-300), before);
    }
}
