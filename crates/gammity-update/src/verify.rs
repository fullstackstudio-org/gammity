//! Signature and checksum checks.

use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};

use crate::{Result, UpdateError, sums::to_hex};

/// Parses a minisign public key: the whole `minisign.pub` file or only its base64 line.
///
/// # Errors
///
/// [`UpdateError::Invalid`] when it is not a minisign Ed25519 public key.
pub fn parse_public_key(text: &str) -> Result<PublicKey> {
    let text = text.trim();
    let parsed = if text.contains('\n') {
        PublicKey::decode(text)
    } else {
        PublicKey::from_base64(text)
    };
    parsed.map_err(|e| UpdateError::Invalid(format!("invalid minisign public key: {e}")))
}

/// Verifies that `signature` (the text of a `.minisig` file) is a valid prehashed minisign
/// signature of `data` by `public_key`, and that its trusted comment names `expected_tag` as
/// a whole word (`gammity v1.2.3 SHA256SUMS` names `v1.2.3`, not `v1.2`). The trusted comment
/// is covered by the signature, so this ties the checksums to the release they belong to and
/// stops an old, validly signed `SHA256SUMS` from being served for another tag.
///
/// Legacy (non-prehashed) signatures are refused.
///
/// # Errors
///
/// [`UpdateError::Verification`] on any mismatch.
pub fn verify_signature(
    data: &[u8],
    signature: &str,
    public_key: &str,
    expected_tag: &str,
) -> Result<()> {
    let key = parse_public_key(public_key)?;
    let sig = Signature::decode(signature.trim()).map_err(|e| {
        UpdateError::Verification(format!(
            "SHA256SUMS.minisig is not a minisign signature: {e}"
        ))
    })?;
    key.verify(data, &sig, false).map_err(|e| {
        UpdateError::Verification(format!(
            "the signature of SHA256SUMS does not verify with the release key: {e}"
        ))
    })?;
    let comment = sig.trusted_comment();
    if !comment.split_whitespace().any(|word| word == expected_tag) {
        return Err(UpdateError::Verification(format!(
            "the signed trusted comment '{comment}' does not name the release {expected_tag}"
        )));
    }
    Ok(())
}

/// Checks the SHA-256 of `data` against `expected`.
///
/// # Errors
///
/// [`UpdateError::Verification`] on a mismatch.
pub fn verify_sha256(data: &[u8], expected: &[u8; 32], name: &str) -> Result<()> {
    let actual = Sha256::digest(data);
    if actual.as_slice() == expected.as_slice() {
        Ok(())
    } else {
        Err(UpdateError::Verification(format!(
            "checksum mismatch for {name}: SHA256SUMS says {}, the download is {}",
            to_hex(expected),
            to_hex(actual.as_slice())
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::TestKey;

    const FIXTURE_PUB: &str = include_str!("../tests/fixtures/test-only-minisign.pub");
    const FIXTURE_SUMS: &[u8] = include_bytes!("../tests/fixtures/SHA256SUMS");
    const FIXTURE_SIG: &str = include_str!("../tests/fixtures/SHA256SUMS.minisig");

    #[test]
    fn real_minisign_signature_verifies() {
        // Made by the minisign 0.12 CLI, like the release workflow does.
        verify_signature(FIXTURE_SUMS, FIXTURE_SIG, FIXTURE_PUB, "v9.9.9").expect("verifies");
        // The base64 line alone works as a key too.
        let line = FIXTURE_PUB.lines().nth(1).expect("key line");
        verify_signature(FIXTURE_SUMS, FIXTURE_SIG, line, "v9.9.9").expect("verifies");
    }

    #[test]
    fn real_signature_refused_for_other_tag_data_or_key() {
        for tag in ["v9.9.8", "v9.9", "9.9.9", "v9.9.9.1", "SHA256SUMS v9.9.9x"] {
            assert!(
                matches!(
                    verify_signature(FIXTURE_SUMS, FIXTURE_SIG, FIXTURE_PUB, tag),
                    Err(UpdateError::Verification(_))
                ),
                "accepted tag {tag}"
            );
        }
        let mut tampered = FIXTURE_SUMS.to_vec();
        tampered[0] ^= 1;
        assert!(verify_signature(&tampered, FIXTURE_SIG, FIXTURE_PUB, "v9.9.9").is_err());
        assert!(
            verify_signature(
                FIXTURE_SUMS,
                FIXTURE_SIG,
                crate::RELEASE_PUBLIC_KEY,
                "v9.9.9"
            )
            .is_err()
        );
    }

    #[test]
    fn testkit_signatures_verify() {
        let key = TestKey::new();
        let data = b"abc  file\n";
        let sig = key.sign(data, "gammity v1.0.0 SHA256SUMS");
        verify_signature(data, &sig, &key.public_key(), "v1.0.0").expect("verifies");
        // Wrong key.
        let other = TestKey::with_seed([9; 32]);
        assert!(verify_signature(data, &sig, &other.public_key(), "v1.0.0").is_err());
        // Tag not in the trusted comment.
        assert!(verify_signature(data, &sig, &key.public_key(), "v1.0.1").is_err());
        // Trusted comment edited after signing.
        let edited = sig.replace("v1.0.0", "v1.0.1");
        assert!(verify_signature(data, &edited, &key.public_key(), "v1.0.1").is_err());
        // Garbage.
        assert!(verify_signature(data, "nonsense", &key.public_key(), "v1.0.0").is_err());
        assert!(verify_signature(data, &sig, "nonsense", "v1.0.0").is_err());
    }

    #[test]
    fn legacy_signatures_refused() {
        let key = TestKey::new();
        let data = b"abc  file\n";
        let sig = key.sign_legacy(data, "gammity v1.0.0 SHA256SUMS");
        assert!(verify_signature(data, &sig, &key.public_key(), "v1.0.0").is_err());
    }

    #[test]
    fn checksum_mismatch_refused() {
        let data = b"tarball";
        let digest: [u8; 32] = Sha256::digest(data).into();
        verify_sha256(data, &digest, "x").expect("matches");
        let err = verify_sha256(b"tarbalL", &digest, "x").expect_err("mismatch");
        assert!(err.to_string().contains("checksum mismatch for x"));
    }
}
