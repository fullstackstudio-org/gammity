//! Source and stream buses: bounded one-to-many channels of [`TsChunk`]s (AD-2).
//!
//! A bus wraps `tokio::sync::broadcast` so the implementation can be swapped later (for
//! example for a custom lock-free ring) without touching sources, streams or outputs. A slow
//! receiver never blocks the sender: it gets [`RecvError::Lagged`] with the number of missed
//! chunks, which is also added to the bus-wide [`BusStats`].

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::broadcast;

use crate::chunk::TsChunk;
use crate::component_filter::FilterState;
use crate::stats::BusStats;

/// Default capacity of a source bus, in chunks.
pub const SOURCE_BUS_CAPACITY: usize = 512;
/// Default capacity of a stream bus, in chunks.
pub const STREAM_BUS_CAPACITY: usize = 1024;

/// Receive error on a bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecvError {
    /// The receiver fell behind and `n` chunks were overwritten before it could read them.
    /// The next receive continues with the oldest chunk still in the ring.
    #[error("receiver lagged, {0} chunks missed")]
    Lagged(u64),
    /// Every sender is gone; no more chunks will arrive.
    #[error("bus closed")]
    Closed,
}

/// Non-blocking receive error on a bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TryRecvError {
    /// No chunk is ready.
    #[error("bus empty")]
    Empty,
    /// See [`RecvError::Lagged`].
    #[error("receiver lagged, {0} chunks missed")]
    Lagged(u64),
    /// See [`RecvError::Closed`].
    #[error("bus closed")]
    Closed,
}

/// Sending side of a bus. Cheap to clone; every clone publishes into the same ring.
#[derive(Debug, Clone)]
pub struct BusTx {
    tx: broadcast::Sender<TsChunk>,
    stats: Arc<BusStats>,
    capacity: usize,
}

impl BusTx {
    /// Creates a bus with room for `capacity` chunks (at least 1).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            stats: Arc::new(BusStats::default()),
            capacity,
        }
    }

    /// Chunks the ring holds before a receiver that does not read misses some.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Publishes a chunk to all current receivers and returns how many there are.
    ///
    /// Never blocks and never fails: without receivers the chunk is dropped and counted.
    #[inline]
    pub fn send(&self, chunk: TsChunk) -> usize {
        self.stats.sent_chunks.inc();
        match self.tx.send(chunk) {
            Ok(n) => n,
            Err(_) => {
                self.stats.unsubscribed_chunks.inc();
                0
            }
        }
    }

    /// Creates a new receiver that sees every chunk published from now on.
    pub fn subscribe(&self) -> BusRx {
        BusRx {
            rx: self.tx.subscribe(),
            stats: Arc::clone(&self.stats),
            filter: None,
        }
    }

    /// Number of live receivers.
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Bus-wide counters.
    pub fn stats(&self) -> &Arc<BusStats> {
        &self.stats
    }

    /// Whether both handles publish into the same ring.
    pub fn same_bus(&self, other: &Self) -> bool {
        self.tx.same_channel(&other.tx)
    }
}

/// Receiving side of a bus.
///
/// A receiver can carry a component filter ([`BusRx::with_filter`]): it then hands out the
/// filtered chunks, so every reader of the receiver sees the same filtered stream.
#[derive(Debug)]
pub struct BusRx {
    rx: broadcast::Receiver<TsChunk>,
    stats: Arc<BusStats>,
    filter: Option<Box<Filtered>>,
}

#[derive(Debug)]
struct Filtered {
    state: FilterState,
    pending: VecDeque<TsChunk>,
}

impl Filtered {
    fn take(&mut self, chunk: TsChunk) {
        let Self { state, pending } = self;
        state.apply(chunk, |c| pending.push_back(c));
    }
}

impl BusRx {
    /// The receiver with a component filter: every chunk it hands out has been through
    /// `state` (a chunk the filter removes completely is skipped).
    #[must_use]
    pub fn with_filter(mut self, state: FilterState) -> Self {
        self.filter = Some(Box::new(Filtered {
            state,
            pending: VecDeque::new(),
        }));
        self
    }

    /// The fingerprint of the receiver's component filter (0 without one): two receivers
    /// filter alike when their fingerprints are equal.
    #[must_use]
    pub fn filter_fingerprint(&self) -> u64 {
        self.filter
            .as_ref()
            .map_or(0, |f| f.state.filter().fingerprint())
    }

    /// Waits for the next chunk. Cancel-safe.
    pub async fn recv(&mut self) -> Result<TsChunk, RecvError> {
        loop {
            if let Some(c) = self.filter.as_mut().and_then(|f| f.pending.pop_front()) {
                return Ok(c);
            }
            let chunk = match self.rx.recv().await {
                Ok(c) => c,
                Err(broadcast::error::RecvError::Lagged(n)) => return Err(self.lagged(n)),
                Err(broadcast::error::RecvError::Closed) => return Err(RecvError::Closed),
            };
            match self.filter.as_mut() {
                None => return Ok(chunk),
                Some(f) => f.take(chunk),
            }
        }
    }

    /// Takes the next chunk if one is ready.
    pub fn try_recv(&mut self) -> Result<TsChunk, TryRecvError> {
        loop {
            if let Some(c) = self.filter.as_mut().and_then(|f| f.pending.pop_front()) {
                return Ok(c);
            }
            let chunk = match self.rx.try_recv() {
                Ok(c) => c,
                Err(broadcast::error::TryRecvError::Empty) => return Err(TryRecvError::Empty),
                Err(broadcast::error::TryRecvError::Lagged(n)) => {
                    return match self.lagged(n) {
                        RecvError::Lagged(n) => Err(TryRecvError::Lagged(n)),
                        RecvError::Closed => Err(TryRecvError::Closed),
                    };
                }
                Err(broadcast::error::TryRecvError::Closed) => return Err(TryRecvError::Closed),
            };
            match self.filter.as_mut() {
                None => return Ok(chunk),
                Some(f) => f.take(chunk),
            }
        }
    }

    /// Bus-wide counters.
    pub fn stats(&self) -> &Arc<BusStats> {
        &self.stats
    }

    fn lagged(&mut self, n: u64) -> RecvError {
        self.stats.lag_events.inc();
        self.stats.lagged_chunks.add(n);
        if let Some(f) = self.filter.as_mut() {
            f.state.discontinuity();
        }
        RecvError::Lagged(n)
    }
}

/// Sender of a source bus (raw TS from one source).
pub type SourceBusTx = BusTx;
/// Receiver of a source bus.
pub type SourceBusRx = BusRx;
/// Sender of a stream bus (processed TS of one stream, at most 7 packets per chunk).
pub type StreamBusTx = BusTx;
/// Receiver of a stream bus.
pub type StreamBusRx = BusRx;

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use std::time::Instant;

    fn chunk(tag: u8) -> TsChunk {
        let mut p = vec![tag; 188];
        p[0] = 0x47;
        TsChunk::new_unchecked(Bytes::from(p), Instant::now())
    }

    #[tokio::test]
    async fn fan_out_and_lag_accounting() {
        let tx = BusTx::new(4);
        assert_eq!(tx.send(chunk(0)), 0);
        assert_eq!(tx.stats().unsubscribed_chunks.get(), 1);

        let mut fast = tx.subscribe();
        let mut slow = tx.subscribe();
        for i in 1..=6u8 {
            tx.send(chunk(i));
            let c = fast.recv().await.expect("fast receiver keeps up");
            assert_eq!(c.data()[1], i);
        }
        assert_eq!(slow.recv().await, Err(RecvError::Lagged(2)));
        assert_eq!(slow.try_recv().map(|c| c.data()[1]), Ok(3));
        assert_eq!(tx.stats().lagged_chunks.get(), 2);
        assert_eq!(tx.stats().lag_events.get(), 1);
        drop(tx);
        assert_eq!(fast.recv().await, Err(RecvError::Closed));
    }
}
