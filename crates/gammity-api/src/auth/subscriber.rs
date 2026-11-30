//! The `subscribers` access backend (AD-32): play clients log in as a subscriber of the
//! subscriber store (`?username=&password=`, also `user`/`password`, or `u=` and `s=` in an
//! SRT stream id) and are held to its rules and its connection limit.
//!
//! The check, in order (first refusal wins), after the steps of the play policy that come
//! before a backend (revoked tokens, address lists, country rules, `require`):
//!
//! 1. a failed-credential block of the client address (`too_many_failed_attempts`);
//! 2. credentials present (`credentials_required`, 401);
//! 3. the username exists and the password matches, compared in constant time over SHA-256
//!    digests; an unknown user and a wrong password give the same answer
//!    (`invalid_credentials`, 401) after the same work, and both count against the address;
//! 4. `enabled` (`disabled`), not expired (`expired`), the address in `allowed_ips`
//!    (`ip_not_allowed`), the user agent in `allowed_user_agents` (`user_agent_not_allowed`);
//! 5. the stream is in one of the subscriber's packages, or it holds `"*"` (`not_entitled`);
//! 6. the connection limit (`too_many_connections`).
//!
//! Refusals after step 3 are 403. Every reason is one of [`DENIAL_REASONS`]; none says
//! whether a username exists. The admitted session's user is the username; the password is
//! never logged, recorded or counted anywhere.
//!
//! ## Connection limit
//!
//! A client admission reserves a slot of the subscriber's [`ConnectionLimiter`] under a
//! client key: one per connection for HTTP-TS and SRT, and the client key of the segmented
//! outputs for HLS and DASH (the request's `token`, else address plus user agent, per
//! output), so a player fetching playlists and segments holds one slot. The session that
//! opens next confirms the slot (through a [`SessionObserver`]); its end releases it; a
//! reservation that no session confirms lapses after [`RESERVATION_TTL`].
//! At the limit, `subscribers.on_limit` refuses the new client (`deny`) or closes the oldest
//! session of the subscriber (`kick_oldest`, close reason `access_revoked`); a kicked client
//! key is refused for [`KICK_LINGER`] so that a polling HLS player cannot kick back.
//! Probing requests ([`AccessRequest::probe`]: playlist filtering, previews, `HEAD`), re-checks
//! and XMLTV exports never take a slot.
//!
//! ## Re-checks
//!
//! Admissions carry `recheck = subscribers.recheck_s`, so expiry and every other change
//! reach running sessions. A committed store change that touches what the check reads
//! (password, username, `enabled`, expiry, address or user agent rules, packages, or a
//! delete) re-checks that subscriber's sessions at once ([`SubscriberAccess::spawn_watcher`]).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use gammity_config::model::{Config, OnLimit};
use gammity_core::access::{AccessProtocol, AccessRequest, Decision, REASON_ACCESS_REVOKED};
use gammity_core::session::{REASON_ADMIN, SessionEnd, SessionId};
use gammity_core::{Session, SessionObserver, SessionRegistry};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::backend::percent_decode;
use super::crypto::{ct_eq, sha256, sha256_hex};
use super::rate_limit::LoginLimiter;
use crate::subscribers::{
    Admission, ConnectionLimiter, RESERVATION_TTL, Subscriber, SubscriberChange, SubscriberSlot,
    SubscriberStore, store::unix_now,
};

/// No credentials in the request (401).
pub const REASON_CREDENTIALS_REQUIRED: &str = "credentials_required";
/// Unknown username or wrong password (401); the two are never told apart.
pub const REASON_INVALID_CREDENTIALS: &str = "invalid_credentials";
/// The client address failed too many credential checks recently.
pub const REASON_RATE_LIMITED: &str = "too_many_failed_attempts";
/// The subscriber is disabled.
pub const REASON_DISABLED: &str = "disabled";
/// The subscriber's `expires_at` has passed.
pub const REASON_EXPIRED: &str = "expired";
/// The client address is not in the subscriber's `allowed_ips`.
pub const REASON_IP_NOT_ALLOWED: &str = "ip_not_allowed";
/// The user agent is not in the subscriber's `allowed_user_agents`.
pub const REASON_USER_AGENT_NOT_ALLOWED: &str = "user_agent_not_allowed";
/// The stream is in none of the subscriber's packages (or the client is a publisher).
pub const REASON_NOT_ENTITLED: &str = "not_entitled";
/// The subscriber is at its connection limit (`on_limit: deny`, or a kicked client).
pub const REASON_TOO_MANY_CONNECTIONS: &str = "too_many_connections";
/// The subscriber store is not open (`subscribers.enabled` is off).
pub const REASON_UNAVAILABLE: &str = "subscribers_unavailable";

/// Every refusal reason of the backend, the label values of its denial counter.
pub const DENIAL_REASONS: [&str; 10] = [
    REASON_CREDENTIALS_REQUIRED,
    REASON_INVALID_CREDENTIALS,
    REASON_RATE_LIMITED,
    REASON_DISABLED,
    REASON_EXPIRED,
    REASON_IP_NOT_ALLOWED,
    REASON_USER_AGENT_NOT_ALLOWED,
    REASON_NOT_ENTITLED,
    REASON_TOO_MANY_CONNECTIONS,
    REASON_UNAVAILABLE,
];

/// How long a client key whose session was closed by `kick_oldest` is refused.
pub const KICK_LINGER: Duration = Duration::from_secs(60);
/// How long an unconfirmed admission waits for its session (longer than the limiter's TTL,
/// so a late session still finds it and takes a new slot).
const PENDING_TTL: Duration = Duration::from_secs(2 * RESERVATION_TTL.as_secs());
/// Hashed in place of the stored password for an unknown username, so both outcomes do the
/// same work.
const DUMMY_PASSWORD: &str = "gammity-no-such-subscriber-000000";
/// How often the watcher sweeps lapsed reservations and looks for a replaced store.
const SWEEP_EVERY: Duration = Duration::from_secs(1);

/// The subscriber backend's state: the connection limiter, the admissions waiting for their
/// session, the sessions holding a slot, the failed-credential limiter and the denial
/// counters. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct SubscriberAccess {
    inner: Arc<Inner>,
}

struct Inner {
    slot: OnceLock<SubscriberSlot>,
    sessions: OnceLock<SessionRegistry>,
    limiter: ConnectionLimiter,
    failures: LoginLimiter,
    state: Mutex<State>,
    denials: [AtomicU64; DENIAL_REASONS.len()],
    next_connection: AtomicU64,
}

#[derive(Default)]
struct State {
    /// Admissions waiting for their session, per subscriber id.
    pending: HashMap<u64, Vec<Pending>>,
    /// Sessions holding a slot.
    tracked: HashMap<SessionId, Tracked>,
    /// Client keys whose session `kick_oldest` closed, until when they are refused.
    kicked: HashMap<(u64, String), Instant>,
}

/// An admitted client whose session has not opened yet.
struct Pending {
    key: String,
    request: AccessRequest,
    since: Instant,
    on_limit: OnLimit,
    /// Its slot was taken by `kick_oldest` before the session opened.
    kicked: bool,
}

/// A session holding a slot. `request` is kept for immediate re-checks (it holds the
/// credentials; never log it).
struct Tracked {
    subscriber: u64,
    key: String,
    request: AccessRequest,
}

impl std::fmt::Debug for SubscriberAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriberAccess")
            .field("connections", &self.connections())
            .finish_non_exhaustive()
    }
}

impl Default for SubscriberAccess {
    fn default() -> Self {
        Self::new()
    }
}

impl SubscriberAccess {
    /// A backend state that refuses everybody until [`SubscriberAccess::attach`] gives it
    /// the store slot and the session registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                slot: OnceLock::new(),
                sessions: OnceLock::new(),
                limiter: ConnectionLimiter::default(),
                failures: LoginLimiter::default(),
                state: Mutex::new(State::default()),
                denials: std::array::from_fn(|_| AtomicU64::new(0)),
                next_connection: AtomicU64::new(0),
            }),
        }
    }

    /// Connects the backend to the store slot and to the sessions it limits (once; later
    /// calls are ignored). Registers the observer that confirms and releases slots.
    pub fn attach(&self, slot: SubscriberSlot, sessions: &SessionRegistry) {
        if self.inner.slot.set(slot).is_err() || self.inner.sessions.set(sessions.clone()).is_err()
        {
            return;
        }
        sessions.add_observer(Arc::new(Observer {
            access: Arc::downgrade(&self.inner),
        }));
    }

    /// The open subscriber store, if `subscribers.enabled` is on and the backend is attached.
    #[must_use]
    pub fn store(&self) -> Option<Arc<SubscriberStore>> {
        self.inner.slot.get().and_then(SubscriberSlot::get)
    }

    /// The sessions of subscriber `id` that hold a connection slot right now.
    #[must_use]
    pub fn session_ids(&self, id: u64) -> Vec<SessionId> {
        let mut ids: Vec<SessionId> = self
            .lock()
            .tracked
            .iter()
            .filter(|(_, t)| t.subscriber == id)
            .map(|(sid, _)| *sid)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Closes every session of subscriber `id` (reason `closed_by_admin`); the client may
    /// connect again. Returns how many sessions were closed.
    pub fn kick_subscriber(&self, id: u64) -> usize {
        let Some(sessions) = self.inner.sessions.get() else {
            return 0;
        };
        self.session_ids(id)
            .into_iter()
            .filter(|sid| sessions.close(*sid, REASON_ADMIN))
            .count()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.lock()
    }

    /// The connection limiter (slot counts per subscriber).
    #[must_use]
    pub fn limiter(&self) -> &ConnectionLimiter {
        &self.inner.limiter
    }

    /// Slots held right now, over every subscriber.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.inner.limiter.counts().values().sum()
    }

    /// Refused admissions per reason, in the order of [`DENIAL_REASONS`].
    #[must_use]
    pub fn denials(&self) -> [(&'static str, u64); DENIAL_REASONS.len()] {
        std::array::from_fn(|i| {
            (
                DENIAL_REASONS[i],
                self.inner.denials[i].load(Ordering::Relaxed),
            )
        })
    }

    /// The decision about `request` for a stream in `stream_packages`, under the
    /// `subscribers` settings and the login rate limit of `config`. O(1) apart from the
    /// subscriber's own slots; no I/O.
    #[must_use]
    pub fn decide(
        &self,
        request: &AccessRequest,
        stream_packages: &[String],
        config: &Config,
    ) -> Decision {
        let decision = self.check(request, stream_packages, config, Instant::now());
        if !decision.allow
            && !request.recheck
            && !request.probe
            && let Some(i) = decision
                .reason
                .as_deref()
                .and_then(|r| DENIAL_REASONS.iter().position(|d| *d == r))
        {
            self.inner.denials[i].fetch_add(1, Ordering::Relaxed);
        }
        decision
    }

    fn check(
        &self,
        request: &AccessRequest,
        stream_packages: &[String],
        config: &Config,
        now: Instant,
    ) -> Decision {
        if request.protocol.is_publish() {
            return Decision::forbidden(REASON_NOT_ENTITLED);
        }
        let Some(store) = self.store() else {
            return Decision::forbidden(REASON_UNAVAILABLE);
        };
        let ip = request.ip.map(|ip| ip.to_canonical());
        let rate_limit = config.auth.login_rate_limit;
        if !request.recheck
            && let Some(ip) = ip
            && self.inner.failures.check(ip, now).is_err()
        {
            return Decision::forbidden(REASON_RATE_LIMITED);
        }
        let Some((username, password)) = credentials(request) else {
            return Decision::unauthorized(REASON_CREDENTIALS_REQUIRED);
        };
        let Some(subscriber) = authenticate(&store, &username, &password) else {
            if !request.recheck
                && let Some(ip) = ip
                && let Ok(at) = self.inner.failures.reserve(ip, rate_limit, now)
            {
                self.inner.failures.failure(ip, rate_limit, at, now);
            }
            tracing::debug!(
                stream = %request.stream,
                protocol = %request.protocol,
                client = ?ip,
                "subscriber credentials refused"
            );
            return Decision::unauthorized(REASON_INVALID_CREDENTIALS);
        };
        let unix = unix_now();
        if let Some(reason) = rule_refusal(&subscriber, request, ip, stream_packages, unix) {
            return Decision::forbidden(reason);
        }
        if !request.recheck && !request.probe && request.protocol != AccessProtocol::Epg {
            if let Err(reason) =
                self.reserve(&subscriber, request, config.subscribers.on_limit, now)
            {
                return Decision::forbidden(reason);
            }
            store.touch(subscriber.id, unix);
        }
        Decision::allow(Some(subscriber.username.clone()))
    }

    /// Takes a slot of `subscriber` for the client of `request` and records the admission
    /// for the session that follows.
    fn reserve(
        &self,
        subscriber: &Subscriber,
        request: &AccessRequest,
        on_limit: OnLimit,
        now: Instant,
    ) -> Result<(), &'static str> {
        let key = self.client_key(request);
        let id = subscriber.id;
        let mut close = Vec::new();
        {
            let mut state = self.lock();
            let kicked_key = (id, key.clone());
            if let Some(until) = state.kicked.get(&kicked_key) {
                if *until > now {
                    return Err(REASON_TOO_MANY_CONNECTIONS);
                }
                state.kicked.remove(&kicked_key);
            }
            let admission =
                self.inner
                    .limiter
                    .reserve(id, &key, subscriber.max_connections, on_limit, now);
            match admission {
                Admission::Refused => return Err(REASON_TOO_MANY_CONNECTIONS),
                Admission::AlreadyHeld => {
                    // Another request of a client that holds a slot (HLS, DASH).
                    let known = state
                        .tracked
                        .values()
                        .any(|t| t.subscriber == id && t.key == key)
                        || state
                            .pending
                            .get(&id)
                            .is_some_and(|p| p.iter().any(|e| e.key == key));
                    if known {
                        return Ok(());
                    }
                }
                Admission::Admitted => {}
                Admission::Kicked(old) => {
                    if let Some(session) = state.kick(id, &old, now) {
                        close.push(session);
                    }
                }
            }
            let entries = state.pending.entry(id).or_default();
            entries.retain(|e| now.saturating_duration_since(e.since) < PENDING_TTL);
            entries.push(Pending {
                key,
                request: request.clone(),
                since: now,
                on_limit,
                kicked: false,
            });
        }
        self.close_sessions(&close);
        Ok(())
    }

    /// The limiter key of the client of `request`: per connection for HTTP-TS and SRT, the
    /// segmented outputs' client key for HLS and DASH.
    fn client_key(&self, r: &AccessRequest) -> String {
        match r.protocol {
            AccessProtocol::Hls | AccessProtocol::Dash => {
                let who = match r.token.as_deref().filter(|t| !t.is_empty()) {
                    // Only a digest of the token is kept.
                    Some(token) => format!("t:{}", &sha256_hex(token.as_bytes())[..32]),
                    None => format!(
                        "a:{}|{}",
                        r.ip.map(|ip| ip.to_canonical().to_string())
                            .unwrap_or_default(),
                        r.user_agent.as_deref().unwrap_or_default()
                    ),
                };
                format!("{}|{}|{}|{who}", r.protocol, r.stream, r.output)
            }
            _ => format!(
                "c:{}",
                self.inner.next_connection.fetch_add(1, Ordering::Relaxed)
            ),
        }
    }

    fn close_sessions(&self, ids: &[SessionId]) {
        let Some(sessions) = self.inner.sessions.get() else {
            return;
        };
        for id in ids {
            sessions.close(*id, REASON_ACCESS_REVOKED);
        }
    }

    /// Re-checks every session of subscriber `id` now (through the access gate, as a
    /// periodic re-check would) and closes those that are refused; returns how many closed.
    pub async fn recheck_subscriber(&self, id: u64) -> usize {
        let requests: Vec<(SessionId, AccessRequest)> = self
            .lock()
            .tracked
            .iter()
            .filter(|(_, t)| t.subscriber == id)
            .map(|(sid, t)| (*sid, t.request.clone()))
            .collect();
        self.recheck(requests).await
    }

    /// Re-checks every session that holds a slot; returns how many closed.
    pub async fn recheck_all(&self) -> usize {
        let requests: Vec<(SessionId, AccessRequest)> = self
            .lock()
            .tracked
            .iter()
            .map(|(sid, t)| (*sid, t.request.clone()))
            .collect();
        self.recheck(requests).await
    }

    async fn recheck(&self, requests: Vec<(SessionId, AccessRequest)>) -> usize {
        let Some(sessions) = self.inner.sessions.get() else {
            return 0;
        };
        let mut closed = 0;
        for (sid, mut request) in requests {
            request.recheck = true;
            request.session_id = Some(sid.get());
            let decision = sessions.access().decide(&request).await;
            if !decision.allow && sessions.close(sid, REASON_ACCESS_REVOKED) {
                tracing::info!(
                    stream = %request.stream,
                    session = sid.get(),
                    reason = decision.reason.as_deref().unwrap_or("refused"),
                    "subscriber changed; closing the session"
                );
                closed += 1;
            }
        }
        closed
    }

    /// Drops lapsed reservations, admissions that never got a session and expired kick
    /// marks.
    pub fn sweep(&self, now: Instant) {
        self.inner.limiter.sweep(now);
        let mut state = self.lock();
        state.pending.retain(|_, entries| {
            entries.retain(|e| now.saturating_duration_since(e.since) < PENDING_TTL);
            !entries.is_empty()
        });
        state.kicked.retain(|_, until| *until > now);
    }

    /// Follows the store in the slot until `cancel`: re-checks a subscriber's sessions when
    /// a committed change touches what the check reads (every session when changes were
    /// missed, or the store was replaced), and sweeps lapsed reservations every second.
    pub fn spawn_watcher(&self, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
        let access = self.clone();
        tokio::spawn(async move {
            let mut current: Option<Arc<SubscriberStore>> = None;
            let mut changes: Option<broadcast::Receiver<SubscriberChange>> = None;
            let mut tick = tokio::time::interval(SWEEP_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = tick.tick() => {
                        access.sweep(Instant::now());
                        let now = access.store();
                        let same = match (&current, &now) {
                            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                            (None, None) => true,
                            _ => false,
                        };
                        if !same {
                            let replaced = current.is_some();
                            changes = now.as_ref().map(|s| s.changes());
                            current = now;
                            if replaced {
                                access.recheck_all().await;
                            }
                        }
                    }
                    change = next_change(&mut changes) => match change {
                        Ok(change) => {
                            if affects_access(&change) {
                                access.recheck_subscriber(change.id).await;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            access.recheck_all().await;
                        }
                        Err(broadcast::error::RecvError::Closed) => changes = None,
                    },
                }
            }
        })
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session of a subscriber opened: confirm the slot of the admission it belongs to.
    fn opened(&self, session: &Session) {
        let Some(user) = session.user() else {
            return;
        };
        if self.lock().pending.is_empty() {
            return;
        }
        let Some(store) = self.slot.get().and_then(SubscriberSlot::get) else {
            return;
        };
        let Some(subscriber) = store.by_username(user) else {
            return;
        };
        let id = subscriber.id;
        let now = Instant::now();
        let protocol = session.protocol().as_str();
        let ip = session.remote().map(|a| a.ip().to_canonical());
        let mut close = Vec::new();
        {
            let mut state = self.lock();
            let Some(entries) = state.pending.get_mut(&id) else {
                return;
            };
            let Some(index) = entries.iter().position(|e| {
                e.request.stream == *session.stream()
                    && e.request.output == *session.output()
                    && e.request.protocol.as_str() == protocol
                    && e.request.ip.map(|ip| ip.to_canonical()) == ip
                    && e.request.user_agent.as_deref() == session.user_agent()
            }) else {
                return;
            };
            let entry = entries.remove(index);
            if entries.is_empty() {
                state.pending.remove(&id);
            }
            let held = !entry.kicked
                && (self.limiter.confirm(id, &entry.key)
                    || self.retake(&mut state, &subscriber, &entry, now, &mut close));
            if held {
                state.tracked.insert(
                    session.id(),
                    Tracked {
                        subscriber: id,
                        key: entry.key,
                        request: entry.request,
                    },
                );
            } else {
                close.push(session.id());
            }
        }
        if let Some(sessions) = self.sessions.get() {
            for sid in close {
                sessions.close(sid, REASON_ACCESS_REVOKED);
            }
        }
    }

    /// The reservation of `entry` lapsed before its session opened: take a slot now.
    fn retake(
        &self,
        state: &mut State,
        subscriber: &Subscriber,
        entry: &Pending,
        now: Instant,
        close: &mut Vec<SessionId>,
    ) -> bool {
        let admission = self.limiter.reserve(
            subscriber.id,
            &entry.key,
            subscriber.max_connections,
            entry.on_limit,
            now,
        );
        match admission {
            Admission::Refused => false,
            Admission::Admitted | Admission::AlreadyHeld => {
                self.limiter.confirm(subscriber.id, &entry.key)
            }
            Admission::Kicked(old) => {
                if let Some(sid) = state.kick(subscriber.id, &old, now) {
                    close.push(sid);
                }
                self.limiter.confirm(subscriber.id, &entry.key)
            }
        }
    }

    /// A session ended: free its slot.
    fn ended(&self, end: &SessionEnd) {
        let mut state = self.lock();
        if state.tracked.is_empty() {
            return;
        }
        if let Some(t) = state.tracked.remove(&end.snapshot.id) {
            self.limiter.release(t.subscriber, &t.key);
        }
    }
}

impl State {
    /// `kick_oldest` took the slot of client `key` of subscriber `id`: remember the key, and
    /// return its session to close (or mark its waiting admission).
    fn kick(&mut self, id: u64, key: &str, now: Instant) -> Option<SessionId> {
        self.kicked.insert((id, key.to_owned()), now + KICK_LINGER);
        let session = self
            .tracked
            .iter()
            .find(|(_, t)| t.subscriber == id && t.key == key)
            .map(|(sid, _)| *sid);
        if let Some(sid) = session {
            // Its end must not release a slot the same key may hold again later.
            self.tracked.remove(&sid);
            return Some(sid);
        }
        if let Some(entry) = self
            .pending
            .get_mut(&id)
            .and_then(|entries| entries.iter_mut().find(|e| e.key == key))
        {
            entry.kicked = true;
        }
        None
    }
}

/// Confirms and releases slots as sessions open and end. Holds the backend weakly (the
/// registry keeps its observers forever).
struct Observer {
    access: Weak<Inner>,
}

impl std::fmt::Debug for Observer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubscriberObserver")
    }
}

impl SessionObserver for Observer {
    fn opened(&self, session: &Session) {
        if let Some(inner) = self.access.upgrade() {
            inner.opened(session);
        }
    }

    fn ended(&self, end: &SessionEnd) {
        if let Some(inner) = self.access.upgrade() {
            inner.ended(end);
        }
    }
}

async fn next_change(
    changes: &mut Option<broadcast::Receiver<SubscriberChange>>,
) -> Result<SubscriberChange, broadcast::error::RecvError> {
    match changes {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Whether `change` touches a field the check reads (so running sessions must be
/// re-checked): a delete, or a change of username, password, `enabled`, expiry, address or
/// user agent rules or packages. A lowered `max_connections` does not close sessions.
#[must_use]
pub fn affects_access(change: &SubscriberChange) -> bool {
    match (&change.before, &change.after) {
        (Some(_), None) => true,
        (Some(a), Some(b)) => {
            a.username != b.username
                || a.password != b.password
                || a.enabled != b.enabled
                || a.expires_at != b.expires_at
                || a.allowed_ips != b.allowed_ips
                || a.allowed_user_agents != b.allowed_user_agents
                || a.packages != b.packages
        }
        _ => false,
    }
}

/// The username and password the client presents: `username` (else `user`) and `password`
/// query parameters for HTTP clients, `u` and `s` of an SRT stream id.
fn credentials(r: &AccessRequest) -> Option<(String, String)> {
    let (name, password) = if r.protocol.has_query() {
        (
            r.query_param("username")
                .or_else(|| r.query_param("user"))
                .map(percent_decode),
            r.query_param("password").map(percent_decode),
        )
    } else {
        let fields = r.srt_fields();
        let get = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        (get("u"), get("s"))
    };
    match (name, password) {
        (Some(n), Some(p)) if !n.is_empty() => Some((n, p)),
        _ => None,
    }
}

/// The subscriber `username` when `password` is its password. The comparison is constant
/// time over SHA-256 digests (so the stored password's length does not show either), and an
/// unknown username hashes a stand-in so both refusals cost the same.
fn authenticate(
    store: &SubscriberStore,
    username: &str,
    password: &str,
) -> Option<Arc<Subscriber>> {
    let record = store.by_username(username);
    let stored = record
        .as_ref()
        .map_or(DUMMY_PASSWORD, |s| s.password.as_str());
    let matches = ct_eq(&sha256(password.as_bytes()), &sha256(stored.as_bytes()));
    record.filter(|_| matches)
}

/// The first rule of the subscriber that refuses `request` (steps 4 and 5 of the check).
fn rule_refusal(
    s: &Subscriber,
    request: &AccessRequest,
    ip: Option<IpAddr>,
    stream_packages: &[String],
    now: u64,
) -> Option<&'static str> {
    if !s.enabled {
        return Some(REASON_DISABLED);
    }
    if s.is_expired(now) {
        return Some(REASON_EXPIRED);
    }
    let ip_ok = match ip {
        Some(ip) => s.allows_ip(ip),
        None => s.allowed_ips.is_empty(),
    };
    if !ip_ok {
        return Some(REASON_IP_NOT_ALLOWED);
    }
    if !s.allows_user_agent(request.user_agent.as_deref().unwrap_or_default()) {
        return Some(REASON_USER_AGENT_NOT_ALLOWED);
    }
    // An XMLTV export is not a stream: the subscriber only has to be valid.
    if request.protocol != AccessProtocol::Epg && !s.entitled(stream_packages) {
        return Some(REASON_NOT_ENTITLED);
    }
    None
}

#[cfg(test)]
#[path = "subscriber_tests.rs"]
mod tests;
