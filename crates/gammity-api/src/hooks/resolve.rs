//! `input.resolve`: the [`InputResolver`] the input drivers ask through their
//! [`ResolveGate`](gammity_core::ResolveGate) (docs/hooks.md, "input.resolve").
//!
//! Per binding (hook, stream, input), with the shared logic of [`super::binding`]:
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
//!   loopback, link-local, unspecified and multicast literals and `localhost` only when listed
//!   exactly. The addresses a name resolves to are checked the same way when connecting
//!   (the strict [`AddressGuard`]) unless every host of the answer is listed exactly: a
//!   `*.suffix` pattern matches names, never the addresses they resolve to.
//!   A failed check is a hook failure whose message names the rule, never the URL.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{Config, HookEndpoint, InputResolveHook};
use gammity_config::{ConfigStore, redact};
use gammity_core::resolve::is_special;
use gammity_core::{
    AddressGuard, InputResolver, ResolveKind, ResolveOutcome, ResolveReason, ResolveRequest,
    ResolvedCredentials, ResolvedTarget, TargetOrigin,
};
use reqwest::Url;
use serde_json::{Map, Value, json};

use super::binding::{Ask, BindingTable, BindingTarget, CallAnswer, Outcome, Policy};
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
pub use super::binding::RATE_LIMIT;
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
    bindings: BindingTable<ResolvedTarget>,
}

impl BindingTarget for ResolvedTarget {
    fn set_origin(&mut self, origin: TargetOrigin) {
        self.origin = origin;
    }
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
            bindings: BindingTable::new(store.clone(), binding_still_configured),
            store,
            hooks,
        }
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
        let ask = Ask {
            skips_cache: request.reason.skips_cache(),
            skips_rate_limit: request.reason == ResolveReason::Probe,
            rejected: request.reason == ResolveReason::Rejected,
        };
        let policy = Policy {
            max_stale: Duration::from_secs(u64::from(def.max_stale_s)),
            on_error: def.on_error,
        };
        let outcome = self
            .bindings
            .decide(&config, &caller, binding_key(&request), ask, policy, || {
                call(&caller, &def, &request)
            })
            .await;
        match outcome {
            Outcome::Resolved(target) => ResolveOutcome::Resolved(target),
            Outcome::Configured => ResolveOutcome::Configured,
            Outcome::Unavailable { reason } => ResolveOutcome::Unavailable { reason },
        }
    }
}

/// One call of the hook, and what its answer is worth.
async fn call(
    caller: &HookCaller,
    def: &InputResolveHook,
    request: &ResolveRequest,
) -> CallAnswer<ResolvedTarget> {
    let fields = request_fields(request);
    match caller.call(&fields, CallOpts::resolve()).await {
        Ok(HookAnswer::Answer(bytes)) => match check_answer(&bytes, def, request) {
            Ok((target, ttl)) => CallAnswer::Target { target, ttl },
            Err(rule) => {
                tracing::warn!(target: "gammity_api::hooks", hook = %request.hook, stream = %request.stream, input = %request.input, "hook answer refused: {rule}");
                CallAnswer::Failed {
                    reason: format!("hook `{}` gave an unusable answer: {rule}", request.hook),
                }
            }
        },
        Ok(HookAnswer::NoOpinion) => CallAnswer::NoOpinion,
        Ok(HookAnswer::Refused { status, reason }) => CallAnswer::Refused {
            reason: match reason {
                Some(r) => format!("hook `{}` refused ({status}): {r}", request.hook),
                None => format!("hook `{}` refused ({status})", request.hook),
            },
        },
        Err(f) => CallAnswer::Failed {
            reason: format!("hook `{}` failed: {f}", request.hook),
        },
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

/// Whether the binding `key` still names an input with `resolve` in `config`.
fn binding_still_configured(config: &Config, key: &str) -> bool {
    let mut parts = key.split('\0');
    let (Some(hook), Some(stream), Some(input)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    config.stream(stream).is_some_and(|s| {
        s.inputs
            .iter()
            .any(|i| i.id() == input && i.resolve().is_some_and(|r| r.hook == hook))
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
    // Whether every host of the answer is listed exactly (by name or address): only then may
    // its names resolve to any address. A `*.suffix` pattern matches names, not addresses.
    let mut all_named = true;
    let (main_url, main_listed, main_named) = check_url(url, kind, &patterns, "url")?;
    all_named &= main_named;
    let main = (main_url, main_listed);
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
                let (url, listed, named) = check_url(m, kind, &patterns, &format!("mirrors[{i}]"))?;
                all_named &= named;
                mirrors.push((url, listed));
            }
        }
        if let Some(map) = value.get("headers") {
            let map = map.as_object().ok_or("`headers` must be an object")?;
            if map.len() > MAX_HEADERS {
                return Err(format!("more than {MAX_HEADERS} headers"));
            }
            for (name, v) in map {
                headers.push(check_header(name, v)?);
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
            guard: if all_named {
                AddressGuard::any()
            } else {
                AddressGuard::strict()
            },
        },
        ttl,
    ))
}

/// A header of an answer, checked: not on the deny list (hop-by-hop, `Host`, `Proxy-*`), a
/// valid name, and a string value of at most [`MAX_VALUE_LEN`] bytes without line breaks.
///
/// # Errors
///
/// The rule the header breaks (never its value).
pub(crate) fn check_header(name: &str, value: &Value) -> Result<(String, String), String> {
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
    let v = value
        .as_str()
        .ok_or_else(|| format!("the header `{name}` is not a string"))?;
    if v.len() > MAX_VALUE_LEN || v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(format!("the value of header `{name}` is not valid"));
    }
    Ok((name.to_owned(), v.to_owned()))
}

/// A checked URL, whether its host matches `allowed_hosts` and whether it is listed exactly
/// (by name or address, not by a `*.suffix` pattern).
fn check_url(
    raw: &str,
    kind: ResolveKind,
    patterns: &HostPatterns,
    what: &str,
) -> Result<(Url, bool, bool), String> {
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
    Ok((url, listed, patterns.lists_exactly(&host)))
}

/// The host policy shared by every address a hook names: with `allowed_hosts` the host must
/// match an entry; loopback, link-local, unspecified and (unless `multicast_ok`) multicast
/// literals and `localhost` only when listed exactly (a `*.suffix` pattern does not do).
/// Returns whether the host matches an entry.
pub(crate) fn host_policy(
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
    if special && !patterns.lists_exactly(host) {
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

/// The entries of `allowed_hosts`: exact names, `*.suffix` patterns and addresses.
///
/// A pattern matches host names only. Whether a host may resolve to (or be) a loopback,
/// link-local, unspecified or multicast address depends on [`HostPatterns::lists_exactly`]:
/// a name the operator wrote out, or the address itself, never a pattern.
pub(crate) struct HostPatterns {
    exact: Vec<String>,
    suffixes: Vec<String>,
    ips: Vec<IpAddr>,
}

impl HostPatterns {
    pub(crate) fn new(entries: &[String]) -> Self {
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

    pub(crate) fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.suffixes.is_empty() && self.ips.is_empty()
    }

    pub(crate) fn matches(&self, host: &HostOf) -> bool {
        match host {
            HostOf::Name(d) => {
                self.exact.contains(d) || self.suffixes.iter().any(|s| d.ends_with(s.as_str()))
            }
            HostOf::Ip(ip) => self.ips.contains(ip),
        }
    }

    /// Whether `host` is listed exactly: a name written out in full, or an address. A host
    /// matched only by a `*.suffix` pattern is not.
    pub(crate) fn lists_exactly(&self, host: &HostOf) -> bool {
        match host {
            HostOf::Name(d) => self.exact.contains(d),
            HostOf::Ip(ip) => self.ips.contains(ip),
        }
    }
}

/// The host of a URL: a name (lower case, without a trailing dot) or an address.
pub(crate) enum HostOf {
    Name(String),
    Ip(IpAddr),
}

impl HostOf {
    pub(crate) fn parse(host: &str) -> Self {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        match bare.parse::<IpAddr>() {
            Ok(ip) => Self::Ip(ip),
            Err(_) => Self::Name(host.trim_end_matches('.').to_ascii_lowercase()),
        }
    }
}
