//! The `gammity` input (AD-72 point 6, task 15L.4): a stream of another gammity, pulled over
//! the signed link as a plain transport stream source.
//!
//! The input lives here and not in `gammity-input` because it speaks the peer protocol of
//! this crate; the byte-stream reading is the one of the HTTP-TS input
//! ([`gammity_input::TsBodyReader`]).
//!
//! **Providers and failover.** `from` lists the upstreams that provide the stream. A
//! [`ProviderResolver`] ranks them; the source stays with one while data flows and moves on
//!
//! - after `timeout_s` without data,
//! - when the connection ends or fails,
//! - when the provider withdraws the stream (its descriptor is `removed`) or goes off air
//!   while another provider is on air,
//! - when the stream turns out to loop back through this server.
//!
//! A provider that failed is not tried again for a growing pause (1 s doubling to 30 s), and
//! the source does **not** return to a higher-ranked provider while the current one works: a
//! provider is only left when it fails, so a flapping primary cannot make the stream flap.
//!
//! **Loops.** The descriptor of every stream lists the instance ids it passed through (`via`).
//! A provider whose stream already passed through this server, or through more than eight
//! servers, is never pulled from; when nothing else can be pulled the input fails with
//! `link_loop` and shows it in its status.

use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::model::{GammityInput, LinkPull, LinkUpstream};
use gammity_core::stats::Counter;
use gammity_core::{
    ProviderChoice, ProviderResolver, ProviderState, Source, SourceCtx, SourceError, SourceFactory,
    SourceKey, SourceStatus,
};
use gammity_input::{AlignStats, TsBodyReader};
use tokio::sync::watch;
use tokio::time::Instant;

use super::client::{NetStats, SrtPull, TsFeed};
use super::resolver::StandaloneResolver;
use super::state::{LinkState, provider_name};
use crate::dto::{LinkDescriptor, LinkSrtStats};
use crate::peer::client::FetchError;

/// Seconds without data before a provider counts as failed, when neither the input nor the
/// upstream says.
const DEFAULT_TIMEOUT_S: u32 = 10;
/// Shortest and longest pause before a provider that failed is tried again.
const COOLDOWN_MIN: Duration = Duration::from_secs(1);
const COOLDOWN_MAX: Duration = Duration::from_secs(30);

/// What the input shows of itself (`GET /api/v1/link`).
#[derive(Debug, Clone)]
pub struct GammityInfo {
    /// `idle`, `connecting`, `running` or `failed`.
    pub state: &'static str,
    /// Why it failed, or what it waits for.
    pub reason: Option<String>,
    /// The upstream it pulls from now.
    pub provider: Option<String>,
    /// How it pulls: `http` or `srt`.
    pub transport: &'static str,
    /// What decided the transport: `input`, `upstream`, or the config path of the cluster
    /// rule (`cluster.transport_rules[1]`, `cluster.transport`); none for plain HTTP-TS.
    pub transport_origin: Option<String>,
    /// Link statistics of the running SRT pull.
    pub srt: Option<LinkSrtStats>,
    /// The generation of the provider's descriptor when the pull started.
    pub generation: Option<u64>,
    /// The servers the stream passed through before this one, the provider's own last.
    pub via: Vec<String>,
}

/// Counters and state of one `gammity` input; they survive restarts of the source.
#[derive(Debug)]
pub struct GammityStats {
    /// Bytes received.
    pub bytes: Counter,
    /// Pulls that ended and were started again.
    pub reconnects: Counter,
    /// TS alignment counters.
    pub align: AlignStats,
    info: Mutex<GammityInfo>,
    /// The bitrate of the pull, measured without a lock on the packet path.
    rate: RateMeter,
}

/// A bitrate over windows of about a second, with atomics only.
#[derive(Debug)]
struct RateMeter {
    base: std::time::Instant,
    /// Milliseconds after `base` when the current window started.
    window_ms: AtomicU64,
    /// Bytes of the current window.
    bytes: AtomicU64,
    /// The bitrate of the last finished window, bit/s.
    last_bps: AtomicU64,
}

impl RateMeter {
    fn new() -> Self {
        Self {
            base: std::time::Instant::now(),
            window_ms: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            last_bps: AtomicU64::new(0),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn add(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
        let now = self.now_ms();
        let start = self.window_ms.load(Ordering::Relaxed);
        let elapsed = now.saturating_sub(start);
        // One caller closes the window; the others go on counting into the next one.
        if elapsed >= 1000
            && self
                .window_ms
                .compare_exchange(start, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let bytes = self.bytes.swap(0, Ordering::Relaxed);
            self.last_bps
                .store(bytes.saturating_mul(8000) / elapsed, Ordering::Relaxed);
        }
    }

    fn bps(&self) -> u64 {
        if self
            .now_ms()
            .saturating_sub(self.window_ms.load(Ordering::Relaxed))
            > 3000
        {
            0
        } else {
            self.last_bps.load(Ordering::Relaxed)
        }
    }
}

impl Default for GammityStats {
    fn default() -> Self {
        Self {
            bytes: Counter::default(),
            reconnects: Counter::default(),
            align: AlignStats::default(),
            rate: RateMeter::new(),
            info: Mutex::new(GammityInfo {
                state: "idle",
                reason: None,
                provider: None,
                transport: "http",
                transport_origin: None,
                srt: None,
                generation: None,
                via: Vec::new(),
            }),
        }
    }
}

impl GammityStats {
    fn guard(&self) -> MutexGuard<'_, GammityInfo> {
        self.info.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the input shows of itself.
    #[must_use]
    pub fn info(&self) -> GammityInfo {
        self.guard().clone()
    }

    /// Counts `n` bytes received for the bitrate.
    fn count(&self, n: usize) {
        self.bytes.add(n as u64);
        self.rate.add(n as u64);
    }

    /// The bitrate over the last measuring window, bit/s; 0 when nothing arrived for 3 s.
    #[must_use]
    pub fn bitrate_bps(&self) -> u64 {
        self.rate.bps()
    }

    fn set_state(&self, state: &'static str, reason: Option<String>) {
        let mut i = self.guard();
        i.state = state;
        i.reason = reason;
    }

    pub(crate) fn set_provider(&self, provider: &str, descriptor: Option<&LinkDescriptor>) {
        let mut i = self.guard();
        i.provider = Some(provider.to_owned());
        i.generation = descriptor.map(|d| d.generation);
        i.via = descriptor.map(|d| d.via.clone()).unwrap_or_default();
    }

    fn clear_provider(&self) {
        let mut i = self.guard();
        i.provider = None;
        i.generation = None;
        i.via.clear();
        i.srt = None;
    }

    /// What decided the transport of the pull that is starting.
    fn set_origin(&self, origin: Option<String>) {
        self.guard().transport_origin = origin;
    }

    /// The transport of the pull that is starting (`latency_ms` is the SRT latency asked for).
    fn set_transport(&self, transport: &'static str, latency_ms: Option<u32>) {
        let mut i = self.guard();
        i.transport = transport;
        i.srt = latency_ms.map(|latency_ms| LinkSrtStats {
            rtt_us: 0,
            lost: 0,
            retransmitted: 0,
            dropped: 0,
            latency_ms: Some(latency_ms),
        });
    }

    /// The statistics of the running SRT connection.
    fn set_net(&self, net: NetStats) {
        if let Some(srt) = self.guard().srt.as_mut() {
            srt.rtt_us = net.rtt_us;
            srt.lost = net.lost;
            srt.retransmitted = net.retransmitted;
            srt.dropped = net.dropped;
        }
    }
}

/// A hasher for secret values that go into a [`SourceKey`] as an identity token: keyed with
/// random bytes drawn once per process, so it reveals nothing about the secret.
fn secret_hasher() -> std::hash::DefaultHasher {
    static STATE: OnceLock<RandomState> = OnceLock::new();
    STATE.get_or_init(RandomState::new).build_hasher()
}

/// Creates the source of a `gammity` input.
pub struct GammityFactory {
    /// The id of the stream at the upstream.
    stream: String,
    providers: Vec<String>,
    timeout_s: Option<u32>,
    /// The input's own transport and SRT latency.
    transport: LinkPull,
    latency_ms: Option<u32>,
    key: SourceKey,
    state: LinkState,
    resolver: Arc<dyn ProviderResolver>,
    stats: Arc<GammityStats>,
    /// The input's component filter.
    filter: Option<Arc<gammity_core::ComponentFilter>>,
}

impl fmt::Debug for GammityFactory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GammityFactory")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl GammityFactory {
    /// The factory of `input` of the stream `own_stream`; `upstreams` is `link.upstreams` of
    /// the config being applied (an input's identity includes what its upstreams are, so a
    /// changed upstream restarts the source).
    #[must_use]
    pub fn new(
        own_stream: &str,
        input: &GammityInput,
        upstreams: &[LinkUpstream],
        state: &LinkState,
    ) -> Self {
        let providers = input.providers(own_stream);
        let stream = input.upstream_stream(own_stream).to_owned();
        let mut hasher = secret_hasher();
        for id in &providers {
            let inline = input.inline_upstream(own_stream);
            let spec = upstreams
                .iter()
                .find(|u| &u.id == id)
                .or(inline.as_ref().filter(|u| &u.id == id));
            match spec {
                Some(u) => {
                    u.id.hash(&mut hasher);
                    u.url.hash(&mut hasher);
                    u.peer.hash(&mut hasher);
                    u.audience().hash(&mut hasher);
                    u.key.raw().hash(&mut hasher);
                    u.previous_key.as_ref().map(|k| k.raw()).hash(&mut hasher);
                    u.transport.as_str().hash(&mut hasher);
                    u.srt_latency_ms.hash(&mut hasher);
                    u.allow_plaintext.hash(&mut hasher);
                    u.ca.hash(&mut hasher);
                    u.enabled.hash(&mut hasher);
                }
                None => id.hash(&mut hasher),
            }
        }
        input.timeout_s.hash(&mut hasher);
        input.transport.as_str().hash(&mut hasher);
        input.latency_ms.hash(&mut hasher);
        input.stage.hash(&mut hasher);
        // Two inputs with different filters are different sources.
        let filter = gammity_output::filter::component_filter(&input.filter);
        filter.as_ref().map(|f| f.fingerprint()).hash(&mut hasher);
        let shown: Vec<String> = providers
            .iter()
            .map(|p| p.trim_start_matches('@').replace('/', ":"))
            .collect();
        let key = SourceKey::new(format!(
            "gammity://{}/{stream} #{:016x}",
            shown.join(","),
            hasher.finish()
        ));
        let config = state.config();
        // The input shows its providers with the cluster groups replaced by their nodes.
        let shown_providers = input.providers_in(own_stream, &config);
        // A `from` that names cluster nodes or groups is ranked from the cluster view (task
        // 15.4); everything else by the standalone resolver.
        let resolver: Arc<dyn ProviderResolver> = match state.cluster() {
            Some(cluster) if input.names_cluster(&config) => {
                Arc::new(crate::cluster::resolver::ClusterResolver::new(
                    cluster.clone(),
                    state.clone(),
                    input.stage.clone(),
                ))
            }
            _ => Arc::new(StandaloneResolver::new(state.clone())),
        };
        let stats = state.input_stats(
            own_stream,
            &input.id,
            &stream,
            &shown_providers,
            &providers,
            Some(Arc::downgrade(&resolver)),
        );
        Self {
            stream,
            providers,
            timeout_s: input.timeout_s,
            transport: input.transport,
            latency_ms: input.latency_ms,
            key,
            state: state.clone(),
            resolver,
            stats,
            filter,
        }
    }

    /// Counters and state shared by every source this factory creates.
    #[must_use]
    pub fn stats(&self) -> Arc<GammityStats> {
        Arc::clone(&self.stats)
    }

    /// The factory with another resolver (the cluster's, or a test's).
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn ProviderResolver>) -> Self {
        self.resolver = resolver;
        self
    }
}

impl SourceFactory for GammityFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(GammitySource {
            stream: self.stream.clone(),
            providers: self.providers.clone(),
            timeout_s: self.timeout_s,
            transport: self.transport,
            latency_ms: self.latency_ms,
            state: self.state.clone(),
            resolver: Arc::clone(&self.resolver),
            stats: Arc::clone(&self.stats),
            reader: TsBodyReader::default().with_filter(self.filter.clone()),
            fails: HashMap::new(),
        }))
    }
}

/// Which transport a pull uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pull {
    Http,
    Srt,
}

/// What a pull is planned to be: see [`GammitySource::plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    pull: Pull,
    latency_ms: Option<u32>,
    origin: Option<String>,
}

/// SRT latency in milliseconds when nothing asks for one.
const DEFAULT_SRT_LATENCY_MS: u32 = 200;

/// The transport of a pull: the input's own choice, else the upstream entry's, else HTTP-TS
/// (`auto` never picks SRT by itself).
fn choose_transport(input: LinkPull, upstream: LinkPull) -> Pull {
    match (input, upstream) {
        (LinkPull::Srt, _) | (LinkPull::Auto, LinkPull::Srt) => Pull::Srt,
        _ => Pull::Http,
    }
}

/// The SRT latency of a pull: the largest of what the input, the upstream entry and the
/// publisher's offer ask for (200 ms when none does), within what SRT accepts.
fn srt_latency_ms(input: Option<u32>, upstream: Option<u32>, offered: Option<u32>) -> u32 {
    [input, upstream, offered]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(DEFAULT_SRT_LATENCY_MS)
        .clamp(20, 10_000)
}

/// What a descriptor offers for a pull over SRT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SrtOffer {
    /// The publisher's UDP port.
    port: u16,
    /// The latency it suggests (its offer, else its hint).
    latency_ms: Option<u32>,
    /// The stream's own SRT output (`srt_output`), not the listener of the link.
    via_output: bool,
    /// The link SRT passphrase is needed.
    passphrase: bool,
}

/// The SRT offer of a descriptor: the listener of the link (`srt`) when offered, else the
/// stream's own SRT output (`srt_output`).
fn srt_offer(descriptor: &LinkDescriptor) -> Option<SrtOffer> {
    let offer = ["srt", "srt_output"]
        .iter()
        .find_map(|kind| descriptor.transports.iter().find(|t| t.kind == *kind))?;
    let hint = descriptor.hints.as_ref().map(|h| h.srt_latency_ms);
    Some(SrtOffer {
        port: offer.port?,
        latency_ms: offer.latency_ms.or(hint),
        via_output: offer.kind == "srt_output",
        passphrase: offer.passphrase == Some(true),
    })
}

/// Whether the publisher pulls this stream over HTTP-TS when SRT is asked for: it offers SRT
/// through its streams' own SRT outputs and this stream has none.
fn srt_falls_back_to_http(descriptor: &LinkDescriptor) -> bool {
    descriptor
        .hints
        .as_ref()
        .is_some_and(|h| h.srt_http_fallback)
}

/// A provider that failed: when it may be tried again.
#[derive(Debug, Clone, Copy)]
struct Fail {
    count: u32,
    until: Instant,
}

/// The pause before a provider that failed `count` times in a row is tried again.
fn cooldown(count: u32) -> Duration {
    COOLDOWN_MIN
        .saturating_mul(1u32 << count.saturating_sub(1).min(5))
        .min(COOLDOWN_MAX)
}

/// How a pull from one provider ended.
enum Pulled {
    Cancelled,
    /// The resolver says the stream should come from elsewhere.
    Moved,
    /// The transport the config asks for changed (a cluster rule): the same provider is
    /// pulled again, over the new transport.
    Retransported,
    Failed {
        reason: String,
        got_data: bool,
    },
}

struct GammitySource {
    stream: String,
    providers: Vec<String>,
    timeout_s: Option<u32>,
    transport: LinkPull,
    latency_ms: Option<u32>,
    state: LinkState,
    resolver: Arc<dyn ProviderResolver>,
    stats: Arc<GammityStats>,
    reader: TsBodyReader,
    fails: HashMap<String, Fail>,
}

/// A failure of a request, in words.
fn describe(e: &FetchError) -> String {
    match e {
        FetchError::Refused(code) => format!("refused by the upstream ({code})"),
        FetchError::BadSignature => "the answer is not signed by the upstream".to_owned(),
        FetchError::Busy => "the upstream is busy".to_owned(),
        FetchError::Unreachable(reason) => reason.clone(),
    }
}

/// What the input waits for, when it has nothing to pull from.
fn waiting_reason(ranked: &[ProviderChoice]) -> String {
    if ranked.is_empty() {
        return "no upstream to pull from".to_owned();
    }
    if let Some(looped) = ranked.iter().find(|c| c.state == ProviderState::Loop) {
        return format!(
            "link_loop: the stream from {} already passed through this server",
            looped.provider
        );
    }
    ranked
        .iter()
        .map(|c| {
            let p = &c.provider;
            match &c.state {
                ProviderState::Ready => format!("{p}: waiting before trying again"),
                ProviderState::Standby => format!("{p}: the stream is off air"),
                ProviderState::Pending => format!("{p}: waiting for the upstream"),
                ProviderState::Down(e) => format!("{p}: {e}"),
                ProviderState::Unauthorized => format!("{p}: unauthorized"),
                ProviderState::Incompatible => format!("{p}: incompatible protocol"),
                ProviderState::Missing => format!("{p}: does not offer the stream"),
                other => format!("{p}: {}", provider_name(other)),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

impl GammitySource {
    fn set_status(&self, ctx: &SourceCtx, status: SourceStatus) {
        match &status {
            SourceStatus::Idle => self.stats.set_state("idle", None),
            SourceStatus::Connecting => self.stats.set_state("connecting", None),
            SourceStatus::Running => self.stats.set_state("running", None),
            SourceStatus::Failed { reason } => self.stats.set_state("failed", Some(reason.clone())),
            _ => {}
        }
        ctx.set_status(status);
    }

    /// The seconds without data that end a pull, and how long the answer may take to start.
    fn timeouts(&self, descriptor: Option<&LinkDescriptor>) -> (Duration, Duration) {
        let hints = descriptor.and_then(|d| d.hints.as_ref());
        let start = u64::from(hints.map_or(0, |h| h.start_s));
        let idle = match self.timeout_s {
            Some(t) => u64::from(t),
            None => {
                u64::from(hints.map_or(DEFAULT_TIMEOUT_S, |h| h.timeout_s.max(1))).max(start + 5)
            }
        };
        (
            Duration::from_secs(idle),
            Duration::from_secs(idle.max(start + 5)),
        )
    }

    /// Whether the pull from `provider` should end because the stream should come from
    /// elsewhere: the provider withdrew it or the stream loops back, or it is off air while
    /// another provider is ready.
    fn should_leave(&self, provider: &str, fails: &HashMap<String, Fail>) -> bool {
        let ranked = self.resolver.rank(&self.stream, &self.providers);
        let Some(current) = ranked.iter().find(|c| c.provider == provider) else {
            return true;
        };
        if self
            .resolver
            .should_move(&self.stream, &self.providers, provider)
        {
            return true;
        }
        match current.state {
            ProviderState::Missing | ProviderState::Loop => true,
            ProviderState::Standby => {
                let now = Instant::now();
                ranked.iter().any(|c| {
                    c.state == ProviderState::Ready
                        && c.provider != provider
                        && fails.get(&c.provider).is_none_or(|f| f.until <= now)
                })
            }
            _ => false,
        }
    }

    /// The transport of a pull from `provider`, the SRT latency the settings ask for and what
    /// decided: the input's own `transport`, else the resolver's say (the cluster's rules for
    /// the hop to a node), else the upstream entry's.
    fn plan(&self, provider: &str, spec: &LinkUpstream) -> Plan {
        let hint = self.resolver.pull_hint(provider);
        let upstream = match &hint {
            Some(h) if h.srt => LinkPull::Srt,
            Some(_) => LinkPull::Http,
            None => spec.transport,
        };
        let latency_ms = hint
            .as_ref()
            .and_then(|h| h.latency_ms)
            .or(spec.srt_latency_ms);
        let origin = if self.transport != LinkPull::Auto {
            Some("input".to_owned())
        } else if let Some(h) = hint {
            Some(h.origin)
        } else {
            (spec.transport != LinkPull::Auto).then(|| "upstream".to_owned())
        };
        Plan {
            pull: choose_transport(self.transport, upstream),
            latency_ms,
            origin,
        }
    }

    /// One pull from `provider`, until it ends, fails or is cancelled.
    async fn pull(
        &mut self,
        provider: &str,
        ctx: &SourceCtx,
        changes: &mut watch::Receiver<u64>,
    ) -> Pulled {
        let failed = |reason: String, got_data: bool| Pulled::Failed { reason, got_data };
        let Some(upstream) = self.state.upstream(provider) else {
            return failed("the upstream is not configured".to_owned(), false);
        };
        let Some(api) = upstream.api() else {
            return failed("the upstream is not connected".to_owned(), false);
        };
        let descriptor = upstream.descriptor(&self.stream);
        let (idle, head) = self.timeouts(descriptor.as_deref());
        self.stats.set_provider(provider, descriptor.as_deref());
        self.set_status(ctx, SourceStatus::Connecting);
        let plan = self.plan(provider, upstream.spec());
        let pull = plan.pull;
        self.stats.set_origin(plan.origin.clone());
        let opened = match pull {
            Pull::Http => {
                self.stats.set_transport("http", None);
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => return Pulled::Cancelled,
                    r = api.open_ts(&self.stream, head, idle + Duration::from_secs(5)) => r,
                }
            }
            Pull::Srt
                if descriptor
                    .as_deref()
                    .is_some_and(|d| srt_offer(d).is_none() && srt_falls_back_to_http(d)) =>
            {
                // The publisher offers SRT only through its streams' own SRT outputs and this
                // stream has none: it says to take HTTP-TS.
                self.stats.set_transport("http", None);
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => return Pulled::Cancelled,
                    r = api.open_ts(&self.stream, head, idle + Duration::from_secs(5)) => r,
                }
            }
            Pull::Srt => {
                // An explicit `srt` never silently becomes HTTP: the provider fails, and the
                // next one (or a backup input) takes over.
                self.stats.set_transport("srt", None);
                let Some(offer) = descriptor.as_deref().and_then(srt_offer) else {
                    return failed(
                        "the upstream does not offer SRT for this stream (its link.srt is off, or its link output offers HTTP only)"
                            .to_owned(),
                        false,
                    );
                };
                // The link SRT passphrase: the upstream entry's, else this server's own (the
                // one of the cluster). The descriptor only says that one is needed.
                let passphrase = if offer.passphrase {
                    let own = self.state.config();
                    let found =
                        super::serve_srt::link_srt_passphrase(&upstream.spec().srt_passphrase)
                            .or_else(|| {
                                super::serve_srt::link_srt_passphrase(&own.link.srt_passphrase)
                            });
                    if found.is_none() {
                        return failed(
                            "the upstream's SRT needs its link SRT passphrase: set srt_passphrase on the upstream (or link.srt_passphrase of the cluster)"
                                .to_owned(),
                            false,
                        );
                    }
                    found
                } else {
                    None
                };
                // The port the publisher announces, unless the upstream entry names the one
                // its link listener is reached at (a port forward).
                let port = if offer.via_output {
                    offer.port
                } else {
                    upstream.spec().srt_port.unwrap_or(offer.port)
                };
                let latency_ms = srt_latency_ms(self.latency_ms, plan.latency_ms, offer.latency_ms);
                self.stats.set_transport("srt", Some(latency_ms));
                let request = SrtPull {
                    port,
                    latency: Duration::from_millis(u64::from(latency_ms)),
                    head,
                    via_output: offer.via_output,
                    passphrase,
                };
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => return Pulled::Cancelled,
                    r = api.open_srt(&self.stream, &request) => r,
                }
            }
        };
        let mut feed: Box<dyn TsFeed> = match opened {
            Ok(feed) => feed,
            Err(e) => return failed(describe(&e), false),
        };
        self.reader.reset();
        self.set_status(ctx, SourceStatus::Running);
        let mut got_data = false;
        let mut watching = true;
        let mut deadline = Instant::now() + idle;
        let mut net = tokio::time::interval(Duration::from_secs(1));
        net.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Pulled::Cancelled,
                () = tokio::time::sleep_until(deadline) => {
                    return failed(format!("no data for {} s", idle.as_secs()), got_data);
                }
                _ = net.tick() => {
                    if pull == Pull::Srt && let Some(stats) = feed.net_stats() {
                        self.stats.set_net(stats);
                    }
                    // A rule of the cluster may have changed under a running pull: only a
                    // pull whose own transport or latency changed is restarted.
                    let now = self.plan(provider, upstream.spec());
                    if now.pull != plan.pull || now.latency_ms != plan.latency_ms {
                        return Pulled::Retransported;
                    }
                }
                changed = changes.changed(), if watching => {
                    if changed.is_err() {
                        watching = false;
                    } else if self.should_leave(provider, &self.fails) {
                        return Pulled::Moved;
                    }
                }
                next = feed.next_chunk() => match next {
                    Ok(Some(bytes)) => {
                        if !got_data {
                            self.resolver.pulled(&self.stream, provider);
                        }
                        got_data = true;
                        deadline = Instant::now() + idle;
                        self.stats.count(bytes.len());
                        self.reader.feed(&bytes, ctx, &self.stats.align);
                    }
                    Ok(None) => {
                        return failed("the upstream ended the stream".to_owned(), got_data);
                    }
                    Err(e) => return failed(describe(&e), got_data),
                },
            }
        }
    }
}

#[async_trait]
impl Source for GammitySource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut changes = self.resolver.changes();
        let mut last_logged: Option<String> = None;
        loop {
            if ctx.cancel.is_cancelled() {
                return Ok(());
            }
            changes.borrow_and_update();
            let ranked = self.resolver.rank(&self.stream, &self.providers);
            let now = Instant::now();
            let pick = ranked.iter().find(|c| {
                c.state == ProviderState::Ready
                    && self.fails.get(&c.provider).is_none_or(|f| f.until <= now)
            });
            if let Some(choice) = pick {
                let provider = choice.provider.clone();
                match self.pull(&provider, &ctx, &mut changes).await {
                    Pulled::Cancelled => return Ok(()),
                    Pulled::Retransported => {
                        self.stats.reconnects.inc();
                        self.stats.clear_provider();
                        tracing::info!(
                            source = %ctx.key,
                            "the transport asked for changed, pulling from {provider} again"
                        );
                    }
                    Pulled::Moved => {
                        self.stats.reconnects.inc();
                        self.stats.clear_provider();
                        tracing::info!(
                            source = %ctx.key,
                            "link provider {provider} withdrew the stream, moving on"
                        );
                    }
                    Pulled::Failed { reason, got_data } => {
                        let fail = self.fails.entry(provider.clone()).or_insert(Fail {
                            count: 0,
                            until: now,
                        });
                        fail.count = if got_data { 1 } else { fail.count + 1 };
                        fail.until = Instant::now() + cooldown(fail.count);
                        self.stats.reconnects.inc();
                        self.stats.clear_provider();
                        let line = format!("{provider}: {reason}");
                        if last_logged.as_deref() != Some(line.as_str()) || got_data {
                            crate::link::source::note(&ctx, &line);
                            last_logged = Some(line);
                        }
                        self.set_status(
                            &ctx,
                            SourceStatus::Failed {
                                reason: format!("{provider}: {reason}"),
                            },
                        );
                    }
                }
                continue;
            }
            // Nothing to pull from right now: say why, and wait for a change, the end of a
            // pause, or the end of the input.
            let reason = waiting_reason(&ranked);
            if last_logged.as_deref() != Some(reason.as_str()) {
                crate::link::source::note(&ctx, &reason);
                last_logged = Some(reason.clone());
            }
            self.set_status(&ctx, SourceStatus::Failed { reason });
            let next_try = ranked
                .iter()
                .filter(|c| c.state == ProviderState::Ready)
                .filter_map(|c| self.fails.get(&c.provider).map(|f| f.until))
                .min();
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                changed = changes.changed() => {
                    if changed.is_err() {
                        // The state is gone: nothing can change any more.
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
                () = async {
                    match next_try {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
    }
}

/// Logs a line about the input: a warning while it is on air, else debug.
fn note(ctx: &SourceCtx, line: &str) {
    if ctx.on_air() {
        tracing::warn!(source = %ctx.key, "gammity input: {line}");
    } else {
        tracing::debug!(source = %ctx.key, "gammity input: {line}");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use gammity_config::ConfigStore;

    use super::*;

    #[test]
    fn auto_never_picks_srt_by_itself_and_the_input_wins_over_the_upstream() {
        use LinkPull::{Auto, Http, Srt};
        assert_eq!(choose_transport(Auto, Auto), Pull::Http);
        assert_eq!(choose_transport(Auto, Http), Pull::Http);
        assert_eq!(choose_transport(Auto, Srt), Pull::Srt);
        assert_eq!(choose_transport(Srt, Auto), Pull::Srt);
        assert_eq!(choose_transport(Srt, Http), Pull::Srt);
        assert_eq!(choose_transport(Http, Srt), Pull::Http);
    }

    #[test]
    fn the_srt_latency_is_the_largest_ask_within_what_srt_takes() {
        assert_eq!(srt_latency_ms(None, None, None), 200);
        assert_eq!(srt_latency_ms(Some(500), Some(300), Some(200)), 500);
        assert_eq!(srt_latency_ms(Some(100), None, Some(250)), 250);
        assert_eq!(srt_latency_ms(None, Some(400), None), 400);
        assert_eq!(srt_latency_ms(Some(5), None, None), 20);
        assert_eq!(srt_latency_ms(Some(60_000), None, None), 10_000);
    }

    #[test]
    fn the_srt_offer_comes_from_the_descriptor() {
        let offer = |kind: &str, port: Option<u16>, passphrase: Option<bool>| {
            crate::dto::LinkTransportOffer {
                kind: kind.into(),
                path: None,
                port,
                latency_ms: Some(250),
                passphrase,
            }
        };
        let mut d = LinkDescriptor::default();
        assert_eq!(srt_offer(&d), None);
        d.transports.push(crate::dto::LinkTransportOffer {
            kind: "http_ts".into(),
            path: Some("/link/v1/streams/ch1/ts".into()),
            ..crate::dto::LinkTransportOffer::default()
        });
        assert_eq!(srt_offer(&d), None, "no srt entry");
        assert!(!srt_falls_back_to_http(&d));
        // The stream's own SRT output: an ordinary caller, with the link passphrase if needed.
        d.transports
            .push(offer("srt_output", Some(9002), Some(true)));
        assert_eq!(
            srt_offer(&d),
            Some(SrtOffer {
                port: 9002,
                latency_ms: Some(250),
                via_output: true,
                passphrase: true
            })
        );
        // The listener of the link wins.
        d.transports.push(offer("srt", Some(9001), None));
        assert_eq!(
            srt_offer(&d),
            Some(SrtOffer {
                port: 9001,
                latency_ms: Some(250),
                via_output: false,
                passphrase: false
            })
        );
        d.transports[2].port = None;
        assert_eq!(srt_offer(&d), None, "an offer without a port is no offer");
        // No SRT at all, and the publisher says to take HTTP-TS.
        d.transports.truncate(1);
        d.hints = Some(crate::dto::LinkHints {
            srt_http_fallback: true,
            ..crate::dto::LinkHints::default()
        });
        assert!(srt_offer(&d).is_none() && srt_falls_back_to_http(&d));
    }

    #[test]
    fn the_pause_before_trying_a_provider_again_doubles_to_a_cap() {
        let pauses: Vec<u64> = (1..=8).map(|n| cooldown(n).as_secs()).collect();
        assert_eq!(pauses, vec![1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn the_idle_timeout_follows_the_input_then_the_hints_then_the_default() {
        let mut source = GammitySource {
            stream: "ch1".into(),
            providers: vec![],
            timeout_s: None,
            transport: LinkPull::Auto,
            latency_ms: None,
            state: dummy_state(),
            resolver: Arc::new(NoResolver),
            stats: Arc::default(),
            reader: TsBodyReader::default(),
            fails: HashMap::new(),
        };
        let secs = |s: &GammitySource, d: Option<&LinkDescriptor>| {
            let (idle, head) = s.timeouts(d);
            (idle.as_secs(), head.as_secs())
        };
        assert_eq!(secs(&source, None), (10, 10));
        let mut d = descriptor("ch1", 1, true, &[]);
        d.hints = Some(crate::dto::LinkHints {
            timeout_s: 7,
            start_s: 0,
            ..crate::dto::LinkHints::default()
        });
        assert_eq!(secs(&source, Some(&d)), (7, 7));
        d.hints.as_mut().unwrap().start_s = 10;
        assert_eq!(secs(&source, Some(&d)), (15, 15), "never below start + 5");
        source.timeout_s = Some(3);
        assert_eq!(
            secs(&source, Some(&d)),
            (3, 15),
            "local wins, the head still waits"
        );
    }

    #[derive(Debug)]
    struct NoResolver;

    impl ProviderResolver for NoResolver {
        fn rank(&self, _: &str, _: &[String]) -> Vec<ProviderChoice> {
            Vec::new()
        }

        fn changes(&self) -> watch::Receiver<u64> {
            watch::channel(0).1
        }
    }

    fn dummy_state() -> LinkState {
        // One directory per call: tests run in parallel and must not read a half-written file.
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-link-src-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        std::fs::write(&path, r#"{ "version": 1 }"#).unwrap();
        let store = ConfigStore::open(&path).unwrap();
        LinkState::new(
            store.clone(),
            Arc::new(crate::link::InstanceCell::new(store)),
        )
    }

    #[test]
    fn the_source_key_names_the_providers_and_hides_the_keys() {
        let state = dummy_state();
        let input: GammityInput =
            serde_json::from_str(r#"{ "id": "g", "from": ["hq", "hq2"], "stream": "news" }"#)
                .unwrap();
        let upstream = |id: &str, key: &str| -> LinkUpstream {
            serde_json::from_str(&format!(
                r#"{{ "id": "{id}", "url": "https://{id}.example.net", "peer": "e", "key": "{key}" }}"#
            ))
            .unwrap()
        };
        let a = [
            upstream("hq", "0123456789abcdef0123456789abcdef"),
            upstream("hq2", "0123456789abcdef0123456789abcdef"),
        ];
        let k1 = GammityFactory::new("ch1", &input, &a, &state).key();
        assert!(
            k1.to_string().starts_with("gammity://hq,hq2/news #"),
            "{k1}"
        );
        assert!(!k1.to_string().contains("0123456789abcdef"));
        // The same config: one shared source; another key or url: another source.
        assert_eq!(GammityFactory::new("ch1", &input, &a, &state).key(), k1);
        let b = [
            upstream("hq", "fedcba9876543210fedcba9876543210"),
            upstream("hq2", "0123456789abcdef0123456789abcdef"),
        ];
        assert_ne!(GammityFactory::new("ch1", &input, &b, &state).key(), k1);
        // The inline form names its anonymous upstream.
        let inline: GammityInput = serde_json::from_str(
            r#"{ "id": "i", "url": "https://x.example.net", "peer": "e", "key": "0123456789abcdef0123456789abcdef" }"#,
        )
        .unwrap();
        let k = GammityFactory::new("ch1", &inline, &[], &state).key();
        assert!(k.to_string().starts_with("gammity://ch1:i/ch1 #"), "{k}");
    }

    // ---- failover, on paused time, against fake upstreams -----------------------------

    use axum::body::Bytes;
    use gammity_core::{Demand, RegistryConfig, SourceRegistry, TaskTracker, TsChunk};

    use crate::link::state::testing::{Fake, descriptor, hello, test_state};

    /// 60 packets on `pid`.
    fn ts(pid: u16, first: u64) -> Bytes {
        let mut v = Vec::new();
        for i in 0..60 {
            v.extend_from_slice(&gammity_core::mock::packet(pid, first + i));
        }
        Bytes::from(v)
    }

    fn pid_of(chunk: &TsChunk) -> u16 {
        let b = chunk.data();
        (u16::from(b[1] & 0x1F) << 8) | u16::from(b[2])
    }

    const HQ: u16 = 0x100;
    const HQ2: u16 = 0x200;

    /// A running source over the `ch1` input of `state`, and the fakes behind it.
    struct Rig {
        sub: gammity_core::SourceSubscription,
        stats: Arc<GammityStats>,
        hq: Arc<Fake>,
        hq2: Arc<Fake>,
        state: LinkState,
        _registry: SourceRegistry,
    }

    async fn settle() {
        for _ in 0..30 {
            tokio::task::yield_now().await;
        }
    }

    /// Both upstreams up with `ch1` on air; the scripts add the feeds.
    async fn rig(input_extra: &str, script: impl FnOnce(&Fake, &Fake)) -> Rig {
        let (state, connector) = test_state(input_extra);
        let hq = connector.fake("hq");
        let hq2 = connector.fake("hq2");
        for fake in [&hq, &hq2] {
            let mut s = fake.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 1, true, &["origin"]));
        }
        script(&hq, &hq2);
        settle().await;
        let config = state.inner_store_config();
        let Input::Gammity(input) = &config.streams[0].inputs[0] else {
            panic!("a gammity input")
        };
        let factory = GammityFactory::new("ch1", input, &config.link.upstreams, &state);
        let stats = factory.stats();
        let registry = SourceRegistry::with_config(TaskTracker::new(), RegistryConfig::default());
        let sub = registry
            .subscribe(
                &(Arc::new(factory) as Arc<dyn SourceFactory>),
                Demand::all(),
            )
            .unwrap();
        Rig {
            sub,
            stats,
            hq,
            hq2,
            state,
            _registry: registry,
        }
    }

    impl Rig {
        /// The pid of the next chunk on the bus.
        async fn next_pid(&mut self) -> u16 {
            let chunk = tokio::time::timeout(Duration::from_secs(120), self.sub.rx().recv())
                .await
                .expect("a chunk in time")
                .expect("the bus is open");
            pid_of(&chunk)
        }
    }

    use gammity_config::model::Input;

    #[tokio::test(start_paused = true)]
    async fn a_plain_pull_publishes_the_stream_and_names_the_provider() {
        let mut rig = rig("", |hq, _| {
            hq.script
                .lock()
                .unwrap()
                .ts
                .entry("ch1".into())
                .or_default()
                .push_back(vec![Ok(Some(ts(HQ, 0)))]);
        })
        .await;
        assert_eq!(rig.next_pid().await, HQ);
        let info = rig.stats.info();
        assert_eq!(info.state, "running");
        assert_eq!(info.provider.as_deref(), Some("hq"));
        assert_eq!(info.via, vec!["origin".to_owned()]);
        assert_eq!(rig.stats.bytes.get(), 60 * 188);
        // The overview names the provider and ranks both.
        let (_, inputs) = rig.state.overview();
        assert_eq!(inputs[0].provider.as_deref(), Some("hq"));
        assert_eq!(inputs[0].providers.len(), 2);
        assert_eq!(rig.hq2.opens.load(Ordering::Relaxed), 0);
    }

    use std::sync::atomic::Ordering;

    #[tokio::test(start_paused = true)]
    async fn a_failed_provider_hands_over_and_the_source_does_not_flap_back() {
        let mut rig = rig(r#", "timeout_s": 3"#, |hq, hq2| {
            // hq delivers, then the connection resets; the second time it works.
            let mut s = hq.script.lock().unwrap();
            let q = s.ts.entry("ch1".into()).or_default();
            q.push_back(vec![
                Ok(Some(ts(HQ, 0))),
                Err(FetchError::Unreachable("connection reset".into())),
            ]);
            q.push_back(vec![Ok(Some(ts(HQ, 100)))]);
            // hq2 delivers once and then goes quiet.
            hq2.script
                .lock()
                .unwrap()
                .ts
                .entry("ch1".into())
                .or_default()
                .push_back(vec![Ok(Some(ts(HQ2, 0)))]);
        })
        .await;
        assert_eq!(rig.next_pid().await, HQ);
        // The reset moves the source to the next provider at once.
        assert_eq!(rig.next_pid().await, HQ2);
        assert_eq!(rig.stats.info().provider.as_deref(), Some("hq2"));
        // hq could be tried again after its pause (1 s), but hq2 works: no flapping back.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(rig.hq.opens.load(Ordering::Relaxed), 1);
        assert_eq!(rig.hq2.opens.load(Ordering::Relaxed), 1);
        // hq2 stops delivering: after timeout_s (3 s) it counts as failed, and the source
        // returns to hq.
        assert_eq!(rig.next_pid().await, HQ);
        assert_eq!(rig.hq.opens.load(Ordering::Relaxed), 2);
        assert_eq!(rig.stats.reconnects.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_provider_without_data_is_left_after_the_timeout() {
        let mut rig = rig(r#", "timeout_s": 4"#, |hq, hq2| {
            // hq opens but never delivers.
            hq.script
                .lock()
                .unwrap()
                .ts
                .entry("ch1".into())
                .or_default()
                .push_back(vec![]);
            hq2.script
                .lock()
                .unwrap()
                .ts
                .entry("ch1".into())
                .or_default()
                .push_back(vec![Ok(Some(ts(HQ2, 0)))]);
        })
        .await;
        let started = tokio::time::Instant::now();
        assert_eq!(rig.next_pid().await, HQ2);
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(4) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_loops_back_is_never_pulled_and_says_link_loop() {
        let (state, connector) = test_state("");
        let own = state.own_instance();
        for id in ["hq", "hq2"] {
            let fake = connector.fake(id);
            let mut s = fake.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 1, true, &["x", &own, "y"]));
        }
        settle().await;
        let config = state.inner_store_config();
        let Input::Gammity(input) = &config.streams[0].inputs[0] else {
            panic!("a gammity input")
        };
        let factory = GammityFactory::new("ch1", input, &config.link.upstreams, &state);
        let stats = factory.stats();
        let registry = SourceRegistry::with_config(TaskTracker::new(), RegistryConfig::default());
        let _sub = registry
            .subscribe(
                &(Arc::new(factory) as Arc<dyn SourceFactory>),
                Demand::all(),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_secs(40)).await;
        let info = stats.info();
        assert_eq!(info.state, "failed");
        assert!(info.reason.unwrap().starts_with("link_loop"), "named");
        for id in ["hq", "hq2"] {
            assert_eq!(connector.fake(id).opens.load(Ordering::Relaxed), 0);
        }
        // Nothing is retried: the loop costs no request at all.
        assert_eq!(connector.fake("hq").hellos.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_withdrawn_stream_moves_the_source_and_an_off_air_one_waits() {
        let mut rig = rig(r#", "timeout_s": 120"#, |hq, hq2| {
            hq.script
                .lock()
                .unwrap()
                .ts
                .entry("ch1".into())
                .or_default()
                .push_back(vec![Ok(Some(ts(HQ, 0)))]);
            hq2.script
                .lock()
                .unwrap()
                .ts
                .entry("ch1".into())
                .or_default()
                .push_back(vec![Ok(Some(ts(HQ2, 0)))]);
        })
        .await;
        assert_eq!(rig.next_pid().await, HQ);
        // hq stops offering the stream to us: the watch says `removed` (and the descriptor
        // answers 404).
        {
            let mut script = rig.hq.script.lock().unwrap();
            script.descriptors.remove("ch1");
            script
                .watches
                .push_back(Ok(crate::link::state::testing::changed(
                    9,
                    &[("ch1", None)],
                )));
        }
        assert_eq!(rig.next_pid().await, HQ2);
        assert_eq!(rig.stats.info().provider.as_deref(), Some("hq2"));
        // Now hq2 goes off air with nobody else to take over: the pull stays (it may still
        // deliver); only a ready alternative makes it leave.
        let mut off = descriptor("ch1", 2, false, &["origin"]);
        off.state.on_demand = false;
        rig.hq2
            .script
            .lock()
            .unwrap()
            .descriptors
            .insert("ch1".into(), off);
        rig.hq2
            .script
            .lock()
            .unwrap()
            .watches
            .push_back(Ok(crate::link::state::testing::changed(
                9,
                &[("ch1", Some(2))],
            )));
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(rig.stats.info().provider.as_deref(), Some("hq2"));
        assert_eq!(rig.hq2.opens.load(Ordering::Relaxed), 1);
    }
}
