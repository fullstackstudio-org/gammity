//! `input.resolve`: the address (and credentials) an input opens can come from a hook instead
//! of the config (`inputs[].resolve`, docs/hooks.md).
//!
//! The input drivers ask an [`InputResolver`] through a [`ResolveGate`] before they connect;
//! the resolver itself (hook calls, cache, stale answers, answer checks) lives in
//! `gammity-api`, so this crate stays without network code. Like the [`crate::AccessGate`],
//! a resolver is never asked on the packet path: once per connection attempt, when the
//! address was refused, before an answer expires (HLS) and for a probe.
//!
//! A resolved address is a secret (it usually carries a token): it never enters a
//! [`crate::SourceKey`], a log line or a status. `Debug` of the types here shows no URL,
//! header value, credential or parameter value.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use async_trait::async_trait;

/// The input type asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolveKind {
    Http,
    Hls,
    Rtsp,
    Rtmp,
    Srt,
}

impl ResolveKind {
    /// The input type as in the config (`http`, `hls`, ...).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Hls => "hls",
            Self::Rtsp => "rtsp",
            Self::Rtmp => "rtmp",
            Self::Srt => "srt",
        }
    }

    /// The URL schemes an answer for this type may use.
    #[must_use]
    pub fn schemes(self) -> &'static [&'static str] {
        match self {
            Self::Http | Self::Hls => &["http", "https"],
            Self::Rtsp => &["rtsp", "rtsps"],
            Self::Rtmp => &["rtmp", "rtmps"],
            Self::Srt => &["srt"],
        }
    }

    /// Whether an answer may carry `mirrors` and `headers`.
    #[must_use]
    pub fn takes_mirrors(self) -> bool {
        matches!(self, Self::Http | Self::Hls)
    }
}

/// Why the driver asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolveReason {
    /// The first connection attempt of a run.
    Start,
    /// A later attempt after the connection ended or failed.
    Reconnect,
    /// The address in use was refused (`401`, `403`, `404`, `410`, a rejected handshake).
    /// Skips the cache; a stale answer is never used for it.
    Rejected,
    /// The answer in use expires soon (HLS).
    Expiring,
    /// `POST /inputs/probe`. Skips the cache.
    Probe,
}

impl ResolveReason {
    /// The name in the hook request.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Reconnect => "reconnect",
            Self::Rejected => "rejected",
            Self::Expiring => "expiring",
            Self::Probe => "probe",
        }
    }

    /// Whether the answer cache is skipped.
    #[must_use]
    pub fn skips_cache(self) -> bool {
        matches!(self, Self::Rejected | Self::Probe | Self::Expiring)
    }
}

/// What a driver asks.
#[derive(Clone)]
pub struct ResolveRequest {
    /// The hook id (`resolve.hook`).
    pub hook: String,
    /// Stream and input id: the binding.
    pub stream: String,
    pub input: String,
    pub kind: ResolveKind,
    /// The configured address, as configured (the resolver redacts it before it sends it;
    /// for `srt` it is `srt://host:port`).
    pub url: String,
    /// `resolve.params`.
    pub params: BTreeMap<String, String>,
    pub reason: ResolveReason,
    /// Consecutive failed connection attempts.
    pub attempt: u32,
    /// The status that refused the previous address (with [`ResolveReason::Rejected`]).
    pub status: Option<u16>,
}

impl fmt::Debug for ResolveRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolveRequest")
            .field("hook", &self.hook)
            .field("stream", &self.stream)
            .field("input", &self.input)
            .field("kind", &self.kind)
            .field("params", &self.params.keys().collect::<Vec<_>>())
            .field("reason", &self.reason)
            .field("attempt", &self.attempt)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Credentials of a resolved address; which ones are set depends on the input type.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedCredentials {
    /// RTSP.
    pub username: Option<String>,
    pub password: Option<String>,
    /// RTMP: the stream name and key.
    pub name: Option<String>,
    pub key: Option<String>,
    /// SRT.
    pub streamid: Option<String>,
    pub passphrase: Option<String>,
}

impl fmt::Debug for ResolvedCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let set = |v: &Option<String>| v.as_ref().map(|_| "***");
        f.debug_struct("ResolvedCredentials")
            .field("username", &set(&self.username))
            .field("password", &set(&self.password))
            .field("name", &set(&self.name))
            .field("key", &set(&self.key))
            .field("streamid", &set(&self.streamid))
            .field("passphrase", &set(&self.passphrase))
            .finish()
    }
}

/// Where a resolved target came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOrigin {
    /// A call just now.
    Fresh,
    /// The cache (within the answer's TTL).
    Cached,
    /// An old answer, used because the hook failed (within `max_stale_s`).
    Stale,
}

/// Which addresses a driver may connect to for a resolved target (Security Considerations of
/// the hooks plan): loopback, link-local, unspecified and multicast addresses are refused
/// unless the hook's `allowed_hosts` names the host explicitly; private ranges are fine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressGuard {
    special_allowed: bool,
}

impl AddressGuard {
    /// The guard of a target whose hosts are not all listed in `allowed_hosts`.
    #[must_use]
    pub fn strict() -> Self {
        Self {
            special_allowed: false,
        }
    }

    /// No restriction: the configured address, or a host the operator listed.
    #[must_use]
    pub fn any() -> Self {
        Self {
            special_allowed: true,
        }
    }

    /// Whether `ip` may be connected to.
    #[must_use]
    pub fn allows(&self, ip: IpAddr) -> bool {
        self.special_allowed || !is_special(ip)
    }
}

/// The address policy of an input that carries a `guard` (an input a `source.discover` hook
/// wrote, docs/hooks-source-discover.md): every host it connects to, including the hosts of
/// redirects and of HLS playlists and segments, gets [`AddressGuard::strict`] unless the host
/// is listed exactly in the guard's `allowed_hosts` (a name written out in full, or the
/// address itself), which gets [`AddressGuard::any`]. A `*.suffix` entry matches names only:
/// a matching name keeps the strict guard, so it cannot be pointed at loopback or a metadata
/// service. The decision is per host, so a redirect from a listed host to an unlisted one is
/// checked on its own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostTrust {
    exact: Vec<String>,
    ips: Vec<IpAddr>,
}

impl HostTrust {
    /// The trust of the entries of an `allowed_hosts` list (same syntax as the hooks').
    #[must_use]
    pub fn new(entries: &[String]) -> Self {
        let mut trust = Self::default();
        for e in entries {
            let e = e.trim().trim_end_matches('.').to_ascii_lowercase();
            let bare = e.trim_start_matches('[').trim_end_matches(']');
            if let Ok(ip) = bare.parse::<IpAddr>() {
                trust.ips.push(ip);
            } else if e.starts_with("*.") || e == "*" {
                // A pattern trusts names, not addresses: such hosts keep the strict guard.
            } else if !e.is_empty() {
                trust.exact.push(e);
            }
        }
        trust
    }

    /// The guard of the addresses of `host` (a name or an address literal, with or without
    /// brackets).
    #[must_use]
    pub fn guard_for(&self, host: &str) -> AddressGuard {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let listed = match bare.parse::<IpAddr>() {
            Ok(ip) => self.ips.contains(&ip),
            Err(_) => {
                let name = bare.trim_end_matches('.').to_ascii_lowercase();
                self.exact.contains(&name)
            }
        };
        if listed {
            AddressGuard::any()
        } else {
            AddressGuard::strict()
        }
    }

    /// Whether `ip`, an address of `host`, may be connected to.
    #[must_use]
    pub fn allows(&self, host: &str, ip: IpAddr) -> bool {
        self.guard_for(host).allows(ip)
    }
}

/// Loopback, link-local, unspecified or multicast (IPv4-mapped IPv6 addresses count as their
/// IPv4 address).
#[must_use]
pub fn is_special(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => special_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => special_v4(v4),
            None => special_v6(v6),
        },
    }
}

fn special_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
}

fn special_v6(ip: Ipv6Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (ip.segments()[0] & 0xffc0) == 0xfe80
}

/// An address (and credentials) a hook gave for an input.
#[derive(Clone)]
pub struct ResolvedTarget {
    /// The address to open.
    pub url: String,
    /// More addresses of the same content (`http`, `hls`).
    pub mirrors: Vec<String>,
    /// Request headers for these addresses only (`http`, `hls`).
    pub headers: Vec<(String, String)>,
    pub credentials: ResolvedCredentials,
    /// When the answer expires (`None`: ask again at every connect).
    pub valid_until: Option<Instant>,
    pub origin: TargetOrigin,
    /// The input's configured credentials may be sent to `url` (same host as configured, or a
    /// host listed in `allowed_hosts`).
    pub use_configured_credentials: bool,
    /// The hosts (lower case) of `url` and `mirrors` that may get the input's configured
    /// headers by the same rule (`http`, `hls`). A host of the answer that is not in it gets
    /// the answer's own headers only.
    pub credential_hosts: Vec<String>,
    /// Which resolved IP addresses may be connected to.
    pub guard: AddressGuard,
}

impl ResolvedTarget {
    /// Host and port of the main address: what a status may show.
    #[must_use]
    pub fn host_label(&self) -> String {
        host_label(&self.url)
    }
}

impl fmt::Debug for ResolvedTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedTarget")
            .field("host", &self.host_label())
            .field("mirrors", &self.mirrors.len())
            .field(
                "headers",
                &self.headers.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .field("credentials", &self.credentials)
            .field("valid_until", &self.valid_until)
            .field("origin", &self.origin)
            .field(
                "use_configured_credentials",
                &self.use_configured_credentials,
            )
            .field("credential_hosts", &self.credential_hosts.len())
            .field("guard", &self.guard)
            .finish()
    }
}

/// `host:port` of a URL-shaped address, without user info, path or query.
#[must_use]
pub fn host_label(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host.is_empty() {
        "?".to_owned()
    } else {
        host.to_owned()
    }
}

/// The answer of a resolver.
#[derive(Debug, Clone)]
pub enum ResolveOutcome {
    /// Open this target.
    Resolved(Arc<ResolvedTarget>),
    /// Open the configured address (no resolver, hook disabled, "no opinion", or the
    /// `configured` failure policy).
    Configured,
    /// No address for this input right now: the attempt fails with `reason`, the normal
    /// backoff and failover take over.
    Unavailable { reason: String },
}

/// Gives inputs their address; implemented by the hook engine of `gammity-api`.
#[async_trait]
pub trait InputResolver: Send + Sync {
    /// The address for `request`. Must not take long without bound (the hook's timeout
    /// and slot wait bound it).
    async fn resolve(&self, request: ResolveRequest) -> ResolveOutcome;
}

/// The replaceable resolver shared by every driver. Cheap to clone; clones share the slot.
/// The default has no resolver: every request is [`ResolveOutcome::Configured`].
#[derive(Clone, Default)]
pub struct ResolveGate {
    slot: Arc<ArcSwap<Option<Arc<dyn InputResolver>>>>,
}

impl fmt::Debug for ResolveGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolveGate")
            .field("set", &self.slot.load().is_some())
            .finish()
    }
}

impl ResolveGate {
    /// A gate with `resolver` installed.
    #[must_use]
    pub fn new(resolver: Arc<dyn InputResolver>) -> Self {
        let gate = Self::default();
        gate.set(resolver);
        gate
    }

    /// Installs the resolver for every later request.
    pub fn set(&self, resolver: Arc<dyn InputResolver>) {
        self.slot.store(Arc::new(Some(resolver)));
    }

    /// Asks the resolver; [`ResolveOutcome::Configured`] without one.
    pub async fn resolve(&self, request: ResolveRequest) -> ResolveOutcome {
        let resolver = self.slot.load_full();
        match resolver.as_ref() {
            Some(r) => r.resolve(request).await,
            None => ResolveOutcome::Configured,
        }
    }
}

/// The resolve state of an input, for status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveState {
    /// Waiting for the hook.
    Resolving,
    Fresh,
    Cached,
    Stale,
    /// The configured address is used.
    Configured,
    /// No address (the hook refused or failed).
    Failed,
}

impl ResolveState {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resolving => "resolving",
            Self::Fresh => "fresh",
            Self::Cached => "cached",
            Self::Stale => "stale",
            Self::Configured => "configured",
            Self::Failed => "failed",
        }
    }
}

/// What the status shows of the resolving of one input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveSnapshot {
    pub hook: String,
    pub state: ResolveState,
    /// When the state was set, Unix milliseconds.
    pub at_ms: u64,
    /// Seconds until the answer in use expires.
    pub expires_in_s: Option<u64>,
    /// Host and port of the address in use (never the URL).
    pub host: Option<String>,
    /// Why there is no address.
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct ReportState {
    state: ResolveState,
    at_ms: u64,
    valid_until: Option<Instant>,
    host: Option<String>,
    error: Option<String>,
}

/// The resolve state of an input, kept by its factory and read by the status.
#[derive(Debug)]
pub struct ResolveReport {
    hook: String,
    state: Mutex<Option<ReportState>>,
}

impl ResolveReport {
    /// A report for an input bound to `hook`.
    #[must_use]
    pub fn new(hook: &str) -> Arc<Self> {
        Arc::new(Self {
            hook: hook.to_owned(),
            state: Mutex::new(None),
        })
    }

    fn set(&self, state: ReportState) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
    }

    /// The driver waits for the hook.
    pub fn resolving(&self) {
        let previous = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        self.set(ReportState {
            state: ResolveState::Resolving,
            at_ms: now_ms(),
            valid_until: previous.as_ref().and_then(|p| p.valid_until),
            host: previous.and_then(|p| p.host),
            error: None,
        });
    }

    /// The hook answered with `outcome`.
    pub fn outcome(&self, outcome: &ResolveOutcome) {
        match outcome {
            ResolveOutcome::Resolved(t) => self.record(
                match t.origin {
                    TargetOrigin::Fresh => ResolveState::Fresh,
                    TargetOrigin::Cached => ResolveState::Cached,
                    TargetOrigin::Stale => ResolveState::Stale,
                },
                t.valid_until,
                Some(t.host_label()),
                None,
            ),
            ResolveOutcome::Configured => self.record(ResolveState::Configured, None, None, None),
            ResolveOutcome::Unavailable { reason } => {
                self.record(ResolveState::Failed, None, None, Some(reason.clone()));
            }
        }
    }

    /// Sets the state now (shared by the input and the output outcomes).
    pub(crate) fn record(
        &self,
        state: ResolveState,
        valid_until: Option<Instant>,
        host: Option<String>,
        error: Option<String>,
    ) {
        self.set(ReportState {
            state,
            at_ms: now_ms(),
            valid_until,
            host,
            error,
        });
    }

    /// The current state (`None` before the first request).
    #[must_use]
    pub fn snapshot(&self) -> Option<ResolveSnapshot> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let now = Instant::now();
        Some(ResolveSnapshot {
            hook: self.hook.clone(),
            state: state.state,
            at_ms: state.at_ms,
            expires_in_s: state
                .valid_until
                .map(|v| v.saturating_duration_since(now).as_secs()),
            host: state.host,
            error: state.error,
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_address_guard_table() {
        let strict = AddressGuard::strict();
        for refused in [
            "127.0.0.1",
            "127.1.2.3",
            "169.254.169.254",
            "0.0.0.0",
            "224.0.0.1",
            "239.1.1.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            assert!(!strict.allows(ip(refused)), "{refused}");
            assert!(AddressGuard::any().allows(ip(refused)), "{refused}");
        }
        for allowed in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.10",
            "100.64.0.1",
            "198.51.100.7",
            "fd00::1",
            "2001:db8::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(strict.allows(ip(allowed)), "{allowed}");
        }
    }

    #[test]
    fn host_trust_is_per_host() {
        let trust = HostTrust::new(&[
            "Local.Example.".to_owned(),
            "*.cdn.example".to_owned(),
            "[::1]".to_owned(),
        ]);
        assert!(trust.allows("local.example", ip("127.0.0.1")));
        // A `*.suffix` pattern matches names only: what such a name resolves to still gets
        // the strict guard, so a matching name cannot reach loopback or a metadata service.
        assert!(!trust.allows("edge.cdn.example", ip("169.254.169.254")));
        assert!(!trust.allows("edge.cdn.example", ip("127.0.0.1")));
        assert!(trust.allows("edge.cdn.example", ip("192.0.2.10")));
        assert!(trust.allows("[::1]", ip("::1")));
        assert!(trust.allows("::1", ip("::1")));
        // Unlisted hosts get the strict guard, even when a listed host redirects to them.
        assert!(!trust.allows("cdn.example", ip("127.0.0.1")));
        assert!(!trust.allows("other.example", ip("169.254.169.254")));
        assert!(!trust.allows("127.0.0.1", ip("127.0.0.1")));
        assert!(trust.allows("other.example", ip("192.0.2.10")));
        assert!(!HostTrust::new(&[]).allows("localhost", ip("127.0.0.1")));
    }

    #[test]
    fn debug_shows_no_secrets() {
        let target = ResolvedTarget {
            url: "https://edge.example.net:8443/live/index.m3u8?token=s3cr3t".into(),
            mirrors: vec!["https://b.example.net/x?token=s3cr3t".into()],
            headers: vec![("Authorization".into(), "Bearer s3cr3t".into())],
            credentials: ResolvedCredentials {
                password: Some("s3cr3t".into()),
                passphrase: Some("s3cr3t".into()),
                ..ResolvedCredentials::default()
            },
            valid_until: None,
            origin: TargetOrigin::Fresh,
            use_configured_credentials: false,
            credential_hosts: vec!["edge.example.net".into()],
            guard: AddressGuard::strict(),
        };
        let text = format!("{target:?}");
        assert!(!text.contains("s3cr3t"), "{text}");
        assert!(text.contains("edge.example.net:8443"), "{text}");
        let request = ResolveRequest {
            hook: "provider".into(),
            stream: "news".into(),
            input: "main".into(),
            kind: ResolveKind::Hls,
            url: "https://u:s3cr3t@origin.example.net/x?token=s3cr3t".into(),
            params: BTreeMap::from([("channel".into(), "s3cr3t".into())]),
            reason: ResolveReason::Start,
            attempt: 0,
            status: None,
        };
        let text = format!("{request:?}");
        assert!(!text.contains("s3cr3t"), "{text}");
        assert!(text.contains("channel"), "{text}");
    }

    #[test]
    fn host_labels_hold_no_credentials() {
        assert_eq!(
            host_label("https://u:p@a.example.net:8443/x?t=1"),
            "a.example.net:8443"
        );
        assert_eq!(host_label("srt://10.0.0.1:9000"), "10.0.0.1:9000");
        assert_eq!(host_label("rtmp://b.example.net/app"), "b.example.net");
    }

    #[tokio::test]
    async fn a_gate_without_resolver_uses_the_configured_address() {
        let gate = ResolveGate::default();
        let outcome = gate
            .resolve(ResolveRequest {
                hook: "h".into(),
                stream: "s".into(),
                input: "i".into(),
                kind: ResolveKind::Http,
                url: "http://a.example.net/x".into(),
                params: BTreeMap::new(),
                reason: ResolveReason::Start,
                attempt: 0,
                status: None,
            })
            .await;
        assert!(matches!(outcome, ResolveOutcome::Configured));
    }

    #[test]
    fn the_report_follows_the_outcomes() {
        let report = ResolveReport::new("provider");
        assert!(report.snapshot().is_none());
        report.resolving();
        assert_eq!(report.snapshot().unwrap().state, ResolveState::Resolving);
        report.outcome(&ResolveOutcome::Unavailable {
            reason: "refused".into(),
        });
        let s = report.snapshot().unwrap();
        assert_eq!(s.state, ResolveState::Failed);
        assert_eq!(s.error.as_deref(), Some("refused"));
        assert_eq!(s.hook, "provider");
    }
}
