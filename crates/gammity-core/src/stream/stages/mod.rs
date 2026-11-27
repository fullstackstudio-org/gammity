//! Processor stages of a stream (task 1.4): `select -> filter_remap -> psi_carousel -> cc_fix`.
//!
//! - [`ProgramSelector`] (the pipeline's [`crate::Selector`]) follows the input PAT/PMT, picks
//!   the program and decides per PID what is copied into the batch. Whenever the selected
//!   program changes it builds a new [`ProgramPlan`] and hands it to the later stages through
//!   [`StageCtx::program`]. The plan is the only shared state; it is an immutable `Arc`
//!   replaced on PSI changes, so the packet path needs no lock.
//! - [`FilterRemap`] applies the plan's PID table in place (drop, remap, PCR-only).
//! - [`PsiCarousel`] inserts the regenerated PAT/PMT at their interval.
//! - [`CcFix`] keeps continuity counters continuous across input switches.
//!
//! [`ProcessingSpec`] is the core-side description of `processing` in the config, with numeric
//! PIDs only; task 1.8 maps the config onto it (selectors follow in task 2.2).
//! [`ProcessorFactory`] turns a spec into a [`Pipeline`].

pub mod carousel;
pub mod cc_fix;
pub mod filter_remap;
pub mod select;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gammity_ts::{Pat, Pmt};

use crate::analyzer::{AnalyzerHandle, AnalyzerStage};
use crate::stream::{PacketStage, Pipeline, PipelineFactory, StageCtx, StreamId};

pub use carousel::{Carousel, CarouselError, PsiCarousel, PsiVersionStore, TableKey};
pub use cc_fix::CcFix;
pub use filter_remap::{FilterRemap, PidAction, PidTable};
pub use select::ProgramSelector;

/// Default PAT and PMT repetition interval.
pub const DEFAULT_PSI_INTERVAL: Duration = Duration::from_millis(100);

/// How PSI of the input is handled (`processing.psi.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PsiMode {
    /// Rebuild PAT and PMT for the selected program and send them from the carousel.
    #[default]
    Regenerate,
    /// Forward everything (PSI included) except `drop_pids`; no remapping, no regeneration.
    Passthrough,
}

/// One explicit PID rewrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidMapping {
    /// Input PID.
    pub from: u16,
    /// Output PID (0x0010..=0x1FFE; other values are ignored).
    pub to: u16,
}

/// Core-side processing description of one stream (numeric PIDs only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessingSpec {
    /// PSI handling.
    pub psi_mode: PsiMode,
    /// Program to select; `None` selects the first program of the PAT.
    pub pnr: Option<u16>,
    /// Input PIDs to remove.
    pub drop_pids: Vec<u16>,
    /// When not empty: only these input elementary-stream PIDs pass (regenerate mode).
    pub keep_pids: Vec<u16>,
    /// Explicit rewrites of input PIDs (elementary streams, PMT PID; regenerate mode).
    pub pid_map: Vec<PidMapping>,
    /// PAT repetition interval.
    pub pat_interval: Duration,
    /// PMT repetition interval.
    pub pmt_interval: Duration,
}

impl Default for ProcessingSpec {
    fn default() -> Self {
        Self {
            psi_mode: PsiMode::Regenerate,
            pnr: None,
            drop_pids: Vec::new(),
            keep_pids: Vec::new(),
            pid_map: Vec::new(),
            pat_interval: DEFAULT_PSI_INTERVAL,
            pmt_interval: DEFAULT_PSI_INTERVAL,
        }
    }
}

impl ProcessingSpec {
    /// The output PID for input `pid` according to `pid_map` (identity when not mapped).
    pub fn mapped(&self, pid: u16) -> u16 {
        self.pid_map
            .iter()
            .find(|m| m.from == pid && (0x0010..0x1FFF).contains(&m.to))
            .map_or(pid, |m| m.to)
    }

    /// Whether input `pid` passes `keep_pids`/`drop_pids`.
    pub fn passes(&self, pid: u16) -> bool {
        (self.keep_pids.is_empty() || self.keep_pids.contains(&pid))
            && !self.drop_pids.contains(&pid)
    }
}

/// The selected input program as seen by [`ProgramSelector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputProgram {
    /// `transport_stream_id` of the input PAT.
    pub transport_stream_id: u16,
    /// PMT PID in the input.
    pub pmt_pid: u16,
    /// The input PMT.
    pub pmt: Pmt,
}

/// Regenerated PSI of the output (regenerate mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPsi {
    /// Output PAT (version is decided by the carousel).
    pub pat: Pat,
    /// PMT PID in the output.
    pub pmt_pid: u16,
    /// Output PMT (version is decided by the carousel).
    pub pmt: Pmt,
}

/// What the stages need to know about the selected program; rebuilt by [`ProgramSelector`]
/// on every PSI change and shared read-only through [`StageCtx::program`].
pub struct ProgramPlan {
    /// Increases with every new plan of one selector.
    pub generation: u64,
    /// PSI mode the plan was built for.
    pub mode: PsiMode,
    /// Per input PID: drop, forward (possibly remapped) or forward PCR only.
    pub table: PidTable,
    /// The input program, once its PMT is known.
    pub input: Option<InputProgram>,
    /// Regenerated PAT/PMT (regenerate mode, once the input PMT is known).
    pub output: Option<OutputPsi>,
    /// PCR PID of the output, if the program has one and it is known.
    pub pcr_pid: Option<u16>,
}

impl fmt::Debug for ProgramPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgramPlan")
            .field("generation", &self.generation)
            .field("mode", &self.mode)
            .field("input", &self.input)
            .field("output", &self.output)
            .field("pcr_pid", &self.pcr_pid)
            .finish_non_exhaustive()
    }
}

/// Builds the processor pipeline (`select -> filter_remap -> psi_carousel -> cc_fix`, plus an
/// optional output analyzer) from a [`ProcessingSpec`].
#[derive(Debug, Clone)]
pub struct ProcessorFactory {
    spec: Arc<ProcessingSpec>,
    versions: Option<(PsiVersionStore, StreamId)>,
    analyzer: Option<AnalyzerHandle>,
}

impl ProcessorFactory {
    /// Creates a factory for `spec`.
    pub fn new(spec: ProcessingSpec) -> Self {
        Self {
            spec: Arc::new(spec),
            versions: None,
            analyzer: None,
        }
    }

    /// Keeps PSI version numbers of this stream in `store`, so they never jump back when the
    /// stream task restarts (hot reload).
    #[must_use]
    pub fn with_version_store(mut self, store: PsiVersionStore, stream: StreamId) -> Self {
        self.versions = Some((store, stream));
        self
    }

    /// Appends an [`AnalyzerStage`] that analyzes the outgoing TS into `handle`.
    #[must_use]
    pub fn with_output_analyzer(mut self, handle: AnalyzerHandle) -> Self {
        self.analyzer = Some(handle);
        self
    }

    /// The spec.
    pub fn spec(&self) -> &ProcessingSpec {
        &self.spec
    }
}

impl PipelineFactory for ProcessorFactory {
    fn build(&self) -> Pipeline {
        let mut carousel = PsiCarousel::new(Arc::clone(&self.spec));
        if let Some((store, stream)) = &self.versions {
            carousel = carousel.with_version_store(store.clone(), stream.clone());
        }
        let mut stages: Vec<Box<dyn PacketStage>> = vec![
            Box::new(FilterRemap::new()),
            Box::new(carousel),
            Box::new(CcFix::new()),
        ];
        if let Some(h) = &self.analyzer {
            stages.push(Box::new(AnalyzerStage::new(h.clone())));
        }
        Pipeline {
            selector: Box::new(ProgramSelector::new(Arc::clone(&self.spec))),
            stages,
        }
    }
}

/// The plan currently in `ctx`, if any.
pub(crate) fn plan(ctx: &StageCtx) -> Option<&ProgramPlan> {
    ctx.program.as_deref()
}
