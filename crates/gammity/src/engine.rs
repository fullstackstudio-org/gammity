//! [`Engine`]: applies configs to the running streams.
//!
//! The engine owns the supervisor, the source/session/play registries and the
//! [`RuntimeRegistry`] the API reads. [`Engine::apply`] diffs the config it applied last
//! against a new one (the pure [`gammity_config::diff`]), turns every stream change into an
//! [`ApplyPlan`] and hands them to the supervisor, removals first. Because it always diffs
//! against what it really applied, it does not matter how many config events it missed.
//!
//! The analyzer handles of a stream (outgoing TS, raw TS per input) and its failover handle
//! survive restarts of the stream as long as the input stays the same, so counters do not
//! reset on a reload and a manual input selection stays. The inputs themselves are analyzed by
//! the stream task (its input monitors), which also decides which inputs run. Failover
//! settings (`settings.failover`, `streams[].backup`) reach running streams without a
//! restart.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{Settings, Stream};
use gammity_config::{Config, ConfigDiff, StreamChange};
use gammity_core::mux::{MuxManager, MuxManagerConfig};
use gammity_core::{
    ApplyPlan, LiveEit, PsiVersionStore, RegistryConfig, RuntimeRegistry, SessionRegistry,
    SourceRegistry, StreamId, StreamRuntime, StreamSettings, Supervisor, SupervisorConfig,
    SupervisorView, TaskTracker, Wake,
};
use gammity_output::PlayRegistry;
use gammity_output::quality::QualityRegistry;
use tokio_util::sync::CancellationToken;

use crate::dvb::Dvb;
use crate::wiring::{self, StreamAnalyzers, WiringCtx};

/// How often a missing `ffmpeg` is looked for again.
const FFMPEG_RECHECK: Duration = Duration::from_secs(60);
/// Session close reason when the server shuts down.
const REASON_SHUTDOWN: &str = gammity_core::session::REASON_SHUTDOWN;
/// Session close reason when a stream is removed from the config.
const REASON_STREAM_REMOVED: &str = "stream removed from the config";
/// Session close reason when a multiplex is removed from the config.
const REASON_MUX_REMOVED: &str = "multiplex removed from the config";

/// Runtime state the engine keeps per stream besides the supervisor slot.
#[derive(Debug)]
struct StreamExtras {
    analyzers: StreamAnalyzers,
}

/// Applies configs; see the module docs.
#[derive(Debug)]
pub struct Engine {
    supervisor: Supervisor,
    muxes: MuxManager,
    registry: SourceRegistry,
    sessions: SessionRegistry,
    play: PlayRegistry,
    /// Picture and audio quality monitors (`streams[].quality`, `settings.quality`).
    quality: QualityRegistry,
    versions: PsiVersionStore,
    runtime: RuntimeRegistry,
    dvb: Dvb,
    boot: Settings,
    applied: Arc<Config>,
    extras: HashMap<StreamId, StreamExtras>,
    /// The softcam service, started when a config first has `softcam[]` entries.
    cam: Option<gammity_cas::CamService>,
    /// The Simulcrypt service, started when a config first has `cas[]` entries.
    simulcrypt: Option<gammity_cas::scramble::SimulcryptService>,
    /// Descrambling handles and the softcam service, for the API.
    cas: gammity_cas::CasRegistry,
    /// DVB-CI: the CA hooks of the adapters and the programs of the `ci` inputs.
    ci: gammity_cas::ci::CiService,
    /// Counters of the scrambled services per multiplex, kept over config applies.
    mux_ca: HashMap<String, crate::mux::MuxCaStats>,
    /// The RTMP server and the publish names of the RTMP listener inputs.
    rtmp: crate::rtmp::RtmpService,
    /// The RTSP playback server; the `rtsp` outputs register their path names on it.
    rtsp: crate::rtsp::RtspService,
    /// The WebRTC server; the `webrtc` outputs register their WHEP endpoints on it.
    webrtc: crate::webrtc::WebRtcService,
    /// The DVR manager and its archives (AD-16, AD-18).
    dvr: crate::dvr::DvrService,
    /// The transcoders (AD-35) and the view they have of the streams.
    transcoders: gammity_transcode::TranscoderManager,
    transcode_sources: Arc<crate::transcode::EngineSources>,
    /// The config file, for the data directory of the transcoder sockets.
    config_path: Option<std::path::PathBuf>,
    /// The subscriber side of the gammity link (`gammity` inputs pull through it).
    link: Option<gammity_api::link::state::LinkState>,
    /// The send gates of the cluster (task 15.7): the push outputs of placed streams send
    /// through them. `None` outside a cluster.
    gates: Option<Arc<gammity_core::gate::Gates>>,
    /// The active gate of a hot-standby pair (task 15.12): the outputs that send only on the
    /// active node (`outputs[].standby`) send through it, and the Simulcrypt channels
    /// connect only while it is active. `None` without `cluster.standby`.
    standby: Option<(
        Arc<gammity_core::gate::Gates>,
        tokio::sync::watch::Receiver<bool>,
    )>,
    /// The Simulcrypt-scrambled streams a passive node of the pair does not serve.
    standby_hold: gammity_core::gate::StandbyHold,
    cancel: CancellationToken,
    wake_rx: Option<tokio::sync::mpsc::Receiver<Wake>>,
    /// The members of the ABR ladders of running on-demand streams, held watched while their
    /// ladder runs (the viewers of a ladder are sessions of its master only, AD-36).
    ladder_holds: HashMap<StreamId, Vec<gammity_core::DemandHold>>,
    /// Whether the loop that looks for a missing `ffmpeg` again was started.
    ffmpeg_watch: bool,
    /// The aligned streams, for the cluster's alignment (see [`crate::align`]).
    align: Arc<crate::align::AlignRegistry>,
    /// The memory all alignment buffers of the node share (`settings.align.memory_mb`).
    align_budget: gammity_core::align::AlignBudget,
    /// Where inputs with `resolve` ask for their address (`input.resolve`); without a
    /// resolver they open their configured address.
    resolve: gammity_core::ResolveGate,
    /// Where push outputs with `resolve` ask for their destination (`output.resolve`);
    /// without a resolver they push to their configured destination.
    output_resolve: gammity_core::OutputResolveGate,
}

impl Engine {
    /// Creates an engine with nothing running. `boot` are the settings the process started
    /// with (bus sizes are taken from them for the whole life of the process).
    pub fn new(boot: &Settings, tracker: TaskTracker) -> Self {
        Self::with_backend(boot, tracker, gammity_dvb::system_backend())
    }

    /// Like [`Engine::new`], with the tuner backend the DVB adapters run on (the process
    /// takes it from `GAMMITY_DVB_BACKEND`, see [`crate::dvb::backend_from_env`]).
    pub fn with_backend(
        boot: &Settings,
        tracker: TaskTracker,
        backend: Arc<dyn gammity_dvb::TunerBackend>,
    ) -> Self {
        let registry = SourceRegistry::with_config(
            tracker,
            RegistryConfig {
                bus_capacity: usize::try_from(boot.source_bus_chunks)
                    .unwrap_or(usize::MAX)
                    .max(16),
                ..RegistryConfig::default()
            },
        );
        let supervisor = Supervisor::new(registry.clone(), SupervisorConfig::default());
        let ci = gammity_cas::ci::CiService::new();
        let mux_buses = crate::dvb::MuxBuses(supervisor.view().mux_directory().clone());
        let versions = PsiVersionStore::new();
        let muxes = MuxManager::new(
            supervisor.view(),
            registry.tracker().clone(),
            versions.clone(),
            MuxManagerConfig::default(),
        );
        let sessions = SessionRegistry::new();
        let runtime = RuntimeRegistry::new(supervisor.view(), sessions.clone());
        // The RTMP registry holds the publish names of the listener inputs and the play
        // names of the listener outputs.
        let rtmp_registry = gammity_input::rtmp::RtmpRegistry::new(runtime.events().clone());
        let play = PlayRegistry::new(sessions.clone()).with_rtmp(rtmp_registry.plays().clone());
        // Every admitted play client of an on-demand stream starts it (see `OnDemand`).
        sessions
            .access()
            .set_demand_hook(Arc::new(runtime.on_demand().clone()));
        let wake_rx = runtime.on_demand().take_wake_receiver();
        let transcode_sources = crate::transcode::EngineSources::new(runtime.clone());
        let transcoders = {
            let mut opts = gammity_transcode::ManagerOptions::new(
                Arc::clone(&transcode_sources) as Arc<dyn gammity_transcode::SourceLookup>,
                registry.tracker().clone(),
            );
            opts.events = Some(runtime.events().clone());
            opts.picture_fetcher = Arc::new(crate::transcode::HttpPictures);
            match crate::transcode::fake_backend_from_env() {
                Ok(Some(fake)) => {
                    opts.launcher = Arc::new(fake.launcher());
                    opts.capabilities = Some(Arc::new(fake.capabilities()));
                    opts.fallback_runner = Arc::new(fake.fallback_runner());
                    opts.gpu_poll = None;
                }
                Ok(None) => {}
                Err(e) => tracing::error!("{e}; using the real ffmpeg"),
            }
            gammity_transcode::TranscoderManager::new(opts)
        };
        let rtmp = crate::rtmp::RtmpService::new(rtmp_registry, sessions.access().clone());
        let rtsp = crate::rtsp::RtspService::new(play.rtsp().clone(), sessions.access().clone());
        let webrtc = crate::webrtc::WebRtcService::new(play.webrtc().clone());
        Self {
            supervisor,
            muxes,
            registry,
            sessions,
            play,
            quality: QualityRegistry::new(),
            versions,
            runtime,
            dvb: Dvb::with_options(
                backend,
                gammity_dvb::ManagerOptions {
                    ca_hooks: Arc::new(ci.clone()),
                    mux_feeds: Some(Arc::new(mux_buses)),
                    ..gammity_dvb::ManagerOptions::default()
                },
            ),
            ci,
            boot: boot.clone(),
            applied: Arc::new(empty_config()),
            extras: HashMap::new(),
            align: crate::align::AlignRegistry::new(),
            align_budget: gammity_core::align::AlignBudget::from_mb(
                gammity_config::model::AlignDefaults::default().memory_mb,
            ),
            cam: None,
            simulcrypt: None,
            cas: gammity_cas::CasRegistry::new(),
            mux_ca: HashMap::new(),
            rtmp,
            rtsp,
            webrtc,
            dvr: crate::dvr::DvrService::new(),
            transcoders,
            transcode_sources,
            config_path: None,
            link: None,
            gates: None,
            standby: None,
            standby_hold: gammity_core::gate::StandbyHold::none(),
            cancel: CancellationToken::new(),
            wake_rx,
            ladder_holds: HashMap::new(),
            ffmpeg_watch: false,
            resolve: gammity_core::ResolveGate::default(),
            output_resolve: gammity_core::OutputResolveGate::default(),
        }
    }

    /// Starts (once) the loop that looks for `ffmpeg` again every [`FFMPEG_RECHECK`] while the
    /// previews or a transcoder miss it: installing ffmpeg needs no restart. The paths of the
    /// settings are those of the last config apply, so a changed `ffmpeg_path` is followed.
    fn watch_for_ffmpeg(&mut self) {
        if std::mem::replace(&mut self.ffmpeg_watch, true) {
            return;
        }
        let previews = self.play.previews().runtime().clone();
        let transcoders = self.transcoders.clone();
        let cancel = self.cancel.clone();
        let tracker = self.registry.tracker().clone();
        let token = cancel.clone();
        tracker.spawn(async move {
            previews.redetect_while_missing(FFMPEG_RECHECK, token).await;
        });
        tracker.spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(FFMPEG_RECHECK) => {}
                }
                transcoders.redetect_ffmpeg();
            }
        });
    }

    /// The channel on which play clients ask for on-demand streams to start; the caller
    /// answers with [`Engine::wake`]. Only the first call returns it.
    pub fn take_wake_receiver(&mut self) -> Option<tokio::sync::mpsc::Receiver<Wake>> {
        self.wake_rx.take()
    }

    /// Starts the stream task of an on-demand stream that a client asked for.
    pub fn wake(&mut self, wake: &Wake) {
        let Wake(id) = wake;
        if self.supervisor.start_stream(id) {
            tracing::info!(stream = %id, "on-demand stream started: a client asked for it");
        }
        self.runtime.on_demand().set_running(id, true);
        self.hold_ladder(id);
    }

    /// Wakes the on-demand members of the ABR ladders of `id` (the `variants` of its HLS and
    /// DASH outputs, also the renditions of a stream transcoded inline) and keeps them watched
    /// while `id` runs: a player of the ladder only ever is a session of its master.
    fn hold_ladder(&mut self, id: &StreamId) {
        if self.ladder_holds.contains_key(id) {
            return;
        }
        let Some(stream) = self.applied.stream(id.as_str()) else {
            return;
        };
        let on_demand = self.runtime.on_demand().clone();
        let mut members: Vec<StreamId> = Vec::new();
        for o in &stream.outputs {
            let variants = match o {
                gammity_config::model::Output::Hls(h) if h.enabled => &h.variants,
                gammity_config::model::Output::Dash(d) if d.enabled => &d.variants,
                _ => continue,
            };
            for v in variants {
                let member = StreamId::new(v);
                if member != *id && on_demand.is_on_demand(&member) && !members.contains(&member) {
                    members.push(member);
                }
            }
        }
        if members.is_empty() {
            return;
        }
        let holds = members
            .into_iter()
            .map(|member| {
                let hold = on_demand.hold(&member);
                let od = on_demand.clone();
                // `ensure` returns at once for a running member and starts an idle one.
                tokio::spawn(async move {
                    od.ensure(&member).await;
                });
                hold
            })
            .collect();
        self.ladder_holds.insert(id.clone(), holds);
    }

    /// Stops the on-demand streams that had no viewer for their idle timeout. Call about
    /// once per second.
    pub async fn on_demand_tick(&mut self) {
        for id in self.runtime.on_demand().sweep() {
            // The members of its ladder are no longer held: they stop after their own timeout.
            self.ladder_holds.remove(&id);
            if self.supervisor.stop_stream(&id).await {
                tracing::info!(stream = %id, "on-demand stream stopped: no viewers");
                // Its alignment buffer would be stale by the next viewer.
                if let Some(align) = self.align(&id) {
                    align.discard_buffer();
                }
                // The stopped task cannot publish that its inputs stopped.
                if let Some(extras) = self.extras.get(&id) {
                    extras.analyzers.backup.reset_status();
                }
            }
        }
    }

    /// Lock-free view on the running streams.
    pub fn view(&self) -> SupervisorView {
        self.supervisor.view()
    }

    /// Per stream runtime records (inputs, analyzers, problems) for the API.
    pub fn runtime(&self) -> &RuntimeRegistry {
        &self.runtime
    }

    /// The DVB adapter manager (for the API). Call inside the tokio runtime.
    pub fn adapters(&self) -> &gammity_dvb::AdapterManager {
        self.dvb.manager()
    }

    /// Client sessions.
    pub fn sessions(&self) -> &SessionRegistry {
        &self.sessions
    }

    /// Paths of the HTTP-TS outputs.
    pub fn play(&self) -> &PlayRegistry {
        &self.play
    }

    /// The publish names and publishers of the RTMP listener inputs.
    pub fn rtmp(&self) -> &gammity_input::rtmp::RtmpRegistry {
        self.rtmp.registry()
    }

    /// The DVR manager (once it is ready), for the API.
    pub fn dvr(&self) -> &gammity_dvr::DvrHandle {
        self.dvr.handle()
    }

    /// The config file that relative paths in `settings` (`settings.dvr.dir`) are resolved
    /// against. Call before the first [`Engine::apply`].
    pub fn set_config_path(&mut self, path: &std::path::Path) {
        self.dvr.set_config_path(path);
        self.config_path = Some(path.to_path_buf());
    }

    /// The subscriber side of the gammity link, which `gammity` inputs pull through. Call
    /// before the first [`Engine::apply`].
    pub fn set_link(&mut self, link: gammity_api::link::state::LinkState) {
        self.link = Some(link);
    }

    /// Sets the cluster's send gates (task 15.7): the push outputs of placed streams send
    /// through them.
    pub fn set_gates(&mut self, gates: Arc<gammity_core::gate::Gates>) {
        self.gates = Some(gates);
    }

    /// Sets the active gate of a hot-standby pair (task 15.12): the outputs that send only
    /// on the active node send through `gates`, the Simulcrypt channels connect only while
    /// `active` is `true`. Call it before the first [`Engine::apply`].
    pub fn set_standby(
        &mut self,
        gates: Arc<gammity_core::gate::Gates>,
        active: tokio::sync::watch::Receiver<bool>,
        hold: gammity_core::gate::StandbyHold,
    ) {
        self.standby = Some((gates, active));
        self.standby_hold = hold;
    }

    /// The active gate of the hot-standby pair, if any.
    fn standby_gates(&self) -> Option<&gammity_core::gate::Gates> {
        self.standby.as_ref().map(|(g, _)| g.as_ref())
    }

    /// The transcoders (for the API and the `transcode` inputs).
    pub fn transcoders(&self) -> &gammity_transcode::TranscoderManager {
        &self.transcoders
    }

    /// The quality monitors.
    pub fn quality(&self) -> &QualityRegistry {
        &self.quality
    }

    /// The source registry.
    pub fn sources(&self) -> &SourceRegistry {
        &self.registry
    }

    /// The gate inputs with `resolve` ask; the process installs the hook resolver on it.
    pub fn resolve_gate(&self) -> &gammity_core::ResolveGate {
        &self.resolve
    }

    /// The gate push outputs with `resolve` ask; the process installs the hook resolver on
    /// it.
    pub fn output_resolve_gate(&self) -> &gammity_core::OutputResolveGate {
        &self.output_resolve
    }

    /// The live EIT handle of a running stream (the EIT generator writes into it). A stream
    /// that is added again gets a new handle.
    pub fn live_eit(&self, id: &StreamId) -> Option<LiveEit> {
        self.extras.get(id).map(|e| e.analyzers.eit.clone())
    }

    /// The softcam service, if the config has (or had) softcams.
    pub fn cam(&self) -> Option<&gammity_cas::CamService> {
        self.cam.as_ref()
    }

    /// Descrambling handles of the running streams and the softcam service (for the API).
    pub fn cas(&self) -> &gammity_cas::CasRegistry {
        &self.cas
    }

    /// Starts the softcam service for the first softcams, or hands it a changed `softcam[]`
    /// (only the changed connections reconnect; streams keep running).
    fn apply_cam(&mut self, config: &Config) {
        match &self.cam {
            None if !config.softcam.is_empty() => {
                let cam = gammity_cas::CamService::start(
                    &config.softcam,
                    gammity_cas::CamOptions {
                        events: Some(self.runtime.events().clone()),
                        ..gammity_cas::CamOptions::default()
                    },
                );
                self.cas.set_service(Some(cam.clone()));
                self.cam = Some(cam);
            }
            Some(cam) if config.softcam != self.applied.softcam => cam.apply(&config.softcam),
            _ => {}
        }
    }

    /// Starts the Simulcrypt service for the first CA systems, or hands it a changed `cas[]`
    /// (only the changed ECMG channels and EMMG listeners are set up again; streams keep
    /// running and extend their crypto period meanwhile).
    async fn apply_simulcrypt(&mut self, config: &Config) {
        match &self.simulcrypt {
            None if !config.cas.is_empty() => {
                let service = gammity_cas::scramble::SimulcryptService::new();
                if let Some((_, active)) = &self.standby {
                    // A passive node of a standby pair keeps its ECMG channels closed.
                    service.set_active(active.clone());
                }
                service.apply(&config.cas).await;
                self.cas.set_simulcrypt(Some(service.clone()));
                self.simulcrypt = Some(service);
            }
            Some(service) if config.cas != self.applied.cas => service.apply(&config.cas).await,
            _ => {}
        }
    }

    /// Hands the CI service the programs of the enabled `ci` inputs (with a `pnr`) per
    /// adapter, with the descrambling counters the API shows for them.
    fn apply_ci(&self, config: &Config) {
        use gammity_config::model::{Descramble, Input};
        let mut programs: HashMap<String, Vec<gammity_cas::ci::CiProgramSpec>> = HashMap::new();
        for stream in config.streams.iter().filter(|s| s.enabled) {
            let Some(handles) = self.cas.stream(&stream.id) else {
                continue;
            };
            for input in stream.inputs.iter().filter(|i| i.enabled()) {
                let Input::Dvb(dvb) = input else { continue };
                let (Some(pnr), Some(Descramble::Ci(_))) =
                    (dvb.pnr, config.input_descramble(input))
                else {
                    continue;
                };
                if let Some(h) = handles.iter().find(|h| h.input == input.id()) {
                    programs.entry(dvb.adapter.clone()).or_default().push(
                        gammity_cas::ci::CiProgramSpec {
                            pnr,
                            stats: Arc::clone(&h.stats),
                        },
                    );
                }
            }
        }
        self.ci.set_programs(programs);
    }

    /// The Simulcrypt service, if the config has (or had) CA systems.
    pub fn simulcrypt(&self) -> Option<&gammity_cas::scramble::SimulcryptService> {
        self.simulcrypt.as_ref()
    }

    /// The aligned streams of this node, for the cluster (kept up to date by every apply).
    #[must_use]
    pub fn align_streams(&self) -> Arc<crate::align::AlignRegistry> {
        Arc::clone(&self.align)
    }

    /// The alignment handle of an aligned stream (`None`: not aligned or not running).
    #[must_use]
    pub fn align(&self, id: &StreamId) -> Option<gammity_core::align::AlignHandle> {
        self.extras.get(id)?.analyzers.align.clone()
    }

    /// Hands the cluster the aligned streams of `config` that have a handle.
    fn sync_align_registry(&self, config: &Config) {
        self.align
            .set(config.streams.iter().filter(|s| s.enabled).filter_map(|s| {
                let align = gammity_config::model::effective_align(s, &config.settings)?;
                let handle = self
                    .extras
                    .get(&StreamId::new(&s.id))?
                    .analyzers
                    .align
                    .clone()?;
                Some((s.id.clone(), align, handle))
            }));
    }

    /// The config applied last.
    pub fn applied(&self) -> &Arc<Config> {
        &self.applied
    }

    /// Brings the running streams in line with `config` and returns what changed.
    pub async fn apply(&mut self, config: Arc<Config>) -> ConfigDiff {
        let mut diff = gammity_config::diff(&self.applied, &config);
        // The memory budget of the alignment buffers applies at once, to every stream.
        self.align_budget
            .set_cap(gammity_core::align::AlignBudget::mb_to_bytes(
                config.settings.align.memory_mb,
            ));
        // Metadata only: open sessions are relabelled at once, nothing restarts.
        crate::wiring::configure_known_clients(&self.sessions, &config);
        // A stream that becomes placed (or stops being placed) keeps running, but its push
        // outputs change their gate (task 15.7): they are reconciled.
        for d in &mut diff.streams {
            if matches!(d.change, StreamChange::Unchanged | StreamChange::UpdateMeta)
                && let (Some(old), Some(new)) = (self.applied.stream(&d.id), config.stream(&d.id))
                && gammity_config::effective::is_placed(&self.applied, old)
                    != gammity_config::effective::is_placed(&config, new)
            {
                d.change = StreamChange::ReconcileOutputs;
            }
        }
        // The hidden parts of a stream transcoded inline go by its name (AD-75): a new name of
        // the stream reaches their SDT live, like its own.
        let renamed: std::collections::HashSet<String> = diff
            .streams
            .iter()
            .filter(|d| d.change == StreamChange::UpdateMeta)
            .map(|d| d.id.clone())
            .collect();
        for d in &mut diff.streams {
            if d.change == StreamChange::Unchanged
                && gammity_config::inline::split_part(&d.id)
                    .is_some_and(|(parent, _)| renamed.contains(parent))
            {
                d.change = StreamChange::UpdateMeta;
            }
        }
        // Adapters that appear or change first: a stream finds its adapter running.
        self.dvb.apply_before_streams(&diff, &config).await;
        self.apply_cam(&config);
        self.apply_simulcrypt(&config).await;
        // A passive node of a standby pair refuses pulls of Simulcrypt-scrambled streams.
        self.standby_hold.set_streams(held_streams(&config));
        // The DVR manager builds (and recovers the archives) in the background; recorders
        // pick it up when it is ready.
        self.dvr.apply(&config);
        // `rtmp` restarts only the RTMP server; listener inputs wait for their publishers.
        self.rtmp.apply(&config.rtmp).await;
        // `rtsp` restarts only the RTSP server; the `rtsp` outputs keep their registration.
        self.rtsp.apply(&config.rtsp).await;
        // `webrtc` restarts only the WebRTC server; it runs while a stream has a `webrtc`
        // output.
        self.webrtc.apply(&config).await;
        // The shared SRT port binds again only when its port or interface changes; its outputs
        // register while they run, so other outputs never disturb its callers.
        self.play
            .srt_shared()
            .apply(&config.srt, config.shared_srt_in_use());
        // Transcoders before the streams: a `transcode` input finds its rendition bus. A
        // changed transcoder restarts only its worker; the rendition streams keep running.
        self.transcode_sources.apply(&config);
        let config_path = self
            .config_path
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("gammity.json"));
        self.transcoders
            .apply(&config, &gammity_config::data_dir(&config, &config_path));
        // `settings.ffmpeg_path` and `settings.preview_concurrency` apply live; the preview
        // outputs follow the runtime (available or unavailable) without a restart.
        self.play.previews().runtime().configure(
            config.settings.ffmpeg_path.as_deref(),
            config.settings.preview_concurrency,
        );
        self.watch_for_ffmpeg();
        // Batching window of UDP outputs: read on every batch, so live.
        gammity_core::tuning::set_udp_flush_ms(config.settings.udp_flush_ms);
        // Read window of UDP inputs and fan-out window of HTTP-TS outputs: read on every
        // window, so live.
        gammity_core::tuning::set_udp_read_ms(config.settings.udp_read_ms);
        gammity_core::tuning::set_http_flush_ms(config.settings.http_flush_ms);
        // `settings.net`: read when a socket is opened, so it applies to new sockets.
        let net = &config.settings.net;
        if net.txtime && !gammity_core::tuning::net_txtime() {
            gammity_output::warn_without_kernel_pacing();
        }
        gammity_core::tuning::set_net_txtime(net.txtime);
        gammity_core::tuning::set_net_busy_poll_us(net.busy_poll_us);
        let settings = wiring::stream_settings(&self.boot, &config.settings);
        let mut plans = Vec::new();
        let mut removed = Vec::new();
        let mut built = Vec::new();
        let mut rebuilt = std::collections::HashSet::new();
        for change in diff.changed_streams() {
            let id = StreamId::new(&change.id);
            if change.change == StreamChange::Remove {
                plans.push(ApplyPlan::Remove(id.clone()));
                removed.push(id);
                continue;
            }
            let Some(stream) = config.stream(&change.id) else {
                continue;
            };
            let mut what = change.change;
            if what == StreamChange::ReconcileInputs
                && let Some(on_air) = self.on_air_input(&id)
                && gammity_config::diff::input_changes(&self.applied, &config, &change.id)
                    .touches(&on_air)
            {
                // The input on air itself changes or goes: that needs a new stream task.
                tracing::info!(stream = %id, input = %on_air, "the input on air changed: restarting the stream");
                what = StreamChange::Restart;
            }
            let (plan, runtime) = self.prepare(stream, &id, settings, &config, what);
            plans.push(plan);
            rebuilt.insert(id);
            built.push(runtime);
        }
        tracing::debug!(plans = plans.len(), "applying config");
        let on_demand: Vec<(StreamId, Duration)> = config
            .streams
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| {
                s.on_demand.as_ref().map(|od| {
                    (
                        StreamId::new(&s.id),
                        Duration::from_secs(u64::from(od.idle_timeout_s)),
                    )
                })
            })
            .collect();
        self.supervisor
            .set_on_demand(on_demand.iter().map(|(id, _)| id.clone()).collect());
        self.supervisor.apply_all(plans).await;
        // Quality monitors follow the config live: a changed `quality` restarts only the
        // monitor; a scrambled stream cannot be decoded.
        let wanted = config
            .streams
            .iter()
            .filter(|s| s.enabled && s.scramble.is_none())
            .filter_map(|s| {
                s.quality
                    .resolve(&config.settings.quality)
                    .map(|q| (StreamId::new(&s.id), q))
            })
            .collect();
        self.quality.apply(
            config.settings.ffmpeg_path.as_deref(),
            wanted,
            &self.supervisor.view(),
            self.runtime.events(),
        );
        // Adapters that went away last: the streams that read them are gone or changed.
        self.dvb.apply_after_streams(&diff).await;
        self.runtime.on_demand().configure(
            on_demand
                .iter()
                .map(|(id, idle)| (id.clone(), *idle, self.supervisor.is_started(id))),
        );

        for id in removed {
            self.extras.remove(&id);
            let closed = self.sessions.close_stream(&id, REASON_STREAM_REMOVED);
            if closed > 0 {
                tracing::info!(stream = %id, sessions = closed, "closed sessions of removed stream");
            }
            self.runtime.remove(&id);
        }
        for runtime in built {
            self.runtime.insert(runtime);
        }
        self.alias_inline_cues(&config);
        // `settings.failover` applies live: streams that were not rebuilt get the new policy.
        for stream in config.streams.iter().filter(|s| s.enabled) {
            let id = StreamId::new(&stream.id);
            if rebuilt.contains(&id) {
                continue;
            }
            if let Some(extras) = self.extras.get(&id) {
                extras.analyzers.backup.set_policy(wiring::backup_policy(
                    stream,
                    &config.settings.failover,
                    &config.adapters,
                    config.descramble.as_ref(),
                ));
                // `settings.align` and the cluster section apply live too: the window and
                // whether there is anything to align with.
                if let (Some(handle), Some(align)) = (
                    &extras.analyzers.align,
                    wiring::stream_align_config(
                        stream,
                        &config.settings,
                        config.cluster.as_ref(),
                        Some(&self.align_budget),
                    ),
                ) {
                    handle.set_config(align);
                }
            }
        }
        self.apply_muxes(&config).await;
        for (stream, _) in self.cas.all() {
            if !self.extras.contains_key(&StreamId::new(&stream)) {
                self.cas.remove_stream(&stream);
            }
        }
        for stream in self.cas.scrambled_streams() {
            if !self.extras.contains_key(&StreamId::new(&stream)) {
                self.cas.remove_stream(&stream);
            }
        }
        self.apply_ci(&config);
        self.sync_align_registry(&config);
        self.applied = config;
        // The ladders of the running on-demand streams follow the config.
        let held: Vec<StreamId> = self.ladder_holds.keys().cloned().collect();
        self.ladder_holds.clear();
        for id in held {
            if self.supervisor.is_started(&id) {
                self.hold_ladder(&id);
            }
        }
        diff
    }

    /// The manual cue insertion (`POST /streams/{id}/scte35`) of a stream transcoded inline
    /// (AD-75) is that of its source part: `processing.scte35` is lowered there, so a cue goes
    /// in in front of the transcoder and comes out of every rendition. The runtime record of
    /// the stream gets the injector of its source part after every apply (either may have been
    /// rebuilt).
    fn alias_inline_cues(&self, config: &Config) {
        use gammity_config::inline::{SOURCE, part_id, split_part};
        for part in config.streams.iter().filter_map(|s| split_part(&s.id)) {
            let (parent, name) = part;
            if name != SOURCE {
                continue;
            }
            let parent_id = StreamId::new(parent);
            let (Some(primary), Some(source)) = (
                self.runtime.get(&parent_id),
                self.runtime.get(&StreamId::new(part_id(parent, SOURCE))),
            ) else {
                continue;
            };
            let mut record = StreamRuntime::clone(&primary);
            record.scte35.clone_from(&source.scte35);
            self.runtime.insert(record);
        }
    }

    /// Brings the running multiplexes in line with `config` (after the streams, so every
    /// service finds the current bus of its stream; MUX-AD-11).
    async fn apply_muxes(&mut self, config: &Config) {
        let mut wanted = Vec::new();
        for m in config.multiplexes.iter().filter(|m| m.enabled) {
            // The push outputs of a multiplex placed by the cluster send through the gate of
            // its job.
            let cluster = self
                .gates
                .as_deref()
                .filter(|_| gammity_config::effective::is_mux_placed(config, m));
            let mut run =
                crate::mux::build_mux(m, config, &self.play, self.standby_gates(), cluster, |id| {
                    self.live_eit(id)
                });
            let stats = self.mux_ca.entry(m.id.clone()).or_default();
            let shown = crate::mux::apply_scrambling(&mut run, m, self.simulcrypt.as_ref(), stats);
            self.cas.set_mux_scramble(&m.id, shown);
            for w in &run.warnings {
                tracing::warn!(mux = %m.id, "{w}");
            }
            for p in &run.output_problems {
                tracing::error!(mux = %m.id, output = %p.id, "output not started: {}", p.reason);
            }
            wanted.push(run);
        }
        self.mux_ca
            .retain(|id, _| config.multiplexes.iter().any(|m| m.enabled && &m.id == id));
        for (id, _) in self.cas.mux_scrambles() {
            if !self.mux_ca.contains_key(&id) {
                self.cas.set_mux_scramble(&id, None);
            }
        }
        for id in self.muxes.apply(wanted).await {
            let closed = self.sessions.close_stream(&id, REASON_MUX_REMOVED);
            if closed > 0 {
                tracing::info!(mux = %id, sessions = closed, "closed sessions of removed multiplex");
            }
        }
    }

    /// Restarts the multiplexer task of `id` (bus, outputs and continuity stay). The error
    /// is a message for people.
    pub async fn restart_mux(&mut self, id: &str) -> Result<(), String> {
        if self.muxes.restart(&StreamId::new(id)).await {
            Ok(())
        } else {
            Err(format!("multiplex '{id}' is not running"))
        }
    }

    /// The id of the input on air of running stream `id`, if any.
    fn on_air_input(&self, id: &StreamId) -> Option<String> {
        self.extras
            .get(id)?
            .analyzers
            .backup
            .status()
            .on_air
            .clone()
    }

    /// Builds the plan, the runtime record and the used inputs of one stream.
    fn prepare(
        &mut self,
        stream: &Stream,
        id: &StreamId,
        settings: StreamSettings,
        config: &Config,
        change: StreamChange,
    ) -> (ApplyPlan, StreamRuntime) {
        let events = self.runtime.events().clone();
        let extras = self
            .extras
            .entry(id.clone())
            .or_insert_with(|| StreamExtras {
                analyzers: StreamAnalyzers::new(events.clone()),
            });
        if change == StreamChange::Add {
            // A new stream starts with fresh counters and in automatic input selection.
            extras.analyzers = StreamAnalyzers::new(events);
        }
        // The fallback in force (settings.failover.fallback, backup.fallback) is appended as
        // the last input; a change of it restarts only the streams it touches (see the diff).
        let fallback = gammity_config::fallback::resolve(config, stream).input;
        let ctx = WiringCtx {
            play: &self.play,
            rtmp: Some(self.rtmp.registry()),
            versions: &self.versions,
            settings,
            failover: &config.settings.failover,
            adapters: &config.adapters,
            descramble: config.descramble.as_ref(),
            softcams: &config.softcam,
            dvb: Some(&self.dvb),
            cam: self.cam.as_ref(),
            simulcrypt: self.simulcrypt.as_ref(),
            ffmpeg: config.settings.ffmpeg_path.as_deref(),
            dvr: Some(self.dvr.handle()),
            transcode: Some(&self.transcoders),
            link: self.link.as_ref(),
            link_upstreams: &config.link.upstreams,
            resolve: &self.resolve,
            output_resolve: &self.output_resolve,
            service_defaults: &config.settings.service,
            gates: self
                .gates
                .as_deref()
                .filter(|_| gammity_config::effective::is_placed(config, stream)),
            standby: self.standby.as_ref().map(|(g, _)| g.as_ref()),
            runtime: Some(&self.runtime),
            fallback: fallback.as_ref(),
            config_settings: Some(&config.settings),
            cluster: config.cluster.as_ref(),
            align_budget: Some(&self.align_budget),
        };
        // A hidden part of a stream transcoded inline goes by its parent's name (AD-75).
        let named;
        let stream = match wiring::inline_part_name(config, stream) {
            Some(name) => {
                named = Stream {
                    name: Some(name),
                    ..stream.clone()
                };
                &named
            }
            None => stream,
        };
        let b = wiring::build_stream(stream, ctx, &mut extras.analyzers);
        self.cas.set_stream(&stream.id, b.cas);
        self.cas.set_scramble(&stream.id, b.scramble);
        for w in &b.runtime.warnings {
            tracing::warn!(stream = %id, "{w}");
        }
        for p in &b.runtime.output_problems {
            tracing::error!(stream = %id, output = %p.id, "output not started: {}", p.reason);
        }
        if let gammity_core::StreamStatus::Failed { reason } = &b.runtime.status {
            tracing::error!(stream = %id, "stream cannot run: {reason}");
        }
        let plan = match change {
            StreamChange::UpdateMeta => ApplyPlan::UpdateMeta(b.spec),
            StreamChange::ReconcileOutputs => ApplyPlan::ReconcileOutputs(b.spec),
            StreamChange::ReconcileInputs => ApplyPlan::ReconcileInputs(b.spec),
            StreamChange::ReconcileProcessing => ApplyPlan::ReconcileProcessing(b.spec),
            StreamChange::Restart => ApplyPlan::Restart(b.spec),
            _ => ApplyPlan::Add(b.spec),
        };
        (plan, b.runtime)
    }

    /// Restarts one stream with the config it runs with; nothing is written to the config.
    /// The error is a message for people.
    pub async fn restart_stream(&mut self, id: &str) -> Result<(), String> {
        let config = Arc::clone(&self.applied);
        let stream = config
            .stream(id)
            .ok_or_else(|| format!("stream '{id}' does not exist"))?;
        if !stream.enabled {
            return Err("the stream is disabled".to_owned());
        }
        let sid = StreamId::new(id);
        let settings = wiring::stream_settings(&self.boot, &config.settings);
        tracing::info!(stream = %sid, "restart requested");
        let (plan, runtime) = self.prepare(stream, &sid, settings, &config, StreamChange::Restart);
        self.supervisor.apply(plan).await;
        self.runtime.insert(runtime);
        self.alias_inline_cues(&config);
        Ok(())
    }

    /// Stops every stream and output, then the sources.
    pub async fn shutdown(&mut self) {
        self.cancel.cancel();
        self.ladder_holds.clear();
        // Every client ends with the same reason, whatever it is attached to; the records
        // of the sessions that are still open are written by the caller (`finish_sessions`).
        self.sessions.close_all(REASON_SHUTDOWN);
        self.rtmp.stop().await;
        self.rtsp.stop().await;
        self.webrtc.stop().await;
        self.play.srt_shared().stop();
        self.quality.shutdown().await;
        for id in self.muxes.ids() {
            self.sessions.close_stream(&id, REASON_SHUTDOWN);
        }
        self.muxes.shutdown().await;
        // The ffmpeg workers stop before the streams they read and feed.
        self.transcoders.shutdown().await;
        let ids: Vec<StreamId> = self.extras.keys().cloned().collect();
        for id in &ids {
            self.sessions.close_stream(id, REASON_SHUTDOWN);
        }
        self.supervisor.shutdown().await;
        // The recorders are gone: seal the archives.
        self.dvr.shutdown().await;
        if let Some(cam) = self.cam.take() {
            cam.shutdown();
        }
        self.cas.set_service(None);
        if let Some(s) = self.simulcrypt.take() {
            s.stop();
        }
        self.cas.set_simulcrypt(None);
        self.registry.shutdown().await;
        self.dvb.shutdown().await;
        for id in ids {
            self.runtime.remove(&id);
        }
        self.extras.clear();
        self.applied = Arc::new(empty_config());
    }
}

fn empty_config() -> Config {
    Config::default()
}

/// What a passive node of a standby pair refuses to serve (task 15.12): the streams and
/// multiplexes scrambled with Simulcrypt, and every part of a scrambled stream that is
/// transcoded inline (AD-75).
fn held_streams(config: &Config) -> Vec<String> {
    let scrambled: std::collections::HashSet<&str> = config
        .streams
        .iter()
        .filter(|s| s.scramble.is_some())
        .map(|s| s.id.as_str())
        .collect();
    config
        .streams
        .iter()
        .filter(|s| {
            scrambled.contains(gammity_config::inline::owner_id(&s.id)) || s.scramble.is_some()
        })
        .map(|s| s.id.clone())
        .chain(
            config
                .multiplexes
                .iter()
                .filter(|m| m.services.iter().any(|s| s.scramble.is_some()))
                .map(|m| m.id.clone()),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_stream_holds_every_part_of_its_inline_transcoding() {
        let file = gammity_config::parse_str(
            r#"{ "version": 1,
              "streams": [
                { "id": "tv", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }],
                  "scramble": { "cas": [{ "id": "c" }] },
                  "transcode": { "renditions": [
                    { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
                    { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } }
                  ] },
                  "outputs": [{ "type": "hls", "id": "hls" }] },
                { "id": "clear", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] }
              ] }"#,
        )
        .expect("parses");
        let lowered = gammity_config::Effective::of_file(Arc::new(file)).config;
        let mut held = held_streams(&lowered);
        held.sort();
        assert_eq!(held, ["tv", "tv~sd", "tv~source"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settings_align_and_the_cluster_reach_running_aligned_streams() {
        let config = |settings: &str, cluster: &str| {
            let file = gammity_config::parse_str(&format!(
                r#"{{ "version": 1, "settings": {{ "align": {settings} }}{cluster},
                  "streams": [
                    {{ "id": "tv", "align": {{}},
                      "inputs": [{{ "type": "file", "id": "f", "path": "/nonexistent/a.ts" }}] }}
                  ] }}"#
            ))
            .expect("parses");
            gammity_config::Effective::of_file(Arc::new(file)).config
        };
        let first = config(r#"{ "min_s": 2, "max_s": 30 }"#, "");
        let mut engine = Engine::new(&first.settings, TaskTracker::new());
        engine.apply(first).await;
        let id = StreamId::new("tv");
        let handle = engine.align(&id).expect("aligned");
        assert_eq!(handle.config().min, Duration::from_secs(2));
        assert!(handle.config().alone);
        // The memory budget of the node: the default, shared by every aligned stream.
        let budget = handle.config().budget.expect("a budget");
        assert_eq!(budget.cap(), 1024 << 20);
        let starts = engine.view().stream(&id).map(|s| s.stats.starts.get());

        // Other defaults: the running stream follows them without a restart.
        let second = config(r#"{ "min_s": 5, "max_s": 40, "memory_mb": 128 }"#, "");
        engine.apply(second).await;
        let now = engine.align(&id).expect("aligned");
        assert!(now.same(&handle));
        assert_eq!(handle.config().min, Duration::from_secs(5));
        assert_eq!(handle.config().max, Duration::from_secs(40));
        // `memory_mb` applies live to the same budget.
        assert_eq!(budget.cap(), 128 << 20);
        assert_eq!(handle.config().budget.as_ref(), Some(&budget));
        assert_eq!(
            engine.view().stream(&id).map(|s| s.stats.starts.get()),
            starts
        );

        // A cluster with another node: there is something to align with now.
        let cluster = r#", "cluster": { "id": "a1", "secret": "0123456789abcdef0123456789abcdef",
            "allow_plaintext": true,
            "nodes": [ { "id": "a1", "url": "http://192.0.2.1:8443" },
                       { "id": "a2", "url": "http://192.0.2.2:8443" } ] }"#;
        engine
            .apply(config(
                r#"{ "min_s": 5, "max_s": 40, "memory_mb": 128 }"#,
                cluster,
            ))
            .await;
        assert!(!engine.align(&id).expect("aligned").config().alone);
        engine.shutdown().await;
    }
}
