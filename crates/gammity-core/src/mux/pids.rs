//! PID blocks per service (MUX-AD-6).
//!
//! In `auto` mode every service owns one block of `pids.block` PIDs. Inside a block:
//! `+0` PMT, then four groups that scale with the block size (`f = block / 16`):
//! video `+1 .. +2f`, audio `+2f .. +8f`, subtitles and teletext `+8f .. +12f`, everything
//! else (a dedicated PCR PID, data) `+12f .. +16f`. For a block of 16 that is `+1` video,
//! `+2..+7` audio, `+8..+11` subtitles/teletext and `+12..+15` other.
//!
//! - [`allocate`] places automatic blocks the way the config validator counts them: on
//!   `start + k * block`, skipping candidates that overlap a taken block, never reaching the
//!   ECM/EMM range from 0x1F00.
//! - [`StickyMap`] keeps the input PID -> block offset mapping of one service: a PID that
//!   stays in the PMT keeps its output PID whatever else changes; a PID that disappears frees
//!   its slot; a new PID takes the lowest free slot of its group. A stream that does not fit
//!   its group is left out (`pid_block_exhausted`).
//! - [`PidOwners`] records which service sends on every output PID; the multiplexer refuses a
//!   plan that would make two services share one (in `preserve` mode that is the
//!   `pid_conflict` of the later service).

use gammity_ts::packet::PID_NULL;
use gammity_ts::{PmtStream, StreamKind};

use crate::analyzer::psi::PidSet;
use crate::stream::stages::InputProgram;
use crate::stream::stages::layout::{LaidOutStream, Layout};

/// First PID a service may use (0x0000..=0x001F are PSI/SI and reserved).
pub const FIRST_SERVICE_PID: u16 = 0x0020;

/// First PID of the range kept for ECM/EMM (0x1F00..=0x1FFE); services never use it.
pub const AUX_PID_START: u16 = 0x1F00;

/// Whether a service may send on `pid`.
#[must_use]
pub fn usable_service_pid(pid: u16) -> bool {
    (FIRST_SERVICE_PID..AUX_PID_START).contains(&pid)
}

/// A block of PIDs owned by one service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PidBlock {
    /// First PID (the PMT).
    pub base: u16,
    /// Number of PIDs: 16, 32 or 64.
    pub size: u16,
}

impl PidBlock {
    /// One past the last PID.
    #[must_use]
    pub fn end(self) -> u32 {
        u32::from(self.base) + u32::from(self.size)
    }

    /// Whether `pid` is in the block.
    #[must_use]
    pub fn contains(self, pid: u16) -> bool {
        (u32::from(self.base)..self.end()).contains(&u32::from(pid))
    }

    /// Whether the blocks share a PID.
    #[must_use]
    pub fn overlaps(self, other: PidBlock) -> bool {
        u32::from(self.base) < other.end() && u32::from(other.base) < self.end()
    }

    /// Whether the whole block is usable by a service.
    #[must_use]
    pub fn is_usable(self) -> bool {
        self.base >= FIRST_SERVICE_PID && self.end() <= u32::from(AUX_PID_START)
    }

    /// The PMT PID of the block.
    #[must_use]
    pub fn pmt_pid(self) -> u16 {
        self.base
    }
}

/// The lowest automatic block `start + k * size` that overlaps none of `taken`.
#[must_use]
pub fn allocate(start: u16, size: u16, taken: &[PidBlock]) -> Option<PidBlock> {
    if size == 0 {
        return None;
    }
    let mut base = u32::from(start.max(FIRST_SERVICE_PID));
    while base + u32::from(size) <= u32::from(AUX_PID_START) {
        let candidate = PidBlock {
            base: u16::try_from(base).ok()?,
            size,
        };
        if !taken.iter().any(|t| t.overlaps(candidate)) {
            return Some(candidate);
        }
        base += u32::from(size);
    }
    None
}

/// A group of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Video,
    Audio,
    Subtitle,
    Other,
}

impl Group {
    fn of(kind: StreamKind) -> Self {
        match kind {
            StreamKind::Video => Self::Video,
            StreamKind::Audio => Self::Audio,
            StreamKind::Subtitle | StreamKind::Teletext => Self::Subtitle,
            StreamKind::Data => Self::Other,
        }
    }

    /// Offsets of the group in a block of `size` PIDs.
    fn offsets(self, size: u16) -> std::ops::Range<u16> {
        let f = (size / 16).max(1);
        match self {
            Self::Video => 1..2 * f,
            Self::Audio => 2 * f..8 * f,
            Self::Subtitle => 8 * f..12 * f,
            Self::Other => 12 * f..16 * f,
        }
    }
}

/// The sticky input PID -> block offset mapping of one service. See the module docs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StickyMap {
    /// `(input PID, offset in the block)`.
    entries: Vec<(u16, u16)>,
}

impl StickyMap {
    /// An empty mapping.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets every mapping.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The block offset of `input_pid`, if mapped.
    #[must_use]
    pub fn offset(&self, input_pid: u16) -> Option<u16> {
        self.entries
            .iter()
            .find(|(p, _)| *p == input_pid)
            .map(|(_, o)| *o)
    }

    fn free_in(&self, group: Group, size: u16) -> Option<u16> {
        group
            .offsets(size)
            .find(|o| !self.entries.iter().any(|(_, used)| used == o))
    }

    /// Updates the mapping for `input` and lays the program out in `block`. Returns the
    /// layout and the number of streams that did not fit their group.
    pub fn layout(&mut self, block: PidBlock, input: &InputProgram) -> (Layout, u32) {
        let pmt = &input.pmt;
        let pcr = (pmt.pcr_pid != PID_NULL).then_some(pmt.pcr_pid);
        // Free the slots of PIDs that left the program.
        self.entries
            .retain(|(p, _)| pmt.streams.iter().any(|s| s.pid == *p) || Some(*p) == pcr);
        let mut exhausted = 0u32;
        for s in &pmt.streams {
            if self.offset(s.pid).is_some() {
                continue;
            }
            match self.free_in(Group::of(PmtStream::kind(s)), block.size) {
                Some(o) => self.entries.push((s.pid, o)),
                None => exhausted += 1,
            }
        }
        // The PCR carrier must have a PID even when it is not a mapped stream.
        if let Some(p) = pcr
            && self.offset(p).is_none()
        {
            match self.free_in(Group::Other, block.size) {
                Some(o) => self.entries.push((p, o)),
                None => {
                    // Give the slot of the last "other" stream to the clock.
                    let other = Group::Other.offsets(block.size);
                    if let Some(i) = self.entries.iter().rposition(|(_, o)| other.contains(o))
                        && let Some(entry) = self.entries.get_mut(i)
                    {
                        entry.0 = p;
                        exhausted += 1;
                    }
                }
            }
        }

        let mut passing = PidSet::default();
        let mut streams = Vec::with_capacity(pmt.streams.len());
        for (index, s) in pmt.streams.iter().enumerate() {
            if let Some(o) = self.offset(s.pid) {
                passing.insert(s.pid);
                streams.push(LaidOutStream {
                    index,
                    input_pid: s.pid,
                    output_pid: block.base + o,
                });
            }
        }
        let pcr_pid = pcr.and_then(|p| {
            passing.insert(p);
            if streams.iter().any(|s| s.input_pid == p) {
                None
            } else {
                self.offset(p).map(|o| block.base + o)
            }
        });
        (
            Layout {
                streams,
                pmt_pid: block.pmt_pid(),
                passing,
                explicit: Vec::new(),
                pcr_pid,
            },
            exhausted,
        )
    }
}

/// Which service sends on each output PID.
#[derive(Clone)]
pub struct PidOwners(Box<[u32; 0x2000]>);

impl std::fmt::Debug for PidOwners {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let used = self.0.iter().filter(|o| **o != 0).count();
        f.debug_struct("PidOwners").field("used", &used).finish()
    }
}

impl Default for PidOwners {
    fn default() -> Self {
        Self(Box::new([0; 0x2000]))
    }
}

impl PidOwners {
    /// The service that owns `pid`.
    #[must_use]
    pub fn owner(&self, pid: u16) -> Option<u16> {
        let v = *self.0.get(usize::from(pid & 0x1FFF))?;
        (v != 0).then(|| u16::try_from(v - 1).unwrap_or_default())
    }

    /// Records `service` as the owner of `pid`.
    pub fn claim(&mut self, pid: u16, service: u16) {
        if let Some(v) = self.0.get_mut(usize::from(pid & 0x1FFF)) {
            *v = u32::from(service) + 1;
        }
    }

    /// Releases `pid` if `service` owns it.
    pub fn release(&mut self, pid: u16, service: u16) {
        if self.owner(pid) == Some(service)
            && let Some(v) = self.0.get_mut(usize::from(pid & 0x1FFF))
        {
            *v = 0;
        }
    }

    /// The PIDs owned by `service`.
    pub fn owned_by(&self, service: u16) -> impl Iterator<Item = u16> + '_ {
        (0u16..0x2000).filter(move |&p| self.owner(p) == Some(service))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::{Descriptor, Pmt};

    fn stream(pid: u16, stream_type: u8) -> PmtStream {
        PmtStream {
            stream_type,
            pid,
            descriptors: Vec::<Descriptor>::new(),
        }
    }

    fn program(pcr: u16, streams: Vec<PmtStream>) -> InputProgram {
        InputProgram {
            transport_stream_id: 1,
            pmt_pid: 0x1000,
            pmt: Pmt {
                program_number: 1,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: pcr,
                program_descriptors: Vec::new(),
                streams,
            },
        }
    }

    fn outs(l: &Layout) -> Vec<(u16, u16)> {
        l.streams
            .iter()
            .map(|s| (s.input_pid, s.output_pid))
            .collect()
    }

    #[test]
    fn allocation_matches_validator() {
        let explicit = PidBlock {
            base: 0x108,
            size: 16,
        };
        // 0x100 overlaps the explicit block at 0x108, so the first automatic one is 0x120.
        assert_eq!(
            allocate(0x100, 16, &[explicit]),
            Some(PidBlock {
                base: 0x120,
                size: 16
            })
        );
        assert_eq!(allocate(0x1EF8, 16, &[]), None);
        assert_eq!(
            allocate(0x1EF0, 16, &[]),
            Some(PidBlock {
                base: 0x1EF0,
                size: 16
            })
        );
    }

    #[test]
    fn groups_and_stickiness() {
        let block = PidBlock {
            base: 0x200,
            size: 16,
        };
        let mut m = StickyMap::new();
        // video 0x100 (PCR), audio 0x101, 0x102, teletext-ish data 0x103 (private), sub
        let p = program(
            0x100,
            vec![
                stream(0x100, 0x1B),
                stream(0x101, 0x0F),
                stream(0x102, 0x03),
            ],
        );
        let (l, ex) = m.layout(block, &p);
        assert_eq!(ex, 0);
        assert_eq!(
            outs(&l),
            vec![(0x100, 0x201), (0x101, 0x202), (0x102, 0x203)]
        );
        assert_eq!(l.pmt_pid, 0x200);
        assert_eq!(l.pcr_pid, None);
        // Audio 0x101 leaves, 0x104 comes: 0x102 keeps 0x203, 0x104 takes the freed 0x202.
        let p = program(
            0x100,
            vec![
                stream(0x100, 0x1B),
                stream(0x102, 0x03),
                stream(0x104, 0x0F),
            ],
        );
        let (l, _) = m.layout(block, &p);
        assert_eq!(
            outs(&l),
            vec![(0x100, 0x201), (0x102, 0x203), (0x104, 0x202)]
        );
        // A dedicated PCR PID goes to the "other" group.
        let p = program(0x1FF, vec![stream(0x100, 0x1B)]);
        let (l, _) = m.layout(block, &p);
        assert_eq!(l.pcr_pid, Some(0x20C));
    }

    #[test]
    fn exhausted_group_drops_streams() {
        let block = PidBlock {
            base: 0x200,
            size: 16,
        };
        let mut m = StickyMap::new();
        let audio: Vec<PmtStream> = (0..8).map(|i| stream(0x110 + i, 0x0F)).collect();
        let (l, ex) = m.layout(block, &program(0x110, audio));
        assert_eq!(ex, 2);
        assert_eq!(l.streams.len(), 6);
        // Larger blocks scale the groups.
        let mut m = StickyMap::new();
        let audio: Vec<PmtStream> = (0..8).map(|i| stream(0x110 + i, 0x0F)).collect();
        let (l, ex) = m.layout(
            PidBlock {
                base: 0x200,
                size: 32,
            },
            &program(0x110, audio),
        );
        assert_eq!(ex, 0);
        assert_eq!(l.streams.first().map(|s| s.output_pid), Some(0x204));
    }

    #[test]
    fn owners() {
        let mut o = PidOwners::default();
        o.claim(0x100, 0);
        o.claim(0x101, 7);
        assert_eq!(o.owner(0x100), Some(0));
        assert_eq!(o.owner(0x101), Some(7));
        o.release(0x101, 0);
        assert_eq!(o.owner(0x101), Some(7));
        o.release(0x101, 7);
        assert_eq!(o.owner(0x101), None);
        assert_eq!(o.owned_by(0).collect::<Vec<_>>(), vec![0x100]);
    }
}
