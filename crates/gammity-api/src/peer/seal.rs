//! Sealing payloads that hold secrets (the shared config, AD-45 and AD-55) with
//! ChaCha20-Poly1305, so they stay confidential on a plaintext peer link.
//!
//! The key is derived from the shared secret like the signing key, with the info
//! `<domain label>/seal` (see [`super::auth`]). A sealed payload is
//! `nonce (12 random bytes) || ciphertext || tag (16 bytes)`. The associated data names the
//! protocol, what the payload is (for example `shared-config`) and its generation or revision,
//! so a sealed value can neither be presented as another kind nor replayed as an older
//! version of the same kind. During a rotation payloads sealed with the previous or the next
//! secret still open.

use std::fmt;

use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

use super::auth::{Domain, Secrets, derive};

/// Length of the authentication tag.
const TAG_LEN: usize = 16;

/// Why a payload could not be sealed or opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// No randomness for the nonce.
    NoRandomness,
    /// Too short, tampered with, sealed with another key, for other associated data or for
    /// another generation.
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

/// The sealing keys of one domain: the current one seals, every configured one opens.
pub struct Sealer {
    domain: Domain,
    /// The first entry is the current key.
    keys: Vec<LessSafeKey>,
}

impl fmt::Debug for Sealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sealer({}, ***)", self.domain.label())
    }
}

fn key(domain: Domain, secret: &[u8]) -> Result<LessSafeKey, SealError> {
    let raw = derive(domain, secret, "seal");
    UnboundKey::new(&CHACHA20_POLY1305, &raw[..])
        .map(LessSafeKey::new)
        .map_err(|_| SealError::Invalid)
}

/// The associated data: protocol, kind and generation, unambiguous.
fn aad(domain: Domain, kind: &str, generation: u64) -> Vec<u8> {
    format!("{}/seal\n{kind}\n{generation}", domain.label()).into_bytes()
}

impl Sealer {
    /// Keys of `domain` derived from the resolved secrets.
    pub fn new(domain: Domain, secrets: Secrets<'_>) -> Result<Self, SealError> {
        let mut keys = vec![key(domain, secrets.current)?];
        for s in [secrets.previous, secrets.next].into_iter().flatten() {
            keys.push(key(domain, s)?);
        }
        Ok(Self { domain, keys })
    }

    /// Seals `plaintext` as a payload of `kind` at `generation` (the revision or generation
    /// counter of what is sealed).
    pub fn seal(
        &self,
        plaintext: &[u8],
        kind: &str,
        generation: u64,
    ) -> Result<Vec<u8>, SealError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| SealError::NoRandomness)?;
        let mut out = Vec::with_capacity(NONCE_LEN + plaintext.len() + TAG_LEN);
        out.extend_from_slice(&nonce);
        let mut body = plaintext.to_vec();
        self.keys[0]
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad(self.domain, kind, generation)),
                &mut body,
            )
            .map_err(|_| SealError::Invalid)?;
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Opens a payload sealed as `kind` at `generation`, with any configured key.
    pub fn open(&self, sealed: &[u8], kind: &str, generation: u64) -> Result<Vec<u8>, SealError> {
        if sealed.len() < NONCE_LEN + TAG_LEN {
            return Err(SealError::Invalid);
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let aad = aad(self.domain, kind, generation);
        self.keys
            .iter()
            .find_map(|k| {
                let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
                let mut buf = body.to_vec();
                let plain = k
                    .open_in_place(nonce, Aad::from(aad.as_slice()), &mut buf)
                    .ok()?;
                Some(plain.to_vec())
            })
            .ok_or(SealError::Invalid)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::peer::auth::{CLUSTER, LINK};

    const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

    fn secrets(current: &[u8]) -> Secrets<'_> {
        Secrets {
            current,
            previous: None,
            next: None,
        }
    }

    #[test]
    fn seal_and_open_round_trip() {
        let s = Sealer::new(CLUSTER, secrets(SECRET)).unwrap();
        let sealed = s.seal(b"users and tokens", "shared-config", 7).unwrap();
        assert_eq!(sealed.len(), NONCE_LEN + 16 + TAG_LEN);
        assert!(!sealed.windows(5).any(|w| w == b"users"), "not readable");
        assert_eq!(
            s.open(&sealed, "shared-config", 7).unwrap(),
            b"users and tokens"
        );
        // Two seals of the same text differ (random nonce).
        assert_ne!(
            sealed,
            s.seal(b"users and tokens", "shared-config", 7).unwrap()
        );
    }

    #[test]
    fn tampering_other_data_generation_domain_or_key_fail() {
        let s = Sealer::new(CLUSTER, secrets(SECRET)).unwrap();
        let sealed = s.seal(b"payload", "shared-config", 7).unwrap();
        assert_eq!(s.open(&sealed, "other", 7), Err(SealError::Invalid));
        // An older (or newer) generation cannot be passed off as this one.
        assert_eq!(s.open(&sealed, "shared-config", 6), Err(SealError::Invalid));
        assert_eq!(s.open(&sealed, "shared-config", 8), Err(SealError::Invalid));
        for i in 0..sealed.len() {
            let mut t = sealed.clone();
            t[i] ^= 1;
            assert_eq!(
                s.open(&t, "shared-config", 7),
                Err(SealError::Invalid),
                "byte {i}"
            );
        }
        assert_eq!(
            s.open(&sealed[..10], "shared-config", 7),
            Err(SealError::Invalid)
        );
        let other = Sealer::new(CLUSTER, secrets(b"another secret of enough length!")).unwrap();
        assert_eq!(
            other.open(&sealed, "shared-config", 7),
            Err(SealError::Invalid)
        );
        let link = Sealer::new(LINK, secrets(SECRET)).unwrap();
        assert_eq!(
            link.open(&sealed, "shared-config", 7),
            Err(SealError::Invalid)
        );
    }

    #[test]
    fn previous_and_next_keys_still_open() {
        const NEW: &[u8] = b"the new secret after the rotation";
        let old = Sealer::new(CLUSTER, secrets(SECRET)).unwrap();
        let sealed = old.seal(b"payload", "x", 1).unwrap();
        let rotated = Sealer::new(
            CLUSTER,
            Secrets {
                current: NEW,
                previous: Some(SECRET),
                next: None,
            },
        )
        .unwrap();
        assert_eq!(rotated.open(&sealed, "x", 1).unwrap(), b"payload");
        let fresh = rotated.seal(b"new", "x", 1).unwrap();
        assert_eq!(old.open(&fresh, "x", 1), Err(SealError::Invalid));
        // A node that already accepts the coming secret opens what a rotated node sealed.
        let accepting = Sealer::new(
            CLUSTER,
            Secrets {
                current: SECRET,
                previous: None,
                next: Some(NEW),
            },
        )
        .unwrap();
        assert_eq!(accepting.open(&fresh, "x", 1).unwrap(), b"new");
    }
}
