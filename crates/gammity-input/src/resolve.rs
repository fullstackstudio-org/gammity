//! What every driver with `resolve` (`input.resolve`, docs/hooks.md) shares: the binding of
//! an input to its hook, the [`SourceKey`](gammity_core::SourceKey) suffix, asking the gate
//! raced against cancellation, the report, and the address guard of the HTTP fetchers.
//!
//! A resolved address is a secret: it never enters a key, a log line or a status. The key
//! only gets the hook id and a keyed hash of the params, so inputs share a source only when
//! address, hook and params are equal.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};

use gammity_config::model::{InputGuard, InputResolve};
use gammity_core::{
    AddressGuard, HostTrust, ResolveGate, ResolveKind, ResolveOutcome, ResolveReason,
    ResolveReport, ResolveRequest, ResolvedTarget,
};
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio_util::sync::CancellationToken;

use crate::fetch::Mirrors;

/// An input bound to an `input_resolve` hook.
#[derive(Debug)]
pub(crate) struct Binding {
    gate: ResolveGate,
    hook: String,
    stream: String,
    input: String,
    kind: ResolveKind,
    /// The configured address (secret; only sent redacted).
    url: String,
    params: BTreeMap<String, String>,
    /// Every request is a probe (`POST /inputs/probe`).
    probe: bool,
    report: Arc<ResolveReport>,
}

impl Binding {
    pub(crate) fn new(
        gate: &ResolveGate,
        stream: &str,
        input: &str,
        resolve: &InputResolve,
        kind: ResolveKind,
        url: &str,
    ) -> Arc<Self> {
        Arc::new(Self {
            gate: gate.clone(),
            hook: resolve.hook.clone(),
            stream: stream.to_owned(),
            input: input.to_owned(),
            kind,
            url: url.to_owned(),
            params: resolve.params.clone(),
            probe: false,
            report: ResolveReport::new(&resolve.hook),
        })
    }

    /// The same binding for a probe: every request has the reason `probe`.
    pub(crate) fn for_probe(self: &Arc<Self>) -> Arc<Self> {
        Arc::new(Self {
            gate: self.gate.clone(),
            hook: self.hook.clone(),
            stream: self.stream.clone(),
            input: self.input.clone(),
            kind: self.kind,
            url: self.url.clone(),
            params: self.params.clone(),
            probe: true,
            report: Arc::clone(&self.report),
        })
    }

    /// What the status shows.
    pub(crate) fn report(&self) -> Arc<ResolveReport> {
        Arc::clone(&self.report)
    }

    /// Asks the gate; `None` when `cancel` fired first.
    pub(crate) async fn ask(
        &self,
        cancel: &CancellationToken,
        reason: ResolveReason,
        attempt: u32,
        status: Option<u16>,
    ) -> Option<ResolveOutcome> {
        let request = ResolveRequest {
            hook: self.hook.clone(),
            stream: self.stream.clone(),
            input: self.input.clone(),
            kind: self.kind,
            url: self.url.clone(),
            params: self.params.clone(),
            reason: if self.probe {
                ResolveReason::Probe
            } else {
                reason
            },
            attempt,
            status,
        };
        self.report.resolving();
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            o = self.gate.resolve(request) => o,
        };
        self.report.outcome(&outcome);
        Some(outcome)
    }
}

/// The [`SourceKey`](gammity_core::SourceKey) suffix of a bound input: the hook id and a
/// keyed hash of the params (after a space, so the display form keeps it).
pub(crate) fn key_suffix(resolve: &InputResolve) -> String {
    let mut hasher = crate::secret_hasher();
    resolve.params.hash(&mut hasher);
    format!(" resolve={}#{:016x}", resolve.hook, hasher.finish())
}

/// The address guard the HTTP fetchers of a bound or guarded input apply to every address they
/// connect to: the guard of a hook's target while one is in use, else the input's own `guard`
/// (per host, [`HostTrust`]), else no restriction (the configured address of an input the
/// operator wrote).
#[derive(Debug, Default)]
pub(crate) struct GuardSlot {
    /// The guard of the hook's current target (`None`: the configured address).
    target: Mutex<Option<AddressGuard>>,
    /// The input's own `guard` (an input a provisioning hook wrote).
    base: Option<HostTrust>,
}

impl GuardSlot {
    /// A slot for an input with the `guard` `base` (`None`: an input without one).
    pub(crate) fn new(base: Option<&InputGuard>) -> Self {
        Self {
            target: Mutex::new(None),
            base: base.map(|g| HostTrust::new(&g.allowed_hosts)),
        }
    }

    /// A hook's target is in use: its guard applies.
    pub(crate) fn set(&self, guard: AddressGuard) {
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) = Some(guard);
    }

    /// The configured address is in use: the input's own guard applies.
    pub(crate) fn clear(&self) {
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Whether `ip`, an address of `host` (a name or an address literal), may be connected to.
    pub(crate) fn allows(&self, host: &str, ip: IpAddr) -> bool {
        let target = *self.target.lock().unwrap_or_else(PoisonError::into_inner);
        match (target, &self.base) {
            (Some(guard), _) => guard.allows(ip),
            (None, Some(trust)) => trust.allows(host, ip),
            (None, None) => true,
        }
    }

    /// Whether a request to `url` may be sent before any name is resolved: `false` only for
    /// an address literal the guard refuses (names are checked by the DNS resolver).
    pub(crate) fn allows_url(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return true;
        };
        match host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
        {
            Ok(ip) => self.allows(host, ip),
            Err(_) => true,
        }
    }
}

/// The guard of the addresses of `host` for a caller (RTSP, RTMP, SRT): the guard of a hook's
/// target, else the input's own `guard` for that host; `None` means no restriction.
pub(crate) fn caller_guard(
    target: Option<AddressGuard>,
    base: Option<&HostTrust>,
    host: &str,
) -> Option<AddressGuard> {
    target.or_else(|| base.map(|t| t.guard_for(host)))
}

/// The reason of the next request of a driver that resolves before every connection attempt.
pub(crate) fn next_reason(first: bool, rejected: Option<u16>) -> (ResolveReason, Option<u16>) {
    match (first, rejected) {
        (_, Some(status)) => (ResolveReason::Rejected, Some(status)),
        (true, None) => (ResolveReason::Start, None),
        (false, None) => (ResolveReason::Reconnect, None),
    }
}

/// Statuses that mean "this address is refused" for HTTP (`401`, `403`, `404`, `410`).
pub(crate) fn http_rejects(status: u16) -> bool {
    matches!(status, 401 | 403 | 404 | 410)
}

/// A redirect policy for the HTTP fetchers of a bound or guarded input: at most `max`
/// redirects, and none to an address literal the guard refuses (names are checked by the DNS
/// resolver).
pub(crate) fn redirect_policy(max: usize, guard: Arc<GuardSlot>) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= max {
            return attempt.error("too many redirects");
        }
        if guard.allows_url(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("address not allowed")
        }
    })
}

/// The resolve state of an HTTP-TS or HLS source bound to a hook.
pub(crate) struct HttpResolving {
    pub(crate) binding: Arc<Binding>,
    guard: Arc<GuardSlot>,
    /// The input's configured headers, for addresses that may have them.
    configured_headers: HeaderMap,
    /// Who gets which headers; `None`: the configured address (every request gets the
    /// configured headers, as without a hook).
    hosts: Option<TargetHosts>,
    /// The next request is the first of this run.
    pub(crate) first: bool,
    /// The status that refused the last address.
    pub(crate) rejected: Option<u16>,
    /// Consecutive failed attempts.
    pub(crate) failures: u32,
}

/// The headers of a hook's target, per host.
struct TargetHosts {
    /// The answer's own headers: only for the hosts of its address and mirrors.
    headers: HeaderMap,
    /// The hosts (lower case) of the answer's address and mirrors.
    answer: Vec<String>,
    /// The hosts that may get the configured headers too.
    credential: Vec<String>,
}

/// What the hook said for the next attempt.
pub(crate) enum Target {
    /// Go; with the target when it came from the hook.
    Ready(Option<Arc<ResolvedTarget>>),
    Cancelled,
    Unavailable(String),
}

impl HttpResolving {
    pub(crate) fn new(
        binding: Arc<Binding>,
        guard: Arc<GuardSlot>,
        configured_headers: HeaderMap,
    ) -> Self {
        Self {
            binding,
            guard,
            configured_headers,
            hosts: None,
            first: true,
            rejected: None,
            failures: 0,
        }
    }

    /// The headers of a request to `url`, an address the hook named (or the configured one):
    /// the configured headers only for a host that may have them, the answer's headers only
    /// for the hosts the answer named; another host gets neither. An address a playlist
    /// refers to is asked with the headers of the address that playlist came from (HLS).
    pub(crate) fn headers_for(&self, url: &Url) -> HeaderMap {
        let Some(hosts) = &self.hosts else {
            return self.configured_headers.clone();
        };
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return HeaderMap::new();
        };
        let mut headers = if hosts.credential.contains(&host) {
            self.configured_headers.clone()
        } else {
            HeaderMap::new()
        };
        if hosts.answer.contains(&host) {
            for (name, value) in &hosts.headers {
                headers.insert(name.clone(), value.clone());
            }
        }
        headers
    }

    /// Asks the hook for the next attempt and applies the answer.
    pub(crate) async fn next(
        &mut self,
        cancel: &CancellationToken,
        mirrors: &mut Mirrors,
        configured: &(Url, Vec<Url>),
    ) -> Target {
        let (reason, status) = next_reason(self.first, self.rejected.take());
        self.first = false;
        match self
            .binding
            .ask(cancel, reason, self.failures, status)
            .await
        {
            None => Target::Cancelled,
            Some(outcome) => self.apply(outcome, mirrors, configured),
        }
    }

    /// Points the mirrors, the headers and the address guard at what the hook said.
    pub(crate) fn apply(
        &mut self,
        outcome: ResolveOutcome,
        mirrors: &mut Mirrors,
        configured: &(Url, Vec<Url>),
    ) -> Target {
        match outcome {
            ResolveOutcome::Resolved(t) => {
                let (Ok(main), Ok(list)) = (
                    Url::parse(&t.url),
                    t.mirrors
                        .iter()
                        .map(|m| Url::parse(m))
                        .collect::<Result<Vec<_>, _>>(),
                ) else {
                    return Target::Unavailable("the hook gave an invalid address".into());
                };
                let mut headers = HeaderMap::new();
                for (name, value) in &t.headers {
                    if let (Ok(name), Ok(mut value)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_str(value),
                    ) {
                        value.set_sensitive(true);
                        headers.insert(name, value);
                    }
                }
                let mut answer: Vec<String> = Vec::new();
                for url in std::iter::once(&main).chain(&list) {
                    if let Some(host) = url.host_str().map(str::to_ascii_lowercase)
                        && !answer.contains(&host)
                    {
                        answer.push(host);
                    }
                }
                self.hosts = Some(TargetHosts {
                    headers,
                    answer,
                    credential: t
                        .credential_hosts
                        .iter()
                        .map(|h| h.to_ascii_lowercase())
                        .collect(),
                });
                self.guard.set(t.guard);
                if !mirrors.is_target(&main, &list) {
                    mirrors.retarget(main, list);
                }
                Target::Ready(Some(t))
            }
            ResolveOutcome::Configured => {
                self.hosts = None;
                self.guard.clear();
                let (main, list) = configured;
                if !mirrors.is_target(main, list) {
                    mirrors.retarget(main.clone(), list.clone());
                }
                Target::Ready(None)
            }
            ResolveOutcome::Unavailable { reason } => Target::Unavailable(reason),
        }
    }
}

/// The resolve state of an RTSP, RTMP or SRT caller bound to a hook: one request before
/// every connection attempt, `rejected` after the address was refused. No `expiring` refresh.
#[derive(Debug)]
pub(crate) struct CallerResolving {
    pub(crate) binding: Arc<Binding>,
    first: bool,
    rejected: Option<u16>,
    failures: u32,
}

impl CallerResolving {
    pub(crate) fn new(binding: Arc<Binding>) -> Self {
        Self {
            binding,
            first: true,
            rejected: None,
            failures: 0,
        }
    }

    /// What the hook says for the next attempt; `None` when cancelled.
    pub(crate) async fn next(&mut self, cancel: &CancellationToken) -> Option<ResolveOutcome> {
        let (reason, status) = next_reason(self.first, self.rejected.take());
        self.first = false;
        // `0`: refused by a protocol without a status (an RTMP `connect`, an SRT handshake).
        let status = status.filter(|s| *s != 0);
        self.binding
            .ask(cancel, reason, self.failures, status)
            .await
    }

    /// An attempt ended: `rejected` is the status (or `0` for a refusal without one) that
    /// refused the address.
    pub(crate) fn ended(&mut self, got_data: bool, rejected: Option<u16>) {
        self.rejected = rejected;
        self.failures = if got_data {
            0
        } else {
            self.failures.saturating_add(1)
        };
    }
}

/// The addresses of `host:port` a guarded caller may connect to.
///
/// # Errors
///
/// A lookup failure, or "address not allowed" when the guard refuses every address.
pub(crate) async fn allowed_addrs(
    host: &str,
    port: u16,
    guard: AddressGuard,
) -> Result<Vec<std::net::SocketAddr>, String> {
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("cannot resolve the host: {e}"))?
        .filter(|a| guard.allows(a.ip()))
        .collect();
    if addrs.is_empty() {
        return Err("address not allowed".to_owned());
    }
    Ok(addrs)
}

/// The status in an error text like `DESCRIBE failed: status 403` when it is one of
/// `statuses`.
pub(crate) fn status_in(reason: &str, statuses: &[u16]) -> Option<u16> {
    let at = reason.find("status ")?;
    let code: u16 = reason.get(at + 7..at + 10)?.parse().ok()?;
    statuses.contains(&code).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(hook: &str, params: &[(&str, &str)]) -> InputResolve {
        InputResolve {
            hook: hook.into(),
            params: params
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn the_key_suffix_tells_hooks_and_params_apart_without_showing_params() {
        let a = key_suffix(&resolve("p", &[("channel", "news")]));
        assert_eq!(a, key_suffix(&resolve("p", &[("channel", "news")])));
        assert_ne!(a, key_suffix(&resolve("p", &[("channel", "sport")])));
        assert_ne!(a, key_suffix(&resolve("q", &[("channel", "news")])));
        assert!(a.starts_with(" resolve=p#"));
        assert!(!a.contains("news"));
    }

    #[test]
    fn statuses_are_found_in_error_texts() {
        assert_eq!(
            status_in("DESCRIBE failed: status 403", &[401, 403, 404]),
            Some(403)
        );
        assert_eq!(
            status_in("DESCRIBE failed: status 500", &[401, 403, 404]),
            None
        );
        assert_eq!(status_in("connect failed", &[401]), None);
    }

    #[test]
    fn reasons_follow_the_attempts() {
        assert_eq!(next_reason(true, None), (ResolveReason::Start, None));
        assert_eq!(next_reason(false, None), (ResolveReason::Reconnect, None));
        assert_eq!(
            next_reason(false, Some(403)),
            (ResolveReason::Rejected, Some(403))
        );
    }
}
