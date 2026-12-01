//! DASH routes of the play router: `{base}/manifest.mpd`, `{base}/{track}/init.mp4` and
//! `{base}/{track}/{sequence}.m4s` of the running DASH outputs (base `/dash/{id}` by
//! default); with the subtitle format `srt` also `{base}/sub0.srt`, an SRT download of the
//! last minutes of a subtitle track (`text/plain`, never cached).
//!
//! Every request goes through the same access gate as HLS (protocol `dash`); the token of
//! the manifest URL is appended to every segment URI of the manifest. The manifest must be
//! re-read (`no-cache`); init and media segments never change (their track keys and
//! sequence numbers are never reused), so they get a long `max-age` and `immutable`. Browser
//! players (dash.js, Shaka) need CORS, which is handled as for HLS.

use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::AccessProtocol;
use gammity_output::DashReply;

use super::PlayState;
use super::hls::{admit, mp4_response, srt_response, unsupported, with_cors};

/// Path prefix of the default DASH routes; an unknown path below it is a 404, not the SPA.
const DASH_PREFIX: &str = "/dash/";

/// Serves `uri` if it is a DASH path. Returns `None` when it is not.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    let Some((endpoint, resource)) = state.registry.dash().lookup(path) else {
        return path.starts_with(DASH_PREFIX).then(|| {
            with_cors(
                state,
                (StatusCode::NOT_FOUND, "no such stream\n").into_response(),
            )
        });
    };
    let licence = matches!(resource, gammity_output::DashResource::ClearKeyLicence);
    if method == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(if licence {
                "POST, OPTIONS"
            } else {
                "GET, HEAD, OPTIONS"
            }),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(if licence { "content-type" } else { "range" }),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("86400"),
        );
        return Some(with_cors(state, r));
    }
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        return Some(with_cors(state, r));
    }
    let client = match admit(
        state,
        uri,
        headers,
        peer,
        endpoint.stream(),
        endpoint.output(),
        AccessProtocol::Dash,
    )
    .await
    {
        Ok(client) => client,
        Err(response) => return Some(with_cors(state, *response)),
    };
    // A track selection filters TS packets; DASH delivers fMP4 and refuses it (task 16.10).
    match gammity_output::tracks::parse_query(uri.query()) {
        Err(e) => return Some(with_cors(state, super::bad_tracks(&e))),
        Ok(selection) if !selection.is_empty() => {
            let mut r = (
                StatusCode::BAD_REQUEST,
                "tracks selection works on TS outputs only (HTTP-TS, HLS with TS segments)\n",
            )
                .into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return Some(with_cors(state, r));
        }
        Ok(_) => {}
    }
    let track = resource.track().unwrap_or("");
    let content_type = if track.starts_with("audio") {
        "audio/mp4"
    } else if track.starts_with("sub") {
        "application/mp4"
    } else {
        "video/mp4"
    };
    // An on-demand output starts its segmenter now and a manifest request waits for the
    // first segments (after the access check: a refused request starts nothing).
    endpoint.demand(&resource).await;
    let response = match endpoint.serve(resource, client, head) {
        DashReply::Manifest(text) => {
            let len = text.len();
            let body = if head {
                Body::empty()
            } else {
                Body::from(text)
            };
            let mut r = Response::new(body);
            let h = r.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/dash+xml"),
            );
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            r
        }
        DashReply::Init(data) | DashReply::Segment(data) => mp4_response(data, content_type, head),
        DashReply::Srt(text) => srt_response(text, head),
        DashReply::NotReady { retry_after_s } => {
            let mut r = (StatusCode::SERVICE_UNAVAILABLE, "stream is starting\n").into_response();
            let h = r.headers_mut();
            h.insert(header::RETRY_AFTER, HeaderValue::from(retry_after_s));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        DashReply::Unsupported(reason) => unsupported(&reason),
        DashReply::NotFound => {
            let mut r = (StatusCode::NOT_FOUND, "no such segment\n").into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        DashReply::SessionClosed => (StatusCode::FORBIDDEN, "session closed\n").into_response(),
    };
    Some(with_cors(state, response))
}
