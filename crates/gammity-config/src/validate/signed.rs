//! Validation of signed access backends (`auth.backends[]` with `type: "signed"`).

use std::collections::HashMap;

use super::Validator;
use crate::model::{OnViewerLimit, SignedAuthBackend, SigningAlg, SigningKey};

/// Shortest shared secret of an `hs256` key (characters).
pub const MIN_HS256_SECRET: usize = 32;
/// Longest key id.
const MAX_KID: usize = 64;

/// Whether `kid` is a valid key id: 1 to 64 letters, digits, `.`, `_` and `-`.
#[must_use]
pub fn valid_kid(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= MAX_KID
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Decodes base64url (padding optional) into exactly 32 bytes.
#[must_use]
pub fn key_bytes(text: &str) -> Option<[u8; 32]> {
    let trimmed = text.trim().trim_end_matches('=');
    let bytes = data_encoding::BASE64URL_NOPAD
        .decode(trimmed.as_bytes())
        .ok()?;
    bytes.try_into().ok()
}

impl Validator {
    pub(super) fn signed_backend(&mut self, base: &str, s: &SignedAuthBackend) {
        if s.keys.is_empty() {
            self.error(
                &format!("{base}.keys"),
                "a signed backend needs at least one key: create one in the dashboard \
                 (Settings > Access) or with `gammity token keygen`",
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, k) in s.keys.iter().enumerate() {
            let kbase = format!("{base}.keys[{i}]");
            if !valid_kid(&k.kid) {
                self.error(
                    &format!("{kbase}.kid"),
                    "must be 1 to 64 letters, digits, `.`, `_` or `-`",
                );
            } else if let Some(first) = seen.insert(&k.kid, i) {
                self.error(
                    &format!("{kbase}.kid"),
                    format!("key id {:?} also appears in {base}.keys[{first}]", k.kid),
                );
            }
            self.signing_key(&kbase, k);
        }
        for (i, id) in s.revoked.iter().enumerate() {
            if id.is_empty() {
                self.error(&format!("{base}.revoked[{i}]"), "must not be empty");
            }
        }
        self.range(&format!("{base}.leeway_s"), s.leeway_s.into(), 0, 3600);
        if s.recheck_s > 0 && s.recheck_s < 5 {
            self.warn(
                &format!("{base}.recheck_s"),
                "re-checks more often than every 5 s cost a timer per session that often",
            );
        }
        let l = &s.limits;
        self.range(
            &format!("{base}.limits.notice_s"),
            l.notice_s.into(),
            1,
            86_400,
        );
        match (&l.notice_stream, l.on_limit) {
            (None, OnViewerLimit::Notice) => self.error(
                &format!("{base}.limits.notice_stream"),
                "on_limit \"notice\" needs a notice stream",
            ),
            (Some(stream), _) if !self.stream_ids.iter().any(|id| id == stream) => {
                let message = self.unknown_stream(stream);
                self.warn(&format!("{base}.limits.notice_stream"), message);
            }
            _ => {}
        }
    }

    fn signing_key(&mut self, base: &str, k: &SigningKey) {
        if let Some(secret) = &k.secret {
            self.secret(&format!("{base}.secret"), secret);
        }
        let literal = k.secret.as_ref().and_then(|s| s.literal());
        match k.alg {
            SigningAlg::Hs256 => {
                if k.secret.is_none() {
                    self.error(&format!("{base}.secret"), "an hs256 key needs its secret");
                }
                if literal.is_some_and(|s| s.chars().count() < MIN_HS256_SECRET) {
                    self.error(
                        &format!("{base}.secret"),
                        format!("must have at least {MIN_HS256_SECRET} characters"),
                    );
                }
                if k.public_key.is_some() {
                    self.error(
                        &format!("{base}.public_key"),
                        "only ed25519 keys have a public key",
                    );
                }
            }
            SigningAlg::Ed25519 => {
                if k.secret.is_none() && k.public_key.is_none() {
                    self.error(
                        &format!("{base}.public_key"),
                        "an ed25519 key needs its public key (or its private key in `secret`)",
                    );
                }
                if literal.is_some_and(|s| key_bytes(s).is_none()) {
                    self.error(
                        &format!("{base}.secret"),
                        "must be the 32-byte private key (seed) in base64url",
                    );
                }
                if k.public_key
                    .as_deref()
                    .is_some_and(|p| key_bytes(p).is_none())
                {
                    self.error(
                        &format!("{base}.public_key"),
                        "must be the 32-byte public key in base64url",
                    );
                }
            }
        }
    }
}
