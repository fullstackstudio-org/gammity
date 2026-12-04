//! Processor stages of a stream: `select -> filter_remap -> timeline -> psi_carousel -> cc_fix`.
//!
//! - [`ProgramSelector`] (the pipeline's [`crate::Selector`]) follows the input PAT/PMT and
//!   SDT, picks the program and decides per PID what is copied into the batch. Whenever the
//!   selected program (or what the input SDT says about it) changes it builds a new
//!   [`ProgramPlan`] and hands it to the later stages through [`StageCtx::program`]. The plan is
//!   the only shared state; it is an immutable `Arc` replaced on PSI changes, so the packet
//!   path needs no lock. The selector also forwards SI that passes (CAT, NIT, TDT/TOT) and
//!   rewrites the EIT of the selected service to the outgoing ids.
//! - [`FilterRemap`] applies the plan's PID table in place (drop, remap, PCR-only).
//! - [`PsiCarousel`] inserts the regenerated PAT/PMT/SDT (and a generated TDT and EIT) at
//!   their interval.
//! - [`Timeline`] (only with [`Timestamps::Continuous`], the default) rebases PCR, PTS and DTS
//!   on an input switch so the output timeline continues.
//! - [`CcFix`] keeps continuity counters continuous across input switches.
//!
//! Two stage slots ([`StageSlot`]) let a caller add its own stages without core knowing what
//! they do: right after `select` (the descrambler of CAS sits there and sees the ECM/EMM PIDs
//! of [`ProgramPlan::ca`]) and right after `filter_remap`. Without registered stages the
//! pipeline is exactly the four stages above. CA data handling is described in [`ca`].
//!
//! [`ProcessingSpec`] is the core-side description of `processing` in the config; PID
//! selectors stay symbolic ([`PidRef`]) and are resolved against every new PMT
//! ([`layout::resolve`]). [`ProcessorFactory`] turns a spec into a [`Pipeline`].

pub mod ca;
pub mod carousel;
pub mod cc_fix;
pub mod custom;
pub mod eit_feed;
pub mod filter_remap;
pub mod layout;
pub mod psi_builder;
pub mod select;
pub(crate) mod si;
pub mod timeline;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gammity_ts::{Pat, Pmt};

use crate::analyzer::{AnalyzerHandle, AnalyzerStage};
use crate::stream::{PacketStage, Pipeline, PipelineFactory, StageCtx, StreamId};
use crate::time_offset::TotSpec;

pub use ca::{CaMode, CaPlan, CaSelect, EcmStream, EmmStream, is_scrambled_program};
pub use carousel::{Carousel, CarouselError, PsiCarousel, PsiVersionStore, TableKey, TablePart};
pub use cc_fix::CcFix;
pub use custom::{CustomTableSpec, CustomTables};
pub use eit_feed::{EitFeed, LiveEit, SiPart, SiTable};
pub use filter_remap::{FilterRemap, PidAction, PidTable};
pub use layout::{
    CODEC_NAMES, Lang, Languages, PidLayout, PidRef, SelectKind, StreamSelect, canonical_lang,
    chosen_alternative, codec_by_name, lang_eq, present_pids, select_pids,
};
pub use psi_builder::{InputService, LiveService, PmtHook, ServiceSpec};
pub use select::ProgramSelector;
pub use timeline::Timeline;

/// Default PAT and PMT repetition interval.
pub const DEFAULT_PSI_INTERVAL: Duration = Duration::from_millis(100);

/// Default SDT repetition interval.
pub const DEFAULT_SDT_INTERVAL: Duration = Duration::from_millis(500);

/// Interval of a generated TDT.
pub const TDT_INTERVAL: Duration = Duration::from_secs(5);

/// How PSI of the input is handled (`processing.psi.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PsiMode {
    /// Rebuild PAT, PMT and SDT for the selected program and send them from the carousel.
    #[default]
    Regenerate,
    /// Forward everything (PSI included) except `drop_pids`; no remapping, no regeneration.
    Passthrough,
}

/// How output timestamps behave on an input switch (`processing.timestamps`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Timestamps {
    /// PCR, PTS and DTS are rebased on a switch so the output timeline continues
    /// ([`Timeline`]); no discontinuity is signalled.
    #[default]
    Continuous,
    /// Every input keeps its own clock; a switch is signalled with the
    /// `discontinuity_indicator` on the PCR PID.
    Passthrough,
}

/// Pass or drop an SI table of the input (regenerate mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SiPolicy {
    /// Forward it (the EIT is rewritten to the outgoing ids).
    #[default]
    Pass,
    /// Remove it.
    Drop,
}

/// Handling of the EIT actual of the selected service (PID 0x12) in regenerate mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EitPolicy {
    /// Forward it with the ids rewritten to the outgoing ones.
    #[default]
    Pass,
    /// Remove it.
    Drop,
    /// Remove it and send the EIT generated from the stream's EPG channel instead (see
    /// [`LiveEit`] and [`ProcessorFactory::with_eit`]).
    Generate,
}

/// Handling of TDT/TOT (PID 0x14) in regenerate mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TdtPolicy {
    /// Forward TDT and TOT of the input.
    #[default]
    Pass,
    /// Remove them.
    Drop,
    /// Remove them and send a TDT from the system clock every [`TDT_INTERVAL`], plus a TOT
    /// when [`SiTables::tot`] is set.
    Generate,
}

/// SI tables of the input besides PAT/PMT/SDT (`processing.psi.{nit,eit,cat,tdt}`). SDT other,
/// BAT and EIT other are always dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiTables {
    /// NIT (PID 0x10, forwarded unchanged).
    pub nit: SiPolicy,
    /// EIT actual of the selected service (PID 0x12, ids rewritten), or generated.
    pub eit: EitPolicy,
    /// CAT (PID 0x01, forwarded unchanged).
    pub cat: SiPolicy,
    /// TDT/TOT (PID 0x14).
    pub tdt: TdtPolicy,
    /// The TOT sent next to a generated TDT (only with [`TdtPolicy::Generate`]).
    pub tot: Option<TotSpec>,
}

impl Default for SiTables {
    /// The config defaults: NIT and CAT dropped, EIT and TDT/TOT passed.
    fn default() -> Self {
        Self {
            nit: SiPolicy::Drop,
            eit: EitPolicy::Pass,
            cat: SiPolicy::Drop,
            tdt: TdtPolicy::Pass,
            tot: None,
        }
    }
}

/// One explicit PID rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidMapping {
    /// Input PID or selector (only the first matching stream is rewritten).
    pub from: PidRef,
    /// Output PID (0x0010..=0x1FFE; other values are ignored).
    pub to: u16,
}

/// Core-side processing description of one stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessingSpec {
    /// PSI handling.
    pub psi_mode: PsiMode,
    /// Program to select; `None` selects the first program of the PAT.
    pub pnr: Option<u16>,
    /// Input PIDs or selectors to remove.
    pub drop_pids: Vec<PidRef>,
    /// When not empty: only these input elementary streams pass (regenerate mode).
    pub keep_pids: Vec<PidRef>,
    /// Explicit rewrites of input PIDs (elementary streams, PMT PID; regenerate mode).
    pub pid_map: Vec<PidMapping>,
    /// Output PID layout.
    pub pid_layout: PidLayout,
    /// Language filters and preferences.
    pub languages: Languages,
    /// Outgoing program number (PAT, PMT, SDT, EIT); `None` keeps the input's.
    pub set_pnr: Option<u16>,
    /// Outgoing `transport_stream_id` (PAT, SDT, EIT); `None` keeps the input's.
    pub set_tsid: Option<u16>,
    /// Outgoing `original_network_id` (SDT, EIT); `None` keeps the input's.
    pub set_onid: Option<u16>,
    /// Handling of the other SI tables.
    pub tables: SiTables,
    /// PAT repetition interval.
    pub pat_interval: Duration,
    /// PMT repetition interval.
    pub pmt_interval: Duration,
    /// SDT repetition interval.
    pub sdt_interval: Duration,
    /// Handling of CA descriptors, ECM, EMM and CAT (`processing.ca`).
    pub ca: CaMode,
    /// Per input slot (index of [`StageCtx::input`]): what the input needs from the CA data
    /// because it descrambles; `None` (or a missing entry) for an input that does not.
    pub ca_select: Vec<Option<CaSelect>>,
    /// SCTE-35 cue insertion (`processing.scte35`): with `insert` the regenerated PMT gets an
    /// SCTE-35 stream on `pid` when the input has none there.
    pub scte35: crate::scte35::Scte35Spec,
    /// Output timestamps across input switches.
    pub timestamps: Timestamps,
    /// The operator's own tables (`processing.psi.custom_tables`, regenerate mode).
    pub custom_tables: Vec<CustomTableSpec>,
}

impl ProcessingSpec {
    /// The CA selection of input slot `input`, if it descrambles.
    #[must_use]
    pub fn ca_select_for(&self, input: usize) -> Option<&CaSelect> {
        self.ca_select.get(input).and_then(Option::as_ref)
    }

    /// The CA mode in force while input slot `input` is on air (`Strip` or `Pass`).
    #[must_use]
    pub fn ca_mode_for(&self, input: usize) -> CaMode {
        self.ca.effective(self.ca_select_for(input).is_some())
    }
}

impl Default for ProcessingSpec {
    fn default() -> Self {
        Self {
            psi_mode: PsiMode::Regenerate,
            pnr: None,
            drop_pids: Vec::new(),
            keep_pids: Vec::new(),
            pid_map: Vec::new(),
            pid_layout: PidLayout::Preserve,
            languages: Languages::default(),
            set_pnr: None,
            set_tsid: None,
            set_onid: None,
            tables: SiTables::default(),
            pat_interval: DEFAULT_PSI_INTERVAL,
            pmt_interval: DEFAULT_PSI_INTERVAL,
            sdt_interval: DEFAULT_SDT_INTERVAL,
            ca: CaMode::Auto,
            ca_select: Vec::new(),
            scte35: crate::scte35::Scte35Spec::default(),
            timestamps: Timestamps::Continuous,
            custom_tables: Vec::new(),
        }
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
    /// What the input SDT actual says about the selected service, once seen.
    pub input_service: Option<InputService>,
    /// CA mode in force for the input on air (`Strip` or `Pass`).
    pub ca_mode: CaMode,
    /// ECM/EMM streams of the program, when the input on air descrambles
    /// ([`ProcessingSpec::ca_select`]) and its PMT is known.
    pub ca: Option<CaPlan>,
    /// PIDs the selector copies into the batch even when the table drops them (ECM, and with
    /// EMM the CAT and the EMM PIDs), sorted. `filter_remap` removes them again unless they pass.
    pub ca_pids: Vec<u16>,
}

impl ProgramPlan {
    /// Whether the selector copies `pid` into the batch for a stage although the table may
    /// drop it.
    #[inline]
    pub fn copies_for_ca(&self, pid: u16) -> bool {
        !self.ca_pids.is_empty() && self.ca_pids.binary_search(&pid).is_ok()
    }
}

impl fmt::Debug for ProgramPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgramPlan")
            .field("generation", &self.generation)
            .field("mode", &self.mode)
            .field("input", &self.input)
            .field("output", &self.output)
            .field("pcr_pid", &self.pcr_pid)
            .field("input_service", &self.input_service)
            .field("ca_mode", &self.ca_mode)
            .field("ca", &self.ca)
            .finish_non_exhaustive()
    }
}

/// Where an extra stage goes in the processor pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageSlot {
    /// Between `select` and `filter_remap`: sees input PIDs, including the ECM/EMM PIDs the
    /// selector copies for [`ProgramPlan::ca`].
    AfterSelect,
    /// Between `filter_remap` and `psi_carousel`: sees output PIDs.
    AfterFilter,
}

/// Builds one extra stage for every new pipeline (every (re)start of the stream task).
pub trait StageFactory: Send + Sync + fmt::Debug + 'static {
    /// Builds the stage.
    fn build(&self) -> Box<dyn PacketStage>;
}

/// Builds the processor pipeline (`select -> filter_remap -> psi_carousel -> cc_fix`, plus an
/// optional output analyzer and the extra stages of [`ProcessorFactory::with_stage`]) from a
/// [`ProcessingSpec`].
#[derive(Debug, Clone)]
pub struct ProcessorFactory {
    spec: Arc<ProcessingSpec>,
    versions: Option<(PsiVersionStore, StreamId)>,
    analyzer: Option<AnalyzerHandle>,
    service: LiveService,
    eit: Option<LiveEit>,
    hooks: Arc<[Arc<dyn PmtHook>]>,
    stages: Arc<[(StageSlot, Arc<dyn StageFactory>)]>,
    scte35: Option<crate::scte35::Scte35Injector>,
}

impl ProcessorFactory {
    /// Creates a factory for `spec`.
    pub fn new(spec: ProcessingSpec) -> Self {
        Self {
            spec: Arc::new(spec),
            versions: None,
            analyzer: None,
            service: LiveService::default(),
            eit: None,
            hooks: Arc::from(Vec::new()),
            stages: Arc::from(Vec::new()),
            scte35: None,
        }
    }

    /// Sends the cues of `injector` (manual SCTE-35 insertion) right after `filter_remap`.
    #[must_use]
    pub fn with_scte35(mut self, injector: crate::scte35::Scte35Injector) -> Self {
        self.scte35 = Some(injector);
        self
    }

    /// Adds a stage in `slot`. Stages of one slot run in the order they were added.
    #[must_use]
    pub fn with_stage(mut self, slot: StageSlot, factory: Arc<dyn StageFactory>) -> Self {
        let mut stages: Vec<(StageSlot, Arc<dyn StageFactory>)> =
            self.stages.iter().cloned().collect();
        stages.push((slot, factory));
        self.stages = Arc::from(stages);
        self
    }

    /// Number of extra stages added with [`ProcessorFactory::with_stage`].
    pub fn extra_stages(&self) -> usize {
        self.stages.len()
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

    /// Takes the SDT service settings from `service`. Changes to it reach running pipelines
    /// without a restart.
    #[must_use]
    pub fn with_service(mut self, service: LiveService) -> Self {
        self.service = service;
        self
    }

    /// Takes the generated EIT from `eit` (used when the spec's EIT policy is
    /// [`EitPolicy::Generate`]). New feeds reach running pipelines without a restart.
    #[must_use]
    pub fn with_eit(mut self, eit: LiveEit) -> Self {
        self.eit = Some(eit);
        self
    }

    /// The live EIT handle, if any.
    pub fn eit(&self) -> Option<&LiveEit> {
        self.eit.as_ref()
    }

    /// Adds a hook that may adjust the descriptors of the regenerated PMT.
    #[must_use]
    pub fn with_pmt_hook(mut self, hook: Arc<dyn PmtHook>) -> Self {
        let mut hooks: Vec<Arc<dyn PmtHook>> = self.hooks.iter().cloned().collect();
        hooks.push(hook);
        self.hooks = Arc::from(hooks);
        self
    }

    /// The spec.
    pub fn spec(&self) -> &ProcessingSpec {
        &self.spec
    }

    /// The live service settings.
    pub fn service(&self) -> &LiveService {
        &self.service
    }
}

impl PipelineFactory for ProcessorFactory {
    fn build(&self) -> Pipeline {
        let mut carousel =
            PsiCarousel::new(Arc::clone(&self.spec)).with_service(self.service.clone());
        if let Some((store, stream)) = &self.versions {
            carousel = carousel.with_version_store(store.clone(), stream.clone());
        }
        if let Some(eit) = &self.eit {
            carousel = carousel.with_eit(eit.clone());
        }
        let extra = |slot: StageSlot| {
            self.stages
                .iter()
                .filter(move |(s, _)| *s == slot)
                .map(|(_, f)| f.build())
        };
        let mut stages: Vec<Box<dyn PacketStage>> = Vec::with_capacity(4 + self.stages.len());
        stages.extend(extra(StageSlot::AfterSelect));
        stages.push(Box::new(FilterRemap::new()));
        if let Some(injector) = &self.scte35 {
            stages.push(Box::new(injector.stage()));
        }
        stages.extend(extra(StageSlot::AfterFilter));
        let continuous = self.spec.timestamps == Timestamps::Continuous;
        if continuous {
            stages.push(Box::new(Timeline::new()));
        }
        stages.push(Box::new(carousel));
        stages.push(Box::new(
            CcFix::new().with_switch_discontinuity(!continuous),
        ));
        if let Some(h) = &self.analyzer {
            stages.push(Box::new(AnalyzerStage::new(h.clone())));
        }
        Pipeline {
            selector: Box::new(
                ProgramSelector::new(Arc::clone(&self.spec))
                    .with_pmt_hooks(Arc::clone(&self.hooks)),
            ),
            stages,
        }
    }
}

/// The plan currently in `ctx`, if any.
pub(crate) fn plan(ctx: &StageCtx) -> Option<&ProgramPlan> {
    ctx.program.as_deref()
}
