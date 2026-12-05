//! Building blocks of the facts: the keyframe digest and the live-edge envelope.
//!
//! - [`Digest`]: FNV-1a over the first [`DIGEST_BYTES`] elementary stream bytes of a keyframe
//!   access unit. TS headers, adaptation fields and the PES header are skipped, so the digest
//!   is the same however a hop packed the stream into TS and PES packets.
//! - [`packet_digest`]: FNV-1a over the payload of one packet of the PCR grid (radio, a channel
//!   passed on scrambled). The TS header (continuity counter), the adaptation field (PCR) and
//!   a clear PES header (PTS) are skipped, so a hop that renumbers or restamps the transport
//!   does not change it; it does change when a hop repacks the packets.
//! - [`Envelope`]: the low envelope (sliding minimum over [`ENVELOPE_WINDOW_NS`]) of arrival
//!   minus source time. Its value says when this server receives content on its live edge;
//!   bursts and late chunks of the input lie above it and do not move it.

use std::collections::VecDeque;

use gammity_ts::TsPacket;
use gammity_ts::packet::TS_PACKET_SIZE;

/// Elementary stream bytes of a keyframe that go into its digest.
pub const DIGEST_BYTES: usize = 512;
/// Window of the live-edge envelope (10 s), in nanoseconds.
pub const ENVELOPE_WINDOW_NS: i128 = 10_000_000_000;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a digest of the first elementary stream bytes of one keyframe; see the module
/// documentation.
#[derive(Debug, Clone)]
pub struct Digest {
    pid: u16,
    hash: u64,
    count: usize,
    /// The PES of the keyframe started.
    started: bool,
    done: bool,
}

impl Digest {
    /// A digest of the next PES that starts on `pid`.
    #[must_use]
    pub fn new(pid: u16) -> Self {
        Self {
            pid,
            hash: FNV_OFFSET,
            count: 0,
            started: false,
            done: false,
        }
    }

    /// Whether the digest is complete (enough bytes, or the next PES started).
    #[must_use]
    pub fn done(&self) -> bool {
        self.done
    }

    /// The digest of what was collected; `None` before any byte.
    #[must_use]
    pub fn value(&self) -> Option<u64> {
        (self.count > 0).then_some(self.hash)
    }

    /// Feeds aligned packets; returns whether the digest is complete.
    pub fn feed(&mut self, data: &[u8]) -> bool {
        for packet in data.as_chunks::<TS_PACKET_SIZE>().0 {
            if self.done {
                break;
            }
            let p = TsPacket::new(packet);
            if !p.has_sync() || p.tei() || p.pid() != self.pid {
                continue;
            }
            let Some(payload) = p.payload() else {
                continue;
            };
            let es = if p.pusi() {
                if self.started {
                    // The next PES: the keyframe had fewer bytes than the digest takes.
                    self.done = true;
                    break;
                }
                self.started = true;
                es_after_pes_header(payload)
            } else if self.started {
                payload
            } else {
                continue;
            };
            self.take(es);
        }
        self.done
    }

    fn take(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(DIGEST_BYTES - self.count);
        for &b in &bytes[..n] {
            self.hash ^= u64::from(b);
            self.hash = self.hash.wrapping_mul(FNV_PRIME);
        }
        self.count += n;
        if self.count >= DIGEST_BYTES {
            self.done = true;
        }
    }
}

/// FNV-1a digest of one packet of the PCR grid; see the module documentation. A packet
/// without payload (a PCR in an adaptation field only) digests as empty: its PCR alone then
/// identifies it.
#[must_use]
pub fn packet_digest(packet: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    let Some(p) = TsPacket::from_slice(packet) else {
        return hash;
    };
    let payload = p.payload().unwrap_or(&[]);
    let bytes = if p.pusi() && !p.is_scrambled() {
        es_after_pes_header(payload)
    } else {
        payload
    };
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// The elementary stream bytes of a PES payload that starts a PES packet (empty when the
/// header does not fit).
fn es_after_pes_header(payload: &[u8]) -> &[u8] {
    if payload.len() < 9 || payload[..3] != [0, 0, 1] {
        return &[];
    }
    let start = 9 + usize::from(payload[8]);
    payload.get(start..).unwrap_or(&[])
}

/// Sliding minimum of `value` over the last [`ENVELOPE_WINDOW_NS`] of `at`; see the module
/// documentation.
#[derive(Debug, Clone, Default)]
pub struct Envelope {
    /// `(at, value)` with increasing `value` (a monotonic queue).
    window: VecDeque<(i128, i128)>,
}

impl Envelope {
    /// Adds a value observed at `at` (nanoseconds, non-decreasing).
    pub fn push(&mut self, at: i128, value: i128) {
        while self.window.back().is_some_and(|&(_, v)| v >= value) {
            self.window.pop_back();
        }
        self.window.push_back((at, value));
        while self
            .window
            .front()
            .is_some_and(|&(t, _)| at - t > ENVELOPE_WINDOW_NS)
        {
            self.window.pop_front();
        }
    }

    /// The minimum over the window.
    #[must_use]
    pub fn min(&self) -> Option<i128> {
        self.window.front().map(|&(_, v)| v)
    }

    /// Forgets everything and starts again from `value` at `at`.
    pub fn reset(&mut self, at: i128, value: i128) {
        self.window.clear();
        self.window.push_back((at, value));
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        self.window.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stable::synth::{SynthTs, VIDEO_PID};

    /// The packets of the first keyframe PES of `data` repacked: TS payloads of other sizes
    /// (adaptation field stuffing) and the PES header with extra stuffing bytes.
    fn repack(data: &[u8], pid: u16) -> Vec<u8> {
        // Collect the ES bytes of the first PES on `pid`.
        let mut es = Vec::new();
        let mut started = false;
        for p in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let t = TsPacket::new(p);
            if t.pid() != pid {
                continue;
            }
            let Some(payload) = t.payload() else { continue };
            if t.pusi() {
                if started {
                    break;
                }
                started = true;
                es.extend_from_slice(es_after_pes_header(payload));
            } else if started {
                es.extend_from_slice(payload);
            }
        }
        // A PES header with 5 stuffing bytes, then the ES in 100-byte TS payloads.
        let mut pes = vec![
            0, 0, 1, 0xE0, 0, 0, 0x80, 0x00, 5, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        pes.extend_from_slice(&es);
        let mut out = Vec::new();
        for (k, part) in pes.chunks(100).enumerate() {
            let mut p = [0xFFu8; TS_PACKET_SIZE];
            p[0] = 0x47;
            p[1] = (if k == 0 { 0x40 } else { 0 }) | (pid >> 8) as u8;
            p[2] = pid as u8;
            // Adaptation field (stuffing) and payload.
            p[3] = 0x30 | (k as u8 & 0x0F);
            let af = TS_PACKET_SIZE - 4 - part.len() - 1;
            p[4] = af as u8;
            if af > 0 {
                p[5] = 0;
            }
            p[5 + af..].copy_from_slice(part);
            out.extend_from_slice(&p);
        }
        // The next PES ends the digest.
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[..4].copy_from_slice(&[0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10]);
        p[4..13].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0, 0]);
        out.extend_from_slice(&p);
        out
    }

    #[test]
    fn the_digest_does_not_depend_on_ts_and_pes_packing() {
        let mut ts = SynthTs::new(25, 4);
        let data = ts.frames(2);
        let mut a = Digest::new(VIDEO_PID);
        a.feed(&data);
        let mut b = Digest::new(VIDEO_PID);
        b.feed(&repack(&data, VIDEO_PID));
        assert!(a.done() && b.done());
        assert_eq!(a.value(), b.value());
        assert!(a.value().is_some());
    }

    #[test]
    fn different_pictures_have_different_digests() {
        let mut ts = SynthTs::new(25, 4);
        let first = ts.frames(1);
        ts.frames(24);
        let second = ts.frames(1);
        let mut a = Digest::new(VIDEO_PID);
        a.feed(&first);
        let mut b = Digest::new(VIDEO_PID);
        b.feed(&second);
        assert_ne!(a.value(), b.value());
    }

    #[test]
    fn the_envelope_is_the_sliding_minimum() {
        let mut e = Envelope::default();
        let s = 1_000_000_000;
        e.push(0, 50);
        e.push(s, 80);
        e.push(2 * s, 60);
        assert_eq!(e.min(), Some(50));
        // The 50 leaves the window after 10 s; the 60 is the minimum then.
        e.push(11 * s, 90);
        assert_eq!(e.min(), Some(60));
        e.push(13 * s, 95);
        assert_eq!(e.min(), Some(90));
        e.reset(14 * s, 200);
        assert_eq!(e.min(), Some(200));
    }
}
