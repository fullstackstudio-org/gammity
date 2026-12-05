//! The [`Output`] trait: a subscriber on a stream bus (UDP sender, HTTP client, segmenter, ...).

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::bus::{RecvError, StreamBusRx, TryRecvError};
use crate::chunk::TsChunk;
use crate::component_filter::ComponentFilter;
use crate::gate::SendGate;
use crate::stats::OutputStats;
use crate::stream::StreamId;

/// Identity of an output within its stream (from the config).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OutputId(Arc<str>);

impl OutputId {
    /// Wraps an id.
    pub fn new(id: impl AsRef<str>) -> Self {
        Self(Arc::from(id.as_ref()))
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OutputId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lifecycle state of an output, published on a `watch` channel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum OutputStatus {
    /// Created, not started yet.
    #[default]
    Idle,
    /// Opening its socket/listener.
    Starting,
    /// Delivering data.
    Running,
    /// The last attempt failed; the supervisor retries after a backoff.
    Failed {
        /// Human-readable reason of the last failure.
        reason: String,
    },
    /// Stopped for good.
    Stopped,
    /// The output cannot work in this environment (for example a preview output without
    /// `ffmpeg`), but nothing is wrong with the stream. It is not retried by the supervisor.
    Unavailable {
        /// Human-readable reason.
        reason: String,
    },
    /// The stream's codecs cannot be delivered by this output (for example MPEG-2 video on a
    /// DASH output). The output keeps running and recovers when the codecs change; the
    /// rest of the stream is not affected.
    UnsupportedCodec {
        /// Human-readable reason.
        reason: String,
    },
}

/// Error from an output attempt. Any error makes the supervisor restart it with backoff.
#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    /// I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Any other failure.
    #[error("{0}")]
    Other(String),
}

/// What [`OutputCtx::next`] yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputEvent {
    /// The next chunk of the stream.
    Chunk(TsChunk),
    /// The output fell behind; `n` chunks were lost (already counted in `dropped_chunks`).
    Lagged(u64),
    /// The stream bus closed (stream removed).
    Closed,
    /// The output must stop.
    Cancelled,
}

/// Everything a running output gets from the supervisor.
#[derive(Debug)]
pub struct OutputCtx {
    /// Stream this output belongs to.
    pub stream_id: StreamId,
    /// Id of this output.
    pub output_id: OutputId,
    /// Receiver on the stream bus; prefer [`OutputCtx::next`], which keeps stats.
    pub bus: StreamBusRx,
    /// Status channel.
    pub status: watch::Sender<OutputStatus>,
    /// Cancelled when the output must stop; `run` must return promptly (well within 1 s).
    pub cancel: CancellationToken,
    /// Counters of this output (shared over restarts).
    pub stats: Arc<OutputStats>,
    /// Whether the output may send (a cluster fence, task 15.7): while it is closed
    /// [`OutputCtx::next`] and [`OutputCtx::try_next`] drop the chunks, and an output that
    /// buffers checks it again at every flush ([`OutputCtx::may_send`]).
    pub gate: SendGate,
}

impl OutputCtx {
    /// Whether the output may send now (its [`SendGate`]). Ask it right before the bytes
    /// leave: the gate closes by itself at the end of a cluster fence.
    #[inline]
    #[must_use]
    pub fn may_send(&self) -> bool {
        self.gate.is_open()
    }

    /// Waits for the next chunk, a lag notice, bus closure or cancellation, and updates stats.
    /// Chunks that arrive while the gate is closed are dropped (counted in `gated_chunks`).
    pub async fn next(&mut self) -> OutputEvent {
        loop {
            let received = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return OutputEvent::Cancelled,
                r = self.bus.recv() => r,
            };
            if received.is_ok() && !self.gate.is_open() {
                self.stats.gated_chunks.inc();
                continue;
            }
            return self.account(received);
        }
    }

    fn account(&self, received: Result<TsChunk, RecvError>) -> OutputEvent {
        match received {
            Ok(chunk) => {
                self.stats.chunks.inc();
                self.stats.bytes.add(chunk.len() as u64);
                if self.stats.tap.is_active() {
                    self.stats.tap.ts(chunk.data());
                }
                OutputEvent::Chunk(chunk)
            }
            Err(RecvError::Lagged(n)) => {
                self.stats.lag_events.inc();
                self.stats.dropped_chunks.add(n);
                OutputEvent::Lagged(n)
            }
            Err(RecvError::Closed) => OutputEvent::Closed,
        }
    }

    /// Takes the next event if one is ready, without waiting: a chunk, a lag notice or the
    /// closure of the bus. `None` when nothing is ready. Does not look at cancellation; a
    /// batching output drains with this after [`OutputCtx::next`] and checks `cancel` itself.
    pub fn try_next(&mut self) -> Option<OutputEvent> {
        loop {
            match self.bus.try_recv() {
                Ok(_) if !self.gate.is_open() => {
                    self.stats.gated_chunks.inc();
                }
                other => return self.account_try(other),
            }
        }
    }

    fn account_try(&self, received: Result<TsChunk, TryRecvError>) -> Option<OutputEvent> {
        match received {
            Ok(chunk) => {
                self.stats.chunks.inc();
                self.stats.bytes.add(chunk.len() as u64);
                if self.stats.tap.is_active() {
                    self.stats.tap.ts(chunk.data());
                }
                Some(OutputEvent::Chunk(chunk))
            }
            Err(TryRecvError::Lagged(n)) => {
                self.stats.lag_events.inc();
                self.stats.dropped_chunks.add(n);
                Some(OutputEvent::Lagged(n))
            }
            Err(TryRecvError::Closed) => Some(OutputEvent::Closed),
            Err(TryRecvError::Empty) => None,
        }
    }

    /// Sets the status (only notifies watchers on change).
    pub fn set_status(&self, status: OutputStatus) {
        self.status.send_if_modified(|s| {
            if *s == status {
                false
            } else {
                *s = status;
                true
            }
        });
    }
}

/// A subscriber on a stream bus.
#[async_trait]
pub trait Output: Send + 'static {
    /// Runs until cancelled (return `Ok(())`) or a failure (return `Err`); the supervisor
    /// restarts a failed output with exponential backoff.
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError>;
}

/// How a packet capture of an output is fed (see [`crate::tap`]).
#[derive(Debug, Clone, Default)]
pub enum CaptureFeed {
    /// The output takes its chunks with [`OutputCtx::next`] or [`OutputCtx::try_next`], which
    /// copy them to its tap, or it feeds its tap itself.
    #[default]
    Output,
    /// The output never reads its own bus: its clients read the stream bus themselves (the
    /// HTTP-TS output). While a capture runs, the output's runner reads the stream bus once
    /// for the output, through `filter`, and copies what passes to the tap; so a capture
    /// records what the output serves whether or not anybody watches, and only once however
    /// many watch.
    Bus(Option<Arc<ComponentFilter>>),
}

/// Creates [`Output`] instances for one output configuration. Called again on every restart.
pub trait OutputFactory: Send + Sync + fmt::Debug + 'static {
    /// Creates a fresh output instance.
    fn create(&self) -> Result<Box<dyn Output>, OutputError>;

    /// How a capture of this output is fed. A wrapper of another factory passes on what its
    /// inner factory says.
    fn capture_feed(&self) -> CaptureFeed {
        CaptureFeed::Output
    }
}

/// Runtime description of one output of a stream.
#[derive(Debug, Clone)]
pub struct OutputSpec {
    /// Id, unique within the stream.
    pub id: OutputId,
    /// Hash of the output configuration; a change restarts the output on reconcile.
    pub fingerprint: u64,
    /// Builds the output.
    pub factory: Arc<dyn OutputFactory>,
    /// The gate the output sends through ([`SendGate::open`] for all but the push outputs of
    /// placed streams in a cluster). Not part of the fingerprint: the cell behind it moves,
    /// the output keeps running.
    pub gate: SendGate,
}
