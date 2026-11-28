//! Fast CSA block cipher: each 8-byte block lives in one `u64` (byte `k` = register
//! R`k+1`), a round is a shift, a table lookup and a few XORs, and `N` independent blocks
//! are interleaved so their round chains overlap in the CPU pipeline.
//!
//! Decryption round (R1..R8, S = sbox(kk ^ R7), P = perm(S)):
//! `R1' = R8^S, R2' = R1, R3' = R2^R8^S, R4' = R3^R8^S, R5' = R4^R8^S, R6' = R5,
//! R7' = R6^P, R8' = R7`. With the state as a little-endian `u64` that is
//! `v' = (v << 8) ^ spread(R8) ^ DEC_ROUND[kk ^ R7]`, where `spread` copies a byte to bytes
//! 0, 2, 3 and 4.
//!
//! Encryption round (S = sbox(kk ^ R8)): `R1' = R2, R2' = R3^R1, R3' = R4^R1,
//! R4' = R5^R1, R5' = R6, R6' = R7^P, R7' = R8, R8' = R1^S`, which is
//! `v' = (v >> 8) ^ spread'(R1) ^ ENC_ROUND[kk ^ R8]` with `spread'` to bytes 1, 2, 3 and 7.

use crate::tables::{DEC_ROUND, ENC_ROUND};

const DEC_SPREAD: u64 = 0x0000_0001_0101_0001;
const ENC_SPREAD: u64 = 0x0100_0000_0101_0100;

/// Decrypts `N` blocks under one key schedule.
#[inline(always)]
pub(crate) fn decrypt<const N: usize>(kk: &[u8; 56], blocks: &mut [u64; N]) {
    for &k in kk.iter().rev() {
        for v in blocks.iter_mut() {
            let r7 = (*v >> 48) as u8;
            let r8 = *v >> 56;
            *v = (*v << 8) ^ r8.wrapping_mul(DEC_SPREAD) ^ DEC_ROUND[usize::from(k ^ r7)];
        }
    }
}

/// Encrypts `N` blocks, each under its own key schedule.
#[inline(always)]
pub(crate) fn encrypt<const N: usize>(kks: [&[u8; 56]; N], blocks: &mut [u64; N]) {
    for round in 0..56 {
        for (v, kk) in blocks.iter_mut().zip(kks.iter()) {
            let r1 = *v & 0xFF;
            let r8 = (*v >> 56) as u8;
            *v = (*v >> 8) ^ r1.wrapping_mul(ENC_SPREAD) ^ ENC_ROUND[usize::from(kk[round] ^ r8)];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;
    use crate::reference::{block_decrypt, block_encrypt};

    #[test]
    fn matches_the_reference_block_cipher() {
        let keys = [
            Key::new([0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]),
            Key::new([0xFF; 8]),
            Key::new([0; 8]),
            Key::new([0xC0, 0xB1, 0xF0, 0x61, 0xA6, 0xED, 0x71, 0x04]),
        ];
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..200 {
            let mut blocks = [0u64; 4];
            for b in &mut blocks {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x;
            }
            let mut enc = blocks;
            encrypt([0, 1, 2, 3].map(|i| keys[i].round_keys()), &mut enc);
            for i in 0..4 {
                let expected = block_encrypt(&keys[i], blocks[i].to_le_bytes());
                assert_eq!(enc[i].to_le_bytes(), expected);
            }
            for (i, key) in keys.iter().enumerate() {
                let mut dec = [enc[i]];
                decrypt(key.round_keys(), &mut dec);
                assert_eq!(dec[0], blocks[i]);
                assert_eq!(
                    block_decrypt(key, enc[i].to_le_bytes()),
                    blocks[i].to_le_bytes()
                );
            }
        }
    }
}
