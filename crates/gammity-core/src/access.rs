//! Access decisions for stream delivery (play clients) and, later, publishers.
//!
//! Every place that admits a client to a stream (the HTTP-TS play router, SRT listener
//! outputs, later HLS/DASH and SRT publish listeners) builds an [`AccessRequest`] and asks the
//! [`AccessDecider`] of its [`AccessGate`] for a [`Decision`]. The gate is shared through the
//! [`crate::SessionRegistry`] ([`crate::SessionRegistry::access`]), so every output that
//! records sessions reaches the same policy without extra wiring.
//!
//! The built-in policy (CIDR allow/deny, signed tokens, logged-in users) lives in
//! `gammity-api`; task 3.4b adds external backends by implementing [`AccessDecider`] (or by
//! wrapping the built-in one). A decider must never be called on the packet path: callers ask
//! once per connection attempt.
//!
//! Deciders are async because a backend may ask a remote service. Callers that must not wait
//! long (the SRT listener) bound the wait themselves.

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

/// The delivery protocol a client uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessProtocol {
    /// HTTP-TS (`/play/{id}`).
    HttpTs,
    /// HLS playlist or segment.
    Hls,
    /// DASH manifest or segment.
    Dash,
    /// SRT caller connecting to a listener output.
    Srt,
    /// SRT caller publishing to a listener input (task 3.4b).
    SrtPublish,
}

impl AccessProtocol {
    /// Stable lowercase name (`http_ts`, `hls`, `dash`, `srt`, `srt_publish`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HttpTs => "http_ts",
            Self::Hls => "hls",
            Self::Dash => "dash",
            Self::Srt => "srt",
            Self::SrtPublish => "srt_publish",
        }
    }

    /// Whether the client presents an HTTP request (and can carry `?token=` or a cookie).
    #[must_use]
    pub fn is_http(self) -> bool {
        matches!(self, Self::HttpTs | Self::Hls | Self::Dash)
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
    /// The SRT stream id of an SRT caller, raw.
    pub srt_streamid: Option<String>,
    /// The user already authenticated by the transport (dashboard session cookie or API
    /// token on an HTTP request), if any.
    pub user: Option<String>,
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
            srt_streamid: None,
            user: None,
        }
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
            .finish_non_exhaustive()
    }
}

/// Why a client was refused; maps onto the HTTP status of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyKind {
    /// Credentials are missing or invalid (HTTP 401).
    Unauthorized,
    /// The client is not allowed (HTTP 403).
    Forbidden,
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

    fn deny(deny: DenyKind, reason: impl Into<String>) -> Self {
        Self {
            allow: false,
            user: None,
            reason: Some(reason.into()),
            max_duration: None,
            deny,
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

/// The replaceable decider shared by every admission point. Cheap to clone; clones share the
/// same slot, so [`AccessGate::set`] reaches all of them.
#[derive(Clone)]
pub struct AccessGate {
    slot: Arc<ArcSwap<Arc<dyn AccessDecider>>>,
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
        }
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

    /// Asks the current decider.
    pub async fn decide(&self, request: &AccessRequest) -> Decision {
        let decider = self.decider();
        decider.decide(request).await
    }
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
