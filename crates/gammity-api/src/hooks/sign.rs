//! The request signature and the hook headers of the common contract (docs/hooks.md).
//!
//! `X-Gammity-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256(secret, "<t>.<signed text>")>`.
//! The signed text is the raw request body; for a `GET` access backend it is the query string
//! as sent. Receivers compare in constant time and refuse a `t` older than five minutes.
//!
//! Shared by the hook engine, the webhook exporter and the HTTP access backend.

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderValue;
use ring::hmac;

/// The hook point (`input.resolve`, `event.notify`, ...).
pub(crate) const HEADER_HOOK: &str = "x-gammity-hook";
/// The payload version of the hook point.
pub(crate) const HEADER_VERSION: &str = "x-gammity-hook-version";
/// A random id of the call (the same on every retry of one event).
pub(crate) const HEADER_DELIVERY: &str = "x-gammity-delivery";
/// The signature, only when the hook has a `secret`.
pub(crate) const HEADER_SIGNATURE: &str = "x-gammity-signature";
/// The payload version every hook point speaks today.
pub(crate) const PAYLOAD_VERSION: u32 = 1;

/// The signing key of a secret.
pub(crate) fn key(secret: &[u8]) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, secret)
}

/// `t=<unix_seconds>,v1=<hex>` for `body` signed with `secret`.
#[cfg(test)]
#[must_use]
pub(crate) fn signature(secret: &[u8], unix_seconds: u64, body: &[u8]) -> String {
    signature_with(&key(secret), unix_seconds, body)
}

/// [`signature`] with a key that was made once.
#[must_use]
pub(crate) fn signature_with(key: &hmac::Key, unix_seconds: u64, body: &[u8]) -> String {
    let t = unix_seconds.to_string();
    let mut ctx = hmac::Context::with_key(key);
    ctx.update(t.as_bytes());
    ctx.update(b".");
    ctx.update(body);
    let tag = ctx.sign();
    format!("t={t},v1={}", data_encoding::HEXLOWER.encode(tag.as_ref()))
}

/// A fresh random delivery id: 32 hexadecimal characters.
#[must_use]
pub(crate) fn delivery_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No randomness from the system: the id only has to tell deliveries apart.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = nanos.to_le_bytes();
    }
    data_encoding::HEXLOWER.encode(&bytes)
}

/// Seconds since the Unix epoch.
#[must_use]
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Adds the hook headers to `builder`: the hook point, the payload version, the delivery id
/// and, with a `key`, the signature over `signed` (header value marked sensitive, so it never
/// shows in a debug print of the request).
pub(crate) fn add_hook_headers(
    builder: reqwest::RequestBuilder,
    point: &str,
    delivery: &str,
    key: Option<&hmac::Key>,
    signed: &[u8],
) -> reqwest::RequestBuilder {
    let mut builder = builder
        .header(HEADER_HOOK, point)
        .header(HEADER_VERSION, PAYLOAD_VERSION.to_string())
        .header(HEADER_DELIVERY, delivery);
    if let Some(key) = key
        && let Ok(mut value) = HeaderValue::from_str(&signature_with(key, unix_now(), signed))
    {
        value.set_sensitive(true);
        builder = builder.header(HEADER_SIGNATURE, value);
    }
    builder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_matches_a_known_vector() {
        // printf '%s' '1700000000.{"hook":"input.resolve"}' \
        //   | openssl dgst -sha256 -hmac 'test-secret-0123456789'
        assert_eq!(
            signature(
                b"test-secret-0123456789",
                1_700_000_000,
                br#"{"hook":"input.resolve"}"#
            ),
            "t=1700000000,v1=eabf43b43605957f72fa76285b6e0076d5cf823b7196a7dad4286cfc576fd8b7"
        );
    }

    #[test]
    fn delivery_ids_are_random_hex() {
        let a = delivery_id();
        let b = delivery_id();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn the_signature_header_is_sensitive() {
        crate::auth::backend::install_crypto_provider();
        let client = reqwest::Client::new();
        let request = add_hook_headers(
            client.post("http://127.0.0.1:9/"),
            "input.resolve",
            "abc",
            Some(&key(b"0123456789abcdef")),
            b"{}",
        )
        .build()
        .unwrap();
        let h = request.headers();
        assert_eq!(h[HEADER_HOOK], "input.resolve");
        assert_eq!(h[HEADER_VERSION], "1");
        assert_eq!(h[HEADER_DELIVERY], "abc");
        assert!(h[HEADER_SIGNATURE].is_sensitive());
        assert!(h[HEADER_SIGNATURE].to_str().unwrap().starts_with("t="));
    }
}
