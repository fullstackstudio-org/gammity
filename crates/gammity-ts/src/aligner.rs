//! Turns an arbitrary byte stream into whole, sync-aligned 188-byte TS packets.
//!
//! [`TsAligner`] locks onto the stream once it sees the sync byte at three consecutive packet
//! boundaries. While locked, every 188th byte must be a sync byte; the first violation counts
//! as a sync loss and the aligner searches for a new lock. Bytes that do not belong to an
//! aligned packet are dropped and counted.
//!
//! Output is delivered through a callback as [`Aligned`] runs. When the input is already
//! aligned (the common case for UDP/RTP), runs borrow directly from the input slice and carry
//! their offset, so a caller holding the input in a `Bytes` can slice it without copying.
//! Only packets that straddle two `push` calls, or that follow a resync, are copied.

use std::mem;

use crate::packet::{SYNC_BYTE, TS_PACKET_SIZE};

/// Bytes needed after a candidate position to check three sync bytes (`p`, `p+188`, `p+376`).
const LOCK_WINDOW: usize = 2 * TS_PACKET_SIZE + 1;

/// A run of whole TS packets produced by [`TsAligner::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aligned<'a> {
    /// Packets borrowed from the input slice passed to `push`, starting at `offset`.
    Input {
        /// Byte offset of `packets` within the input slice.
        offset: usize,
        /// One or more whole packets (`len % 188 == 0`).
        packets: &'a [u8],
    },
    /// Packets reassembled from bytes carried over between calls (copied).
    Carried(&'a [u8]),
}

impl<'a> Aligned<'a> {
    /// The packet bytes of this run (`len % 188 == 0`, starts with a sync byte).
    #[must_use]
    pub fn packets(&self) -> &'a [u8] {
        match *self {
            Self::Input { packets, .. } => packets,
            Self::Carried(packets) => packets,
        }
    }
}

/// Stateful TS packet aligner. See the [module documentation](self).
#[derive(Debug, Default)]
pub struct TsAligner {
    /// While locked: a partial packet (starts with a sync byte, `< 188` bytes).
    /// While searching: unverified candidate bytes (at most `LOCK_WINDOW - 1` between calls).
    carry: Vec<u8>,
    locked: bool,
    sync_losses: u64,
    dropped_bytes: u64,
}

/// Length of the longest prefix of `buf` made of whole packets that all start with a sync byte.
fn aligned_prefix(buf: &[u8]) -> usize {
    buf.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .take_while(|p| p[0] == SYNC_BYTE)
        .count()
        * TS_PACKET_SIZE
}

/// First position with sync bytes at three consecutive packet boundaries.
fn find_lock(buf: &[u8]) -> Option<usize> {
    let last = buf.len().checked_sub(LOCK_WINDOW)?;
    (0..=last).find(|&p| {
        buf.get(p) == Some(&SYNC_BYTE)
            && buf.get(p + TS_PACKET_SIZE) == Some(&SYNC_BYTE)
            && buf.get(p + 2 * TS_PACKET_SIZE) == Some(&SYNC_BYTE)
    })
}

impl TsAligner {
    /// Creates an aligner that is not yet locked.
    #[must_use]
    pub fn new() -> Self {
        Self {
            carry: Vec::with_capacity(4 * TS_PACKET_SIZE),
            ..Self::default()
        }
    }

    /// Whether the aligner is currently locked onto the packet grid.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Number of times an established lock was lost.
    #[must_use]
    pub fn sync_losses(&self) -> u64 {
        self.sync_losses
    }

    /// Number of input bytes discarded because they were not part of an aligned packet.
    #[must_use]
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    /// Number of bytes currently held back for the next call.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.carry.len()
    }

    /// Forgets the lock and any carried bytes (counters are kept).
    pub fn reset(&mut self) {
        self.carry.clear();
        self.locked = false;
    }

    fn lose_sync(&mut self) {
        self.locked = false;
        self.sync_losses += 1;
    }

    /// Feeds `data` and calls `emit` for every run of aligned packets, in stream order.
    pub fn push<F: FnMut(Aligned<'_>)>(&mut self, data: &[u8], mut emit: F) {
        let mut pos = 0usize;

        // Complete a packet that straddled the previous call.
        if self.locked && !self.carry.is_empty() {
            let need = TS_PACKET_SIZE.saturating_sub(self.carry.len());
            let Some(head) = data.get(..need) else {
                self.carry.extend_from_slice(data);
                return;
            };
            self.carry.extend_from_slice(head);
            pos = need;
            emit(Aligned::Carried(&self.carry));
            self.carry.clear();
        }

        loop {
            if self.locked {
                let rest = data.get(pos..).unwrap_or_default();
                let good = aligned_prefix(rest);
                if let Some(run) = rest.get(..good).filter(|r| !r.is_empty()) {
                    emit(Aligned::Input {
                        offset: pos,
                        packets: run,
                    });
                }
                pos += good;
                let tail = rest.get(good..).unwrap_or_default();
                if tail.len() < TS_PACKET_SIZE && tail.first().is_none_or(|&b| b == SYNC_BYTE) {
                    // Partial packet (or nothing): keep it for the next call.
                    self.carry.extend_from_slice(tail);
                    return;
                }
                // The byte at `pos` should have been a sync byte.
                self.lose_sync();
                continue;
            }

            // Searching: collect candidate bytes and look for a lock.
            self.carry
                .extend_from_slice(data.get(pos..).unwrap_or_default());
            pos = data.len();
            let Some(lock) = find_lock(&self.carry) else {
                // Keep only the bytes that could still start a lock.
                let keep_from = self.carry.len().saturating_sub(LOCK_WINDOW - 1);
                self.dropped_bytes += keep_from as u64;
                self.carry.drain(..keep_from);
                return;
            };
            self.dropped_bytes += lock as u64;
            self.locked = true;

            let mut buf = mem::take(&mut self.carry);
            let rest = buf.get(lock..).unwrap_or_default();
            let good = aligned_prefix(rest);
            if let Some(run) = rest.get(..good).filter(|r| !r.is_empty()) {
                emit(Aligned::Carried(run));
            }
            let tail_start = lock + good;
            let tail_len = buf.len() - tail_start;
            let tail_ok =
                tail_len < TS_PACKET_SIZE && buf.get(tail_start).is_none_or(|&b| b == SYNC_BYTE);
            if !tail_ok {
                self.lose_sync();
            }
            // Either way the tail becomes the new carry: a partial packet when locked, or
            // candidate bytes for the next search.
            buf.drain(..tail_start);
            self.carry = buf;
            if tail_ok {
                return;
            }
        }
    }

    /// Convenience wrapper around [`push`](Self::push) that appends all aligned packets to `out`.
    pub fn push_into(&mut self, data: &[u8], out: &mut Vec<u8>) {
        self.push(data, |run| out.extend_from_slice(run.packets()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets(n: usize, start_cc: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(n * TS_PACKET_SIZE);
        for i in 0..n {
            let mut p = [0u8; TS_PACKET_SIZE];
            p[0] = SYNC_BYTE;
            p[1] = 0x01;
            p[2] = 0x00;
            p[3] = 0x10 | ((start_cc as usize + i) as u8 & 0xF);
            // Payload without sync bytes so it cannot fake a lock.
            for (j, b) in p[4..].iter_mut().enumerate() {
                *b = ((i + j) % 0x40) as u8;
            }
            v.extend_from_slice(&p);
        }
        v
    }

    fn collect(aligner: &mut TsAligner, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        aligner.push_into(data, &mut out);
        out
    }

    #[test]
    fn locks_after_three_packets() {
        let data = packets(10, 0);
        let mut a = TsAligner::new();
        // Two packets plus one byte: not enough to verify three sync bytes.
        assert!(collect(&mut a, &data[..2 * 188]).is_empty());
        assert!(!a.is_locked());
        let out = collect(&mut a, &data[2 * 188..]);
        assert!(a.is_locked());
        assert_eq!(out, data);
        assert_eq!(a.dropped_bytes(), 0);
        assert_eq!(a.sync_losses(), 0);
    }

    #[test]
    fn aligned_input_is_borrowed() {
        let data = packets(20, 0);
        let mut a = TsAligner::new();
        collect(&mut a, &data[..3 * 188]); // acquire lock
        let chunk = &data[3 * 188..10 * 188];
        let mut runs = Vec::new();
        a.push(chunk, |run| match run {
            Aligned::Input { offset, packets } => runs.push((offset, packets.len())),
            Aligned::Carried(_) => panic!("unexpected copy"),
        });
        assert_eq!(runs, vec![(0, 7 * 188)]);
    }

    #[test]
    fn carries_partial_packets_across_calls() {
        let data = packets(30, 0);
        let mut a = TsAligner::new();
        let mut out = Vec::new();
        for piece in data.chunks(100) {
            a.push_into(piece, &mut out);
        }
        assert_eq!(out, data);
        assert_eq!(a.pending(), 0);
    }

    #[test]
    fn byte_by_byte() {
        let data = packets(8, 3);
        let mut a = TsAligner::new();
        let mut out = Vec::new();
        for b in &data {
            a.push_into(std::slice::from_ref(b), &mut out);
        }
        assert_eq!(out, data);
    }

    #[test]
    fn skips_leading_garbage() {
        let mut data = vec![0x47, 0x00, 0x12, 0x47, 0x99];
        let good = packets(5, 0);
        data.extend_from_slice(&good);
        let mut a = TsAligner::new();
        assert_eq!(collect(&mut a, &data), good);
        assert_eq!(a.dropped_bytes(), 5);
        assert_eq!(a.sync_losses(), 0);
    }

    #[test]
    fn recovers_after_injected_garbage() {
        let first = packets(6, 0);
        let second = packets(6, 6);
        let mut data = first.clone();
        data.extend_from_slice(&[0xAB; 77]);
        data.extend_from_slice(&second);

        for split in [1usize, 50, 188, 500, data.len()] {
            let mut a = TsAligner::new();
            let mut out = Vec::new();
            for piece in data.chunks(split) {
                a.push_into(piece, &mut out);
            }
            let mut expected = first.clone();
            expected.extend_from_slice(&second);
            assert_eq!(out, expected, "split {split}");
            assert_eq!(a.sync_losses(), 1, "split {split}");
            assert_eq!(a.dropped_bytes(), 77, "split {split}");
            assert!(a.is_locked());
        }
    }

    #[test]
    fn pure_garbage_keeps_bounded_state() {
        let mut a = TsAligner::new();
        // Values 0..0x47 never contain the sync byte.
        let junk: Vec<u8> = (0..10_000u32).map(|i| (i % 0x47) as u8).collect();
        assert!(collect(&mut a, &junk).is_empty());
        assert!(a.pending() < LOCK_WINDOW);
        assert_eq!(a.dropped_bytes() + a.pending() as u64, junk.len() as u64);
    }

    #[test]
    fn reset_drops_lock() {
        let data = packets(4, 0);
        let mut a = TsAligner::new();
        collect(&mut a, &data[..400]);
        assert!(a.is_locked());
        a.reset();
        assert!(!a.is_locked());
        assert_eq!(a.pending(), 0);
    }
}
