//! [`RuntimeRegistry`]: per stream what the API needs beyond the supervisor view.
//!
//! The runtime that maps the config onto streams (in the `gammity` binary crate) records here,
//! per running stream, how its config was resolved: which inputs exist and which one the stream
//! task uses, the analyzer handles (raw TS per input, outgoing TS per stream), problems found
//! while building the stream (unsupported input type, output that could not be built, fields
//! that are not supported yet). Counters and live status come from the [`SupervisorView`] and
//! the [`SessionRegistry`]; the registry joins them so the API (task 1.9) has one place to
//! read from.
//!
//! Entries are immutable and replaced as a whole on every config apply; readers load them
//! lock-free through an `ArcSwap`.

use std::collections::BTreeMap;
use std::sync::Arc;

use arc_swap::ArcSwap;

use crate::analyzer::AnalyzerHandle;
use crate::output::OutputId;
use crate::session::{SessionRegistry, SessionSnapshot};
use crate::source::{SourceFactory, SourceKey};
use crate::stream::StreamId;
use crate::stream::control::{BackupHandle, StreamEvents};
use crate::stream::on_demand::OnDemand;
use crate::supervisor::{StreamInfo, SupervisorView};

/// Whether a configured stream can run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamStatus {
    /// The stream task runs (or is starting); whether it is on air is in the analyzers.
    Running,
    /// The stream is configured but has no usable input (unsupported type, invalid input);
    /// it is kept in the supervisor without inputs and emits nothing.
    Failed {
        /// Why, for people.
        reason: String,
    },
}

/// One configured input of a stream.
#[derive(Debug, Clone)]
pub struct InputRuntime {
    /// Input id from the config.
    pub id: String,
    /// Input type (`udp`, `http`, `file`, ...).
    pub kind: String,
    /// Disabled inputs are listed but not used.
    pub enabled: bool,
    /// Failover priority, 1 = highest (the configured value or the position in the list).
    pub priority: u32,
    /// Index of the input slot in the stream task, when the stream uses this input.
    pub slot: Option<usize>,
    /// Key of the shared source, when the input could be built.
    pub source: Option<SourceKey>,
    /// Factory of the shared source, when the input could be built. Subscribing with it
    /// shares the running source (EPG extraction taps the input this way).
    pub factory: Option<Arc<dyn SourceFactory>>,
    /// Analyzer of the raw TS of this input, while it is analyzed.
    pub analyzer: Option<AnalyzerHandle>,
    /// Why the input cannot be used, if it cannot.
    pub error: Option<String>,
}

/// An output that could not be built from its config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputProblem {
    /// Output id from the config.
    pub id: OutputId,
    /// Why, for people.
    pub reason: String,
}

/// How one running stream was resolved from the config.
#[derive(Debug, Clone)]
pub struct StreamRuntime {
    /// Stream id.
    pub id: StreamId,
    /// Whether it can run.
    pub status: StreamStatus,
    /// All configured inputs in priority order.
    pub inputs: Vec<InputRuntime>,
    /// Analyzer of the outgoing TS.
    pub output_analyzer: AnalyzerHandle,
    /// Outputs that are configured but not running because they could not be built.
    pub output_problems: Vec<OutputProblem>,
    /// Config fields that are ignored by this build (for example `processing.set_pnr`
    /// before phase 2), as config paths with an explanation.
    pub warnings: Vec<String>,
    /// Failover controller of the stream: policy, manual selection, published state.
    pub backup: BackupHandle,
    /// Manual SCTE-35 cue insertion, when `processing.scte35.insert` is on.
    pub scte35: Option<crate::scte35::Scte35Injector>,
}

/// Why a manual input selection was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectInputError {
    /// The stream does not run.
    #[error("stream '{0}' does not exist or is not running")]
    UnknownStream(String),
    /// The stream has no usable input with this id.
    #[error("input '{0}' does not exist or cannot be used")]
    UnknownInput(String),
}

/// Lock-free registry of [`StreamRuntime`]s, joined with the supervisor and session views.
/// Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct RuntimeRegistry {
    streams: Arc<ArcSwap<BTreeMap<StreamId, Arc<StreamRuntime>>>>,
    view: SupervisorView,
    sessions: SessionRegistry,
    events: StreamEvents,
    on_demand: OnDemand,
}

impl RuntimeRegistry {
    /// An empty registry reading counters from `view` and sessions from `sessions`.
    pub fn new(view: SupervisorView, sessions: SessionRegistry) -> Self {
        let streams = Arc::new(ArcSwap::from_pointee(BTreeMap::new()));
        // The per-viewer limit looks its notice stream up here.
        sessions.set_view(view.clone());
        let on_demand = OnDemand::new(Arc::clone(&streams), view.clone(), sessions.clone());
        Self {
            streams,
            view,
            sessions,
            events: StreamEvents::new(),
            on_demand,
        }
    }

    /// The on-demand state of the streams that start with their first viewer.
    pub fn on_demand(&self) -> &OnDemand {
        &self.on_demand
    }

    /// The stream event bus (input switches and failover events of every stream).
    pub fn events(&self) -> &StreamEvents {
        &self.events
    }

    /// Selects input `input` of stream `id` by hand, or returns the stream to automatic input
    /// selection (`None`). Runtime state only; nothing is written to the config.
    pub fn select_input(&self, id: &StreamId, input: Option<&str>) -> Result<(), SelectInputError> {
        let rt = self
            .get(id)
            .ok_or_else(|| SelectInputError::UnknownStream(id.to_string()))?;
        if let Some(input) = input
            && !rt.inputs.iter().any(|i| i.id == input && i.slot.is_some())
        {
            return Err(SelectInputError::UnknownInput(input.to_owned()));
        }
        rt.backup.select(input.map(str::to_owned));
        Ok(())
    }

    /// All streams, ordered by id.
    pub fn streams(&self) -> Arc<BTreeMap<StreamId, Arc<StreamRuntime>>> {
        self.streams.load_full()
    }

    /// One stream.
    pub fn get(&self, id: &StreamId) -> Option<Arc<StreamRuntime>> {
        self.streams.load().get(id).cloned()
    }

    /// The supervisor's view of a stream (bus, counters, PSI snapshot, outputs).
    pub fn supervised(&self, id: &StreamId) -> Option<StreamInfo> {
        self.view.stream(id)
    }

    /// The input the stream task currently uses.
    pub fn active_input(&self, id: &StreamId) -> Option<InputRuntime> {
        let rt = self.get(id)?;
        let info = self.view.stream(id)?;
        let slot = usize::try_from(info.stats.active_input.get()).ok()?;
        rt.inputs.iter().find(|i| i.slot == Some(slot)).cloned()
    }

    /// Live sessions of a stream.
    pub fn sessions(&self, id: &StreamId) -> Vec<SessionSnapshot> {
        self.sessions
            .snapshots()
            .into_iter()
            .filter(|s| &s.stream == id)
            .collect()
    }

    /// The session registry.
    pub fn session_registry(&self) -> &SessionRegistry {
        &self.sessions
    }

    /// The supervisor view.
    pub fn view(&self) -> &SupervisorView {
        &self.view
    }

    /// Adds or replaces a stream.
    pub fn insert(&self, runtime: StreamRuntime) {
        let runtime = Arc::new(runtime);
        self.streams.rcu(|map| {
            let mut map = BTreeMap::clone(map);
            map.insert(runtime.id.clone(), Arc::clone(&runtime));
            map
        });
    }

    /// Removes a stream.
    pub fn remove(&self, id: &StreamId) {
        self.streams.rcu(|map| {
            let mut map = BTreeMap::clone(map);
            map.remove(id);
            map
        });
    }
}
