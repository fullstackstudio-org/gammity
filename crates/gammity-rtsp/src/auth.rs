//! RTSP authentication: Basic (RFC 7617) and Digest (RFC 2617 / RFC 7616, MD5 and SHA-256,
//! with and without `qop=auth`), plus the base64 that Basic and SDP need.

use md5::Md5;
use sha2::{Digest as _, Sha256};

/// User name and password for a server.
#[derive(Clone)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Algorithm {
    Md5,
    Md5Sess,
    Sha256,
    Sha256Sess,
}

impl Algorithm {
    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "MD5" => Some(Self::Md5),
            "MD5-SESS" => Some(Self::Md5Sess),
            "SHA-256" => Some(Self::Sha256),
            "SHA-256-SESS" => Some(Self::Sha256Sess),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Md5Sess => "MD5-sess",
            Self::Sha256 => "SHA-256",
            Self::Sha256Sess => "SHA-256-sess",
        }
    }

    fn hash(self, data: &str) -> String {
        match self {
            Self::Md5 | Self::Md5Sess => hex(&Md5::digest(data.as_bytes())),
            Self::Sha256 | Self::Sha256Sess => hex(&Sha256::digest(data.as_bytes())),
        }
    }

    fn sess(self) -> bool {
        matches!(self, Self::Md5Sess | Self::Sha256Sess)
    }

    fn strength(self) -> u8 {
        match self {
            Self::Md5 | Self::Md5Sess => 1,
            Self::Sha256 | Self::Sha256Sess => 2,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    algorithm: Algorithm,
    /// `qop=auth` offered.
    qop_auth: bool,
    stale: bool,
}

/// A challenge from a `WWW-Authenticate` header.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Challenge {
    Basic,
    Digest(DigestChallenge),
}

/// Most characters of one challenge parameter value (nonces are short; this is a bound).
const MAX_PARAM_LEN: usize = 1024;

/// Parses one `WWW-Authenticate` value. Unknown schemes and algorithms give `None`.
fn parse_challenge(value: &str) -> Option<Challenge> {
    let value = value.trim();
    let (scheme, rest) = value.split_once(char::is_whitespace).unwrap_or((value, ""));
    if scheme.eq_ignore_ascii_case("basic") {
        return Some(Challenge::Basic);
    }
    if !scheme.eq_ignore_ascii_case("digest") {
        return None;
    }
    let params = parse_params(rest)?;
    let get = |k: &str| {
        params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    let algorithm = match get("algorithm") {
        Some(a) => Algorithm::parse(&a)?,
        None => Algorithm::Md5,
    };
    let qop = get("qop");
    let qop_auth = qop
        .as_deref()
        .is_some_and(|q| q.split(',').any(|v| v.trim().eq_ignore_ascii_case("auth")));
    if qop.is_some() && !qop_auth {
        // Only auth-int offered: not supported.
        return None;
    }
    Some(Challenge::Digest(DigestChallenge {
        realm: get("realm")?,
        nonce: get("nonce")?,
        opaque: get("opaque"),
        algorithm,
        qop_auth,
        stale: get("stale").is_some_and(|s| s.eq_ignore_ascii_case("true")),
    }))
}

/// `key=value, key="quoted, value"` pairs; `None` on malformed or oversized input.
fn parse_params(mut s: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if s.is_empty() {
            return Some(out);
        }
        if out.len() >= 32 {
            return None;
        }
        let eq = s.find('=')?;
        let key = s[..eq].trim().to_owned();
        if key.is_empty() || key.contains([',', '"']) {
            return None;
        }
        s = s[eq + 1..].trim_start();
        let value;
        if let Some(rest) = s.strip_prefix('"') {
            let mut v = String::new();
            let mut chars = rest.char_indices();
            let mut end = None;
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, n)) = chars.next() {
                            v.push(n);
                        }
                    }
                    '"' => {
                        end = Some(i + 1);
                        break;
                    }
                    _ => v.push(c),
                }
            }
            s = &rest[end?..];
            value = v;
        } else {
            let end = s.find(',').unwrap_or(s.len());
            value = s[..end].trim().to_owned();
            s = &s[end..];
        }
        if value.len() > MAX_PARAM_LEN || value.chars().any(char::is_control) {
            return None;
        }
        out.push((key, value));
    }
}

/// Authentication state of one RTSP connection.
#[derive(Debug)]
pub struct Auth {
    credentials: Option<Credentials>,
    scheme: Option<Challenge>,
    nc: u32,
}

/// What to do after a `401`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Send the request again with (new) credentials.
    Yes,
    /// Give up: no credentials, no usable challenge, or the credentials were refused.
    No,
}

impl Auth {
    pub fn new(credentials: Option<Credentials>) -> Self {
        Self {
            credentials,
            scheme: None,
            nc: 0,
        }
    }

    /// Whether credentials are configured.
    pub fn has_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    /// Whether the next request carries an `Authorization` header.
    pub fn header_ready(&self) -> bool {
        self.credentials.is_some() && self.scheme.is_some()
    }

    /// Handles the `WWW-Authenticate` values of a `401`. Digest beats Basic, SHA-256 beats
    /// MD5. A second refusal of the same scheme (without `stale=true`) means the credentials
    /// are wrong.
    pub fn challenge<'a>(&mut self, values: impl Iterator<Item = &'a str>) -> Retry {
        if self.credentials.is_none() {
            return Retry::No;
        }
        let best = values.filter_map(parse_challenge).max_by_key(|c| match c {
            Challenge::Basic => 0,
            Challenge::Digest(d) => 1 + d.algorithm.strength(),
        });
        let Some(best) = best else {
            return Retry::No;
        };
        let retry = match (&self.scheme, &best) {
            (None, _) => Retry::Yes,
            (Some(Challenge::Digest(old)), Challenge::Digest(new))
                if new.stale || new.nonce != old.nonce =>
            {
                Retry::Yes
            }
            _ => Retry::No,
        };
        if retry == Retry::Yes {
            self.scheme = Some(best);
            self.nc = 0;
        }
        retry
    }

    /// The `Authorization` header for a request, once a challenge was seen.
    pub fn header(&mut self, method: &str, uri: &str) -> Option<String> {
        let creds = self.credentials.as_ref()?;
        match self.scheme.as_ref()? {
            Challenge::Basic => Some(format!(
                "Basic {}",
                base64_encode(format!("{}:{}", creds.user, creds.password).as_bytes())
            )),
            Challenge::Digest(d) => {
                self.nc = self.nc.wrapping_add(1);
                let cnonce = cnonce();
                Some(digest_header(d, creds, method, uri, self.nc, &cnonce))
            }
        }
    }
}

/// A hasher keyed once per process, so the fallback cnonce cannot be predicted from the clock.
fn keyed_hasher() -> std::hash::DefaultHasher {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::OnceLock;
    static STATE: OnceLock<RandomState> = OnceLock::new();
    STATE.get_or_init(RandomState::new).build_hasher()
}

fn cnonce() -> String {
    let mut bytes = [0u8; 12];
    if getrandom::fill(&mut bytes).is_err() {
        // Only the uniqueness of the cnonce matters to the protocol; fall back to the
        // process-keyed hasher.
        use std::hash::{Hash, Hasher};
        let mut h = keyed_hasher();
        std::time::SystemTime::now().hash(&mut h);
        bytes[..8].copy_from_slice(&h.finish().to_be_bytes());
    }
    hex(&bytes)
}

fn quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn digest_header(
    d: &DigestChallenge,
    creds: &Credentials,
    method: &str,
    uri: &str,
    nc: u32,
    cnonce: &str,
) -> String {
    let response = digest_response(d, creds, method, uri, nc, cnonce);
    let mut h = format!(
        "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", response=\"{}\"",
        quote(&creds.user),
        quote(&d.realm),
        quote(&d.nonce),
        quote(uri),
        response
    );
    if d.algorithm != Algorithm::Md5 {
        h.push_str(&format!(", algorithm={}", d.algorithm.name()));
    }
    if let Some(opaque) = &d.opaque {
        h.push_str(&format!(", opaque=\"{}\"", quote(opaque)));
    }
    if d.qop_auth {
        h.push_str(&format!(", qop=auth, nc={nc:08x}, cnonce=\"{cnonce}\""));
    }
    h
}

fn digest_response(
    d: &DigestChallenge,
    creds: &Credentials,
    method: &str,
    uri: &str,
    nc: u32,
    cnonce: &str,
) -> String {
    let alg = d.algorithm;
    let mut ha1 = alg.hash(&format!("{}:{}:{}", creds.user, d.realm, creds.password));
    if alg.sess() {
        ha1 = alg.hash(&format!("{ha1}:{}:{cnonce}", d.nonce));
    }
    let ha2 = alg.hash(&format!("{method}:{uri}"));
    if d.qop_auth {
        alg.hash(&format!("{ha1}:{}:{nc:08x}:{cnonce}:auth:{ha2}", d.nonce))
    } else {
        alg.hash(&format!("{ha1}:{}:{ha2}", d.nonce))
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> (18 - 6 * i)) & 0x3F) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Decodes standard or URL-safe base64, padding optional, whitespace ignored. `None` on any
/// other character.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(user: &str, password: &str) -> Credentials {
        Credentials {
            user: user.into(),
            password: password.into(),
        }
    }

    fn digest(v: &str) -> DigestChallenge {
        match parse_challenge(v) {
            Some(Challenge::Digest(d)) => d,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rfc2617_example() {
        let d = digest(
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        );
        let r = digest_response(
            &d,
            &creds("Mufasa", "Circle Of Life"),
            "GET",
            "/dir/index.html",
            1,
            "0a4f113b",
        );
        assert_eq!(r, "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn rfc7616_examples() {
        let c = creds("Mufasa", "Circle of Life");
        let cnonce = "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ";
        let base = r#"realm="http-auth@example.org", qop="auth, auth-int", nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
        let sha = digest(&format!("Digest {base}, algorithm=SHA-256"));
        assert_eq!(
            digest_response(&sha, &c, "GET", "/dir/index.html", 1, cnonce),
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
        let md5 = digest(&format!("Digest {base}, algorithm=MD5"));
        assert_eq!(
            digest_response(&md5, &c, "GET", "/dir/index.html", 1, cnonce),
            "8ca523f5e9506fed4657c9700eebdbec"
        );
    }

    #[test]
    fn rfc2069_style_without_qop() {
        // What most cameras send: no qop, no algorithm.
        let d = digest(r#"Digest realm="IP Camera", nonce="abc123""#);
        let c = creds("admin", "secret");
        let ha1 = hex(&Md5::digest(b"admin:IP Camera:secret"));
        let ha2 = hex(&Md5::digest(b"DESCRIBE:rtsp://cam/s"));
        let want = hex(&Md5::digest(format!("{ha1}:abc123:{ha2}").as_bytes()));
        assert_eq!(
            digest_response(&d, &c, "DESCRIBE", "rtsp://cam/s", 1, "x"),
            want
        );
        let h = digest_header(&d, &c, "DESCRIBE", "rtsp://cam/s", 1, "x");
        assert!(
            h.starts_with("Digest username=\"admin\", realm=\"IP Camera\""),
            "{h}"
        );
        assert!(!h.contains("qop"), "{h}");
        assert!(!h.contains("secret"), "{h}");
    }

    #[test]
    fn prefers_digest_and_detects_refusal() {
        let mut a = Auth::new(Some(creds("u", "p")));
        assert!(
            a.header("OPTIONS", "rtsp://h/").is_none(),
            "nothing before a challenge"
        );
        let values = ["Basic realm=\"x\"", "Digest realm=\"x\", nonce=\"n1\""];
        assert_eq!(a.challenge(values.into_iter()), Retry::Yes);
        assert!(
            a.header("DESCRIBE", "rtsp://h/")
                .unwrap()
                .starts_with("Digest ")
        );
        // Same nonce again: the credentials were refused.
        assert_eq!(a.challenge(values.into_iter()), Retry::No);
        // A stale nonce is retried.
        let stale = ["Digest realm=\"x\", nonce=\"n2\", stale=TRUE"];
        assert_eq!(a.challenge(stale.into_iter()), Retry::Yes);

        let mut b = Auth::new(Some(creds("Aladdin", "open sesame")));
        assert_eq!(b.challenge(["Basic realm=\"cam\""].into_iter()), Retry::Yes);
        assert_eq!(
            b.header("DESCRIBE", "rtsp://h/").unwrap(),
            "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
        );
        assert_eq!(b.challenge(["Basic realm=\"cam\""].into_iter()), Retry::No);

        let mut none = Auth::new(None);
        assert_eq!(none.challenge(["Basic realm=\"x\""].into_iter()), Retry::No);
    }

    #[test]
    fn hostile_challenges_do_not_panic() {
        for v in [
            "",
            "Digest",
            "Digest realm",
            "Digest realm=\"unterminated",
            "Digest realm=\"x\", nonce=\"y\", algorithm=SHA-512",
            "Digest realm=\"x\", nonce=\"y\", qop=\"auth-int\"",
            "NTLM abc",
            "Digest =x",
            "Digest a=\"\\",
        ] {
            let _ = parse_challenge(v);
        }
        let long = format!("Digest realm=\"x\", nonce=\"{}\"", "n".repeat(5000));
        assert!(parse_challenge(&long).is_none());
        // Escapes inside quotes.
        let d = digest(r#"Digest realm="a\"b, c", nonce="n""#);
        assert_eq!(d.realm, "a\"b, c");
    }

    #[test]
    fn base64_roundtrip() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_decode("Zm9vYg==").unwrap(), b"foob");
        assert_eq!(base64_decode("Zm9vYg").unwrap(), b"foob");
        assert_eq!(
            base64_decode("Z0LAC9oKN+TARAAAAwAEAAADAMo8UKqA").unwrap()[..3],
            [0x67, 0x42, 0xC0]
        );
        assert!(base64_decode("a*b").is_none());
    }
}
