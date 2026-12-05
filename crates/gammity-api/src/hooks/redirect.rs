//! `play.redirect`: where a balancer node sends a viewer, asked from a `play_redirect` endpoint
//! after the balancer knows its candidates and before it answers `302` (hooks plan, round 3,
//! "play.redirect"; AD-H27, AD-H29). It serves `cluster.balancer.redirect`.
//!
//! - **Request**: `stream` (`null` for an Xtream number), `family`, `ip`, `country`,
//!   `user_agent`, `candidates` (`node`, `group`, `zone`, `load`, `play_url` of every node the
//!   balancer could choose) and `default` (the node it would choose). Never the path or the
//!   query of the viewer's request: the query carries the viewer token and an Xtream path the
//!   account.
//! - **Answer**: `{ "node": "<candidate>" }` or `{ "url": "<base URL>" }`, optional `ttl_s`.
//!   A `node` must be one of the candidates; a `url` must be `http`/`https`, without
//!   credentials, query or fragment, and its host must match `allowed_hosts` (a lone `*`
//!   matches any host; loopback, link-local, unspecified and multicast literals and
//!   `localhost` only when listed). Without `allowed_hosts` a `url` is never followed.
//! - **Fallback**: no opinion, a refusal, a failure, a timeout (`timeout_ms`, slot wait
//!   included), an open breaker, a disabled hook and an answer that breaks a rule all give
//!   the balancer's own choice. The hook can never refuse a viewer (AD-H27).
//! - **Cache**: an answer (also "no opinion") is kept for its `ttl_s` (at most 3600 s), else
//!   the endpoint's `cache_s` (0: not kept), under the parts of the request `cache_key` names,
//!   in a bounded two-generation cache of [`CACHE_CAPACITY`] entries. A changed definition
//!   (a rebuilt caller) starts empty. A cached `node` that is no candidate any more is asked
//!   again.
//! - **Counters**: by outcome, `hook` (a fresh answer steered the viewer), `cached` (a cached
//!   one did) and `default` (the balancer's choice was used).
//!
//! No lock is held across an await. Answer values (URLs, node ids) are never logged.

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use gammity_config::model::{PlayRedirectHook, RedirectCacheKey};
use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::resolve::{HostOf, HostPatterns, host_policy};
use super::{CallOpts, HookAnswer, HookCaller};
use crate::ApiState;

/// Most cached answers (two generations of half this size each), as the access backend.
pub const CACHE_CAPACITY: usize = 10_000;
/// The longest `ttl_s` taken from an answer.
pub const MAX_TTL_S: u64 = 3600;
/// The longest `url` an answer may give.
pub const MAX_URL_LEN: usize = 2048;
/// The longest `user_agent` sent to the hook (longer ones are cut).
const MAX_USER_AGENT: usize = 512;
/// At most one warning per this time about answers that were not used.
const WARN_EVERY: Duration = Duration::from_secs(60);

/// Starts the background work of this hook point: none, the hook is asked per request.
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}

/// One node the balancer could choose, as the hook sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct RedirectCandidate {
    /// Node id.
    pub node: String,
    /// The first `cluster.groups` entry the node is a member of.
    pub group: Option<String>,
    /// `zone` of the node.
    pub zone: Option<String>,
    /// Used share of its scarcest resource.
    pub load: f64,
    /// Its `play_url` (none for this node itself when it has none).
    pub play_url: Option<String>,
}

/// What the balancer asks about one viewer request.
#[derive(Debug, Clone, PartialEq)]
pub struct RedirectRequest {
    /// The stream id, when the path names one the cluster knows.
    pub stream: Option<String>,
    /// What identifies the stream in the cache: the stream id, or the Xtream number.
    pub key: String,
    /// The play path family (`hls`, `dash`, `http_ts`, `dvr`, ...).
    pub family: &'static str,
    /// The viewer's address.
    pub ip: Option<IpAddr>,
    /// The viewer's country (GeoIP), upper case.
    pub country: Option<String>,
    /// The viewer's `User-Agent`, cut to 512 bytes.
    pub user_agent: Option<String>,
    /// The nodes the balancer could choose.
    pub candidates: Vec<RedirectCandidate>,
    /// The node the balancer would choose.
    pub default: Option<String>,
}

impl RedirectRequest {
    /// A `User-Agent` value as it is sent: visible ASCII only, at most 512 bytes.
    #[must_use]
    pub fn user_agent_of(raw: &str) -> String {
        raw.chars()
            .filter(|c| c.is_ascii() && !c.is_ascii_control())
            .take(MAX_USER_AGENT)
            .collect()
    }
}

/// Where the hook sends the viewer.
#[derive(Clone, PartialEq, Eq)]
pub enum Steer {
    /// To this candidate.
    Node(String),
    /// To this base URL (checked; without a trailing `/`): the request's path and query are
    /// appended.
    Url(String),
}

// The target is not printed: a base URL may carry something an operator considers private.
impl fmt::Debug for Steer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(_) => f.write_str("Steer::Node(..)"),
            Self::Url(_) => f.write_str("Steer::Url(..)"),
        }
    }
}

/// What the hook decided for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Use the balancer's own choice.
    Default,
    /// A fresh answer of the hook.
    Hook(Steer),
    /// An answer from the cache.
    Cached(Steer),
}

/// How a request was finally answered, for the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A fresh answer of the hook steered the viewer.
    Hook,
    /// A cached answer steered the viewer.
    Cached,
    /// The balancer's own choice was used.
    Default,
}

impl Outcome {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Cached => "cached",
            Self::Default => "default",
        }
    }
}

/// The counters of the redirect decisions by outcome.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RedirectCounters {
    /// Steered by a fresh answer.
    pub hook: u64,
    /// Steered by a cached answer.
    pub cached: u64,
    /// The balancer's own choice.
    pub default: u64,
}

/// A checked answer: where to (`None`: no opinion) and for how long it may be reused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The target, `None` for "no opinion".
    pub steer: Option<Steer>,
    /// `ttl_s` of the answer, when it gave one.
    pub ttl: Option<Duration>,
}

/// The `play.redirect` state of a balancer: the cache and the counters. One per node.
#[derive(Default)]
pub struct Redirector {
    cache: Mutex<CacheState>,
    hook: AtomicU64,
    cached: AtomicU64,
    default: AtomicU64,
    /// When answers that were not used were last warned about.
    warned: Mutex<Option<Instant>>,
}

impl fmt::Debug for Redirector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redirector")
            .field("counters", &self.counters())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct CacheState {
    /// The caller the entries were answered by: a rebuilt caller starts empty.
    caller: Weak<HookCaller>,
    cache: Cache,
}

impl Redirector {
    /// Counts one answered request.
    pub fn count(&self, outcome: Outcome) {
        let counter = match outcome {
            Outcome::Hook => &self.hook,
            Outcome::Cached => &self.cached,
            Outcome::Default => &self.default,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// The counters by outcome.
    #[must_use]
    pub fn counters(&self) -> RedirectCounters {
        RedirectCounters {
            hook: self.hook.load(Ordering::Relaxed),
            cached: self.cached.load(Ordering::Relaxed),
            default: self.default.load(Ordering::Relaxed),
        }
    }

    /// Asks the hook (or the cache) where `request` goes. Never fails: anything but a usable
    /// answer is [`Verdict::Default`]. `def` is the definition `caller` was built from.
    pub async fn decide(
        &self,
        caller: &Arc<HookCaller>,
        def: &PlayRedirectHook,
        request: &RedirectRequest,
    ) -> Verdict {
        if !def.enabled {
            return Verdict::Default;
        }
        let key = cache_key(def, request);
        if let Some(steer) = self.cache_get(caller, &key, request) {
            return match steer {
                Some(steer) => Verdict::Cached(steer),
                None => Verdict::Default,
            };
        }
        let answer = caller
            .call(&request_fields(request), CallOpts::validate())
            .await;
        let bytes = match answer {
            Ok(HookAnswer::Answer(bytes)) => bytes,
            Ok(HookAnswer::NoOpinion) => {
                self.cache_put(caller, key, None, def.cache_s, None);
                return Verdict::Default;
            }
            // A refusal cannot refuse the viewer; the failure is counted by the caller.
            Ok(HookAnswer::Refused { .. }) | Err(_) => return Verdict::Default,
        };
        match check_answer(&bytes, def, request) {
            Ok(checked) => {
                self.cache_put(caller, key, checked.steer.clone(), def.cache_s, checked.ttl);
                checked.steer.map_or(Verdict::Default, Verdict::Hook)
            }
            Err(rule) => {
                self.warn(caller.id(), &rule);
                Verdict::Default
            }
        }
    }

    /// The cached answer of `key` (`Some(None)`: a cached "no opinion"), when it is fresh and
    /// still fits `request`.
    #[allow(clippy::option_option)]
    fn cache_get(
        &self,
        caller: &Arc<HookCaller>,
        key: &str,
        request: &RedirectRequest,
    ) -> Option<Option<Steer>> {
        let mut state = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if !Weak::ptr_eq(&state.caller, &Arc::downgrade(caller)) {
            state.caller = Arc::downgrade(caller);
            state.cache = Cache::default();
            return None;
        }
        let steer = state.cache.get(key, Instant::now())?;
        if let Some(Steer::Node(node)) = &steer
            && !request.candidates.iter().any(|c| &c.node == node)
        {
            state.cache.remove(key);
            return None;
        }
        Some(steer)
    }

    fn cache_put(
        &self,
        caller: &Arc<HookCaller>,
        key: String,
        steer: Option<Steer>,
        cache_s: u32,
        ttl: Option<Duration>,
    ) {
        let ttl = ttl.unwrap_or_else(|| Duration::from_secs(u64::from(cache_s)));
        if ttl.is_zero() {
            return;
        }
        let mut state = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if !Weak::ptr_eq(&state.caller, &Arc::downgrade(caller)) {
            state.caller = Arc::downgrade(caller);
            state.cache = Cache::default();
        }
        state.cache.insert(key, steer, Instant::now() + ttl);
    }

    /// Logs an answer that was not used: the rule it broke (never a value), at `warn` at most
    /// once a minute and at `debug` otherwise.
    fn warn(&self, hook: &str, rule: &str) {
        let now = Instant::now();
        let mut last = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        if last.is_none_or(|at| now.duration_since(at) >= WARN_EVERY) {
            *last = Some(now);
            drop(last);
            tracing::warn!(target: "gammity_api::hooks", hook, point = "play.redirect", "answer not used, the balancer chooses: {rule}");
        } else {
            tracing::debug!(target: "gammity_api::hooks", hook, point = "play.redirect", "answer not used, the balancer chooses: {rule}");
        }
    }

    #[cfg(test)]
    fn cached_len(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cache
            .len()
    }
}

/// The fields of a request (the common fields are added by the caller). Never the path or the
/// query of the viewer's request.
#[must_use]
pub fn request_fields(r: &RedirectRequest) -> Value {
    let candidates: Vec<Value> = r
        .candidates
        .iter()
        .map(|c| {
            json!({
                "node": c.node,
                "group": c.group,
                "zone": c.zone,
                "load": c.load,
                "play_url": c.play_url,
            })
        })
        .collect();
    let mut map = Map::new();
    map.insert("stream".into(), json!(r.stream));
    map.insert("family".into(), json!(r.family));
    map.insert(
        "ip".into(),
        json!(r.ip.map(|ip| ip.to_canonical().to_string())),
    );
    map.insert("country".into(), json!(r.country));
    map.insert("user_agent".into(), json!(r.user_agent));
    map.insert("candidates".into(), Value::Array(candidates));
    map.insert("default".into(), json!(r.default));
    Value::Object(map)
}

/// The cache key of `r` under the endpoint's `cache_key` (default `stream` and `country`).
#[must_use]
pub fn cache_key(def: &PlayRedirectHook, r: &RedirectRequest) -> String {
    let parts: &[RedirectCacheKey] = if def.cache_key.is_empty() {
        &RedirectCacheKey::DEFAULT
    } else {
        &def.cache_key
    };
    let mut key = String::new();
    // Every part is named and closed by a byte no part contains, so parts cannot run together.
    for part in [
        RedirectCacheKey::Stream,
        RedirectCacheKey::Country,
        RedirectCacheKey::Family,
        RedirectCacheKey::Ip,
    ] {
        if !parts.contains(&part) {
            continue;
        }
        key.push_str(part.as_str());
        key.push('=');
        match part {
            RedirectCacheKey::Stream => key.push_str(&r.key),
            RedirectCacheKey::Country => key.push_str(r.country.as_deref().unwrap_or("")),
            RedirectCacheKey::Family => key.push_str(r.family),
            RedirectCacheKey::Ip => {
                if let Some(ip) = r.ip {
                    key.push_str(&ip.to_canonical().to_string());
                }
            }
        }
        key.push('\u{0}');
    }
    key
}

/// Checks an answer against the rules of the hook point.
///
/// # Errors
///
/// The rule the answer breaks (never a value).
pub fn check_answer(
    bytes: &[u8],
    def: &PlayRedirectHook,
    request: &RedirectRequest,
) -> Result<Checked, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not valid JSON".to_owned())?;
    let value = value.as_object().ok_or("the answer is not a JSON object")?;
    let ttl = match value.get("ttl_s") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let secs = v
                .as_u64()
                .ok_or("`ttl_s` must be a whole number of seconds")?;
            Some(Duration::from_secs(secs.min(MAX_TTL_S)))
        }
    };
    let node = match value.get("node") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err("`node` must be a string".to_owned()),
    };
    let url = match value.get("url") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err("`url` must be a string".to_owned()),
    };
    let steer = match (node, url) {
        (Some(_), Some(_)) => return Err("the answer gives both `node` and `url`".to_owned()),
        (Some(node), None) => {
            if !request.candidates.iter().any(|c| c.node == node) {
                return Err("`node` is not one of the candidates".to_owned());
            }
            Some(Steer::Node(node.to_owned()))
        }
        (None, Some(raw)) => Some(Steer::Url(check_url(raw, def)?)),
        (None, None) => None,
    };
    Ok(Checked { steer, ttl })
}

/// A `url` answer as the base of a redirect (without a trailing `/`), after every check.
fn check_url(raw: &str, def: &PlayRedirectHook) -> Result<String, String> {
    if def.allowed_hosts.is_empty() {
        return Err("a `url` answer needs allowed_hosts on the endpoint".to_owned());
    }
    if raw.len() > MAX_URL_LEN {
        return Err(format!("`url` is longer than {MAX_URL_LEN} characters"));
    }
    let url = Url::parse(raw).map_err(|_| "`url` is not a valid URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("`url` must use http or https".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("`url` must not carry credentials".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("`url` must not have a query or a fragment".to_owned());
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .map(HostOf::parse)
        .ok_or("`url` has no host")?;
    let patterns = HostPatterns::new(&def.allowed_hosts);
    let listed = patterns.matches(&host);
    let star = def.allowed_hosts.iter().any(|e| e.trim() == "*");
    if !listed && !star {
        return Err("the host of `url` is not in allowed_hosts".to_owned());
    }
    if !listed {
        // Matched by the lone `*` only: loopback, link-local, unspecified and multicast
        // literals and `localhost` must be listed by name.
        host_policy(&host, &HostPatterns::new(&[]), "url", false)?;
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// A cached answer: the target (`None`: no opinion) and when it expires.
type Entry = (Option<Steer>, Instant);

/// A bounded cache with approximate LRU eviction, as the access backend's: two generations of
/// at most half the capacity each. A hit in the old generation moves the entry to the current
/// one; when the current generation is full it becomes the old one and the previous old one is
/// dropped. O(1) per operation.
struct Cache {
    half: usize,
    current: HashMap<String, Entry>,
    old: HashMap<String, Entry>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new(CACHE_CAPACITY)
    }
}

impl Cache {
    fn new(capacity: usize) -> Self {
        Self {
            half: (capacity / 2).max(1),
            current: HashMap::new(),
            old: HashMap::new(),
        }
    }

    #[allow(clippy::option_option)]
    fn get(&mut self, key: &str, now: Instant) -> Option<Option<Steer>> {
        if let Some((steer, expires)) = self.current.get(key) {
            if *expires > now {
                return Some(steer.clone());
            }
            self.current.remove(key);
            return None;
        }
        let (steer, expires) = self.old.remove(key)?;
        if expires <= now {
            return None;
        }
        self.insert(key.to_owned(), steer.clone(), expires);
        Some(steer)
    }

    fn insert(&mut self, key: String, steer: Option<Steer>, expires: Instant) {
        if self.current.len() >= self.half && !self.current.contains_key(&key) {
            self.old = std::mem::take(&mut self.current);
        }
        self.old.remove(&key);
        self.current.insert(key, (steer, expires));
    }

    fn remove(&mut self, key: &str) {
        self.current.remove(key);
        self.old.remove(key);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.current.len() + self.old.len()
    }
}

#[cfg(test)]
#[path = "redirect_tests.rs"]
mod tests;
