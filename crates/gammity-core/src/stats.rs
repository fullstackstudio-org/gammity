//! Lock-free statistics shared between the datapath and the API.
//!
//! Every counter is an `AtomicU64` updated with `Relaxed` ordering: the hot path only pays an
//! uncontended atomic add, and readers (the stats hub, the API) accept slightly stale values.
//! Each stats struct has a `snapshot()` that copies the counters into a plain value type.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// A monotonic or gauge counter readable from any thread.
#[derive(Debug, Default)]
pub struct Counter(AtomicU64);

impl Counter {
    /// Adds `n`.
    #[inline]
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }

    /// Adds one.
    #[inline]
    pub fn inc(&self) {
        self.add(1);
    }

    /// Subtracts one (for gauges), saturating at zero.
    #[inline]
    pub fn dec(&self) {
        let mut current = self.0.load(Ordering::Relaxed);
        while let Some(next) = current.checked_sub(1) {
            match self
                .0
                .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    /// Overwrites the value (for gauges).
    #[inline]
    pub fn set(&self, v: u64) {
        self.0.store(v, Ordering::Relaxed);
    }

    /// Current value.
    #[inline]
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// The local addresses a listener (an SRT listener input or output) is bound to right now;
/// empty while it is not bound. Shown in the status next to the counters.
#[derive(Debug, Default)]
pub struct ListenAddrs(Mutex<Vec<SocketAddr>>);

impl ListenAddrs {
    /// Records the addresses after a successful bind.
    pub fn set(&self, addrs: &[SocketAddr]) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = addrs.to_vec();
    }

    /// Forgets the addresses once the listener is closed.
    pub fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// The bound addresses.
    #[must_use]
    pub fn get(&self) -> Vec<SocketAddr> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// The figures of a transport with retransmission (a RIST input or output): how the link
/// itself is doing, below the transport stream. Cumulative counters survive reconnects; the
/// gauges describe the link right now.
#[derive(Debug, Default)]
pub struct TransportStats {
    /// The protocol, such as `rist` (set once by the driver).
    pub protocol: OnceLock<&'static str>,
    /// Peers connected right now (gauge).
    pub peers: Counter,
    /// Round-trip time in microseconds (gauge; 0 = unknown).
    pub rtt_us: Counter,
    /// Bitrate on the wire in bit/s, retransmissions included (gauge).
    pub bitrate_bps: Counter,
    /// Data packets received (input) or sent (output).
    pub packets: Counter,
    /// Input: packets detected missing (each later recovered or lost).
    pub missing: Counter,
    /// Input: missing packets recovered by a retransmission.
    pub recovered: Counter,
    /// Input: packets lost for good (not recovered in time).
    pub lost: Counter,
    /// Output: packets retransmitted. Input: retransmissions requested.
    pub retransmitted: Counter,
    /// Input: average time in the recovery buffer, milliseconds (gauge).
    pub buffer_ms: Counter,
    /// Link quality of the last interval in hundredths of a percent (gauge; 10000 = 100 %).
    pub quality_centi: Counter,
}

/// Plain copy of [`TransportStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransportStatsSnapshot {
    pub protocol: &'static str,
    pub peers: u64,
    pub rtt_us: u64,
    pub bitrate_bps: u64,
    pub packets: u64,
    pub missing: u64,
    pub recovered: u64,
    pub lost: u64,
    pub retransmitted: u64,
    pub buffer_ms: u64,
    pub quality_centi: u64,
}

impl TransportStats {
    /// Copies the figures.
    pub fn snapshot(&self) -> TransportStatsSnapshot {
        TransportStatsSnapshot {
            protocol: self.protocol.get().copied().unwrap_or(""),
            peers: self.peers.get(),
            rtt_us: self.rtt_us.get(),
            bitrate_bps: self.bitrate_bps.get(),
            packets: self.packets.get(),
            missing: self.missing.get(),
            recovered: self.recovered.get(),
            lost: self.lost.get(),
            retransmitted: self.retransmitted.get(),
            buffer_ms: self.buffer_ms.get(),
            quality_centi: self.quality_centi.get(),
        }
    }

    /// Zeroes the gauges (the link is down).
    pub fn link_down(&self) {
        self.peers.set(0);
        self.rtt_us.set(0);
        self.bitrate_bps.set(0);
        self.buffer_ms.set(0);
    }
}

/// Where an output publishes its [`TransportStats`], for the outputs that have them (RIST).
#[derive(Debug, Default)]
pub struct TransportSlot(OnceLock<Arc<TransportStats>>);

impl TransportSlot {
    /// The figures, created on first use.
    pub fn get_or_init(&self) -> &Arc<TransportStats> {
        self.0.get_or_init(Arc::default)
    }

    /// The figures, if the output has any.
    #[must_use]
    pub fn get(&self) -> Option<&Arc<TransportStats>> {
        self.0.get()
    }
}

/// Counters of one bus (source or stream bus), shared by its sender side.
#[derive(Debug, Default)]
pub struct BusStats {
    /// Chunks published.
    pub sent_chunks: Counter,
    /// Chunks published while nobody was subscribed (dropped by the channel).
    pub unsubscribed_chunks: Counter,
    /// Chunks that receivers missed because they lagged, summed over all receivers.
    pub lagged_chunks: Counter,
    /// Number of `Lagged` events over all receivers.
    pub lag_events: Counter,
}

/// Plain copy of [`BusStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BusStatsSnapshot {
    pub sent_chunks: u64,
    pub unsubscribed_chunks: u64,
    pub lagged_chunks: u64,
    pub lag_events: u64,
}

impl BusStats {
    /// Copies the counters.
    pub fn snapshot(&self) -> BusStatsSnapshot {
        BusStatsSnapshot {
            sent_chunks: self.sent_chunks.get(),
            unsubscribed_chunks: self.unsubscribed_chunks.get(),
            lagged_chunks: self.lagged_chunks.get(),
            lag_events: self.lag_events.get(),
        }
    }
}

/// Counters of one shared source (registry entry). Survives restarts of the source task.
#[derive(Debug, Default)]
pub struct SourceStats {
    /// Chunks published on the source bus.
    pub chunks: Counter,
    /// Packets published on the source bus.
    pub packets: Counter,
    /// Bytes published on the source bus.
    pub bytes: Counter,
    /// Times the source task was started (first start included).
    pub starts: Counter,
    /// Times the source task ended with an error or a panic.
    pub failures: Counter,
    /// Current number of subscribers (gauge).
    pub subscribers: Counter,
    /// Where a packet capture attaches to what this source publishes.
    pub tap: crate::tap::TapPoint,
}

/// Plain copy of [`SourceStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceStatsSnapshot {
    pub chunks: u64,
    pub packets: u64,
    pub bytes: u64,
    pub starts: u64,
    pub failures: u64,
    pub subscribers: u64,
}

impl SourceStats {
    /// Records one published chunk of `packets` packets.
    #[inline]
    pub fn record_chunk(&self, packets: usize) {
        self.chunks.inc();
        self.packets.add(packets as u64);
        self.bytes
            .add((packets * gammity_ts::packet::TS_PACKET_SIZE) as u64);
    }

    /// Copies the counters.
    pub fn snapshot(&self) -> SourceStatsSnapshot {
        SourceStatsSnapshot {
            chunks: self.chunks.get(),
            packets: self.packets.get(),
            bytes: self.bytes.get(),
            starts: self.starts.get(),
            failures: self.failures.get(),
            subscribers: self.subscribers.get(),
        }
    }
}

/// Counters of one stream. Survives restarts of the stream task (owned by the supervisor slot).
#[derive(Debug, Default)]
pub struct StreamStats {
    /// Chunks received from the active input.
    pub input_chunks: Counter,
    /// Packets received from the active input.
    pub input_packets: Counter,
    /// Input chunks missed because the stream task lagged behind its source bus.
    pub input_lagged_chunks: Counter,
    /// Packets published on the stream bus.
    pub output_packets: Counter,
    /// Chunks published on the stream bus.
    pub output_chunks: Counter,
    /// Partial chunks published because `flush_ms` expired.
    pub timed_flushes: Counter,
    /// Times the stream task yielded because it used up its per-wake-up budget.
    pub budget_yields: Counter,
    /// Times the stage chain ran on its timer because no input arrived (PSI carousel).
    pub timer_ticks: Counter,
    /// Times the stream task was started (first start included).
    pub starts: Counter,
    /// Times the stream task was restarted after a panic or error.
    pub restarts: Counter,
    /// Times the stream task panicked.
    pub panics: Counter,
    /// Index of the active input slot (gauge).
    pub active_input: Counter,
    /// Packets that went through the playout buffer (aligned streams only; stays zero on
    /// every other stream).
    pub aligned_packets: Counter,
}

/// Plain copy of [`StreamStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamStatsSnapshot {
    pub input_chunks: u64,
    pub input_packets: u64,
    pub input_lagged_chunks: u64,
    pub output_packets: u64,
    pub output_chunks: u64,
    pub timed_flushes: u64,
    pub budget_yields: u64,
    pub timer_ticks: u64,
    pub starts: u64,
    pub restarts: u64,
    pub panics: u64,
    pub active_input: u64,
    pub aligned_packets: u64,
}

impl StreamStats {
    /// Copies the counters.
    pub fn snapshot(&self) -> StreamStatsSnapshot {
        StreamStatsSnapshot {
            input_chunks: self.input_chunks.get(),
            input_packets: self.input_packets.get(),
            input_lagged_chunks: self.input_lagged_chunks.get(),
            output_packets: self.output_packets.get(),
            output_chunks: self.output_chunks.get(),
            timed_flushes: self.timed_flushes.get(),
            budget_yields: self.budget_yields.get(),
            timer_ticks: self.timer_ticks.get(),
            starts: self.starts.get(),
            restarts: self.restarts.get(),
            panics: self.panics.get(),
            active_input: self.active_input.get(),
            aligned_packets: self.aligned_packets.get(),
        }
    }
}

/// Counters of one output. Survives restarts of the output task.
#[derive(Debug, Default)]
pub struct OutputStats {
    /// Chunks the output took from the stream bus.
    pub chunks: Counter,
    /// Bytes the output took from the stream bus.
    pub bytes: Counter,
    /// Chunks missed because the output lagged behind the stream bus.
    pub dropped_chunks: Counter,
    /// Number of `Lagged` events.
    pub lag_events: Counter,
    /// Times the output task was started (first start included).
    pub starts: Counter,
    /// Times the output task ended with an error or a panic.
    pub failures: Counter,
    /// Chunks dropped because the output's send gate was closed (a cluster fence).
    pub gated_chunks: Counter,
    /// Where a listening output (SRT listener) is bound; empty for every other output.
    pub listening: ListenAddrs,
    /// Where a packet capture attaches to what this output takes from the stream bus (or, for
    /// a UDP output, sends).
    pub tap: crate::tap::TapPoint,
    /// Link figures of a transport with retransmission (RIST); empty for other outputs.
    pub transport: TransportSlot,
    /// The paths of a bonded output (SRT bonding); empty for every other output.
    pub bond: crate::bond::BondReport,
}

/// Plain copy of [`OutputStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputStatsSnapshot {
    pub chunks: u64,
    pub bytes: u64,
    pub dropped_chunks: u64,
    pub lag_events: u64,
    pub starts: u64,
    pub failures: u64,
}

impl OutputStats {
    /// Copies the counters.
    pub fn snapshot(&self) -> OutputStatsSnapshot {
        OutputStatsSnapshot {
            chunks: self.chunks.get(),
            bytes: self.bytes.get(),
            dropped_chunks: self.dropped_chunks.get(),
            lag_events: self.lag_events.get(),
            starts: self.starts.get(),
            failures: self.failures.get(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_gauge_saturates() {
        let c = Counter::default();
        c.inc();
        c.add(4);
        assert_eq!(c.get(), 5);
        c.set(1);
        c.dec();
        c.dec();
        assert_eq!(c.get(), 0);
    }
}
