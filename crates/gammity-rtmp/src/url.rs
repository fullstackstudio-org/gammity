//! `rtmp://` and `rtmps://` URLs, `tcUrl` values and stream names with a query.
//!
//! An RTMP URL is `rtmp[s]://host[:port]/app[/stream][?query]`. The first path segment is the
//! application; everything after it is the stream name, which may itself carry a query
//! (`name?key=secret&token=t`), as OBS sends it in the stream key.

use crate::error::RtmpError;

/// Default port for `rtmp://`.
pub const DEFAULT_PORT: u16 = 1935;
/// Default port for `rtmps://`.
pub const DEFAULT_TLS_PORT: u16 = 443;

/// A parsed RTMP URL.
///
/// Its `Debug` output redacts the stream name: for many services (YouTube, Twitch) the
/// stream name is the stream key, and a query may carry a key or token.
#[derive(Clone, PartialEq, Eq)]
pub struct RtmpUrl {
    /// Whether the scheme is `rtmps`.
    pub tls: bool,
    /// Host name or address (IPv6 without brackets).
    pub host: String,
    /// Port (explicit or the scheme default).
    pub port: u16,
    /// Application name (first path segment, without any query).
    pub app: String,
    /// Stream name including its query, if the URL has one.
    pub stream: Option<String>,
}

impl std::fmt::Debug for RtmpUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtmpUrl")
            .field("tls", &self.tls)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("app", &self.app)
            .field("stream", &self.stream.as_ref().map(|_| Redacted))
            .finish()
    }
}

/// Stands in for a secret in `Debug` output.
pub(crate) struct Redacted;

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl RtmpUrl {
    /// Parses `rtmp[s]://host[:port]/app[/stream][?query]`.
    ///
    /// A query directly after the app (`rtmp://h/live?x=1`) belongs to the app part and is
    /// dropped from `app`; a query after the stream name stays part of `stream`.
    pub fn parse(url: &str) -> Result<Self, RtmpError> {
        let (tls, rest) = if let Some(r) = strip_prefix_ci(url, "rtmp://") {
            (false, r)
        } else if let Some(r) = strip_prefix_ci(url, "rtmps://") {
            (true, r)
        } else {
            return Err(RtmpError::InvalidUrl("scheme must be rtmp or rtmps"));
        };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port) = parse_authority(authority, tls)?;
        let (app_part, stream) = match path.split_once('/') {
            Some((app, stream)) if !stream.is_empty() => (app, Some(stream.to_owned())),
            Some((app, _)) => (app, None),
            None => (path, None),
        };
        let app = app_part.split('?').next().unwrap_or_default();
        if app.is_empty() {
            return Err(RtmpError::InvalidUrl("missing application name"));
        }
        Ok(Self {
            tls,
            host,
            port,
            app: app.to_owned(),
            stream,
        })
    }

    /// The `tcUrl` to send in `connect`: `rtmp[s]://host[:port]/app`.
    pub fn tc_url(&self) -> String {
        let scheme = if self.tls { "rtmps" } else { "rtmp" };
        let default = if self.tls {
            DEFAULT_TLS_PORT
        } else {
            DEFAULT_PORT
        };
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default {
            format!("{scheme}://{host}/{}", self.app)
        } else {
            format!("{scheme}://{host}:{}/{}", self.port, self.app)
        }
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn parse_authority(authority: &str, tls: bool) -> Result<(String, u16), RtmpError> {
    // Drop any userinfo; credentials belong in the stream key query, not the URL.
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let default = if tls { DEFAULT_TLS_PORT } else { DEFAULT_PORT };
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or(RtmpError::InvalidUrl("unterminated IPv6 address"))?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p),
            None if after.is_empty() => None,
            None => return Err(RtmpError::InvalidUrl("garbage after IPv6 address")),
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err(RtmpError::InvalidUrl("missing host"));
    }
    let port = match port {
        Some(p) => p
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or(RtmpError::InvalidUrl("invalid port"))?,
        None => default,
    };
    Ok((host.to_owned(), port))
}

/// Splits `name?query` into the name and the raw query (without `?`).
pub fn split_stream_name(stream: &str) -> (&str, Option<&str>) {
    match stream.split_once('?') {
        Some((name, query)) => (name, Some(query)),
        None => (stream, None),
    }
}

/// Looks up `key` in a raw `a=1&b=2` query and percent-decodes its value.
///
/// Returns the first occurrence. `+` decodes to a space. A key without `=` yields `""`.
pub fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (percent_decode(k) == key).then(|| percent_decode(v))
    })
}

/// Percent-decodes a query component (`+` becomes a space, invalid escapes stay literal).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parses_full_url() {
        let u = RtmpUrl::parse("rtmp://example.net:1936/live/cam1?key=abc").expect("parse");
        assert_eq!(
            u,
            RtmpUrl {
                tls: false,
                host: "example.net".into(),
                port: 1936,
                app: "live".into(),
                stream: Some("cam1?key=abc".into()),
            }
        );
        assert_eq!(u.tc_url(), "rtmp://example.net:1936/live");
    }

    #[test]
    fn parses_tc_url_and_defaults() {
        let u = RtmpUrl::parse("rtmp://127.0.0.1/live").expect("parse");
        assert_eq!(u.port, DEFAULT_PORT);
        assert_eq!(u.stream, None);
        assert_eq!(u.tc_url(), "rtmp://127.0.0.1/live");
        let u = RtmpUrl::parse("RTMPS://example.net/app/").expect("parse");
        assert!(u.tls);
        assert_eq!(u.port, DEFAULT_TLS_PORT);
        assert_eq!(u.stream, None);
        let u = RtmpUrl::parse("rtmp://[::1]:1935/live?x=1").expect("parse");
        assert_eq!(u.host, "::1");
        assert_eq!(u.app, "live");
        assert_eq!(u.tc_url(), "rtmp://[::1]/live");
    }

    #[test]
    fn stream_names_with_slashes_stay_whole() {
        let u = RtmpUrl::parse("rtmp://example.net/live/a/b").expect("parse");
        assert_eq!(u.stream.as_deref(), Some("a/b"));
    }

    #[test]
    fn rejects_bad_urls() {
        for bad in [
            "http://example.net/live",
            "rtmp://",
            "rtmp:///live",
            "rtmp://example.net",
            "rtmp://example.net/",
            "rtmp://example.net:0/live",
            "rtmp://example.net:99999/live",
            "rtmp://[::1/live",
        ] {
            assert!(RtmpUrl::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn stream_name_and_query() {
        assert_eq!(
            split_stream_name("cam1?key=a%2Bb&token=t+1"),
            ("cam1", Some("key=a%2Bb&token=t+1"))
        );
        assert_eq!(split_stream_name("cam1"), ("cam1", None));
        let q = "key=a%2Bb&token=t+1&flag";
        assert_eq!(query_param(q, "key").as_deref(), Some("a+b"));
        assert_eq!(query_param(q, "token").as_deref(), Some("t 1"));
        assert_eq!(query_param(q, "flag").as_deref(), Some(""));
        assert_eq!(query_param(q, "missing"), None);
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
    }

    proptest! {
        #[test]
        fn random_input_never_panics(s in "\\PC{0,64}") {
            let _ = RtmpUrl::parse(&s);
            let _ = query_param(&s, "key");
            let _ = percent_decode(&s);
        }
    }
}
