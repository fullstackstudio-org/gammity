//! The join code: one compact string an administrator copies from node A to node B.
//!
//! `gmj1-` followed by unpadded URL-safe base64 of:
//!
//! | bytes | content |
//! |---|---|
//! | 1 | format version (1) |
//! | 1 | kind: 1 cluster join, 2 link peering |
//! | 1 | flags: bit 0 a fingerprint follows |
//! | 8 | code id (random; names the code in A's store, never secret on its own) |
//! | 20 | token (160 random bits; only its SHA-256 is kept on A) |
//! | 8 | expiry, Unix seconds, big endian |
//! | 0 or 32 | SHA-256 of the DER certificate A's listener presents |
//! | 1 + n | the intended id (node id or peer id), n <= 64 |
//! | 1 + n | A's base URL (the cluster or link listener), n <= 200 |
//! | 4 | the first 4 bytes of SHA-256 of everything before (a damaged copy is told apart from a wrong code) |
//!
//! The code is a bearer credential until it is used or expires: it is shown once, never
//! logged, and A keeps only the hash of the token.

use crate::secrets::{base64url, base64url_decode};
use sha2::{Digest, Sha256};

/// The prefix of every join code.
pub const PREFIX: &str = "gmj1-";
/// Bytes of the code id.
pub const ID_BYTES: usize = 8;
/// Bytes of the token.
pub const TOKEN_BYTES: usize = 20;
/// Longest intended id.
pub const MAX_TARGET: usize = 64;
/// Longest URL.
pub const MAX_URL: usize = 200;

const VERSION: u8 = 1;
const FLAG_FINGERPRINT: u8 = 1;

/// What a code pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeKind {
    /// A new node joins A's cluster.
    Cluster,
    /// A new server becomes a link peer of A (and A its upstream).
    Link,
}

impl CodeKind {
    fn byte(self) -> u8 {
        match self {
            Self::Cluster => 1,
            Self::Link => 2,
        }
    }

    fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Cluster),
            2 => Some(Self::Link),
            _ => None,
        }
    }

    /// The name in the API and the audit log.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cluster => "cluster",
            Self::Link => "link",
        }
    }
}

/// The content of a join code.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinCode {
    /// What it pairs.
    pub kind: CodeKind,
    /// The id of the code in A's store.
    pub id: [u8; ID_BYTES],
    /// The bearer token.
    pub token: [u8; TOKEN_BYTES],
    /// Expiry, Unix seconds.
    pub expires_s: u64,
    /// SHA-256 of A's listener certificate; `None` for a plain HTTP listener.
    pub fingerprint: Option<[u8; 32]>,
    /// The node id or peer id the joining side gets.
    pub target: String,
    /// A's base URL.
    pub url: String,
}

impl std::fmt::Debug for JoinCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinCode")
            .field("kind", &self.kind)
            .field("id", &self.id_hex())
            .field("token", &"***")
            .field("expires_s", &self.expires_s)
            .field("target", &self.target)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Why a text is not a usable join code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeError {
    /// It does not start with the prefix, or is not base64.
    NotACode,
    /// A format this version does not read.
    UnknownVersion,
    /// The checksum does not match: the code was not copied whole.
    Damaged,
    /// Inconsistent content.
    Malformed,
}

impl std::fmt::Display for CodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotACode => "this is not a join code (it starts with gmj1-)",
            Self::UnknownVersion => "this join code was made by a newer version of gammity",
            Self::Damaged => "the join code is damaged: copy it again, whole",
            Self::Malformed => "the join code is malformed",
        })
    }
}

impl std::error::Error for CodeError {}

impl JoinCode {
    /// The code id as 16 hex characters.
    #[must_use]
    pub fn id_hex(&self) -> String {
        crate::auth::crypto::hex(&self.id)
    }

    /// The text form.
    ///
    /// # Panics
    ///
    /// Never for codes built by this module (the target and URL are checked when the code is
    /// made); longer values are cut.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(128);
        b.push(VERSION);
        b.push(self.kind.byte());
        b.push(if self.fingerprint.is_some() {
            FLAG_FINGERPRINT
        } else {
            0
        });
        b.extend_from_slice(&self.id);
        b.extend_from_slice(&self.token);
        b.extend_from_slice(&self.expires_s.to_be_bytes());
        if let Some(fp) = &self.fingerprint {
            b.extend_from_slice(fp);
        }
        for (text, max) in [(&self.target, MAX_TARGET), (&self.url, MAX_URL)] {
            let bytes = &text.as_bytes()[..text.len().min(max)];
            b.push(u8::try_from(bytes.len()).unwrap_or(u8::MAX));
            b.extend_from_slice(bytes);
        }
        let sum = Sha256::digest(&b);
        b.extend_from_slice(&sum[..4]);
        let text = format!("{PREFIX}{}", base64url(&b));
        zeroize_vec(&mut b);
        text
    }

    /// Reads a code; whitespace around it (and inside, from a wrapped copy) is ignored.
    pub fn decode(text: &str) -> Result<Self, CodeError> {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let body = compact.strip_prefix(PREFIX).ok_or(CodeError::NotACode)?;
        let mut b = base64url_decode(body).ok_or(CodeError::NotACode)?;
        let result = parse(&b);
        zeroize_vec(&mut b);
        result
    }
}

fn zeroize_vec(b: &mut Vec<u8>) {
    use zeroize::Zeroize;
    b.zeroize();
}

fn parse(b: &[u8]) -> Result<JoinCode, CodeError> {
    if b.first() != Some(&VERSION) {
        return Err(if b.is_empty() {
            CodeError::NotACode
        } else {
            CodeError::UnknownVersion
        });
    }
    if b.len() < 4 {
        return Err(CodeError::Damaged);
    }
    let (payload, sum) = b.split_at(b.len() - 4);
    if Sha256::digest(payload)[..4] != *sum {
        return Err(CodeError::Damaged);
    }
    let mut r = Reader(payload, 1);
    let kind = CodeKind::from_byte(r.byte()?).ok_or(CodeError::Malformed)?;
    let flags = r.byte()?;
    let id: [u8; ID_BYTES] = r
        .take(ID_BYTES)?
        .try_into()
        .map_err(|_| CodeError::Malformed)?;
    let token: [u8; TOKEN_BYTES] = r
        .take(TOKEN_BYTES)?
        .try_into()
        .map_err(|_| CodeError::Malformed)?;
    let expires_s = u64::from_be_bytes(r.take(8)?.try_into().map_err(|_| CodeError::Malformed)?);
    let fingerprint = if flags & FLAG_FINGERPRINT != 0 {
        Some(r.take(32)?.try_into().map_err(|_| CodeError::Malformed)?)
    } else {
        None
    };
    let target = r.text(MAX_TARGET)?;
    let url = r.text(MAX_URL)?;
    if r.1 != payload.len() || target.is_empty() || url.is_empty() {
        return Err(CodeError::Malformed);
    }
    Ok(JoinCode {
        kind,
        id,
        token,
        expires_s,
        fingerprint,
        target,
        url,
    })
}

struct Reader<'a>(&'a [u8], usize);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodeError> {
        let end = self.1.checked_add(n).ok_or(CodeError::Malformed)?;
        let s = self.0.get(self.1..end).ok_or(CodeError::Malformed)?;
        self.1 = end;
        Ok(s)
    }

    fn byte(&mut self) -> Result<u8, CodeError> {
        Ok(self.take(1)?[0])
    }

    fn text(&mut self, max: usize) -> Result<String, CodeError> {
        let n = usize::from(self.byte()?);
        if n > max {
            return Err(CodeError::Malformed);
        }
        let bytes = self.take(n)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| CodeError::Malformed)
    }
}

/// Lowercase hex of a fingerprint, `aa:bb:...` grouped for people.
#[must_use]
pub fn fingerprint_text(fp: &[u8; 32]) -> String {
    fp.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn sample(fingerprint: bool) -> JoinCode {
        JoinCode {
            kind: CodeKind::Link,
            id: [1, 2, 3, 4, 5, 6, 7, 8],
            token: [9; TOKEN_BYTES],
            expires_s: 1_900_000_000,
            fingerprint: fingerprint.then_some([0xab; 32]),
            target: "peer-1".to_owned(),
            url: "https://a.example:8443".to_owned(),
        }
    }

    #[test]
    fn round_trips_with_and_without_fingerprint() {
        for fp in [true, false] {
            let code = sample(fp);
            let text = code.encode();
            assert!(text.starts_with(PREFIX));
            assert!(text.len() < 220, "{}", text.len());
            assert_eq!(JoinCode::decode(&text).unwrap(), code);
            // A wrapped copy still reads.
            let wrapped = format!("  {}\n{}  ", &text[..30], &text[30..]);
            assert_eq!(JoinCode::decode(&wrapped).unwrap(), code);
        }
    }

    #[test]
    fn damaged_and_foreign_texts_are_refused() {
        let text = sample(true).encode();
        let mut chars: Vec<char> = text.chars().collect();
        let i = 20;
        chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
        let damaged: String = chars.into_iter().collect();
        assert_eq!(JoinCode::decode(&damaged), Err(CodeError::Damaged));
        assert_eq!(
            JoinCode::decode(&text[..text.len() - 6]),
            Err(CodeError::Damaged)
        );
        assert_eq!(JoinCode::decode("hello"), Err(CodeError::NotACode));
        assert_eq!(JoinCode::decode("gmj1-!!"), Err(CodeError::NotACode));
        let other = format!("{PREFIX}{}", base64url(&[9, 1, 2, 3, 4, 5]));
        assert_eq!(JoinCode::decode(&other), Err(CodeError::UnknownVersion));
    }

    #[test]
    fn debug_hides_the_token() {
        let shown = format!("{:?}", sample(false));
        assert!(!shown.contains("[9, 9"), "{shown}");
        assert!(shown.contains("***"));
    }
}
