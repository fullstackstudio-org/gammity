//! Helpers to make transport stream fixtures in code, for tests of this crate and of the
//! crates built on it (the fake backend replays what these produce).

use gammity_ts::Pcr;

/// Size of a transport stream packet.
pub const PACKET_SIZE: usize = 188;

/// What [`build_ts`] generates.
#[derive(Debug, Clone)]
pub struct TsSpec {
    /// The PIDs, visited round-robin: packet `k` has PID `pids[k % pids.len()]`.
    pub pids: Vec<u16>,
    /// The number of packets.
    pub packets: usize,
    /// The bitrate the PCRs describe, in bits per second.
    pub bitrate_bps: u64,
    /// The PID that carries the PCR (adaptation-field-only packets with a PCR); `None` for no
    /// PCR at all.
    pub pcr_pid: Option<u16>,
}

impl TsSpec {
    /// A spec with the PCR on the first PID.
    #[must_use]
    pub fn new(pids: &[u16], packets: usize, bitrate_bps: u64) -> Self {
        Self {
            pids: pids.to_vec(),
            packets,
            bitrate_bps,
            pcr_pid: pids.first().copied(),
        }
    }
}

/// Generates a transport stream.
///
/// Payload packets of a PID have a continuity counter that counts per PID and a payload filled
/// with the low byte of the PID. The PCR PID only carries adaptation fields, with the PCR of
/// the packet's position at the stated bitrate. An empty `pids` list gives an empty stream.
#[must_use]
pub fn build_ts(spec: &TsSpec) -> Vec<u8> {
    if spec.pids.is_empty() || spec.bitrate_bps == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(spec.packets * PACKET_SIZE);
    let mut counters = vec![0u8; spec.pids.len()];
    for k in 0..spec.packets {
        let slot = k % spec.pids.len();
        let pid = spec.pids[slot];
        let mut packet = [0xFFu8; PACKET_SIZE];
        packet[0] = 0x47;
        packet[1] = u8::try_from((pid >> 8) & 0x1F).unwrap_or(0);
        packet[2] = u8::try_from(pid & 0xFF).unwrap_or(0);
        if spec.pcr_pid == Some(pid) {
            // Adaptation field only: length 183, flags with the PCR flag, the PCR, stuffing.
            packet[3] = 0x20;
            packet[4] = 183;
            packet[5] = 0x10;
            let bits = (k as u128) * (PACKET_SIZE as u128) * 8;
            let ticks = bits * 27_000_000 / u128::from(spec.bitrate_bps);
            let pcr = Pcr::from_27mhz(u64::try_from(ticks).unwrap_or(0));
            packet[6..12].copy_from_slice(&pcr.to_bytes());
        } else {
            packet[3] = 0x10 | (counters[slot] & 0x0F);
            counters[slot] = counters[slot].wrapping_add(1);
            let fill = u8::try_from(pid & 0xFF).unwrap_or(0);
            packet[4..].fill(fill);
        }
        out.extend_from_slice(&packet);
    }
    out
}

/// The PID of every packet in `data` (which must be packet aligned).
#[must_use]
pub fn pids_of(data: &[u8]) -> Vec<u16> {
    data.as_chunks::<PACKET_SIZE>()
        .0
        .iter()
        .map(|p| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_streams_are_aligned_and_round_robin() {
        let ts = build_ts(&TsSpec::new(&[0x100, 0x101, 0x102], 9, 8_000_000));
        assert_eq!(ts.len(), 9 * PACKET_SIZE);
        assert!(ts.as_chunks::<PACKET_SIZE>().0.iter().all(|p| p[0] == 0x47));
        assert_eq!(
            pids_of(&ts),
            [
                0x100, 0x101, 0x102, 0x100, 0x101, 0x102, 0x100, 0x101, 0x102
            ]
        );
    }

    #[test]
    fn pcr_follows_the_bitrate() {
        let ts = build_ts(&TsSpec::new(&[0x100, 0x101], 11, 8_000_000));
        let p = gammity_ts::TsPacket::from_slice(&ts[10 * PACKET_SIZE..11 * PACKET_SIZE]).unwrap();
        // Packet 10: 10 * 188 * 8 bits at 8 Mbit/s = 1.88 ms = 50760 ticks of 27 MHz.
        assert_eq!(p.pcr().unwrap().to_27mhz(), 50_760);
    }

    #[test]
    fn continuity_counters_count_per_pid() {
        let ts = build_ts(&TsSpec::new(&[0x100, 0x101, 0x102], 12, 8_000_000));
        let ccs: Vec<u8> = ts
            .as_chunks::<PACKET_SIZE>()
            .0
            .iter()
            .filter(|p| p[2] == 0x01)
            .map(|p| p[3] & 0x0F)
            .collect();
        assert_eq!(ccs, [0, 1, 2, 3]);
    }

    #[test]
    fn empty_specs_give_empty_streams() {
        assert!(build_ts(&TsSpec::new(&[], 10, 1)).is_empty());
        assert!(build_ts(&TsSpec::new(&[1], 10, 0)).is_empty());
    }
}
