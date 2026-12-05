//! HTTP(S) MPEG-TS source: one long-running GET, reconnecting with backoff.
//!
//! With `mirrors` every reconnect goes to the best mirror that is up (see [`crate::fetch`]);
//! a failed connection counts against its mirror. In stable mode the reconnect starts after
//! 100 ms and backs off to at most 5 s (the stable source covers the gap and keeps the
//! output continuous across the reconnect).

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Once};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::HttpInput;
use gammity_core::repeat::{RetryLog, RetryNote};
use gammity_core::stable::FetchReport;
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_ts::aligner::{Aligned, TsAligner};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Url};

use crate::fetch::{Mirrors, POOL_IDLE, RotatingResolver, TCP_KEEPALIVE};
use crate::resolve::{Binding, GuardSlot, HttpResolving, Target, key_suffix, redirect_policy};
use crate::{AlignStats, AlignerSync, InputError};

/// Largest wait between two connection attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Smallest wait, so a `reconnect_delay_s` of 0 cannot spin.
const MIN_BACKOFF: Duration = Duration::from_millis(100);
/// Seconds without a byte before the connection counts as stalled, when `timeout_s` is unset.
const DEFAULT_STALL_S: u32 = 5;
/// Redirects followed per request (Security Considerations: at most 5).
const MAX_REDIRECTS: usize = 5;
/// First reconnect delay in stable mode.
const STABLE_BACKOFF: Duration = Duration::from_millis(100);
/// Longest reconnect delay in stable mode.
const STABLE_MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Counters of an HTTP source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct HttpStats {
    /// Connection attempts, successful or not.
    pub attempts: Counter,
    /// Responses that started streaming.
    pub connections: Counter,
    /// Connections that ended or could not be made (and were retried).
    pub disconnects: Counter,
    /// Body bytes received.
    pub bytes: Counter,
    /// TS alignment counters.
    pub align: AlignStats,
}

/// Creates HTTP-TS sources from an [`HttpInput`].
#[derive(Debug, Clone)]
pub struct HttpFactory {
    input: HttpInput,
    url: Url,
    mirrors: Vec<Url>,
    key: SourceKey,
    stats: Arc<HttpStats>,
    report: Arc<FetchReport>,
    t2mi: Option<(gammity_config::model::T2mi, Arc<gammity_core::T2miSlot>)>,
    /// The hook the address comes from (`resolve`).
    resolve: Option<Arc<Binding>>,
}

impl HttpFactory {
    /// Validates the input and builds the factory.
    ///
    /// Secrets in the headers are not resolved here but on every (re)start, so a changed
    /// environment variable is picked up at the next reconnect.
    pub fn new(input: &HttpInput) -> Result<Self, InputError> {
        let parse = |raw: &str| {
            let mut url =
                Url::parse(raw).map_err(|e| InputError::Invalid(format!("invalid URL: {e}")))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(InputError::Invalid(
                    "URL must be http:// or https://".into(),
                ));
            }
            url.set_fragment(None);
            Ok(url)
        };
        let url = parse(&input.url)?;
        let mirrors = input
            .mirrors
            .iter()
            .map(|m| parse(m))
            .collect::<Result<Vec<_>, _>>()?;
        install_crypto_provider();
        Ok(Self {
            key: key_of(&url, &mirrors, input),
            url,
            mirrors,
            input: input.clone(),
            stats: Arc::new(HttpStats::default()),
            report: FetchReport::new(),
            t2mi: input.t2mi.map(|t| (t, gammity_core::T2miSlot::new())),
            resolve: None,
        })
    }

    /// Binds the factory to the `resolve` hook of its input: every connection attempt asks
    /// `binding` for the address first.
    pub(crate) fn bind(mut self, binding: Arc<Binding>) -> Self {
        if let Some(r) = &self.input.resolve {
            self.key = SourceKey::new(format!("{}{}", self.key.as_str(), key_suffix(r)));
            self.resolve = Some(binding);
        }
        self
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<HttpStats> {
        Arc::clone(&self.stats)
    }
}

/// Key: the URL, plus a hash of whatever else changes the request. The headers may hold
/// credentials, so only a keyed hash ([`crate::secret_hasher`]) of the raw (unresolved)
/// values goes into the key. The URL itself may hold credentials too (`user:pass@`,
/// `?token=`): [`SourceKey::new`] keeps them out of the display form used by logs.
fn key_of(url: &Url, mirrors: &[Url], input: &HttpInput) -> SourceKey {
    let mut key = url.to_string();
    let mut hasher = crate::secret_hasher();
    let mut custom = false;
    for (name, value) in &input.headers {
        name.to_ascii_lowercase().hash(&mut hasher);
        value.raw().hash(&mut hasher);
        custom = true;
    }
    if let Some(ua) = &input.user_agent {
        ua.hash(&mut hasher);
        custom = true;
    }
    if !input.tls_verify {
        "insecure".hash(&mut hasher);
        custom = true;
    }
    for m in mirrors {
        m.as_str().hash(&mut hasher);
        custom = true;
    }
    if input.stable.is_some() {
        "stable".hash(&mut hasher);
        custom = true;
    }
    // A guarded input never shares a source with an unguarded one.
    if let Some(guard) = &input.guard {
        "guard".hash(&mut hasher);
        guard.allowed_hosts.hash(&mut hasher);
        custom = true;
    }
    if custom {
        key.push_str(&format!(" #{:016x}", hasher.finish()));
    }
    // After a space like the hash, so the display form keeps it.
    if let Some(t2mi) = &input.t2mi {
        key.push_str(&format!(" t2mi={}", t2mi.key()));
    }
    SourceKey::new(key)
}

/// reqwest needs a process-wide rustls crypto provider (feature `rustls-no-provider`); this
/// build uses `ring` so there is no C dependency.
pub(crate) fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Err means another component installed a provider first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl SourceFactory for HttpFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        let headers = resolve_headers(&self.input.headers)?;
        let user_agent = self
            .input
            .user_agent
            .clone()
            .unwrap_or_else(|| gammity_core::USER_AGENT.to_owned());
        // A bound input sends its configured headers only to addresses that may have them, so
        // they go per request. The DNS resolver and the redirects of a bound or guarded input
        // follow its guard (the target's, or the input's own `guard`).
        let guard = (self.resolve.is_some() || self.input.guard.is_some())
            .then(|| Arc::new(GuardSlot::new(self.input.guard.as_ref())));
        let (dns, redirect) = match &guard {
            None => (
                RotatingResolver::new(),
                reqwest::redirect::Policy::limited(MAX_REDIRECTS),
            ),
            Some(guard) => (
                RotatingResolver::guarded(Arc::clone(guard)),
                redirect_policy(MAX_REDIRECTS, Arc::clone(guard)),
            ),
        };
        let (headers, resolve) = match (&self.resolve, &guard) {
            (Some(binding), Some(guard)) => (
                HeaderMap::new(),
                Some(HttpResolving::new(
                    Arc::clone(binding),
                    Arc::clone(guard),
                    headers,
                )),
            ),
            _ => (headers, None),
        };
        let client = Client::builder()
            .user_agent(user_agent)
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(u64::from(
                self.input.connect_timeout_s.max(1),
            )))
            .read_timeout(Duration::from_secs(u64::from(
                self.input.timeout_s.unwrap_or(DEFAULT_STALL_S).max(1),
            )))
            .danger_accept_invalid_certs(!self.input.tls_verify)
            .pool_idle_timeout(POOL_IDLE)
            .tcp_keepalive(TCP_KEEPALIVE)
            .dns_resolver(dns)
            .redirect(redirect)
            .build()
            .map_err(|e| SourceError::Other(format!("cannot build HTTP client: {e}")))?;
        let stable = self.input.stable.is_some();
        let (base_delay, max_delay) = if stable {
            (STABLE_BACKOFF, STABLE_MAX_BACKOFF)
        } else {
            (
                Duration::from_secs(u64::from(self.input.reconnect_delay_s)).max(MIN_BACKOFF),
                MAX_BACKOFF,
            )
        };
        Ok(Box::new(HttpSource {
            client,
            mirrors: Mirrors::new(
                self.url.clone(),
                self.mirrors.clone(),
                Arc::clone(&self.report),
            ),
            base_delay,
            max_delay,
            stats: Arc::clone(&self.stats),
            report: Arc::clone(&self.report),
            reader: TsBodyReader::new(
                self.t2mi
                    .as_ref()
                    .map(|(t, slot)| gammity_core::T2miStage::new(t.pid, t.plp, Arc::clone(slot))),
            ),
            configured: (self.url.clone(), self.mirrors.clone()),
            resolve,
            guard,
        }))
    }

    fn t2mi_slot(&self) -> Option<Arc<gammity_core::T2miSlot>> {
        self.t2mi.as_ref().map(|(_, slot)| Arc::clone(slot))
    }

    fn fetch_report(&self) -> Option<Arc<FetchReport>> {
        Some(Arc::clone(&self.report))
    }

    fn resolve_report(&self) -> Option<Arc<gammity_core::ResolveReport>> {
        self.resolve.as_ref().map(|b| b.report())
    }
}

struct HttpSource {
    client: Client,
    mirrors: Mirrors,
    base_delay: Duration,
    max_delay: Duration,
    stats: Arc<HttpStats>,
    report: Arc<FetchReport>,
    reader: TsBodyReader,
    /// The configured URL and mirrors.
    configured: (Url, Vec<Url>),
    resolve: Option<HttpResolving>,
    /// The address guard of a bound or guarded input.
    guard: Option<Arc<GuardSlot>>,
}

/// How one connection ended.
enum Ended {
    Cancelled,
    /// `got_data` tells whether the connection delivered anything (resets the backoff);
    /// `status` is the HTTP status that refused the request.
    Lost {
        reason: String,
        got_data: bool,
        status: Option<u16>,
    },
}

#[async_trait]
impl Source for HttpSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut delay = self.base_delay;
        let mut retry_log = RetryLog::new();
        loop {
            ctx.set_status(SourceStatus::Connecting);
            self.stats.attempts.inc();
            let ended = match self.target(&ctx).await {
                Target::Cancelled => return Ok(()),
                Target::Unavailable(reason) => (
                    None,
                    Ended::Lost {
                        reason,
                        got_data: false,
                        status: None,
                    },
                ),
                Target::Ready(_) => {
                    let mirror = self.mirrors.best(tokio::time::Instant::now());
                    (Some(mirror), self.connection(&ctx, mirror).await)
                }
            };
            match ended {
                (_, Ended::Cancelled) => return Ok(()),
                (
                    mirror,
                    Ended::Lost {
                        reason,
                        got_data,
                        status,
                    },
                ) => {
                    self.stats.disconnects.inc();
                    self.report.reconnects.inc();
                    if let Some(r) = &mut self.resolve {
                        r.rejected = status.filter(|s| crate::resolve::http_rejects(*s));
                        r.failures = if got_data {
                            0
                        } else {
                            r.failures.saturating_add(1)
                        };
                    }
                    match mirror {
                        Some(mirror) if got_data => self.mirrors.success(mirror),
                        Some(mirror) => {
                            self.mirrors.failure(mirror, tokio::time::Instant::now());
                            self.report.retries.inc();
                        }
                        None => self.report.retries.inc(),
                    }
                    if got_data {
                        delay = self.base_delay;
                        retry_log.recovered();
                    }
                    match retry_log.failed(ctx.on_air(), std::time::Instant::now()) {
                        RetryNote::Lost => {
                            tracing::warn!(source = %ctx.key, "HTTP input lost ({reason}), retrying in {delay:?}");
                        }
                        RetryNote::Summary { attempts } => {
                            tracing::warn!(source = %ctx.key, "HTTP input still retrying ({reason}): {attempts} more failed attempts, retrying in {delay:?}");
                        }
                        RetryNote::Quiet => {
                            tracing::debug!(source = %ctx.key, "HTTP input unavailable ({reason}), retrying in {delay:?}");
                        }
                    }
                    ctx.set_status(SourceStatus::Failed { reason });
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Ok(()),
                        () = tokio::time::sleep(delay) => {}
                    }
                    delay = (delay * 2).min(self.max_delay.max(self.base_delay));
                }
            }
        }
    }
}

impl HttpSource {
    /// Asks the hook for the address of the next attempt (bound inputs only) and points the
    /// mirrors, the headers and the address guard at it.
    async fn target(&mut self, ctx: &SourceCtx) -> Target {
        match &mut self.resolve {
            None => Target::Ready(None),
            Some(r) => {
                r.next(&ctx.cancel, &mut self.mirrors, &self.configured)
                    .await
            }
        }
    }

    /// One connection: request, stream the body, until it ends, fails or is cancelled.
    async fn connection(&mut self, ctx: &SourceCtx, mirror: usize) -> Ended {
        let url = self.mirrors.url(mirror).clone();
        if self.guard.as_ref().is_some_and(|g| !g.allows_url(&url)) {
            return lost("address not allowed".to_owned(), false);
        }
        let mut request = self.client.get(url.clone());
        if let Some(r) = &self.resolve {
            request = request.headers(r.headers_for(&url));
        }
        let request = request.send();
        let mut response = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Ended::Cancelled,
            r = request => match r {
                Ok(r) => r,
                Err(e) => return lost(e.without_url().to_string(), false),
            },
        };
        if !response.status().is_success() {
            return Ended::Lost {
                reason: format!("HTTP status {}", response.status()),
                got_data: false,
                status: Some(response.status().as_u16()),
            };
        }

        self.stats.connections.inc();
        self.report.segments.inc();
        self.reader.reset();
        ctx.set_status(SourceStatus::Running);
        let mut got_data = false;
        loop {
            let next = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ended::Cancelled,
                r = response.chunk() => r,
            };
            match next {
                Ok(Some(bytes)) => {
                    got_data = true;
                    self.stats.bytes.add(bytes.len() as u64);
                    self.reader.feed(&bytes, ctx, &self.stats.align);
                }
                Ok(None) => return lost("connection closed by server".into(), got_data),
                Err(e) => return lost(e.without_url().to_string(), got_data),
            }
        }
    }
}

/// Turns the body of a transport stream download (one HTTP response, or a signed pull over
/// the gammity link) into aligned chunks on the source bus: finds the packet lock, optionally
/// takes the inner stream out of T2-MI, publishes zero-copy slices of the received bytes and
/// keeps the alignment counters. One implementation for every source that reads a TS from a
/// byte stream.
pub struct TsBodyReader {
    aligner: TsAligner,
    aligner_sync: AlignerSync,
    /// Decapsulates T2-MI before publishing; `None` without a `t2mi` setting.
    t2mi: Option<gammity_core::T2miStage>,
    /// Removes components before publishing (the `filter` of a `gammity` input).
    filter: Option<gammity_core::FilterState>,
}

impl std::fmt::Debug for TsBodyReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TsBodyReader")
    }
}

impl Default for TsBodyReader {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TsBodyReader {
    /// A reader that publishes the stream as it is, or (with `t2mi`) the inner stream of a
    /// T2-MI feed.
    #[must_use]
    pub fn new(t2mi: Option<gammity_core::T2miStage>) -> Self {
        Self {
            aligner: TsAligner::new(),
            aligner_sync: AlignerSync::default(),
            t2mi,
            filter: None,
        }
    }

    /// The reader with a component filter: what it publishes has been through `filter`.
    #[must_use]
    pub fn with_filter(
        mut self,
        filter: Option<std::sync::Arc<gammity_core::ComponentFilter>>,
    ) -> Self {
        self.filter = filter
            .filter(|f| !f.is_empty())
            .map(gammity_core::FilterState::new);
        self
    }

    /// Forgets the packet lock and the T2-MI state: the next bytes start a new download.
    pub fn reset(&mut self) {
        self.aligner.reset();
        if let Some(stage) = &mut self.t2mi {
            stage.reset();
        }
        if let Some(f) = &mut self.filter {
            // A new download is a new stream: learn its PAT/PMT again.
            *f = gammity_core::FilterState::new(std::sync::Arc::clone(f.filter()));
        }
    }

    /// Aligns `bytes` and publishes the packets they complete on the bus of `ctx`; the
    /// alignment counters go to `stats`.
    pub fn feed(&mut self, bytes: &Bytes, ctx: &SourceCtx, stats: &AlignStats) {
        let now = std::time::Instant::now();
        let t2mi = &mut self.t2mi;
        let filter = &mut self.filter;
        let mut publish = |chunk: TsChunk| match filter {
            Some(f) => f.apply(chunk, |c| ctx.publish(c)),
            None => ctx.publish(chunk),
        };
        self.aligner.push(bytes, |run| {
            if let Some(stage) = t2mi {
                stage.push_chunks(run.packets(), |inner| {
                    publish(TsChunk::new_unchecked(inner, now));
                });
                return;
            }
            let data = match run {
                Aligned::Input { offset, packets } => bytes.slice(offset..offset + packets.len()),
                Aligned::Carried(carried) => Bytes::copy_from_slice(carried),
            };
            publish(TsChunk::new_unchecked(data, now));
        });
        self.aligner_sync.sync(&self.aligner, stats);
    }
}

/// Resolves the secret values of configured request headers; the values are marked as
/// sensitive so they stay out of debug output.
pub(crate) fn resolve_headers(
    configured: &std::collections::BTreeMap<String, gammity_config::Secret>,
) -> Result<HeaderMap, SourceError> {
    let mut headers = HeaderMap::new();
    for (name, secret) in configured {
        let value = secret
            .resolve()
            .map_err(|e| SourceError::Other(format!("header `{name}`: {e}")))?;
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| SourceError::Other(format!("invalid header name `{name}`")))?;
        let mut value = HeaderValue::from_str(&value)
            .map_err(|_| SourceError::Other(format!("invalid value for header `{name}`")))?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(headers)
}

fn lost(reason: String, got_data: bool) -> Ended {
    Ended::Lost {
        reason,
        got_data,
        status: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(url: &str) -> HttpInput {
        serde_json::from_value(serde_json::json!({ "id": "h", "url": url })).unwrap()
    }

    #[test]
    fn key_drops_fragment_and_hides_secrets() {
        let a = HttpFactory::new(&input("http://example.test/a.ts#frag")).unwrap();
        assert_eq!(a.key().as_str(), "http://example.test/a.ts");

        let mut i = input("http://example.test/a.ts");
        i.headers.insert(
            "Authorization".into(),
            gammity_config::Secret::new("Bearer hunter2"),
        );
        let k = HttpFactory::new(&i).unwrap().key();
        assert!(k.as_str().starts_with("http://example.test/a.ts #"));
        assert!(!k.as_str().contains("hunter2"));
    }

    #[test]
    fn rejects_other_schemes() {
        assert!(HttpFactory::new(&input("ftp://example.test/a.ts")).is_err());
        assert!(HttpFactory::new(&input("not a url")).is_err());
    }

    #[test]
    fn unresolved_secret_is_an_error_not_a_panic() {
        let mut i = input("http://example.test/a.ts");
        i.headers.insert(
            "X-Token".into(),
            gammity_config::Secret::new("${env:GAMMITY_TEST_SURELY_UNSET}"),
        );
        let f = HttpFactory::new(&i).unwrap();
        assert!(f.create().is_err());
    }
}
