//! The notice stream of the per-viewer limit (`on_limit: "notice"`) for outputs that switch a
//! running session to it on the same connection.
//!
//! An output that can switch asks [`gammity_core::Session::notice_requests`] when it opens a
//! session of a viewer whose limit has `on_limit: "notice"`. When the limit picks the session,
//! the output calls [`switch`]: a session of the notice stream opens for the same client (it
//! does not count for the viewer and ends after `notice_s`), the old session ends with
//! `replaced_by_newer_session`, and [`NoticeTs`] delivers the notice stream as transport
//! stream chunks, starting with its PAT and PMT. The output keeps the connection one
//! continuous stream (a [`gammity_ts::SourceSwitch`] over the bytes, or its own timeline for
//! the protocols that do not send a transport stream).

use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use gammity_core::access::{NoticeTarget, REASON_REPLACED};
use gammity_core::{Session, SessionGuard, SessionRegistry};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::http_ts::FeedObserver;

/// Queue of a notice feed, in chunks.
pub const NOTICE_QUEUE_CHUNKS: usize = 256;

/// The notice stream for one switched session: its session and its chunks.
#[derive(Debug)]
pub struct NoticeTs {
    session: Arc<Session>,
    queue: mpsc::Receiver<Bytes>,
}

/// Keeps the notice session registered while the feed runs; counts and closes it like any
/// HTTP-TS session.
struct Observer {
    guard: SessionGuard,
}

impl FeedObserver for Observer {
    fn cancel_token(&self) -> &CancellationToken {
        self.guard.session().cancel_token()
    }

    fn dropped(&self, n: u64) {
        self.guard.session().dropped_chunks.add(n);
    }

    fn lag_event(&self) {
        self.guard.session().lag_events.inc();
    }

    fn closed(&self, reason: &'static str) {
        self.guard.session().close(reason);
    }
}

/// Switches `old` to the notice stream of `target`: opens the notice session
/// ([`SessionRegistry::open_notice`]) and its feed, then ends `old` with
/// `replaced_by_newer_session`. Without the notice stream on air `old` just ends and `None`
/// comes back. Needs a tokio runtime.
#[must_use]
pub fn switch(
    sessions: &SessionRegistry,
    old: &Session,
    target: &NoticeTarget,
) -> Option<NoticeTs> {
    let opened = sessions.open_notice(old, target);
    let feed = opened.map(|(guard, publisher)| {
        let session = Arc::clone(guard.session());
        let queue = crate::http_ts::feed(
            &publisher.bus,
            &publisher.psi,
            NOTICE_QUEUE_CHUNKS,
            None,
            Observer { guard },
        );
        NoticeTs { session, queue }
    });
    old.close(REASON_REPLACED);
    feed
}

impl NoticeTs {
    /// The session of the notice stream.
    #[must_use]
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// The next chunk, counted as sent to the notice session; `None` when the notice ended
    /// (after `notice_s`, the notice stream stopped, or the session was closed).
    pub fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        if self.session.is_closed() {
            return Poll::Ready(None);
        }
        self.queue.poll_recv(cx).map(|b| {
            b.inspect(|bytes| {
                self.session.bytes_sent.add(bytes.len() as u64);
                self.session.chunks_sent.inc();
            })
        })
    }

    /// [`Self::poll_chunk`] as a future.
    pub async fn recv(&mut self) -> Option<Bytes> {
        std::future::poll_fn(|cx| self.poll_chunk(cx)).await
    }

    /// Whether the notice ended for a reason the client should see as an error (not the end
    /// of the notice itself, the notice stream stopping or the client going away).
    #[must_use]
    pub fn abort_reason(&self) -> Option<String> {
        match self.session.close_reason() {
            Some(
                gammity_core::session::REASON_STREAM_STOPPED
                | gammity_core::session::REASON_CLIENT_CLOSED
                | gammity_core::access::REASON_MAX_DURATION,
            )
            | None => None,
            Some(other) => Some(other.to_owned()),
        }
    }
}
