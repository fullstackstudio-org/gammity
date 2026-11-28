//! XMLTV export route of the play router: `/epg/{id}.xml` and `/epg/{id}.xml.gz` of the
//! exports with `http: true`.
//!
//! Every request goes through the access gate of the session registry (protocol `epg`; the
//! request's stream is the fixed name `epg`, its output the export id), so `auth.play`
//! decides: address lists, `require` (a signed play token for the stream name `epg`, or a
//! logged-in user) and an access backend. No session is recorded. Paths that are not an
//! export file (`/epg`, `/epg/anything`) are left to the dashboard.

use std::net::SocketAddr;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::{AccessProtocol, AccessRequest, DenyKind};
use gammity_core::{OutputId, StreamId};

use super::{MAX_USER_AGENT, PlayState, forwarded_client, raw_query};
use crate::epg_http;

/// Path prefix of the export routes.
const EPG_PREFIX: &str = "/epg/";
/// The stream name every export request is decided for.
pub const ACCESS_STREAM: &str = "epg";

/// Serves `uri` if it is the path of an export file. Returns `None` when it is not.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let exports = state.exports.as_ref()?;
    let file = uri.path().strip_prefix(EPG_PREFIX)?;
    let (id, form) = epg_http::parse_file(file)?;
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(r);
    }
    if !exports.is_public(id) {
        return Some((StatusCode::NOT_FOUND, "no such export\n").into_response());
    }

    let remote = forwarded_client(peer, headers, &state.trusted_proxies.load());
    let ip = remote.map(|a| a.ip().to_canonical());
    let mut access = AccessRequest::new(
        StreamId::new(ACCESS_STREAM),
        OutputId::new(id),
        AccessProtocol::Epg,
    );
    access.ip = ip;
    access.user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(MAX_USER_AGENT).collect::<String>());
    access.query = raw_query(uri.query());
    access.token = access.query_param("token").map(str::to_owned);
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
        tracing::debug!(export = id, client = ?ip, %reason, "EPG client refused");
        return Some((status, format!("{reason}\n")).into_response());
    }

    let Some((doc, _)) = exports.content(id) else {
        let mut r = (StatusCode::SERVICE_UNAVAILABLE, "export not built yet\n").into_response();
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return Some(r);
    };
    Some(epg_http::response(&doc, form, headers, head))
}
