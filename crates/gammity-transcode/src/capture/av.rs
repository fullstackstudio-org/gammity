//! The audio/video offset of what a capture worker delivers.
//!
//! The tracker reads the PES headers of the MPEG-TS the worker writes: the timestamp of the
//! latest video frame and of the latest audio frame. Their difference is the offset of the two
//! tracks at the output; it is never zero (the encoders delay by different amounts), but it is
//! stable while the two device clocks agree. The reported drift is how far the offset moved
//! since it was first seen, so a steady 300 ms offset is 0 ms of drift and a clock that runs
//! away shows up as a growing number.

use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::pes::{PesHeader, stream_id};

/// The 33-bit PTS range.
const PTS_RANGE: i64 = 1 << 33;

/// Follows the latest video and audio PTS of a transport stream.
#[derive(Debug, Default)]
pub struct AvTracker {
    video: Option<u64>,
    audio: Option<u64>,
    baseline: Option<i64>,
    drift_ms: Option<i64>,
}

impl AvTracker {
    /// Feeds aligned TS packets (a multiple of 188 bytes).
    pub fn push(&mut self, data: &[u8]) {
        let (packets, _) = data.as_chunks::<TS_PACKET_SIZE>();
        for chunk in packets {
            let Some(packet) = TsPacket::from_slice(chunk.as_slice()) else {
                continue;
            };
            if !packet.has_sync() || !packet.pusi() {
                continue;
            }
            let Some(payload) = packet.payload() else {
                continue;
            };
            let Ok(header) = PesHeader::parse(payload) else {
                continue;
            };
            let Some(pts) = header.pts else { continue };
            if stream_id::is_video(header.stream_id) {
                self.video = Some(pts);
            } else if stream_id::is_audio(header.stream_id) {
                self.audio = Some(pts);
            } else {
                continue;
            }
            self.update();
        }
    }

    fn update(&mut self) {
        let (Some(v), Some(a)) = (self.video, self.audio) else {
            return;
        };
        // Signed difference on the 33-bit circle.
        let mut diff = a as i64 - v as i64;
        if diff > PTS_RANGE / 2 {
            diff -= PTS_RANGE;
        } else if diff < -PTS_RANGE / 2 {
            diff += PTS_RANGE;
        }
        let base = *self.baseline.get_or_insert(diff);
        // 90 kHz ticks to milliseconds.
        self.drift_ms = Some((diff - base) / 90);
    }

    /// Change of the audio/video offset since it was first seen, in milliseconds (positive:
    /// the audio moved ahead). `None` until both tracks have delivered a timestamp.
    #[must_use]
    pub fn drift_ms(&self) -> Option<i64> {
        self.drift_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::pes::encode_timestamp;

    /// A TS packet that starts a PES packet with `stream_id` and `pts`.
    fn pes_packet(pid: u16, stream_id: u8, pts: u64) -> Vec<u8> {
        let mut p = vec![0xFF_u8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x40 | (pid >> 8) as u8;
        p[2] = (pid & 0xFF) as u8;
        p[3] = 0x10;
        let mut pes = vec![0, 0, 1, stream_id, 0, 0, 0x80, 0x80, 5];
        pes.extend(encode_timestamp(0b0010, pts));
        p[4..4 + pes.len()].copy_from_slice(&pes);
        p
    }

    #[test]
    fn the_drift_is_the_movement_of_the_offset() {
        let mut t = AvTracker::default();
        assert_eq!(t.drift_ms(), None);
        t.push(&pes_packet(0x100, 0xE0, 900_000));
        assert_eq!(t.drift_ms(), None, "no audio yet");
        // Audio 300 ms behind the video: the first offset is the baseline.
        t.push(&pes_packet(0x101, 0xC0, 900_000 - 27_000));
        assert_eq!(t.drift_ms(), Some(0));
        // The audio moves 100 ms ahead of where it was relative to the video.
        t.push(&pes_packet(0x101, 0xC0, 900_000 - 27_000 + 9_000));
        assert_eq!(t.drift_ms(), Some(100));
        t.push(&pes_packet(0x100, 0xE0, 900_000 + 9_000));
        assert_eq!(t.drift_ms(), Some(0));
    }

    #[test]
    fn the_33_bit_wrap_is_not_a_jump() {
        let mut t = AvTracker::default();
        let near_wrap = (1_u64 << 33) - 1_000;
        t.push(&pes_packet(0x100, 0xE0, near_wrap));
        t.push(&pes_packet(0x101, 0xC0, near_wrap));
        // Audio wraps first.
        t.push(&pes_packet(0x101, 0xC0, 2_000));
        t.push(&pes_packet(0x100, 0xE0, 2_000));
        assert_eq!(t.drift_ms(), Some(0));
    }

    #[test]
    fn other_packets_are_ignored() {
        let mut t = AvTracker::default();
        let mut junk = vec![0_u8; TS_PACKET_SIZE];
        junk[0] = 0x47;
        t.push(&junk);
        t.push(&[1, 2, 3]);
        t.push(&pes_packet(0x102, 0xBD, 5));
        assert_eq!(t.drift_ms(), None);
    }
}
