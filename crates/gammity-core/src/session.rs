//! [`SessionRegistry`]: the live client sessions of the stream outputs (HTTP-TS viewers, and
//! later SRT callers and the like).
//!
//! A session is created when a client connects and removed when its [`SessionGuard`] is
//! dropped. The counters inside a [`Session`] are atomics, so the datapath updates them
//! without a lock; the registry itself is only locked on connect, disconnect and when the API
//! lists sessions.
//!
//! Closing is cooperative: [`SessionRegistry::close`] (or [`Session::close`]) records the
//! reason and cancels the session's token; the task serving the client notices and ends.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tokio_util::sync::CancellationToken;

use crate::output::OutputId;
use crate::stats::Counter;
use crate::stream::StreamId;

/// Close reason when a client could not keep up with the stream.
pub const REASON_SLOW_CONSUMER: &str = "slow_consumer";
/// Close reason when the client went away by itself.
pub const REASON_CLIENT_CLOSED: &str = "client_closed";
/// Close reason when the stream or output the session belonged to stopped.
pub const REASON_STREAM_STOPPED: &str = "stream_stopped";
/// Close reason when an administrator closed the session.
pub const REASON_ADMIN: &str = "closed_by_admin";

/// Unique id of a session; never reused within one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    /// The numeric value.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Errors when opening a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// The output already serves its maximum number of clients.
    #[error("output is full ({0} clients)")]
    Full(usize),
}

/// What is needed to open a session.
#[derive(Debug, Clone)]
pub struct NewSession {
    /// Stream the client watches.
    pub stream: StreamId,
    /// Output that serves the client.
    pub output: OutputId,
    /// Address of the client (after proxy handling).
    pub remote: Option<SocketAddr>,
    /// `User-Agent` of the client, if any.
    pub user_agent: Option<String>,
    /// The session ends when this token is cancelled (the output's token); the session gets
    /// a child token.
    pub parent_cancel: CancellationToken,
}

/// One live client session. Counters are updated by the task serving the client.
#[derive(Debug)]
pub struct Session {
    id: SessionId,
    stream: StreamId,
    output: OutputId,
    remote: Option<SocketAddr>,
    user_agent: Option<String>,
    started: Instant,
    started_at: SystemTime,
    /// Bytes delivered to the client.
    pub bytes_sent: Counter,
    /// Chunks delivered to the client.
    pub chunks_sent: Counter,
    /// Lag episodes (client or reader too slow).
    pub lag_events: Counter,
    /// Chunks dropped for this client.
    pub dropped_chunks: Counter,
    cancel: CancellationToken,
    reason: OnceLock<String>,
}

impl Session {
    /// Session id.
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Stream being watched.
    pub fn stream(&self) -> &StreamId {
        &self.stream
    }

    /// Output serving the client.
    pub fn output(&self) -> &OutputId {
        &self.output
    }

    /// Client address.
    pub fn remote(&self) -> Option<SocketAddr> {
        self.remote
    }

    /// Client `User-Agent`.
    pub fn user_agent(&self) -> Option<&str> {
        self.user_agent.as_deref()
    }

    /// Monotonic start time.
    pub fn started(&self) -> Instant {
        self.started
    }

    /// Wall-clock start time.
    pub fn started_at(&self) -> SystemTime {
        self.started_at
    }

    /// How long the session has been open.
    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }

    /// Token cancelled when the session must end.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Asks the session to end. The first reason wins; later calls only cancel again.
    pub fn close(&self, reason: impl Into<String>) {
        let _ = self.reason.set(reason.into());
        self.cancel.cancel();
    }

    /// True once the session was asked to end (or its parent was cancelled).
    pub fn is_closed(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Why the session was closed, once it was closed through [`Session::close`].
    pub fn close_reason(&self) -> Option<&str> {
        self.reason.get().map(String::as_str)
    }

    /// Plain copy for the API.
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            id: self.id,
            stream: self.stream.clone(),
            output: self.output.clone(),
            remote: self.remote,
            user_agent: self.user_agent.clone(),
            started_at: self.started_at,
            age: self.started.elapsed(),
            bytes_sent: self.bytes_sent.get(),
            chunks_sent: self.chunks_sent.get(),
            lag_events: self.lag_events.get(),
            dropped_chunks: self.dropped_chunks.get(),
        }
    }
}

/// Plain copy of a [`Session`] at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    /// Session id.
    pub id: SessionId,
    /// Stream being watched.
    pub stream: StreamId,
    /// Output serving the client.
    pub output: OutputId,
    /// Client address.
    pub remote: Option<SocketAddr>,
    /// Client `User-Agent`.
    pub user_agent: Option<String>,
    /// Wall-clock start time.
    pub started_at: SystemTime,
    /// Time since the start.
    pub age: Duration,
    /// Bytes delivered.
    pub bytes_sent: u64,
    /// Chunks delivered.
    pub chunks_sent: u64,
    /// Lag episodes.
    pub lag_events: u64,
    /// Chunks dropped.
    pub dropped_chunks: u64,
}

#[derive(Debug, Default)]
struct Inner {
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<SessionId, Arc<Session>>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<SessionId, Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// All live sessions. Cheap to clone; clones share the same registry.
#[derive(Debug, Clone, Default)]
pub struct SessionRegistry {
    inner: Arc<Inner>,
}

impl SessionRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a session. With `max_clients`, fails with [`SessionError::Full`] when the
    /// output already serves that many sessions (checked and inserted under one lock, so
    /// concurrent connects cannot overshoot).
    pub fn open(
        &self,
        new: NewSession,
        max_clients: Option<usize>,
    ) -> Result<SessionGuard, SessionError> {
        let mut sessions = self.inner.lock();
        if let Some(max) = max_clients {
            let current = sessions
                .values()
                .filter(|s| s.stream == new.stream && s.output == new.output)
                .count();
            if current >= max {
                return Err(SessionError::Full(current));
            }
        }
        let id = SessionId(self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let session = Arc::new(Session {
            id,
            stream: new.stream,
            output: new.output,
            remote: new.remote,
            user_agent: new.user_agent,
            started: Instant::now(),
            started_at: SystemTime::now(),
            bytes_sent: Counter::default(),
            chunks_sent: Counter::default(),
            lag_events: Counter::default(),
            dropped_chunks: Counter::default(),
            cancel: new.parent_cancel.child_token(),
            reason: OnceLock::new(),
        });
        sessions.insert(id, Arc::clone(&session));
        drop(sessions);
        tracing::info!(
            session = %id,
            stream = %session.stream,
            output = %session.output,
            remote = ?session.remote,
            "session opened"
        );
        Ok(SessionGuard {
            session,
            inner: Arc::clone(&self.inner),
        })
    }

    /// Asks a session to end. Returns false when there is no such session.
    pub fn close(&self, id: SessionId, reason: &str) -> bool {
        match self.get(id) {
            Some(s) => {
                s.close(reason);
                true
            }
            None => false,
        }
    }

    /// Asks every session of a stream to end; returns how many there were.
    pub fn close_stream(&self, stream: &StreamId, reason: &str) -> usize {
        let sessions: Vec<Arc<Session>> = self
            .inner
            .lock()
            .values()
            .filter(|s| &s.stream == stream)
            .cloned()
            .collect();
        for s in &sessions {
            s.close(reason);
        }
        sessions.len()
    }

    /// One session.
    pub fn get(&self, id: SessionId) -> Option<Arc<Session>> {
        self.inner.lock().get(&id).cloned()
    }

    /// All live sessions, ordered by id.
    pub fn list(&self) -> Vec<Arc<Session>> {
        self.inner.lock().values().cloned().collect()
    }

    /// Plain copies of all live sessions, ordered by id.
    pub fn snapshots(&self) -> Vec<SessionSnapshot> {
        self.inner.lock().values().map(|s| s.snapshot()).collect()
    }

    /// Number of live sessions.
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// True when there are no live sessions.
    pub fn is_empty(&self) -> bool {
        self.inner.lock().is_empty()
    }

    /// Number of live sessions of one output.
    pub fn count(&self, stream: &StreamId, output: &OutputId) -> usize {
        self.inner
            .lock()
            .values()
            .filter(|s| &s.stream == stream && &s.output == output)
            .count()
    }
}

/// Keeps a session registered; dropping it removes the session from the registry.
#[derive(Debug)]
pub struct SessionGuard {
    session: Arc<Session>,
    inner: Arc<Inner>,
}

impl SessionGuard {
    /// The session.
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.inner.lock().remove(&self.session.id);
        tracing::info!(
            session = %self.session.id,
            stream = %self.session.stream,
            output = %self.session.output,
            reason = self.session.close_reason().unwrap_or(REASON_CLIENT_CLOSED),
            bytes = self.session.bytes_sent.get(),
            seconds = self.session.age().as_secs(),
            "session closed"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(stream: &str, output: &str, parent: &CancellationToken) -> NewSession {
        NewSession {
            stream: StreamId::new(stream),
            output: OutputId::new(output),
            remote: Some("127.0.0.1:5000".parse().unwrap()),
            user_agent: Some("test".into()),
            parent_cancel: parent.clone(),
        }
    }

    #[test]
    fn open_list_and_drop() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let b = reg.open(new("s1", "o1", &root), None).unwrap();
        assert_ne!(a.session().id(), b.session().id());
        assert_eq!(reg.len(), 2);
        a.session().bytes_sent.add(10);
        let snap = reg.snapshots();
        assert_eq!(snap[0].bytes_sent, 10);
        assert_eq!(snap[0].user_agent.as_deref(), Some("test"));
        drop(a);
        assert_eq!(reg.len(), 1);
        drop(b);
        assert!(reg.is_empty());
    }

    #[test]
    fn max_clients_counts_per_output() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        let _a = reg.open(new("s1", "o1", &root), Some(1)).unwrap();
        assert_eq!(
            reg.open(new("s1", "o1", &root), Some(1)).unwrap_err(),
            SessionError::Full(1)
        );
        // Another output or stream has its own budget.
        let _b = reg.open(new("s1", "o2", &root), Some(1)).unwrap();
        let _c = reg.open(new("s2", "o1", &root), Some(1)).unwrap();
        assert_eq!(reg.count(&StreamId::new("s1"), &OutputId::new("o1")), 1);
    }

    #[test]
    fn close_by_id_keeps_first_reason_and_parent_cancels_children() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let id = a.session().id();
        assert!(!a.session().is_closed());
        assert!(reg.close(id, REASON_ADMIN));
        assert!(a.session().is_closed());
        a.session().close(REASON_SLOW_CONSUMER);
        assert_eq!(a.session().close_reason(), Some(REASON_ADMIN));
        drop(a);
        assert!(!reg.close(id, REASON_ADMIN));

        let b = reg.open(new("s1", "o1", &root), None).unwrap();
        root.cancel();
        assert!(b.session().is_closed());
        assert_eq!(b.session().close_reason(), None);
    }

    #[test]
    fn close_stream_hits_only_that_stream() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let b = reg.open(new("s2", "o1", &root), None).unwrap();
        assert_eq!(
            reg.close_stream(&StreamId::new("s1"), REASON_STREAM_STOPPED),
            1
        );
        assert!(a.session().is_closed());
        assert!(!b.session().is_closed());
    }
}
