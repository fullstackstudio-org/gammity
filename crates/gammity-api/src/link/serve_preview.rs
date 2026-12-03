//! `GET /link/v1/streams/{id}/preview.jpg` (AD-72 point 7 "Preview", task 15L.7): the picture of
//! the stream's preview output, for a verified peer with the `preview` share.
//!
//! The picture is the one the stream's first enabled preview output serves at its own
//! endpoint: in mode `enabled` the cached picture, in mode `on_demand` a picture made as for a
//! viewer (within the process's concurrency limit for decodes), and for an output that
//! itself relays (`source: "link"`) the picture of its own upstream, so a stream can be
//! passed on from server to server. Nothing is buffered or decoded for the peer beyond that.
//!
//! The answer is a small body, so it is signed over its hash like the descriptor (the route
//! policy of a plain `GET`); it carries the `ETag` of the picture and answers `304` to
//! `If-None-Match`. `Cache-Control: no-store`: a proxy between the two servers must not keep
//! pictures. At most [`PREVIEW_LIMIT`] bytes: a larger picture is refused, not truncated.

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_config::model::LinkShare;
use gammity_core::{OutputId, StreamId};
use gammity_output::{PreviewImage, PreviewReply};

use super::client::PREVIEW_LIMIT;
use super::grants;
use super::not_found;
use crate::ApiState;
use crate::peer::{PeerSender, refuse};

/// Whether `If-None-Match` names `image`.
fn not_modified(headers: &HeaderMap, image: &PreviewImage) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| image.matches(v))
}

/// The answer for `image`: `304` when the request already has it.
#[must_use]
pub fn respond(headers: &HeaderMap, image: &PreviewImage) -> Response {
    let unchanged = not_modified(headers, image);
    let mut r = Response::new(if unchanged {
        Body::empty()
    } else {
        Body::from(image.bytes.clone())
    });
    *r.status_mut() = if unchanged {
        StatusCode::NOT_MODIFIED
    } else {
        StatusCode::OK
    };
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&image.etag) {
        h.insert(header::ETAG, v);
    }
    if !unchanged {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    }
    r
}

fn retry_later(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    r
}

/// The handler.
pub(crate) async fn serve(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let config = api.config().config();
    // The old id of a renamed stream reaches it for a while (see `super::renames`).
    let id = api.link().renames().resolve(&config, &id);
    // A peer that is gone or a stream outside its grant: the same 404 as an unknown stream.
    let (Some(peer), Some(stream)) = (grants::peer(&config, &sender.0), config.stream(&id)) else {
        return not_found();
    };
    let peer = &*peer;
    if !grants::visible(peer, stream) {
        return not_found();
    }
    let facilities = grants::facilities(stream);
    if !facilities.contains(LinkShare::Preview) {
        // The stream has no preview: the descriptor has no `preview` block either.
        return refuse(
            StatusCode::NOT_FOUND,
            "no_preview",
            "this stream has no preview",
        );
    }
    if !grants::share(peer, stream, facilities).contains(LinkShare::Preview) {
        return refuse(
            StatusCode::FORBIDDEN,
            "not_shared",
            "the preview of this stream is not shared with you",
        );
    }
    // The first enabled preview output is the one the descriptor describes.
    let output = grants::offered_preview(stream).map(|p| OutputId::new(&p.id));
    let endpoint = output.and_then(|output| {
        api.previews()
            .and_then(|p| p.endpoint(&StreamId::new(&stream.id), &output))
    });
    let Some(endpoint) = endpoint else {
        return retry_later(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the stream is not running",
        ));
    };
    match endpoint.fetch().await {
        PreviewReply::Image { image, .. } => {
            if image.bytes.len() > PREVIEW_LIMIT {
                return refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "too_large",
                    "the picture is larger than the 2 MiB the link carries: lower the width or the quality",
                );
            }
            respond(request.headers(), &image)
        }
        PreviewReply::Disabled => refuse(
            StatusCode::NOT_FOUND,
            "preview_disabled",
            "the preview of this stream is disabled",
        ),
        PreviewReply::Unavailable => retry_later(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_unavailable",
            "this server cannot make pictures (ffmpeg was not found)",
        )),
        PreviewReply::Pending => retry_later(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_pending",
            "the first picture is not ready yet",
        )),
        PreviewReply::Timeout => retry_later(refuse(
            StatusCode::GATEWAY_TIMEOUT,
            "preview_timeout",
            "no picture could be made in time",
        )),
        PreviewReply::Failed(_) => retry_later(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_failed",
            "the picture could not be made",
        )),
        PreviewReply::Unreachable(_) => retry_later(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_unavailable",
            "the picture of this stream's own upstream is not available",
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use axum::body::Bytes;

    use super::*;

    fn picture() -> PreviewImage {
        PreviewImage::from_jpeg(Bytes::from_static(&[0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9]))
    }

    #[test]
    fn a_picture_is_never_cached_by_a_proxy_and_answers_304_to_its_etag() {
        let image = picture();
        let ok = respond(&HeaderMap::new(), &image);
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(ok.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(ok.headers()[header::ETAG].to_str().unwrap(), image.etag);

        let mut headers = HeaderMap::new();
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&image.etag).unwrap(),
        );
        let unchanged = respond(&headers, &image);
        assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(unchanged.headers()[header::CACHE_CONTROL], "no-store");
        assert!(!unchanged.headers().contains_key(header::CONTENT_TYPE));

        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"other\""));
        assert_eq!(respond(&headers, &image).status(), StatusCode::OK);
    }
}
