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
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use arc_swap::ArcSwap;
use tokio_util::sync::CancellationToken;

use crate::access::{AccessGate, REASON_ACCESS_REVOKED, REASON_MAX_DURATION};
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
/// Close reason when a request-based session (HLS, DASH) saw no request for too long.
pub const REASON_TIMEOUT: &str = "timeout";
/// Close reason when the server is shutting down.
pub const REASON_SHUTDOWN: &str = "shutdown";

/// The end reasons a finished session can report, see [`end_reason`].
pub const END_REASONS: [&str; 9] = [
    REASON_CLIENT_CLOSED,
    REASON_STREAM_STOPPED,
    REASON_ACCESS_REVOKED,
    REASON_TIMEOUT,
    REASON_SHUTDOWN,
    REASON_SLOW_CONSUMER,
    REASON_ADMIN,
    REASON_MAX_DURATION,
    "other",
];

/// Maps the free-text reason a session was closed with (and whether its token was cancelled by
/// the output or stream it belonged to) onto one of the stable [`END_REASONS`].
#[must_use]
pub fn end_reason(raw: Option<&str>, cancelled: bool) -> &'static str {
    match raw {
        None if cancelled => REASON_STREAM_STOPPED,
        None => REASON_CLIENT_CLOSED,
        Some(r) => match r {
            REASON_CLIENT_CLOSED => REASON_CLIENT_CLOSED,
            REASON_STREAM_STOPPED
            | "stream removed from the config"
            | "multiplex removed from the config" => REASON_STREAM_STOPPED,
            REASON_ACCESS_REVOKED => REASON_ACCESS_REVOKED,
            REASON_TIMEOUT => REASON_TIMEOUT,
            REASON_SHUTDOWN | "server shutting down" => REASON_SHUTDOWN,
            REASON_SLOW_CONSUMER => REASON_SLOW_CONSUMER,
            REASON_ADMIN => REASON_ADMIN,
            REASON_MAX_DURATION => REASON_MAX_DURATION,
            _ => "other",
        },
    }
}

/// Unique id of a session; never reused within one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    /// A session id from its number (for records read back and for tests).
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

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

/// How a client receives the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[non_exhaustive]
pub enum SessionProtocol {
    /// MPEG-TS over HTTP.
    #[default]
    HttpTs,
    /// HLS playlist and segments.
    Hls,
    /// DASH manifest and segments.
    Dash,
    /// SRT listener output.
    Srt,
    /// RTMP or RTMPS play client of a listener output.
    Rtmp,
    /// Audio over HTTP with ICY metadata (Icecast/SHOUTcast listeners).
    Icecast,
}

impl SessionProtocol {
    /// Stable lowercase name, as used in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HttpTs => "http_ts",
            Self::Hls => "hls",
            Self::Dash => "dash",
            Self::Srt => "srt",
            Self::Rtmp => "rtmp",
            Self::Icecast => "icecast",
        }
    }
}

impl fmt::Display for SessionProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Most query parameters kept per session.
const MAX_QUERY_PARAMS: usize = 16;
/// Longest key or value kept in a session's query parameters.
const MAX_QUERY_TEXT: usize = 128;
/// Replacement for the value of a sensitive query parameter.
pub const REDACTED: &str = "***";

/// Whether a query parameter name usually carries a credential.
fn is_sensitive_param(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "token",
        "secret",
        "pass",
        "pwd",
        "key",
        "sig",
        "auth",
        "credential",
    ]
    .iter()
    .any(|needle| key.contains(needle))
}

/// Parses a raw query string into the parameters kept in a session. Percent-decoding is
/// left out on purpose (the text is only displayed). Values of credential-like parameters
/// (`token`, `password`, `key`, `sig`, ...) are replaced by [`REDACTED`], and both the number
/// of parameters and their length are capped.
#[must_use]
pub fn sanitize_query(raw: &str) -> Vec<(String, String)> {
    let cut = |text: &str| text.chars().take(MAX_QUERY_TEXT).collect::<String>();
    raw.split('&')
        .filter(|pair| !pair.is_empty())
        .take(MAX_QUERY_PARAMS)
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = if is_sensitive_param(key) && !value.is_empty() {
                REDACTED.to_owned()
            } else {
                cut(value)
            };
            (cut(key), value)
        })
        .collect()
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
    /// How the client receives the stream.
    pub protocol: SessionProtocol,
    /// Protocol specific peer details: the SRT stream id and peer version, for example.
    pub peer_info: Option<String>,
    /// The authenticated user, if the access policy knows one.
    pub user: Option<String>,
    /// Query parameters of the request, already passed through [`sanitize_query`].
    pub query: Vec<(String, String)>,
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
    country: Option<String>,
    user_agent: Option<String>,
    protocol: SessionProtocol,
    peer_info: Option<String>,
    user: Option<String>,
    query: Vec<(String, String)>,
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
    /// When the session was first asked to end.
    closed_at: OnceLock<SystemTime>,
    /// When the client really went away, if the output knows better than the moment the
    /// session was dropped (a request-based session ends at its last request).
    ended_hint: OnceLock<SystemTime>,
    /// Set once the end of the session went to the observer.
    reported: AtomicBool,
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

    /// Country of the client address (ISO 3166-1 alpha-2, upper case), when a GeoIP lookup
    /// is installed ([`SessionRegistry::set_country_lookup`]) and knows the address.
    pub fn country(&self) -> Option<&str> {
        self.country.as_deref()
    }

    /// Client `User-Agent`.
    pub fn user_agent(&self) -> Option<&str> {
        self.user_agent.as_deref()
    }

    /// How the client receives the stream.
    pub fn protocol(&self) -> SessionProtocol {
        self.protocol
    }

    /// Protocol specific peer details (SRT stream id, peer version).
    pub fn peer_info(&self) -> Option<&str> {
        self.peer_info.as_deref()
    }

    /// The authenticated user.
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// Sanitised query parameters of the request.
    pub fn query(&self) -> &[(String, String)] {
        &self.query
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
        if self.reason.set(reason.into()).is_ok() {
            let _ = self.closed_at.set(SystemTime::now());
        }
        self.cancel.cancel();
    }

    /// Says when the client really went away. Outputs without a connection (HLS, DASH) call
    /// this with the time of the last request, so the recorded end of the session is not
    /// the later moment the idle sweep noticed it. The first call wins.
    pub fn set_ended_at(&self, at: SystemTime) {
        let _ = self.ended_hint.set(at);
    }

    /// The end of the session as it is recorded: the hint of [`Session::set_ended_at`], else
    /// the moment it was asked to end, else now; never before the start nor in the future.
    #[must_use]
    pub fn ended_at(&self) -> SystemTime {
        let now = SystemTime::now();
        self.ended_hint
            .get()
            .or_else(|| self.closed_at.get())
            .copied()
            .unwrap_or(now)
            .min(now)
            .max(self.started_at)
    }

    /// The stable end reason of the session (one of [`END_REASONS`]).
    #[must_use]
    pub fn end_reason(&self) -> &'static str {
        end_reason(self.close_reason(), self.is_closed())
    }

    /// What the observer is told when the session ends.
    fn end(&self) -> SessionEnd {
        let ended_at = self.ended_at();
        let mut snapshot = self.snapshot();
        snapshot.age = ended_at.duration_since(self.started_at).unwrap_or_default();
        SessionEnd {
            snapshot,
            ended_at,
            reason: self.end_reason(),
        }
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
            country: self.country.clone(),
            user_agent: self.user_agent.clone(),
            protocol: self.protocol,
            peer_info: self.peer_info.clone(),
            user: self.user.clone(),
            query: self.query.clone(),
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
    /// Country of the client address (ISO 3166-1 alpha-2), when known.
    pub country: Option<String>,
    /// Client `User-Agent`.
    pub user_agent: Option<String>,
    /// How the client receives the stream.
    pub protocol: SessionProtocol,
    /// Protocol specific peer details.
    pub peer_info: Option<String>,
    /// The authenticated user.
    pub user: Option<String>,
    /// Sanitised query parameters.
    pub query: Vec<(String, String)>,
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

/// A session that ended: what it was and how it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnd {
    /// The session as it was at its end; `age` is its duration.
    pub snapshot: SessionSnapshot,
    /// When the client went away (see [`Session::ended_at`]).
    pub ended_at: SystemTime,
    /// One of [`END_REASONS`].
    pub reason: &'static str,
}

/// Told about every session that opens and ends, in the thread that does it. Implementations
/// must not block (the datapath of an output can be the caller): queue the work elsewhere.
pub trait SessionObserver: Send + Sync + fmt::Debug + 'static {
    /// A session was opened.
    fn opened(&self, session: &Session);
    /// A session ended (its guard was dropped, or the server shut down).
    fn ended(&self, end: &SessionEnd);
}

struct Inner {
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<SessionId, Arc<Session>>>,
    access: AccessGate,
    observer: ArcSwap<Option<Arc<dyn SessionObserver>>>,
    /// Further observers ([`SessionRegistry::add_observer`]), told after `observer`.
    extra: ArcSwap<Vec<Arc<dyn SessionObserver>>>,
    country: ArcSwap<Option<CountryLookup>>,
}

/// Finds the country of a client address (GeoIP). Called once per session, when it opens: it
/// must answer from memory and never block.
pub type CountryLookup = Arc<dyn Fn(IpAddr) -> Option<String> + Send + Sync>;

impl Default for Inner {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            sessions: Mutex::default(),
            access: AccessGate::default(),
            observer: ArcSwap::from_pointee(None),
            extra: ArcSwap::from_pointee(Vec::new()),
            country: ArcSwap::from_pointee(None),
        }
    }
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("sessions", &self.lock().len())
            .finish_non_exhaustive()
    }
}

impl Inner {
    /// Tells the observer that `session` ended, once.
    fn report(&self, session: &Session) {
        if session.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        let main = (**self.observer.load()).clone();
        let extra = self.extra.load();
        if main.is_none() && extra.is_empty() {
            return;
        }
        let end = session.end();
        if let Some(observer) = main {
            observer.ended(&end);
        }
        for observer in extra.iter() {
            observer.ended(&end);
        }
    }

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

    /// The access gate every output that records sessions here asks before admitting a
    /// client. It admits everybody until a policy is installed with [`AccessGate::set`].
    pub fn access(&self) -> &AccessGate {
        &self.inner.access
    }

    /// Installs the observer that is told about every session that opens and ends. It
    /// replaces an earlier one; sessions already open are reported when they end.
    pub fn set_observer(&self, observer: Arc<dyn SessionObserver>) {
        self.inner.observer.store(Arc::new(Some(observer)));
    }

    /// Adds an observer that is told about every session that opens and ends, next to the
    /// one of [`SessionRegistry::set_observer`] (which it does not replace). Observers are
    /// never removed.
    // Taken by value like `set_observer`; `rcu` may run the closure more than once, so it
    // clones the `Arc` instead of moving it.
    #[allow(clippy::needless_pass_by_value)]
    pub fn add_observer(&self, observer: Arc<dyn SessionObserver>) {
        self.inner.extra.rcu(|list| {
            let mut list = Vec::clone(list);
            list.push(Arc::clone(&observer));
            list
        });
    }

    /// Installs the lookup that gives every session that opens afterwards its country
    /// ([`Session::country`]). It replaces an earlier one.
    pub fn set_country_lookup(&self, lookup: CountryLookup) {
        self.inner.country.store(Arc::new(Some(lookup)));
    }

    /// Ends the story of every session that is still open: each gets `reason` (when it has no
    /// reason yet) and is reported to the observer now, instead of when its task notices.
    /// Used at shutdown, so no running session is lost from the records.
    pub fn finish_all(&self, reason: &str) -> usize {
        let open = self.list();
        for session in &open {
            session.close(reason);
            self.inner.report(session);
        }
        open.len()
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
        let country = match (&**self.inner.country.load(), new.remote) {
            (Some(lookup), Some(remote)) => lookup(remote.ip()),
            _ => None,
        };
        let session = Arc::new(Session {
            id,
            stream: new.stream,
            output: new.output,
            remote: new.remote,
            country,
            user_agent: new.user_agent,
            protocol: new.protocol,
            peer_info: new.peer_info,
            user: new.user,
            query: new.query,
            started: Instant::now(),
            started_at: SystemTime::now(),
            bytes_sent: Counter::default(),
            chunks_sent: Counter::default(),
            lag_events: Counter::default(),
            dropped_chunks: Counter::default(),
            cancel: new.parent_cancel.child_token(),
            reason: OnceLock::new(),
            closed_at: OnceLock::new(),
            ended_hint: OnceLock::new(),
            reported: AtomicBool::new(false),
        });
        sessions.insert(id, Arc::clone(&session));
        drop(sessions);
        if let Some(observer) = (**self.inner.observer.load()).clone() {
            observer.opened(&session);
        }
        for observer in self.inner.extra.load().iter() {
            observer.opened(&session);
        }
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

    /// Asks every session to end; returns how many there were.
    pub fn close_all(&self, reason: &str) -> usize {
        let sessions = self.list();
        for s in &sessions {
            s.close(reason);
        }
        sessions.len()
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
        // Report before leaving the registry: an empty registry then means every ended
        // session has already been handed to the observer, so a reader that waits for the
        // registry to drain and then flushes the record writer cannot miss a record.
        self.inner.report(&self.session);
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
            protocol: SessionProtocol::HttpTs,
            peer_info: None,
            user: None,
            query: Vec::new(),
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
    fn sessions_get_their_country_from_the_lookup_when_they_open() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        // Without a lookup: no country.
        let before = reg.open(new("s1", "o1", &root), None).unwrap();
        assert_eq!(before.session().country(), None);
        reg.set_country_lookup(Arc::new(|ip: IpAddr| {
            ip.is_loopback().then(|| "NL".to_owned())
        }));
        let nl = reg.open(new("s1", "o1", &root), None).unwrap();
        assert_eq!(nl.session().country(), Some("NL"));
        assert_eq!(
            reg.snapshots().last().unwrap().country.as_deref(),
            Some("NL")
        );
        // A client without an address, or one the lookup does not know, has none.
        let mut no_addr = new("s1", "o1", &root);
        no_addr.remote = None;
        assert_eq!(reg.open(no_addr, None).unwrap().session().country(), None);
        let mut abroad = new("s1", "o1", &root);
        abroad.remote = Some("203.0.113.9:5000".parse().unwrap());
        assert_eq!(reg.open(abroad, None).unwrap().session().country(), None);
        // The session that opened earlier keeps what it had.
        assert_eq!(before.session().country(), None);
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

    /// Remembers what it is told.
    #[derive(Debug, Default)]
    struct Log {
        opened: Mutex<Vec<u64>>,
        ended: Mutex<Vec<SessionEnd>>,
    }

    impl SessionObserver for Log {
        fn opened(&self, session: &Session) {
            self.opened.lock().unwrap().push(session.id().get());
        }
        fn ended(&self, end: &SessionEnd) {
            self.ended.lock().unwrap().push(end.clone());
        }
    }

    #[test]
    fn added_observers_hear_starts_and_ends_next_to_the_main_one() {
        let reg = SessionRegistry::new();
        let main = Arc::new(Log::default());
        let extra = Arc::new(Log::default());
        reg.add_observer(extra.clone());
        reg.set_observer(main.clone());
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let id = a.session().id().get();
        drop(a);
        for log in [&main, &extra] {
            assert_eq!(*log.opened.lock().unwrap(), [id]);
            assert_eq!(log.ended.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn the_observer_hears_every_start_and_end_once_with_a_stable_reason() {
        let reg = SessionRegistry::new();
        let log = Arc::new(Log::default());
        reg.set_observer(log.clone());
        let root = CancellationToken::new();

        // Dropped without any close: the client went away.
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        a.session().bytes_sent.add(42);
        // Closed with a reason that is mapped onto the stable ones.
        let b = reg.open(new("s1", "o1", &root), None).unwrap();
        b.session().close("multiplex removed from the config");
        // Closed by an administrator.
        let c = reg.open(new("s2", "o1", &root), None).unwrap();
        reg.close(c.session().id(), REASON_ADMIN);
        let ids = [
            a.session().id().get(),
            b.session().id().get(),
            c.session().id().get(),
        ];
        drop(a);
        drop(b);
        drop(c);
        assert_eq!(*log.opened.lock().unwrap(), ids);
        let ended = log.ended.lock().unwrap().clone();
        let reasons: Vec<_> = ended.iter().map(|e| e.reason).collect();
        assert_eq!(
            reasons,
            ["client_closed", "stream_stopped", "closed_by_admin"]
        );
        assert_eq!(ended[0].snapshot.bytes_sent, 42);
        assert!(ended[0].ended_at >= ended[0].snapshot.started_at);
        assert_eq!(
            ended[0].snapshot.age,
            ended[0]
                .ended_at
                .duration_since(ended[0].snapshot.started_at)
                .unwrap()
        );
    }

    #[test]
    fn a_parent_that_stops_is_a_stopped_stream_and_unknown_reasons_are_other() {
        let reg = SessionRegistry::new();
        let log = Arc::new(Log::default());
        reg.set_observer(log.clone());
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let b = reg.open(new("s1", "o1", &root), None).unwrap();
        b.session().close("something new");
        root.cancel();
        drop(a);
        drop(b);
        let reasons: Vec<_> = log.ended.lock().unwrap().iter().map(|e| e.reason).collect();
        assert_eq!(reasons, ["stream_stopped", "other"]);
        for reason in END_REASONS {
            assert_eq!(end_reason(Some(reason), false), reason);
        }
        assert_eq!(
            end_reason(Some("server shutting down"), false),
            REASON_SHUTDOWN
        );
    }

    #[test]
    fn finish_all_reports_open_sessions_as_shutdown_and_the_later_drop_adds_nothing() {
        let reg = SessionRegistry::new();
        let log = Arc::new(Log::default());
        reg.set_observer(log.clone());
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let b = reg.open(new("s2", "o1", &root), None).unwrap();
        // One session already had its own reason; that one stays.
        b.session().close(REASON_SLOW_CONSUMER);
        assert_eq!(reg.finish_all(REASON_SHUTDOWN), 2);
        assert_eq!(log.ended.lock().unwrap().len(), 2);
        drop(a);
        drop(b);
        let ended = log.ended.lock().unwrap().clone();
        assert_eq!(ended.len(), 2);
        let mut reasons: Vec<_> = ended.iter().map(|e| e.reason).collect();
        reasons.sort_unstable();
        assert_eq!(reasons, ["shutdown", "slow_consumer"]);
    }

    #[test]
    fn a_request_based_session_can_say_when_it_really_ended() {
        let reg = SessionRegistry::new();
        let log = Arc::new(Log::default());
        reg.set_observer(log.clone());
        let root = CancellationToken::new();
        let a = reg.open(new("s1", "o1", &root), None).unwrap();
        let started = a.session().started_at();
        a.session()
            .set_ended_at(started - Duration::from_secs(3600));
        // A hint before the start is cut to the start, one in the future to now.
        let b = reg.open(new("s1", "o1", &root), None).unwrap();
        b.session()
            .set_ended_at(SystemTime::now() + Duration::from_secs(3600));
        drop(a);
        drop(b);
        let ended = log.ended.lock().unwrap().clone();
        assert_eq!(ended[0].ended_at, started);
        assert_eq!(ended[0].snapshot.age, Duration::ZERO);
        assert!(ended[1].ended_at <= SystemTime::now());
    }

    #[test]
    fn query_keeps_plain_values_and_redacts_credentials() {
        let q = sanitize_query("quality=hd&token=abc123&Password=x&flag&empty_token=");
        assert_eq!(
            q,
            vec![
                ("quality".into(), "hd".into()),
                ("token".into(), REDACTED.into()),
                ("Password".into(), REDACTED.into()),
                ("flag".into(), String::new()),
                ("empty_token".into(), String::new()),
            ]
        );
    }

    #[test]
    fn query_is_capped() {
        let many = (0..40)
            .map(|n| format!("k{n}=v"))
            .collect::<Vec<_>>()
            .join("&");
        assert_eq!(sanitize_query(&many).len(), MAX_QUERY_PARAMS);
        let long = format!("a={}", "x".repeat(1000));
        assert_eq!(sanitize_query(&long)[0].1.len(), MAX_QUERY_TEXT);
    }
}
