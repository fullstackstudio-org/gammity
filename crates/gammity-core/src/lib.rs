//! Core engine of gammity: stream graph, supervision and shared state.
//!
//! Datapath (no I/O in this crate; sources and outputs plug in through factory traits):
//!
//! ```text
//! Source task --SourceBus--> Stream task (selector -> stages) --StreamBus--> Output tasks
//! ```
//!
//! - [`TsChunk`]: refcounted run of whole TS packets, the unit on both buses.
//! - [`bus`]: bounded broadcast buses with lag accounting ([`SourceBusTx`], [`StreamBusTx`]).
//! - [`Source`] / [`SourceFactory`] / [`SourceCtx`]: reception points, shared through the
//!   [`SourceRegistry`] (normalised key, refcount, linger, restart backoff).
//! - [`TsBatch`]: the stream's mutable packet slab; [`PacketStage`]s work on it in place.
//! - [`Output`] / [`OutputFactory`] / [`OutputCtx`]: subscribers of a stream bus.
//! - [`Supervisor`] + [`ApplyPlan`]: lifecycle of streams and outputs, panic isolation.
//! - [`stats`]: atomic counters readable by the API.
//! - [`stream::stages`]: the processor (program select, PID filter/remap, PSI carousel, CC fix).
//! - [`analyzer`]: TS analysis per input and per stream.
//! - [`access`]: access decisions for play clients ([`AccessDecider`], [`AccessGate`]).
//! - [`session`]: registry of client sessions (HTTP-TS viewers and the like).
//! - [`psi_snapshot`]: the latest PAT/PMT of a stream, for clients that join late.
//! - [`runtime`]: per stream how the config was resolved (inputs, analyzers, problems).
//! - [`mux`]: the MPTS multiplexer (pure core, SI, EIT) and its runtime ([`mux::MuxManager`]).
//! - [`publisher`]: the running multiplexes as publishers next to the streams.
//! - [`scte35`]: SCTE-35 cue log (analyzer) and manual cue insertion.
//! - [`align`]: cluster alignment inside a stream (the playout buffer on a content schedule).
//! - [`push_resolve`]: `output.resolve`, destinations and credentials of push outputs from a
//!   hook ([`OutputResolver`], [`OutputResolveGate`]).
//! - [`stable`]: stable mode for unstable network sources (delay buffer, redundant merge).
#![forbid(unsafe_code)]

/// The `User-Agent` gammity sends on its own outgoing HTTP, RTSP and SAT>IP requests when no
/// other one is configured: `gammity/<version>`.
pub const USER_AGENT: &str = concat!("gammity/", env!("CARGO_PKG_VERSION"), "");

pub mod access;
pub mod align;
pub mod analyzer;
pub mod batch;
pub mod bond;
pub mod bus;
pub mod capture;
pub mod chunk;
pub mod component_filter;
pub mod ffmpeg;
pub mod gate;
pub mod mux;
pub mod output;
pub(crate) mod outputs;
pub mod probe;
pub mod psi_snapshot;
pub mod publisher;
pub mod push_resolve;
pub mod registry;
pub mod repeat;
pub mod resolve;
pub mod restart;
pub mod rtmp_play;
pub mod runtime;
pub mod scte35;
pub mod session;
pub mod source;
pub mod stable;
pub mod stats;
pub mod stream;
pub mod stream_source;
pub mod supervisor;
pub mod t2mi;
pub mod tap;
pub mod time_offset;
pub mod tuning;

#[cfg(any(test, feature = "test-util"))]
pub mod mock;

pub use access::{
    AccessDecider, AccessGate, AccessProtocol, AccessRequest, Decision, DemandHook, DenyKind,
    NoticeTarget, OnLimit, SessionBind, ViewerGrant, ViewerLimit,
};
pub use analyzer::{
    Analyzer, AnalyzerHandle, AnalyzerSnapshot, AnalyzerStage, SectionSubscription, SectionTaps,
    TapSection,
};
pub use batch::{BatchError, TsBatch};
pub use bond::{BondPathSnapshot, BondPathState, BondReport, BondSnapshot};
pub use bus::{
    BusRx, BusTx, RecvError, SourceBusRx, SourceBusTx, StreamBusRx, StreamBusTx, TryRecvError,
};
pub use chunk::{ChunkError, TsChunk};
pub use component_filter::{
    ComponentFilter, FilterRule, FilterState, Table as FilterTable, filtered_output,
};
pub use output::{
    CaptureFeed, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId, OutputSpec,
    OutputStatus,
};
pub use probe::{ProbeEnd, probe_source};
pub use psi_snapshot::PsiSnapshot;
pub use publisher::{MuxInfo, Publisher, PublisherDirectory};
pub use push_resolve::{
    OutputResolveGate, OutputResolveKind, OutputResolveOutcome, OutputResolveReason,
    OutputResolveRequest, OutputResolver, ResolvedPushAuth, ResolvedPushTarget,
};
pub use registry::{RegistryConfig, RegistryError, SourceRegistry, SourceSubscription};
pub use resolve::{
    AddressGuard, HostTrust, InputResolver, ResolveGate, ResolveKind, ResolveOutcome,
    ResolveReason, ResolveReport, ResolveRequest, ResolveSnapshot, ResolveState,
    ResolvedCredentials, ResolvedTarget, TargetOrigin,
};
pub use restart::{Backoff, RestartPolicy};
pub use runtime::{
    InputRuntime, OutputProblem, RuntimeRegistry, SelectInputError, StreamRuntime, StreamStatus,
};
pub use session::{
    ClientRule, KnownClients, MAX_CLAIMED_CLIENT, NewSession, Session, SessionEnd, SessionError,
    SessionGuard, SessionId, SessionObserver, SessionProtocol, SessionRegistry, SessionSnapshot,
    TokenClient, WeakSessionRegistry, claimed_client, client_application,
};
pub use source::{
    AirState, Demand, ProviderChoice, ProviderResolver, ProviderState, PullHint, Source, SourceCtx,
    SourceError, SourceFactory, SourceKey, SourceStatus,
};
pub use stream::backup::{BackupMode, BackupPolicy, Health};
pub use stream::control::{
    BackupHandle, BackupStatus, InputBackupStatus, OverrideStatus, Preference, PreferenceStatus,
    StreamEvent, StreamEventKind, StreamEvents, SwitchMetrics, SwitchRecord, TimedOverride,
};
pub use stream::health::HealthSignal;
pub use stream::on_demand::{DemandHold, OnDemand, Wake};
pub use stream::stages::{
    CaMode, CaPlan, CaSelect, EitFeed, EitPolicy, LiveEit, PidMapping, ProcessingSpec,
    ProcessorFactory, ProgramPlan, PsiMode, PsiVersionStore, StageFactory, StageSlot, Timestamps,
};
pub use stream::{
    CarryState, InputSlotSpec, PacketStage, PassAll, PassthroughPipeline, Pipeline,
    PipelineFactory, Selector, StageCtx, StreamCarry, StreamError, StreamId, StreamMeta,
    StreamSettings, StreamSpec,
};
pub use stream_source::StreamSourceFactory;
pub use supervisor::{
    ApplyPlan, OutputInfo, StreamInfo, Supervisor, SupervisorConfig, SupervisorView,
};
pub use t2mi::{T2miReport, T2miSlot, T2miStage};
pub use tap::{TapKind, TapMode, TapPoint, TapRecord, TapSink};
pub use tokio_util::task::TaskTracker;

#[cfg(test)]
mod tests;
