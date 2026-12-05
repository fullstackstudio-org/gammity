//! HTTP API (REST, WebSocket) and embedded web UI for gammity.
//!
//! - [`router`]: the routers (REST under `/api/v1`, the WebSocket, play routes, the SPA).
//! - [`ApiState`]: what the API reads and controls (runtime registry, config store, stats
//!   hub, log buffer) and the command channel to the engine.
//! - [`StatsHub`]: the once-a-second statistics collector (AD-14).
//! - [`ws`]: the WebSocket connection logic.
//! - [`auth`]: login sessions, API tokens, roles and the stream access policy.
//! - [`dto`]: all data types, with JSON schemas for the generated TypeScript types.

pub mod acme;
mod adapters;
pub mod audit;
pub mod auth;
pub mod capture_client;
pub mod cas;
pub mod cluster;
mod conn_limit;
mod convert;
pub mod cors;
pub mod doctor;
pub mod dto;
pub mod dvr;
pub mod dvr_programme_files;
mod dvr_programmes;
mod epg_http;
pub mod geoip;
pub mod history;
pub mod hooks;
mod inline_facade;
pub mod letsencrypt;
pub mod link;
pub mod listener_check;
pub mod listener_guard;
pub mod logs;
pub mod media_library;
pub mod metrics;
pub mod monitoring;
pub mod optimize;
pub mod packet_capture;
pub mod pairing;
pub mod peer;
pub mod plan;
pub mod play;
mod playlist;
mod preview_http;
pub mod provisioning;
mod psi_detail;
pub mod quality;
mod router;
mod routes;
pub mod saved_scans;
pub mod scte35;
pub mod secrets;
pub mod session_stats;
pub mod snapshot;
mod stable_events;
pub mod stats_hub;
mod sys;
pub mod tls;
pub mod tls_material;
pub mod tls_status;
mod ttl_cache;
mod ui;
pub mod ws;

use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use axum::serve::ListenerExt;
use gammity_config::ConfigStore;
use gammity_core::RuntimeRegistry;
use gammity_epg::EpgManager;
use gammity_output::PreviewRegistry;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Maximum time the server waits for open connections after shutdown was requested.
/// Play clients normally end on their own when their stream stops; this caps the wait.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

pub use adapters::AdapterHub;
pub use auth::{AuthState, PolicyDecider, Principal};
pub use axum::Router;
pub use cas::CasHub;
pub use logs::{LogBuffer, LogFilter, LogLayer};
pub use play::{PlayMiss, PlayState};
pub use router::{
    AUTH_IMPLEMENTED, Roles, loopback_only, router, router_with_api, router_with_play,
    router_with_roles,
};
pub use routes::image::data_dir;
pub use routes::update::UpdateApiConfig;
pub use stats_hub::StatsHub;
pub use ws::{CloseReason, WsLimits};

/// A command from the API to the engine, which owns the supervisor.
#[derive(Debug)]
pub enum ControlCommand {
    /// Restart a stream (its task and the wiring of its inputs); nothing is written to the
    /// config.
    RestartStream {
        /// Stream id.
        id: String,
        /// Answer; `Err` carries a message for people.
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Restart the multiplexer task of a multiplex (its bus, outputs and continuity
    /// counters stay); nothing is written to the config.
    RestartMux {
        /// Multiplex id.
        id: String,
        /// Answer; `Err` carries a message for people.
        reply: oneshot::Sender<Result<(), String>>,
    },
}

/// Capacity of the command channel.
const CONTROL_QUEUE: usize = 16;

#[derive(Debug)]
struct ApiInner {
    runtime: RuntimeRegistry,
    config: ConfigStore,
    hub: StatsHub,
    logs: LogBuffer,
    control: mpsc::Sender<ControlCommand>,
    cancel: CancellationToken,
    ws_limits: WsLimits,
    epg: Option<EpgManager>,
    previews: Option<PreviewRegistry>,
    adapters: Option<AdapterHub>,
    cas: Option<CasHub>,
    scte35: scte35::Scte35Hub,
    auth: AuthState,
    metrics: metrics::Metrics,
    session_stats: session_stats::SessionStats,
    audit: audit::AuditLog,
    rtmp: Option<gammity_input::rtmp::RtmpRegistry>,
    dvr: Option<gammity_dvr::DvrHandle>,
    monitoring: monitoring::Board,
    transcode_probe: gammity_transcode::ProbeCache,
    optimize: optimize::cache::Cache,
    cluster: Arc<std::sync::OnceLock<cluster::ClusterService>>,
    link: link::LinkPublisher,
    sources: Option<gammity_core::SourceRegistry>,
    probes: routes::testing::Limits,
    captures: routes::capture::Captures,
    pairing: Arc<pairing::Pairing>,
    /// The samples of the media of the streams, for `media_info.json` and `GET /streams/{id}/media`.
    media: Arc<play::media_sample::MediaCache>,
    /// The jobs that make variants of media library files.
    media_variants: Arc<media_library::variant::Jobs>,
    /// The listener change waiting for confirmation (lock-out protection).
    listener_guard: listener_guard::ListenerGuard,
    /// The built-in ACME client (Let's Encrypt certificates of the listeners).
    letsencrypt: letsencrypt::Manager,
    /// The provisioning sources: last good answers, proposals, the schedule.
    provisioning: Arc<provisioning::run::Registry>,
    /// The hook callers of the running config (`hooks.endpoints`).
    hooks: Arc<hooks::HookSet>,
    /// `input.resolve` over those hooks, for the engine's inputs and the probe route.
    resolver: Arc<hooks::resolve::HookResolver>,
    /// `output.resolve` over those hooks, for the engine's push outputs.
    output_resolver: Arc<hooks::output_resolve::HookOutputResolver>,
    /// The notify deliveries of the hooks (`session_events`, ...).
    notify: Arc<hooks::notify::NotifyRegistry>,
}

/// Everything the API handlers read and control. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct ApiState {
    inner: Arc<ApiInner>,
}

impl ApiState {
    /// Creates the state and the receiving end of the command channel (the engine's side).
    /// `cancel` ends the stats hub and every WebSocket connection.
    #[must_use]
    pub fn new(
        runtime: RuntimeRegistry,
        config: ConfigStore,
        logs: LogBuffer,
        cancel: CancellationToken,
    ) -> (Self, mpsc::Receiver<ControlCommand>) {
        let (control, rx) = mpsc::channel(CONTROL_QUEUE);
        // Log lines of the parts of a stream that is transcoded inline are lines of the
        // stream (AD-75); the internal id stays in `part`.
        logs.set_parent_of({
            let config = config.clone();
            move |id| {
                config
                    .effective_state()
                    .inline
                    .parent_of(id)
                    .map(str::to_owned)
            }
        });
        let hub = StatsHub::new(runtime.clone(), config.clone());
        let auth = AuthState::new(config.clone());
        let session_stats = session_stats::SessionStats::new(config.clone());
        session_stats.set_geoip(hub.geoip().clone());
        let audit = audit::AuditLog::new(config.clone());
        let scte35 = scte35::Scte35Hub::new(runtime.clone());
        let link = link::LinkPublisher::new(config.clone(), runtime.clone());
        let hooks = Arc::new(hooks::HookSet::new(&config.boot_settings().hook_scripts));
        let resolver = Arc::new(hooks::resolve::HookResolver::new(
            config.clone(),
            Arc::clone(&hooks),
        ));
        let output_resolver = Arc::new(hooks::output_resolve::HookOutputResolver::new(
            config.clone(),
            Arc::clone(&hooks),
        ));
        let state = Self {
            inner: Arc::new(ApiInner {
                runtime,
                config,
                hub,
                logs,
                control,
                cancel,
                ws_limits: WsLimits::default(),
                epg: None,
                previews: None,
                adapters: None,
                cas: None,
                scte35,
                auth,
                metrics: metrics::Metrics::default(),
                session_stats,
                audit,
                rtmp: None,
                dvr: None,
                monitoring: monitoring::Board::default(),
                transcode_probe: gammity_transcode::ProbeCache::new(),
                optimize: optimize::cache::Cache::default(),
                cluster: Arc::new(std::sync::OnceLock::new()),
                link,
                sources: None,
                probes: routes::testing::Limits::default(),
                captures: routes::capture::Captures::default(),
                pairing: Arc::new(pairing::Pairing::new()),
                media: Arc::default(),
                media_variants: Arc::default(),
                listener_guard: listener_guard::ListenerGuard::default(),
                letsencrypt: letsencrypt::Manager::default(),
                provisioning: Arc::default(),
                hooks,
                resolver,
                output_resolver,
                notify: Arc::default(),
            }),
        };
        (state, rx)
    }

    /// The same state with other WebSocket limits (tests).
    #[must_use]
    pub fn with_ws_limits(&self, ws_limits: WsLimits) -> Self {
        let inner = &*self.inner;
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits,
                epg: inner.epg.clone(),
                previews: inner.previews.clone(),
                adapters: inner.adapters.clone(),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// The same state with the source registry of the engine, so a capture can tap an input
    /// that is running (`GET /streams/{id}/capture?side=input`).
    #[must_use]
    pub fn with_sources(&self, sources: gammity_core::SourceRegistry) -> Self {
        let inner = &*self.inner;
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: inner.epg.clone(),
                previews: inner.previews.clone(),
                adapters: inner.adapters.clone(),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: Some(sources),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// The source registry of the engine, when the server gave it.
    #[must_use]
    pub fn sources(&self) -> Option<&gammity_core::SourceRegistry> {
        self.inner.sources.as_ref()
    }

    /// The rate limit and concurrency cap shared by the test and probe endpoints.
    #[must_use]
    pub(crate) fn probes(&self) -> &routes::testing::Limits {
        &self.inner.probes
    }

    /// The captures running right now (one per stream).
    #[must_use]
    pub(crate) fn captures(&self) -> &routes::capture::Captures {
        &self.inner.captures
    }

    /// The same state with the EPG routes served from `epg`.
    #[must_use]
    pub fn with_epg(&self, epg: EpgManager) -> Self {
        let inner = &*self.inner;
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: Some(epg),
                previews: inner.previews.clone(),
                adapters: inner.adapters.clone(),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// The same state with the preview routes and the `stream.preview` events served from
    /// `previews`; the stream rows and `GET /system` follow it too.
    #[must_use]
    pub fn with_previews(&self, previews: PreviewRegistry) -> Self {
        let inner = &*self.inner;
        inner.hub.set_previews(previews.clone());
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: inner.epg.clone(),
                previews: Some(previews),
                adapters: inner.adapters.clone(),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// The same state with the adapter routes and topics served from `manager`.
    #[must_use]
    pub fn with_adapters(&self, manager: gammity_dvb::AdapterManager) -> Self {
        let inner = &*self.inner;
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: inner.epg.clone(),
                previews: inner.previews.clone(),
                adapters: Some(AdapterHub::new(manager, inner.config.clone())),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// The same state with `GET /rtmp`, `DELETE /rtmp/publishers/{id}` and the RTMP metrics
    /// served from `registry` (the engine's).
    #[must_use]
    pub fn with_rtmp(&self, registry: gammity_input::rtmp::RtmpRegistry) -> Self {
        let inner = &*self.inner;
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: inner.epg.clone(),
                previews: inner.previews.clone(),
                adapters: inner.adapters.clone(),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: Some(registry),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// Makes this node a cluster member: the `/cluster/v1/` routes, `GET /cluster*` and the
    /// cluster metrics use `service`. Only the first call has an effect.
    pub fn set_cluster(&self, service: cluster::ClusterService) {
        if self.inner.cluster.set(service).is_ok()
            && let Some(service) = self.inner.cluster.get()
        {
            // The cluster on the link (task 15.4): the other nodes are link peers and
            // upstreams of this one.
            self.inner.link.set_cluster(service);
        }
    }

    /// The cluster membership, when the config has a `cluster` section.
    #[must_use]
    pub fn cluster(&self) -> Option<&cluster::ClusterService> {
        self.inner.cluster.get()
    }

    /// The link publisher (`/link/v1/`, AD-72); it offers nothing while `link.peers` is
    /// empty.
    #[must_use]
    pub fn link(&self) -> &link::LinkPublisher {
        &self.inner.link
    }

    /// The same state with `GET /dvr`, `GET` and `DELETE /streams/{id}/dvr`, the DVR block of the
    /// stream rows and status and the DVR metrics served from the archive writer of `handle`
    /// (the engine's).
    #[must_use]
    pub fn with_dvr(&self, handle: gammity_dvr::DvrHandle) -> Self {
        let inner = &*self.inner;
        inner.hub.set_dvr(handle.clone());
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: inner.epg.clone(),
                previews: inner.previews.clone(),
                adapters: inner.adapters.clone(),
                cas: inner.cas.clone(),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: Some(handle),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// The DVR archive writer, when the API serves the DVR routes.
    #[must_use]
    pub fn dvr(&self) -> Option<&gammity_dvr::DvrHandle> {
        self.inner.dvr.as_ref()
    }

    /// The running monitoring exporters, for `GET /monitoring`.
    #[must_use]
    pub fn monitoring(&self) -> &monitoring::Board {
        &self.inner.monitoring
    }

    /// The RTMP registry, when the API serves the RTMP routes.
    #[must_use]
    pub fn rtmp(&self) -> Option<&gammity_input::rtmp::RtmpRegistry> {
        self.inner.rtmp.as_ref()
    }

    /// The same state with `GET /srt` served from the shared SRT port of the engine.
    #[must_use]
    pub fn with_srt_shared(&self, port: gammity_output::SrtSharedPort) -> Self {
        self.inner.hub.set_srt_shared(port);
        self.clone()
    }

    /// The same state with the low-latency figures of the running HLS outputs of `registry`
    /// (the engine's) in the stream status.
    #[must_use]
    pub fn with_hls(&self, registry: gammity_output::HlsRegistry) -> Self {
        self.inner.hub.set_hls(registry);
        self.clone()
    }

    /// The same state with `GET /transcoders`, `GET /transcoders/{id}`,
    /// `POST /transcoders/{id}/restart` and the transcoder metrics served from `manager` (the
    /// engine's).
    #[must_use]
    pub fn with_transcoders(&self, manager: gammity_transcode::TranscoderManager) -> Self {
        self.inner.hub.set_transcoders(manager);
        self.clone()
    }

    /// The same state with the quality monitoring of `registry` (the engine's) in the stream
    /// rows, the stream status, `GET /streams/{id}/quality` and the metrics.
    #[must_use]
    pub fn with_quality(&self, registry: gammity_output::quality::QualityRegistry) -> Self {
        self.inner.hub.set_quality(registry);
        self.clone()
    }

    /// The same state with the softcam routes, the `cas` topic and the `descramble` blocks
    /// served from `registry` (the engine's).
    #[must_use]
    pub fn with_cas(&self, registry: gammity_cas::CasRegistry) -> Self {
        let inner = &*self.inner;
        let cas = CasHub::new(registry, inner.config.clone());
        inner.hub.set_cas(cas.clone());
        Self {
            inner: Arc::new(ApiInner {
                runtime: inner.runtime.clone(),
                config: inner.config.clone(),
                hub: inner.hub.clone(),
                logs: inner.logs.clone(),
                control: inner.control.clone(),
                cancel: inner.cancel.clone(),
                ws_limits: inner.ws_limits,
                epg: inner.epg.clone(),
                previews: inner.previews.clone(),
                adapters: inner.adapters.clone(),
                cas: Some(cas),
                scte35: inner.scte35.clone(),
                auth: inner.auth.clone(),
                metrics: inner.metrics.clone(),
                session_stats: inner.session_stats.clone(),
                audit: inner.audit.clone(),
                rtmp: inner.rtmp.clone(),
                dvr: inner.dvr.clone(),
                monitoring: inner.monitoring.clone(),
                transcode_probe: inner.transcode_probe.clone(),
                optimize: inner.optimize.clone(),
                cluster: Arc::clone(&inner.cluster),
                link: inner.link.clone(),
                sources: inner.sources.clone(),
                probes: inner.probes.clone(),
                captures: inner.captures.clone(),
                pairing: Arc::clone(&inner.pairing),
                media: Arc::clone(&inner.media),
                media_variants: Arc::clone(&inner.media_variants),
                listener_guard: inner.listener_guard.clone(),
                letsencrypt: inner.letsencrypt.clone(),
                provisioning: Arc::clone(&inner.provisioning),
                hooks: Arc::clone(&inner.hooks),
                resolver: Arc::clone(&inner.resolver),
                output_resolver: Arc::clone(&inner.output_resolver),
                notify: Arc::clone(&inner.notify),
            }),
        }
    }

    /// Conditional access (descrambling, softcams), when the server publishes it.
    #[must_use]
    pub fn cas(&self) -> Option<&CasHub> {
        self.inner.cas.as_ref()
    }

    /// The SCTE-35 cue events.
    #[must_use]
    pub fn scte35(&self) -> &scte35::Scte35Hub {
        &self.inner.scte35
    }

    /// The DVB adapters, when the server runs a manager.
    #[must_use]
    pub fn adapters(&self) -> Option<&AdapterHub> {
        self.inner.adapters.as_ref()
    }

    /// The preview outputs, when the server serves previews.
    #[must_use]
    pub fn previews(&self) -> Option<&PreviewRegistry> {
        self.inner.previews.as_ref()
    }

    /// The EPG manager and store, when the server runs one.
    #[must_use]
    pub fn epg(&self) -> Option<&EpgManager> {
        self.inner.epg.as_ref()
    }

    /// The GeoIP service: the country of client addresses, for the session statistics.
    #[must_use]
    pub fn geoip(&self) -> &geoip::GeoIp {
        self.inner.hub.geoip()
    }

    /// Starts the GeoIP task: it reads the database now, downloads one when needed and
    /// renews it every month, until the cancellation token fires. Separate from
    /// [`ApiState::start`] because it uses the internet.
    pub fn start_geoip(&self) -> tokio::task::JoinHandle<()> {
        self.geoip().spawn(self.inner.cancel.clone())
    }

    /// Starts the stats hub task; it ends with the state's cancellation token.
    pub fn start(&self) -> tokio::task::JoinHandle<()> {
        self.inner
            .session_stats
            .start(self.inner.runtime.session_registry());
        self.inner
            .metrics
            .spawn(self.inner.runtime.events(), self.inner.cancel.clone());
        if let Some(adapters) = &self.inner.adapters {
            adapters.spawn(self.inner.cancel.clone());
        }
        if let Some(cas) = &self.inner.cas {
            cas.spawn(self.inner.runtime.events(), self.inner.cancel.clone());
        }
        self.inner.scte35.spawn(self.inner.cancel.clone());
        self.inner.link.spawn(self.inner.cancel.clone());
        self.inner.link.spawn_srt(self.inner.cancel.clone());
        self.inner.link.state().spawn(self.inner.cancel.clone());
        self.inner.link.deriver().spawn(self.inner.cancel.clone());
        self.inner
            .link
            .spawn_tick(self.clone(), self.inner.cancel.clone());
        // Link keys the upstreams rotate are adopted, interrupted rotations finished (18.6).
        link::rotation::spawn(self.clone(), self.inner.cancel.clone());
        // Stream renames of the upstreams are followed in this server's config.
        self.inner
            .link
            .follower()
            .spawn(self.clone(), self.inner.cancel.clone());
        self.inner.audit.start(&self.inner.cancel);
        self.inner.hub.spawn(self.inner.cancel.clone())
    }

    /// The cached capability probe of the transcoders (ffmpeg, encoders, GPUs).
    #[must_use]
    pub fn transcode_probe(&self) -> &gammity_transcode::ProbeCache {
        &self.inner.transcode_probe
    }

    /// The last report of the Optimize page and the baseline of its UDP counters.
    #[must_use]
    pub fn optimize(&self) -> &optimize::cache::Cache {
        &self.inner.optimize
    }

    /// The statistics of finished client sessions (records, events, counters).
    #[must_use]
    pub fn session_stats(&self) -> &session_stats::SessionStats {
        &self.inner.session_stats
    }

    /// The audit log: who changed what.
    #[must_use]
    pub fn audit(&self) -> &audit::AuditLog {
        &self.inner.audit
    }

    /// The listener change that waits for confirmation (lock-out protection).
    #[must_use]
    pub fn listener_guard(&self) -> &listener_guard::ListenerGuard {
        &self.inner.listener_guard
    }

    /// The hook callers (`hooks.endpoints`); they follow the running config.
    #[must_use]
    pub fn hooks(&self) -> &hooks::HookSet {
        &self.inner.hooks
    }

    /// The `input.resolve` resolver over the hooks: install it on the engine's
    /// [`gammity_core::ResolveGate`].
    #[must_use]
    pub fn input_resolver(&self) -> Arc<dyn gammity_core::InputResolver> {
        Arc::clone(&self.inner.resolver) as Arc<dyn gammity_core::InputResolver>
    }

    /// The `output.resolve` resolver over the hooks, for the engine's push outputs.
    #[must_use]
    pub fn output_resolver(&self) -> Arc<hooks::output_resolve::HookOutputResolver> {
        Arc::clone(&self.inner.output_resolver)
    }

    /// The notify deliveries of the hooks (`session_events`, ...).
    #[must_use]
    pub fn hook_notify(&self) -> &Arc<hooks::notify::NotifyRegistry> {
        &self.inner.notify
    }

    /// The caller of hook `id` of the running config.
    #[must_use]
    pub fn hook(&self, id: &str) -> Option<Arc<hooks::HookCaller>> {
        self.inner.hooks.get(&self.inner.config.config(), id)
    }

    /// The built-in ACME client.
    #[must_use]
    pub fn letsencrypt(&self) -> &letsencrypt::Manager {
        &self.inner.letsencrypt
    }

    /// The provisioning sources (`provisioning.sources`): state, proposals, the schedule.
    #[must_use]
    pub fn provisioning(&self) -> &Arc<provisioning::run::Registry> {
        &self.inner.provisioning
    }

    /// The jobs that make variants of media library files.
    pub(crate) fn media_variants(&self) -> &Arc<media_library::variant::Jobs> {
        &self.inner.media_variants
    }

    /// The samples of the media of the streams.
    pub(crate) fn media(&self) -> &play::media_sample::MediaCache {
        &self.inner.media
    }

    /// The join codes and the lockout of the pairing routes (task 18.6).
    #[must_use]
    pub fn pairing(&self) -> &pairing::Pairing {
        &self.inner.pairing
    }

    /// Counters that need memory (for `/metrics`).
    #[must_use]
    pub fn metrics(&self) -> &metrics::Metrics {
        &self.inner.metrics
    }

    /// Login sessions, API tokens and the login rate limit.
    #[must_use]
    pub fn auth(&self) -> &AuthState {
        &self.inner.auth
    }

    /// The runtime registry.
    #[must_use]
    pub fn runtime(&self) -> &RuntimeRegistry {
        &self.inner.runtime
    }

    /// The config store.
    #[must_use]
    pub fn config(&self) -> &ConfigStore {
        &self.inner.config
    }

    /// The stats hub.
    #[must_use]
    pub fn hub(&self) -> &StatsHub {
        &self.inner.hub
    }

    /// The log buffer.
    #[must_use]
    pub fn logs(&self) -> &LogBuffer {
        &self.inner.logs
    }

    /// Cancelled on shutdown.
    #[must_use]
    pub fn cancel(&self) -> &CancellationToken {
        &self.inner.cancel
    }

    /// WebSocket limits of this state.
    #[must_use]
    pub fn ws_limits(&self) -> WsLimits {
        self.inner.ws_limits
    }

    /// Sends a command to the engine; false when the engine is gone.
    pub(crate) async fn command(&self, command: ControlCommand) -> bool {
        self.inner.control.send(command).await.is_ok()
    }

    /// State of the config file as an API object.
    #[must_use]
    pub fn config_status(&self) -> dto::ConfigStatus {
        let revision = self.inner.config.revision().short().to_owned();
        match &*self.inner.config.status() {
            gammity_config::ConfigStatus::Valid => dto::ConfigStatus {
                valid: true,
                revision,
                rejected_revision: None,
                problems: Vec::new(),
            },
            gammity_config::ConfigStatus::Invalid {
                revision: rejected,
                problems,
            } => dto::ConfigStatus {
                valid: false,
                revision,
                rejected_revision: rejected.as_ref().map(|r| r.short().to_owned()),
                problems: problems.iter().map(convert::problem).collect(),
            },
        }
    }
}

/// Serves HTTP on `listener` until `cancel` fires, then shuts down gracefully
/// (open connections get a short grace period).
pub async fn serve(listener: TcpListener, cancel: CancellationToken) -> io::Result<()> {
    serve_router(listener, cancel, router()).await
}

/// Like [`serve`], with a router from [`router_with_play`] or [`router_with_api`].
pub async fn serve_router(
    listener: TcpListener,
    cancel: CancellationToken,
    app: Router,
) -> io::Result<()> {
    serve_router_limited(listener, cancel, app, None).await
}

/// Like [`serve_router`], closing new connections at once while `max_connections` are open
/// (the peer listeners use it).
pub async fn serve_router_limited(
    listener: TcpListener,
    cancel: CancellationToken,
    app: Router,
    max_connections: Option<usize>,
) -> io::Result<()> {
    let shutdown = cancel.clone();
    // The bind address lets the router accept a `Host` naming the listener itself.
    let app = match listener.local_addr() {
        Ok(addr) => app.layer(axum::Extension(router::ListenerAddr(addr))),
        Err(_) => app,
    };
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    let server = axum::serve(
        conn_limit::Limited::new(
            listener.tap_io(tune_connection),
            conn_limit::Cap::new(max_connections),
        )
        .tap_io(|_| {}),
        service,
    )
    .with_graceful_shutdown(async move {
        shutdown.cancelled().await;
    });
    drain(server, &cancel).await
}

/// Runs `server` until it ends, or until [`SHUTDOWN_GRACE`] after `cancel` fired.
async fn drain(
    server: impl std::future::IntoFuture<Output = io::Result<()>>,
    cancel: &CancellationToken,
) -> io::Result<()> {
    tokio::select! {
        res = server.into_future() => res,
        () = async {
            cancel.cancelled().await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!("HTTP server did not drain in time, forcing shutdown");
            Ok(())
        }
    }
}

/// Tunes every accepted connection for long-lived media streams.
///
/// `TCP_NODELAY` keeps small chunks from waiting for more data. `TCP_USER_TIMEOUT` makes the
/// kernel reset a connection whose data stays unacknowledged (also when the peer advertises a
/// zero window), so a client that stopped reading and was dropped by the session logic does
/// not keep its socket and queue for the TCP retransmission timeout of many minutes.
fn tune_connection(stream: &mut tokio::net::TcpStream) {
    if let Err(e) = stream.set_nodelay(true) {
        tracing::debug!("cannot set TCP_NODELAY: {e}");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Err(e) = socket2::SockRef::from(&*stream).set_tcp_user_timeout(Some(TCP_USER_TIMEOUT)) {
        tracing::debug!("cannot set TCP_USER_TIMEOUT: {e}");
    }
}

/// How long sent data may stay unacknowledged before the kernel drops the connection.
#[cfg(any(target_os = "linux", target_os = "android"))]
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(10);
