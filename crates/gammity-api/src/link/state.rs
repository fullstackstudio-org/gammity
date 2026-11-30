//! The subscriber side of the gammity link (AD-72 points 5 and 6, task 15L.4): [`LinkState`],
//! one per process.
//!
//! For every enabled upstream (`link.upstreams`, and the inline upstream of a `gammity`
//! input) one task runs: `hello` (protocol check, clock skew, what the peer may read), the
//! cursor of the catalogue, then **one watch long-poll** whatever the number of streams. Of
//! every stream that a `gammity` input pulls from the upstream the descriptor is fetched
//! (conditionally, at most 8 at a time) and cached; a change of the descriptor, a stream that
//! leaves the grant and every change of the upstream's state bumps one counter
//! ([`LinkState::changes`]) that the resolver and the sources wait on.
//!
//! A failing upstream costs one request per back-off step (1 s doubling to 30 s, with
//! jitter): after any failure the task starts again with `hello`. The state per upstream is
//! `connecting`, `up`, `unauthorized`, `incompatible` or `down`, with the last error and a
//! hint when the clocks differ.
//!
//! Nothing here changes the config: facilities that the stream takes over come with later
//! packages. A `gammity` input works alone as a plain TS source on top of this.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures_util::StreamExt;
use gammity_config::model::{Config, Input, LinkUpstream, MAX_LINK_HOPS};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::{ProviderChoice, ProviderState};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::PROTOCOL;
use super::client::{Connector, HelloAnswer, HttpConnector, UpstreamApi};
use super::source::GammityStats;
use crate::dto::{
    LinkDescriptor, LinkInputView, LinkProviderView, LinkUpstreamCatalogue, LinkUpstreamStream,
    LinkUpstreamView,
};
use crate::peer::auth::now_ms;
use crate::peer::client::FetchError;

/// Seconds a watch waits for a change.
const WATCH_WAIT: Duration = Duration::from_secs(25);
/// Descriptors fetched at once from one upstream.
const FETCH_CONCURRENCY: usize = 8;
/// Shortest and longest wait between two attempts to reach an upstream.
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// An upstream that stayed up this long starts its back-off from the beginning.
const STABLE: Duration = Duration::from_secs(30);
/// How long the stream picker's catalogue of an upstream is reused.
const PICKER_TTL: Duration = Duration::from_secs(5);
/// Most streams the picker lists (and pages read for it).
const PICKER_MAX_STREAMS: usize = 5000;
/// Clock difference above which the state shows a hint (the window of a signature is 30 s).
const SKEW_HINT_MS: i64 = 10_000;

/// Wait between two attempts, doubling to a cap.
#[derive(Debug, Clone, Copy, Default)]
pub struct Backoff {
    step: u32,
}

impl Backoff {
    /// A back-off at its first step.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The next wait: 1 s, 2 s, 4 s ... up to 30 s, times a factor of 0.8 to 1.2 taken from
    /// `jitter` (a number in `0.0..1.0`).
    pub fn next(&mut self, jitter: f64) -> Duration {
        let base = BACKOFF_MIN
            .saturating_mul(1u32 << self.step.min(5))
            .min(BACKOFF_MAX);
        self.step = self.step.saturating_add(1);
        base.mul_f64(0.8 + 0.4 * jitter.clamp(0.0, 1.0))
    }

    /// Starts again at the first step.
    pub fn reset(&mut self) {
        self.step = 0;
    }
}

fn jitter() -> f64 {
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    f64::from(u32::from_le_bytes(bytes)) / 4_294_967_296.0
}

/// What an upstream is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamState {
    /// Contacting it.
    Connecting,
    /// `hello` worked and the watch runs.
    Up,
    /// It refused our signature (or its answers do not carry the signature we expect).
    Unauthorized,
    /// It speaks another protocol version.
    Incompatible,
    /// It cannot be reached.
    Down,
}

impl UpstreamState {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Up => "up",
            Self::Unauthorized => "unauthorized",
            Self::Incompatible => "incompatible",
            Self::Down => "down",
        }
    }
}

/// What is known of one stream at an upstream.
#[derive(Debug, Clone)]
pub enum Slot {
    /// The descriptor, as fetched.
    Present(Cached),
    /// The upstream does not have the stream for this server (it left the grant, was
    /// removed, or never existed).
    Absent,
}

/// A descriptor with its entity tag.
#[derive(Debug, Clone)]
pub struct Cached {
    /// The descriptor.
    pub descriptor: Arc<LinkDescriptor>,
    /// Its `ETag`.
    pub etag: Option<String>,
}

#[derive(Debug)]
struct Shared {
    state: UpstreamState,
    error: Option<String>,
    since_ms: u64,
    hello: Option<HelloAnswer>,
    descriptors: HashMap<String, Slot>,
    api: Option<Arc<dyn UpstreamApi>>,
}

/// One upstream: its entry, its state and the descriptors cached from it.
#[derive(Debug)]
pub struct Upstream {
    id: String,
    spec: LinkUpstream,
    shared: Mutex<Shared>,
    /// The streams the `gammity` inputs pull from it.
    wanted: watch::Sender<BTreeSet<String>>,
    cancel: CancellationToken,
    fetches: AtomicU64,
    hub: Arc<watch::Sender<u64>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Upstream {
    fn new(
        id: String,
        spec: LinkUpstream,
        wanted: BTreeSet<String>,
        parent: &CancellationToken,
        hub: Arc<watch::Sender<u64>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            spec,
            shared: Mutex::new(Shared {
                state: UpstreamState::Connecting,
                error: None,
                since_ms: now_ms(),
                hello: None,
                descriptors: HashMap::new(),
                api: None,
            }),
            wanted: watch::channel(wanted).0,
            cancel: parent.child_token(),
            fetches: AtomicU64::new(0),
            hub,
        })
    }

    /// The upstream id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The entry the upstream was made from.
    #[must_use]
    pub fn spec(&self) -> &LinkUpstream {
        &self.spec
    }

    fn bump(&self) {
        self.hub.send_modify(|n| *n += 1);
    }

    /// The state and the last error.
    #[must_use]
    pub fn state(&self) -> (UpstreamState, Option<String>) {
        let s = lock(&self.shared);
        (s.state, s.error.clone())
    }

    /// The api of the live connection, while the upstream is up.
    #[must_use]
    pub fn api(&self) -> Option<Arc<dyn UpstreamApi>> {
        let s = lock(&self.shared);
        (s.state == UpstreamState::Up)
            .then(|| s.api.clone())
            .flatten()
    }

    /// What is cached of `stream`: `None` while it was not fetched yet.
    #[must_use]
    pub fn slot(&self, stream: &str) -> Option<Slot> {
        lock(&self.shared).descriptors.get(stream).cloned()
    }

    /// The descriptor of `stream`, when there is one.
    #[must_use]
    pub fn descriptor(&self, stream: &str) -> Option<Arc<LinkDescriptor>> {
        match self.slot(stream)? {
            Slot::Present(c) => Some(c.descriptor),
            Slot::Absent => None,
        }
    }

    fn set_state(&self, state: UpstreamState, error: Option<String>) {
        let changed = {
            let mut s = lock(&self.shared);
            let changed = s.state != state || s.error != error;
            if s.state != state {
                s.since_ms = now_ms();
            }
            s.state = state;
            s.error = error;
            if state != UpstreamState::Up {
                s.api = None;
            }
            changed
        };
        if changed {
            self.bump();
        }
    }

    fn set_up(&self, hello: HelloAnswer, api: Arc<dyn UpstreamApi>) {
        {
            let mut s = lock(&self.shared);
            if s.state != UpstreamState::Up {
                s.since_ms = now_ms();
            }
            s.state = UpstreamState::Up;
            s.error = None;
            s.hello = Some(hello);
            s.api = Some(api);
        }
        self.bump();
    }

    fn set_slot(&self, stream: &str, slot: Slot) -> bool {
        let changed = {
            let mut s = lock(&self.shared);
            let same = match (s.descriptors.get(stream), &slot) {
                (Some(Slot::Absent), Slot::Absent) => true,
                (Some(Slot::Present(a)), Slot::Present(b)) => a.descriptor == b.descriptor,
                _ => false,
            };
            s.descriptors.insert(stream.to_owned(), slot);
            !same
        };
        if changed {
            self.bump();
        }
        changed
    }

    fn etag_of(&self, stream: &str) -> Option<String> {
        match lock(&self.shared).descriptors.get(stream)? {
            Slot::Present(c) => c.etag.clone(),
            Slot::Absent => None,
        }
    }

    /// Drops what is cached of streams that are not wanted any more.
    fn forget_unwanted(&self, wanted: &BTreeSet<String>) {
        lock(&self.shared)
            .descriptors
            .retain(|id, _| wanted.contains(id));
    }

    /// Runs `fut` unless the upstream is cancelled first.
    async fn guarded<T>(&self, fut: impl std::future::Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => None,
            v = fut => Some(v),
        }
    }

    fn view(&self) -> LinkUpstreamView {
        let wanted = self.wanted.borrow().clone();
        let s = lock(&self.shared);
        let hello = s.hello.as_ref();
        let skew = hello.map(|h| h.skew_ms);
        let streams = wanted
            .iter()
            .map(|id| match s.descriptors.get(id) {
                Some(Slot::Present(c)) => LinkUpstreamStream {
                    id: id.clone(),
                    state: "present".to_owned(),
                    generation: Some(c.descriptor.generation),
                    on_air: Some(c.descriptor.state.on_air),
                    name: c.descriptor.stream.name.clone(),
                    via: c.descriptor.via.clone(),
                },
                Some(Slot::Absent) => LinkUpstreamStream {
                    id: id.clone(),
                    state: "absent".to_owned(),
                    generation: None,
                    on_air: None,
                    name: None,
                    via: Vec::new(),
                },
                None => LinkUpstreamStream {
                    id: id.clone(),
                    state: "pending".to_owned(),
                    generation: None,
                    on_air: None,
                    name: None,
                    via: Vec::new(),
                },
            })
            .collect();
        LinkUpstreamView {
            id: self.id.clone(),
            url: self.spec.url.clone(),
            peer: self.spec.peer.clone(),
            publisher: self.spec.audience().to_owned(),
            state: s.state.as_str().to_owned(),
            error: s.error.clone(),
            since_ms: s.since_ms,
            clock_skew_ms: skew,
            hint: skew.and_then(skew_hint),
            version: hello.map(|h| h.hello.version.clone()),
            instance: hello.map(|h| h.hello.instance.clone()),
            share: hello.map(|h| h.hello.share.clone()).unwrap_or_default(),
            descriptor_fetches: self.fetches.load(Ordering::Relaxed),
            streams,
        }
    }
}

/// The hint for a clock difference worth mentioning.
fn skew_hint(skew_ms: i64) -> Option<String> {
    (skew_ms.abs() > SKEW_HINT_MS).then(|| {
        format!(
            "the clocks of the two servers differ by {} s: signatures are refused beyond 30 s, \
             check NTP on both",
            skew_ms / 1000
        )
    })
}

/// How a failed request shows in the state of the upstream.
fn classify(e: &FetchError) -> (UpstreamState, String) {
    match e {
        FetchError::Refused(code) => (
            UpstreamState::Unauthorized,
            format!(
                "refused ({code}): check the key, the peer id, the link id (publisher) and the clocks"
            ),
        ),
        FetchError::BadSignature => (
            UpstreamState::Unauthorized,
            "the answer is not signed by the publisher: check the key and the link id (publisher)"
                .to_owned(),
        ),
        FetchError::Busy => (UpstreamState::Down, "the upstream is busy".to_owned()),
        FetchError::Unreachable(reason) => (UpstreamState::Down, reason.clone()),
    }
}

/// How a session with an upstream ended.
enum Ended {
    Cancelled,
    Failed(UpstreamState, String),
}

impl Ended {
    fn from_error(e: &FetchError) -> Self {
        let (state, reason) = classify(e);
        Self::Failed(state, reason)
    }
}

/// The streams the enabled `gammity` inputs pull from each upstream.
fn wanted_streams(config: &Config) -> HashMap<String, BTreeSet<String>> {
    let mut wanted: HashMap<String, BTreeSet<String>> = HashMap::new();
    for stream in config.streams.iter().filter(|s| s.enabled) {
        for input in &stream.inputs {
            if let Input::Gammity(g) = input
                && g.enabled
            {
                for provider in g.providers(&stream.id) {
                    wanted
                        .entry(provider)
                        .or_default()
                        .insert(g.upstream_stream(&stream.id).to_owned());
                }
            }
        }
    }
    wanted
}

/// The upstreams of `config` that are contacted: the enabled entries of `link.upstreams` and
/// the anonymous upstream of every enabled inline `gammity` input.
#[must_use]
pub fn upstreams_of(config: &Config) -> BTreeMap<String, LinkUpstream> {
    let mut out: BTreeMap<String, LinkUpstream> = config
        .link
        .upstreams
        .iter()
        .filter(|u| u.enabled)
        .map(|u| (u.id.clone(), u.clone()))
        .collect();
    for stream in config.streams.iter().filter(|s| s.enabled) {
        for input in &stream.inputs {
            if let Input::Gammity(g) = input
                && g.enabled
                && let Some(u) = g.inline_upstream(&stream.id)
            {
                out.insert(u.id.clone(), u);
            }
        }
    }
    out
}

#[derive(Debug)]
struct InputEntry {
    stats: Weak<GammityStats>,
    upstream_stream: String,
    providers: Vec<String>,
}

struct StateInner {
    store: ConfigStore,
    instance: Arc<super::InstanceCell>,
    connector: Arc<dyn Connector>,
    changed: Arc<watch::Sender<u64>>,
    upstreams: Mutex<HashMap<String, Arc<Upstream>>>,
    inputs: Mutex<BTreeMap<(String, String), InputEntry>>,
    picker: Mutex<HashMap<String, (Instant, Arc<LinkUpstreamCatalogue>)>>,
    parent: Mutex<CancellationToken>,
    applied: Mutex<Option<Arc<Config>>>,
}

impl std::fmt::Debug for StateInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StateInner")
    }
}

/// The subscriber side of the link of this server. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct LinkState {
    inner: Arc<StateInner>,
}

impl LinkState {
    /// The state of the config in `store`, with real connections to the upstreams.
    pub(crate) fn new(store: ConfigStore, instance: Arc<super::InstanceCell>) -> Self {
        Self::with_connector(store, instance, Arc::new(HttpConnector))
    }

    /// Like [`LinkState::new`], with another way to reach the upstreams (tests).
    pub(crate) fn with_connector(
        store: ConfigStore,
        instance: Arc<super::InstanceCell>,
        connector: Arc<dyn Connector>,
    ) -> Self {
        Self {
            inner: Arc::new(StateInner {
                store,
                instance,
                connector,
                changed: Arc::new(watch::channel(0).0),
                upstreams: Mutex::new(HashMap::new()),
                inputs: Mutex::new(BTreeMap::new()),
                picker: Mutex::new(HashMap::new()),
                parent: Mutex::new(CancellationToken::new()),
                applied: Mutex::new(None),
            }),
        }
    }

    /// A counter that moves whenever an upstream's state or a cached descriptor changed.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.inner.changed.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn inner_store_config(&self) -> Arc<Config> {
        self.inner.store.config()
    }

    /// The instance id of this server (what `via` lists).
    #[must_use]
    pub fn own_instance(&self) -> String {
        self.inner.instance.get(&self.inner.store.config())
    }

    /// The running upstream `id`.
    #[must_use]
    pub fn upstream(&self, id: &str) -> Option<Arc<Upstream>> {
        lock(&self.inner.upstreams).get(id).cloned()
    }

    /// Follows the config until `cancel`: starts, restarts and stops the upstream tasks as
    /// the config changes.
    pub fn spawn(&self, cancel: CancellationToken) {
        *lock(&self.inner.parent) = cancel.clone();
        self.apply(&self.inner.store.config());
        let this = self.clone();
        let mut events = self.inner.store.subscribe();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = cancel.cancelled() => {
                        this.stop_all();
                        return;
                    }
                    e = events.recv() => e,
                };
                match event {
                    Ok(ConfigEvent::Changed { .. }) | Err(RecvError::Lagged(_)) => {
                        this.apply(&this.inner.store.config());
                    }
                    Ok(ConfigEvent::Invalid { .. }) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    fn stop_all(&self) {
        for (_, up) in lock(&self.inner.upstreams).drain() {
            up.cancel.cancel();
        }
    }

    /// Brings the upstream tasks in line with `config`: a new or changed entry starts (or
    /// restarts) its task, a removed one stops, the streams wanted from each follow the
    /// inputs. Must run inside the tokio runtime.
    pub fn apply(&self, config: &Arc<Config>) {
        {
            let mut applied = lock(&self.inner.applied);
            if applied.as_ref().is_some_and(|a| Arc::ptr_eq(a, config)) {
                return;
            }
            *applied = Some(Arc::clone(config));
        }
        let specs = upstreams_of(config);
        let mut wanted = wanted_streams(config);
        let parent = lock(&self.inner.parent).clone();
        let mut running = lock(&self.inner.upstreams);
        running.retain(|id, up| {
            let keep = specs.get(id).is_some_and(|s| *s == up.spec);
            if !keep {
                up.cancel.cancel();
            }
            keep
        });
        for (id, spec) in specs {
            let want = wanted.remove(&id).unwrap_or_default();
            if let Some(up) = running.get(&id) {
                up.wanted.send_if_modified(|w| {
                    if *w == want {
                        false
                    } else {
                        *w = want;
                        true
                    }
                });
                continue;
            }
            let up = Upstream::new(
                id.clone(),
                spec,
                want,
                &parent,
                Arc::clone(&self.inner.changed),
            );
            tokio::spawn(drive(Arc::clone(&up), Arc::clone(&self.inner.connector)));
            running.insert(id, up);
        }
        drop(running);
        lock(&self.inner.picker).clear();
        self.inner.changed.send_modify(|n| *n += 1);
    }

    /// Registers a `gammity` input, for `GET /link` and the `via` of the stream, and returns
    /// its counters: those of the live registration when there is one (a source that keeps
    /// running over a rebuild of its stream keeps its numbers visible), else new ones.
    pub(crate) fn input_stats(
        &self,
        stream: &str,
        input: &str,
        upstream_stream: &str,
        providers: &[String],
    ) -> Arc<GammityStats> {
        let mut inputs = lock(&self.inner.inputs);
        inputs.retain(|_, e| e.stats.strong_count() > 0);
        let key = (stream.to_owned(), input.to_owned());
        let stats = inputs
            .get(&key)
            .and_then(|e| e.stats.upgrade())
            .unwrap_or_default();
        inputs.insert(
            key,
            InputEntry {
                stats: Arc::downgrade(&stats),
                upstream_stream: upstream_stream.to_owned(),
                providers: providers.to_vec(),
            },
        );
        stats
    }

    /// The servers the stream of `input` of `stream` passed through before this one: the
    /// `via` of the descriptor of the provider it pulls from (empty while it pulls from none).
    #[must_use]
    pub fn via_of(&self, stream: &str, input: &str) -> Vec<String> {
        lock(&self.inner.inputs)
            .get(&(stream.to_owned(), input.to_owned()))
            .and_then(|e| e.stats.upgrade())
            .map(|s| s.info().via)
            .unwrap_or_default()
    }

    /// Every provider of `from` for `stream`, best first (the standalone ranking of AD-72
    /// point 6): the ones that can be pulled from before the others, each group in the
    /// configured order.
    #[must_use]
    pub fn rank(&self, stream: &str, from: &[String]) -> Vec<ProviderChoice> {
        let config = self.inner.store.config();
        let own = self.inner.instance.get(&config);
        let upstreams = lock(&self.inner.upstreams);
        let mut ranked: Vec<ProviderChoice> = from
            .iter()
            .map(|id| {
                let state = match upstreams.get(id) {
                    None if config.link.upstream(id).is_some_and(|u| !u.enabled) => {
                        ProviderState::Down("the upstream is disabled".to_owned())
                    }
                    // Not started yet (the config just changed) or not configured.
                    None if config.link.upstream(id).is_some() || id.starts_with('@') => {
                        ProviderState::Pending
                    }
                    None => ProviderState::Down("there is no such upstream".to_owned()),
                    Some(up) => provider_state(up, stream, &own),
                };
                ProviderChoice {
                    provider: id.clone(),
                    state,
                }
            })
            .collect();
        // Stable: the configured order inside each group.
        ranked.sort_by_key(|c| c.state != ProviderState::Ready);
        ranked
    }

    /// The upstreams and the `gammity` inputs, for `GET /api/v1/link`.
    #[must_use]
    pub fn overview(&self) -> (Vec<LinkUpstreamView>, Vec<LinkInputView>) {
        let mut upstreams: Vec<LinkUpstreamView> = lock(&self.inner.upstreams)
            .values()
            .map(|u| u.view())
            .collect();
        upstreams.sort_by(|a, b| a.id.cmp(&b.id));
        type Entry = (String, String, String, Vec<String>, Arc<GammityStats>);
        let entries: Vec<Entry> = lock(&self.inner.inputs)
            .iter()
            .filter_map(|((stream, input), e)| {
                Some((
                    stream.clone(),
                    input.clone(),
                    e.upstream_stream.clone(),
                    e.providers.clone(),
                    e.stats.upgrade()?,
                ))
            })
            .collect();
        let inputs = entries
            .into_iter()
            .map(|(stream, input, upstream_stream, providers, stats)| {
                let info = stats.info();
                let ranked = self.rank(&upstream_stream, &providers);
                LinkInputView {
                    stream,
                    input,
                    upstream_stream,
                    state: info.state.to_owned(),
                    reason: info.reason,
                    provider: info.provider,
                    transport: info.transport.to_owned(),
                    generation: info.generation,
                    via: info.via,
                    reconnects: stats.reconnects.get(),
                    bytes: stats.bytes.get(),
                    providers: ranked
                        .iter()
                        .map(|c| LinkProviderView {
                            id: c.provider.clone(),
                            state: provider_name(&c.state).to_owned(),
                            error: match &c.state {
                                ProviderState::Down(e) => Some(e.clone()),
                                _ => None,
                            },
                        })
                        .collect(),
                }
            })
            .collect();
        (upstreams, inputs)
    }

    /// The streams upstream `id` offers this server (cached for 5 s), for the stream picker.
    /// `Ok(None)` when there is no such upstream.
    pub async fn catalogue_of(
        &self,
        id: &str,
    ) -> Result<Option<Arc<LinkUpstreamCatalogue>>, String> {
        if let Some((at, cached)) = lock(&self.inner.picker).get(id)
            && at.elapsed() < PICKER_TTL
        {
            return Ok(Some(Arc::clone(cached)));
        }
        let Some(up) = self.upstream(id) else {
            return Ok(None);
        };
        let Some(api) = up.api() else {
            let (state, error) = up.state();
            return Err(error.unwrap_or_else(|| format!("the upstream is {}", state.as_str())));
        };
        let mut streams = Vec::new();
        let mut next: Option<String> = None;
        let mut truncated = false;
        loop {
            let page = api
                .catalogue(next.as_deref(), 500)
                .await
                .map_err(|e| classify(&e).1)?;
            streams.extend(page.streams);
            if streams.len() >= PICKER_MAX_STREAMS {
                streams.truncate(PICKER_MAX_STREAMS);
                truncated = page.next.is_some();
                break;
            }
            match page.next {
                Some(n) => next = Some(n),
                None => break,
            }
        }
        let answer = Arc::new(LinkUpstreamCatalogue {
            upstream: id.to_owned(),
            streams,
            truncated,
        });
        lock(&self.inner.picker).insert(id.to_owned(), (Instant::now(), Arc::clone(&answer)));
        Ok(Some(answer))
    }
}

/// What provider `up` is worth for `stream`, from this server's `own` instance id.
fn provider_state(up: &Upstream, stream: &str, own: &str) -> ProviderState {
    let (state, error) = up.state();
    match state {
        UpstreamState::Connecting => ProviderState::Pending,
        UpstreamState::Unauthorized => ProviderState::Unauthorized,
        UpstreamState::Incompatible => ProviderState::Incompatible,
        UpstreamState::Down => ProviderState::Down(error.unwrap_or_default()),
        UpstreamState::Up => match up.slot(stream) {
            None => ProviderState::Pending,
            Some(Slot::Absent) => ProviderState::Missing,
            Some(Slot::Present(c)) => {
                let d = &c.descriptor;
                if d.via.iter().any(|hop| hop == own) || d.via.len() > MAX_LINK_HOPS {
                    ProviderState::Loop
                } else if d.state.on_air || d.state.on_demand {
                    ProviderState::Ready
                } else {
                    ProviderState::Standby
                }
            }
        },
    }
}

/// The name of a provider state in the API.
#[must_use]
pub fn provider_name(state: &ProviderState) -> &'static str {
    match state {
        ProviderState::Ready => "ready",
        ProviderState::Standby => "standby",
        ProviderState::Pending => "pending",
        ProviderState::Down(_) => "down",
        ProviderState::Unauthorized => "unauthorized",
        ProviderState::Incompatible => "incompatible",
        ProviderState::Missing => "missing",
        ProviderState::Loop => "loop",
        _ => "unknown",
    }
}

// ---- the task of one upstream ------------------------------------------------------------

/// Sleeps `d`; false when the upstream was cancelled meanwhile.
async fn pause(up: &Upstream, d: Duration) -> bool {
    tokio::select! {
        biased;
        () = up.cancel.cancelled() => false,
        () = tokio::time::sleep(d) => true,
    }
}

/// Keeps one upstream reachable until it is cancelled: connect, `hello`, watch, and after any
/// failure start again behind a growing pause.
async fn drive(up: Arc<Upstream>, connector: Arc<dyn Connector>) {
    let mut backoff = Backoff::new();
    loop {
        if up.cancel.is_cancelled() {
            return;
        }
        up.set_state(UpstreamState::Connecting, None);
        let api = match connector.connect(&up.spec) {
            Ok(api) => api,
            Err(e) => {
                tracing::warn!(upstream = %up.id, "link upstream cannot be used: {e}");
                up.set_state(UpstreamState::Down, Some(e));
                if !pause(&up, backoff.next(jitter())).await {
                    return;
                }
                continue;
            }
        };
        let mut up_since = None;
        match session(&up, &api, &mut up_since).await {
            Ended::Cancelled => return,
            Ended::Failed(state, reason) => {
                tracing::warn!(
                    upstream = %up.id,
                    state = state.as_str(),
                    "link upstream: {reason}"
                );
                up.set_state(state, Some(reason));
            }
        }
        if up_since.is_some_and(|t: Instant| t.elapsed() >= STABLE) {
            backoff.reset();
        }
        if !pause(&up, backoff.next(jitter())).await {
            return;
        }
    }
}

/// One connection: `hello`, then the watch, until a request fails.
async fn session(
    up: &Arc<Upstream>,
    api: &Arc<dyn UpstreamApi>,
    up_since: &mut Option<Instant>,
) -> Ended {
    let hello = match up.guarded(api.hello()).await {
        None => return Ended::Cancelled,
        Some(Ok(h)) => h,
        Some(Err(e)) => return Ended::from_error(&e),
    };
    if hello.hello.protocol != PROTOCOL {
        return Ended::Failed(
            UpstreamState::Incompatible,
            format!(
                "the upstream speaks link protocol {}, this server speaks {PROTOCOL}",
                hello.hello.protocol
            ),
        );
    }
    if let Some(hint) = skew_hint(hello.skew_ms) {
        tracing::warn!(upstream = %up.id, "{hint}");
    }
    up.set_up(hello, Arc::clone(api));
    *up_since = Some(Instant::now());
    let mut wanted_rx = up.wanted.subscribe();
    loop {
        // The cursor to follow from: one entry of the catalogue is all that is needed.
        let mut cursor = match up.guarded(api.catalogue(None, 1)).await {
            None => return Ended::Cancelled,
            Some(Ok(page)) => page.cursor,
            Some(Err(e)) => return Ended::from_error(&e),
        };
        // Everything wanted is read once (cheap: conditional on what is cached).
        let all: Vec<String> = {
            let wanted = wanted_rx.borrow_and_update().clone();
            up.forget_unwanted(&wanted);
            wanted.into_iter().collect()
        };
        match up.guarded(fetch_descriptors(up, api, all)).await {
            None => return Ended::Cancelled,
            Some(Err(e)) => return Ended::from_error(&e),
            Some(Ok(())) => {}
        }
        loop {
            let watching = {
                let api = Arc::clone(api);
                tokio::spawn(async move { api.watch(cursor, WATCH_WAIT).await })
            };
            let mut watching = watching;
            // A watch is never cancelled to react to a new wanted stream (the publisher
            // counts its waits): descriptors are fetched while it runs.
            let answer = loop {
                tokio::select! {
                    () = up.cancel.cancelled() => {
                        watching.abort();
                        return Ended::Cancelled;
                    }
                    result = &mut watching => match result {
                        Ok(Ok(answer)) => break answer,
                        Ok(Err(e)) => return Ended::from_error(&e),
                        Err(_) => {
                            return Ended::Failed(
                                UpstreamState::Down,
                                "the watch ended unexpectedly".to_owned(),
                            );
                        }
                    },
                    changed = wanted_rx.changed() => {
                        if changed.is_err() {
                            return Ended::Cancelled;
                        }
                        let wanted = wanted_rx.borrow_and_update().clone();
                        up.forget_unwanted(&wanted);
                        let missing: Vec<String> = wanted
                            .into_iter()
                            .filter(|id| up.slot(id).is_none())
                            .collect();
                        match up.guarded(fetch_descriptors(up, api, missing)).await {
                            None => {
                                watching.abort();
                                return Ended::Cancelled;
                            }
                            Some(Err(e)) => {
                                watching.abort();
                                return Ended::from_error(&e);
                            }
                            Some(Ok(())) => {}
                        }
                    }
                }
            };
            if answer.reset {
                // The publisher no longer remembers this cursor: start over.
                break;
            }
            cursor = answer.cursor;
            let wanted = up.wanted.borrow().clone();
            let mut refetch = Vec::new();
            for entry in &answer.streams {
                if !wanted.contains(&entry.id) {
                    continue;
                }
                if entry.removed {
                    up.set_slot(&entry.id, Slot::Absent);
                } else {
                    refetch.push(entry.id.clone());
                }
            }
            match up.guarded(fetch_descriptors(up, api, refetch)).await {
                None => return Ended::Cancelled,
                Some(Err(e)) => return Ended::from_error(&e),
                Some(Ok(())) => {}
            }
        }
    }
}

/// Fetches the descriptors of `ids` (at most [`FETCH_CONCURRENCY`] at a time, conditional on
/// what is cached) into the upstream. A `404` is an [`Slot::Absent`]; any other failure is an
/// error of the connection.
async fn fetch_descriptors(
    up: &Arc<Upstream>,
    api: &Arc<dyn UpstreamApi>,
    ids: Vec<String>,
) -> Result<(), FetchError> {
    let results: Vec<_> = futures_util::stream::iter(ids.into_iter().map(|id| {
        let api = Arc::clone(api);
        let etag = up.etag_of(&id);
        async move {
            let r = api.descriptor(&id, etag.as_deref()).await;
            (id, r)
        }
    }))
    .buffer_unordered(FETCH_CONCURRENCY)
    .collect()
    .await;
    for (id, result) in results {
        up.fetches.fetch_add(1, Ordering::Relaxed);
        match result {
            Ok(Some(f)) => {
                up.set_slot(
                    &id,
                    Slot::Present(Cached {
                        descriptor: Arc::new(f.descriptor),
                        etag: f.etag,
                    }),
                );
            }
            // Not modified: what is cached is current.
            Ok(None) => {}
            Err(e) if e.signed_status() == Some(404) => {
                up.set_slot(&id, Slot::Absent);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod testing {
    //! A fake upstream for the tests of the subscriber: scripted answers, no network.

    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    use async_trait::async_trait;
    use axum::body::Bytes;

    use super::*;
    use crate::dto::{LinkCataloguePage, LinkWatchAnswer, LinkWatchEntry};
    use crate::link::client::{FetchedDescriptor, Hello, TsFeed};

    /// One step of a fake TS feed: a chunk, the end of the stream, or an error.
    pub type TsItem = Result<Option<Bytes>, FetchError>;

    /// The mutable script of a fake upstream.
    #[derive(Debug, Default)]
    pub struct Script {
        /// The answer to `hello` (or the error).
        pub hello: Option<Result<HelloAnswer, FetchError>>,
        /// Descriptors by stream id: `Err(404)` for a stream that is not there.
        pub descriptors: HashMap<String, LinkDescriptor>,
        /// What the watch answers, one per call; when empty the watch waits a long time.
        pub watches: VecDeque<Result<LinkWatchAnswer, FetchError>>,
        /// The cursor of the catalogue.
        pub cursor: u64,
        /// The chunks `open_ts` hands out, per call; `None` is a stream that never ends or
        /// delivers.
        pub ts: HashMap<String, VecDeque<Vec<TsItem>>>,
    }

    /// A fake upstream.
    #[derive(Debug, Default)]
    pub struct Fake {
        /// The script, shared with the test.
        pub script: Mutex<Script>,
        /// Counters of what was asked.
        pub hellos: AtomicUsize,
        /// Descriptor requests.
        pub descriptor_calls: AtomicUsize,
        /// Watch requests.
        pub watch_calls: AtomicUsize,
        /// `open_ts` requests.
        pub opens: AtomicUsize,
    }

    /// A hello for protocol `protocol` with the publisher clock `skew_ms` ahead.
    pub fn hello(protocol: u32, skew_ms: i64) -> Result<HelloAnswer, FetchError> {
        Ok(HelloAnswer {
            hello: Hello {
                protocol,
                version: "9.9.9".to_owned(),
                id: "origin".to_owned(),
                instance: "origin-instance".to_owned(),
                time_ms: 0,
                features: vec!["ts_http".to_owned()],
                share: vec!["ts".to_owned()],
            },
            skew_ms,
        })
    }

    /// A descriptor of `id` at `generation`.
    #[must_use]
    pub fn descriptor(id: &str, generation: u64, on_air: bool, via: &[&str]) -> LinkDescriptor {
        let mut d = LinkDescriptor {
            v: 1,
            generation,
            instance: via.last().copied().unwrap_or("origin-instance").to_owned(),
            via: via.iter().map(|v| (*v).to_owned()).collect(),
            ..LinkDescriptor::default()
        };
        d.stream.id = id.to_owned();
        d.state.on_air = on_air;
        d
    }

    /// A watch answer that changed `streams` (`None` generation: removed).
    #[must_use]
    pub fn changed(cursor: u64, streams: &[(&str, Option<u64>)]) -> LinkWatchAnswer {
        LinkWatchAnswer {
            cursor,
            streams: streams
                .iter()
                .map(|(id, g)| LinkWatchEntry {
                    id: (*id).to_owned(),
                    generation: *g,
                    removed: g.is_none(),
                })
                .collect(),
            ..LinkWatchAnswer::default()
        }
    }

    /// A feed that yields `items` and then waits for ever.
    struct ScriptedFeed {
        items: VecDeque<TsItem>,
    }

    #[async_trait]
    impl TsFeed for ScriptedFeed {
        async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
            match self.items.pop_front() {
                Some(item) => item,
                None => std::future::pending().await,
            }
        }
    }

    #[async_trait]
    impl UpstreamApi for Fake {
        async fn hello(&self) -> Result<HelloAnswer, FetchError> {
            self.hellos.fetch_add(1, Ordering::Relaxed);
            lock(&self.script)
                .hello
                .clone()
                .unwrap_or_else(|| Err(FetchError::Unreachable("no script".to_owned())))
        }

        async fn catalogue(
            &self,
            _cursor: Option<&str>,
            _limit: usize,
        ) -> Result<LinkCataloguePage, FetchError> {
            Ok(LinkCataloguePage {
                cursor: lock(&self.script).cursor,
                ..LinkCataloguePage::default()
            })
        }

        async fn watch(&self, _cursor: u64, wait: Duration) -> Result<LinkWatchAnswer, FetchError> {
            self.watch_calls.fetch_add(1, Ordering::Relaxed);
            let next = lock(&self.script).watches.pop_front();
            match next {
                Some(answer) => answer,
                None => {
                    tokio::time::sleep(wait).await;
                    Ok(LinkWatchAnswer::default())
                }
            }
        }

        async fn descriptor(
            &self,
            stream: &str,
            etag: Option<&str>,
        ) -> Result<Option<FetchedDescriptor>, FetchError> {
            self.descriptor_calls.fetch_add(1, Ordering::Relaxed);
            let script = lock(&self.script);
            match script.descriptors.get(stream) {
                None => Err(FetchError::Unreachable("HTTP 404".to_owned())),
                Some(d) => {
                    let tag = format!("\"{}\"", d.generation);
                    if etag == Some(tag.as_str()) {
                        Ok(None)
                    } else {
                        Ok(Some(FetchedDescriptor {
                            descriptor: d.clone(),
                            etag: Some(tag),
                        }))
                    }
                }
            }
        }

        async fn open_ts(
            &self,
            stream: &str,
            _head: Duration,
            _idle: Duration,
        ) -> Result<Box<dyn TsFeed>, FetchError> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            let items = lock(&self.script)
                .ts
                .get_mut(stream)
                .and_then(VecDeque::pop_front);
            match items {
                Some(items) => Ok(Box::new(ScriptedFeed {
                    items: items.into(),
                })),
                None => Err(FetchError::Unreachable("HTTP 503".to_owned())),
            }
        }
    }

    /// A [`LinkState`] over a config with the upstreams `hq` and `hq2` and a stream `ch1`
    /// whose `gammity` input pulls from both (`input_extra` is added to the input's keys, for
    /// example `, "timeout_s": 3`), reaching the fakes of the returned connector.
    pub fn test_state(input_extra: &str) -> (LinkState, Arc<FakeConnector>) {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-link-state-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("gammity.json");
        let key = "0123456789abcdef0123456789abcdef";
        std::fs::write(
            &path,
            format!(
                r#"{{ "version": 1, "settings": {{ "data_dir": "{}" }},
                    "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000" }}] }},
                    "link": {{ "upstreams": [
                        {{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "{key}" }},
                        {{ "id": "hq2", "url": "https://hq2.example.net", "peer": "edge", "key": "{key}" }} ] }},
                    "streams": [ {{ "id": "ch1", "inputs": [
                        {{ "type": "gammity", "id": "g", "from": ["hq", "hq2"] {input_extra} }} ] }} ] }}"#,
                dir.join("data").display()
            ),
        )
        .expect("config file");
        let store = ConfigStore::open(&path).expect("valid config");
        let connector = Arc::new(FakeConnector::default());
        let state = LinkState::with_connector(
            store.clone(),
            Arc::new(super::super::InstanceCell::new(store.clone())),
            Arc::clone(&connector) as Arc<dyn Connector>,
        );
        state.apply(&store.config());
        (state, connector)
    }

    /// Hands out the fake of each upstream id.
    #[derive(Debug, Default)]
    pub struct FakeConnector {
        /// The fakes by upstream id.
        pub fakes: Mutex<HashMap<String, Arc<Fake>>>,
        /// Connections made, per upstream.
        pub connects: Mutex<HashMap<String, usize>>,
    }

    impl FakeConnector {
        /// The fake of upstream `id` (created on first use).
        pub fn fake(&self, id: &str) -> Arc<Fake> {
            Arc::clone(lock(&self.fakes).entry(id.to_owned()).or_default())
        }
    }

    impl Connector for FakeConnector {
        fn connect(&self, upstream: &LinkUpstream) -> Result<Arc<dyn UpstreamApi>, String> {
            *lock(&self.connects).entry(upstream.id.clone()).or_default() += 1;
            Ok(self.fake(&upstream.id))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::testing::{changed, descriptor, hello, test_state as state};
    use super::*;

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    fn rank_of(state: &LinkState) -> Vec<(String, &'static str)> {
        state
            .rank("ch1", &["hq".to_owned(), "hq2".to_owned()])
            .iter()
            .map(|c| (c.provider.clone(), provider_name(&c.state)))
            .collect()
    }

    #[test]
    fn the_backoff_doubles_to_a_cap_and_jitters_within_a_fifth() {
        let mut b = Backoff::new();
        let secs: Vec<f64> = (0..8).map(|_| b.next(0.5).as_secs_f64()).collect();
        assert_eq!(secs, vec![1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 30.0]);
        b.reset();
        assert_eq!(b.next(0.0), Duration::from_millis(800));
        assert_eq!(b.next(1.0), Duration::from_millis(2400));
    }

    #[test]
    fn the_wanted_streams_and_the_upstreams_follow_the_inputs() {
        let config: Config = serde_json::from_str(
            r#"{ "version": 1, "link": { "upstreams": [
                { "id": "hq", "url": "https://hq.example.net", "peer": "e", "key": "0123456789abcdef0123456789abcdef" },
                { "id": "off", "url": "https://off.example.net", "peer": "e", "key": "0123456789abcdef0123456789abcdef", "enabled": false } ] },
              "streams": [
                { "id": "a", "inputs": [ { "type": "gammity", "id": "g", "from": ["hq"], "stream": "news" } ] },
                { "id": "b", "inputs": [ { "type": "gammity", "id": "g", "url": "https://x.example.net", "peer": "e", "key": "0123456789abcdef0123456789abcdef" } ] },
                { "id": "c", "enabled": false, "inputs": [ { "type": "gammity", "id": "g", "from": ["hq"] } ] } ] }"#,
        )
        .unwrap();
        let wanted = wanted_streams(&config);
        assert_eq!(wanted["hq"], BTreeSet::from(["news".to_owned()]));
        assert_eq!(wanted["@b/g"], BTreeSet::from(["b".to_owned()]));
        let specs = upstreams_of(&config);
        assert_eq!(
            specs.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["@b/g", "hq"],
            "a disabled upstream is not contacted"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_upstream_comes_up_and_its_descriptor_is_cached_and_ranked() {
        let (state, connector) = state("");
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.descriptors.insert(
                "ch1".into(),
                descriptor("ch1", 7, true, &["origin-instance"]),
            );
        }
        let hq2 = connector.fake("hq2");
        hq2.script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        assert_eq!(
            rank_of(&state),
            vec![("hq".to_owned(), "ready"), ("hq2".to_owned(), "missing")]
        );
        let up = state.upstream("hq").unwrap();
        assert_eq!(up.state().0, UpstreamState::Up);
        assert_eq!(up.descriptor("ch1").unwrap().generation, 7);
        // One watch is running, not one per stream.
        assert_eq!(hq.watch_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_in_the_watch_refetches_and_wakes_the_listeners() {
        let (state, connector) = state("");
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 1, true, &["o"]));
        }
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        let mut changes = state.changes();
        changes.borrow_and_update();
        {
            let mut s = hq.script.lock().unwrap();
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 2, true, &["o"]));
            s.watches.push_back(Ok(changed(5, &[("ch1", Some(2))])));
        }
        // The pending watch (25 s) ends, the next one gets the scripted change.
        tokio::time::sleep(Duration::from_secs(26)).await;
        settle().await;
        assert!(changes.has_changed().unwrap());
        assert_eq!(
            state
                .upstream("hq")
                .unwrap()
                .descriptor("ch1")
                .unwrap()
                .generation,
            2
        );
        // The stream leaves the grant: the descriptor is gone and the provider is `missing`.
        hq.script
            .lock()
            .unwrap()
            .watches
            .push_back(Ok(changed(6, &[("ch1", None)])));
        tokio::time::sleep(Duration::from_secs(26)).await;
        settle().await;
        assert_eq!(rank_of(&state)[1].1, "missing");
        assert_eq!(rank_of(&state)[0], ("hq".to_owned(), "missing"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reset_reads_the_cursor_again_without_refetching_unchanged_descriptors() {
        let (state, connector) = state("");
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 1, true, &["o"]));
            s.watches.push_back(Ok(crate::dto::LinkWatchAnswer {
                reset: true,
                ..crate::dto::LinkWatchAnswer::default()
            }));
        }
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        assert_eq!(
            state.upstream("hq").unwrap().state().0,
            UpstreamState::Up,
            "a reset is not a failure"
        );
        assert_eq!(hq.hellos.load(Ordering::Relaxed), 1);
        // Two reads of the descriptor, the second one conditional (no body would be sent).
        assert_eq!(hq.descriptor_calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            state
                .upstream("hq")
                .unwrap()
                .descriptor("ch1")
                .unwrap()
                .generation,
            1
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_is_unauthorized_and_retried_behind_a_growing_pause() {
        let (state, connector) = state("");
        let hq = connector.fake("hq");
        hq.script.lock().unwrap().hello = Some(Err(FetchError::Refused("unauthorized".into())));
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        let (s, error) = state.upstream("hq").unwrap().state();
        assert_eq!(s, UpstreamState::Unauthorized);
        assert!(error.unwrap().contains("check the key"));
        assert_eq!(rank_of(&state)[0], ("hq".to_owned(), "unauthorized"));
        assert_eq!(hq.hellos.load(Ordering::Relaxed), 1);
        // One request per back-off step: 1 s, 2 s, 4 s ... (each with up to 20% jitter).
        tokio::time::sleep(Duration::from_secs(10)).await;
        settle().await;
        let n = hq.hellos.load(Ordering::Relaxed);
        assert!((3..=4).contains(&n), "{n} hellos in 10 s");
        // Once the key is right it comes up on its own.
        hq.script.lock().unwrap().hello = Some(hello(1, 0));
        tokio::time::sleep(Duration::from_secs(40)).await;
        settle().await;
        assert_eq!(state.upstream("hq").unwrap().state().0, UpstreamState::Up);
    }

    #[tokio::test(start_paused = true)]
    async fn another_protocol_is_incompatible_and_a_skew_shows_a_hint() {
        let (state, connector) = state("");
        connector.fake("hq").script.lock().unwrap().hello = Some(hello(2, 0));
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 20_000));
        settle().await;
        let (s, error) = state.upstream("hq").unwrap().state();
        assert_eq!(s, UpstreamState::Incompatible);
        assert!(error.unwrap().contains("protocol 2"));
        let (upstreams, _) = state.overview();
        let hq2 = upstreams.iter().find(|u| u.id == "hq2").unwrap();
        assert_eq!(hq2.state, "up");
        assert_eq!(hq2.clock_skew_ms, Some(20_000));
        assert!(hq2.hint.as_deref().unwrap().contains("20 s"));
        let hq = upstreams.iter().find(|u| u.id == "hq").unwrap();
        assert!(hq.hint.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_upstream_that_loops_back_is_ranked_as_a_loop() {
        let (state, connector) = state("");
        let own = state.own_instance();
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            // The stream went through this server already.
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 1, true, &[&own, "other"]));
        }
        let hq2 = connector.fake("hq2");
        {
            let mut s = hq2.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            let too_long: Vec<String> = (0..9).map(|i| format!("hop{i}")).collect();
            let via: Vec<&str> = too_long.iter().map(String::as_str).collect();
            s.descriptors
                .insert("ch1".into(), descriptor("ch1", 1, true, &via));
        }
        settle().await;
        assert_eq!(
            rank_of(&state),
            vec![("hq".to_owned(), "loop"), ("hq2".to_owned(), "loop")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_removed_upstream_stops_and_a_changed_one_restarts() {
        let (state, connector) = state("");
        connector.fake("hq").script.lock().unwrap().hello = Some(hello(1, 0));
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        assert_eq!(connector.connects.lock().unwrap()["hq"], 1);
        // The same config again changes nothing.
        let config = state.inner.store.config();
        state.apply(&config);
        // A config without the upstreams.
        let mut gone = (*config).clone();
        gone.link.upstreams.clear();
        gone.streams.clear();
        state.apply(&Arc::new(gone));
        settle().await;
        assert!(state.upstream("hq").is_none());
        // A changed entry (the url) starts a new task.
        let mut moved = (*config).clone();
        moved.link.upstreams[0].url = "https://elsewhere.example.net".to_owned();
        state.apply(&Arc::new(moved));
        settle().await;
        assert_eq!(connector.connects.lock().unwrap()["hq"], 2);
        assert_eq!(
            state.upstream("hq").unwrap().spec().url,
            "https://elsewhere.example.net"
        );
    }
}
