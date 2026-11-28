//! BISS keys (EBU Tech 3292): mode 1 (clear session word) and mode E (encrypted session word).
//!
//! - **Mode 1**: the session word is 12 hex digits (48 bits, the CSA control word without its
//!   checksum bytes) or 16 hex digits (a whole control word). With
//!   [`BissChecksum::Auto`] the checksum bytes 3 and 7 are always recomputed, also for 16
//!   digits (CAS-AD-6); [`BissChecksum::None`] uses 16 digits unchanged.
//! - **Mode E**: the encrypted session word (ESW, 16 hex digits) is decrypted with single DES
//!   (one 64-bit block, ECB) under the identifier: an injected ID of 14 hex digits (56 key
//!   bits, expanded to a DES key with odd parity in the low bit of every byte) or 16 hex
//!   digits (a DES key including its parity bits, which DES ignores). The clear 64-bit result
//!   is the session word; its checksum bytes are recomputed as in mode 1.
//!
//! **Mode E is not verified against hardware.** It follows the description of Tech 3292
//! (DES for session word encryption, injected ID) as far as it is publicly available; no
//! published test vector and no reference receiver were available. The tests check the
//! construction against DES itself (an ESW made by encrypting a known session word decrypts
//! back to it) and the DES implementation against the FIPS 81 test vector. Interoperability
//! with an IRD is a manual check.

use des::Des;
use des::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use gammity_config::model::BissChecksum;
use gammity_csa::Key;

/// Why a BISS key cannot be used. Messages never contain key material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BissError {
    /// Wrong number of digits or a non-hex character.
    #[error("{field} must be {expected} hex digits")]
    Format {
        /// Config field.
        field: &'static str,
        /// What is expected.
        expected: &'static str,
    },
}

fn hex_digits<const N: usize>(text: &str) -> Option<[u8; N]> {
    let text = text.trim();
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The control word of a BISS mode 1 key (12 or 16 hex digits).
pub fn mode1_key(key: &str, checksum: BissChecksum) -> Result<Key, BissError> {
    if let Some(sw) = hex_digits::<6>(key) {
        return Ok(Key::from_session_word(sw));
    }
    match (hex_digits::<8>(key), checksum) {
        (Some(cw), BissChecksum::Auto) => Ok(Key::with_checksum(cw)),
        (Some(cw), BissChecksum::None) => Ok(Key::new(cw)),
        (None, _) => Err(BissError::Format {
            field: "key",
            expected: "12 or 16",
        }),
    }
}

/// Expands 56 key bits (7 bytes) into a DES key: 7 bits per byte in the high bits, odd parity
/// in the low bit.
fn des_key_from_56(id: [u8; 7]) -> [u8; 8] {
    let bits = id.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
    let mut key = [0u8; 8];
    for (i, k) in key.iter_mut().enumerate() {
        // Byte i takes bits 55-7i ..= 49-7i of the 56-bit value.
        let seven = u8::try_from((bits >> (49 - 7 * i)) & 0x7F).unwrap_or(0);
        let b = seven << 1;
        *k = if b.count_ones() % 2 == 0 { b | 1 } else { b };
    }
    key
}

fn des_key(id: &str) -> Result<[u8; 8], BissError> {
    if let Some(seven) = hex_digits::<7>(id) {
        return Ok(des_key_from_56(seven));
    }
    hex_digits::<8>(id).ok_or(BissError::Format {
        field: "id",
        expected: "14 or 16",
    })
}

/// The control word of a BISS mode E key: `esw` (16 hex digits) decrypted under `id` (14 or
/// 16 hex digits). Not verified against hardware; see the module docs.
pub fn mode_e_key(esw: &str, id: &str) -> Result<Key, BissError> {
    let esw = hex_digits::<8>(esw).ok_or(BissError::Format {
        field: "esw",
        expected: "16",
    })?;
    let key = des_key(id)?;
    let cipher = Des::new(&Array::from(key));
    let mut block = Array::from(esw);
    cipher.decrypt_block(&mut block);
    Ok(Key::with_checksum(block.into()))
}

/// Encrypts a session word into an ESW under `id` (the head-end side of mode E). For tests
/// and tools; gammity itself only decrypts.
pub fn mode_e_encrypt(session_word: [u8; 8], id: &str) -> Result<[u8; 8], BissError> {
    let key = des_key(id)?;
    let cipher = Des::new(&Array::from(key));
    let mut block = Array::from(session_word);
    cipher.encrypt_block(&mut block);
    Ok(block.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_csa::cw_checksum;

    #[test]
    fn mode1_session_word_and_checksum() {
        let sw = mode1_key("112233445566", BissChecksum::Auto).unwrap();
        assert_eq!(
            sw,
            Key::with_checksum([0x11, 0x22, 0x33, 0, 0x44, 0x55, 0x66, 0])
        );
        // 16 digits with zero checksum bytes work with `auto`.
        let auto = mode1_key("1122330044556600", BissChecksum::Auto).unwrap();
        assert_eq!(auto, sw);
        let none = mode1_key("1122330044556600", BissChecksum::None).unwrap();
        assert_eq!(none, Key::new([0x11, 0x22, 0x33, 0, 0x44, 0x55, 0x66, 0]));
        assert_ne!(none, sw);
        assert!(mode1_key("11223344556", BissChecksum::Auto).is_err());
        assert!(mode1_key("11223344556G", BissChecksum::Auto).is_err());
    }

    #[test]
    fn des_matches_the_fips_81_vector() {
        // FIPS 81 appendix B: key 0123456789ABCDEF, plaintext "Now is t" (4E6F772069732074),
        // ciphertext 3FA40E8A984D4815.
        let esw = mode_e_encrypt(*b"Now is t", "0123456789ABCDEF").unwrap();
        assert_eq!(esw, [0x3F, 0xA4, 0x0E, 0x8A, 0x98, 0x4D, 0x48, 0x15]);
        let back = mode_e_key("3FA40E8A984D4815", "0123456789ABCDEF").unwrap();
        assert_eq!(back, Key::with_checksum(*b"Now is t"));
    }

    #[test]
    fn injected_id_expands_with_odd_parity() {
        // The 56 bits of 0123456789ABCDEF without parity bits.
        let key = des_key("00451338957377").unwrap();
        for b in key {
            assert_eq!(b.count_ones() % 2, 1, "odd parity");
        }
        // Expanding the stripped bits of a key gives the key back (up to parity bits).
        let full = des_key_from_56([0x00, 0x45, 0x13, 0x38, 0x95, 0x73, 0x77]);
        let original = [0x01u8, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF];
        for (a, b) in full.iter().zip(original) {
            assert_eq!(a & 0xFE, b & 0xFE);
        }
    }

    #[test]
    fn mode_e_roundtrip_with_14_and_16_digit_ids() {
        let sw = cw_checksum([0xA1, 0xB2, 0xC3, 0, 0xD4, 0xE5, 0xF6, 0]);
        for id in ["00451338957377", "0123456789ABCDEF"] {
            let esw = mode_e_encrypt(sw, id).unwrap();
            let hex: String = esw.iter().map(|b| format!("{b:02X}")).collect();
            assert_eq!(mode_e_key(&hex, id).unwrap(), Key::with_checksum(sw));
        }
        // Both ID notations of the same key are equivalent.
        let a = mode_e_encrypt(sw, "00451338957377").unwrap();
        let b = mode_e_encrypt(sw, "0123456789ABCDEF").unwrap();
        assert_eq!(a, b);
        assert!(mode_e_key("00", "00451338957377").is_err());
        assert!(mode_e_key("0011223344556677", "0091").is_err());
    }
}
