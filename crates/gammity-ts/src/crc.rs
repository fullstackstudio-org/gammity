//! CRC-32/MPEG-2 as used by PSI/SI sections (ISO/IEC 13818-1 Annex A).
//!
//! Parameters: polynomial `0x04C11DB7`, initial value `0xFFFFFFFF`, no input/output
//! reflection, no final XOR. A section including its trailing CRC field checksums to `0`.

/// The CRC polynomial (MSB-first, without the implicit x^32 term).
const POLY: u32 = 0x04C1_1DB7;

/// Byte-wise lookup table, computed at compile time.
static TABLE: [u32; 256] = build_table();

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ POLY
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Computes the CRC-32/MPEG-2 of `data`.
///
/// ```
/// assert_eq!(gammity_ts::crc32_mpeg2(b"123456789"), 0x0376_E6E7);
/// ```
#[must_use]
pub fn crc32_mpeg2(data: &[u8]) -> u32 {
    crc32_mpeg2_update(0xFFFF_FFFF, data)
}

/// Continues a CRC-32/MPEG-2 computation from a previous `crc` state.
///
/// Start with `0xFFFF_FFFF`; `crc32_mpeg2(a ++ b) == crc32_mpeg2_update(crc32_mpeg2(a), b)`.
#[must_use]
pub fn crc32_mpeg2_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let idx = ((crc >> 24) as u8 ^ byte) as usize;
        // `idx` is a u8 widened to usize, so it is always < 256.
        crc = (crc << 8) ^ TABLE[idx];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_value() {
        // The standard "check" value of the CRC-32/MPEG-2 catalogue entry.
        assert_eq!(crc32_mpeg2(b"123456789"), 0x0376_E6E7);
    }

    #[test]
    fn empty_input_is_initial_value() {
        assert_eq!(crc32_mpeg2(&[]), 0xFFFF_FFFF);
    }

    #[test]
    fn known_vectors() {
        assert_eq!(crc32_mpeg2(&[0x00]), 0x4E08_BFB4);
        assert_eq!(crc32_mpeg2(&[0xFF; 4]), 0x0000_0000);
    }

    #[test]
    fn standard_pat_section() {
        // Minimal PAT as written by many muxers: tsid 1, program 1 -> PMT PID 0x1000.
        let section = [
            0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xF0, 0x00,
        ];
        let crc = crc32_mpeg2(&section);
        assert_eq!(crc, 0x2AB1_04B2);
        let mut full = section.to_vec();
        full.extend_from_slice(&crc.to_be_bytes());
        assert_eq!(crc32_mpeg2(&full), 0);
    }

    #[test]
    fn incremental_matches_one_shot() {
        let data = b"gammity incremental crc";
        let (a, b) = data.split_at(7);
        assert_eq!(crc32_mpeg2_update(crc32_mpeg2(a), b), crc32_mpeg2(data));
    }
}
