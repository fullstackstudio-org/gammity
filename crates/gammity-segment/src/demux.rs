//! [`PesDemux`]: reassembles the PES packets of selected PIDs from transport stream packets.
//!
//! A PES packet ends at the next packet with `payload_unit_start_indicator` on its PID, or
//! as soon as its `PES_packet_length` is reached (audio normally has a bounded length, so
//! it does not have to wait for the next PES), or when [`PesDemux::flush`] is called (the
//! segment ends: the next video PES is in the next segment).
//!
//! Broken input never panics and never yields a damaged PES: a continuity counter gap,
//! a transport error, a scrambled packet, a PES that does not start with a start code or
//! grows beyond its limit drops the PES in progress; the PID resynchronises on the next
//! PES start.

use gammity_ts::TsPacket;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::pes::PesHeader;

/// A complete PES packet of one PID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pes {
    /// The PID it came on.
    pub pid: u16,
    /// Presentation time stamp (90 kHz, 33 bits).
    pub pts: Option<u64>,
    /// Decoding time stamp (90 kHz, 33 bits).
    pub dts: Option<u64>,
    /// A packet of the PES had `random_access_indicator` set.
    pub random_access: bool,
    /// The PES payload (elementary stream data, header removed).
    pub data: Vec<u8>,
}

#[derive(Debug)]
struct Assembler {
    pid: u16,
    /// Largest PES accepted, header included.
    max: usize,
    buf: Vec<u8>,
    /// A PES is being collected.
    active: bool,
    random_access: bool,
    last_cc: Option<u8>,
}

impl Assembler {
    fn drop_pes(&mut self) {
        self.active = false;
        self.buf.clear();
        self.random_access = false;
    }

    /// Emits the PES in progress, if it is a valid one.
    fn finish(&mut self, out: &mut Vec<Pes>) {
        if !self.active {
            return;
        }
        self.active = false;
        let random_access = std::mem::take(&mut self.random_access);
        let buf = std::mem::take(&mut self.buf);
        let Ok(header) = PesHeader::parse(&buf) else {
            return;
        };
        if header.scrambling != 0 {
            return;
        }
        let end = header
            .payload_length()
            .map_or(buf.len(), |l| (header.payload_offset + l).min(buf.len()));
        let Some(data) = buf.get(header.payload_offset..end) else {
            return;
        };
        if data.is_empty() {
            return;
        }
        out.push(Pes {
            pid: self.pid,
            pts: header.pts,
            dts: header.dts,
            random_access,
            data: data.to_vec(),
        });
        // Reuse the allocation for the next PES.
        self.buf = buf;
        self.buf.clear();
    }

    /// True once the bounded length of the PES in progress is reached.
    fn complete(&self) -> bool {
        match self.buf.get(4..6) {
            Some(&[a, b]) => {
                let len = usize::from(u16::from_be_bytes([a, b]));
                len != 0 && self.buf.len() >= 6 + len
            }
            _ => false,
        }
    }

    fn push(&mut self, packet: &TsPacket<'_>, out: &mut Vec<Pes>) {
        if packet.tei() || packet.is_scrambled() {
            self.drop_pes();
            self.last_cc = None;
            return;
        }
        let Some(payload) = packet.payload() else {
            return;
        };
        let cc = packet.cc();
        if let Some(last) = self.last_cc {
            if cc == last {
                // A duplicate packet (allowed once): ignore it.
                return;
            }
            if cc != (last + 1) & 0x0F && !packet.discontinuity() {
                self.drop_pes();
            }
        }
        self.last_cc = Some(cc);
        let random_access = packet
            .adaptation_field()
            .is_some_and(|af| af.random_access());
        if packet.pusi() {
            self.finish(out);
            self.active = true;
            self.buf.clear();
            self.buf.extend_from_slice(payload);
            self.random_access = random_access;
            if self.buf.get(..3) != Some(&[0, 0, 1][..]) && self.buf.len() >= 3 {
                self.drop_pes();
                return;
            }
        } else if self.active {
            self.buf.extend_from_slice(payload);
            self.random_access |= random_access;
        } else {
            return;
        }
        if self.buf.len() > self.max {
            self.drop_pes();
        } else if self.complete() {
            self.finish(out);
        }
    }
}

/// Reassembles PES packets of selected PIDs (see the module documentation).
#[derive(Debug, Default)]
pub struct PesDemux {
    streams: Vec<Assembler>,
}

impl PesDemux {
    /// A demuxer that follows no PID yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Follows exactly these PIDs, each with its largest accepted PES size. PIDs that were
    /// followed already keep their PES in progress.
    pub fn set_pids(&mut self, pids: &[(u16, usize)]) {
        self.streams
            .retain(|s| pids.iter().any(|(p, _)| *p == s.pid));
        for &(pid, max) in pids {
            match self.streams.iter_mut().find(|s| s.pid == pid) {
                Some(s) => s.max = max,
                None => self.streams.push(Assembler {
                    pid,
                    max,
                    buf: Vec::new(),
                    active: false,
                    random_access: false,
                    last_cc: None,
                }),
            }
        }
    }

    /// The followed PIDs.
    pub fn pids(&self) -> impl Iterator<Item = u16> + '_ {
        self.streams.iter().map(|s| s.pid)
    }

    /// Feeds one TS packet; completed PES packets are appended to `out`.
    pub fn push(&mut self, raw: &[u8; TS_PACKET_SIZE], out: &mut Vec<Pes>) {
        let packet = TsPacket::new(raw);
        let pid = packet.pid();
        if let Some(s) = self.streams.iter_mut().find(|s| s.pid == pid) {
            s.push(&packet, out);
        }
    }

    /// Completes the PES in progress on `pid` (its end is known from outside).
    pub fn flush(&mut self, pid: u16, out: &mut Vec<Pes>) {
        if let Some(s) = self.streams.iter_mut().find(|s| s.pid == pid) {
            s.finish(out);
        }
    }

    /// Drops every PES in progress and forgets the continuity counters (a discontinuity).
    pub fn reset(&mut self) {
        for s in &mut self.streams {
            s.drop_pes();
            s.last_cc = None;
        }
    }

    /// Bytes held by PES packets in progress.
    #[must_use]
    pub fn pending_bytes(&self) -> usize {
        self.streams.iter().map(|s| s.buf.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::pes::encode_timestamp;

    /// Packets carrying one PES with `payload` on `pid`, starting at counter `cc`.
    fn pes_packets(pid: u16, pts: u64, payload: &[u8], bounded: bool, cc: &mut u8) -> Vec<u8> {
        let mut pes = vec![0, 0, 1, 0xC0, 0, 0, 0x80, 0x80, 5];
        pes.extend_from_slice(&encode_timestamp(0x2, pts));
        pes.extend_from_slice(payload);
        if bounded {
            let len = u16::try_from(pes.len() - 6).unwrap_or(0);
            pes[4..6].copy_from_slice(&len.to_be_bytes());
        }
        let mut out = Vec::new();
        for (i, chunk) in pes.chunks(184).enumerate() {
            let mut p = vec![
                0x47,
                (pid >> 8) as u8 & 0x1F,
                pid as u8,
                0x10 | (*cc & 0x0F),
            ];
            if i == 0 {
                p[1] |= 0x40;
            }
            *cc = (*cc + 1) & 0x0F;
            if chunk.len() < 184 {
                // Stuff with an adaptation field.
                let stuff = 184 - chunk.len();
                p[3] |= 0x20;
                p.push(u8::try_from(stuff - 1).unwrap_or(0));
                if stuff > 1 {
                    p.push(0);
                    p.extend(std::iter::repeat_n(0xFF, stuff - 2));
                }
            }
            p.extend_from_slice(chunk);
            out.extend_from_slice(&p);
        }
        out
    }

    fn feed(d: &mut PesDemux, data: &[u8]) -> Vec<Pes> {
        let mut out = Vec::new();
        for p in data.as_chunks::<TS_PACKET_SIZE>().0 {
            d.push(p, &mut out);
        }
        out
    }

    #[test]
    fn bounded_pes_completes_without_waiting() {
        let mut d = PesDemux::new();
        d.set_pids(&[(0x101, 1 << 16)]);
        let mut cc = 0;
        let payload: Vec<u8> = (0..500u32).map(|i| i as u8).collect();
        let out = feed(&mut d, &pes_packets(0x101, 9000, &payload, true, &mut cc));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pts, Some(9000));
        assert_eq!(out[0].data, payload);
    }

    #[test]
    fn unbounded_pes_ends_at_next_start_or_flush() {
        let mut d = PesDemux::new();
        d.set_pids(&[(0x100, 1 << 20)]);
        let mut cc = 0;
        let mut data = pes_packets(0x100, 0, &[1; 300], false, &mut cc);
        data.extend(pes_packets(0x100, 3600, &[2; 10], false, &mut cc));
        let out = feed(&mut d, &data);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, vec![1; 300]);
        let mut out = Vec::new();
        d.flush(0x100, &mut out);
        assert_eq!(out[0].pts, Some(3600));
        assert_eq!(out[0].data, vec![2; 10]);
    }

    #[test]
    fn counter_gap_drops_the_pes() {
        let mut d = PesDemux::new();
        d.set_pids(&[(0x100, 1 << 20)]);
        let mut cc = 0;
        let mut data = pes_packets(0x100, 0, &[1; 600], false, &mut cc);
        // Remove the second packet.
        data.drain(188..376);
        data.extend(pes_packets(0x100, 3600, &[2; 10], false, &mut cc));
        let out = feed(&mut d, &data);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn oversized_pes_is_dropped_and_garbage_does_not_panic() {
        let mut d = PesDemux::new();
        d.set_pids(&[(0x100, 400)]);
        let mut cc = 0;
        let out = feed(&mut d, &pes_packets(0x100, 0, &[1; 1000], true, &mut cc));
        assert!(out.is_empty());
        let mut seed = 0x1234_5678u32;
        let mut garbage = vec![0u8; 188 * 200];
        for (i, b) in garbage.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *b = if i % 188 == 0 {
                0x47
            } else {
                (seed >> 16) as u8
            };
        }
        for p in garbage.chunks_mut(188) {
            p[1] = (p[1] & 0xE0) | 0x01;
            p[2] = 0x00;
        }
        let _ = feed(&mut d, &garbage);
    }
}
