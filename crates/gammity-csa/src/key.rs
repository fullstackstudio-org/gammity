//! Control words, key pairs and parity.

use core::fmt;

use zeroize::Zeroize;

use crate::tables::KEY_PERM;

/// Which of the two keys of a crypto period scrambles a packet.
///
/// Carried in the two `transport_scrambling_control` bits of the TS header: `10` is even,
/// `11` is odd (ETSI ETR 289, ISO/IEC 13818-1 table 2-4 as used by DVB).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Parity {
    /// `transport_scrambling_control = 10`.
    Even,
    /// `transport_scrambling_control = 11`.
    Odd,
}

impl Parity {
    /// The two `transport_scrambling_control` bits (`0b10` or `0b11`).
    pub const fn tsc_bits(self) -> u8 {
        match self {
            Self::Even => 0b10,
            Self::Odd => 0b11,
        }
    }

    /// The parity encoded by `transport_scrambling_control` bits, if they mean scrambled.
    pub const fn from_tsc_bits(bits: u8) -> Option<Self> {
        match bits & 0b11 {
            0b10 => Some(Self::Even),
            0b11 => Some(Self::Odd),
            _ => None,
        }
    }

    /// The other parity.
    pub const fn flip(self) -> Self {
        match self {
            Self::Even => Self::Odd,
            Self::Odd => Self::Even,
        }
    }
}

/// Returns `cw` with the DVB checksum bytes recomputed: byte 3 becomes the sum (mod 256) of
/// bytes 0..=2 and byte 7 the sum of bytes 4..=6.
///
/// This is the usual 48-bit "entropy reduced" control word convention (BISS mode 1 session
/// words, most head-ends and receivers).
pub fn cw_checksum(cw: [u8; 8]) -> [u8; 8] {
    let mut out = cw;
    out[3] = cw[0].wrapping_add(cw[1]).wrapping_add(cw[2]);
    out[7] = cw[4].wrapping_add(cw[5]).wrapping_add(cw[6]);
    out
}

/// Whether bytes 3 and 7 of `cw` already hold the DVB checksums (see [`cw_checksum`]).
pub fn has_valid_checksum(cw: &[u8; 8]) -> bool {
    cw[3] == cw[0].wrapping_add(cw[1]).wrapping_add(cw[2])
        && cw[7] == cw[4].wrapping_add(cw[5]).wrapping_add(cw[6])
}

/// A 64-bit CSA control word with its expanded block cipher key schedule.
///
/// The bytes are never printed (`Debug` is redacted) and are wiped when the key is dropped.
/// `Key` is deliberately not `Copy`; clone explicitly when a second owned copy is needed.
#[derive(Clone)]
pub struct Key {
    /// The control word as used by the cipher.
    cw: [u8; 8],
    /// Block cipher round keys, round 1 first.
    kk: [u8; 56],
}

impl Key {
    /// A key that uses all 64 bits of `cw` unchanged (no checksum correction).
    ///
    /// This is what a CAM delivers: some systems use all 64 bits, so control words from a
    /// CAM must be used as they come.
    pub fn new(cw: [u8; 8]) -> Self {
        Self {
            cw,
            kk: key_schedule(&cw),
        }
    }

    /// A key from `cw` with the checksum bytes 3 and 7 recomputed first (see
    /// [`cw_checksum`]).
    pub fn with_checksum(cw: [u8; 8]) -> Self {
        Self::new(cw_checksum(cw))
    }

    /// A key from a 48-bit session word (BISS mode 1 with 12 hex digits): the checksum
    /// bytes are inserted after the third and sixth byte.
    pub fn from_session_word(sw: [u8; 6]) -> Self {
        Self::with_checksum([sw[0], sw[1], sw[2], 0, sw[3], sw[4], sw[5], 0])
    }

    /// The control word bytes, little-endian, for loading the bitsliced stream cipher.
    pub(crate) fn cw_le(&self) -> u64 {
        u64::from_le_bytes(self.cw)
    }

    /// The control word bytes.
    pub(crate) fn cw(&self) -> &[u8; 8] {
        &self.cw
    }

    /// Block cipher round keys, round 1 first.
    pub(crate) fn round_keys(&self) -> &[u8; 56] {
        &self.kk
    }
}

/// Compares without an early exit, so the time taken does not depend on where two control
/// words differ.
impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        let diff = self
            .cw
            .iter()
            .zip(other.cw.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        core::hint::black_box(diff) == 0
    }
}

impl Eq for Key {}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        self.cw.zeroize();
        self.kk.zeroize();
    }
}

/// The even and odd key of a crypto period. A missing key leaves packets of that parity
/// scrambled (see [`DescrambleStats::missing_key`](crate::DescrambleStats::missing_key)).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct KeyPair {
    /// Key for packets with `transport_scrambling_control = 10`.
    pub even: Option<Key>,
    /// Key for packets with `transport_scrambling_control = 11`.
    pub odd: Option<Key>,
}

impl KeyPair {
    /// A pair with both keys set.
    pub fn new(even: Key, odd: Key) -> Self {
        Self {
            even: Some(even),
            odd: Some(odd),
        }
    }

    /// A pair that uses the same key for both parities (BISS).
    pub fn same(key: Key) -> Self {
        Self {
            even: Some(key.clone()),
            odd: Some(key),
        }
    }

    /// The key for `parity`, if set.
    pub fn get(&self, parity: Parity) -> Option<&Key> {
        match parity {
            Parity::Even => self.even.as_ref(),
            Parity::Odd => self.odd.as_ref(),
        }
    }

    /// Replaces the key for `parity`.
    pub fn set(&mut self, parity: Parity, key: Option<Key>) {
        match parity {
            Parity::Even => self.even = key,
            Parity::Odd => self.odd = key,
        }
    }
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("even", &self.even.as_ref().map(|_| "<redacted>"))
            .field("odd", &self.odd.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The 64-bit key permutation of the block cipher key schedule. Bits are numbered from the
/// most significant bit of `cw[0]` (bit 0) to the least significant bit of `cw[7]` (bit 63).
fn permute(v: u64) -> u64 {
    let mut out = 0u64;
    for (n, &to) in KEY_PERM.iter().enumerate() {
        let bit = (v >> (63 - n)) & 1;
        out |= bit << (63 - u32::from(to - 1));
    }
    out
}

/// Expands a control word into the 56 block cipher round keys (round 1 first).
///
/// Seven 64-bit words are derived: the last is the control word itself and each earlier one
/// is the permutation of the next. Round keys `8g..8g+8` are the bytes of word `g` XOR `g`.
fn key_schedule(cw: &[u8; 8]) -> [u8; 56] {
    let mut words = [0u64; 7];
    words[6] = u64::from_be_bytes(*cw);
    for g in (0..6).rev() {
        words[g] = permute(words[g + 1]);
    }
    let mut kk = [0u8; 56];
    for (g, word) in words.iter().enumerate() {
        let mut bytes = word.to_be_bytes();
        for (j, b) in bytes.iter().enumerate() {
            kk[g * 8 + j] = b ^ g as u8;
        }
        bytes.zeroize();
    }
    words.zeroize();
    kk
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_convention() {
        let cw = cw_checksum([0x01, 0x23, 0x45, 0x00, 0x89, 0xAB, 0xCD, 0x00]);
        assert_eq!(cw, [0x01, 0x23, 0x45, 0x69, 0x89, 0xAB, 0xCD, 0x01]);
        assert!(has_valid_checksum(&cw));
        assert!(!has_valid_checksum(&[
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF
        ]));
    }

    #[test]
    fn with_checksum_fixes_bytes_3_and_7() {
        let a = Key::with_checksum([1, 2, 3, 0xFF, 4, 5, 6, 0xFF]);
        let b = Key::new([1, 2, 3, 6, 4, 5, 6, 15]);
        assert_eq!(a, b);
        assert_ne!(a, Key::new([1, 2, 3, 0xFF, 4, 5, 6, 0xFF]));
        assert_eq!(Key::from_session_word([1, 2, 3, 4, 5, 6]), b);
    }

    #[test]
    fn debug_is_redacted() {
        let key = Key::new([0xAB; 8]);
        let text = format!("{key:?} {:?}", KeyPair::same(key.clone()));
        assert!(!text.to_lowercase().contains("ab"), "{text}");
        assert!(!text.contains("171"), "{text}");
    }

    #[test]
    #[allow(clippy::needless_range_loop)]
    fn last_round_keys_are_the_control_word_xor_6() {
        let cw = [0x10, 0x32, 0x54, 0x76, 0x98, 0xBA, 0xDC, 0xFE];
        let key = Key::new(cw);
        for j in 0..8 {
            assert_eq!(key.round_keys()[48 + j], cw[j] ^ 6);
        }
    }

    #[test]
    fn parity_bits() {
        assert_eq!(Parity::from_tsc_bits(0b10), Some(Parity::Even));
        assert_eq!(Parity::from_tsc_bits(0b11), Some(Parity::Odd));
        assert_eq!(Parity::from_tsc_bits(0b01), None);
        assert_eq!(Parity::from_tsc_bits(0b00), None);
        assert_eq!(Parity::Even.flip().tsc_bits(), 0b11);
    }
}
