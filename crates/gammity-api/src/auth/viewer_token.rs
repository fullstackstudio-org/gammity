//! Signed, expiring viewer tokens: compact JWTs (RFC 7519) signed with `HS256` (a shared
//! secret) or `EdDSA` (Ed25519), checked offline by the `signed` access backend.
//!
//! A token is `base64url(header).base64url(claims).base64url(signature)`. The header names
//! the key that signed it (`kid`); the algorithm comes from that key, never from the token
//! (an `alg` in the header that does not match the key is refused, so a token cannot pick a
//! weaker check). Claims gammity reads:
//!
//! | Claim | Meaning |
//! | --- | --- |
//! | `exp` | Expiry, Unix seconds (required). |
//! | `nbf` | Not valid before, Unix seconds. |
//! | `sub` | The viewer id (for example the CMS user id): sessions are counted per viewer. |
//! | `jti` | Token id, for revocation. |
//! | `streams` | Stream ids the token opens (`"*"` all, `"sport-*"` a prefix). Absent: all. |
//! | `ip` | The client address (or network, or range) the token is bound to. |
//! | `max_streams` | Most streams the viewer may watch at once. |
//! | `bind` | `"session"`: the token belongs to one play session (see [`BIND_SESSION`]). |
//!
//! Other claims (`iat`, `iss`, `aud`, ...) are ignored. Nothing here does I/O or reads the
//! clock: the caller passes the time.

use std::fmt;

use data_encoding::BASE64URL_NOPAD;
use gammity_config::model::{SignedAuthBackend, SigningAlg, SigningKey};
use gammity_config::secret::Secret;
use ring::hmac;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use super::crypto::{hex, sha256};

/// Longest token accepted (a token is a URL parameter, or the `s` field of a 512-byte SRT
/// stream id).
pub const MAX_TOKEN: usize = 4096;
/// Longest viewer id (`sub`) accepted.
pub const MAX_VIEWER: usize = 128;

/// The claims of a viewer token.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Claims {
    /// Expiry, Unix seconds.
    pub exp: u64,
    /// Not valid before, Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nbf: Option<u64>,
    /// Issued at, Unix seconds (informational).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<u64>,
    /// The viewer id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    /// The token id (for revocation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    /// The streams the token opens; absent: all streams of the policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streams: Option<Vec<String>>,
    /// The client address, network or range the token is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// Most streams the viewer may watch at the same time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_streams: Option<u32>,
    /// What the token is bound to besides `ip`: [`BIND_SESSION`] is the only value; a token
    /// with another value is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<String>,
}

/// The `bind` value that binds a token to one play session: the first session that presents
/// it binds it to its client (address; for HLS and DASH also the `User-Agent`), and the token
/// is refused for every other client until it expires. See
/// [`gammity_core::access::SessionBind`].
pub const BIND_SESSION: &str = "session";

#[derive(Debug, Serialize, Deserialize)]
struct Header {
    alg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    typ: Option<String>,
}

/// Why a token was not accepted. The texts are safe to show to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    /// Not three base64url parts, bad JSON, missing `exp`, or too long.
    Malformed,
    /// The `kid` names no key of the backend (or names none and the backend has several).
    UnknownKey,
    /// The key that signed it was retired.
    KeyRetired,
    /// The header's `alg` is not the algorithm of the key.
    WrongAlgorithm,
    /// The signature does not match.
    BadSignature,
    /// `exp` is past (beyond the leeway).
    Expired,
    /// `nbf` is still ahead (beyond the leeway).
    NotYetValid,
}

impl TokenError {
    /// A short reason for the client and the refusal log.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Malformed => "invalid token",
            Self::UnknownKey => "token signed with an unknown key",
            Self::KeyRetired => "token signed with a retired key",
            Self::WrongAlgorithm | Self::BadSignature => "invalid token signature",
            Self::Expired => "token expired",
            Self::NotYetValid => "token not yet valid",
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

/// The JWT `alg` of a key algorithm.
#[must_use]
pub fn jwt_alg(alg: SigningAlg) -> &'static str {
    match alg {
        SigningAlg::Hs256 => "HS256",
        SigningAlg::Ed25519 => "EdDSA",
    }
}

/// The key material of one key, resolved.
enum Material {
    Hs256(hmac::Key),
    Ed25519 {
        public: [u8; 32],
        pair: Option<Ed25519KeyPair>,
    },
}

/// One usable key.
pub struct Key {
    kid: String,
    alg: SigningAlg,
    retire_at: Option<u64>,
    material: Material,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key")
            .field("kid", &self.kid)
            .field("alg", &self.alg)
            .field("retire_at", &self.retire_at)
            .finish_non_exhaustive()
    }
}

impl Key {
    /// Resolves a configured key (its secret may be an `${env:..}` reference).
    ///
    /// # Errors
    ///
    /// A message (without the secret) when the secret cannot be resolved or is not a key.
    pub fn from_config(k: &SigningKey) -> Result<Self, String> {
        let resolve = |s: &Secret| {
            s.resolve()
                .map(std::borrow::Cow::into_owned)
                .map_err(|e| format!("key {}: {e}", k.kid))
        };
        let material = match k.alg {
            SigningAlg::Hs256 => {
                let secret = k
                    .secret
                    .as_ref()
                    .ok_or_else(|| format!("key {}: no secret", k.kid))
                    .and_then(resolve)?;
                if secret.chars().count() < gammity_config::validate::MIN_HS256_SECRET {
                    return Err(format!("key {}: the secret is too short", k.kid));
                }
                Material::Hs256(hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()))
            }
            SigningAlg::Ed25519 => {
                let pair =
                    match &k.secret {
                        Some(s) => {
                            let seed = gammity_config::validate::key_bytes(&resolve(s)?)
                                .ok_or_else(|| {
                                    format!(
                                        "key {}: the private key is not 32 bytes of base64url",
                                        k.kid
                                    )
                                })?;
                            Some(Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| {
                                format!("key {}: not an Ed25519 private key", k.kid)
                            })?)
                        }
                        None => None,
                    };
                let public = match (&k.public_key, &pair) {
                    (Some(p), pair) => {
                        let public = gammity_config::validate::key_bytes(p).ok_or_else(|| {
                            format!("key {}: the public key is not 32 bytes of base64url", k.kid)
                        })?;
                        if pair
                            .as_ref()
                            .is_some_and(|pair| pair.public_key().as_ref() != public)
                        {
                            return Err(format!(
                                "key {}: the public key does not belong to the private key",
                                k.kid
                            ));
                        }
                        public
                    }
                    (None, Some(pair)) => pair
                        .public_key()
                        .as_ref()
                        .try_into()
                        .map_err(|_| format!("key {}: unexpected public key size", k.kid))?,
                    (None, None) => return Err(format!("key {}: no public key", k.kid)),
                };
                Material::Ed25519 { public, pair }
            }
        };
        Ok(Self {
            kid: k.kid.clone(),
            alg: k.alg,
            retire_at: k.retire_at,
            material,
        })
    }

    /// The key id.
    #[must_use]
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The algorithm.
    #[must_use]
    pub fn alg(&self) -> SigningAlg {
        self.alg
    }

    /// Whether this key can sign (holds the secret or the private key).
    #[must_use]
    pub fn can_sign(&self) -> bool {
        match &self.material {
            Material::Hs256(_) => true,
            Material::Ed25519 { pair, .. } => pair.is_some(),
        }
    }

    /// Whether the key is retired at `now`.
    #[must_use]
    pub fn retired(&self, now: u64) -> bool {
        self.retire_at.is_some_and(|t| t <= now)
    }

    /// The Ed25519 public key (base64url), `None` for an `hs256` key.
    #[must_use]
    pub fn public_key(&self) -> Option<String> {
        match &self.material {
            Material::Hs256(_) => None,
            Material::Ed25519 { public, .. } => Some(BASE64URL_NOPAD.encode(public)),
        }
    }

    fn sign_bytes(&self, input: &[u8]) -> Option<Vec<u8>> {
        match &self.material {
            Material::Hs256(key) => Some(hmac::sign(key, input).as_ref().to_vec()),
            Material::Ed25519 { pair, .. } => {
                pair.as_ref().map(|p| p.sign(input).as_ref().to_vec())
            }
        }
    }

    fn verify_bytes(&self, input: &[u8], signature: &[u8]) -> bool {
        match &self.material {
            Material::Hs256(key) => hmac::verify(key, input, signature).is_ok(),
            Material::Ed25519 { public, .. } => UnparsedPublicKey::new(&ED25519, public)
                .verify(input, signature)
                .is_ok(),
        }
    }

    /// Signs `claims` into a token.
    ///
    /// # Errors
    ///
    /// When the key cannot sign (an Ed25519 key without its private key) or the claims do not
    /// serialise.
    pub fn sign(&self, claims: &Claims) -> Result<String, String> {
        let header = Header {
            alg: jwt_alg(self.alg).to_owned(),
            kid: Some(self.kid.clone()),
            typ: Some("JWT".to_owned()),
        };
        let header = serde_json::to_vec(&header).map_err(|e| e.to_string())?;
        let claims = serde_json::to_vec(claims).map_err(|e| e.to_string())?;
        let input = format!(
            "{}.{}",
            BASE64URL_NOPAD.encode(&header),
            BASE64URL_NOPAD.encode(&claims)
        );
        let signature = self
            .sign_bytes(input.as_bytes())
            .ok_or_else(|| format!("key {} has no private key and cannot sign", self.kid))?;
        Ok(format!("{input}.{}", BASE64URL_NOPAD.encode(&signature)))
    }
}

/// The keys of a signed backend.
#[derive(Debug, Default)]
pub struct Keyring {
    keys: Vec<Key>,
}

impl Keyring {
    /// The keys of `backend`.
    ///
    /// # Errors
    ///
    /// The first key that cannot be used.
    pub fn from_config(backend: &SignedAuthBackend) -> Result<Self, String> {
        let keys = backend
            .keys
            .iter()
            .map(Key::from_config)
            .collect::<Result<Vec<_>, _>>()?;
        if keys.is_empty() {
            return Err("the backend has no keys".to_owned());
        }
        Ok(Self { keys })
    }

    /// A keyring of these keys (tests).
    #[must_use]
    pub fn new(keys: Vec<Key>) -> Self {
        Self { keys }
    }

    /// The keys, in config order.
    #[must_use]
    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    /// The key new tokens are signed with at `now`: the last key that can sign and has no
    /// retire time (else the last one that can sign and is not retired yet).
    #[must_use]
    pub fn signing_key(&self, now: u64) -> Option<&Key> {
        let usable = |k: &&Key| k.can_sign() && !k.retired(now);
        self.keys
            .iter()
            .rev()
            .filter(usable)
            .find(|k| k.retire_at.is_none())
            .or_else(|| self.keys.iter().rev().find(usable))
    }

    /// The key `kid`.
    #[must_use]
    pub fn get(&self, kid: &str) -> Option<&Key> {
        self.keys.iter().find(|k| k.kid == kid)
    }

    /// Checks `token` at `now` (Unix seconds) and returns its claims. `leeway` seconds of
    /// clock skew are allowed on `exp` and `nbf`. With `check_expiry` false an expired token
    /// passes (a running session that only needs the signature and the key re-checked).
    ///
    /// # Errors
    ///
    /// Why the token is not accepted.
    pub fn verify(
        &self,
        token: &str,
        now: u64,
        leeway: u64,
        check_expiry: bool,
    ) -> Result<Claims, TokenError> {
        if token.len() > MAX_TOKEN {
            return Err(TokenError::Malformed);
        }
        let mut parts = token.split('.');
        let (Some(h), Some(c), Some(s), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(TokenError::Malformed);
        };
        // A JWT has no padding: a token with `=` is refused, so a padded copy of a token can
        // never pass as another token (see `fingerprint`). The decoder also refuses
        // non-canonical trailing bits.
        if token.contains('=') {
            return Err(TokenError::Malformed);
        }
        let decode = |part: &str| {
            BASE64URL_NOPAD
                .decode(part.as_bytes())
                .map_err(|_| TokenError::Malformed)
        };
        let header: Header =
            serde_json::from_slice(&decode(h)?).map_err(|_| TokenError::Malformed)?;
        let key = match header.kid.as_deref() {
            Some(kid) => self.get(kid).ok_or(TokenError::UnknownKey)?,
            // Without a `kid` only a backend with one key knows which one is meant.
            None => match self.keys.as_slice() {
                [only] => only,
                _ => return Err(TokenError::UnknownKey),
            },
        };
        if header.alg != jwt_alg(key.alg) {
            return Err(TokenError::WrongAlgorithm);
        }
        let signature = decode(s)?;
        let input_len = h.len() + 1 + c.len();
        if !key.verify_bytes(&token.as_bytes()[..input_len], &signature) {
            return Err(TokenError::BadSignature);
        }
        // Only a signed token says whether its key is retired: an unsigned one is just invalid.
        if key.retired(now) {
            return Err(TokenError::KeyRetired);
        }
        let claims: Claims =
            serde_json::from_slice(&decode(c)?).map_err(|_| TokenError::Malformed)?;
        if check_expiry && claims.exp.saturating_add(leeway) <= now {
            return Err(TokenError::Expired);
        }
        if claims
            .nbf
            .is_some_and(|nbf| nbf > now.saturating_add(leeway))
        {
            return Err(TokenError::NotYetValid);
        }
        if claims
            .sub
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > MAX_VIEWER)
        {
            return Err(TokenError::Malformed);
        }
        Ok(claims)
    }
}

/// A short, non-secret fingerprint of a token (16 hex characters of a SHA-256): the key of the
/// session a request-based client (HLS, DASH) continues and of a `bind: "session"` binding.
///
/// It covers the signed part (`header.claims`) only, not the raw text: the signature pins
/// that part byte for byte, so every textual variant of one valid token (another spelling of
/// the signature) maps to the same fingerprint and cannot open a binding of its own.
#[must_use]
pub fn fingerprint(token: &str) -> String {
    let signed = token.rsplit_once('.').map_or(token, |(input, _)| input);
    hex(&sha256(signed.as_bytes())[..8])
}

/// A new random key of `alg` named `kid`, created at `now`. `None` when no randomness is
/// available.
#[must_use]
pub fn generate(kid: &str, alg: SigningAlg, now: u64) -> Option<SigningKey> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).ok()?;
    let encoded = BASE64URL_NOPAD.encode(&seed);
    let public_key = match alg {
        SigningAlg::Hs256 => None,
        SigningAlg::Ed25519 => {
            let pair = Ed25519KeyPair::from_seed_unchecked(&seed).ok()?;
            Some(BASE64URL_NOPAD.encode(pair.public_key().as_ref()))
        }
    };
    Some(SigningKey {
        kid: kid.to_owned(),
        alg,
        secret: Some(Secret::new(encoded)),
        public_key,
        created: Some(now),
        retire_at: None,
    })
}

/// A key id for a key created at `now` that is not among `taken`: `k<YYYYMMDD>`, then
/// `k<YYYYMMDD>-2`, `-3`, ...
#[must_use]
pub fn new_kid(now: u64, taken: &[&str]) -> String {
    let days = i64::try_from(now / 86_400).unwrap_or(0);
    let day = crate::session_stats::record::day_name(days).replace('-', "");
    let base = format!("k{day}");
    let free = |id: &str| !taken.contains(&id);
    if free(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| free(id))
        .unwrap_or(base)
}

/// The JWKS (RFC 7517) of the Ed25519 keys of `keyring` that are not retired at `now`:
/// what another verifier needs. `hs256` keys are secret and never listed.
#[must_use]
pub fn jwks(keyring: &Keyring, now: u64) -> serde_json::Value {
    let keys: Vec<serde_json::Value> = keyring
        .keys()
        .iter()
        .filter(|k| !k.retired(now))
        .filter_map(|k| {
            k.public_key().map(|x| {
                serde_json::json!({
                    "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig",
                    "kid": k.kid(), "x": x,
                })
            })
        })
        .collect();
    serde_json::json!({ "keys": keys })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn hs(kid: &str, secret: &str) -> SigningKey {
        SigningKey {
            kid: kid.to_owned(),
            alg: SigningAlg::Hs256,
            secret: Some(Secret::new(secret)),
            public_key: None,
            created: None,
            retire_at: None,
        }
    }

    fn ring(keys: &[SigningKey]) -> Keyring {
        Keyring::new(keys.iter().map(|k| Key::from_config(k).unwrap()).collect())
    }

    fn claims(exp: u64) -> Claims {
        Claims {
            exp,
            sub: Some("viewer-7".into()),
            jti: Some("t1".into()),
            streams: Some(vec!["news".into()]),
            max_streams: Some(1),
            ..Claims::default()
        }
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn hs256_round_trip_and_a_known_vector() {
        let keyring = ring(&[hs("k1", SECRET)]);
        let key = keyring.signing_key(NOW).unwrap();
        let token = key.sign(&claims(NOW + 60)).unwrap();
        assert_eq!(
            keyring.verify(&token, NOW, 0, true).unwrap(),
            claims(NOW + 60)
        );
        // A token computed outside gammity (Python's `hmac`, the same bytes PyJWT 2.x gives for
        // jwt.encode({"exp": 1800000060, "sub": "viewer-7"}, SECRET, "HS256",
        //            headers={"kid": "k1"})).
        let token = "eyJhbGciOiJIUzI1NiIsImtpZCI6ImsxIiwidHlwIjoiSldUIn0.\
                     eyJleHAiOjE4MDAwMDAwNjAsInN1YiI6InZpZXdlci03In0.\
                     tn2KfDqmev7339aSgkTF9T5IZbRxHVWOM1ZTP6Sir5o";
        let c = keyring.verify(token, NOW, 0, true).unwrap();
        assert_eq!(c.exp, 1_800_000_060);
        assert_eq!(c.sub.as_deref(), Some("viewer-7"));
    }

    #[test]
    fn ed25519_round_trip_and_rfc8032_vector() {
        // RFC 8032 section 7.1, test 1.
        let seed = "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A";
        let public = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";
        let key = SigningKey {
            kid: "ed".into(),
            alg: SigningAlg::Ed25519,
            secret: Some(Secret::new(seed)),
            public_key: Some(public.into()),
            created: None,
            retire_at: None,
        };
        let keyring = ring(std::slice::from_ref(&key));
        let token = keyring
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 60))
            .unwrap();
        assert!(
            token
                .starts_with(&BASE64URL_NOPAD.encode(br#"{"alg":"EdDSA","kid":"ed","typ":"JWT"}"#))
        );
        assert!(keyring.verify(&token, NOW, 0, true).is_ok());
        // A verifier with only the public key accepts it, but cannot sign.
        let verify_only = ring(&[SigningKey {
            secret: None,
            ..key.clone()
        }]);
        assert!(verify_only.verify(&token, NOW, 0, true).is_ok());
        assert!(verify_only.signing_key(NOW).is_none());
        // A public key that does not belong to the private key is refused.
        let wrong = SigningKey {
            public_key: Some(BASE64URL_NOPAD.encode(&[7u8; 32])),
            ..key
        };
        assert!(Key::from_config(&wrong).is_err());
        // The JWKS lists it.
        let jwks = jwks(&keyring, NOW);
        assert_eq!(jwks["keys"][0]["x"], public);
        assert_eq!(jwks["keys"][0]["kid"], "ed");
    }

    /// The tokens the PHP and the Python example of `docs/viewer-tokens.md` print (both give
    /// the same bytes).
    #[test]
    fn the_php_and_python_examples_of_the_docs_verify() {
        let hs = ring(&[hs("k1", SECRET)]);
        let ed = ring(&[SigningKey {
            kid: "ed".into(),
            alg: SigningAlg::Ed25519,
            secret: None,
            public_key: Some("11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo".into()),
            created: None,
            retire_at: None,
        }]);
        let want = Claims {
            exp: 1_800_000_060,
            sub: Some("user-42".into()),
            jti: Some("order-981".into()),
            streams: Some(vec!["news".into(), "sport-*".into()]),
            max_streams: Some(1),
            ..Claims::default()
        };
        let body = "eyJleHAiOjE4MDAwMDAwNjAsInN1YiI6InVzZXItNDIiLCJzdHJlYW1zIjpbIm5ld3MiLCJzcG9ydC0q\
                    Il0sIm1heF9zdHJlYW1zIjoxLCJqdGkiOiJvcmRlci05ODEifQ";
        let hs_token = format!(
            "eyJhbGciOiJIUzI1NiIsImtpZCI6ImsxIiwidHlwIjoiSldUIn0.{body}.\
             obSXeaoskmRRgAqvNP8C91My3EEWyWKpkvfB8lOlNaM"
        );
        let ed_token = format!(
            "eyJhbGciOiJFZERTQSIsImtpZCI6ImVkIiwidHlwIjoiSldUIn0.{body}.\
             CWeg-hcAtI4sYUrbzpHCVzoohjWAzjuPXlFc8O4AN82jVe1FquFwi2duAMUeINKxWSCnNIHQed3EqNXsZZ5BBA"
        );
        assert_eq!(hs.verify(&hs_token, NOW, 0, true).unwrap(), want);
        assert_eq!(ed.verify(&ed_token, NOW, 0, true).unwrap(), want);
        assert_eq!(
            ed.verify(&hs_token, NOW, 0, true),
            Err(TokenError::UnknownKey)
        );
    }

    #[test]
    fn expiry_and_not_before_with_leeway() {
        let keyring = ring(&[hs("k1", SECRET)]);
        let key = keyring.signing_key(NOW).unwrap();
        let token = key.sign(&claims(NOW)).unwrap();
        assert_eq!(
            keyring.verify(&token, NOW, 0, true),
            Err(TokenError::Expired)
        );
        assert!(keyring.verify(&token, NOW, 30, true).is_ok());
        assert_eq!(
            keyring.verify(&token, NOW + 30, 30, true),
            Err(TokenError::Expired)
        );
        // A running session re-checked without expiry.
        assert!(keyring.verify(&token, NOW + 3600, 0, false).is_ok());
        let mut early = claims(NOW + 600);
        early.nbf = Some(NOW + 100);
        let token = key.sign(&early).unwrap();
        assert_eq!(
            keyring.verify(&token, NOW, 30, true),
            Err(TokenError::NotYetValid)
        );
        assert!(keyring.verify(&token, NOW + 80, 30, true).is_ok());
    }

    #[test]
    fn tampering_is_detected() {
        let keyring = ring(&[hs("k1", SECRET)]);
        let token = keyring
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 60))
            .unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        // Other claims under the old signature.
        let mut forged = claims(NOW + 60);
        forged.streams = Some(vec!["*".into()]);
        forged.max_streams = Some(99);
        let body = BASE64URL_NOPAD.encode(&serde_json::to_vec(&forged).unwrap());
        let tampered = format!("{}.{body}.{}", parts[0], parts[2]);
        assert_eq!(
            keyring.verify(&tampered, NOW, 0, true),
            Err(TokenError::BadSignature)
        );
        // A flipped signature character.
        let mut sig = parts[2].to_owned().into_bytes();
        sig[3] = if sig[3] == b'A' { b'B' } else { b'A' };
        let tampered = format!(
            "{}.{}.{}",
            parts[0],
            parts[1],
            String::from_utf8(sig).unwrap()
        );
        assert_eq!(
            keyring.verify(&tampered, NOW, 0, true),
            Err(TokenError::BadSignature)
        );
        // `alg: none` and an HS256 header on an Ed25519 key are refused.
        let none = BASE64URL_NOPAD.encode(br#"{"alg":"none","kid":"k1"}"#);
        assert_eq!(
            keyring.verify(&format!("{none}.{}.", parts[1]), NOW, 0, true),
            Err(TokenError::WrongAlgorithm)
        );
        for junk in ["", "a.b", "a.b.c.d", "%%%.e30.", &"x".repeat(MAX_TOKEN + 1)] {
            assert!(keyring.verify(junk, NOW, 0, true).is_err(), "{junk}");
        }
    }

    #[test]
    fn a_wrong_or_unknown_key_is_refused() {
        let ours = ring(&[hs("k1", SECRET)]);
        let theirs = ring(&[hs("k1", "another-secret-of-thirty-two-chars")]);
        let token = theirs
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 60))
            .unwrap();
        assert_eq!(
            ours.verify(&token, NOW, 0, true),
            Err(TokenError::BadSignature)
        );
        let other_kid = ring(&[hs("k9", SECRET)]);
        let token = other_kid
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 60))
            .unwrap();
        assert_eq!(
            ours.verify(&token, NOW, 0, true),
            Err(TokenError::UnknownKey)
        );
        // A secret that is too short is not a key.
        assert!(Key::from_config(&hs("k1", "short")).is_err());
    }

    #[test]
    fn rotation_keeps_issued_tokens_until_the_old_key_retires() {
        let mut old = hs("k1", SECRET);
        let new = hs("k2", "fedcba9876543210fedcba9876543210");
        let before = ring(std::slice::from_ref(&old));
        let issued = before
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 7200))
            .unwrap();
        // Rotation: the old key retires in an hour, the new one signs from now on.
        old.retire_at = Some(NOW + 3600);
        let after = ring(&[old, new]);
        assert_eq!(after.signing_key(NOW).unwrap().kid(), "k2");
        assert!(after.verify(&issued, NOW + 10, 0, true).is_ok());
        let fresh = after
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 7200))
            .unwrap();
        assert!(after.verify(&fresh, NOW + 10, 0, true).is_ok());
        // After the overlap window the old key's tokens are refused.
        assert_eq!(
            after.verify(&issued, NOW + 3600, 0, true),
            Err(TokenError::KeyRetired)
        );
        assert!(after.verify(&fresh, NOW + 3600, 0, true).is_ok());
    }

    #[test]
    fn generated_keys_work_and_kids_are_unique() {
        for alg in [SigningAlg::Hs256, SigningAlg::Ed25519] {
            let k = generate("k1", alg, NOW).unwrap();
            let keyring = ring(&[k]);
            let token = keyring
                .signing_key(NOW)
                .unwrap()
                .sign(&claims(NOW + 5))
                .unwrap();
            assert!(keyring.verify(&token, NOW, 0, true).is_ok());
        }
        assert_eq!(new_kid(NOW, &["x"]), "k20270115");
        assert_eq!(new_kid(NOW, &["k20270115"]), "k20270115-2");
        assert_eq!(new_kid(NOW, &["k20270115", "k20270115-2"]), "k20270115-3");
        assert_eq!(fingerprint("abc").len(), 16);
    }

    #[test]
    fn padded_or_respelled_tokens_are_refused_and_the_fingerprint_is_canonical() {
        let keyring = ring(&[hs("k1", SECRET)]);
        let token = keyring
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 60))
            .unwrap();
        assert!(keyring.verify(&token, NOW, 0, true).is_ok());
        let (head, sig) = token.rsplit_once('.').unwrap();
        let (h, c) = head.split_once('.').unwrap();
        for padded in [
            format!("{token}="),
            format!("{token}=="),
            format!("{h}=.{c}.{sig}"),
            format!("{h}.{c}==.{sig}"),
            format!("{h}.{c}.={sig}"),
        ] {
            assert_eq!(
                keyring.verify(&padded, NOW, 0, true),
                Err(TokenError::Malformed),
                "{padded}"
            );
        }
        // An HS256 signature is 32 bytes: 43 characters whose last one carries two unused
        // bits. Setting them spells the same bytes differently; the decoder refuses it.
        let last = sig.chars().last().unwrap();
        let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let index = alphabet.find(last).unwrap();
        let respelled_last = alphabet.as_bytes()[index | 1] as char;
        let respelled = format!("{head}.{}{respelled_last}", &sig[..sig.len() - 1]);
        assert_ne!(respelled, token);
        assert_eq!(
            keyring.verify(&respelled, NOW, 0, true),
            Err(TokenError::Malformed)
        );
        // The fingerprint is stable and covers the signed part only, so no spelling of the
        // signature yields a fingerprint of its own.
        assert_eq!(fingerprint(&token), fingerprint(&token));
        assert_eq!(fingerprint(&token), fingerprint(&respelled));
        assert_eq!(fingerprint(&token), fingerprint(&format!("{token}=")));
        assert_eq!(fingerprint(&token), fingerprint(&format!("{head}.")));
        let other = keyring
            .signing_key(NOW)
            .unwrap()
            .sign(&claims(NOW + 61))
            .unwrap();
        assert_ne!(fingerprint(&token), fingerprint(&other));
    }
}
