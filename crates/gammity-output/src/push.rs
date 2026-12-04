//! HTTP push (task 16.7, AD-65): gammity uploads its HLS or DASH output to a server it does
//! not run (an origin, a CDN ingest, an S3-compatible object store), or pushes a transport
//! stream over one long request (see [`crate::http_push`]).
//!
//! The pieces:
//!
//! - [`PushConfig`] is the validated, still unresolved configuration; [`Uploader`] is the
//!   resolved client (secrets read from the environment when the output starts, so a
//!   changed variable is picked up at the next restart).
//! - [`Pusher`] is what an HLS or DASH output task owns. It looks at the output's files (a
//!   [`PushSource`]) a few times per second and queues what is new: every segment and init
//!   segment first, then the playlists or manifest that name them, then (with `delete_old`)
//!   the deletion of files that left the window. Queueing never waits for the network, so
//!   an unreachable destination cannot slow the segmenter.
//! - One worker task takes the queue in order, one request at a time, so a playlist is only
//!   sent after the segments queued before it. The queue is bounded (`queue`): when it is
//!   full the oldest waiting upload is dropped and counted, and a newer playlist replaces an
//!   older one that still waits.
//! - [`PushStatus`] (last success, failures, drops, lag) is readable per output through the
//!   [`PushRegistry`] of the [`PlayRegistry`](crate::PlayRegistry).
//!
//! Redirects are followed only to the same host. Secrets (header values, passwords, tokens,
//! SigV4 keys) never reach a log line or an error message; targets are shown without user
//! info and query.
//!
//! With `resolve` (`output.resolve`, see [`crate::resolve`]) the destination, headers and
//! credentials come from a hook: the worker asks before the first upload of a run, again when
//! the destination refuses the credentials (`401`, `403`, an expired S3 token: the refused
//! upload is tried once more with the new answer) and shortly before the answer expires (the
//! refresh runs beside the worker and is swapped in between two uploads). A resolved
//! destination is only ever shown as the configured one.

#[cfg(test)]
pub(crate) mod fake_origin;
pub(crate) mod sigv4;

use gammity_core::gate::SendGate;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use gammity_config::Secret;
use gammity_config::model::{HttpPush, HttpPushOutput, OutputResolve, PushAuth, PushMethod};
use gammity_core::stats::Counter;
use gammity_core::{
    OutputResolveGate, OutputResolveKind, OutputResolveOutcome, OutputResolveReason, ResolveReport,
    ResolveSnapshot, ResolvedPushAuth, ResolvedPushTarget,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Url};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use self::sigv4::{SignRequest, Sigv4Keys, UNSIGNED_PAYLOAD};
use crate::OutputBuildError;
use crate::resolve::{
    Asked, GuardedResolver, PushBinding, REJECT_BODY_LIMIT, Refresh, literal_refused, push_rejects,
};

/// How often the output looks for new files to queue.
pub(crate) const SYNC_INTERVAL: Duration = Duration::from_millis(250);
/// Most redirects followed (all within the same host).
const MAX_REDIRECTS: usize = 3;
/// First pause between two attempts of an upload; it doubles.
const RETRY_PAUSE: Duration = Duration::from_millis(250);
/// Longest pause between two attempts of an upload.
const MAX_RETRY_PAUSE: Duration = Duration::from_secs(5);
/// How much of an error response is read (so the connection can be reused).
const DRAIN_LIMIT: usize = 64 * 1024;

/// Installs the process-wide rustls provider when none is installed yet (the HTTP client is
/// built without one; the daemon installs `ring` at start, tests and tools may not).
pub(crate) fn install_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Err means another component installed a provider first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The unix time in milliseconds.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `scheme://host[:port]/path` of `url`: no user info, no query (both may hold secrets).
pub(crate) fn display_target(url: &Url) -> String {
    let mut out = format!("{}://{}", url.scheme(), url.host_str().unwrap_or("?"));
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    out.push_str(url.path());
    out
}

// ---------------------------------------------------------------------------------------
// Configuration

/// The configuration of one push, checked but not resolved (the secrets are still
/// references).
#[derive(Clone)]
pub(crate) struct PushConfig {
    url: Url,
    method: PushMethod,
    headers: Vec<(HeaderName, Secret)>,
    auth: PushAuth,
    timeout: Duration,
    retries: u32,
    queue: usize,
    delete_old: bool,
    /// `resolve` as configured.
    resolve: Option<OutputResolve>,
    /// The hook binding, once the factory has a resolve gate (see [`Self::bind`]).
    binding: Option<Arc<PushBinding>>,
}

impl fmt::Debug for PushConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL may carry a secret in its query or user info.
        f.debug_struct("PushConfig")
            .field("target", &self.target())
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

impl PushConfig {
    fn build(
        url: &str,
        method: PushMethod,
        headers: &std::collections::BTreeMap<String, Secret>,
        auth: &PushAuth,
        timeout_s: u32,
    ) -> Result<Self, OutputBuildError> {
        let url = Url::parse(url)
            .map_err(|_| OutputBuildError::Invalid("push url is not a valid URL".into()))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(OutputBuildError::Invalid(
                "push url must be an http:// or https:// URL with a host".into(),
            ));
        }
        let mut list = Vec::with_capacity(headers.len());
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                OutputBuildError::Invalid(format!("push header {name:?} is not a valid name"))
            })?;
            list.push((name, value.clone()));
        }
        Ok(Self {
            url,
            method,
            headers: list,
            auth: auth.clone(),
            timeout: Duration::from_secs(u64::from(timeout_s.max(1))),
            retries: 0,
            queue: 1,
            delete_old: false,
            resolve: None,
            binding: None,
        })
    }

    /// The configuration of the `push` of an HLS or DASH output.
    pub(crate) fn from_push(p: &HttpPush) -> Result<Self, OutputBuildError> {
        let mut cfg = Self::build(&p.url, p.method, &p.headers, &p.auth, p.timeout_s)?;
        cfg.retries = p.retries;
        cfg.queue = (p.queue as usize).max(1);
        cfg.delete_old = p.delete_old;
        cfg.resolve.clone_from(&p.resolve);
        Ok(cfg)
    }

    /// The configuration of an `http_push` output.
    pub(crate) fn from_output(o: &HttpPushOutput) -> Result<Self, OutputBuildError> {
        let mut cfg = Self::build(&o.url, o.method, &o.headers, &o.auth, o.timeout_s)?;
        cfg.resolve.clone_from(&o.resolve);
        Ok(cfg)
    }

    /// Binds the push to its `resolve` hook through `gate` (nothing without `resolve`); its
    /// report is shown with the counters in `stats`.
    pub(crate) fn bind(
        &mut self,
        gate: &OutputResolveGate,
        stream: &str,
        output: &str,
        kind: OutputResolveKind,
        stats: &PushStats,
    ) {
        self.binding = self
            .resolve
            .as_ref()
            .map(|r| PushBinding::new(gate, stream, output, r, kind, self.url.as_str()));
        stats.set_resolve(self.binding.as_ref().map(|b| b.report()));
    }

    /// The hook binding, if the push has one.
    pub(crate) fn binding(&self) -> Option<&Arc<PushBinding>> {
        self.binding.as_ref()
    }

    /// The destination for logs and the output list: no user info, no query.
    pub(crate) fn target(&self) -> String {
        display_target(&self.url)
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// How requests authenticate, resolved.
#[derive(Clone)]
enum Auth {
    None,
    Basic(String, String),
    Bearer(String),
    Sigv4(Sigv4Keys),
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::Basic(..) => "Basic(***)",
            Self::Bearer(_) => "Bearer(***)",
            Self::Sigv4(_) => "Sigv4(***)",
        })
    }
}

fn resolve(secret: &Secret, what: &str) -> Result<String, String> {
    secret
        .resolve()
        .map(std::borrow::Cow::into_owned)
        .map_err(|e| format!("{what}: {e}"))
}

// ---------------------------------------------------------------------------------------
// The HTTP client

/// What one upload (or deletion) sends.
#[derive(Debug, Clone)]
pub(crate) enum JobKind {
    /// Upload `parts` as the file.
    Put {
        content_type: &'static str,
        parts: Vec<Bytes>,
    },
    /// Delete the file.
    Delete,
}

/// One request in the queue.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    /// The file, relative to the destination.
    pub path: String,
    pub kind: JobKind,
    /// A playlist or manifest: replaces an older waiting upload of the same file and is never
    /// the first to be dropped.
    pub playlist: bool,
    pub queued: Instant,
}

impl Job {
    fn len(&self) -> usize {
        match &self.kind {
            JobKind::Put { parts, .. } => parts.iter().map(Bytes::len).sum(),
            JobKind::Delete => 0,
        }
    }
}

/// Why one attempt failed.
#[derive(Debug)]
struct AttemptError {
    retryable: bool,
    message: String,
    /// The destination refused the credentials with this status ([`push_rejects`]).
    rejected: Option<u16>,
}

/// Why a job failed for good.
#[derive(Debug)]
pub(crate) struct RunError {
    /// Without URLs or secrets.
    pub message: String,
    /// The destination refused the credentials with this status ([`push_rejects`]).
    pub rejected: Option<u16>,
}

/// The resolved HTTP client of one push.
pub(crate) struct Uploader {
    client: Client,
    base: Url,
    /// The configured URL as given (the target of a streaming push).
    exact: Url,
    method: Method,
    headers: HeaderMap,
    auth: Auth,
    retries: u32,
    /// Longest one upload or deletion may take.
    timeout: Duration,
}

impl fmt::Debug for Uploader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Uploader")
            .field("target", &display_target(&self.base))
            .field("method", &self.method)
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

impl Uploader {
    /// Resolves the secrets of `cfg` and builds the client.
    pub(crate) fn new(cfg: &PushConfig) -> Result<Self, String> {
        Self::build(cfg, None)
    }

    /// The client for what a hook answered: its address (else the configured one), the
    /// configured headers and credentials only when the address is on the configured host
    /// (AD-H19), the answer's headers on top, its `auth` instead of the configured one, and
    /// the answer's address guard in the DNS resolver.
    pub(crate) fn resolved(cfg: &PushConfig, target: &ResolvedPushTarget) -> Result<Self, String> {
        Self::build(cfg, Some(target))
    }

    /// The client of `cfg`, or of the answer `target` given for it.
    fn build(cfg: &PushConfig, target: Option<&ResolvedPushTarget>) -> Result<Self, String> {
        let url = match target.and_then(|t| t.url.as_deref()) {
            Some(raw) => {
                let url =
                    Url::parse(raw).map_err(|_| "the hook gave an invalid address".to_owned())?;
                if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                    return Err("the hook gave an invalid address".to_owned());
                }
                url
            }
            None => cfg.url.clone(),
        };
        // The configured credentials go only to the configured host (or none was named).
        let configured = target.is_none_or(|t| t.same_host);
        let mut headers = HeaderMap::new();
        if configured {
            for (name, value) in &cfg.headers {
                let text = resolve(value, &format!("header {name}"))?;
                let mut value = HeaderValue::from_str(&text)
                    .map_err(|_| format!("header {name}: the value is not a valid header value"))?;
                value.set_sensitive(true);
                headers.insert(name.clone(), value);
            }
        }
        for (name, value) in target.map_or(&[][..], |t| t.headers.as_slice()) {
            let (Ok(name), Ok(mut value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) else {
                return Err("the hook gave an invalid header".to_owned());
            };
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let auth = match target.and_then(|t| t.auth.as_ref()) {
            Some(a) => resolved_auth(a, &cfg.auth),
            None if configured => Self::configured_auth(cfg)?,
            None => Auth::None,
        };
        let guard = target.map(|t| t.guard);
        if guard.is_some_and(|g| literal_refused(&url, g)) {
            return Err("the hook gave an address that is not allowed".to_owned());
        }
        Self::client(cfg, url, headers, auth, guard)
    }

    fn configured_auth(cfg: &PushConfig) -> Result<Auth, String> {
        Ok(match &cfg.auth {
            PushAuth::None => Auth::None,
            PushAuth::Basic { username, password } => {
                Auth::Basic(username.clone(), resolve(password, "auth.password")?)
            }
            PushAuth::Bearer { token } => Auth::Bearer(resolve(token, "auth.token")?),
            PushAuth::Sigv4 {
                region,
                service,
                access_key,
                secret_key,
                session_token,
            } => Auth::Sigv4(Sigv4Keys {
                region: region.clone(),
                service: service.clone(),
                access_key: resolve(access_key, "auth.access_key")?,
                secret_key: resolve(secret_key, "auth.secret_key")?,
                session_token: session_token
                    .as_ref()
                    .map(|t| resolve(t, "auth.session_token"))
                    .transpose()?,
            }),
        })
    }

    fn client(
        cfg: &PushConfig,
        url: Url,
        headers: HeaderMap,
        auth: Auth,
        guard: Option<gammity_core::AddressGuard>,
    ) -> Result<Self, String> {
        // The client builder wants a provider even for plain http.
        install_crypto_provider();
        // Redirects stay on the same host and never leave https for http.
        let origin = url.clone();
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            let next = attempt.url();
            let same = next.host_str() == origin.host_str()
                && next.port_or_known_default() == origin.port_or_known_default()
                && (next.scheme() == origin.scheme() || next.scheme() == "https");
            if same && attempt.previous().len() < MAX_REDIRECTS {
                attempt.follow()
            } else {
                attempt.stop()
            }
        });
        let mut builder = Client::builder()
            .user_agent(gammity_core::USER_AGENT)
            .connect_timeout(cfg.timeout)
            .redirect(policy);
        // A target the guard restricts gets the guarded resolver; any other keeps the
        // system resolver.
        if let Some(guard) = guard.filter(|g| *g != gammity_core::AddressGuard::any()) {
            builder = builder.dns_resolver(Arc::new(GuardedResolver(guard)));
        }
        let client = builder
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))?;
        let mut base = url.clone();
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        Ok(Self {
            client,
            base,
            exact: url,
            method: Method::from_bytes(cfg.method.as_str().as_bytes()).unwrap_or(Method::PUT),
            headers,
            auth,
            retries: cfg.retries,
            timeout: cfg.timeout,
        })
    }

    /// The destination of `path` (relative to the destination directory).
    pub(crate) fn url_for(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        let joined = format!("{}{}", self.base.path(), path.trim_start_matches('/'));
        url.set_path(&joined);
        url
    }

    /// The destination for logs.
    #[cfg(test)]
    pub(crate) fn target(&self) -> String {
        display_target(&self.base)
    }

    /// The destination of `url` for logs, as [`Self::target`] shows it.
    fn display_base(url: &Url) -> String {
        let mut base = url.clone();
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        display_target(&base)
    }

    /// The configured URL, as given.
    pub(crate) fn exact_url(&self) -> &Url {
        &self.exact
    }

    /// Adds the authentication of one request. `payload_hash` is the SigV4 payload hash.
    pub(crate) fn authenticate(
        &self,
        mut req: reqwest::RequestBuilder,
        verb: &Method,
        url: &Url,
        content_type: Option<&str>,
        payload_hash: &str,
    ) -> reqwest::RequestBuilder {
        match &self.auth {
            Auth::None => req,
            Auth::Basic(user, pass) => req.basic_auth(user, Some(pass)),
            Auth::Bearer(token) => req.bearer_auth(token),
            Auth::Sigv4(keys) => {
                let mut host = url.host_str().unwrap_or_default().to_owned();
                if let Some(port) = url.port() {
                    host.push_str(&format!(":{port}"));
                }
                // Sign the content type and every `x-amz-*` header the user configured.
                let user: Vec<(&str, &str)> = self
                    .headers
                    .iter()
                    .filter(|(n, _)| n.as_str().starts_with("x-amz-"))
                    .filter_map(|(n, v)| Some((n.as_str(), v.to_str().ok()?)))
                    .chain(content_type.map(|c| ("content-type", c)))
                    .collect();
                let signed = sigv4::sign(
                    keys,
                    &SignRequest {
                        method: verb.as_str(),
                        path: url.path(),
                        query: url.query().unwrap_or(""),
                        host: &host,
                        headers: &user,
                        payload_hash,
                    },
                    SystemTime::now(),
                );
                for (name, value) in signed {
                    if let (Ok(name), Ok(mut value)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_str(&value),
                    ) {
                        value
                            .set_sensitive(name == AUTHORIZATION || name == "x-amz-security-token");
                        req = req.header(name, value);
                    }
                }
                req
            }
        }
    }

    /// The request builder of one call: client, method, URL and the configured headers.
    pub(crate) fn request(&self, verb: &Method, url: &Url) -> reqwest::RequestBuilder {
        self.client
            .request(verb.clone(), url.clone())
            .headers(self.headers.clone())
    }

    pub(crate) fn method(&self) -> &Method {
        &self.method
    }

    /// Whether the signature needs the hash of the payload.
    pub(crate) fn signs_payload(&self) -> bool {
        matches!(self.auth, Auth::Sigv4(_))
    }

    async fn attempt(
        &self,
        verb: &Method,
        path: &str,
        content_type: Option<&'static str>,
        body: Option<&Bytes>,
        payload_hash: &str,
    ) -> Result<(), AttemptError> {
        let url = self.url_for(path);
        let mut req = self.request(verb, &url).timeout(self.timeout);
        if let Some(ct) = content_type {
            req = req.header(CONTENT_TYPE, ct);
        }
        req = self.authenticate(req, verb, &url, content_type, payload_hash);
        if let Some(b) = body {
            req = req.body(b.clone());
        }
        let mut resp = req.send().await.map_err(|e| AttemptError {
            retryable: !e.is_builder(),
            message: error_chain(&e),
            rejected: None,
        })?;
        let status = resp.status();
        // Read (a little of) the answer so the connection can be reused; keep the start of a
        // `400` for its S3 error code.
        let mut read = 0;
        let mut head: Vec<u8> = Vec::new();
        while read < DRAIN_LIMIT {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    read += c.len();
                    if status.as_u16() == 400 && head.len() < REJECT_BODY_LIMIT {
                        let room = REJECT_BODY_LIMIT - head.len();
                        head.extend_from_slice(&c[..c.len().min(room)]);
                    }
                }
                _ => break,
            }
        }
        if status.is_success() || (*verb == Method::DELETE && status.as_u16() == 404) {
            return Ok(());
        }
        let message = if status.is_redirection() {
            format!("HTTP {status}: a redirect to another host (or too many) is not followed")
        } else {
            format!("HTTP {status}")
        };
        Err(AttemptError {
            retryable: matches!(status.as_u16(), 408 | 429) || status.is_server_error(),
            message,
            rejected: push_rejects(status.as_u16(), &head).then_some(status.as_u16()),
        })
    }

    /// Carries out one job, with retries. `Err` holds the last failure.
    pub(crate) async fn run(
        &self,
        job: &Job,
        cancel: &CancellationToken,
        stats: &PushStats,
    ) -> Result<(), RunError> {
        let cancelled = || RunError {
            message: "cancelled".to_owned(),
            rejected: None,
        };
        let (verb, content_type, body) = match &job.kind {
            JobKind::Put {
                content_type,
                parts,
            } => {
                let body = if parts.len() == 1 {
                    parts[0].clone()
                } else {
                    let mut all = Vec::with_capacity(job.len());
                    for p in parts {
                        all.extend_from_slice(p);
                    }
                    Bytes::from(all)
                };
                (self.method.clone(), Some(*content_type), Some(body))
            }
            JobKind::Delete => (Method::DELETE, None, None),
        };
        let payload_hash = if self.signs_payload() {
            sigv4::sha256_hex(body.iter().map(Bytes::as_ref))
        } else {
            UNSIGNED_PAYLOAD.to_owned()
        };
        let mut pause = RETRY_PAUSE;
        let mut attempt = 0;
        loop {
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled()),
                r = self.attempt(&verb, &job.path, content_type, body.as_ref(), &payload_hash) => r,
            };
            match result {
                Ok(()) => return Ok(()),
                Err(e) if e.retryable && attempt < self.retries => {
                    attempt += 1;
                    stats.retried.inc();
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(cancelled()),
                        () = tokio::time::sleep(pause) => {}
                    }
                    pause = (pause * 2).min(MAX_RETRY_PAUSE);
                }
                Err(e) => {
                    return Err(RunError {
                        message: e.message,
                        rejected: e.rejected,
                    });
                }
            }
        }
    }
}

/// The credentials of an answer; `region` and `service` default to the configured ones.
fn resolved_auth(auth: &ResolvedPushAuth, configured: &PushAuth) -> Auth {
    match auth {
        ResolvedPushAuth::Bearer { token } => Auth::Bearer(token.clone()),
        ResolvedPushAuth::Basic { username, password } => {
            Auth::Basic(username.clone(), password.clone())
        }
        ResolvedPushAuth::Sigv4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => {
            let (default_region, default_service) = match configured {
                PushAuth::Sigv4 {
                    region, service, ..
                } => (region.as_str(), service.as_str()),
                _ => ("us-east-1", "s3"),
            };
            Auth::Sigv4(Sigv4Keys {
                region: region.clone().unwrap_or_else(|| default_region.to_owned()),
                service: service
                    .clone()
                    .unwrap_or_else(|| default_service.to_owned()),
                access_key: access_key.clone(),
                secret_key: secret_key.clone(),
                session_token: session_token.clone(),
            })
        }
    }
}

/// The client for what the hook said and until when the answer holds; `Err` is the reason
/// there is no destination (the hook's, or why its answer cannot be used).
pub(crate) fn uploader_for(
    cfg: &PushConfig,
    outcome: &OutputResolveOutcome,
) -> Result<(Uploader, Option<Instant>), String> {
    match outcome {
        OutputResolveOutcome::Resolved(t) => Uploader::resolved(cfg, t).map(|u| (u, t.valid_until)),
        OutputResolveOutcome::Configured => Uploader::new(cfg).map(|u| (u, None)),
        OutputResolveOutcome::Unavailable { reason } => Err(reason.clone()),
    }
}

/// The text of an error with its causes and without the URL (which may hold a secret).
pub(crate) fn error_chain(e: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut text = if e.is_timeout() {
        "timed out".to_owned()
    } else if e.is_connect() {
        "connection failed".to_owned()
    } else {
        String::new()
    };
    let mut source = e.source();
    while let Some(s) = source {
        if !text.is_empty() {
            text.push_str(": ");
        }
        text.push_str(&s.to_string());
        source = s.source();
    }
    if text.is_empty() {
        text = e.to_string();
    }
    // Belt and braces: a URL inside a message is cut down to its origin.
    redact_urls(&text)
}

/// Replaces the query and user info of anything that looks like a URL in `text`.
fn redact_urls(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            if (word.starts_with("http://") || word.starts_with("https://"))
                && let Ok(url) = Url::parse(word.trim_end_matches([',', ':', ')']))
            {
                display_target(&url)
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------------------
// Status

/// Counters of one push; survives restarts of the output.
#[derive(Debug, Default)]
pub struct PushStats {
    uploaded: Counter,
    failed: Counter,
    dropped: Counter,
    retried: Counter,
    deleted: Counter,
    bytes: Counter,
    queued: Counter,
    lag_ms: Counter,
    last_success_ms: AtomicU64,
    last_failure_ms: AtomicU64,
    last_error: Mutex<Option<String>>,
    /// The resolve report of a push with `resolve`.
    resolve: Mutex<Option<Arc<ResolveReport>>>,
}

impl PushStats {
    /// Shows `report` (the push's `output.resolve`) with the counters.
    pub(crate) fn set_resolve(&self, report: Option<Arc<ResolveReport>>) {
        *self.resolve.lock().unwrap_or_else(PoisonError::into_inner) = report;
    }

    pub(crate) fn success(&self, bytes: u64) {
        self.bytes.add(bytes);
        self.last_success_ms.store(now_ms(), Ordering::Relaxed);
    }

    pub(crate) fn failure(&self, message: &str) {
        self.failed.inc();
        self.last_failure_ms.store(now_ms(), Ordering::Relaxed);
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(message.to_owned());
    }

    pub(crate) fn drop_one(&self) {
        self.dropped.inc();
    }

    pub(crate) fn set_queued(&self, n: usize) {
        self.queued.set(n as u64);
    }

    pub(crate) fn set_lag(&self, lag: Duration) {
        self.lag_ms
            .set(u64::try_from(lag.as_millis()).unwrap_or(u64::MAX));
    }

    /// Copies the counters.
    #[must_use]
    pub fn snapshot(&self) -> PushStatus {
        let ms = |v: &AtomicU64| Some(v.load(Ordering::Relaxed)).filter(|&v| v > 0);
        PushStatus {
            uploaded: self.uploaded.get(),
            failed: self.failed.get(),
            dropped: self.dropped.get(),
            retried: self.retried.get(),
            deleted: self.deleted.get(),
            bytes: self.bytes.get(),
            queued: self.queued.get(),
            lag_ms: self.lag_ms.get(),
            last_success_ms: ms(&self.last_success_ms),
            last_failure_ms: ms(&self.last_failure_ms),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            resolve: self
                .resolve
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(|r| r.snapshot()),
        }
    }
}

/// Plain copy of [`PushStats`]: what the output list shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PushStatus {
    /// Files uploaded.
    pub uploaded: u64,
    /// Requests that failed for good (after their retries).
    pub failed: u64,
    /// Uploads dropped because the queue was full.
    pub dropped: u64,
    /// Attempts repeated after a failure.
    pub retried: u64,
    /// Files deleted from the destination.
    pub deleted: u64,
    /// Bytes sent.
    pub bytes: u64,
    /// Requests waiting (HLS and DASH), or chunks waiting for the connection (`http_push`).
    pub queued: u64,
    /// Milliseconds between queueing the latest finished upload and its completion.
    pub lag_ms: u64,
    /// Unix time in milliseconds of the last successful request.
    pub last_success_ms: Option<u64>,
    /// Unix time in milliseconds of the last failure.
    pub last_failure_ms: Option<u64>,
    /// The last failure, without URLs or secrets.
    pub last_error: Option<String>,
    /// The `output.resolve` state of a push with `resolve` (never the address or the
    /// credentials; `None` before the first request).
    pub resolve: Option<ResolveSnapshot>,
}

/// Counters by (stream id, output id).
type PushMap = HashMap<(String, String), Arc<PushStats>>;

/// The pushes of the running outputs, by stream and output id. Cheap to clone; clones share
/// state.
#[derive(Debug, Clone, Default)]
pub struct PushRegistry {
    inner: Arc<RwLock<PushMap>>,
    /// The `output.resolve` reports of the outputs that are no HTTP push (RTMP push, SRT
    /// caller), by stream and output id. Held weakly: the factory owns the report.
    reports: Arc<RwLock<ReportMap>>,
}

/// Resolve reports by (stream id, output id).
type ReportMap = HashMap<(String, String), Weak<ResolveReport>>;

impl PushRegistry {
    /// The status of the push of output `output` of stream `stream`, if it runs.
    #[must_use]
    pub fn status(&self, stream: &str, output: &str) -> Option<PushStatus> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(stream.to_owned(), output.to_owned()))
            .map(|s| s.snapshot())
    }

    /// The `output.resolve` state of output `output` of stream `stream`: of an HTTP push
    /// (HLS, DASH, `http_push`) from its push status, of an RTMP push or an SRT caller from
    /// the report its factory registered. `None` for an output without `resolve` and before
    /// the first request.
    #[must_use]
    pub fn resolve_of(&self, stream: &str, output: &str) -> Option<ResolveSnapshot> {
        let key = (stream.to_owned(), output.to_owned());
        if let Some(stats) = self
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return stats.snapshot().resolve;
        }
        self.reports
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .and_then(Weak::upgrade)
            .and_then(|r| r.snapshot())
    }

    /// Lists `report` (the resolve state of an RTMP push or an SRT caller) for
    /// [`Self::resolve_of`] until its factory is dropped. A report of a removed output ends
    /// with its factory and is forgotten at the next registration.
    pub fn register_report(&self, stream: &str, output: &str, report: &Arc<ResolveReport>) {
        let mut map = self.reports.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, w| w.strong_count() > 0);
        map.insert(
            (stream.to_owned(), output.to_owned()),
            Arc::downgrade(report),
        );
    }

    pub(crate) fn register(
        &self,
        stream: &str,
        output: &str,
        stats: Arc<PushStats>,
    ) -> PushRegistration {
        let key = (stream.to_owned(), output.to_owned());
        self.inner
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), Arc::clone(&stats));
        PushRegistration {
            registry: self.clone(),
            key,
            stats,
        }
    }
}

/// Keeps a push listed; dropping it removes the entry.
#[derive(Debug)]
pub(crate) struct PushRegistration {
    registry: PushRegistry,
    key: (String, String),
    stats: Arc<PushStats>,
}

impl Drop for PushRegistration {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .inner
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.key)
            .is_some_and(|s| Arc::ptr_eq(s, &self.stats))
        {
            map.remove(&self.key);
        }
    }
}

// ---------------------------------------------------------------------------------------
// The queue and its worker

/// The bounded queue of requests.
#[derive(Debug)]
pub(crate) struct PushQueue {
    jobs: Mutex<VecDeque<Job>>,
    notify: Notify,
    capacity: usize,
    stats: Arc<PushStats>,
    /// Uploads the worker dropped because the send gate was closed (task 15.7): the
    /// [`Pusher`] queues them again once the gate is open.
    gated: Mutex<HashSet<String>>,
}

impl PushQueue {
    pub(crate) fn new(capacity: usize, stats: Arc<PushStats>) -> Self {
        Self {
            jobs: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
            capacity: capacity.max(1),
            stats,
            gated: Mutex::new(HashSet::new()),
        }
    }

    /// The worker dropped the upload of `path` at the send gate.
    fn note_gated(&self, path: &str) {
        self.gated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_owned());
    }

    /// The uploads dropped at the send gate since the last call.
    fn take_gated(&self) -> HashSet<String> {
        std::mem::take(&mut *self.gated.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Queues `job` behind everything that waits. A playlist replaces an older waiting
    /// upload of the same file; when the queue is full the oldest waiting segment or
    /// deletion (else the oldest request) is dropped.
    pub(crate) fn push(&self, job: Job) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if job.playlist
            && let Some(at) = jobs.iter().position(|j| j.path == job.path)
        {
            // The newer playlist says it all: nothing is lost.
            jobs.remove(at);
        }
        while jobs.len() >= self.capacity {
            let at = jobs.iter().position(|j| !j.playlist).unwrap_or(0);
            jobs.remove(at);
            self.stats.drop_one();
        }
        jobs.push_back(job);
        self.stats.set_queued(jobs.len());
        drop(jobs);
        self.notify.notify_one();
    }

    fn pop(&self) -> Option<Job> {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let job = jobs.pop_front();
        self.stats.set_queued(jobs.len());
        job
    }

    /// Waits for the next request.
    async fn next(&self) -> Job {
        loop {
            // Register interest before looking, so a push in between is not missed.
            let notified = self.notify.notified();
            if let Some(job) = self.pop() {
                return job;
            }
            notified.await;
        }
    }
}

/// The `output.resolve` state of a worker: the binding, the refresh beside it and the wait
/// after a hook that gave no destination.
struct WorkerResolve {
    binding: Arc<PushBinding>,
    refresh: Refresh,
    /// The next request is the first of this run.
    first: bool,
    /// Consecutive failed attempts (the `attempt` of a request).
    failures: u32,
    /// No destination: the hook is not asked again before this; uploads fail with `reason`.
    wait: Option<(Instant, String)>,
    /// The pause after the next failure; doubles.
    pause: Duration,
}

/// What the worker uploads with next.
enum Step {
    Ready(Box<Uploader>),
    Failed(String),
    Gated,
    Cancelled,
}

/// First and longest pause before a hook that gave no destination is asked again.
const RESOLVE_PAUSE: Duration = Duration::from_secs(1);
const MAX_RESOLVE_PAUSE: Duration = Duration::from_secs(30);

impl WorkerResolve {
    fn new(binding: Arc<PushBinding>) -> Self {
        Self {
            binding,
            refresh: Refresh::default(),
            first: true,
            failures: 0,
            wait: None,
            pause: RESOLVE_PAUSE,
        }
    }

    /// Asks the hook (`start`, `reconnect` or `rejected`) and builds the client.
    async fn ask(
        &mut self,
        cfg: &PushConfig,
        cancel: &CancellationToken,
        gate: &SendGate,
        rejected: Option<u16>,
    ) -> Step {
        if rejected.is_none()
            && let Some((until, reason)) = &self.wait
        {
            if Instant::now() < *until {
                return Step::Failed(reason.clone());
            }
            self.wait = None;
        }
        let (reason, status) = match (self.first, rejected) {
            (_, Some(s)) => (OutputResolveReason::Rejected, Some(s)),
            (true, None) => (OutputResolveReason::Start, None),
            (false, None) => (OutputResolveReason::Reconnect, None),
        };
        let outcome = match self
            .binding
            .ask(cancel, gate, reason, self.failures, status)
            .await
        {
            Asked::Outcome(o) => o,
            Asked::Gated => return Step::Gated,
            Asked::Cancelled => return Step::Cancelled,
        };
        self.first = false;
        self.apply(cfg, &outcome, cancel, gate)
    }

    /// Builds the client for `outcome` and plans its refresh.
    fn apply(
        &mut self,
        cfg: &PushConfig,
        outcome: &OutputResolveOutcome,
        cancel: &CancellationToken,
        gate: &SendGate,
    ) -> Step {
        match uploader_for(cfg, outcome) {
            Ok((uploader, until)) => {
                self.wait = None;
                self.pause = RESOLVE_PAUSE;
                self.refresh
                    .plan(&self.binding, cancel, gate, Instant::now(), until);
                Step::Ready(Box::new(uploader))
            }
            Err(reason) => {
                self.refresh.stop();
                self.failures = self.failures.saturating_add(1);
                self.wait = Some((Instant::now() + self.pause, reason.clone()));
                self.pause = (self.pause * 2).min(MAX_RESOLVE_PAUSE);
                Step::Failed(reason)
            }
        }
    }
}

/// How the worker's uploader is set up: fixed (no `resolve`), or asked from the hook.
enum Destination {
    Fixed(Uploader),
    Resolved {
        state: Box<WorkerResolve>,
        /// `None` until the hook gave a usable answer.
        uploader: Option<Uploader>,
    },
}

async fn worker(
    cfg: PushConfig,
    mut destination: Destination,
    queue: Arc<PushQueue>,
    stats: Arc<PushStats>,
    cancel: CancellationToken,
    target: String,
    gate: SendGate,
) {
    loop {
        let job = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            job = queue.next() => job,
        };
        // The cluster fence of the output (task 15.7): nothing is uploaded while the gate is
        // closed, and an upload in progress is abandoned (its request dropped) when it closes.
        // A dropped upload is queued again by the pusher once the gate is open.
        if !gate.is_open() {
            stats.drop_one();
            queue.note_gated(&job.path);
            continue;
        }
        // `output.resolve`: a refresh that answered is swapped in between two jobs; the first
        // job of a run (and the first after the hook gave no destination) asks the hook.
        if let Destination::Resolved { state, uploader } = &mut destination {
            if let Some(outcome) = state.refresh.take() {
                match state.apply(&cfg, &outcome, &cancel, &gate) {
                    Step::Ready(u) => *uploader = Some(*u),
                    _ => *uploader = None,
                }
            }
            if uploader.is_none() {
                match state.ask(&cfg, &cancel, &gate, None).await {
                    Step::Ready(u) => *uploader = Some(*u),
                    Step::Failed(message) => {
                        tracing::warn!(target = %target, file = %job.path, "push failed: {message}");
                        stats.failure(&format!("{}: {message}", job.path));
                        continue;
                    }
                    Step::Gated => {
                        stats.drop_one();
                        queue.note_gated(&job.path);
                        continue;
                    }
                    Step::Cancelled => return,
                }
            }
        }
        let size = job.len() as u64;
        let mut retried = false;
        let result = loop {
            let uploader = match &destination {
                Destination::Fixed(u) => u,
                Destination::Resolved {
                    uploader: Some(u), ..
                } => u,
                Destination::Resolved { uploader: None, .. } => {
                    break Err("no destination".to_owned());
                }
            };
            let result = tokio::select! {
                r = uploader.run(&job, &cancel, &stats) => r,
                () = gate.closed_for(std::time::Duration::ZERO) => {
                    stats.drop_one();
                    queue.note_gated(&job.path);
                    break Ok(false);
                }
            };
            match result {
                Ok(()) => break Ok(true),
                // The destination refused the credentials: one `rejected` request, and the
                // job is tried once more with the new answer.
                Err(e) => match (&mut destination, e.rejected) {
                    (Destination::Resolved { state, uploader }, Some(status)) if !retried => {
                        retried = true;
                        match state.ask(&cfg, &cancel, &gate, Some(status)).await {
                            Step::Ready(u) => *uploader = Some(*u),
                            Step::Failed(reason) => {
                                *uploader = None;
                                break Err(format!("{} (the hook: {reason})", e.message));
                            }
                            Step::Gated => {
                                *uploader = None;
                                stats.drop_one();
                                queue.note_gated(&job.path);
                                break Ok(false);
                            }
                            Step::Cancelled => return,
                        }
                    }
                    _ => break Err(e.message),
                },
            }
        };
        match result {
            Ok(false) => {}
            Ok(true) => {
                if let Destination::Resolved { state, .. } = &mut destination {
                    state.failures = 0;
                }
                match job.kind {
                    JobKind::Put { .. } => {
                        stats.uploaded.inc();
                        stats.success(size);
                    }
                    JobKind::Delete => {
                        stats.deleted.inc();
                        stats.success(0);
                    }
                }
                stats.set_lag(job.queued.elapsed());
            }
            Err(message) => {
                if cancel.is_cancelled() {
                    return;
                }
                tracing::warn!(target = %target, file = %job.path, "push failed: {message}");
                stats.failure(&format!("{}: {message}", job.path));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// What an output offers for pushing

/// One file of an output, ready to upload.
#[derive(Debug, Clone)]
pub(crate) struct PushFile {
    /// Relative to the output's base path (`index.m3u8`, `video_1/17.m4s`).
    pub path: String,
    pub content_type: &'static str,
    /// The data in parts (zero-copy for TS segments).
    pub parts: Vec<Bytes>,
    /// A playlist or manifest: uploaded after the segments, every time the output changes.
    pub playlist: bool,
}

/// The files of a running HLS or DASH output.
pub(crate) trait PushSource {
    /// Changes whenever [`Self::push_files`] would return something new.
    fn push_fingerprint(&self) -> u64;
    /// Every file the output serves now: segments, init segments, keys, playlists. Empty
    /// while the output has nothing to serve.
    fn push_files(&self) -> Vec<PushFile>;
}

/// Hashes the parts of a fingerprint.
pub(crate) fn fingerprint(parts: &[u64]) -> u64 {
    // FNV-1a over the little-endian bytes: stable and cheap.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// What an HLS or DASH output task owns: it queues new files and runs the worker.
#[derive(Debug)]
pub(crate) struct Pusher {
    queue: Arc<PushQueue>,
    delete_old: bool,
    /// The segments (and other assets) queued once; forgotten when they leave the output.
    assets: HashSet<String>,
    /// The playlists last queued.
    playlists: HashSet<String>,
    last: Option<u64>,
    /// The send gate of the output (task 15.7): nothing is queued while it is closed.
    gate: SendGate,
    worker: JoinHandle<()>,
    _registration: PushRegistration,
}

impl Pusher {
    /// Resolves the configuration and starts the worker. Needs a tokio runtime.
    pub(crate) fn start(
        cfg: &PushConfig,
        registry: &PushRegistry,
        stream: &str,
        output: &str,
        stats: Arc<PushStats>,
        cancel: CancellationToken,
        gate: SendGate,
    ) -> Result<Self, String> {
        // Without `resolve` the configured secrets are resolved now (an error stops the
        // output); with it the worker asks the hook before the first upload.
        let destination = match cfg.binding() {
            None => Destination::Fixed(Uploader::new(cfg)?),
            Some(b) => Destination::Resolved {
                state: Box::new(WorkerResolve::new(Arc::clone(b))),
                uploader: None,
            },
        };
        // The configured destination: a resolved one is never shown.
        let target = Uploader::display_base(&cfg.url);
        let queue = Arc::new(PushQueue::new(cfg.queue, Arc::clone(&stats)));
        let registration = registry.register(stream, output, Arc::clone(&stats));
        tracing::info!(stream, output, target = %target, "pushing to a server over HTTP");
        let worker = tokio::spawn(worker(
            cfg.clone(),
            destination,
            Arc::clone(&queue),
            stats,
            cancel,
            target,
            gate.clone(),
        ));
        Ok(Self {
            queue,
            delete_old: cfg.delete_old,
            assets: HashSet::new(),
            playlists: HashSet::new(),
            last: None,
            gate,
            worker,
            _registration: registration,
        })
    }

    /// Queues what is new in `source` (and what must go), without waiting for the network.
    ///
    /// While the send gate is closed nothing is queued; once it is open again, what the
    /// worker dropped at the gate (and is still served) is queued again, so the destination
    /// is complete after the gate's pause: segments, init segments, keys.
    pub(crate) fn sync(&mut self, source: &dyn PushSource) {
        if !self.gate.is_open() {
            self.last = None;
            return;
        }
        let gated = self.queue.take_gated();
        if !gated.is_empty() {
            for path in &gated {
                self.assets.remove(path);
            }
            self.last = None;
        }
        let fp = source.push_fingerprint();
        if self.last == Some(fp) {
            return;
        }
        self.last = Some(fp);
        let files = source.push_files();
        let now = Instant::now();
        let job = |f: &PushFile| Job {
            path: f.path.clone(),
            kind: JobKind::Put {
                content_type: f.content_type,
                parts: f.parts.clone(),
            },
            playlist: f.playlist,
            queued: now,
        };
        // Segments first, in the order the output lists them, then the playlists that name
        // them: the worker takes the queue in order.
        let mut present: HashSet<&str> = HashSet::new();
        for f in files.iter().filter(|f| !f.playlist) {
            present.insert(&f.path);
            if self.assets.insert(f.path.clone()) {
                self.queue.push(job(f));
            }
        }
        let mut playlists: HashSet<String> = HashSet::new();
        for f in files.iter().filter(|f| f.playlist) {
            playlists.insert(f.path.clone());
            self.queue.push(job(f));
        }
        // Playlists that disappeared (an idle on-demand output) go before the segments.
        let gone_playlists: Vec<String> = self
            .playlists
            .iter()
            .filter(|p| !playlists.contains(*p))
            .cloned()
            .collect();
        let gone_assets: Vec<String> = self
            .assets
            .iter()
            .filter(|p| !present.contains(p.as_str()))
            .cloned()
            .collect();
        for path in gone_playlists
            .into_iter()
            .chain(gone_assets.iter().cloned())
        {
            if self.delete_old {
                self.queue.push(Job {
                    path,
                    kind: JobKind::Delete,
                    playlist: false,
                    queued: now,
                });
            }
        }
        for path in &gone_assets {
            self.assets.remove(path);
        }
        self.playlists = playlists;
    }
}

impl Drop for Pusher {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
