//! Packet taps: a way to copy what one source or output sees into a capture, without ever
//! slowing the stream down.
//!
//! Every [`crate::stats::SourceStats`] and [`crate::stats::OutputStats`] carries a [`TapPoint`].
//! While nothing is attached, the hot path pays one relaxed atomic load. A capture attaches a
//! [`TapSink`]; the points then hand it copies of what passes:
//!
//! - [`TapPoint::ts`]: the TS chunks of a source (as published on its bus) or of an output (as
//!   taken from the stream bus; an output whose clients read the stream bus themselves is fed
//!   by its runner, see [`crate::output::CaptureFeed`]);
//! - [`TapPoint::datagram`]: real UDP datagrams, from the UDP input (as received) and the UDP
//!   output (as sent). Such a point is marked with [`TapPoint::provides_datagrams`]; sinks that
//!   want packets then take these instead of the TS chunks.
//!
//! A sink is a bounded channel: when the writer behind it cannot keep up, [`TapSink`] drops the
//! record and counts it. It never waits, never allocates unboundedly and never fails the
//! caller.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;

/// What a sink wants to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapMode {
    /// Packets: the real datagrams where the point has them, else the TS chunks (the writer
    /// wraps those in synthetic UDP/IP).
    Packets,
    /// The TS bytes only, whatever the transport.
    Ts,
}

/// One copied item.
#[derive(Debug, Clone)]
pub struct TapRecord {
    /// When it passed, nanoseconds since the Unix epoch.
    pub at_ns: u64,
    /// What passed.
    pub kind: TapKind,
}

/// What passed a tap.
#[derive(Debug, Clone)]
pub enum TapKind {
    /// A UDP datagram (an RTP packet included), with the addresses when they are known.
    Datagram {
        /// Source address, when known.
        src: Option<SocketAddr>,
        /// Destination address, when known.
        dst: Option<SocketAddr>,
        /// The UDP payload.
        data: Vec<u8>,
    },
    /// Whole TS packets.
    Ts(Vec<u8>),
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// The receiving end of a tap: counts what was accepted and what was dropped.
#[derive(Debug)]
pub struct TapSink {
    mode: TapMode,
    tx: SyncSender<TapRecord>,
    /// Records handed to the writer.
    accepted: AtomicU64,
    /// Records dropped because the writer was behind.
    dropped: AtomicU64,
    /// Set by the writer when it wants no more (size limit, stop).
    closed: AtomicBool,
}

impl TapSink {
    /// A sink with room for `queue` records, and the receiver for the writer.
    #[must_use]
    pub fn new(mode: TapMode, queue: usize) -> (Arc<Self>, Receiver<TapRecord>) {
        let (tx, rx) = sync_channel(queue.max(1));
        (
            Arc::new(Self {
                mode,
                tx,
                accepted: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
                closed: AtomicBool::new(false),
            }),
            rx,
        )
    }

    /// What this sink wants.
    #[must_use]
    pub fn mode(&self) -> TapMode {
        self.mode
    }

    /// Records handed over.
    #[must_use]
    pub fn accepted(&self) -> u64 {
        self.accepted.load(Ordering::Relaxed)
    }

    /// Records dropped (the writer was behind).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Tells the points to stop delivering.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    /// Whether [`TapSink::close`] was called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    fn offer(&self, record: TapRecord) {
        if self.is_closed() {
            return;
        }
        match self.tx.try_send(record) {
            Ok(()) => {
                self.accepted.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            // The writer is gone.
            Err(TrySendError::Disconnected(_)) => self.close(),
        }
    }
}

/// The place on a source or output where captures attach.
#[derive(Debug, Default)]
pub struct TapPoint {
    sinks: ArcSwap<Vec<Arc<TapSink>>>,
    /// Whether any sink is attached (the fast check).
    active: AtomicBool,
    /// Whether the owner hands over real datagrams.
    datagrams: AtomicBool,
    /// Serialises attach and detach.
    edit: Mutex<()>,
    /// Woken when a sink is attached ([`TapPoint::wait_active`]).
    attached: tokio::sync::Notify,
}

impl TapPoint {
    /// Whether a sink is attached. One relaxed load: the check of the hot path.
    #[inline]
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Declares that the owner hands over real datagrams with [`TapPoint::datagram`]; sinks in
    /// [`TapMode::Packets`] then ignore the TS chunks of this point.
    pub fn provides_datagrams(&self) {
        self.datagrams.store(true, Ordering::Relaxed);
    }

    /// Whether the owner hands over real datagrams.
    #[must_use]
    pub fn has_datagrams(&self) -> bool {
        self.datagrams.load(Ordering::Relaxed)
    }

    /// Attaches `sink`.
    pub fn attach(&self, sink: &Arc<TapSink>) {
        let _edit = self.edit.lock().unwrap_or_else(PoisonError::into_inner);
        let mut list: Vec<Arc<TapSink>> = self.sinks.load().iter().cloned().collect();
        list.push(Arc::clone(sink));
        self.sinks.store(Arc::new(list));
        self.active.store(true, Ordering::Relaxed);
        self.attached.notify_waiters();
    }

    /// Waits until a sink is attached (returns at once when one is). For owners that only
    /// read their data while a capture runs (see [`crate::output::CaptureFeed::Bus`]).
    pub async fn wait_active(&self) {
        loop {
            let notified = self.attached.notified();
            tokio::pin!(notified);
            // Registered before the check: an attach between the check and the wait wakes it.
            notified.as_mut().enable();
            if self.is_active() {
                return;
            }
            notified.await;
        }
    }

    /// Detaches `sink` (and any sink that was closed).
    pub fn detach(&self, sink: &Arc<TapSink>) {
        let _edit = self.edit.lock().unwrap_or_else(PoisonError::into_inner);
        let list: Vec<Arc<TapSink>> = self
            .sinks
            .load()
            .iter()
            .filter(|s| !Arc::ptr_eq(s, sink) && !s.is_closed())
            .cloned()
            .collect();
        self.active.store(!list.is_empty(), Ordering::Relaxed);
        self.sinks.store(Arc::new(list));
    }

    /// Copies TS packets to the sinks that want them. Call only when [`TapPoint::is_active`].
    pub fn ts(&self, packets: &[u8]) {
        let at_ns = now_ns();
        let raw = self.has_datagrams();
        for sink in self.sinks.load().iter() {
            if sink.mode == TapMode::Packets && raw {
                continue;
            }
            sink.offer(TapRecord {
                at_ns,
                kind: TapKind::Ts(packets.to_vec()),
            });
        }
    }

    /// Copies a datagram to the sinks in [`TapMode::Packets`]. Call only when
    /// [`TapPoint::is_active`].
    pub fn datagram(&self, src: Option<SocketAddr>, dst: Option<SocketAddr>, data: &[u8]) {
        let at_ns = now_ns();
        for sink in self.sinks.load().iter() {
            if sink.mode != TapMode::Packets {
                continue;
            }
            sink.offer(TapRecord {
                at_ns,
                kind: TapKind::Datagram {
                    src,
                    dst,
                    data: data.to_vec(),
                },
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_point_is_inactive_and_attach_detach_toggle_it() {
        let point = TapPoint::default();
        assert!(!point.is_active());
        let (sink, _rx) = TapSink::new(TapMode::Ts, 4);
        point.attach(&sink);
        assert!(point.is_active());
        point.detach(&sink);
        assert!(!point.is_active());
    }

    #[test]
    fn modes_pick_what_they_get() {
        let point = TapPoint::default();
        let (packets, prx) = TapSink::new(TapMode::Packets, 8);
        let (ts, trx) = TapSink::new(TapMode::Ts, 8);
        point.attach(&packets);
        point.attach(&ts);
        // Without datagrams the packets sink takes the TS chunks, wrapped later.
        point.ts(&[0x47; 188]);
        assert!(matches!(prx.try_recv().unwrap().kind, TapKind::Ts(_)));
        assert!(matches!(trx.try_recv().unwrap().kind, TapKind::Ts(_)));
        // A point with real datagrams: the packets sink takes those, the ts sink still the TS.
        point.provides_datagrams();
        point.ts(&[0x47; 188]);
        point.datagram(None, None, b"dgram");
        assert!(matches!(
            prx.try_recv().unwrap().kind,
            TapKind::Datagram { .. }
        ));
        assert!(prx.try_recv().is_err());
        assert!(matches!(trx.try_recv().unwrap().kind, TapKind::Ts(_)));
        assert!(trx.try_recv().is_err());
    }

    #[test]
    fn a_full_queue_drops_and_never_blocks() {
        let point = TapPoint::default();
        let (sink, rx) = TapSink::new(TapMode::Ts, 2);
        point.attach(&sink);
        for _ in 0..10 {
            point.ts(&[0x47; 188]);
        }
        assert_eq!(sink.accepted(), 2);
        assert_eq!(sink.dropped(), 8);
        drop(rx);
        // The writer is gone: the sink closes itself.
        point.ts(&[0x47; 188]);
        point.ts(&[0x47; 188]);
        assert!(sink.is_closed() || sink.dropped() > 8);
    }

    #[test]
    fn a_closed_sink_gets_nothing() {
        let point = TapPoint::default();
        let (sink, rx) = TapSink::new(TapMode::Ts, 4);
        point.attach(&sink);
        sink.close();
        point.ts(&[0x47; 188]);
        assert!(rx.try_recv().is_err());
    }
}
