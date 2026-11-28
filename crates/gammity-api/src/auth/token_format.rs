//! Token formats of `require: "token"` (`token_format` of a play policy).
//!
//! | Format | URL | Hash input |
//! | --- | --- | --- |
//! | `gammity` | `?token=<hex>&expires=<unix>` | HMAC-SHA256(secret, `stream\|expires[\|ip]`) |
//! | `md5_secret_path_expiry` | `?token=<hex>&expires=<unix>` | MD5(`secret` + `path` + `expires` [+ `ip`]) |
//! | `nginx_secure_link_md5` | `?md5=<base64url>&expires=<unix>` | MD5(`expires` + `path` [+ `ip`] + `" "` + `secret`) |
//! | `flussonic_sha1` | `?token=<hex>-<salt>-<end>-<start>` | SHA1(`stream` [+ `ip`] + `start` + `end` + `secret` + `salt`) |
//!
//! `path` is the request path of HTTP-TS clients. For HLS and DASH it is the directory of
//! the requested file (the path up to and including the last `/`), so one token covers a
//! playlist and its segments (the query string of the playlist is appended to the segment
//! URIs). `ip` is the canonical client address and is part of the input only with
//! `token_bind_ip`.
//!
//! The formats other than `gammity` are built from public descriptions of nginx's
//! `secure_link` module and of Flussonic's token scheme. They are covered by tests with
//! fixed vectors computed from those descriptions, but not verified against a running nginx
//! or Flussonic.

use std::net::IpAddr;

use gammity_config::model::TokenFormat;
use gammity_core::access::{AccessProtocol, AccessRequest};

use super::crypto::{base64url, ct_eq, hex, md5, sha1};

/// A start time this far in the future is still accepted (clock skew between the system
/// that signs and gammity), `flussonic_sha1` only.
const START_SKEW_S: u64 = 300;

/// What the signing side needs for one token.
#[derive(Debug, Clone, Copy)]
pub struct Signing<'a> {
    /// The shared secret.
    pub secret: &'a [u8],
    /// Stream id (the `gammity` and `flussonic_sha1` formats sign it).
    pub stream: &'a str,
    /// Signed path (the `md5_secret_path_expiry` and `nginx_secure_link_md5` formats).
    pub path: &'a str,
    /// Expiry, Unix seconds.
    pub expires: u64,
    /// Start time, Unix seconds (`flussonic_sha1`).
    pub start: u64,
    /// Client address when the token is bound to it.
    pub ip: Option<IpAddr>,
    /// Random salt (`flussonic_sha1`).
    pub salt: &'a str,
}

/// The query string (without a leading `?`) that carries a token of `format`.
#[must_use]
pub fn sign_query(format: TokenFormat, s: &Signing<'_>) -> String {
    let ip = s.ip.map(|ip| ip.to_canonical().to_string());
    match format {
        TokenFormat::Gammity => {
            let token = super::sign_play_token(s.secret, s.stream, s.expires, s.ip);
            format!("token={token}&expires={}", s.expires)
        }
        TokenFormat::Md5SecretPathExpiry => {
            let token = md5_secret_path_expiry(s.secret, s.path, s.expires, ip.as_deref());
            format!("token={token}&expires={}", s.expires)
        }
        TokenFormat::NginxSecureLinkMd5 => {
            let token = nginx_md5(s.secret, s.path, s.expires, ip.as_deref());
            format!("md5={token}&expires={}", s.expires)
        }
        TokenFormat::FlussonicSha1 => {
            let hash = flussonic_hash(
                s.secret,
                s.stream,
                ip.as_deref(),
                s.start,
                s.expires,
                s.salt,
            );
            format!("token={hash}-{}-{}-{}", s.salt, s.expires, s.start)
        }
    }
}

fn md5_secret_path_expiry(secret: &[u8], path: &str, expires: u64, ip: Option<&str>) -> String {
    let mut input = secret.to_vec();
    input.extend_from_slice(path.as_bytes());
    input.extend_from_slice(expires.to_string().as_bytes());
    if let Some(ip) = ip {
        input.extend_from_slice(ip.as_bytes());
    }
    hex(&md5(&input))
}

fn nginx_md5(secret: &[u8], path: &str, expires: u64, ip: Option<&str>) -> String {
    let mut input = expires.to_string().into_bytes();
    input.extend_from_slice(path.as_bytes());
    if let Some(ip) = ip {
        input.extend_from_slice(ip.as_bytes());
    }
    input.push(b' ');
    input.extend_from_slice(secret);
    base64url(&md5(&input))
}

fn flussonic_hash(
    secret: &[u8],
    stream: &str,
    ip: Option<&str>,
    start: u64,
    end: u64,
    salt: &str,
) -> String {
    let mut input = stream.as_bytes().to_vec();
    if let Some(ip) = ip {
        input.extend_from_slice(ip.as_bytes());
    }
    input.extend_from_slice(start.to_string().as_bytes());
    input.extend_from_slice(end.to_string().as_bytes());
    input.extend_from_slice(secret);
    input.extend_from_slice(salt.as_bytes());
    hex(&sha1(&input))
}

/// The path a path-signing format signs for `request`: the request path for HTTP-TS, the
/// directory of the file for HLS and DASH.
#[must_use]
pub fn signed_path(request: &AccessRequest) -> Option<String> {
    let path = request.path.as_deref()?;
    match request.protocol {
        AccessProtocol::Hls | AccessProtocol::Dash => {
            path.rfind('/').map(|i| path[..=i].to_owned())
        }
        _ => Some(path.to_owned()),
    }
}

/// The token value the client presented under `format`, as it appears in the URL: what the
/// revocation list (`auth.token_deny`) is compared with.
#[must_use]
pub fn presented(format: TokenFormat, request: &AccessRequest) -> Option<&str> {
    match format {
        TokenFormat::NginxSecureLinkMd5 => request.query_param("md5"),
        _ => request.token.as_deref(),
    }
    .filter(|t| !t.is_empty())
}

/// Checks the token of `request` against `secret` at `now` (Unix seconds).
///
/// # Errors
///
/// A short reason, safe to show to the client, when the token is missing, expired or wrong.
pub fn check(
    format: TokenFormat,
    secret: &[u8],
    bind_ip: bool,
    request: &AccessRequest,
    now: u64,
) -> Result<(), &'static str> {
    let ip = if bind_ip {
        Some(
            request
                .ip
                .ok_or("client address unknown")?
                .to_canonical()
                .to_string(),
        )
    } else {
        None
    };
    let token = presented(format, request).ok_or("token required")?;
    let stream = request.stream.as_str();
    let expected = match format {
        TokenFormat::Gammity => {
            let expires = expires_param(request, now)?;
            let ip = ip.as_deref().and_then(|s| s.parse().ok());
            super::sign_play_token(secret, stream, expires, ip)
        }
        TokenFormat::Md5SecretPathExpiry => {
            let expires = expires_param(request, now)?;
            let path = signed_path(request).ok_or("request path unknown")?;
            md5_secret_path_expiry(secret, &path, expires, ip.as_deref())
        }
        TokenFormat::NginxSecureLinkMd5 => {
            let expires = expires_param(request, now)?;
            let path = signed_path(request).ok_or("request path unknown")?;
            // base64url is case sensitive.
            let expected = nginx_md5(secret, &path, expires, ip.as_deref());
            return if ct_eq(expected.as_bytes(), token.as_bytes()) {
                Ok(())
            } else {
                Err("invalid token")
            };
        }
        TokenFormat::FlussonicSha1 => {
            let mut parts = token.split('-');
            let (Some(hash), Some(salt), Some(end), Some(start), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                return Err("invalid token");
            };
            let end: u64 = end.parse().map_err(|_| "invalid token")?;
            let start: u64 = start.parse().map_err(|_| "invalid token")?;
            if end <= now {
                return Err("token expired");
            }
            if start > now.saturating_add(START_SKEW_S) {
                return Err("token not valid yet");
            }
            if salt.is_empty() || !salt.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err("invalid token");
            }
            let expected = flussonic_hash(secret, stream, ip.as_deref(), start, end, salt);
            return if ct_eq(expected.as_bytes(), hash.to_ascii_lowercase().as_bytes()) {
                Ok(())
            } else {
                Err("invalid token")
            };
        }
    };
    if ct_eq(expected.as_bytes(), token.to_ascii_lowercase().as_bytes()) {
        Ok(())
    } else {
        Err("invalid token")
    }
}

/// The `expires` query parameter; refused when it is missing or not in the future.
fn expires_param(request: &AccessRequest, now: u64) -> Result<u64, &'static str> {
    let expires: u64 = request
        .query_param("expires")
        .and_then(|e| e.parse().ok())
        .ok_or("token expiry missing")?;
    if expires <= now {
        return Err("token expired");
    }
    Ok(expires)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use gammity_core::{OutputId, StreamId};

    use super::*;

    const SECRET: &[u8] = b"s3cret-value";
    const NOW: u64 = 1_000_000;

    fn request(protocol: AccessProtocol, path: &str, query: &str) -> AccessRequest {
        let mut r = AccessRequest::new(StreamId::new("news"), OutputId::new("http"), protocol);
        r.ip = Some("192.0.2.7".parse().unwrap());
        r.path = Some(path.to_owned());
        r.query = query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect();
        r.token = r.query_param("token").map(str::to_owned);
        r
    }

    fn signing<'a>(path: &'a str, ip: Option<IpAddr>) -> Signing<'a> {
        Signing {
            secret: SECRET,
            stream: "news",
            path,
            expires: NOW + 600,
            start: NOW - 10,
            ip,
            salt: "abc123",
        }
    }

    #[test]
    fn fixed_vectors() {
        // MD5("s3cret-value" + "/play/news" + "1000600")
        assert_eq!(
            md5_secret_path_expiry(SECRET, "/play/news", 1_000_600, None),
            hex(&md5(b"s3cret-value/play/news1000600"))
        );
        // nginx: MD5("1000600/play/news192.0.2.7 s3cret-value"), base64url without padding.
        assert_eq!(
            nginx_md5(SECRET, "/play/news", 1_000_600, Some("192.0.2.7")),
            base64url(&md5(b"1000600/play/news192.0.2.7 s3cret-value"))
        );
        assert_eq!(
            nginx_md5(SECRET, "/play/news", 1_000_600, None).len(),
            22,
            "16 bytes in unpadded base64 are 22 characters"
        );
        // Flussonic: SHA1(name + ip + start + end + key + salt).
        assert_eq!(
            flussonic_hash(
                SECRET,
                "news",
                Some("192.0.2.7"),
                999_990,
                1_000_600,
                "abc123"
            ),
            hex(&sha1(b"news192.0.2.79999901000600s3cret-valueabc123"))
        );
    }

    fn roundtrip(format: TokenFormat, protocol: AccessProtocol, path: &str, bind: bool) {
        let ip: Option<IpAddr> = bind.then(|| "192.0.2.7".parse().unwrap());
        let signed = signed_path(&request(protocol, path, "")).unwrap();
        let query = sign_query(format, &signing(&signed, ip));
        let r = request(protocol, path, &query);
        assert_eq!(check(format, SECRET, bind, &r, NOW), Ok(()), "{query}");
        // Expired.
        assert!(check(format, SECRET, bind, &r, NOW + 600).is_err());
        // Wrong secret.
        assert_eq!(
            check(format, b"other", bind, &r, NOW),
            Err("invalid token"),
            "{query}"
        );
        // Bound tokens refuse another address.
        if bind {
            let mut elsewhere = r;
            elsewhere.ip = Some("192.0.2.99".parse().unwrap());
            assert_eq!(
                check(format, SECRET, bind, &elsewhere, NOW),
                Err("invalid token")
            );
        }
        // No token at all.
        assert_eq!(
            check(format, SECRET, bind, &request(protocol, path, ""), NOW),
            Err("token required")
        );
    }

    #[test]
    fn every_format_round_trips() {
        for bind in [false, true] {
            for format in [
                TokenFormat::Gammity,
                TokenFormat::Md5SecretPathExpiry,
                TokenFormat::NginxSecureLinkMd5,
                TokenFormat::FlussonicSha1,
            ] {
                roundtrip(format, AccessProtocol::HttpTs, "/play/news", bind);
                roundtrip(
                    format,
                    AccessProtocol::Hls,
                    "/play/news/hls/index.m3u8",
                    bind,
                );
            }
        }
    }

    #[test]
    fn path_formats_bind_the_path_and_hls_uses_the_directory() {
        let signed = signed_path(&request(
            AccessProtocol::Hls,
            "/play/news/hls/index.m3u8",
            "",
        ));
        assert_eq!(signed.as_deref(), Some("/play/news/hls/"));
        // A token of the playlist opens the segments of the same directory.
        let query = sign_query(
            TokenFormat::Md5SecretPathExpiry,
            &signing("/play/news/hls/", None),
        );
        let segment = request(AccessProtocol::Hls, "/play/news/hls/seg1.ts", &query);
        assert_eq!(
            check(
                TokenFormat::Md5SecretPathExpiry,
                SECRET,
                false,
                &segment,
                NOW
            ),
            Ok(())
        );
        // Not another stream's path.
        let other = request(AccessProtocol::Hls, "/play/sport/hls/seg1.ts", &query);
        assert_eq!(
            check(TokenFormat::Md5SecretPathExpiry, SECRET, false, &other, NOW),
            Err("invalid token")
        );
        // HTTP-TS signs the whole path.
        let query = sign_query(
            TokenFormat::NginxSecureLinkMd5,
            &signing("/play/news", None),
        );
        let wrong = request(AccessProtocol::HttpTs, "/play/news.ts", &query);
        assert_eq!(
            check(TokenFormat::NginxSecureLinkMd5, SECRET, false, &wrong, NOW),
            Err("invalid token")
        );
    }

    #[test]
    fn nginx_tokens_are_case_sensitive_and_tampering_fails() {
        let query = sign_query(
            TokenFormat::NginxSecureLinkMd5,
            &signing("/play/news", None),
        );
        let swapped = query.replacen("md5=", "md5=A", 1);
        let r = request(AccessProtocol::HttpTs, "/play/news", &swapped);
        assert!(check(TokenFormat::NginxSecureLinkMd5, SECRET, false, &r, NOW).is_err());
        // Expiry changed after signing.
        let moved = query.replace(
            &format!("expires={}", NOW + 600),
            &format!("expires={}", NOW + 9999),
        );
        let r = request(AccessProtocol::HttpTs, "/play/news", &moved);
        assert!(check(TokenFormat::NginxSecureLinkMd5, SECRET, false, &r, NOW).is_err());
    }

    #[test]
    fn flussonic_token_shape_and_start_time() {
        let query = sign_query(TokenFormat::FlussonicSha1, &signing("", None));
        let value = query.strip_prefix("token=").unwrap();
        assert_eq!(value.split('-').count(), 4, "{value}");
        let r = request(AccessProtocol::HttpTs, "/play/news", &query);
        assert_eq!(
            check(TokenFormat::FlussonicSha1, SECRET, false, &r, NOW),
            Ok(())
        );
        // A start time in the far future is not valid yet.
        assert_eq!(
            check(TokenFormat::FlussonicSha1, SECRET, false, &r, NOW - 10_000),
            Err("token not valid yet")
        );
        // Another stream.
        let mut other = r;
        other.stream = StreamId::new("sport");
        assert_eq!(
            check(TokenFormat::FlussonicSha1, SECRET, false, &other, NOW),
            Err("invalid token")
        );
        // Garbage shapes.
        for bad in [
            "token=abc",
            "token=a-b-c",
            "token=a-b-c-d-e",
            "token=a-b-x-y",
        ] {
            let r = request(AccessProtocol::HttpTs, "/play/news", bad);
            assert!(
                check(TokenFormat::FlussonicSha1, SECRET, false, &r, NOW).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn presented_token_follows_the_format() {
        let r = request(AccessProtocol::HttpTs, "/p", "md5=zzz&token=aaa");
        assert_eq!(presented(TokenFormat::NginxSecureLinkMd5, &r), Some("zzz"));
        assert_eq!(presented(TokenFormat::Gammity, &r), Some("aaa"));
    }
}
