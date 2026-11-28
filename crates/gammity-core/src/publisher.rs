//! Publishers: streams and multiplexes share one id space (MUX-AD-2).
//!
//! For an output, a play route or an ad-hoc subscriber a multiplex is just another publisher:
//! a bus with complete TS chunks and a PSI snapshot for clients that join late. The
//! [`Supervisor`](crate::Supervisor) publishes the streams in its [`SupervisorView`]; the
//! [`MuxManager`](crate::mux::MuxManager) publishes the multiplexes into the view's
//! [`PublisherDirectory`]. [`SupervisorView::publisher`] looks an id up in both.
//!
//! [`SupervisorView`]: crate::SupervisorView
//! [`SupervisorView::publisher`]: crate::SupervisorView::publisher

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;

use crate::analyzer::AnalyzerHandle;
use crate::bus::StreamBusTx;
use crate::mux::{MuxSpec, MuxStats};
use crate::psi_snapshot::PsiSnapshot;
use crate::runtime::OutputProblem;
use crate::stats::Counter;
use crate::stream::StreamId;
use crate::supervisor::OutputInfo;

/// A stream or multiplex as a source of TS for subscribers.
#[derive(Debug, Clone)]
pub struct Publisher {
    /// Id (stream or multiplex).
    pub id: StreamId,
    /// The bus to subscribe to.
    pub bus: StreamBusTx,
    /// The latest PAT and PMTs it published.
    pub psi: Arc<PsiSnapshot>,
    /// Whether it is a multiplex.
    pub mux: bool,
}

/// Counters of the task of one multiplex (they survive restarts of the task).
#[derive(Debug, Default)]
pub struct MuxTaskStats {
    /// Times the mux task was started (first start included).
    pub starts: Counter,
    /// Restarts after a failure or panic.
    pub restarts: Counter,
    /// Restarts because the bitrate, delay or PID settings changed (or one was asked for).
    pub planned_restarts: Counter,
    /// Panics of the mux task.
    pub panics: Counter,
    /// Panics of ingest tasks (each restarted on its own).
    pub ingest_panics: Counter,
    /// Chunks published on the mux bus.
    pub chunks: Counter,
}

/// Read-only information about one running multiplex.
#[derive(Debug, Clone)]
pub struct MuxInfo {
    /// Id of the multiplex.
    pub id: StreamId,
    /// Display name.
    pub name: String,
    /// The core spec it runs with.
    pub spec: Arc<MuxSpec>,
    /// The mux bus (a complete CBR transport stream).
    pub bus: StreamBusTx,
    /// The latest PAT and PMTs the multiplex sent.
    pub psi: Arc<PsiSnapshot>,
    /// Counters of the current core (replaced when the task restarts).
    pub stats: Arc<ArcSwap<MuxStats>>,
    /// Analyzer of the outgoing TS.
    pub analyzer: AnalyzerHandle,
    /// Task counters.
    pub task: Arc<MuxTaskStats>,
    /// The outputs.
    pub outputs: Vec<OutputInfo>,
    /// Outputs that could not be built.
    pub output_problems: Vec<OutputProblem>,
    /// Problems found while building the multiplex.
    pub warnings: Vec<String>,
}

impl MuxInfo {
    /// The counters of the current core.
    #[must_use]
    pub fn mux_stats(&self) -> Arc<MuxStats> {
        self.stats.load_full()
    }
}

/// The running multiplexes, by id. Cheap to clone; readers never block.
#[derive(Debug, Clone, Default)]
pub struct PublisherDirectory(Arc<ArcSwap<HashMap<StreamId, Arc<MuxInfo>>>>);

impl PublisherDirectory {
    /// An empty directory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the whole directory.
    pub fn store(&self, muxes: HashMap<StreamId, Arc<MuxInfo>>) {
        self.0.store(Arc::new(muxes));
    }

    /// The current entries.
    #[must_use]
    pub fn snapshot(&self) -> Arc<HashMap<StreamId, Arc<MuxInfo>>> {
        self.0.load_full()
    }

    /// One entry.
    #[must_use]
    pub fn get(&self, id: &StreamId) -> Option<Arc<MuxInfo>> {
        self.0.load().get(id).cloned()
    }
}
