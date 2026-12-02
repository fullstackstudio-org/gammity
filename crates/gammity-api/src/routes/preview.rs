//! `GET /streams/{id}/preview.jpg`: the JPEG preview of a stream, for the dashboard.
//!
//! The mode of the stream's preview output decides how the picture is made (see
//! `gammity_output::preview`). Requests need the `observer` role or better (the route is a
//! plain read in the role matrix); the play route `/preview/{id}.jpg` is the one for players
//! and other tools that use the stream access policy.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::Output;
use gammity_core::StreamId;
use gammity_output::PreviewReply;

use crate::ApiState;
use crate::preview_http::{failure, failure_headers, if_none_match, image_response};
use crate::router::fail;

/// `?part=` of the preview of a stream that is transcoded inline.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct PreviewQuery {
    part: Option<String>,
}

pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<PreviewQuery>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let facade = crate::inline_facade::Facade::of(&api);
    if facade.config().stream(&id).is_none() {
        return fail(
            StatusCode::NOT_FOUND,
            "stream_not_found",
            &format!("stream '{id}' does not exist"),
            &[],
        );
    }
    // A stream that is transcoded inline shows the preview of its primary rendition, or of
    // the part asked for.
    let id = match facade.resolve(
        &id,
        query.part.as_deref(),
        crate::inline_facade::Facet::Preview,
    ) {
        Ok(target) => target,
        Err(r) => return *r,
    };
    let config = facade.config();
    let Some(stream) = config.stream(&id) else {
        return fail(
            StatusCode::NOT_FOUND,
            "stream_not_found",
            &format!("stream '{id}' does not exist"),
            &[],
        );
    };
    let configured = stream
        .outputs
        .iter()
        .any(|o| matches!(o, Output::Preview(p) if p.enabled));
    if !configured {
        return fail(
            StatusCode::NOT_FOUND,
            "preview_not_configured",
            "the stream has no (enabled) preview output",
            &[],
        );
    }
    let endpoint = api
        .previews()
        .and_then(|p| p.for_stream(&StreamId::new(&id)));
    let Some(endpoint) = endpoint else {
        // Configured, but the output is not running (the stream is off or still starting).
        let mut r = fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_pending",
            "the stream is not running yet",
            &[],
        );
        r.headers_mut().insert(header::RETRY_AFTER, 5.into());
        return r;
    };
    let reply = endpoint.fetch().await;
    if let Some(f) = failure(&reply) {
        let mut r = fail(f.status, f.code, &f.message, &[]);
        failure_headers(&mut r, &f);
        return r;
    }
    match reply {
        PreviewReply::Image { image, stale } => image_response(
            &image,
            stale,
            if_none_match(&headers),
            method == Method::HEAD,
        ),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
