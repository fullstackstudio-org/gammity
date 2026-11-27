//! [`TsChunk`]: the unit of transport on the source and stream buses.

use std::time::Instant;

use bytes::Bytes;
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};

/// Errors when building a [`TsChunk`] from raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChunkError {
    /// The length is not a multiple of 188 bytes.
    #[error("chunk length {0} is not a multiple of 188")]
    Misaligned(usize),
    /// A packet does not start with the sync byte 0x47.
    #[error("packet {0} in chunk does not start with a sync byte")]
    NoSync(usize),
}

/// A reference-counted run of whole 188-byte TS packets.
///
/// Cloning is cheap (a refcount bump), which is how one chunk fans out to many subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsChunk {
    data: Bytes,
    recv: Instant,
}

impl TsChunk {
    /// Builds a chunk, checking that `data` consists of whole packets that all start with a sync byte.
    pub fn new(data: Bytes, recv: Instant) -> Result<Self, ChunkError> {
        if !data.len().is_multiple_of(TS_PACKET_SIZE) {
            return Err(ChunkError::Misaligned(data.len()));
        }
        if let Some(i) = data
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .position(|p| p[0] != SYNC_BYTE)
        {
            return Err(ChunkError::NoSync(i));
        }
        Ok(Self { data, recv })
    }

    /// Builds a chunk without checking alignment.
    ///
    /// Only for producers that guarantee whole, sync-aligned packets themselves (for example
    /// the output of `TsAligner` or a [`crate::TsBatch`]). A misaligned chunk does not cause
    /// memory unsafety, but consumers will misinterpret it.
    pub fn new_unchecked(data: Bytes, recv: Instant) -> Self {
        debug_assert!(data.len().is_multiple_of(TS_PACKET_SIZE));
        Self { data, recv }
    }

    /// The raw bytes (a whole number of packets).
    pub fn data(&self) -> &Bytes {
        &self.data
    }

    /// Consumes the chunk and returns its bytes.
    pub fn into_data(self) -> Bytes {
        self.data
    }

    /// Monotonic arrival time of the first packet.
    pub fn recv(&self) -> Instant {
        self.recv
    }

    /// Number of 188-byte packets in the chunk.
    pub fn packet_count(&self) -> usize {
        self.data.len() / TS_PACKET_SIZE
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// True when the chunk holds no packets.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Iterates over the packets as 188-byte slices.
    pub fn packets(&self) -> impl ExactSizeIterator<Item = &[u8; TS_PACKET_SIZE]> + '_ {
        self.data.as_chunks::<TS_PACKET_SIZE>().0.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet() -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p
    }

    #[test]
    fn accepts_whole_packets() {
        let mut v = Vec::new();
        v.extend_from_slice(&packet());
        v.extend_from_slice(&packet());
        let c = TsChunk::new(Bytes::from(v), Instant::now()).expect("valid");
        assert_eq!(c.packet_count(), 2);
        assert_eq!(c.packets().len(), 2);
    }

    #[test]
    fn rejects_misaligned_and_missing_sync() {
        let now = Instant::now();
        assert_eq!(
            TsChunk::new(Bytes::from(vec![0x47; 100]), now),
            Err(ChunkError::Misaligned(100))
        );
        let mut v = packet().to_vec();
        let mut bad = packet();
        bad[0] = 0;
        v.extend_from_slice(&bad);
        assert_eq!(
            TsChunk::new(Bytes::from(v), now),
            Err(ChunkError::NoSync(1))
        );
    }
}
