//! HTTP responses for XMLTV exports, shared by the public route (`/epg/{id}.xml`, see the
//! play router) and the API route (`GET /api/v1/epg/exports/{id}.xml`).
//!
//! `{id}.xml.gz` is the stored gzip document as it is; `{id}.xml` is that document
//! decompressed while it is sent (never held in memory as a whole). Both carry an `ETag`
//! (the digest of the uncompressed document, with `-gz` for the compressed form) and a
//! `Last-Modified` (when the content last changed), and answer `If-None-Match` and
//! `If-Modified-Since` with `304 Not Modified`.

use std::io::Read;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_epg::{Rendered, format_http_date, parse_http_date};
use tokio::sync::mpsc;

/// Size of the pieces the plain document is sent in.
const CHUNK: usize = 64 * 1024;

/// Which form of the document a client asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// `{id}.xml`.
    Plain,
    /// `{id}.xml.gz`.
    Gzip,
}

/// Splits `{id}.xml` or `{id}.xml.gz` into the export id and the form. `None` for anything
/// else.
pub(crate) fn parse_file(file: &str) -> Option<(&str, Form)> {
    let (id, form) = match file.strip_suffix(".xml.gz") {
        Some(id) => (id, Form::Gzip),
        None => (file.strip_suffix(".xml")?, Form::Plain),
    };
    (!id.is_empty() && !id.contains('/')).then_some((id, form))
}

fn etag(doc: &Rendered, form: Form) -> String {
    match form {
        Form::Plain => format!("\"{}\"", doc.etag),
        Form::Gzip => format!("\"{}-gz\"", doc.etag),
    }
}

/// Whether the request's validators say the client already has this document.
fn not_modified(headers: &HeaderMap, etag: &str, modified: i64) -> bool {
    if let Some(value) = headers.get(header::IF_NONE_MATCH) {
        let Ok(value) = value.to_str() else {
            return false;
        };
        return value.split(',').map(str::trim).any(|candidate| {
            candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
        });
    }
    headers
        .get(header::IF_MODIFIED_SINCE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_http_date)
        .is_some_and(|since| modified <= since)
}

/// The plain document as a body, decompressed on the blocking pool piece by piece.
fn plain_body(doc: &Rendered) -> Body {
    let mut reader = doc.plain_reader();
    let (tx, mut rx) = mpsc::channel::<std::io::Result<Bytes>>(4);
    tokio::task::spawn_blocking(move || {
        loop {
            let mut buf = vec![0u8; CHUNK];
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    buf.truncate(n);
                    // The client went away: stop decompressing.
                    if tx.blocking_send(Ok(Bytes::from(buf))).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    Body::from_stream(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)))
}

/// The response for `doc` in `form`, honouring the conditional headers of the request.
/// With `head` the body is left out.
pub(crate) fn response(doc: &Rendered, form: Form, headers: &HeaderMap, head: bool) -> Response {
    let tag = etag(doc, form);
    let mut response = if not_modified(headers, &tag, doc.modified) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let (content_type, length, body) = match form {
            Form::Plain => (
                "application/xml; charset=utf-8",
                doc.plain_len,
                if head { Body::empty() } else { plain_body(doc) },
            ),
            Form::Gzip => (
                "application/gzip",
                doc.gz.len() as u64,
                if head {
                    Body::empty()
                } else {
                    Body::from(doc.gz.clone())
                },
            ),
        };
        let mut r = Response::new(body);
        let h = r.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        r
    };
    let h = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&tag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format_http_date(doc.modified)) {
        h.insert(header::LAST_MODIFIED, v);
    }
    // Clients may keep it but must ask again each time (a 304 is cheap).
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(parse_file("guide.xml"), Some(("guide", Form::Plain)));
        assert_eq!(parse_file("guide.xml.gz"), Some(("guide", Form::Gzip)));
        assert_eq!(parse_file("guide.txt"), None);
        assert_eq!(parse_file(".xml"), None);
        assert_eq!(parse_file("a/b.xml"), None);
    }

    #[test]
    fn validators() {
        let mut h = HeaderMap::new();
        assert!(!not_modified(&h, "\"abc\"", 100));
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"x\", W/\"abc\""),
        );
        assert!(not_modified(&h, "\"abc\"", 100));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"other\""));
        assert!(!not_modified(&h, "\"abc\"", 100));
        // If-None-Match takes precedence over If-Modified-Since.
        h.insert(
            header::IF_MODIFIED_SINCE,
            HeaderValue::from_str(&format_http_date(200)).unwrap(),
        );
        assert!(!not_modified(&h, "\"abc\"", 100));
        h.remove(header::IF_NONE_MATCH);
        assert!(not_modified(&h, "\"abc\"", 100));
        assert!(!not_modified(&h, "\"abc\"", 300));
    }
}
