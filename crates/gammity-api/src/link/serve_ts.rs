//! `GET /link/v1/streams/{id}/ts` (AD-72 point 6, HTTP half): the outgoing TS of a stream,
//! straight from its bus, for a verified peer.
//!
//! The feed is the one of the HTTP-TS output ([`gammity_output::feed`]: PAT/PMT first, never
//! waits for the reader, `slow_consumer` after 3 lags in 10 s or 5 s stalled), but the reader
//! is a *peer session*: no play policy, no viewer session, no session statistics. The bus is
//! subscribed only while the peer pulls; an on-demand stream is started by the first pull and
//! counts as watched while any pull runs. `max_streams` bounds the pulls of a peer (`429`
//! with `Retry-After`). The answer is signed over the literal `streaming` (the route policy
//! of the endpoint), its integrity is the job of TLS.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::LinkShare;
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_STREAM_STOPPED};
use gammity_core::{DemandHold, StreamId};
use gammity_output::FeedObserver;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::grants;
use super::guard::client_ip;
use super::not_found;
use super::sessions::{NewPeerSession, PeerSession, SessionTicket};
use crate::ApiState;
use crate::peer::{PeerSender, refuse};

/// The reader buffer of a peer, in KiB (a link usually crosses a WAN: more than a viewer's).
const PEER_BUFFER_KB: u32 = 4096;

/// The feed's view of a peer session.
pub(super) struct LinkFeed {
    session: Arc<PeerSession>,
}

impl LinkFeed {
    pub(super) fn new(session: Arc<PeerSession>) -> Self {
        Self { session }
    }
}

impl FeedObserver for LinkFeed {
    fn cancel_token(&self) -> &CancellationToken {
        self.session.cancel_token()
    }

    fn dropped(&self, n: u64) {
        self.session.dropped.fetch_add(n, Ordering::Relaxed);
    }

    fn lag_event(&self) {}

    fn closed(&self, reason: &'static str) {
        self.session.ended(reason);
    }
}

/// The component filter of what `peer` pulls of `stream`: the filter of the stream's `link`
/// output and the peer's own filter (a component passes only when both let it through).
pub(crate) fn effective_filter(
    peer: &gammity_config::model::LinkPeer,
    stream: &gammity_config::model::Stream,
) -> Option<Arc<gammity_core::ComponentFilter>> {
    // The filter of the `link` output is for outside peers: another node of the cluster gets
    // the stream as it is (task 15.4).
    let output = grants::link_output(stream)
        .filter(|_| !peer.cluster_node)
        .map(|o| &o.filter);
    gammity_output::filter::combined(output.into_iter().chain([&peer.filter]))
}

fn busy(message: &'static str, retry_after: &'static str) -> Response {
    let mut r = refuse(StatusCode::TOO_MANY_REQUESTS, "max_streams", message);
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static(retry_after));
    r
}

/// The handler.
pub(crate) async fn serve(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let link = api.link().clone();
    let config = link.served_now(&api);
    // The old id of a renamed stream reaches it for a while (see `super::renames`).
    let requested = id;
    let id = link.renames().resolve(&config, &requested);
    // A peer that is gone or a stream outside its grant: the same 404 as an unknown stream.
    let (Some(peer), Some(stream)) = (grants::peer(&config, &sender.0), config.stream(&id)) else {
        return not_found();
    };
    let peer = &*peer;
    if !grants::visible(peer, stream) {
        return not_found();
    }
    link.renames().pulled(&config, &sender.0, &requested, &id);
    if !grants::share(peer, stream, grants::facilities(stream)).contains(LinkShare::Ts) {
        return refuse(
            StatusCode::FORBIDDEN,
            "not_shared",
            "the transport stream of this stream is not shared with you",
        );
    }
    // A passive node of a hot-standby pair does not serve Simulcrypt-scrambled streams: its
    // ECMs come from the active node only (task 15.12).
    if api
        .cluster()
        .and_then(|c| c.standby())
        .is_some_and(|sb| sb.hold().holds(&stream.id))
    {
        let mut r = refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "standby_passive",
            "this node is the passive node of a hot-standby pair; pull from the active node",
        );
        r.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from(gammity_core::gate::STANDBY_RETRY_AFTER_S),
        );
        return r;
    }
    let address = client_ip(&request, &config.http.trusted_proxies);
    let max = usize::try_from(peer.max_streams).unwrap_or(usize::MAX);
    // What the peer gets: the filter of the stream's `link` output and the peer's own.
    let filter = effective_filter(peer, stream);
    let Some(ticket) = link.sessions().open(
        &NewPeerSession {
            peer: &peer.id,
            stream: &stream.id,
            transport: "http",
            address,
            filter: filter.as_ref().map_or(0, |f| f.fingerprint()),
        },
        max,
    ) else {
        link.refused(&peer.id, "max_streams", address);
        return busy("too many streams for this peer at once", "5");
    };
    let sid = StreamId::new(&stream.id);
    let runtime = link.runtime();
    // An on-demand stream starts with its first pull and stays up while any pull runs.
    let on_demand = runtime.on_demand();
    let hold = on_demand.is_on_demand(&sid).then(|| on_demand.hold(&sid));
    if hold.is_some() {
        on_demand.ensure(&sid).await;
    }
    let Some(publisher) = runtime.view().publisher(&sid).filter(|p| !p.mux) else {
        let mut r = refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the stream is not running",
        );
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return r;
    };
    let queue = gammity_output::feed(
        &publisher.bus,
        &publisher.psi,
        gammity_output::http_ts::queue_chunks(PEER_BUFFER_KB),
        filter,
        LinkFeed {
            session: Arc::clone(ticket.session()),
        },
    );
    tracing::info!(
        peer = %peer.id, stream = %stream.id, session = ticket.session().id(),
        "link peer started a pull"
    );
    let body = LinkBody {
        queue,
        ticket,
        _hold: hold,
        ended: false,
    };
    let mut r = Response::new(Body::from_stream(body));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r.into_response()
}

/// The response body: the feed's queue. It owns the session's registration and the demand
/// hold, so both end when the connection does.
struct LinkBody {
    queue: mpsc::Receiver<Bytes>,
    ticket: SessionTicket,
    _hold: Option<DemandHold>,
    ended: bool,
}

impl Drop for LinkBody {
    fn drop(&mut self) {
        let s = self.ticket.session();
        tracing::info!(
            peer = %s.peer(), stream = %s.stream(), session = s.id(),
            bytes = s.bytes.load(Ordering::Relaxed),
            reason = s.reason().unwrap_or(REASON_CLIENT_CLOSED),
            "link peer pull ended"
        );
    }
}

impl futures_core::Stream for LinkBody {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        let session = Arc::clone(self.ticket.session());
        if session.cancel_token().is_cancelled() {
            // Closed from this side (operator, revoked grant): drop the connection.
            self.ended = true;
            return Poll::Ready(Some(Err(io::Error::other(
                session.reason().unwrap_or("closed"),
            ))));
        }
        match self.queue.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => {
                session
                    .bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(None) => {
                self.ended = true;
                match session.reason() {
                    Some(REASON_STREAM_STOPPED | REASON_CLIENT_CLOSED) | None => Poll::Ready(None),
                    // A slow peer gets an error, so the connection is dropped.
                    Some(other) => Poll::Ready(Some(Err(io::Error::other(other)))),
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}
