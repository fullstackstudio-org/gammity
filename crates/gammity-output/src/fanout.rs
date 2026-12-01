//! Shared fan-out of one HTTP-TS endpoint: one reader of the stream bus for all clients.
//!
//! Without it every client had its own reader of the stream bus, so every 7-packet chunk woke
//! every client twice (its pump and its connection) and cost one `writev` per client. The hub
//! reads the bus once per endpoint, collects the chunks of a short window
//! (`settings.http_flush_ms`) into one piece and hands that piece (a shared, reference-counted
//! buffer) to every client. A client is then woken once per window and writes the whole
//! window with one system call.
//!
//! Every client keeps its own pump and queue, so the slow-consumer rule (datapath rule 5)
//! is unchanged: the pump never waits for its client, a full queue drops the piece, and a
//! client that keeps falling behind is closed. The queue limit is counted in bytes (the
//! output's `client_buffer_kb`).
//!
//! The hub runs while the endpoint has clients: the first client starts it, and it stops
//! (and stops reading the bus) when the last one is gone.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED};
use gammity_core::stats::BusStats;
use gammity_core::{
    ComponentFilter, FilterState, PsiSnapshot, RecvError, StreamBusRx, StreamBusTx, TryRecvError,
    TsChunk,
};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::http_ts::{FeedObserver, LagTracker, SlowPolicy};

/// Pieces a client may be behind on the hub before it misses some. The pump never waits for
/// its client, so it only falls this far behind when it gets no CPU at all.
const FAN_CAPACITY: usize = 256;
/// A window with more data than this is handed out in several pieces.
pub(crate) const MAX_PIECE_BYTES: usize = 256 * 1024;

/// What the hub hands to the clients.
#[derive(Debug, Clone)]
pub(crate) enum Fan {
    /// The bus chunks of one window, joined.
    Data(Piece),
    /// The hub itself missed `n` chunks on the stream bus.
    Lagged(u64),
}

/// A run of whole TS packets for a client, and how many bus chunks it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// The packets.
    pub bytes: Bytes,
    /// Bus chunks in `bytes` (for the chunk counters of sessions and outputs).
    pub chunks: u32,
}

/// Collects chunks into pieces of at most [`MAX_PIECE_BYTES`] (a single chunk is passed on
/// without a copy).
#[derive(Debug, Default)]
pub(crate) struct PieceBuilder {
    parts: Vec<Bytes>,
    len: usize,
}

impl PieceBuilder {
    /// Adds a chunk; returns a finished piece when the chunk made it full.
    pub(crate) fn push(&mut self, chunk: Bytes) -> Option<Piece> {
        self.len += chunk.len();
        self.parts.push(chunk);
        (self.len >= MAX_PIECE_BYTES).then(|| self.take()).flatten()
    }

    /// The chunks collected so far as one piece, or `None` when there are none.
    pub(crate) fn take(&mut self) -> Option<Piece> {
        let chunks = u32::try_from(self.parts.len()).unwrap_or(u32::MAX);
        let bytes = match self.parts.len() {
            0 => return None,
            1 => self.parts.pop().unwrap_or_default(),
            _ => {
                let mut joined = BytesMut::with_capacity(self.len);
                for p in self.parts.drain(..) {
                    joined.extend_from_slice(&p);
                }
                joined.freeze()
            }
        };
        self.len = 0;
        Some(Piece { bytes, chunks })
    }
}

/// The running hub of an endpoint, if any.
#[derive(Debug, Default)]
pub(crate) struct HubSlot(Mutex<Option<HubHandle>>);

#[derive(Debug)]
struct HubHandle {
    tx: broadcast::Sender<Fan>,
    /// Identifies the stream bus the hub reads (a stream restart brings a new bus). Holding
    /// the counters does not keep the bus open.
    bus: Arc<BusStats>,
}

impl HubSlot {
    /// A receiver of the hub of `bus`, started now when there is none. Must be called inside
    /// a tokio runtime.
    pub(crate) fn join(
        self: &Arc<Self>,
        bus: &StreamBusTx,
        cancel: &CancellationToken,
    ) -> broadcast::Receiver<Fan> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = slot.as_ref().filter(|h| Arc::ptr_eq(&h.bus, bus.stats())) {
            return h.tx.subscribe();
        }
        let (tx, rx) = broadcast::channel(FAN_CAPACITY);
        let hub = Hub {
            rx: bus.subscribe(),
            tx: tx.clone(),
            slot: Arc::clone(self),
            cancel: cancel.clone(),
        };
        *slot = Some(HubHandle {
            tx,
            bus: Arc::clone(bus.stats()),
        });
        tokio::spawn(hub.run());
        rx
    }

    /// Whether a hub is running (tests).
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

struct Hub {
    rx: StreamBusRx,
    tx: broadcast::Sender<Fan>,
    slot: Arc<HubSlot>,
    cancel: CancellationToken,
}

impl Hub {
    async fn run(mut self) {
        let mut piece = PieceBuilder::default();
        'run: loop {
            let first = tokio::select! {
                biased;
                () = self.cancel.cancelled() => break 'run,
                r = self.rx.recv() => r,
            };
            match first {
                Ok(chunk) => {
                    if let Some(p) = piece.push(chunk.into_data()) {
                        self.send(Fan::Data(p));
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    self.send(Fan::Lagged(n));
                    continue;
                }
                Err(RecvError::Closed) => break 'run,
            }
            // Leave the rest of the window in the bus ring: no wake-up per chunk.
            let window = gammity_core::tuning::http_flush();
            if !window.is_zero() {
                tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => break 'run,
                    () = tokio::time::sleep(window) => {}
                }
            }
            let mut closed = false;
            loop {
                match self.rx.try_recv() {
                    Ok(chunk) => {
                        if let Some(p) = piece.push(chunk.into_data()) {
                            self.send(Fan::Data(p));
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Lagged(n)) => {
                        // Keep the order: what came before the gap goes out first.
                        if let Some(p) = piece.take() {
                            self.send(Fan::Data(p));
                        }
                        self.send(Fan::Lagged(n));
                    }
                    Err(TryRecvError::Closed) => {
                        closed = true;
                        break;
                    }
                }
            }
            if let Some(p) = piece.take() {
                self.send(Fan::Data(p));
            }
            if closed {
                break 'run;
            }
            if self.tx.receiver_count() == 0 && self.retire(false) {
                return;
            }
        }
        self.retire(true);
    }

    fn send(&self, item: Fan) {
        // No receivers: the next check retires the hub.
        let _ = self.tx.send(item);
    }

    /// Removes the hub from the slot. Without `force` only while it has no receivers (a
    /// client joins under the same lock, so none can slip in between). Returns true when
    /// the hub should end.
    fn retire(&self, force: bool) -> bool {
        let mut slot = self.slot.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !force && self.tx.receiver_count() > 0 {
            return false;
        }
        if slot.as_ref().is_some_and(|h| h.tx.same_channel(&self.tx)) {
            *slot = None;
        }
        true
    }
}

/// The queue limit of one client, in bytes, shared by its pump (adds) and its reader
/// (subtracts).
#[derive(Debug)]
pub(crate) struct Budget {
    queued: AtomicUsize,
    limit: usize,
}

impl Budget {
    pub(crate) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            queued: AtomicUsize::new(0),
            limit: limit.max(1),
        })
    }

    /// Reserves `n` bytes; false when they do not fit. An empty queue always takes a piece,
    /// so a piece larger than the limit cannot stall a client for ever.
    fn reserve(&self, n: usize) -> bool {
        let mut cur = self.queued.load(Ordering::Acquire);
        loop {
            if cur > 0 && cur + n > self.limit {
                return false;
            }
            match self.queued.compare_exchange_weak(
                cur,
                cur + n,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(now) => cur = now,
            }
        }
    }

    pub(crate) fn release(&self, n: usize) {
        self.queued.fetch_sub(n, Ordering::AcqRel);
    }
}

/// The queue of one client: pieces from its pump.
#[derive(Debug)]
pub(crate) struct ClientQueue {
    rx: mpsc::Receiver<Piece>,
    budget: Arc<Budget>,
}

impl ClientQueue {
    pub(crate) fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Piece>> {
        let r = self.rx.poll_recv(cx);
        if let Poll::Ready(Some(p)) = &r {
            self.budget.release(p.bytes.len());
        }
        r
    }
}

/// Starts the pump of one client of a hub: the stream's current PAT/PMT first, then every
/// piece of the hub. `limit_bytes` is the client's queue; with a `filter` the client gets the
/// stream through it, the first PAT/PMT included.
pub(crate) fn spawn_client<O: FeedObserver>(
    hub: broadcast::Receiver<Fan>,
    psi: &PsiSnapshot,
    limit_bytes: usize,
    slow: SlowPolicy,
    filter: Option<Arc<ComponentFilter>>,
    observer: O,
) -> ClientQueue {
    let budget = Budget::new(limit_bytes);
    // Every piece holds at least one packet, so this never limits before the budget does.
    let capacity = (limit_bytes / gammity_ts::packet::TS_PACKET_SIZE).clamp(16, 1 << 16);
    let (tx, rx) = mpsc::channel(capacity);
    let mut state = filter.filter(|f| !f.is_empty()).map(FilterState::new);
    let mut initial = Vec::new();
    for chunk in psi.chunks() {
        match state.as_mut() {
            // The snapshot goes through the filter first: it is rewritten, and it teaches the
            // filter the PAT/PMT, so the client's streams pass from the first piece on.
            Some(s) => s.apply(chunk, |c| initial.push(c.into_data())),
            None => initial.push(chunk.into_data()),
        }
    }
    let pump = ClientPump {
        hub,
        tx,
        budget: Arc::clone(&budget),
        state,
        observer,
        initial,
        slow,
    };
    tokio::spawn(pump.run());
    ClientQueue { rx, budget }
}

struct ClientPump<O> {
    hub: broadcast::Receiver<Fan>,
    tx: mpsc::Sender<Piece>,
    budget: Arc<Budget>,
    state: Option<FilterState>,
    observer: O,
    initial: Vec<Bytes>,
    slow: SlowPolicy,
}

/// What became of a piece handed to the client's queue.
enum Delivery {
    Queued,
    /// The queue was full; the client is too slow when `true`.
    Dropped(bool),
    ClientGone,
}

impl<O: FeedObserver> ClientPump<O> {
    async fn run(mut self) {
        let mut lag = LagTracker::new(self.slow);
        for bytes in std::mem::take(&mut self.initial) {
            let piece = Piece { bytes, chunks: 1 };
            if !matches!(self.deliver(piece, &mut lag), Delivery::Queued) {
                break;
            }
        }
        let cancel = self.observer.cancel_token().clone();
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = self.tx.closed() => {
                    self.observer.closed(REASON_CLIENT_CLOSED);
                    return;
                }
                received = self.hub.recv() => {
                    let missed = match received {
                        Ok(Fan::Data(piece)) => {
                            let Some(piece) = self.filtered(piece) else { continue };
                            match self.deliver(piece, &mut lag) {
                                Delivery::Queued | Delivery::Dropped(false) => continue,
                                Delivery::Dropped(true) => {
                                    self.slow();
                                    return;
                                }
                                Delivery::ClientGone => {
                                    self.observer.closed(REASON_CLIENT_CLOSED);
                                    return;
                                }
                            }
                        }
                        Ok(Fan::Lagged(n)) => n,
                        // `n` pieces: counted as one chunk each (the pump only gets here when
                        // it had no CPU for a long time).
                        Err(broadcast::error::RecvError::Lagged(n)) => n,
                        Err(broadcast::error::RecvError::Closed) => {
                            self.observer.closed(REASON_STREAM_STOPPED);
                            return;
                        }
                    };
                    self.observer.dropped(missed);
                    if lag.on_bus_lag(Instant::now()) {
                        self.slow();
                        return;
                    }
                }
            }
        }
    }

    /// The piece through the client's filter; `None` when nothing is left of it.
    fn filtered(&mut self, piece: Piece) -> Option<Piece> {
        let Some(state) = self.state.as_mut() else {
            return Some(piece);
        };
        let mut out = PieceBuilder::default();
        state.apply(
            TsChunk::new_unchecked(piece.bytes, std::time::Instant::now()),
            |c| {
                // The filter emits at most the input, which is below the piece limit.
                let _ = out.push(c.into_data());
            },
        );
        out.take().map(|p| Piece {
            bytes: p.bytes,
            chunks: piece.chunks,
        })
    }

    fn deliver(&mut self, piece: Piece, lag: &mut LagTracker) -> Delivery {
        let (len, chunks) = (piece.bytes.len(), piece.chunks);
        if self.budget.reserve(len) {
            match self.tx.try_send(piece) {
                Ok(()) => {
                    lag.on_delivered();
                    return Delivery::Queued;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.budget.release(len);
                    return Delivery::ClientGone;
                }
                Err(mpsc::error::TrySendError::Full(_)) => self.budget.release(len),
            }
        }
        self.observer.dropped(u64::from(chunks));
        Delivery::Dropped(lag.on_full(Instant::now()))
    }

    fn slow(&self) {
        self.observer.lag_event();
        self.observer.closed(REASON_SLOW_CONSUMER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piece_builder_joins_and_splits() {
        let mut b = PieceBuilder::default();
        assert!(b.take().is_none());
        let one = Bytes::from(vec![0x47; 188]);
        assert!(b.push(one.clone()).is_none());
        // A single chunk is handed on as it is (same buffer).
        let p = b.take().unwrap();
        assert_eq!(p.chunks, 1);
        assert_eq!(p.bytes.as_ptr(), one.as_ptr());

        let chunk = Bytes::from(vec![0x47; 7 * 188]);
        let per_piece = MAX_PIECE_BYTES.div_ceil(chunk.len());
        let mut full = None;
        for _ in 0..per_piece {
            full = b.push(chunk.clone());
        }
        let full = full.expect("a full piece");
        assert_eq!(full.chunks as usize, per_piece);
        assert_eq!(full.bytes.len(), per_piece * chunk.len());
        assert!(b.take().is_none());
    }

    #[test]
    fn budget_takes_one_piece_into_an_empty_queue_even_when_it_is_larger() {
        let b = Budget::new(1000);
        assert!(b.reserve(5000));
        assert!(!b.reserve(1));
        b.release(5000);
        assert!(b.reserve(600));
        assert!(b.reserve(400));
        assert!(!b.reserve(1));
    }
}
