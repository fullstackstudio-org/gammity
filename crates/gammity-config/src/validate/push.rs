//! Validation of HTTP push: the `push` of HLS and DASH outputs and the `http_push` output
//! (task 16.7).

use std::collections::BTreeMap;

use super::{URL_RULE, Validator, is_http_url};
use crate::model::{HttpPush, HttpPushOutput, PushAuth};
use crate::secret::Secret;

/// Headers the client sets itself; a configured value would break the request.
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "expect",
    "te",
    "trailer",
    "upgrade",
];

/// Largest number of retries.
const MAX_RETRIES: u64 = 20;
/// Largest upload queue.
const MAX_QUEUE: u64 = 4096;

/// Whether `name` is a valid HTTP header name (RFC 9110 token).
pub(super) fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

impl Validator {
    fn push_url(&mut self, path: &str, url: &str) {
        if !is_http_url(url) {
            self.error(path, URL_RULE);
            return;
        }
        let authority = url
            .split_once("://")
            .map_or("", |(_, r)| r.split(['/', '?', '#']).next().unwrap_or(""));
        if authority.contains('@') {
            self.warn(
                path,
                "carries credentials in the URL: use `auth` (or `headers`) so they are kept \
                 apart from the address",
            );
        }
        if url.starts_with("http://") {
            self.warn(
                path,
                "is not encrypted: credentials and the stream travel in the clear; use https://",
            );
        }
    }

    fn push_headers(&mut self, base: &str, headers: &BTreeMap<String, Secret>, auth: &PushAuth) {
        for (name, value) in headers {
            let path = format!("{base}.headers.{name}");
            if !is_header_name(name) {
                self.error(&path, "is not a valid header name");
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if RESERVED_HEADERS.contains(&lower.as_str()) {
                self.error(&path, "is set by gammity itself and cannot be configured");
            }
            if !auth.is_none()
                && (lower == "authorization"
                    || (matches!(auth, PushAuth::Sigv4 { .. })
                        && (lower.starts_with("x-amz-date")
                            || lower.starts_with("x-amz-content-sha256"))))
            {
                self.error(
                    &path,
                    "is set by `auth`: remove it, or set `auth` to none to send your own",
                );
            }
            self.secret(&path, value);
            if value
                .literal()
                .is_some_and(|v| v.bytes().any(|b| b.is_ascii_control() && b != b'\t'))
            {
                self.error(&path, "must not contain control characters");
            }
        }
    }

    fn push_auth(&mut self, base: &str, auth: &PushAuth) {
        match auth {
            PushAuth::None => {}
            PushAuth::Basic { username, password } => {
                if username.is_empty() || username.contains(':') {
                    self.error(
                        &format!("{base}.username"),
                        "must not be empty or contain a colon",
                    );
                }
                self.secret(&format!("{base}.password"), password);
            }
            PushAuth::Bearer { token } => {
                self.secret(&format!("{base}.token"), token);
                if token
                    .literal()
                    .is_some_and(|t| t.is_empty() || t.bytes().any(|b| b.is_ascii_control()))
                {
                    self.error(
                        &format!("{base}.token"),
                        "must not be empty or contain control characters",
                    );
                }
            }
            PushAuth::Sigv4 {
                region,
                service,
                access_key,
                secret_key,
                session_token,
            } => {
                let scope_word = |s: &str| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                };
                if !scope_word(region) {
                    self.error(
                        &format!("{base}.region"),
                        "must be a region name such as eu-west-1 (letters, digits, - and _)",
                    );
                }
                if !scope_word(service) {
                    self.error(
                        &format!("{base}.service"),
                        "must be a service name such as s3 (letters, digits, - and _)",
                    );
                }
                self.secret(&format!("{base}.access_key"), access_key);
                self.secret(&format!("{base}.secret_key"), secret_key);
                if let Some(token) = session_token {
                    self.secret(&format!("{base}.session_token"), token);
                }
            }
        }
    }

    /// The `push` of an HLS or DASH output.
    pub(super) fn http_push(&mut self, base: &str, p: &HttpPush) {
        self.push_url(&format!("{base}.url"), &p.url);
        self.push_headers(base, &p.headers, &p.auth);
        self.push_auth(&format!("{base}.auth"), &p.auth);
        self.min(&format!("{base}.timeout_s"), p.timeout_s, 1);
        self.range(
            &format!("{base}.retries"),
            u64::from(p.retries),
            0,
            MAX_RETRIES,
        );
        self.range(&format!("{base}.queue"), u64::from(p.queue), 1, MAX_QUEUE);
    }

    /// The `http_push` output (a TS stream over one long request).
    pub(super) fn http_push_output(&mut self, base: &str, o: &HttpPushOutput) {
        self.push_url(&format!("{base}.url"), &o.url);
        self.push_headers(base, &o.headers, &o.auth);
        self.push_auth(&format!("{base}.auth"), &o.auth);
        self.min(&format!("{base}.timeout_s"), o.timeout_s, 1);
        self.min(&format!("{base}.reconnect_s"), o.reconnect_s, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::is_header_name;

    #[test]
    fn header_names() {
        assert!(is_header_name("X-Api-Key"));
        assert!(is_header_name("x_custom.1"));
        assert!(!is_header_name(""));
        assert!(!is_header_name("bad name"));
        assert!(!is_header_name("a:b"));
    }
}
