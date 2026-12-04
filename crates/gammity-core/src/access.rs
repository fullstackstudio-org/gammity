//! Access decisions for stream delivery (play clients) and for SRT publishers.
//!
//! Every place that admits a client to a stream (the HTTP-TS play router, SRT listener
//! outputs, HLS/DASH, SRT listener inputs for publishers) builds an [`AccessRequest`] and asks
//! the [`AccessDecider`] of its [`AccessGate`] for a [`Decision`]. The gate is shared through
//! the [`crate::SessionRegistry`] ([`crate::SessionRegistry::access`]), so every output that
//! records sessions reaches the same policy without extra wiring.
//!
//! The policy (CIDR allow/deny, signed tokens, logged-in users and the access backends of
//! `auth.backends`) lives in `gammity-api`. A decider must never be called on the packet
//! path: callers ask once per connection attempt, plus once per re-check interval
//! ([`Decision::recheck`], see [`supervise`]).
//!
//! Deciders are async because a backend may ask a remote service. Callers that must not stall
//! other clients while waiting (the SRT listener) run the decision in a task of its own.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use async_trait::async_trait;

use crate::output::OutputId;
use crate::session::Session;
use crate::stream::StreamId;

/// Close reason when a session reached the `max_duration` of its access decision.
pub const REASON_MAX_DURATION: &str = "max_duration";
/// Close reason when a re-check of a running session was refused.
pub const REASON_ACCESS_REVOKED: &str = "access_revoked";
/// Close reason when a newer session of the same viewer took the place of this one (the
/// per-viewer stream limit of a signed token, `on_limit: "kill_oldest"` or `"notice"`).
pub const REASON_REPLACED: &str = "replaced_by_newer_session";
/// Close reason when a session would exceed the per-viewer stream limit and the policy
/// refuses the newest one (`on_limit: "refuse"`).
pub const REASON_VIEWER_LIMIT: &str = "viewer_limit";
/// Close reason when a token bound to one session (`bind: "session"`) is presented by another
/// client than the one it is bound to.
pub const REASON_TOKEN_BOUND: &str = "token_bound";

/// What happens when a viewer opens more sessions than its limit allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnLimit {
    /// The oldest sessions of the viewer end ("last one wins").
    #[default]
    KillOldest,
    /// The new session is refused.
    Refuse,
    /// The oldest sessions are switched to a notice stream for a while, then end. Outputs
    /// that cannot switch a running session end it as with [`OnLimit::KillOldest`].
    Notice,
}

/// The stream a session over the limit is switched to (`on_limit: "notice"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeTarget {
    /// The notice stream (a normal stream, for example a looping file).
    pub stream: StreamId,
    /// How long the notice plays before the session ends.
    pub duration: Duration,
}

/// The per-viewer concurrent stream limit of an admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerLimit {
    /// Most sessions of the viewer at the same time (at least 1).
    pub max_streams: u32,
    /// What happens to the sessions over the limit.
    pub on_limit: OnLimit,
    /// The notice stream of [`OnLimit::Notice`].
    pub notice: Option<NoticeTarget>,
}

/// Who an admission by a signed viewer token belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerGrant {
    /// The viewer id (`sub` of the token, for example the CMS user id); sessions are counted
    /// per viewer id.
    pub viewer: Option<String>,
    /// A short, non-secret fingerprint of the token: a request-based session (HLS, DASH) that
    /// presents the same token continues the session it opened.
    pub token_fp: String,
    /// The per-viewer limit, when the token or the policy sets one.
    pub limit: Option<ViewerLimit>,
    /// Set when the token is bound to one session (`bind: "session"`).
    pub bind: Option<SessionBind>,
}

/// A token bound to one play session (claim `bind: "session"`).
///
/// The first session that presents the token binds it to its client: the client address,
/// and for HLS and DASH (whose requests are one session per token) also the `User-Agent`.
/// Until `until`, the token opens sessions only for that client, and only one at a time: a new
/// session of the same client (a reconnect) replaces the one before it with
/// [`REASON_REPLACED`]; a session of another client ends with [`REASON_TOKEN_BOUND`] (the
/// access backend refuses such a request before a session opens when it can).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionBind {
    /// When the binding is forgotten: the expiry of the token.
    pub until: std::time::SystemTime,
}

/// The delivery protocol a client uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessProtocol {
    /// HTTP-TS (`/play/{id}`).
    HttpTs,
    /// HLS playlist or segment.
    Hls,
    /// DASH manifest or segment.
    Dash,
    /// Radio listener of an Icecast/SHOUTcast output (`/radio/{id}`).
    Icecast,
    /// SRT caller connecting to a listener output.
    Srt,
    /// SRT caller publishing to a listener input.
    SrtPublish,
    /// RIST sender publishing to a listener input. Its address is [`AccessRequest::ip`]; with
    /// SRP authentication the user name it authenticated with is [`AccessRequest::user`].
    RistPublish,
    /// RTMP client publishing to a listener input. Its credentials come from the query of
    /// the stream key (`name?key=..&token=..`), which fills [`AccessRequest::query`] and
    /// [`AccessRequest::token`].
    RtmpPublish,
    /// RTMP or RTMPS client playing a listener output (`rtmp://host/<app>/<name>?token=..`).
    /// Its credentials come from the query of the stream name, which fills
    /// [`AccessRequest::query`] and [`AccessRequest::token`].
    Rtmp,
    /// RTSP or RTSPS client playing an `rtsp` output (`rtsp://host/<name>?token=..`). Its
    /// credentials come from the query of the URL and from RTSP Basic authentication (sent
    /// on as `user` and `password` query parameters), which fill [`AccessRequest::query`]
    /// and [`AccessRequest::token`].
    Rtsp,
    /// A browser playing a `webrtc` output over WHEP (`POST {path}/whep?token=..`). Its
    /// credentials come from the query of the WHEP address, like HTTP clients.
    WebRtc,
    /// A client fetching an XMLTV export (`/epg/{id}.xml`). The request's stream is the
    /// fixed name `epg` (so a play token signed for `epg` opens every export) and its output
    /// is the export id.
    Epg,
}

impl AccessProtocol {
    /// Stable lowercase name (`http_ts`, `hls`, `dash`, `icecast`, `srt`, `srt_publish`,
    /// `rist_publish`, `rtmp_publish`, `rtmp`, `rtsp`, `webrtc`, `epg`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HttpTs => "http_ts",
            Self::Hls => "hls",
            Self::Dash => "dash",
            Self::Icecast => "icecast",
            Self::Srt => "srt",
            Self::SrtPublish => "srt_publish",
            Self::RistPublish => "rist_publish",
            Self::RtmpPublish => "rtmp_publish",
            Self::Rtmp => "rtmp",
            Self::Rtsp => "rtsp",
            Self::WebRtc => "webrtc",
            Self::Epg => "epg",
        }
    }

    /// Whether the client presents an HTTP request (and can carry `?token=` or a cookie).
    #[must_use]
    pub fn is_http(self) -> bool {
        matches!(
            self,
            Self::HttpTs | Self::Hls | Self::Dash | Self::Icecast | Self::WebRtc | Self::Epg
        )
    }

    /// Whether the client's credentials arrive as URL query parameters (percent-encoded in
    /// [`AccessRequest::query`]): HTTP clients, RTMP publishers (the stream key's query),
    /// RTMP play clients (the stream name's query) and RTSP clients (the URL's query).
    #[must_use]
    pub fn has_query(self) -> bool {
        self.is_http() || matches!(self, Self::RtmpPublish | Self::Rtmp | Self::Rtsp)
    }

    /// Whether the client publishes to an input rather than receiving a stream.
    #[must_use]
    pub fn is_publish(self) -> bool {
        matches!(
            self,
            Self::SrtPublish | Self::RistPublish | Self::RtmpPublish
        )
    }
}

impl fmt::Display for AccessProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Everything a decider gets to see about a connecting client.
///
/// `query` holds the raw (not redacted, not percent-decoded) query parameters: a decider may
/// need credentials from them. Never log a request as a whole.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessRequest {
    /// Stream being requested.
    pub stream: StreamId,
    /// Output that serves it.
    pub output: OutputId,
    /// Delivery protocol.
    pub protocol: AccessProtocol,
    /// Client address (after trusted-proxy handling); `None` when unknown.
    pub ip: Option<IpAddr>,
    /// `User-Agent` of an HTTP client.
    pub user_agent: Option<String>,
    /// Value of the `token` query parameter, if any.
    pub token: Option<String>,
    /// All query parameters of an HTTP client, raw.
    pub query: Vec<(String, String)>,
    /// Path of the HTTP request (without the query), as the client sent it.
    pub path: Option<String>,
    /// `Host` header of the HTTP request.
    pub host: Option<String>,
    /// The SRT stream id of an SRT caller, raw.
    pub srt_streamid: Option<String>,
    /// The user already authenticated by the transport (dashboard session cookie or API
    /// token on an HTTP request), if any.
    pub user: Option<String>,
    /// The session the request belongs to. Known on re-checks; `None` when the client is
    /// asking to connect (its session does not exist yet).
    pub session_id: Option<u64>,
    /// True when a running session is re-checked ([`supervise`]) rather than a client
    /// connecting. Backends skip their cache for re-checks.
    pub recheck: bool,
    /// True when the caller only asks whether the client *could* receive the stream and no
    /// session follows (an M3U playlist filtering its entries, a preview image, an HTTP
    /// `HEAD`). Deciders that count connections (a connection limit) do not reserve one.
    pub probe: bool,
    /// True when the request only filters a listing (an M3U playlist): the answer decides what
    /// is listed, so a refusal is the normal case and is not logged as a blocked client.
    pub listing: bool,
}

impl AccessRequest {
    /// A request with only the mandatory fields set.
    #[must_use]
    pub fn new(stream: StreamId, output: OutputId, protocol: AccessProtocol) -> Self {
        Self {
            stream,
            output,
            protocol,
            ip: None,
            user_agent: None,
            token: None,
            query: Vec::new(),
            path: None,
            host: None,
            srt_streamid: None,
            user: None,
            session_id: None,
            recheck: false,
            probe: false,
            listing: false,
        }
    }

    /// Sets the SRT stream id of a caller. A stream id in the SRT access control syntax
    /// (`#!::r=live,u=ann,s=secret,m=request`) also sets [`AccessRequest::token`] to its `s`
    /// (session) field.
    #[must_use]
    pub fn with_srt_streamid(mut self, streamid: Option<String>) -> Self {
        self.token = streamid
            .as_deref()
            .and_then(|raw| parse_srt_streamid(raw).into_iter().find(|(k, _)| k == "s"))
            .map(|(_, v)| v);
        self.srt_streamid = streamid;
        self
    }

    /// The fields of the SRT stream id in the access control syntax (empty otherwise).
    #[must_use]
    pub fn srt_fields(&self) -> Vec<(String, String)> {
        self.srt_streamid
            .as_deref()
            .map(parse_srt_streamid)
            .unwrap_or_default()
    }

    /// The first query parameter named `key`.
    #[must_use]
    pub fn query_param(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

impl fmt::Debug for AccessRequest {
    // Credentials (token, query values, stream id) stay out of debug output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessRequest")
            .field("stream", &self.stream)
            .field("output", &self.output)
            .field("protocol", &self.protocol)
            .field("ip", &self.ip)
            .field("user", &self.user)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .field("session_id", &self.session_id)
            .field("recheck", &self.recheck)
            .field("probe", &self.probe)
            .field("listing", &self.listing)
            .finish_non_exhaustive()
    }
}

/// Longest SRT stream id looked at (libsrt allows 512 bytes).
const MAX_STREAMID: usize = 512;

/// Parses an SRT stream id in the access control syntax of the SRT specification:
/// `#!::key=value,key=value` (standard keys: `r` resource, `u` user, `h` host, `s` session,
/// `t` type, `m` mode). Returns the key/value pairs in order; keys are kept as written. A
/// stream id without the `#!::` prefix (or one that is too long) gives no fields.
#[must_use]
pub fn parse_srt_streamid(raw: &str) -> Vec<(String, String)> {
    if raw.len() > MAX_STREAMID {
        return Vec::new();
    }
    let Some(body) = raw.strip_prefix("#!::") else {
        return Vec::new();
    };
    body.split(',')
        .filter(|p| !p.is_empty())
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

/// The SRT stream id with the value of its `s` (session: a token or password) field replaced
/// by `***`, for session records and logs. A stream id without the access control syntax is
/// returned unchanged.
#[must_use]
pub fn redact_srt_streamid(raw: &str) -> String {
    let Some(body) = raw.strip_prefix("#!::") else {
        return raw.to_owned();
    };
    let fields: Vec<String> = body
        .split(',')
        .map(|p| match p.split_once('=') {
            Some((k, v)) if k.trim() == "s" && !v.is_empty() => format!("{k}=***"),
            _ => p.to_owned(),
        })
        .collect();
    format!("#!::{}", fields.join(","))
}

/// Why a client was refused; maps onto the HTTP status of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyKind {
    /// Credentials are missing or invalid (HTTP 401).
    Unauthorized,
    /// The client is not allowed (HTTP 403).
    Forbidden,
    /// The backend answered 404: the stream is not offered to this client.
    NotFound,
    /// The backend answered 429: the client has to wait.
    TooManyRequests,
}

impl DenyKind {
    /// The HTTP status a refused HTTP client gets.
    #[must_use]
    pub fn http_status(self) -> u16 {
        match self {
            Self::Unauthorized => 401,
            Self::Forbidden => 403,
            Self::NotFound => 404,
            Self::TooManyRequests => 429,
        }
    }

    /// The refusal for the status of a 4xx answer of an access backend: 401, 403, 404 and 429
    /// are passed on, every other 4xx is a plain 403.
    #[must_use]
    pub fn from_backend_status(status: u16) -> Self {
        match status {
            401 => Self::Unauthorized,
            404 => Self::NotFound,
            429 => Self::TooManyRequests,
            _ => Self::Forbidden,
        }
    }
}

/// The answer of a decider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Whether the client is admitted.
    pub allow: bool,
    /// The user the client is known as; recorded in its session.
    pub user: Option<String>,
    /// Short explanation (for a refused client, and for logs). Never contains secrets.
    pub reason: Option<String>,
    /// Close the session after this long.
    pub max_duration: Option<Duration>,
    /// Kind of refusal; ignored when `allow` is true.
    pub deny: DenyKind,
    /// Ask the decider again this often while the session runs; a refusal closes the
    /// session with [`REASON_ACCESS_REVOKED`]. Ignored when `allow` is false.
    pub recheck: Option<Duration>,
    /// The viewer of a signed token: recorded in the session, and its per-viewer limit is
    /// enforced when the session opens ([`supervise`]). Ignored when `allow` is false.
    pub grant: Option<ViewerGrant>,
}

impl Decision {
    /// Admit the client, known as `user`.
    #[must_use]
    pub fn allow(user: Option<String>) -> Self {
        Self {
            allow: true,
            user,
            reason: None,
            max_duration: None,
            deny: DenyKind::Forbidden,
            recheck: None,
            grant: None,
        }
    }

    /// Refuse the client: it is not allowed (403).
    #[must_use]
    pub fn forbidden(reason: impl Into<String>) -> Self {
        Self::deny(DenyKind::Forbidden, reason)
    }

    /// Refuse the client: credentials are missing or invalid (401).
    #[must_use]
    pub fn unauthorized(reason: impl Into<String>) -> Self {
        Self::deny(DenyKind::Unauthorized, reason)
    }

    /// Refuse the client with the given kind of refusal.
    #[must_use]
    pub fn refused(kind: DenyKind, reason: impl Into<String>) -> Self {
        Self::deny(kind, reason)
    }

    fn deny(deny: DenyKind, reason: impl Into<String>) -> Self {
        Self {
            allow: false,
            user: None,
            reason: Some(reason.into()),
            max_duration: None,
            deny,
            recheck: None,
            grant: None,
        }
    }

    /// The same decision with a maximum session duration.
    #[must_use]
    pub fn with_max_duration(mut self, max: Duration) -> Self {
        self.max_duration = Some(max);
        self
    }
}

/// Decides whether a client may receive (or publish) a stream.
#[async_trait]
pub trait AccessDecider: Send + Sync + fmt::Debug + 'static {
    /// Decide about one connection attempt. Must not panic; on internal errors return a
    /// refusal (or an admission, if the operator configured fail-open).
    async fn decide(&self, request: &AccessRequest) -> Decision;
}

/// Admits everybody (the default until a policy is installed).
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAll;

#[async_trait]
impl AccessDecider for AllowAll {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        Decision::allow(request.user.clone())
    }
}

/// Called after a client was admitted, before it is served: lets an on-demand stream start.
/// See [`crate::stream::on_demand`].
#[async_trait]
pub trait DemandHook: Send + Sync + fmt::Debug + 'static {
    /// The client of `request` was admitted. May wait (a stream that is starting); the client
    /// is served after this returns.
    async fn admitted(&self, request: &AccessRequest);
}

/// The replaceable decider shared by every admission point. Cheap to clone; clones share the
/// same slot, so [`AccessGate::set`] reaches all of them.
#[derive(Clone)]
pub struct AccessGate {
    slot: Arc<ArcSwap<Arc<dyn AccessDecider>>>,
    demand: Arc<ArcSwap<Option<Arc<dyn DemandHook>>>>,
}

impl Default for AccessGate {
    fn default() -> Self {
        Self::new(Arc::new(AllowAll))
    }
}

impl fmt::Debug for AccessGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AccessGate")
            .field(&**self.slot.load())
            .finish()
    }
}

impl AccessGate {
    /// A gate with `decider` installed.
    #[must_use]
    pub fn new(decider: Arc<dyn AccessDecider>) -> Self {
        Self {
            slot: Arc::new(ArcSwap::from_pointee(decider)),
            demand: Arc::new(ArcSwap::from_pointee(None)),
        }
    }

    /// Installs the hook that starts on-demand streams for admitted clients.
    pub fn set_demand_hook(&self, hook: Arc<dyn DemandHook>) {
        self.demand.store(Arc::new(Some(hook)));
    }

    /// Replaces the decider for every later decision.
    pub fn set(&self, decider: Arc<dyn AccessDecider>) {
        self.slot.store(Arc::new(decider));
    }

    /// The current decider.
    #[must_use]
    pub fn decider(&self) -> Arc<dyn AccessDecider> {
        Arc::clone(&self.slot.load())
    }

    /// Asks the current decider. An admitted client of a play protocol then goes through the
    /// demand hook (on-demand streams start and the call returns once they are on air).
    /// Re-checks of running sessions, SRT publishers and EPG fetches do not wake anything.
    pub async fn decide(&self, request: &AccessRequest) -> Decision {
        let decision = self.decider().decide(request).await;
        if decision.allow
            && !request.recheck
            && matches!(
                request.protocol,
                AccessProtocol::HttpTs
                    | AccessProtocol::Hls
                    | AccessProtocol::Dash
                    | AccessProtocol::Icecast
                    | AccessProtocol::Srt
                    | AccessProtocol::Rtmp
                    | AccessProtocol::Rtsp
                    | AccessProtocol::WebRtc
            )
            && let Some(hook) = (**self.demand.load()).clone()
        {
            hook.admitted(request).await;
        }
        decision
    }
}

/// Enforces an admission on a running session: closes it after `decision.max_duration`
/// ([`REASON_MAX_DURATION`]) and re-checks it every `decision.recheck` with `request` (marked
/// as a re-check and carrying the session id); a refusal closes it with
/// [`REASON_ACCESS_REVOKED`]. A decision with a [`ViewerGrant`] records the viewer in the
/// session and enforces its per-viewer limit ([`crate::SessionRegistry`]): the oldest
/// sessions of the viewer end with [`REASON_REPLACED`] (or switch to the notice stream), or,
/// with [`OnLimit::Refuse`], this one ends with [`REASON_VIEWER_LIMIT`]. Needs a tokio
/// runtime.
pub fn supervise(
    gate: &AccessGate,
    request: &AccessRequest,
    decision: &Decision,
    session: &Arc<Session>,
) {
    if decision.allow
        && let Some(grant) = &decision.grant
    {
        crate::session::admit_viewer(session, grant);
    }
    let mut request = request.clone();
    request.session_id = Some(session.id().get());
    let closer = Arc::clone(session);
    supervise_with(
        gate,
        request,
        decision,
        session.cancel_token().clone(),
        move |reason| closer.close(reason),
    );
}

/// [`supervise`] for a client that is not a [`Session`] (an SRT publisher): `ended` is
/// cancelled when the client goes away, `close` ends it with a reason.
pub fn supervise_with(
    gate: &AccessGate,
    mut request: AccessRequest,
    decision: &Decision,
    ended: tokio_util::sync::CancellationToken,
    close: impl Fn(&'static str) + Send + 'static,
) {
    if !decision.allow || (decision.max_duration.is_none() && decision.recheck.is_none()) {
        return;
    }
    let gate = gate.clone();
    let max = decision.max_duration;
    let mut interval = decision.recheck;
    request.recheck = true;
    tokio::spawn(async move {
        let deadline = max.map(|m| tokio::time::Instant::now() + m);
        loop {
            let until_deadline = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            let next_check = async {
                match interval {
                    Some(i) => tokio::time::sleep(i).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = ended.cancelled() => return,
                () = until_deadline => {
                    close(REASON_MAX_DURATION);
                    return;
                }
                () = next_check => {
                    let again = gate.decide(&request).await;
                    if ended.is_cancelled() {
                        return;
                    }
                    if !again.allow {
                        tracing::info!(
                            stream = %request.stream,
                            output = %request.output,
                            protocol = %request.protocol,
                            session = ?request.session_id,
                            reason = again.reason.as_deref().unwrap_or("refused"),
                            "access revoked on re-check; closing the session"
                        );
                        close(REASON_ACCESS_REVOKED);
                        return;
                    }
                    // A config change may switch re-checks off (or change the interval).
                    interval = again.recheck;
                    if interval.is_none() && deadline.is_none() {
                        return;
                    }
                }
            }
        }
    });
}

/// Closes `session` after `max` unless it ended before. Needs a tokio runtime.
pub fn enforce_max_duration(session: &Arc<Session>, max: Duration) {
    let session = Arc::clone(session);
    tokio::spawn(async move {
        let cancel = session.cancel_token().clone();
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(max) => session.close(REASON_MAX_DURATION),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct DenyEverything;

    #[async_trait]
    impl AccessDecider for DenyEverything {
        async fn decide(&self, _request: &AccessRequest) -> Decision {
            Decision::forbidden("no")
        }
    }

    #[tokio::test]
    async fn gate_starts_open_and_can_be_replaced_for_all_clones() {
        let gate = AccessGate::default();
        let clone = gate.clone();
        let mut request = AccessRequest::new(
            StreamId::new("s"),
            OutputId::new("o"),
            AccessProtocol::HttpTs,
        );
        request.user = Some("ann".into());
        let d = clone.decide(&request).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        gate.set(Arc::new(DenyEverything));
        let d = clone.decide(&request).await;
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Forbidden);
    }

    #[test]
    fn srt_streamid_fields() {
        let fields = parse_srt_streamid("#!::r=live/one,u=ann,s=tok=en,m=publish,custom=1");
        assert_eq!(
            fields,
            vec![
                ("r".to_owned(), "live/one".to_owned()),
                ("u".to_owned(), "ann".to_owned()),
                ("s".to_owned(), "tok=en".to_owned()),
                ("m".to_owned(), "publish".to_owned()),
                ("custom".to_owned(), "1".to_owned()),
            ]
        );
        assert!(parse_srt_streamid("live/one").is_empty());
        assert!(parse_srt_streamid(&format!("#!::r={}", "x".repeat(600))).is_empty());
        let r = AccessRequest::new(StreamId::new("s"), OutputId::new("o"), AccessProtocol::Srt)
            .with_srt_streamid(Some("#!::u=ann,s=secret".into()));
        assert_eq!(r.token.as_deref(), Some("secret"));
        let r = AccessRequest::new(StreamId::new("s"), OutputId::new("o"), AccessProtocol::Srt)
            .with_srt_streamid(Some("plain".into()));
        assert_eq!(r.token, None);
        assert_eq!(r.srt_streamid.as_deref(), Some("plain"));
    }

    #[test]
    fn srt_streamid_redaction_hides_the_session_field() {
        assert_eq!(
            redact_srt_streamid("#!::r=live,u=ann,s=secret,m=request"),
            "#!::r=live,u=ann,s=***,m=request"
        );
        assert_eq!(redact_srt_streamid("#!::r=live,s="), "#!::r=live,s=");
        assert_eq!(redact_srt_streamid("plain"), "plain");
    }

    /// Admits until `revoked` is set; counts the re-checks.
    #[derive(Debug, Default)]
    struct Revocable {
        revoked: std::sync::atomic::AtomicBool,
        rechecks: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl AccessDecider for Revocable {
        async fn decide(&self, request: &AccessRequest) -> Decision {
            use std::sync::atomic::Ordering;
            if request.recheck {
                assert!(request.session_id.is_some());
                self.rechecks.fetch_add(1, Ordering::SeqCst);
            }
            if self.revoked.load(Ordering::SeqCst) {
                Decision::forbidden("revoked")
            } else {
                let mut d = Decision::allow(None);
                d.recheck = Some(Duration::from_secs(10));
                d
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn supervise_closes_a_revoked_session() {
        use std::sync::atomic::Ordering;
        let decider = Arc::new(Revocable::default());
        let gate = AccessGate::new(decider.clone());
        let sessions = crate::SessionRegistry::new();
        let guard = sessions
            .open(
                crate::NewSession {
                    stream: StreamId::new("s"),
                    output: OutputId::new("o"),
                    remote: None,
                    user_agent: None,
                    protocol: crate::session::SessionProtocol::HttpTs,
                    peer_info: None,
                    user: None,
                    query: Vec::new(),
                    parent_cancel: tokio_util::sync::CancellationToken::new(),
                },
                None,
            )
            .unwrap();
        let request = AccessRequest::new(
            StreamId::new("s"),
            OutputId::new("o"),
            AccessProtocol::HttpTs,
        );
        let decision = gate.decide(&request).await;
        supervise(&gate, &request, &decision, guard.session());
        tokio::time::sleep(Duration::from_secs(25)).await;
        assert_eq!(decider.rechecks.load(Ordering::SeqCst), 2);
        assert!(!guard.session().is_closed());
        decider.revoked.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(guard.session().is_closed());
        assert_eq!(guard.session().close_reason(), Some(REASON_ACCESS_REVOKED));
    }

    fn open(sessions: &crate::SessionRegistry) -> crate::SessionGuard {
        sessions
            .open(
                crate::NewSession {
                    stream: StreamId::new("s"),
                    output: OutputId::new("o"),
                    remote: None,
                    user_agent: None,
                    protocol: crate::session::SessionProtocol::HttpTs,
                    peer_info: None,
                    user: None,
                    query: Vec::new(),
                    parent_cancel: tokio_util::sync::CancellationToken::new(),
                },
                None,
            )
            .unwrap()
    }

    fn viewer_decision(viewer: &str, max: u32, on_limit: OnLimit, fp: &str) -> Decision {
        let mut d = Decision::allow(Some(viewer.to_owned()));
        d.grant = Some(ViewerGrant {
            viewer: Some(viewer.to_owned()),
            token_fp: fp.to_owned(),
            bind: None,
            limit: Some(ViewerLimit {
                max_streams: max,
                on_limit,
                notice: (on_limit == OnLimit::Notice).then(|| NoticeTarget {
                    stream: StreamId::new("notice"),
                    duration: Duration::from_secs(60),
                }),
            }),
        });
        d
    }

    fn admit(
        sessions: &crate::SessionRegistry,
        decision: &Decision,
        capable: bool,
    ) -> (
        crate::SessionGuard,
        Option<tokio::sync::watch::Receiver<Option<NoticeTarget>>>,
    ) {
        let guard = open(sessions);
        let rx = capable.then(|| guard.session().notice_requests());
        let request = AccessRequest::new(
            StreamId::new("s"),
            OutputId::new("o"),
            AccessProtocol::HttpTs,
        );
        supervise(sessions.access(), &request, decision, guard.session());
        (guard, rx)
    }

    #[tokio::test]
    async fn the_newest_sessions_of_a_viewer_win() {
        let sessions = crate::SessionRegistry::new();
        let d = viewer_decision("ann", 2, OnLimit::KillOldest, "t1");
        let (a, _) = admit(&sessions, &d, false);
        let (b, _) = admit(&sessions, &d, false);
        assert!(!a.session().is_closed());
        let (c, _) = admit(&sessions, &d, false);
        assert_eq!(a.session().close_reason(), Some(REASON_REPLACED));
        assert_eq!(a.session().end_reason(), REASON_REPLACED);
        assert!(!b.session().is_closed());
        assert!(!c.session().is_closed());
        assert_eq!(c.session().viewer(), Some("ann"));
        assert_eq!(c.session().snapshot().viewer.as_deref(), Some("ann"));
        // Another viewer is counted on its own.
        let (other, _) = admit(
            &sessions,
            &viewer_decision("bob", 1, OnLimit::KillOldest, "t2"),
            false,
        );
        assert!(!other.session().is_closed());
        assert_eq!(sessions.viewer_sessions("ann").len(), 2);
        assert!(sessions.has_token_session(&StreamId::new("s"), &OutputId::new("o"), "t1"));
        assert!(!sessions.has_token_session(&StreamId::new("s"), &OutputId::new("o"), "zz"));
        // Sessions leave the index with their guard.
        drop((a, b, c));
        assert!(sessions.viewer_sessions("ann").is_empty());
        assert!(!sessions.has_token_session(&StreamId::new("s"), &OutputId::new("o"), "t1"));
        drop(other);
        assert!(sessions.inner_viewer_index_is_empty());
    }

    fn open_from(
        sessions: &crate::SessionRegistry,
        protocol: crate::session::SessionProtocol,
        ip: &str,
        ua: &str,
    ) -> crate::SessionGuard {
        sessions
            .open(
                crate::NewSession {
                    stream: StreamId::new("s"),
                    output: OutputId::new("o"),
                    remote: Some(format!("{ip}:4000").parse().unwrap()),
                    user_agent: Some(ua.to_owned()),
                    protocol,
                    peer_info: None,
                    user: None,
                    query: Vec::new(),
                    parent_cancel: tokio_util::sync::CancellationToken::new(),
                },
                None,
            )
            .unwrap()
    }

    #[tokio::test]
    async fn a_token_bound_to_a_session_stays_with_its_client() {
        use crate::session::{SessionProtocol, TokenClient};
        let sessions = crate::SessionRegistry::new();
        let mut d = Decision::allow(None);
        d.grant = Some(ViewerGrant {
            viewer: None,
            token_fp: "fp".into(),
            limit: None,
            bind: Some(SessionBind {
                until: std::time::SystemTime::now() + Duration::from_secs(600),
            }),
        });
        let request = AccessRequest::new(
            StreamId::new("s"),
            OutputId::new("o"),
            AccessProtocol::HttpTs,
        );
        let from = |ip: &str| {
            let mut r = request.clone();
            r.ip = Some(ip.parse().unwrap());
            TokenClient::of_request(&r)
        };
        // Nothing is bound before the first session.
        assert!(sessions.token_client_allowed("fp", &from("192.0.2.1")));
        let first = open_from(&sessions, SessionProtocol::HttpTs, "192.0.2.1", "vlc");
        supervise(sessions.access(), &request, &d, first.session());
        assert!(!first.session().is_closed());
        assert!(sessions.token_client_allowed("fp", &from("192.0.2.1")));
        assert!(!sessions.token_client_allowed("fp", &from("192.0.2.2")));
        // Another client that gets past the backend (a race) is closed.
        let other = open_from(&sessions, SessionProtocol::Srt, "192.0.2.2", "x");
        supervise(sessions.access(), &request, &d, other.session());
        assert_eq!(other.session().close_reason(), Some(REASON_TOKEN_BOUND));
        assert_eq!(other.session().end_reason(), REASON_TOKEN_BOUND);
        assert!(!first.session().is_closed());
        // The same client again (a reconnect): the new session replaces the old one.
        let again = open_from(&sessions, SessionProtocol::HttpTs, "192.0.2.1", "vlc");
        supervise(sessions.access(), &request, &d, again.session());
        assert_eq!(first.session().close_reason(), Some(REASON_REPLACED));
        assert!(!again.session().is_closed());
        // The binding outlives the sessions, until the token expires.
        drop((first, other, again));
        assert!(!sessions.token_client_allowed("fp", &from("192.0.2.2")));
        // HLS and DASH tell clients behind one address apart by their User-Agent.
        let mut hls = request.clone();
        hls.protocol = AccessProtocol::Hls;
        hls.ip = Some("192.0.2.1".parse().unwrap());
        hls.user_agent = Some("other player".into());
        assert!(sessions.token_client_allowed("fp", &TokenClient::of_request(&hls)));
        let mut d2 = d;
        if let Some(g) = d2.grant.as_mut() {
            g.token_fp = "fp2".into();
        }
        let tv = open_from(&sessions, SessionProtocol::Hls, "192.0.2.9", "tv");
        supervise(sessions.access(), &hls, &d2, tv.session());
        hls.ip = Some("192.0.2.9".parse().unwrap());
        assert!(!sessions.token_client_allowed("fp2", &TokenClient::of_request(&hls)));
        hls.user_agent = Some("tv".into());
        assert!(sessions.token_client_allowed("fp2", &TokenClient::of_request(&hls)));
    }

    #[tokio::test]
    async fn refuse_ends_the_newest_session() {
        let sessions = crate::SessionRegistry::new();
        let d = viewer_decision("ann", 1, OnLimit::Refuse, "t1");
        let (a, _) = admit(&sessions, &d, false);
        let (b, _) = admit(&sessions, &d, false);
        assert!(!a.session().is_closed());
        assert_eq!(b.session().close_reason(), Some(REASON_VIEWER_LIMIT));
        assert_eq!(b.session().end_reason(), REASON_VIEWER_LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn notice_switches_capable_sessions_and_ends_the_others() {
        let sessions = crate::SessionRegistry::new();
        let d = viewer_decision("ann", 1, OnLimit::Notice, "t1");
        let (a, rx) = admit(&sessions, &d, true);
        let mut rx = rx.unwrap();
        let (b, _) = admit(&sessions, &d, false);
        // `a` can switch: it is told the notice stream and no longer counts.
        assert!(rx.has_changed().unwrap());
        let target = rx.borrow_and_update().clone().unwrap();
        assert_eq!(target.stream.as_str(), "notice");
        assert!(a.session().is_noticed());
        assert!(!a.session().is_closed());
        assert_eq!(sessions.viewer_sessions("ann").len(), 1);
        // `b` cannot switch: when it is replaced, it ends.
        let (_c, _) = admit(&sessions, &d, true);
        assert_eq!(b.session().close_reason(), Some(REASON_REPLACED));
        // An output that does not switch in time: the session ends anyway.
        tokio::time::sleep(NOTICE_GRACE_FOR_TESTS).await;
        assert_eq!(a.session().close_reason(), Some(REASON_REPLACED));
    }

    const NOTICE_GRACE_FOR_TESTS: Duration = Duration::from_secs(11);

    #[tokio::test]
    async fn concurrent_admissions_converge() {
        let sessions = crate::SessionRegistry::new();
        let d = viewer_decision("ann", 2, OnLimit::KillOldest, "t1");
        let guards: Vec<_> = (0..6).map(|_| open(&sessions)).collect();
        // Every session opened before any was admitted; then all are admitted.
        let request = AccessRequest::new(
            StreamId::new("s"),
            OutputId::new("o"),
            AccessProtocol::HttpTs,
        );
        for g in &guards {
            supervise(sessions.access(), &request, &d, g.session());
        }
        let open: Vec<bool> = guards.iter().map(|g| !g.session().is_closed()).collect();
        assert_eq!(open, vec![false, false, false, false, true, true]);
    }

    #[test]
    fn debug_hides_credentials() {
        let mut request =
            AccessRequest::new(StreamId::new("s"), OutputId::new("o"), AccessProtocol::Srt);
        request.token = Some("secret-token".into());
        request.query = vec![("token".into(), "secret-token".into())];
        request.srt_streamid = Some("#!::u=a,t=secret-token".into());
        let text = format!("{request:?}");
        assert!(!text.contains("secret-token"), "{text}");
    }
}
