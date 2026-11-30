//! T2-MI decapsulation inside a source (AD-39).
//!
//! A source with a `t2mi` setting (a DVB adapter or a udp, http, srt or file input) wraps the
//! publish step of its aligned outer TS in a [`T2miStage`]: the outer packets go in, the inner
//! transport stream of the selected PLP comes out, chunked like any other source (at most
//! [`CHUNK_PACKETS`] packets per chunk). Sources without `t2mi` have no stage and are not
//! touched at all.
//!
//! The decapsulator itself is [`gammity_ts::T2miDecap`]; this module adds the chunking and the
//! status hand-over: the decapsulator lives in a [`T2miSlot`] that the API reads as a
//! [`T2miReport`] (counters and PLPs seen).
//!
//! Untested on real feeds and hardware: see the notes in `gammity_ts::t2mi`.

use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use gammity_ts::T2miDecap;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::t2mi::{PlpSeen, T2miStats};

/// Largest chunk the stage hands out, in packets (one datagram, one SRT message).
pub const CHUNK_PACKETS: usize = 7;

/// The state of a T2-MI decapsulator as the API shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct T2miReport {
    /// The outer PID that carries the T2-MI packets.
    pub pid: u16,
    /// The selected PLP.
    pub plp: u8,
    /// The counters of the decapsulator (since the source started).
    pub stats: T2miStats,
    /// The PLPs seen in baseband frames, sorted by id.
    pub plps: Vec<PlpSeen>,
}

/// The decapsulator of a source, shared with the status readers.
///
/// The stage works on the decapsulator inside the slot (one uncontended lock per pushed
/// chunk), so a reader always sees the current counters, also of a stream that just stopped.
#[derive(Debug, Default)]
pub struct T2miSlot(Mutex<Option<T2miDecap>>);

impl T2miSlot {
    /// An empty slot.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The state of the decapsulator; `None` while no source ran yet.
    #[must_use]
    pub fn get(&self) -> Option<T2miReport> {
        self.lock().as_ref().map(|d| T2miReport {
            pid: d.pid(),
            plp: d.plp(),
            stats: d.stats(),
            plps: d.plps_seen(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<T2miDecap>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One decapsulating stage: aligned outer TS in, inner TS out.
#[derive(Debug)]
pub struct T2miStage {
    slot: Arc<T2miSlot>,
    /// Inner packets of the last push.
    out: Vec<u8>,
}

impl T2miStage {
    /// A stage that extracts PLP `plp` from the T2-MI on `pid`, with its state in `slot`.
    ///
    /// A slot that already holds a decapsulator for the same PID and PLP (the source was
    /// restarted) keeps its counters; the stream state starts afresh.
    #[must_use]
    pub fn new(pid: u16, plp: u8, slot: Arc<T2miSlot>) -> Self {
        {
            let mut guard = slot.lock();
            match guard.as_mut() {
                Some(d) if d.pid() == pid & 0x1FFF && d.plp() == plp => d.reset(),
                _ => *guard = Some(T2miDecap::new(pid, plp)),
            }
        }
        Self {
            slot,
            out: Vec::new(),
        }
    }

    /// Decapsulates `outer` (whole, aligned packets) and returns the inner packets, valid until
    /// the next call. Empty when the outer packets did not complete an inner packet.
    pub fn decap(&mut self, outer: &[u8]) -> &[u8] {
        self.out.clear();
        if let Some(d) = self.slot.lock().as_mut() {
            d.push(outer, &mut self.out);
        }
        &self.out
    }

    /// Decapsulates `outer` and hands the inner TS to `emit` as chunks of at most
    /// [`CHUNK_PACKETS`] packets: zero-copy slices of one buffer per call.
    pub fn push_chunks(&mut self, outer: &[u8], mut emit: impl FnMut(Bytes)) {
        if self.decap(outer).is_empty() {
            return;
        }
        let inner = Bytes::copy_from_slice(&self.out);
        let step = CHUNK_PACKETS * TS_PACKET_SIZE;
        let mut offset = 0;
        while offset < inner.len() {
            let end = (offset + step).min(inner.len());
            emit(inner.slice(offset..end));
            offset = end;
        }
    }

    /// Forgets the stream state (reassembly, continuity) but keeps the counters: for a retune
    /// or a new pass over a file.
    pub fn reset(&mut self) {
        if let Some(d) = self.slot.lock().as_mut() {
            d.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::t2mi::testing::{OuterOptions, PlpConfig, PlpInput, encapsulate, inner_stream};

    fn outer(inner: &[u8]) -> Vec<u8> {
        let plp = PlpInput {
            config: PlpConfig::new(2),
            inner: inner.to_vec(),
        };
        encapsulate(&[plp], &OuterOptions::new(0x1000))
    }

    #[test]
    fn chunks_hold_at_most_seven_packets_and_rebuild_the_inner_stream() {
        let inner = inner_stream(600, 7);
        let outer = outer(&inner);
        let slot = T2miSlot::new();
        let mut stage = T2miStage::new(0x1000, 2, Arc::clone(&slot));
        let mut got = Vec::new();
        let mut chunks = 0;
        for piece in outer.chunks(7 * TS_PACKET_SIZE) {
            stage.push_chunks(
                &piece[..piece.len() / TS_PACKET_SIZE * TS_PACKET_SIZE],
                |b| {
                    assert!(b.len() <= CHUNK_PACKETS * TS_PACKET_SIZE);
                    assert_eq!(b.len() % TS_PACKET_SIZE, 0);
                    got.extend_from_slice(&b);
                    chunks += 1;
                },
            );
        }
        assert!(chunks > 1);
        assert!(!got.is_empty());
        assert_eq!(got, inner[..got.len()]);
    }

    #[test]
    fn the_slot_follows_the_stage_and_survives_it() {
        let inner = inner_stream(300, 1);
        let outer = outer(&inner);
        let slot = T2miSlot::new();
        {
            let mut stage = T2miStage::new(0x1000, 2, Arc::clone(&slot));
            let first = slot.get().unwrap();
            assert_eq!((first.pid, first.plp), (0x1000, 2));
            assert_eq!(first.stats.ts_packets, 0);
            assert_eq!(first.stats.inner_packets, 0);
            stage.push_chunks(&outer, |_| {});
        }
        let report = slot.get().unwrap();
        assert!(report.stats.inner_packets > 0);
        assert_eq!(report.stats.crc_errors, 0);
        assert_eq!(report.plps.len(), 1);
        assert_eq!(report.plps[0].plp, 2);
    }

    #[test]
    fn other_pids_and_plps_produce_nothing() {
        let outer = outer(&inner_stream(100, 3));
        let slot = T2miSlot::new();
        let mut stage = T2miStage::new(0x1000, 9, Arc::clone(&slot));
        let mut n = 0;
        stage.push_chunks(&outer, |_| n += 1);
        assert_eq!(n, 0);
        assert!(slot.get().unwrap().stats.bb_frames > 0);
    }
}

#[cfg(test)]
mod restart_tests {
    use super::*;
    use gammity_ts::t2mi::testing::{OuterOptions, PlpConfig, PlpInput, encapsulate, inner_stream};

    #[test]
    fn a_restarted_source_keeps_the_counters_of_the_same_setting() {
        let plp = PlpInput {
            config: PlpConfig::new(0),
            inner: inner_stream(200, 5),
        };
        let outer = encapsulate(&[plp], &OuterOptions::new(0x1000));
        let slot = T2miSlot::new();
        T2miStage::new(0x1000, 0, Arc::clone(&slot)).push_chunks(&outer, |_| {});
        let before = slot.get().unwrap().stats.inner_packets;
        assert!(before > 0);

        let mut again = T2miStage::new(0x1000, 0, Arc::clone(&slot));
        assert_eq!(slot.get().unwrap().stats.inner_packets, before);
        again.push_chunks(&outer, |_| {});
        assert!(slot.get().unwrap().stats.inner_packets > before);

        // Another setting is another decapsulator.
        let _other = T2miStage::new(0x1000, 1, Arc::clone(&slot));
        assert_eq!(slot.get().unwrap().stats.inner_packets, 0);
    }
}
