//! The publisher side of the gammity link (AD-72, task 15L.2): a server that offers streams
//! to named peers over `/link/v1/`, default closed.
//!
//! - [`grants`]: who may read what, as pure functions of the config.
//! - [`guard`]: the middleware in front of `/link/v1/`: no peers, no protocol (404 without
//!   any signature work); then the signed transport of [`crate::peer`] in the domain
//!   [`LINK`] with the keys of `link.peers`, the `allow` list of the peer (refused exactly
//!   like an unknown peer or a bad signature) and a rate limit per peer on the small routes.
//! - [`serve_epg`]: `GET /link/v1/epg.xml.gz`, the guide of the streams a peer may see.
//! - [`serve_preview`]: `GET /link/v1/streams/{id}/preview.jpg`, the picture of the stream's
//!   preview output (task 15L.7); [`preview_relay`] is the subscriber's side of it.
//! - [`serve_dvr`]: `GET /link/v1/streams/{id}/dvr/<file>`, catch-up through the playback
//!   code in its peer mode (task 15L.8); [`dvr_proxy`] is the subscriber's side of it.
//! - [`serve_extents`]: `GET /link/v1/streams/{id}/dvr/extents...`, the raw archive for the
//!   `dvr_mirror` share (task 15L.9); [`dvr_mirror`] is the subscriber's side of it.
//! - [`serve_ts`]: `GET /link/v1/streams/{id}/ts`, the stream's bus with the slow-consumer
//!   rule of the HTTP-TS output, counted as demand for on-demand streams.
//! - [`serve_srt`]: the same stream over SRT (task 15L.11), on its own UDP listener: every
//!   caller is authorised in the SRT handshake with the same link keys.
//! - [`sessions`]: the peer sessions, apart from the viewer sessions.
//!
//! **The audience of a link signature** is the publisher's *link id*: `link.id`, else
//! `cluster.id`, else the link id kept in `<data_dir>/link/instance.json` (the host name of
//! the first start, or the instance id of an install from before that). A subscriber knows
//! it from its own config (the upstream's `publisher`, by default the upstream's id) before
//! its first request, so `hello` is signed and checked like every other request: there is no
//! unsigned or audience-free bootstrap call. Changing the link id replaces the verifier (a
//! request signed for the old id cannot verify for the new one, so its nonces need not be
//! carried over).
//!
//! Keys are resolved when the config changes and never leave this module: not in answers,
//! logs, errors or the audit log.
//!
//! **Inside a cluster** (task 15.4) every other node is a peer that may read everything,
//! with link keys derived from the cluster secret ([`crate::cluster::link_keys`]). Those
//! requests are answered on listeners with the `cluster` role only, by an endpoint of their
//! own whose audience is this node's id; a `link.peers` id is refused there, and a node id
//! is refused on a listener with only the `link` role.

pub mod advertise;
pub mod catalogue;
pub mod client;
pub mod derive;
pub mod descriptor;
pub mod dvr_mirror;
pub mod dvr_proxy;
pub mod facts;
pub mod follow;
pub mod generation;
pub mod grants;
pub mod guard;
pub mod mirror_epg;
pub mod preview_relay;
pub mod renames;
pub mod resolver;
pub mod rotation;
pub mod serve_dvr;
pub mod serve_epg;
pub mod serve_extents;
pub mod serve_preview;
pub mod serve_srt;
pub mod serve_ts;
pub mod sessions;
pub mod source;
pub mod state;
pub mod watch;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use arc_swap::ArcSwap;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use gammity_config::model::{Config, LinkStreams, MIN_LINK_KEY_LEN};
use gammity_config::secret::Secret;
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::RuntimeRegistry;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::dto::{
    LinkOverview, LinkPeerView, LinkRefusalCount, LinkSessionView, LinkSrtStats, LinkSrtView,
};
use crate::peer::auth::{KeyRing, LINK, Secrets, SigningKeys, Verifier, now_ms};
use crate::peer::{PeerEndpoint, PeerSender, RoutePolicy, refuse};
use sessions::PeerSessions;

/// The prefix of the link routes.
pub const PREFIX: &str = "/link/v1";

/// Version of the link protocol (`hello.protocol`).
pub const PROTOCOL: u32 = 1;

/// Features this publisher speaks (`hello.features`); a subscriber ignores unknown names.
pub const FEATURES: &[&str] = &[
    "ts_http",
    "descriptor",
    "catalogue",
    "watch",
    "epg",
    "preview",
    "dvr",
    "dvr_extents",
];

/// Reason of a session closed by an operator.
pub const REASON_CLOSED_BY_OPERATOR: &str = "closed_by_operator";
/// Reason of a session whose peer lost its grant (removed, disabled, or the stream left it).
pub const REASON_GRANT_REVOKED: &str = "grant_revoked";
/// Why a pull ended: the component filter of the peer or the stream's `link` output changed.
pub const REASON_FILTER_CHANGED: &str = "filter_changed";

/// The refusal reasons counted in `gammity_link_refusals_total{reason}`.
pub const REFUSAL_REASONS: [&str; 9] = [
    "unknown_peer",
    "bad_signature",
    "address",
    "stale",
    "replay",
    "malformed",
    "busy",
    "rate_limited",
    "max_streams",
];

/// The keys of the enabled, usable peers of the running config.
#[derive(Debug, Default)]
struct RingState {
    keys: HashMap<String, Arc<SigningKeys>>,
    /// Configured peers whose keys could not be resolved.
    unusable: HashSet<String>,
}

/// The [`KeyRing`] of `/link/v1/`: replaced as a whole when the config changes, so the
/// verifier (and its nonce cache) stays.
#[derive(Debug, Default)]
struct LinkRing {
    state: ArcSwap<RingState>,
}

impl KeyRing for LinkRing {
    fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
        self.state.load().keys.get(sender).cloned()
    }
}

/// The ids this server keeps in `<data_dir>/link/instance.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredIds {
    /// The instance id (random, unique per install): what `via` lists.
    pub(crate) instance: String,
    /// The link id used while `link.id` is empty: the host name of the first start, or the
    /// instance id of an install that predates that.
    pub(crate) link_id: String,
}

/// The instance id of this server, shared by the publisher (descriptors) and the subscriber
/// (loop detection): `cluster.id`, else the id kept in `<data_dir>/link/instance.json`. The
/// same file keeps the default link id.
#[derive(Debug)]
pub(crate) struct InstanceCell {
    store: ConfigStore,
    cached: Mutex<Option<StoredIds>>,
}

impl InstanceCell {
    fn new(store: ConfigStore) -> Self {
        Self {
            store,
            cached: Mutex::new(None),
        }
    }

    /// The stored ids (created on first use; in-memory ids when the file cannot be written).
    fn stored(&self, config: &Config) -> StoredIds {
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ids) = cached.as_ref() {
            return ids.clone();
        }
        let file = gammity_config::data_dir(config, self.store.path())
            .join("link")
            .join("instance.json");
        let host = crate::sys::hostname();
        let ids = load_instance(&file, host.as_deref()).unwrap_or_else(|e| {
            tracing::warn!(
                file = %file.display(),
                "cannot keep the link instance id ({e}); using a temporary one until the next start"
            );
            let instance = random_id();
            StoredIds {
                link_id: host
                    .as_deref()
                    .and_then(link_id_from_host)
                    .unwrap_or_else(|| instance.clone()),
                instance,
            }
        });
        *cached = Some(ids.clone());
        ids
    }

    /// The instance id: `cluster.id`, else the stored one.
    pub(crate) fn get(&self, config: &Config) -> String {
        if let Some(cluster) = &config.cluster {
            return cluster.id.clone();
        }
        self.stored(config).instance
    }

    /// The link id while `link.id` is empty: `cluster.id` (this node's own id in the cluster)
    /// publisher), else the stored link id.
    pub(crate) fn default_link_id(&self, config: &Config) -> String {
        if let Some(cluster) = &config.cluster {
            return cluster.id.clone();
        }
        self.stored(config).link_id
    }

    /// The id when it was already needed.
    pub(crate) fn peek(&self) -> Option<String> {
        self.cached
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|ids| ids.instance.clone())
    }
}

/// The cluster side of `/link/v1/` (task 15.4): the membership and the endpoint that
/// verifies the link signatures of the other nodes.
#[derive(Debug)]
pub(crate) struct ClusterLink {
    pub(crate) ring: Arc<crate::cluster::link_keys::NodeRing>,
    pub(crate) endpoint: Arc<PeerEndpoint>,
}

/// The roles of the listener a `/link/v1/` request came in on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkListener {
    /// The listener has the `link` role: `link.peers` are answered.
    pub link: bool,
    /// The listener has the `cluster` role: the other cluster nodes are answered.
    pub cluster: bool,
}

impl LinkListener {
    /// A listener with only the `link` role.
    pub const LINK: Self = Self {
        link: true,
        cluster: false,
    };
    /// A listener with only the `cluster` role.
    pub const CLUSTER: Self = Self {
        link: false,
        cluster: true,
    };
}

/// The endpoint for one link id.
#[derive(Debug)]
struct Published {
    id: String,
    endpoint: Arc<PeerEndpoint>,
}

#[derive(Debug)]
struct Inner {
    store: ConfigStore,
    runtime: RuntimeRegistry,
    ring: Arc<LinkRing>,
    /// The config the ring was built from (compared by pointer).
    seen: Mutex<Option<Arc<Config>>>,
    /// The file config and the config the link serves: its lowering of inline transcoding
    /// (AD-75), the same `Arc` without it.
    served: Mutex<Option<(Arc<Config>, Arc<Config>)>>,
    published: Mutex<Option<Published>>,
    instance: Arc<InstanceCell>,
    /// The subscriber side: upstreams, their descriptors, the `gammity` inputs (task 15L.4).
    state: state::LinkState,
    /// The derivation of the effective config from the link state (task 15L.5).
    deriver: derive::Deriver,
    sessions: PeerSessions,
    /// The SRT listener's state (task 15L.11).
    srt: serve_srt::SrtShared,
    /// The guide documents offered to peers, per distinct channel set (task 15L.6).
    epg_docs: serve_epg::EpgDocs,
    /// The timing of the mirrored guide.
    guide_timings: mirror_epg::GuideTimings,
    /// The pictures of the upstreams, for preview outputs with `source: "link"` (task
    /// 15L.7).
    preview_relay: Arc<preview_relay::PreviewRelay>,
    /// The catch-up relay of streams with `dvr.sync.mode: "proxy"` (task 15L.8).
    dvr_proxy: Arc<dvr_proxy::DvrProxy>,
    /// The archive copies of streams with `dvr.sync.mode: "mirror"` (task 15L.9).
    dvr_mirrors: dvr_mirror::DvrMirrors,
    /// The per-peer limits of the raw archive routes.
    extent_slots: serve_extents::ExtentSlots,
    /// The play routes, whose archive code answers the peers' catch-up requests.
    play: OnceLock<crate::PlayState>,
    /// The cluster this node is a member of, with the endpoint that answers the other nodes.
    cluster: OnceLock<ClusterLink>,
    refusals: [AtomicU64; REFUSAL_REASONS.len()],
    limiter: guard::RateLimiter,
    events: guard::EventLimiter,
    generations: generation::Generations,
    collector: tokio::sync::Mutex<facts::Collector>,
    waits: watch::Waits,
    /// The old ids of renamed streams that still reach them, and who read what lately.
    renames: renames::Renames,
    /// Follows the stream renames of the upstreams (see [`follow`]).
    follower: Arc<follow::Follower>,
    /// Unix seconds of the start of this run (salt of the guide revision).
    boot_s: u64,
}

/// The link publisher of this server. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct LinkPublisher {
    inner: Arc<Inner>,
}

/// Resolves a link key and refuses one shorter than [`MIN_LINK_KEY_LEN`] bytes. The error
/// names the path, never the value.
fn resolve_key(
    path: &str,
    key: &Secret,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<zeroize::Zeroizing<String>, String> {
    let value = zeroize::Zeroizing::new(
        key.resolve_with(lookup)
            .map_err(|e| format!("{path}: {e}"))?
            .into_owned(),
    );
    if value.len() < MIN_LINK_KEY_LEN {
        return Err(format!(
            "{path} is {} bytes long after resolving, at least {MIN_LINK_KEY_LEN} are needed",
            value.len()
        ));
    }
    Ok(value)
}

/// The keys of the enabled peers of `config` (`lookup` resolves `${env:NAME}`).
fn ring_state(config: &Config, lookup: &dyn Fn(&str) -> Option<String>) -> RingState {
    let mut state = RingState::default();
    for (i, peer) in config.link.peers.iter().enumerate() {
        if !peer.enabled {
            continue;
        }
        let key = resolve_key(&format!("link.peers[{i}].key"), &peer.key, lookup);
        let previous = peer
            .previous_key
            .as_ref()
            .map(|k| resolve_key(&format!("link.peers[{i}].previous_key"), k, lookup))
            .transpose();
        match (key, previous) {
            (Ok(key), Ok(previous)) => {
                let keys = SigningKeys::derive(
                    LINK,
                    Secrets {
                        current: key.as_bytes(),
                        previous: previous.as_ref().map(|p| p.as_bytes()),
                        next: None,
                    },
                );
                state.keys.insert(peer.id.clone(), Arc::new(keys));
            }
            (Err(e), _) | (_, Err(e)) => {
                tracing::error!(peer = %peer.id, "link peer cannot be used: {e}");
                state.unusable.insert(peer.id.clone());
            }
        }
    }
    state
}

/// The route policies of `/link/v1/`: the TS answers as a stream, everything else buffered.
fn route_policy(method: &Method, path: &str) -> RoutePolicy {
    if method == Method::GET
        && ((path.starts_with("/streams/") && (path.ends_with("/ts") || path.contains("/dvr/")))
            || path == "/epg.xml.gz")
    {
        RoutePolicy::STREAM
    } else if method == Method::GET && path == "/watch" {
        RoutePolicy::LONG_POLL
    } else {
        RoutePolicy::by_method(method)
    }
}

/// A new random instance id (32 hex characters).
fn random_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    crate::peer::auth::hex(&bytes)
}

/// Whether `id` may be kept as an id in `instance.json` (what a link id may be, and no more).
fn stored_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A link id made of the host name `host`: its first label, lower-case, every character
/// other than a-z, 0-9, `_` and `-` as `-` (runs of them once), without a leading or trailing
/// `-`, at most 64 characters. `None` when nothing usable is left (or the name is a
/// placeholder such as `localhost`).
pub(crate) fn link_id_from_host(host: &str) -> Option<String> {
    let label = host.trim().split('.').next().unwrap_or_default();
    let mut id = String::with_capacity(label.len());
    for c in label.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            c
        } else {
            '-'
        };
        if c == '-' && (id.is_empty() || id.ends_with('-')) {
            continue;
        }
        id.push(c);
    }
    let mut id = id.trim_matches(['-', '_']).to_owned();
    if id.len() > 64 {
        id.truncate(64);
        id = id.trim_end_matches(['-', '_']).to_owned();
    }
    (!id.is_empty() && !matches!(id.as_str(), "localhost" | "localhost-localdomain")).then_some(id)
}

/// Reads the ids of `file`, or creates them. A file of an earlier version holds only the
/// instance id: that id stays the link id, so the id the peers sign to never changes by
/// itself. A new file takes the link id from the host name `host` (the instance id when it
/// gives nothing usable).
fn load_instance(file: &Path, host: Option<&str>) -> std::io::Result<StoredIds> {
    if let Ok(text) = std::fs::read_to_string(file)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(instance) = v["instance"].as_str().filter(|id| stored_id_ok(id))
    {
        let link_id = v["link_id"]
            .as_str()
            .filter(|id| stored_id_ok(id))
            .unwrap_or(instance);
        return Ok(StoredIds {
            instance: instance.to_owned(),
            link_id: link_id.to_owned(),
        });
    }
    let instance = random_id();
    let link_id = host
        .and_then(link_id_from_host)
        .unwrap_or_else(|| instance.clone());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        format!("{}\n", json!({ "instance": instance, "link_id": link_id })),
    )?;
    std::fs::rename(&tmp, file)?;
    Ok(StoredIds { instance, link_id })
}

impl LinkPublisher {
    /// The publisher of the config in `store`, reading the streams of `runtime`.
    #[must_use]
    pub fn new(store: ConfigStore, runtime: RuntimeRegistry) -> Self {
        let instance = Arc::new(InstanceCell::new(store.clone()));
        let state = state::LinkState::new(store.clone(), Arc::clone(&instance));
        let timings = mirror_epg::GuideTimings::from_env();
        let dvr_proxy = Arc::new(dvr_proxy::DvrProxy::new(state.clone(), store.clone()));
        Self {
            inner: Arc::new(Inner {
                preview_relay: Arc::new(preview_relay::PreviewRelay::new(
                    state.clone(),
                    store.clone(),
                )),
                dvr_mirrors: dvr_mirror::DvrMirrors::new(
                    state.clone(),
                    store.clone(),
                    Arc::clone(&dvr_proxy),
                ),
                dvr_proxy,
                extent_slots: serve_extents::ExtentSlots::default(),
                play: OnceLock::new(),
                cluster: OnceLock::new(),
                state: state.clone(),
                deriver: derive::Deriver::new(store.clone(), state),
                instance,
                store,
                runtime,
                ring: Arc::new(LinkRing::default()),
                seen: Mutex::new(None),
                served: Mutex::new(None),
                published: Mutex::new(None),
                sessions: PeerSessions::default(),
                srt: serve_srt::SrtShared::default(),
                epg_docs: serve_epg::EpgDocs::with_rebuild_min(timings.rebuild_min),
                guide_timings: timings,
                refusals: Default::default(),
                limiter: guard::RateLimiter::default(),
                events: guard::EventLimiter::default(),
                generations: generation::Generations::new(generation::clock_base()),
                collector: tokio::sync::Mutex::default(),
                waits: watch::Waits::default(),
                renames: renames::Renames::default(),
                follower: Arc::default(),
                boot_s: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            }),
        }
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What preview outputs with `source: "link"` fetch their pictures from; hand it to
    /// [`gammity_output::PreviewRegistry::set_relay`].
    #[must_use]
    pub fn preview_relay(&self) -> Arc<dyn gammity_output::PreviewRelay> {
        Arc::clone(&self.inner.preview_relay) as Arc<dyn gammity_output::PreviewRelay>
    }

    /// The catch-up relay of the streams whose `dvr.sync.mode` is `proxy`; hand it to
    /// [`crate::PlayState::with_dvr_relay`].
    #[must_use]
    pub fn dvr_proxy(&self) -> Arc<dvr_proxy::DvrProxy> {
        Arc::clone(&self.inner.dvr_proxy)
    }

    /// The per-peer limits of the raw archive routes.
    pub(crate) fn extent_slots(&self) -> &serve_extents::ExtentSlots {
        &self.inner.extent_slots
    }

    /// The archive copies of the streams whose `dvr.sync.mode` is `mirror`.
    #[must_use]
    pub fn dvr_mirrors(&self) -> &dvr_mirror::DvrMirrors {
        &self.inner.dvr_mirrors
    }

    /// Runs the archive copies of the mirrored streams until `cancel`, writing through the
    /// DVR manager behind `dvr`.
    pub fn spawn_dvr_mirrors(&self, dvr: gammity_dvr::DvrHandle, cancel: CancellationToken) {
        self.inner
            .dvr_mirrors
            .spawn(dvr, self.inner.runtime.clone(), cancel);
    }

    /// The play routes whose archive code answers catch-up requests of peers. Without it
    /// `/link/v1/streams/{id}/dvr/...` answers 503. Only the first call counts.
    pub fn set_play(&self, play: crate::PlayState) {
        let _ = self.inner.play.set(play);
    }

    /// The play routes, when set.
    pub(crate) fn play(&self) -> Option<&crate::PlayState> {
        self.inner.play.get()
    }

    /// Makes this node's cluster use the link (task 15.4): the other nodes may read every
    /// stream on the `cluster` listeners, and every other node becomes an upstream of the
    /// subscriber side. Only the first call has an effect.
    pub fn set_cluster(&self, service: &crate::cluster::ClusterService) {
        let ring = service.link_ring();
        let endpoint = Arc::new(PeerEndpoint::new(
            PREFIX,
            Verifier::new(LINK, service.id()),
            Arc::clone(&ring) as Arc<dyn KeyRing>,
            route_policy,
        ));
        if self
            .inner
            .cluster
            .set(ClusterLink { ring, endpoint })
            .is_ok()
        {
            self.inner.state.set_cluster(service);
        }
    }

    /// The cluster side, once this node joined its cluster.
    pub(crate) fn cluster_link(&self) -> Option<&ClusterLink> {
        self.inner.cluster.get()
    }

    /// The peer sessions.
    #[must_use]
    pub fn sessions(&self) -> &PeerSessions {
        &self.inner.sessions
    }

    /// The instance id: `cluster.id`, else the id in `<data_dir>/link/instance.json` (created
    /// on first use; an in-memory id when the file cannot be written).
    #[must_use]
    pub fn instance(&self, config: &Config) -> String {
        self.inner.instance.get(config)
    }

    /// The subscriber side: the upstreams this server pulls from and the `gammity` inputs
    /// that use them.
    #[must_use]
    pub fn state(&self) -> &state::LinkState {
        &self.inner.state
    }

    /// The hook that lets the EPG manager fetch the guide of an upstream over the link: give
    /// it to [`gammity_epg::EpgManager::set_fetchers`] before the first config is applied.
    #[must_use]
    pub fn guide_fetchers(&self) -> Arc<dyn gammity_epg::RemoteFetchers> {
        Arc::new(mirror_epg::UpstreamGuides::new(self.inner.state.clone()))
    }

    /// Keeps the derived guide sources of `epg` fresh until `cancel`: refreshes the one of an
    /// upstream when its guide moved.
    pub fn spawn_guide_sync(&self, epg: gammity_epg::EpgManager, cancel: CancellationToken) {
        mirror_epg::spawn_sync(
            self.inner.state.clone(),
            self.inner.store.clone(),
            epg,
            self.inner.guide_timings,
            cancel,
        );
    }

    /// The derivation of the effective config (mirror rules, mirrored facilities).
    #[must_use]
    pub fn deriver(&self) -> &derive::Deriver {
        &self.inner.deriver
    }

    /// The link id peers sign to: `link.id`, else [`Self::default_link_id`].
    #[must_use]
    pub fn link_id(&self, config: &Config) -> String {
        config
            .link
            .id
            .clone()
            .unwrap_or_else(|| self.default_link_id(config))
    }

    /// The link id while `link.id` is empty: `cluster.id`, else the id kept in
    /// `<data_dir>/link/instance.json` (the host name of the first start, or the instance id
    /// of an install that predates that).
    #[must_use]
    pub fn default_link_id(&self, config: &Config) -> String {
        self.inner.instance.default_link_id(config)
    }

    /// Brings the key ring and the endpoint in line with the store's config (cheap when it
    /// did not change). Returns the endpoint, or `None` when nothing is published.
    fn endpoint(&self) -> Option<(Arc<Config>, Arc<PeerEndpoint>)> {
        let config = self.inner.store.config();
        if !config.link.publishes() {
            return None;
        }
        self.refresh(&config);
        let published = Self::lock(&self.inner.published);
        published
            .as_ref()
            .map(|p| (Arc::clone(&config), Arc::clone(&p.endpoint)))
    }

    /// Rebuilds the ring and (when the link id changed) the endpoint from `config`, once per
    /// config.
    fn refresh(&self, config: &Arc<Config>) {
        let mut seen = Self::lock(&self.inner.seen);
        if seen.as_ref().is_some_and(|s| Arc::ptr_eq(s, config)) {
            return;
        }
        self.inner
            .ring
            .state
            .store(Arc::new(ring_state(config, &|name| {
                std::env::var(name).ok()
            })));
        if config.link.publishes() {
            let id = self.link_id(config);
            let mut published = Self::lock(&self.inner.published);
            if published.as_ref().is_none_or(|p| p.id != id) {
                *published = Some(Published {
                    endpoint: Arc::new(PeerEndpoint::new(
                        PREFIX,
                        Verifier::new(LINK, &id),
                        Arc::clone(&self.inner.ring) as Arc<dyn KeyRing>,
                        route_policy,
                    )),
                    id,
                });
            }
        }
        let mut peers: HashSet<&str> = config.link.peers.iter().map(|p| p.id.as_str()).collect();
        if let Some(cluster) = &config.cluster {
            peers.extend(cluster.nodes.iter().map(|n| n.id.as_str()));
        }
        self.inner.sessions.retain_totals(&peers);
        self.inner.limiter.retain(&peers);
        *seen = Some(Arc::clone(config));
    }

    /// Applies `config`: refreshes the keys and closes the sessions whose peer was removed or
    /// disabled or whose stream left the peer's grant (or its TS share).
    pub fn apply(&self, config: &Arc<Config>) {
        self.refresh(config);
        let data_dir = gammity_config::data_dir(config, self.inner.store.path());
        self.inner.renames.attach(&data_dir, config);
        self.inner.renames.forget_old_readers();
        let closed = self.inner.sessions.close_where(
            |s| {
                let Some(peer) = grants::peer(config, s.peer()) else {
                    return true;
                };
                let peer = &*peer;
                let Some(stream) = config.stream(s.stream()) else {
                    return true;
                };
                !grants::share(peer, stream, grants::facilities(stream))
                    .contains(gammity_config::model::LinkShare::Ts)
            },
            REASON_GRANT_REVOKED,
        );
        // A pull whose component filter changed ends; the peer pulls again with the new one.
        let refiltered = self.inner.sessions.close_where(
            |s| {
                let (Some(peer), Some(stream)) =
                    (grants::peer(config, s.peer()), config.stream(s.stream()))
                else {
                    return false;
                };
                serve_ts::effective_filter(&peer, stream).map_or(0, |f| f.fingerprint())
                    != s.filter()
            },
            REASON_FILTER_CHANGED,
        );
        if refiltered > 0 {
            tracing::info!(
                sessions = refiltered,
                "closed link sessions whose component filter changed"
            );
        }
        if closed > 0 {
            tracing::info!(
                sessions = closed,
                "closed link sessions whose grant was revoked"
            );
        }
        // Catch-up streams of peers whose grant went the same way.
        if let Some(play) = self.play() {
            let ended = play.close_dvr_peer_streams(|peer, stream| {
                let (Some(peer), Some(stream)) =
                    (grants::peer(config, peer), config.stream(stream))
                else {
                    return true;
                };
                let peer = &*peer;
                !peer.enabled
                    || !grants::share(peer, stream, grants::facilities(stream))
                        .contains(gammity_config::model::LinkShare::Dvr)
            });
            if ended > 0 {
                tracing::info!(
                    streams = ended,
                    "closed catch-up streams of link peers whose grant was revoked"
                );
            }
        }
    }

    /// Follows the config until `cancel`: every change is applied at once (a removed or
    /// disabled peer loses its pulls within a second).
    pub fn spawn(&self, cancel: CancellationToken) {
        let this = self.clone();
        let mut events = self.inner.store.subscribe();
        {
            let config = self.inner.store.config();
            let data_dir = gammity_config::data_dir(&config, self.inner.store.path());
            self.inner.renames.attach(&data_dir, &config);
        }
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = cancel.cancelled() => return,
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

    fn count_refusal(&self, reason: &str) {
        if let Some(i) = REFUSAL_REASONS.iter().position(|r| *r == reason) {
            self.inner.refusals[i].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Refusals since the start, per reason (every reason, zeros included).
    #[must_use]
    pub fn refusals(&self) -> Vec<(&'static str, u64)> {
        REFUSAL_REASONS
            .iter()
            .zip(&self.inner.refusals)
            .map(|(r, n)| (*r, n.load(Ordering::Relaxed)))
            .collect()
    }

    /// `GET /api/v1/link`.
    #[must_use]
    pub fn overview(&self) -> LinkOverview {
        let config = self.inner.store.config();
        let publishing = config.link.publishes();
        if publishing {
            self.refresh(&config);
        }
        let (upstreams, inputs) = self.inner.state.overview();
        let ring = self.inner.ring.state.load();
        let sessions = self.inner.sessions.list();
        let bytes = self.inner.sessions.bytes_by_peer();
        let default_advertise = advertise::default_of(&config);
        let peers = config
            .link
            .peers
            .iter()
            .map(|p| LinkPeerView {
                id: p.id.clone(),
                enabled: p.enabled,
                usable: !ring.unusable.contains(&p.id),
                streams: match &p.streams {
                    LinkStreams::Keyword(gammity_config::model::LinkStreamsKeyword::Linked) => {
                        "linked".to_owned()
                    }
                    LinkStreams::Keyword(gammity_config::model::LinkStreamsKeyword::All) => {
                        "all".to_owned()
                    }
                    LinkStreams::Selector(_) => "selector".to_owned(),
                },
                share: p.share.iter().map(|s| s.as_str().to_owned()).collect(),
                allow: p.allow.iter().map(ToString::to_string).collect(),
                max_streams: p.max_streams,
                sessions: u32::try_from(sessions.iter().filter(|s| s.peer() == p.id).count())
                    .unwrap_or(u32::MAX),
                bytes_out: bytes.get(&p.id).copied().unwrap_or(0),
                rotating: p.previous_key.is_some(),
            })
            .collect();
        LinkOverview {
            publishing,
            id: (publishing || config.link.id.is_some()).then(|| self.link_id(&config)),
            default_id: self.default_link_id(&config),
            advertise: config
                .link
                .advertise
                .clone()
                .or_else(|| default_advertise.clone()),
            default_advertise,
            instance: config
                .cluster
                .as_ref()
                .map(|c| c.id.clone())
                .or_else(|| self.inner.instance.peek()),
            protocol: PROTOCOL,
            peers,
            sessions: sessions
                .iter()
                .map(|s| LinkSessionView {
                    id: s.id(),
                    peer: s.peer().to_owned(),
                    stream: s.stream().to_owned(),
                    transport: s.transport().to_owned(),
                    address: s.address().map(|a| a.to_string()),
                    bytes: s.bytes.load(Ordering::Relaxed),
                    since_ms: s.since_ms(),
                    srt: s.net().map(|(rtt_us, lost, retransmitted)| LinkSrtStats {
                        rtt_us,
                        lost,
                        retransmitted,
                        dropped: s.dropped.load(Ordering::Relaxed),
                        latency_ms: None,
                    }),
                })
                .collect(),
            refusals: self
                .refusals()
                .into_iter()
                .map(|(reason, count)| LinkRefusalCount {
                    reason: reason.to_owned(),
                    count,
                })
                .collect(),
            upstreams,
            inputs,
            mirrors: {
                let effective = self.inner.store.effective_state();
                let counts = derive::streams_per_rule(&effective.markers);
                config
                    .link
                    .mirrors
                    .iter()
                    .map(|m| crate::dto::LinkMirrorView {
                        id: m.id.clone(),
                        enabled: m.enabled,
                        from: m.from.clone(),
                        streams: counts.get(&m.id).copied().unwrap_or(0),
                    })
                    .collect()
            },
            derived_warnings: self.inner.store.effective_state().markers.warnings.clone(),
            srt_mode: config.link.srt_mode().as_str().to_owned(),
            srt: serve_srt::srt_port_wanted(&config).map(|wanted| {
                let status = self.srt_status();
                match wanted {
                    serve_srt::SrtPort::Fixed(port) => LinkSrtView {
                        port: Some(port),
                        automatic: false,
                        listening: status.port == Some(port),
                        error: status.error,
                    },
                    serve_srt::SrtPort::Auto => LinkSrtView {
                        port: status.port,
                        automatic: true,
                        listening: status.port.is_some(),
                        error: status.error,
                    },
                }
            }),
        }
    }

    /// Closes peer session `id` (`DELETE /api/v1/link/sessions/{id}`).
    pub fn close_session(&self, id: u64) -> bool {
        self.inner.sessions.close(id, REASON_CLOSED_BY_OPERATOR)
    }
}

// ---- the routes under /link/v1 ---------------------------------------------------------

/// The router of the `link` role: everything under [`PREFIX`], behind [`guard::guard`].
/// Without `link.peers` every path answers 404 before any signature work.
pub fn peer_router(api: ApiState) -> Router {
    peer_router_for(api, LinkListener::LINK)
}

/// The router of `/link/v1/` for a listener with the roles `listener` (the `link` role, the
/// `cluster` role, or both): which senders it answers is decided by [`guard::guard`].
pub fn peer_router_for(api: ApiState, listener: LinkListener) -> Router {
    let routes: Router<ApiState> = Router::new()
        .route("/hello", get(hello))
        .route("/streams/{id}/ts", get(serve_ts::serve))
        .route("/streams/{id}/preview.jpg", get(serve_preview::serve))
        .route("/streams/{id}/dvr/{*file}", get(serve_dvr::serve))
        .route("/streams/{id}", get(catalogue::describe))
        .route("/catalogue", get(catalogue::catalogue))
        .route("/watch", get(watch::watch))
        .route("/epg.xml.gz", get(serve_epg::serve))
        .route("/rotate", axum::routing::post(rotation::serve))
        .fallback(|| async { not_found() })
        .layer(middleware::from_fn_with_state(api.clone(), guard::limit))
        .layer(middleware::from_fn_with_state(api.clone(), guard::guard))
        .layer(Extension(listener));
    Router::new().nest(PREFIX, routes.with_state(api))
}

/// The one answer for an unknown path and for a stream outside the grant.
pub(crate) fn not_found() -> Response {
    refuse(StatusCode::NOT_FOUND, "not_found", "not found")
}

/// `GET /link/v1/hello`: protocol, version, the ids, the time and the peer's own share.
async fn hello(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    slot: Option<Extension<crate::peer::PeerSlot>>,
) -> Response {
    let config = api.config().config();
    let Some(peer) = grants::peer(&config, &sender.0) else {
        return not_found();
    };
    let slot = slot.map(|Extension(s)| s.0);
    // A peer that still signs with the key before a rotation is told to fetch the new one;
    // one that signs with the new key finishes a rotation (task 18.6).
    let rotate = !peer.cluster_node
        && peer.previous_key.is_some()
        && slot == Some(crate::peer::auth::KeySlot::Previous);
    if !peer.cluster_node
        && peer.previous_key.is_some()
        && slot == Some(crate::peer::auth::KeySlot::Current)
    {
        rotation::retire_in_background(&api, &peer.id);
    }
    let link = api.link();
    // A node is answered with the id it signs to: this node's id.
    let id = if peer.cluster_node {
        config
            .cluster
            .as_ref()
            .map_or_else(|| link.link_id(&config), |c| c.id.clone())
    } else {
        link.link_id(&config)
    };
    Json(json!({
        "protocol": PROTOCOL,
        "version": env!("CARGO_PKG_VERSION"),
        "id": id,
        "instance": link.instance(&config),
        "time_ms": now_ms(),
        "features": FEATURES,
        "share": peer.share.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        "rotate": rotate,
    }))
    .into_response()
}

impl LinkPublisher {
    /// What follows the stream renames of the upstreams (see [`follow`]).
    #[must_use]
    pub fn follower(&self) -> &Arc<follow::Follower> {
        &self.inner.follower
    }

    /// The old ids of renamed streams that still reach them (see [`renames`]).
    #[must_use]
    pub fn renames(&self) -> &renames::Renames {
        &self.inner.renames
    }

    /// Records that stream `old` was renamed to `new` in the running `config`: `old` stays an
    /// alias for the peers and nodes that read it (see [`renames`]).
    pub fn stream_renamed(&self, config: &Config, old: &str, new: &str) {
        let data_dir = gammity_config::data_dir(config, self.inner.store.path());
        self.inner.renames.attach(&data_dir, config);
        let pulling: Vec<String> = self
            .inner
            .sessions
            .list()
            .iter()
            .filter(|s| s.stream() == old)
            .map(|s| s.peer().to_owned())
            .collect();
        self.inner.renames.renamed(config, old, new, &pulling);
    }

    /// The servers that read stream `id` lately or pull it now, as [`renames`] knows them:
    /// what a rename of it makes follow.
    #[must_use]
    pub fn readers_of(&self, config: &Config, id: &str) -> Vec<(String, renames::DependentKind)> {
        let pulling: Vec<String> = self
            .inner
            .sessions
            .list()
            .iter()
            .filter(|s| s.stream() == id)
            .map(|s| s.peer().to_owned())
            .collect();
        self.inner
            .renames
            .dependents_of(config, id, &pulling)
            .into_iter()
            .map(|(peer, d)| (peer, d.kind))
            .collect()
    }

    /// The runtime (streams, on-demand state).
    pub(crate) fn runtime(&self) -> &RuntimeRegistry {
        &self.inner.runtime
    }

    /// The facts, generations and change cursor of the streams on offer.
    #[must_use]
    pub fn generations(&self) -> &generation::Generations {
        &self.inner.generations
    }

    /// The codecs of stream `id` as the last tick saw them (empty while unknown), for the
    /// cluster catalogue.
    #[must_use]
    pub fn codecs_of(&self, id: &str) -> Vec<String> {
        self.inner
            .generations
            .snapshot(id)
            .map(|s| descriptor::codecs(&s.facts))
            .unwrap_or_default()
    }

    /// The generation of the descriptor of stream `id` (0 while unknown), for the cluster
    /// catalogue.
    #[must_use]
    pub fn generation_of(&self, id: &str) -> u64 {
        self.inner.generations.generation_of(id)
    }

    /// The recorded ranges of the archive of stream `id` in Unix seconds, as the descriptor
    /// carries them (bounded, read from the archive at most every ten seconds); empty while
    /// unknown. The cluster's DVR range table is made of these.
    #[must_use]
    pub fn archive_ranges_of(&self, id: &str) -> Vec<(u64, u64)> {
        self.inner
            .generations
            .snapshot(id)
            .map(|s| s.facts.dynamic.ranges.as_ref().clone())
            .unwrap_or_default()
    }

    /// The config the link serves and publishes for the file config `file`: `file` with inline
    /// transcoding lowered (AD-75), so the other nodes of a cluster find the parts of a stream
    /// (`tv~source`, `tv~sd`) they pull for their stages; the grants hide the parts from every
    /// other peer. Lowered once per config; `file` itself without inline transcoding.
    pub(crate) fn served(&self, file: &Arc<Config>) -> Arc<Config> {
        let mut cache = self
            .inner
            .served
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((f, served)) = cache.as_ref()
            && Arc::ptr_eq(f, file)
        {
            return Arc::clone(served);
        }
        let served = gammity_config::inline::lower(file).config;
        *cache = Some((Arc::clone(file), Arc::clone(&served)));
        served
    }

    /// The config the link serves now ([`LinkPublisher::served`] of the running config).
    pub(crate) fn served_now(&self, api: &ApiState) -> Arc<Config> {
        self.served(&api.config().config())
    }

    /// Makes sure the grants of the registry are those of `config` (a request after a config
    /// change must not see the grants of the one before it).
    pub(crate) fn ensure_current(&self, config: &Arc<Config>) {
        if !self.inner.generations.is_current(config) {
            self.inner.generations.sync(config);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_resolved_checked_and_never_named() {
        let config: Config = serde_json::from_str(
            r#"{ "version": 1, "link": { "peers": [
                { "id": "a", "key": "${env:LINK_A}" },
                { "id": "b", "key": "${env:LINK_B}" },
                { "id": "c", "key": "${env:LINK_A}", "previous_key": "${env:LINK_UNSET}" },
                { "id": "d", "key": "${env:LINK_A}", "enabled": false }
            ] } }"#,
        )
        .unwrap();
        let lookup = |name: &str| match name {
            "LINK_A" => Some("a-very-long-link-key-0123456789abcdef".to_owned()),
            "LINK_B" => Some("too-short".to_owned()),
            _ => None,
        };
        let state = ring_state(&config, &lookup);
        assert!(state.keys.contains_key("a"));
        assert!(state.unusable.contains("b"));
        assert!(
            state.unusable.contains("c"),
            "a missing previous key makes it unusable"
        );
        assert!(!state.keys.contains_key("d") && !state.unusable.contains("d"));
        let e =
            resolve_key("link.peers[1].key", &Secret::new("${env:LINK_B}"), lookup).unwrap_err();
        assert!(e.contains("at least 32") && !e.contains("too-short"), "{e}");
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gammity-link-instance-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_instance_id_is_kept_on_disk() {
        let dir = scratch("kept");
        let file = dir.join("link").join("instance.json");
        let first = load_instance(&file, None).unwrap();
        assert_eq!(first.instance.len(), 32);
        assert_eq!(
            first.link_id, first.instance,
            "no host name: the instance id"
        );
        assert_eq!(load_instance(&file, Some("edge-7")).unwrap(), first);
        std::fs::write(&file, "{ \"instance\": \"../../etc\" }").unwrap();
        assert_ne!(
            load_instance(&file, None).unwrap().instance,
            "../../etc",
            "a bad id is replaced"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_install_takes_its_link_id_from_the_host_name() {
        let dir = scratch("fresh");
        let file = dir.join("link").join("instance.json");
        let ids = load_instance(&file, Some("Edge-01.example.net")).unwrap();
        assert_eq!(ids.link_id, "edge-01");
        assert_eq!(
            ids.instance.len(),
            32,
            "the instance id stays random: {ids:?}"
        );
        // Kept: a renamed host does not change the id the peers sign to.
        assert_eq!(load_instance(&file, Some("other")).unwrap(), ids);
        let _ = std::fs::remove_dir_all(&dir);
        // A host name that gives nothing usable: the instance id.
        let ids = load_instance(&file, Some("---")).unwrap();
        assert_eq!(ids.link_id, ids.instance);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_existing_install_keeps_its_instance_id_as_the_link_id() {
        let dir = scratch("existing");
        let file = dir.join("link").join("instance.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let old = "0123456789abcdef0123456789abcdef";
        std::fs::write(&file, format!("{{ \"instance\": \"{old}\" }}\n")).unwrap();
        let ids = load_instance(&file, Some("edge-01")).unwrap();
        assert_eq!(ids.instance, old);
        assert_eq!(ids.link_id, old, "peers already sign to it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_names_are_sanitised_into_link_ids() {
        assert_eq!(link_id_from_host("edge01").as_deref(), Some("edge01"));
        assert_eq!(link_id_from_host("Edge01").as_deref(), Some("edge01"));
        assert_eq!(
            link_id_from_host("head end_3.example.net\n").as_deref(),
            Some("head-end_3")
        );
        assert_eq!(link_id_from_host("-my..host").as_deref(), Some("my"));
        assert_eq!(link_id_from_host("caf\u{e9}-01").as_deref(), Some("caf-01"));
        assert_eq!(link_id_from_host("a!!b").as_deref(), Some("a-b"));
        assert_eq!(link_id_from_host(""), None);
        assert_eq!(link_id_from_host("..."), None);
        assert_eq!(link_id_from_host("localhost"), None);
        assert_eq!(link_id_from_host("___"), None);
        let long = "x".repeat(80);
        assert_eq!(link_id_from_host(&long).unwrap().len(), 64);
        // Whatever comes out is a valid link id.
        for host in ["Edge-01", "9box", "a_b-c", "_x_"] {
            let id = link_id_from_host(host).unwrap();
            assert!(
                id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()),
                "{id}"
            );
        }
    }

    #[test]
    fn the_default_link_id_is_the_cluster_id_in_a_cluster() {
        let dir = scratch("cluster");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        std::fs::write(&path, r#"{ "version": 1 }"#).unwrap();
        let store = ConfigStore::open(&path).unwrap();
        let solo = store.config();
        let cell = InstanceCell::new(store);
        let stored = cell.default_link_id(&solo);
        assert_eq!(cell.get(&solo).len(), 32);
        assert!(stored == cell.get(&solo) || crate::sys::hostname().is_some());
        let clustered: Config = serde_json::from_str(
            r#"{ "version": 1, "cluster": { "id": "n1", "secret": "0123456789abcdef0123456789abcdef",
                 "nodes": [{ "id": "n1", "url": "https://n1.example.net:8443" }] } }"#,
        )
        .unwrap();
        assert_eq!(cell.default_link_id(&clustered), "n1");
        assert_eq!(cell.get(&clustered), "n1");
        // Back out of the cluster: the stored id again.
        assert_eq!(cell.default_link_id(&solo), stored);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_ts_and_catch_up_routes_are_streamed() {
        assert_eq!(
            route_policy(&Method::GET, "/streams/ch1/ts"),
            RoutePolicy::STREAM
        );
        assert_eq!(route_policy(&Method::GET, "/hello"), RoutePolicy::GET);
        assert_eq!(
            route_policy(&Method::GET, "/streams/ch1/dvr/index-1796040000-60.m3u8"),
            RoutePolicy::STREAM,
            "every catch-up answer is signed like a stream, whatever its status"
        );
        assert_eq!(
            route_policy(&Method::POST, "/streams/ch1/ts"),
            RoutePolicy::CONTROL
        );
    }
}
