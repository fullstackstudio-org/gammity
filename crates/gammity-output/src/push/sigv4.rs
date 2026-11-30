//! AWS Signature Version 4 request signing (header based), with the RustCrypto primitives
//! already in the tree: enough for S3 and S3-compatible object stores, no SDK.
//!
//! [`sign`] is pure: it takes the request, the credentials and the time, and returns the
//! headers to add (`x-amz-date`, `x-amz-content-sha256`, `x-amz-security-token` when the
//! credentials are temporary, and `authorization`). The tests run it against the published
//! AWS test vectors.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// `x-amz-content-sha256` value of a request without a signed payload hash.
pub(crate) const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// The credentials and scope of a signature.
#[derive(Clone)]
pub(crate) struct Sigv4Keys {
    pub region: String,
    pub service: String,
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

impl fmt::Debug for Sigv4Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sigv4Keys")
            .field("region", &self.region)
            .field("service", &self.service)
            .field("access_key", &"***")
            .field("secret_key", &"***")
            .field("session_token", &self.session_token.as_ref().map(|_| "***"))
            .finish()
    }
}

/// One request to sign.
#[derive(Debug)]
pub(crate) struct SignRequest<'a> {
    pub method: &'a str,
    /// The URL path as it is sent (percent-encoded or not; it is normalised here).
    pub path: &'a str,
    /// The query string without `?`, as sent.
    pub query: &'a str,
    /// The `Host` header value (with the port when it is not the default one).
    pub host: &'a str,
    /// More headers to sign, as `(name, value)`. Names are matched case-insensitively.
    pub headers: &'a [(&'a str, &'a str)],
    /// Lower-case hex SHA-256 of the body, or [`UNSIGNED_PAYLOAD`].
    pub payload_hash: &'a str,
}

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Lower-case hex SHA-256 of the concatenation of `parts`.
pub(crate) fn sha256_hex<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut hasher = Sha256::new();
    for p in parts {
        hasher.update(p);
    }
    hex(&hasher.finalize())
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // HMAC accepts keys of any length.
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key)
        .unwrap_or_else(|_| unreachable!("HMAC takes keys of any length"));
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// `YYYYMMDD'T'HHMMSS'Z'` of a Unix time.
pub(crate) fn amz_date(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Percent-encodes everything but the unreserved characters (and `/` when `keep_slash`).
fn encode(input: &[u8], keep_slash: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(input.len());
    for &b in input {
        if is_unreserved(b) || (keep_slash && b == b'/') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hexval = |b: u8| {
            char::from(b)
                .to_digit(16)
                .and_then(|d| u8::try_from(d).ok())
        };
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hexval(bytes[i + 1]), hexval(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// The canonical URI: for S3 every path segment encoded once; for other services encoded a
/// second time with dot segments resolved.
fn canonical_uri(path: &str, s3: bool) -> String {
    let raw = decode(if path.is_empty() { "/" } else { path });
    let once = encode(&raw, true);
    if s3 {
        return once;
    }
    let mut segments: Vec<&str> = Vec::new();
    for seg in once.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    let mut joined = String::from("/");
    joined.push_str(&segments.join("/"));
    if once.ends_with('/') && joined.len() > 1 {
        joined.push('/');
    }
    encode(joined.as_bytes(), true)
}

fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let plus = |s: &str| decode(&s.replace('+', "%20"));
            (encode(&plus(k), false), encode(&plus(v), false))
        })
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Signs a request made at `time`; returns the headers to add to it, `authorization` last.
pub(crate) fn sign(
    keys: &Sigv4Keys,
    req: &SignRequest<'_>,
    time: SystemTime,
) -> Vec<(String, String)> {
    let amz = amz_date(time);
    let date = &amz[..8];
    let s3 = keys.service == "s3";

    // The headers that are signed: host, the caller's, and the x-amz ones we add.
    let mut signed: Vec<(String, String)> = vec![("host".to_owned(), req.host.trim().to_owned())];
    for (name, value) in req.headers {
        signed.push((name.to_ascii_lowercase(), trim_value(value)));
    }
    signed.push(("x-amz-date".to_owned(), amz.clone()));
    if s3 || req.payload_hash == UNSIGNED_PAYLOAD {
        signed.push((
            "x-amz-content-sha256".to_owned(),
            req.payload_hash.to_owned(),
        ));
    }
    if let Some(token) = &keys.session_token {
        signed.push(("x-amz-security-token".to_owned(), token.clone()));
    }
    signed.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_names = signed
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed_names}\n{}",
        req.method,
        canonical_uri(req.path, s3),
        canonical_query(req.query),
        req.payload_hash
    );
    let scope = format!("{date}/{}/{}/aws4_request", keys.region, keys.service);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}",
        sha256_hex([canonical.as_bytes()])
    );
    let k_date = hmac(
        format!("AWS4{}", keys.secret_key).as_bytes(),
        date.as_bytes(),
    );
    let k_region = hmac(&k_date, keys.region.as_bytes());
    let k_service = hmac(&k_region, keys.service.as_bytes());
    let k_signing = hmac(&k_service, b"aws4_request");
    let signature = hex(&hmac(&k_signing, to_sign.as_bytes()));

    let mut out = vec![("x-amz-date".to_owned(), amz)];
    if s3 || req.payload_hash == UNSIGNED_PAYLOAD {
        out.push((
            "x-amz-content-sha256".to_owned(),
            req.payload_hash.to_owned(),
        ));
    }
    if let Some(token) = &keys.session_token {
        out.push(("x-amz-security-token".to_owned(), token.clone()));
    }
    out.push((
        "authorization".to_owned(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_names}, \
             Signature={signature}",
            keys.access_key
        ),
    ));
    out
}

/// Header values are trimmed and inner runs of spaces become one.
fn trim_value(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn time(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn authorization(headers: &[(String, String)]) -> &str {
        &headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .unwrap()
            .1
    }

    #[test]
    fn dates() {
        assert_eq!(amz_date(time(0)), "19700101T000000Z");
        // 2015-08-30 12:36:00 UTC, the date of the AWS test suite.
        assert_eq!(amz_date(time(1_440_938_160)), "20150830T123600Z");
        // 2013-05-24 00:00:00 UTC, the date of the S3 documentation examples.
        assert_eq!(amz_date(time(1_369_353_600)), "20130524T000000Z");
        // A leap day.
        assert_eq!(amz_date(time(1_709_210_096)), "20240229T123456Z");
    }

    /// `get-vanilla` and `post-vanilla` of the AWS Signature Version 4 test suite.
    #[test]
    fn aws_test_suite_vanilla() {
        let keys = Sigv4Keys {
            region: "us-east-1".into(),
            service: "service".into(),
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        };
        let empty = sha256_hex([&b""[..]]);
        for (method, signature) in [
            (
                "GET",
                "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31",
            ),
            (
                "POST",
                "5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b",
            ),
        ] {
            let headers = sign(
                &keys,
                &SignRequest {
                    method,
                    path: "/",
                    query: "",
                    host: "example.amazonaws.com",
                    headers: &[],
                    payload_hash: &empty,
                },
                time(1_440_938_160),
            );
            assert_eq!(
                authorization(&headers),
                format!(
                    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
                     SignedHeaders=host;x-amz-date, Signature={signature}"
                )
            );
        }
    }

    fn s3_keys() -> Sigv4Keys {
        Sigv4Keys {
            region: "us-east-1".into(),
            service: "s3".into(),
            access_key: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        }
    }

    /// "GET Object" of the S3 documentation (header-based authentication examples).
    #[test]
    fn s3_get_object_example() {
        let empty = sha256_hex([&b""[..]]);
        assert_eq!(
            empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let headers = sign(
            &s3_keys(),
            &SignRequest {
                method: "GET",
                path: "/test.txt",
                query: "",
                host: "examplebucket.s3.amazonaws.com",
                headers: &[("Range", "bytes=0-9")],
                payload_hash: &empty,
            },
            time(1_369_353_600),
        );
        assert!(authorization(&headers).ends_with(
            "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        ));
        assert!(
            authorization(&headers)
                .contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date")
        );
    }

    /// "PUT Object" of the S3 documentation: the path is encoded once (`$` becomes `%24`).
    #[test]
    fn s3_put_object_example() {
        let body = b"Welcome to Amazon S3.";
        let hash = sha256_hex([&body[..]]);
        assert_eq!(
            hash,
            "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
        );
        let headers = sign(
            &s3_keys(),
            &SignRequest {
                method: "PUT",
                path: "/test$file.text",
                query: "",
                host: "examplebucket.s3.amazonaws.com",
                headers: &[
                    ("Date", "Fri, 24 May 2013 00:00:00 GMT"),
                    ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
                ],
                payload_hash: &hash,
            },
            time(1_369_353_600),
        );
        assert!(authorization(&headers).ends_with(
            "Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        ));
    }

    /// "GET Bucket (List Objects)" of the S3 documentation: a query string.
    #[test]
    fn s3_list_objects_example() {
        let empty = sha256_hex([&b""[..]]);
        let headers = sign(
            &s3_keys(),
            &SignRequest {
                method: "GET",
                path: "/",
                query: "max-keys=2&prefix=J",
                host: "examplebucket.s3.amazonaws.com",
                headers: &[],
                payload_hash: &empty,
            },
            time(1_369_353_600),
        );
        assert!(authorization(&headers).ends_with(
            "Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        ));
    }

    #[test]
    fn session_token_and_unsigned_payload_are_signed_headers() {
        let mut keys = s3_keys();
        keys.session_token = Some("tok".into());
        let headers = sign(
            &keys,
            &SignRequest {
                method: "PUT",
                path: "/a b/c.ts",
                query: "",
                host: "h:9000",
                headers: &[],
                payload_hash: UNSIGNED_PAYLOAD,
            },
            time(1_369_353_600),
        );
        let names: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "x-amz-date",
                "x-amz-content-sha256",
                "x-amz-security-token",
                "authorization"
            ]
        );
        assert!(
            authorization(&headers).contains(
                "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
            )
        );
    }

    #[test]
    fn keys_do_not_show_in_debug() {
        let text = format!("{:?}", s3_keys());
        assert!(!text.contains("AKIA") && !text.contains("wJalr"));
    }

    #[test]
    fn uri_encoding() {
        assert_eq!(canonical_uri("/a b/c%20d", true), "/a%20b/c%20d");
        // Other services encode twice.
        assert_eq!(canonical_uri("/a b", false), "/a%2520b");
        assert_eq!(canonical_query("b=2&a=1&a=0"), "a=0&a=1&b=2");
        assert_eq!(canonical_query("k=a+b"), "k=a%20b");
    }
}
