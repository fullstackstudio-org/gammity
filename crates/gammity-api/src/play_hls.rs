//! HLS routes of the play router: `{base}/index.m3u8` and `{base}/{sequence}.ts` of the
//! running HLS outputs (base `/hls/{id}` by default).
//!
//! Every request (playlist and segments) goes through the same access gate as HTTP-TS
//! (`SessionRegistry::access`, protocol `hls`); a play token signs the stream id, so the
//! token of the playlist URL, which is appended to every segment URI, works for all of them.
//! Responses carry the cache headers a CDN or player needs: the playlist must be re-read
//! (`no-cache`), a segment never changes (its name is a sequence number that is never
//! reused, so it gets a long `max-age` and `immutable`). Browsers (hls.js) need CORS: every
//! HLS response carries `Access-Control-Allow-Origin` (`*` unless configured otherwise with
//! [`PlayState::set_cors_origin`]) and `OPTIONS` preflights are answered.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::{AccessProtocol, AccessRequest, DenyKind};
use gammity_core::session::sanitize_query;
use gammity_output::{HlsAdmission, HlsClient, HlsReply};

use super::{MAX_USER_AGENT, PlayState, forwarded_client, raw_query};

/// Path prefix of the default HLS routes; an unknown path below it is a 404, not the SPA.
const HLS_PREFIX: &str = "/hls/";
/// `Cache-Control` of the playlist.
const PLAYLIST_CACHE: &str = "no-cache";
/// `Cache-Control` of a segment.
const SEGMENT_CACHE: &str = "max-age=86400, immutable";

/// Serves `uri` if it is an HLS path. Returns `None` when it is not.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    let Some((endpoint, resource)) = state.registry.hls().lookup(path) else {
        return path.starts_with(HLS_PREFIX).then(|| {
            with_cors(
                state,
                (StatusCode::NOT_FOUND, "no such stream\n").into_response(),
            )
        });
    };
    if method == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("range"),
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

    let remote = forwarded_client(peer, headers, &state.trusted_proxies.load());
    let ip = remote.map(|a| a.ip().to_canonical());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(MAX_USER_AGENT).collect::<String>());
    let token = uri.query().and_then(token_of);
    let mut access = AccessRequest::new(
        endpoint.stream().clone(),
        endpoint.output().clone(),
        AccessProtocol::Hls,
    );
    access.ip = ip;
    access.user_agent.clone_from(&user_agent);
    access.query = raw_query(uri.query());
    access.token.clone_from(&token);
    access.user = state
        .auth
        .as_ref()
        .and_then(|auth| auth.identify(headers, ip).ok().flatten())
        .and_then(|p| p.user);
    let decision = state.registry.sessions().access().decide(&access).await;
    if !decision.allow {
        let status = match decision.deny {
            DenyKind::Unauthorized => StatusCode::UNAUTHORIZED,
            DenyKind::Forbidden => StatusCode::FORBIDDEN,
        };
        let reason = decision.reason.as_deref().unwrap_or("access denied");
        tracing::debug!(stream = %endpoint.stream(), client = ?ip, %reason, "hls client refused");
        return Some(with_cors(
            state,
            (status, format!("{reason}\n")).into_response(),
        ));
    }

    let client = HlsClient {
        remote,
        user_agent,
        user: decision.user.clone(),
        admission: Some(HlsAdmission {
            request: access,
            decision,
        }),
        token,
        query: uri.query().map(sanitize_query).unwrap_or_default(),
        raw_query: uri.query().map(str::to_owned),
    };
    let response = match endpoint.serve(resource, client, head) {
        HlsReply::Playlist(text) => {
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
                HeaderValue::from_static("application/vnd.apple.mpegurl"),
            );
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(PLAYLIST_CACHE),
            );
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            r
        }
        HlsReply::Segment { parts, len } => {
            let body = if head {
                Body::empty()
            } else {
                Body::from_stream(Parts { parts, next: 0 })
            };
            let mut r = Response::new(body);
            let h = r.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(SEGMENT_CACHE),
            );
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            r
        }
        HlsReply::NotReady { retry_after_s } => {
            let mut r = (StatusCode::SERVICE_UNAVAILABLE, "stream is starting\n").into_response();
            let h = r.headers_mut();
            h.insert(header::RETRY_AFTER, HeaderValue::from(retry_after_s));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        HlsReply::NotFound => {
            let mut r = (StatusCode::NOT_FOUND, "no such segment\n").into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        HlsReply::SessionClosed => (StatusCode::FORBIDDEN, "session closed\n").into_response(),
    };
    Some(with_cors(state, response))
}

/// The raw value of the first `token` query parameter.
fn token_of(query: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == "token")
        .map(|(_, v)| v.to_owned())
        .filter(|v| !v.is_empty())
}

fn with_cors(state: &PlayState, mut response: Response) -> Response {
    if let Some(origin) = state.cors_origin.load_full() {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, (*origin).clone());
    }
    response
}

/// The response body of a segment: its parts, zero-copy.
struct Parts {
    parts: Vec<Bytes>,
    next: usize,
}

impl futures_core::Stream for Parts {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let i = self.next;
        self.next += 1;
        Poll::Ready(self.parts.get(i).cloned().map(Ok))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.parts.len().saturating_sub(self.next);
        (left, Some(left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_taken_raw_from_the_query() {
        assert_eq!(token_of("a=1&token=abc%2F&b=2"), Some("abc%2F".into()));
        assert_eq!(token_of("tokens=x"), None);
        assert_eq!(token_of("token="), None);
        assert_eq!(token_of(""), None);
    }
}
