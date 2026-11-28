//! `DelayLine`: holds every packet of the stream for a fixed time (`shift_ms`), in order, so a
//! slow CAM answers before the packets that need its control word are descrambled.

use std::collections::VecDeque;
use std::time::Duration;

use gammity_core::TsBatch;
use gammity_csa::Packet;
use tokio::time::Instant;

/// A FIFO of packets with their arrival time. Costs `shift x bitrate` memory; the buffer grows
/// to that size once and is reused.
#[derive(Debug, Default)]
pub(crate) struct DelayLine {
    queue: VecDeque<(Instant, Packet)>,
}

impl DelayLine {
    /// Moves the window of `batch` into the line (stamped `now`) and puts back, in order,
    /// every packet that arrived at least `shift` ago.
    pub(crate) fn pass(&mut self, batch: &mut TsBatch, now: Instant, shift: Duration) {
        for p in batch.iter() {
            self.queue.push_back((now, *p));
        }
        batch.retain(|_| false);
        while let Some((at, p)) = self.queue.front() {
            if *at + shift > now {
                break;
            }
            if let Err(e) = batch.extend_from_packets(p) {
                tracing::debug!(error = %e, "dropping a delayed packet");
            }
            self.queue.pop_front();
        }
    }

    /// When the oldest packet is due.
    pub(crate) fn next_due(&self, shift: Duration) -> Option<Instant> {
        self.queue.front().map(|(at, _)| *at + shift)
    }

    /// Drops everything held (input switch).
    pub(crate) fn clear(&mut self) {
        self.queue.clear();
    }

    /// Packets held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(n: u8) -> Packet {
        let mut p = [0u8; 188];
        p[0] = 0x47;
        p[3] = 0x10;
        p[4] = n;
        p
    }

    #[test]
    fn holds_for_the_shift_and_keeps_order() {
        let t0 = Instant::now();
        let shift = Duration::from_millis(500);
        let mut line = DelayLine::default();
        let mut batch = TsBatch::new();
        batch.extend_from_packets(&pkt(1)).unwrap();
        batch.extend_from_packets(&pkt(2)).unwrap();
        line.pass(&mut batch, t0, shift);
        assert!(batch.is_empty());
        batch.extend_from_packets(&pkt(3)).unwrap();
        line.pass(&mut batch, t0 + Duration::from_millis(100), shift);
        assert!(batch.is_empty());
        assert_eq!(line.next_due(shift), Some(t0 + shift));
        line.pass(&mut batch, t0 + shift, shift);
        let out: Vec<u8> = batch.iter().map(|p| p[4]).collect();
        assert_eq!(out, vec![1, 2]);
        assert_eq!(line.len(), 1);
        batch.commit();
        line.pass(&mut batch, t0 + Duration::from_millis(600), shift);
        let out: Vec<u8> = batch.iter().map(|p| p[4]).collect();
        assert_eq!(out, vec![3]);
    }
}
