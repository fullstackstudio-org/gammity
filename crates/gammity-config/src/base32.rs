//! Base32 (RFC 4648, alphabet `A-Z2-7`) for TOTP secrets: authenticator apps show and
//! accept secrets in this form.

/// The shortest TOTP key accepted, in bytes (RFC 4226 asks for at least 128 bits).
pub const MIN_TOTP_KEY: usize = 16;

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// `bytes` as upper-case base32 without padding.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &b in bytes {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// Decodes base32; case, spaces and trailing `=` padding are ignored. `None` for any other
/// character or an empty input.
#[must_use]
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    let mut any = false;
    for c in text.trim_end_matches('=').chars() {
        if c == ' ' {
            continue;
        }
        let upper = c.to_ascii_uppercase();
        let value = match upper {
            'A'..='Z' => u32::from(upper) - u32::from('A'),
            '2'..='7' => u32::from(upper) - u32::from('2') + 26,
            _ => return None,
        };
        any = true;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    any.then_some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors() {
        for (plain, encoded) in [
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(encode(plain.as_bytes()), encoded);
            assert_eq!(decode(encoded).unwrap(), plain.as_bytes());
        }
        assert_eq!(decode("mzxw 6ytb oi======").unwrap(), b"foobar");
        assert_eq!(decode("MZXW1"), None);
        assert_eq!(decode(""), None);
    }

    #[test]
    fn round_trip_of_a_totp_key() {
        let key: Vec<u8> = (0u8..20).collect();
        assert_eq!(decode(&encode(&key)).unwrap(), key);
    }
}
