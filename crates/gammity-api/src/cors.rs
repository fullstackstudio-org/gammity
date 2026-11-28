//! CORS for the API (`http.cors_origins`), so a dashboard served by another gammity can talk to
//! this server directly (`ui.servers` there).
//!
//! Rules:
//!
//! - Only origins listed in `http.cors_origins` (exact, case-insensitive) get CORS headers;
//!   default: none, so no other page can read API responses.
//! - Preflights (`OPTIONS` with `Access-Control-Request-Method`) from such an origin are
//!   answered here, before the login check (a preflight carries no credentials).
//! - Cross-origin requests must authenticate with an API token (`Authorization: Bearer`); a
//!   session cookie or the anonymous localhost administrator is never accepted from another
//!   origin (see `router::guard`), and `Access-Control-Allow-Credentials` is never sent.
//! - Browsers cannot set headers on a WebSocket, so the WebSocket also accepts the token as
//!   the subprotocol `gammity.bearer.<token>` next to `gammity.v1` (only when the request
//!   has no `Authorization` header). Proxies may log that header: use TLS.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::ApiState;

/// Marks a request whose `Origin` is one of `http.cors_origins` (and not the page's own host).
#[derive(Debug, Clone)]
pub(crate) struct CorsOrigin;

/// Prefix of the WebSocket subprotocol that carries an API token.
pub const WS_TOKEN_PROTOCOL: &str = "gammity.bearer.";
/// The WebSocket subprotocol the server selects.
pub const WS_PROTOCOL: &str = "gammity.v1";

const ALLOW_METHODS: &str = "GET, POST, PUT, PATCH, DELETE";
const ALLOW_HEADERS: &str = "authorization, content-type, if-match, if-none-match";
const EXPOSE_HEADERS: &str = "etag, retry-after";

/// The `Origin` of a request when it is listed in `origins`.
fn listed_origin<'a>(headers: &'a HeaderMap, origins: &[String]) -> Option<&'a HeaderValue> {
    let value = headers.get(header::ORIGIN)?;
    let text = value.to_str().ok()?;
    origins
        .iter()
        .any(|o| o.trim_end_matches('/').eq_ignore_ascii_case(text))
        .then_some(value)
}

/// Whether `origin` names the host the request was sent to (`Host`).
fn same_host(headers: &HeaderMap, origin: &HeaderValue) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let authority = origin
        .to_str()
        .ok()
        .and_then(|o| o.split_once("://"))
        .map_or("", |(_, rest)| rest);
    authority.eq_ignore_ascii_case(host)
}

/// The API token of a WebSocket upgrade offered as subprotocol `gammity.bearer.<token>`.
pub(crate) fn ws_protocol_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .find_map(|p| p.strip_prefix(WS_TOKEN_PROTOCOL))
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

/// The middleware in front of the API routes.
pub(crate) async fn layer(
    State(api): State<ApiState>,
    mut request: Request,
    next: Next,
) -> Response {
    let origins = &api.config().config().http.cors_origins;
    let Some(origin) = listed_origin(request.headers(), origins).cloned() else {
        return next.run(request).await;
    };
    // The dashboard's own origin may be listed too (it is the origin other servers allow);
    // its requests are same-origin and keep cookie sessions.
    if same_host(request.headers(), &origin) {
        return next.run(request).await;
    }
    if request.method() == Method::OPTIONS
        && request
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
    {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(ALLOW_METHODS),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(ALLOW_HEADERS),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
        return r;
    }
    request.extensions_mut().insert(CorsOrigin);
    let mut r = next.run(request).await;
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(EXPOSE_HEADERS),
    );
    h.append(header::VARY, HeaderValue::from_static("Origin"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_match_exactly() {
        let origins = vec!["https://dash.example.net".to_owned()];
        let mut h = HeaderMap::new();
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://DASH.example.net"),
        );
        assert!(listed_origin(&h, &origins).is_some());
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://dash.example.net.evil"),
        );
        assert!(listed_origin(&h, &origins).is_none());
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://dash.example.net"),
        );
        assert!(listed_origin(&h, &origins).is_none());
        assert!(listed_origin(&HeaderMap::new(), &origins).is_none());
    }

    #[test]
    fn the_own_host_is_not_cross_origin() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8000"));
        assert!(same_host(
            &h,
            &HeaderValue::from_static("http://127.0.0.1:8000")
        ));
        assert!(!same_host(
            &h,
            &HeaderValue::from_static("http://localhost:8000")
        ));
        assert!(!same_host(
            &HeaderMap::new(),
            &HeaderValue::from_static("http://127.0.0.1:8000")
        ));
    }

    #[test]
    fn token_from_the_websocket_protocol() {
        let mut h = HeaderMap::new();
        h.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("gammity.v1, gammity.bearer.gmt_abc"),
        );
        assert_eq!(ws_protocol_token(&h).as_deref(), Some("gmt_abc"));
        h.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("gammity.v1"),
        );
        assert_eq!(ws_protocol_token(&h), None);
    }
}
