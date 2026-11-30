//! Sealing payloads that hold secrets (the shared config, AD-45 and AD-55) with
//! ChaCha20-Poly1305, so they stay confidential on a plaintext cluster link.
//!
//! The key is derived from `cluster.secret` (HKDF info `seal`, see [`super::auth`]). A sealed
//! payload is `nonce (12 random bytes) || ciphertext || tag (16 bytes)`; the associated data
//! names what the payload is (for example `shared-config`), so a sealed value cannot be
//! presented as another kind. During a secret rotation payloads sealed with the previous key
//! still open.

use std::fmt;

use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

use super::auth::derive;

/// Length of the authentication tag.
const TAG_LEN: usize = 16;

/// Why a payload could not be sealed or opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// No randomness for the nonce.
    NoRandomness,
    /// Too short, tampered with, sealed with another key or for other associated data.
    Invalid,
}

impl fmt::Display for SealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoRandomness => "no randomness available for sealing",
            Self::Invalid => "the sealed payload is invalid or was sealed with another secret",
        })
    }
}

impl std::error::Error for SealError {}

/// The sealing keys.
pub struct Sealer {
    current: LessSafeKey,
    previous: Option<LessSafeKey>,
}

impl fmt::Debug for Sealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sealer(***)")
    }
}

fn key(secret: &[u8]) -> Result<LessSafeKey, SealError> {
    let raw = derive(secret, b"seal");
    UnboundKey::new(&CHACHA20_POLY1305, &raw[..])
        .map(LessSafeKey::new)
        .map_err(|_| SealError::Invalid)
}

impl Sealer {
    /// Keys derived from the resolved secrets.
    pub fn new(secret: &[u8], previous: Option<&[u8]>) -> Result<Self, SealError> {
        Ok(Self {
            current: key(secret)?,
            previous: previous.map(key).transpose()?,
        })
    }

    /// Seals `plaintext` for the associated data `aad`.
    pub fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, SealError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| SealError::NoRandomness)?;
        let mut out = Vec::with_capacity(NONCE_LEN + plaintext.len() + TAG_LEN);
        out.extend_from_slice(&nonce);
        let mut body = plaintext.to_vec();
        self.current
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut body,
            )
            .map_err(|_| SealError::Invalid)?;
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Opens a payload sealed for `aad` (with the current or the previous key).
    pub fn open(&self, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>, SealError> {
        if sealed.len() < NONCE_LEN + TAG_LEN {
            return Err(SealError::Invalid);
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let try_open = |k: &LessSafeKey| -> Option<Vec<u8>> {
            let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
            let mut buf = body.to_vec();
            let plain = k.open_in_place(nonce, Aad::from(aad), &mut buf).ok()?;
            Some(plain.to_vec())
        };
        try_open(&self.current)
            .or_else(|| self.previous.as_ref().and_then(try_open))
            .ok_or(SealError::Invalid)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

    #[test]
    fn seal_and_open_round_trip() {
        let s = Sealer::new(SECRET, None).unwrap();
        let sealed = s.seal(b"users and tokens", b"shared-config").unwrap();
        assert_eq!(sealed.len(), NONCE_LEN + 16 + TAG_LEN);
        assert!(!sealed.windows(5).any(|w| w == b"users"), "not readable");
        assert_eq!(
            s.open(&sealed, b"shared-config").unwrap(),
            b"users and tokens"
        );
        // Two seals of the same text differ (random nonce).
        assert_ne!(
            sealed,
            s.seal(b"users and tokens", b"shared-config").unwrap()
        );
    }

    #[test]
    fn tampering_other_data_or_another_key_fail() {
        let s = Sealer::new(SECRET, None).unwrap();
        let sealed = s.seal(b"payload", b"shared-config").unwrap();
        assert_eq!(s.open(&sealed, b"other"), Err(SealError::Invalid));
        for i in 0..sealed.len() {
            let mut t = sealed.clone();
            t[i] ^= 1;
            assert_eq!(
                s.open(&t, b"shared-config"),
                Err(SealError::Invalid),
                "byte {i}"
            );
        }
        assert_eq!(
            s.open(&sealed[..10], b"shared-config"),
            Err(SealError::Invalid)
        );
        let other = Sealer::new(b"another secret of enough length!", None).unwrap();
        assert_eq!(
            other.open(&sealed, b"shared-config"),
            Err(SealError::Invalid)
        );
    }

    #[test]
    fn the_previous_key_still_opens() {
        let old = Sealer::new(SECRET, None).unwrap();
        let sealed = old.seal(b"payload", b"x").unwrap();
        let rotated = Sealer::new(b"the new secret after the rotation", Some(SECRET)).unwrap();
        assert_eq!(rotated.open(&sealed, b"x").unwrap(), b"payload");
        let fresh = rotated.seal(b"new", b"x").unwrap();
        assert_eq!(old.open(&fresh, b"x"), Err(SealError::Invalid));
    }
}
