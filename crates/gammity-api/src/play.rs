//! The play router: serves the HTTP-TS outputs (`/play/{id}` by default).
//!
//! HTTP-TS outputs register their URL path in a [`PlayRegistry`] while they run; this module
//! looks the request path up there, finds the stream's bus through the [`SupervisorView`] and
//! hands the client to the output ([`gammity_output::PlayEndpoint::open_client`]). Sessions
//! are recorded in the registry's `SessionRegistry`.
//!
//! Access control is not implemented yet. The place for it is [`PlayAccess::authorize`], which
//! runs before a client is accepted; task 3.4 plugs the real policy (CIDR, tokens) in there.
//! [`PlayAccess::client_addr`] is the hook for `X-Forwarded-For` from trusted proxies.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::{OutputId, SessionError, StreamId, SupervisorView};
use gammity_output::{ClientRequest, ClientStream, PlayRegistry};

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
    /// The address to record and check for this client. The default is the TCP peer; a later
    /// implementation honours `X-Forwarded-For` when the peer is a trusted proxy.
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
}

impl PlayState {
    /// A play router state without access control.
    pub fn new(registry: PlayRegistry, view: SupervisorView) -> Self {
        Self {
            registry,
            view,
            access: Arc::new(AllowAll),
        }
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

    let remote = state.access.client_addr(peer, headers);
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
    match endpoint.open_client(
        state.registry.sessions(),
        &info.bus,
        &info.psi,
        ClientRequest { remote, user_agent },
    ) {
        Ok(client) => Some(ts_response(Body::from_stream(ClientBody {
            inner: client,
            ended: false,
        }))),
        Err(SessionError::Full(_)) => Some(unavailable("too many clients")),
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
