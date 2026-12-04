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
//!
//! **Inside a cluster** (task 15.4) every other node is an implicit upstream (its id, its
//! `cluster.nodes[].url`, the cluster's TLS and the link keys of the cluster secret). Such an
//! upstream runs no watch loop: the cluster's heartbeat already carries the generation of
//! every node's catalogue, and the catalogue carries the descriptor generation of every
//! stream, so a descriptor is fetched again when its generation in the catalogue moved.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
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
    LinkCatalogueEntry, LinkDescriptor, LinkInputView, LinkProviderView, LinkUpstreamCatalogue,
    LinkUpstreamStream, LinkUpstreamView,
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
/// How long a failed catalogue read is answered from memory.
const PICKER_FAIL_TTL: Duration = Duration::from_secs(3);
/// Most streams the picker lists (and pages read for it).
const PICKER_MAX_STREAMS: usize = 5000;
/// How long a stream that left the catalogue of a mirrored upstream is still derived.
pub const CATALOGUE_GRACE: Duration = Duration::from_secs(10);
/// Shortest time between two refreshes of the mirrored catalogues for play requests.
const REFRESH_EVERY: Duration = Duration::from_secs(1);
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
    /// The catalogue, read while a mirror rule names the upstream: its generation and
    /// entries.
    catalogue: Option<(u64, Vec<LinkCatalogueEntry>)>,
    /// Entries that left the catalogue, with when they left (kept for the grace period).
    gone: HashMap<String, (LinkCatalogueEntry, Instant)>,
    /// The revision of the upstream's guide data, as the last watch (or catalogue) said.
    epg_revision: Option<String>,
}

/// The catalogue of an upstream whose entry changed, handed to the task that replaces it.
#[derive(Debug, Default)]
struct CarriedCatalogue {
    catalogue: Option<(u64, Vec<LinkCatalogueEntry>)>,
    gone: HashMap<String, (LinkCatalogueEntry, Instant)>,
}

/// One upstream: its entry, its state and the descriptors cached from it.
#[derive(Debug)]
pub struct Upstream {
    id: String,
    spec: LinkUpstream,
    /// The implicit upstream of another cluster node (task 15.4).
    node: bool,
    shared: Mutex<Shared>,
    /// The streams the `gammity` inputs pull from it.
    wanted: watch::Sender<BTreeSet<String>>,
    /// Whether a mirror rule names the upstream (its catalogue is read and followed).
    mirrored: watch::Sender<bool>,
    /// Asks for a fresh read of the catalogue (a play request for an unknown stream).
    refresh: watch::Sender<u64>,
    /// The last refresh request that was answered.
    refreshed: watch::Sender<u64>,
    cancel: CancellationToken,
    fetches: AtomicU64,
    hub: Arc<watch::Sender<u64>>,
    /// Node upstreams: per stream, the catalogue generation its descriptor was fetched at
    /// (kept across reconnects, so a new connection refetches only what moved).
    fetched_at: Mutex<HashMap<String, u64>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Upstream {
    fn new(
        id: String,
        spec: LinkUpstream,
        node: bool,
        wanted: BTreeSet<String>,
        mirrored: bool,
        parent: &CancellationToken,
        hub: Arc<watch::Sender<u64>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            spec,
            node,
            shared: Mutex::new(Shared {
                state: UpstreamState::Connecting,
                error: None,
                since_ms: now_ms(),
                hello: None,
                descriptors: HashMap::new(),
                api: None,
                catalogue: None,
                gone: HashMap::new(),
                epg_revision: None,
            }),
            wanted: watch::channel(wanted).0,
            mirrored: watch::channel(mirrored).0,
            refresh: watch::channel(0).0,
            refreshed: watch::channel(0).0,
            cancel: parent.child_token(),
            fetches: AtomicU64::new(0),
            hub,
            fetched_at: Mutex::new(HashMap::new()),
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

    /// Whether this is the implicit upstream of another cluster node.
    #[must_use]
    pub fn is_node(&self) -> bool {
        self.node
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

    /// The revision of the upstream's guide data, as last told by its watch.
    #[must_use]
    pub fn epg_revision(&self) -> Option<String> {
        lock(&self.shared).epg_revision.clone()
    }

    /// Records the guide revision the upstream told (an empty one is not a revision).
    fn set_epg_revision(&self, revision: &str) {
        if revision.is_empty() {
            return;
        }
        let changed = {
            let mut s = lock(&self.shared);
            let changed = s.epg_revision.as_deref() != Some(revision);
            if changed {
                s.epg_revision = Some(revision.to_owned());
            }
            changed
        };
        if changed {
            self.bump();
        }
    }

    /// The streams the upstream renamed, as `(old id, new id)`: the wanted streams whose
    /// descriptor names another id than the one asked for (the publisher answers the old id
    /// of a renamed stream with the renamed one for a while).
    #[must_use]
    pub fn renamed(&self) -> Vec<(String, String)> {
        lock(&self.shared)
            .descriptors
            .iter()
            .filter_map(|(id, slot)| match slot {
                Slot::Present(c) if c.descriptor.stream.id != *id => {
                    Some((id.clone(), c.descriptor.stream.id.clone()))
                }
                _ => None,
            })
            .collect()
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

    /// The catalogue as the derivation sees it: the entries read last plus the ones that left
    /// less than [`CATALOGUE_GRACE`] ago, and when the first of those expires. `None` while
    /// it was not read.
    pub fn catalogue_view(&self) -> (Option<Vec<LinkCatalogueEntry>>, Option<Duration>) {
        let s = lock(&self.shared);
        let Some((_, entries)) = &s.catalogue else {
            return (None, None);
        };
        let mut out = entries.clone();
        let mut next: Option<Duration> = None;
        for (entry, since) in s.gone.values() {
            let age = since.elapsed();
            if age < CATALOGUE_GRACE {
                out.push(entry.clone());
                let left = CATALOGUE_GRACE - age;
                next = Some(next.map_or(left, |n| n.min(left)));
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        (Some(out), next)
    }

    /// The catalogue generation read last.
    fn catalogue_generation(&self) -> Option<u64> {
        lock(&self.shared).catalogue.as_ref().map(|(g, _)| *g)
    }

    /// Takes a freshly read catalogue: entries that left it are kept as gone (for the grace
    /// period), entries that came back are no longer gone.
    fn set_catalogue(&self, generation: u64, entries: Vec<LinkCatalogueEntry>) {
        let changed = {
            let mut s = lock(&self.shared);
            let now = Instant::now();
            let old = s.catalogue.take().map(|(_, e)| e).unwrap_or_default();
            let ids: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
            let mut gone_changed = false;
            for e in &old {
                if !ids.contains(e.id.as_str()) && !s.gone.contains_key(&e.id) {
                    s.gone.insert(e.id.clone(), (e.clone(), now));
                    gone_changed = true;
                }
            }
            let before = s.gone.len();
            s.gone.retain(|id, (_, since)| {
                !ids.contains(id.as_str()) && since.elapsed() < CATALOGUE_GRACE * 2
            });
            gone_changed |= s.gone.len() != before;
            let changed = old != entries || gone_changed;
            s.catalogue = Some((generation, entries));
            changed
        };
        if changed {
            self.bump();
        }
    }

    /// A copy of the catalogue of an upstream that is replaced. Copied, not moved: a
    /// snapshot taken just before the replacement may still read the old upstream.
    fn copy_catalogue(&self) -> CarriedCatalogue {
        let s = lock(&self.shared);
        CarriedCatalogue {
            catalogue: s.catalogue.clone(),
            gone: s.gone.clone(),
        }
    }

    /// Starts with the catalogue of the upstream this one replaces.
    fn adopt_catalogue(&self, c: CarriedCatalogue) {
        let mut s = lock(&self.shared);
        s.catalogue = c.catalogue;
        s.gone = c.gone;
    }

    /// Forgets the catalogue (no mirror rule names the upstream any more).
    fn forget_catalogue(&self) {
        let had = {
            let mut s = lock(&self.shared);
            s.gone.clear();
            s.catalogue.take().is_some()
        };
        if had {
            self.bump();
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
                    summary: Some(summary_of(&c.descriptor)),
                },
                Some(Slot::Absent) => LinkUpstreamStream {
                    id: id.clone(),
                    state: "absent".to_owned(),
                    generation: None,
                    on_air: None,
                    name: None,
                    via: Vec::new(),
                    summary: None,
                },
                None => LinkUpstreamStream {
                    id: id.clone(),
                    state: "pending".to_owned(),
                    generation: None,
                    on_air: None,
                    name: None,
                    via: Vec::new(),
                    summary: None,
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
            cluster_node: self.node,
            rotating: self.spec.previous_key.is_some(),
            pinned: self.spec.fingerprint.is_some(),
        }
    }
}

/// The hint for a clock difference worth mentioning.
pub(crate) fn skew_hint(skew_ms: i64) -> Option<String> {
    (skew_ms.abs() > SKEW_HINT_MS).then(|| {
        format!(
            "the clocks of the two servers differ by {} s: signatures are refused beyond 30 s, \
             check NTP on both",
            skew_ms / 1000
        )
    })
}

/// How a failed request shows in the state of the upstream.
pub(crate) fn classify(e: &FetchError) -> (UpstreamState, String) {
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
                for provider in g.providers_in(&stream.id, config) {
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

/// The upstreams named by an enabled mirror rule: their catalogue is read and followed.
///
/// Inside a cluster (task 15.5) only the rules this node applies count (the catalogues of the
/// others are never read), and a group or node in `from` stands for its member nodes.
pub(crate) fn mirrored_upstreams(config: &Config) -> HashSet<String> {
    let cluster = crate::cluster::derive::ClusterContext::of(config);
    config
        .link
        .enabled_mirrors()
        .filter(|m| crate::cluster::derive::rule_applies(cluster.as_ref(), m))
        .flat_map(|m| crate::cluster::derive::rule_providers(cluster.as_ref(), m))
        .collect()
}

/// The implicit upstream of every other node of the cluster of `config` (task 15.4): the
/// node's id and URL, this node's id as the peer id, signed to the node's id. Its key is
/// never used (the link keys of the cluster secret are), and a node id that is also a
/// `link.upstreams` id (refused by validation) stays the configured upstream.
#[must_use]
pub fn node_upstreams(config: &Config) -> BTreeMap<String, LinkUpstream> {
    let Some(cluster) = &config.cluster else {
        return BTreeMap::new();
    };
    cluster
        .nodes
        .iter()
        .filter(|n| n.id != cluster.id && config.link.upstream(&n.id).is_none())
        .map(|n| {
            (
                n.id.clone(),
                LinkUpstream {
                    id: n.id.clone(),
                    url: n.url.clone(),
                    peer: cluster.id.clone(),
                    key: gammity_config::Secret::new(""),
                    previous_key: None,
                    publisher: Some(n.id.clone()),
                    transport: gammity_config::model::LinkPull::Auto,
                    srt_latency_ms: None,
                    srt_port: None,
                    srt_passphrase: None,
                    allow_plaintext: cluster.allow_plaintext,
                    ca: None,
                    fingerprint: None,
                    enabled: true,
                    take: None,
                    mirror: gammity_config::model::MirrorCeiling::default(),
                    manage: None,
                    node: gammity_config::model::NodeMark::default(),
                },
            )
        })
        .collect()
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
    /// `from` as configured (groups included), for the resolver.
    from: Vec<String>,
    /// `from` with the groups replaced by their nodes, for the fallback ranking.
    providers: Vec<String>,
    /// The resolver of the input's source (the factory holds it; weak, so no cycle).
    resolver: Option<Weak<dyn gammity_core::ProviderResolver>>,
}

struct StateInner {
    store: ConfigStore,
    instance: Arc<super::InstanceCell>,
    connector: Arc<dyn Connector>,
    changed: Arc<watch::Sender<u64>>,
    upstreams: Mutex<HashMap<String, Arc<Upstream>>>,
    inputs: Mutex<BTreeMap<(String, String), InputEntry>>,
    picker: Mutex<HashMap<String, (Instant, Arc<LinkUpstreamCatalogue>)>>,
    /// Catalogue reads that failed lately (kept for [`PICKER_FAIL_TTL`]).
    picker_failed: Mutex<HashMap<String, (Instant, String)>>,
    /// One catalogue read per upstream at a time; the others wait for its answer.
    picker_flight: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    parent: Mutex<CancellationToken>,
    applied: Mutex<Option<Arc<Config>>>,
    last_refresh: Mutex<Option<Instant>>,
    /// The cluster this node is a member of (task 15.4).
    cluster: OnceLock<crate::cluster::ClusterService>,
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
    /// The configured upstreams whose last `hello` said the publisher rotated our key
    /// (task 18.6).
    #[must_use]
    pub(crate) fn rotation_hints(&self) -> Vec<String> {
        lock(&self.inner.upstreams)
            .values()
            .filter(|u| !u.node)
            .filter(|u| {
                lock(&u.shared)
                    .hello
                    .as_ref()
                    .is_some_and(|h| h.hello.rotate)
            })
            .map(|u| u.id.clone())
            .collect()
    }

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
                picker_failed: Mutex::new(HashMap::new()),
                picker_flight: Mutex::new(HashMap::new()),
                parent: Mutex::new(CancellationToken::new()),
                applied: Mutex::new(None),
                last_refresh: Mutex::new(None),
                cluster: OnceLock::new(),
            }),
        }
    }

    /// Makes the other nodes of `service`'s cluster upstreams (task 15.4): their tasks
    /// (re)start with the cluster's link keys, and every change of a node's state or
    /// catalogue wakes the resolvers. Only the first call has an effect; must run inside the
    /// tokio runtime.
    pub(crate) fn set_cluster(&self, service: &crate::cluster::ClusterService) {
        if self.inner.cluster.set(service.clone()).is_err() {
            return;
        }
        // Node upstreams that started before the cluster was known start again.
        {
            let mut running = lock(&self.inner.upstreams);
            running.retain(|_, up| {
                if up.node {
                    up.cancel.cancel();
                }
                !up.node
            });
        }
        *lock(&self.inner.applied) = None;
        self.apply(&self.inner.store.effective());
        let hub = Arc::clone(&self.inner.changed);
        let mut changes = service.changes();
        let mut assignments = service.assignment_changes();
        let parent = lock(&self.inner.parent).clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = parent.cancelled() => return,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    changed = assignments.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                }
                hub.send_modify(|n| *n += 1);
            }
        });
    }

    /// The cluster, once this node joined it.
    #[must_use]
    pub fn cluster(&self) -> Option<&crate::cluster::ClusterService> {
        self.inner.cluster.get()
    }

    /// The running config.
    pub(crate) fn config(&self) -> Arc<Config> {
        self.inner.store.config()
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

    #[cfg(test)]
    pub(crate) fn inner_store(&self) -> ConfigStore {
        self.inner.store.clone()
    }

    /// The instance id of this server (what `via` lists).
    #[must_use]
    pub fn own_instance(&self) -> String {
        self.inner.instance.get(&self.inner.store.config())
    }

    /// The stream renames the upstreams announced, per upstream: `old id -> new id` (see
    /// [`Upstream::renamed`]).
    #[must_use]
    pub fn announced_renames(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        let ups: Vec<Arc<Upstream>> = lock(&self.inner.upstreams).values().cloned().collect();
        ups.iter()
            .map(|u| {
                (
                    u.id.clone(),
                    u.renamed().into_iter().collect::<BTreeMap<_, _>>(),
                )
            })
            .filter(|(_, r)| !r.is_empty())
            .collect()
    }

    /// Whether upstream `provider` said it does not have `stream` (a `404` for it).
    #[must_use]
    pub fn lacks(&self, provider: &str, stream: &str) -> bool {
        self.upstream(provider)
            .is_some_and(|u| matches!(u.slot(stream), Some(Slot::Absent)))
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
        // The effective config: the `gammity` inputs of derived streams pull too.
        self.apply(&self.inner.store.effective());
        let this = self.clone();
        let mut events = self.inner.store.subscribe();
        let mut overlay = self.inner.store.overlay_changes();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = cancel.cancelled() => {
                        this.stop_all();
                        return;
                    }
                    changed = overlay.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        this.apply(&this.inner.store.effective());
                        continue;
                    }
                    e = events.recv() => e,
                };
                match event {
                    Ok(ConfigEvent::Changed { .. }) | Err(RecvError::Lagged(_)) => {
                        this.apply(&this.inner.store.effective());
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
        let mut specs = upstreams_of(config);
        let nodes = if self.inner.cluster.get().is_some() {
            node_upstreams(config)
        } else {
            BTreeMap::new()
        };
        for (id, spec) in &nodes {
            specs.entry(id.clone()).or_insert_with(|| spec.clone());
        }
        let mut wanted = wanted_streams(config);
        let mirrored = mirrored_upstreams(config);
        let parent = lock(&self.inner.parent).clone();
        let mut running = lock(&self.inner.upstreams);
        // The catalogue of an upstream whose entry changed (a key rotation, a new URL) is
        // carried over to its new task, so its derived streams keep running meanwhile.
        let mut carried: HashMap<String, CarriedCatalogue> = HashMap::new();
        running.retain(|id, up| {
            let keep = specs.get(id).is_some_and(|s| *s == up.spec);
            if !keep {
                up.cancel.cancel();
                carried.insert(id.clone(), up.copy_catalogue());
            }
            keep
        });
        for (id, spec) in specs {
            let want = wanted.remove(&id).unwrap_or_default();
            let mirror = mirrored.contains(&id);
            if let Some(up) = running.get(&id) {
                up.wanted.send_if_modified(|w| {
                    if *w == want {
                        false
                    } else {
                        *w = want;
                        true
                    }
                });
                if up
                    .mirrored
                    .send_if_modified(|m| std::mem::replace(m, mirror) != mirror)
                    && !mirror
                {
                    up.forget_catalogue();
                }
                continue;
            }
            let node = nodes.contains_key(&id);
            let up = Upstream::new(
                id.clone(),
                spec,
                node,
                want,
                mirror,
                &parent,
                Arc::clone(&self.inner.changed),
            );
            if mirror && let Some(c) = carried.remove(&id) {
                up.adopt_catalogue(c);
            }
            tokio::spawn(drive(
                Arc::clone(&up),
                Arc::clone(&self.inner.connector),
                self.inner.cluster.get().cloned(),
            ));
            running.insert(id, up);
        }
        drop(running);
        lock(&self.inner.picker).clear();
        lock(&self.inner.picker_failed).clear();
        lock(&self.inner.picker_flight).clear();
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
        from: &[String],
        resolver: Option<Weak<dyn gammity_core::ProviderResolver>>,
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
                from: from.to_vec(),
                providers: providers.to_vec(),
                resolver,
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

    /// The upstream the `gammity` input `input` of `stream` pulls from now (`None` while it
    /// pulls from none).
    #[must_use]
    pub fn active_provider(&self, stream: &str, input: &str) -> Option<String> {
        lock(&self.inner.inputs)
            .get(&(stream.to_owned(), input.to_owned()))
            .and_then(|e| e.stats.upgrade())
            .and_then(|s| s.info().provider)
    }

    /// Every provider of `from` for `stream`, best first (the standalone ranking of AD-72
    /// point 6): the ones that can be pulled from before the others, each group in the
    /// configured order.
    #[must_use]
    pub fn rank(&self, stream: &str, from: &[String]) -> Vec<ProviderChoice> {
        let config = self.inner.store.config();
        let own = self.inner.instance.get(&config);
        let upstreams = lock(&self.inner.upstreams);
        let mut ranked: Vec<ProviderChoice> =
            from.iter()
                .map(|id| {
                    let state = match upstreams.get(id) {
                        None if config.link.upstream(id).is_some_and(|u| !u.enabled) => {
                            ProviderState::Down("the upstream is disabled".to_owned())
                        }
                        // Not started yet (the config just changed) or not configured.
                        None if config.link.upstream(id).is_some()
                            || id.starts_with('@')
                            || config.cluster.as_ref().is_some_and(|c| {
                                crate::cluster::link_keys::is_other_node(c, id)
                            }) =>
                        {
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
        type Ranker = Option<Arc<dyn gammity_core::ProviderResolver>>;
        type Entry = (
            String,
            String,
            String,
            Vec<String>,
            Vec<String>,
            Ranker,
            Arc<GammityStats>,
        );
        let entries: Vec<Entry> = lock(&self.inner.inputs)
            .iter()
            .filter_map(|((stream, input), e)| {
                Some((
                    stream.clone(),
                    input.clone(),
                    e.upstream_stream.clone(),
                    e.from.clone(),
                    e.providers.clone(),
                    e.resolver.as_ref().and_then(Weak::upgrade),
                    e.stats.upgrade()?,
                ))
            })
            .collect();
        let inputs = entries
            .into_iter()
            .map(
                |(stream, input, upstream_stream, from, providers, resolver, stats)| {
                    let info = stats.info();
                    let cluster_hop = info
                        .provider
                        .as_deref()
                        .and_then(|p| self.upstream(p))
                        .is_some_and(|u| u.is_node());
                    // The ranking the source itself sees (the cluster's for nodes).
                    let ranked = match &resolver {
                        Some(r) => r.rank(&upstream_stream, &from),
                        None => self.rank(&upstream_stream, &providers),
                    };
                    LinkInputView {
                        stream,
                        input,
                        upstream_stream,
                        state: info.state.to_owned(),
                        reason: info.reason,
                        provider: info.provider,
                        transport: info.transport.to_owned(),
                        transport_rule: info.transport_origin,
                        srt: info.srt,
                        generation: info.generation,
                        via: info.via,
                        reconnects: stats.reconnects.get(),
                        bytes: stats.bytes.get(),
                        bitrate_bps: stats.bitrate_bps(),
                        cluster_hop,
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
                },
            )
            .collect();
        (upstreams, inputs)
    }

    /// What the derivation reads: per running upstream whether it is up, its catalogue (when
    /// a mirror rule names it) and the cached descriptors.
    #[must_use]
    pub fn snapshot(&self) -> super::derive::LinkSnapshot {
        let upstreams: Vec<Arc<Upstream>> = lock(&self.inner.upstreams).values().cloned().collect();
        let mut snap = super::derive::LinkSnapshot::default();
        if let Some(cluster) = &self.inner.store.config().cluster {
            for g in &cluster.groups {
                snap.groups.insert(
                    g.id.clone(),
                    g.nodes
                        .iter()
                        .filter(|n| **n != cluster.id)
                        .cloned()
                        .collect(),
                );
            }
        }
        for up in upstreams {
            let (catalogue, next) = up.catalogue_view();
            if let Some(n) = next {
                snap.next_expiry = Some(snap.next_expiry.map_or(n, |m: Duration| m.min(n)));
            }
            let descriptors = {
                let s = lock(&up.shared);
                s.descriptors
                    .iter()
                    .filter_map(|(id, slot)| match slot {
                        Slot::Present(c) => Some((id.clone(), Arc::clone(&c.descriptor))),
                        Slot::Absent => None,
                    })
                    .collect()
            };
            snap.upstreams.insert(
                up.id.clone(),
                super::derive::UpstreamSnapshot {
                    up: up.state().0 == UpstreamState::Up,
                    url: up.spec.url.clone(),
                    catalogue,
                    descriptors,
                    ceiling: up.spec.mirror,
                },
            );
        }
        snap
    }

    /// Per upstream: a token that moves whenever the upstream's guide data moved (the guide
    /// revision of the whole server as its watch said, and the guide revisions of the
    /// descriptors cached from it) or the upstream came back up. What mirrors the guide
    /// refreshes when it changes.
    #[must_use]
    pub fn epg_tokens(&self) -> BTreeMap<String, String> {
        use std::hash::{Hash, Hasher};
        let ups: Vec<Arc<Upstream>> = lock(&self.inner.upstreams).values().cloned().collect();
        ups.into_iter()
            .map(|up| {
                let s = lock(&up.shared);
                let mut revisions: Vec<(&str, &str)> = s
                    .descriptors
                    .iter()
                    .filter_map(|(id, slot)| match slot {
                        Slot::Present(c) => c
                            .descriptor
                            .epg
                            .as_ref()
                            .map(|e| (id.as_str(), e.revision.as_str())),
                        Slot::Absent => None,
                    })
                    .collect();
                revisions.sort_unstable();
                let mut h = std::collections::hash_map::DefaultHasher::new();
                // An upstream that comes back is asked again at once (the source may have
                // given up for a while while it was away).
                (s.state == UpstreamState::Up).hash(&mut h);
                s.epg_revision.hash(&mut h);
                revisions.hash(&mut h);
                (up.id.clone(), format!("{:x}", h.finish()))
            })
            .collect()
    }

    /// Reads the catalogues of the mirrored upstreams that are up again (for a play request
    /// for a stream that is not derived yet), at most once per second. Returns after every
    /// read finished, or after `timeout`; false when nothing was asked (too soon, or no
    /// mirrored upstream is up).
    pub async fn refresh_mirrors(&self, timeout: Duration) -> bool {
        {
            let mut last = lock(&self.inner.last_refresh);
            if last.is_some_and(|t| t.elapsed() < REFRESH_EVERY) {
                return false;
            }
            *last = Some(Instant::now());
        }
        let ups: Vec<Arc<Upstream>> = lock(&self.inner.upstreams)
            .values()
            .filter(|u| *u.mirrored.borrow() && u.state().0 == UpstreamState::Up)
            .cloned()
            .collect();
        if ups.is_empty() {
            return false;
        }
        let waits = ups.into_iter().map(|up| async move {
            let mut target = 0;
            up.refresh.send_modify(|n| {
                *n += 1;
                target = *n;
            });
            let mut done = up.refreshed.subscribe();
            let _ = done.wait_for(|n| *n >= target).await;
        });
        tokio::time::timeout(timeout, futures_util::future::join_all(waits))
            .await
            .is_ok()
    }

    /// The streams upstream `id` offers this server (cached for 5 s), for the stream picker.
    /// `Ok(None)` when there is no such upstream.
    pub async fn catalogue_of(
        &self,
        id: &str,
    ) -> Result<Option<Arc<LinkUpstreamCatalogue>>, String> {
        let cached = || -> Option<Result<Option<Arc<LinkUpstreamCatalogue>>, String>> {
            if let Some((at, c)) = lock(&self.inner.picker).get(id)
                && at.elapsed() < PICKER_TTL
            {
                return Some(Ok(Some(Arc::clone(c))));
            }
            if let Some((at, e)) = lock(&self.inner.picker_failed).get(id)
                && at.elapsed() < PICKER_FAIL_TTL
            {
                return Some(Err(e.clone()));
            }
            None
        };
        if let Some(answer) = cached() {
            return answer;
        }
        let Some(up) = self.upstream(id) else {
            return Ok(None);
        };
        // Single flight: whoever comes second waits for the first read and takes its answer.
        let flight = Arc::clone(
            lock(&self.inner.picker_flight)
                .entry(id.to_owned())
                .or_default(),
        );
        let _turn = flight.lock().await;
        if let Some(answer) = cached() {
            return answer;
        }
        let answer = self.read_picker(id, &up).await;
        if let Err(e) = &answer {
            lock(&self.inner.picker_failed).insert(id.to_owned(), (Instant::now(), e.clone()));
        }
        answer.map(Some)
    }

    /// Reads the catalogue of `up` for the picker and caches it.
    async fn read_picker(
        &self,
        id: &str,
        up: &Upstream,
    ) -> Result<Arc<LinkUpstreamCatalogue>, String> {
        let Some(api) = up.api() else {
            let (state, error) = up.state();
            return Err(error.unwrap_or_else(|| format!("the upstream is {}", state.as_str())));
        };
        let read = read_catalogue(&api).await.map_err(|e| classify(&e).1)?;
        let (streams, truncated) = (read.streams, read.truncated);
        let answer = Arc::new(LinkUpstreamCatalogue {
            upstream: id.to_owned(),
            streams,
            truncated,
        });
        lock(&self.inner.picker).insert(id.to_owned(), (Instant::now(), Arc::clone(&answer)));
        lock(&self.inner.picker_failed).remove(id);
        Ok(answer)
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

/// What the dashboard shows of a cached descriptor.
fn summary_of(d: &LinkDescriptor) -> crate::dto::LinkStreamSummary {
    crate::dto::LinkStreamSummary {
        service: d.service.clone(),
        hints: d.hints.clone(),
        on_demand: d.state.on_demand,
        epg: d.epg.is_some(),
        preview: d.preview.is_some(),
        dvr: d.dvr.is_some(),
        dvr_mirror: d.dvr.as_ref().is_some_and(|b| b.mirror),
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
async fn drive(
    up: Arc<Upstream>,
    connector: Arc<dyn Connector>,
    cluster: Option<crate::cluster::ClusterService>,
) {
    let mut backoff = Backoff::new();
    loop {
        if up.cancel.is_cancelled() {
            return;
        }
        up.set_state(UpstreamState::Connecting, None);
        let connected = match (&cluster, up.node) {
            (Some(c), true) => connector.connect_node(&up.spec, c),
            (None, true) => Err("this node has not joined its cluster yet".to_owned()),
            (_, false) => connector.connect(&up.spec),
        };
        let api = match connected {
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
        let ended = match (&cluster, up.node) {
            (Some(c), true) => node_session(&up, &api, c, &mut up_since).await,
            _ => session(&up, &api, &mut up_since).await,
        };
        match ended {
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

/// `hello`: the protocol check and the clock; the upstream is up after it.
async fn greet(
    up: &Arc<Upstream>,
    api: &Arc<dyn UpstreamApi>,
    up_since: &mut Option<Instant>,
) -> Result<(), Ended> {
    let hello = match up.guarded(api.hello()).await {
        None => return Err(Ended::Cancelled),
        Some(Ok(h)) => h,
        Some(Err(e)) => return Err(Ended::from_error(&e)),
    };
    if hello.hello.protocol != PROTOCOL {
        return Err(Ended::Failed(
            UpstreamState::Incompatible,
            format!(
                "the upstream speaks link protocol {}, this server speaks {PROTOCOL}",
                hello.hello.protocol
            ),
        ));
    }
    if let Some(hint) = skew_hint(hello.skew_ms) {
        tracing::warn!(upstream = %up.id, "{hint}");
    }
    up.set_up(hello, Arc::clone(api));
    *up_since = Some(Instant::now());
    Ok(())
}

/// How often the session of a node upstream looks again without a notification.
const NODE_RECHECK: Duration = Duration::from_secs(5);

/// The generation recorded for a stream whose node catalogue was not read yet.
const UNKNOWN_GENERATION: u64 = u64::MAX;
/// The generation recorded for a stream the node's catalogue does not list.
const ABSENT_GENERATION: u64 = u64::MAX - 1;

/// One connection to another cluster node (task 15.4): `hello`, then the descriptors of the
/// wanted streams are fetched whenever their generation in the node's catalogue (which the
/// cluster heartbeat follows) moved. No watch loop. Ends when a request fails, or when the
/// view says the node is gone and a `hello` confirms it.
async fn node_session(
    up: &Arc<Upstream>,
    api: &Arc<dyn UpstreamApi>,
    cluster: &crate::cluster::ClusterService,
    up_since: &mut Option<Instant>,
) -> Ended {
    if let Err(e) = greet(up, api, up_since).await {
        return e;
    }
    let mut wanted_rx = up.wanted.subscribe();
    let mut mirrored_rx = up.mirrored.subscribe();
    let mut refresh_rx = up.refresh.subscribe();
    let mut changes = cluster.changes();
    let mut catalogue_read: Option<u64> = None;
    loop {
        changes.borrow_and_update();
        let wanted = wanted_rx.borrow_and_update().clone();
        up.forget_unwanted(&wanted);
        lock(&up.fetched_at).retain(|id, _| wanted.contains(id));
        let (state, seen, catalogue) = {
            let view = cluster.view();
            let peer = view.peer(&up.id);
            (
                peer.map(|p| p.state),
                peer.is_some_and(|p| p.last_ok.is_some()),
                peer.and_then(|p| p.catalogue.clone()),
            )
        };
        if seen && state != Some(crate::dto::NodeState::Up) {
            // The heartbeat lost the node: make sure, and end the session when it is gone.
            match up.guarded(api.hello()).await {
                None => return Ended::Cancelled,
                Some(Err(e)) => return Ended::from_error(&e),
                Some(Ok(_)) => {}
            }
        }
        let mut refetch = Vec::new();
        {
            let mut fetched_at = lock(&up.fetched_at);
            for id in &wanted {
                let now = match &catalogue {
                    None => UNKNOWN_GENERATION,
                    Some(c) => c
                        .streams
                        .iter()
                        .find(|e| e.id == *id)
                        .map_or(ABSENT_GENERATION, |e| e.link_generation),
                };
                let stale = up.slot(id).is_none()
                    || (now != UNKNOWN_GENERATION && fetched_at.get(id) != Some(&now));
                if stale {
                    refetch.push(id.clone());
                    fetched_at.insert(id.clone(), now);
                }
            }
        }
        match up.guarded(fetch_descriptors(up, api, refetch)).await {
            None => return Ended::Cancelled,
            Some(Err(e)) => return Ended::from_error(&e),
            Some(Ok(())) => {}
        }
        mirrored_rx.borrow_and_update();
        let generation = catalogue.as_ref().map(|c| c.generation);
        if *up.mirrored.borrow() && (catalogue_read.is_none() || catalogue_read != generation) {
            match up.guarded(sync_catalogue(up, api, &mut refresh_rx)).await {
                None => return Ended::Cancelled,
                Some(Err(e)) => return Ended::from_error(&e),
                Some(Ok(())) => catalogue_read = generation.or(Some(0)),
            }
        }
        tokio::select! {
            () = up.cancel.cancelled() => return Ended::Cancelled,
            changed = wanted_rx.changed() => {
                if changed.is_err() {
                    return Ended::Cancelled;
                }
            }
            changed = mirrored_rx.changed() => {
                if changed.is_err() {
                    return Ended::Cancelled;
                }
                catalogue_read = None;
            }
            changed = refresh_rx.changed() => {
                if changed.is_err() {
                    return Ended::Cancelled;
                }
                if let Some(Err(e)) = up.guarded(sync_catalogue(up, api, &mut refresh_rx)).await {
                    return Ended::from_error(&e);
                }
            }
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ended::Cancelled;
                }
            }
            () = tokio::time::sleep(NODE_RECHECK) => {}
        }
    }
}

/// One connection: `hello`, then the watch, until a request fails.
async fn session(
    up: &Arc<Upstream>,
    api: &Arc<dyn UpstreamApi>,
    up_since: &mut Option<Instant>,
) -> Ended {
    if let Err(e) = greet(up, api, up_since).await {
        return e;
    }
    let mut wanted_rx = up.wanted.subscribe();
    let mut mirrored_rx = up.mirrored.subscribe();
    let mut refresh_rx = up.refresh.subscribe();
    loop {
        // The cursor to follow from: one entry of the catalogue is all that is needed.
        let mut cursor = match up.guarded(patient(|| api.catalogue(None, 1))).await {
            None => return Ended::Cancelled,
            Some(Ok(page)) => {
                up.set_epg_revision(&page.epg_revision);
                page.cursor
            }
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
        // The catalogue of a mirrored upstream is read in full once, then whenever its
        // generation moves (and when a play request asks for it).
        mirrored_rx.borrow_and_update();
        match up.guarded(sync_catalogue(up, api, &mut refresh_rx)).await {
            None => return Ended::Cancelled,
            Some(Err(e)) => return Ended::from_error(&e),
            Some(Ok(())) => {}
        }
        loop {
            let watching = {
                let api = Arc::clone(api);
                tokio::spawn(async move {
                    let api = &api;
                    patient(|| api.watch(cursor, WATCH_WAIT)).await
                })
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
                    changed = mirrored_rx.changed() => {
                        if changed.is_err() {
                            return Ended::Cancelled;
                        }
                        mirrored_rx.borrow_and_update();
                        if let Some(Err(e)) = up.guarded(sync_catalogue(up, api, &mut refresh_rx)).await {
                            watching.abort();
                            return Ended::from_error(&e);
                        }
                    }
                    changed = refresh_rx.changed() => {
                        if changed.is_err() {
                            return Ended::Cancelled;
                        }
                        if let Some(Err(e)) = up.guarded(sync_catalogue(up, api, &mut refresh_rx)).await {
                            watching.abort();
                            return Ended::from_error(&e);
                        }
                    }
                }
            };
            up.set_epg_revision(&answer.epg_revision);
            if *up.mirrored.borrow()
                && up.catalogue_generation() != Some(answer.catalogue_generation)
            {
                match up.guarded(sync_catalogue(up, api, &mut refresh_rx)).await {
                    None => return Ended::Cancelled,
                    Some(Err(e)) => return Ended::from_error(&e),
                    Some(Ok(())) => {}
                }
            }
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
                // A stream that left is asked for once more: a renamed one answers under its
                // old id for a while, with a descriptor that names the new id (see
                // `super::renames`); any other answers 404 and is absent.
                refetch.push(entry.id.clone());
            }
            match up.guarded(fetch_descriptors(up, api, refetch)).await {
                None => return Ended::Cancelled,
                Some(Err(e)) => return Ended::from_error(&e),
                Some(Ok(())) => {}
            }
        }
    }
}

/// Reads the whole catalogue of a mirrored upstream (at most [`PICKER_MAX_STREAMS`] entries)
/// into it, then answers every refresh request seen so far. Reads nothing when no mirror
/// rule names the upstream.
async fn sync_catalogue(
    up: &Arc<Upstream>,
    api: &Arc<dyn UpstreamApi>,
    refresh_rx: &mut watch::Receiver<u64>,
) -> Result<(), FetchError> {
    let asked = *refresh_rx.borrow_and_update();
    if *up.mirrored.borrow() {
        let read = read_catalogue(api).await?;
        if read.truncated {
            tracing::warn!(
                upstream = %up.id,
                "the upstream offers more than {PICKER_MAX_STREAMS} streams (or its catalogue does not end): only the first are mirrored"
            );
        }
        up.set_catalogue(read.generation, read.streams);
    }
    up.refreshed.send_modify(|n| *n = (*n).max(asked));
    Ok(())
}

/// How often a request the peer refused as too many (a signed `429`, or a signed `503
/// busy`) is asked again before the failure counts.
const PATIENT_TRIES: u32 = 6;
/// The pause before the first repeat (it grows with each repeat).
const PATIENT_PAUSE: Duration = Duration::from_secs(1);

/// Whether `e` says "too many requests, slow down" (the peer verified us: nothing is wrong
/// with the connection).
fn slow_down(e: &FetchError) -> bool {
    matches!(e, FetchError::Busy) || e.signed_status() == Some(429)
}

/// Runs `call` and repeats it behind a growing pause while the peer says to slow down, so a
/// rate limit pauses the session instead of ending it (and refetching everything).
pub(crate) async fn patient<T, F, Fut>(mut call: F) -> Result<T, FetchError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, FetchError>>,
{
    let mut tries = 0;
    loop {
        match call().await {
            Err(e) if slow_down(&e) && tries < PATIENT_TRIES => {
                tries += 1;
                tokio::time::sleep(PATIENT_PAUSE.saturating_mul(tries)).await;
            }
            other => return other,
        }
    }
}

/// Entries asked for per catalogue page.
const CATALOGUE_PAGE: usize = 500;
/// Most pages of one catalogue read: enough for [`PICKER_MAX_STREAMS`] plus a few short pages.
const CATALOGUE_MAX_PAGES: usize = PICKER_MAX_STREAMS.div_ceil(CATALOGUE_PAGE) + 4;
/// Longest time one catalogue read may take.
const CATALOGUE_DEADLINE: Duration = Duration::from_secs(20);

/// One read of a catalogue.
#[derive(Debug, Default)]
pub(crate) struct CatalogueRead {
    pub(crate) generation: u64,
    pub(crate) streams: Vec<LinkCatalogueEntry>,
    /// Not everything was read (too many streams, too many pages, or pages that brought
    /// nothing new).
    pub(crate) truncated: bool,
}

/// Reads a whole catalogue, bounded: at most [`PICKER_MAX_STREAMS`] entries and
/// [`CATALOGUE_MAX_PAGES`] pages, stopping at a page that brings no new entry, within
/// [`CATALOGUE_DEADLINE`]. A publisher that keeps answering `next` cannot hold the session.
pub(crate) async fn read_catalogue(
    api: &Arc<dyn UpstreamApi>,
) -> Result<CatalogueRead, FetchError> {
    let read = async {
        let mut out = CatalogueRead::default();
        let mut seen: HashSet<String> = HashSet::new();
        let mut next: Option<String> = None;
        for page_no in 0..CATALOGUE_MAX_PAGES {
            let page = patient(|| api.catalogue(next.as_deref(), CATALOGUE_PAGE)).await?;
            if page_no == 0 {
                out.generation = page.catalogue_generation;
            }
            let before = out.streams.len();
            for e in page.streams {
                if seen.insert(e.id.clone()) {
                    out.streams.push(e);
                }
            }
            if out.streams.len() >= PICKER_MAX_STREAMS {
                out.truncated = out.streams.len() > PICKER_MAX_STREAMS || page.next.is_some();
                out.streams.truncate(PICKER_MAX_STREAMS);
                return Ok(out);
            }
            match page.next {
                None => return Ok(out),
                Some(_) if out.streams.len() == before => {
                    // A page that brought nothing new: the cursor does not move on.
                    out.truncated = true;
                    return Ok(out);
                }
                Some(n) => next = Some(n),
            }
        }
        out.truncated = true;
        Ok(out)
    };
    tokio::time::timeout(CATALOGUE_DEADLINE, read)
        .await
        .unwrap_or_else(|_| {
            Err(FetchError::Unreachable(
                "reading the catalogue took too long".to_owned(),
            ))
        })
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
            let r = patient(|| api.descriptor(&id, etag.as_deref())).await;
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
    use crate::link::client::{DvrAnswer, DvrAsk, EpgDocument, FetchedDescriptor, Hello, TsFeed};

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
        /// The entries of the catalogue and its generation.
        pub catalogue: Vec<LinkCatalogueEntry>,
        /// The generation of the catalogue.
        pub catalogue_generation: u64,
        /// The `next` every catalogue page answers (a publisher whose catalogue never ends).
        pub catalogue_next: Option<String>,
        /// Catalogue pages asked for.
        pub catalogue_pages: usize,
        /// The cursor of the catalogue.
        pub cursor: u64,
        /// The chunks `open_ts` hands out, per call; `None` is a stream that never ends or
        /// delivers.
        pub ts: HashMap<String, VecDeque<Vec<TsItem>>>,
        /// The guide document `open_epg` hands out: its `ETag` and its bytes.
        pub epg: Option<(String, Vec<u8>)>,
        /// The picture `preview` hands out: its `ETag` and its bytes; `None` answers 404.
        pub preview: Option<(String, Vec<u8>)>,
        /// An error `preview` answers instead of the picture.
        pub preview_error: Option<FetchError>,
        /// How long `preview` takes to answer.
        pub preview_delay: Duration,
        /// What `open_dvr` answers, by file name (`None` for a name: `HTTP 404`).
        pub dvr: HashMap<String, DvrReply>,
        /// An error `open_dvr` answers for every file.
        pub dvr_error: Option<FetchError>,
    }

    /// The scripted answer of one catch-up file.
    #[derive(Debug, Clone, Default)]
    pub struct DvrReply {
        /// The status.
        pub status: u16,
        /// The headers (lower-case names).
        pub headers: Vec<(&'static str, String)>,
        /// The body, in chunks.
        pub chunks: Vec<Bytes>,
        /// Instead of `chunks`: a body that never ends, counted here.
        pub endless: Option<Arc<EndlessCounter>>,
    }

    /// What an endless body was asked for, and whether it was let go.
    #[derive(Debug, Default)]
    pub struct EndlessCounter {
        /// Chunks pulled.
        pub pulls: AtomicUsize,
        /// The body was dropped (the upstream connection closed).
        pub dropped: std::sync::atomic::AtomicBool,
    }

    /// Chunks of [`crate::link::dvr_proxy::CHUNK`] bytes for ever.
    struct EndlessFeed(Arc<EndlessCounter>);

    #[async_trait]
    impl TsFeed for EndlessFeed {
        async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
            self.0.pulls.fetch_add(1, Ordering::SeqCst);
            Ok(Some(Bytes::from(vec![0x47; crate::link::dvr_proxy::CHUNK])))
        }
    }

    impl Drop for EndlessFeed {
        fn drop(&mut self) {
            self.0.dropped.store(true, Ordering::SeqCst);
        }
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
        /// `preview` requests.
        pub preview_calls: AtomicUsize,
        /// The stream and the `If-None-Match` value of every `preview` request.
        pub preview_tags: Mutex<Vec<(String, Option<String>)>>,
        /// The stream, file and ask of every `open_dvr` request.
        pub dvr_asks: Mutex<Vec<(String, String, DvrAsk)>>,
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
                rotate: false,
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
            let mut s = lock(&self.script);
            s.catalogue_pages += 1;
            Ok(LinkCataloguePage {
                next: s.catalogue_next.clone(),
                streams: s.catalogue.clone(),
                catalogue_generation: s.catalogue_generation,
                cursor: s.cursor,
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

        async fn open_epg(
            &self,
            etag: Option<&str>,
            _head: Duration,
            _idle: Duration,
        ) -> Result<Option<EpgDocument>, FetchError> {
            let script = lock(&self.script);
            match &script.epg {
                None => Err(FetchError::Unreachable("HTTP 404".to_owned())),
                Some((tag, _)) if etag == Some(tag.as_str()) => Ok(None),
                Some((tag, bytes)) => Ok(Some(EpgDocument {
                    etag: Some(tag.clone()),
                    length: Some(bytes.len() as u64),
                    body: Box::new(ScriptedFeed {
                        items: VecDeque::from([Ok(Some(Bytes::from(bytes.clone()))), Ok(None)]),
                    }),
                })),
            }
        }

        async fn preview(
            &self,
            stream: &str,
            etag: Option<&str>,
        ) -> Result<Option<crate::link::client::FetchedPicture>, FetchError> {
            self.preview_calls.fetch_add(1, Ordering::Relaxed);
            lock(&self.preview_tags).push((stream.to_owned(), etag.map(str::to_owned)));
            let (delay, error, picture) = {
                let script = lock(&self.script);
                (
                    script.preview_delay,
                    script.preview_error.clone(),
                    script.preview.clone(),
                )
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if let Some(e) = error {
                return Err(e);
            }
            match picture {
                None => Err(FetchError::Unreachable("HTTP 404".to_owned())),
                Some((tag, _)) if etag == Some(tag.as_str()) => Ok(None),
                Some((tag, bytes)) => Ok(Some(crate::link::client::FetchedPicture {
                    bytes: Bytes::from(bytes),
                    etag: Some(tag),
                })),
            }
        }

        async fn open_dvr(
            &self,
            stream: &str,
            file: &str,
            ask: &DvrAsk,
        ) -> Result<DvrAnswer, FetchError> {
            lock(&self.dvr_asks).push((stream.to_owned(), file.to_owned(), ask.clone()));
            let script = lock(&self.script);
            if let Some(e) = &script.dvr_error {
                return Err(e.clone());
            }
            let Some(reply) = script.dvr.get(file).cloned() else {
                return Ok(DvrAnswer {
                    status: 404,
                    headers: Vec::new(),
                    body: Box::new(ScriptedFeed {
                        items: VecDeque::from([Ok(None)]),
                    }),
                });
            };
            let body: Box<dyn TsFeed> = match reply.endless {
                Some(counter) => Box::new(EndlessFeed(counter)),
                None => Box::new(ScriptedFeed {
                    items: reply
                        .chunks
                        .into_iter()
                        .map(|c| Ok(Some(c)))
                        .chain([Ok(None)])
                        .collect(),
                }),
            };
            Ok(DvrAnswer {
                status: reply.status,
                headers: reply.headers,
                body,
            })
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
        test_state_with("", input_extra)
    }

    /// Like [`test_state`], with `link_extra` added to the keys of `link` (for example
    /// `, "mirrors": [...]`).
    pub fn test_state_with(link_extra: &str, input_extra: &str) -> (LinkState, Arc<FakeConnector>) {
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
                        {{ "id": "hq2", "url": "https://hq2.example.net", "peer": "edge", "key": "{key}" }} ] {link_extra} }},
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
    async fn the_guide_token_follows_the_guide_revisions_and_the_connection() {
        use crate::dto::{LinkEpgBlock, LinkWatchAnswer};

        let (state, connector) = state("");
        let hq = connector.fake("hq");
        let with_guide = |generation: u64, revision: &str| {
            let mut d = descriptor("ch1", generation, true, &["o"]);
            d.epg = Some(LinkEpgBlock {
                revision: revision.to_owned(),
                channel: "ch1".to_owned(),
                ..LinkEpgBlock::default()
            });
            d
        };
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.descriptors.insert("ch1".into(), with_guide(1, "r1"));
        }
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        let first = state.epg_tokens()["hq"].clone();
        assert_eq!(
            state.epg_tokens()["hq"],
            first,
            "stable while nothing moves"
        );

        // The guide of the stream moved: its descriptor says so.
        {
            let mut s = hq.script.lock().unwrap();
            s.descriptors.insert("ch1".into(), with_guide(2, "r2"));
            s.watches.push_back(Ok(changed(5, &[("ch1", Some(2))])));
        }
        tokio::time::sleep(Duration::from_secs(26)).await;
        settle().await;
        let second = state.epg_tokens()["hq"].clone();
        assert_ne!(second, first);

        // Any guide source of the upstream moved: its watch says so.
        hq.script
            .lock()
            .unwrap()
            .watches
            .push_back(Ok(LinkWatchAnswer {
                cursor: 6,
                epg_revision: "boot.9".to_owned(),
                ..LinkWatchAnswer::default()
            }));
        tokio::time::sleep(Duration::from_secs(26)).await;
        settle().await;
        let third = state.epg_tokens()["hq"].clone();
        assert_ne!(third, second);
        assert_eq!(
            state.upstream("hq").unwrap().epg_revision().as_deref(),
            Some("boot.9")
        );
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
        {
            let mut s = hq.script.lock().unwrap();
            s.descriptors.remove("ch1");
            s.watches.push_back(Ok(changed(6, &[("ch1", None)])));
        }
        tokio::time::sleep(Duration::from_secs(26)).await;
        settle().await;
        assert_eq!(rank_of(&state)[1].1, "missing");
        assert_eq!(rank_of(&state)[0], ("hq".to_owned(), "missing"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_renamed_stream_is_announced_by_the_descriptor_of_its_old_id() {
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
        assert!(state.announced_renames().is_empty());
        // The publisher renames ch1: the watch says it left, and the old id answers with the
        // renamed stream for a while.
        {
            let mut s = hq.script.lock().unwrap();
            s.descriptors
                .insert("ch1".into(), descriptor("ch-one", 2, true, &["o"]));
            s.watches.push_back(Ok(changed(5, &[("ch1", None)])));
        }
        tokio::time::sleep(Duration::from_secs(26)).await;
        settle().await;
        let announced = state.announced_renames();
        assert_eq!(announced["hq"]["ch1"], "ch-one", "{announced:?}");
        assert!(!announced.contains_key("hq2"));
        // The stream stays pullable under its old id meanwhile.
        assert!(state.upstream("hq").unwrap().descriptor("ch1").is_some());
        // hq2 answered that it does not have the stream: it does not hold the input back.
        assert!(state.lacks("hq2", "ch1"));
        assert!(!state.lacks("hq", "ch1"));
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

    fn entry(id: &str) -> LinkCatalogueEntry {
        LinkCatalogueEntry {
            id: id.to_owned(),
            generation: 1,
            on_air: true,
            ..LinkCatalogueEntry::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limit_pauses_a_request_instead_of_failing_it() {
        use std::sync::atomic::AtomicU32;
        let calls = AtomicU32::new(0);
        let r: Result<u32, FetchError> = super::patient(|| async {
            match calls.fetch_add(1, Ordering::Relaxed) {
                0 => Err(FetchError::Unreachable("HTTP 429".to_owned())),
                1 => Err(FetchError::Busy),
                n => Ok(n),
            }
        })
        .await;
        assert_eq!(r.unwrap(), 2);
        // Another failure is not repeated.
        let calls = AtomicU32::new(0);
        let r: Result<u32, FetchError> = super::patient(|| async {
            calls.fetch_add(1, Ordering::Relaxed);
            Err(FetchError::Unreachable("HTTP 404".to_owned()))
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        // A peer that keeps saying slow down fails in the end.
        let calls = AtomicU32::new(0);
        let r: Result<u32, FetchError> = super::patient(|| async {
            calls.fetch_add(1, Ordering::Relaxed);
            Err(FetchError::Busy)
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), super::PATIENT_TRIES + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_mirrored_catalogue_is_followed_and_a_stream_that_left_it_has_a_grace_period() {
        let (state, connector) = super::testing::test_state_with(
            r#", "mirrors": [{ "id": "all", "from": ["hq"], "outputs": [{ "type": "hls", "id": "hls" }] }]"#,
            "",
        );
        let store = state.inner.store.clone();
        let deriver = super::super::derive::Deriver::new(store.clone(), state.clone());
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.catalogue = vec![entry("a"), entry("b")];
            s.catalogue_generation = 1;
        }
        connector.fake("hq2").script.lock().unwrap().hello = Some(hello(1, 0));
        settle().await;
        let snap = state.snapshot();
        assert_eq!(snap.upstreams["hq"].catalogue.as_ref().unwrap().len(), 2);
        assert!(
            snap.upstreams["hq2"].catalogue.is_none(),
            "only mirrored upstreams are read"
        );
        assert!(deriver.refresh_now().0);
        let effective = store.effective();
        assert!(effective.stream("a").is_some() && effective.stream("b").is_some());
        assert!(
            store.config().stream("a").is_none(),
            "never in the file config"
        );
        // The derived streams' inputs make the state want their descriptors.
        state.apply(&effective);
        assert!(state.upstream("hq").unwrap().wanted.borrow().contains("a"));

        // `b` leaves the catalogue: the watch says the catalogue moved.
        {
            let mut s = hq.script.lock().unwrap();
            s.catalogue = vec![entry("a")];
            s.catalogue_generation = 2;
            s.watches.push_back(Ok(crate::dto::LinkWatchAnswer {
                cursor: 1,
                catalogue_generation: 2,
                ..crate::dto::LinkWatchAnswer::default()
            }));
        }
        // The watch that runs now ends after its wait; the next one gets the answer.
        tokio::time::sleep(WATCH_WAIT + Duration::from_secs(1)).await;
        settle().await;
        let (_, next) = deriver.refresh_now();
        assert!(
            store.effective().stream("b").is_some(),
            "still in its grace period"
        );
        let next = next.expect("an expiry is scheduled");
        assert!(next <= CATALOGUE_GRACE);
        tokio::time::sleep(next + Duration::from_millis(10)).await;
        assert!(deriver.refresh_now().0);
        assert!(
            store.effective().stream("b").is_none(),
            "gone after the grace period"
        );
        assert!(store.effective().stream("a").is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_rotation_keeps_the_catalogue_and_the_derived_streams() {
        let (state, connector) = super::testing::test_state_with(
            r#", "mirrors": [{ "id": "all", "from": ["hq"] }]"#,
            "",
        );
        let store = state.inner.store.clone();
        let deriver = super::super::derive::Deriver::new(store.clone(), state.clone());
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.catalogue = vec![entry("a"), entry("b")];
        }
        settle().await;
        assert!(deriver.refresh_now().0);
        // The key of `hq` rotates: its task is replaced.
        let mut rotated = (*store.config()).clone();
        rotated.link.upstreams[0].previous_key = Some(rotated.link.upstreams[0].key.clone());
        rotated.link.upstreams[0].key =
            gammity_config::Secret::new("fedcba9876543210fedcba9876543210-rotated");
        hq.script.lock().unwrap().hello = None; // the new task cannot connect yet
        // A snapshot that holds the old upstream (taken just before the replacement).
        let old = state.upstream("hq").unwrap();
        state.apply(&Arc::new(rotated));
        settle().await;
        assert_eq!(connector.connects.lock().unwrap()["hq"], 2, "a new task");
        let snap = state.snapshot();
        assert_eq!(
            snap.upstreams["hq"].catalogue.as_ref().map(Vec::len),
            Some(2),
            "the catalogue is carried over"
        );
        assert_eq!(
            old.catalogue_view().0.map(|c| c.len()),
            Some(2),
            "the replaced upstream still has its catalogue for a snapshot that read it"
        );
        assert!(!deriver.refresh_now().0, "the derived streams stay");
        let effective = store.effective();
        assert!(effective.stream("a").is_some() && effective.stream("b").is_some());
    }

    /// A play request for a stream the watch has not reported yet: the miss reads the
    /// catalogue, derives and waits for the apply, also when the background deriver (woken
    /// by the fresh catalogue) wins the race and sets the overlay first.
    #[tokio::test(start_paused = true)]
    async fn a_play_miss_finds_a_stream_the_watch_has_not_reported() {
        for background in [false, true] {
            let (state, connector) = super::testing::test_state_with(
                r#", "mirrors": [{ "id": "all", "from": ["hq"] }]"#,
                "",
            );
            let store = state.inner.store.clone();
            let deriver = super::super::derive::Deriver::new(store.clone(), state.clone());
            let cancel = CancellationToken::new();
            if background {
                deriver.spawn(cancel.clone());
            }
            // The runtime: marks every overlay as applied.
            {
                let deriver = deriver.clone();
                let mut changes = store.overlay_changes();
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            () = cancel.cancelled() => return,
                            r = changes.changed() => {
                                if r.is_err() {
                                    return;
                                }
                                let g = *changes.borrow_and_update();
                                deriver.mark_applied(g);
                            }
                        }
                    }
                });
            }
            let hq = connector.fake("hq");
            {
                let mut s = hq.script.lock().unwrap();
                s.hello = Some(hello(1, 0));
                s.catalogue = vec![entry("a")];
            }
            settle().await;
            deriver.refresh_now();
            settle().await;
            assert!(store.effective().stream("new").is_none());
            // Added upstream; the watch (which waits 25 s) does not say so.
            hq.script.lock().unwrap().catalogue = vec![entry("a"), entry("new")];
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert!(deriver.play_miss().await, "background {background}");
            assert!(store.effective().stream("new").is_some());
            // A miss for something that does not exist upstream finds nothing.
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert!(!deriver.play_miss().await, "background {background}");
            cancel.cancel();
        }
    }

    #[tokio::test]
    async fn a_catalogue_that_never_ends_is_read_with_bounds() {
        let fake = Arc::new(super::testing::Fake::default());
        let api: Arc<dyn UpstreamApi> = Arc::clone(&fake) as Arc<dyn UpstreamApi>;
        // Every page answers the same entries and another `next`: stops at the page that
        // brings nothing new.
        {
            let mut s = fake.script.lock().unwrap();
            s.catalogue = vec![entry("a"), entry("b")];
            s.catalogue_next = Some("again".into());
        }
        let read = read_catalogue(&api).await.unwrap();
        assert_eq!(read.streams.len(), 2);
        assert!(read.truncated);
        assert_eq!(fake.script.lock().unwrap().catalogue_pages, 2);
        // Empty pages with a `next`: the same.
        {
            let mut s = fake.script.lock().unwrap();
            s.catalogue.clear();
            s.catalogue_pages = 0;
        }
        let read = read_catalogue(&api).await.unwrap();
        assert!(read.streams.is_empty() && read.truncated);
        assert_eq!(fake.script.lock().unwrap().catalogue_pages, 1);
        // A normal catalogue ends at its last page.
        {
            let mut s = fake.script.lock().unwrap();
            s.catalogue = vec![entry("a")];
            s.catalogue_next = None;
        }
        let read = read_catalogue(&api).await.unwrap();
        assert!(!read.truncated && read.streams.len() == 1);
        const { assert!(CATALOGUE_MAX_PAGES <= 20) };
    }

    #[tokio::test(start_paused = true)]
    async fn a_refresh_rereads_the_mirrored_catalogues_at_most_once_a_second() {
        let (state, connector) = super::testing::test_state_with(
            r#", "mirrors": [{ "id": "all", "from": ["hq"] }]"#,
            "",
        );
        let hq = connector.fake("hq");
        {
            let mut s = hq.script.lock().unwrap();
            s.hello = Some(hello(1, 0));
            s.catalogue = vec![entry("a")];
        }
        settle().await;
        hq.script.lock().unwrap().catalogue = vec![entry("a"), entry("new")];
        assert!(state.refresh_mirrors(Duration::from_secs(2)).await);
        let snap = state.snapshot();
        assert_eq!(snap.upstreams["hq"].catalogue.as_ref().unwrap().len(), 2);
        assert!(
            !state.refresh_mirrors(Duration::from_secs(2)).await,
            "too soon"
        );
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(state.refresh_mirrors(Duration::from_secs(2)).await);
    }
}
