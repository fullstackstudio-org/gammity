//! `output.resolve`: the destination and credentials of a push output at connect time, asked
//! from an `output_resolve` endpoint over the shared per-binding logic of [`super::binding`]
//! (rounds 2 and 3 of the hooks plan, "output.resolve"; AD-H18, AD-H19).
//!
//! Per binding (hook, stream, output), exactly as `input.resolve`:
//!
//! - **Cache**: an answer is used while its time-to-live lasts: the earlier of `ttl_s` and
//!   `expires_at`, clamped to 0..=86400 s, else the hook's `cache_s`. `Rejected`, `Expiring`
//!   and `Test` skip it.
//! - **Rate limit**, **shared call**, **stale** (`max_stale_s`, never after `Rejected`),
//!   **`on_error`** and **disabled hook**: those of [`super::binding`].
//! - **Answer checks** (Security Considerations): the scheme of the output type; only the
//!   fields of the output type (others are ignored); a URL of at most 4096 characters; at
//!   most 16 headers, the deny list of `input.resolve` plus `Authorization` when the answer
//!   also gives `auth`; the shapes of `auth`. The host rule of AD-H19: the answer's `url`
//!   keeps the configured host unless `allowed_hosts` lists the other host; loopback,
//!   link-local, unspecified and multicast literals and `localhost` only when listed. A
//!   failed check is a hook failure whose message names the rule, never a value.
//! - An answer with none of the fields of its output type is "no opinion".

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{Config, HookEndpoint, OutputResolveHook};
use gammity_config::{ConfigStore, redact};
use gammity_core::{
    AddressGuard, OutputResolveKind, OutputResolveOutcome, OutputResolveReason,
    OutputResolveRequest, OutputResolver, ResolvedPushAuth, ResolvedPushTarget, TargetOrigin,
};
use reqwest::Url;
use serde_json::{Map, Value, json};

use super::binding::{Ask, BindingTable, BindingTarget, CallAnswer, Outcome, Policy};
use super::resolve::{
    HostOf, HostPatterns, MAX_HEADERS, MAX_TTL_S, MAX_URL_LEN, MAX_VALUE_LEN, check_header,
    host_policy,
};
use super::{CallOpts, HookAnswer, HookCaller, HookSet};

/// Longest SRT stream id (the protocol's limit).
pub const MAX_STREAMID_LEN: usize = 512;
/// Shortest and longest SRT passphrase (the protocol's limits).
pub const SRT_PASSPHRASE_LEN: std::ops::RangeInclusive<usize> = 10..=79;
/// Longest SigV4 region or service name.
const MAX_SCOPE_LEN: usize = 64;

/// The resolver of the `output_resolve` hooks of the running config.
pub struct HookOutputResolver {
    store: ConfigStore,
    hooks: Arc<HookSet>,
    bindings: BindingTable<ResolvedPushTarget>,
}

impl BindingTarget for ResolvedPushTarget {
    fn set_origin(&mut self, origin: TargetOrigin) {
        self.origin = origin;
    }
}

impl std::fmt::Debug for HookOutputResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookOutputResolver").finish_non_exhaustive()
    }
}

impl HookOutputResolver {
    /// A resolver over the hooks of `store`'s running config.
    #[must_use]
    pub fn new(store: ConfigStore, hooks: Arc<HookSet>) -> Self {
        Self {
            bindings: BindingTable::new(store.clone(), binding_still_configured),
            store,
            hooks,
        }
    }

    async fn resolve_inner(&self, request: OutputResolveRequest) -> OutputResolveOutcome {
        let config = self.store.config();
        let Some(caller) = self.hooks.get(&config, &request.hook) else {
            // Validation refuses unknown hooks; fail closed if one slips through.
            return OutputResolveOutcome::Unavailable {
                reason: format!("hook `{}` is not defined", request.hook),
            };
        };
        let HookEndpoint::OutputResolve(def) = caller.def().clone() else {
            return OutputResolveOutcome::Unavailable {
                reason: format!("hook `{}` is not an output_resolve hook", request.hook),
            };
        };
        if !def.enabled {
            return OutputResolveOutcome::Configured;
        }
        let ask = Ask {
            skips_cache: request.reason.skips_cache(),
            skips_rate_limit: request.reason == OutputResolveReason::Test,
            rejected: request.reason == OutputResolveReason::Rejected,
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
            Outcome::Resolved(target) => OutputResolveOutcome::Resolved(target),
            Outcome::Configured => OutputResolveOutcome::Configured,
            Outcome::Unavailable { reason } => OutputResolveOutcome::Unavailable { reason },
        }
    }
}

#[async_trait]
impl OutputResolver for HookOutputResolver {
    async fn resolve(&self, request: OutputResolveRequest) -> OutputResolveOutcome {
        self.resolve_inner(request).await
    }
}

/// One call of the hook, and what its answer is worth.
async fn call(
    caller: &HookCaller,
    def: &OutputResolveHook,
    request: &OutputResolveRequest,
) -> CallAnswer<ResolvedPushTarget> {
    let fields = request_fields(request);
    match caller.call(&fields, CallOpts::output_resolve()).await {
        Ok(HookAnswer::Answer(bytes)) => match check_answer(&bytes, def, request) {
            Ok(Some((target, ttl))) => CallAnswer::Target { target, ttl },
            Ok(None) => CallAnswer::NoOpinion,
            Err(rule) => {
                tracing::warn!(target: "gammity_api::hooks", hook = %request.hook, stream = %request.stream, output = %request.output, "hook answer refused: {rule}");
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

fn binding_key(r: &OutputResolveRequest) -> String {
    let mut key = format!(
        "{}\0{}\0{}\0{}\0{}",
        r.hook,
        r.stream,
        r.output,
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

/// Whether the binding `key` still names an output with `resolve` in `config`.
fn binding_still_configured(config: &Config, key: &str) -> bool {
    let mut parts = key.split('\0');
    let (Some(hook), Some(stream), Some(output)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    config.stream(stream).is_some_and(|s| {
        s.outputs
            .iter()
            .any(|o| o.id() == output && o.resolve().is_some_and(|r| r.hook == hook))
    })
}

/// The request body of `output.resolve` (the common fields are added by the caller).
pub(crate) fn request_fields(r: &OutputResolveRequest) -> Value {
    let mut map = Map::new();
    map.insert("stream".into(), json!(r.stream));
    map.insert("output".into(), json!(r.output));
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

/// The target of an answer and how long it is fresh, after every check; `None` when the
/// answer has none of the fields of the output type ("no opinion").
///
/// # Errors
///
/// The rule the answer breaks (never a value).
pub(crate) fn check_answer(
    bytes: &[u8],
    def: &OutputResolveHook,
    request: &OutputResolveRequest,
) -> Result<Option<(ResolvedPushTarget, Duration)>, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not valid JSON".to_owned())?;
    let value = value.as_object().ok_or("the answer is not a JSON object")?;
    let kind = request.kind;
    let text = |key: &str| -> Result<Option<String>, String> {
        match value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.len() <= MAX_VALUE_LEN => Ok(Some(s.clone())),
            Some(_) => Err(format!(
                "`{key}` must be a string of at most {MAX_VALUE_LEN} bytes"
            )),
        }
    };
    let (url, guard, same_host) = match value.get("url") {
        Some(Value::String(raw)) => {
            let (url, guard, same_host) = check_url(raw, def, request)?;
            (Some(url), guard, same_host)
        }
        // The configured address: what the drivers connect to without a hook.
        None | Some(Value::Null) => (None, AddressGuard::any(), true),
        Some(_) => return Err("`url` must be a string".to_owned()),
    };
    let mut target = ResolvedPushTarget {
        url,
        key: None,
        streamid: None,
        passphrase: None,
        headers: Vec::new(),
        auth: None,
        valid_until: None,
        origin: TargetOrigin::Fresh,
        guard,
        same_host,
    };
    match kind {
        OutputResolveKind::Rtmp => target.key = text("key")?,
        OutputResolveKind::Srt => {
            target.streamid = text("streamid")?;
            if target
                .streamid
                .as_ref()
                .is_some_and(|s| s.len() > MAX_STREAMID_LEN)
            {
                return Err(format!(
                    "`streamid` is longer than {MAX_STREAMID_LEN} characters"
                ));
            }
            target.passphrase = text("passphrase")?;
            if target
                .passphrase
                .as_ref()
                .is_some_and(|p| !SRT_PASSPHRASE_LEN.contains(&p.len()))
            {
                return Err(format!(
                    "`passphrase` must have {} to {} characters",
                    SRT_PASSPHRASE_LEN.start(),
                    SRT_PASSPHRASE_LEN.end()
                ));
            }
        }
        OutputResolveKind::HttpPush | OutputResolveKind::Hls | OutputResolveKind::Dash => {
            target.auth = match value.get("auth") {
                None | Some(Value::Null) => None,
                Some(auth) => Some(check_auth(auth)?),
            };
            if let Some(map) = value.get("headers").filter(|v| !v.is_null()) {
                let map = map.as_object().ok_or("`headers` must be an object")?;
                if map.len() > MAX_HEADERS {
                    return Err(format!("more than {MAX_HEADERS} headers"));
                }
                for (name, v) in map {
                    if target.auth.is_some() && name.eq_ignore_ascii_case("authorization") {
                        return Err(format!(
                            "the header `{name}` may not be set together with `auth`"
                        ));
                    }
                    target.headers.push(check_header(name, v)?);
                }
            }
        }
    }
    let ttl = check_ttl(value, def)?;
    target.valid_until = (!ttl.is_zero()).then(|| Instant::now() + ttl);
    let opinion = target.url.is_some()
        || target.key.is_some()
        || target.streamid.is_some()
        || target.passphrase.is_some()
        || !target.headers.is_empty()
        || target.auth.is_some();
    Ok(opinion.then_some((target, ttl)))
}

/// How long an answer is fresh: the earlier of `ttl_s` and `expires_at`, clamped to
/// 0..=[`MAX_TTL_S`]; the hook's `cache_s` when the answer has neither.
fn check_ttl(value: &Map<String, Value>, def: &OutputResolveHook) -> Result<Duration, String> {
    let max = Duration::from_secs(MAX_TTL_S);
    let ttl = match value.get("ttl_s") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_f64().ok_or("`ttl_s` must be a number")?;
            Some(Duration::from_secs_f64(s.clamp(0.0, MAX_TTL_S as f64)))
        }
    };
    let expires = match value.get("expires_at") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let at: jiff::Timestamp = v
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or("`expires_at` must be an RFC 3339 time")?;
            let left_ms = at
                .as_millisecond()
                .saturating_sub(jiff::Timestamp::now().as_millisecond());
            Some(Duration::from_millis(u64::try_from(left_ms).unwrap_or(0)).min(max))
        }
    };
    Ok(match (ttl, expires) {
        (None, None) => Duration::from_secs(u64::from(def.cache_s)).min(max),
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
    })
}

/// A checked `url`, the guard of its addresses and whether it is on the configured host.
///
/// AD-H19: the configured host is always fine (it is what the output pushes to without a
/// hook); another host only when `allowed_hosts` lists it (or holds a lone `*`), under the
/// literal address policy of `input.resolve`. A host listed by name or address may resolve to any address; a host
/// matched only by a `*.suffix` pattern gets the strict guard (no loopback, link-local,
/// unspecified or multicast address), since no one listed that very name.
fn check_url(
    raw: &str,
    def: &OutputResolveHook,
    request: &OutputResolveRequest,
) -> Result<(String, AddressGuard, bool), String> {
    let kind = request.kind;
    if raw.len() > MAX_URL_LEN {
        return Err(format!("`url` is longer than {MAX_URL_LEN} characters"));
    }
    let url = Url::parse(raw).map_err(|_| "`url` is not a valid URL".to_owned())?;
    if !kind.schemes().contains(&url.scheme()) {
        return Err(format!(
            "`url` must use {} for a {} output",
            kind.schemes().join(" or "),
            kind.as_str()
        ));
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .map(HostOf::parse)
        .ok_or("`url` has no host")?;
    if kind == OutputResolveKind::Srt && url.port().is_none() {
        return Err("`url` must be srt://host:port".to_owned());
    }
    let configured_url = Url::parse(&request.url).ok();
    let on_host = configured_url
        .as_ref()
        .and_then(|u| u.host_str().map(HostOf::parse))
        .is_some_and(|c| same_host(&c, &host));
    // The configured credentials only travel the way they were configured: an answer for the
    // configured host that drops its TLS (https to http, rtmps to rtmp) does not count as the
    // configured host, so they are never sent over it.
    let downgrade = configured_url
        .as_ref()
        .is_some_and(|c| secure_scheme(c.scheme()) && !secure_scheme(url.scheme()));
    if on_host && !downgrade {
        return Ok((url.to_string(), AddressGuard::any(), true));
    }
    // A lone `*` allows every host (the config check warns about it).
    let star = def.allowed_hosts.iter().any(|e| e.trim() == "*");
    let entries: Vec<String> = def
        .allowed_hosts
        .iter()
        .filter(|e| e.trim() != "*")
        .cloned()
        .collect();
    let patterns = HostPatterns::new(&entries);
    if on_host && !star && !patterns.matches(&host) {
        return Err(
            "`url` drops the TLS of the configured scheme; the configured credentials are only \
             sent over it (list the host in allowed_hosts to push there without them)"
                .to_owned(),
        );
    }
    if !star && patterns.is_empty() {
        return Err(
            "the host of `url` is not the configured host and allowed_hosts lists no other"
                .to_owned(),
        );
    }
    // With entries, `host_policy` refuses every host that is not listed; under `*` a host no
    // entry lists still passes the literal address policy alone.
    let patterns = if star && !patterns.matches(&host) {
        HostPatterns::new(&[])
    } else {
        patterns
    };
    host_policy(&host, &patterns, "url", false)?;
    let named: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.trim().starts_with("*."))
        .collect();
    let guard = if HostPatterns::new(&named).matches(&host) {
        AddressGuard::any()
    } else {
        AddressGuard::strict()
    };
    Ok((url.to_string(), guard, false))
}

/// Whether `scheme` runs over TLS.
fn secure_scheme(scheme: &str) -> bool {
    matches!(scheme, "https" | "rtmps")
}

fn same_host(a: &HostOf, b: &HostOf) -> bool {
    match (a, b) {
        (HostOf::Name(a), HostOf::Name(b)) => a == b,
        (HostOf::Ip(a), HostOf::Ip(b)) => a == b,
        _ => false,
    }
}

/// The `auth` of an answer: the shapes of the config's `PushAuth` (`bearer`, `basic`,
/// `sigv4`), no other field.
fn check_auth(value: &Value) -> Result<ResolvedPushAuth, String> {
    let map = value.as_object().ok_or("`auth` must be an object")?;
    let kind = map
        .get("type")
        .and_then(Value::as_str)
        .ok_or("`auth.type` must be bearer, basic or sigv4")?;
    let fields: &[&str] = match kind {
        "bearer" => &["type", "token"],
        "basic" => &["type", "username", "password"],
        "sigv4" => &[
            "type",
            "access_key",
            "secret_key",
            "session_token",
            "region",
            "service",
        ],
        _ => return Err("`auth.type` must be bearer, basic or sigv4".to_owned()),
    };
    if let Some(other) = map.keys().find(|k| !fields.contains(&k.as_str())) {
        return Err(format!("`auth` of type {kind} has no field `{other}`"));
    }
    // A credential: a non-empty string that fits in a header.
    let optional = |key: &str| -> Result<Option<String>, String> {
        match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s))
                if !s.is_empty()
                    && s.len() <= MAX_VALUE_LEN
                    && !s.bytes().any(|b| b.is_ascii_control()) =>
            {
                Ok(Some(s.clone()))
            }
            Some(_) => Err(format!(
                "`auth.{key}` must be a non-empty string of at most {MAX_VALUE_LEN} bytes without control characters"
            )),
        }
    };
    let required = |key: &str| -> Result<String, String> {
        optional(key)?.ok_or_else(|| format!("`auth.{key}` is missing"))
    };
    let scope = |key: &str| -> Result<Option<String>, String> {
        let v = optional(key)?;
        if v.as_ref().is_some_and(|s| {
            s.len() > MAX_SCOPE_LEN
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        }) {
            return Err(format!(
                "`auth.{key}` must be at most {MAX_SCOPE_LEN} letters, digits, `-` or `_`"
            ));
        }
        Ok(v)
    };
    Ok(match kind {
        "bearer" => ResolvedPushAuth::Bearer {
            token: required("token")?,
        },
        "basic" => {
            let username = required("username")?;
            if username.contains(':') {
                return Err("`auth.username` may not contain `:`".to_owned());
            }
            ResolvedPushAuth::Basic {
                username,
                password: required("password")?,
            }
        }
        _ => ResolvedPushAuth::Sigv4 {
            access_key: required("access_key")?,
            secret_key: required("secret_key")?,
            session_token: optional("session_token")?,
            region: scope("region")?,
            service: scope("service")?,
        },
    })
}
