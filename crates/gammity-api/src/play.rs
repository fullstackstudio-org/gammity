//! The play router: serves the HTTP-TS outputs (`/play/{id}` by default) and the HLS outputs
//! (`/hls/{id}/index.m3u8` and `/hls/{id}/{n}.ts` by default, see [`hls`]).
//!
//! HTTP-TS outputs register their URL path in a [`PlayRegistry`] while they run; this module
//! looks the request path up there, finds the stream's bus through the [`SupervisorView`] and
//! hands the client to the output ([`gammity_output::PlayEndpoint::open_client`]). Sessions
//! are recorded in the registry's `SessionRegistry`.
//!
//! Access control is not implemented yet. The place for it is [`PlayAccess::authorize`], which
//! runs before a client is accepted; task 3.4 plugs the real policy (CIDR, tokens) in there.
//!
//! The client address is the TCP peer, unless the peer is inside `http.trusted_proxies`: then
//! `X-Forwarded-For` (or `X-Real-IP`) names the client, see [`forwarded_client`]. Headers from
//! any other peer are ignored, so a client cannot choose the address that is recorded and
//! checked.

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use arc_swap::ArcSwap;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::Cidr;
use gammity_core::session::sanitize_query;
use gammity_core::{OutputId, SessionError, StreamId, SupervisorView};
use gammity_output::{ClientRequest, ClientStream, PlayRegistry};

#[path = "play_hls.rs"]
mod hls;

/// Path prefix of the default play routes; an unknown path below it is a 404, not the SPA.
const PLAY_PREFIX: &str = "/play/";
/// Longest `User-Agent` kept in the session.
const MAX_USER_AGENT: usize = 256;

/// What the access check gets to see about a connecting client.
#[derive(Debug)]
pub struct PlayRequest<'a> {
    /// Request path (without query).
    pub path: &'a str,
    /// Raw query string, for `?token=` style checks.
    pub query: Option<&'a str>,
    /// Stream being requested.
    pub stream: &'a StreamId,
    /// HTTP-TS output that serves it.
    pub output: &'a OutputId,
    /// Client address after [`PlayAccess::client_addr`].
    pub remote: Option<SocketAddr>,
    /// Request headers.
    pub headers: &'a HeaderMap,
}

/// A refused client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayDenied {
    /// Status to answer with (401, 403, ...).
    pub status: StatusCode,
    /// Short plain-text explanation for the client.
    pub message: String,
}

/// Access control for play clients (hook for task 3.4).
pub trait PlayAccess: Send + Sync + fmt::Debug + 'static {
    /// The address to record and check for this client. `peer` already went through the
    /// trusted proxy handling ([`forwarded_client`]); the default keeps it.
    fn client_addr(&self, peer: Option<SocketAddr>, _headers: &HeaderMap) -> Option<SocketAddr> {
        peer
    }

    /// Called before a client is accepted; return `Err` to refuse it.
    fn authorize(&self, request: &PlayRequest<'_>) -> Result<(), PlayDenied>;
}

/// Lets everybody in (until the access policy of task 3.4 exists).
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAll;

impl PlayAccess for AllowAll {
    fn authorize(&self, _request: &PlayRequest<'_>) -> Result<(), PlayDenied> {
        Ok(())
    }
}

/// Everything the play router needs.
#[derive(Debug, Clone)]
pub struct PlayState {
    registry: PlayRegistry,
    view: SupervisorView,
    access: Arc<dyn PlayAccess>,
    /// `http.trusted_proxies`; shared by all clones, so a config reload reaches every listener.
    trusted_proxies: Arc<ArcSwap<Vec<Cidr>>>,
    /// `Access-Control-Allow-Origin` of HLS responses (`None`: no CORS header).
    cors_origin: Arc<arc_swap::ArcSwapOption<HeaderValue>>,
}

impl PlayState {
    /// A play router state without access control.
    pub fn new(registry: PlayRegistry, view: SupervisorView) -> Self {
        Self {
            registry,
            view,
            access: Arc::new(AllowAll),
            trusted_proxies: Arc::new(ArcSwap::from_pointee(Vec::new())),
            cors_origin: Arc::new(arc_swap::ArcSwapOption::from_pointee(
                HeaderValue::from_static("*"),
            )),
        }
    }

    /// Sets the `Access-Control-Allow-Origin` value of HLS responses (default `*`, so
    /// browser players on any site can play); `None` sends no CORS header. A value that is
    /// not a valid header value is ignored. Takes effect at once, on all clones.
    pub fn set_cors_origin(&self, origin: Option<&str>) {
        match origin {
            None => self.cors_origin.store(None),
            Some(o) => {
                if let Ok(v) = HeaderValue::from_str(o) {
                    self.cors_origin.store(Some(Arc::new(v)));
                }
            }
        }
    }

    /// Sets the networks whose `X-Forwarded-For` / `X-Real-IP` headers are believed
    /// (`http.trusted_proxies`). Takes effect for the next client, on all clones of this state.
    pub fn set_trusted_proxies(&self, proxies: Vec<Cidr>) {
        self.trusted_proxies.store(Arc::new(proxies));
    }

    /// Replaces the access policy.
    #[must_use]
    pub fn with_access(mut self, access: Arc<dyn PlayAccess>) -> Self {
        self.access = access;
        self
    }
}

/// Serves `uri` if it is a play path. Returns `None` when it is not (the caller goes on with
/// the rest of the router).
pub(crate) fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    let endpoint = state.registry.lookup(path).or_else(|| {
        // `/play/{id}.ts` is the same stream as `/play/{id}`.
        path.strip_suffix(".ts")
            .and_then(|p| state.registry.lookup(p))
    });
    let Some(endpoint) = endpoint else {
        if let Some(response) = hls::serve(state, method, uri, headers, peer) {
            return Some(response);
        }
        return path
            .starts_with(PLAY_PREFIX)
            .then(|| (StatusCode::NOT_FOUND, "no such stream\n").into_response());
    };

    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(r);
    }

    let trusted = state.trusted_proxies.load();
    let remote = state
        .access
        .client_addr(forwarded_client(peer, headers, &trusted), headers);
    let request = PlayRequest {
        path,
        query: uri.query(),
        stream: endpoint.stream(),
        output: endpoint.output(),
        remote,
        headers,
    };
    if let Err(denied) = state.access.authorize(&request) {
        return Some((denied.status, format!("{}\n", denied.message)).into_response());
    }

    let Some(info) = state.view.stream(endpoint.stream()) else {
        return Some(unavailable("stream not available"));
    };
    if head {
        return Some(ts_response(Body::empty()));
    }
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(MAX_USER_AGENT).collect::<String>());
    let query = uri.query().map(sanitize_query).unwrap_or_default();
    match endpoint.open_client(
        state.registry.sessions(),
        &info.bus,
        &info.psi,
        ClientRequest {
            remote,
            user_agent,
            user: None,
            query,
        },
    ) {
        Ok(client) => Some(ts_response(Body::from_stream(ClientBody {
            inner: client,
            ended: false,
        }))),
        Err(SessionError::Full(_)) => Some(unavailable("too many clients")),
    }
}

/// The client address behind trusted proxies.
///
/// When `peer` is inside `trusted`, the address is taken from `X-Forwarded-For`: the entries
/// are read from the right (the proxy nearest to us appended last) and trusted proxies are
/// skipped, so the first address that is not a trusted proxy is the client. When every entry
/// is a trusted proxy, the leftmost is used. Without `X-Forwarded-For`, `X-Real-IP` is used.
/// Unparsable entries end the search (the chain is not believable beyond them). The port of
/// a forwarded client is unknown and reported as 0.
///
/// A peer outside `trusted`, or none, is returned unchanged and the headers are ignored.
#[must_use]
pub fn forwarded_client(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted: &[Cidr],
) -> Option<SocketAddr> {
    let peer_addr = peer?;
    let is_trusted = |ip: IpAddr| trusted.iter().any(|c| c.contains(ip.to_canonical()));
    if !is_trusted(peer_addr.ip()) {
        return peer;
    }
    let chain: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    let mut client = None;
    for entry in chain.iter().rev() {
        let Ok(ip) = entry.parse::<IpAddr>() else {
            break;
        };
        client = Some(ip);
        if !is_trusted(ip) {
            break;
        }
    }
    if client.is_none() {
        client = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<IpAddr>().ok());
    }
    match client {
        Some(ip) => Some(SocketAddr::new(ip.to_canonical(), 0)),
        None => peer,
    }
}

fn unavailable(message: &'static str) -> Response {
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, format!("{message}\n")).into_response();
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    r
}

fn ts_response(body: Body) -> Response {
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Tell reverse proxies not to buffer a live stream.
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}

/// The response body of one client: the output's queue, as a stream of byte chunks.
struct ClientBody {
    inner: ClientStream,
    ended: bool,
}

impl futures_core::Stream for ClientBody {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        match self.inner.poll_next_chunk(cx) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(None) => {
                self.ended = true;
                // A client that was thrown out gets an error, so the connection is dropped
                // instead of finished politely (it is not reading anyway).
                match self.inner.abort_reason() {
                    Some(reason) => Poll::Ready(Some(Err(io::Error::other(reason.to_owned())))),
                    None => Poll::Ready(None),
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn cidrs(list: &[&str]) -> Vec<Cidr> {
        list.iter().map(|c| c.parse().unwrap()).collect()
    }

    fn peer(addr: &str) -> Option<SocketAddr> {
        Some(addr.parse().unwrap())
    }

    #[test]
    fn untrusted_peer_cannot_choose_its_address() {
        let h = headers(&[("x-forwarded-for", "1.2.3.4"), ("x-real-ip", "5.6.7.8")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("203.0.113.9:4000"), &h, &trusted),
            peer("203.0.113.9:4000")
        );
        // No trusted proxies at all: the headers never count.
        assert_eq!(
            forwarded_client(peer("10.0.0.1:4000"), &h, &[]),
            peer("10.0.0.1:4000")
        );
    }

    #[test]
    fn trusted_peer_uses_forwarded_for() {
        let h = headers(&[("x-forwarded-for", "198.51.100.7")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.1.2.3:4000"), &h, &trusted),
            peer("198.51.100.7:0")
        );
    }

    #[test]
    fn spoofed_left_entries_are_skipped() {
        // The client sent "9.9.9.9"; our proxy appended the real peer and a second proxy its own.
        let h = headers(&[("x-forwarded-for", "9.9.9.9, 198.51.100.7, 10.0.0.5")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("198.51.100.7:0")
        );
    }

    #[test]
    fn several_header_lines_form_one_chain() {
        let h = headers(&[
            ("x-forwarded-for", "198.51.100.7"),
            ("x-forwarded-for", "10.0.0.5"),
        ]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("198.51.100.7:0")
        );
    }

    #[test]
    fn all_trusted_chain_gives_the_leftmost() {
        let h = headers(&[("x-forwarded-for", "10.9.9.9, 10.0.0.5")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("10.9.9.9:0")
        );
    }

    #[test]
    fn real_ip_is_the_fallback_and_garbage_is_ignored() {
        let trusted = cidrs(&["10.0.0.0/8", "fd00::/8"]);
        let h = headers(&[("x-real-ip", "198.51.100.8")]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("198.51.100.8:0")
        );
        let h = headers(&[("x-forwarded-for", "not-an-ip"), ("x-real-ip", "also bad")]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("10.0.0.1:1")
        );
        // IPv6 and an IPv4-mapped peer address.
        let h = headers(&[("x-forwarded-for", "2001:db8::1")]);
        assert_eq!(
            forwarded_client(peer("[::ffff:10.0.0.1]:1"), &h, &trusted),
            peer("[2001:db8::1]:0")
        );
    }
}
