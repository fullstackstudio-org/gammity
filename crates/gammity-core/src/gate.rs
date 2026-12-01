//! Send gates: whether an output may send at this instant (task 15.7, AD-49).
//!
//! An output of a cluster job that must never run on two nodes at once (a push output of an
//! exclusive job: multicast, a modulator, an SRT caller, RTMP or HTTP push) holds a
//! [`SendGate`]. The cluster sets the gate's cell to the end of the node's fence (or closes
//! it) whenever its assignment table or its fence changes; the output asks
//! [`SendGate::is_open`] at every flush and drops what it would send while the gate is
//! closed. The gate is a deadline, not a flag: it closes by itself at the end of the fence,
//! at the first flush after it, without a timer or a message, even when the cluster task is
//! stuck.
//!
//! An output without a gate ([`SendGate::open`], every output outside a cluster and every
//! output of an unplaced stream) costs one branch per check; a gated one one atomic load and
//! one read of the cluster clock.
//!
//! The hot-standby pair (task 15.12, AD-56) uses the same gates: its `ActiveGate` is a
//! [`Gates`] whose cells are all [`OPEN`] while the node is active and all [`CLOSED`] while
//! it is passive ([`Gates::set_all`]), so a gated output of a pair costs one atomic load and
//! no clock read. A pair has no placement (validation), so an output follows either the
//! fence of its placed job or the active state of its pair, never both.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// The value of a cell that is open without a deadline.
pub const OPEN: u64 = u64::MAX;
/// The value of a closed cell.
pub const CLOSED: u64 = 0;

/// The clock a gate's deadline is on: milliseconds of the cluster clock.
pub type GateClock = fn() -> u64;

/// One gate: open while the clock is before `until`.
#[derive(Debug)]
pub struct GateCell {
    until: AtomicU64,
    clock: GateClock,
}

impl GateCell {
    /// A cell on `clock` with the deadline `until`.
    #[must_use]
    pub fn new(clock: GateClock, until: u64) -> Self {
        Self {
            until: AtomicU64::new(until),
            clock,
        }
    }

    /// Whether the gate is open now.
    #[must_use]
    pub fn is_open(&self) -> bool {
        match self.until.load(Ordering::Acquire) {
            OPEN => true,
            CLOSED => false,
            until => (self.clock)() < until,
        }
    }

    /// The deadline: [`OPEN`], [`CLOSED`] or a time of the clock.
    #[must_use]
    pub fn until(&self) -> u64 {
        self.until.load(Ordering::Acquire)
    }

    /// Sets the deadline.
    pub fn set_until(&self, until: u64) {
        self.until.store(until, Ordering::Release);
    }
}

/// What an output asks before it sends. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct SendGate(Option<Arc<GateCell>>);

impl SendGate {
    /// A gate that is always open (no cell).
    #[must_use]
    pub fn open() -> Self {
        Self(None)
    }

    /// A gate on `cell`.
    #[must_use]
    pub fn on(cell: Arc<GateCell>) -> Self {
        Self(Some(cell))
    }

    /// Whether the output may send now.
    #[inline]
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.0.as_ref().is_none_or(|c| c.is_open())
    }

    /// Whether this gate has a cell (it can close).
    #[must_use]
    pub fn is_gated(&self) -> bool {
        self.0.is_some()
    }

    /// The deadline of the cell ([`OPEN`] without one): for status displays.
    #[must_use]
    pub fn until(&self) -> u64 {
        self.0.as_ref().map_or(OPEN, |c| c.until())
    }

    /// Resolves once the gate is open (at once without a cell). The deadline can move at
    /// any time, so it is asked again every [`POLL`].
    pub async fn opened(&self) {
        while !self.is_open() {
            tokio::time::sleep(POLL).await;
        }
    }

    /// Resolves once the gate has been closed for `budget` without a break (never without a
    /// cell): a connection-based output ends its session then, so a node whose fence ended
    /// does not hold a second session at the destination (an SRT caller, an RTMP publish, a
    /// long HTTP upload).
    pub async fn closed_for(&self, budget: std::time::Duration) {
        if self.0.is_none() {
            return std::future::pending().await;
        }
        let mut since: Option<tokio::time::Instant> = None;
        loop {
            if self.is_open() {
                since = None;
            } else {
                let at = *since.get_or_insert_with(tokio::time::Instant::now);
                if at.elapsed() >= budget {
                    return;
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

/// The streams a passive node of a hot-standby pair does not serve to pull clients (task
/// 15.12): the Simulcrypt-scrambled ones. Their ECMG channel is connected on the active node
/// only, so on the passive node they are scrambled with control words no ECM carries; play
/// and link requests for them answer `503 standby_passive` there, so clients and balancers
/// go to the active node. Cheap to clone; clones share state. [`StandbyHold::none`] (every
/// node outside a pair) holds nothing.
#[derive(Debug, Clone, Default)]
pub struct StandbyHold(Option<Arc<HoldInner>>);

#[derive(Debug)]
struct HoldInner {
    active: tokio::sync::watch::Receiver<bool>,
    streams: arc_swap::ArcSwap<std::collections::HashSet<String>>,
}

impl StandbyHold {
    /// Holds nothing.
    #[must_use]
    pub fn none() -> Self {
        Self(None)
    }

    /// Holds the streams of [`StandbyHold::set_streams`] while `active` is `false`.
    #[must_use]
    pub fn new(active: tokio::sync::watch::Receiver<bool>) -> Self {
        Self(Some(Arc::new(HoldInner {
            active,
            streams: arc_swap::ArcSwap::from_pointee(std::collections::HashSet::new()),
        })))
    }

    /// The streams (and multiplexes) that are held while passive: the Simulcrypt-scrambled
    /// ones of the applied config.
    pub fn set_streams(&self, streams: impl IntoIterator<Item = String>) {
        if let Some(inner) = &self.0 {
            inner.streams.store(Arc::new(streams.into_iter().collect()));
        }
    }

    /// Whether a pull request for `stream` must be refused now.
    #[must_use]
    pub fn holds(&self, stream: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|i| !*i.active.borrow() && i.streams.load().contains(stream))
    }
}

/// The `Retry-After` of a `503 standby_passive`, in seconds.
pub const STANDBY_RETRY_AFTER_S: u32 = 2;

/// How often [`SendGate::opened`] and [`SendGate::closed_for`] look at the deadline.
pub const POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// How long a connection-based output keeps its session while its gate is closed before it
/// ends it (within the stop latency of the fence budget, AD-49).
pub const SESSION_STOP: std::time::Duration = std::time::Duration::from_millis(250);

/// The gate cells of a node, by key (`<stream>/<output>`). The cluster owns it; the wiring
/// of outputs takes a cell for every gated output from it. A new cell is closed: an output
/// never sends before the cluster opened its gate.
#[derive(Debug)]
pub struct Gates {
    clock: GateClock,
    cells: Mutex<HashMap<String, Arc<GateCell>>>,
    /// The deadline of a new cell ([`CLOSED`] unless [`Gates::set_all`] moved it).
    initial: AtomicU64,
}

impl Gates {
    /// An empty set on `clock`.
    #[must_use]
    pub fn new(clock: GateClock) -> Self {
        Self {
            clock,
            cells: Mutex::new(HashMap::new()),
            initial: AtomicU64::new(CLOSED),
        }
    }

    /// The key of the gate of output `output` of stream `stream`.
    #[must_use]
    pub fn key(stream: &str, output: &str) -> String {
        format!("{stream}/{output}")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<GateCell>>> {
        self.cells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cell of `key`, created closed when there is none (with the deadline of the last
    /// [`Gates::set_all`] when there was one). The same cell every time, so an output that
    /// keeps running keeps following it.
    #[must_use]
    pub fn cell(&self, key: &str) -> Arc<GateCell> {
        let mut cells = self.lock();
        let initial = self.initial.load(Ordering::Acquire);
        Arc::clone(
            cells
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(GateCell::new(self.clock, initial))),
        )
    }

    /// Sets every cell, and every cell created from now on, to `until` (the active gate of a
    /// hot-standby pair: [`OPEN`] while active, [`CLOSED`] while passive). Under the lock of
    /// the cells, so a cell created at the same time gets the new deadline too.
    pub fn set_all(&self, until: u64) {
        let cells = self.lock();
        self.initial.store(until, Ordering::Release);
        for cell in cells.values() {
            cell.set_until(until);
        }
    }

    /// The gate of `key` for an output.
    #[must_use]
    pub fn gate(&self, key: &str) -> SendGate {
        SendGate::on(self.cell(key))
    }

    /// Sets every cell from `until(key)`; keys it answers `None` for are closed.
    pub fn update(&self, mut until: impl FnMut(&str) -> Option<u64>) {
        for (key, cell) in self.lock().iter() {
            cell.set_until(until(key).unwrap_or(CLOSED));
        }
    }

    /// Whether any cell whose key starts with `<stream>/` is open now.
    #[must_use]
    pub fn any_open(&self, stream: &str) -> bool {
        let prefix = format!("{stream}/");
        self.lock()
            .iter()
            .any(|(k, c)| k.starts_with(&prefix) && c.is_open())
    }

    /// The deadlines of every cell, by key (for tests and the API).
    #[must_use]
    pub fn snapshot(&self) -> Vec<(String, u64)> {
        let mut out: Vec<(String, u64)> = self
            .lock()
            .iter()
            .map(|(k, c)| (k.clone(), c.until()))
            .collect();
        out.sort();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64 as Clock;

    static NOW: Clock = Clock::new(1000);
    fn now() -> u64 {
        NOW.load(Ordering::SeqCst)
    }

    #[test]
    fn a_gate_is_a_deadline() {
        assert!(SendGate::open().is_open());
        assert!(!SendGate::open().is_gated());
        let gates = Gates::new(now);
        let g = gates.gate(&Gates::key("tv", "mc"));
        assert!(g.is_gated());
        assert!(!g.is_open(), "a new cell is closed");
        gates.update(|k| (k == "tv/mc").then_some(1500));
        assert!(g.is_open());
        assert!(gates.any_open("tv") && !gates.any_open("t"));
        NOW.store(1500, Ordering::SeqCst);
        assert!(!g.is_open(), "closes by itself at the deadline");
        gates.update(|_| Some(OPEN));
        assert!(g.is_open());
        gates.update(|_| None);
        assert!(!g.is_open());
        assert_eq!(gates.snapshot(), [("tv/mc".to_owned(), CLOSED)]);
    }

    #[test]
    fn a_standby_hold_refuses_its_streams_only_while_passive() {
        assert!(!StandbyHold::none().holds("tv"));
        let (active, rx) = tokio::sync::watch::channel(false);
        let hold = StandbyHold::new(rx);
        let copy = hold.clone();
        assert!(!hold.holds("tv"), "nothing held yet");
        hold.set_streams(["tv".to_owned()]);
        assert!(hold.holds("tv") && !hold.holds("radio"));
        active.send_replace(true);
        assert!(!hold.holds("tv"), "the active node serves");
        active.send_replace(false);
        assert!(copy.holds("tv"), "clones share state");
    }

    #[test]
    fn set_all_moves_existing_and_future_cells() {
        let gates = Gates::new(now);
        let a = gates.gate("s/a");
        assert!(!a.is_open());
        gates.set_all(OPEN);
        assert!(a.is_open());
        let b = gates.gate("s/b");
        assert!(b.is_open(), "a cell made while open starts open");
        gates.set_all(CLOSED);
        assert!(!a.is_open() && !b.is_open());
        assert!(!gates.gate("s/c").is_open());
    }

    /// A `closed_for` made once completes after its budget even while other branches of a
    /// select loop keep firing (a fresh one per iteration would never complete).
    #[tokio::test]
    async fn closed_for_completes_while_other_branches_fire() {
        static CLOSED_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        fn now() -> u64 {
            CLOSED_NOW.load(Ordering::SeqCst)
        }
        let gates = Gates::new(now);
        let gate = gates.gate("s/o");
        let budget = std::time::Duration::from_millis(200);
        let gated = gate.closed_for(budget);
        tokio::pin!(gated);
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(5));
        let started = tokio::time::Instant::now();
        let mut ticks = 0u32;
        loop {
            tokio::select! {
                () = &mut gated => break,
                _ = tick.tick() => ticks += 1,
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(2),
                "never completed"
            );
        }
        assert!(started.elapsed() >= budget);
        assert!(ticks > 10, "the ticks kept firing");
    }
}
