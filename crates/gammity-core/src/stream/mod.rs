//! Streams: runtime spec, processing stages and the stream task.
//!
//! A stream takes chunks from its active input (a [`crate::SourceSubscription`]), runs them
//! through a [`Pipeline`] (a [`Selector`] that copies packets into the stream's own
//! [`TsBatch`], then a chain of in-place [`PacketStage`]s) and publishes the result on its
//! stream bus in chunks of at most 7 packets. Which input is active is decided by the
//! stream's failover controller ([`backup::BackupController`]).

pub mod backup;
pub mod control;
pub mod health;
pub mod on_demand;
pub mod splice;
pub mod stages;
pub(crate) mod task;

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::analyzer::AnalyzerHandle;
use crate::batch::TsBatch;
use crate::bus::STREAM_BUS_CAPACITY;
use crate::chunk::TsChunk;
use crate::output::OutputSpec;
use crate::source::{Demand, SourceFactory};

pub use control::BackupHandle;
pub use task::StreamError;

/// Identity of a stream (from the config).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamId(Arc<str>);

impl StreamId {
    /// Wraps an id.
    pub fn new(id: impl AsRef<str>) -> Self {
        Self(Arc::from(id.as_ref()))
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Descriptive data of a stream that can change without touching the datapath.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamMeta {
    /// Display name.
    pub name: String,
}

/// Datapath tunables of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSettings {
    /// A partial chunk is published after this long (`settings.flush_ms`).
    pub flush: Duration,
    /// Packets per published chunk (7 = 1316 bytes, one UDP datagram).
    pub chunk_packets: usize,
    /// Maximum input chunks processed per wake-up before yielding.
    pub budget: usize,
    /// Capacity of the stream bus, in chunks.
    pub bus_capacity: usize,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            flush: Duration::from_millis(5),
            chunk_packets: 7,
            budget: 64,
            bus_capacity: STREAM_BUS_CAPACITY,
        }
    }
}

/// One input slot of a stream: which source to use and what is needed from it.
#[derive(Debug, Clone)]
pub struct InputSlotSpec {
    /// Input id from the config.
    pub id: String,
    /// Builds (or identifies, via its key) the shared source.
    pub source: Arc<dyn SourceFactory>,
    /// What this input needs from the source (program numbers for MPTS, later DVB).
    pub demand: Demand,
    /// Selected program, for the PSI health check (`None`: the first program of the PAT).
    pub pnr: Option<u16>,
    /// Failover priority, 1 = highest.
    pub priority: u32,
    /// Default grace after the input starts before it may count as unavailable (per type).
    pub initial_delay: Duration,
    /// Default window without data after which the input counts as `no_data` (per type); the
    /// failover policy can override it.
    pub no_data_after: Duration,
    /// Analyzer of the raw TS of this input, fed while the input runs.
    pub analyzer: AnalyzerHandle,
    /// When set, the `scrambled` failover criterion comes from this signal (written by a
    /// processing stage such as a descrambler) instead of the raw analyzer; see
    /// [`health::HealthSignal`].
    pub health: Option<health::HealthSignal>,
}

impl InputSlotSpec {
    /// A slot with id `id`, priority 1, an initial delay of 5 s and a fresh analyzer handle.
    pub fn new(id: impl Into<String>, source: Arc<dyn SourceFactory>, demand: Demand) -> Self {
        Self {
            id: id.into(),
            source,
            demand,
            pnr: None,
            priority: 1,
            initial_delay: Duration::from_secs(5),
            no_data_after: health::NO_DATA_AFTER,
            analyzer: AnalyzerHandle::new(),
            health: None,
        }
    }

    /// Sets the priority.
    #[must_use]
    pub fn with_priority(mut self, priority: u32) -> Self {
        self.priority = priority;
        self
    }

    /// Takes the `scrambled` criterion from `signal` (see [`health::HealthSignal`]).
    #[must_use]
    pub fn with_health_signal(mut self, signal: health::HealthSignal) -> Self {
        self.health = Some(signal);
        self
    }

    /// Sets the default initial delay.
    #[must_use]
    pub fn with_initial_delay(mut self, delay: Duration) -> Self {
        self.initial_delay = delay;
        self
    }
}

/// Runtime description of one stream, built from the config by the reload logic (task 1.8).
#[derive(Debug, Clone)]
pub struct StreamSpec {
    /// Unique id.
    pub id: StreamId,
    /// Descriptive data.
    pub meta: StreamMeta,
    /// Input slots in config order; the failover controller picks the active one.
    pub inputs: Vec<InputSlotSpec>,
    /// Failover policy, manual selection and published controller state; lives as long as the
    /// stream.
    pub backup: BackupHandle,
    /// Builds the processing pipeline; called again on every (re)start of the stream task.
    pub pipeline: Arc<dyn PipelineFactory>,
    /// Outputs on the stream bus.
    pub outputs: Vec<OutputSpec>,
    /// Datapath tunables.
    pub settings: StreamSettings,
    /// Cluster alignment (`streams[].align`): a playout buffer between the stages and the
    /// stream bus. `None`: the stages publish straight to the bus.
    pub align: Option<crate::align::AlignHandle>,
}

/// The inputs of a running stream as the supervisor hands them to its stream task, which
/// applies a new set without restarting where it can ([`StreamSpec`] changes that only touch
/// inputs not on air; see `ApplyPlan::ReconcileInputs`).
#[derive(Debug, Clone)]
pub struct LiveInputs {
    /// Input slots in config order.
    pub inputs: Vec<InputSlotSpec>,
    /// The pipeline factory that goes with them (used by the next start of the task).
    pub pipeline: Arc<dyn PipelineFactory>,
    /// Bumped when the processing changed: the running task then swaps its pipeline for one
    /// built from `pipeline`, between two input chunks (`ApplyPlan::ReconcileProcessing`).
    pub processing: u64,
}

impl LiveInputs {
    /// The inputs and pipeline of `spec`, with processing generation `processing`.
    pub fn of(spec: &StreamSpec, processing: u64) -> Self {
        Self {
            inputs: spec.inputs.clone(),
            pipeline: Arc::clone(&spec.pipeline),
            processing,
        }
    }
}

/// Whether two input slots are the same input for a running stream: same id, same source
/// (key), same demand and program, same timings and no descrambling signal. Only the priority
/// may differ. A kept input keeps its running monitor and health.
pub(crate) fn same_input(a: &InputSlotSpec, b: &InputSlotSpec) -> bool {
    a.id == b.id
        && a.source.key() == b.source.key()
        && a.demand == b.demand
        && a.pnr == b.pnr
        && a.initial_delay == b.initial_delay
        && a.no_data_after == b.no_data_after
        && a.health.is_none()
        && b.health.is_none()
}

/// Context handed to selectors and stages on every call. The stream task keeps one context
/// for the life of the pipeline, so it also carries state the selector shares with the stages.
#[derive(Debug, Clone)]
pub struct StageCtx {
    /// Current time (tokio clock, so tests with paused time are deterministic).
    pub now: Instant,
    /// Index of the active input slot.
    pub input: usize,
    /// During [`Pipeline::input_switch`] only: the PAT/PMT already known of the new input, so
    /// the selector can switch to its program plan without waiting for the next PMT.
    pub input_psi: Option<Arc<crate::analyzer::PsiSnapshot>>,
    /// During [`Pipeline::input_switch`] only: where the new input was spliced in (its first
    /// picture's timestamps and PCR), for the timestamp stage. `None` for a hard cut.
    pub splice: Option<splice::SpliceInfo>,
    /// Program number to select from the input on air (`None`: the spec's `pnr`, or the first
    /// program of the PAT).
    pub input_pnr: Option<u16>,
    /// The selected program and its PID plan, published by the selector
    /// ([`stages::ProgramSelector`]) and read by the later stages. Replaced (never mutated)
    /// when the PSI changes.
    pub program: Option<Arc<stages::ProgramPlan>>,
    /// `(output PTS, offset)` written by the timeline stage when the offset it adds to PTS
    /// may have changed: from that picture of the clock stream on, source PTS = output PTS
    /// minus offset. Drained by the stream task after every run of the stages (an aligned
    /// stream reads it; see [`crate::align`]).
    pub timeline_ledger: Vec<(u64, i64)>,
    /// `(output PCR, PCR offset)` (27 MHz) written by the timeline stage at the first PCR after
    /// the offset it adds to PCR may have changed: from that PCR packet on, source PCR =
    /// output PCR minus offset. Drained like `timeline_ledger`; it is what an aligned stream
    /// without a clear video stream keys its PCR grid by.
    pub timeline_pcr_ledger: Vec<(u64, i64)>,
}

impl StageCtx {
    /// Creates a context without a program plan.
    pub fn new(now: Instant, input: usize) -> Self {
        Self {
            now,
            input,
            input_psi: None,
            splice: None,
            input_pnr: None,
            program: None,
            timeline_ledger: Vec::new(),
            timeline_pcr_ledger: Vec::new(),
        }
    }
}

/// State that one run of a stream's pipeline leaves for the next run of the same stream.
///
/// The supervisor keeps one per stream slot, next to the stream bus: outputs stay subscribed
/// to that bus while the stream task restarts (hot reload, crash), so what they receive must
/// continue where the previous pipeline stopped. Stages write into it when the pipeline stops
/// ([`PacketStage::suspend`]) and read it when a new pipeline starts ([`PacketStage::resume`]).
/// The lock is taken only at those two moments, never on the packet path.
#[derive(Debug, Clone, Default)]
pub struct StreamCarry(Arc<Mutex<CarryState>>);

impl StreamCarry {
    /// Creates an empty carry (a stream that never ran).
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `f` on the carried state.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut CarryState) -> R) -> R {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut state)
    }
}

/// The carried state itself; see [`StreamCarry`].
#[derive(Default)]
pub struct CarryState {
    /// Last continuity counter per output PID (`0xFF` = none), from [`stages::CcFix`].
    pub(crate) cc_last_out: Option<Box<[u8; 0x2000]>>,
}

impl fmt::Debug for CarryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CarryState")
            .field("cc_last_out", &self.cc_last_out.is_some())
            .finish()
    }
}

/// Copies packets of an input chunk into the stream's batch. This is the one copy per
/// forwarded packet on the datapath; only what the selector copies reaches the stages.
pub trait Selector: Send {
    /// Appends the wanted packets of `chunk` to `batch`.
    fn select(&mut self, chunk: &TsChunk, batch: &mut TsBatch, ctx: &mut StageCtx);

    /// Called when the active input changes (redundancy switch).
    fn on_input_switch(&mut self, _ctx: &mut StageCtx) {}
}

/// In-place processing step of a stream pipeline. Batch-oriented, so a bitslice
/// descrambler fits later. Works on the batch window only.
pub trait PacketStage: Send {
    /// Processes the packets in the batch window (rewrite, drop, insert).
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx);

    /// Called when the active input changes (redundancy switch).
    fn on_input_switch(&mut self, _ctx: &mut StageCtx) {}

    /// When this stage wants to run even if no input arrives (for example the PSI carousel
    /// when its next table is due). The stream task then runs the stage chain on an empty
    /// batch window shortly after this instant; see the stream task docs.
    fn next_wakeup(&self) -> Option<Instant> {
        None
    }

    /// Called once before the first packet when the pipeline starts on a stream that ran
    /// before (restart, hot reload), with what the previous pipeline left in `carry`.
    fn resume(&mut self, _carry: &CarryState, _ctx: &mut StageCtx) {}

    /// Called when the pipeline stops (also when the stream task panics or is aborted);
    /// saves what the next pipeline of the same stream needs.
    fn suspend(&mut self, _carry: &mut CarryState) {}

    /// Whether this stage trims the new input's audio after a switch so it continues where
    /// the old input's audio ended (the timestamp stage); the switch then lets the new audio
    /// start early (see [`crate::stream::splice`]).
    fn trims_audio_on_switch(&self) -> bool {
        false
    }
}

/// Selector that forwards every packet.
#[derive(Debug, Default, Clone, Copy)]
pub struct PassAll;

impl Selector for PassAll {
    fn select(&mut self, chunk: &TsChunk, batch: &mut TsBatch, _ctx: &mut StageCtx) {
        if let Err(e) = batch.extend_from_packets(chunk.data()) {
            tracing::debug!(error = %e, "dropping malformed input chunk");
        }
    }
}

/// A selector plus its stage chain.
pub struct Pipeline {
    /// Copies packets from input chunks into the batch.
    pub selector: Box<dyn Selector>,
    /// Stages, run in order on every batch.
    pub stages: Vec<Box<dyn PacketStage>>,
}

impl fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pipeline")
            .field("stages", &self.stages.len())
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    /// Tells the selector and every stage, in order, that the active input changed.
    pub fn input_switch(&mut self, ctx: &mut StageCtx) {
        self.selector.on_input_switch(ctx);
        for stage in &mut self.stages {
            stage.on_input_switch(ctx);
        }
    }

    /// How far (90 kHz) before the cut the new input's audio may start on a switch: 1.5 s
    /// when a stage trims it to where the old audio ended, else 0.
    pub fn audio_lead(&self) -> u64 {
        if self.stages.iter().any(|s| s.trims_audio_on_switch()) {
            135_000
        } else {
            0
        }
    }

    /// Forwards everything unchanged.
    pub fn passthrough() -> Self {
        Self {
            selector: Box::new(PassAll),
            stages: Vec::new(),
        }
    }
}

/// Builds a fresh [`Pipeline`] for a stream (placeholder for the processing config; the
/// processor stages of task 1.4 plug in here).
pub trait PipelineFactory: Send + Sync + fmt::Debug + 'static {
    /// Builds the pipeline; called on every (re)start of the stream task.
    fn build(&self) -> Pipeline;
}

/// Factory for [`Pipeline::passthrough`].
#[derive(Debug, Default, Clone, Copy)]
pub struct PassthroughPipeline;

impl PipelineFactory for PassthroughPipeline {
    fn build(&self) -> Pipeline {
        Pipeline::passthrough()
    }
}
