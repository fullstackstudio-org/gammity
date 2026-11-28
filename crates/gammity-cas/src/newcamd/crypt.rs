//! The cryptography of newcamd: key derivation, the triple-DES (EDE2) CBC framing with its XOR
//! checksum, and md5-crypt (`$1$`) for the login password.
//!
//! All of it is weak by today's standards (two-key triple DES, a key derived by XOR, md5-crypt,
//! no server authentication): the protocol belongs on a trusted network or in a tunnel.

use des::TdesEde2;
use des::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use md5::{Digest, Md5};

/// Length of the configured key and of the random bytes the server sends first.
pub const KEY_LEN: usize = 14;

/// The salt this client uses for md5-crypt (servers accept any salt; this one is what most
/// clients send).
pub const LOGIN_SALT: &str = "abcdefgh";

/// Spreads 14 key bytes (112 bits) over 16 DES key bytes (7 bits each, odd parity in bit 0).
pub fn spread_key(normal: &[u8; KEY_LEN]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for half in 0..2 {
        let n = &normal[half * 7..half * 7 + 7];
        let o = &mut out[half * 8..half * 8 + 8];
        o[0] = n[0];
        for i in 1..7 {
            o[i] = (n[i - 1] << (8 - i)) | (n[i] >> i);
        }
        o[7] = n[6] << 1;
    }
    for b in &mut out {
        // Seven key bits in bits 7..1, odd parity in bit 0.
        let ones = (*b & 0xFE).count_ones();
        *b = (*b & 0xFE) | u8::from(ones % 2 == 0);
    }
    out
}

/// The DES key of a message: the configured key with `modifier` XORed in (cyclically over the
/// 14 bytes), spread to 16 bytes. The login uses the server's 14 random bytes as modifier,
/// the session after login the md5-crypt string of the password.
pub fn derive_key(des_key: &[u8; KEY_LEN], modifier: &[u8]) -> [u8; 16] {
    let mut k = *des_key;
    for (i, b) in modifier.iter().enumerate() {
        k[i % KEY_LEN] ^= b;
    }
    spread_key(&k)
}

/// Number of random pad bytes so that `plain_len - 2` bytes plus the checksum byte fill whole
/// DES blocks (the first two bytes, the length, are not encrypted).
pub fn pad_len(plain_len: usize) -> usize {
    (8 - (plain_len.saturating_sub(2) + 1) % 8) % 8
}

/// Encrypts a message in place: `buf` holds the two length bytes and the plain message; pad
/// bytes and the checksum are appended, everything after the length is CBC-encrypted under
/// `iv`, and the IV is appended in clear. The length bytes are set to the new length.
pub fn encrypt(buf: &mut Vec<u8>, key: &[u8; 16], pad: &[u8], iv: [u8; 8]) {
    let need = pad_len(buf.len());
    buf.extend((0..need).map(|i| pad.get(i).copied().unwrap_or(0)));
    let checksum = buf.iter().skip(2).fold(0u8, |c, b| c ^ b);
    buf.push(checksum);
    let cipher = TdesEde2::new(&Array::from(*key));
    let mut chain = iv;
    for block in buf[2..].as_chunks_mut::<8>().0 {
        let mut b = [0u8; 8];
        for (o, (x, c)) in b.iter_mut().zip(block.iter().zip(chain)) {
            *o = x ^ c;
        }
        let mut a = Array::from(b);
        cipher.encrypt_block(&mut a);
        block.copy_from_slice(&a);
        chain = a.into();
    }
    buf.extend_from_slice(&iv);
    let len = u16::try_from(buf.len() - 2).unwrap_or(u16::MAX);
    buf[..2].copy_from_slice(&len.to_be_bytes());
}

/// Why a frame could not be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CryptError {
    /// The encrypted part is not a whole number of blocks, or too short.
    #[error("encrypted length is not a whole number of DES blocks")]
    Length,
    /// The XOR checksum does not match (wrong key, or corrupted data).
    #[error("checksum mismatch (wrong key or corrupted message)")]
    Checksum,
}

/// Decrypts a frame in place (`frame` = two length bytes, the encrypted blocks and the IV).
/// Returns the length of the plain part (length bytes, message, padding; without checksum
/// byte and IV).
pub fn decrypt(frame: &mut [u8], key: &[u8; 16]) -> Result<usize, CryptError> {
    let enc_end = frame.len().checked_sub(8).ok_or(CryptError::Length)?;
    if enc_end < 2 + 8 || (enc_end - 2) % 8 != 0 {
        return Err(CryptError::Length);
    }
    let mut chain = [0u8; 8];
    chain.copy_from_slice(&frame[enc_end..]);
    let cipher = TdesEde2::new(&Array::from(*key));
    for block in frame[2..enc_end].as_chunks_mut::<8>().0 {
        let mut cbuf = [0u8; 8];
        cbuf.copy_from_slice(block);
        let mut a = Array::from(cbuf);
        cipher.decrypt_block(&mut a);
        for (o, (x, c)) in block.iter_mut().zip(a.iter().zip(chain)) {
            *o = x ^ c;
        }
        chain = cbuf;
    }
    if frame[2..enc_end].iter().fold(0u8, |c, b| c ^ b) != 0 {
        return Err(CryptError::Checksum);
    }
    Ok(enc_end - 1)
}

const B64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn b64(out: &mut String, a: u8, b: u8, c: u8, n: usize) {
    let mut v = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
    for _ in 0..n {
        out.push(char::from(B64[(v & 0x3F) as usize]));
        v >>= 6;
    }
}

/// The salt of an md5-crypt string or a bare salt: after an optional `$1$`, up to the next `$`,
/// at most eight characters.
pub fn crypt_salt(s: &str) -> &str {
    let s = s.strip_prefix("$1$").unwrap_or(s);
    let s = s.split('$').next().unwrap_or("");
    match s.char_indices().nth(8) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// md5-crypt of `password` with `salt` (the FreeBSD `$1$` scheme), as `$1$<salt>$<hash>`.
pub fn md5_crypt(password: &[u8], salt: &str) -> String {
    let salt = crypt_salt(salt).as_bytes();
    let mut alt = Md5::new();
    alt.update(password);
    alt.update(salt);
    alt.update(password);
    let alt = alt.finalize();

    let mut ctx = Md5::new();
    ctx.update(password);
    ctx.update(b"$1$");
    ctx.update(salt);
    let mut left = password.len();
    while left > 0 {
        let n = left.min(16);
        ctx.update(&alt[..n]);
        left -= n;
    }
    let mut bits = password.len();
    while bits > 0 {
        if bits & 1 == 1 {
            ctx.update([0u8]);
        } else {
            ctx.update([password.first().copied().unwrap_or(0)]);
        }
        bits >>= 1;
    }
    let mut sum: [u8; 16] = ctx.finalize().into();

    for i in 0..1000 {
        let mut c = Md5::new();
        if i & 1 == 1 {
            c.update(password);
        } else {
            c.update(sum);
        }
        if i % 3 != 0 {
            c.update(salt);
        }
        if i % 7 != 0 {
            c.update(password);
        }
        if i & 1 == 1 {
            c.update(sum);
        } else {
            c.update(password);
        }
        sum = c.finalize().into();
    }

    let mut out = String::with_capacity(3 + salt.len() + 1 + 22);
    out.push_str("$1$");
    out.push_str(&String::from_utf8_lossy(salt));
    out.push('$');
    for (a, b, c) in [(0, 6, 12), (1, 7, 13), (2, 8, 14), (3, 9, 15), (4, 10, 5)] {
        b64(&mut out, sum[a], sum[b], sum[c], 4);
    }
    b64(&mut out, 0, 0, sum[11], 2);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known answers from `openssl passwd -1 -salt <salt> <password>`.
    #[test]
    fn md5_crypt_known_answers() {
        for (pw, salt, want) in [
            ("password", "abcdefgh", "$1$abcdefgh$G//4keteveJp0qb8z2DxG/"),
            ("hunter2", "saltstri", "$1$saltstri$T2/ewcphylZigUqYmbojG."),
            ("", "x", "$1$x$fwjfZtMwarkdetsjiQreU1"),
            (
                "a much longer password than sixteen bytes",
                "12345678",
                "$1$12345678$yLppq.aqtfjKiej5RWDLq/",
            ),
        ] {
            assert_eq!(md5_crypt(pw.as_bytes(), salt), want, "{pw:?}/{salt}");
        }
        // The salt may be given as a crypt string, and is cut at eight characters.
        assert_eq!(
            md5_crypt(b"password", "$1$abcdefgh$whatever"),
            "$1$abcdefgh$G//4keteveJp0qb8z2DxG/"
        );
        assert_eq!(crypt_salt("abcdefghij"), "abcdefgh");
    }

    #[test]
    fn spread_key_sets_odd_parity_and_keeps_the_bits() {
        let k: [u8; 14] = core::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ 0xA5);
        let s = spread_key(&k);
        assert!(s.iter().all(|b| b.count_ones() % 2 == 1));
        // Reassemble the 112 key bits from bits 7..1 of every byte.
        let mut bits = Vec::new();
        for b in s {
            for i in (1..8).rev() {
                bits.push((b >> i) & 1);
            }
        }
        let mut back = [0u8; 14];
        for (i, chunk) in bits.chunks(8).enumerate() {
            back[i] = chunk.iter().fold(0, |a, b| (a << 1) | b);
        }
        assert_eq!(back, k);
    }

    /// Ciphertext from `openssl enc -des-ede-cbc -K 0123456789abcdeffedcba9876543210
    /// -iv 0011223344556677 -nopad` over the bytes 00..0F (their XOR checksum is zero).
    #[test]
    fn decrypt_matches_openssl() {
        let key = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ];
        let mut frame = vec![0x00, 0x18];
        frame.extend_from_slice(&[
            0x81, 0x8C, 0x0B, 0xF6, 0x65, 0xCA, 0x88, 0xED, 0x55, 0x29, 0x6F, 0x9D, 0xBC, 0xE2,
            0xAF, 0x50,
        ]);
        frame.extend_from_slice(&[0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77]);
        let plain = decrypt(&mut frame, &key).unwrap();
        assert_eq!(plain, 17);
        assert_eq!(&frame[2..18], &(0u8..16).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn encrypt_roundtrip_and_checksum() {
        let key = derive_key(&[7; 14], &[0xA5; 14]);
        for len in 3..60 {
            let plain: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let mut buf = plain.clone();
            encrypt(&mut buf, &key, &[0x5A; 8], [9; 8]);
            assert_eq!((buf.len() - 2 - 8) % 8, 0, "{len}");
            assert_eq!(
                usize::from(u16::from_be_bytes([buf[0], buf[1]])),
                buf.len() - 2
            );
            let mut wrong = buf.clone();
            let n = decrypt(&mut buf, &key).unwrap();
            assert_eq!(&buf[2..plain.len()], &plain[2..], "{len}");
            assert!(n >= plain.len());
            // Another key fails the checksum (nearly always; this key does for every length).
            let other = derive_key(&[8; 14], &[0xA5; 14]);
            assert_eq!(
                decrypt(&mut wrong, &other),
                Err(CryptError::Checksum),
                "{len}"
            );
        }
        assert_eq!(decrypt(&mut [0u8; 20], &key), Err(CryptError::Length));
    }
}
