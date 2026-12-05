//! Marks the start of a new worker's output in a rendition (AD-36): the first packet that
//! carries a PCR gets the `discontinuity_indicator`.
//!
//! The rendition bus lives across worker restarts, so without a mark the outputs of a
//! rendition would not know that a new ffmpeg process (with new continuity counters, and
//! possibly a timeline that starts over) took over. With the flag the cutter of every
//! segmented output closes its segment in progress and starts the next one as a
//! discontinuity, at the same media point in every rendition of the ladder, and the shared
//! segment numbering opens a new epoch there.
//!
//! The flag sits on the PCR PID only, but every new ffmpeg starts the continuity counters of
//! all its PIDs at 0, and its first packets are often audio (written before the first video
//! packet with the PCR). [`RenditionCounters`] therefore carries the counters of a rendition
//! across workers: the first payload packet of each PID of a new worker continues from the last
//! counter the previous worker sent on that PID, the way the stream's `CcFix` stage handles an
//! input switch. Without it, every worker restart was an unflagged continuity error on the
//! audio PIDs of the rendition.

use bytes::{Bytes, BytesMut};
use gammity_core::stream::stages::CcFix;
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

/// The continuity counters of one rendition, kept across its workers (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct RenditionCounters {
    fix: CcFix,
}

impl RenditionCounters {
    /// A new worker starts delivering: each PID continues from its last counter.
    pub(crate) fn new_worker(&mut self) {
        self.fix.resync_all();
    }

    /// `data` (whole TS packets) with the counters continued; copied only when a counter
    /// changes, which in steady state (offset 0 on every PID) it never does.
    pub(crate) fn apply(&mut self, data: Bytes) -> Bytes {
        let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
        for (index, packet) in packets.iter().enumerate() {
            let mut fixed = *packet;
            self.fix.fix_packet(&mut fixed);
            if fixed[3] == packet[3] {
                continue;
            }
            let mut out = BytesMut::from(&data[..]);
            let start = index * TS_PACKET_SIZE;
            out[start + 3] = fixed[3];
            let (rest, _) = out[start + TS_PACKET_SIZE..].as_chunks_mut::<TS_PACKET_SIZE>();
            for p in rest {
                self.fix.fix_packet(p);
            }
            return out.freeze();
        }
        data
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

    fn payload(pid: u16, cc: u8) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFF_u8; TS_PACKET_SIZE];
        let [hi, lo] = pid.to_be_bytes();
        p[..4].copy_from_slice(&[0x47, hi, lo, 0x10 | cc]);
        p
    }

    fn counters(data: &Bytes) -> Vec<(u16, u8)> {
        data.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .map(|p| {
                let p = TsPacket::new(p);
                (p.pid(), p.cc())
            })
            .collect()
    }

    #[test]
    fn a_new_worker_continues_the_counters_of_every_pid() {
        let mut cc = RenditionCounters::default();
        cc.new_worker();
        // The first worker: its counters pass unchanged, and the chunk is not copied.
        let mut first = Vec::new();
        for (pid, c) in [(0x200, 7), (0x100, 3), (0x200, 8), (0x100, 4)] {
            first.extend_from_slice(&payload(pid, c));
        }
        let first = Bytes::from(first);
        let out = cc.apply(first.clone());
        assert_eq!(out.as_ptr(), first.as_ptr(), "not copied");
        // The next worker starts at 0 on every PID, with the audio before the video.
        cc.new_worker();
        let mut second = Vec::new();
        for (pid, c) in [(0x200, 0), (0x200, 1), (0x100, 0), (0x200, 2)] {
            second.extend_from_slice(&payload(pid, c));
        }
        let out = cc.apply(Bytes::from(second));
        assert_eq!(
            counters(&out),
            [(0x200, 9), (0x200, 10), (0x100, 5), (0x200, 11)]
        );
        // The offsets stay for the rest of that worker's output.
        let out = cc.apply(Bytes::copy_from_slice(&payload(0x100, 1)));
        assert_eq!(counters(&out), [(0x100, 6)]);
    }
}
