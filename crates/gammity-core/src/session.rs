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

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use arc_swap::{ArcSwap, ArcSwapOption};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::access::{
    AccessGate, NoticeTarget, OnLimit, REASON_ACCESS_REVOKED, REASON_MAX_DURATION, REASON_REPLACED,
    REASON_TOKEN_BOUND, REASON_VIEWER_LIMIT, ViewerGrant,
};
use crate::output::OutputId;
use crate::publisher::Publisher;
use crate::stats::Counter;
use crate::stream::StreamId;
use crate::supervisor::SupervisorView;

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
pub const END_REASONS: [&str; 12] = [
    REASON_CLIENT_CLOSED,
    REASON_STREAM_STOPPED,
    REASON_ACCESS_REVOKED,
    REASON_TIMEOUT,
    REASON_SHUTDOWN,
    REASON_SLOW_CONSUMER,
    REASON_ADMIN,
    REASON_MAX_DURATION,
    REASON_REPLACED,
    REASON_VIEWER_LIMIT,
    REASON_TOKEN_BOUND,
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
            REASON_REPLACED => REASON_REPLACED,
            REASON_VIEWER_LIMIT => REASON_VIEWER_LIMIT,
            REASON_TOKEN_BOUND => REASON_TOKEN_BOUND,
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
    /// RTSP or RTSPS client of an `rtsp` output.
    Rtsp,
    /// WebRTC viewer of a `webrtc` output (WHEP).
    WebRtc,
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
            Self::Rtsp => "rtsp",
            Self::WebRtc => "webrtc",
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

/// One entry of the known clients or known players: a name, the networks it owns (as
/// `(address, prefix length)`) and the user agent texts (lowercased) it looks for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    name: Arc<str>,
    nets: Vec<(IpAddr, u8)>,
    agents: Vec<String>,
    /// `true`: both lists must match (when both are filled); `false`: either one.
    all: bool,
}

impl Rule {
    fn new(r: ClientRule) -> Self {
        Self {
            name: r.name.into(),
            // Written in canonical form so an IPv4-mapped network matches like the IPv4
            // one it stands for.
            nets: r.nets.into_iter().map(canonical_net).collect(),
            agents: r
                .user_agents
                .into_iter()
                .map(|t| t.to_lowercase())
                .filter(|t| !t.is_empty())
                .collect(),
            all: r.all,
        }
    }

    /// Whether a session with this canonical address and lowercased user agent matches. A
    /// missing address or user agent never matches its own list, so with `all` a protocol
    /// without a user agent never matches an entry that lists user agents.
    fn matches(&self, ip: Option<IpAddr>, ua_lower: Option<&str>) -> bool {
        let addr = ip.map(|ip| self.nets.iter().any(|&(n, p)| in_net(n, p, ip)));
        let agent = ua_lower.map(|ua| self.agents.iter().any(|t| ua.contains(t.as_str())));
        let addr_ok = addr.unwrap_or(false);
        let agent_ok = agent.unwrap_or(false);
        match (self.nets.is_empty(), self.agents.is_empty()) {
            (true, true) => false,
            (false, true) => addr_ok,
            (true, false) => agent_ok,
            (false, false) if self.all => addr_ok && agent_ok,
            (false, false) => addr_ok || agent_ok,
        }
    }
}

/// The input of one known client or known player, see [`KnownClients::from_rules`].
#[derive(Debug, Clone, Default)]
pub struct ClientRule {
    /// Display name.
    pub name: String,
    /// Networks as `(address, prefix length)`; a prefix longer than the address family allows
    /// never matches.
    pub nets: Vec<(IpAddr, u8)>,
    /// Texts to look for in the user agent, ignoring case.
    pub user_agents: Vec<String>,
    /// `true` when address and user agent must both match (only when both are listed).
    pub all: bool,
}

/// Names for the machines that pull streams, matched on the client address and/or user agent
/// of a session (`settings.known_clients`, `settings.known_players`). The first matching entry
/// wins. Cheap to clone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownClients {
    clients: Arc<Vec<Rule>>,
    players: Arc<Vec<Rule>>,
}

impl KnownClients {
    /// A matcher from `(name, networks)` entries in priority order; a network is an address
    /// and a prefix length (a prefix longer than the address family allows never matches).
    pub fn new<N, I>(entries: impl IntoIterator<Item = (N, I)>) -> Self
    where
        N: Into<Arc<str>>,
        I: IntoIterator<Item = (IpAddr, u8)>,
    {
        Self::from_rules(
            entries.into_iter().map(|(name, nets)| {
                let name: Arc<str> = name.into();
                ClientRule {
                    name: name.to_string(),
                    nets: nets.into_iter().collect(),
                    ..ClientRule::default()
                }
            }),
            std::iter::empty(),
        )
    }

    /// A matcher from known client and known player entries, each in priority order.
    pub fn from_rules(
        clients: impl IntoIterator<Item = ClientRule>,
        players: impl IntoIterator<Item = ClientRule>,
    ) -> Self {
        Self {
            clients: Arc::new(clients.into_iter().map(Rule::new).collect()),
            players: Arc::new(players.into_iter().map(Rule::new).collect()),
        }
    }

    /// The same matcher with player names by user agent (`settings.known_players`), in
    /// priority order. A player matches when the user agent contains one of its texts,
    /// ignoring case.
    #[must_use]
    pub fn with_players<N, P>(mut self, players: impl IntoIterator<Item = (N, P)>) -> Self
    where
        N: Into<Arc<str>>,
        P: IntoIterator<Item = String>,
    {
        self.players = Arc::new(
            players
                .into_iter()
                .map(|(name, texts)| {
                    let name: Arc<str> = name.into();
                    Rule::new(ClientRule {
                        name: name.to_string(),
                        user_agents: texts.into_iter().collect(),
                        ..ClientRule::default()
                    })
                })
                .collect(),
        );
        self
    }

    /// The name of the first known player whose texts occur in `user_agent`.
    #[must_use]
    pub fn player_for(&self, user_agent: &str) -> Option<&str> {
        self.player_match(None, Some(user_agent))
    }

    /// The name of the first known player that matches the address and/or user agent of a
    /// session. Either may be missing (a protocol without a user agent).
    #[must_use]
    pub fn player_match(&self, ip: Option<IpAddr>, user_agent: Option<&str>) -> Option<&str> {
        first_match(&self.players, ip, user_agent)
    }

    /// True when no client is known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.clients.is_empty() && self.players.is_empty()
    }

    /// The name of the first known client whose networks contain `ip`. An IPv4-mapped IPv6
    /// address (`::ffff:192.0.2.7`) is matched as the IPv4 address it carries.
    #[must_use]
    pub fn lookup(&self, ip: IpAddr) -> Option<&str> {
        self.client_match(Some(ip), None)
    }

    /// The name of the first known client that matches the address and/or user agent of a
    /// session. Either may be missing (a protocol without a user agent).
    #[must_use]
    pub fn client_match(&self, ip: Option<IpAddr>, user_agent: Option<&str>) -> Option<&str> {
        first_match(&self.clients, ip, user_agent)
    }
}

fn first_match<'a>(
    rules: &'a [Rule],
    ip: Option<IpAddr>,
    user_agent: Option<&str>,
) -> Option<&'a str> {
    if rules.is_empty() {
        return None;
    }
    let ip = ip.map(|ip| ip.to_canonical());
    // Lowercased once for all entries, and only when some entry looks at it.
    let ua = user_agent
        .filter(|_| rules.iter().any(|r| !r.agents.is_empty()))
        .map(str::to_lowercase);
    rules
        .iter()
        .find(|r| r.matches(ip, ua.as_deref()))
        .map(|r| &*r.name)
}

/// An IPv4-mapped network (`::ffff:a.b.c.d/96+n`) as the IPv4 network it stands for.
fn canonical_net((addr, prefix): (IpAddr, u8)) -> (IpAddr, u8) {
    if let IpAddr::V6(v6) = addr
        && let Some(v4) = v6.to_ipv4_mapped()
        && prefix >= 96
    {
        return (IpAddr::V4(v4), prefix - 96);
    }
    (addr, prefix)
}

/// Whether `ip` lies inside `net/prefix`; different address families never match.
fn in_net(net: IpAddr, prefix: u8, ip: IpAddr) -> bool {
    let (net, ip, bits) = match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(i)) => (u128::from(u32::from(n)), u128::from(u32::from(i)), 32),
        (IpAddr::V6(n), IpAddr::V6(i)) => (u128::from(n), u128::from(i), 128),
        _ => return false,
    };
    if prefix > bits {
        return false;
    }
    if prefix == 0 {
        return true;
    }
    let shift = u32::from(bits - prefix);
    (net >> shift) == (ip >> shift)
}

/// Longest claimed client name kept on a session, in characters.
pub const MAX_CLAIMED_CLIENT: usize = 64;

/// A name the client gives itself: the `u` field of an SRT stream id in the access control
/// syntax (`#!::u=transcoder99,...`), else a `client` query parameter (HTTP, RTSP, RTMP).
/// Purely informational: it is read after the access decision and never takes part in it,
/// so anybody can claim any name. Control characters are dropped and the length is capped;
/// a name equal to the admitted `user` says nothing new and is left out.
#[must_use]
pub fn claimed_client(
    protocol: SessionProtocol,
    peer_info: Option<&str>,
    query: &[(String, String)],
    user: Option<&str>,
) -> Option<String> {
    let raw = if protocol == SessionProtocol::Srt {
        peer_info
            .and_then(|p| p.strip_prefix("streamid="))
            .and_then(|id| {
                crate::access::parse_srt_streamid(id)
                    .into_iter()
                    .find(|(k, _)| k == "u")
                    .map(|(_, v)| v)
            })
    } else {
        None
    }
    .or_else(|| {
        query
            .iter()
            .find(|(k, _)| k == "client")
            .map(|(_, v)| v.clone())
    })?;
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CLAIMED_CLIENT)
        .collect();
    let clean = clean.trim().to_owned();
    (!clean.is_empty() && Some(clean.as_str()) != user).then_some(clean)
}

/// The player a client names on the play URL: a `player` query parameter (HTTP, RTSP, RTMP)
/// or a `player` field of an SRT stream id (`#!::r=npo1,player=Living room`). Informational
/// only; cleaned like [`claimed_client`].
#[must_use]
pub fn claimed_player(
    protocol: SessionProtocol,
    peer_info: Option<&str>,
    query: &[(String, String)],
) -> Option<String> {
    let raw = if protocol == SessionProtocol::Srt {
        peer_info
            .and_then(|p| p.strip_prefix("streamid="))
            .and_then(|id| {
                crate::access::parse_srt_streamid(id)
                    .into_iter()
                    .find(|(k, _)| k == "player")
                    .map(|(_, v)| v)
            })
    } else {
        None
    }
    .or_else(|| {
        query
            .iter()
            .find(|(k, _)| k == "player")
            .map(|(_, v)| v.clone())
    })?;
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CLAIMED_CLIENT)
        .collect();
    let clean = clean.trim().to_owned();
    (!clean.is_empty()).then_some(clean)
}

/// The `a` field (application and version, for example `v26.11-0-release`) of an SRT stream id
/// in the access control syntax, as the caller software sends it. Informational only, cleaned
/// like [`claimed_client`].
#[must_use]
pub fn client_application(protocol: SessionProtocol, peer_info: Option<&str>) -> Option<String> {
    if protocol != SessionProtocol::Srt {
        return None;
    }
    let id = peer_info?.strip_prefix("streamid=")?;
    let (_, raw) = crate::access::parse_srt_streamid(id)
        .into_iter()
        .find(|(k, _)| k == "a")?;
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CLAIMED_CLIENT)
        .collect();
    let clean = clean.trim().to_owned();
    (!clean.is_empty()).then_some(clean)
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
    user_agent: Option<String>,
    protocol: SessionProtocol,
    peer_info: Option<String>,
    user: Option<String>,
    query: Vec<(String, String)>,
    /// The registry's known clients, read at every snapshot so a reload relabels open sessions.
    clients: Arc<ArcSwap<KnownClients>>,
    /// The name the client gave itself, see [`claimed_client`].
    claimed: Option<String>,
    /// The application the caller names (SRT stream id `a`), see [`client_application`].
    app: Option<String>,
    /// The player named on the play URL (`player`), see [`claimed_player`].
    player_claimed: Option<String>,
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
    /// The viewer of a signed token, set when the session is admitted ([`admit_viewer`]).
    viewer: OnceLock<SessionViewer>,
    /// The session was switched to a notice stream: it no longer counts for its viewer.
    noticed: AtomicBool,
    /// Whether the serving output can switch this session to a notice stream (it called
    /// [`Session::notice_requests`]).
    notice_capable: AtomicBool,
    /// Where an output that can switch the session learns the notice stream.
    notice: watch::Sender<Option<NoticeTarget>>,
    /// The registry the session belongs to (for the per-viewer limit).
    registry: Weak<Inner>,
}

/// The viewer a session was admitted for by a signed token.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionViewer {
    viewer: Option<String>,
    token_fp: String,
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

    /// The name of the known client this session's address belongs to, if any.
    pub fn client(&self) -> Option<String> {
        let ip = self.remote.map(|r| r.ip());
        self.clients
            .load()
            .client_match(ip, self.user_agent.as_deref())
            .map(str::to_owned)
    }

    /// The name the client claims for itself (SRT stream id `u`, `client` query parameter):
    /// informational only, never used for access.
    pub fn client_claimed(&self) -> Option<&str> {
        self.claimed.as_deref()
    }

    /// The application the caller names (SRT stream id `a`, for example `v26.11-0-release`).
    pub fn client_app(&self) -> Option<&str> {
        self.app.as_deref()
    }

    /// The player: the name given on the play URL (`player`), else the first known player
    /// that matches the user agent and/or address (`settings.known_players`).
    pub fn player(&self) -> Option<String> {
        if let Some(p) = &self.player_claimed {
            return Some(p.clone());
        }
        let ip = self.remote.map(|r| r.ip());
        self.clients
            .load()
            .player_match(ip, self.user_agent.as_deref())
            .map(str::to_owned)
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

    /// The viewer id of the signed token that admitted the session (`sub`), if any.
    pub fn viewer(&self) -> Option<&str> {
        self.viewer.get().and_then(|v| v.viewer.as_deref())
    }

    /// The fingerprint of the signed token that admitted the session, if any.
    pub fn token_fp(&self) -> Option<&str> {
        self.viewer.get().map(|v| v.token_fp.as_str())
    }

    /// Whether the session was switched to a notice stream.
    pub fn is_noticed(&self) -> bool {
        self.noticed.load(Ordering::Acquire)
    }

    /// For an output that can switch a running session to another stream: marks the session
    /// as able to, and returns where the notice stream arrives when the per-viewer limit
    /// (`on_limit: "notice"`) picks this session. The output switches, then ends this session
    /// with [`REASON_REPLACED`] itself.
    pub fn notice_requests(&self) -> watch::Receiver<Option<NoticeTarget>> {
        self.notice_capable.store(true, Ordering::Release);
        self.notice.subscribe()
    }

    /// Whether the session counts for `viewer`: live, not switched to a notice stream.
    fn counts_for(&self, viewer: &str) -> bool {
        !self.is_closed()
            && !self.is_noticed()
            && !self.reported.load(Ordering::Acquire)
            && self.viewer() == Some(viewer)
    }

    /// Plain copy for the API.
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            id: self.id,
            stream: self.stream.clone(),
            output: self.output.clone(),
            remote: self.remote,
            user_agent: self.user_agent.clone(),
            protocol: self.protocol,
            peer_info: self.peer_info.clone(),
            user: self.user.clone(),
            query: self.query.clone(),
            client: self.client(),
            client_claimed: self.claimed.clone(),
            client_app: self.app.clone(),
            player: self.player(),
            viewer: self.viewer().map(str::to_owned),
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
    /// How the client receives the stream.
    pub protocol: SessionProtocol,
    /// Protocol specific peer details.
    pub peer_info: Option<String>,
    /// The authenticated user.
    pub user: Option<String>,
    /// Sanitised query parameters.
    pub query: Vec<(String, String)>,
    /// Name of the known client the address belongs to (`settings.known_clients`).
    pub client: Option<String>,
    /// The name the client claims for itself (never checked, never used for access).
    pub client_claimed: Option<String>,
    /// The application the caller names (SRT stream id `a`); informational only.
    pub client_app: Option<String>,
    /// The player: named on the play URL, else matched by user agent; informational only.
    pub player: Option<String>,
    /// The viewer id of the signed token that admitted the session (`sub`).
    pub viewer: Option<String>,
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

/// The sessions admitted by a signed viewer token, by viewer and by token fingerprint, so the
/// per-viewer limit and the HLS/DASH continuation never scan every session.
#[derive(Default)]
struct ViewerIndex {
    by_viewer: HashMap<String, BTreeMap<SessionId, Arc<Session>>>,
    by_token: HashMap<String, BTreeMap<SessionId, Arc<Session>>>,
    /// The client each token bound to one session (`bind: "session"`) belongs to, by token
    /// fingerprint, until the token expires.
    bindings: HashMap<String, Binding>,
    /// When expired bindings were last swept.
    swept: Option<Instant>,
}

/// The client a bound token belongs to.
#[derive(Debug, Clone)]
struct Binding {
    client: TokenClient,
    until: SystemTime,
}

/// How often expired token bindings are swept.
const BINDING_SWEEP: Duration = Duration::from_secs(60);

/// The client a token bound to one session belongs to (see [`crate::SessionBind`]): the
/// client address, and for HLS and DASH also the `User-Agent` (their requests are one session
/// per token, so the address alone cannot tell two players behind one router apart).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenClient {
    /// The client address (canonical: an IPv4-mapped IPv6 address is the IPv4 address).
    pub ip: Option<IpAddr>,
    /// The `User-Agent`, for HLS and DASH only.
    pub user_agent: Option<String>,
}

impl TokenClient {
    /// The client of an access request.
    #[must_use]
    pub fn of_request(r: &crate::access::AccessRequest) -> Self {
        use crate::access::AccessProtocol;
        let request_based = matches!(r.protocol, AccessProtocol::Hls | AccessProtocol::Dash);
        Self {
            ip: r.ip.map(|ip| ip.to_canonical()),
            user_agent: request_based.then(|| r.user_agent.clone()).flatten(),
        }
    }

    /// The client of a session.
    #[must_use]
    pub fn of_session(s: &Session) -> Self {
        let request_based = matches!(s.protocol, SessionProtocol::Hls | SessionProtocol::Dash);
        Self {
            ip: s.remote.map(|a| a.ip().to_canonical()),
            user_agent: request_based.then(|| s.user_agent.clone()).flatten(),
        }
    }

    /// Whether a request of `self` may use a token bound to `bound`. The `User-Agent` only
    /// counts when both sides know one (a binding made over a connection, whose client sends
    /// none, accepts HLS requests from the same address).
    fn matches(&self, bound: &Self) -> bool {
        self.ip == bound.ip
            && match (&self.user_agent, &bound.user_agent) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }
}

impl ViewerIndex {
    fn insert(&mut self, session: &Arc<Session>) {
        let Some(v) = session.viewer.get() else {
            return;
        };
        // A session whose guard is already being dropped (it reports before it leaves the
        // index) would never be removed again.
        if session.reported.load(Ordering::Acquire) {
            return;
        }
        self.by_token
            .entry(v.token_fp.clone())
            .or_default()
            .insert(session.id, Arc::clone(session));
        if let Some(viewer) = &v.viewer {
            self.by_viewer
                .entry(viewer.clone())
                .or_default()
                .insert(session.id, Arc::clone(session));
        }
    }

    fn remove(&mut self, session: &Session) {
        let Some(v) = session.viewer.get() else {
            return;
        };
        let drop_from = |map: &mut HashMap<String, BTreeMap<SessionId, Arc<Session>>>,
                         key: &str| {
            if let Some(set) = map.get_mut(key) {
                set.remove(&session.id);
                if set.is_empty() {
                    map.remove(key);
                }
            }
        };
        drop_from(&mut self.by_token, &v.token_fp);
        if let Some(viewer) = &v.viewer {
            drop_from(&mut self.by_viewer, viewer);
        }
    }

    /// Forgets the bindings of expired tokens, at most every [`BINDING_SWEEP`].
    fn sweep_bindings(&mut self) {
        let now = Instant::now();
        if self
            .swept
            .is_some_and(|t| now.saturating_duration_since(t) < BINDING_SWEEP)
        {
            return;
        }
        self.swept = Some(now);
        let wall = SystemTime::now();
        self.bindings.retain(|_, b| b.until > wall);
    }

    /// The client the token of fingerprint `fp` is bound to, while the token is valid.
    fn binding(&self, fp: &str) -> Option<&TokenClient> {
        self.bindings
            .get(fp)
            .filter(|b| b.until > SystemTime::now())
            .map(|b| &b.client)
    }

    /// The sessions of `viewer` that count for its limit, oldest first.
    fn counting(&self, viewer: &str) -> Vec<&Arc<Session>> {
        self.by_viewer
            .get(viewer)
            .map(|set| set.values().filter(|s| s.counts_for(viewer)).collect())
            .unwrap_or_default()
    }
}

struct Inner {
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<SessionId, Arc<Session>>>,
    /// Lock order: `sessions` is never taken while `viewers` is held.
    viewers: Mutex<ViewerIndex>,
    /// Where the notice stream of the per-viewer limit is looked up ([`SessionRegistry::set_view`]).
    view: ArcSwapOption<SupervisorView>,
    access: AccessGate,
    observer: ArcSwap<Option<Arc<dyn SessionObserver>>>,
    clients: Arc<ArcSwap<KnownClients>>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            sessions: Mutex::default(),
            viewers: Mutex::default(),
            view: ArcSwapOption::empty(),
            access: AccessGate::default(),
            observer: ArcSwap::from_pointee(None),
            clients: Arc::new(ArcSwap::from_pointee(KnownClients::default())),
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
        if let Some(observer) = (**self.observer.load()).clone() {
            observer.ended(&session.end());
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<SessionId, Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn viewers(&self) -> MutexGuard<'_, ViewerIndex> {
        self.viewers.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// Installs the known clients (`settings.known_clients`). Sessions that are open are
    /// relabelled at once: the name is looked up whenever a session is read.
    pub fn set_known_clients(&self, clients: KnownClients) {
        self.inner.clients.store(Arc::new(clients));
    }

    /// The known clients in force.
    #[must_use]
    pub fn known_clients(&self) -> KnownClients {
        KnownClients::clone(&self.inner.clients.load())
    }

    /// Installs the observer that is told about every session that opens and ends. It
    /// replaces an earlier one; sessions already open are reported when they end.
    pub fn set_observer(&self, observer: Arc<dyn SessionObserver>) {
        self.inner.observer.store(Arc::new(Some(observer)));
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
        let app = client_application(new.protocol, new.peer_info.as_deref());
        let claimed = claimed_client(
            new.protocol,
            new.peer_info.as_deref(),
            &new.query,
            new.user.as_deref(),
        );
        let player_claimed = claimed_player(new.protocol, new.peer_info.as_deref(), &new.query);
        let session = Arc::new(Session {
            id,
            stream: new.stream,
            output: new.output,
            remote: new.remote,
            user_agent: new.user_agent,
            protocol: new.protocol,
            peer_info: new.peer_info,
            user: new.user,
            query: new.query,
            clients: Arc::clone(&self.inner.clients),
            claimed,
            app,
            player_claimed,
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
            viewer: OnceLock::new(),
            noticed: AtomicBool::new(false),
            notice_capable: AtomicBool::new(false),
            notice: watch::Sender::new(None),
            registry: Arc::downgrade(&self.inner),
        });
        sessions.insert(id, Arc::clone(&session));
        drop(sessions);
        if let Some(observer) = (**self.inner.observer.load()).clone() {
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

    /// A handle that does not keep the registry alive (for an access decider that the
    /// registry itself holds through its gate).
    #[must_use]
    pub fn downgrade(&self) -> WeakSessionRegistry {
        WeakSessionRegistry(Arc::downgrade(&self.inner))
    }

    /// The live sessions of `viewer` that count for its limit (not closed, not switched to
    /// a notice stream), oldest first.
    #[must_use]
    pub fn viewer_sessions(&self, viewer: &str) -> Vec<Arc<Session>> {
        self.inner
            .viewers()
            .counting(viewer)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Whether a live session of `output` of `stream` was opened with the token of
    /// fingerprint `token_fp`: a request-based client (HLS, DASH) that is continuing it.
    #[must_use]
    pub fn has_token_session(&self, stream: &StreamId, output: &OutputId, token_fp: &str) -> bool {
        self.inner
            .viewers()
            .by_token
            .get(token_fp)
            .is_some_and(|set| {
                set.values()
                    .any(|s| !s.is_closed() && &s.stream == stream && &s.output == output)
            })
    }

    /// Whether a request of `client` may use the token of fingerprint `token_fp`: always,
    /// unless the token is bound to one session (`bind: "session"`) of another client.
    #[must_use]
    pub fn token_client_allowed(&self, token_fp: &str, client: &TokenClient) -> bool {
        self.inner
            .viewers()
            .binding(token_fp)
            .is_none_or(|bound| client.matches(bound))
    }

    /// Installs where the notice stream of the per-viewer limit is looked up (the runtime
    /// does this once; without it no session can switch to a notice stream).
    pub fn set_view(&self, view: SupervisorView) {
        self.inner.view.store(Some(Arc::new(view)));
    }

    /// The publisher `id` (a stream or multiplex) while it is on air.
    #[must_use]
    pub fn publisher(&self, id: &StreamId) -> Option<Publisher> {
        self.inner.view.load().as_ref()?.publisher(id)
    }

    /// Opens the session that carries on for `old` on the notice stream of `target` (the
    /// per-viewer limit picked `old`, see [`Session::notice_requests`]): the same client,
    /// output and user, no viewer (it does not count for the limit), and it ends after
    /// `target.duration` ([`REASON_MAX_DURATION`]). Returns it with the notice stream to
    /// subscribe to; `None` when the notice stream is not on air. `old` is left alone: the
    /// output ends it with [`REASON_REPLACED`] once it switched.
    #[must_use]
    pub fn open_notice(
        &self,
        old: &Session,
        target: &NoticeTarget,
    ) -> Option<(SessionGuard, Publisher)> {
        let Some(publisher) = self.publisher(&target.stream) else {
            tracing::warn!(session = %old.id, notice = %target.stream, "the notice stream is not on air");
            return None;
        };
        let guard = self
            .open(
                NewSession {
                    stream: target.stream.clone(),
                    output: old.output.clone(),
                    remote: old.remote,
                    user_agent: old.user_agent.clone(),
                    protocol: old.protocol,
                    peer_info: old.peer_info.clone(),
                    user: old.user.clone(),
                    query: old.query.clone(),
                    parent_cancel: CancellationToken::new(),
                },
                None,
            )
            .ok()?;
        crate::access::enforce_max_duration(guard.session(), target.duration);
        tracing::info!(
            session = %old.id,
            notice_session = %guard.session().id,
            notice = %target.stream,
            protocol = old.protocol.as_str(),
            "switching a session over the viewer limit to the notice stream"
        );
        Some((guard, publisher))
    }

    /// Whether the viewer index is empty (tests).
    #[cfg(test)]
    pub(crate) fn inner_viewer_index_is_empty(&self) -> bool {
        let index = self.inner.viewers();
        index.by_viewer.is_empty() && index.by_token.is_empty()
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

/// A [`SessionRegistry`] that is not kept alive by this handle.
#[derive(Debug, Clone, Default)]
pub struct WeakSessionRegistry(Weak<Inner>);

impl WeakSessionRegistry {
    /// The registry, while it exists.
    #[must_use]
    pub fn upgrade(&self) -> Option<SessionRegistry> {
        self.0.upgrade().map(|inner| SessionRegistry { inner })
    }
}

/// How long an output that can switch to a notice stream has to do it before the session is
/// ended anyway.
const NOTICE_SWITCH_GRACE: Duration = Duration::from_secs(10);

/// Records the viewer of `grant` in `session` and enforces the viewer's limit over the
/// registry the session belongs to. The sessions of the viewer are ordered by age; with
/// `max_streams` = n the n newest stay ([`OnLimit::KillOldest`], [`OnLimit::Notice`]) or the n
/// oldest stay ([`OnLimit::Refuse`]). Decided under the lock of the viewer index, so
/// concurrent admissions of one viewer converge on the same survivors.
pub(crate) fn admit_viewer(session: &Arc<Session>, grant: &ViewerGrant) {
    if session
        .viewer
        .set(SessionViewer {
            viewer: grant.viewer.clone(),
            token_fp: grant.token_fp.clone(),
        })
        .is_err()
    {
        // Admitted for a viewer before (a session is admitted once).
        return;
    }
    let Some(inner) = session.registry.upgrade() else {
        return;
    };
    inner.viewers().insert(session);
    if let Some(bind) = &grant.bind
        && !bind_session(&inner, session, &grant.token_fp, bind.until)
    {
        return;
    }
    let (Some(viewer), Some(limit)) = (grant.viewer.as_deref(), grant.limit.as_ref()) else {
        return;
    };
    let max = usize::try_from(limit.max_streams.max(1)).unwrap_or(usize::MAX);
    let mut close = Vec::new();
    let mut notice = Vec::new();
    {
        let index = inner.viewers();
        let mine = index.counting(viewer);
        if mine.len() <= max {
            return;
        }
        let excess = mine.len() - max;
        match limit.on_limit {
            OnLimit::Refuse => {
                close.extend(
                    mine[max..]
                        .iter()
                        .map(|s| (Arc::clone(s), REASON_VIEWER_LIMIT)),
                );
            }
            OnLimit::KillOldest => {
                close.extend(
                    mine[..excess]
                        .iter()
                        .map(|s| (Arc::clone(s), REASON_REPLACED)),
                );
            }
            OnLimit::Notice => {
                for s in &mine[..excess] {
                    if limit.notice.is_some() && s.notice_capable.load(Ordering::Acquire) {
                        s.noticed.store(true, Ordering::Release);
                        notice.push(Arc::clone(s));
                    } else {
                        close.push((Arc::clone(s), REASON_REPLACED));
                    }
                }
            }
        }
    }
    for (s, reason) in close {
        tracing::info!(
            session = %s.id,
            stream = %s.stream,
            output = %s.output,
            reason,
            max_streams = limit.max_streams,
            "viewer over its stream limit; closing the session"
        );
        s.close(reason);
    }
    let Some(target) = limit.notice.clone() else {
        return;
    };
    for s in notice {
        tracing::info!(
            session = %s.id,
            stream = %s.stream,
            output = %s.output,
            notice = %target.stream,
            max_streams = limit.max_streams,
            "viewer over its stream limit; switching the session to the notice stream"
        );
        s.notice.send_replace(Some(target.clone()));
        // An output that does not switch in time ends the session as `kill_oldest` would.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::select! {
                    () = s.cancel.cancelled() => {}
                    () = tokio::time::sleep(NOTICE_SWITCH_GRACE) => s.close(REASON_REPLACED),
                }
            });
        }
    }
}

/// Enforces a token bound to one session on a session it just admitted: the first session
/// binds the token to its client; a session of another client ends with
/// [`REASON_TOKEN_BOUND`]; the earlier sessions of the same client end with
/// [`REASON_REPLACED`] (a reconnect takes over). Returns whether `session` stays.
fn bind_session(inner: &Inner, session: &Arc<Session>, fp: &str, until: SystemTime) -> bool {
    let me = TokenClient::of_session(session);
    let mut replaced = Vec::new();
    {
        let mut index = inner.viewers();
        index.sweep_bindings();
        match index.binding(fp) {
            Some(bound) if !me.matches(bound) => {
                drop(index);
                tracing::info!(
                    session = %session.id,
                    stream = %session.stream,
                    output = %session.output,
                    "token bound to another client; closing the session"
                );
                session.close(REASON_TOKEN_BOUND);
                return false;
            }
            Some(_) => {}
            None => {
                index
                    .bindings
                    .insert(fp.to_owned(), Binding { client: me, until });
            }
        }
        if let Some(set) = index.by_token.get(fp) {
            replaced.extend(
                set.values()
                    .filter(|s| s.id != session.id && !s.is_closed() && !s.is_noticed())
                    .cloned(),
            );
        }
    }
    for s in replaced {
        tracing::info!(
            session = %s.id,
            stream = %s.stream,
            output = %s.output,
            "token bound to one session reused by its client; closing the older session"
        );
        s.close(REASON_REPLACED);
    }
    true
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
        self.inner.viewers().remove(&self.session);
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
    fn net(text: &str) -> (IpAddr, u8) {
        let (addr, prefix) = text.split_once('/').unwrap_or((text, ""));
        let addr: IpAddr = addr.parse().unwrap();
        let prefix = prefix
            .parse()
            .unwrap_or(if addr.is_ipv4() { 32 } else { 128 });
        (addr, prefix)
    }

    fn known() -> KnownClients {
        KnownClients::new([
            ("transcoder80", vec![net("172.30.8.20")]),
            (
                "DVR server",
                vec![net("192.168.30.0/28"), net("2001:db8::/48")],
            ),
            ("lab", vec![net("172.30.0.0/16")]),
            ("everything", vec![net("0.0.0.0/0")]),
        ])
    }

    #[test]
    fn known_clients_match_hosts_networks_and_both_families() {
        let k = known();
        let name = |ip: &str| k.lookup(ip.parse().unwrap());
        assert_eq!(name("172.30.8.20"), Some("transcoder80"));
        assert_eq!(name("192.168.30.15"), Some("DVR server"));
        assert_eq!(name("192.168.30.16"), Some("everything"));
        assert_eq!(name("2001:db8:0:1::7"), Some("DVR server"));
        // Another family never matches an entry of the other one.
        assert_eq!(name("2001:db9::1"), None);
        assert!(
            KnownClients::default()
                .lookup("10.0.0.1".parse().unwrap())
                .is_none()
        );
    }

    #[test]
    fn known_players_match_the_user_agent_and_a_player_parameter_wins() {
        let known = KnownClients::default().with_players([
            ("VLC", vec!["vlc/".to_owned()]),
            ("Exo", vec!["ExoPlayer".to_owned()]),
        ]);
        assert_eq!(known.player_for("VLC/3.0.20 LibVLC/3.0.20"), Some("VLC"));
        assert_eq!(
            known.player_for("Mozilla/5.0 exoplayerlib/2.19"),
            Some("Exo")
        );
        assert_eq!(known.player_for("curl/8.0"), None);
        let q = vec![("player".to_owned(), " Living room ".to_owned())];
        assert_eq!(
            claimed_player(SessionProtocol::HttpTs, None, &q).as_deref(),
            Some("Living room")
        );
        assert_eq!(claimed_player(SessionProtocol::HttpTs, None, &[]), None);
    }

    fn rule(name: &str, nets: &[&str], agents: &[&str], all: bool) -> ClientRule {
        ClientRule {
            name: name.to_owned(),
            nets: nets.iter().map(|n| net(n)).collect(),
            user_agents: agents.iter().map(|a| (*a).to_owned()).collect(),
            all,
        }
    }

    #[test]
    fn a_client_matches_on_address_or_user_agent_or_both() {
        let k = KnownClients::from_rules(
            [
                rule("any", &["192.0.2.0/24"], &["Flussonic"], false),
                rule("both", &["198.51.100.0/24"], &["VLC/"], true),
                rule("agent only", &[], &["ExoPlayer"], false),
            ],
            [],
        );
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        // Any: the address alone, the user agent alone (from anywhere).
        assert_eq!(k.client_match(ip("192.0.2.9"), None), Some("any"));
        assert_eq!(
            k.client_match(ip("203.0.113.1"), Some("flussonic/26.11")),
            Some("any")
        );
        // All: both are needed; a protocol without a user agent never matches.
        assert_eq!(k.client_match(ip("198.51.100.5"), Some("Kodi/20")), None);
        assert_eq!(
            k.client_match(ip("198.51.100.5"), Some("vlc/3.0")),
            Some("both")
        );
        assert_eq!(k.client_match(ip("198.51.100.5"), None), None);
        assert_eq!(k.client_match(ip("203.0.113.1"), Some("VLC/3.0")), None);
        // User agent only: no user agent, no match; a mapped IPv6 address still reads as IPv4.
        assert_eq!(
            k.client_match(ip("203.0.113.1"), Some("ExoPlayerLib/2")),
            Some("agent only")
        );
        assert_eq!(k.client_match(ip("203.0.113.1"), None), None);
        assert_eq!(k.client_match(ip("::ffff:192.0.2.9"), None), Some("any"));
        assert_eq!(k.client_match(None, None), None);
    }

    #[test]
    fn a_player_matches_on_address_and_user_agent_in_order() {
        let k = KnownClients::from_rules(
            [],
            [
                rule("Box", &["192.0.2.0/24"], &["Exo"], true),
                rule("Lab", &["192.0.2.0/24"], &[], false),
                rule("VLC", &[], &["vlc/"], false),
            ],
        );
        let ip = Some("192.0.2.7".parse::<IpAddr>().unwrap());
        assert_eq!(k.player_match(ip, Some("ExoPlayer")), Some("Box"));
        // No user agent: the all-entry is skipped, the address-only entry names it.
        assert_eq!(k.player_match(ip, None), Some("Lab"));
        assert_eq!(k.player_match(None, Some("VLC/3")), Some("VLC"));
        assert_eq!(k.player_match(None, None), None);
    }

    #[test]
    fn the_first_matching_known_client_wins() {
        let k = known();
        // Inside both transcoder80's host and lab's /16: the earlier entry names it.
        assert_eq!(
            k.lookup("172.30.8.20".parse().unwrap()),
            Some("transcoder80")
        );
        assert_eq!(k.lookup("172.30.8.21".parse().unwrap()), Some("lab"));
        let reversed = KnownClients::new([
            ("lab", vec![net("172.30.0.0/16")]),
            ("transcoder80", vec![net("172.30.8.20")]),
        ]);
        assert_eq!(reversed.lookup("172.30.8.20".parse().unwrap()), Some("lab"));
    }

    #[test]
    fn an_ipv4_mapped_address_matches_as_ipv4() {
        let k = known();
        assert_eq!(
            k.lookup("::ffff:172.30.8.20".parse().unwrap()),
            Some("transcoder80")
        );
        // A network written in mapped form matches plain IPv4 clients too.
        let mapped = KnownClients::new([("m", vec![net("::ffff:10.1.0.0/112")])]);
        assert_eq!(mapped.lookup("10.1.9.9".parse().unwrap()), Some("m"));
        assert_eq!(mapped.lookup("10.2.0.1".parse().unwrap()), None);
        // An impossible prefix never matches (and never panics).
        let bad = KnownClients::new([("bad", vec![(IpAddr::from([10, 0, 0, 1]), 40)])]);
        assert_eq!(bad.lookup("10.0.0.1".parse().unwrap()), None);
    }

    #[test]
    fn open_sessions_are_relabelled_when_the_known_clients_change() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        let mut n = new("s1", "o1", &root);
        n.remote = Some("172.30.8.20:5000".parse().unwrap());
        let a = reg.open(n, None).unwrap();
        let mut n = new("s1", "o1", &root);
        n.remote = None;
        let _b = reg.open(n, None).unwrap();
        assert_eq!(a.session().snapshot().client, None);

        reg.set_known_clients(known());
        assert_eq!(a.session().client().as_deref(), Some("transcoder80"));
        let snaps = reg.snapshots();
        assert_eq!(snaps[0].client.as_deref(), Some("transcoder80"));
        // A session without an address stays unnamed.
        assert_eq!(snaps[1].client, None);

        reg.set_known_clients(KnownClients::default());
        assert_eq!(reg.snapshots()[0].client, None);
    }
    #[test]
    fn a_claimed_client_comes_from_the_srt_stream_id_or_the_client_parameter() {
        let q = |k: &str, v: &str| vec![(k.to_owned(), v.to_owned())];
        let srt = |id: &str| Some(format!("streamid={id}"));
        let claim = |p, info: Option<&str>, query: &[(String, String)], user| {
            claimed_client(p, info, query, user)
        };
        assert_eq!(
            claim(
                SessionProtocol::Srt,
                srt("#!::r=news,u=transcoder99,s=***").as_deref(),
                &[],
                None
            )
            .as_deref(),
            Some("transcoder99")
        );
        // A plain stream id has no fields; the query parameter still counts.
        assert_eq!(
            claim(SessionProtocol::Srt, srt("news").as_deref(), &[], None),
            None
        );
        assert_eq!(
            claim(SessionProtocol::HttpTs, None, &q("client", "dvr 1"), None).as_deref(),
            Some("dvr 1")
        );
        // The query parameter is not read as the SRT name when there is a `u`.
        assert_eq!(
            claim(
                SessionProtocol::Srt,
                srt("#!::u=a").as_deref(),
                &q("client", "b"),
                None
            )
            .as_deref(),
            Some("a")
        );
        // Sanitised: control characters dropped, capped, empty ones and the admitted user left out.
        assert_eq!(
            claim(SessionProtocol::Hls, None, &q("client", "a\u{7}b\n"), None).as_deref(),
            Some("ab")
        );
        let long = "x".repeat(200);
        assert_eq!(
            claim(SessionProtocol::Hls, None, &q("client", &long), None)
                .unwrap()
                .chars()
                .count(),
            MAX_CLAIMED_CLIENT
        );
        assert_eq!(
            claim(SessionProtocol::Hls, None, &q("client", "  "), None),
            None
        );
        assert_eq!(
            claim(SessionProtocol::Hls, None, &q("client", "ann"), Some("ann")),
            None
        );
    }

    #[test]
    fn a_session_carries_its_claimed_client() {
        let reg = SessionRegistry::new();
        let root = CancellationToken::new();
        let mut n = new("s1", "o1", &root);
        n.query = vec![("client".into(), "transcoder99".into())];
        let a = reg.open(n, None).unwrap();
        assert_eq!(a.session().client_claimed(), Some("transcoder99"));
        assert_eq!(a.session().client_app(), None);
        let mut n = new("s1", "o1", &root);
        n.protocol = SessionProtocol::Srt;
        n.peer_info = Some("streamid=#!::a=v26.11-0-release,u=transcoder99,s=***".into());
        let b = reg.open(n, None).unwrap();
        assert_eq!(b.session().client_app(), Some("v26.11-0-release"));
        assert_eq!(b.session().client_claimed(), Some("transcoder99"));
        assert_eq!(
            reg.snapshots()[0].client_claimed.as_deref(),
            Some("transcoder99")
        );
    }
}
