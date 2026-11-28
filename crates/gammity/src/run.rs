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
use gammity_config::model::{LogFormat, LogLevel, Logging};
use gammity_config::{Config, ConfigEvent, ConfigStore};
use gammity_core::TaskTracker;
use tokio::sync::broadcast::error::RecvError;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, reload};

use crate::engine::Engine;
use crate::epg;
use crate::http::Listeners;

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
    let config = store.config();
    let logs = gammity_api::LogBuffer::new(
        usize::try_from(config.logging.ring_size).unwrap_or(usize::MAX),
    );
    let log = LogControl::init(&config.logging, &logs);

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

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .thread_name("gammity-worker")
        .build()
        .context("cannot build tokio runtime")?;
    let result = runtime.block_on(serve(store, log, logs));
    // Do not wait for blocking tasks (a reload in progress): shutdown must stay fast.
    runtime.shutdown_background();
    tracing::info!("stopped");
    result
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

async fn serve(store: ConfigStore, log: LogControl, logs: gammity_api::LogBuffer) -> Result<()> {
    let tracker = TaskTracker::new();
    let mut engine = Engine::new(store.boot_settings(), tracker.clone());
    let cancel = tokio_util::sync::CancellationToken::new();
    let (api, mut commands) = gammity_api::ApiState::new(
        engine.runtime().clone(),
        store.clone(),
        logs,
        cancel.child_token(),
    );
    // Stream access: the built-in policy decides for every output that records sessions
    // (HTTP-TS, SRT listeners); play requests resolve their user with the API's sessions.
    engine
        .play()
        .sessions()
        .access()
        .set(Arc::new(gammity_api::PolicyDecider::new(store.clone())));
    // The EPG sources load and refresh on their own; the API serves their store. Sources of
    // type `eit` tap the inputs of running streams through the engine's source registry.
    let epg = epg::start(&tracker, &cancel, engine.sources(), engine.runtime());
    // The play listeners also serve the XMLTV exports with `http: true` (`/epg/{id}.xml`).
    let play = gammity_api::PlayState::new(engine.play().clone(), engine.view())
        .with_auth(api.auth().clone())
        .with_exports(epg.exports().clone());
    let api = api
        .with_epg(epg.clone())
        .with_previews(engine.play().previews().clone());
    let mut eit = epg::EitGenerators::new(epg.store().clone(), &tracker, &cancel);
    api.start();
    let mut listeners = Listeners::new(play.clone(), Some(api.clone()));

    // Subscribe before the first apply so no change can slip in between.
    let mut events = store.subscribe();
    let config = store.config();
    play.set_trusted_proxies(config.http.trusted_proxies.clone());
    engine.apply(Arc::clone(&config)).await;
    epg::apply(&epg, &config);
    epg::apply_eit(&mut eit, &engine, &config);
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
    spawn_signal_handlers(&store, &cancel);

    let mut applied_logging = config.logging.clone();
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            event = events.recv() => match event {
                Ok(ConfigEvent::Changed { .. }) | Err(RecvError::Lagged(_)) => {
                    let config = store.config();
                    play.set_trusted_proxies(config.http.trusted_proxies.clone());
                    // Sessions of removed or disabled users end now (they are also refused
                    // per request).
                    api.auth().prune();
                    apply_config(&store, &mut engine, &mut listeners, &epg, &mut eit, &config).await;
                    if config.logging != applied_logging {
                        log.apply(&config.logging);
                        api.logs().set_capacity(
                            usize::try_from(config.logging.ring_size).unwrap_or(usize::MAX),
                        );
                        applied_logging = config.logging.clone();
                    }
                }
                Ok(ConfigEvent::Invalid { .. }) => {
                    // Already logged by the store; the running config stays.
                }
                Err(RecvError::Closed) => break,
            },
            Some(command) = commands.recv() => match command {
                gammity_api::ControlCommand::RestartStream { id, reply } => {
                    let result = engine.restart_stream(&id).await;
                    // The requester may have given up waiting; that is fine.
                    let _ = reply.send(result);
                }
            },
        }
    }

    tracing::info!("shutting down");
    epg.shutdown();
    eit.shutdown();
    tokio::join!(engine.shutdown(), listeners.shutdown());
    tracker.close();
    if tokio::time::timeout(FINAL_GRACE, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!(tasks = tracker.len(), "tasks still running at shutdown");
    }
    Ok(())
}

/// Applies the store's current config to the engine and the listeners.
async fn apply_config(
    store: &ConfigStore,
    engine: &mut Engine,
    listeners: &mut Listeners,
    epg: &gammity_epg::EpgManager,
    eit: &mut epg::EitGenerators,
    config: &Arc<Config>,
) {
    let diff = engine.apply(Arc::clone(config)).await;
    epg::apply(epg, config);
    epg::apply_eit(eit, engine, config);
    for s in diff.changed_streams() {
        tracing::info!(stream = %s.id, change = %s.change, "stream updated from config");
    }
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

/// SIGINT/SIGTERM cancel `cancel`; SIGHUP reloads the config.
fn spawn_signal_handlers(store: &ConfigStore, cancel: &tokio_util::sync::CancellationToken) {
    use tokio::signal::unix::{SignalKind, signal};

    let cancel = cancel.clone();
    tokio::spawn(async move {
        let (Ok(mut sigint), Ok(mut sigterm)) = (
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
        ) else {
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
        let Ok(mut hup) = signal(SignalKind::hangup()) else {
            tracing::error!("cannot install the SIGHUP handler");
            return;
        };
        while hup.recv().await.is_some() {
            tracing::info!("SIGHUP: reloading config");
            let store = store.clone();
            let _ = tokio::task::spawn_blocking(move || store.reload()).await;
        }
    });
}

/// The log filter, switchable at runtime from `logging.level`. `RUST_LOG` overrides the config.
struct LogControl {
    handle: reload::Handle<EnvFilter, Registry>,
    from_env: bool,
}

fn level_name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "error",
        LogLevel::Warn => "warn",
        LogLevel::Info => "info",
        LogLevel::Debug => "debug",
        LogLevel::Trace => "trace",
    }
}

impl LogControl {
    fn init(logging: &Logging, logs: &gammity_api::LogBuffer) -> Self {
        let (filter, from_env) = match EnvFilter::try_from_default_env() {
            Ok(f) => (f, true),
            Err(_) => (EnvFilter::new(level_name(logging.level)), false),
        };
        let (layer, handle) = reload::Layer::new(filter);
        tracing_subscriber::registry()
            .with(layer)
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout))
            .with(logs.layer())
            .init();
        warn_unsupported(logging);
        Self { handle, from_env }
    }

    fn apply(&self, logging: &Logging) {
        warn_unsupported(logging);
        if self.from_env {
            tracing::info!("logging.level changed, but RUST_LOG is set and takes precedence");
            return;
        }
        match self
            .handle
            .reload(EnvFilter::new(level_name(logging.level)))
        {
            Ok(()) => tracing::info!(level = level_name(logging.level), "log level changed"),
            Err(e) => tracing::warn!("cannot change the log level: {e}"),
        }
    }
}

fn warn_unsupported(logging: &Logging) {
    if logging.format == LogFormat::Json {
        tracing::warn!("logging.format = \"json\" is not supported yet");
    }
    if logging.file.is_some() {
        tracing::warn!("logging.file is not supported yet");
    }
}
