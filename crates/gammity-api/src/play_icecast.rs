//! Icecast / SHOUTcast routes of the play router: the radio outputs (`/radio/{id}` by
//! default, and `/{stream}/shoutcast`), see [`gammity_output::icecast`].
//!
//! Every request goes through the access gate (protocol `icecast`); a listener that is
//! admitted gets a session, supervised like HTTP-TS clients (`max_duration`, re-checks). A
//! listener that sends `Icy-MetaData: 1` is answered with `icy-metaint` and gets the
//! `StreamTitle` blocks in the audio; all others get plain audio. Clients can be old SHOUTcast
//! players, so the response only uses headers and a status line every HTTP/1.x client knows.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::{AccessProtocol, supervise};
use gammity_output::{ClientRequest, IcecastClient, IcecastError, IcecastHead};

use super::PlayState;
use super::hls::{admit, unsupported};

/// Serves `uri` if it is an Icecast path. Returns `None` when it is not.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let endpoint = state.registry.icecast().lookup(uri.path())?;
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(r);
    }
    let client = match admit(
        state,
        uri,
        headers,
        peer,
        endpoint.stream(),
        endpoint.output(),
        AccessProtocol::Icecast,
    )
    .await
    {
        Ok(client) => client,
        Err(refusal) => return Some(*refusal),
    };
    // The stream must be there (an on-demand stream was started by the gate).
    if state.view.publisher(endpoint.stream()).is_none() {
        return Some(not_available("stream not available"));
    }
    let meta = headers
        .get("icy-metadata")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "1");
    if head {
        return Some(match endpoint.describe(meta) {
            Ok(h) => audio_response(&h, Body::empty()),
            Err(e) => error_response(&e),
        });
    }
    let opened = endpoint.open_client(
        state.registry.sessions(),
        ClientRequest {
            remote: client.remote,
            user_agent: client.user_agent.clone(),
            user: client.user.clone(),
            query: client.query.clone(),
            filter: None,
        },
        meta,
    );
    match opened {
        Ok(listener) => {
            if let Some(admission) = &client.admission {
                supervise(
                    state.registry.sessions().access(),
                    &admission.request,
                    &admission.decision,
                    listener.session(),
                );
            }
            let head = listener.head().clone();
            Some(audio_response(
                &head,
                Body::from_stream(ListenerBody {
                    inner: listener,
                    ended: false,
                }),
            ))
        }
        Err(e) => Some(error_response(&e)),
    }
}

fn not_available(message: &'static str) -> Response {
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, format!("{message}\n")).into_response();
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    r
}

fn error_response(e: &IcecastError) -> Response {
    match e {
        IcecastError::NotReady => not_available("stream not available"),
        IcecastError::Unsupported(reason) => unsupported(reason),
        IcecastError::Full => not_available("too many clients"),
    }
}

/// The response for a listener: the ICY headers and the audio.
fn audio_response(head: &IcecastHead, body: Body) -> Response {
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(head.content_type),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Tell reverse proxies not to buffer a live stream.
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    h.insert("icy-pub", HeaderValue::from_static("0"));
    if let Ok(v) = HeaderValue::from_str(&single_line(&head.name)) {
        h.insert("icy-name", v);
    }
    if let Some(v) = head
        .genre
        .as_deref()
        .and_then(|g| HeaderValue::from_str(&single_line(g)).ok())
    {
        h.insert("icy-genre", v);
    }
    if let Some(kbps) = head.bitrate_kbps {
        h.insert("icy-br", HeaderValue::from(kbps));
    }
    if let Some(metaint) = head.metaint {
        h.insert("icy-metaint", HeaderValue::from(metaint));
    }
    r
}

/// `text` without line breaks and other control characters (a header value is one line).
fn single_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// The response body of one listener: the queue of the output, as a stream of byte chunks.
struct ListenerBody {
    inner: IcecastClient,
    ended: bool,
}

impl futures_core::Stream for ListenerBody {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        match self.inner.poll_next_chunk(cx) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(None) => {
                self.ended = true;
                // A listener that was thrown out gets an error, so the connection is dropped
                // instead of finished politely.
                match self.inner.abort_reason() {
                    Some(reason) => Poll::Ready(Some(Err(io::Error::other(reason.to_owned())))),
                    None => Poll::Ready(None),
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}
