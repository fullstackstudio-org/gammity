//! [`TsBatch`]: the stream task's own, mutable packet buffer.
//!
//! The batch is a `BytesMut` slab with two regions:
//!
//! ```text
//! [ committed: processed, waiting to be flushed | window: new packets the stages work on ]
//! ```
//!
//! Stages only see the window: they iterate, rewrite packets in place, drop packets (with
//! compaction) and insert packets (PSI carousel). After the stage chain ran, the stream task
//! calls [`TsBatch::commit`] and splits full chunks off the front with [`TsBatch::take_chunk`]
//! (`split_to().freeze()`, no copy). Memory comes from slabs of [`SLAB_SIZE`] bytes, so the
//! hot path allocates once per slab, not per packet.

use bytes::{Bytes, BytesMut};
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};

/// Default slab size: one allocation covers about 348 packets.
pub const SLAB_SIZE: usize = 64 * 1024;

/// Errors when adding packets to a [`TsBatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BatchError {
    /// The data is not a whole number of 188-byte packets.
    #[error("data length {0} is not a multiple of 188")]
    Misaligned(usize),
    /// A packet does not start with the sync byte.
    #[error("packet {0} does not start with a sync byte")]
    NoSync(usize),
    /// The insert position is past the end of the window.
    #[error("insert position {index} is past the window length {len}")]
    OutOfRange { index: usize, len: usize },
}

/// Mutable buffer of whole TS packets with slab allocation. See the module docs.
#[derive(Debug)]
pub struct TsBatch {
    buf: BytesMut,
    /// Number of packets at the front that are processed and wait for flushing.
    committed: usize,
    slab_size: usize,
}

impl Default for TsBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl TsBatch {
    /// Creates an empty batch with the default slab size. Allocates lazily.
    pub fn new() -> Self {
        Self::with_slab_size(SLAB_SIZE)
    }

    /// Creates an empty batch that allocates `slab_size` bytes at a time (at least one packet).
    pub fn with_slab_size(slab_size: usize) -> Self {
        Self {
            buf: BytesMut::new(),
            committed: 0,
            slab_size: slab_size.max(TS_PACKET_SIZE),
        }
    }

    /// Number of packets in the window (not yet committed).
    pub fn len(&self) -> usize {
        self.buf.len() / TS_PACKET_SIZE - self.committed
    }

    /// True when the window is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of committed packets waiting to be flushed.
    pub fn committed_len(&self) -> usize {
        self.committed
    }

    /// Byte offset where the window starts.
    fn window_start(&self) -> usize {
        self.committed * TS_PACKET_SIZE
    }

    /// Makes sure `additional` more bytes fit, allocating at least a whole slab when needed.
    fn reserve(&mut self, additional: usize) {
        if self.buf.capacity() - self.buf.len() < additional {
            self.buf.reserve(additional.max(self.slab_size));
        }
    }

    fn validate(data: &[u8]) -> Result<(), BatchError> {
        if !data.len().is_multiple_of(TS_PACKET_SIZE) {
            return Err(BatchError::Misaligned(data.len()));
        }
        match data
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .position(|p| p[0] != SYNC_BYTE)
        {
            Some(i) => Err(BatchError::NoSync(i)),
            None => Ok(()),
        }
    }

    /// Appends one or more whole packets to the end of the window (this is the one copy per
    /// packet on the datapath).
    pub fn extend_from_packets(&mut self, data: &[u8]) -> Result<(), BatchError> {
        Self::validate(data)?;
        self.reserve(data.len());
        self.buf.extend_from_slice(data);
        Ok(())
    }

    /// Inserts whole packets before window position `index` (`index == len()` appends).
    pub fn insert_packets(&mut self, index: usize, data: &[u8]) -> Result<(), BatchError> {
        let len = self.len();
        if index > len {
            return Err(BatchError::OutOfRange { index, len });
        }
        Self::validate(data)?;
        if data.is_empty() {
            return Ok(());
        }
        self.reserve(data.len());
        let at = self.window_start() + index * TS_PACKET_SIZE;
        let old_len = self.buf.len();
        self.buf.resize(old_len + data.len(), 0);
        self.buf.copy_within(at..old_len, at + data.len());
        self.buf[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Window packet `index`, if present.
    pub fn packet(&self, index: usize) -> Option<&[u8]> {
        let start = self.window_start() + index.checked_mul(TS_PACKET_SIZE)?;
        self.buf.get(start..start.checked_add(TS_PACKET_SIZE)?)
    }

    /// Mutable window packet `index`, if present. Rewrite in place (PID, CC, ...).
    pub fn packet_mut(&mut self, index: usize) -> Option<&mut [u8]> {
        let start = self.window_start() + index.checked_mul(TS_PACKET_SIZE)?;
        self.buf.get_mut(start..start.checked_add(TS_PACKET_SIZE)?)
    }

    /// Iterates over the window packets.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u8; TS_PACKET_SIZE]> + '_ {
        let start = self.window_start();
        self.buf[start..].as_chunks::<TS_PACKET_SIZE>().0.iter()
    }

    /// Iterates mutably over the window packets.
    pub fn iter_mut(&mut self) -> impl ExactSizeIterator<Item = &mut [u8; TS_PACKET_SIZE]> + '_ {
        let start = self.window_start();
        self.buf[start..]
            .as_chunks_mut::<TS_PACKET_SIZE>()
            .0
            .iter_mut()
    }

    /// The window packets as one mutable slice of whole packets (for batch processing such as
    /// descrambling in place).
    pub fn packets_mut(&mut self) -> &mut [[u8; TS_PACKET_SIZE]] {
        let start = self.window_start();
        self.buf[start..].as_chunks_mut::<TS_PACKET_SIZE>().0
    }

    /// Keeps only the window packets for which `keep` returns true, compacting in place and
    /// preserving order. `keep` may also rewrite the packet. Returns the number dropped.
    pub fn retain(&mut self, mut keep: impl FnMut(&mut [u8]) -> bool) -> usize {
        let start = self.window_start();
        let end = self.buf.len();
        let mut write = start;
        let mut read = start;
        while read < end {
            let kept = keep(&mut self.buf[read..read + TS_PACKET_SIZE]);
            if kept {
                if write != read {
                    self.buf.copy_within(read..read + TS_PACKET_SIZE, write);
                }
                write += TS_PACKET_SIZE;
            }
            read += TS_PACKET_SIZE;
        }
        self.buf.truncate(write);
        (end - write) / TS_PACKET_SIZE
    }

    /// Drops window packet `index` (compacting). Returns false when it does not exist.
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.len() {
            return false;
        }
        let mut i = 0usize;
        self.retain(|_| {
            let keep = i != index;
            i += 1;
            keep
        });
        true
    }

    /// Marks every window packet as processed; the window becomes empty.
    pub fn commit(&mut self) {
        self.committed = self.buf.len() / TS_PACKET_SIZE;
    }

    /// Splits up to `max_packets` committed packets off the front as an immutable `Bytes`
    /// (no copy). Returns `None` when nothing is committed.
    pub fn take_chunk(&mut self, max_packets: usize) -> Option<Bytes> {
        let n = self.committed.min(max_packets);
        if n == 0 {
            return None;
        }
        self.committed -= n;
        Some(self.buf.split_to(n * TS_PACKET_SIZE).freeze())
    }

    /// Drops all packets, committed and uncommitted.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.committed = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(tag: u8) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0u8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = tag;
        p
    }

    fn tags(b: &TsBatch) -> Vec<u8> {
        b.iter().map(|p| p[1]).collect()
    }

    fn many(tags: &[u8]) -> Vec<u8> {
        tags.iter().flat_map(|t| pkt(*t)).collect()
    }

    #[test]
    fn extend_iterate_and_validate() {
        let mut b = TsBatch::new();
        b.extend_from_packets(&many(&[1, 2, 3])).expect("aligned");
        assert_eq!(tags(&b), vec![1, 2, 3]);
        assert_eq!(
            b.extend_from_packets(&[0x47; 10]),
            Err(BatchError::Misaligned(10))
        );
        let mut bad = pkt(9);
        bad[0] = 0;
        assert_eq!(b.extend_from_packets(&bad), Err(BatchError::NoSync(0)));
        assert_eq!(b.len(), 3);
    }

    #[test]
    fn retain_compacts_in_order() {
        let mut b = TsBatch::new();
        b.extend_from_packets(&many(&[1, 2, 3, 4, 5, 6]))
            .expect("aligned");
        let dropped = b.retain(|p| p[1] % 2 == 0);
        assert_eq!(dropped, 3);
        assert_eq!(tags(&b), vec![2, 4, 6]);
        assert!(b.remove(1));
        assert!(!b.remove(5));
        assert_eq!(tags(&b), vec![2, 6]);
    }

    #[test]
    fn insert_packets_anywhere() {
        let mut b = TsBatch::new();
        b.extend_from_packets(&many(&[1, 4])).expect("aligned");
        b.insert_packets(1, &many(&[2, 3])).expect("in range");
        b.insert_packets(0, &many(&[0])).expect("front");
        b.insert_packets(5, &many(&[5])).expect("append");
        assert_eq!(tags(&b), vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(
            b.insert_packets(9, &many(&[9])),
            Err(BatchError::OutOfRange { index: 9, len: 6 })
        );
    }

    #[test]
    fn in_place_mutation() {
        let mut b = TsBatch::new();
        b.extend_from_packets(&many(&[1, 2])).expect("aligned");
        for p in b.iter_mut() {
            p[1] += 10;
        }
        if let Some(p) = b.packet_mut(0) {
            p[2] = 0xAA;
        }
        assert_eq!(tags(&b), vec![11, 12]);
        assert_eq!(b.packet(0).map(|p| p[2]), Some(0xAA));
        assert!(b.packet(2).is_none());
    }

    #[test]
    fn commit_hides_packets_from_stages_and_take_chunk_splits() {
        let mut b = TsBatch::new();
        b.extend_from_packets(&many(&[1, 2, 3])).expect("aligned");
        b.commit();
        assert!(b.is_empty());
        assert_eq!(b.committed_len(), 3);
        b.extend_from_packets(&many(&[4, 5])).expect("aligned");
        // Stages only see the new window.
        assert_eq!(tags(&b), vec![4, 5]);
        b.retain(|p| p[1] != 4);
        b.insert_packets(0, &many(&[7])).expect("front of window");
        assert_eq!(tags(&b), vec![7, 5]);
        b.commit();
        let first = b.take_chunk(2).expect("committed");
        assert_eq!(first.len(), 2 * TS_PACKET_SIZE);
        assert_eq!((first[1], first[TS_PACKET_SIZE + 1]), (1, 2));
        let rest = b.take_chunk(7).expect("committed");
        let rest_tags: Vec<u8> = rest
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .map(|p| p[1])
            .collect();
        assert_eq!(rest_tags, vec![3, 7, 5]);
        assert!(b.take_chunk(7).is_none());
    }

    #[test]
    fn slab_allocation_reuses_capacity() {
        let mut b = TsBatch::with_slab_size(10 * TS_PACKET_SIZE);
        b.extend_from_packets(&many(&[1])).expect("aligned");
        let cap = b.buf.capacity();
        assert!(cap >= 10 * TS_PACKET_SIZE);
        let ptr = b.buf.as_ptr();
        // Further packets fit in the same slab: no reallocation.
        for t in 2..=9 {
            b.extend_from_packets(&pkt(t)).expect("aligned");
        }
        assert_eq!(b.buf.as_ptr(), ptr);
    }
}
