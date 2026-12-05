//! The cluster foundation (task 15.1, AD-44 membership, AD-45, AD-46, AD-47): nodes that know,
//! authenticate and observe each other.
//!
//! The signed transport is the shared peer layer ([`crate::peer`]) in the domain
//! [`CLUSTER`]; this module adds what is specific to the cluster:
//!
//! - [`view`]: the [`view::ClusterView`] with the node states of AD-46.
//! - [`status`]: this node's status document.
//! - [`catalogue`]: this node's stream catalogue and its generation.
//! - [`election`], [`term`] and [`controller`]: the controller election by lease (task 15.2,
//!   AD-44): the pure state machine, the persisted term and the fence, and the driver.
//! - [`jobs`], [`capacity`], [`scheduler`], [`table`] and [`assignments`]: placement (task
//!   15.6, AD-48, AD-49): the job model, the node facts, the pure scheduler, the assignment
//!   table, and the driver that runs the scheduler on the controller and follows it elsewhere.
//! - [`link_keys`] and [`resolver`]: the cluster on the gammity link (task 15.4): every node
//!   is a link peer and upstream of every other one, with keys from the cluster secret, and
//!   a `gammity` input whose `from` names nodes or groups pulls from the node the
//!   [`view::ClusterView`] ranks best.
//!
//! [`ClusterService`] ties them together: once a second it polls `GET /cluster/v1/status` of
//! every other node and records the answers in the view; a second loop fetches the catalogue
//! and the DVR range table of a peer only when their generation changed, at most a few per
//! round, so the work per tick is bounded whatever the size of the catalogues. The routes
//! under `/cluster/v1/` ([`peer_router`]) are served on listeners with the `cluster` role and
//! accept nothing but valid cluster signatures addressed to this node; the API routes never
//! look at them.
//!
//! Nothing here runs without a `cluster` section. The secrets and the derived keys never
//! appear in logs, the API or the audit log.

pub mod align;
#[cfg(test)]
mod align_sim;
pub mod assignments;
pub mod balancer;
pub mod capacity;
pub mod catalogue;
pub mod clock;
pub mod controller;
pub mod derive;
pub mod dvr_ranges;
pub mod election;
#[cfg(test)]
mod election_sim;
pub mod jobs;
pub mod keyring;
pub mod ladder;
pub mod link_keys;
pub mod link_speed;
pub mod maintenance;
#[cfg(test)]
mod placement_sim;
pub mod resolver;
pub mod rotation;
pub mod scheduler;
pub mod shared_config;
#[cfg(test)]
mod shared_sim;
pub mod shared_store;
pub mod stage;
pub mod standby;
pub mod standby_machine;
#[cfg(test)]
mod standby_sim;
pub mod status;
pub mod streams;
pub mod table;
pub mod term;
pub mod view;

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Extension, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::future::join_all;
use gammity_config::ConfigStore;
use gammity_config::model::{Cluster, MIN_CLUSTER_SECRET_LEN};
use gammity_config::secret::Secret;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::dto::{
    Catalogue, ClusterDvr, ClusterGroupView, ClusterNodeView, ClusterOverview, DvrRanges,
    NodeState, NodeStatus, StateCount,
};
use crate::peer::auth::{CLUSTER, KeyRing, SigningKeys, Verifier, now_ms};
use crate::peer::client::{Call, FetchError, PeerClient};
use crate::peer::seal::Sealer;
use crate::peer::{PeerEndpoint, PeerSender, RoutePolicy, refuse};
use catalogue::CatalogueState;
use view::{ClusterView, PROTOCOL, PollFailure};

/// Interval of the status polls.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Longest a status poll may take.
const POLL_TIMEOUT: Duration = Duration::from_millis(900);
/// Largest status document accepted.
/// Largest status document accepted. A node reports every job it runs (at most 5,000 in a
/// cluster of the planned size, about 100 bytes each), so this leaves room for the largest.
pub const STATUS_LIMIT: usize = 2 * 1024 * 1024;
/// Interval of the catalogue/DVR fetch loop.
const FETCH_INTERVAL: Duration = Duration::from_millis(500);
/// Most catalogue (and, separately, DVR table) fetches per round.
const FETCHES_PER_ROUND: usize = 4;
/// Longest a catalogue or DVR table fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest catalogue or DVR table accepted.
const FETCH_LIMIT: usize = 8 * 1024 * 1024;
/// The prefix of the node-to-node routes.
pub const PREFIX: &str = "/cluster/v1";

/// Adds what the transcoders hold to the reports of their jobs (task 15.8): the GPU
/// sessions and CPU cores of the running worker (the scheduler counts those instead of its
/// estimate), `gpu_degraded`, and `running` for a ladder whose worker delivers (a transcode
/// job is not "on air" like a stream).
fn fill_transcode(
    jobs: &mut [crate::dto::JobReport],
    held: &std::collections::BTreeMap<String, gammity_transcode::report::JobUse>,
) {
    for job in jobs.iter_mut().filter(|j| j.id.starts_with("transcode:")) {
        let Some(used) = held.get(&job.id) else {
            continue;
        };
        job.gpu = used
            .gpu
            .iter()
            .map(|h| crate::dto::JobGpu {
                device: h.device.clone(),
                decode_sessions: h.decode_sessions,
                encode_sessions: h.encode_sessions,
                memory_mb: h.memory_mb,
            })
            .collect();
        job.cpu_cores = used
            .running
            .then_some((used.cpu_cores * 100.0).round() / 100.0);
        job.gpu_degraded = used.gpu_degraded;
        job.software = used.running && used.software;
        if used.running && job.state == "starting" {
            "running".clone_into(&mut job.state);
        }
    }
}

/// What this node itself offers its peers.
#[derive(Debug, Default)]
struct Local {
    status: Arc<NodeStatus>,
    /// The stream rows the status was built from (the job report reads them fresh).
    rows: Vec<crate::dto::StreamRow>,
    /// The multiplexes on air here with their outgoing bitrate, bit/s (the report of `mux:`
    /// jobs reads them).
    muxes_onair: std::collections::BTreeMap<String, u64>,
    catalogue: CatalogueState,
    dvr: Arc<DvrRanges>,
    /// What the transcoders of this node hold, by job id (`transcode:<id>`): the job report
    /// carries it (task 15.8).
    transcode_jobs: std::collections::BTreeMap<String, gammity_transcode::report::JobUse>,
    /// The detected link speed and when it was read (read again every
    /// [`LINK_SPEED_EVERY`]).
    detected: Option<(Instant, Option<crate::dto::DetectedLink>)>,
}

/// How often the link speed of the node's interface is read again.
const LINK_SPEED_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Inner {
    own_id: String,
    store: ConfigStore,
    boot: Cluster,
    /// The keys of the cluster secrets, swapped as a whole when a rotation changes the
    /// secrets in the running config (task 18.6).
    keys: Arc<arc_swap::ArcSwap<SigningKeys>>,
    endpoint: PeerEndpoint,
    sealer: arc_swap::ArcSwap<Sealer>,
    /// The hashes of the secrets the keys were derived from, to see a change.
    secrets_seen: std::sync::Mutex<[String; 3]>,
    /// The key ring of the automatic rotation (`<data_dir>/cluster/keyring.json`).
    keyring: keyring::Keyring,
    /// The epoch of the key this node signs with (0: the configured secret).
    key_epoch: std::sync::atomic::AtomicU64,
    client: PeerClient,
    /// The TLS client config of node-to-node requests without mutual TLS (pinned node
    /// certificates or the system's trust).
    pinning: Option<rustls::ClientConfig>,
    view: RwLock<ClusterView>,
    local: RwLock<Local>,
    started: Instant,
    started_ms: u64,
    controller: controller::Controller,
    shared: shared_config::SharedConfig,
    placement: assignments::Placement,
    /// The link keys of the cluster (task 15.4), and the ring that answers for the nodes.
    link_keys: Arc<arc_swap::ArcSwap<SigningKeys>>,
    link_ring: Arc<link_keys::NodeRing>,
    /// The secret rotation this node runs (task 18.6).
    rotation: rotation::Rotation,
    /// Moves when a node changed state or its catalogue changed (not on load changes).
    changes: tokio::sync::watch::Sender<u64>,
    /// The assignment generation of the scheduler.
    assignments: tokio::sync::watch::Sender<u64>,
    /// What the balancer counted and decided (task 15.9).
    balancer: balancer::Stats,
    /// The hot-standby pair (task 15.12), with `cluster.standby`.
    standby: Option<standby::Standby>,
    /// Moves this node's streams off nodes in maintenance.
    maintenance: std::sync::Mutex<maintenance::Coordinator>,
    /// Cluster alignment: this node's aligned streams and, on the decider, the member links.
    align: align::Align,
    /// The stream lists of the other nodes, asked for the cluster-wide stream list.
    streams: streams::Cache,
}

/// A node whose archive holds a requested range (task 15.11): its id and the base URL
/// viewers reach it on, when configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DvrHolder {
    /// The node id (also its id as a link upstream).
    pub id: String,
    /// `cluster.nodes[].play_url`; the only source of a catch-up redirect.
    pub play_url: Option<String>,
}

/// The cluster membership of this node. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct ClusterService {
    inner: Arc<Inner>,
}

/// The keys of the senders of `/cluster/v1/`: one key set for every node of the running
/// config except this one.
struct ClusterRing {
    keys: Arc<arc_swap::ArcSwap<SigningKeys>>,
    store: ConfigStore,
    boot: Cluster,
}

impl KeyRing for ClusterRing {
    fn keys(&self, sender: &str) -> Option<Arc<SigningKeys>> {
        let config = self.store.config();
        let cluster = match &config.cluster {
            Some(c) if c.id == self.boot.id => c,
            _ => &self.boot,
        };
        (sender != cluster.id && cluster.node(sender).is_some()).then(|| self.keys.load_full())
    }
}

/// Resolves a cluster secret and refuses one shorter than [`MIN_CLUSTER_SECRET_LEN`] bytes
/// (validation can only check literal secrets; an `${env:NAME}` may resolve to anything).
fn resolve_secret(path: &str, secret: &Secret) -> Result<zeroize::Zeroizing<String>, String> {
    resolve_secret_with(path, secret, |name| std::env::var(name).ok())
}

fn resolve_secret_with(
    path: &str,
    secret: &Secret,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<zeroize::Zeroizing<String>, String> {
    let value = zeroize::Zeroizing::new(
        secret
            .resolve_with(lookup)
            .map_err(|e| format!("{path}: {e}"))?
            .into_owned(),
    );
    if value.len() < MIN_CLUSTER_SECRET_LEN {
        return Err(format!(
            "{path} is {} bytes long after resolving, at least {MIN_CLUSTER_SECRET_LEN} are needed (better 32 or more random characters)",
            value.len()
        ));
    }
    Ok(value)
}

fn resolve_optional(
    path: &str,
    secret: Option<&Secret>,
) -> Result<Option<zeroize::Zeroizing<String>>, String> {
    secret.map(|s| resolve_secret(path, s)).transpose()
}

/// The policy of the cluster routes: reads without a body and small control requests, all
/// answered buffered; a put of the shared config carries the whole sealed state.
fn route_policy(method: &Method, path: &str) -> RoutePolicy {
    if *method == Method::POST && path.ends_with("/shared/put") {
        return RoutePolicy {
            body_limit: shared_config::PUT_BODY_LIMIT,
            ..RoutePolicy::CONTROL
        };
    }
    RoutePolicy::by_method(method)
}

/// The secrets of a cluster section, resolved (an `${env:NAME}` is read). The error never
/// names a value.
fn config_secrets(cluster: &Cluster) -> Result<keyring::ConfigSecrets, String> {
    Ok(keyring::ConfigSecrets {
        secret: resolve_secret("cluster.secret", &cluster.secret)?,
        previous: resolve_optional("cluster.previous_secret", cluster.previous_secret.as_ref())?,
        next: resolve_optional("cluster.next_secret", cluster.next_secret.as_ref())?,
    })
}

/// The secrets in use: the key ring's when it grew from the config's secret, else the
/// config's (a changed config secret drops the ring: an operator override).
fn effective_secrets(
    cluster: &Cluster,
    ring: &keyring::Keyring,
) -> Result<keyring::Effective, String> {
    let config = config_secrets(cluster)?;
    let (effective, overridden) =
        keyring::effective(&config, ring.get().as_ref(), crate::pairing::now_ms());
    if overridden {
        tracing::warn!(
            "cluster.secret was changed in the config: it replaces the automatically rotated cluster key (a new key epoch starts)"
        );
        ring.clear();
    }
    Ok(effective)
}

/// Everything derived from the cluster secrets.
struct DerivedKeys {
    keys: SigningKeys,
    link_keys: SigningKeys,
    sealer: Sealer,
}

/// Derives the keys of the secrets in use.
fn derive_keys(effective: &keyring::Effective) -> Result<DerivedKeys, String> {
    let secrets = effective.secrets();
    Ok(DerivedKeys {
        keys: SigningKeys::derive(CLUSTER, secrets),
        link_keys: link_keys::derive(secrets),
        sealer: Sealer::new(CLUSTER, secrets).map_err(|e| e.to_string())?,
    })
}

impl ClusterService {
    /// Sets up the cluster of `cluster` (the boot config's section): resolves the secrets,
    /// derives the keys and builds the client. The error is a message for people that never
    /// contains a secret.
    pub fn new(store: &ConfigStore, cluster: &Cluster) -> Result<Self, String> {
        let data_dir = gammity_config::history::data_dir(&store.config(), store.path());
        let ring = keyring::Keyring::load(&data_dir);
        let effective = effective_secrets(cluster, &ring)?;
        let derived = derive_keys(&effective)?;
        let keys = Arc::new(arc_swap::ArcSwap::from_pointee(derived.keys));
        let link_keys = Arc::new(arc_swap::ArcSwap::from_pointee(derived.link_keys));
        let link_ring = Arc::new(link_keys::NodeRing::new(
            Arc::clone(&link_keys),
            store.clone(),
            cluster.clone(),
        ));
        let sealer = arc_swap::ArcSwap::from_pointee(derived.sealer);
        let tls = match &cluster.tls {
            Some(t) => Some(
                crate::tls::TlsClientCert::load(&t.cert, &t.key, &t.ca)
                    .map_err(|e| format!("cluster.tls: {e}"))?,
            ),
            None => None,
        };
        // Without mutual TLS, node certificates are trusted by the system or pinned by
        // their node entry's fingerprint (task 18.6).
        let pinning = if tls.is_none() {
            Some(crate::pairing::pin::cluster_config(store)?)
        } else {
            None
        };
        let client = match &pinning {
            Some(config) => PeerClient::with_tls_config(CLUSTER, &cluster.id, config.clone())?,
            None => PeerClient::new(CLUSTER, &cluster.id, tls)?,
        };
        let endpoint = PeerEndpoint::new(
            PREFIX,
            Verifier::new(CLUSTER, &cluster.id),
            Arc::new(ClusterRing {
                keys: Arc::clone(&keys),
                store: store.clone(),
                boot: cluster.clone(),
            }),
            route_policy,
        );
        let controller = controller::Controller::new(cluster, &data_dir);
        let shared = shared_config::SharedConfig::new(&cluster.id, &data_dir);
        let mut view = ClusterView::new();
        let now = Instant::now();
        view.set_peers(
            cluster
                .nodes
                .iter()
                .filter(|n| n.id != cluster.id)
                .map(|n| n.id.as_str()),
            now,
        );
        Ok(Self {
            inner: Arc::new(Inner {
                own_id: cluster.id.clone(),
                store: store.clone(),
                boot: cluster.clone(),
                keys,
                endpoint,
                sealer,
                secrets_seen: std::sync::Mutex::new(effective.fingerprint()),
                keyring: ring,
                key_epoch: std::sync::atomic::AtomicU64::new(effective.epoch),
                client,
                pinning,
                view: RwLock::new(view),
                local: RwLock::new(Local::default()),
                started: now,
                started_ms: now_ms(),
                controller,
                shared,
                placement: assignments::Placement::new(&data_dir),
                link_keys,
                link_ring,
                rotation: rotation::Rotation::new(&data_dir),
                changes: tokio::sync::watch::channel(0).0,
                assignments: tokio::sync::watch::channel(0).0,
                balancer: balancer::Stats::default(),
                standby: standby::Standby::new(cluster),
                maintenance: std::sync::Mutex::new(maintenance::Coordinator::default()),
                align: align::Align::in_data_dir(&data_dir),
                streams: streams::Cache::default(),
            }),
        })
    }

    /// The link signing keys of this cluster (task 15.4): what nodes sign their link requests
    /// to each other with.
    #[must_use]
    pub fn link_keys(&self) -> Arc<SigningKeys> {
        self.inner.link_keys.load_full()
    }

    /// Derives the keys again when the secrets in use changed (a step of a key rotation, a
    /// key fetched from another node, the end of a grace period, or a changed config): from
    /// then on requests are signed and checked with the new keys, without a restart. Returns
    /// whether the keys changed; secrets that do not resolve keep the old keys (logged,
    /// without the value).
    pub fn reload_keys(&self) -> bool {
        let config = self.inner.store.config();
        let Some(cluster) = config
            .cluster
            .as_ref()
            .filter(|c| c.id == self.inner.own_id)
        else {
            return false;
        };
        let mut seen = self
            .inner
            .secrets_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let effective = match effective_secrets(cluster, &self.inner.keyring) {
            Ok(e) => e,
            Err(e) => {
                tracing::error!("the new cluster secrets cannot be used, the old keys stay: {e}");
                return false;
            }
        };
        let fingerprint = effective.fingerprint();
        if *seen == fingerprint {
            return false;
        }
        match derive_keys(&effective) {
            Ok(derived) => {
                self.inner.keys.store(Arc::new(derived.keys));
                self.inner.link_keys.store(Arc::new(derived.link_keys));
                self.inner.sealer.store(Arc::new(derived.sealer));
                self.inner
                    .key_epoch
                    .store(effective.epoch, std::sync::atomic::Ordering::Relaxed);
                *seen = fingerprint;
                tracing::info!(
                    epoch = effective.epoch,
                    next = effective.next.is_some(),
                    previous = effective.previous.is_some(),
                    "cluster keys changed: the new keys are in use"
                );
                true
            }
            Err(e) => {
                tracing::error!("the new cluster secrets cannot be used, the old keys stay: {e}");
                false
            }
        }
    }

    /// The key ring of the automatic rotation.
    pub(crate) fn keyring(&self) -> &keyring::Keyring {
        &self.inner.keyring
    }

    /// The key ring, when it belongs to the config's secret (else none: an override).
    pub(crate) fn ring(&self) -> Option<keyring::KeyFile> {
        let secret = self.config_secret().ok()?;
        self.inner.keyring.get().filter(|r| r.grew_from(&secret))
    }

    /// The resolved `cluster.secret` of the running config (the bootstrap of the key ring).
    pub(crate) fn config_secret(&self) -> Result<zeroize::Zeroizing<String>, String> {
        resolve_secret("cluster.secret", &self.current().secret)
    }

    /// The secrets in use now.
    pub(crate) fn effective(&self) -> Result<keyring::Effective, String> {
        effective_secrets(&self.current(), &self.inner.keyring)
    }

    /// The epoch of the key this node signs with (0: the configured `cluster.secret`).
    #[must_use]
    pub fn key_epoch(&self) -> u64 {
        self.inner
            .key_epoch
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The secret rotation of this node (task 18.6).
    #[must_use]
    pub fn rotation(&self) -> &rotation::Rotation {
        &self.inner.rotation
    }

    /// Tells node `to` about the new member `node` (task 18.6); `in_nodes`: this node wrote
    /// it in `nodes[]`.
    pub(crate) async fn add_member_at(
        &self,
        to: &str,
        node: &gammity_config::model::ClusterNode,
        in_nodes: bool,
    ) -> Result<(), String> {
        let cluster = self.current();
        let url = cluster
            .node(to)
            .map(|n| n.url.clone())
            .ok_or("not in the cluster any more")?;
        let path = format!("{PREFIX}/members/add");
        let call = self.call(to, &url, &path, 4096, Duration::from_secs(5));
        let body = crate::pairing::cluster::MemberAdd {
            node: node.clone(),
            in_nodes,
        };
        let (answer, _) = self
            .client()
            .post_json::<_, rotation::OpAnswer>(&call, &body)
            .await
            .map_err(|e| describe_fetch(&e))?;
        if answer.ok {
            Ok(())
        } else {
            Err(answer.error.unwrap_or_else(|| "refused".to_owned()))
        }
    }

    /// The ring that finds the link keys of a node (every other node of the running cluster).
    #[must_use]
    pub fn link_ring(&self) -> Arc<link_keys::NodeRing> {
        Arc::clone(&self.inner.link_ring)
    }

    /// A counter that moves when a node changed state or its catalogue changed.
    #[must_use]
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.changes.subscribe()
    }

    fn notify(&self) {
        self.inner.changes.send_modify(|n| *n += 1);
    }

    /// This node's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.inner.own_id
    }

    /// The signing keys (to sign requests of later cluster features).
    #[must_use]
    pub fn keys(&self) -> Arc<SigningKeys> {
        self.inner.keys.load_full()
    }

    /// The sealing keys.
    #[must_use]
    pub fn sealer(&self) -> Arc<Sealer> {
        self.inner.sealer.load_full()
    }

    /// The controller election of this node (task 15.2): whether this node is controller,
    /// whom it follows, and the term fence for controller orders.
    #[must_use]
    pub fn controller(&self) -> &controller::Controller {
        &self.inner.controller
    }

    /// The shared config of this node (task 15.3).
    #[must_use]
    pub fn shared(&self) -> &shared_config::SharedConfig {
        &self.inner.shared
    }

    /// The hot-standby pair of this node (task 15.12), with `cluster.standby`.
    #[must_use]
    pub fn standby(&self) -> Option<&standby::Standby> {
        self.inner.standby.as_ref()
    }

    /// Placement on this node (task 15.6): the assignment table, draining, fencing.
    #[must_use]
    pub fn placement(&self) -> &assignments::Placement {
        &self.inner.placement
    }

    /// The controller this node knows and its URLs: the id, and for the dashboard the
    /// `api_url` of its node entry (else its cluster `url`).
    #[must_use]
    pub fn controller_urls(&self) -> (Option<String>, Option<(Option<String>, String)>) {
        let Some(id) = self.inner.controller.info().id else {
            return (None, None);
        };
        let cluster = self.current();
        let urls = cluster
            .node(&id)
            .map(|n| (n.api_url.clone(), n.url.clone()));
        (Some(id), urls)
    }

    /// Checks a change of this node's config against the shared config (see
    /// [`shared_config::SharedConfig::gate`]). Blocking.
    pub fn shared_gate(
        &self,
        before: &gammity_config::Config,
        after: &mut gammity_config::Config,
        actor: Option<String>,
        prepared: &shared_config::Prepared,
    ) -> Result<Option<shared_store::SharedRev>, gammity_config::MutationError> {
        self.inner.shared.gate(self, before, after, actor, prepared)
    }

    /// The cluster HTTP client.
    #[must_use]
    pub fn client(&self) -> &PeerClient {
        &self.inner.client
    }

    /// Cluster alignment of this node.
    #[must_use]
    pub fn align(&self) -> &align::Align {
        &self.inner.align
    }

    /// The TLS client config of node-to-node requests without mutual TLS (task 18.6).
    #[must_use]
    pub fn pinning(&self) -> Option<&rustls::ClientConfig> {
        self.inner.pinning.as_ref()
    }

    /// A signed request of `path` to node `peer` at `base_url`.
    pub(crate) fn call<'a>(
        &'a self,
        peer: &'a str,
        base_url: &'a str,
        path: &'a str,
        limit: usize,
        timeout: Duration,
    ) -> Call<'a> {
        Call {
            keys: self.inner.keys.load_full(),
            peer,
            base_url,
            path,
            limit,
            timeout,
        }
    }

    /// The cluster section in effect: the running config's when it still describes this node,
    /// else the one gammity started with (identity changes need a restart).
    #[must_use]
    pub fn current(&self) -> Cluster {
        match &self.inner.store.config().cluster {
            Some(c) if c.id == self.inner.own_id => c.clone(),
            _ => self.inner.boot.clone(),
        }
    }

    /// Whether the running config's cluster section differs from the boot config's in a part
    /// that only takes effect after a restart (identity, secrets, TLS, or its removal).
    #[must_use]
    pub fn restart_pending(&self) -> bool {
        match &self.inner.store.config().cluster {
            Some(c) => !c.identity_eq(&self.inner.boot),
            None => true,
        }
    }

    /// Runs `f` on the view without copying it.
    pub fn with_view<T>(&self, f: impl FnOnce(&ClusterView) -> T) -> T {
        f(&self
            .inner
            .view
            .read()
            .unwrap_or_else(PoisonError::into_inner))
    }

    /// The assignment generation of the scheduler (task 15.6/15.7): moves when the stages
    /// of streams move between nodes, and every `gammity` input that pulls from nodes ranks
    /// its providers again at once.
    #[must_use]
    pub fn assignment_generation(&self) -> u64 {
        *self.inner.assignments.borrow()
    }

    /// Notified with the assignment generation whenever it moves.
    #[must_use]
    pub fn assignment_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.assignments.subscribe()
    }

    /// Sets the assignment generation (the scheduler's hook); a new value wakes the
    /// resolvers.
    pub fn set_assignment_generation(&self, generation: u64) {
        self.inner
            .assignments
            .send_if_modified(|g| std::mem::replace(g, generation) != generation);
    }

    /// A copy of the view (for the API; the copy is cheap: documents are shared).
    #[must_use]
    pub fn view(&self) -> ClusterView {
        self.inner
            .view
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts the heartbeat poller and the catalogue fetcher; both stop on `cancel`.
    pub fn spawn(&self, api: &ApiState, cancel: CancellationToken) {
        if let Some(tls) = self.inner.client.tls() {
            // The client certificate is renewed like the listeners' certificates.
            tls.watch(cancel.clone());
        }
        if let Some(sb) = &self.inner.standby {
            sb.spawn(self, api, &cancel);
        }
        let this = self.clone();
        let token = cancel.clone();
        let heartbeat_api = api.clone();
        tokio::spawn(async move { this.heartbeat_loop(&heartbeat_api, token).await });
        // A secret rotation this node runs goes on after a restart (task 18.6).
        let this = self.clone();
        let token = cancel.clone();
        let rotation_api = api.clone();
        tokio::spawn(async move {
            this.inner
                .rotation
                .run(rotation_api, this.clone(), token)
                .await;
        });
        let this = self.clone();
        let token = cancel.clone();
        tokio::spawn(async move { this.fetch_loop(token).await });
        let this = self.clone();
        let shared_api = api.clone();
        let token = cancel.clone();
        tokio::spawn(async move { this.shared_loop(&shared_api, token).await });
        let this = self.clone();
        let placement_api = api.clone();
        let token = cancel.clone();
        tokio::spawn(async move { this.placement_loop(&placement_api, token).await });
        // Stage derivation (task 15.7): the link's deriver applies this node's stage.
        let deriver = api.link().deriver().clone();
        deriver.set_stage(Arc::new(ClusterStage {
            placement: self.inner.placement.clone(),
            own: self.inner.own_id.clone(),
        }));
        let placement = self.inner.placement.clone();
        let token = cancel.clone();
        tokio::spawn(async move { stage_loop(placement, deriver, token).await });
        let this = self.clone();
        let align_api = api.clone();
        let token = cancel.clone();
        tokio::spawn(async move { this.align_loop(&align_api, token).await });
        let this = self.clone();
        let api = api.clone();
        tokio::spawn(async move {
            let controller = this.inner.controller.clone();
            controller.run(this, api, cancel).await;
        });
    }

    /// The runtime applied `effective` (task 15.7): the jobs its data plane runs from now on,
    /// and the gates of the outputs it may have created.
    pub fn set_applied(&self, effective: &gammity_config::Effective) {
        let (running, stages) = running_jobs(&effective.config, &effective.markers);
        self.inner
            .placement
            .set_running(running, stages, clock::now_ms());
    }

    /// Cluster alignment, once a second: the decider on the controller and the fallback of
    /// every member (see [`align::runtime`]). Nothing runs while the config has no aligned
    /// stream; the plans are written once more when the node stops.
    async fn align_loop(&self, api: &ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(align::runtime::TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = tick.tick() => {}
            }
            let enabled = api
                .config()
                .config()
                .streams
                .iter()
                .any(|s| s.enabled && s.align.is_some());
            align::runtime::tick(self, enabled).await;
            self.inner.align.send_events(api);
        }
        self.inner.align.persist(true);
    }

    async fn placement_loop(&self, api: &ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(assignments::TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.inner.placement.tick(self, api) => {}
            }
        }
    }

    async fn shared_loop(&self, api: &ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(shared_config::TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.inner.shared.step(self, api) => {}
            }
        }
    }

    async fn heartbeat_loop(&self, api: &ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            self.refresh_local(api);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.poll_once() => {}
            }
            // The end of a grace period, and a newer key at another node (automatic key
            // rotation): checked once per heartbeat.
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.inner.rotation.follow(self) => {}
            }
        }
    }

    /// Rebuilds this node's status and catalogue from in-memory state.
    pub fn refresh_local(&self, api: &ApiState) {
        let config = api.config().config();
        let cluster = self.current();
        // Every stream that runs here, also the parts of streams that are transcoded inline
        // (other nodes pull rendition streams by their internal ids).
        let rows = api.hub().rows_with_parts();
        let sessions = api.hub().sessions_snapshot().sessions;
        let system = api.hub().system_stats();
        if let Some(hub) = api.adapters() {
            self.inner
                .placement
                .set_failed(failed_jobs(&config, &hub.manager().statuses()));
        }
        let stages = self.inner.placement.stages();
        let effective = api.config().effective();
        // Whether each aligned stream here holds its plan, for the balancer of the others.
        let aligned: std::collections::HashMap<String, bool> = self
            .inner
            .align
            .local()
            .map(|s| s.streams())
            .unwrap_or_default()
            .iter()
            .filter_map(|l| {
                Some((
                    l.stream.clone(),
                    catalogue::aligned_flag(l.status.facts.state)?,
                ))
            })
            .collect();
        let entries = catalogue::entries(
            &rows,
            |id| api.link().generation_of(id),
            |id| api.link().codecs_of(id),
            // What runs here: a placed stream records only on its DVR nodes (task 15.7).
            |id| {
                effective
                    .stream(id)
                    .and_then(|s| s.dvr.as_ref())
                    .is_some_and(|d| d.records())
            },
            |id| stages.get(id).cloned(),
            |id| aligned.get(id).copied(),
        );
        let archives = local_archives(api, &config);
        let revision = api.config().revision();
        let pulls_from = self.maintenance_step(api, &cluster);
        let detected = self.detected_link(&cluster);
        // What the transcoders can do and take (task 15.8): a node with the role `transcode`
        // probes ffmpeg at once, so the scheduler knows its capabilities before a ladder is
        // placed on it.
        let transcode = api.hub().transcoders().and_then(|m| {
            if cluster.own().is_some_and(|n| {
                n.roles
                    .contains(&gammity_config::model::ClusterRole::Transcode)
            }) {
                m.start_probe(config.settings.ffmpeg_path.as_deref());
            }
            m.node_report()
        });
        let mut local = self
            .inner
            .local
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let catalogue_gen = local.catalogue.update(entries);
        if let Some(table) = dvr_ranges::next_table(&local.dvr, dvr_ranges::entries(&archives)) {
            local.dvr = Arc::new(table);
        }
        let dvr_gen = local.dvr.generation;
        let mut built = status::build(&status::LocalFacts {
            config: &config,
            cluster: &cluster,
            rows: &rows,
            sessions: &sessions,
            cpu_percent: system.cpu_percent,
            host_cpu_percent: system.host_cpu_percent,
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            dvr_free_gb: None,
            catalogue_gen,
            dvr_gen,
            revision: revision.short(),
            transcode: transcode.as_ref(),
            detected: detected.as_ref(),
        });
        built.dvr_lag_ms = dvr_ranges::worst_lag_ms(&archives);
        built.pulls_from = pulls_from;
        local.transcode_jobs = transcode
            .map(|r| {
                r.jobs
                    .into_iter()
                    .map(|(id, job)| (format!("transcode:{id}"), job))
                    .collect()
            })
            .unwrap_or_default();
        local.status = Arc::new(built);
        local.rows = rows;
        local.muxes_onair = api
            .hub()
            .mux_rows()
            .into_iter()
            .filter(|m| m.status == crate::dto::MuxState::Onair)
            .map(|m| (m.id, m.bitrate_bps))
            .collect();
    }

    /// The link speed of the interface this node serves on, read at most every
    /// [`LINK_SPEED_EVERY`] (see [`link_speed`]).
    fn detected_link(&self, cluster: &Cluster) -> Option<crate::dto::DetectedLink> {
        let now = Instant::now();
        if let Some((at, d)) = &self
            .inner
            .local
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .detected
            && now.saturating_duration_since(*at) < LINK_SPEED_EVERY
        {
            return d.clone();
        }
        let own = cluster.own();
        let urls: Vec<&str> = own
            .into_iter()
            .flat_map(|n| n.play_url.as_deref().into_iter().chain([n.url.as_str()]))
            .collect();
        let d = link_speed::detect(std::path::Path::new("/"), &urls);
        self.inner
            .local
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .detected = Some((now, d.clone()));
        d
    }

    /// One step of the maintenance coordinator over this node's streams (see
    /// [`maintenance`]): applies the inputs to avoid and returns the report per node pulled
    /// from.
    fn maintenance_step(
        &self,
        api: &ApiState,
        cluster: &Cluster,
    ) -> std::collections::BTreeMap<String, crate::dto::PullsFrom> {
        let (maint, up): (
            std::collections::BTreeSet<String>,
            std::collections::BTreeSet<String>,
        ) = self.with_view(|view| {
            let mut maint = std::collections::BTreeSet::new();
            let mut up = std::collections::BTreeSet::new();
            for n in cluster.nodes.iter().filter(|n| n.id != cluster.id) {
                match view.peer(&n.id).map(|p| p.state) {
                    Some(NodeState::Draining) => {
                        maint.insert(n.id.clone());
                    }
                    Some(NodeState::Up) => {
                        up.insert(n.id.clone());
                    }
                    _ => {}
                }
            }
            (maint, up)
        });
        let config = api.config().effective();
        let by_id: std::collections::HashMap<&str, &gammity_config::model::Stream> =
            config.streams.iter().map(|s| (s.id.as_str(), s)).collect();
        let runtimes = api.runtime().streams();
        let link = api.link().state();
        let facts: Vec<maintenance::StreamFacts> = runtimes
            .values()
            .filter_map(|rt| {
                let stream = by_id.get(rt.id.as_str())?;
                let status = rt.backup.status();
                Some(maintenance::StreamFacts {
                    id: stream.id.clone(),
                    inputs: stream
                        .inputs
                        .iter()
                        .map(|input| maintenance_input(cluster, link, &stream.id, input))
                        .collect(),
                    active: status.active.clone(),
                    manual: status.manual.clone(),
                    avoided: (*rt.backup.avoided()).clone(),
                })
            })
            .collect();
        let plan = self
            .inner
            .maintenance
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .step(&facts, &maint, |n| up.contains(n), Instant::now());
        for (id, avoid) in plan.set {
            if let Some(rt) = runtimes.get(&gammity_core::StreamId::new(&id)) {
                rt.backup.set_avoided(avoid);
            }
        }
        plan.report
    }

    /// This node's own catalogue (what it offers its peers).
    #[must_use]
    pub fn own_catalogue(&self) -> Arc<crate::dto::Catalogue> {
        self.inner
            .local
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .catalogue
            .current()
    }

    /// The status document to send now.
    #[must_use]
    pub fn local_status(&self) -> NodeStatus {
        let (base, report) = {
            let local = self
                .inner
                .local
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            // jobs[] and the table version from one snapshot of the table, made now: a job
            // is never reported from a state older than this answer (task 15.7).
            let report = self.inner.placement.report(
                &self.inner.own_id,
                &local.rows,
                &local.muxes_onair,
                clock::now_ms(),
            );
            let mut report = report;
            fill_transcode(&mut report.jobs, &local.transcode_jobs);
            ((*local.status).clone(), report)
        };
        let mut base = base;
        base.jobs = report.jobs;
        base.assignments = report
            .table
            .map(|(term, generation)| crate::dto::AssignmentsRef {
                term,
                generation,
                seen_ms_ago: std::collections::BTreeMap::new(),
            });
        let mut status = status::stamp(base, now_ms(), self.inner.started.elapsed().as_secs());
        status.controller = self.inner.controller.info();
        status.shared = self.inner.shared.status(&self.inner.store.config());
        status.draining = self.inner.placement.draining();
        status.controller_table = self.inner.placement.controller_table(self);
        status.key_epoch = self.key_epoch();
        status.key_env = !matches!(
            self.current().secret.kind(),
            gammity_config::secret::SecretKind::Literal
        );
        if status.node.is_empty() {
            // Polled before the first tick: identity at least.
            status.node.clone_from(&self.inner.own_id);
            status.protocol = PROTOCOL.to_owned();
            status.version = env!("CARGO_PKG_VERSION").to_owned();
        }
        status
    }

    /// One round of status polls to every other node.
    pub async fn poll_once(&self) {
        let cluster = self.current();
        let peers: Vec<_> = cluster
            .nodes
            .iter()
            .filter(|n| n.id != self.inner.own_id)
            .cloned()
            .collect();
        {
            let mut view = self
                .inner
                .view
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            view.set_peers(peers.iter().map(|n| n.id.as_str()), Instant::now());
        }
        let path = format!("{PREFIX}/status");
        let path = path.as_str();
        let polls = peers.iter().map(|n| async move {
            let result = self
                .inner
                .client
                .get_json::<NodeStatus>(&self.call(&n.id, &n.url, path, STATUS_LIMIT, POLL_TIMEOUT))
                .await;
            // Stamped per answer, not after the slowest poll of the round.
            (n.id.clone(), result, Instant::now())
        });
        let results = join_all(polls).await;
        let dead_after = Duration::from_millis(u64::from(cluster.dead_after_ms));
        let mut transitions = 0usize;
        let mut view = self
            .inner
            .view
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for (id, result, now) in results {
            let before = view.peer(&id).map(|p| p.state);
            match result {
                Ok((status, _)) if status.node != id => view.record_failure(
                    &id,
                    PollFailure::Unreachable(format!("answered as node {:?}", status.node)),
                    dead_after,
                    now,
                ),
                Ok((status, fetched)) => {
                    view.record_ok(&id, status, fetched.rtt, fetched.local_mid_ms, now);
                    view.record_clock(&id, fetched.sent_clock_ms, fetched.answered_clock_ms);
                }
                Err(e) => view.record_failure(&id, poll_failure(e), dead_after, now),
            }
            if let Some(peer) = view.peer(&id)
                && before != Some(peer.state)
            {
                log_transition(&id, before, peer.state, peer.error.as_deref());
                transitions += 1;
            }
        }
        drop(view);
        if transitions > 0 {
            self.notify();
        }
    }

    async fn fetch_loop(&self, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(FETCH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.fetch_once() => {}
            }
        }
    }

    /// Fetches the catalogues and DVR tables whose generation changed (bounded per round).
    pub async fn fetch_once(&self) {
        let (catalogues, dvrs) = self
            .inner
            .view
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .fetch_plan(FETCHES_PER_ROUND);
        if catalogues.is_empty() && dvrs.is_empty() {
            return;
        }
        let cluster = self.current();
        let url = |id: &str| cluster.node(id).map(|n| n.url.clone());
        let catalogue_path = format!("{PREFIX}/catalogue");
        let dvr_path = format!("{PREFIX}/dvr/ranges");
        let (catalogue_path, dvr_path) = (catalogue_path.as_str(), dvr_path.as_str());
        let catalogue_jobs = catalogues.iter().filter_map(|id| {
            let base = url(id)?;
            Some(async move {
                let r = self
                    .inner
                    .client
                    .get_json::<Catalogue>(&self.call(
                        id,
                        &base,
                        catalogue_path,
                        FETCH_LIMIT,
                        FETCH_TIMEOUT,
                    ))
                    .await;
                (id.clone(), r)
            })
        });
        let dvr_jobs = dvrs.iter().filter_map(|id| {
            let base = url(id)?;
            Some(async move {
                let r = self
                    .inner
                    .client
                    .get_json::<DvrRanges>(&self.call(
                        id,
                        &base,
                        dvr_path,
                        FETCH_LIMIT,
                        FETCH_TIMEOUT,
                    ))
                    .await;
                (id.clone(), r)
            })
        });
        let (cats, dvrs) = tokio::join!(join_all(catalogue_jobs), join_all(dvr_jobs));
        let mut view = self
            .inner
            .view
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let mut moved = false;
        for (id, r) in cats {
            match r {
                Ok((c, _)) => {
                    view.record_catalogue(&id, c);
                    moved = true;
                }
                Err(e) => tracing::debug!(node = %id, "catalogue fetch failed: {e:?}"),
            }
        }
        for (id, r) in dvrs {
            match r {
                Ok((d, _)) => view.record_dvr(&id, d),
                Err(e) => tracing::debug!(node = %id, "DVR range fetch failed: {e:?}"),
            }
        }
        drop(view);
        if moved {
            self.notify();
        }
    }

    /// `GET /api/v1/cluster/nodes`: every node, this one first.
    #[must_use]
    pub fn node_views(&self) -> Vec<ClusterNodeView> {
        let cluster = self.current();
        let view = self.view();
        let now = Instant::now();
        let now_ms = now_ms();
        let since_ms = |at: Instant| now_ms.saturating_sub(ms(now.saturating_duration_since(at)));
        let mut out = Vec::with_capacity(cluster.nodes.len());
        if let Some(own) = cluster.own() {
            out.push(ClusterNodeView {
                id: own.id.clone(),
                is_self: true,
                url: own.url.clone(),
                play_url: own.play_url.clone(),
                roles: own.roles.clone(),
                groups: cluster.groups_of(&own.id),
                zone: own.zone.clone(),
                state: NodeState::Up,
                state_since_ms: self.inner.started_ms,
                last_seen_ms_ago: Some(0),
                rtt_ms: None,
                clock_skew_ms: Some(0),
                clock_warning: false,
                error: None,
                catalogue_streams: Some(
                    u32::try_from(
                        self.inner
                            .local
                            .read()
                            .unwrap_or_else(PoisonError::into_inner)
                            .catalogue
                            .current()
                            .streams
                            .len(),
                    )
                    .unwrap_or(u32::MAX),
                ),
                status: Some(self.local_status()),
                maintenance: crate::dto::NodeMaintenance::default(),
            });
        }
        for node in cluster.nodes.iter().filter(|n| n.id != cluster.id) {
            let peer = view.peer(&node.id);
            out.push(ClusterNodeView {
                id: node.id.clone(),
                is_self: false,
                url: node.url.clone(),
                play_url: node.play_url.clone(),
                roles: node.roles.clone(),
                groups: cluster.groups_of(&node.id),
                zone: node.zone.clone(),
                state: peer.map_or(NodeState::Down, |p| p.state),
                state_since_ms: peer.map_or(self.inner.started_ms, |p| since_ms(p.state_since)),
                last_seen_ms_ago: peer
                    .and_then(|p| p.last_ok)
                    .map(|t| ms(now.saturating_duration_since(t))),
                rtt_ms: peer
                    .and_then(|p| p.rtt)
                    .map(|d| (d.as_secs_f64() * 1_000_000.0).round() / 1000.0),
                clock_skew_ms: peer.and_then(|p| p.skew_ms),
                clock_warning: peer.is_some_and(view::PeerView::clock_warning),
                error: peer.and_then(|p| p.error.clone()),
                catalogue_streams: peer
                    .and_then(|p| p.catalogue.as_ref())
                    .map(|c| u32::try_from(c.streams.len()).unwrap_or(u32::MAX)),
                status: peer.and_then(|p| p.status.as_deref().cloned()),
                maintenance: crate::dto::NodeMaintenance::default(),
            });
        }
        merge_maintenance(&mut out);
        out
    }

    /// `GET /api/v1/cluster/dvr`: the archives of every node, this one first, from the
    /// range tables this node holds (nothing is fetched).
    #[must_use]
    pub fn dvr_overview(&self) -> ClusterDvr {
        let cluster = self.current();
        let own = Arc::clone(
            &self
                .inner
                .local
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .dvr,
        );
        let view = self.view();
        let mut nodes: Vec<(&str, bool, NodeState, Option<&DvrRanges>)> =
            vec![(self.inner.own_id.as_str(), true, NodeState::Up, Some(&*own))];
        let tables: Vec<(&str, Option<Arc<DvrRanges>>, NodeState)> = cluster
            .nodes
            .iter()
            .filter(|n| n.id != self.inner.own_id)
            .map(|n| {
                let peer = view.peer(&n.id);
                (
                    n.id.as_str(),
                    peer.and_then(|p| p.dvr.clone()),
                    peer.map_or(NodeState::Down, |p| p.state),
                )
            })
            .collect();
        nodes.extend(
            tables
                .iter()
                .map(|(id, table, state)| (*id, false, *state, table.as_deref())),
        );
        dvr_ranges::overview(nodes)
    }

    /// Orders the sources (`(node or upstream id, the stream's id there)`) a DVR replication
    /// of `stream` may copy from (task 15.10): the cluster nodes among them first, ranked by
    /// how much of `[from_ms, to_ms)` their archive holds (their range tables), the least
    /// loaded first among equals; nodes that do not answer, and nodes whose DVR policy says
    /// `storage_sync: false`, are left out. Other upstreams
    /// follow in their order. No I/O: it reads the view.
    #[must_use]
    pub fn order_dvr_sources(
        &self,
        stream: &str,
        sources: Vec<(String, String)>,
        from_ms: u64,
        to_ms: u64,
    ) -> Vec<(String, String)> {
        let cluster = self.current();
        let (nodes, others): (Vec<_>, Vec<_>) = sources
            .into_iter()
            .partition(|(id, _)| *id != cluster.id && cluster.node(id).is_some());
        if nodes.is_empty() {
            return others;
        }
        let facts: Vec<dvr_ranges::DvrFacts> = self.with_view(|view| {
            nodes
                .iter()
                .map(|(id, _)| {
                    let peer = view.peer(id);
                    dvr_ranges::DvrFacts {
                        id: id.clone(),
                        state: peer.map_or(NodeState::Down, |p| p.state),
                        load: peer
                            .and_then(|p| p.status.as_deref())
                            .map_or(0.0, resolver::node_load),
                        coverage_ms: peer
                            .and_then(|p| p.dvr.as_ref())
                            .and_then(|t| t.streams.iter().find(|s| s.stream == stream))
                            .map_or(0, |s| dvr_ranges::coverage_ms(&s.ranges, from_ms, to_ms)),
                        storage_sync: cluster.syncs_storage(id),
                    }
                })
                .collect()
        });
        let mut out: Vec<(String, String)> = dvr_ranges::rank_sources(&facts)
            .into_iter()
            .filter_map(|id| nodes.iter().find(|(n, _)| *n == id).cloned())
            .collect();
        out.extend(others);
        out
    }

    /// The other nodes whose archive holds all of the time `window` (Unix milliseconds) of
    /// `stream`, from the range tables this node holds (task 15.11, AD-54): the lookup of a
    /// catch-up request for a range the local archive lacks. Nodes that are `up` come before
    /// `draining` ones, then the less loaded first, then the order of the config. O(nodes), no
    /// I/O. The published ranges under-claim at the open end, see
    /// [`dvr_ranges::nodes_covering_at`], which this applies.
    #[must_use]
    pub fn dvr_holders(&self, stream: &str, window: (i64, i64), now_ms: i64) -> Vec<DvrHolder> {
        let from = u64::try_from(window.0).unwrap_or(0);
        let to = u64::try_from(window.1)
            .unwrap_or(0)
            .max(from.saturating_add(1));
        let now = u64::try_from(now_ms).unwrap_or(0);
        let cluster = self.current();
        self.with_view(|view| {
            let tables: Vec<(&str, NodeState, &DvrRanges)> = cluster
                .nodes
                .iter()
                .filter(|n| n.id != cluster.id)
                .filter_map(|n| {
                    let peer = view.peer(&n.id)?;
                    Some((n.id.as_str(), peer.state, peer.dvr.as_deref()?))
                })
                .collect();
            // Nodes whose published ranges hold the window as they are come before those that
            // qualify only because a range is still recording (its end under-claims).
            let exact = dvr_ranges::nodes_covering(tables.iter().copied(), stream, from, to);
            let mut holders: Vec<(DvrHolder, (bool, bool), f64)> =
                dvr_ranges::nodes_covering_at(tables.iter().copied(), stream, from, to, now)
                    .into_iter()
                    .filter_map(|id| {
                        let node = cluster.node(id)?;
                        let peer = view.peer(id)?;
                        Some((
                            DvrHolder {
                                id: id.to_owned(),
                                play_url: node.play_url.clone(),
                            },
                            (peer.state == NodeState::Draining, !exact.contains(&id)),
                            peer.status.as_deref().map_or(0.0, resolver::node_load),
                        ))
                    })
                    .collect();
            holders.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.total_cmp(&b.2)));
            holders.into_iter().map(|(h, ..)| h).collect()
        })
    }

    /// Every range of `stream` the other nodes that answer hold, in Unix milliseconds
    /// (unmerged): what a programme lookup adds to the local archive on a node that sends
    /// catch-up elsewhere (task 15.11). With `need_play_url` only nodes a viewer can be
    /// redirected to count.
    #[must_use]
    pub fn dvr_remote_ranges(&self, stream: &str, need_play_url: bool) -> Vec<(i64, i64)> {
        let cluster = self.current();
        self.with_view(|view| {
            cluster
                .nodes
                .iter()
                .filter(|n| n.id != cluster.id)
                .filter(|n| !need_play_url || n.play_url.is_some())
                .filter_map(|n| view.peer(&n.id))
                .filter(|p| matches!(p.state, NodeState::Up | NodeState::Draining))
                .filter_map(|p| p.dvr.as_deref())
                .filter_map(|t| t.streams.iter().find(|s| s.stream == stream))
                .flat_map(|s| s.ranges.iter())
                .map(|&(a, b)| {
                    (
                        i64::try_from(a).unwrap_or(i64::MAX),
                        i64::try_from(b).unwrap_or(i64::MAX),
                    )
                })
                .collect()
        })
    }

    /// `GET /api/v1/cluster`.
    #[must_use]
    pub fn overview(&self) -> ClusterOverview {
        let cluster = self.current();
        let nodes = self.node_views();
        let mut states: Vec<StateCount> = Vec::new();
        for n in &nodes {
            match states.iter_mut().find(|s| s.state == n.state) {
                Some(s) => s.count += 1,
                None => states.push(StateCount {
                    state: n.state,
                    count: 1,
                }),
            }
        }
        ClusterOverview {
            enabled: true,
            node: Some(self.inner.own_id.clone()),
            protocol: PROTOCOL.to_owned(),
            states,
            groups: cluster
                .groups
                .iter()
                .map(|g| ClusterGroupView {
                    id: g.id.clone(),
                    nodes: g.nodes.clone(),
                    roles: g.roles.clone(),
                })
                .collect(),
            nodes,
            controller: Some(self.inner.controller.view()),
            standby: self.inner.standby.as_ref().map(standby::Standby::view),
        }
    }
}

/// The archives of this node that go into its DVR range table: every enabled stream whose
/// archive it keeps itself (records, mirrors or repairs; a stream that only relays catch-up
/// keeps none). Reads the link registry's bounded ranges and the workers' statuses, no disk.
fn local_archives(
    api: &ApiState,
    config: &gammity_config::model::Config,
) -> Vec<dvr_ranges::LocalArchive> {
    use dvr_ranges::{Keeping, LocalArchive};
    let mirrors = api.link().dvr_mirrors();
    config
        .streams
        .iter()
        .filter(|s| s.enabled)
        .filter_map(|s| {
            let d = s.dvr.as_ref().filter(|d| d.enabled && !d.proxies())?;
            let keeping = if d.mirrors() {
                Keeping::Mirror
            } else if d.repairs() {
                Keeping::Repair
            } else {
                Keeping::Record
            };
            Some(LocalArchive {
                stream: s.id.clone(),
                keeping,
                ranges_s: api.link().archive_ranges_of(&s.id),
                mirror: (keeping == Keeping::Mirror)
                    .then(|| mirrors.status(&s.id))
                    .flatten(),
                repair: (keeping == Keeping::Repair)
                    .then(|| mirrors.repair_status(&s.id))
                    .flatten(),
            })
        })
        .collect()
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn poll_failure(e: FetchError) -> PollFailure {
    match e {
        FetchError::Refused(code) => PollFailure::Refused(code),
        FetchError::BadSignature => PollFailure::BadResponseSignature,
        FetchError::Busy => PollFailure::Busy,
        FetchError::Unreachable(reason) => PollFailure::Unreachable(reason),
    }
}

fn log_transition(id: &str, before: Option<NodeState>, after: NodeState, error: Option<&str>) {
    let from = before.map_or("unknown", NodeState::as_str);
    match after {
        NodeState::Up => tracing::info!(node = %id, from, "cluster node is up"),
        NodeState::Draining => tracing::info!(node = %id, from, "cluster node is draining"),
        state => tracing::warn!(
            node = %id,
            from,
            state = state.as_str(),
            reason = error.unwrap_or(""),
            "cluster node changed state"
        ),
    }
}

// ---- node-to-node routes ---------------------------------------------------------------

/// One input of a stream for the maintenance coordinator: the node it pulls from now and the
/// cluster nodes its `from` names.
fn maintenance_input(
    cluster: &Cluster,
    link: &crate::link::state::LinkState,
    stream: &str,
    input: &gammity_config::model::Input,
) -> maintenance::InputFacts {
    let mut facts = maintenance::InputFacts {
        id: input.id().to_owned(),
        enabled: input.enabled(),
        others: true,
        ..maintenance::InputFacts::default()
    };
    if let gammity_config::model::Input::Gammity(g) = input {
        let mut others = g.from.is_empty();
        for p in &g.from {
            if let Some(group) = cluster.groups.iter().find(|gr| gr.id == *p) {
                facts.nodes.extend(
                    group
                        .nodes
                        .iter()
                        .filter(|n| **n != cluster.id && !facts.nodes.contains(n))
                        .cloned()
                        .collect::<Vec<_>>(),
                );
            } else if cluster.node(p).is_some() {
                if *p != cluster.id && !facts.nodes.contains(p) {
                    facts.nodes.push(p.clone());
                }
            } else {
                others = true;
            }
        }
        facts.others = others;
        facts.provider = link.active_provider(stream, &g.id);
    }
    facts
}

/// Fills in the maintenance of every node from the reports of all nodes (`pulls_from` of
/// their status documents).
fn merge_maintenance(nodes: &mut [ClusterNodeView]) {
    let reports: Vec<(
        String,
        std::collections::BTreeMap<String, crate::dto::PullsFrom>,
    )> = nodes
        .iter()
        .filter_map(|n| Some((n.id.clone(), n.status.as_ref()?.pulls_from.clone())))
        .collect();
    for node in nodes.iter_mut() {
        let m = &mut node.maintenance;
        m.active =
            node.state == NodeState::Draining || node.status.as_ref().is_some_and(|s| s.draining);
        for (reporter, pulls) in &reports {
            let Some(p) = pulls.get(&node.id) else {
                continue;
            };
            m.streams += p.on_node + p.moved;
            m.moved += p.moved;
            m.moving += p.moving;
            m.movable += p.movable;
            m.blocked
                .extend(p.blocked.iter().map(|b| crate::dto::BlockedStream {
                    node: reporter.clone(),
                    ..b.clone()
                }));
        }
    }
}

/// The router of the `cluster` role: everything under [`PREFIX`], behind [`guard`]. Without
/// a cluster section every path answers 404.
pub fn peer_router(api: ApiState) -> Router {
    let routes: Router<ApiState> = Router::new()
        .route("/status", get(peer_status))
        .route("/catalogue", get(peer_catalogue))
        .route("/dvr/ranges", get(peer_dvr))
        .route("/election/request", post(election_request))
        .route("/election/renew", post(election_renew))
        .route("/election/release", post(election_release))
        .route("/shared", get(shared_get))
        .route("/shared/put", post(shared_put))
        .route("/shared/commit", post(shared_commit))
        .route("/shared/adopt", post(shared_adopt))
        .route("/shared/fetch", post(shared_fetch))
        .route("/assignments", get(peer_assignments))
        .route("/drain", post(peer_drain))
        .route("/stream-list", get(streams::peer_streams))
        .route("/stream-action", post(streams::peer_stream_action))
        .route("/standby/heartbeat", post(standby_heartbeat))
        .route("/standby/demote", post(standby_demote))
        .route("/standby/promote", post(standby_promote))
        .route("/members/add", post(members_add))
        .route("/secret", post(secret_step))
        .route(align::exchange::ROUTE, post(align_exchange))
        .route(align::runtime::RETARGET_ROUTE, post(align_retarget))
        .fallback(|| async { refuse(StatusCode::NOT_FOUND, "not_found", "unknown path") })
        .layer(middleware::from_fn_with_state(api.clone(), guard));
    Router::new().nest(PREFIX, routes.with_state(api))
}

/// A JSON answer; [`guard`] signs it on the way out.
fn json_answer<T: Serialize>(data: &T) -> Response {
    Json(data).into_response()
}

async fn peer_status(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => json_answer(&c.local_status()),
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

async fn peer_catalogue(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => {
            let catalogue = c
                .inner
                .local
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .catalogue
                .current();
            json_answer(&*catalogue)
        }
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

async fn peer_dvr(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => {
            let dvr = Arc::clone(
                &c.inner
                    .local
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .dvr,
            );
            json_answer(&*dvr)
        }
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

/// `GET /cluster/v1/assignments`: the controller's assignment table (task 15.6). Only the
/// controller answers: a table from anyone else could be stale.
async fn peer_assignments(State(api): State<ApiState>) -> Response {
    let Some(c) = api.cluster() else {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    };
    let table = c.inner.placement.table();
    if c.inner.controller.controller_term() != Some(table.term) {
        return refuse(
            StatusCode::CONFLICT,
            "not_controller",
            "this node is not the controller of the table's term",
        );
    }
    json_answer(&*table)
}

/// `POST /cluster/v1/drain`: another node forwards an operator's drain or undrain of this
/// node (task 15.6).
/// `POST /cluster/v1/members/add` (task 18.6): another node tells this one about a node that
/// joined with a join code.
async fn members_add(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    if api.cluster().is_none() {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    }
    let Ok(add) = serde_json::from_slice::<crate::pairing::cluster::MemberAdd>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid member");
    };
    let result = crate::pairing::cluster::apply_member_add(&api, &sender.0, add).await;
    json_answer(&rotation::OpAnswer::of(result))
}

/// `POST /cluster/v1/secret`: a message of the automatic key rotation from another node
/// (an offer, a switch, a catch-up, a forwarded "rotate now").
async fn secret_step(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    slot: Option<Extension<crate::peer::PeerSlot>>,
    body: Bytes,
) -> Response {
    let Some(c) = api.cluster().cloned() else {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    };
    let Ok(msg) = serde_json::from_slice::<rotation::SecretMsg>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid key rotation message",
        );
    };
    let slot = slot.map(|Extension(s)| s.0);
    json_answer(&rotation::serve(&c, &sender.0, slot, msg).await)
}

/// `POST /cluster/v1/align/exchange`: the decider's plans in, this node's facts out.
async fn align_exchange(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    match api.cluster() {
        Some(c) => align::exchange::serve(c, &sender, &body).await,
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

/// `POST /cluster/v1/align/retarget`: a member forwards an operator's request to the decider.
async fn align_retarget(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    match api.cluster() {
        Some(c) => align::runtime::serve_retarget(c, &sender, &body),
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

/// A failed peer request for people (no secret is ever in it).
pub(crate) fn describe_fetch(e: &FetchError) -> String {
    match e {
        FetchError::Refused(code) => format!("refused our signature ({code})"),
        FetchError::BadSignature => "the answer is not signed by that node".to_owned(),
        FetchError::Busy => "busy".to_owned(),
        FetchError::Unreachable(why) => format!("unreachable: {why}"),
    }
}

async fn peer_drain(State(api): State<ApiState>, body: Bytes) -> Response {
    let Some(c) = api.cluster() else {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    };
    let Ok(body) = serde_json::from_slice::<assignments::DrainBody>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid drain request");
    };
    if let Err(e) = c.inner.placement.set_draining(body.draining) {
        tracing::warn!("{e}");
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "not_persisted", &e);
    }
    json_answer(&serde_json::json!({ "ok": true, "draining": body.draining }))
}

/// The pair of this node and the body of a standby route from its peer; `Err` is the ready
/// refusal. Only the configured peer may talk to the pair routes.
#[allow(
    clippy::result_large_err,
    reason = "the refusal is a ready response handed straight back to axum"
)]
fn standby_body<T: serde::de::DeserializeOwned>(
    api: &ApiState,
    sender: &str,
    body: &[u8],
) -> Result<standby::Standby, Response> {
    let Some(sb) = api.cluster().and_then(|c| c.standby().cloned()) else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            "no standby pair",
        ));
    };
    if sender != sb.peer() {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "not_peer",
            "only the peer of the standby pair may send this",
        ));
    }
    serde_json::from_slice::<T>(body).map(|_| sb).map_err(|_| {
        refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid standby request",
        )
    })
}

/// `POST /cluster/v1/standby/heartbeat` (task 15.12): the peer's report; the answer is this
/// node's.
async fn standby_heartbeat(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    let sb = match standby_body::<standby_machine::Report>(&api, &sender, &body) {
        Ok(sb) => sb,
        Err(r) => return r,
    };
    let Ok(report) = serde_json::from_slice::<standby_machine::Report>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid heartbeat");
    };
    if report.id != sender {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "the report names another node",
        );
    }
    json_answer(&sb.on_heartbeat(report, Some(&api)))
}

/// `POST /cluster/v1/standby/demote`: the peer moves the active role away from this node
/// (first half of a switch). Answered once the gate is closed and settled.
async fn standby_demote(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    let sb = match standby_body::<standby::HandBody>(&api, &sender, &body) {
        Ok(sb) => sb,
        Err(r) => return r,
    };
    let Ok(hand) = serde_json::from_slice::<standby::HandBody>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid demote");
    };
    if hand.from.id != sender {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "the report names another node",
        );
    }
    json_answer(&sb.on_demote(hand.from, Some(&api)).await)
}

/// `POST /cluster/v1/standby/promote`: the peer stepped down and hands the active role to
/// this node (second half of a switch). Refused while the peer still says it is active.
async fn standby_promote(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    let sb = match standby_body::<standby::HandBody>(&api, &sender, &body) {
        Ok(sb) => sb,
        Err(r) => return r,
    };
    let Ok(hand) = serde_json::from_slice::<standby::HandBody>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid", "invalid promote");
    };
    if hand.from.id != sender {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "the report names another node",
        );
    }
    match sb.on_promote(hand.from, Some(&api)) {
        Ok(report) => json_answer(&report),
        Err(e) => refuse(StatusCode::CONFLICT, "peer_active", &e),
    }
}

/// Starts or ends draining node `id` (task 15.6): this node itself, or another node through
/// a signed `POST /cluster/v1/drain`. The error is a message for people.
pub async fn drain_node(svc: &ClusterService, id: &str, draining: bool) -> Result<(), String> {
    if id == svc.inner.own_id {
        return svc.inner.placement.set_draining(draining).map_err(|e| {
            tracing::warn!("{e}");
            e
        });
    }
    let cluster = svc.current();
    let Some(node) = cluster.node(id) else {
        return Err(format!("no cluster node {id:?}"));
    };
    let path = format!("{PREFIX}/drain");
    let call = svc.call(id, &node.url, &path, 64 * 1024, POLL_TIMEOUT * 3);
    svc.inner
        .client
        .post_json::<_, serde_json::Value>(&call, &assignments::DrainBody { draining })
        .await
        .map(|_| ())
        .map_err(|e| format!("node {id} did not take it: {e:?}"))
}

async fn election_ask(
    api: &ApiState,
    kind: election::AskKind,
    sender: &str,
    body: &[u8],
) -> Response {
    let Some(c) = api.cluster() else {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    };
    let Ok(body) = serde_json::from_slice::<controller::AskBody>(body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid election request",
        );
    };
    json_answer(&c.inner.controller.on_ask(kind, sender, body).await)
}

/// `POST /cluster/v1/election/request`: a candidate stands for a term.
async fn election_request(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    election_ask(&api, election::AskKind::Request, &sender, &body).await
}

/// `POST /cluster/v1/election/renew`: the controller renews its term.
async fn election_renew(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    election_ask(&api, election::AskKind::Renew, &sender, &body).await
}

/// `POST /cluster/v1/election/release`: a candidate gives back a term.
async fn election_release(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    let Some(c) = api.cluster() else {
        return refuse(StatusCode::NOT_FOUND, "not_found", "no cluster");
    };
    let Ok(body) = serde_json::from_slice::<controller::ReleaseBody>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid election release",
        );
    };
    c.inner.controller.on_release(&sender, &body).await;
    json_answer(&serde_json::json!({ "ok": true }))
}

/// The body of a shared config route as `T`; `Err` is the ready refusal.
#[allow(
    clippy::result_large_err,
    reason = "the refusal is a ready response handed straight back to axum"
)]
fn shared_body<T: serde::de::DeserializeOwned>(
    api: &ApiState,
    body: &[u8],
) -> Result<(ClusterService, T), Response> {
    let Some(c) = api.cluster() else {
        return Err(refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"));
    };
    let body = serde_json::from_slice::<T>(body).map_err(|_| {
        refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid shared config request",
        )
    })?;
    Ok((c.clone(), body))
}

/// `GET /cluster/v1/shared`: the controller's acknowledged shared config, sealed.
async fn shared_get(State(api): State<ApiState>) -> Response {
    match api.cluster() {
        Some(c) => json_answer(&c.inner.shared.serve(c)),
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no cluster"),
    }
}

/// `POST /cluster/v1/shared/put`: the controller stores a revision on this candidate.
async fn shared_put(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    match shared_body::<shared_config::PutBody>(&api, &body) {
        Ok((c, body)) => json_answer(&c.inner.shared.on_put(&c, &sender, body).await),
        Err(r) => r,
    }
}

/// `POST /cluster/v1/shared/commit`: the controller commits a revision on this candidate.
async fn shared_commit(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    match shared_body::<shared_config::RevBody>(&api, &body) {
        Ok((c, body)) => json_answer(&c.inner.shared.on_commit(&c, &sender, &body).await),
        Err(r) => r,
    }
}

/// `POST /cluster/v1/shared/adopt`: a new controller asks for this candidate's committed
/// revision (and its promise to refuse older terms).
async fn shared_adopt(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    match shared_body::<shared_config::AdoptBody>(&api, &body) {
        Ok((c, body)) => json_answer(&c.inner.shared.on_adopt(&c, &sender, &body).await),
        Err(r) => r,
    }
}

/// `POST /cluster/v1/shared/fetch`: a revision this candidate holds, sealed.
async fn shared_fetch(
    State(api): State<ApiState>,
    Extension(PeerSender(sender)): Extension<PeerSender>,
    body: Bytes,
) -> Response {
    match shared_body::<shared_config::RevBody>(&api, &body) {
        Ok((c, body)) => json_answer(&c.inner.shared.on_fetch(&c, &sender, &body).await),
        Err(r) => r,
    }
}

/// Verifies the cluster signature of every request under [`PREFIX`] (before its body is
/// read) and signs the answer ([`PeerEndpoint::guard`]). Sessions, API tokens and the
/// loopback administrator mean nothing here.
async fn guard(State(api): State<ApiState>, request: Request, next: Next) -> Response {
    let Some(cluster) = api.cluster().cloned() else {
        return refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            "this node has no cluster section",
        );
    };
    cluster.inner.endpoint.guard(request, next).await
}

// ---- for `gammity cluster status` ------------------------------------------------------

/// Reads `GET {base_url}/api/v1/cluster` of a running gammity (for the CLI); `token` is an API
/// token. The error is a message for people.
pub async fn fetch_overview(
    base_url: &str,
    token: Option<&str>,
) -> Result<ClusterOverview, String> {
    crate::auth::backend::install_crypto_provider();
    let http = reqwest::Client::builder()
        .user_agent(gammity_core::USER_AGENT)
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))?;
    let url = format!("{}/api/v1/cluster", base_url.trim_end_matches('/'));
    let mut request = http.get(&url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("cannot reach {url}: {}", e.without_url()))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("cannot read the answer of {url}: {}", e.without_url()))?;
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid answer from {url}: {e}"))?;
    if !status.is_success() || body["ok"] != serde_json::Value::Bool(true) {
        let message = body["error"]["message"]
            .as_str()
            .unwrap_or("request failed")
            .to_owned();
        return Err(format!("{url}: HTTP {}: {message}", status.as_u16()));
    }
    serde_json::from_value(body["data"].clone())
        .map_err(|e| format!("unexpected answer from {url}: {e}"))
}

/// The stage derivation of this node for the link's deriver (task 15.7).
#[derive(Debug)]
struct ClusterStage {
    placement: assignments::Placement,
    own: String,
}

impl crate::link::derive::StageSource for ClusterStage {
    fn stage(&self, file: &gammity_config::Config) -> gammity_config::Stage {
        let (table, fenced_in) = self.placement.stage_input(clock::now_ms());
        let out = stage::derive(stage::StageInput {
            file,
            own: &self.own,
            table: &table,
            fenced_in,
        });
        self.placement.set_gate_rules(&self.own, out.gate_rules);
        out.stage
    }
}

/// Derives again whenever the table changes or this node becomes fenced in, and when its
/// fence lapses (the timer on the fence: an exclusive job that is exclusive for more than
/// its gated push outputs stops then; seen within [`STAGE_STEP`] on the cluster clock).
async fn stage_loop(
    placement: assignments::Placement,
    deriver: crate::link::derive::Deriver,
    cancel: CancellationToken,
) {
    let mut changes = placement.changes();
    // Whether the fence held at the last look: a lapse is a change from true to false.
    let mut was_fenced = placement.fenced_in(clock::now_ms());
    loop {
        // The fence is on the cluster clock (CLOCK_BOOTTIME on Linux), which keeps running in
        // a suspend while tokio's monotonic clock does not: never sleep towards the fence's
        // end on the tokio clock, look at the cluster clock at least every STAGE_STEP.
        tokio::select! {
            () = cancel.cancelled() => return,
            changed = changes.changed() => {
                if changed.is_err() {
                    return;
                }
                changes.borrow_and_update();
            }
            () = tokio::time::sleep(STAGE_STEP) => {
                let fenced = placement.fenced_in(clock::now_ms());
                let lapsed = was_fenced && !fenced;
                was_fenced = fenced;
                if !lapsed {
                    continue;
                }
            }
        }
        was_fenced = placement.fenced_in(clock::now_ms());
        deriver.refresh_now();
    }
}

/// How often the stage loop looks at the fence on the cluster clock.
const STAGE_STEP: Duration = Duration::from_millis(250);

/// The jobs of `config` this node cannot run (task 15.7), with why: an ingest job one of whose
/// `dvb` inputs reads an adapter whose device is missing or unusable here (after a hardware
/// change), and a multiplex job whose `placement.adapters` names such an adapter (a modulator
/// card that is gone). Reported `failed`, so the scheduler places them elsewhere.
#[must_use]
pub fn failed_jobs(
    config: &gammity_config::Config,
    adapters: &[gammity_dvb::AdapterStatus],
) -> std::collections::BTreeMap<String, String> {
    use gammity_dvb::AdapterState;
    let broken = |id: &str| {
        adapters
            .iter()
            .find(|a| a.id == id)
            .filter(|a| matches!(a.state, AdapterState::NoDevice | AdapterState::Error))
            .map(|a| {
                format!(
                    "adapter {} is {}{}",
                    a.id,
                    a.state.as_str(),
                    a.error
                        .as_ref()
                        .map(|e| format!(": {e}"))
                        .unwrap_or_default()
                )
            })
    };
    // The ingest job of a stream transcoded inline is that of its source part (AD-75).
    let lowered = jobs::lowered(config);
    let config: &gammity_config::Config = &lowered;
    let mut out = std::collections::BTreeMap::new();
    for stream in config
        .streams
        .iter()
        .filter(|s| s.enabled && s.placement.is_some())
    {
        let reason = stream.inputs.iter().find_map(|i| match i {
            gammity_config::model::Input::Dvb(d) if d.enabled => broken(&d.adapter),
            _ => None,
        });
        if let Some(reason) = reason {
            out.insert(format!("ingest:{}", stream.id), reason);
        }
    }
    for m in config.multiplexes.iter().filter(|m| m.enabled) {
        let Some(p) = &m.placement else {
            continue;
        };
        if let Some(reason) = p.adapters.iter().find_map(|a| broken(a)) {
            out.insert(format!("mux:{}", m.id), reason);
        }
    }
    out
}

/// The jobs the data plane runs in `config` and the stage of every staged stream, from the
/// markers of its stage derivation.
#[must_use]
pub fn running_jobs(
    config: &gammity_config::Config,
    markers: &gammity_config::Markers,
) -> (
    std::collections::BTreeMap<String, assignments::RunningJob>,
    std::collections::BTreeMap<String, String>,
) {
    let mut running: std::collections::BTreeMap<String, assignments::RunningJob> =
        std::collections::BTreeMap::new();
    let mut stages = std::collections::BTreeMap::new();
    for (id, m) in &markers.staged {
        let Some(stream) = config.stream(id).filter(|s| s.enabled) else {
            continue;
        };
        stages.insert(id.clone(), m.stage.clone());
        let gated_only = !stage::stops_when_fenced(stream);
        for job in &m.jobs {
            let r = running
                .entry(job.clone())
                .or_insert_with(|| assignments::RunningJob {
                    gated_only: true,
                    ..assignments::RunningJob::default()
                });
            r.gated_only &= gated_only;
            r.streams.push(id.clone());
        }
    }
    // A multiplex job: its gates are keyed `mux:<id>/<output>`.
    for (id, m) in &markers.staged_muxes {
        let Some(mux) = config.multiplex(id).filter(|m| m.enabled) else {
            continue;
        };
        let gated_only = !jobs::mux_stops_slowly(mux);
        for job in &m.jobs {
            let r = running
                .entry(job.clone())
                .or_insert_with(|| assignments::RunningJob {
                    gated_only: true,
                    ..assignments::RunningJob::default()
                });
            r.gated_only &= gated_only;
            r.streams.push(format!("mux:{id}"));
        }
    }
    (running, stages)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_multiplex_whose_card_is_gone_is_a_failed_job() {
        let config: gammity_config::Config = serde_json::from_value(serde_json::json!({
            "version": 1,
            "streams": [ { "id": "tv", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ] } ],
            "multiplexes": [ { "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 10000,
                "network_id": 1, "network_name": "n",
                "services": [ { "stream": "tv", "service_id": 1 } ],
                "placement": { "group": "g", "adapters": ["mod1"] } } ]
        }))
        .unwrap();
        let mut card = gammity_dvb::AdapterStatus::starting("mod1");
        assert!(failed_jobs(&config, std::slice::from_ref(&card)).is_empty());
        card.state = gammity_dvb::AdapterState::NoDevice;
        let failed = failed_jobs(&config, std::slice::from_ref(&card));
        assert!(
            failed["mux:m"].contains("adapter mod1 is no_device"),
            "{failed:?}"
        );
    }

    fn env(value: &'static str) -> impl Fn(&str) -> Option<String> {
        move |name| (name == "CLUSTER_SECRET").then(|| value.to_owned())
    }

    #[test]
    fn a_status_with_every_job_of_a_full_cluster_fits_the_limit() {
        let stream = "s".repeat(64);
        let jobs: Vec<crate::dto::JobReport> = (0..5000)
            .map(|i| crate::dto::JobReport {
                id: format!("dvr:{stream}{i}#8"),
                generation: u64::MAX,
                state: "starting".to_owned(),
                handover: true,
                mbps: Some(12_345.678),
                reason: None,
                ..crate::dto::JobReport::default()
            })
            .collect();
        let status = NodeStatus {
            jobs,
            ..NodeStatus::default()
        };
        let size = serde_json::to_vec(&status).unwrap().len();
        assert!(size < STATUS_LIMIT, "{size} bytes");
    }

    /// A service of the node `n0` in a cluster of four, with `n1` and `n2` having a `play_url`.
    fn service(tag: &str) -> ClusterService {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-cluster-holders-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        std::fs::write(
            &path,
            format!(
                r#"{{ "version": 1, "settings": {{ "data_dir": "{}" }},
                    "http": {{ "listeners": [ {{ "bind": "127.0.0.1:8000" }},
                                              {{ "bind": "127.0.0.1:9000", "roles": ["cluster"] }} ] }},
                    "cluster": {{ "id": "n0", "secret": "0123456789abcdef0123456789abcdef",
                        "allow_plaintext": true,
                        "nodes": [ {{ "id": "n0", "url": "http://127.0.0.1:9001" }},
                                   {{ "id": "n1", "url": "http://127.0.0.1:9002", "play_url": "http://n1.example:8000" }},
                                   {{ "id": "n2", "url": "http://127.0.0.1:9003", "play_url": "http://n2.example:8000" }},
                                   {{ "id": "n3", "url": "http://127.0.0.1:9004" }} ] }} }}"#,
                dir.join("data").display()
            ),
        )
        .unwrap();
        let store = ConfigStore::open(&path).unwrap();
        let cluster = store.config().cluster.clone().unwrap();
        ClusterService::new(&store, &cluster).unwrap()
    }

    fn table(stream: &str, ranges: &[(u64, u64)]) -> crate::dto::DvrRanges {
        crate::dto::DvrRanges {
            generation: 1,
            streams: vec![crate::dto::DvrStreamRanges {
                stream: stream.to_owned(),
                ranges: ranges.to_vec(),
                sync: crate::dto::DvrNodeSync::default(),
            }],
        }
    }

    /// Makes `id` answer with `state` (`draining`, else up), `load` as its CPU load and the
    /// archive `table`.
    fn answer(svc: &ClusterService, id: &str, draining: bool, cpu: f64, t: crate::dto::DvrRanges) {
        let mut status = NodeStatus {
            protocol: PROTOCOL.to_owned(),
            draining,
            ..NodeStatus::default()
        };
        status.load.cpu_percent = Some((cpu * 100.0) as f32);
        let mut view = svc.inner.view.write().unwrap();
        view.record_ok(id, status, Duration::from_millis(1), 0, Instant::now());
        view.record_dvr(id, t);
    }

    #[tokio::test]
    async fn holders_of_a_range_are_found_from_the_tables_in_order_of_state_and_load() {
        let svc = service("order");
        let now = 2_000_000_000_i64;
        let lag = i64::try_from(dvr_ranges::PUBLISHED_LAG_MS).unwrap();
        let end = u64::try_from(now - lag).unwrap() + 1_000;
        let all = [(0, end)];
        answer(&svc, "n1", false, 0.9, table("cam", &all));
        answer(&svc, "n2", false, 0.2, table("cam", &all));
        // Never recorded the stream: not a holder; this node (n0) is never one either.
        answer(&svc, "n3", false, 0.0, table("other", &all));
        let past = (now - 1_000_000, now - 990_000);
        let ids = |h: Vec<DvrHolder>| h.into_iter().map(|h| h.id).collect::<Vec<_>>();
        assert_eq!(ids(svc.dvr_holders("cam", past, now)), ["n2", "n1"]);
        // The play_url comes from the config, nothing else.
        let holders = svc.dvr_holders("cam", past, now);
        assert_eq!(
            holders[0].play_url.as_deref(),
            Some("http://n2.example:8000")
        );
        // The live edge is looked up below the under-claimed end.
        assert_eq!(
            ids(svc.dvr_holders("cam", (now - 5_000, now), now)),
            ["n2", "n1"]
        );
        // A draining node comes last, a node that stopped answering is left out.
        answer(&svc, "n2", true, 0.0, table("cam", &all));
        assert_eq!(ids(svc.dvr_holders("cam", past, now)), ["n1", "n2"]);
        svc.inner.view.write().unwrap().record_failure(
            "n1",
            view::PollFailure::Unreachable("gone".to_owned()),
            Duration::ZERO,
            Instant::now(),
        );
        assert_eq!(ids(svc.dvr_holders("cam", past, now)), ["n2"]);
        // The ranges of the nodes that answer, for a programme lookup (n1 is down now).
        assert_eq!(
            svc.dvr_remote_ranges("cam", false),
            [(0, i64::try_from(end).unwrap())]
        );
        // A window across a hole of the only holder has no holder.
        answer(
            &svc,
            "n2",
            false,
            0.0,
            table("cam", &[(0, 10_000), (20_000, 30_000)]),
        );
        assert!(svc.dvr_holders("cam", (5_000, 25_000), now).is_empty());
        assert_eq!(ids(svc.dvr_holders("cam", (21_000, 29_000), now)), ["n2"]);
    }

    #[test]
    fn a_resolved_secret_must_be_long_enough() {
        let from_env = Secret::new("${env:CLUSTER_SECRET}");
        for short in ["", "x", "fifteen-bytes!!"] {
            let e = resolve_secret_with("cluster.secret", &from_env, env(short)).unwrap_err();
            assert!(e.contains("at least 16"), "{e}");
            assert!(
                short.is_empty() || !e.contains(short),
                "the value leaks: {e}"
            );
        }
        assert!(resolve_secret_with("cluster.secret", &from_env, env("sixteen-bytes-ok")).is_ok());
        let e = resolve_secret_with("cluster.next_secret", &from_env, |_| None).unwrap_err();
        assert!(e.starts_with("cluster.next_secret"), "{e}");
        // Literal secrets are held to the same rule (validation also refuses them).
        assert!(resolve_secret("cluster.secret", &Secret::new("short")).is_err());
    }
}
