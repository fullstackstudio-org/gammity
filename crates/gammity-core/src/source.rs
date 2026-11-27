//! The [`Source`] trait: one physical reception point producing aligned TS (AD-3).
//!
//! A source is created by a [`SourceFactory`] and run by the [`crate::SourceRegistry`], which
//! shares it between all inputs with the same [`SourceKey`] and restarts it with backoff.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::bus::SourceBusTx;
use crate::chunk::TsChunk;
use crate::stats::SourceStats;

/// Normalised identity of a source; inputs with an equal key share one source task.
///
/// The factory builds it from its configuration in a canonical form (for example
/// `udp://239.255.0.1:1234?iface=eth0`), so that spelling differences in the config do not
/// open the same socket twice.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceKey(Arc<str>);

impl SourceKey {
    /// Wraps an already normalised key.
    pub fn new(key: impl AsRef<str>) -> Self {
        Self(Arc::from(key.as_ref()))
    }

    /// The key as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lifecycle state of a source, published on a `watch` channel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SourceStatus {
    /// Created, not started yet.
    #[default]
    Idle,
    /// Opening the socket/connection.
    Connecting,
    /// Receiving data.
    Running,
    /// The last attempt failed; the registry retries after a backoff.
    Failed {
        /// Human-readable reason of the last failure.
        reason: String,
    },
    /// Stopped for good (no subscribers left or shutdown).
    Stopped,
}

/// What the subscribers of a source need. `None` means "everything".
///
/// Plain network sources ignore it; a DVB source will use it to program hardware PID filters
/// and a CI module to build `ca_pmt`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Demand {
    /// Program numbers wanted, or `None` for all programs.
    pub programs: Option<BTreeSet<u16>>,
    /// PIDs wanted, or `None` for all PIDs.
    pub pids: Option<BTreeSet<u16>>,
}

impl Demand {
    /// Demand for the whole transport stream.
    pub fn all() -> Self {
        Self::default()
    }

    /// Demand for the given program numbers only.
    pub fn programs(programs: impl IntoIterator<Item = u16>) -> Self {
        Self {
            programs: Some(programs.into_iter().collect()),
            pids: None,
        }
    }

    /// Union of two demands.
    pub fn union(&self, other: &Demand) -> Demand {
        fn merge(a: &Option<BTreeSet<u16>>, b: &Option<BTreeSet<u16>>) -> Option<BTreeSet<u16>> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.union(b).copied().collect()),
                _ => None,
            }
        }
        Demand {
            programs: merge(&self.programs, &other.programs),
            pids: merge(&self.pids, &other.pids),
        }
    }
}

/// Error from a source attempt. Any error makes the registry restart the source with backoff.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// I/O failure (socket, connection, file).
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Any other failure.
    #[error("{0}")]
    Other(String),
}

/// Everything a running source gets from the registry.
#[derive(Debug)]
pub struct SourceCtx {
    /// Key of this source.
    pub key: SourceKey,
    /// Publish aligned TS here; prefer [`SourceCtx::publish`] so stats are kept.
    pub bus: SourceBusTx,
    /// Status channel; prefer [`SourceCtx::set_status`].
    pub status: watch::Sender<SourceStatus>,
    /// Union of the subscribers' demand (for DVB and CI later).
    pub demand: watch::Receiver<Demand>,
    /// Cancelled when the source must stop; `run` must return promptly (well within 1 s).
    pub cancel: CancellationToken,
    /// Counters of this source (shared over restarts).
    pub stats: Arc<SourceStats>,
}

impl SourceCtx {
    /// Publishes a chunk on the source bus and counts it.
    #[inline]
    pub fn publish(&self, chunk: TsChunk) {
        self.stats.record_chunk(chunk.packet_count());
        self.bus.send(chunk);
    }

    /// Sets the status (only notifies watchers on change).
    pub fn set_status(&self, status: SourceStatus) {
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

/// A physical reception point producing aligned TS.
#[async_trait]
pub trait Source: Send + 'static {
    /// Runs until cancelled (return `Ok(())`) or a failure (return `Err`). Reconnect logic for
    /// transient errors may live inside; any return without cancellation counts as a failure
    /// and the registry restarts the source with exponential backoff.
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError>;
}

/// Creates [`Source`] instances for one source configuration. Called again on every restart.
pub trait SourceFactory: Send + Sync + fmt::Debug + 'static {
    /// Normalised key; equal keys share one running source.
    fn key(&self) -> SourceKey;

    /// Creates a fresh source instance.
    fn create(&self) -> Result<Box<dyn Source>, SourceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demand_union() {
        let a = Demand::programs([1, 2]);
        let b = Demand::programs([2, 3]);
        assert_eq!(a.union(&b), Demand::programs([1, 2, 3]));
        assert_eq!(a.union(&Demand::all()), Demand::all());
    }
}
