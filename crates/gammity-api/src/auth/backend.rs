//! Access backends (`auth.backends[]`): decide about play clients and SRT publishers
//! outside the built-in policy. See `docs/auth-backend.md` for the operator view.
//!
//! - `http`: asks an HTTP endpoint (for example a PHP script). 200 admits, 401/403 refuse,
//!   any other status, a transport error or no answer within `timeout_ms` follows
//!   `on_error`. An optional JSON body `{ "allow", "user", "max_duration_s", "reason" }`
//!   overrides the status. Answers are cached (`cache_s` for admissions, `deny_cache_s` for
//!   refusals) under the request fields that matter (not the session id); errors are never
//!   cached. At most `max_concurrency` requests per backend are in flight; a client that
//!   cannot get a slot within `timeout_ms` follows `on_error` too.
//! - `static`: tokens and users with optional stream/package allow-lists and expiry. A
//!   stream's own `packages` also grant: an entry that lists one of them is admitted.
//! - `ministra`, `smarty`, `iptvportal`: middleware (subscriber management) systems, as
//!   preconfigured variants of the HTTP backend that forward the client's query and send the
//!   `X-Real-*` headers restreamers use for these systems. See `docs/auth-backend.md`.
//!
//! Secrets (tokens, passwords, header values, query values) are never logged: log lines
//! name the backend, the stream and the client address only. Transport errors are logged
//! without their URL (the configured URL may carry a key).
//!
//! Re-checks of running sessions ([`AccessRequest::recheck`]) skip the cache (the answer
//! still refreshes it), and an error during a re-check keeps the session running: only an
//! explicit refusal revokes access, so a short backend outage does not drop every viewer.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, Once, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gammity_config::model::{
    AuthBackend, AuthFormat, AuthMethod, AuthOnError, Config, HttpAuthBackend,
    MiddlewareAuthBackend, StaticAuthBackend,
};
use gammity_core::access::{AccessRequest, Decision, DenyKind};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use tokio::sync::Semaphore;

use super::crypto::ct_eq;

/// Most cached answers per HTTP backend (two generations of half this size each).
const CACHE_CAPACITY: usize = 10_000;
/// Largest response body read from an HTTP backend.
const MAX_BODY: usize = 64 * 1024;
/// Longest reason taken over from a backend answer.
const MAX_REASON: usize = 200;
/// Longest user name taken over from a backend answer.
const MAX_USER: usize = 128;
/// Default check paths of the middleware backends, appended to a `url` that has no path.
/// Ministra and IPTVPORTAL are taken from public descriptions only; Smarty's path is the
/// one its documentation gives for restreamers.
const MINISTRA_PATH: &str = "/stalker_portal/server/api/chk_flussonic_tmp_link.php";
const SMARTY_PATH: &str = "/tvmiddleware/api/streamservice/token/check/";
const IPTVPORTAL_PATH: &str = "/auth/arescrypt/";

/// The backends of the current config, rebuilt when `auth.backends` changes. Backends whose
/// definition did not change are kept (with their cache and connection pool).
#[derive(Default)]
pub struct BackendSet {
    state: Mutex<SetState>,
}

#[derive(Default)]
struct SetState {
    /// The config the map was last checked against. A `Weak` keeps the allocation, so a
    /// later config can never reuse its address.
    config: Weak<Config>,
    defs: Vec<AuthBackend>,
    built: HashMap<String, Arc<Backend>>,
}

impl fmt::Debug for BackendSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("BackendSet")
            .field(
                "backends",
                &state.defs.iter().map(AuthBackend::id).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl BackendSet {
    /// The backend `id` of `config`, building or rebuilding the set when the config changed.
    #[must_use]
    pub fn get(&self, config: &Arc<Config>, id: &str) -> Option<Arc<Backend>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current = Arc::downgrade(config);
        if !Weak::ptr_eq(&state.config, &current) {
            state.config = current;
            if state.defs != config.auth.backends {
                let mut built = HashMap::new();
                for def in &config.auth.backends {
                    let backend = match state.built.get(def.id()) {
                        Some(old) if old.def == *def => Arc::clone(old),
                        _ => Arc::new(Backend::build(def)),
                    };
                    built.insert(def.id().to_owned(), backend);
                }
                state.built = built;
                state.defs.clone_from(&config.auth.backends);
            }
        }
        state.built.get(id).cloned()
    }
}

/// One access backend.
pub struct Backend {
    def: AuthBackend,
    kind: Kind,
}

enum Kind {
    Http(Box<HttpBackend>),
    Static(StaticBackend),
    /// The subscriber store; [`super::play_policy::PolicyDecider`] decides with its
    /// [`super::subscriber::SubscriberAccess`], so [`Backend::decide`] only refuses.
    Subscribers,
    /// The definition cannot be used (for example an unresolvable secret); every client gets
    /// `on_error` (refused for static backends).
    Broken {
        reason: String,
        on_error: AuthOnError,
    },
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Backend")
            .field("id", &self.def.id())
            .finish_non_exhaustive()
    }
}

impl Backend {
    /// Builds a backend; problems are logged once and make it [`Kind::Broken`].
    #[must_use]
    pub fn build(def: &AuthBackend) -> Self {
        let kind = match def {
            AuthBackend::Http(h) => match HttpBackend::new(h) {
                Ok(b) => Kind::Http(Box::new(b)),
                Err(reason) => Kind::Broken {
                    reason,
                    on_error: h.on_error,
                },
            },
            AuthBackend::Static(s) => match StaticBackend::new(s) {
                Ok(b) => Kind::Static(b),
                Err(reason) => Kind::Broken {
                    reason,
                    on_error: AuthOnError::Deny,
                },
            },
            AuthBackend::Ministra(m) => Self::middleware(m, MINISTRA_PATH),
            AuthBackend::Smarty(m) => Self::middleware(m, SMARTY_PATH),
            AuthBackend::Iptvportal(m) => Self::middleware(m, IPTVPORTAL_PATH),
            AuthBackend::Subscribers(_) => Kind::Subscribers,
        };
        if let Kind::Broken { reason, on_error } = &kind {
            tracing::warn!(backend = def.id(), on_error = ?on_error, "access backend unusable: {reason}");
        }
        Self {
            def: def.clone(),
            kind,
        }
    }

    fn middleware(m: &MiddlewareAuthBackend, default_path: &str) -> Kind {
        let built = middleware_http_config(m, default_path)
            .and_then(|cfg| HttpBackend::new(&cfg))
            .and_then(|mut b| {
                b.flavor = Flavor::Forward {
                    extra_query: resolve_query(m)?,
                };
                Ok(b)
            });
        match built {
            Ok(b) => Kind::Http(Box::new(b)),
            Err(reason) => Kind::Broken {
                reason,
                on_error: m.on_error,
            },
        }
    }

    /// The backend id.
    #[must_use]
    pub fn id(&self) -> &str {
        self.def.id()
    }

    /// Whether this is the `subscribers` backend (decided by the subscriber access state,
    /// not by [`Backend::decide`]).
    #[must_use]
    pub fn is_subscribers(&self) -> bool {
        matches!(self.kind, Kind::Subscribers)
    }

    /// Re-check interval of sessions admitted by this backend.
    #[must_use]
    pub fn recheck(&self) -> Option<Duration> {
        let s = self.def.recheck_s();
        (s > 0).then(|| Duration::from_secs(u64::from(s)))
    }

    /// The backend's decision about `request`. `packages` are the packages of the requested
    /// stream (`streams[].packages`).
    pub async fn decide(&self, request: &AccessRequest, packages: &[String]) -> Decision {
        match &self.kind {
            Kind::Http(h) => h.decide(request, packages).await,
            Kind::Static(s) => s.decide(request, now_unix(), packages),
            Kind::Subscribers => Decision::forbidden(super::subscriber::REASON_UNAVAILABLE),
            Kind::Broken { on_error, .. } => {
                if request.recheck {
                    // Keep running sessions, as for any backend error during a re-check.
                    return Decision::allow(request.user.clone());
                }
                on_error_decision(*on_error, request, "access backend not usable")
            }
        }
    }

    /// Number of requests this backend sent (HTTP backends; tests and diagnostics).
    #[must_use]
    pub fn calls(&self) -> u64 {
        match &self.kind {
            Kind::Http(h) => h.calls.load(std::sync::atomic::Ordering::Relaxed),
            _ => 0,
        }
    }
}

fn on_error_decision(on_error: AuthOnError, request: &AccessRequest, reason: &str) -> Decision {
    match on_error {
        AuthOnError::Allow => Decision::allow(request.user.clone()),
        AuthOnError::Deny => Decision::forbidden(reason),
    }
}

// ---------------------------------------------------------------------------------------
// HTTP backend

struct HttpBackend {
    id: String,
    url: reqwest::Url,
    method: AuthMethod,
    format: AuthFormat,
    timeout: Duration,
    allow_ttl: Duration,
    deny_ttl: Duration,
    on_error: AuthOnError,
    client: reqwest::Client,
    slots: Semaphore,
    cache: Mutex<Cache>,
    calls: std::sync::atomic::AtomicU64,
    flavor: Flavor,
}

/// How an HTTP backend builds its request and reads its answer.
enum Flavor {
    /// The documented gammity contract: every field in the query or body, the answer is the
    /// status and an optional JSON body.
    Standard,
    /// A middleware portal: `GET url?<extra><client query>` with the client's details in
    /// `X-Real-*` headers; the answer is the status, `X-Session-Name` names the user.
    Forward { extra_query: Vec<(String, String)> },
}

/// The optional JSON answer of an HTTP backend.
#[derive(Debug, Default, Deserialize)]
struct Answer {
    allow: Option<bool>,
    user: Option<String>,
    max_duration_s: Option<u64>,
    reason: Option<String>,
}

/// Why asking a backend failed (logged without secrets).
#[derive(Debug)]
enum AskError {
    Timeout,
    Transport(String),
    Status(u16),
}

impl fmt::Display for AskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("no answer in time"),
            Self::Transport(e) => write!(f, "request failed: {e}"),
            Self::Status(s) => write!(f, "unexpected HTTP status {s}"),
        }
    }
}

/// reqwest needs a process-wide rustls crypto provider (feature `rustls-no-provider`).
pub(crate) fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Err means another component installed a provider first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl HttpBackend {
    fn new(cfg: &HttpAuthBackend) -> Result<Self, String> {
        let url = reqwest::Url::parse(&cfg.url).map_err(|_| "invalid url".to_owned())?;
        let mut headers = HeaderMap::new();
        for (name, value) in &cfg.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("invalid header name `{name}`"))?;
            let value = value
                .resolve()
                .map_err(|e| format!("header `{name}`: {e}"))?;
            let mut value = HeaderValue::from_str(&value)
                .map_err(|_| format!("invalid value for header `{name}`"))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let timeout = Duration::from_millis(u64::from(cfg.timeout_ms.max(1)));
        install_crypto_provider();
        let client = reqwest::Client::builder()
            .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .timeout(timeout)
            // A redirect could carry the request fields (tokens) to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))?;
        Ok(Self {
            id: cfg.id.clone(),
            url,
            method: cfg.method,
            format: cfg.format,
            timeout,
            allow_ttl: Duration::from_secs(u64::from(cfg.cache_s)),
            deny_ttl: Duration::from_secs(u64::from(cfg.deny_cache_s)),
            on_error: cfg.on_error,
            client,
            slots: Semaphore::new(cfg.max_concurrency.clamp(1, 1024) as usize),
            cache: Mutex::new(Cache::new(CACHE_CAPACITY)),
            calls: std::sync::atomic::AtomicU64::new(0),
            flavor: Flavor::Standard,
        })
    }

    async fn decide(&self, request: &AccessRequest, packages: &[String]) -> Decision {
        let fields = request_fields_with(request, packages);
        let mut key = cache_key(&fields);
        if matches!(self.flavor, Flavor::Forward { .. }) {
            // The portal sees the path and host too.
            key.push_str(request.path.as_deref().unwrap_or_default());
            key.push('|');
            key.push_str(request.host.as_deref().unwrap_or_default());
        }
        if !request.recheck
            && let Some(hit) = self.cache_get(&key)
        {
            return hit;
        }
        let asked = tokio::time::timeout(self.timeout, async {
            let _slot = self.slots.acquire().await.map_err(|_| AskError::Timeout)?;
            self.ask(request, &fields).await
        })
        .await
        .unwrap_or(Err(AskError::Timeout));
        match asked {
            Ok(decision) => {
                let ttl = if decision.allow {
                    self.allow_ttl
                } else {
                    self.deny_ttl
                };
                if !ttl.is_zero() {
                    self.cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(key, decision.clone(), Instant::now() + ttl);
                }
                tracing::debug!(
                    backend = %self.id,
                    stream = %request.stream,
                    protocol = %request.protocol,
                    client = ?request.ip,
                    allow = decision.allow,
                    "access backend answered"
                );
                decision
            }
            Err(e) => {
                tracing::warn!(
                    backend = %self.id,
                    stream = %request.stream,
                    protocol = %request.protocol,
                    client = ?request.ip,
                    recheck = request.recheck,
                    on_error = ?self.on_error,
                    "access backend failed: {e}"
                );
                if request.recheck {
                    // Only an explicit refusal revokes a running session.
                    Decision::allow(request.user.clone())
                } else {
                    on_error_decision(self.on_error, request, "access backend unavailable")
                }
            }
        }
    }

    fn cache_get(&self, key: &str) -> Option<Decision> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key, Instant::now())
    }

    async fn ask(
        &self,
        request: &AccessRequest,
        fields: &[(String, String)],
    ) -> Result<Decision, AskError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let builder = if let Flavor::Forward { extra_query } = &self.flavor {
            self.forward_request(request, fields, extra_query)
        } else {
            self.standard_request(fields)
        };
        self.finish(builder).await
    }

    /// `GET url?<configured query><the client's query>` with the client's details in
    /// `X-Real-*` headers (the shape Flussonic and Astra use for middleware checks).
    ///
    /// A client parameter whose name the configured query (or the query of `url`) already
    /// has is dropped: a client must not override or duplicate the configured values (an
    /// API key, for example) that the portal reads.
    fn forward_request(
        &self,
        request: &AccessRequest,
        fields: &[(String, String)],
        extra_query: &[(String, String)],
    ) -> reqwest::RequestBuilder {
        let configured: std::collections::HashSet<String> = extra_query
            .iter()
            .map(|(k, _)| k.clone())
            .chain(self.url.query_pairs().map(|(k, _)| k.into_owned()))
            .collect();
        let mut pairs: Vec<(String, String)> = extra_query.to_vec();
        for (k, v) in &request.query {
            let name = percent_decode(k);
            if !configured.contains(&name) {
                pairs.push((name, percent_decode(v)));
            }
        }
        let field = |name: &str| {
            fields
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        if !request.protocol.has_query()
            && !field("token").is_empty()
            && !configured.contains("token")
        {
            // SRT callers have no query: the stream id's session field is the token.
            pairs.push(("token".into(), field("token")));
        }
        let mut url = self.url.clone();
        let extra = form_encode(&pairs);
        if !extra.is_empty() {
            let query = match url.query() {
                Some(q) if !q.is_empty() => format!("{q}&{extra}"),
                _ => extra,
            };
            url.set_query(Some(&query));
        }
        let path = request
            .path
            .clone()
            .unwrap_or_else(|| format!("/play/{}", request.stream));
        let mut builder = self.client.get(url);
        for (name, value) in [
            ("X-Session-ID", field("session_id")),
            ("X-Channel-ID", field("stream")),
            ("X-Real-IP", field("ip")),
            ("X-Real-Path", path),
            ("X-Real-UA", field("ua")),
            ("X-Real-Host", request.host.clone().unwrap_or_default()),
            ("X-Gammity-Protocol", field("protocol")),
            ("X-Gammity-Packages", field("packages")),
            ("X-Gammity-Country", field("country")),
        ] {
            let clean: String = value
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_REASON)
                .collect();
            if let Ok(v) = HeaderValue::from_str(&clean) {
                builder = builder.header(name, v);
            }
        }
        builder
    }

    fn standard_request(&self, fields: &[(String, String)]) -> reqwest::RequestBuilder {
        match self.method {
            AuthMethod::Get => {
                let mut url = self.url.clone();
                let extra = form_encode(fields);
                let query = match url.query() {
                    Some(q) if !q.is_empty() => format!("{q}&{extra}"),
                    _ => extra,
                };
                url.set_query(Some(&query));
                self.client.get(url)
            }
            AuthMethod::Post => {
                let post = self.client.post(self.url.clone());
                match self.format {
                    AuthFormat::Form => post
                        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(form_encode(fields)),
                    AuthFormat::Json => {
                        let map: serde_json::Map<String, serde_json::Value> = fields
                            .iter()
                            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                            .collect();
                        post.header(CONTENT_TYPE, "application/json")
                            .body(serde_json::Value::Object(map).to_string())
                    }
                }
            }
        }
    }

    async fn finish(&self, builder: reqwest::RequestBuilder) -> Result<Decision, AskError> {
        let mut response = builder.send().await.map_err(transport)?;
        let status = response.status().as_u16();
        let deny = match status {
            200 => None,
            401 => Some(DenyKind::Unauthorized),
            403 => Some(DenyKind::Forbidden),
            other => return Err(AskError::Status(other)),
        };
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if body.len() + chunk.len() > MAX_BODY {
                break;
            }
            body.extend_from_slice(&chunk);
        }
        let mut answer: Answer = parse_answer(&body);
        if answer.user.is_none()
            && let Some(name) = response
                .headers()
                .get("x-session-name")
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
        {
            answer.user = Some(name.to_owned());
        }
        let allow = answer.allow.unwrap_or(deny.is_none());
        let reason = answer.reason.as_deref().map(clean_text);
        let mut decision = if allow {
            Decision::allow(answer.user.as_deref().map(clean_user))
        } else {
            let reason = reason
                .clone()
                .unwrap_or_else(|| "refused by the access backend".to_owned());
            match deny.unwrap_or(DenyKind::Forbidden) {
                DenyKind::Unauthorized => Decision::unauthorized(reason),
                DenyKind::Forbidden => Decision::forbidden(reason),
            }
        };
        if allow {
            decision.reason = reason;
            if let Some(s) = answer.max_duration_s.filter(|s| *s > 0) {
                decision.max_duration = Some(Duration::from_secs(s));
            }
        }
        Ok(decision)
    }
}

/// The HTTP backend definition a middleware backend is built on: `GET`, the default check
/// path when `url` has none.
fn middleware_http_config(
    m: &MiddlewareAuthBackend,
    default_path: &str,
) -> Result<HttpAuthBackend, String> {
    let mut url = reqwest::Url::parse(&m.url).map_err(|_| "invalid url".to_owned())?;
    if url.path().is_empty() || url.path() == "/" {
        url.set_path(default_path);
    }
    Ok(HttpAuthBackend {
        id: m.id.clone(),
        url: url.into(),
        method: AuthMethod::Get,
        format: AuthFormat::Form,
        timeout_ms: m.timeout_ms,
        cache_s: m.cache_s,
        deny_cache_s: m.deny_cache_s,
        on_error: m.on_error,
        headers: m.headers.clone(),
        recheck_s: m.recheck_s,
        max_concurrency: m.max_concurrency,
    })
}

fn resolve_query(m: &MiddlewareAuthBackend) -> Result<Vec<(String, String)>, String> {
    m.query
        .iter()
        .map(|(k, v)| {
            v.resolve()
                .map(|v| (k.clone(), v.into_owned()))
                .map_err(|e| format!("query `{k}`: {e}"))
        })
        .collect()
}

fn transport(e: reqwest::Error) -> AskError {
    if e.is_timeout() {
        AskError::Timeout
    } else {
        // Without the URL: it may carry a key.
        AskError::Transport(e.without_url().to_string())
    }
}

/// The JSON answer, if the body is one (anything else counts as no body).
fn parse_answer(body: &[u8]) -> Answer {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).unwrap_or_default()
    } else {
        Answer::default()
    }
}

/// A reason from a backend, safe to show to a client and to log: printable, bounded.
fn clean_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_REASON)
        .collect()
}

fn clean_user(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_USER)
        .collect()
}

/// The fields sent to an HTTP backend, in a fixed order, for a stream in no package. See
/// `docs/auth-backend.md`.
#[must_use]
pub fn request_fields(r: &AccessRequest) -> Vec<(String, String)> {
    request_fields_with(r, &[])
}

/// [`request_fields`] with the packages of the requested stream (`packages`, comma separated).
#[must_use]
pub fn request_fields_with(r: &AccessRequest, packages: &[String]) -> Vec<(String, String)> {
    let mut f: Vec<(String, String)> = vec![
        ("stream".into(), r.stream.as_str().to_owned()),
        ("output".into(), r.output.as_str().to_owned()),
        ("protocol".into(), r.protocol.as_str().to_owned()),
        (
            "ip".into(),
            r.ip.map(|ip| ip.to_string()).unwrap_or_default(),
        ),
        ("country".into(), r.country.clone().unwrap_or_default()),
        ("ua".into(), r.user_agent.clone().unwrap_or_default()),
        (
            "token".into(),
            r.token
                .as_deref()
                .map(|t| {
                    if r.protocol.has_query() {
                        percent_decode(t)
                    } else {
                        t.to_owned()
                    }
                })
                .unwrap_or_default(),
        ),
        ("user".into(), r.user.clone().unwrap_or_default()),
        (
            "session_id".into(),
            r.session_id.map(|id| id.to_string()).unwrap_or_default(),
        ),
        ("recheck".into(), if r.recheck { "1" } else { "0" }.into()),
        ("packages".into(), packages.join(",")),
    ];
    for (k, v) in &r.query {
        f.push((format!("q_{}", percent_decode(k)), percent_decode(v)));
    }
    if let Some(sid) = &r.srt_streamid {
        f.push(("streamid".into(), sid.clone()));
        for (k, v) in r.srt_fields() {
            f.push((format!("srt_{k}"), v));
        }
    }
    f
}

/// Cache key: every field except the volatile ones (`session_id`, `recheck`).
fn cache_key(fields: &[(String, String)]) -> String {
    let mut key = String::new();
    for (k, v) in fields {
        if k == "session_id" || k == "recheck" {
            continue;
        }
        // Lengths make the encoding unambiguous.
        key.push_str(&format!("{}:{k}{}:{v};", k.len(), v.len()));
    }
    key
}

/// `application/x-www-form-urlencoded` encoding.
fn form_encode(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        encode_component(k, &mut out);
        out.push('=');
        encode_component(v, &mut out);
    }
    out
}

fn encode_component(s: &str, out: &mut String) {
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

/// Decodes `%XX` and `+` (query string rules); invalid escapes stay as they are.
pub(super) fn percent_decode(s: &str) -> String {
    fn hex_val(b: u8) -> Option<u8> {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let hi = bytes.get(i + 1).copied().and_then(hex_val);
                let lo = bytes.get(i + 2).copied().and_then(hex_val);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push(hi << 4 | lo);
                    i += 3;
                    continue;
                }
                out.push(b);
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A bounded cache with approximate LRU eviction: two generations of at most half the
/// capacity each. A hit in the old generation moves the entry to the current one; when the
/// current generation is full it becomes the old one and the previous old one is dropped,
/// so entries not used during a whole generation are evicted. O(1) per operation.
struct Cache {
    half: usize,
    current: HashMap<String, (Decision, Instant)>,
    old: HashMap<String, (Decision, Instant)>,
}

impl Cache {
    fn new(capacity: usize) -> Self {
        Self {
            half: (capacity / 2).max(1),
            current: HashMap::new(),
            old: HashMap::new(),
        }
    }

    fn get(&mut self, key: &str, now: Instant) -> Option<Decision> {
        if let Some((decision, expires)) = self.current.get(key) {
            if *expires > now {
                return Some(decision.clone());
            }
            self.current.remove(key);
            return None;
        }
        let (decision, expires) = self.old.remove(key)?;
        if expires <= now {
            return None;
        }
        self.insert(key.to_owned(), decision.clone(), expires);
        Some(decision)
    }

    fn insert(&mut self, key: String, decision: Decision, expires: Instant) {
        if self.current.len() >= self.half && !self.current.contains_key(&key) {
            self.old = std::mem::take(&mut self.current);
        }
        self.old.remove(&key);
        self.current.insert(key, (decision, expires));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.current.len() + self.old.len()
    }
}

// ---------------------------------------------------------------------------------------
// Static backend

struct StaticBackend {
    packages: HashMap<String, Vec<String>>,
    tokens: Vec<StaticEntry>,
    users: Vec<StaticEntry>,
}

/// A token or user with its secret resolved.
struct StaticEntry {
    /// User name (for tokens: the optional `user`).
    name: Option<String>,
    /// Token value or password.
    secret: Option<String>,
    streams: Vec<String>,
    packages: Vec<String>,
    expires: Option<u64>,
}

impl StaticBackend {
    fn new(cfg: &StaticAuthBackend) -> Result<Self, String> {
        let mut tokens = Vec::new();
        for (i, t) in cfg.tokens.iter().enumerate() {
            let secret = t
                .token
                .resolve()
                .map_err(|e| format!("tokens[{i}].token: {e}"))?;
            tokens.push(StaticEntry {
                name: t.user.clone(),
                secret: Some(secret.into_owned()).filter(|s| !s.is_empty()),
                streams: t.streams.clone(),
                packages: t.packages.clone(),
                expires: t.expires,
            });
        }
        let mut users = Vec::new();
        for (i, u) in cfg.users.iter().enumerate() {
            let secret = match &u.password {
                Some(p) => Some(
                    p.resolve()
                        .map_err(|e| format!("users[{i}].password: {e}"))?
                        .into_owned(),
                )
                .filter(|s| !s.is_empty()),
                None => None,
            };
            users.push(StaticEntry {
                name: Some(u.name.clone()),
                secret,
                streams: u.streams.clone(),
                packages: u.packages.clone(),
                expires: u.expires,
            });
        }
        Ok(Self {
            packages: cfg
                .packages
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            tokens,
            users,
        })
    }

    fn decide(&self, r: &AccessRequest, now: u64, packages: &[String]) -> Decision {
        // A token: `?token=` (HTTP and RTMP) or `s=` in the SRT stream id (all in `r.token`).
        let token = r.token.as_deref().filter(|t| !t.is_empty()).map(|t| {
            if r.protocol.has_query() {
                percent_decode(t)
            } else {
                t.to_owned()
            }
        });
        if let Some(token) = &token
            && let Some(entry) = self.tokens.iter().find(|e| {
                e.secret
                    .as_deref()
                    .is_some_and(|s| ct_eq(s.as_bytes(), token.as_bytes()))
            })
        {
            return self.grant(entry, r, now, "token", packages);
        }

        // A gammity user known to the transport (dashboard session or API token).
        if let Some(user) = &r.user
            && let Some(entry) = self.users.iter().find(|e| e.name.as_ref() == Some(user))
        {
            return self.grant(entry, r, now, "user", packages);
        }

        // Name and password: `?user=&password=` (HTTP, and the stream key of an RTMP
        // publisher) or `u=` and `s=` (SRT).
        let (name, password) = if r.protocol.has_query() {
            (
                r.query_param("user").map(percent_decode),
                r.query_param("password").map(percent_decode),
            )
        } else {
            let fields = r.srt_fields();
            let get = |key: &str| {
                fields
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.clone())
            };
            (get("u"), get("s"))
        };
        if let (Some(name), Some(password)) = (name, password) {
            let entry = self.users.iter().find(|e| e.name.as_deref() == Some(&name));
            let ok = entry.is_some_and(|e| {
                e.secret
                    .as_deref()
                    .is_some_and(|s| ct_eq(s.as_bytes(), password.as_bytes()))
            });
            return match entry {
                Some(entry) if ok => self.grant(entry, r, now, "user", packages),
                _ => Decision::unauthorized("invalid credentials"),
            };
        }
        if token.is_some() {
            return Decision::unauthorized("invalid token");
        }
        Decision::unauthorized("credentials required")
    }

    fn grant(
        &self,
        e: &StaticEntry,
        r: &AccessRequest,
        now: u64,
        what: &str,
        packages: &[String],
    ) -> Decision {
        if e.expires.is_some_and(|t| t <= now) {
            return Decision::unauthorized(format!("{what} expired"));
        }
        let stream = r.stream.as_str();
        let all = e.streams.is_empty() && e.packages.is_empty();
        let listed = e.streams.iter().any(|s| s == stream)
            // The stream is in a package the entry lists.
            || e.packages.iter().any(|p| packages.contains(p))
            || e.packages.iter().any(|p| {
                self.packages
                    .get(p)
                    .is_some_and(|streams| streams.iter().any(|s| s == stream))
            });
        if !all && !listed {
            return Decision::forbidden("stream not allowed");
        }
        Decision::allow(e.name.clone().or_else(|| r.user.clone()))
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::body::Bytes;
    use axum::http::{HeaderMap as AxHeaders, Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use gammity_core::access::AccessProtocol;
    use gammity_core::{OutputId, StreamId};

    use super::*;

    /// What the test backend saw of one request.
    #[derive(Debug, Clone)]
    struct Seen {
        method: Method,
        fields: Vec<(String, String)>,
        content_type: Option<String>,
        header_key: Option<String>,
    }

    /// How the test backend answers.
    #[derive(Debug, Clone)]
    enum Mode {
        /// 200 for token "good", else 403.
        Tokens,
        Status(u16, &'static str),
        Sleep(Duration),
    }

    #[derive(Clone)]
    struct Server {
        seen: Arc<Mutex<Vec<Seen>>>,
        mode: Arc<Mutex<Mode>>,
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
    }

    fn parse_form(s: &str) -> Vec<(String, String)> {
        s.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (percent_decode(k), percent_decode(v))
            })
            .collect()
    }

    async fn handle(
        axum::extract::State(server): axum::extract::State<Server>,
        method: Method,
        uri: Uri,
        headers: AxHeaders,
        body: Bytes,
    ) -> Response {
        let now = server.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        server.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let content_type = headers
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned());
        let fields = if method == Method::GET {
            parse_form(uri.query().unwrap_or(""))
        } else if content_type.as_deref() == Some("application/json") {
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            v.as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect()
        } else {
            parse_form(std::str::from_utf8(&body).unwrap())
        };
        let token = fields
            .iter()
            .find(|(k, _)| k == "token")
            .map(|(_, v)| v.clone());
        server.seen.lock().unwrap().push(Seen {
            method,
            fields,
            content_type,
            header_key: headers.get("x-key").map(|v| v.to_str().unwrap().to_owned()),
        });
        let mode = server.mode.lock().unwrap().clone();
        let response = match mode {
            Mode::Tokens => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if token.as_deref() == Some("good") {
                    (StatusCode::OK, "").into_response()
                } else {
                    (StatusCode::FORBIDDEN, r#"{"reason":"no such token"}"#).into_response()
                }
            }
            Mode::Status(code, body) => (StatusCode::from_u16(code).unwrap(), body).into_response(),
            Mode::Sleep(d) => {
                tokio::time::sleep(d).await;
                (StatusCode::OK, "").into_response()
            }
        };
        server.in_flight.fetch_sub(1, Ordering::SeqCst);
        response
    }

    async fn server(mode: Mode) -> (Server, String) {
        let server = Server {
            seen: Arc::default(),
            mode: Arc::new(Mutex::new(mode)),
            in_flight: Arc::default(),
            max_in_flight: Arc::default(),
        };
        let app = axum::Router::new()
            .fallback(handle)
            .with_state(server.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (server, format!("http://{addr}/auth.php?site=1"))
    }

    fn http_backend(url: &str, extra: serde_json::Value) -> Backend {
        let mut v = serde_json::json!({ "type": "http", "id": "php", "url": url });
        for (k, val) in extra.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        Backend::build(&serde_json::from_value(v).unwrap())
    }

    fn request(protocol: AccessProtocol) -> AccessRequest {
        let mut r = AccessRequest::new(StreamId::new("news"), OutputId::new("out"), protocol);
        r.ip = Some("192.0.2.7".parse().unwrap());
        r
    }

    fn with_token(mut r: AccessRequest, token: &str) -> AccessRequest {
        r.query = vec![
            ("token".into(), token.into()),
            ("x%20y".into(), "a+b%21".into()),
        ];
        r.token = Some(token.into());
        r.user_agent = Some("VLC/3.0".into());
        r
    }

    fn field<'a>(seen: &'a Seen, key: &str) -> Option<&'a str> {
        seen.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[tokio::test]
    async fn get_sends_the_documented_fields() {
        let (srv, url) = server(Mode::Tokens).await;
        let b = http_backend(&url, serde_json::json!({ "cache_s": 0 }));
        let d = b
            .decide(&with_token(request(AccessProtocol::HttpTs), "good"), &[])
            .await;
        assert!(d.allow, "{d:?}");
        let mut r = with_token(request(AccessProtocol::Hls), "bad");
        r.session_id = Some(42);
        let d = b.decide(&r, &[]).await;
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Forbidden);
        assert_eq!(d.reason.as_deref(), Some("no such token"));

        let seen = srv.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        let s = &seen[0];
        assert_eq!(s.method, Method::GET);
        // The URL's own query parameters stay.
        assert_eq!(field(s, "site"), Some("1"));
        assert_eq!(field(s, "stream"), Some("news"));
        assert_eq!(field(s, "output"), Some("out"));
        assert_eq!(field(s, "protocol"), Some("http_ts"));
        assert_eq!(field(s, "ip"), Some("192.0.2.7"));
        // No country without a GeoIP database; the field is still there.
        assert_eq!(field(s, "country"), Some(""));
        assert_eq!(field(s, "ua"), Some("VLC/3.0"));
        assert_eq!(field(s, "token"), Some("good"));
        assert_eq!(field(s, "q_token"), Some("good"));
        assert_eq!(field(s, "q_x y"), Some("a b!"));
        assert_eq!(field(s, "session_id"), Some(""));
        assert_eq!(field(s, "user"), Some(""));
        assert_eq!(field(s, "recheck"), Some("0"));
        assert_eq!(field(s, "streamid"), None);
        assert_eq!(field(&seen[1], "protocol"), Some("hls"));
        assert_eq!(field(&seen[1], "session_id"), Some("42"));
    }

    #[tokio::test]
    async fn srt_fields_and_post_formats() {
        let (srv, url) = server(Mode::Status(200, "")).await;
        for (format, content_type) in [
            ("form", "application/x-www-form-urlencoded"),
            ("json", "application/json"),
        ] {
            let b = http_backend(
                &url,
                serde_json::json!({ "method": "POST", "format": format, "cache_s": 0,
                    "headers": { "X-Key": "header-value" } }),
            );
            let r = request(AccessProtocol::SrtPublish).with_srt_streamid(Some(
                "#!::r=live/news,u=ann,s=abc,t=stream,m=publish".into(),
            ));
            assert!(b.decide(&r, &[]).await.allow);
            let s = srv.seen.lock().unwrap().pop().unwrap();
            assert_eq!(s.method, Method::POST);
            assert_eq!(s.content_type.as_deref(), Some(content_type));
            assert_eq!(s.header_key.as_deref(), Some("header-value"));
            assert_eq!(field(&s, "protocol"), Some("srt_publish"));
            assert_eq!(
                field(&s, "streamid"),
                Some("#!::r=live/news,u=ann,s=abc,t=stream,m=publish")
            );
            assert_eq!(field(&s, "srt_r"), Some("live/news"));
            assert_eq!(field(&s, "srt_u"), Some("ann"));
            assert_eq!(field(&s, "srt_s"), Some("abc"));
            assert_eq!(field(&s, "srt_t"), Some("stream"));
            assert_eq!(field(&s, "srt_m"), Some("publish"));
            assert_eq!(field(&s, "token"), Some("abc"));
            assert_eq!(
                field(&s, "site"),
                None,
                "POST keeps the URL query out of the body"
            );
        }
    }

    #[tokio::test]
    async fn json_answers_override_the_status() {
        let (srv, url) = server(Mode::Status(
            200,
            r#"{"allow":true,"user":"ann","max_duration_s":60,"reason":"ok"}"#,
        ))
        .await;
        let b = http_backend(&url, serde_json::json!({ "cache_s": 0, "deny_cache_s": 0 }));
        let d = b.decide(&request(AccessProtocol::HttpTs), &[]).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        assert_eq!(d.max_duration, Some(Duration::from_secs(60)));

        *srv.mode.lock().unwrap() = Mode::Status(200, r#"{"allow":false,"reason":"suspended"}"#);
        let d = b.decide(&request(AccessProtocol::HttpTs), &[]).await;
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("suspended"));

        *srv.mode.lock().unwrap() = Mode::Status(401, "");
        let d = b.decide(&request(AccessProtocol::HttpTs), &[]).await;
        assert!(!d.allow);
        assert_eq!(d.deny, DenyKind::Unauthorized);
    }

    #[tokio::test]
    async fn answers_are_cached_except_for_rechecks() {
        let (srv, url) = server(Mode::Tokens).await;
        let b = http_backend(
            &url,
            serde_json::json!({ "cache_s": 60, "deny_cache_s": 60 }),
        );
        let good = with_token(request(AccessProtocol::HttpTs), "good");
        for session in 0..5 {
            let mut r = good.clone();
            // The session id is volatile and not part of the key.
            r.session_id = Some(session);
            assert!(b.decide(&r, &[]).await.allow);
        }
        assert_eq!(b.calls(), 1);
        let bad = with_token(request(AccessProtocol::HttpTs), "bad");
        assert!(!b.decide(&bad, &[]).await.allow);
        assert!(!b.decide(&bad, &[]).await.allow);
        assert_eq!(b.calls(), 2);
        // Another client address is another key.
        let mut elsewhere = good.clone();
        elsewhere.ip = Some("192.0.2.8".parse().unwrap());
        assert!(b.decide(&elsewhere, &[]).await.allow);
        assert_eq!(b.calls(), 3);
        // A re-check always asks (and refreshes the cache).
        let mut recheck = good.clone();
        recheck.recheck = true;
        recheck.session_id = Some(1);
        assert!(b.decide(&recheck, &[]).await.allow);
        assert_eq!(b.calls(), 4);
        let last = srv.seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(field(&last, "recheck"), Some("1"));

        // cache_s = 0: every connection asks.
        let b = http_backend(&url, serde_json::json!({ "cache_s": 0 }));
        assert!(b.decide(&good, &[]).await.allow);
        assert!(b.decide(&good, &[]).await.allow);
        assert_eq!(b.calls(), 2);
    }

    fn dead_port() -> u16 {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    }

    #[tokio::test]
    async fn failures_follow_on_error() {
        let dead = format!("http://127.0.0.1:{}/auth", dead_port());
        let r = request(AccessProtocol::Srt);
        let deny = http_backend(&dead, serde_json::json!({}));
        let d = deny.decide(&r, &[]).await;
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("access backend unavailable"));
        let allow = http_backend(&dead, serde_json::json!({ "on_error": "allow" }));
        assert!(allow.decide(&r, &[]).await.allow);
        // Errors are not cached.
        assert!(!deny.decide(&r, &[]).await.allow);
        assert_eq!(deny.calls(), 2);
        // An error during a re-check keeps the session.
        let mut recheck = r.clone();
        recheck.recheck = true;
        assert!(deny.decide(&recheck, &[]).await.allow);

        // Too slow, or an unexpected status.
        let (srv, url) = server(Mode::Sleep(Duration::from_secs(5))).await;
        let slow = http_backend(&url, serde_json::json!({ "timeout_ms": 200 }));
        let started = Instant::now();
        assert!(!slow.decide(&r, &[]).await.allow);
        assert!(started.elapsed() < Duration::from_secs(2));
        *srv.mode.lock().unwrap() = Mode::Status(500, "oops");
        assert!(!slow.decide(&r, &[]).await.allow);
        *srv.mode.lock().unwrap() = Mode::Status(302, "");
        assert!(!slow.decide(&r, &[]).await.allow);
        let open = http_backend(&url, serde_json::json!({ "on_error": "allow" }));
        assert!(open.decide(&r, &[]).await.allow);
    }

    #[tokio::test]
    async fn concurrency_is_limited() {
        let (srv, url) = server(Mode::Sleep(Duration::from_millis(100))).await;
        let b = Arc::new(http_backend(
            &url,
            serde_json::json!({ "max_concurrency": 2, "timeout_ms": 5000, "cache_s": 0 }),
        ));
        let mut tasks = Vec::new();
        for i in 0..8 {
            let b = Arc::clone(&b);
            tasks.push(tokio::spawn(async move {
                let mut r = request(AccessProtocol::HttpTs);
                r.token = Some(format!("t{i}"));
                b.decide(&r, &[]).await.allow
            }));
        }
        for t in tasks {
            assert!(t.await.unwrap());
        }
        assert_eq!(b.calls(), 8);
        assert_eq!(srv.max_in_flight.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn backend_set_keeps_unchanged_backends_across_reloads() {
        let config = |timeout: u32| -> Arc<Config> {
            Arc::new(
                gammity_config::parse_str(&format!(
                    r#"{{ "version": 1, "auth": {{ "backends": [
                        {{ "type": "http", "id": "a", "url": "http://127.0.0.1:9/a" }},
                        {{ "type": "http", "id": "b", "url": "http://127.0.0.1:9/b", "timeout_ms": {timeout} }}
                    ] }} }}"#
                ))
                .unwrap(),
            )
        };
        let set = BackendSet::default();
        let first = config(100);
        let a1 = set.get(&first, "a").unwrap();
        let b1 = set.get(&first, "b").unwrap();
        assert!(set.get(&first, "c").is_none());
        // A reload that only changes `b` keeps `a` (and its cache).
        let second = config(200);
        assert!(Arc::ptr_eq(&a1, &set.get(&second, "a").unwrap()));
        assert!(!Arc::ptr_eq(&b1, &set.get(&second, "b").unwrap()));
    }

    #[test]
    fn cache_is_bounded_and_keeps_recent_entries() {
        let mut cache = Cache::new(4);
        let later = Instant::now() + Duration::from_secs(60);
        let now = Instant::now();
        for i in 0..10 {
            cache.insert(format!("k{i}"), Decision::allow(None), later);
            // k0 is used all the time and survives.
            assert!(cache.get("k0", now).is_some(), "k0 evicted after k{i}");
            assert!(cache.len() <= 4);
        }
        assert!(cache.get("k1", now).is_none());
        assert!(cache.get("k9", now).is_some());
        // Expired entries are not served.
        cache.insert("old".into(), Decision::allow(None), now);
        assert!(cache.get("old", now).is_none());
    }

    fn static_backend(json: serde_json::Value) -> Backend {
        Backend::build(&serde_json::from_value(json).unwrap())
    }

    #[tokio::test]
    async fn static_backend_tokens_users_packages_and_expiry() {
        let b = static_backend(serde_json::json!({
            "type": "static", "id": "list",
            "packages": { "basic": ["news", "sport"] },
            "tokens": [
                { "token": "tok-all", "user": "box1" },
                { "token": "tok-basic", "packages": ["basic"] },
                { "token": "tok-movies", "streams": ["movies"] },
                { "token": "tok-old", "expires": 1000 }
            ],
            "users": [
                { "name": "ann", "password": "pw-ann", "streams": ["news"] },
                { "name": "olga" }
            ]
        }));
        let http = |token: Option<&str>| {
            let mut r = request(AccessProtocol::HttpTs);
            if let Some(t) = token {
                r = with_token(r, t);
            }
            r
        };
        let d = b.decide(&http(Some("tok-all")), &[]).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("box1"));
        assert!(b.decide(&http(Some("tok-basic")), &[]).await.allow);
        let d = b.decide(&http(Some("tok-movies")), &[]).await;
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("stream not allowed"));
        let d = b.decide(&http(Some("tok-old")), &[]).await;
        assert_eq!(d.reason.as_deref(), Some("token expired"));
        let d = b.decide(&http(Some("nope")), &[]).await;
        assert_eq!(d.deny, DenyKind::Unauthorized);
        let d = b.decide(&http(None), &[]).await;
        assert_eq!(d.reason.as_deref(), Some("credentials required"));

        // A gammity user of the same name (no password needed).
        let mut r = http(None);
        r.user = Some("olga".into());
        assert_eq!(b.decide(&r, &[]).await.user.as_deref(), Some("olga"));
        // Name and password in the query.
        let mut r = http(None);
        r.query = vec![
            ("user".into(), "ann".into()),
            ("password".into(), "pw-ann".into()),
        ];
        assert!(b.decide(&r, &[]).await.allow);
        r.query[1].1 = "wrong".into();
        assert_eq!(
            b.decide(&r, &[]).await.reason.as_deref(),
            Some("invalid credentials")
        );
        // A user without a password cannot log in with one.
        r.query = vec![
            ("user".into(), "olga".into()),
            ("password".into(), "x".into()),
        ];
        assert!(!b.decide(&r, &[]).await.allow);

        // SRT: `s=` is the token, `u=` + `s=` name and password.
        let srt = |sid: &str| request(AccessProtocol::Srt).with_srt_streamid(Some(sid.into()));
        assert!(b.decide(&srt("#!::s=tok-basic"), &[]).await.allow);
        let d = b.decide(&srt("#!::u=ann,s=pw-ann"), &[]).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        assert!(!b.decide(&srt("#!::u=ann,s=bad"), &[]).await.allow);
        assert!(
            !b.decide(&srt("tok-all"), &[]).await.allow,
            "plain stream ids carry no token"
        );
        // RTMP publishers: `token`, `user` and `password` of the stream key's query.
        let rtmp = |query: &[(&str, &str)]| {
            let mut r = request(AccessProtocol::RtmpPublish);
            r.query = query
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            r.token = r.query_param("token").map(str::to_owned);
            r
        };
        assert!(b.decide(&rtmp(&[("token", "tok-basic")]), &[]).await.allow);
        let d = b
            .decide(&rtmp(&[("user", "ann"), ("password", "pw-ann")]), &[])
            .await;
        assert_eq!(d.user.as_deref(), Some("ann"));
        assert!(
            !b.decide(&rtmp(&[("user", "ann"), ("password", "bad")]), &[])
                .await
                .allow
        );
    }

    #[tokio::test]
    async fn unusable_definitions_fail_closed_or_follow_on_error() {
        let r = request(AccessProtocol::HttpTs);
        let b = static_backend(serde_json::json!({
            "type": "static", "id": "s", "tokens": [{ "token": "${env:GAMMITY_TEST_NEVER_SET_1}" }]
        }));
        assert!(!b.decide(&r, &[]).await.allow);
        let b = http_backend(
            "http://127.0.0.1:9/",
            serde_json::json!({ "on_error": "allow",
                "headers": { "X-Key": "${env:GAMMITY_TEST_NEVER_SET_2}" } }),
        );
        assert!(b.decide(&r, &[]).await.allow);
    }
}
