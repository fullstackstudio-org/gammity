//! The HTTP side of preview pictures, shared by the play route (`/preview/{id}.jpg`) and the
//! API route (`/api/v1/streams/{id}/preview.jpg`): headers, conditional requests and the
//! error codes of [`PreviewReply`].

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_output::{PreviewImage, PreviewReply};

/// `Cache-Control` of a picture: it changes every few seconds at most; clients revalidate
/// with the `ETag`.
const IMAGE_CACHE: &str = "private, max-age=2";
/// Set to `1` when the picture is older than the cache lifetime because a fresh one could
/// not be made in time.
pub(crate) const STALE_HEADER: &str = "x-preview-stale";
/// When the picture was made, Unix milliseconds.
pub(crate) const TIME_HEADER: &str = "x-preview-time-ms";

/// Why a request did not get a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewFailure {
    pub status: StatusCode,
    /// Machine-readable code (`preview_disabled`, `preview_unavailable`, ...).
    pub code: &'static str,
    pub message: String,
    /// Seconds after which a retry makes sense.
    pub retry_after: Option<u32>,
}

/// The failure a reply stands for, or `None` for a picture.
pub(crate) fn failure(reply: &PreviewReply) -> Option<PreviewFailure> {
    let (status, code, message, retry_after) = match reply {
        PreviewReply::Image { .. } => return None,
        PreviewReply::Disabled => (
            StatusCode::NOT_FOUND,
            "preview_disabled",
            "the preview of this stream is disabled".to_owned(),
            None,
        ),
        PreviewReply::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_unavailable",
            "previews need ffmpeg, which was not found on this machine".to_owned(),
            None,
        ),
        PreviewReply::Pending => (
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_pending",
            "the first picture is not ready yet".to_owned(),
            Some(5),
        ),
        PreviewReply::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "preview_timeout",
            "no picture could be made in time".to_owned(),
            Some(5),
        ),
        PreviewReply::Failed(why) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_failed",
            why.clone(),
            Some(5),
        ),
        PreviewReply::Unreachable(why) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_unavailable",
            why.clone(),
            Some(5),
        ),
    };
    Some(PreviewFailure {
        status,
        code,
        message,
        retry_after,
    })
}

/// The `If-None-Match` header value, when it is valid text.
pub(crate) fn if_none_match(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
}

/// The response for a picture: `304` when the client has it already, else the JPEG.
pub(crate) fn image_response(
    image: &PreviewImage,
    stale: bool,
    if_none_match: Option<&str>,
    head: bool,
) -> Response {
    let not_modified = !stale && if_none_match.is_some_and(|v| image.matches(v));
    let body = if not_modified || head {
        Body::empty()
    } else {
        Body::from(image.bytes.clone())
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    if let Ok(etag) = HeaderValue::from_str(&image.etag) {
        h.insert(header::ETAG, etag);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(IMAGE_CACHE));
    if not_modified {
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        return r;
    }
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(image.bytes.len()));
    h.insert(
        HeaderName::from_static(TIME_HEADER),
        HeaderValue::from(image.time_ms),
    );
    if stale {
        h.insert(
            HeaderName::from_static(STALE_HEADER),
            HeaderValue::from_static("1"),
        );
    }
    r
}

/// Adds `Retry-After` and `Cache-Control: no-store` of a failure to a response.
pub(crate) fn failure_headers(r: &mut Response, f: &PreviewFailure) {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(s) = f.retry_after {
        h.insert(header::RETRY_AFTER, HeaderValue::from(s));
    }
}
