//! [`PsiSnapshot`]: the latest PAT and PMT packets a stream published.
//!
//! Late joiners (HTTP-TS clients) start their response with these packets, so a player does
//! not have to wait for the next carousel repetition to learn the program layout.
//!
//! The snapshot is fed by a [`PsiTracker`] that watches the packets the stream task publishes
//! on the stream bus (so it also works for a plain passthrough pipeline). The tracker is
//! owned by the stream task; readers only touch an `ArcSwap`, so there is no lock on the
//! datapath.

use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;

use crate::analyzer::psi::PidSet;
use crate::chunk::TsChunk;

/// Maximum packets per chunk handed out by [`PsiSnapshot::chunks`] (same as the stream bus).
const CHUNK_PACKETS: usize = 7;
/// PAT sections are bounded (a section is at most 1024 bytes); protects against garbage.
const MAX_SECTION: usize = 4096;

/// The most recent PAT and PMT packets of one stream. Cheap to read from any thread.
#[derive(Debug)]
pub struct PsiSnapshot {
    packets: ArcSwap<Bytes>,
}

impl Default for PsiSnapshot {
    fn default() -> Self {
        Self {
            packets: ArcSwap::from_pointee(Bytes::new()),
        }
    }
}

impl PsiSnapshot {
    /// An empty snapshot (no PAT seen yet).
    pub fn new() -> Self {
        Self::default()
    }

    /// The raw packets: the PAT packet(s) followed by the PMT packet(s) of every program in
    /// the PAT. Empty until a complete PAT has been published. A whole number of packets.
    pub fn packets(&self) -> Bytes {
        Bytes::clone(&self.packets.load())
    }

    /// The snapshot as bus-sized chunks (at most 7 packets each), ready to be sent first to
    /// a new client.
    pub fn chunks(&self) -> Vec<TsChunk> {
        let data = self.packets();
        let now = Instant::now();
        data.chunks(CHUNK_PACKETS * TS_PACKET_SIZE)
            .map(|c| TsChunk::new_unchecked(data.slice_ref(c), now))
            .collect()
    }

    fn store(&self, packets: Bytes) {
        self.packets.store(Arc::new(packets));
    }
}

/// Reassembles one PSI section from the packets of a single PID.
#[derive(Debug, Default)]
struct Collector {
    /// Raw packets of the section being collected (empty when idle).
    packets: Vec<u8>,
    /// The section bytes so far, starting at `table_id`.
    section: Vec<u8>,
    /// Section bytes still missing.
    missing: usize,
    /// Continuity counter of the last packet taken.
    last_cc: u8,
    collecting: bool,
}

/// A fully reassembled section and the packets it came in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Complete {
    section: Vec<u8>,
    packets: Vec<u8>,
}

impl Collector {
    fn reset(&mut self) {
        self.collecting = false;
        self.packets.clear();
        self.section.clear();
        self.missing = 0;
    }

    /// Feeds one packet of this collector's PID. Returns a section when it just completed.
    fn push(&mut self, packet: &[u8; TS_PACKET_SIZE]) -> Option<Complete> {
        // transport_error_indicator or scrambled: not usable.
        if packet[1] & 0x80 != 0 || packet[3] & 0xC0 != 0 {
            self.reset();
            return None;
        }
        let pusi = packet[1] & 0x40 != 0;
        let afc = (packet[3] >> 4) & 0x03;
        let cc = packet[3] & 0x0F;
        if afc & 0x01 == 0 {
            return None; // no payload
        }
        let mut start = 4;
        if afc & 0x02 != 0 {
            start += 1 + usize::from(*packet.get(4)?);
        }
        let payload = packet.get(start..)?;

        if pusi {
            self.reset();
            let pointer = usize::from(*payload.first()?);
            let section = payload.get(1 + pointer..)?;
            // table_id + section_syntax/length: at least 3 bytes in this packet.
            let len = (usize::from(*section.get(1)? & 0x0F) << 8) | usize::from(*section.get(2)?);
            let total = 3 + len;
            if total > MAX_SECTION {
                return None;
            }
            let have = section.len().min(total);
            self.section.extend_from_slice(section.get(..have)?);
            self.packets.extend_from_slice(packet);
            self.missing = total - have;
            self.last_cc = cc;
            self.collecting = true;
        } else if self.collecting {
            if cc != (self.last_cc + 1) & 0x0F {
                self.reset();
                return None;
            }
            let take = payload.len().min(self.missing);
            self.section.extend_from_slice(payload.get(..take)?);
            self.packets.extend_from_slice(packet);
            self.missing -= take;
            self.last_cc = cc;
        } else {
            return None;
        }

        if self.collecting && self.missing == 0 {
            self.collecting = false;
            return Some(Complete {
                section: std::mem::take(&mut self.section),
                packets: std::mem::take(&mut self.packets),
            });
        }
        None
    }
}

/// Watches the packets a stream publishes and keeps a [`PsiSnapshot`] up to date.
#[derive(Debug)]
pub(crate) struct PsiTracker {
    snapshot: Arc<PsiSnapshot>,
    pat_collector: Collector,
    pat: Option<Complete>,
    /// PMT PIDs of the programs in the current PAT, in PAT order, with their collector and
    /// the last complete PMT.
    pmts: Vec<PmtSlot>,
    /// The PIDs of `pmts`: one bit test per published packet decides "not PSI".
    pmt_pids: PidSet,
    /// `(pid, index into pmts)` sorted by PID, for the packets that are on a PMT PID.
    index: Vec<(u16, usize)>,
}

#[derive(Debug)]
struct PmtSlot {
    pid: u16,
    collector: Collector,
    complete: Option<Complete>,
}

impl PsiTracker {
    pub(crate) fn new(snapshot: Arc<PsiSnapshot>) -> Self {
        Self {
            snapshot,
            pat_collector: Collector::default(),
            pat: None,
            pmts: Vec::new(),
            pmt_pids: PidSet::default(),
            index: Vec::new(),
        }
    }

    /// Looks at every packet of a chunk that is about to be published.
    pub(crate) fn observe(&mut self, chunk: &TsChunk) {
        let mut dirty = false;
        for packet in chunk.packets() {
            let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
            if pid == 0 {
                if let Some(done) = self.pat_collector.push(packet) {
                    dirty |= self.on_pat(done);
                }
            } else if self.pmt_pids.contains(pid)
                && let Ok(i) = self.index.binary_search_by_key(&pid, |&(p, _)| p)
                && let Some(&(_, idx)) = self.index.get(i)
                && let Some(slot) = self.pmts.get_mut(idx)
                && let Some(done) = slot.collector.push(packet)
                && done.section.first() == Some(&0x02)
                && slot.complete.as_ref().map(|c| &c.section) != Some(&done.section)
            {
                slot.complete = Some(done);
                dirty = true;
            }
        }
        if dirty {
            self.publish();
        }
    }

    /// Returns true when the PAT changed in a way that matters.
    fn on_pat(&mut self, done: Complete) -> bool {
        // table_id 0 and current_next_indicator 1.
        if done.section.first() != Some(&0x00) || done.section.get(5).is_none_or(|b| b & 1 == 0) {
            return false;
        }
        if self.pat.as_ref().map(|p| &p.section) == Some(&done.section) {
            return false;
        }
        let pids = parse_pmt_pids(&done.section);
        // Keep the collected PMTs of programs that are still in the PAT.
        let mut old = std::mem::take(&mut self.pmts);
        self.pmts = pids
            .into_iter()
            .map(|pid| {
                old.iter().position(|s| s.pid == pid).map_or_else(
                    || PmtSlot {
                        pid,
                        collector: Collector::default(),
                        complete: None,
                    },
                    |i| old.swap_remove(i),
                )
            })
            .collect();
        self.pmt_pids.clear();
        self.index.clear();
        for (i, slot) in self.pmts.iter().enumerate() {
            self.pmt_pids.insert(slot.pid);
            self.index.push((slot.pid, i));
        }
        self.index.sort_unstable_by_key(|&(pid, _)| pid);
        self.pat = Some(done);
        true
    }

    fn publish(&self) {
        let Some(pat) = &self.pat else { return };
        let mut data = pat.packets.clone();
        for slot in &self.pmts {
            if let Some(pmt) = &slot.complete {
                data.extend_from_slice(&pmt.packets);
            }
        }
        self.snapshot.store(Bytes::from(data));
    }
}

/// The PMT PIDs listed in a PAT section (program 0, the NIT, is skipped).
fn parse_pmt_pids(section: &[u8]) -> Vec<u16> {
    // 8 bytes of header, then 4 bytes per program, then the 4-byte CRC.
    let Some(body) = section.get(8..section.len().saturating_sub(4)) else {
        return Vec::new();
    };
    let mut pids: Vec<u16> = Vec::new();
    let mut seen = PidSet::default();
    for entry in body.as_chunks::<4>().0 {
        let program = (u16::from(entry[0]) << 8) | u16::from(entry[1]);
        let pid = (u16::from(entry[2] & 0x1F) << 8) | u16::from(entry[3]);
        // PID 0 is the PAT itself; it is handled before the PMT lookup.
        if program != 0 && pid != 0 && !seen.contains(pid) {
            seen.insert(pid);
            pids.push(pid);
        }
    }
    pids
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::SYNC_BYTE;

    /// One packet carrying `section` on `pid` (single packet, pointer field 0).
    fn section_packet(pid: u16, cc: u8, section: &[u8]) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = 0x40 | ((pid >> 8) & 0x1F) as u8;
        p[2] = (pid & 0xFF) as u8;
        p[3] = 0x10 | (cc & 0x0F);
        p[4] = 0; // pointer_field
        p[5..5 + section.len()].copy_from_slice(section);
        p
    }

    /// A PAT section (CRC bytes are not checked by the tracker).
    fn pat(programs: &[(u16, u16)]) -> Vec<u8> {
        let len = 5 + programs.len() * 4 + 4;
        let mut s = vec![
            0x00,
            0xB0 | ((len >> 8) & 0x0F) as u8,
            (len & 0xFF) as u8,
            0x00,
            0x01,
            0xC1,
            0x00,
            0x00,
        ];
        for (n, pid) in programs {
            s.extend_from_slice(&n.to_be_bytes());
            s.push(0xE0 | ((pid >> 8) & 0x1F) as u8);
            s.push((pid & 0xFF) as u8);
        }
        s.extend_from_slice(&[0, 0, 0, 0]);
        s
    }

    fn pmt(program: u16, tag: u8) -> Vec<u8> {
        let len = 14;
        let mut s = vec![
            0x02,
            0xB0,
            len as u8,
            (program >> 8) as u8,
            program as u8,
            0xC1,
            0x00,
            0x00,
            0xE1,
            0x00,
            0xF0,
            0x00,
        ];
        s.push(tag);
        s.extend_from_slice(&[0, 0, 0, 0]);
        s
    }

    fn chunk_of(packets: &[[u8; TS_PACKET_SIZE]]) -> TsChunk {
        let mut v = Vec::new();
        for p in packets {
            v.extend_from_slice(p);
        }
        TsChunk::new_unchecked(Bytes::from(v), Instant::now())
    }

    #[test]
    fn snapshot_holds_pat_and_pmt_and_follows_changes() {
        let snap = Arc::new(PsiSnapshot::new());
        let mut t = PsiTracker::new(Arc::clone(&snap));
        assert!(snap.packets().is_empty());

        // PAT alone is published; the PMT is added when it arrives.
        t.observe(&chunk_of(&[section_packet(0, 0, &pat(&[(1, 0x100)]))]));
        assert_eq!(snap.packets().len(), TS_PACKET_SIZE);
        t.observe(&chunk_of(&[section_packet(0x100, 0, &pmt(1, 7))]));
        assert_eq!(snap.packets().len(), 2 * TS_PACKET_SIZE);
        assert_eq!(snap.chunks().len(), 1);

        // A repeated, identical PAT changes nothing; a changed PMT replaces the old one.
        t.observe(&chunk_of(&[section_packet(0, 1, &pat(&[(1, 0x100)]))]));
        t.observe(&chunk_of(&[section_packet(0x100, 1, &pmt(1, 9))]));
        let packets = snap.packets();
        assert_eq!(packets.len(), 2 * TS_PACKET_SIZE);
        assert_eq!(packets[TS_PACKET_SIZE + 5 + 12], 9);

        // A new PAT with another PMT PID drops the old PMT.
        t.observe(&chunk_of(&[section_packet(0, 2, &pat(&[(1, 0x200)]))]));
        assert_eq!(snap.packets().len(), TS_PACKET_SIZE);
    }

    #[test]
    fn multi_program_pat_collects_every_pmt() {
        let snap = Arc::new(PsiSnapshot::new());
        let mut t = PsiTracker::new(Arc::clone(&snap));
        t.observe(&chunk_of(&[
            section_packet(0, 0, &pat(&[(0, 0x10), (1, 0x100), (2, 0x101)])),
            section_packet(0x100, 0, &pmt(1, 1)),
            section_packet(0x101, 0, &pmt(2, 2)),
        ]));
        // PAT + both PMTs (the NIT entry for program 0 is skipped).
        assert_eq!(snap.packets().len(), 3 * TS_PACKET_SIZE);
    }

    #[test]
    fn garbage_is_ignored() {
        let snap = Arc::new(PsiSnapshot::new());
        let mut t = PsiTracker::new(Arc::clone(&snap));
        let mut bad = section_packet(0, 0, &pat(&[(1, 0x100)]));
        bad[5] = 0x42; // wrong table id
        t.observe(&chunk_of(&[bad]));
        let mut bad = section_packet(0, 0, &pat(&[(1, 0x100)]));
        bad[6] = 0xBF; // absurd section length
        bad[7] = 0xFF;
        t.observe(&chunk_of(&[bad]));
        assert!(snap.packets().is_empty());
    }

    #[test]
    fn large_mpts_pmts_are_found_through_the_pid_index() {
        let snap = Arc::new(PsiSnapshot::new());
        let mut t = PsiTracker::new(Arc::clone(&snap));
        // A one-packet PAT with 40 programs, PMT PIDs in descending order.
        let programs: Vec<(u16, u16)> = (1..=40).map(|n| (n, 0x1000 - n)).collect();
        t.observe(&chunk_of(&[section_packet(0, 0, &pat(&programs))]));
        assert_eq!(t.index.len(), 40);
        // Elementary-stream packets are rejected by the bitset alone.
        assert!(!t.pmt_pids.contains(0x100));
        let mut cc = 0;
        for &(n, pid) in programs.iter().rev() {
            t.observe(&chunk_of(&[section_packet(pid, cc, &pmt(n, 1))]));
            cc = (cc + 1) & 0x0F;
        }
        assert_eq!(snap.packets().len(), 41 * TS_PACKET_SIZE);
        // PMTs are published in PAT order regardless of arrival order.
        let packets = snap.packets();
        let first_pmt = packets
            .get(TS_PACKET_SIZE..2 * TS_PACKET_SIZE)
            .expect("pmt");
        let pid = (u16::from(first_pmt[1] & 0x1F) << 8) | u16::from(first_pmt[2]);
        assert_eq!(pid, 0x1000 - 1);
    }
}
