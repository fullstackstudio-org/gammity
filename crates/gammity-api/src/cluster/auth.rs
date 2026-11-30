//! Signing and verifying node-to-node requests and responses (AD-45).
//!
//! Keys are derived from `cluster.secret` with HKDF-SHA256 (salt `gammity-cluster-v1`, info
//! `sign` for the HMAC key, `seal` for the sealing key, see [`super::seal`]); the secret itself
//! never leaves the process. A request carries four headers:
//!
//! - `X-Gammity-Node`: the id of the sending node,
//! - `X-Gammity-Timestamp`: its clock in Unix milliseconds,
//! - `X-Gammity-Nonce`: 16 random bytes as 32 hex characters,
//! - `X-Gammity-Signature`: hex `HMAC-SHA256(sign key, canonical request)`.
//!
//! The canonical request is the lines `gammity-cluster-v1`, method, path and query, hex SHA-256
//! of the body, timestamp, nonce and node id, joined by `\n`. The receiver refuses requests
//! whose timestamp is more than [`WINDOW`] away from its own clock, whose signature does not
//! verify (constant time, with the current and then the previous secret) or whose nonce it
//! has seen before (the nonce is only remembered after the signature verified, so nobody
//! without the secret can fill the cache).
//!
//! Answers are signed as well: `X-Gammity-Signature` over the lines
//! `gammity-cluster-v1-response`, the request's nonce, the status code, hex SHA-256 of the body
//! and the answering node's id. That ties an answer to its request, so a recorded answer
//! cannot be replayed and a node without the secret cannot pose as a peer.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::{hkdf, hmac};
use sha2::{Digest, Sha256};

/// Header with the id of the sending (or answering) node.
pub const NODE_HEADER: &str = "x-gammity-node";
/// Header with the sender's clock, Unix milliseconds.
pub const TIMESTAMP_HEADER: &str = "x-gammity-timestamp";
/// Header with the request nonce.
pub const NONCE_HEADER: &str = "x-gammity-nonce";
/// Header with the signature.
pub const SIGNATURE_HEADER: &str = "x-gammity-signature";

/// Requests further than this from the receiver's clock are refused.
pub const WINDOW: Duration = Duration::from_secs(30);

/// Salt of the key derivation; also names the protocol in the canonical strings.
const DOMAIN: &str = "gammity-cluster-v1";
const RESPONSE_DOMAIN: &str = "gammity-cluster-v1-response";

/// Most nonces remembered at once; beyond it requests are refused until old ones expire.
const NONCE_CAPACITY: usize = 65_536;

/// Unix milliseconds now.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Hex of `bytes`, lowercase.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Hex SHA-256 of `body`.
#[must_use]
pub fn body_hash(body: &[u8]) -> String {
    hex(&Sha256::digest(body))
}

/// Output length of an HKDF expansion into a raw key.
struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

/// Derives the 32-byte key `info` from `secret`.
pub(crate) fn derive(secret: &[u8], info: &[u8]) -> zeroize::Zeroizing<[u8; 32]> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, DOMAIN.as_bytes()).extract(secret);
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    let info = [info];
    // An expansion of 32 bytes from SHA-256 cannot fail (the limit is 255 * 32).
    if let Ok(okm) = prk.expand(&info, Len(32)) {
        let _ = okm.fill(&mut out[..]);
    }
    out
}

/// The signing keys: the current one and, during a rotation, the previous one.
pub struct SigningKeys {
    current: hmac::Key,
    previous: Option<hmac::Key>,
}

impl fmt::Debug for SigningKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKeys(***)")
    }
}

impl SigningKeys {
    /// Keys derived from the resolved secrets.
    #[must_use]
    pub fn new(secret: &[u8], previous: Option<&[u8]>) -> Self {
        let key = |s: &[u8]| hmac::Key::new(hmac::HMAC_SHA256, &derive(s, b"sign")[..]);
        Self {
            current: key(secret),
            previous: previous.map(key),
        }
    }

    fn sign_with(key: &hmac::Key, message: &str) -> String {
        hex(hmac::sign(key, message.as_bytes()).as_ref())
    }

    /// Whether `signature` (hex) is valid for `message` with the current or the previous key.
    /// The comparison is constant time ([`hmac::verify`]).
    fn verify(&self, message: &str, signature: &str) -> bool {
        let Some(tag) = unhex(signature) else {
            return false;
        };
        let ok = |key: &hmac::Key| hmac::verify(key, message.as_bytes(), &tag).is_ok();
        // Both keys are always tried, so the time does not tell which one matched.
        let current = ok(&self.current);
        let previous = self.previous.as_ref().is_some_and(ok);
        current | previous
    }

    /// The headers that sign a request.
    #[must_use]
    pub fn sign_request(
        &self,
        node: &str,
        method: &str,
        path_and_query: &str,
        body: &[u8],
        timestamp_ms: u64,
        nonce: &str,
    ) -> SignedHeaders {
        let message = canonical_request(
            method,
            path_and_query,
            &body_hash(body),
            timestamp_ms,
            nonce,
            node,
        );
        SignedHeaders {
            node: node.to_owned(),
            timestamp: timestamp_ms.to_string(),
            nonce: nonce.to_owned(),
            signature: Self::sign_with(&self.current, &message),
        }
    }

    /// The signature of an answer to the request with `nonce`.
    #[must_use]
    pub fn sign_response(&self, node: &str, nonce: &str, status: u16, body: &[u8]) -> String {
        Self::sign_with(
            &self.current,
            &canonical_response(nonce, status, &body_hash(body), node),
        )
    }

    /// Whether an answer of `node` to the request with `nonce` carries a valid signature.
    #[must_use]
    pub fn verify_response(
        &self,
        node: &str,
        nonce: &str,
        status: u16,
        body: &[u8],
        signature: &str,
    ) -> bool {
        self.verify(
            &canonical_response(nonce, status, &body_hash(body), node),
            signature,
        )
    }
}

fn canonical_request(
    method: &str,
    path_and_query: &str,
    body_hash: &str,
    timestamp_ms: u64,
    nonce: &str,
    node: &str,
) -> String {
    format!("{DOMAIN}\n{method}\n{path_and_query}\n{body_hash}\n{timestamp_ms}\n{nonce}\n{node}")
}

fn canonical_response(nonce: &str, status: u16, body_hash: &str, node: &str) -> String {
    format!("{RESPONSE_DOMAIN}\n{nonce}\n{status}\n{body_hash}\n{node}")
}

/// The signing headers of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    /// `X-Gammity-Node`.
    pub node: String,
    /// `X-Gammity-Timestamp`.
    pub timestamp: String,
    /// `X-Gammity-Nonce`.
    pub nonce: String,
    /// `X-Gammity-Signature`.
    pub signature: String,
}

/// A fresh random nonce (32 hex characters); `None` when the system has no randomness.
#[must_use]
pub fn new_nonce() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(hex(&bytes))
}

/// Why a request was refused. The text is safe to show and to log (no key material).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A signing header is missing or malformed.
    Missing,
    /// The sending node is not in `cluster.nodes`.
    UnknownNode,
    /// The timestamp is outside the window.
    Stale,
    /// The signature does not verify.
    BadSignature,
    /// The nonce was used before.
    Replay,
    /// Too many nonces to remember; try again shortly.
    Busy,
}

impl Refusal {
    /// The error code of the answer.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            _ => "unauthorized",
        }
    }

    /// A message for people.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Missing => "missing or malformed cluster signature headers",
            Self::UnknownNode => "the node is not part of this cluster",
            Self::Stale => "the request timestamp is outside the 30 s window (check the clocks)",
            Self::BadSignature => "the cluster signature is not valid",
            Self::Replay => "the request nonce was used before",
            Self::Busy => "too many cluster requests, try again shortly",
        }
    }
}

/// The parts of a request that are verified.
#[derive(Debug, Clone, Copy)]
pub struct RequestParts<'a> {
    /// `X-Gammity-Node`.
    pub node: Option<&'a str>,
    /// `X-Gammity-Timestamp`.
    pub timestamp: Option<&'a str>,
    /// `X-Gammity-Nonce`.
    pub nonce: Option<&'a str>,
    /// `X-Gammity-Signature`.
    pub signature: Option<&'a str>,
    /// Method.
    pub method: &'a str,
    /// Path and query exactly as received.
    pub path_and_query: &'a str,
    /// The body.
    pub body: &'a [u8],
}

/// Verifies requests: signature, time window and nonces.
#[derive(Debug)]
pub struct Verifier {
    keys: SigningKeys,
    nonces: Mutex<NonceCache>,
}

impl Verifier {
    /// A verifier with `keys`.
    #[must_use]
    pub fn new(keys: SigningKeys) -> Self {
        Self {
            keys,
            nonces: Mutex::new(NonceCache::default()),
        }
    }

    /// The keys, for signing answers and requests.
    #[must_use]
    pub fn keys(&self) -> &SigningKeys {
        &self.keys
    }

    /// Checks a request at `now_ms`; `known` tells whether a node id belongs to the cluster.
    /// Returns the verified node id.
    pub fn verify<'a>(
        &self,
        parts: &RequestParts<'a>,
        now_ms: u64,
        known: impl Fn(&str) -> bool,
    ) -> Result<&'a str, Refusal> {
        let (Some(node), Some(ts), Some(nonce), Some(signature)) =
            (parts.node, parts.timestamp, parts.nonce, parts.signature)
        else {
            return Err(Refusal::Missing);
        };
        if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Refusal::Missing);
        }
        let ts: u64 = ts.parse().map_err(|_| Refusal::Missing)?;
        if !known(node) {
            return Err(Refusal::UnknownNode);
        }
        let window = u64::try_from(WINDOW.as_millis()).unwrap_or(u64::MAX);
        if ts.abs_diff(now_ms) > window {
            return Err(Refusal::Stale);
        }
        let message = canonical_request(
            parts.method,
            parts.path_and_query,
            &body_hash(parts.body),
            ts,
            nonce,
            node,
        );
        if !self.keys.verify(&message, signature) {
            return Err(Refusal::BadSignature);
        }
        // Remembered until the timestamp leaves the window on either side.
        let expires = ts.saturating_add(window);
        self.nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node, nonce, expires, now_ms)?;
        Ok(node)
    }
}

/// The nonces seen within the window, per node.
#[derive(Debug, Default)]
struct NonceCache {
    seen: HashMap<(String, String), u64>,
}

impl NonceCache {
    fn insert(&mut self, node: &str, nonce: &str, expires: u64, now: u64) -> Result<(), Refusal> {
        let key = (node.to_owned(), nonce.to_ascii_lowercase());
        if let Some(&until) = self.seen.get(&key)
            && until >= now
        {
            return Err(Refusal::Replay);
        }
        if self.seen.len() >= NONCE_CAPACITY {
            self.seen.retain(|_, until| *until >= now);
            if self.seen.len() >= NONCE_CAPACITY {
                return Err(Refusal::Busy);
            }
        }
        self.seen.insert(key, expires);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn keys() -> SigningKeys {
        SigningKeys::new(b"0123456789abcdef0123456789abcdef", None)
    }

    fn known(id: &str) -> bool {
        matches!(id, "a" | "b")
    }

    struct Req {
        node: String,
        ts: String,
        nonce: String,
        sig: String,
        method: String,
        path: String,
        body: Vec<u8>,
    }

    impl Req {
        fn new(keys: &SigningKeys, nonce: &str) -> Self {
            let h = keys.sign_request("a", "POST", "/cluster/v1/x?y=1", b"{}", NOW, nonce);
            Self {
                node: h.node,
                ts: h.timestamp,
                nonce: h.nonce,
                sig: h.signature,
                method: "POST".into(),
                path: "/cluster/v1/x?y=1".into(),
                body: b"{}".to_vec(),
            }
        }

        fn parts(&self) -> RequestParts<'_> {
            RequestParts {
                node: Some(&self.node),
                timestamp: Some(&self.ts),
                nonce: Some(&self.nonce),
                signature: Some(&self.sig),
                method: &self.method,
                path_and_query: &self.path,
                body: &self.body,
            }
        }
    }

    fn nonce(n: u8) -> String {
        hex(&[n; 16])
    }

    #[test]
    fn a_signed_request_verifies_once() {
        let v = Verifier::new(keys());
        let r = Req::new(v.keys(), &nonce(1));
        assert_eq!(v.verify(&r.parts(), NOW, known), Ok("a"));
        assert_eq!(v.verify(&r.parts(), NOW + 10, known), Err(Refusal::Replay));
    }

    #[test]
    fn tampering_with_any_signed_part_is_refused() {
        let v = Verifier::new(keys());
        let mut n = 10;
        let mut check = |change: &dyn Fn(&mut Req), want: Refusal| {
            n += 1;
            let mut r = Req::new(v.keys(), &nonce(n));
            change(&mut r);
            assert_eq!(v.verify(&r.parts(), NOW, known), Err(want));
        };
        check(&|r| r.method = "GET".into(), Refusal::BadSignature);
        check(
            &|r| r.path = "/cluster/v1/x?y=2".into(),
            Refusal::BadSignature,
        );
        check(
            &|r| r.path = "/cluster/v1/z?y=1".into(),
            Refusal::BadSignature,
        );
        check(&|r| r.body = b"{ }".to_vec(), Refusal::BadSignature);
        check(&|r| r.ts = (NOW + 1).to_string(), Refusal::BadSignature);
        check(&|r| r.nonce = nonce(99), Refusal::BadSignature);
        check(&|r| r.node = "b".into(), Refusal::BadSignature);
        check(&|r| r.node = "zz".into(), Refusal::UnknownNode);
        check(
            &|r| {
                let mut s = r.sig.clone().into_bytes();
                s[0] = if s[0] == b'0' { b'1' } else { b'0' };
                r.sig = String::from_utf8(s).unwrap();
            },
            Refusal::BadSignature,
        );
        check(&|r| r.sig = "zz".into(), Refusal::BadSignature);
        check(&|r| r.nonce = "short".into(), Refusal::Missing);
        check(&|r| r.ts = "soon".into(), Refusal::Missing);
    }

    #[test]
    fn requests_outside_the_window_are_refused() {
        let v = Verifier::new(keys());
        let r = Req::new(v.keys(), &nonce(2));
        assert_eq!(
            v.verify(&r.parts(), NOW + 30_001, known),
            Err(Refusal::Stale)
        );
        assert_eq!(
            v.verify(&r.parts(), NOW - 30_001, known),
            Err(Refusal::Stale)
        );
        // Skew inside the window is fine.
        assert_eq!(v.verify(&r.parts(), NOW + 29_000, known), Ok("a"));
    }

    #[test]
    fn a_failed_signature_does_not_burn_the_nonce() {
        let v = Verifier::new(keys());
        let mut bad = Req::new(v.keys(), &nonce(3));
        bad.body = b"evil".to_vec();
        assert_eq!(
            v.verify(&bad.parts(), NOW, known),
            Err(Refusal::BadSignature)
        );
        let good = Req::new(v.keys(), &nonce(3));
        assert_eq!(v.verify(&good.parts(), NOW, known), Ok("a"));
    }

    #[test]
    fn another_secret_is_refused_and_the_previous_one_accepted() {
        let other = SigningKeys::new(b"another secret of enough length!", None);
        let v = Verifier::new(keys());
        let r = Req::new(&other, &nonce(4));
        assert_eq!(v.verify(&r.parts(), NOW, known), Err(Refusal::BadSignature));
        let rotated = Verifier::new(SigningKeys::new(
            b"the new secret after the rotation",
            Some(b"0123456789abcdef0123456789abcdef"),
        ));
        let r = Req::new(&keys(), &nonce(5));
        assert_eq!(rotated.verify(&r.parts(), NOW, known), Ok("a"));
    }

    #[test]
    fn missing_headers_are_refused() {
        let v = Verifier::new(keys());
        let r = Req::new(v.keys(), &nonce(6));
        let mut parts = r.parts();
        parts.signature = None;
        assert_eq!(v.verify(&parts, NOW, known), Err(Refusal::Missing));
    }

    #[test]
    fn responses_are_bound_to_the_request_nonce() {
        let k = keys();
        let sig = k.sign_response("b", &nonce(7), 200, b"{\"ok\":true}");
        assert!(k.verify_response("b", &nonce(7), 200, b"{\"ok\":true}", &sig));
        assert!(!k.verify_response("b", &nonce(8), 200, b"{\"ok\":true}", &sig));
        assert!(!k.verify_response("a", &nonce(7), 200, b"{\"ok\":true}", &sig));
        assert!(!k.verify_response("b", &nonce(7), 500, b"{\"ok\":true}", &sig));
        assert!(!k.verify_response("b", &nonce(7), 200, b"{\"ok\":false}", &sig));
        let other = SigningKeys::new(b"another secret of enough length!", None);
        assert!(!other.verify_response("b", &nonce(7), 200, b"{\"ok\":true}", &sig));
    }

    #[test]
    fn derived_keys_differ_per_purpose_and_secret() {
        let a = derive(b"secret one secret one secret one", b"sign");
        let b = derive(b"secret one secret one secret one", b"seal");
        let c = derive(b"secret two secret two secret two", b"sign");
        assert_ne!(*a, *b);
        assert_ne!(*a, *c);
        assert_eq!(*a, *derive(b"secret one secret one secret one", b"sign"));
    }

    #[test]
    fn the_nonce_cache_is_bounded() {
        let mut cache = NonceCache::default();
        for i in 0..NONCE_CAPACITY {
            cache
                .insert("a", &format!("{i:032x}"), NOW + 10, NOW)
                .unwrap();
        }
        assert_eq!(cache.insert("a", "x", NOW + 10, NOW), Err(Refusal::Busy));
        // Once the old ones expired there is room again.
        assert_eq!(cache.insert("a", "x", NOW + 100, NOW + 11), Ok(()));
        assert!(cache.seen.len() == 1);
    }
}
