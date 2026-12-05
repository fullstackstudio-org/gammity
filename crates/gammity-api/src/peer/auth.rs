//! Signing and verifying peer requests and answers (AD-45, AD-72 point 2).
//!
//! One implementation serves every peer protocol; a [`Domain`] separates them. Keys are
//! derived with HKDF-SHA256 from a shared secret: salt [`HKDF_SALT`], info
//! `<domain label>/sign` for the HMAC key and `<domain label>/seal` for the sealing key (see
//! [`super::seal`]), so the same secret bytes give unrelated keys for `/cluster/v1/` and
//! `/link/v1/`. The secret itself never leaves the process. A request carries four headers:
//!
//! - `X-Gammity-Node`: the id of the sender,
//! - `X-Gammity-Timestamp`: its clock in Unix milliseconds, 1 to 16 decimal digits,
//! - `X-Gammity-Nonce`: 16 random bytes as 32 lowercase hex characters,
//! - `X-Gammity-Signature`: hex `HMAC-SHA256(sign key, canonical request)`.
//!
//! The canonical request is these lines joined by `\n`: `<label>/request`, method, path and
//! query as sent, hex SHA-256 of the body, the timestamp header exactly as sent, nonce, sender
//! id, audience (the id of the receiver), the `Range` header and the `If-None-Match` header
//! (each empty when absent). The receiver refuses requests whose timestamp is more than
//! [`WINDOW`] away from its own clock, whose sender it does not know or whose signature does
//! not verify (both give the same refusal, constant time, against every key of the sender),
//! whose audience is not its own id, or whose nonce it has seen before (a nonce is remembered
//! only after the signature verified, so nobody without the key can fill the cache).
//!
//! Answers are signed too, with the key that verified the request: `X-Gammity-Signature` over
//! `<label>/response`, the request's nonce, the status code, hex SHA-256 of the body (or the
//! literal `streaming` for routes whose answer is a stream, chosen by the route on both
//! sides), the answering id, the requesting id, and the `ETag` and `Content-Range` headers.
//! That ties an answer to its request, so a recorded answer cannot be replayed and a process
//! without the key cannot pose as a peer.
//!
//! Key rotation has three steps ([`SigningKeys::derive`]): every side first *accepts* the new
//! secret (`next`), then *signs* with it (`current`, the old one moves to `previous`), then
//! *drops* the old one. Because every answer is signed with the key that verified its
//! request, peers on either side of a step keep talking.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::{hkdf, hmac};
use sha2::{Digest, Sha256};

/// Header with the id of the sender (or of the answering side).
pub const NODE_HEADER: &str = "x-gammity-node";
/// Header with the sender's clock, Unix milliseconds.
pub const TIMESTAMP_HEADER: &str = "x-gammity-timestamp";
/// Header with the request nonce.
pub const NONCE_HEADER: &str = "x-gammity-nonce";
/// Header with the signature.
pub const SIGNATURE_HEADER: &str = "x-gammity-signature";

/// Requests further than this from the receiver's clock are refused.
pub const WINDOW: Duration = Duration::from_secs(30);

/// Salt of every key derivation; the domain separation is in the info.
pub const HKDF_SALT: &[u8] = b"gammity-peer-keys";

/// Most nonces remembered per sender and protocol; beyond it the sender is answered `busy`
/// until older ones expire.
pub const NONCES_PER_SENDER: usize = 16_384;

/// Longest accepted timestamp header (Unix milliseconds have 13 digits until the year 2286).
const MAX_TIMESTAMP_DIGITS: usize = 16;

/// Most bytes of a sender id that are looked at.
const MAX_SENDER_LEN: usize = 128;

/// A peer protocol. Its label separates the keys and starts every canonical string, so a
/// signature of one protocol is never valid in another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Domain {
    label: &'static str,
}

impl Domain {
    /// The label (`gammity/cluster/v1`, `gammity/link/v1`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.label
    }
}

/// The node-to-node control protocol under `/cluster/v1/`.
pub const CLUSTER: Domain = Domain {
    label: "gammity/cluster/v1",
};

/// The server-to-server link under `/link/v1/` (AD-72).
pub const LINK: Domain = Domain {
    label: "gammity/link/v1",
};

/// Unix milliseconds now.
#[must_use]
pub fn now_ms() -> u64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    #[cfg(feature = "test-faults")]
    let ms = ms.saturating_add_signed(test_clock_offset_ms());
    ms
}

/// Environment variable of the test-only clock offset (milliseconds, may be negative): with
/// the cargo feature `test-faults`, [`now_ms`] is shifted by it, so the integration tests can
/// give nodes skewed clocks. A release build has no such code.
pub const CLOCK_OFFSET_ENV: &str = "GAMMITY_TEST_CLOCK_OFFSET_MS";

#[cfg(feature = "test-faults")]
fn test_clock_offset_ms() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::env::var(CLOCK_OFFSET_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    })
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

/// Derives the 32-byte key for `purpose` (`sign`, `seal`) of `domain` from `secret`.
pub(crate) fn derive(domain: Domain, secret: &[u8], purpose: &str) -> zeroize::Zeroizing<[u8; 32]> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, HKDF_SALT).extract(secret);
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    let info = format!("{}/{purpose}", domain.label);
    let info = [info.as_bytes()];
    // An expansion of 32 bytes from SHA-256 cannot fail (the limit is 255 * 32).
    if let Ok(okm) = prk.expand(&info, Len(32)) {
        let _ = okm.fill(&mut out[..]);
    }
    out
}

/// Which of the configured secrets a key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySlot {
    /// The current secret: requests are signed with it.
    Current,
    /// The secret before a rotation: still accepted.
    Previous,
    /// The secret of a coming rotation: already accepted.
    Next,
}

/// The resolved secrets of one key set.
#[derive(Clone, Copy)]
pub struct Secrets<'a> {
    /// Signs requests; accepted.
    pub current: &'a [u8],
    /// Accepted (the secret before a rotation).
    pub previous: Option<&'a [u8]>,
    /// Accepted (the secret of a coming rotation).
    pub next: Option<&'a [u8]>,
}

impl fmt::Debug for Secrets<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secrets(***)")
    }
}

/// The signing keys of one sender (or of the whole cluster) in one domain.
pub struct SigningKeys {
    domain: Domain,
    /// The first entry is the current key.
    keys: Vec<(KeySlot, hmac::Key)>,
    /// The SRT passphrase of every secret (hex of the `srt` expansion), same order as `keys`.
    srt: Vec<(KeySlot, zeroize::Zeroizing<String>)>,
}

impl fmt::Debug for SigningKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SigningKeys({}, ***)", self.domain.label)
    }
}

/// What a request signature covers besides the signing headers.
#[derive(Debug, Clone, Copy)]
pub struct RequestFacts<'a> {
    /// Method.
    pub method: &'a str,
    /// Path and query exactly as sent.
    pub path_and_query: &'a str,
    /// Hex SHA-256 of the body.
    pub body_hash: &'a str,
    /// The id of the receiver.
    pub audience: &'a str,
    /// The `Range` header, empty when absent.
    pub range: &'a str,
    /// The `If-None-Match` header, empty when absent.
    pub if_none_match: &'a str,
}

/// The body part of an answer signature.
#[derive(Debug, Clone, Copy)]
pub enum ResponseBody<'a> {
    /// A buffered body: its hash is signed.
    Bytes(&'a [u8]),
    /// A streamed body: the literal `streaming` is signed instead (integrity is TLS's job).
    Streaming,
}

/// What an answer signature covers.
#[derive(Debug, Clone, Copy)]
pub struct ResponseFacts<'a> {
    /// The request's nonce.
    pub nonce: &'a str,
    /// Status code.
    pub status: u16,
    /// The body.
    pub body: ResponseBody<'a>,
    /// The id of the answering side.
    pub responder: &'a str,
    /// The id of the requesting side.
    pub requester: &'a str,
    /// The `ETag` header, empty when absent.
    pub etag: &'a str,
    /// The `Content-Range` header, empty when absent.
    pub content_range: &'a str,
}

impl SigningKeys {
    /// Keys of `domain` derived from the resolved secrets.
    #[must_use]
    pub fn derive(domain: Domain, secrets: Secrets<'_>) -> Self {
        let key = |s: &[u8]| hmac::Key::new(hmac::HMAC_SHA256, &derive(domain, s, "sign")[..]);
        let srt = |s: &[u8]| zeroize::Zeroizing::new(hex(&derive(domain, s, "srt")[..]));
        let mut keys = vec![(KeySlot::Current, key(secrets.current))];
        let mut passphrases = vec![(KeySlot::Current, srt(secrets.current))];
        if let Some(p) = secrets.previous {
            keys.push((KeySlot::Previous, key(p)));
            passphrases.push((KeySlot::Previous, srt(p)));
        }
        if let Some(n) = secrets.next {
            keys.push((KeySlot::Next, key(n)));
            passphrases.push((KeySlot::Next, srt(n)));
        }
        Self {
            domain,
            keys,
            srt: passphrases,
        }
    }

    /// Keys from a single secret (no rotation in progress).
    #[must_use]
    pub fn single(domain: Domain, secret: &[u8]) -> Self {
        Self::derive(
            domain,
            Secrets {
                current: secret,
                previous: None,
                next: None,
            },
        )
    }

    /// The domain of these keys.
    #[must_use]
    pub fn domain(&self) -> Domain {
        self.domain
    }

    fn key(&self, slot: KeySlot) -> &hmac::Key {
        self.keys
            .iter()
            .find(|(s, _)| *s == slot)
            .map_or(&self.keys[0].1, |(_, k)| k)
    }

    fn sign_with(&self, slot: KeySlot, message: &str) -> String {
        hex(hmac::sign(self.key(slot), message.as_bytes()).as_ref())
    }

    /// The slot whose key makes `signature` (hex) valid for `message`. Every key is tried
    /// whatever the outcome, in constant time each ([`hmac::verify`]), so the time does not
    /// tell which one matched.
    fn verify(&self, message: &str, signature: &str) -> Option<KeySlot> {
        let tag = unhex(signature)?;
        let mut found = None;
        for (slot, key) in &self.keys {
            if hmac::verify(key, message.as_bytes(), &tag).is_ok() && found.is_none() {
                found = Some(*slot);
            }
        }
        found
    }

    /// The signature (hex) of `message` with the key of `slot`. For protocols that do not
    /// fit the request/response shape (the SRT stream id of the link): the caller owns the
    /// canonical string, and starts it with a label of its own so no signature of another
    /// use is valid for it.
    #[must_use]
    pub fn sign_message(&self, slot: KeySlot, message: &str) -> String {
        self.sign_with(slot, message)
    }

    /// The slot whose key makes `signature` (hex) valid for `message`, trying every key
    /// whatever the outcome (constant time each).
    #[must_use]
    pub fn verify_message(&self, message: &str, signature: &str) -> Option<KeySlot> {
        self.verify(message, signature)
    }

    /// The SRT passphrase of the secret in `slot`: 64 hex characters of
    /// `HKDF(secret, "<domain>/srt")`, so a link key never is the passphrase itself and
    /// every domain and purpose gets an unrelated one. Never log it.
    #[must_use]
    pub fn srt_passphrase(&self, slot: KeySlot) -> &str {
        self.srt
            .iter()
            .find(|(s, _)| *s == slot)
            .or_else(|| self.srt.first())
            .map_or("", |(_, p)| p.as_str())
    }

    /// The headers that sign a request of `sender` (with the current key).
    #[must_use]
    pub fn sign_request(
        &self,
        sender: &str,
        facts: &RequestFacts<'_>,
        timestamp_ms: u64,
        nonce: &str,
    ) -> SignedHeaders {
        let timestamp = timestamp_ms.to_string();
        let message = canonical_request(self.domain, facts, &timestamp, nonce, sender);
        SignedHeaders {
            node: sender.to_owned(),
            timestamp,
            nonce: nonce.to_owned(),
            signature: self.sign_with(KeySlot::Current, &message),
        }
    }

    /// The signature of an answer, with the key of `slot` (the one that verified the request).
    #[must_use]
    pub fn sign_response(&self, slot: KeySlot, facts: &ResponseFacts<'_>) -> String {
        self.sign_with(slot, &canonical_response(self.domain, facts))
    }

    /// Whether an answer carries a valid signature of the current key (the key this side
    /// signed the request with).
    #[must_use]
    pub fn verify_response(&self, facts: &ResponseFacts<'_>, signature: &str) -> bool {
        let Some(tag) = unhex(signature) else {
            return false;
        };
        let message = canonical_response(self.domain, facts);
        hmac::verify(self.key(KeySlot::Current), message.as_bytes(), &tag).is_ok()
    }
}

fn canonical_request(
    domain: Domain,
    facts: &RequestFacts<'_>,
    timestamp: &str,
    nonce: &str,
    sender: &str,
) -> String {
    format!(
        "{}/request\n{}\n{}\n{}\n{timestamp}\n{nonce}\n{sender}\n{}\n{}\n{}",
        domain.label,
        facts.method,
        facts.path_and_query,
        facts.body_hash,
        facts.audience,
        facts.range,
        facts.if_none_match,
    )
}

fn canonical_response(domain: Domain, facts: &ResponseFacts<'_>) -> String {
    let body = match facts.body {
        ResponseBody::Bytes(b) => body_hash(b),
        ResponseBody::Streaming => "streaming".to_owned(),
    };
    format!(
        "{}/response\n{}\n{}\n{body}\n{}\n{}\n{}\n{}",
        domain.label,
        facts.nonce,
        facts.status,
        facts.responder,
        facts.requester,
        facts.etag,
        facts.content_range,
    )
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

/// Why a request was refused. The text is safe to show and to log (no key material, and the
/// same text for an unknown sender and a bad signature, so ids cannot be probed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A signing header is missing or malformed.
    Missing,
    /// The timestamp is outside the window.
    Stale,
    /// The sender is unknown, the signature does not verify, or the request was signed for
    /// another receiver.
    Unauthorized,
    /// The nonce was used before.
    Replay,
    /// The sender sent too many requests within the window; try again shortly. Only given
    /// after the signature verified, so the answer is signed.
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
            Self::Missing => "missing or malformed signature headers",
            Self::Stale => "the request timestamp is outside the 30 s window (check the clocks)",
            Self::Unauthorized => "the signature is not valid",
            Self::Replay => "the request nonce was used before",
            Self::Busy => "too many requests, try again shortly",
        }
    }
}

/// Looks up the keys of a sender.
pub trait KeyRing: Send + Sync {
    /// The keys `sender` signs with, or `None` when it is unknown.
    fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>>;
}

/// The signing headers of a request, as received.
#[derive(Debug, Clone, Copy, Default)]
pub struct HeaderFacts<'a> {
    /// `X-Gammity-Node`.
    pub node: Option<&'a str>,
    /// `X-Gammity-Timestamp`.
    pub timestamp: Option<&'a str>,
    /// `X-Gammity-Nonce`.
    pub nonce: Option<&'a str>,
    /// `X-Gammity-Signature`.
    pub signature: Option<&'a str>,
}

/// A request whose headers passed [`Verifier::precheck`]: the body may be read now.
#[derive(Debug)]
pub struct Prechecked {
    sender: String,
    timestamp: String,
    nonce: [u8; 16],
    signature: String,
    keys: Arc<SigningKeys>,
    ts: u64,
}

impl Prechecked {
    /// The claimed (not yet verified) sender.
    #[must_use]
    pub fn sender(&self) -> &str {
        &self.sender
    }
}

/// A request whose signature verified.
#[derive(Debug, Clone)]
pub struct Verified {
    /// The sender.
    pub sender: String,
    /// The nonce (lowercase hex).
    pub nonce: String,
    /// The sender's keys.
    pub keys: Arc<SigningKeys>,
    /// The key that verified the request; the answer is signed with it.
    pub slot: KeySlot,
    nonce_bytes: [u8; 16],
    expires: u64,
}

impl Verified {
    /// Signs an answer to this request as `responder`.
    #[must_use]
    pub fn sign_response(
        &self,
        responder: &str,
        status: u16,
        body: ResponseBody<'_>,
        etag: &str,
        content_range: &str,
    ) -> String {
        self.keys.sign_response(
            self.slot,
            &ResponseFacts {
                nonce: &self.nonce,
                status,
                body,
                responder,
                requester: &self.sender,
                etag,
                content_range,
            },
        )
    }
}

/// Verifies the requests of one domain addressed to one receiver: headers, time window,
/// signature, audience and nonces.
pub struct Verifier {
    domain: Domain,
    audience: String,
    /// Stands in for the keys of an unknown sender, so its refusal costs the same work.
    dummy: Arc<SigningKeys>,
    nonces: Mutex<NonceCache>,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Verifier")
            .field("domain", &self.domain.label)
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

pub(crate) fn parse_nonce(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let bytes = unhex(text)?;
    bytes.try_into().ok()
}

fn parse_timestamp(text: &str) -> Option<u64> {
    if text.is_empty()
        || text.len() > MAX_TIMESTAMP_DIGITS
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}

impl Verifier {
    /// A verifier for requests of `domain` addressed to `audience` (this side's id).
    #[must_use]
    pub fn new(domain: Domain, audience: &str) -> Self {
        let mut dummy_secret = [0u8; 32];
        // Without randomness the dummy key is still never a configured key in practice; it
        // only has to cost the same work.
        let _ = getrandom::fill(&mut dummy_secret);
        Self {
            domain,
            audience: audience.to_owned(),
            dummy: Arc::new(SigningKeys::single(domain, &dummy_secret)),
            nonces: Mutex::new(NonceCache::new(NONCES_PER_SENDER)),
        }
    }

    /// The domain.
    #[must_use]
    pub fn domain(&self) -> Domain {
        self.domain
    }

    #[cfg(test)]
    pub(crate) fn set_quota(&self, quota: usize) {
        self.nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .quota = quota;
    }

    /// The audience (this side's id).
    #[must_use]
    pub fn audience(&self) -> &str {
        &self.audience
    }

    /// Checks the signing headers before the body is read: presence and format, the time
    /// window and whether the sender is known. An unknown sender is refused like a bad
    /// signature, after the same HMAC work on the headers.
    pub fn precheck(
        &self,
        headers: &HeaderFacts<'_>,
        now_ms: u64,
        ring: &dyn KeyRing,
    ) -> Result<Prechecked, Refusal> {
        let (Some(sender), Some(timestamp), Some(nonce), Some(signature)) = (
            headers.node,
            headers.timestamp,
            headers.nonce,
            headers.signature,
        ) else {
            return Err(Refusal::Missing);
        };
        if sender.is_empty() || sender.len() > MAX_SENDER_LEN || signature.len() != 64 {
            return Err(Refusal::Missing);
        }
        let nonce_bytes = parse_nonce(nonce).ok_or(Refusal::Missing)?;
        let ts = parse_timestamp(timestamp).ok_or(Refusal::Missing)?;
        let window = u64::try_from(WINDOW.as_millis()).unwrap_or(u64::MAX);
        if ts.abs_diff(now_ms) > window {
            return Err(Refusal::Stale);
        }
        let Some(keys) = ring.keys(sender) else {
            // The same HMAC work as a known sender with an empty body, then the same refusal.
            let facts = RequestFacts {
                method: "GET",
                path_and_query: "",
                body_hash: &body_hash(b""),
                audience: &self.audience,
                range: "",
                if_none_match: "",
            };
            let _ = self.dummy.verify(
                &canonical_request(self.domain, &facts, timestamp, nonce, sender),
                signature,
            );
            return Err(Refusal::Unauthorized);
        };
        if keys.domain != self.domain {
            return Err(Refusal::Unauthorized);
        }
        Ok(Prechecked {
            sender: sender.to_owned(),
            timestamp: timestamp.to_owned(),
            nonce: nonce_bytes,
            signature: signature.to_owned(),
            keys,
            ts,
        })
    }

    /// Verifies the signature of a prechecked request over `facts` (its `audience` is
    /// ignored: this verifier's own id is what the sender must have signed). The nonce is not
    /// remembered yet: call [`Verifier::remember`].
    pub fn finish(&self, pre: Prechecked, facts: &RequestFacts<'_>) -> Result<Verified, Refusal> {
        let nonce = hex(&pre.nonce);
        let facts = RequestFacts {
            audience: &self.audience,
            ..*facts
        };
        let message = canonical_request(self.domain, &facts, &pre.timestamp, &nonce, &pre.sender);
        let Some(slot) = pre.keys.verify(&message, &pre.signature) else {
            return Err(Refusal::Unauthorized);
        };
        let window = u64::try_from(WINDOW.as_millis()).unwrap_or(u64::MAX);
        Ok(Verified {
            sender: pre.sender,
            nonce,
            keys: pre.keys,
            slot,
            nonce_bytes: pre.nonce,
            // Remembered until the timestamp leaves the window on either side.
            expires: pre.ts.saturating_add(window),
        })
    }

    /// Remembers the nonce of a verified request: [`Refusal::Replay`] when it was used
    /// before, [`Refusal::Busy`] when the sender is over its quota (the request did verify,
    /// so that answer may be signed).
    pub fn remember(&self, verified: &Verified, now_ms: u64) -> Result<(), Refusal> {
        self.nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                &verified.sender,
                verified.nonce_bytes,
                verified.expires,
                now_ms,
            )
    }

    /// [`Verifier::precheck`], [`Verifier::finish`] and [`Verifier::remember`] in one step.
    pub fn verify(
        &self,
        headers: &HeaderFacts<'_>,
        facts: &RequestFacts<'_>,
        now_ms: u64,
        ring: &dyn KeyRing,
    ) -> Result<Verified, Refusal> {
        let pre = self.precheck(headers, now_ms, ring)?;
        let verified = self.finish(pre, facts)?;
        self.remember(&verified, now_ms)?;
        Ok(verified)
    }
}

/// The nonces seen within the window, per sender, each sender with its own quota. Entries
/// expire from the front of an insertion-ordered queue, so no insert ever scans the cache.
#[derive(Debug)]
pub(crate) struct NonceCache {
    quota: usize,
    senders: HashMap<String, SenderNonces>,
}

#[derive(Debug, Default)]
struct SenderNonces {
    /// Nonce -> the time (Unix ms) until which it counts as used.
    seen: HashMap<[u8; 16], u64>,
    /// The same entries in insertion order.
    order: VecDeque<([u8; 16], u64)>,
}

impl SenderNonces {
    /// Drops the expired entries at the front of the queue. Timestamps differ by at most the
    /// window, so an entry is gone at the latest two windows after it was added.
    fn expire(&mut self, now: u64) {
        while let Some(&(nonce, until)) = self.order.front() {
            if until >= now {
                break;
            }
            self.order.pop_front();
            if self.seen.get(&nonce) == Some(&until) {
                self.seen.remove(&nonce);
            }
        }
    }
}

impl NonceCache {
    pub(crate) fn new(quota: usize) -> Self {
        Self {
            quota,
            senders: HashMap::new(),
        }
    }

    pub(crate) fn insert(
        &mut self,
        sender: &str,
        nonce: [u8; 16],
        expires: u64,
        now: u64,
    ) -> Result<(), Refusal> {
        let entry = match self.senders.get_mut(sender) {
            Some(e) => e,
            None => self.senders.entry(sender.to_owned()).or_default(),
        };
        entry.expire(now);
        if entry.seen.get(&nonce).is_some_and(|&until| until >= now) {
            return Err(Refusal::Replay);
        }
        if entry.seen.len() >= self.quota {
            return Err(Refusal::Busy);
        }
        entry.seen.insert(nonce, expires);
        entry.order.push_back((nonce, expires));
        Ok(())
    }

    #[cfg(test)]
    fn len(&self, sender: &str) -> usize {
        self.senders.get(sender).map_or(0, |s| s.seen.len())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;
    const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

    /// A ring where `a` and `b` share one key set.
    struct Ring(Arc<SigningKeys>);

    impl KeyRing for Ring {
        fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
            matches!(sender, "a" | "b").then(|| Arc::clone(&self.0))
        }
    }

    fn ring(domain: Domain, secrets: Secrets<'_>) -> Ring {
        Ring(Arc::new(SigningKeys::derive(domain, secrets)))
    }

    fn single(domain: Domain, secret: &[u8]) -> Ring {
        Ring(Arc::new(SigningKeys::single(domain, secret)))
    }

    struct Req {
        node: String,
        ts: String,
        nonce: String,
        sig: String,
        method: String,
        path: String,
        body: Vec<u8>,
        range: String,
        inm: String,
    }

    impl Req {
        fn new(keys: &SigningKeys, nonce: &str) -> Self {
            Self::to(keys, nonce, "b")
        }

        fn to(keys: &SigningKeys, nonce: &str, audience: &str) -> Self {
            let body = b"{}".to_vec();
            let hash = body_hash(&body);
            let h = keys.sign_request(
                "a",
                &RequestFacts {
                    method: "POST",
                    path_and_query: "/cluster/v1/x?y=1",
                    body_hash: &hash,
                    audience,
                    range: "",
                    if_none_match: "",
                },
                NOW,
                nonce,
            );
            Self {
                node: h.node,
                ts: h.timestamp,
                nonce: h.nonce,
                sig: h.signature,
                method: "POST".into(),
                path: "/cluster/v1/x?y=1".into(),
                body,
                range: String::new(),
                inm: String::new(),
            }
        }

        fn verify(&self, v: &Verifier, now: u64, ring: &dyn KeyRing) -> Result<String, Refusal> {
            let hash = body_hash(&self.body);
            v.verify(
                &HeaderFacts {
                    node: Some(&self.node),
                    timestamp: Some(&self.ts),
                    nonce: Some(&self.nonce),
                    signature: Some(&self.sig),
                },
                &RequestFacts {
                    method: &self.method,
                    path_and_query: &self.path,
                    body_hash: &hash,
                    audience: "ignored",
                    range: &self.range,
                    if_none_match: &self.inm,
                },
                now,
                ring,
            )
            .map(|v| v.sender)
        }
    }

    fn nonce(n: u8) -> String {
        hex(&[n; 16])
    }

    fn both_domains() -> [Domain; 2] {
        [CLUSTER, LINK]
    }

    #[test]
    fn a_signed_request_verifies_once() {
        for d in both_domains() {
            let r = single(d, SECRET);
            let v = Verifier::new(d, "b");
            let req = Req::new(&r.0, &nonce(1));
            assert_eq!(req.verify(&v, NOW, &r), Ok("a".to_owned()));
            assert_eq!(req.verify(&v, NOW + 10, &r), Err(Refusal::Replay));
        }
    }

    #[test]
    fn tampering_with_any_signed_part_is_refused() {
        for d in both_domains() {
            let r = single(d, SECRET);
            let v = Verifier::new(d, "b");
            let mut n = 10;
            let mut check = |change: &dyn Fn(&mut Req), want: Refusal| {
                n += 1;
                let mut req = Req::new(&r.0, &nonce(n));
                change(&mut req);
                assert_eq!(req.verify(&v, NOW, &r), Err(want));
            };
            check(&|r| r.method = "GET".into(), Refusal::Unauthorized);
            check(
                &|r| r.path = "/cluster/v1/x?y=2".into(),
                Refusal::Unauthorized,
            );
            check(
                &|r| r.path = "/cluster/v1/z?y=1".into(),
                Refusal::Unauthorized,
            );
            check(&|r| r.body = b"{ }".to_vec(), Refusal::Unauthorized);
            check(&|r| r.ts = (NOW + 1).to_string(), Refusal::Unauthorized);
            check(&|r| r.nonce = nonce(99), Refusal::Unauthorized);
            check(&|r| r.node = "b".into(), Refusal::Unauthorized);
            check(&|r| r.range = "bytes=0-10".into(), Refusal::Unauthorized);
            check(&|r| r.inm = "\"x\"".into(), Refusal::Unauthorized);
            // Unknown sender and bad signature are the same refusal.
            check(&|r| r.node = "zz".into(), Refusal::Unauthorized);
            check(
                &|r| {
                    let mut s = r.sig.clone().into_bytes();
                    s[0] = if s[0] == b'0' { b'1' } else { b'0' };
                    r.sig = String::from_utf8(s).unwrap();
                },
                Refusal::Unauthorized,
            );
            check(&|r| r.sig = "zz".into(), Refusal::Missing);
            check(&|r| r.nonce = "short".into(), Refusal::Missing);
            check(&|r| r.nonce = "AB".repeat(16), Refusal::Missing);
            check(&|r| r.ts = "soon".into(), Refusal::Missing);
            // Only plain decimal digits: no sign, no spaces, no leading plus.
            check(&|r| r.ts = format!("+{NOW}"), Refusal::Missing);
            check(&|r| r.ts = format!(" {NOW}"), Refusal::Missing);
            check(&|r| r.ts = String::new(), Refusal::Missing);
            check(&|r| r.ts = "1".repeat(17), Refusal::Missing);
            // A leading zero is digits, but the signature covers the header as sent.
            check(&|r| r.ts = format!("0{NOW}"), Refusal::Unauthorized);
        }
    }

    #[test]
    fn a_request_signed_for_another_receiver_is_refused() {
        // Signed by a for b, presented at c: same secret, same cluster, refused.
        let r = single(CLUSTER, SECRET);
        let at_c = Verifier::new(CLUSTER, "c");
        let req = Req::to(&r.0, &nonce(1), "b");
        assert_eq!(req.verify(&at_c, NOW, &r), Err(Refusal::Unauthorized));
        let at_b = Verifier::new(CLUSTER, "b");
        assert_eq!(req.verify(&at_b, NOW, &r), Ok("a".to_owned()));
    }

    #[test]
    fn a_signature_of_one_domain_is_refused_in_the_other() {
        // The same secret bytes on both sides, only the protocol differs.
        let cluster = single(CLUSTER, SECRET);
        let link = single(LINK, SECRET);
        let link_req = Req::new(&link.0, &nonce(1));
        let cluster_req = Req::new(&cluster.0, &nonce(2));
        let at_cluster = Verifier::new(CLUSTER, "b");
        let at_link = Verifier::new(LINK, "b");
        assert_eq!(
            link_req.verify(&at_cluster, NOW, &cluster),
            Err(Refusal::Unauthorized)
        );
        assert_eq!(
            cluster_req.verify(&at_link, NOW, &link),
            Err(Refusal::Unauthorized)
        );
        // A key ring of the wrong domain is never used.
        assert_eq!(
            link_req.verify(&at_cluster, NOW, &link),
            Err(Refusal::Unauthorized)
        );
        // And the answers do not cross either.
        let facts = ResponseFacts {
            nonce: &nonce(3),
            status: 200,
            body: ResponseBody::Bytes(b"{}"),
            responder: "b",
            requester: "a",
            etag: "",
            content_range: "",
        };
        let sig = link.0.sign_response(KeySlot::Current, &facts);
        assert!(link.0.verify_response(&facts, &sig));
        assert!(!cluster.0.verify_response(&facts, &sig));
        assert_ne!(
            *derive(CLUSTER, SECRET, "sign"),
            *derive(LINK, SECRET, "sign")
        );
    }

    #[test]
    fn requests_outside_the_window_are_refused() {
        let r = single(CLUSTER, SECRET);
        let v = Verifier::new(CLUSTER, "b");
        let req = Req::new(&r.0, &nonce(2));
        assert_eq!(req.verify(&v, NOW + 30_001, &r), Err(Refusal::Stale));
        assert_eq!(req.verify(&v, NOW - 30_001, &r), Err(Refusal::Stale));
        // Skew inside the window is fine.
        assert_eq!(req.verify(&v, NOW + 29_000, &r), Ok("a".to_owned()));
    }

    #[test]
    fn a_failed_signature_does_not_burn_the_nonce() {
        let r = single(CLUSTER, SECRET);
        let v = Verifier::new(CLUSTER, "b");
        let mut bad = Req::new(&r.0, &nonce(3));
        bad.body = b"evil".to_vec();
        assert_eq!(bad.verify(&v, NOW, &r), Err(Refusal::Unauthorized));
        let good = Req::new(&r.0, &nonce(3));
        assert_eq!(good.verify(&v, NOW, &r), Ok("a".to_owned()));
    }

    #[test]
    fn rotation_accepts_previous_and_next_and_answers_with_the_verifying_key() {
        const OLD: &[u8] = b"the old secret before the rotation";
        const NEW: &[u8] = b"the new secret after the rotation!";
        let old_only = SigningKeys::single(CLUSTER, OLD);
        let new_only = SigningKeys::single(CLUSTER, NEW);
        let other = SigningKeys::single(CLUSTER, b"another secret of enough length!");
        // Step 1 on the receiver: old current, new next.
        let step1 = ring(
            CLUSTER,
            Secrets {
                current: OLD,
                previous: None,
                next: Some(NEW),
            },
        );
        // Step 2 on the receiver: new current, old previous.
        let step2 = ring(
            CLUSTER,
            Secrets {
                current: NEW,
                previous: Some(OLD),
                next: None,
            },
        );
        let v = Verifier::new(CLUSTER, "b");
        let mut n = 40;
        for (receiver, sender, want) in [
            (&step1, &old_only, Some(KeySlot::Current)),
            (&step1, &new_only, Some(KeySlot::Next)),
            (&step2, &new_only, Some(KeySlot::Current)),
            (&step2, &old_only, Some(KeySlot::Previous)),
            (&step1, &other, None),
            (&step2, &other, None),
        ] {
            n += 1;
            let req = Req::new(sender, &nonce(n));
            let hash = body_hash(&req.body);
            let result = v.verify(
                &HeaderFacts {
                    node: Some(&req.node),
                    timestamp: Some(&req.ts),
                    nonce: Some(&req.nonce),
                    signature: Some(&req.sig),
                },
                &RequestFacts {
                    method: &req.method,
                    path_and_query: &req.path,
                    body_hash: &hash,
                    audience: "b",
                    range: "",
                    if_none_match: "",
                },
                NOW,
                receiver,
            );
            match want {
                None => assert_eq!(result.unwrap_err(), Refusal::Unauthorized),
                Some(slot) => {
                    let verified = result.unwrap();
                    assert_eq!(verified.slot, slot);
                    // The sender checks the answer with the key it signed with: its current.
                    let sig = verified.sign_response("b", 200, ResponseBody::Bytes(b"ok"), "", "");
                    assert!(sender.verify_response(
                        &ResponseFacts {
                            nonce: &req.nonce,
                            status: 200,
                            body: ResponseBody::Bytes(b"ok"),
                            responder: "b",
                            requester: "a",
                            etag: "",
                            content_range: "",
                        },
                        &sig
                    ));
                }
            }
        }
    }

    #[test]
    fn missing_headers_are_refused() {
        let r = single(CLUSTER, SECRET);
        let v = Verifier::new(CLUSTER, "b");
        let req = Req::new(&r.0, &nonce(6));
        let hash = body_hash(&req.body);
        let facts = RequestFacts {
            method: &req.method,
            path_and_query: &req.path,
            body_hash: &hash,
            audience: "b",
            range: "",
            if_none_match: "",
        };
        let headers = HeaderFacts {
            node: Some(&req.node),
            timestamp: Some(&req.ts),
            nonce: Some(&req.nonce),
            signature: None,
        };
        assert_eq!(
            v.verify(&headers, &facts, NOW, &r).unwrap_err(),
            Refusal::Missing
        );
    }

    #[test]
    fn responses_are_bound_to_the_request() {
        let k = SigningKeys::single(CLUSTER, SECRET);
        let n7 = nonce(7);
        let base = ResponseFacts {
            nonce: &n7,
            status: 200,
            body: ResponseBody::Bytes(b"{\"ok\":true}"),
            responder: "b",
            requester: "a",
            etag: "\"e1\"",
            content_range: "",
        };
        let sig = k.sign_response(KeySlot::Current, &base);
        assert!(k.verify_response(&base, &sig));
        let n8 = nonce(8);
        for changed in [
            ResponseFacts { nonce: &n8, ..base },
            ResponseFacts {
                responder: "a",
                ..base
            },
            ResponseFacts {
                requester: "c",
                ..base
            },
            ResponseFacts {
                status: 500,
                ..base
            },
            ResponseFacts {
                body: ResponseBody::Bytes(b"{\"ok\":false}"),
                ..base
            },
            ResponseFacts {
                body: ResponseBody::Streaming,
                ..base
            },
            ResponseFacts {
                etag: "\"e2\"",
                ..base
            },
            ResponseFacts {
                content_range: "bytes 0-1/2",
                ..base
            },
        ] {
            assert!(!k.verify_response(&changed, &sig), "{changed:?}");
        }
        let other = SigningKeys::single(CLUSTER, b"another secret of enough length!");
        assert!(!other.verify_response(&base, &sig));
    }

    #[test]
    fn streaming_answers_are_signed_without_the_body() {
        let k = SigningKeys::single(LINK, SECRET);
        let n1 = nonce(1);
        let facts = ResponseFacts {
            nonce: &n1,
            status: 200,
            body: ResponseBody::Streaming,
            responder: "pub",
            requester: "sub",
            etag: "",
            content_range: "",
        };
        let sig = k.sign_response(KeySlot::Current, &facts);
        assert!(k.verify_response(&facts, &sig));
        let n2 = nonce(2);
        for changed in [
            ResponseFacts {
                status: 206,
                ..facts
            },
            ResponseFacts {
                nonce: &n2,
                ..facts
            },
            ResponseFacts {
                responder: "x",
                ..facts
            },
            ResponseFacts {
                body: ResponseBody::Bytes(b""),
                ..facts
            },
        ] {
            assert!(!k.verify_response(&changed, &sig), "{changed:?}");
        }
    }

    #[test]
    fn derived_keys_differ_per_purpose_domain_and_secret() {
        let a = derive(CLUSTER, b"secret one secret one secret one", "sign");
        let b = derive(CLUSTER, b"secret one secret one secret one", "seal");
        let c = derive(CLUSTER, b"secret two secret two secret two", "sign");
        let d = derive(LINK, b"secret one secret one secret one", "sign");
        assert_ne!(*a, *b);
        assert_ne!(*a, *c);
        assert_ne!(*a, *d);
        assert_eq!(
            *a,
            *derive(CLUSTER, b"secret one secret one secret one", "sign")
        );
    }

    /// The cluster wire format, fixed: a change here breaks every running cluster and must
    /// be a new protocol version.
    #[test]
    fn cluster_wire_format_test_vector() {
        let keys = SigningKeys::single(CLUSTER, b"test-vector-secret-0123456789abcdef");
        let nonce = "000102030405060708090a0b0c0d0e0f";
        let h = keys.sign_request(
            "n1",
            &RequestFacts {
                method: "GET",
                path_and_query: "/cluster/v1/status",
                body_hash: &body_hash(b""),
                audience: "n0",
                range: "",
                if_none_match: "",
            },
            1_800_000_000_000,
            nonce,
        );
        assert_eq!(
            canonical_request(
                CLUSTER,
                &RequestFacts {
                    method: "GET",
                    path_and_query: "/cluster/v1/status",
                    body_hash: &body_hash(b""),
                    audience: "n0",
                    range: "",
                    if_none_match: "",
                },
                "1800000000000",
                nonce,
                "n1"
            ),
            "gammity/cluster/v1/request\nGET\n/cluster/v1/status\n\
             e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n\
             1800000000000\n000102030405060708090a0b0c0d0e0f\nn1\nn0\n\n"
        );
        assert_eq!(
            h.signature,
            "7e737db8d1afe99497133092babc7013f5e270b792ecd24db624664b8f85132a"
        );
        let answer = keys.sign_response(
            KeySlot::Current,
            &ResponseFacts {
                nonce,
                status: 200,
                body: ResponseBody::Bytes(b"{\"ok\":true}"),
                responder: "n0",
                requester: "n1",
                etag: "",
                content_range: "",
            },
        );
        assert_eq!(
            answer,
            "e2796acef7303170436c97f92d8ae25f53cb4b393cca5fef0df36e1dfc0064fd"
        );
        // And it verifies at the receiver.
        let ring = Ring(Arc::new(keys));
        let v = Verifier::new(CLUSTER, "n0");
        struct N1(Arc<SigningKeys>);
        impl KeyRing for N1 {
            fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
                (sender == "n1").then(|| Arc::clone(&self.0))
            }
        }
        let n1 = N1(Arc::clone(&ring.0));
        let verified = v
            .verify(
                &HeaderFacts {
                    node: Some("n1"),
                    timestamp: Some("1800000000000"),
                    nonce: Some(nonce),
                    signature: Some(&h.signature),
                },
                &RequestFacts {
                    method: "GET",
                    path_and_query: "/cluster/v1/status",
                    body_hash: &body_hash(b""),
                    audience: "n0",
                    range: "",
                    if_none_match: "",
                },
                1_800_000_000_000,
                &n1,
            )
            .unwrap();
        assert_eq!(verified.sender, "n1");
    }

    /// The wire format of the alignment exchange (`POST /cluster/v1/align/exchange`), fixed
    /// next to the cluster one: the JSON of a request and an answer and the signature of the
    /// request. A change here breaks alignment between versions.
    #[test]
    fn align_exchange_wire_format_test_vector() {
        use crate::cluster::align::exchange::{
            ExchangeAnswer, ExchangeRequest, RetargetWire, WireAnchor, WireApplied, WireCounters,
            WireFacts, WireMember, WireNext, WirePlan, WirePolicy, WireSample,
        };
        let request = ExchangeRequest {
            term: 7,
            page: 1,
            clock_us: 1_800_000_000_000_000,
            after: Some("news".to_owned()),
            plans: vec![WirePlan {
                key: "sport".to_owned(),
                generation: 3,
                anchor: Some(WireAnchor {
                    pts: 8_589_000_000,
                    at_us: 1_800_000_033_000_000,
                    rate_ppb: -1200,
                }),
                next: Some(WireNext {
                    from_pts: 900_000,
                    anchor: WireAnchor {
                        pts: 8_589_000_000,
                        at_us: 1_800_000_035_000_000,
                        rate_ppb: 0,
                    },
                }),
                pts_shift: 0,
                state: "behind".to_owned(),
                reason: Some("too_far_behind".to_owned()),
                reason_ms: Some(1500),
                target_us: Some(33_000_000),
                members: vec![WireMember {
                    node: "n2".to_owned(),
                    state: "aligned".to_owned(),
                    reason: None,
                    lag_us: Some(12_000_000),
                    delay_us: Some(21_000_000),
                    error_us: Some(-40),
                    floor_us: None,
                    max_us: None,
                    present: true,
                    clock_bound_us: None,
                }],
            }],
        };
        let body = serde_json::to_vec(&request).unwrap();
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            concat!(
                r#"{"term":7,"page":1,"clock_us":1800000000000000,"after":"news","plans":[{"key":"sport","#,
                r#""generation":3,"anchor":{"pts":8589000000,"at_us":1800000033000000,"rate_ppb":-1200},"#,
                r#""next":{"from_pts":900000,"anchor":{"pts":8589000000,"at_us":1800000035000000}},"#,
                r#""state":"behind","reason":"too_far_behind","reason_ms":1500,"target_us":33000000,"#,
                r#""members":[{"node":"n2","state":"aligned","lag_us":12000000,"delay_us":21000000,"#,
                r#""error_us":-40,"present":true}]}]}"#
            )
        );
        let answer = ExchangeAnswer {
            clock_us: 1_800_000_000_000_250,
            facts: vec![WireFacts {
                key: "sport".to_owned(),
                stream: "sport".to_owned(),
                state: "aligned".to_owned(),
                reason: None,
                reason_ms: None,
                input: Some("a".to_owned()),
                fed_from: Vec::new(),
                samples: vec![WireSample {
                    pts: 900_000,
                    digest: 0x0123_4567_89ab_cdef,
                    arrival_us: 1_799_999_990_000_000,
                }],
                pcr_samples: Vec::new(),
                edge: None,
                floor_us: 2_000_000,
                max_us: 30_000_000,
                delay_us: Some(21_000_000),
                target_delay_us: Some(21_000_000),
                error_us: Some(-40),
                buffer_bytes: 42_000_000,
                applied: Some(WireApplied {
                    generation: 3,
                    anchor: WireAnchor {
                        pts: 8_589_000_000,
                        at_us: 1_800_000_033_000_000,
                        rate_ppb: -1200,
                    },
                    next: None,
                    pts_shift: 0,
                }),
                policy: WirePolicy {
                    retarget: RetargetWire::Auto,
                    raise_after_s: 60,
                    tolerance_ms: 250,
                },
                counters: WireCounters {
                    steps_wait: 1,
                    steps_drop: 0,
                    gaps: 2,
                },
                applies_pts_shift: false,
            }],
            more: false,
        };
        assert_eq!(
            serde_json::to_string(&answer).unwrap(),
            concat!(
                r#"{"clock_us":1800000000000250,"facts":[{"key":"sport","stream":"sport","state":"aligned","#,
                r#""input":"a","samples":[{"pts":900000,"digest":"0123456789abcdef","arrival_us":1799999990000000}],"#,
                r#""floor_us":2000000,"max_us":30000000,"delay_us":21000000,"target_delay_us":21000000,"#,
                r#""error_us":-40,"buffer_bytes":42000000,"applied":{"generation":3,"anchor":{"pts":8589000000,"#,
                r#""at_us":1800000033000000,"rate_ppb":-1200}},"policy":{"retarget":"auto","raise_after_s":60,"#,
                r#""tolerance_ms":250},"counters":{"steps_wait":1,"steps_drop":0,"gaps":2}}],"more":false}"#
            )
        );
        let keys = SigningKeys::single(CLUSTER, b"test-vector-secret-0123456789abcdef");
        let h = keys.sign_request(
            "n0",
            &RequestFacts {
                method: "POST",
                path_and_query: "/cluster/v1/align/exchange",
                body_hash: &body_hash(&body),
                audience: "n1",
                range: "",
                if_none_match: "",
            },
            1_800_000_000_000,
            "000102030405060708090a0b0c0d0e0f",
        );
        assert_eq!(
            h.signature,
            "7dc1282d11cedb7e64a3f95703024e35f192cb2996a03532516ab1d44145fb8b"
        );
    }

    #[test]
    fn the_nonce_cache_has_a_quota_per_sender_and_expires_without_scans() {
        let mut cache = NonceCache::new(4);
        let n = |i: u8| [i; 16];
        for i in 0..4 {
            cache.insert("a", n(i), NOW + 10, NOW).unwrap();
        }
        assert_eq!(cache.insert("a", n(9), NOW + 10, NOW), Err(Refusal::Busy));
        // Another sender has its own quota.
        assert_eq!(cache.insert("b", n(9), NOW + 10, NOW), Ok(()));
        // A replay inside the window is a replay, not busy.
        assert_eq!(cache.insert("b", n(9), NOW + 10, NOW), Err(Refusal::Replay));
        // Once the old ones expired there is room again, and they are gone.
        assert_eq!(cache.insert("a", n(9), NOW + 100, NOW + 11), Ok(()));
        assert_eq!(cache.len("a"), 1);
        // An expired nonce may be seen again (its timestamp would be stale anyway).
        assert_eq!(cache.insert("b", n(9), NOW + 200, NOW + 11), Ok(()));
    }

    #[test]
    fn a_busy_sender_is_refused_only_after_its_signature_verified() {
        let r = single(CLUSTER, SECRET);
        let v = Verifier::new(CLUSTER, "b");
        v.nonces.lock().unwrap().quota = 1;
        assert!(Req::new(&r.0, &nonce(1)).verify(&v, NOW, &r).is_ok());
        assert_eq!(
            Req::new(&r.0, &nonce(2)).verify(&v, NOW, &r),
            Err(Refusal::Busy)
        );
        // A forged request does not see `busy`, and fills nothing.
        let other = SigningKeys::single(CLUSTER, b"another secret of enough length!");
        assert_eq!(
            Req::new(&other, &nonce(3)).verify(&v, NOW, &r),
            Err(Refusal::Unauthorized)
        );
    }
}
