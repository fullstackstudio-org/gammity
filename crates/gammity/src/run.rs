//! `gammity run`: the server.
//!
//! Boot: load the config into a [`ConfigStore`] (an invalid file at boot is fatal), set up
//! logging, build the tokio runtime with `settings.threads` workers, start the [`Engine`] and
//! the HTTP listeners, and start watching the config file.
//!
//! Reloads come from the file watcher (debounced), `SIGHUP`, and later `POST /config/reload`;
//! all of them go through [`ConfigStore::reload`]. One reconciler loop listens to the store's
//! events and applies the store's current config to the engine, the listeners and the log
//! filter. An invalid file changes nothing (the store already logged why).
//!
//! Shutdown (`SIGINT`/`SIGTERM`): streams stop first (their play sessions end with them),
//! listeners shut down gracefully at the same time (at most 3 s), then the remaining tasks get
//! a short grace before the runtime is dropped.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use gammity_config::{Config, ConfigEvent, ConfigStore};
use gammity_core::TaskTracker;
use tokio::sync::broadcast::error::RecvError;

use crate::engine::Engine;
use crate::epg;
use crate::http::Listeners;
use crate::logging::LogControl;

/// How long leftover tasks get after streams and listeners stopped.
const FINAL_GRACE: Duration = Duration::from_secs(3);

/// Runs the server until a shutdown signal arrives. `read_only_config` refuses every config
/// mutation from the API (`--read-only-config`).
pub fn run(config_path: &Path, read_only_config: bool) -> Result<()> {
    let store = match ConfigStore::open_with(config_path, read_only_config) {
        Ok(store) => store,
        Err(err) => {
            for issue in err.issues() {
                eprintln!("error: {issue}");
            }
            anyhow::bail!("{}: configuration is invalid", config_path.display());
        }
    };
    for w in store.snapshot().warnings.iter() {
        eprintln!("warning: {w}");
    }
    // Lock-out protection: a reload or API change whose listeners point at unusable TLS files
    // is refused, so the running listeners keep serving.
    store.set_extra_check(gammity_api::listener_check::extra_check());
    let config = store.config();
    let logs = gammity_api::LogBuffer::new(
        usize::try_from(config.logging.ring_size).unwrap_or(usize::MAX),
    );
    let log = LogControl::init(&config.logging, &logs);
    crate::rlimit::log_raised();

    let threads = config
        .settings
        .threads
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(default_threads);
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        threads,
        config = %config_path.display(),
        revision = %store.revision(),
        "starting gammity"
    );

    // No anonymous access: a config without users gets the default account (written to the
    // file, see `first_start`); every start warns while a default password is unchanged.
    // The warning is louder while a listener exposes the login beyond this host.
    let created =
        crate::first_start::ensure_default_admin(&store) == crate::first_start::FirstStart::Created;
    crate::first_start::warn_default_passwords(&store.config(), created);

    configure_ocr(&config, config_path);
    warn_changed_defaults(&config, config_path);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .thread_name("gammity-worker")
        .build()
        .context("cannot build tokio runtime")?;
    let result = runtime.block_on(serve(store, log, logs));
    // Wait briefly, bounded, so worker threads finish dropping their tasks (SRT sockets close
    // through libsrt) before `exit()` destroys libsrt's static state; a blocking task such as a
    // reload in progress is not waited for beyond that, so shutdown stays fast.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    tracing::info!("stopped");
    result
}

/// Warns about every setting the config file leaves out although its default changed in a
/// release newer than the one that ran before this start (task 18.7), with how to keep the old
/// value. The version that ran last is kept in `<data_dir>/last-version`; without it every change
/// counts. The same findings, without that limit, are on the Settings pages
/// (`GET /api/v1/config/changed-defaults`).
fn warn_changed_defaults(config: &Config, config_path: &Path) {
    let version = env!("CARGO_PKG_VERSION");
    let file = gammity_api::data_dir(config, config_path).join("last-version");
    let previous = std::fs::read_to_string(&file)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    if previous.as_deref() != Some(version) {
        // Best effort: a read-only data directory only means the next start warns again.
        let _ = std::fs::create_dir_all(file.parent().unwrap_or_else(|| Path::new(".")));
        let _ = std::fs::write(&file, format!("{version}\n"));
    }
    let Ok(text) = std::fs::read_to_string(config_path) else {
        return;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let findings = gammity_config::changed_defaults::findings_since(&root, previous.as_deref());
    // The same version as last time changed nothing since.
    if previous.as_deref() == Some(version) {
        return;
    }
    for finding in findings {
        tracing::warn!(
            setting = %finding.path,
            from = finding.change.from,
            to = finding.change.to,
            since = finding.change.since,
            "{}",
            finding.message()
        );
    }
}

/// OCR of DVB subtitles: where the models are, how many workers, and whether `auto`
/// subtitle selections read DVB subtitles (`settings.subtitles`). The worker count is read
/// at start-up; `ocr` applies on every config change (to outputs started afterwards).
fn configure_ocr(config: &Config, config_path: &Path) {
    let dir = gammity_api::data_dir(config, config_path);
    let threads = usize::try_from(config.settings.subtitles.ocr_threads).unwrap_or(1);
    gammity_ocr::service::configure(&dir, threads);
    gammity_ocr::service::set_auto(config.settings.subtitles.ocr);
    if config.settings.subtitles.ocr
        && !gammity_ocr::models::present(&gammity_ocr::models::dir(&dir))
    {
        tracing::warn!(
            dir = %gammity_ocr::models::dir(&dir).display(),
            "settings.subtitles.ocr is on but the OCR models are missing: run gammity models fetch"
        );
    }
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

async fn serve(store: ConfigStore, log: LogControl, logs: gammity_api::LogBuffer) -> Result<()> {
    // Before anything listens: the default action of SIGHUP ends the process, so a reload
    // requested as soon as the API answers must already find the handler. A signal that
    // arrives before its task runs waits in the stream.
    let signals = Signals::install();
    let tracker = TaskTracker::new();
    let backend = crate::dvb::backend_from_env().map_err(anyhow::Error::msg)?;
    let mut engine = Engine::with_backend(store.boot_settings(), tracker.clone(), backend);
    engine.set_config_path(store.path());
    let cancel = tokio_util::sync::CancellationToken::new();
    let (api, mut commands) = gammity_api::ApiState::new(
        engine.runtime().clone(),
        store.clone(),
        logs,
        cancel.child_token(),
    );
    engine.set_link(api.link().state().clone());
    // Inputs with `resolve` ask the hooks for their address (`input.resolve`).
    engine.resolve_gate().set(api.input_resolver());
    // Push outputs with `resolve` ask the hooks for their destination (`output.resolve`).
    engine
        .output_resolve_gate()
        .set(api.output_resolver() as Arc<dyn gammity_core::OutputResolver>);
    // Stream access: the built-in policy decides for every output that records sessions
    // (HTTP-TS, SRT listeners); play requests resolve their user with the API's sessions.
    let play_sessions = engine.play().sessions().clone();
    play_sessions.access().set(Arc::new(
        gammity_api::PolicyDecider::new(store.clone()).with_sessions(&play_sessions),
    ));
    // The EPG sources load and refresh on their own; the API serves their store. Sources of
    // type `eit` tap the inputs of running streams (or the transponder of a DVB adapter)
    // through the engine's source registry.
    let epg = epg::start_with_adapters(
        &tracker,
        &cancel,
        engine.sources(),
        engine.runtime(),
        Some(engine.adapters()),
    );
    // The guide sources that mirror the guide of a gammity upstream (derived from the link
    // state) fetch their document through the link, signed with the upstream's key.
    epg.set_fetchers(api.link().guide_fetchers());
    // Sources of type `hook` ask the `epg_fetch` hooks of the running config (`epg.fetch`).
    epg.set_hooks(gammity_api::hooks::epg::provider(&api));
    // Preview outputs with `source: "link"` show the picture of the stream's gammity upstream.
    engine
        .play()
        .previews()
        .set_relay(api.link().preview_relay());
    // The radio outputs title their stream with the programme on air in the EPG.
    engine
        .play()
        .icecast()
        .set_titles(Arc::new(epg::RadioTitles::new(
            store.clone(),
            epg.store().clone(),
        )));
    // The play listeners also serve the XMLTV exports with `http: true` (`/epg/{id}.xml`).
    let play = gammity_api::PlayState::new(engine.play().clone(), engine.view())
        .with_auth(api.auth().clone())
        .with_exports(epg.exports().clone())
        .with_dvr(engine.dvr().clone(), store.clone())
        .with_epg_store(epg.store().clone())
        // Catch-up of streams with `dvr.sync.mode: "proxy"` is relayed from link upstreams.
        .with_dvr_relay(api.link().dvr_proxy())
        // A play request for a stream a mirror rule does not derive yet reads the mirrored
        // catalogues once before its 404.
        .with_miss(Arc::new(api.link().deriver().clone()));
    // Link peers with the `dvr` share are answered by the archive code of the play routes.
    api.link().set_play(play.clone());
    let api = api
        .with_epg(epg.clone())
        .with_previews(engine.play().previews().clone())
        .with_hls(engine.play().hls().clone())
        .with_srt_shared(engine.play().srt_shared().clone())
        .with_quality(engine.quality().clone())
        .with_adapters(engine.adapters().clone())
        .with_cas(engine.cas().clone())
        .with_rtmp(engine.rtmp().clone())
        .with_sources(engine.sources().clone())
        .with_dvr(engine.dvr().clone())
        .with_transcoders(engine.transcoders().clone());
    api.hub().set_pushes(engine.play().pushes().clone());
    api.hub().set_drm(engine.play().drm().clone());
    // One capability probe for the API and the workers: a refresh there is what they use.
    engine
        .transcoders()
        .set_probe_cache(api.transcode_probe().clone());
    let mut eit = epg::EitGenerators::new(epg.store().clone(), &tracker, &cancel);
    api.start();
    // The country database loads and renews itself in the background.
    api.start_geoip();
    // A moved guide at an upstream refreshes the derived source that mirrors it.
    api.link()
        .spawn_guide_sync(epg.clone(), cancel.child_token());
    // Streams with `dvr.sync.mode: "mirror"` copy the archive of their upstream.
    api.link()
        .spawn_dvr_mirrors(engine.dvr().clone(), cancel.child_token());
    crate::update_check::spawn(
        &tracker,
        api.hub().clone(),
        store.clone(),
        cancel.child_token(),
    );
    let mut listeners = Listeners::new(play.clone(), Some(api.clone()));
    let cluster = start_cluster(&store, &api, &mut listeners, &cancel)?;
    // The `align` block of the stream status and the alignment metrics.
    api.hub()
        .set_align(gammity_api::cluster::align::view::AlignSource::new(
            engine.align_streams(),
            cluster.clone(),
        ));
    if let Some(c) = &cluster {
        // The aligned streams of this node: plans go in, facts come out (cluster alignment).
        c.align().set_streams(Some(engine.align_streams()));
        // The push outputs of placed streams send through the cluster's gates (task 15.7).
        engine.set_gates(c.placement().gates());
        // A hot-standby pair (task 15.12): the outputs that send only on the active node
        // and the Simulcrypt channels follow the pair's active gate.
        if let Some(sb) = c.standby() {
            engine.set_standby(sb.gates(), sb.active(), sb.hold());
            play.set_standby_hold(sb.hold());
        }
    }
    let mut monitoring =
        gammity_api::monitoring::MonitoringManager::new(api.clone(), cancel.child_token());
    // The hooks publish `hook_failing` and `hook_recovered` on the alert bus.
    api.hooks().set_alerts(monitoring.bus().clone());
    // The background work of the hooks: session event deliveries, the provisioning schedule.
    gammity_api::hooks::start_background(&api, cancel.child_token());
    gammity_api::dvr_programme_files::start(&api, cancel.child_token());
    // The certificates of the TLS listeners: `tls_cert_expiring` before they run out.
    gammity_api::tls_status::spawn_expiry_watch(api.clone(), cancel.child_token());
    // The built-in ACME client: certificates of listeners with `tls.acme`, and their renewals.
    api.letsencrypt().spawn(api.clone(), cancel.child_token());
    // Packet captures older than a day are removed.
    gammity_api::packet_capture::spawn_janitor(api.clone(), cancel.child_token());

    // Subscribe before the first apply so no change can slip in between.
    let mut events = store.subscribe();
    let mut overlay = store.overlay_changes();
    let deriver = api.link().deriver().clone();
    // The runtime applies the effective config: the file config plus what the gammity link
    // derives (the file config itself while nothing is derived).
    let state = store.effective_state();
    let config = Arc::clone(&state.config);
    play.set_trusted_proxies(config.http.trusted_proxies.clone());
    play.set_embed_origins(config.http.embed_origins.clone());
    crate::wiring::configure_hls_keys(engine.play(), &config, store.path());
    crate::wiring::configure_drm(engine.play(), &config);
    engine.apply(Arc::clone(&config)).await;
    note_applied(cluster.as_ref(), &state);
    epg::apply_effective(&epg, &state);
    epg::apply_eit(&mut eit, &engine, &config);
    monitoring.apply(&config.monitoring.exporters);
    // Builds the hook callers now, so a definition that cannot be used is logged at start.
    api.hooks().sync(&store.config());
    // Local scripts as hooks are insecure (AD-H2): say so at every start while they are on.
    if let Some(scripts) = api.hooks().scripts() {
        let count = store
            .config()
            .hooks
            .endpoints
            .iter()
            .filter(|e| e.is_script())
            .count();
        tracing::warn!(
            "{}",
            gammity_api::hooks::exec::startup_warning(scripts, count)
        );
    }
    let failed = listeners
        .apply(&config.http.listeners, config.users.len())
        .await;
    if listeners.bound().is_empty() {
        engine.shutdown().await;
        let reasons: Vec<String> = failed.iter().map(|(b, r)| format!("{b}: {r}")).collect();
        anyhow::bail!("no HTTP listener could start ({})", reasons.join("; "));
    }

    let _watcher = match store.watch() {
        Ok(w) => Some(w),
        Err(e) => {
            tracing::warn!("{e}; reload with SIGHUP instead");
            None
        }
    };
    // A file written between opening it and starting the watcher raised no event: read it
    // once more (the same bytes change nothing). Its change event reaches the loop below.
    let reread = store.clone();
    let _ = tokio::task::spawn_blocking(move || reread.reload()).await;
    spawn_signal_handlers(signals, &store, &cancel);

    let mut applied_logging = config.logging.clone();
    // Play clients of idle on-demand streams ask for them here; idle ones stop on a tick.
    let mut wakes = engine.take_wake_receiver();
    let mut idle_tick = tokio::time::interval(Duration::from_secs(1));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            Some(wake) = recv_wake(&mut wakes) => engine.wake(&wake),
            _ = idle_tick.tick() => engine.on_demand_tick().await,
            changed = overlay.changed() => {
                if changed.is_err() {
                    break;
                }
                // Only what the gammity link derives changed: the streams follow, nothing
                // else is touched.
                let generation = *overlay.borrow_and_update();
                let state = store.effective_state();
                if !Arc::ptr_eq(&state.config, engine.applied()) {
                    apply_streams(&store, &mut engine, &epg, &mut eit, &state).await;
                }
                note_applied(cluster.as_ref(), &state);
                deriver.mark_applied(generation);
            }
            event = events.recv() => match event {
                Ok(ConfigEvent::Changed { .. }) | Err(RecvError::Lagged(_)) => {
                    let started = std::time::Instant::now();
                    // Derive against the new file at once, so no stale derived config is
                    // applied in between.
                    deriver.refresh_now();
                    let generation = *overlay.borrow_and_update();
                    // Read before the state: a reload in between is logged by its own event.
                    let revision = store.revision();
                    let state = store.effective_state();
                    let config = Arc::clone(&state.config);
                    play.set_trusted_proxies(config.http.trusted_proxies.clone());
                    play.set_embed_origins(config.http.embed_origins.clone());
                    // Sessions of removed or disabled users end now (they are also refused
                    // per request).
                    api.auth().prune();
                    apply_config(&store, &mut engine, &mut listeners, &epg, &mut eit, &state).await;
                    note_applied(cluster.as_ref(), &state);
                    deriver.mark_applied(generation);
                    if let Some(c) = cluster.as_ref() {
                        // A rotation step (or an edit of the secrets) applies at once.
                        c.reload_keys();
                    }
                    if cluster.as_ref().is_some_and(gammity_api::cluster::ClusterService::restart_pending) {
                        tracing::warn!(
                            "the cluster identity (cluster.id, tls, standby or the section itself) changed: it takes effect after a restart of gammity"
                        );
                    }
                    monitoring.apply(&config.monitoring.exporters);
                    api.hooks().sync(&store.config());
                    if config.logging != applied_logging {
                        log.apply(&config.logging);
                        api.logs().set_capacity(
                            usize::try_from(config.logging.ring_size).unwrap_or(usize::MAX),
                        );
                        applied_logging = config.logging.clone();
                    }
                    log_applied(&revision, started.elapsed());
                }
                Ok(ConfigEvent::Invalid { problems, .. }) => {
                    // Already logged by the store; the running config stays. A refused change
                    // of the listeners' TLS files is alerted: the old listeners keep running.
                    for p in problems.iter().filter(|p| {
                        p.path.starts_with("http.listeners[") && p.path.contains(".tls")
                    }) {
                        gammity_api::listener_guard::notify(
                            &api,
                            &p.path,
                            format!("config reload refused, the running listeners stay: {}", p.message),
                        );
                    }
                }
                Err(RecvError::Closed) => break,
            },
            Some(command) = commands.recv() => match command {
                gammity_api::ControlCommand::RestartStream { id, reply } => {
                    let result = engine.restart_stream(&id).await;
                    // The requester may have given up waiting; that is fine.
                    let _ = reply.send(result);
                }
                gammity_api::ControlCommand::RestartMux { id, reply } => {
                    let result = engine.restart_mux(&id).await;
                    let _ = reply.send(result);
                }
            },
        }
    }

    tracing::info!("shutting down");
    epg.shutdown();
    eit.shutdown();
    monitoring.shutdown();
    // The archive mirrors seal their tails before the DVR manager stops.
    api.link()
        .dvr_mirrors()
        .wait_stopped(Duration::from_secs(10))
        .await;
    tokio::join!(engine.shutdown(), listeners.shutdown());
    // The plans this node remembers (cluster alignment) are written once more.
    if let Some(c) = &cluster {
        c.align().persist(true);
    }
    // Sessions whose task has not noticed the shutdown yet are written as ended by it, then
    // the record files are flushed and closed.
    engine
        .sessions()
        .finish_all(gammity_core::session::REASON_SHUTDOWN);
    api.session_stats().shutdown().await;
    api.audit().shutdown().await;
    // The remembered logins ("Keep me signed in") are written by a thread of their own.
    let auth = api.auth().clone();
    let _ = tokio::task::spawn_blocking(move || auth.flush_remembered()).await;
    tracker.close();
    if tokio::time::timeout(FINAL_GRACE, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!(tasks = tracker.len(), "tasks still running at shutdown");
    }
    Ok(())
}

/// Joins the cluster of the boot config, if it has one (AD-44..AD-47): derives the keys,
/// starts the heartbeat, and makes the listeners with the `cluster` role serve
/// `/cluster/v1/` (with mutual TLS under `cluster.tls`). The cluster identity is fixed until
/// the next restart.
fn start_cluster(
    store: &ConfigStore,
    api: &gammity_api::ApiState,
    listeners: &mut Listeners,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Option<gammity_api::cluster::ClusterService>> {
    let config = store.config();
    let Some(cluster) = &config.cluster else {
        return Ok(None);
    };
    let service = gammity_api::cluster::ClusterService::new(store, cluster)
        .map_err(|e| anyhow::anyhow!("cannot join the cluster: {e}"))?;
    api.set_cluster(service.clone());
    listeners.set_cluster_tls(cluster.tls.clone());
    service.spawn(api, cancel.child_token());
    tracing::info!(
        node = %cluster.id,
        nodes = cluster.nodes.len(),
        mtls = cluster.tls.is_some(),
        "cluster member"
    );
    Ok(Some(service))
}

/// Tells the cluster which effective config the runtime applied (task 15.7): the jobs the
/// data plane runs from now on, reported in the node's status.
fn note_applied(
    cluster: Option<&gammity_api::cluster::ClusterService>,
    state: &gammity_config::Effective,
) {
    if let Some(c) = cluster {
        c.set_applied(state);
    }
}

/// The next wake request, or pending forever when there is no receiver.
async fn recv_wake(
    rx: &mut Option<tokio::sync::mpsc::Receiver<gammity_core::Wake>>,
) -> Option<gammity_core::Wake> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Applies the store's current config to the engine and the listeners.
async fn apply_config(
    store: &ConfigStore,
    engine: &mut Engine,
    listeners: &mut Listeners,
    epg: &gammity_epg::EpgManager,
    eit: &mut epg::EitGenerators,
    state: &gammity_config::Effective,
) {
    let config = &state.config;
    gammity_ocr::service::set_auto(config.settings.subtitles.ocr);
    apply_streams(store, engine, epg, eit, state).await;
    listeners
        .apply(&config.http.listeners, config.users.len())
        .await;
    let pending = store.restart_required();
    if !pending.is_empty() {
        tracing::warn!(
            settings = ?pending,
            "these settings only take effect after a restart of gammity"
        );
    }
}

/// Applies the (effective) `config` to the engine and the EPG: streams, multiplexes, the
/// guide and the EIT generators. A change of the derived overlay alone goes only through
/// here.
async fn apply_streams(
    store: &ConfigStore,
    engine: &mut Engine,
    epg: &gammity_epg::EpgManager,
    eit: &mut epg::EitGenerators,
    state: &gammity_config::Effective,
) {
    let config = &state.config;
    crate::wiring::configure_hls_keys(engine.play(), config, store.path());
    crate::wiring::configure_drm(engine.play(), config);
    let diff = engine.apply(Arc::clone(config)).await;
    epg::apply_effective(epg, state);
    epg::apply_eit(eit, engine, config);
    for s in diff.changed_streams() {
        tracing::info!(stream = %s.id, change = %s.change, "stream updated from config");
    }
    for m in diff.changed_multiplexes() {
        tracing::info!(mux = %m.id, change = %m.change, services = m.services.len(), "multiplex updated from config");
    }
}

/// The signal streams of the process, registered at the start of [`serve`].
struct Signals {
    int: Option<tokio::signal::unix::Signal>,
    term: Option<tokio::signal::unix::Signal>,
    hup: Option<tokio::signal::unix::Signal>,
}

impl Signals {
    fn install() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        Self {
            int: signal(SignalKind::interrupt()).ok(),
            term: signal(SignalKind::terminate()).ok(),
            hup: signal(SignalKind::hangup()).ok(),
        }
    }
}

/// SIGINT/SIGTERM cancel `cancel`; SIGHUP reloads the config.
fn spawn_signal_handlers(
    signals: Signals,
    store: &ConfigStore,
    cancel: &tokio_util::sync::CancellationToken,
) {
    let Signals { int, term, hup } = signals;
    let cancel = cancel.clone();
    tokio::spawn(async move {
        let (Some(mut sigint), Some(mut sigterm)) = (int, term) else {
            tracing::error!("cannot install signal handlers");
            return;
        };
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
        }
        tracing::info!("shutdown requested");
        cancel.cancel();
    });

    let store = store.clone();
    tokio::spawn(async move {
        let Some(mut hup) = hup else {
            tracing::error!("cannot install the SIGHUP handler");
            return;
        };
        // Signals that arrive during a reload are merged into one more reload after it, which
        // reads the file as it is then: no request is lost.
        while hup.recv().await.is_some() {
            tracing::info!("SIGHUP: reloading config");
            let task_store = store.clone();
            match tokio::task::spawn_blocking(move || task_store.reload()).await {
                Ok(outcome) => log_signal_reload(&store, &outcome),
                Err(e) => tracing::error!("SIGHUP: the config reload failed: {e}"),
            }
        }
    });
}

/// Says what a reload requested with `SIGHUP` did, so a reload that changed nothing can be
/// told apart from one that never ran (the store logs the changes and the rejections itself).
fn log_signal_reload(store: &ConfigStore, outcome: &gammity_config::ReloadOutcome) {
    use gammity_config::ReloadOutcome;
    let running = store.revision();
    match outcome {
        ReloadOutcome::Unchanged => tracing::info!(
            running = %running.short(),
            "SIGHUP: the config file is unchanged since the last reload; nothing to apply"
        ),
        ReloadOutcome::OwnWrite => tracing::info!(
            running = %running.short(),
            "SIGHUP: the config file is gammity's own last write; nothing to apply"
        ),
        ReloadOutcome::Changed { revision, .. } => tracing::info!(
            revision = %revision.short(),
            "SIGHUP: config file loaded; the runtime applies it next"
        ),
        ReloadOutcome::Invalid(problems) => tracing::warn!(
            running = %running.short(),
            problems = problems.len(),
            "SIGHUP: the config file was rejected; the running config stays"
        ),
    }
}

/// An apply of the runtime slower than this is a warning: config changes wait behind it.
const SLOW_APPLY: Duration = Duration::from_secs(5);

/// Logs that the runtime runs the config file `revision` now, and how long applying it took.
fn log_applied(revision: &gammity_config::Revision, took: Duration) {
    let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    if took >= SLOW_APPLY {
        tracing::warn!(revision = %revision.short(), took_ms = ms, "config applied to the runtime (slow)");
    } else {
        tracing::info!(revision = %revision.short(), took_ms = ms, "config applied to the runtime");
    }
}
