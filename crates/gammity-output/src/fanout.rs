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
//! client whose own queue keeps overflowing is closed. Chunks the hub (or the pump) missed
//! for lack of CPU are counted as dropped but are not the client's fault, so they never close
//! it. The queue limit is counted in bytes (the output's `client_buffer_kb`).
//!
//! Every piece carries the bus sequence number of its first chunk. A client uses it to count
//! what it missed in bus chunks, and to start exactly at its join: the part of a piece that
//! was published before the client joined (before its PAT/PMT snapshot) is cut off.
//!
//! The window is shortened when the stream is so fast that a full window would come close to
//! the bus ring's capacity (at most half the ring per window).
//!
//! The hub runs while the endpoint has clients: the first client starts it, and it stops
//! (and stops reading the bus) when the last one is gone.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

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
    /// The bus chunks of one window.
    Data(HubPiece),
    /// The hub itself missed `n` chunks on the stream bus.
    Lagged(u64),
}

/// The bus chunks of one window: joined for writing, and one by one for clients that need
/// them (a filter, a join in the middle of the piece).
#[derive(Debug, Clone)]
pub(crate) struct HubPiece {
    bytes: Bytes,
    parts: Arc<[Bytes]>,
    /// Bus sequence number of the first chunk.
    first_seq: u64,
}

impl HubPiece {
    fn chunks(&self) -> u64 {
        self.parts.len() as u64
    }

    fn end_seq(&self) -> u64 {
        self.first_seq + self.chunks()
    }
}

/// A run of whole TS packets for a client, and how many bus chunks it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// The packets.
    pub bytes: Bytes,
    /// Bus chunks in `bytes` (for the chunk counters of sessions and outputs).
    pub chunks: u32,
}

/// `parts` as one buffer (a single part without a copy).
fn join(parts: &[Bytes]) -> Bytes {
    match parts {
        [] => Bytes::new(),
        [one] => one.clone(),
        _ => {
            let mut joined = BytesMut::with_capacity(parts.iter().map(Bytes::len).sum());
            for p in parts {
                joined.extend_from_slice(p);
            }
            joined.freeze()
        }
    }
}

/// Collects chunks into pieces of at most [`MAX_PIECE_BYTES`].
#[derive(Debug, Default)]
pub(crate) struct PieceBuilder {
    parts: Vec<Bytes>,
    len: usize,
    first_seq: u64,
}

impl PieceBuilder {
    /// Adds the chunk with bus sequence number `seq`; returns a finished piece when the chunk
    /// made it full.
    pub(crate) fn push(&mut self, chunk: Bytes, seq: u64) -> Option<HubPiece> {
        if self.parts.is_empty() {
            self.first_seq = seq;
        }
        self.len += chunk.len();
        self.parts.push(chunk);
        (self.len >= MAX_PIECE_BYTES).then(|| self.take()).flatten()
    }

    /// The chunks collected so far as one piece, or `None` when there are none.
    pub(crate) fn take(&mut self) -> Option<HubPiece> {
        if self.parts.is_empty() {
            return None;
        }
        let parts: Arc<[Bytes]> = std::mem::take(&mut self.parts).into();
        self.len = 0;
        Some(HubPiece {
            bytes: join(&parts),
            parts,
            first_seq: self.first_seq,
        })
    }
}

/// The running hub of an endpoint, if any, and where its window comes from.
#[derive(Debug)]
pub(crate) struct HubSlot {
    slot: Mutex<Option<HubHandle>>,
    window: fn() -> Duration,
}

impl Default for HubSlot {
    /// The window of `settings.http_flush_ms`.
    fn default() -> Self {
        Self::with_window(gammity_core::tuning::http_flush)
    }
}

#[derive(Debug)]
struct HubHandle {
    tx: broadcast::Sender<Fan>,
    /// Identifies the stream bus the hub reads (a stream restart brings a new bus). Holding
    /// the counters does not keep the bus open.
    bus: Arc<BusStats>,
}

/// A client's place at the hub.
pub(crate) struct HubJoin {
    rx: broadcast::Receiver<Fan>,
    /// Bus sequence number of the first chunk published after the join.
    joined_seq: u64,
}

impl HubSlot {
    /// A slot whose window comes from `window` (tests).
    pub(crate) fn with_window(window: fn() -> Duration) -> Self {
        Self {
            slot: Mutex::new(None),
            window,
        }
    }

    /// The window now; zero means no hub (every client reads the bus itself).
    pub(crate) fn window(&self) -> Duration {
        (self.window)()
    }

    /// Joins the hub of `bus`, started now when there is none. Must be called inside a tokio
    /// runtime, and before the client reads its PAT/PMT snapshot.
    pub(crate) fn join(self: &Arc<Self>, bus: &StreamBusTx, cancel: &CancellationToken) -> HubJoin {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = slot.as_ref().filter(|h| Arc::ptr_eq(&h.bus, bus.stats())) {
            let rx = h.tx.subscribe();
            return HubJoin {
                rx,
                joined_seq: bus.stats().sent_chunks.get(),
            };
        }
        let (tx, rx) = broadcast::channel(FAN_CAPACITY);
        let bus_rx = bus.subscribe();
        // The next chunk the hub reads is the one published after this count (a chunk being
        // published right now may shift it by one; that only moves the cut by one chunk).
        let seq = bus.stats().sent_chunks.get();
        let hub = Hub {
            rx: bus_rx,
            tx: tx.clone(),
            slot: Arc::clone(self),
            cancel: cancel.clone(),
            seq,
            ring: bus.capacity(),
            window: self.window,
        };
        *slot = Some(HubHandle {
            tx,
            bus: Arc::clone(bus.stats()),
        });
        tokio::spawn(hub.run());
        HubJoin {
            rx,
            joined_seq: seq,
        }
    }

    /// Whether a hub is running (tests).
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

/// The longest window that keeps a burst of `chunks` (read over `elapsed`) within half of a
/// ring of `ring` chunks.
pub(crate) fn window_limit(ring: usize, chunks: usize, elapsed: Duration) -> Duration {
    if chunks == 0 {
        return Duration::MAX;
    }
    let half = (ring / 2).max(1) as u32;
    elapsed.saturating_mul(half) / u32::try_from(chunks).unwrap_or(u32::MAX)
}

struct Hub {
    rx: StreamBusRx,
    tx: broadcast::Sender<Fan>,
    slot: Arc<HubSlot>,
    cancel: CancellationToken,
    /// Bus sequence number of the next chunk read.
    seq: u64,
    /// Capacity of the bus ring, in chunks.
    ring: usize,
    window: fn() -> Duration,
}

impl Hub {
    async fn run(mut self) {
        let mut piece = PieceBuilder::default();
        let mut limit = Duration::MAX;
        let mut last_drain = Instant::now();
        // One cancellation future and one timer for the whole loop instead of new ones per
        // window (each registers and removes an entry under a lock).
        let cancelled = self.cancel.clone().cancelled_owned();
        tokio::pin!(cancelled);
        let wait = tokio::time::sleep_until(tokio::time::Instant::now());
        tokio::pin!(wait);
        'run: loop {
            let first = tokio::select! {
                biased;
                () = &mut cancelled => break 'run,
                r = self.rx.recv() => r,
            };
            let mut read = 0usize;
            match first {
                Ok(chunk) => {
                    read += 1;
                    self.add(&mut piece, chunk);
                }
                Err(RecvError::Lagged(n)) => {
                    self.lagged(&mut piece, n);
                    limit /= 2;
                    continue;
                }
                Err(RecvError::Closed) => break 'run,
            }
            // Leave the rest of the window in the bus ring: no wake-up per chunk.
            let window = (self.window)().min(limit);
            if !window.is_zero() {
                wait.as_mut().reset(tokio::time::Instant::now() + window);
                tokio::select! {
                    biased;
                    () = &mut cancelled => break 'run,
                    () = &mut wait => {}
                }
            }
            let mut closed = false;
            loop {
                match self.rx.try_recv() {
                    Ok(chunk) => {
                        read += 1;
                        self.add(&mut piece, chunk);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Lagged(n)) => {
                        self.lagged(&mut piece, n);
                        limit /= 2;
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
            let now = Instant::now();
            limit = window_limit(self.ring, read, now - last_drain);
            last_drain = now;
            if self.tx.receiver_count() == 0 && self.retire(false) {
                return;
            }
        }
        self.retire(true);
    }

    fn add(&mut self, piece: &mut PieceBuilder, chunk: TsChunk) {
        if let Some(p) = piece.push(chunk.into_data(), self.seq) {
            self.send(Fan::Data(p));
        }
        self.seq += 1;
    }

    /// The hub missed `n` chunks: what came before the gap goes out first.
    fn lagged(&mut self, piece: &mut PieceBuilder, n: u64) {
        if let Some(p) = piece.take() {
            self.send(Fan::Data(p));
        }
        self.seq += n;
        self.send(Fan::Lagged(n));
    }

    fn send(&self, item: Fan) {
        // No receivers: the next check retires the hub.
        let _ = self.tx.send(item);
    }

    /// Removes the hub from the slot. Without `force` only while it has no receivers (a
    /// client joins under the same lock, so none can slip in between). Returns true when
    /// the hub should end.
    fn retire(&self, force: bool) -> bool {
        let mut slot = self
            .slot
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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
/// piece of the hub from the join on. `limit_bytes` is the client's queue; with a `filter`
/// the client gets the stream through it, the first PAT/PMT included.
pub(crate) fn spawn_client<O: FeedObserver>(
    join: HubJoin,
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
        hub: join.rx,
        joined_seq: join.joined_seq,
        next_seq: None,
        tx,
        budget: Arc::clone(&budget),
        state,
        observer,
        initial,
        slow,
        #[cfg(test)]
        gaps: 0,
    };
    tokio::spawn(pump.run());
    ClientQueue { rx, budget }
}

struct ClientPump<O> {
    hub: broadcast::Receiver<Fan>,
    joined_seq: u64,
    /// Bus sequence number the next piece should start at (after the first piece).
    next_seq: Option<u64>,
    tx: mpsc::Sender<Piece>,
    budget: Arc<Budget>,
    state: Option<FilterState>,
    observer: O,
    initial: Vec<Bytes>,
    slow: SlowPolicy,
    /// Gaps seen (tests).
    #[cfg(test)]
    gaps: u64,
}

/// Whether the pump goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Continue,
    Stop,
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
        let cancelled = self.observer.cancel_token().clone().cancelled_owned();
        tokio::pin!(cancelled);
        loop {
            tokio::select! {
                biased;
                () = &mut cancelled => return,
                () = self.tx.closed() => {
                    self.observer.closed(REASON_CLIENT_CLOSED);
                    return;
                }
                received = self.hub.recv() => {
                    if self.step(received, &mut lag) == Step::Stop {
                        return;
                    }
                }
            }
        }
    }

    /// Handles one item from the hub.
    fn step(
        &mut self,
        received: Result<Fan, broadcast::error::RecvError>,
        lag: &mut LagTracker,
    ) -> Step {
        match received {
            Ok(Fan::Data(piece)) => {
                let Some(piece) = self.take(&piece) else {
                    return Step::Continue;
                };
                match self.deliver(piece, lag) {
                    Delivery::Queued | Delivery::Dropped(false) => Step::Continue,
                    Delivery::Dropped(true) => {
                        self.slow();
                        Step::Stop
                    }
                    Delivery::ClientGone => {
                        self.observer.closed(REASON_CLIENT_CLOSED);
                        Step::Stop
                    }
                }
            }
            // The hub missed chunks: counted, but not the client's fault (no episode).
            Ok(Fan::Lagged(n)) => {
                self.observer.dropped(n);
                self.next_seq = self.next_seq.map(|s| s + n);
                self.gap();
                Step::Continue
            }
            // The pump itself missed pieces (no CPU); the next piece's sequence number says
            // how many chunks, and they are counted then. Not the client's fault either.
            Err(broadcast::error::RecvError::Lagged(_)) => {
                self.gap();
                Step::Continue
            }
            Err(broadcast::error::RecvError::Closed) => {
                self.observer.closed(REASON_STREAM_STOPPED);
                Step::Stop
            }
        }
    }

    /// A gap in the stream: the filter must not take the data after it as a continuation.
    fn gap(&mut self) {
        #[cfg(test)]
        {
            self.gaps += 1;
        }
        if let Some(s) = self.state.as_mut() {
            s.discontinuity();
        }
    }

    /// What this client gets of a hub piece: from its join on, through its filter. `None`
    /// when nothing is left. Counts chunks the pump missed before it.
    fn take(&mut self, piece: &HubPiece) -> Option<Piece> {
        if piece.end_seq() <= self.joined_seq {
            // Published before the join (before the client's PAT/PMT snapshot).
            return None;
        }
        if let Some(expected) = self.next_seq {
            let missed = piece.first_seq.saturating_sub(expected);
            if missed > 0 {
                self.observer.dropped(missed);
            }
        }
        self.next_seq = Some(piece.end_seq());
        let skip = usize::try_from(self.joined_seq.saturating_sub(piece.first_seq))
            .unwrap_or(usize::MAX)
            .min(piece.parts.len());
        let parts = &piece.parts[skip..];
        let chunks = u32::try_from(parts.len()).unwrap_or(u32::MAX);
        let Some(state) = self.state.as_mut() else {
            let bytes = if skip == 0 {
                piece.bytes.clone()
            } else {
                join(parts)
            };
            return Some(Piece { bytes, chunks });
        };
        // Through the filter chunk by chunk: an untouched chunk is passed on as it is.
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            state.apply(TsChunk::new_unchecked(part.clone(), Instant::now()), |c| {
                out.push(c.into_data())
            });
        }
        (!out.is_empty()).then(|| Piece {
            bytes: join(&out),
            chunks,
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
        // The data after the dropped piece does not continue it.
        self.gap();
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
        assert!(b.push(one.clone(), 5).is_none());
        // A single chunk is handed on as it is (same buffer).
        let p = b.take().unwrap();
        assert_eq!((p.chunks(), p.first_seq), (1, 5));
        assert_eq!(p.bytes.as_ptr(), one.as_ptr());

        let chunk = Bytes::from(vec![0x47; 7 * 188]);
        let per_piece = MAX_PIECE_BYTES.div_ceil(chunk.len());
        let mut full = None;
        for i in 0..per_piece {
            full = b.push(chunk.clone(), 10 + i as u64);
        }
        let full = full.expect("a full piece");
        assert_eq!(full.chunks() as usize, per_piece);
        assert_eq!(full.first_seq, 10);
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

    #[test]
    fn the_window_keeps_a_burst_within_half_the_ring() {
        let ms = Duration::from_millis;
        // 1024-chunk ring, 512 chunks read over 20 ms: 20 ms is the limit.
        assert_eq!(window_limit(1024, 512, ms(20)), ms(20));
        // Twice as fast: half the window.
        assert_eq!(window_limit(1024, 1024, ms(20)), ms(10));
        // A slow stream does not limit the configured window.
        assert!(window_limit(1024, 10, ms(20)) > ms(100));
        assert_eq!(window_limit(1024, 0, ms(20)), Duration::MAX);
    }

    /// Counts what a pump reports.
    #[derive(Default)]
    struct Seen {
        dropped: std::sync::atomic::AtomicU64,
        lag_events: std::sync::atomic::AtomicU64,
        closed: Mutex<Option<&'static str>>,
    }

    struct TestObserver {
        cancel: CancellationToken,
        seen: Arc<Seen>,
    }

    impl FeedObserver for TestObserver {
        fn cancel_token(&self) -> &CancellationToken {
            &self.cancel
        }
        fn dropped(&self, n: u64) {
            self.seen.dropped.fetch_add(n, Ordering::Relaxed);
        }
        fn lag_event(&self) {
            self.seen.lag_events.fetch_add(1, Ordering::Relaxed);
        }
        fn closed(&self, reason: &'static str) {
            *self.seen.closed.lock().unwrap() = Some(reason);
        }
    }

    fn pump(
        joined_seq: u64,
        filter: Option<Arc<ComponentFilter>>,
        limit: usize,
    ) -> (ClientPump<TestObserver>, mpsc::Receiver<Piece>, Arc<Seen>) {
        let (_, hub) = broadcast::channel(4);
        let (tx, rx) = mpsc::channel(64);
        let seen = Arc::new(Seen::default());
        let pump = ClientPump {
            hub,
            joined_seq,
            next_seq: None,
            tx,
            budget: Budget::new(limit),
            state: filter.map(FilterState::new),
            observer: TestObserver {
                cancel: CancellationToken::new(),
                seen: Arc::clone(&seen),
            },
            initial: Vec::new(),
            slow: SlowPolicy {
                episodes: 1,
                window: Duration::from_secs(10),
                stall: Duration::from_secs(5),
            },
            gaps: 0,
        };
        (pump, rx, seen)
    }

    fn chunk(pid: u16, first: u64) -> Bytes {
        gammity_core::mock::chunk(pid, first, 7).into_data()
    }

    fn hub_piece(first_seq: u64, n: u64) -> HubPiece {
        let mut b = PieceBuilder::default();
        for i in 0..n {
            assert!(
                b.push(chunk(0x100, (first_seq + i) * 7), first_seq + i)
                    .is_none()
            );
        }
        b.take().unwrap()
    }

    fn seqs(bytes: &[u8]) -> Vec<u64> {
        bytes
            .chunks(gammity_ts::packet::TS_PACKET_SIZE)
            .filter_map(gammity_core::mock::seq)
            .collect()
    }

    #[test]
    fn hub_lag_is_counted_and_marks_a_gap_but_never_closes_the_client() {
        let filter = Arc::new(ComponentFilter::new(Vec::new(), 1));
        let (mut p, _rx, seen) = pump(0, Some(filter), 1 << 20);
        let mut lag = LagTracker::new(p.slow);
        // One lag episode would close a client under this policy; hub lag is not one.
        for _ in 0..5 {
            assert_eq!(p.step(Ok(Fan::Lagged(3)), &mut lag), Step::Continue);
        }
        assert_eq!(
            p.step(Err(broadcast::error::RecvError::Lagged(2)), &mut lag),
            Step::Continue
        );
        assert_eq!(seen.dropped.load(Ordering::Relaxed), 15);
        assert_eq!(seen.lag_events.load(Ordering::Relaxed), 0);
        assert!(seen.closed.lock().unwrap().is_none());
        assert_eq!(p.gaps, 6, "every lag tells the filter about the gap");
    }

    #[test]
    fn pieces_the_pump_missed_are_counted_in_bus_chunks() {
        let (mut p, mut rx, seen) = pump(0, None, 1 << 20);
        let mut lag = LagTracker::new(p.slow);
        p.step(Ok(Fan::Data(hub_piece(0, 10))), &mut lag);
        p.step(Err(broadcast::error::RecvError::Lagged(3)), &mut lag);
        // Three pieces of 10 chunks were missed: the next one starts at 40.
        p.step(Ok(Fan::Data(hub_piece(40, 10))), &mut lag);
        assert_eq!(seen.dropped.load(Ordering::Relaxed), 30);
        assert_eq!(rx.try_recv().unwrap().chunks, 10);
        let second = rx.try_recv().unwrap();
        assert_eq!(seqs(&second.bytes), (280..350).collect::<Vec<_>>());
    }

    #[test]
    fn a_late_joiner_starts_exactly_at_its_join() {
        let (mut p, mut rx, seen) = pump(14, None, 1 << 20);
        let mut lag = LagTracker::new(p.slow);
        // Entirely before the join: skipped.
        p.step(Ok(Fan::Data(hub_piece(0, 10))), &mut lag);
        assert!(rx.try_recv().is_err());
        // Started before the join: cut at the join.
        p.step(Ok(Fan::Data(hub_piece(10, 10))), &mut lag);
        let first = rx.try_recv().unwrap();
        assert_eq!(first.chunks, 6);
        assert_eq!(seqs(&first.bytes), (14 * 7..20 * 7).collect::<Vec<_>>());
        p.step(Ok(Fan::Data(hub_piece(20, 2))), &mut lag);
        assert_eq!(rx.try_recv().unwrap().chunks, 2);
        assert_eq!(seen.dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn only_a_full_client_queue_is_an_episode() {
        // Room for one piece: the second overflows, which closes the client under this
        // policy (one episode).
        let (mut p, _rx, seen) = pump(0, None, 1);
        let mut lag = LagTracker::new(p.slow);
        assert_eq!(
            p.step(Ok(Fan::Data(hub_piece(0, 2))), &mut lag),
            Step::Continue
        );
        assert_eq!(p.step(Ok(Fan::Data(hub_piece(2, 2))), &mut lag), Step::Stop);
        assert_eq!(seen.dropped.load(Ordering::Relaxed), 2);
        assert_eq!(seen.lag_events.load(Ordering::Relaxed), 1);
        assert_eq!(*seen.closed.lock().unwrap(), Some(REASON_SLOW_CONSUMER));
    }
}
