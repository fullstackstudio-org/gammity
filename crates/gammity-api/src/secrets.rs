//! Generated secrets (task 18.6): nobody types or copies a shared secret by hand.
//!
//! [`generate`] makes a secret from the operating system's CSPRNG (`getrandom`): 32 bytes
//! (256 bits) as unpadded URL-safe base64, 43 characters, which passes every length rule of the
//! config (cluster secret, link keys). [`generate_hex`] makes key material in the hex form some
//! fields need (a BISS session word, an AES content key). No secret made here is ever logged.

use zeroize::Zeroizing;

/// Bytes of randomness in a generated secret.
pub const SECRET_BYTES: usize = 32;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Unpadded URL-safe base64 (RFC 4648 section 5) of `bytes`.
#[must_use]
pub fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let take = chunk.len() + 1;
        for i in 0..take {
            let idx = (n >> (18 - 6 * i)) & 0x3f;
            out.push(char::from(ALPHABET[idx as usize]));
        }
    }
    out
}

/// Decodes unpadded URL-safe base64; `None` on any other character or an impossible length.
#[must_use]
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        }))
    }
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= value(*c)? << (18 - 6 * i);
        }
        let full = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&full[..chunk.len() - 1]);
    }
    Some(out)
}

/// `n` random bytes, `None` when the system has no randomness (then nothing may be made).
#[must_use]
pub fn random_bytes(n: usize) -> Option<Zeroizing<Vec<u8>>> {
    let mut buf = Zeroizing::new(vec![0u8; n]);
    getrandom::fill(&mut buf).ok()?;
    Some(buf)
}

/// A new shared secret: [`SECRET_BYTES`] random bytes as unpadded URL-safe base64.
#[must_use]
pub fn generate() -> Option<Zeroizing<String>> {
    random_bytes(SECRET_BYTES).map(|b| Zeroizing::new(base64url(&b)))
}

/// `bytes` random bytes as lowercase hex (`generate_hex(16)` is an AES-128 key).
#[must_use]
pub fn generate_hex(bytes: usize) -> Option<Zeroizing<String>> {
    random_bytes(bytes).map(|b| Zeroizing::new(crate::auth::crypto::hex(&b)))
}

/// The formats `POST /api/v1/secrets/generate` makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SecretFormat {
    /// 256 random bits as URL-safe base64 (cluster secret, link keys, tokens).
    #[default]
    Token,
    /// 16 random bytes as 32 hex digits (an AES-128 content key).
    Hex16,
    /// 8 random bytes as 16 hex digits (a BISS session word with its checksum bytes).
    Hex8,
    /// 6 random bytes as 12 hex digits (a BISS session word; the checksum is added).
    Hex6,
}

impl SecretFormat {
    /// A new secret of this format.
    #[must_use]
    pub fn generate(self) -> Option<Zeroizing<String>> {
        match self {
            Self::Token => generate(),
            Self::Hex16 => generate_hex(16),
            Self::Hex8 => generate_hex(8),
            Self::Hex6 => generate_hex(6),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn base64url_round_trips() {
        for n in 0..70 {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            let text = base64url(&data);
            assert!(!text.contains('='));
            assert_eq!(base64url_decode(&text).unwrap(), data, "{n}");
        }
        assert_eq!(base64url(b"\xfb\xff"), "-_8");
        assert_eq!(base64url_decode("a"), None);
        assert_eq!(base64url_decode("ab+c"), None);
    }

    #[test]
    fn generated_secrets_are_long_random_and_url_safe() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert_eq!(a.len(), 43);
        assert_ne!(*a, *b);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert!(a.len() >= gammity_config::model::MIN_LINK_KEY_LEN);
        assert_eq!(SecretFormat::Hex16.generate().unwrap().len(), 32);
        assert_eq!(SecretFormat::Hex6.generate().unwrap().len(), 12);
    }
}
