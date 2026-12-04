//! `output.resolve`: the destination and credentials of a push output can come from a hook
//! instead of the config (`outputs[].resolve`, `outputs[].push.resolve`; AD-H18 of the hooks
//! plan, rounds 2 and 3).
//!
//! The push drivers (`rtmp` push, `srt` caller, `http_push`, the HLS/DASH push) ask an
//! [`OutputResolver`] through an [`OutputResolveGate`] before they connect or upload; the
//! resolver itself (hook calls, cache, stale answers, answer checks) lives in `gammity-api`,
//! so this crate stays without network code. It mirrors [`crate::InputResolver`] and reuses
//! its [`AddressGuard`], [`TargetOrigin`] and [`ResolveReport`].
//!
//! A resolved destination, key or credential is a secret: it never enters an output
//! fingerprint, a log line, a status or the API. `Debug` of the types here shows no URL,
//! key, header value, credential or parameter value.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use async_trait::async_trait;

use crate::resolve::{AddressGuard, ResolveReport, ResolveState, TargetOrigin, host_label};

/// The output type asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputResolveKind {
    /// `rtmp` in push mode.
    Rtmp,
    /// `srt` in caller mode.
    Srt,
    HttpPush,
    /// `hls` with `push`.
    Hls,
    /// `dash` with `push`.
    Dash,
}

impl OutputResolveKind {
    /// The output type as in the config (`rtmp`, `http_push`, ...).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtmp => "rtmp",
            Self::Srt => "srt",
            Self::HttpPush => "http_push",
            Self::Hls => "hls",
            Self::Dash => "dash",
        }
    }

    /// The URL schemes an answer for this type may use.
    #[must_use]
    pub fn schemes(self) -> &'static [&'static str] {
        match self {
            Self::Rtmp => &["rtmp", "rtmps"],
            Self::Srt => &["srt"],
            Self::HttpPush | Self::Hls | Self::Dash => &["http", "https"],
        }
    }

    /// Whether an answer may carry `headers` and `auth` (the HTTP push family).
    #[must_use]
    pub fn takes_http_auth(self) -> bool {
        matches!(self, Self::HttpPush | Self::Hls | Self::Dash)
    }
}

/// Why the driver asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputResolveReason {
    /// The first connection attempt (or the first upload) of a run.
    Start,
    /// A later connection attempt after the connection ended or failed.
    Reconnect,
    /// The destination refused the credentials in use (RTMP `connect`/`publish` refused, SRT
    /// rejected, an upload answered `401`/`403` or an expired S3 token). Skips the cache; a
    /// stale answer is never used for it.
    Rejected,
    /// The answer in use expires soon (HLS/DASH push, `http_push`). Skips the cache.
    Expiring,
    /// `POST /hooks/test`. Skips the cache and the rate limit; connects nowhere.
    Test,
}

impl OutputResolveReason {
    /// The name in the hook request.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Reconnect => "reconnect",
            Self::Rejected => "rejected",
            Self::Expiring => "expiring",
            Self::Test => "test",
        }
    }

    /// Whether the answer cache is skipped.
    #[must_use]
    pub fn skips_cache(self) -> bool {
        matches!(self, Self::Rejected | Self::Expiring | Self::Test)
    }
}

/// What a push driver asks.
#[derive(Clone)]
pub struct OutputResolveRequest {
    /// The hook id (`resolve.hook`).
    pub hook: String,
    /// Stream and output id: the binding.
    pub stream: String,
    pub output: String,
    pub kind: OutputResolveKind,
    /// The configured address, as configured (the resolver redacts it before it sends it;
    /// for `srt` it is `srt://host:port`). An answer must keep its host unless the hook's
    /// `allowed_hosts` lists another (AD-H19).
    pub url: String,
    /// `resolve.params`.
    pub params: BTreeMap<String, String>,
    pub reason: OutputResolveReason,
    /// Consecutive failed connection attempts.
    pub attempt: u32,
    /// The status that refused the previous credentials (with
    /// [`OutputResolveReason::Rejected`], when the protocol has one).
    pub status: Option<u16>,
}

impl fmt::Debug for OutputResolveRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputResolveRequest")
            .field("hook", &self.hook)
            .field("stream", &self.stream)
            .field("output", &self.output)
            .field("kind", &self.kind)
            .field("params", &self.params.keys().collect::<Vec<_>>())
            .field("reason", &self.reason)
            .field("attempt", &self.attempt)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Upload credentials of an answer (the shape of the config's `PushAuth`).
#[derive(Clone, PartialEq, Eq)]
pub enum ResolvedPushAuth {
    /// `Authorization: Bearer <token>`.
    Bearer { token: String },
    /// HTTP basic authentication.
    Basic { username: String, password: String },
    /// AWS Signature Version 4. `region` and `service` default to the configured ones.
    Sigv4 {
        access_key: String,
        secret_key: String,
        session_token: Option<String>,
        region: Option<String>,
        service: Option<String>,
    },
}

impl ResolvedPushAuth {
    /// The `type` as in the config (`bearer`, `basic`, `sigv4`).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bearer { .. } => "bearer",
            Self::Basic { .. } => "basic",
            Self::Sigv4 { .. } => "sigv4",
        }
    }
}

impl fmt::Debug for ResolvedPushAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bearer { .. } | Self::Basic { .. } => f
                .debug_struct("ResolvedPushAuth")
                .field("type", &self.kind())
                .finish_non_exhaustive(),
            // Region and service are not secret; keys and tokens are.
            Self::Sigv4 {
                session_token,
                region,
                service,
                ..
            } => f
                .debug_struct("ResolvedPushAuth")
                .field("type", &self.kind())
                .field("session_token", &session_token.as_ref().map(|_| "***"))
                .field("region", region)
                .field("service", service)
                .finish_non_exhaustive(),
        }
    }
}

/// A destination and credentials a hook gave for a push output. A field that is `None`
/// (or an empty `headers`) keeps its configured value.
#[derive(Clone)]
pub struct ResolvedPushTarget {
    /// The address to push to.
    pub url: Option<String>,
    /// RTMP: the stream key.
    pub key: Option<String>,
    /// SRT.
    pub streamid: Option<String>,
    pub passphrase: Option<String>,
    /// Request headers on top of the configured ones (HTTP push family).
    pub headers: Vec<(String, String)>,
    /// Replaces the configured `auth` (HTTP push family).
    pub auth: Option<ResolvedPushAuth>,
    /// When the answer expires (`None`: ask again at every connect).
    pub valid_until: Option<Instant>,
    pub origin: TargetOrigin,
    /// Which resolved IP addresses of `url` may be connected to.
    pub guard: AddressGuard,
    /// `url` is absent or on the configured host. When it is not, `url` is on a host listed in
    /// the hook's `allowed_hosts` (every other host is refused by the resolver).
    pub same_host: bool,
}

impl ResolvedPushTarget {
    /// Host and port of the address in use, given the configured address: what a status may
    /// show.
    #[must_use]
    pub fn host_label(&self, configured: &str) -> String {
        host_label(self.url.as_deref().unwrap_or(configured))
    }
}

impl fmt::Debug for ResolvedPushTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let set = |v: &Option<String>| v.as_ref().map(|_| "***");
        f.debug_struct("ResolvedPushTarget")
            .field("host", &self.url.as_deref().map(host_label))
            .field("key", &set(&self.key))
            .field("streamid", &set(&self.streamid))
            .field("passphrase", &set(&self.passphrase))
            .field(
                "headers",
                &self.headers.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .field("auth", &self.auth)
            .field("valid_until", &self.valid_until)
            .field("origin", &self.origin)
            .field("guard", &self.guard)
            .field("same_host", &self.same_host)
            .finish()
    }
}

/// The answer of an output resolver.
#[derive(Debug, Clone)]
pub enum OutputResolveOutcome {
    /// Push with this target (fields it leaves out keep their configured values).
    Resolved(Arc<ResolvedPushTarget>),
    /// Push with the configured address and credentials (no resolver, hook disabled, "no
    /// opinion", or the `configured` failure policy).
    Configured,
    /// No destination for this output right now: the attempt fails with `reason` and the
    /// output's normal reconnect backoff is the retry.
    Unavailable { reason: String },
}

/// Gives push outputs their destination; implemented by the hook engine of `gammity-api`.
#[async_trait]
pub trait OutputResolver: Send + Sync {
    /// The destination for `request`. Must not take long without bound (the hook's timeout
    /// and slot wait bound it).
    async fn resolve(&self, request: OutputResolveRequest) -> OutputResolveOutcome;
}

/// The replaceable output resolver shared by every push driver. Cheap to clone; clones share
/// the slot. The default has no resolver: every request is
/// [`OutputResolveOutcome::Configured`].
#[derive(Clone, Default)]
pub struct OutputResolveGate {
    slot: Arc<ArcSwap<Option<Arc<dyn OutputResolver>>>>,
}

impl fmt::Debug for OutputResolveGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputResolveGate")
            .field("set", &self.slot.load().is_some())
            .finish()
    }
}

impl OutputResolveGate {
    /// A gate with `resolver` installed.
    #[must_use]
    pub fn new(resolver: Arc<dyn OutputResolver>) -> Self {
        let gate = Self::default();
        gate.set(resolver);
        gate
    }

    /// Installs the resolver for every later request.
    pub fn set(&self, resolver: Arc<dyn OutputResolver>) {
        self.slot.store(Arc::new(Some(resolver)));
    }

    /// Asks the resolver; [`OutputResolveOutcome::Configured`] without one.
    pub async fn resolve(&self, request: OutputResolveRequest) -> OutputResolveOutcome {
        let resolver = self.slot.load_full();
        match resolver.as_ref() {
            Some(r) => r.resolve(request).await,
            None => OutputResolveOutcome::Configured,
        }
    }
}

impl ResolveReport {
    /// The hook of a push output answered with `outcome`; `configured` is the output's
    /// configured address (the host shown while the answer keeps it).
    pub fn output_outcome(&self, outcome: &OutputResolveOutcome, configured: &str) {
        match outcome {
            OutputResolveOutcome::Resolved(t) => self.record(
                match t.origin {
                    TargetOrigin::Fresh => ResolveState::Fresh,
                    TargetOrigin::Cached => ResolveState::Cached,
                    TargetOrigin::Stale => ResolveState::Stale,
                },
                t.valid_until,
                Some(t.host_label(configured)),
                None,
            ),
            OutputResolveOutcome::Configured => {
                self.record(ResolveState::Configured, None, None, None);
            }
            OutputResolveOutcome::Unavailable { reason } => {
                self.record(ResolveState::Failed, None, None, Some(reason.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> OutputResolveRequest {
        OutputResolveRequest {
            hook: "vault".into(),
            stream: "news".into(),
            output: "yt".into(),
            kind: OutputResolveKind::Rtmp,
            url: "rtmp://u:s3cr3t@a.rtmp.example.net/live2?k=s3cr3t".into(),
            params: BTreeMap::from([("channel".into(), "s3cr3t".into())]),
            reason: OutputResolveReason::Start,
            attempt: 0,
            status: None,
        }
    }

    #[test]
    fn debug_shows_no_secrets() {
        let text = format!("{:?}", request());
        assert!(!text.contains("s3cr3t"), "{text}");
        assert!(text.contains("channel"), "{text}");
        for auth in [
            ResolvedPushAuth::Bearer {
                token: "s3cr3t".into(),
            },
            ResolvedPushAuth::Basic {
                username: "s3cr3t".into(),
                password: "s3cr3t".into(),
            },
            ResolvedPushAuth::Sigv4 {
                access_key: "s3cr3t".into(),
                secret_key: "s3cr3t".into(),
                session_token: Some("s3cr3t".into()),
                region: Some("eu-west-1".into()),
                service: None,
            },
        ] {
            let target = ResolvedPushTarget {
                url: Some("https://u:s3cr3t@push.example.net:8443/x/s3cr3t?t=s3cr3t".into()),
                key: Some("s3cr3t".into()),
                streamid: Some("s3cr3t".into()),
                passphrase: Some("s3cr3t".into()),
                headers: vec![("X-Token".into(), "s3cr3t".into())],
                auth: Some(auth),
                valid_until: None,
                origin: TargetOrigin::Fresh,
                guard: AddressGuard::strict(),
                same_host: true,
            };
            let text = format!("{target:?}");
            assert!(!text.contains("s3cr3t"), "{text}");
            assert!(text.contains("push.example.net:8443"), "{text}");
            assert!(text.contains("X-Token"), "{text}");
        }
    }

    #[tokio::test]
    async fn a_gate_without_resolver_uses_the_configured_destination() {
        let gate = OutputResolveGate::default();
        assert!(matches!(
            gate.resolve(request()).await,
            OutputResolveOutcome::Configured
        ));
    }

    #[test]
    fn the_report_shows_the_host_in_use() {
        let report = ResolveReport::new("vault");
        let configured = "rtmp://a.rtmp.example.net/live2";
        let target = ResolvedPushTarget {
            url: None,
            key: Some("k".into()),
            streamid: None,
            passphrase: None,
            headers: Vec::new(),
            auth: None,
            valid_until: None,
            origin: TargetOrigin::Cached,
            guard: AddressGuard::any(),
            same_host: true,
        };
        report.output_outcome(
            &OutputResolveOutcome::Resolved(Arc::new(target)),
            configured,
        );
        let s = report.snapshot().unwrap();
        assert_eq!(s.state, ResolveState::Cached);
        assert_eq!(s.host.as_deref(), Some("a.rtmp.example.net"));
        report.output_outcome(
            &OutputResolveOutcome::Unavailable {
                reason: "refused".into(),
            },
            configured,
        );
        let s = report.snapshot().unwrap();
        assert_eq!(s.state, ResolveState::Failed);
        assert_eq!(s.error.as_deref(), Some("refused"));
    }

    #[test]
    fn reasons_and_kinds() {
        assert!(OutputResolveReason::Rejected.skips_cache());
        assert!(OutputResolveReason::Expiring.skips_cache());
        assert!(OutputResolveReason::Test.skips_cache());
        assert!(!OutputResolveReason::Reconnect.skips_cache());
        assert_eq!(OutputResolveKind::HttpPush.as_str(), "http_push");
        assert!(OutputResolveKind::Dash.takes_http_auth());
        assert!(!OutputResolveKind::Srt.takes_http_auth());
    }
}
