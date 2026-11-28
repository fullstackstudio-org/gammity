//! DVB adapters in the runtime: the [`AdapterManager`], the choice of the tuner backend and the
//! application of the adapter part of a config diff.
//!
//! The manager is owned by the engine (DVB-AD-2): adapters stay tuned without streams, and a
//! tuning change in the config is a retune of the adapter instead of a restart of the streams
//! that read it. Streams reach an adapter through the source factory the manager hands out
//! (key `dvb://<adapter>`); the registry shares one source per adapter.
//!
//! Order within one config apply: adapters that appear or change are applied before the
//! streams (a stream finds its adapter running), adapters that disappear after them (a stream
//! that is removed in the same apply has let go of its source first).

use std::sync::{Arc, OnceLock};

use gammity_config::model::{Config, DvbInput};
use gammity_config::{AdapterChange, ConfigDiff};
use gammity_core::SourceFactory;
use gammity_dvb::{AdapterManager, ManagerOptions, TunerBackend, backend_from_spec_with};

/// The environment variable that selects the tuner backend: `linux` (the default) or
/// `fake:<scenario.json>`. It is deliberately not part of the config or the API (DVB-AD-8).
pub const BACKEND_ENV: &str = "GAMMITY_DVB_BACKEND";

/// The tuner backend the environment asks for.
///
/// # Errors
///
/// A message for people when the value is unknown or the scenario cannot be loaded.
pub fn backend_from_env() -> Result<Arc<dyn TunerBackend>, String> {
    let spec = std::env::var(BACKEND_ENV).ok();
    // A fake backend gets the fake CAM of gammity-cas for the `cams[]` of its scenario.
    let cams = Arc::new(gammity_cas::ci::FakeCamFactory::new());
    let backend = backend_from_spec_with(spec.as_deref(), Some(cams))
        .map_err(|e| format!("{BACKEND_ENV}: {e}"))?;
    if let Some(spec) = spec.as_deref().filter(|s| s.trim().starts_with("fake:")) {
        tracing::warn!(
            backend = %spec.trim(),
            "the fake DVB backend is active: adapters replay a recording instead of tuning"
        );
    }
    Ok(backend)
}

/// The adapter manager of the process, created on first use (it needs a tokio runtime; most
/// configs have no adapters and never need it).
pub struct Dvb {
    backend: Arc<dyn TunerBackend>,
    options: ManagerOptions,
    manager: OnceLock<AdapterManager>,
}

impl std::fmt::Debug for Dvb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dvb")
            .field("started", &self.manager.get().is_some())
            .finish_non_exhaustive()
    }
}

impl Dvb {
    /// A runtime on `backend`; nothing runs yet.
    #[must_use]
    pub fn new(backend: Arc<dyn TunerBackend>) -> Self {
        Self::with_options(backend, ManagerOptions::default())
    }

    /// A runtime on `backend` whose manager runs with `options` (CA hooks, multiplex feeds).
    #[must_use]
    pub fn with_options(backend: Arc<dyn TunerBackend>, options: ManagerOptions) -> Self {
        Self {
            backend,
            options,
            manager: OnceLock::new(),
        }
    }

    /// The manager. Call inside the tokio runtime.
    pub fn manager(&self) -> &AdapterManager {
        self.manager
            .get_or_init(|| AdapterManager::new(Arc::clone(&self.backend), self.options.clone()))
    }

    /// Starts, retunes or restarts the adapters of `diff` that appear or change. Call before
    /// the streams of the same diff are applied.
    pub async fn apply_before_streams(&self, diff: &ConfigDiff, config: &Config) {
        for change in diff
            .adapters
            .iter()
            .filter(|a| a.change != AdapterChange::Removed)
        {
            let adapter = config.adapters.iter().find(|a| a.id == change.id);
            if let Err(e) = self
                .manager()
                .apply(&change.id, change.change, adapter)
                .await
            {
                tracing::error!(adapter = %change.id, "cannot apply the adapter change: {e}");
            }
        }
    }

    /// Stops the adapters that went away. Call after the streams of the same diff are applied.
    pub async fn apply_after_streams(&self, diff: &ConfigDiff) {
        for change in diff
            .adapters
            .iter()
            .filter(|a| a.change == AdapterChange::Removed)
        {
            if let Err(e) = self.manager().apply(&change.id, change.change, None).await {
                tracing::error!(adapter = %change.id, "cannot stop the adapter: {e}");
            }
        }
    }

    /// Stops every adapter (shutdown).
    pub async fn shutdown(&self) {
        let Some(manager) = self.manager.get() else {
            return;
        };
        let report = manager.shutdown().await;
        if !report.hung.is_empty() {
            tracing::warn!(adapters = ?report.hung, "adapters whose control thread did not stop in time");
        }
    }
}

/// The source factory of a `dvb` input.
///
/// # Errors
///
/// A message for people when this wiring has no adapters (unit tests of the wiring).
pub fn input_factory(
    dvb: Option<&Dvb>,
    input: &DvbInput,
) -> Result<Arc<dyn SourceFactory>, String> {
    let dvb = dvb.ok_or_else(|| "DVB adapters are not available here".to_owned())?;
    Ok(dvb.manager().source_factory(input))
}

/// The multiplex buses of the running multiplexes, for `ci` adapters.
#[derive(Debug, Clone)]
pub struct MuxBuses(pub gammity_core::PublisherDirectory);

impl gammity_dvb::MuxFeeds for MuxBuses {
    fn bus(&self, id: &str) -> Option<gammity_core::StreamBusTx> {
        self.0
            .get(&gammity_core::StreamId::new(id))
            .map(|m| m.bus.clone())
    }
}
