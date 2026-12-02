//! Server-side helpers: what an RTSP server needs on top of the shared framing of
//! [`crate::proto`] (whose [`crate::proto::Reader`] also reads the requests of clients).
//!
//! - [`Reply`] builds a response (status line, `CSeq`, headers, body); header values with
//!   line breaks are dropped, so nothing a client sent can inject a header.
//! - [`parse_client_transport`] reads the `Transport` header of a `SETUP`.
//! - [`RequestTarget::parse`] splits a request URI into the path name, the track control
//!   (`trackID=N`) and the query.
//! - [`basic_credentials`] decodes `Authorization: Basic`.
//!
//! Everything here is bounded and returns `None` (or skips a part) on input it does not
//! understand; nothing panics on arbitrary text.

use crate::auth::{Credentials, base64_decode};

/// Most transport specs looked at in one `Transport` header.
pub const MAX_TRANSPORT_SPECS: usize = 8;
/// Longest user name or password taken from `Authorization: Basic`.
pub const MAX_CREDENTIAL_BYTES: usize = 256;
/// Longest request URI looked at.
pub const MAX_URI_BYTES: usize = 2048;

/// Builds a response.
#[derive(Debug)]
pub struct Reply {
    text: String,
    body: Vec<u8>,
}

impl Reply {
    /// `RTSP/1.0 <status> <reason>` with the `CSeq` of the request (when it is a short number).
    pub fn new(status: u16, cseq: Option<&str>) -> Self {
        let mut text = format!("RTSP/1.0 {status} {}\r\n", reason(status));
        if let Some(cseq) = cseq
            .map(str::trim)
            .filter(|c| !c.is_empty() && c.len() <= 16 && c.bytes().all(|b| b.is_ascii_digit()))
        {
            text.push_str("CSeq: ");
            text.push_str(cseq);
            text.push_str("\r\n");
        }
        Self {
            text,
            body: Vec::new(),
        }
    }

    /// Adds a header; a value with a line break is dropped.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        if value.chars().any(|c| c == '\r' || c == '\n') || name.contains(['\r', '\n', ':']) {
            return self;
        }
        self.text.push_str(name);
        self.text.push_str(": ");
        self.text.push_str(value);
        self.text.push_str("\r\n");
        self
    }

    /// Sets the body and its `Content-Type`.
    #[must_use]
    pub fn body(mut self, content_type: &str, body: Vec<u8>) -> Self {
        self = self.header("Content-Type", content_type);
        self.body = body;
        self
    }

    /// The bytes to send.
    pub fn finish(mut self) -> Vec<u8> {
        if !self.body.is_empty() {
            self.text
                .push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        self.text.push_str("\r\n");
        let mut out = self.text.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

/// The reason phrase of the status codes a server sends.
pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Request Entity Too Large",
        414 => "Request-URI Too Long",
        429 => "Too Many Requests",
        453 => "Not Enough Bandwidth",
        454 => "Session Not Found",
        455 => "Method Not Valid in This State",
        459 => "Aggregate Operation Not Allowed",
        461 => "Unsupported Transport",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "RTSP Version Not Supported",
        _ => "Error",
    }
}

/// The lower transport a client asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lower {
    /// RTP over UDP (`RTP/AVP` or `RTP/AVP/UDP`).
    Udp,
    /// RTP interleaved in the RTSP connection (`RTP/AVP/TCP`).
    Tcp,
}

/// One transport spec of a client's `Transport` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportRequest {
    pub lower: Lower,
    /// `multicast` was asked (`unicast` is the default).
    pub multicast: bool,
    /// `client_port=a-b` (UDP).
    pub client_port: Option<(u16, u16)>,
    /// `interleaved=a-b` (TCP).
    pub interleaved: Option<(u8, u8)>,
    /// `mode=record` (or anything else than play) was asked.
    pub record: bool,
}

/// The transport specs of a `Transport` header (comma separated, in order of preference). A
/// spec with another profile than `RTP/AVP` is left out.
pub fn parse_client_transport(value: &str) -> Vec<TransportRequest> {
    value
        .split(',')
        .take(MAX_TRANSPORT_SPECS)
        .filter_map(|spec| {
            let mut parts = spec.split(';').map(str::trim);
            let lower = match parts.next()?.to_ascii_uppercase().as_str() {
                "RTP/AVP" | "RTP/AVP/UDP" => Lower::Udp,
                "RTP/AVP/TCP" => Lower::Tcp,
                _ => return None,
            };
            let mut t = TransportRequest {
                lower,
                multicast: false,
                client_port: None,
                interleaved: None,
                record: false,
            };
            for p in parts {
                let (key, val) = p.split_once('=').unwrap_or((p, ""));
                match key.to_ascii_lowercase().as_str() {
                    "multicast" => t.multicast = true,
                    "unicast" => t.multicast = false,
                    "client_port" => {
                        t.client_port = pair(val).and_then(|(a, b)| {
                            Some((u16::try_from(a).ok()?, u16::try_from(b).ok()?))
                        });
                    }
                    "interleaved" => {
                        t.interleaved = pair(val).and_then(|(a, b)| {
                            Some((u8::try_from(a).ok()?, u8::try_from(b).ok()?))
                        });
                    }
                    "mode" => {
                        let mode = val.trim_matches('"');
                        t.record = !mode.eq_ignore_ascii_case("play");
                    }
                    _ => {}
                }
            }
            Some(t)
        })
        .collect()
}

/// `a-b` or `a` (then `b = a + 1`).
fn pair(v: &str) -> Option<(u32, u32)> {
    let v = v.trim();
    if v.len() > 16 {
        return None;
    }
    match v.split_once('-') {
        Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
        None => {
            let a: u32 = v.parse().ok()?;
            Some((a, a.checked_add(1)?))
        }
    }
}

/// What a request URI names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestTarget {
    /// The path without the track control, `/` and the query: `live/tv` for
    /// `rtsp://host/live/tv/trackID=1?token=x`. Empty for `*` and `rtsp://host/`.
    pub path: String,
    /// The track of a `trackID=N` (or `track=N`, `streamid=N`) last segment.
    pub track: Option<u32>,
    /// The query after `?`, raw (not decoded).
    pub query: String,
}

impl RequestTarget {
    /// Parses `rtsp://host[:port]/path[?query]`, `rtsps://...`, a bare `/path` or `*`. `None`
    /// for anything else or a URI longer than [`MAX_URI_BYTES`].
    pub fn parse(uri: &str) -> Option<Self> {
        if uri.len() > MAX_URI_BYTES || uri.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return None;
        }
        if uri == "*" {
            return Some(Self {
                path: String::new(),
                track: None,
                query: String::new(),
            });
        }
        let rest = ["rtsp://", "rtsps://"]
            .iter()
            .find_map(|scheme| {
                uri.get(..scheme.len())
                    .filter(|head| head.eq_ignore_ascii_case(scheme))
                    .map(|_| &uri[scheme.len()..])
            })
            .map(|after| after.find('/').map_or("", |i| &after[i..]));
        let rest = match rest {
            Some(rest) => rest,
            None if uri.starts_with('/') => uri,
            None => return None,
        };
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let track = segments.last().and_then(|last| {
            let (key, n) = last.split_once('=')?;
            if ["trackid", "track", "streamid"]
                .iter()
                .any(|k| key.eq_ignore_ascii_case(k))
            {
                n.parse::<u32>().ok()
            } else {
                None
            }
        });
        if track.is_some() {
            segments.pop();
        }
        Some(Self {
            path: segments.join("/"),
            track,
            query: query.to_owned(),
        })
    }
}

/// The user name and password of an `Authorization: Basic` header (`None` for other schemes
/// and for values that do not decode).
pub fn basic_credentials(value: &str) -> Option<Credentials> {
    let (scheme, rest) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") || rest.len() > 4 * MAX_CREDENTIAL_BYTES {
        return None;
    }
    let raw = base64_decode(rest.trim())?;
    let text = String::from_utf8(raw).ok()?;
    let (user, password) = text.split_once(':')?;
    if user.is_empty()
        || user.len() > MAX_CREDENTIAL_BYTES
        || password.len() > MAX_CREDENTIAL_BYTES
        || text.chars().any(char::is_control)
    {
        return None;
    }
    Some(Credentials {
        user: user.to_owned(),
        password: password.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::base64_encode;
    use crate::proto::{Item, Reader};

    #[test]
    fn replies_carry_cseq_headers_and_body() {
        let r = Reply::new(200, Some("3"))
            .header("Public", "OPTIONS, DESCRIBE")
            .header("X-Evil", "a\r\nInjected: yes")
            .body("application/sdp", b"v=0\r\n".to_vec())
            .finish();
        assert_eq!(
            String::from_utf8(r).unwrap(),
            "RTSP/1.0 200 OK\r\nCSeq: 3\r\nPublic: OPTIONS, DESCRIBE\r\n\
             Content-Type: application/sdp\r\nContent-Length: 5\r\n\r\nv=0\r\n"
        );
        // A CSeq that is not a short number is left out.
        let r = Reply::new(454, Some("1\r\nX: y")).finish();
        assert_eq!(r, b"RTSP/1.0 454 Session Not Found\r\n\r\n");
        let r = Reply::new(200, Some(&"9".repeat(17))).finish();
        assert!(!String::from_utf8(r).unwrap().contains("CSeq"));
    }

    #[test]
    fn the_reader_gives_a_servers_view_of_requests() {
        let mut r = Reader::default();
        r.extend(
            b"SETUP rtsp://h:8554/tv/trackID=1?token=a RTSP/1.0\r\nCSeq: 4\r\n\
              Transport: RTP/AVP/TCP;unicast;interleaved=2-3\r\nUser-Agent: test\r\n\r\n",
        );
        let Ok(Some(Item::Request(q))) = r.next_item() else {
            panic!("expected a request")
        };
        assert_eq!(q.method, "SETUP");
        assert_eq!(q.uri, "rtsp://h:8554/tv/trackID=1?token=a");
        assert_eq!(q.header("user-agent"), Some("test"));
        let t = RequestTarget::parse(&q.uri).unwrap();
        assert_eq!(
            (t.path.as_str(), t.track, t.query.as_str()),
            ("tv", Some(1), "token=a")
        );
    }

    #[test]
    fn request_targets() {
        let t = |u: &str| RequestTarget::parse(u).map(|t| (t.path, t.track, t.query));
        assert_eq!(t("*"), Some((String::new(), None, String::new())));
        assert_eq!(
            t("rtsp://127.0.0.1:8554/x"),
            Some(("x".into(), None, String::new()))
        );
        assert_eq!(
            t("RTSPS://[::1]:322/a/b/?q=1"),
            Some(("a/b".into(), None, "q=1".into()))
        );
        assert_eq!(
            t("rtsp://h/x/streamid=0"),
            Some(("x".into(), Some(0), String::new()))
        );
        assert_eq!(t("rtsp://h"), Some((String::new(), None, String::new())));
        assert_eq!(
            t("/x/trackID=3"),
            Some(("x".into(), Some(3), String::new()))
        );
        assert_eq!(
            t("rtsp://h/x/trackID=no"),
            Some(("x/trackID=no".into(), None, String::new()))
        );
        assert_eq!(t("http://h/x"), None);
        assert_eq!(t("rtsp://h/a b"), None);
        assert_eq!(t(&format!("rtsp://h/{}", "a".repeat(MAX_URI_BYTES))), None);
    }

    #[test]
    fn client_transports() {
        let specs = parse_client_transport(
            "RTP/AVP/TCP;unicast;interleaved=0-1, RTP/AVP;unicast;client_port=5000-5001;mode=\"PLAY\", RAW/RAW/UDP;unicast",
        );
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].lower, Lower::Tcp);
        assert_eq!(specs[0].interleaved, Some((0, 1)));
        assert_eq!(specs[1].lower, Lower::Udp);
        assert_eq!(specs[1].client_port, Some((5000, 5001)));
        assert!(!specs[1].record && !specs[1].multicast);
        let m = parse_client_transport("RTP/AVP;multicast;mode=record");
        assert!(m[0].multicast && m[0].record);
        assert_eq!(
            parse_client_transport("RTP/AVP;client_port=70000-70001")[0].client_port,
            None
        );
        assert_eq!(
            parse_client_transport("RTP/AVP;client_port=65535")[0].client_port,
            None
        );
        assert_eq!(
            parse_client_transport("RTP/AVP/TCP;interleaved=4")[0].interleaved,
            Some((4, 5))
        );
        let many = vec!["RTP/AVP"; 50].join(",");
        assert_eq!(parse_client_transport(&many).len(), MAX_TRANSPORT_SPECS);
    }

    #[test]
    fn basic_authorization() {
        let header = format!("Basic {}", base64_encode(b"ann:se:cret"));
        let c = basic_credentials(&header).unwrap();
        assert_eq!((c.user.as_str(), c.password.as_str()), ("ann", "se:cret"));
        assert!(basic_credentials("Digest username=\"ann\"").is_none());
        assert!(basic_credentials("Basic !!!").is_none());
        assert!(basic_credentials(&format!("Basic {}", base64_encode(b"nocolon"))).is_none());
        assert!(basic_credentials(&format!("Basic {}", base64_encode(b":pw"))).is_none());
        assert!(basic_credentials(&format!("Basic {}", base64_encode(b"a\nb:c"))).is_none());
    }

    mod prop {
        use super::super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn arbitrary_text_never_panics(s in ".{0,300}") {
                let _ = parse_client_transport(&s);
                let _ = RequestTarget::parse(&s);
                let _ = basic_credentials(&s);
                let _ = Reply::new(200, Some(&s)).header("X", &s).finish();
            }

            #[test]
            fn arbitrary_bytes_never_panic_the_reader(bytes in prop::collection::vec(any::<u8>(), 0..2048)) {
                let mut r = crate::proto::Reader::default();
                r.extend(&bytes);
                for _ in 0..64 {
                    match r.next_item() {
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
    }
}
