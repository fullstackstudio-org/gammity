//! Offline repair tools for transport stream files: [`Resync`] (back to whole 188-byte packets,
//! also from 192-byte and 204-byte inputs), [`Fixer`] (continuity counters, broken and duplicate
//! packets) and [`Retimer`] (shift PCR, PTS and DTS).
//!
//! All three work on a stream of bytes fed in pieces and never hold more than a few packets, so
//! a file of any size can be processed. They are the engine of `gammity ts resync|fix|retime`.

use crate::packet::{AdaptationFieldControl, SYNC_BYTE, TS_PACKET_SIZE, TsPacket, set_cc, set_pcr};
use crate::pes::{PesHeader, encode_timestamp};

/// How many consecutive sync bytes at the packet stride make a lock.
const LOCK_PACKETS: usize = 3;
/// How far [`Layout::detect`] looks for sync bytes.
const DETECT_RUN: usize = 24;
/// Most PIDs.
const PIDS: usize = 0x2000;

/// How the packets are laid out in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Plain 188-byte packets.
    Ts188,
    /// 192-byte packets: a 4-byte timestamp in front of every packet (Blu-ray, AVCHD, `.m2ts`).
    M2ts192,
    /// 204-byte packets: 16 bytes of Reed-Solomon parity after every packet (DVB-ASI captures).
    Rs204,
}

impl Layout {
    /// Bytes from the start of one packet to the start of the next.
    #[must_use]
    pub fn stride(self) -> usize {
        match self {
            Self::Ts188 => 188,
            Self::M2ts192 => 192,
            Self::Rs204 => 204,
        }
    }

    /// The size in bytes (`188`, `192` or `204`).
    #[must_use]
    pub fn from_size(size: usize) -> Option<Self> {
        match size {
            188 => Some(Self::Ts188),
            192 => Some(Self::M2ts192),
            204 => Some(Self::Rs204),
            _ => None,
        }
    }

    /// The layout whose sync bytes line up the longest in `sample` (the first bytes of the
    /// file), or `None` when no layout shows at least two packets in a row.
    #[must_use]
    pub fn detect(sample: &[u8]) -> Option<Self> {
        let mut best: Option<(usize, Self)> = None;
        for layout in [Self::Ts188, Self::Rs204, Self::M2ts192] {
            let stride = layout.stride();
            let mut longest = 0;
            for start in 0..stride.min(sample.len()) {
                if sample[start] != SYNC_BYTE {
                    continue;
                }
                let run = (0..DETECT_RUN)
                    .take_while(|k| sample.get(start + k * stride) == Some(&SYNC_BYTE))
                    .count();
                longest = longest.max(run);
            }
            if longest > best.map_or(0, |(n, _)| n) {
                best = Some((longest, layout));
            }
        }
        best.filter(|(n, _)| *n >= 2).map(|(_, l)| l)
    }
}

/// Cuts a byte stream into whole 188-byte TS packets. Finds the packet boundary by looking for
/// sync bytes at the packet stride, and finds it again after garbage.
#[derive(Debug)]
pub struct Resync {
    stride: usize,
    buf: Vec<u8>,
    locked: bool,
    /// Bytes thrown away because they were not part of a packet.
    pub dropped_bytes: u64,
    /// Times the lock was lost after it had been found.
    pub sync_losses: u64,
    /// Packets written.
    pub packets: u64,
}

impl Resync {
    /// A resynchroniser for `layout`.
    #[must_use]
    pub fn new(layout: Layout) -> Self {
        Self {
            stride: layout.stride(),
            buf: Vec::new(),
            locked: false,
            dropped_bytes: 0,
            sync_losses: 0,
            packets: 0,
        }
    }

    /// Adds bytes; whole packets are appended to `out`.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        self.buf.extend_from_slice(data);
        self.run(out, false);
    }

    /// Ends the stream: packets that were waiting for confirmation are written.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        self.run(out, true);
        self.dropped_bytes += self.buf.len() as u64;
        self.buf.clear();
    }

    fn confirmed(&self, at: usize, last: bool) -> Option<bool> {
        // Whether the sync bytes at `at`, `at + stride`, ... agree; `None` when more bytes are
        // needed to tell.
        let need = if last { 1 } else { LOCK_PACKETS };
        for k in 0..need {
            match self.buf.get(at + k * self.stride) {
                Some(&b) if b == SYNC_BYTE => {}
                Some(_) => return Some(false),
                None if last => return Some(k > 0),
                None => return None,
            }
        }
        Some(true)
    }

    fn run(&mut self, out: &mut Vec<u8>, last: bool) {
        let mut at = 0;
        loop {
            if self.locked {
                // A whole packet is there, or the stride is not complete yet.
                if at + TS_PACKET_SIZE > self.buf.len() {
                    break;
                }
                if self.buf[at] == SYNC_BYTE {
                    // A packet whose stride is cut off at the very end is still a packet.
                    if at + self.stride > self.buf.len() && !last {
                        break;
                    }
                    out.extend_from_slice(&self.buf[at..at + TS_PACKET_SIZE]);
                    self.packets += 1;
                    at = (at + self.stride).min(self.buf.len());
                } else {
                    self.locked = false;
                    self.sync_losses += 1;
                }
            } else {
                // Look for the next sync byte that lines up.
                let mut found = None;
                let mut scan = at;
                while scan < self.buf.len() {
                    if self.buf[scan] == SYNC_BYTE {
                        match self.confirmed(scan, last) {
                            Some(true) => {
                                found = Some(scan);
                                break;
                            }
                            Some(false) => {}
                            None => break,
                        }
                    }
                    scan += 1;
                }
                self.dropped_bytes += (scan - at) as u64;
                at = scan;
                match found {
                    Some(_) => self.locked = true,
                    None => break,
                }
            }
        }
        self.buf.drain(..at);
    }
}

/// Why [`Fixer`] dropped a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    /// No sync byte, the transport error indicator, a reserved adaptation field control or an
    /// adaptation field that does not fit.
    Broken,
    /// An exact copy of the packet before it on the same PID (the one repeat the standard
    /// allows is kept as one packet).
    Duplicate,
}

/// Counters of a [`Fixer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FixStats {
    /// Packets read.
    pub packets: u64,
    /// Packets dropped as broken.
    pub broken: u64,
    /// Packets dropped as duplicates.
    pub duplicates: u64,
    /// Packets whose continuity counter was rewritten.
    pub cc_fixed: u64,
}

const UNSET: u8 = 0xFF;

/// Repairs continuity counters and drops broken and duplicate packets.
///
/// Per PID the counter of every packet with a payload counts on from the packet before it; a
/// packet without payload repeats the counter of the one before. The first packet of a PID keeps
/// its counter. Null packets pass unchanged.
#[derive(Debug)]
pub struct Fixer {
    /// The counter of the last packet written, per PID.
    last_cc: Box<[u8; PIDS]>,
    /// A hash of the last packet written, per PID, to recognise a duplicate.
    last_hash: Box<[u64; PIDS]>,
    /// Counters.
    pub stats: FixStats,
}

impl Default for Fixer {
    fn default() -> Self {
        Self::new()
    }
}

fn hash(packet: &[u8]) -> u64 {
    // FNV-1a over the packet; it only tells "same as before" apart from "different".
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in packet {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3);
    }
    h
}

impl Fixer {
    /// A fixer that has seen no packets.
    #[must_use]
    pub fn new() -> Self {
        Self {
            last_cc: Box::new([UNSET; PIDS]),
            last_hash: Box::new([0; PIDS]),
            stats: FixStats::default(),
        }
    }

    /// Looks at one packet and repairs it in place. `Err` says why it must be dropped.
    pub fn process(&mut self, packet: &mut [u8]) -> Result<(), Dropped> {
        self.stats.packets += 1;
        let Some(view) = TsPacket::from_slice(packet) else {
            self.stats.broken += 1;
            return Err(Dropped::Broken);
        };
        if !view.has_sync() || view.tei() || !adaptation_fits(&view) {
            self.stats.broken += 1;
            return Err(Dropped::Broken);
        }
        let pid = usize::from(view.pid());
        if pid == 0x1FFF {
            return Ok(());
        }
        let (cc, has_payload) = (view.cc(), view.has_payload());
        let h = hash(packet);
        let last = self.last_cc[pid];
        if last == UNSET {
            self.last_cc[pid] = cc;
            self.last_hash[pid] = h;
            return Ok(());
        }
        if has_payload && cc == last && h == self.last_hash[pid] {
            self.stats.duplicates += 1;
            return Err(Dropped::Duplicate);
        }
        let want = if has_payload { (last + 1) & 0x0F } else { last };
        if cc != want {
            // The packet is whole (checked above), so the counter can be written.
            let _ = set_cc(packet, want);
            self.stats.cc_fixed += 1;
        }
        self.last_cc[pid] = want;
        self.last_hash[pid] = hash(packet);
        Ok(())
    }
}

/// Whether the adaptation field of `p` fits in the packet.
fn adaptation_fits(p: &TsPacket<'_>) -> bool {
    match p.afc() {
        AdaptationFieldControl::Reserved => false,
        AdaptationFieldControl::PayloadOnly => true,
        AdaptationFieldControl::AdaptationOnly => {
            p.as_bytes().get(4).is_some_and(|&len| len == 183)
        }
        AdaptationFieldControl::AdaptationAndPayload => {
            p.as_bytes().get(4).is_some_and(|&len| len <= 182)
        }
    }
}

/// The earliest of the first PCR and the first PTS or DTS found in a TS, in 90 kHz ticks.
/// (A PCR normally runs a little ahead of the first PTS, so the PTS decides where the
/// timeline starts.)
#[must_use]
pub fn first_time(packets: &[u8]) -> Option<u64> {
    let (mut pcr, mut pes) = (None, None);
    for raw in packets.as_chunks::<TS_PACKET_SIZE>().0 {
        let Some(view) = TsPacket::from_slice(raw) else {
            continue;
        };
        if !view.has_sync() {
            continue;
        }
        if pcr.is_none() {
            pcr = view.pcr().map(|p| p.to_27mhz() / 300);
        }
        if pes.is_none()
            && view.pusi()
            && !view.is_scrambled()
            && let Some(payload) = view.payload()
            && let Ok(header) = PesHeader::parse(payload)
        {
            pes = match (header.pts, header.dts) {
                (Some(p), Some(d)) => Some(earliest(p, d)),
                (p, d) => p.or(d),
            };
        }
        if pcr.is_some() && pes.is_some() {
            break;
        }
    }
    match (pcr, pes) {
        (Some(a), Some(b)) => Some(earliest(a, b)),
        (a, b) => a.or(b),
    }
}

/// The earlier of two 33-bit timestamps, judged over the shorter way round the clock.
fn earliest(a: u64, b: u64) -> u64 {
    let wrap = 1u64 << 33;
    if (b + wrap - a) % wrap < wrap / 2 {
        a
    } else {
        b
    }
}

/// Shifts PCR, PTS and DTS by a fixed number of 90 kHz ticks (modulo 2^33), so a file starts at
/// another time or two files can be joined.
#[derive(Debug, Clone, Copy)]
pub struct Retimer {
    offset: i64,
    /// Timestamps shifted.
    pub shifted: u64,
}

impl Retimer {
    /// A retimer that adds `offset_90khz` (may be negative).
    #[must_use]
    pub fn new(offset_90khz: i64) -> Self {
        Self {
            offset: offset_90khz,
            shifted: 0,
        }
    }

    /// Shifts the timestamps of one packet in place.
    pub fn process(&mut self, packet: &mut [u8]) {
        let Some(view) = TsPacket::from_slice(packet) else {
            return;
        };
        if !view.has_sync() || view.tei() {
            return;
        }
        let pcr = view.pcr();
        let pes_at = (view.pusi() && !view.is_scrambled())
            .then(|| view.payload())
            .flatten()
            .and_then(|payload| {
                let header = PesHeader::parse(payload).ok()?;
                Some((TS_PACKET_SIZE - payload.len(), header))
            });
        if let Some(pcr) = pcr {
            let shifted = pcr.wrapping_add(self.offset.wrapping_mul(300));
            if set_pcr(packet, shifted).is_ok() {
                self.shifted += 1;
            }
        }
        if let Some((at, header)) = pes_at {
            let wrap = 1i64 << 33;
            let shift = |t: u64| ((t as i64 + self.offset).rem_euclid(wrap)) as u64;
            // PTS at +9 of the PES header, DTS (when both are there) at +14.
            if let Some(pts) = header.pts
                && at + 14 <= TS_PACKET_SIZE
            {
                let prefix = if header.dts.is_some() { 0x3 } else { 0x2 };
                packet[at + 9..at + 14].copy_from_slice(&encode_timestamp(prefix, shift(pts)));
                self.shifted += 1;
            }
            if let Some(dts) = header.dts
                && at + 19 <= TS_PACKET_SIZE
            {
                packet[at + 14..at + 19].copy_from_slice(&encode_timestamp(0x1, shift(dts)));
                self.shifted += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcr::Pcr;

    fn pkt(pid: u16, cc: u8) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8 & 0x1F;
        p[2] = pid as u8;
        p[3] = 0x10 | (cc & 0x0F);
        p[4] = cc; // distinguishes packets
        p
    }

    fn stream(layout: Layout, packets: &[[u8; 188]]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in packets {
            match layout {
                Layout::Ts188 => {}
                Layout::M2ts192 => out.extend_from_slice(&[0xAA; 4]),
                Layout::Rs204 => {}
            }
            out.extend_from_slice(p);
            if layout == Layout::Rs204 {
                out.extend_from_slice(&[0xBB; 16]);
            }
        }
        out
    }

    #[test]
    fn detects_the_layout() {
        let packets: Vec<_> = (0..10).map(|i| pkt(0x100, i)).collect();
        for layout in [Layout::Ts188, Layout::M2ts192, Layout::Rs204] {
            let bytes = stream(layout, &packets);
            assert_eq!(Layout::detect(&bytes), Some(layout), "{layout:?}");
            // Garbage in front does not change it.
            let mut shifted = vec![0x12, 0x34, 0x56];
            shifted.extend_from_slice(&bytes);
            assert_eq!(Layout::detect(&shifted), Some(layout), "{layout:?}");
        }
        assert_eq!(Layout::detect(&[1, 2, 3, 4, 5]), None);
    }

    #[test]
    fn resync_converts_and_recovers() {
        let packets: Vec<_> = (0..20).map(|i| pkt(0x100, i)).collect();
        let want: Vec<u8> = packets.iter().flatten().copied().collect();
        for layout in [Layout::Ts188, Layout::M2ts192, Layout::Rs204] {
            let bytes = stream(layout, &packets);
            let mut r = Resync::new(layout);
            let mut out = Vec::new();
            // Awkward piece sizes.
            for piece in bytes.chunks(97) {
                r.push(piece, &mut out);
            }
            r.finish(&mut out);
            assert_eq!(out, want, "{layout:?}");
            assert_eq!(
                r.dropped_bytes,
                if layout == Layout::M2ts192 { 4 } else { 0 }
            );
        }
        // Garbage in the middle and at the start.
        let mut bytes = vec![1, 2, 3];
        for (i, p) in packets.iter().enumerate() {
            if i == 8 {
                bytes.extend_from_slice(&[9, 9, 9, 9, 9, 9, 9]);
            }
            bytes.extend_from_slice(p);
        }
        let mut r = Resync::new(Layout::Ts188);
        let mut out = Vec::new();
        r.push(&bytes, &mut out);
        r.finish(&mut out);
        assert_eq!(out, want);
        assert_eq!(r.dropped_bytes, 10);
        assert_eq!(r.sync_losses, 1);
    }

    #[test]
    fn fix_repairs_counters_and_drops() {
        let mut f = Fixer::new();
        let mut keep = |mut p: [u8; 188]| f.process(&mut p).map(|()| p);
        let a = keep(pkt(0x100, 5)).unwrap();
        assert_eq!(a[3] & 0x0F, 5, "the first counter is kept");
        // A gap: 5 -> 9 becomes 6.
        let b = keep(pkt(0x100, 9)).unwrap();
        assert_eq!(b[3] & 0x0F, 6);
        // An exact duplicate of what was just written is dropped.
        let mut dup = b;
        assert_eq!(f.process(&mut dup), Err(Dropped::Duplicate));
        // Another PID is independent.
        let mut o = pkt(0x200, 3);
        assert_eq!(f.process(&mut o), Ok(()));
        assert_eq!(o[3] & 0x0F, 3);
        // No payload: repeats the counter.
        let mut np = pkt(0x100, 12);
        np[3] = 0x20 | 12;
        np[4] = 183;
        assert_eq!(f.process(&mut np), Ok(()));
        assert_eq!(np[3] & 0x0F, 6);
        // Broken packets: no sync, TEI, reserved AFC, adaptation field too long.
        let mut bad = pkt(0x100, 7);
        bad[0] = 0x46;
        assert_eq!(f.process(&mut bad), Err(Dropped::Broken));
        let mut tei = pkt(0x100, 7);
        tei[1] |= 0x80;
        assert_eq!(f.process(&mut tei), Err(Dropped::Broken));
        let mut res = pkt(0x100, 7);
        res[3] = 0x00;
        assert_eq!(f.process(&mut res), Err(Dropped::Broken));
        let mut long = pkt(0x100, 7);
        long[3] = 0x30;
        long[4] = 200;
        assert_eq!(f.process(&mut long), Err(Dropped::Broken));
        // The null PID is left alone.
        let mut null = pkt(0x1FFF, 4);
        assert_eq!(f.process(&mut null), Ok(()));
        assert_eq!(f.stats.broken, 4);
        assert_eq!(f.stats.duplicates, 1);
        assert_eq!(f.stats.cc_fixed, 2);
    }

    fn pcr_packet(pcr_90k: u64) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = 0x01;
        p[2] = 0x00;
        p[3] = 0x20;
        p[4] = 183;
        p[5] = 0x10;
        p[6..12].copy_from_slice(&Pcr::from_27mhz(pcr_90k * 300 + 7).to_bytes());
        p
    }

    fn pes_packet(pts: u64, dts: Option<u64>) -> [u8; 188] {
        let mut p = [0xFFu8; 188];
        p[0] = 0x47;
        p[1] = 0x41;
        p[2] = 0x00;
        p[3] = 0x10;
        let hdr = if dts.is_some() { 10 } else { 5 };
        p[4..10].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0]);
        p[10] = 0x80;
        p[11] = if dts.is_some() { 0xC0 } else { 0x80 };
        p[12] = hdr;
        p[13..18].copy_from_slice(&encode_timestamp(if dts.is_some() { 3 } else { 2 }, pts));
        if let Some(d) = dts {
            p[18..23].copy_from_slice(&encode_timestamp(1, d));
        }
        p
    }

    #[test]
    fn retime_shifts_pcr_pts_and_dts() {
        let mut r = Retimer::new(90_000 * 10);
        let mut pcr = pcr_packet(1_000_000);
        r.process(&mut pcr);
        let shifted = TsPacket::new(&pcr).pcr().unwrap();
        assert_eq!(
            shifted.to_27mhz(),
            (1_000_000 + 900_000) * 300 + 7,
            "extension kept"
        );
        let mut pes = pes_packet(5_000, Some(4_000));
        r.process(&mut pes);
        let h = PesHeader::parse(TsPacket::new(&pes).payload().unwrap()).unwrap();
        assert_eq!((h.pts, h.dts), (Some(905_000), Some(904_000)));
        // Backwards past zero wraps modulo 2^33.
        let mut back = Retimer::new(-90_000);
        let mut early = pes_packet(100, None);
        back.process(&mut early);
        let h = PesHeader::parse(TsPacket::new(&early).payload().unwrap()).unwrap();
        assert_eq!(h.pts, Some((1u64 << 33) - 89_900));
        assert_eq!(
            first_time(&[pcr_packet(42), pes_packet(7, None)].concat()),
            Some(7),
            "the PTS is earlier than the PCR"
        );
        assert_eq!(
            first_time(&[pcr_packet(42), pes_packet(70, Some(60))].concat()),
            Some(42)
        );
        assert_eq!(first_time(&pes_packet(7, None)), Some(7));
    }
}
