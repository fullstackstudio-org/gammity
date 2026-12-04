//! `input.resolve`: the [`InputResolver`] the input drivers ask through their
//! [`ResolveGate`](gammity_core::ResolveGate) (docs/hooks.md, "input.resolve").
//!
//! Per binding (hook, stream, input):
//!
//! - **Cache**: an answer is used while its `ttl_s` lasts (clamped to 0..=86400), else the
//!   hook's `cache_s` (0: ask on every connect). `Rejected`, `Expiring` and `Probe` skip it.
//! - **Rate limit**: at most one call per binding per second; a request inside that second
//!   gets the last outcome. Concurrent requests of one binding share one call.
//! - **Failure**: the last good answer is used while it is younger than its TTL plus
//!   `max_stale_s`, unless the request is `Rejected`; otherwise `on_error` decides (`fail`:
//!   no address; `configured`: the configured address).
//! - **Rejected**: a `Rejected` request drops the cached answer and the last outcome, so the
//!   refused address is never handed out again (not cached, not rate limited, not stale).
//! - **Disabled hook**: the configured address.
//! - **Answer checks** (Security Considerations): scheme of the input type, at most 4096
//!   characters, at most 8 mirrors and 16 headers (only for `http`/`hls`), no hop-by-hop or
//!   `Host` header, and a host policy: with `allowed_hosts` the host must match an entry;
//!   loopback, link-local, unspecified and multicast literals and `localhost` only when listed.
//!   A failed check is a hook failure whose message names the rule, never the URL.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{Config, HookEndpoint, InputResolveHook, ResolveOnError};
use gammity_config::{ConfigStore, redact};
use gammity_core::resolve::is_special;
use gammity_core::{
    AddressGuard, InputResolver, ResolveKind, ResolveOutcome, ResolveReason, ResolveRequest,
    ResolvedCredentials, ResolvedTarget, TargetOrigin,
};
use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{CallOpts, HookAnswer, HookCaller, HookSet};

/// Longest address in an answer.
pub const MAX_URL_LEN: usize = 4096;
/// Most mirrors in an answer.
pub const MAX_MIRRORS: usize = 8;
/// Most headers in an answer.
pub const MAX_HEADERS: usize = 16;
/// Longest header value or credential in an answer.
pub const MAX_VALUE_LEN: usize = 4096;
/// Longest `ttl_s`.
pub const MAX_TTL_S: u64 = 86_400;
/// At most one call per binding in this time.
pub const RATE_LIMIT: Duration = Duration::from_secs(1);
/// Headers an answer may not set.
const DENIED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
];

/// The resolver of the hooks: asks the `input_resolve` endpoint of a binding.
pub struct HookResolver {
    store: ConfigStore,
    hooks: Arc<HookSet>,
    bindings: Mutex<Bindings>,
}

#[derive(Default)]
struct Bindings {
    /// The config the entries were last pruned against.
    config: Weak<Config>,
    map: HashMap<String, Arc<Binding>>,
}

#[derive(Default)]
struct Binding {
    state: Mutex<BindingState>,
}

#[derive(Default)]
struct BindingState {
    /// The caller the cache belongs to: a rebuilt caller (changed definition) starts empty.
    caller: Weak<HookCaller>,
    /// The last good answer and when it stops being usable as fresh.
    good: Option<Good>,
    /// The last call: when, and what it gave.
    last: Option<(Instant, ResolveOutcome)>,
    /// A call in flight; other requests wait for its outcome.
    flight: Option<watch::Receiver<Option<ResolveOutcome>>>,
}

#[derive(Clone)]
struct Good {
    target: Arc<ResolvedTarget>,
    /// Fresh until (none: not cacheable, `ttl` 0).
    fresh_until: Instant,
}

impl std::fmt::Debug for HookResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookResolver").finish_non_exhaustive()
    }
}

impl HookResolver {
    /// A resolver over the hooks of `store`'s running config.
    #[must_use]
    pub fn new(store: ConfigStore, hooks: Arc<HookSet>) -> Self {
        Self {
            store,
            hooks,
            bindings: Mutex::new(Bindings::default()),
        }
    }

    /// The binding of `request`, dropping the bindings that left the config.
    fn binding(&self, config: &Arc<Config>, request: &ResolveRequest) -> Arc<Binding> {
        let mut bindings = self.bindings.lock().unwrap_or_else(PoisonError::into_inner);
        let current = Arc::downgrade(config);
        if !Weak::ptr_eq(&bindings.config, &current) {
            bindings.config = current;
            let effective = self.store.effective();
            bindings
                .map
                .retain(|key, _| binding_still_configured(&effective, config, key));
        }
        Arc::clone(bindings.map.entry(binding_key(request)).or_default())
    }

    async fn resolve_inner(&self, request: ResolveRequest) -> ResolveOutcome {
        let config = self.store.config();
        let Some(caller) = self.hooks.get(&config, &request.hook) else {
            // Validation refuses unknown hooks; fail closed if one slips through.
            return ResolveOutcome::Unavailable {
                reason: format!("hook `{}` is not defined", request.hook),
            };
        };
        let HookEndpoint::InputResolve(def) = caller.def().clone() else {
            return ResolveOutcome::Unavailable {
                reason: format!("hook `{}` is not an input_resolve hook", request.hook),
            };
        };
        if !def.enabled {
            return ResolveOutcome::Configured;
        }
        let binding = self.binding(&config, &request);
        loop {
            let step = {
                let mut state = binding.state.lock().unwrap_or_else(PoisonError::into_inner);
                if !Weak::ptr_eq(&state.caller, &Arc::downgrade(&caller)) {
                    *state = BindingState {
                        caller: Arc::downgrade(&caller),
                        ..BindingState::default()
                    };
                }
                // The address was refused: neither the cache, nor the rate limit, nor a stale
                // answer may hand it out again.
                if request.reason == ResolveReason::Rejected {
                    state.good = None;
                    state.last = None;
                }
                let now = Instant::now();
                if !request.reason.skips_cache()
                    && let Some(good) = &state.good
                    && now < good.fresh_until
                {
                    caller.stats().note_cache_hit();
                    let mut target = (*good.target).clone();
                    target.origin = TargetOrigin::Cached;
                    Step::Done(ResolveOutcome::Resolved(Arc::new(target)))
                } else if let Some(rx) = &state.flight {
                    Step::Wait(rx.clone())
                } else if request.reason != ResolveReason::Probe
                    && let Some((at, outcome)) = &state.last
                    && now.duration_since(*at) < RATE_LIMIT
                {
                    Step::Done(outcome.clone())
                } else {
                    let (tx, rx) = watch::channel(None);
                    state.flight = Some(rx);
                    Step::Call(tx)
                }
            };
            match step {
                Step::Done(outcome) => return outcome,
                Step::Call(tx) => {
                    // Clears the flight should this future be dropped mid-call.
                    let mut flight = FlightGuard {
                        binding: &binding,
                        armed: true,
                    };
                    let outcome = self.call(&caller, &def, &binding, &request).await;
                    flight.armed = false;
                    {
                        let mut state =
                            binding.state.lock().unwrap_or_else(PoisonError::into_inner);
                        state.flight = None;
                        state.last = Some((Instant::now(), outcome.clone()));
                    }
                    let _ = tx.send(Some(outcome.clone()));
                    return outcome;
                }
                Step::Wait(mut rx) => {
                    // The call of another request; when its owner went away, ask ourselves.
                    if let Ok(outcome) = rx.wait_for(Option::is_some).await
                        && let Some(outcome) = outcome.clone()
                    {
                        return outcome;
                    }
                }
            }
        }
    }

    /// One call of the hook, and what it means for this request.
    async fn call(
        &self,
        caller: &HookCaller,
        def: &InputResolveHook,
        binding: &Binding,
        request: &ResolveRequest,
    ) -> ResolveOutcome {
        let fields = request_fields(request);
        let answer = caller.call(&fields, CallOpts::resolve()).await;
        let failure = match answer {
            Ok(HookAnswer::Answer(bytes)) => match check_answer(&bytes, def, request) {
                Ok((target, ttl)) => {
                    let target = Arc::new(target);
                    binding
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .good = Some(Good {
                        target: Arc::clone(&target),
                        fresh_until: Instant::now() + ttl,
                    });
                    return ResolveOutcome::Resolved(target);
                }
                Err(rule) => {
                    tracing::warn!(target: "gammity_api::hooks", hook = %request.hook, stream = %request.stream, input = %request.input, "hook answer refused: {rule}");
                    format!("hook `{}` gave an unusable answer: {rule}", request.hook)
                }
            },
            Ok(HookAnswer::NoOpinion) => return ResolveOutcome::Configured,
            Ok(HookAnswer::Refused { status, reason }) => {
                return ResolveOutcome::Unavailable {
                    reason: match reason {
                        Some(r) => format!("hook `{}` refused ({status}): {r}", request.hook),
                        None => format!("hook `{}` refused ({status})", request.hook),
                    },
                };
            }
            Err(f) => format!("hook `{}` failed: {f}", request.hook),
        };
        // A failure: an old answer, else the failure policy.
        if request.reason != ResolveReason::Rejected {
            let good = binding
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .good
                .clone();
            if let Some(good) = good
                && Instant::now()
                    < good.fresh_until + Duration::from_secs(u64::from(def.max_stale_s))
            {
                caller.stats().note_stale();
                let mut target = (*good.target).clone();
                target.origin = TargetOrigin::Stale;
                return ResolveOutcome::Resolved(Arc::new(target));
            }
        }
        match def.on_error {
            ResolveOnError::Fail => ResolveOutcome::Unavailable { reason: failure },
            ResolveOnError::Configured => ResolveOutcome::Configured,
        }
    }
}

enum Step {
    Done(ResolveOutcome),
    Wait(watch::Receiver<Option<ResolveOutcome>>),
    Call(watch::Sender<Option<ResolveOutcome>>),
}

/// Clears the call in flight of a binding when the calling request goes away.
struct FlightGuard<'a> {
    binding: &'a Binding,
    armed: bool,
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.binding
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .flight = None;
        }
    }
}

#[async_trait]
impl InputResolver for HookResolver {
    async fn resolve(&self, request: ResolveRequest) -> ResolveOutcome {
        self.resolve_inner(request).await
    }
}

fn binding_key(r: &ResolveRequest) -> String {
    let mut key = format!(
        "{}\0{}\0{}\0{}\0{}",
        r.hook,
        r.stream,
        r.input,
        r.kind.as_str(),
        r.url
    );
    for (k, v) in &r.params {
        key.push('\0');
        key.push_str(k);
        key.push('=');
        key.push_str(v);
    }
    key
}

/// Whether the binding `key` still names an input with `resolve` in one of the configs.
fn binding_still_configured(effective: &Config, file: &Config, key: &str) -> bool {
    let mut parts = key.split('\0');
    let (Some(hook), Some(stream), Some(input)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [effective, file].iter().any(|c| {
        c.stream(stream).is_some_and(|s| {
            s.inputs
                .iter()
                .any(|i| i.id() == input && i.resolve().is_some_and(|r| r.hook == hook))
        })
    })
}

/// The request body of `input.resolve` (the common fields are added by the caller).
pub(crate) fn request_fields(r: &ResolveRequest) -> Value {
    let mut map = Map::new();
    map.insert("stream".into(), json!(r.stream));
    map.insert("input".into(), json!(r.input));
    map.insert("type".into(), json!(r.kind.as_str()));
    map.insert("url".into(), json!(redact::redact_url(&r.url)));
    map.insert("params".into(), json!(r.params));
    map.insert("reason".into(), json!(r.reason.as_str()));
    map.insert("attempt".into(), json!(r.attempt));
    if let Some(status) = r.status {
        map.insert("status".into(), json!(status));
    }
    Value::Object(map)
}

/// The target of an answer and how long it is fresh, after every check.
///
/// # Errors
///
/// The rule the answer breaks (never the URL).
pub(crate) fn check_answer(
    bytes: &[u8],
    def: &InputResolveHook,
    request: &ResolveRequest,
) -> Result<(ResolvedTarget, Duration), String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not valid JSON".to_owned())?;
    let kind = request.kind;
    let url = value
        .get("url")
        .and_then(Value::as_str)
        .ok_or("`url` is missing or not a string")?;
    let patterns = HostPatterns::new(&def.allowed_hosts);
    let mut all_listed = true;
    let main = check_url(url, kind, &patterns, "url")?;
    all_listed &= main.1;
    let mut mirrors = Vec::new();
    let mut headers = Vec::new();
    if kind.takes_mirrors() {
        if let Some(list) = value.get("mirrors") {
            let list = list.as_array().ok_or("`mirrors` must be a list")?;
            if list.len() > MAX_MIRRORS {
                return Err(format!("more than {MAX_MIRRORS} mirrors"));
            }
            for (i, m) in list.iter().enumerate() {
                let m = m
                    .as_str()
                    .ok_or_else(|| format!("`mirrors[{i}]` is not a string"))?;
                let (url, listed) = check_url(m, kind, &patterns, &format!("mirrors[{i}]"))?;
                all_listed &= listed;
                mirrors.push((url, listed));
            }
        }
        if let Some(map) = value.get("headers") {
            let map = map.as_object().ok_or("`headers` must be an object")?;
            if map.len() > MAX_HEADERS {
                return Err(format!("more than {MAX_HEADERS} headers"));
            }
            for (name, v) in map {
                let lower = name.to_ascii_lowercase();
                if DENIED_HEADERS.contains(&lower.as_str()) || lower.starts_with("proxy-") {
                    return Err(format!("the header `{name}` may not be set by a hook"));
                }
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                {
                    return Err("a header name is not valid".to_owned());
                }
                let v = v
                    .as_str()
                    .ok_or_else(|| format!("the header `{name}` is not a string"))?;
                if v.len() > MAX_VALUE_LEN || v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
                {
                    return Err(format!("the value of header `{name}` is not valid"));
                }
                headers.push((name.clone(), v.to_owned()));
            }
        }
    }
    let text = |key: &str| -> Result<Option<String>, String> {
        match value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.len() <= MAX_VALUE_LEN => Ok(Some(s.clone())),
            Some(_) => Err(format!(
                "`{key}` must be a string of at most {MAX_VALUE_LEN} bytes"
            )),
        }
    };
    let credentials = match kind {
        ResolveKind::Http | ResolveKind::Hls => ResolvedCredentials::default(),
        ResolveKind::Rtsp => ResolvedCredentials {
            username: text("username")?,
            password: text("password")?,
            ..ResolvedCredentials::default()
        },
        ResolveKind::Rtmp => ResolvedCredentials {
            name: text("name")?,
            key: text("key")?,
            ..ResolvedCredentials::default()
        },
        ResolveKind::Srt => ResolvedCredentials {
            streamid: text("streamid")?,
            passphrase: text("passphrase")?,
            ..ResolvedCredentials::default()
        },
    };
    let ttl = match value.get("ttl_s") {
        None | Some(Value::Null) => u64::from(def.cache_s),
        Some(v) => v
            .as_f64()
            .ok_or("`ttl_s` must be a number")?
            .clamp(0.0, MAX_TTL_S as f64) as u64,
    }
    .min(MAX_TTL_S);
    let ttl = Duration::from_secs(ttl);
    // The configured credentials and headers go per address: only to the configured host and
    // to hosts listed in `allowed_hosts`, never to another host the answer names.
    let configured_host = Url::parse(&request.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let may_have_configured = |url: &Url, listed: bool| {
        listed
            || (configured_host.is_some()
                && configured_host == url.host_str().map(str::to_ascii_lowercase))
    };
    let use_configured_credentials = may_have_configured(&main.0, main.1);
    let mut credential_hosts: Vec<String> = Vec::new();
    for (url, listed) in std::iter::once(&main).chain(&mirrors) {
        if may_have_configured(url, *listed)
            && let Some(host) = url.host_str().map(str::to_ascii_lowercase)
            && !credential_hosts.contains(&host)
        {
            credential_hosts.push(host);
        }
    }
    Ok((
        ResolvedTarget {
            url: main.0.to_string(),
            mirrors: mirrors.into_iter().map(|(u, _)| u.to_string()).collect(),
            headers,
            credentials,
            valid_until: (!ttl.is_zero()).then(|| Instant::now() + ttl),
            origin: TargetOrigin::Fresh,
            use_configured_credentials,
            credential_hosts,
            guard: if all_listed {
                AddressGuard::any()
            } else {
                AddressGuard::strict()
            },
        },
        ttl,
    ))
}

/// A checked URL and whether its host is listed in `allowed_hosts`.
fn check_url(
    raw: &str,
    kind: ResolveKind,
    patterns: &HostPatterns,
    what: &str,
) -> Result<(Url, bool), String> {
    if raw.len() > MAX_URL_LEN {
        return Err(format!("`{what}` is longer than {MAX_URL_LEN} characters"));
    }
    let url = Url::parse(raw).map_err(|_| format!("`{what}` is not a valid URL"))?;
    if !kind.schemes().contains(&url.scheme()) {
        return Err(format!(
            "`{what}` must use {} for a {} input",
            kind.schemes().join(" or "),
            kind.as_str()
        ));
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .map(HostOf::parse)
        .ok_or_else(|| format!("`{what}` has no host"))?;
    if kind == ResolveKind::Srt && url.port().is_none() {
        return Err(format!("`{what}` must be srt://host:port"));
    }
    let listed = host_policy(&host, patterns, what, false)?;
    Ok((url, listed))
}

/// The host policy shared by every address a hook names: with `allowed_hosts` the host must
/// match an entry; loopback, link-local, unspecified and (unless `multicast_ok`) multicast
/// literals and `localhost` only when listed. Returns whether the host is listed.
fn host_policy(
    host: &HostOf,
    patterns: &HostPatterns,
    what: &str,
    multicast_ok: bool,
) -> Result<bool, String> {
    let listed = patterns.matches(host);
    // A multicast group has no owner to list: where the type takes one, it always passes.
    let free_multicast = multicast_ok && matches!(host, HostOf::Ip(ip) if ip.is_multicast());
    if !patterns.is_empty() && !listed && !free_multicast {
        return Err(format!("the host of `{what}` is not in allowed_hosts"));
    }
    let special = match host {
        HostOf::Name(d) => d == "localhost" || d.ends_with(".localhost"),
        HostOf::Ip(ip) => is_special(*ip) && !(multicast_ok && ip.is_multicast()),
    };
    if special && !listed {
        return Err(format!(
            "the host of `{what}` is a local, link-local or multicast address that allowed_hosts does not list"
        ));
    }
    Ok(listed)
}

/// Checks the address of an input a provisioning answer names (`url` for `http`, `hls`,
/// `rtsp`, `rtmp`; `srt://host:port` for `srt`) against the scheme of the type, the length
/// limit and the host policy of `input.resolve`, with the `allowed_hosts` of the endpoint.
///
/// # Errors
///
/// The rule the address breaks (never the address).
pub(crate) fn check_input_url(
    raw: &str,
    kind: ResolveKind,
    allowed_hosts: &[String],
    what: &str,
) -> Result<(), String> {
    check_url(raw, kind, &HostPatterns::new(allowed_hosts), what).map(|_| ())
}

/// Checks the address of a `udp` input against the host policy of `input.resolve`: a
/// multicast group is fine (even with `allowed_hosts`), loopback, link-local and unspecified addresses only when listed
/// in `allowed_hosts`.
///
/// # Errors
///
/// The rule the address breaks (never the address).
pub(crate) fn check_udp_address(
    ip: IpAddr,
    allowed_hosts: &[String],
    what: &str,
) -> Result<(), String> {
    host_policy(
        &HostOf::Ip(ip),
        &HostPatterns::new(allowed_hosts),
        what,
        true,
    )
    .map(|_| ())
}

/// The entries of `allowed_hosts`.
struct HostPatterns {
    exact: Vec<String>,
    suffixes: Vec<String>,
    ips: Vec<IpAddr>,
}

impl HostPatterns {
    fn new(entries: &[String]) -> Self {
        let mut p = Self {
            exact: Vec::new(),
            suffixes: Vec::new(),
            ips: Vec::new(),
        };
        for e in entries {
            let e = e.trim().trim_end_matches('.').to_ascii_lowercase();
            let bare = e.trim_start_matches('[').trim_end_matches(']');
            if let Ok(ip) = bare.parse::<IpAddr>() {
                p.ips.push(ip);
            } else if let Some(suffix) = e.strip_prefix("*.") {
                p.suffixes.push(format!(".{suffix}"));
            } else {
                p.exact.push(e);
            }
        }
        p
    }

    fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.suffixes.is_empty() && self.ips.is_empty()
    }

    fn matches(&self, host: &HostOf) -> bool {
        match host {
            HostOf::Name(d) => {
                self.exact.contains(d) || self.suffixes.iter().any(|s| d.ends_with(s.as_str()))
            }
            HostOf::Ip(ip) => self.ips.contains(ip),
        }
    }
}

/// The host of a URL: a name (lower case, without a trailing dot) or an address.
enum HostOf {
    Name(String),
    Ip(IpAddr),
}

impl HostOf {
    fn parse(host: &str) -> Self {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        match bare.parse::<IpAddr>() {
            Ok(ip) => Self::Ip(ip),
            Err(_) => Self::Name(host.trim_end_matches('.').to_ascii_lowercase()),
        }
    }
}
