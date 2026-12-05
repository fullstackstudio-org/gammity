//! `cc_fix`: continuity counters per output PID.
//!
//! Every output PID has an offset: `out_cc = (in_cc + offset) & 0xF`. In steady state the
//! offset is 0, so errors of the source stay visible (transparent) and duplicates stay
//! duplicates. On an input switch every PID is marked for resync: the first packet with
//! payload of each PID after the switch gets an offset that makes the counter continue from
//! the last output value. The switch also inserts one adaptation-field-only packet with
//! `discontinuity_indicator = 1` on the output PCR PID (it carries no payload, so it does not
//! advance the counter) to tell receivers the time base may jump.
//!
//! A restart of the stream task (hot reload, crash) is handled the same way: the counters of
//! the previous pipeline are carried over through [`crate::StreamCarry`] and the new pipeline
//! starts as if the input had switched. Outputs stay subscribed to the stream bus across the
//! restart, so without this every receiver would see a CC error on every PID (the new
//! carousel starts at 0) and an unflagged gap in the time base.

use std::fmt;

use gammity_ts::TsPacket;
use gammity_ts::packet::{TS_PACKET_SIZE, discontinuity_packet, set_discontinuity};

use crate::analyzer::psi::PidSet;
use crate::batch::TsBatch;
use crate::stream::stages::plan;
use crate::stream::{CarryState, PacketStage, StageCtx};

const UNKNOWN: u8 = 0xFF;

/// The `cc_fix` stage. See the module docs.
pub struct CcFix {
    /// Last counter written on a packet with payload, per output PID (`UNKNOWN` = none yet).
    last_out: Box<[u8; 0x2000]>,
    offset: Box<[u8; 0x2000]>,
    resync: PidSet,
    pending_discontinuity: bool,
    /// The next PCR packet of the output PCR PID gets the `discontinuity_indicator` itself (the
    /// adaptation-only packet tells receivers, this one is what TR 101 290 2.3.b looks at).
    flag_next_pcr: bool,
    /// Flag an input switch with a discontinuity packet (passthrough timestamps).
    switch_discontinuity: bool,
}

impl fmt::Debug for CcFix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CcFix")
            .field("pending_discontinuity", &self.pending_discontinuity)
            .finish_non_exhaustive()
    }
}

impl Default for CcFix {
    fn default() -> Self {
        Self::new()
    }
}

impl CcFix {
    /// Creates the stage.
    pub fn new() -> Self {
        Self {
            last_out: Box::new([UNKNOWN; 0x2000]),
            offset: Box::new([0; 0x2000]),
            resync: PidSet::default(),
            pending_discontinuity: false,
            flag_next_pcr: false,
            switch_discontinuity: true,
        }
    }

    /// Whether an input switch is flagged with a discontinuity packet on the PCR PID (default
    /// true). A restart of the stream task is always flagged: the new pipeline starts on the
    /// input's own clock.
    #[must_use]
    pub fn with_switch_discontinuity(mut self, on: bool) -> Self {
        self.switch_discontinuity = on;
        self
    }

    /// The last output counter of `pid`, if any packet with payload was sent on it.
    pub fn last_cc(&self, pid: u16) -> Option<u8> {
        self.last_out
            .get(usize::from(pid & 0x1FFF))
            .copied()
            .filter(|&c| c != UNKNOWN)
    }

    /// Rewrites the continuity counter of one packet (the per-PID offset rule of the module
    /// docs). For users outside the stage chain, such as the multiplexer.
    pub fn fix_packet(&mut self, p: &mut [u8; TS_PACKET_SIZE]) {
        self.fix(p);
    }

    /// Marks `pid` for resync: its next payload packet continues from the last output counter.
    pub fn resync(&mut self, pid: u16) {
        self.resync.insert(pid);
    }

    /// Marks every PID for resync.
    pub fn resync_all(&mut self) {
        self.resync.fill();
    }

    /// The last output counter per PID (`0xFF` = none), to carry over a restart.
    pub fn last_out(&self) -> Box<[u8; 0x2000]> {
        self.last_out.clone()
    }

    /// Restores counters saved by [`CcFix::last_out`] and marks every PID for resync.
    pub fn restore(&mut self, last: &[u8; 0x2000]) {
        self.last_out.copy_from_slice(last);
        self.resync.fill();
    }

    /// Sets the `discontinuity_indicator` on the first PCR packet of `pcr_pid` after a switch.
    fn flag_pcr(&mut self, p: &mut [u8; TS_PACKET_SIZE], pcr_pid: Option<u16>) {
        if !self.flag_next_pcr || pcr_pid != Some((u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])) {
            return;
        }
        if TsPacket::new(p).pcr().is_some() && set_discontinuity(p, true).unwrap_or(false) {
            self.flag_next_pcr = false;
        }
    }

    fn fix(&mut self, p: &mut [u8; TS_PACKET_SIZE]) {
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        let idx = usize::from(pid);
        let has_payload = p[3] & 0x10 != 0;
        let in_cc = p[3] & 0x0F;
        let last = self.last_out[idx];
        if self.resync.contains(pid) {
            if !has_payload {
                // Before the first payload packet of the new input: repeat the last counter.
                if last != UNKNOWN {
                    p[3] = (p[3] & 0xF0) | last;
                }
                return;
            }
            self.offset[idx] = if last == UNKNOWN {
                0
            } else {
                (last + 1).wrapping_sub(in_cc) & 0x0F
            };
            self.resync.remove(pid);
        }
        let out = (in_cc + self.offset[idx]) & 0x0F;
        p[3] = (p[3] & 0xF0) | out;
        if has_payload {
            self.last_out[idx] = out;
        }
    }
}

impl PacketStage for CcFix {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let pcr_pid = plan(ctx).and_then(|p| p.pcr_pid);
        if self.pending_discontinuity
            && let Some(pcr) = pcr_pid
        {
            let cc = self.last_cc(pcr).unwrap_or(0);
            if let Ok(pkt) = discontinuity_packet(pcr, cc) {
                // The packet already carries its final counter; do not run it through `fix`.
                if batch.insert_packets(0, &pkt).is_ok() {
                    self.pending_discontinuity = false;
                    for p in batch.iter_mut().skip(1) {
                        self.fix(p);
                        self.flag_pcr(p, pcr_pid);
                    }
                    return;
                }
            }
        }
        for p in batch.iter_mut() {
            self.fix(p);
            self.flag_pcr(p, pcr_pid);
        }
    }

    fn on_input_switch(&mut self, ctx: &mut StageCtx) {
        self.resync.fill();
        // A join of two inputs on the same timeline continues the timestamps: nothing to flag.
        let joined = ctx.splice.as_ref().is_some_and(|s| s.join.is_some());
        self.pending_discontinuity = self.switch_discontinuity && !joined;
        self.flag_next_pcr = self.pending_discontinuity;
    }

    fn resume(&mut self, carry: &CarryState, _ctx: &mut StageCtx) {
        if let Some(last) = &carry.cc_last_out {
            self.last_out.copy_from_slice(&last[..]);
            self.resync.fill();
            self.pending_discontinuity = true;
            self.flag_next_pcr = true;
        }
    }

    fn suspend(&mut self, carry: &mut CarryState) {
        match &mut carry.cc_last_out {
            Some(saved) => saved.copy_from_slice(&self.last_out[..]),
            None => carry.cc_last_out = Some(self.last_out.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::stages::{PidTable, ProgramPlan, PsiMode};
    use gammity_ts::TsPacket;
    use gammity_ts::packet::SYNC_BYTE;
    use std::sync::Arc;
    use tokio::time::Instant;

    fn pkt(pid: u16, cc: u8) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | cc;
        p
    }

    fn ctx() -> StageCtx {
        let mut c = StageCtx::new(Instant::now(), 0);
        c.program = Some(Arc::new(ProgramPlan {
            generation: 1,
            mode: PsiMode::Passthrough,
            table: PidTable::identity(),
            input: None,
            output: None,
            pcr_pid: Some(0x100),
            input_service: None,
            ca_mode: crate::stream::stages::CaMode::Pass,
            ca: None,
            ca_pids: Vec::new(),
        }));
        c
    }

    fn run(stage: &mut CcFix, ctx: &mut StageCtx, pkts: &[(u16, u8)]) -> Vec<(u16, u8, bool)> {
        let mut b = TsBatch::new();
        for &(pid, cc) in pkts {
            b.extend_from_packets(&pkt(pid, cc)).expect("aligned");
        }
        stage.process(&mut b, ctx);
        b.iter()
            .map(|p| {
                let t = TsPacket::new(p);
                (t.pid(), t.cc(), t.discontinuity())
            })
            .collect()
    }

    #[test]
    fn transparent_until_switch_then_continuous() {
        let mut s = CcFix::new();
        let mut c = ctx();
        // Steady state: unchanged, source errors stay visible.
        assert_eq!(
            run(
                &mut s,
                &mut c,
                &[(0x100, 3), (0x100, 4), (0x101, 9), (0x101, 11)]
            ),
            vec![
                (0x100, 3, false),
                (0x100, 4, false),
                (0x101, 9, false),
                (0x101, 11, false)
            ]
        );
        s.on_input_switch(&mut c);
        // New input starts at other counters; output continues, PCR PID gets a discontinuity
        // packet first that repeats the last counter.
        assert_eq!(
            run(
                &mut s,
                &mut c,
                &[(0x100, 14), (0x101, 0), (0x100, 15), (0x101, 1)]
            ),
            vec![
                (0x100, 4, true),
                (0x100, 5, false),
                (0x101, 12, false),
                (0x100, 6, false),
                (0x101, 13, false)
            ]
        );
        // Afterwards the offset sticks.
        assert_eq!(run(&mut s, &mut c, &[(0x100, 0)]), vec![(0x100, 7, false)]);
    }

    fn pcr_pkt(pid: u16, cc: u8) -> [u8; TS_PACKET_SIZE] {
        let mut p = pkt(pid, cc);
        p[3] = 0x30 | cc;
        p[4] = 7;
        p[5] = 0x10;
        p[6..12].copy_from_slice(&[0, 0, 0, 1, 0x7E, 0]);
        p
    }

    #[test]
    fn the_first_pcr_packet_after_a_switch_carries_the_indicator_itself() {
        let mut s = CcFix::new();
        let mut c = ctx();
        s.on_input_switch(&mut c);
        let mut b = TsBatch::new();
        for p in [pkt(0x100, 1), pcr_pkt(0x100, 2), pcr_pkt(0x100, 3)] {
            b.extend_from_packets(&p).expect("aligned");
        }
        s.process(&mut b, &mut c);
        let flags: Vec<(bool, bool)> = b
            .iter()
            .map(|p| {
                let t = TsPacket::new(p);
                (t.pcr().is_some(), t.discontinuity())
            })
            .collect();
        // The adaptation-only packet, the payload packet, the first PCR packet (flagged), the
        // next PCR packet (not).
        assert_eq!(
            flags,
            vec![(false, true), (false, false), (true, true), (true, false)]
        );
    }
}
