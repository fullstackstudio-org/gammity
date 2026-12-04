//! Keeps the played-out stream continuous across source switches, skips and clock jumps.
//!
//! - Continuity counters: the output counter of every PID always continues. Whenever the
//!   counter of the incoming packets breaks (another source, a skipped GOP, a reconnect, a lost
//!   segment), the offset of that PID is chosen anew so the output goes on where it left off
//!   (packets without payload repeat the last counter, as the standard requires). This does not
//!   depend on where exactly the break is: the PAT, PMT and audio of a new segment may come
//!   before the packet where the clock jump was noticed.
//! - Timestamps: at a jump [`Boundary`] (the exact packet where the source does not continue)
//!   the next PCR of every PCR PID is flagged with the `discontinuity_indicator`, and
//!   [`TimelineRewriter`] folds the jump so PCR, PTS and DTS continue without a step (it also
//!   clears the flag again). A switch between sources whose timestamps line up needs no rewrite
//!   and gets none. PCR never steps backwards.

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
    /// Last counter of each PID as it came in.
    last_in: Box<[u8; PID_COUNT]>,
    /// Last counter of each PID as it went out.
    last_out: Box<[u8; PID_COUNT]>,
    /// Counter offset of each PID.
    offset: Box<[u8; PID_COUNT]>,
    /// PIDs whose PCR still has to be flagged after a jump.
    flag: Box<[bool; PID_COUNT]>,
    flag_pending: bool,
    repairs: u64,
    timeline: TimelineRewriter,
}

impl Default for Continuity {
    fn default() -> Self {
        Self::new()
    }
}

impl Continuity {
    /// A stage that passes a continuous stream unchanged.
    #[must_use]
    pub fn new() -> Self {
        Self {
            last_in: Box::new([UNSET; PID_COUNT]),
            last_out: Box::new([UNSET; PID_COUNT]),
            offset: Box::new([0; PID_COUNT]),
            flag: Box::new([false; PID_COUNT]),
            flag_pending: false,
            repairs: 0,
            timeline: TimelineRewriter::new(),
        }
    }

    /// Clock jumps folded so far.
    #[must_use]
    pub fn jumps(&self) -> u64 {
        self.timeline.jumps()
    }

    /// Counter breaks of the incoming packets that were renumbered.
    #[must_use]
    pub fn repairs(&self) -> u64 {
        self.repairs
    }

    /// The PIDs that carry SCTE-35 cues: their `pts_adjustment` follows every fold of the
    /// timestamps, so splice times stay on the pictures they name.
    pub fn set_scte35_pids(&mut self, pids: &[u16]) {
        self.timeline.set_scte35_pids(pids);
    }

    /// Prepares a copy of a packet that went out before (a PAT or PMT repeated during an
    /// output gap): it gets the next output counter of its PID, and the packets that follow
    /// continue after it. Returns false (nothing to do) when nothing went out on the PID yet.
    pub fn repeat(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        let pid = usize::from(TsPacket::new(packet).pid());
        let last_out = self.last_out[pid];
        if last_out == UNSET {
            return false;
        }
        let out = (last_out + 1) & 0x0F;
        let _ = set_cc(packet, out);
        self.last_out[pid] = out;
        self.offset[pid] = (self.offset[pid] + 1) & 0x0F;
        true
    }

    /// The packets after this point start a new unit (or follow a jump).
    pub fn boundary(&mut self, b: Boundary) {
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
        let last_in = std::mem::replace(&mut self.last_in[pid], cc);
        let last_out = self.last_out[pid];
        if last_in != UNSET && last_out != UNSET {
            let continues = if has_payload {
                cc == (last_in + 1) & 0x0F || cc == last_in
            } else {
                cc == last_in
            };
            if !continues {
                let want = if has_payload {
                    (last_out + 1) & 0x0F
                } else {
                    last_out
                };
                self.offset[pid] = want.wrapping_sub(cc) & 0x0F;
                self.repairs += 1;
            }
        }
        let out = (cc + self.offset[pid]) & 0x0F;
        if out != cc {
            let _ = set_cc(packet, out);
        }
        self.last_out[pid] = out;
    }
}
