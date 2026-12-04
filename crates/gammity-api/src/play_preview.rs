//! Preview route of the play router: `/preview/{id}.jpg` (or the `path` of the preview
//! output) serves the JPEG picture of a stream.
//!
//! Like HTTP-TS and HLS, every request goes through the access gate of the session registry
//! (`SessionRegistry::access`, protocol `http_ts`, so the play token of the stream works for
//! the picture as well); a picture opens no session. The mode of the output decides how the
//! picture is made, see `gammity_output::preview`. Errors are plain text with the error code
//! first: `preview_disabled` (404), `preview_unavailable` (no ffmpeg, 503),
//! `preview_pending` (503), `preview_timeout` (504).

use std::net::SocketAddr;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::{AccessProtocol, AccessRequest};
use gammity_output::PreviewReply;

use super::{MAX_USER_AGENT, PlayState, forwarded_client, raw_query};
use crate::preview_http::{failure, failure_headers, if_none_match, image_response};

/// Path prefix of the default preview routes; an unknown path below it is a 404, not the SPA.
const PREVIEW_PREFIX: &str = "/preview/";

/// Serves `uri` if it is a preview path. Returns `None` when it is not.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    let Some(endpoint) = state.registry.previews().lookup(path) else {
        return path.starts_with(PREVIEW_PREFIX).then(|| {
            with_cors(
                state,
                (StatusCode::NOT_FOUND, "no such stream\n").into_response(),
            )
        });
    };
    Some(serve_endpoint(state, &endpoint, method, uri, headers, peer).await)
}

/// Serves the picture of `stream` at the Flussonic live address `/{stream}/preview.jpg`: the
/// answer, the access gate and the errors are those of the preview route of its output (the
/// output with the lowest id when a stream has several). A stream without a preview output
/// answers `preview_disabled`.
pub(super) async fn serve_stream(
    state: &PlayState,
    stream: &str,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Response {
    let Some(endpoint) = state
        .registry
        .previews()
        .for_stream(&gammity_core::StreamId::new(stream))
    else {
        return with_cors(
            state,
            (
                StatusCode::NOT_FOUND,
                "preview_disabled: the stream has no preview output\n",
            )
                .into_response(),
        );
    };
    serve_endpoint(state, &endpoint, method, uri, headers, peer).await
}

async fn serve_endpoint(
    state: &PlayState,
    endpoint: &std::sync::Arc<gammity_output::PreviewEndpoint>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Response {
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return with_cors(state, r);
    }

    let remote = forwarded_client(peer, headers, &state.trusted_proxies.load());
    let ip = remote.map(|a| a.ip().to_canonical());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(MAX_USER_AGENT).collect::<String>());
    let mut access = AccessRequest::new(
        endpoint.stream().clone(),
        endpoint.output().clone(),
        AccessProtocol::HttpTs,
    );
    access.ip = ip;
    access.user_agent = user_agent;
    access.query = raw_query(uri.query());
    access.token = access.query_param("token").map(str::to_owned);
    // A preview image opens no session (no connection slot is taken).
    access.probe = true;
    access.user = state
        .auth
        .as_ref()
        .and_then(|auth| auth.identify_for_play(headers, ip))
        .and_then(|p| p.user);
    let decision = state.registry.sessions().access().decide(&access).await;
    if !decision.allow {
        let status =
            StatusCode::from_u16(decision.deny.http_status()).unwrap_or(StatusCode::FORBIDDEN);
        let reason = decision.reason.as_deref().unwrap_or("access denied");
        tracing::debug!(stream = %endpoint.stream(), client = ?ip, %reason, "preview client refused");
        return with_cors(state, (status, format!("{reason}\n")).into_response());
    }

    let reply = endpoint.fetch().await;
    let response = match &reply {
        PreviewReply::Image { image, stale } => {
            image_response(image, *stale, if_none_match(headers), head)
        }
        other => match failure(other) {
            Some(f) => {
                let mut r = (f.status, format!("{}: {}\n", f.code, f.message)).into_response();
                failure_headers(&mut r, &f);
                r
            }
            None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    };
    with_cors(state, response)
}

fn with_cors(state: &PlayState, mut response: Response) -> Response {
    if let Some(origin) = state.cors_origin.load_full() {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, (*origin).clone());
    }
    response
}
