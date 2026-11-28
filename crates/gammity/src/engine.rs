//! [`Engine`]: applies configs to the running streams.
//!
//! The engine owns the supervisor, the source/session/play registries and the
//! [`RuntimeRegistry`] the API reads. [`Engine::apply`] diffs the config it applied last
//! against a new one (the pure [`gammity_config::diff`]), turns every stream change into an
//! [`ApplyPlan`] and hands them to the supervisor, removals first. Because it always diffs
//! against what it really applied, it does not matter how many config events it missed.
//!
//! Per stream it also runs one input tap per used input: a subscriber on the shared source
//! that feeds an [`Analyzer`] with the raw TS. Taps and analyzer handles survive restarts of
//! the stream as long as the input stays the same, so counters do not reset on a reload.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{Settings, Stream};
use gammity_config::{Config, ConfigDiff, StreamChange};
use gammity_core::{
    Analyzer, AnalyzerHandle, ApplyPlan, Demand, PsiVersionStore, RecvError, RegistryConfig,
    RuntimeRegistry, SessionRegistry, SourceFactory, SourceKey, SourceRegistry, StreamId,
    StreamRuntime, StreamSettings, Supervisor, SupervisorConfig, SupervisorView, TaskTracker,
};
use gammity_output::PlayRegistry;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::wiring::{self, StreamAnalyzers, UsedInput, WiringCtx};

/// Session close reason when a stream is removed from the config.
const REASON_STREAM_REMOVED: &str = "stream removed from the config";
/// Wait before an input tap subscribes again after its source failed.
const TAP_RETRY: Duration = Duration::from_secs(1);

/// One input analyzer task.
#[derive(Debug)]
struct Tap {
    source: SourceKey,
    handle: AnalyzerHandle,
    cancel: CancellationToken,
}

/// Runtime state the engine keeps per stream besides the supervisor slot.
#[derive(Debug, Default)]
struct StreamExtras {
    analyzers: StreamAnalyzers,
    /// Input taps by input id.
    taps: HashMap<String, Tap>,
}

/// Applies configs; see the module docs.
#[derive(Debug)]
pub struct Engine {
    supervisor: Supervisor,
    registry: SourceRegistry,
    sessions: SessionRegistry,
    play: PlayRegistry,
    versions: PsiVersionStore,
    runtime: RuntimeRegistry,
    boot: Settings,
    applied: Arc<Config>,
    extras: HashMap<StreamId, StreamExtras>,
    cancel: CancellationToken,
}

impl Engine {
    /// Creates an engine with nothing running. `boot` are the settings the process started
    /// with (bus sizes are taken from them for the whole life of the process).
    pub fn new(boot: &Settings, tracker: TaskTracker) -> Self {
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
        let sessions = SessionRegistry::new();
        let play = PlayRegistry::new(sessions.clone());
        let runtime = RuntimeRegistry::new(supervisor.view(), sessions.clone());
        Self {
            supervisor,
            registry,
            sessions,
            play,
            versions: PsiVersionStore::new(),
            runtime,
            boot: boot.clone(),
            applied: Arc::new(empty_config()),
            extras: HashMap::new(),
            cancel: CancellationToken::new(),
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

    /// Client sessions.
    pub fn sessions(&self) -> &SessionRegistry {
        &self.sessions
    }

    /// Paths of the HTTP-TS outputs.
    pub fn play(&self) -> &PlayRegistry {
        &self.play
    }

    /// The source registry.
    pub fn sources(&self) -> &SourceRegistry {
        &self.registry
    }

    /// The config applied last.
    pub fn applied(&self) -> &Arc<Config> {
        &self.applied
    }

    /// Brings the running streams in line with `config` and returns what changed.
    pub async fn apply(&mut self, config: Arc<Config>) -> ConfigDiff {
        let diff = gammity_config::diff(&self.applied, &config);
        let settings = wiring::stream_settings(&self.boot, &config.settings);
        let mut plans = Vec::new();
        let mut removed = Vec::new();
        let mut built = Vec::new();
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
            let (plan, runtime, used) = self.prepare(stream, &id, settings, change.change);
            plans.push(plan);
            built.push((id, runtime, used));
        }
        tracing::debug!(plans = plans.len(), "applying config");
        self.supervisor.apply_all(plans).await;

        for id in removed {
            if let Some(extras) = self.extras.remove(&id) {
                for tap in extras.taps.into_values() {
                    tap.cancel.cancel();
                }
            }
            let closed = self.sessions.close_stream(&id, REASON_STREAM_REMOVED);
            if closed > 0 {
                tracing::info!(stream = %id, sessions = closed, "closed sessions of removed stream");
            }
            self.runtime.remove(&id);
        }
        for (id, mut runtime, used) in built {
            self.sync_taps(&id, &used);
            if let Some(extras) = self.extras.get(&id) {
                for input in &mut runtime.inputs {
                    input.analyzer = extras.taps.get(&input.id).map(|t| t.handle.clone());
                }
            }
            self.runtime.insert(runtime);
        }
        self.applied = config;
        diff
    }

    /// Builds the plan, the runtime record and the used inputs of one stream.
    fn prepare(
        &mut self,
        stream: &Stream,
        id: &StreamId,
        settings: StreamSettings,
        change: StreamChange,
    ) -> (ApplyPlan, StreamRuntime, Vec<UsedInput>) {
        let extras = self.extras.entry(id.clone()).or_default();
        if change == StreamChange::Add {
            // A new stream starts with fresh counters.
            *extras = StreamExtras::default();
        }
        let ctx = WiringCtx {
            play: &self.play,
            versions: &self.versions,
            settings,
        };
        let b = wiring::build_stream(stream, ctx, &extras.analyzers);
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
            StreamChange::Restart => ApplyPlan::Restart(b.spec),
            _ => ApplyPlan::Add(b.spec),
        };
        (plan, b.runtime, b.used_inputs)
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
        let (plan, mut runtime, used) = self.prepare(stream, &sid, settings, StreamChange::Restart);
        self.supervisor.apply(plan).await;
        self.sync_taps(&sid, &used);
        if let Some(extras) = self.extras.get(&sid) {
            for input in &mut runtime.inputs {
                input.analyzer = extras.taps.get(&input.id).map(|t| t.handle.clone());
            }
        }
        self.runtime.insert(runtime);
        Ok(())
    }

    /// Starts, keeps or stops the input taps of a stream so they match `used`.
    fn sync_taps(&mut self, id: &StreamId, used: &[UsedInput]) {
        let Some(extras) = self.extras.get_mut(id) else {
            return;
        };
        extras.taps.retain(|input_id, tap| {
            let keep = used
                .iter()
                .any(|u| &u.id == input_id && u.factory.key() == tap.source);
            if !keep {
                tap.cancel.cancel();
            }
            keep
        });
        for u in used {
            if extras.taps.contains_key(&u.id) {
                continue;
            }
            let handle = AnalyzerHandle::new();
            let cancel = self.cancel.child_token();
            self.registry.tracker().spawn(run_tap(
                self.registry.clone(),
                Arc::clone(&u.factory),
                handle.clone(),
                cancel.clone(),
            ));
            extras.taps.insert(
                u.id.clone(),
                Tap {
                    source: u.factory.key(),
                    handle,
                    cancel,
                },
            );
        }
    }

    /// Stops every stream, output and input tap, then the sources.
    pub async fn shutdown(&mut self) {
        self.cancel.cancel();
        let ids: Vec<StreamId> = self.extras.keys().cloned().collect();
        for id in &ids {
            self.sessions.close_stream(id, "server shutting down");
        }
        self.supervisor.shutdown().await;
        self.registry.shutdown().await;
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

/// Feeds the raw TS of one source into an analyzer until cancelled.
async fn run_tap(
    registry: SourceRegistry,
    factory: Arc<dyn SourceFactory>,
    handle: AnalyzerHandle,
    cancel: CancellationToken,
) {
    let mut analyzer = Analyzer::new(handle);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while !cancel.is_cancelled() {
        let mut sub = match registry.subscribe(&factory, Demand::all()) {
            Ok(sub) => sub,
            Err(e) => {
                tracing::debug!(source = %factory.key(), "input tap cannot subscribe: {e}");
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(TAP_RETRY) => continue,
                }
            }
        };
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = tick.tick() => analyzer.tick(Instant::now()),
                received = sub.rx().recv() => match received {
                    Ok(chunk) => analyzer.feed_chunk(&chunk, Instant::now()),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                },
            }
        }
        analyzer.reset();
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(TAP_RETRY) => {}
        }
    }
}
