//! Straightforward scalar implementation of CSA on one payload at a time.
//!
//! This is the readable form of the algorithm: one stream cipher with its registers as
//! nibbles, one block cipher round at a time. It is the yardstick for the fast paths (every
//! fast path is tested against it and against external vectors) and is used for very small
//! batches, where setting up the bitsliced stream cipher costs more than it saves.
//!
//! The functions work on a raw payload (the bytes after the TS header and adaptation
//! field). Payloads shorter than 8 bytes are left unchanged, as the algorithm specifies.

use crate::Key;
use crate::tables::{BLOCK_PERM, BLOCK_SBOX, EXTRA_B_INPUTS, STREAM_SBOX, STREAM_SBOX_INPUTS};

/// Scalar CSA stream cipher state. Register nibbles are numbered from 1 as in the
/// literature; index 0 of `a` and `b` is unused.
#[derive(Clone)]
struct StreamCipher {
    a: [u8; 11],
    b: [u8; 11],
    x: u8,
    y: u8,
    z: u8,
    d: u8,
    e: u8,
    f: u8,
    p: u8,
    q: u8,
    r: u8,
}

impl StreamCipher {
    /// Loads the control word: the first four bytes fill A1..A8, the last four B1..B8, high
    /// nibble first. Everything else starts at zero.
    fn new(cw: &[u8; 8]) -> Self {
        let mut a = [0u8; 11];
        let mut b = [0u8; 11];
        for i in 0..4 {
            a[2 * i + 1] = cw[i] >> 4;
            a[2 * i + 2] = cw[i] & 0x0F;
            b[2 * i + 1] = cw[4 + i] >> 4;
            b[2 * i + 2] = cw[4 + i] & 0x0F;
        }
        Self {
            a,
            b,
            x: 0,
            y: 0,
            z: 0,
            d: 0,
            e: 0,
            f: 0,
            p: 0,
            q: 0,
            r: 0,
        }
    }

    /// One clock. `input` carries the two nibbles mixed into A and B during initialisation.
    /// Returns the two keystream bits produced by this clock (`0..=3`).
    fn clock(&mut self, input: Option<(u8, u8)>) -> u8 {
        let a = &self.a;
        let mut s = [0u8; 7];
        for (k, inputs) in STREAM_SBOX_INPUTS.iter().enumerate() {
            let mut index = 0usize;
            for &(nibble, bit) in inputs {
                index = (index << 1) | usize::from((a[nibble] >> bit) & 1);
            }
            s[k] = STREAM_SBOX[k][index];
        }
        let mut extra = 0u8;
        for (k, inputs) in EXTRA_B_INPUTS.iter().enumerate() {
            let mut v = 0u8;
            for &(nibble, bit) in inputs {
                v ^= (self.b[nibble] >> bit) & 1;
            }
            extra |= v << (3 - k);
        }

        let mut next_a1 = self.a[10] ^ self.x;
        let mut next_b1 = self.b[7] ^ self.b[10] ^ self.y;
        if let Some((in_a, in_b)) = input {
            next_a1 ^= self.d ^ in_a;
            next_b1 ^= in_b;
        }
        if self.p != 0 {
            next_b1 = ((next_b1 << 1) | (next_b1 >> 3)) & 0x0F;
        }

        self.d = self.e ^ self.z ^ extra;
        let next_e = self.f;
        if self.q != 0 {
            let sum = self.z + self.e + self.r;
            self.r = sum >> 4;
            self.f = sum & 0x0F;
        } else {
            self.f = self.e;
        }
        self.e = next_e;

        self.a.copy_within(1..10, 2);
        self.a[1] = next_a1;
        self.b.copy_within(1..10, 2);
        self.b[1] = next_b1;

        self.x = ((s[3] & 1) << 3) | ((s[2] & 1) << 2) | (s[1] & 2) | ((s[0] & 2) >> 1);
        self.y = ((s[5] & 1) << 3) | ((s[4] & 1) << 2) | (s[3] & 2) | ((s[2] & 2) >> 1);
        self.z = ((s[1] & 1) << 3) | ((s[0] & 1) << 2) | (s[5] & 2) | ((s[4] & 2) >> 1);
        self.p = (s[6] >> 1) & 1;
        self.q = s[6] & 1;

        let d = self.d;
        ((((d >> 3) ^ (d >> 2)) & 1) << 1) | (((d >> 1) ^ d) & 1)
    }

    /// Initialisation: 32 clocks that mix in the 8-byte initialisation vector, high nibble
    /// first. The A input alternates high/low nibble, B gets the other one.
    fn init(&mut self, iv: &[u8]) {
        for &byte in &iv[..8] {
            let (hi, lo) = (byte >> 4, byte & 0x0F);
            for j in 0..4 {
                let input = if j % 2 == 0 { (hi, lo) } else { (lo, hi) };
                self.clock(Some(input));
            }
        }
    }

    /// The next keystream byte (four clocks, most significant bits first).
    fn next_byte(&mut self) -> u8 {
        let mut out = 0u8;
        for _ in 0..4 {
            out = (out << 2) | self.clock(None);
        }
        out
    }
}

/// Decrypts one 8-byte block with the CSA block cipher.
pub fn block_decrypt(key: &Key, block: [u8; 8]) -> [u8; 8] {
    let kk = key.round_keys();
    // R[1..=8] in the literature; R[0] unused.
    let mut r = [0u8; 9];
    r[1..].copy_from_slice(&block);
    for i in (0..56).rev() {
        let s = BLOCK_SBOX[usize::from(kk[i] ^ r[7])];
        let perm = BLOCK_PERM[usize::from(s)];
        let next_r8 = r[7];
        r[7] = r[6] ^ perm;
        r[6] = r[5];
        r[5] = r[4] ^ r[8] ^ s;
        r[4] = r[3] ^ r[8] ^ s;
        r[3] = r[2] ^ r[8] ^ s;
        r[2] = r[1];
        r[1] = r[8] ^ s;
        r[8] = next_r8;
    }
    let mut out = [0u8; 8];
    out.copy_from_slice(&r[1..]);
    out
}

/// Encrypts one 8-byte block with the CSA block cipher.
pub fn block_encrypt(key: &Key, block: [u8; 8]) -> [u8; 8] {
    let kk = key.round_keys();
    let mut r = [0u8; 9];
    r[1..].copy_from_slice(&block);
    for &k in kk {
        let s = BLOCK_SBOX[usize::from(k ^ r[8])];
        let perm = BLOCK_PERM[usize::from(s)];
        let next_r1 = r[2];
        r[2] = r[3] ^ r[1];
        r[3] = r[4] ^ r[1];
        r[4] = r[5] ^ r[1];
        r[5] = r[6];
        r[6] = r[7] ^ perm;
        r[7] = r[8];
        r[8] = r[1] ^ s;
        r[1] = next_r1;
    }
    let mut out = [0u8; 8];
    out.copy_from_slice(&r[1..]);
    out
}

/// XORs the stream cipher keystream onto `payload[8..]`, with the stream cipher
/// initialised from `payload[..8]`. Both directions use this step: descrambling before the
/// block cipher chain, scrambling after it. Does nothing for payloads under 8 bytes.
pub(crate) fn xor_keystream(key: &Key, payload: &mut [u8]) {
    if payload.len() < 8 {
        return;
    }
    let mut sc = StreamCipher::new(key.cw());
    sc.init(&payload[..8]);
    for byte in &mut payload[8..] {
        *byte ^= sc.next_byte();
    }
}

/// Descrambles one payload in place.
///
/// The stream cipher is keyed with the control word and initialised with the first
/// (block-cipher-only) block; its keystream turns blocks 1.. into the intermediate block
/// chain and decrypts the residue. The block cipher then undoes the chain in reverse CBC
/// mode with a zero IV after the last block.
pub fn descramble_payload(key: &Key, payload: &mut [u8]) {
    let blocks = payload.len() / 8;
    if blocks == 0 {
        return;
    }
    xor_keystream(key, payload);
    for i in 0..blocks {
        let ib = load(payload, i);
        let next = if i + 1 < blocks {
            load(payload, i + 1)
        } else {
            [0; 8]
        };
        let mut plain = block_decrypt(key, ib);
        for (p, n) in plain.iter_mut().zip(next) {
            *p ^= n;
        }
        store(payload, i, plain);
    }
}

/// Scrambles one payload in place (the inverse of [`descramble_payload`]).
pub fn scramble_payload(key: &Key, payload: &mut [u8]) {
    let blocks = payload.len() / 8;
    if blocks == 0 {
        return;
    }
    let mut chain = [0u8; 8];
    for i in (0..blocks).rev() {
        let mut block = load(payload, i);
        for (b, c) in block.iter_mut().zip(chain) {
            *b ^= c;
        }
        chain = block_encrypt(key, block);
        store(payload, i, chain);
    }
    xor_keystream(key, payload);
}

fn load(payload: &[u8], block: usize) -> [u8; 8] {
    let mut out = [0u8; 8];
    out.copy_from_slice(&payload[block * 8..block * 8 + 8]);
    out
}

fn store(payload: &mut [u8], block: usize, value: [u8; 8]) {
    payload[block * 8..block * 8 + 8].copy_from_slice(&value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_cipher_round_trips() {
        let key = Key::new([0x13, 0x57, 0x9B, 0xDF, 0x02, 0x46, 0x8A, 0xCE]);
        for seed in 0..64u8 {
            let block = [
                seed,
                !seed,
                seed ^ 0x5A,
                1,
                2,
                3,
                seed.wrapping_mul(7),
                0xFF,
            ];
            assert_eq!(block_decrypt(&key, block_encrypt(&key, block)), block);
        }
    }

    #[test]
    fn short_payloads_are_untouched() {
        let key = Key::new([1; 8]);
        for len in 0..8 {
            let mut data: Vec<u8> = (0..len as u8).collect();
            let orig = data.clone();
            scramble_payload(&key, &mut data);
            assert_eq!(data, orig);
            descramble_payload(&key, &mut data);
            assert_eq!(data, orig);
        }
    }
}
