//! Marks the start of a new worker's output in a rendition (AD-36): the first packet that
//! carries a PCR gets the `discontinuity_indicator`.
//!
//! The rendition bus lives across worker restarts, so without a mark the outputs of a
//! rendition would not know that a new ffmpeg process (with new continuity counters, and
//! possibly a timeline that starts over) took over. With the flag the cutter of every
//! segmented output closes its segment in progress and starts the next one as a
//! discontinuity, at the same media point in every rendition of the ladder, and the shared
//! segment numbering opens a new epoch there.

use bytes::{Bytes, BytesMut};
use gammity_ts::TsPacket;
use gammity_ts::packet::TS_PACKET_SIZE;

/// Sets the `discontinuity_indicator` on the first PCR packet of one worker's output.
#[derive(Debug, Default)]
pub(crate) struct RestartMark {
    done: bool,
}

impl RestartMark {
    /// `data` (whole TS packets) with the first PCR packet flagged, once per mark; the
    /// chunk is copied only when it holds that packet.
    pub(crate) fn mark(&mut self, data: Bytes) -> Bytes {
        if self.done {
            return data;
        }
        let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
        let Some(index) = packets
            .iter()
            .position(|p| TsPacket::new(p).pcr().is_some())
        else {
            return data;
        };
        self.done = true;
        let mut out = BytesMut::from(&data[..]);
        // Adaptation field flags: byte 5 of the packet; 0x80 is discontinuity_indicator.
        out[index * TS_PACKET_SIZE + 5] |= 0x80;
        out.freeze()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pcr: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFF_u8; TS_PACKET_SIZE];
        p[..4].copy_from_slice(&[0x47, 0x01, 0x00, if pcr { 0x30 } else { 0x10 }]);
        if pcr {
            p[4] = 7;
            p[5] = 0x10;
            p[6..12].copy_from_slice(&[0, 0, 0, 1, 0x7E, 0]);
        }
        p
    }

    #[test]
    fn flags_only_the_first_pcr_packet_of_a_worker() {
        let mut mark = RestartMark::default();
        let plain = Bytes::copy_from_slice(&packet(false));
        assert_eq!(mark.mark(plain.clone()), plain);
        let mut two = packet(false).to_vec();
        two.extend_from_slice(&packet(true));
        let marked = mark.mark(Bytes::from(two.clone()));
        assert_eq!(marked[TS_PACKET_SIZE + 5], 0x90);
        assert!(TsPacket::new(marked[TS_PACKET_SIZE..].try_into().unwrap()).discontinuity());
        assert_eq!(&marked[..TS_PACKET_SIZE], &two[..TS_PACKET_SIZE]);
        let again = Bytes::from(two.clone());
        assert_eq!(mark.mark(again), Bytes::from(two), "once per worker");
    }
}
