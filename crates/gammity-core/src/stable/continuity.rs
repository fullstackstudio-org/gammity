//! Keeps the played-out stream continuous across source switches, skips and clock jumps.
//!
//! - Continuity counters: after a [`Boundary`] (another source, or a jump) every PID continues
//!   counting where the output left off: a per-PID offset is fixed at the first packet of the
//!   PID after the boundary and added to the counters from then on (packets without payload
//!   repeat the last counter, as the standard requires).
//! - Timestamps: on a jump the first PCR of every PCR PID after the boundary is flagged with
//!   the `discontinuity_indicator`, and [`TimelineRewriter`] folds the jump so PCR, PTS and DTS
//!   continue without a step (it also clears the flag again). A switch between two sources
//!   whose timestamps line up needs no rewrite and gets none. PCR never steps backwards.

use gammity_ts::TimelineRewriter;
use gammity_ts::packet::{
    AdaptationFieldControl, PID_NULL, TS_PACKET_SIZE, TsPacket, set_cc, set_discontinuity,
};

use super::buffer::Boundary;

const PID_COUNT: usize = 8192;
const UNSET: u8 = 0xFF;

/// See the module documentation.
#[derive(Debug)]
pub struct Continuity {
    /// Counter the next payload packet of each PID must carry.
    next: Box<[u8; PID_COUNT]>,
    /// Counter offset of each PID since the last boundary.
    offset: Box<[u8; PID_COUNT]>,
    /// PIDs whose PCR still has to be flagged after a jump.
    flag: Box<[bool; PID_COUNT]>,
    /// Whether any boundary was seen (before the first one nothing is rewritten).
    rewriting: bool,
    flag_pending: bool,
    timeline: TimelineRewriter,
}

impl Default for Continuity {
    fn default() -> Self {
        Self::new()
    }
}

impl Continuity {
    /// A stage that passes everything unchanged until the first boundary.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next: Box::new([UNSET; PID_COUNT]),
            offset: Box::new([0; PID_COUNT]),
            flag: Box::new([false; PID_COUNT]),
            rewriting: false,
            flag_pending: false,
            timeline: TimelineRewriter::new(),
        }
    }

    /// Clock jumps folded so far.
    #[must_use]
    pub fn jumps(&self) -> u64 {
        self.timeline.jumps()
    }

    /// The packets after this point start a new unit.
    pub fn boundary(&mut self, b: Boundary) {
        if b.switch || b.jump {
            self.rewriting = true;
            self.offset.fill(UNSET);
        }
        if b.jump {
            self.flag.fill(true);
            self.flag_pending = true;
        }
    }

    /// Processes the packets of `data` in place.
    pub fn process(&mut self, data: &mut [u8]) {
        for packet in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            self.packet(packet);
            self.timeline.process_packet(packet);
        }
    }

    fn packet(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) {
        let view = TsPacket::new(packet);
        if !view.has_sync() {
            return;
        }
        let pid = usize::from(view.pid());
        if pid == usize::from(PID_NULL) {
            return;
        }
        let (cc, has_payload, has_pcr, afc) = (
            view.cc(),
            view.has_payload(),
            view.pcr().is_some(),
            view.afc(),
        );
        if self.flag_pending && has_pcr && self.flag[pid] {
            self.flag[pid] = false;
            let _ = set_discontinuity(packet, true);
        }
        if afc == AdaptationFieldControl::Reserved {
            return;
        }
        let mut out = cc;
        if self.rewriting {
            if self.offset[pid] == UNSET {
                let expected = match self.next[pid] {
                    UNSET => cc,
                    n if has_payload => n,
                    n => (n + 15) & 0x0F,
                };
                self.offset[pid] = expected.wrapping_sub(cc) & 0x0F;
            }
            let offset = self.offset[pid];
            if offset != 0 {
                out = (cc + offset) & 0x0F;
                let _ = set_cc(packet, out);
            }
        }
        // A packet without payload repeats the counter of the last payload packet, so the
        // next payload packet continues from it either way.
        self.next[pid] = (out + 1) & 0x0F;
    }
}
