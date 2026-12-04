//! One continuous transport stream for a single reader whose source changes underneath it:
//! a viewer connection that is switched from one stream to another (the notice stream of the
//! per-viewer limit).
//!
//! [`SourceSwitch`] sits between the sources and the reader. Before a switch it only watches
//! (and keeps the timeline continuous, see [`TimelineRewriter`]); after [`SourceSwitch::switch`]
//! the packets of the new source are rewritten so a player that knows nothing of the switch
//! takes them as the same stream going on:
//!
//! - **Continuity counters** continue per PID: the first packet of a PID after the switch gets
//!   the counter after the last one sent on that PID, and the following packets keep their
//!   distance (a repeated packet stays a repeat).
//! - **PAT and PMT versions** change: a player ignores a table whose `version_number` it has
//!   already seen, so a section (PAT, or a PMT) of the new source whose version equals the
//!   last one sent for that PID and table is given the next version (the CRC is recomputed).
//!   Only sections that start and end in one packet are touched (PAT and PMT nearly always
//!   do).
//! - **Timestamps** continue: the [`TimelineRewriter`] folds the jump of PCR, PTS and DTS at
//!   the switch into one timeline.
//!
//! Pure: no I/O, no clock reads; never panics on arbitrary input.

use std::collections::HashMap;

use crate::crc::crc32_mpeg2;
use crate::packet::{PID_NULL, SYNC_BYTE, TS_PACKET_SIZE};
use crate::timeline::TimelineRewriter;

const TABLE_PAT: u8 = 0x00;
const TABLE_PMT: u8 = 0x02;

#[derive(Debug, Default, Clone, Copy)]
struct CcState {
    /// The last counter sent on the PID.
    last_out: Option<u8>,
    /// Added (mod 16) to the counters of the current source.
    delta: u8,
    /// The switch generation `delta` belongs to.
    generation: u32,
}

/// Rewrites a reader's packets across source switches; see the module docs.
#[derive(Debug, Default)]
pub struct SourceSwitch {
    timeline: TimelineRewriter,
    cc: HashMap<u16, CcState>,
    /// The last version sent per (PID, table id).
    versions: HashMap<(u16, u8), u8>,
    /// The version offset of the current source per (PID, table id), fixed at its first
    /// section after the switch.
    version_offset: HashMap<(u16, u8), u8>,
    generation: u32,
}

impl SourceSwitch {
    /// A switch with nothing seen yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The packets from now on come from another source.
    pub fn switch(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.version_offset.clear();
    }

    /// How many timeline jumps were folded so far.
    #[must_use]
    pub fn jumps(&self) -> u64 {
        self.timeline.jumps()
    }

    /// Rewrites the whole packets of `data` in place. Bytes after the last whole packet are
    /// left alone.
    pub fn process(&mut self, data: &mut [u8]) {
        for packet in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            self.packet(packet);
        }
    }

    fn packet(&mut self, p: &mut [u8; TS_PACKET_SIZE]) {
        if p[0] != SYNC_BYTE || p[1] & 0x80 != 0 {
            return;
        }
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == PID_NULL {
            return;
        }
        self.continuity(pid, p);
        self.tables(pid, p);
        self.timeline.process_packet(p);
    }

    fn continuity(&mut self, pid: u16, p: &mut [u8; TS_PACKET_SIZE]) {
        let generation = self.generation;
        let state = self.cc.entry(pid).or_default();
        let cc = p[3] & 0x0F;
        if state.generation != generation {
            state.generation = generation;
            state.delta = match state.last_out {
                Some(last) => (last.wrapping_add(1).wrapping_sub(cc)) & 0x0F,
                None => 0,
            };
        }
        let out = cc.wrapping_add(state.delta) & 0x0F;
        p[3] = (p[3] & 0xF0) | out;
        state.last_out = Some(out);
    }

    fn tables(&mut self, pid: u16, p: &mut [u8; TS_PACKET_SIZE]) {
        // A section that starts in this packet: payload_unit_start, payload present.
        if p[1] & 0x40 == 0 || p[3] & 0x10 == 0 {
            return;
        }
        let mut at = 4;
        if p[3] & 0x20 != 0 {
            at += 1 + usize::from(p[4]);
        }
        let Some(&pointer) = p.get(at) else {
            return;
        };
        let start = at + 1 + usize::from(pointer);
        let Some(head) = p.get(start..start + 8) else {
            return;
        };
        let table = head[0];
        if !(table == TABLE_PAT && pid == 0 || table == TABLE_PMT) {
            return;
        }
        let len = 3 + ((usize::from(head[1] & 0x0F) << 8) | usize::from(head[2]));
        if len < 12 || start + len > TS_PACKET_SIZE {
            return;
        }
        let key = (pid, table);
        let version = (head[5] >> 1) & 0x1F;
        let offset = match self.version_offset.get(&key) {
            Some(o) => *o,
            None if self.generation == 0 => 0,
            None => {
                // The first section of this table from the new source: change the version
                // when the reader would otherwise take it for the old table.
                let o = u8::from(self.versions.get(&key) == Some(&version));
                self.version_offset.insert(key, o);
                o
            }
        };
        let out = (version + offset) & 0x1F;
        self.versions.insert(key, out);
        if out == version {
            return;
        }
        p[start + 5] = (p[start + 5] & 0xC1) | (out << 1);
        let crc = crc32_mpeg2(&p[start..start + len - 4]);
        p[start + len - 4..start + len].copy_from_slice(&crc.to_be_bytes());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A PAT with one programme whose PMT is on `pmt_pid`, version `version`.
    fn pat(cc: u8, version: u8, pmt_pid: u16) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[..4].copy_from_slice(&[SYNC_BYTE, 0x40, 0x00, 0x10 | cc]);
        let section = [
            0x00,
            0xB0,
            0x0D,
            0x00,
            0x01,
            0xC1 | (version << 1),
            0x00,
            0x00,
            0x00,
            0x01,
            0xE0 | (pmt_pid >> 8) as u8,
            pmt_pid as u8,
        ];
        p[4] = 0;
        p[5..17].copy_from_slice(&section);
        let crc = crc32_mpeg2(&section);
        p[17..21].copy_from_slice(&crc.to_be_bytes());
        p
    }

    fn payload(pid: u16, cc: u8) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0u8; TS_PACKET_SIZE];
        p[..4].copy_from_slice(&[SYNC_BYTE, (pid >> 8) as u8, pid as u8, 0x10 | cc]);
        p
    }

    fn version_of(p: &[u8]) -> u8 {
        (p[10] >> 1) & 0x1F
    }

    fn crc_ok(p: &[u8]) -> bool {
        crc32_mpeg2(&p[5..21]) == 0
    }

    #[test]
    fn nothing_changes_before_a_switch() {
        let mut s = SourceSwitch::new();
        let mut data = [pat(3, 4, 0x100), payload(0x101, 7)].concat();
        let before = data.clone();
        s.process(&mut data);
        assert_eq!(data, before);
    }

    #[test]
    fn counters_and_table_versions_continue_after_a_switch() {
        let mut s = SourceSwitch::new();
        let mut old = [pat(5, 0, 0x100), payload(0x101, 9), payload(0x101, 10)].concat();
        s.process(&mut old);
        s.switch();
        // The new source: the same PIDs, the same PAT version, other counters.
        let mut new = [
            pat(2, 0, 0x100),
            payload(0x101, 3),
            payload(0x101, 3),
            payload(0x101, 4),
            payload(0x102, 8),
        ]
        .concat();
        s.process(&mut new);
        let packets: Vec<&[u8]> = new.chunks(TS_PACKET_SIZE).collect();
        assert_eq!(packets[0][3] & 0x0F, 6, "PAT counter continues");
        assert_eq!(version_of(packets[0]), 1, "PAT version changes");
        assert!(crc_ok(packets[0]), "CRC recomputed");
        assert_eq!(packets[1][3] & 0x0F, 11);
        assert_eq!(packets[2][3] & 0x0F, 11, "a repeat stays a repeat");
        assert_eq!(packets[3][3] & 0x0F, 12);
        assert_eq!(
            packets[4][3] & 0x0F,
            8,
            "a PID never sent before keeps its counter"
        );
        // Later sections of the new source keep the changed version.
        let mut again = pat(3, 0, 0x100).to_vec();
        s.process(&mut again);
        assert_eq!(version_of(&again), 1);
        assert_eq!(again[3] & 0x0F, 7);
    }

    #[test]
    fn a_new_version_is_left_alone() {
        let mut s = SourceSwitch::new();
        let mut old = pat(0, 3, 0x100).to_vec();
        s.process(&mut old);
        s.switch();
        let mut new = pat(0, 7, 0x200).to_vec();
        let before = new[5..].to_vec();
        s.process(&mut new);
        assert_eq!(new[5..], before[..], "only the counter changes");
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let mut s = SourceSwitch::new();
        s.switch();
        let mut junk: Vec<u8> = (0..4000u32).map(|i| (i * 7919 % 251) as u8).collect();
        for i in (0..junk.len()).step_by(TS_PACKET_SIZE) {
            junk[i] = SYNC_BYTE;
        }
        s.process(&mut junk);
    }
}
