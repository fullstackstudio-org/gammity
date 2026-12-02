//! RTSP 1.0 message framing (RFC 2326): requests out, responses, server requests and
//! interleaved binary frames (`$`, channel, length, data) in.
//!
//! Everything read from the server is hostile until parsed: the head of a message is limited
//! to [`MAX_HEAD_BYTES`] and [`MAX_HEADERS`] lines, a body to [`MAX_BODY_BYTES`], and garbage
//! between messages is skipped (and counted) instead of growing the buffer.

use bytes::{Buf, Bytes, BytesMut};

/// Largest message head (start line plus headers).
pub const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Largest message body (an SDP).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Most header lines in one message.
pub const MAX_HEADERS: usize = 64;
/// Longest reason phrase kept from a status line.
pub const MAX_REASON_BYTES: usize = 128;

/// SAT>IP header that carries the stream id of a session (`com.ses.streamID`).
pub const STREAM_ID_HEADER: &str = "com.ses.streamID";

/// A response from the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// The reason phrase of the status line, cut to [`MAX_REASON_BYTES`] (may be empty).
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Response {
    /// The first header with this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }

    /// Every header with this name, in order.
    pub fn headers<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The SAT>IP `com.ses.streamID` header (the stream id the server assigned to a session).
    pub fn stream_id(&self) -> Option<u32> {
        self.header(STREAM_ID_HEADER)?.trim().parse().ok()
    }

    /// The `CSeq` header as a number.
    pub fn cseq(&self) -> Option<u32> {
        self.header("CSeq")?.trim().parse().ok()
    }
}

/// A request read from the connection: on a client connection one the server sent to us
/// (servers may send `OPTIONS`, `GET_PARAMETER`, `SET_PARAMETER` or `ANNOUNCE`), on a server
/// connection one a client sent (see [`crate::server`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRequest {
    pub method: String,
    pub cseq: Option<String>,
    /// The request URI as sent (at most [`MAX_HEAD_BYTES`]).
    pub uri: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl ServerRequest {
    /// The first header with this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }
}

/// One item read from the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Response(Response),
    Request(ServerRequest),
    /// An interleaved frame: channel and data.
    Frame(u8, Bytes),
}

/// Why the byte stream cannot be parsed any further.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtoError {
    #[error("RTSP message head larger than {MAX_HEAD_BYTES} bytes")]
    HeadTooLarge,
    #[error("RTSP message body larger than {MAX_BODY_BYTES} bytes")]
    BodyTooLarge,
    #[error("more than {MAX_HEADERS} RTSP header lines")]
    TooManyHeaders,
    #[error("malformed RTSP message: {0}")]
    Malformed(&'static str),
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Incremental parser over the bytes read from the connection.
#[derive(Debug, Default)]
pub struct Reader {
    buf: BytesMut,
    /// Bytes skipped because they were neither a message nor a frame.
    skipped: u64,
}

impl Reader {
    /// Appends bytes read from the connection.
    pub fn extend(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// The buffer to read into directly (at least `min` bytes of spare room).
    pub fn buffer(&mut self, min: usize) -> &mut BytesMut {
        self.buf.reserve(min);
        &mut self.buf
    }

    /// Garbage bytes skipped so far.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The next complete item, `Ok(None)` when more bytes are needed.
    pub fn next_item(&mut self) -> Result<Option<Item>, ProtoError> {
        loop {
            let Some(&first) = self.buf.first() else {
                return Ok(None);
            };
            if first == b'$' {
                if self.buf.len() < 4 {
                    return Ok(None);
                }
                let channel = self.buf[1];
                let len = usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]]));
                if self.buf.len() < 4 + len {
                    return Ok(None);
                }
                self.buf.advance(4);
                let data = self.buf.split_to(len).freeze();
                return Ok(Some(Item::Frame(channel, data)));
            }
            if first.is_ascii_uppercase() {
                return self.message();
            }
            // Not the start of a message or a frame (a lost frame boundary, CRLF keepalives):
            // skip to the next candidate.
            let next = self.buf[1..]
                .iter()
                .position(|&b| b == b'$' || b.is_ascii_uppercase())
                .map_or(self.buf.len(), |p| p + 1);
            self.skipped += next as u64;
            self.buf.advance(next);
        }
    }

    fn message(&mut self) -> Result<Option<Item>, ProtoError> {
        let window = &self.buf[..self.buf.len().min(MAX_HEAD_BYTES + 4)];
        let Some(head_end) = find_head_end(window) else {
            if self.buf.len() > MAX_HEAD_BYTES {
                return Err(ProtoError::HeadTooLarge);
            }
            return Ok(None);
        };
        let (head_len, sep_len) = head_end;
        let head = String::from_utf8_lossy(&self.buf[..head_len]).into_owned();
        let mut lines = head.split('\n').map(|l| l.trim_end_matches('\r'));
        let start = lines.next().unwrap_or("");
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if headers.len() >= MAX_HEADERS {
                return Err(ProtoError::TooManyHeaders);
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
        let body_len = match header(&headers, "Content-Length") {
            Some(v) => v
                .trim()
                .parse::<usize>()
                .map_err(|_| ProtoError::Malformed("Content-Length"))?,
            None => 0,
        };
        if body_len > MAX_BODY_BYTES {
            return Err(ProtoError::BodyTooLarge);
        }
        let total = head_len + sep_len + body_len;
        if self.buf.len() < total {
            return Ok(None);
        }
        self.buf.advance(head_len + sep_len);
        let body = self.buf.split_to(body_len).freeze();

        if let Some(rest) = start.strip_prefix("RTSP/") {
            let mut parts = rest.split_whitespace();
            let _version = parts.next();
            let status = parts
                .next()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|s| (100..=999).contains(s))
                .ok_or(ProtoError::Malformed("status line"))?;
            let reason = reason_phrase(rest);
            return Ok(Some(Item::Response(Response {
                status,
                reason,
                headers,
                body,
            })));
        }
        let mut parts = start.split_whitespace();
        let method = parts.next().unwrap_or("");
        let uri = parts.next().unwrap_or("");
        let is_request = parts.next().is_some_and(|v| v.starts_with("RTSP/"))
            && !method.is_empty()
            && method.len() <= 32
            && method.bytes().all(|b| b.is_ascii_uppercase() || b == b'_');
        if !is_request {
            return Err(ProtoError::Malformed("start line"));
        }
        Ok(Some(Item::Request(ServerRequest {
            method: method.to_owned(),
            cseq: header(&headers, "CSeq").map(str::to_owned),
            uri: uri.to_owned(),
            headers,
            body,
        })))
    }
}

/// The reason phrase of a status line without its `RTSP/` prefix (`1.0 404 Not Found`):
/// printable text only, at most [`MAX_REASON_BYTES`] bytes.
fn reason_phrase(rest: &str) -> String {
    let mut words = rest.trim_start().splitn(3, char::is_whitespace);
    let (_version, _status) = (words.next(), words.next());
    let text: String = words
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let mut end = text.len().min(MAX_REASON_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Position and length of the blank line that ends a message head (`\r\n\r\n` or `\n\n`).
fn find_head_end(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == b'\n' {
            if buf.get(i + 1) == Some(&b'\n') {
                return Some((i + 1, 1));
            }
            if buf.get(i + 1) == Some(&b'\r') && buf.get(i + 2) == Some(&b'\n') {
                return Some((i + 1, 2));
            }
        }
        i += 1;
    }
    None
}

/// Builds a request. Header values must not hold line breaks: callers pass only values that
/// were checked (or built) by gammity, and [`Request::header`] drops anything else.
#[derive(Debug)]
pub struct Request {
    text: String,
}

impl Request {
    pub fn new(method: &str, uri: &str, cseq: u32) -> Self {
        let mut text = String::with_capacity(256);
        text.push_str(method);
        text.push(' ');
        text.push_str(&sanitize(uri));
        text.push_str(" RTSP/1.0\r\nCSeq: ");
        text.push_str(&cseq.to_string());
        text.push_str("\r\n");
        Self { text }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        if value.chars().any(|c| c == '\r' || c == '\n') {
            return self;
        }
        self.text.push_str(name);
        self.text.push_str(": ");
        self.text.push_str(value);
        self.text.push_str("\r\n");
        self
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.text.push_str("\r\n");
        self.text.into_bytes()
    }
}

/// A reply to a server request: `200 OK` for the keepalive-style methods, `501` otherwise.
pub fn reply_to(request: &ServerRequest) -> Vec<u8> {
    let status = match request.method.as_str() {
        "OPTIONS" | "GET_PARAMETER" | "SET_PARAMETER" => "200 OK",
        _ => "501 Not Implemented",
    };
    let mut text = format!("RTSP/1.0 {status}\r\n");
    if let Some(cseq) = request.cseq.as_deref().filter(|c| c.len() <= 16) {
        let cseq = sanitize(cseq);
        text.push_str(&format!("CSeq: {cseq}\r\n"));
    }
    text.push_str("\r\n");
    text.into_bytes()
}

/// Drops control characters and spaces (a URI must not break the start line).
fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && *c != ' ').collect()
}

/// The `Session` header: id and timeout in seconds (default 60).
pub fn parse_session(value: &str) -> Option<(String, u32)> {
    let mut parts = value.split(';');
    let id = parts.next()?.trim();
    if id.is_empty() || id.len() > 256 || id.chars().any(|c| c.is_control()) {
        return None;
    }
    let mut timeout = 60;
    for p in parts {
        if let Some(t) = p.trim().strip_prefix("timeout=")
            && let Ok(t) = t.trim().parse::<u32>()
        {
            timeout = t.clamp(5, 3600);
        }
    }
    Some((id.to_owned(), timeout))
}

/// How often to send a keepalive for a session with this timeout (in seconds): half the
/// timeout, never below one second.
pub fn keepalive_interval(timeout_s: u32) -> std::time::Duration {
    std::time::Duration::from_secs(u64::from((timeout_s / 2).max(1)))
}

/// An `OPTIONS` request that keeps a session alive (`Session` header set when `session` is
/// given). `uri` is the session's control URL, or `*`.
pub fn options_keepalive(uri: &str, cseq: u32, session: Option<&str>) -> Vec<u8> {
    let mut req = Request::new("OPTIONS", uri, cseq);
    if let Some(id) = session {
        req = req.header("Session", id);
    }
    req.finish()
}

/// What a `Transport` response header says.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Transport {
    pub interleaved: Option<(u8, u8)>,
    pub server_port: Option<(u16, u16)>,
    pub ssrc: Option<u32>,
}

/// Parses the first transport spec of a `Transport` header.
pub fn parse_transport(value: &str) -> Transport {
    let mut t = Transport::default();
    let spec = value.split(',').next().unwrap_or("");
    for p in spec.split(';') {
        let p = p.trim();
        if let Some(v) = p.strip_prefix("interleaved=") {
            t.interleaved =
                pair(v).and_then(|(a, b)| Some((u8::try_from(a).ok()?, u8::try_from(b).ok()?)));
        } else if let Some(v) = p.strip_prefix("server_port=") {
            t.server_port =
                pair(v).and_then(|(a, b)| Some((u16::try_from(a).ok()?, u16::try_from(b).ok()?)));
        } else if let Some(v) = p.strip_prefix("ssrc=") {
            t.ssrc = u32::from_str_radix(v.trim(), 16).ok();
        }
    }
    t
}

/// `a-b` or `a` (then `b = a + 1`).
fn pair(v: &str) -> Option<(u32, u32)> {
    match v.split_once('-') {
        Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
        None => {
            let a: u32 = v.trim().parse().ok()?;
            Some((a, a + 1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(data: &[u8]) -> (Vec<Item>, Result<(), ProtoError>) {
        let mut r = Reader::default();
        r.extend(data);
        let mut items = Vec::new();
        loop {
            match r.next_item() {
                Ok(Some(i)) => items.push(i),
                Ok(None) => return (items, Ok(())),
                Err(e) => return (items, Err(e)),
            }
        }
    }

    #[test]
    fn responses_frames_and_requests() {
        let mut data = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Length: 3\r\nContent-Type: application/sdp\r\n\r\nv=0".to_vec();
        data.extend_from_slice(&[b'$', 0, 0, 2, 0xAB, 0xCD]);
        data.extend_from_slice(b"\r\n"); // stray CRLF between items
        data.extend_from_slice(b"GET_PARAMETER rtsp://x/ RTSP/1.0\nCSeq: 9\n\n");
        let (items, end) = read_all(&data);
        assert_eq!(end, Ok(()));
        assert_eq!(items.len(), 3, "{items:?}");
        let Item::Response(r) = &items[0] else {
            panic!("{items:?}")
        };
        assert_eq!(
            (r.status, r.cseq(), &r.body[..]),
            (200, Some(2), &b"v=0"[..])
        );
        assert_eq!(r.header("content-type"), Some("application/sdp"));
        assert_eq!(items[1], Item::Frame(0, Bytes::from_static(&[0xAB, 0xCD])));
        let Item::Request(q) = &items[2] else {
            panic!()
        };
        assert_eq!(q.method, "GET_PARAMETER");
        assert_eq!(reply_to(q), b"RTSP/1.0 200 OK\r\nCSeq: 9\r\n\r\n".to_vec());
    }

    #[test]
    fn partial_input_waits() {
        let msg = b"RTSP/1.0 401 Unauthorized\r\nCSeq: 1\r\n\r\n";
        let mut r = Reader::default();
        for (i, b) in msg.iter().enumerate() {
            r.extend(&[*b]);
            let item = r.next_item().unwrap();
            assert_eq!(item.is_some(), i == msg.len() - 1, "byte {i}");
        }
        let mut r = Reader::default();
        r.extend(&[b'$', 1, 0x10]);
        assert_eq!(r.next_item(), Ok(None));
    }

    #[test]
    fn hostile_input_is_bounded() {
        let mut big = b"RTSP/1.0 200 OK\r\n".to_vec();
        big.extend(std::iter::repeat_n(b'a', MAX_HEAD_BYTES + 10));
        assert_eq!(read_all(&big).1, Err(ProtoError::HeadTooLarge));

        let body = format!(
            "RTSP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        assert_eq!(read_all(body.as_bytes()).1, Err(ProtoError::BodyTooLarge));

        let mut many = b"RTSP/1.0 200 OK\r\n".to_vec();
        for i in 0..=MAX_HEADERS {
            many.extend_from_slice(format!("X-{i}: y\r\n").as_bytes());
        }
        many.extend_from_slice(b"\r\n");
        assert_eq!(read_all(&many).1, Err(ProtoError::TooManyHeaders));

        assert!(read_all(b"RTSP/1.0 abc\r\n\r\n").1.is_err());
        assert!(
            read_all(b"RTSP/1.0 200 OK\r\nContent-Length: -1\r\n\r\n")
                .1
                .is_err()
        );
        assert!(read_all(b"HELLO\r\n\r\n").1.is_err());

        // Binary garbage is skipped up to the next frame.
        let mut r = Reader::default();
        r.extend(&[0x00, 0xFF, 0x10, b'$', 2, 0, 1, 7]);
        assert_eq!(
            r.next_item(),
            Ok(Some(Item::Frame(2, Bytes::from_static(&[7]))))
        );
        assert_eq!(r.skipped(), 3);
    }

    #[test]
    fn request_text_and_header_injection() {
        let r = Request::new("DESCRIBE", "rtsp://h/a b\r\n", 3)
            .header("Accept", "application/sdp")
            .header("User-Agent", "evil\r\nX: y")
            .finish();
        assert_eq!(
            String::from_utf8(r).unwrap(),
            "DESCRIBE rtsp://h/ab RTSP/1.0\r\nCSeq: 3\r\nAccept: application/sdp\r\n\r\n"
        );
    }

    #[test]
    fn session_and_transport_headers() {
        assert_eq!(
            parse_session("12345678;timeout=30"),
            Some(("12345678".into(), 30))
        );
        assert_eq!(parse_session("abc"), Some(("abc".into(), 60)));
        assert_eq!(parse_session("abc; timeout=1"), Some(("abc".into(), 5)));
        assert_eq!(parse_session(""), None);
        let t = parse_transport("RTP/AVP/TCP;unicast;interleaved=2-3;ssrc=1A2B3C4D;mode=\"PLAY\"");
        assert_eq!(t.interleaved, Some((2, 3)));
        assert_eq!(t.ssrc, Some(0x1A2B_3C4D));
        let t = parse_transport("RTP/AVP;unicast;client_port=5000-5001;server_port=6970-6971");
        assert_eq!(t.server_port, Some((6970, 6971)));
        assert_eq!(
            parse_transport("RTP/AVP;interleaved=999-1000").interleaved,
            None
        );
    }

    #[test]
    fn the_reason_phrase_is_kept_and_bounded() {
        let mut r = Reader::default();
        r.extend(b"RTSP/1.0 503 Service Unavailable\r\nCSeq: 2\r\n\r\n");
        let Ok(Some(Item::Response(resp))) = r.next_item() else {
            panic!("expected a response");
        };
        assert_eq!(
            (resp.status, resp.reason.as_str()),
            (503, "Service Unavailable")
        );
        let long = "x".repeat(500);
        r.extend(format!("RTSP/1.0 404 {long}\r\n\r\n").as_bytes());
        let Ok(Some(Item::Response(resp))) = r.next_item() else {
            panic!("expected a response");
        };
        assert_eq!(resp.reason.len(), MAX_REASON_BYTES);
        r.extend(b"RTSP/1.0 200\r\n\r\n");
        let Ok(Some(Item::Response(resp))) = r.next_item() else {
            panic!("expected a response");
        };
        assert_eq!(resp.reason, "");
    }

    #[test]
    fn stream_id_header() {
        let mut r = Reader::default();
        r.extend(b"RTSP/1.0 200 OK\r\nCSeq: 2\r\ncom.ses.streamID: 7\r\n\r\n");
        let Ok(Some(Item::Response(resp))) = r.next_item() else {
            panic!("expected a response");
        };
        assert_eq!(resp.stream_id(), Some(7));
        let bad = Response {
            status: 200,
            reason: String::new(),
            headers: vec![(STREAM_ID_HEADER.to_owned(), "x".to_owned())],
            body: Bytes::new(),
        };
        assert_eq!(bad.stream_id(), None);
    }

    #[test]
    fn keepalive_helpers() {
        assert_eq!(keepalive_interval(60), std::time::Duration::from_secs(30));
        assert_eq!(keepalive_interval(1), std::time::Duration::from_secs(1));
        assert_eq!(keepalive_interval(0), std::time::Duration::from_secs(1));
        assert_eq!(
            options_keepalive("rtsp://h/stream=1", 5, Some("ABC123")),
            b"OPTIONS rtsp://h/stream=1 RTSP/1.0\r\nCSeq: 5\r\nSession: ABC123\r\n\r\n"
        );
        assert_eq!(
            options_keepalive("*", 1, None),
            b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"
        );
    }

    #[test]
    fn interleaved_frames_split_across_reads() {
        let mut r = Reader::default();
        r.extend(&[b'$', 2, 0, 3, 1]);
        assert_eq!(r.next_item(), Ok(None));
        r.extend(&[2, 3, b'$', 0, 0, 1, 9]);
        assert_eq!(
            r.next_item(),
            Ok(Some(Item::Frame(2, Bytes::from_static(&[1, 2, 3]))))
        );
        assert_eq!(
            r.next_item(),
            Ok(Some(Item::Frame(0, Bytes::from_static(&[9]))))
        );
    }
}
