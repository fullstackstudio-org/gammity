//! Access backends (`auth.backends[]`): decide about play clients and SRT publishers
//! outside the built-in policy. See `docs/auth-backend.md` for the operator view.
//!
//! - `http`: asks an HTTP endpoint (for example a PHP script). The answer is the status:
//!   200 admits, any 4xx refuses (the client gets 401, 403, 404 or 429 as sent, every other
//!   4xx is a 403), anything else (5xx, redirects, a transport error, no answer within
//!   `timeout_ms`) follows `on_error`. An optional JSON body
//!   `{ "allow", "user", "max_duration_s", "reason" }` refines a 200 (`allow: false` refuses)
//!   and supplies the user, the session limit and the reason. Answers are cached (`cache_s`
//!   for admissions, `deny_cache_s` for refusals) under the request fields that matter (not
//!   the session id); errors are never cached. At most `max_concurrency` requests per backend
//!   are in flight; a client that cannot get a slot within `timeout_ms` follows `on_error` too.
//! - `static`: tokens and users with an optional stream list and expiry.
//!
//! Every answer comes with a [`Detail`] (which backend, which HTTP status, cached or fresh)
//! that the policy decider logs when the client is refused.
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
    AuthBackend, AuthFormat, AuthMethod, AuthOnError, Config, HttpAuthBackend, StaticAuthBackend,
};
use gammity_core::access::{AccessRequest, Decision, DenyKind};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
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
    Signed(super::signed::SignedBackend),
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
            AuthBackend::Signed(s) => match super::signed::SignedBackend::new(s) {
                Ok(b) => Kind::Signed(b),
                Err(reason) => Kind::Broken {
                    reason,
                    on_error: AuthOnError::Deny,
                },
            },
        };
        if let Kind::Broken { reason, on_error } = &kind {
            tracing::warn!(backend = def.id(), on_error = ?on_error, "access backend unusable: {reason}");
        }
        Self {
            def: def.clone(),
            kind,
        }
    }

    /// The backend id.
    #[must_use]
    pub fn id(&self) -> &str {
        self.def.id()
    }

    /// Re-check interval of sessions admitted by this backend.
    #[must_use]
    pub fn recheck(&self) -> Option<Duration> {
        let s = self.def.recheck_s();
        (s > 0).then(|| Duration::from_secs(u64::from(s)))
    }

    /// The backend's decision about `request`.
    pub async fn decide(&self, request: &AccessRequest) -> Decision {
        self.decide_detailed(request).await.0
    }

    /// [`Backend::decide`] with the details of how the answer came about (for the refusal
    /// log).
    pub async fn decide_detailed(&self, request: &AccessRequest) -> (Decision, Detail) {
        self.decide_with(request, None).await
    }

    /// [`Backend::decide_detailed`] with the live sessions, which a `signed` backend needs
    /// for its per-viewer limit and for HLS/DASH clients continuing their session.
    pub async fn decide_with(
        &self,
        request: &AccessRequest,
        sessions: Option<&gammity_core::SessionRegistry>,
    ) -> (Decision, Detail) {
        match &self.kind {
            Kind::Signed(s) => (
                s.decide(request, now_unix(), sessions),
                Detail::new("signed", self.def.id()),
            ),
            Kind::Http(h) => h.decide(request).await,
            Kind::Static(s) => (
                s.decide(request, now_unix()),
                Detail::new("static", self.def.id()),
            ),
            Kind::Broken { on_error, .. } => {
                let mut detail = Detail::new("broken", self.def.id());
                detail.status = Some("error".to_owned());
                if request.recheck {
                    // Keep running sessions, as for any backend error during a re-check.
                    return (Decision::allow(request.user.clone()), detail);
                }
                detail.on_error = true;
                (
                    on_error_decision(*on_error, request, "access backend not usable"),
                    detail,
                )
            }
        }
    }

    /// The built `signed` backend, if this is one and it is usable.
    #[must_use]
    pub fn signed(&self) -> Option<&super::signed::SignedBackend> {
        match &self.kind {
            Kind::Signed(s) => Some(s),
            _ => None,
        }
    }

    /// Why the backend cannot be used, if it cannot.
    #[must_use]
    pub fn broken(&self) -> Option<&str> {
        match &self.kind {
            Kind::Broken { reason, .. } => Some(reason),
            _ => None,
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

/// How a backend came to its answer, for the refusal log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    /// `http`, `static` or `broken`.
    pub kind: &'static str,
    /// The backend id.
    pub backend: String,
    /// What the backend said: the HTTP status (`200`, `403`, `500`, ...), `timeout` or
    /// `error` for an HTTP backend; `None` for a static backend.
    pub status: Option<String>,
    /// Whether the answer came from the cache.
    pub cached: bool,
    /// Whether `on_error` decided because the backend could not be asked.
    pub on_error: bool,
}

impl Detail {
    pub(crate) fn new(kind: &'static str, backend: &str) -> Self {
        Self {
            kind,
            backend: backend.to_owned(),
            status: None,
            cached: false,
            on_error: false,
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
    /// Signs the requests (`secret`): the hook contract's `X-Gammity-Signature`.
    key: Option<ring::hmac::Key>,
    slots: Semaphore,
    cache: Mutex<Cache>,
    calls: std::sync::atomic::AtomicU64,
}

/// The optional JSON answer of an HTTP backend.
#[derive(Debug, Default)]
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
    /// A status that is neither 200 nor 4xx.
    Status(u16),
    /// A 200 whose JSON body cannot be trusted (it is cut off, does not parse or has a wrong
    /// `allow`): the client is not admitted on a guess.
    Body(&'static str),
}

impl AskError {
    /// What the refusal log says: `timeout`, `error` or the unexpected status.
    fn label(&self) -> String {
        match self {
            Self::Timeout => "timeout".to_owned(),
            Self::Transport(_) | Self::Body(_) => "error".to_owned(),
            Self::Status(s) => s.to_string(),
        }
    }
}

impl fmt::Display for AskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("no answer in time"),
            Self::Transport(e) => write!(f, "request failed: {e}"),
            Self::Status(s) => write!(f, "unexpected HTTP status {s}"),
            Self::Body(why) => write!(f, "unusable answer body: {why}"),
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
        let key = match &cfg.secret {
            Some(secret) => {
                let raw = secret.resolve().map_err(|e| format!("secret: {e}"))?;
                Some(crate::hooks::sign::key(raw.as_bytes()))
            }
            None => None,
        };
        let timeout = Duration::from_millis(u64::from(cfg.timeout_ms.max(1)));
        install_crypto_provider();
        let client = reqwest::Client::builder()
            .user_agent(gammity_core::USER_AGENT)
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
            key,
            slots: Semaphore::new(cfg.max_concurrency.clamp(1, 1024) as usize),
            cache: Mutex::new(Cache::new(CACHE_CAPACITY)),
            calls: std::sync::atomic::AtomicU64::new(0),
        })
    }

    async fn decide(&self, request: &AccessRequest) -> (Decision, Detail) {
        let fields = request_fields(request);
        let key = cache_key(&fields);
        let mut detail = Detail::new("http", &self.id);
        if !request.recheck
            && let Some((decision, status)) = self.cache_get(&key)
        {
            detail.status = Some(status.to_string());
            detail.cached = true;
            return (decision, detail);
        }
        let asked = tokio::time::timeout(self.timeout, async {
            let _slot = self.slots.acquire().await.map_err(|_| AskError::Timeout)?;
            self.ask(&fields, request.protocol.is_publish()).await
        })
        .await
        .unwrap_or(Err(AskError::Timeout));
        match asked {
            Ok((decision, status)) => {
                let ttl = if decision.allow {
                    self.allow_ttl
                } else {
                    self.deny_ttl
                };
                if !ttl.is_zero() {
                    self.cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(key, (decision.clone(), status), Instant::now() + ttl);
                }
                tracing::debug!(
                    backend = %self.id,
                    stream = %request.stream,
                    protocol = %request.protocol,
                    client = ?request.ip,
                    allow = decision.allow,
                    "access backend answered"
                );
                detail.status = Some(status.to_string());
                (decision, detail)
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
                detail.status = Some(e.label());
                if request.recheck {
                    // Only an explicit refusal revokes a running session.
                    (Decision::allow(request.user.clone()), detail)
                } else {
                    detail.on_error = true;
                    (
                        on_error_decision(self.on_error, request, "access backend unavailable"),
                        detail,
                    )
                }
            }
        }
    }

    fn cache_get(&self, key: &str) -> Option<(Decision, u16)> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key, Instant::now())
    }

    async fn ask(
        &self,
        fields: &[(String, String)],
        publish: bool,
    ) -> Result<(Decision, u16), AskError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.finish(self.standard_request(fields, publish)).await
    }

    /// The request with the hook headers (`play.authorize` or `publish.authorize`, a new
    /// delivery id) and, with a `secret`, the signature over the body (`POST`) or the query
    /// string as sent (`GET`).
    fn standard_request(
        &self,
        fields: &[(String, String)],
        publish: bool,
    ) -> reqwest::RequestBuilder {
        let point = if publish {
            "publish.authorize"
        } else {
            "play.authorize"
        };
        let delivery = crate::hooks::sign::delivery_id();
        let (builder, signed) = match self.method {
            AuthMethod::Get => {
                let mut url = self.url.clone();
                let extra = form_encode(fields);
                let query = match url.query() {
                    Some(q) if !q.is_empty() => format!("{q}&{extra}"),
                    _ => extra,
                };
                url.set_query(Some(&query));
                let signed = url.query().unwrap_or_default().to_owned();
                (self.client.get(url), signed)
            }
            AuthMethod::Post => {
                let post = self.client.post(self.url.clone());
                let (content_type, body) = match self.format {
                    AuthFormat::Form => ("application/x-www-form-urlencoded", form_encode(fields)),
                    AuthFormat::Json => {
                        let map: serde_json::Map<String, serde_json::Value> = fields
                            .iter()
                            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                            .collect();
                        (
                            "application/json",
                            serde_json::Value::Object(map).to_string(),
                        )
                    }
                };
                let builder = post.header(CONTENT_TYPE, content_type);
                (builder.body(body.clone()), body)
            }
        };
        crate::hooks::sign::add_hook_headers(
            builder,
            point,
            &delivery,
            self.key.as_ref(),
            signed.as_bytes(),
        )
    }

    /// Sends the request and reads the answer: 200 admits, a 4xx refuses, anything else is an
    /// error (`on_error`). Returns the decision with the HTTP status it came from.
    async fn finish(&self, builder: reqwest::RequestBuilder) -> Result<(Decision, u16), AskError> {
        let mut response = builder.send().await.map_err(transport)?;
        let status = response.status().as_u16();
        let refusal = match status {
            200 => None,
            400..=499 => Some(DenyKind::from_backend_status(status)),
            other => return Err(AskError::Status(other)),
        };
        let mut body = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if body.len() + chunk.len() > MAX_BODY {
                truncated = true;
                break;
            }
            body.extend_from_slice(&chunk);
        }
        // On a 4xx the client is refused whatever the body is; on a 200 a body that looks like
        // JSON but cannot be read must not admit anybody (it could be a refusal that was cut
        // off or a script that crashed halfway).
        let mut answer = match parse_answer(&body, truncated) {
            Ok(answer) => answer,
            Err(_) if refusal.is_some() => Answer::default(),
            Err(why) => return Err(AskError::Body(why)),
        };
        if answer.user.is_none()
            && let Some(name) = response
                .headers()
                .get("x-session-name")
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
        {
            answer.user = Some(name.to_owned());
        }
        // A 4xx always refuses; a 200 refuses when the body says `allow: false`.
        let allow = refusal.is_none() && answer.allow.unwrap_or(true);
        let reason = answer.reason.as_deref().map(clean_text);
        let mut decision = if allow {
            Decision::allow(answer.user.as_deref().map(clean_user))
        } else {
            let reason = reason
                .clone()
                .unwrap_or_else(|| "refused by the access backend".to_owned());
            Decision::refused(refusal.unwrap_or(DenyKind::Forbidden), reason)
        };
        if allow {
            decision.reason = reason;
            if let Some(s) = answer.max_duration_s.filter(|s| *s > 0) {
                decision.max_duration = Some(Duration::from_secs(s));
            }
        }
        Ok((decision, status))
    }
}

fn transport(e: reqwest::Error) -> AskError {
    if e.is_timeout() {
        AskError::Timeout
    } else {
        // Without the URL: it may carry a key.
        AskError::Transport(e.without_url().to_string())
    }
}

/// The JSON answer, if the body is one: no body, or a body that does not start with `{`,
/// counts as no answer fields. An object that is cut off, does not parse or has an `allow`
/// that is not a boolean (`true`/`false`, `1`/`0` or the strings `"true"`/`"false"`/`"1"`/`"0"`)
/// is an error.
fn parse_answer(body: &[u8], truncated: bool) -> Result<Answer, &'static str> {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start();
    if !trimmed.starts_with('{') {
        return Ok(Answer::default());
    }
    if truncated {
        return Err("the body is larger than 64 KiB");
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|_| "the body is not valid JSON")?;
    let allow = match value.get("allow") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Bool(b)) => Some(*b),
        Some(serde_json::Value::Number(n)) => match n.as_u64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => return Err("`allow` must be a boolean"),
        },
        Some(serde_json::Value::String(t)) => match t.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => return Err("`allow` must be a boolean"),
        },
        Some(_) => return Err("`allow` must be a boolean"),
    };
    Ok(Answer {
        allow,
        user: value
            .get("user")
            .and_then(|v| v.as_str())
            .map(str::to_owned),
        max_duration_s: value
            .get("max_duration_s")
            .and_then(serde_json::Value::as_u64),
        reason: value
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::to_owned),
    })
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

/// The fields sent to an HTTP backend, in a fixed order. See `docs/auth-backend.md`.
#[must_use]
pub fn request_fields(r: &AccessRequest) -> Vec<(String, String)> {
    let mut f: Vec<(String, String)> = vec![
        ("stream".into(), r.stream.as_str().to_owned()),
        ("output".into(), r.output.as_str().to_owned()),
        ("protocol".into(), r.protocol.as_str().to_owned()),
        (
            "ip".into(),
            r.ip.map(|ip| ip.to_string()).unwrap_or_default(),
        ),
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
pub(crate) fn percent_decode(s: &str) -> String {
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

/// A cached answer: the decision and the HTTP status it came from.
type Hit = (Decision, u16);

/// A bounded cache with approximate LRU eviction: two generations of at most half the
/// capacity each. A hit in the old generation moves the entry to the current one; when the
/// current generation is full it becomes the old one and the previous old one is dropped,
/// so entries not used during a whole generation are evicted. O(1) per operation.
struct Cache {
    half: usize,
    current: HashMap<String, (Hit, Instant)>,
    old: HashMap<String, (Hit, Instant)>,
}

impl Cache {
    fn new(capacity: usize) -> Self {
        Self {
            half: (capacity / 2).max(1),
            current: HashMap::new(),
            old: HashMap::new(),
        }
    }

    fn get(&mut self, key: &str, now: Instant) -> Option<Hit> {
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

    fn insert(&mut self, key: String, decision: Hit, expires: Instant) {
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
                expires: u.expires,
            });
        }
        Ok(Self { tokens, users })
    }

    fn decide(&self, r: &AccessRequest, now: u64) -> Decision {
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
            return self.grant(entry, r, now, "token");
        }

        // A gammity user known to the transport (dashboard session or API token).
        if let Some(user) = &r.user
            && let Some(entry) = self.users.iter().find(|e| e.name.as_ref() == Some(user))
        {
            return self.grant(entry, r, now, "user");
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
                Some(entry) if ok => self.grant(entry, r, now, "user"),
                _ => Decision::unauthorized("invalid credentials"),
            };
        }
        if token.is_some() {
            return Decision::unauthorized("invalid token");
        }
        Decision::unauthorized("credentials required")
    }

    fn grant(&self, e: &StaticEntry, r: &AccessRequest, now: u64, what: &str) -> Decision {
        if e.expires.is_some_and(|t| t <= now) {
            return Decision::unauthorized(format!("{what} expired"));
        }
        let stream = r.stream.as_str();
        if !e.streams.is_empty() && !e.streams.iter().any(|s| s == stream) {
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
        /// The `x-gammity-*` headers.
        hook_headers: Vec<(String, String)>,
        raw_query: String,
        raw_body: Vec<u8>,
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
            hook_headers: headers
                .iter()
                .filter(|(n, _)| n.as_str().starts_with("x-gammity-"))
                .map(|(n, v)| (n.as_str().to_owned(), v.to_str().unwrap().to_owned()))
                .collect(),
            raw_query: uri.query().unwrap_or_default().to_owned(),
            raw_body: body.to_vec(),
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

    fn hook_header<'a>(seen: &'a Seen, name: &str) -> Option<&'a str> {
        seen.hook_headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Checks `X-Gammity-Signature` of `seen` over `signed` with `secret`.
    fn assert_signed(seen: &Seen, secret: &str, signed: &[u8]) {
        let header = hook_header(seen, "x-gammity-signature").expect("signed");
        let t: u64 = header
            .strip_prefix("t=")
            .and_then(|r| r.split(',').next())
            .unwrap()
            .parse()
            .unwrap();
        let expected = crate::hooks::sign::signature_with(
            &crate::hooks::sign::key(secret.as_bytes()),
            t,
            signed,
        );
        assert_eq!(header, expected);
        assert!(t.abs_diff(crate::hooks::sign::unix_now()) < 60);
    }

    #[tokio::test]
    async fn requests_carry_the_hook_headers_and_an_optional_signature() {
        const SECRET: &str = "backend-secret-0123456789";
        let (srv, url) = server(Mode::Tokens).await;

        // GET: signed over the query string as sent.
        let b = http_backend(&url, serde_json::json!({ "cache_s": 0, "secret": SECRET }));
        b.decide(&with_token(request(AccessProtocol::HttpTs), "good"))
            .await;
        // POST: signed over the body; a publisher asks `publish.authorize`.
        let b = http_backend(
            &url,
            serde_json::json!({ "method": "POST", "format": "json", "cache_s": 0, "secret": SECRET }),
        );
        b.decide(&with_token(request(AccessProtocol::RtmpPublish), "good"))
            .await;
        // Without a secret: the hook headers, no signature.
        let b = http_backend(&url, serde_json::json!({ "method": "POST", "cache_s": 0 }));
        b.decide(&with_token(request(AccessProtocol::Hls), "good"))
            .await;

        let seen = srv.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        let get = &seen[0];
        assert_eq!(hook_header(get, "x-gammity-hook"), Some("play.authorize"));
        assert_eq!(hook_header(get, "x-gammity-hook-version"), Some("1"));
        assert_eq!(hook_header(get, "x-gammity-delivery").unwrap().len(), 32);
        assert_signed(get, SECRET, get.raw_query.as_bytes());
        // The documented fields are unchanged.
        assert_eq!(field(get, "stream"), Some("news"));

        let post = &seen[1];
        assert_eq!(
            hook_header(post, "x-gammity-hook"),
            Some("publish.authorize")
        );
        assert_eq!(post.content_type.as_deref(), Some("application/json"));
        assert_signed(post, SECRET, &post.raw_body);
        assert_ne!(
            hook_header(get, "x-gammity-delivery"),
            hook_header(post, "x-gammity-delivery")
        );

        let plain = &seen[2];
        assert_eq!(hook_header(plain, "x-gammity-hook"), Some("play.authorize"));
        assert!(hook_header(plain, "x-gammity-signature").is_none());
    }

    #[tokio::test]
    async fn get_sends_the_documented_fields() {
        let (srv, url) = server(Mode::Tokens).await;
        let b = http_backend(&url, serde_json::json!({ "cache_s": 0 }));
        let d = b
            .decide(&with_token(request(AccessProtocol::HttpTs), "good"))
            .await;
        assert!(d.allow, "{d:?}");
        let mut r = with_token(request(AccessProtocol::Hls), "bad");
        r.session_id = Some(42);
        let d = b.decide(&r).await;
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
        // The removed fields are gone.
        assert_eq!(field(s, "country"), None);
        assert_eq!(field(s, "packages"), None);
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
            assert!(b.decide(&r).await.allow);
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
        let d = b.decide(&request(AccessProtocol::HttpTs)).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        assert_eq!(d.max_duration, Some(Duration::from_secs(60)));

        *srv.mode.lock().unwrap() = Mode::Status(200, r#"{"allow":false,"reason":"suspended"}"#);
        let d = b.decide(&request(AccessProtocol::HttpTs)).await;
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("suspended"));

        *srv.mode.lock().unwrap() = Mode::Status(401, "");
        let d = b.decide(&request(AccessProtocol::HttpTs)).await;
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
            assert!(b.decide(&r).await.allow);
        }
        assert_eq!(b.calls(), 1);
        let bad = with_token(request(AccessProtocol::HttpTs), "bad");
        assert!(!b.decide(&bad).await.allow);
        assert!(!b.decide(&bad).await.allow);
        assert_eq!(b.calls(), 2);
        // Another client address is another key.
        let mut elsewhere = good.clone();
        elsewhere.ip = Some("192.0.2.8".parse().unwrap());
        assert!(b.decide(&elsewhere).await.allow);
        assert_eq!(b.calls(), 3);
        // A re-check always asks (and refreshes the cache).
        let mut recheck = good.clone();
        recheck.recheck = true;
        recheck.session_id = Some(1);
        assert!(b.decide(&recheck).await.allow);
        assert_eq!(b.calls(), 4);
        let last = srv.seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(field(&last, "recheck"), Some("1"));

        // cache_s = 0: every connection asks.
        let b = http_backend(&url, serde_json::json!({ "cache_s": 0 }));
        assert!(b.decide(&good).await.allow);
        assert!(b.decide(&good).await.allow);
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
        let d = deny.decide(&r).await;
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("access backend unavailable"));
        let allow = http_backend(&dead, serde_json::json!({ "on_error": "allow" }));
        assert!(allow.decide(&r).await.allow);
        // Errors are not cached.
        assert!(!deny.decide(&r).await.allow);
        assert_eq!(deny.calls(), 2);
        // An error during a re-check keeps the session.
        let mut recheck = r.clone();
        recheck.recheck = true;
        assert!(deny.decide(&recheck).await.allow);

        // Too slow, or an unexpected status.
        let (srv, url) = server(Mode::Sleep(Duration::from_secs(5))).await;
        let slow = http_backend(&url, serde_json::json!({ "timeout_ms": 200 }));
        let started = Instant::now();
        assert!(!slow.decide(&r).await.allow);
        assert!(started.elapsed() < Duration::from_secs(2));
        *srv.mode.lock().unwrap() = Mode::Status(500, "oops");
        assert!(!slow.decide(&r).await.allow);
        *srv.mode.lock().unwrap() = Mode::Status(302, "");
        assert!(!slow.decide(&r).await.allow);
        let open = http_backend(&url, serde_json::json!({ "on_error": "allow" }));
        assert!(open.decide(&r).await.allow);
    }

    /// What a client gets for every answer of the backend: 200 admits, any 4xx refuses (401,
    /// 403, 404 and 429 are passed on, every other 4xx is a 403), everything else is an error
    /// that follows `on_error`.
    #[tokio::test]
    async fn the_status_decides_the_answer() {
        let (srv, url) = server(Mode::Status(200, "")).await;
        let deny = http_backend(&url, serde_json::json!({ "cache_s": 0, "deny_cache_s": 0 }));
        let allow = http_backend(
            &url,
            serde_json::json!({ "cache_s": 0, "deny_cache_s": 0, "on_error": "allow" }),
        );
        let r = request(AccessProtocol::HttpTs);
        // (status, admitted, refusal kind, whether it is an on_error decision)
        let table: [(u16, bool, DenyKind, bool); 9] = [
            (200, true, DenyKind::Forbidden, false),
            (401, false, DenyKind::Unauthorized, false),
            (403, false, DenyKind::Forbidden, false),
            (404, false, DenyKind::NotFound, false),
            (418, false, DenyKind::Forbidden, false),
            (429, false, DenyKind::TooManyRequests, false),
            (500, false, DenyKind::Forbidden, true),
            (302, false, DenyKind::Forbidden, true),
            (204, false, DenyKind::Forbidden, true),
        ];
        for (status, admitted, kind, on_error) in table {
            *srv.mode.lock().unwrap() = Mode::Status(status, "");
            let (d, detail) = deny.decide_detailed(&r).await;
            assert_eq!(d.allow, admitted, "{status}");
            if !admitted {
                assert_eq!(d.deny, kind, "{status}");
                assert_eq!(d.deny.http_status(), kind.http_status(), "{status}");
            }
            assert_eq!(detail.on_error, on_error, "{status}");
            assert_eq!(detail.status.as_deref(), Some(status.to_string().as_str()));
            assert!(!detail.cached);
            // With `on_error: allow` only the errors let the client in; a 4xx still refuses.
            let (d, _) = allow.decide_detailed(&r).await;
            assert_eq!(
                d.allow,
                admitted || on_error,
                "{status} with on_error allow"
            );
        }
        // The reason and `allow: false` of a 200, and a 4xx that says `allow: true`.
        *srv.mode.lock().unwrap() = Mode::Status(200, r#"{"allow":false,"reason":"suspended"}"#);
        let d = deny.decide(&r).await;
        assert!(!d.allow && d.deny == DenyKind::Forbidden);
        assert_eq!(d.reason.as_deref(), Some("suspended"));
        *srv.mode.lock().unwrap() = Mode::Status(404, r#"{"allow":true,"reason":"no such plan"}"#);
        let d = deny.decide(&r).await;
        assert!(!d.allow, "a 4xx always refuses");
        assert_eq!(d.deny, DenyKind::NotFound);
        assert_eq!(d.reason.as_deref(), Some("no such plan"));
        // A timeout is an error too, labelled for the log.
        *srv.mode.lock().unwrap() = Mode::Sleep(Duration::from_secs(5));
        let slow = http_backend(&url, serde_json::json!({ "timeout_ms": 100 }));
        let (d, detail) = slow.decide_detailed(&r).await;
        assert!(!d.allow);
        assert_eq!(detail.status.as_deref(), Some("timeout"));
        assert!(detail.on_error);
        // A refused answer comes from the cache the second time, with its status.
        *srv.mode.lock().unwrap() = Mode::Status(403, "");
        let cached = http_backend(&url, serde_json::json!({ "deny_cache_s": 60 }));
        let (_, first) = cached.decide_detailed(&r).await;
        let (_, second) = cached.decide_detailed(&r).await;
        assert!(!first.cached && second.cached);
        assert_eq!(second.status.as_deref(), Some("403"));
    }

    /// A 200 whose body looks like JSON but cannot be trusted never admits the client.
    #[tokio::test]
    async fn an_unreadable_json_answer_is_an_error_not_an_admission() {
        let (srv, url) = server(Mode::Status(200, "")).await;
        let deny = http_backend(&url, serde_json::json!({ "cache_s": 0, "deny_cache_s": 0 }));
        let allow = http_backend(
            &url,
            serde_json::json!({ "cache_s": 0, "deny_cache_s": 0, "on_error": "allow" }),
        );
        let r = request(AccessProtocol::HttpTs);
        let broken: [&'static str; 4] = [
            r#"{"allow": false, "reason": "cut"#,
            "{ not json",
            r#"{"allow": "maybe"}"#,
            r#"{"allow": 2}"#,
        ];
        for body in broken {
            *srv.mode.lock().unwrap() = Mode::Status(200, body);
            let (d, detail) = deny.decide_detailed(&r).await;
            assert!(!d.allow, "{body}");
            assert!(detail.on_error, "{body}");
            assert_eq!(detail.status.as_deref(), Some("error"), "{body}");
            // Only `on_error: allow` lets the client in.
            assert!(allow.decide(&r).await.allow, "{body}");
        }
        // A body of more than 64 KiB that starts as JSON is cut off: not admitted.
        let big: &'static str =
            Box::leak(format!(r#"{{"reason":"{}"}}"#, "x".repeat(70_000)).into_boxed_str());
        *srv.mode.lock().unwrap() = Mode::Status(200, big);
        let (d, detail) = deny.decide_detailed(&r).await;
        assert!(!d.allow && detail.on_error);
        // A 4xx with a broken body is still the refusal of the status.
        *srv.mode.lock().unwrap() = Mode::Status(403, "{ not json");
        let (d, detail) = deny.decide_detailed(&r).await;
        assert!(!d.allow && !detail.on_error);
        assert_eq!(d.deny, DenyKind::Forbidden);
        // Plain text bodies and the other spellings of `allow` work.
        for (body, admitted) in [
            ("OK", true),
            (r#"{"allow":1}"#, true),
            (r#"{"allow":0}"#, false),
            (r#"{"allow":"true"}"#, true),
            (r#"{"allow":"false"}"#, false),
            (r#"{"allow":null,"user":"ann"}"#, true),
        ] {
            *srv.mode.lock().unwrap() = Mode::Status(200, body);
            let (d, detail) = deny.decide_detailed(&r).await;
            assert_eq!(d.allow, admitted, "{body}");
            assert!(!detail.on_error, "{body}");
        }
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
                b.decide(&r).await.allow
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
            cache.insert(format!("k{i}"), (Decision::allow(None), 200), later);
            // k0 is used all the time and survives.
            assert!(cache.get("k0", now).is_some(), "k0 evicted after k{i}");
            assert!(cache.len() <= 4);
        }
        assert!(cache.get("k1", now).is_none());
        assert!(cache.get("k9", now).is_some());
        // Expired entries are not served.
        cache.insert("old".into(), (Decision::allow(None), 200), now);
        assert!(cache.get("old", now).is_none());
    }

    fn static_backend(json: serde_json::Value) -> Backend {
        Backend::build(&serde_json::from_value(json).unwrap())
    }

    #[tokio::test]
    async fn static_backend_tokens_users_streams_and_expiry() {
        let b = static_backend(serde_json::json!({
            "type": "static", "id": "list",
            "tokens": [
                { "token": "tok-all", "user": "box1" },
                { "token": "tok-basic", "streams": ["news", "sport"] },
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
        let d = b.decide(&http(Some("tok-all"))).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("box1"));
        assert!(b.decide(&http(Some("tok-basic"))).await.allow);
        let d = b.decide(&http(Some("tok-movies"))).await;
        assert!(!d.allow);
        assert_eq!(d.reason.as_deref(), Some("stream not allowed"));
        let d = b.decide(&http(Some("tok-old"))).await;
        assert_eq!(d.reason.as_deref(), Some("token expired"));
        let d = b.decide(&http(Some("nope"))).await;
        assert_eq!(d.deny, DenyKind::Unauthorized);
        let d = b.decide(&http(None)).await;
        assert_eq!(d.reason.as_deref(), Some("credentials required"));

        // A gammity user of the same name (no password needed).
        let mut r = http(None);
        r.user = Some("olga".into());
        assert_eq!(b.decide(&r).await.user.as_deref(), Some("olga"));
        // Name and password in the query.
        let mut r = http(None);
        r.query = vec![
            ("user".into(), "ann".into()),
            ("password".into(), "pw-ann".into()),
        ];
        assert!(b.decide(&r).await.allow);
        r.query[1].1 = "wrong".into();
        assert_eq!(
            b.decide(&r).await.reason.as_deref(),
            Some("invalid credentials")
        );
        // A user without a password cannot log in with one.
        r.query = vec![
            ("user".into(), "olga".into()),
            ("password".into(), "x".into()),
        ];
        assert!(!b.decide(&r).await.allow);

        // SRT: `s=` is the token, `u=` + `s=` name and password.
        let srt = |sid: &str| request(AccessProtocol::Srt).with_srt_streamid(Some(sid.into()));
        assert!(b.decide(&srt("#!::s=tok-basic")).await.allow);
        let d = b.decide(&srt("#!::u=ann,s=pw-ann")).await;
        assert!(d.allow);
        assert_eq!(d.user.as_deref(), Some("ann"));
        assert!(!b.decide(&srt("#!::u=ann,s=bad")).await.allow);
        assert!(
            !b.decide(&srt("tok-all")).await.allow,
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
        assert!(b.decide(&rtmp(&[("token", "tok-basic")])).await.allow);
        let d = b
            .decide(&rtmp(&[("user", "ann"), ("password", "pw-ann")]))
            .await;
        assert_eq!(d.user.as_deref(), Some("ann"));
        assert!(
            !b.decide(&rtmp(&[("user", "ann"), ("password", "bad")]))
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
        assert!(!b.decide(&r).await.allow);
        let b = http_backend(
            "http://127.0.0.1:9/",
            serde_json::json!({ "on_error": "allow",
                "headers": { "X-Key": "${env:GAMMITY_TEST_NEVER_SET_2}" } }),
        );
        assert!(b.decide(&r).await.allow);
    }
}
