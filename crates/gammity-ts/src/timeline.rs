//! Timestamp continuity: folds jumps of the PCR/PTS/DTS timeline into one continuous timeline.
//!
//! A consumer that keeps the source timestamps (ffmpeg with `-copyts`) stalls when the clock of
//! its input jumps: a looping file that starts over, an upstream encoder that restarts, a
//! failover to another feed inside the stream. [`TimelineRewriter`] sits in front of such a
//! consumer and rewrites the timestamps so the timeline it sees never jumps:
//!
//! - It tracks the PCR of every PCR PID (adaptation field) and the PTS/DTS of every elementary
//!   PID (PES header). The timeline a PES stream is checked on is its DTS (its PTS when there is
//!   no DTS), which is monotonic even with B-frames.
//! - Every output timestamp is `input + offset` (33-bit, wrap aware). There is ONE offset for
//!   the whole stream, not one per PID, so the distance between audio, video and PCR is kept.
//! - A sample is a jump when its output lands more than [`BACKWARD_LIMIT`] before or more than
//!   [`FORWARD_LIMIT`] after where its stream was expected to continue. A PES stream is
//!   expected at its last output plus the time the PCR advanced since then, so a sparse stream
//!   (subtitles that come once a minute) is not taken for a jump. A PCR carried in a packet
//!   with `discontinuity_indicator` set is a jump unless it lands just after the previous PCR
//!   (within [`BACKWARD_LIMIT`]): the flag lowers the backward threshold to zero.
//! - On a jump the offset is chosen so the sample lands right after its stream's last output
//!   plus one sample duration (the last regular step of that stream), and every following
//!   sample of every PID is shifted with the new offset. Later PIDs that jumped at the same
//!   source event then already land continuously and do not fold again. When the first sample
//!   of another stream after a fold still lands at or before that stream's own last output
//!   (audio that ran a little longer than the video before a loop), the offset is moved on so
//!   it continues too; the streams already past the fold only see a small gap forward.
//! - A natural wrap of the 33-bit clock is not a jump: distances are taken the short way
//!   around the wrap.
//! - `discontinuity_indicator` is cleared on output: after the rewrite there is no
//!   discontinuity left for the consumer to see.
//!
//! Packets that cannot be parsed (no sync byte, `transport_error_indicator`, an invalid
//! adaptation field, a scrambled payload, a PES header that does not fit the packet) keep their
//! timestamps; the rewriter never panics on arbitrary input. OPCR, ESCR and timestamps inside
//! payloads (SCTE-35 splice times, for example) are not touched.

use std::collections::HashMap;

use crate::packet::{PID_NULL, TS_PACKET_SIZE, TsPacket, set_discontinuity, set_pcr};
use crate::pcr::{PCR_WRAP, Pcr};
use crate::pes::{PesHeader, encode_timestamp};

/// Size of the 33-bit PTS/DTS space (90 kHz ticks).
const TS_WRAP: u64 = 1 << 33;

/// 27 MHz ticks per 90 kHz tick.
const TICKS_PER_90K: u64 = 300;

/// A sample that lands more than this before where its stream was expected (27 MHz ticks,
/// 1 s) is a jump.
pub const BACKWARD_LIMIT: u64 = 27_000_000;

/// A sample that lands more than this after where its stream was expected (27 MHz ticks,
/// 10 s) is a jump.
pub const FORWARD_LIMIT: u64 = 270_000_000;

/// Sample duration assumed for a stream before two regular samples were seen (40 ms).
const DEFAULT_STEP: u64 = 1_080_000;

/// Longest step that counts as a regular sample duration (1 s).
const MAX_STEP: u64 = BACKWARD_LIMIT;

/// Offset of the PTS field from the start of a PES packet.
const PTS_AT: usize = 9;

/// Offset of the DTS field from the start of a PES packet.
const DTS_AT: usize = 14;

/// `a - b` on the 27 MHz circle, the short way around (positive: `a` is later).
fn signed(a: u64, b: u64) -> i64 {
    let d = (a % PCR_WRAP + PCR_WRAP - b % PCR_WRAP) % PCR_WRAP;
    // PCR_WRAP < 2^42, so both values fit in an i64.
    if d > PCR_WRAP / 2 {
        d as i64 - PCR_WRAP as i64
    } else {
        d as i64
    }
}

/// Whether a sample `d` ticks after its expected position is a jump.
fn is_jump(d: i64, flagged: bool) -> bool {
    // The limits are far below i64::MAX.
    let (back, fwd) = (BACKWARD_LIMIT as i64, FORWARD_LIMIT as i64);
    d < -back || d > fwd || (flagged && !(d > 0 && d <= back))
}

/// What is known about one timeline (the PCR of a PID, or the DTS/PTS of a PID).
#[derive(Debug, Clone, Copy)]
struct Clock {
    /// Last input timestamp, 27 MHz.
    last_in: u64,
    /// Last output timestamp, 27 MHz.
    last_out: u64,
    /// Last regular distance between two samples, 27 MHz.
    step: u64,
    /// The program reference (latest PCR output) when the last sample was taken.
    ref_at: Option<u64>,
    /// Folds done when the last sample was taken.
    epoch: u64,
}

#[derive(Debug, Default)]
struct PidState {
    pcr: Option<Clock>,
    pes: Option<Clock>,
    /// A `discontinuity_indicator` was seen and no PCR consumed it yet.
    flagged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pcr,
    Pes,
}

/// The changes to make to one packet.
#[derive(Debug, Default)]
struct Edit {
    clear_discontinuity: bool,
    pcr: Option<Pcr>,
    /// Offset of the PES packet in the TS packet.
    pes_at: usize,
    pts: Option<u64>,
    dts: Option<u64>,
}

impl Edit {
    fn is_empty(&self) -> bool {
        !self.clear_discontinuity && self.pcr.is_none() && self.pts.is_none() && self.dts.is_none()
    }

    fn apply(&self, packet: &mut [u8]) {
        if self.clear_discontinuity {
            let _ = set_discontinuity(packet, false);
        }
        if let Some(pcr) = self.pcr {
            let _ = set_pcr(packet, pcr);
        }
        for (at, ts) in [(PTS_AT, self.pts), (DTS_AT, self.dts)] {
            let Some(ts) = ts else { continue };
            let at = self.pes_at + at;
            if let Some(field) = packet.get_mut(at..at + 5) {
                // Keep the 4-bit prefix ('0010', '0011' or '0001') of the original field.
                let prefix = field[0] >> 4;
                field.copy_from_slice(&encode_timestamp(prefix, ts));
            }
        }
    }
}

/// Rewrites PCR, PTS and DTS so the timeline never jumps; see the module docs.
#[derive(Debug, Default)]
pub struct TimelineRewriter {
    /// Offset added to every timestamp, 90 kHz ticks modulo 2^33.
    offset: u64,
    pids: HashMap<u16, PidState>,
    /// Latest PCR output, 27 MHz (the program reference).
    reference: Option<u64>,
    jumps: u64,
}

impl TimelineRewriter {
    /// A rewriter with offset zero: until the first jump every packet passes unchanged.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Jumps folded so far.
    #[must_use]
    pub fn jumps(&self) -> u64 {
        self.jumps
    }

    /// The current offset in 90 kHz ticks (modulo 2^33).
    #[must_use]
    pub fn offset_90khz(&self) -> u64 {
        self.offset
    }

    /// Rewrites the whole packets of `data`. Returns `None` when nothing had to change (the
    /// caller can pass its buffer on without copying), else a rewritten copy. Bytes after the
    /// last whole packet are copied unchanged.
    #[must_use]
    pub fn rewrite(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let mut out: Option<Vec<u8>> = None;
        for (i, packet) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
            let edit = self.plan(packet);
            if edit.is_empty() {
                continue;
            }
            let buf = out.get_or_insert_with(|| data.to_vec());
            let at = i * TS_PACKET_SIZE;
            if let Some(p) = buf.get_mut(at..at + TS_PACKET_SIZE) {
                edit.apply(p);
            }
        }
        out
    }

    /// Rewrites one packet in place; returns whether it changed.
    pub fn process_packet(&mut self, packet: &mut [u8]) -> bool {
        let edit = self.plan(packet);
        if edit.is_empty() {
            return false;
        }
        edit.apply(packet);
        true
    }

    /// Looks at one packet, updates the state and says what to change.
    fn plan(&mut self, packet: &[u8]) -> Edit {
        let mut edit = Edit::default();
        let Some(view) = TsPacket::from_slice(packet) else {
            return edit;
        };
        if !view.has_sync() || view.tei() || view.pid() == PID_NULL {
            return edit;
        }
        let pid = view.pid();
        let af = view.adaptation_field();
        if af.is_some_and(|a| a.discontinuity()) {
            self.pids.entry(pid).or_default().flagged = true;
            edit.clear_discontinuity = true;
        }
        if let Some(pcr) = af.and_then(|a| a.pcr()) {
            let input = pcr.to_27mhz() % PCR_WRAP;
            let out = self.sample(pid, Kind::Pcr, input);
            if out != input {
                edit.pcr = Some(Pcr::from_27mhz(out));
            }
        }
        if view.pusi()
            && !view.is_scrambled()
            && let Some(payload) = view.payload()
            && let Ok(header) = PesHeader::parse(payload)
            && let Some(pts) = header.pts
        {
            let clock = header.dts.unwrap_or(pts) & (TS_WRAP - 1);
            self.sample(pid, Kind::Pes, clock * TICKS_PER_90K);
            if self.offset != 0 {
                edit.pes_at = TS_PACKET_SIZE - payload.len();
                edit.pts = Some((pts + self.offset) % TS_WRAP);
                edit.dts = header.dts.map(|dts| (dts + self.offset) % TS_WRAP);
            }
        }
        edit
    }

    /// Takes one sample of a timeline (27 MHz input) and returns its output; folds a jump.
    fn sample(&mut self, pid: u16, kind: Kind, input: u64) -> u64 {
        let reference = self.reference;
        let epoch = self.jumps;
        let shifted = |offset: u64| (input + offset * TICKS_PER_90K) % PCR_WRAP;
        let mut out = shifted(self.offset);
        let state = self.pids.entry(pid).or_default();
        let flagged = kind == Kind::Pcr && state.flagged;
        let slot = match kind {
            Kind::Pcr => &mut state.pcr,
            Kind::Pes => &mut state.pes,
        };
        // Where the sample should land, if it jumped (or must be nudged).
        let mut target = None;
        let mut nudge = false;
        match slot {
            Some(clock) => {
                // How far the program clock moved since the last sample; `None` when that
                // cannot be told (the first PCR came after this stream's last sample).
                let elapsed = match (kind, reference, clock.ref_at) {
                    (Kind::Pes, Some(now), Some(then)) => {
                        Some(signed(now, then).max(0).unsigned_abs())
                    }
                    (Kind::Pes, Some(_), None) => None,
                    _ => Some(0),
                };
                let expected = elapsed.map(|e| (clock.last_out + e) % PCR_WRAP);
                if let Some(expected) = expected
                    && is_jump(signed(out, expected), flagged)
                {
                    target = Some((expected + clock.step) % PCR_WRAP);
                } else if clock.epoch != epoch && signed(out, clock.last_out) <= 0 {
                    // The first sample of this stream since a fold that another stream
                    // triggered lands at or before its own last output (audio that ran longer
                    // than the video before a loop): move the offset on so it continues; the
                    // other streams only get a small gap forward.
                    target = Some((clock.last_out + clock.step) % PCR_WRAP);
                    nudge = true;
                } else {
                    let step = signed(input, clock.last_in);
                    if step > 0 && step.unsigned_abs() <= MAX_STEP {
                        clock.step = step.unsigned_abs();
                    }
                }
            }
            None => {
                // A new PCR PID is checked against the PCR of the rest of the stream.
                if kind == Kind::Pcr
                    && let Some(now) = reference
                    && is_jump(signed(out, now), flagged)
                {
                    target = Some((now + DEFAULT_STEP) % PCR_WRAP);
                }
            }
        }
        if let Some(target) = target {
            let delta = (target + PCR_WRAP - input) % PCR_WRAP;
            // Round up so the sample lands at or just after the target.
            self.offset = delta.div_ceil(TICKS_PER_90K) % TS_WRAP;
            if !nudge {
                self.jumps += 1;
            }
            out = shifted(self.offset);
        }
        let state = self.pids.entry(pid).or_default();
        let slot = match kind {
            Kind::Pcr => &mut state.pcr,
            Kind::Pes => &mut state.pes,
        };
        let step = slot.map_or(DEFAULT_STEP, |c| c.step);
        *slot = Some(Clock {
            last_in: input,
            last_out: out,
            step,
            ref_at: reference,
            epoch: self.jumps,
        });
        if kind == Kind::Pcr {
            state.flagged = false;
            self.reference = Some(out);
        }
        if target.is_some() && !nudge {
            // One source event, one fold: flags on other PIDs belong to the same event.
            for s in self.pids.values_mut() {
                s.flagged = false;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

    use super::*;
    use crate::pes::encode_timestamp;
    use proptest::prelude::*;

    const SECOND: u64 = 90_000;

    /// A packet on `pid` with an adaptation field carrying `pcr` (90 kHz base) and an optional
    /// discontinuity flag.
    fn pcr_packet(pid: u16, pcr: u64, disc: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8 & 0x1F;
        p[2] = pid as u8;
        p[3] = 0x20;
        p[4] = 183;
        p[5] = 0x10 | if disc { 0x80 } else { 0 };
        p[6..12].copy_from_slice(
            &Pcr {
                base: pcr % TS_WRAP,
                extension: 0,
            }
            .to_bytes(),
        );
        p
    }

    /// A packet starting a PES on `pid` with `pts` and an optional `dts`.
    fn pes_packet(pid: u16, pts: u64, dts: Option<u64>) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x40 | ((pid >> 8) as u8 & 0x1F);
        p[2] = pid as u8;
        p[3] = 0x10;
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80];
        match dts {
            Some(dts) => {
                pes.extend([0xC0, 10]);
                pes.extend(encode_timestamp(0b0011, pts % TS_WRAP));
                pes.extend(encode_timestamp(0b0001, dts % TS_WRAP));
            }
            None => {
                pes.extend([0x80, 5]);
                pes.extend(encode_timestamp(0b0010, pts % TS_WRAP));
            }
        }
        p[4..4 + pes.len()].copy_from_slice(&pes);
        p
    }

    fn pcr_of(p: &[u8]) -> u64 {
        TsPacket::from_slice(p).unwrap().pcr().unwrap().base
    }

    fn pes_of(p: &[u8]) -> (u64, Option<u64>) {
        let h = PesHeader::parse(TsPacket::from_slice(p).unwrap().payload().unwrap()).unwrap();
        (h.pts.unwrap(), h.dts)
    }

    fn run(rw: &mut TimelineRewriter, mut p: [u8; TS_PACKET_SIZE]) -> [u8; TS_PACKET_SIZE] {
        rw.process_packet(&mut p);
        p
    }

    /// Feeds `frames` 40 ms steps of PCR (pid 0x100) and video (pid 0x100, DTS = PCR + 0.5 s)
    /// and audio (pid 0x101, PTS = PCR + 0.6 s) starting at `start`; returns the outputs as
    /// (pcr, video dts, audio pts) per step.
    fn feed(
        rw: &mut TimelineRewriter,
        start: u64,
        frames: u64,
        disc_first: bool,
    ) -> Vec<(u64, u64, u64)> {
        (0..frames)
            .map(|i| {
                let t = start + i * 3600;
                let pcr = pcr_of(&run(rw, pcr_packet(0x100, t, disc_first && i == 0)));
                let (_, dts) = pes_of(&run(rw, pes_packet(0x100, t + 52_200, Some(t + 45_000))));
                let (apts, _) = pes_of(&run(rw, pes_packet(0x101, t + 54_000, None)));
                (pcr, dts.unwrap(), apts)
            })
            .collect()
    }

    fn assert_continuous(out: &[(u64, u64, u64)]) {
        for w in out.windows(2) {
            for (a, b) in [(w[0].0, w[1].0), (w[0].1, w[1].1), (w[0].2, w[1].2)] {
                let d = signed(b * 300, a * 300);
                assert!(d > 0 && d <= 27_000_000, "not continuous: {a} -> {b}");
            }
        }
    }

    #[test]
    fn a_continuous_stream_passes_without_copying() {
        let mut rw = TimelineRewriter::new();
        let mut data = Vec::new();
        for i in 0..50u64 {
            data.extend(pcr_packet(0x100, 1000 + i * 3600, false));
            data.extend(pes_packet(
                0x100,
                50_000 + i * 3600,
                Some(46_000 + i * 3600),
            ));
        }
        assert!(rw.rewrite(&data).is_none());
        assert_eq!(rw.jumps(), 0);
    }

    #[test]
    fn a_backward_jump_is_folded() {
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, 10 * SECOND, 50, false);
        out.extend(feed(&mut rw, 3 * SECOND, 50, false));
        assert_eq!(rw.jumps(), 1);
        assert_continuous(&out);
        // Right after the last output plus one frame.
        assert_eq!(out[50].0, out[49].0 + 3600);
    }

    #[test]
    fn a_forward_jump_beyond_the_limit_is_folded_and_a_small_one_is_kept() {
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, 0, 20, false);
        out.extend(feed(
            &mut rw,
            out.len() as u64 * 3600 + 5 * SECOND,
            20,
            false,
        ));
        assert_eq!(rw.jumps(), 0, "a 5 s gap is within the limit");
        assert_eq!(out[20].0, 20 * 3600 + 5 * SECOND);
        out.extend(feed(&mut rw, 3600 * SECOND, 20, false));
        assert_eq!(rw.jumps(), 1);
        assert_eq!(out[40].0, out[39].0 + 3600);
    }

    #[test]
    fn the_discontinuity_flag_folds_a_small_backward_jump_and_is_cleared() {
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, 10 * SECOND, 20, false);
        // Half a second back: below the threshold, but flagged.
        let p = run(
            &mut rw,
            pcr_packet(0x100, 10 * SECOND + 19 * 3600 - SECOND / 2, true),
        );
        assert!(!TsPacket::from_slice(&p).unwrap().discontinuity());
        assert_eq!(rw.jumps(), 1);
        assert_eq!(pcr_of(&p), out[19].0 + 3600);
        out.extend(feed(
            &mut rw,
            10 * SECOND + 20 * 3600 - SECOND / 2,
            20,
            false,
        ));
        assert_continuous(&out);
        assert_eq!(rw.jumps(), 1);
    }

    #[test]
    fn a_flag_on_a_continuous_pcr_changes_nothing_but_the_flag() {
        let mut rw = TimelineRewriter::new();
        feed(&mut rw, 0, 10, false);
        let input = pcr_packet(0x100, 10 * 3600, true);
        let p = run(&mut rw, input);
        assert_eq!(rw.jumps(), 0);
        assert_eq!(pcr_of(&p), 10 * 3600);
        assert_eq!(p[5], input[5] & 0x7F);
    }

    #[test]
    fn a_33_bit_wrap_is_not_a_jump() {
        let mut rw = TimelineRewriter::new();
        let out = feed(&mut rw, TS_WRAP - 25 * 3600, 50, false);
        assert_eq!(rw.jumps(), 0);
        assert!(out[49].0 < out[0].0, "the clock wrapped");
        let mut data = Vec::new();
        for i in 0..50u64 {
            data.extend(pcr_packet(0x100, TS_WRAP - 25 * 3600 + i * 3600, false));
        }
        assert!(TimelineRewriter::new().rewrite(&data).is_none());
    }

    #[test]
    fn pcr_pts_and_dts_move_together_and_b_frames_keep_their_order() {
        let mut rw = TimelineRewriter::new();
        feed(&mut rw, 20 * SECOND, 10, false);
        // Jump back; a B-frame stream: PTS - DTS varies, DTS increases.
        let base = 2 * SECOND;
        let pcr = pcr_of(&run(&mut rw, pcr_packet(0x100, base, false)));
        let shift = (pcr + TS_WRAP - base) % TS_WRAP;
        for (i, reorder) in [(0u64, 7200u64), (1, 18_000), (2, 3600), (3, 3600)] {
            let dts = base + 45_000 + i * 3600;
            let (pts_out, dts_out) =
                pes_of(&run(&mut rw, pes_packet(0x100, dts + reorder, Some(dts))));
            assert_eq!(dts_out.unwrap(), (dts + shift) % TS_WRAP);
            assert_eq!(pts_out - dts_out.unwrap(), reorder, "PTS - DTS kept");
        }
        assert_eq!(rw.jumps(), 1);
    }

    #[test]
    fn all_pids_share_one_offset() {
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, 100 * SECOND, 30, false);
        out.extend(feed(&mut rw, 7 * SECOND, 30, false));
        assert_eq!(
            rw.jumps(),
            1,
            "the other PIDs land continuously after the first fold"
        );
        let after = out[30];
        // Same distances as in the source: video DTS 0.5 s and audio 0.6 s after the PCR.
        assert_eq!(after.1 - after.0, 45_000);
        assert_eq!(after.2 - after.0, 54_000);
        assert_continuous(&out);
    }

    #[test]
    fn audio_that_ran_longer_than_the_video_does_not_go_back_after_a_fold() {
        let mut rw = TimelineRewriter::new();
        let out = feed(&mut rw, 40 * SECOND, 10, false);
        // The audio of the old pass ran 0.3 s past the video: its last PTS is far ahead.
        let (last_audio, _) = pes_of(&run(
            &mut rw,
            pes_packet(0x101, 40 * SECOND + 9 * 3600 + 54_000 + 27_000, None),
        ));
        let loop_start = 2 * SECOND;
        let pcr = pcr_of(&run(&mut rw, pcr_packet(0x100, loop_start, true)));
        assert_eq!(pcr, out[9].0 + 3600);
        let (audio, _) = pes_of(&run(&mut rw, pes_packet(0x101, loop_start + 54_000, None)));
        assert!(signed(audio * 300, last_audio * 300) > 0, "audio went back");
        assert_eq!(rw.jumps(), 1, "a nudge is not another jump");
        let (_, dts) = pes_of(&run(
            &mut rw,
            pes_packet(0x100, loop_start + 52_200, Some(loop_start + 45_000)),
        ));
        assert!(signed(dts.unwrap() * 300, out[9].1 * 300) > 0);
    }

    #[test]
    fn a_video_jump_seen_before_the_pcr_is_folded_once() {
        let mut rw = TimelineRewriter::new();
        let out = feed(&mut rw, 50 * SECOND, 10, false);
        let (_, dts) = pes_of(&run(&mut rw, pes_packet(0x100, 107_200, Some(100_000))));
        assert_eq!(rw.jumps(), 1);
        assert_eq!(dts.unwrap(), out[9].1 + 3600);
        let pcr = pcr_of(&run(
            &mut rw,
            pcr_packet(0x100, 100_000 - 45_000 + 3600, false),
        ));
        assert_eq!(rw.jumps(), 1);
        assert!(signed(pcr * 300, out[9].0 * 300) > 0);
    }

    #[test]
    fn a_sparse_stream_is_not_taken_for_a_jump() {
        let mut rw = TimelineRewriter::new();
        // Subtitle PES on 0x102 once, then a minute of PCR, then the next subtitle.
        run(&mut rw, pes_packet(0x102, SECOND, None));
        for i in 0..1500u64 {
            run(&mut rw, pcr_packet(0x100, i * 3600, false));
        }
        let (pts, _) = pes_of(&run(&mut rw, pes_packet(0x102, 61 * SECOND, None)));
        assert_eq!(rw.jumps(), 0);
        assert_eq!(pts, 61 * SECOND);
    }

    #[test]
    fn malformed_packets_are_untouched() {
        let mut rw = TimelineRewriter::new();
        feed(&mut rw, 30 * SECOND, 5, false);
        feed(&mut rw, SECOND, 5, false);
        assert_ne!(rw.offset_90khz(), 0);
        let mut cases = Vec::new();
        let mut no_sync = pcr_packet(0x100, 5, true);
        no_sync[0] = 0x46;
        cases.push(no_sync);
        let mut tei = pes_packet(0x100, 5, None);
        tei[1] |= 0x80;
        cases.push(tei);
        let mut scrambled = pes_packet(0x100, 5, None);
        scrambled[3] |= 0xC0;
        cases.push(scrambled);
        let mut bad_af = pcr_packet(0x100, 5, true);
        bad_af[4] = 190;
        cases.push(bad_af);
        let mut bad_pes = pes_packet(0x100, 5, Some(4));
        bad_pes[4 + 8] = 200; // PES_header_data_length beyond the packet
        cases.push(bad_pes);
        let mut bad_flags = pes_packet(0x100, 5, None);
        bad_flags[4 + 7] = 0x40; // PTS_DTS_flags '01'
        cases.push(bad_flags);
        for case in cases {
            let mut p = case;
            assert!(!rw.process_packet(&mut p));
            assert_eq!(p, case);
        }
    }

    #[test]
    fn trailing_bytes_are_kept() {
        let mut rw = TimelineRewriter::new();
        feed(&mut rw, 30 * SECOND, 5, false);
        let mut data = pcr_packet(0x100, SECOND, false).to_vec();
        data.extend([1, 2, 3]);
        let out = rw.rewrite(&data).unwrap();
        assert_eq!(out.len(), data.len());
        assert_eq!(&out[188..], &[1, 2, 3]);
    }

    /// One segment of a generated stream: where its clock starts, how many 40 ms steps it has,
    /// and whether its first PCR is flagged.
    fn segments() -> impl Strategy<Value = Vec<(u64, u64, bool)>> {
        prop::collection::vec((0..TS_WRAP, 1..40u64, any::<bool>()), 1..8)
    }

    /// Feeds the generated segments and checks that every output timeline moves forward.
    fn monotonic_across(segs: &[(u64, u64, bool)]) -> Result<(), String> {
        let mut rw = TimelineRewriter::new();
        let mut out: Vec<(u64, u64, u64)> = Vec::new();
        for &(start, frames, flag) in segs {
            // An unflagged PCR that lands at most BACKWARD_LIMIT before the previous PCR
            // output is not a jump (see the module docs), so the generator flags it. The
            // distance is the one the rewriter sees: the new start under the current offset
            // against the last PCR output.
            let back = BACKWARD_LIMIT as i64;
            let landing = (start + rw.offset_90khz()) % TS_WRAP;
            let small_back = out
                .last()
                .is_some_and(|l| (-back..=0).contains(&signed(landing * 300, l.0 * 300)));
            out.extend(feed(&mut rw, start, frames, flag || small_back));
        }
        for w in out.windows(2) {
            for (a, b) in [(w[0].0, w[1].0), (w[0].1, w[1].1), (w[0].2, w[1].2)] {
                if signed(b * 300, a * 300) <= 0 {
                    return Err(format!("not monotonic: {a} -> {b}"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_one_second_step_back_after_a_fold_is_flagged_by_the_generator() {
        // Found by `output_is_monotonic_across_arbitrary_jumps`: a fold, then a segment whose
        // first PCR lands exactly 1 s before the previous output.
        let segs = [
            (0, 1, false),
            (6_193_427_665, 19, false),
            (6_193_402_465, 1, false),
        ];
        monotonic_across(&segs).unwrap();
    }

    #[test]
    fn the_backward_limit_is_exclusive() {
        // Exactly 1 s back without a flag is kept (the contract); one tick more is a jump.
        let mut rw = TimelineRewriter::new();
        let out = feed(&mut rw, 10 * SECOND, 5, false);
        let last = out[4].0;
        assert_eq!(
            pcr_of(&run(&mut rw, pcr_packet(0x100, last - SECOND, false))),
            last - SECOND
        );
        assert_eq!(rw.jumps(), 0);
        let mut rw = TimelineRewriter::new();
        feed(&mut rw, 10 * SECOND, 5, false);
        let p = run(&mut rw, pcr_packet(0x100, last - SECOND - 1, false));
        assert_eq!(rw.jumps(), 1);
        assert_eq!(pcr_of(&p), last + 3600);
    }

    #[test]
    fn jumps_of_half_the_clock_and_more_are_folded() {
        // 2^32 ticks is the boundary of the short-way distance: taken forward. Beyond it the
        // distance flips to backward. Both are far beyond the limits and fold.
        for jump in [TS_WRAP / 2, TS_WRAP / 2 + 1, TS_WRAP / 2 - 1, 6_193_427_665] {
            let mut rw = TimelineRewriter::new();
            let mut out = feed(&mut rw, 5 * SECOND, 10, false);
            out.extend(feed(
                &mut rw,
                (5 * SECOND + 9 * 3600 + jump) % TS_WRAP,
                10,
                false,
            ));
            assert_eq!(rw.jumps(), 1, "jump {jump}");
            assert_eq!(out[10].0, out[9].0 + 3600, "jump {jump}");
            assert_continuous(&out);
        }
    }

    #[test]
    fn jumps_across_the_wrap_are_measured_the_short_way() {
        // Starting just before the wrap: 5 s back crosses no wrap, 20 s forward crosses it.
        let start = TS_WRAP - 2 * SECOND;
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, start, 10, false);
        out.extend(feed(&mut rw, (start + 20 * SECOND) % TS_WRAP, 10, false));
        assert_eq!(rw.jumps(), 1, "20 s forward over the wrap is a jump");
        assert_continuous(&out);
        // After the wrap, a jump back across it (to before the wrap) is backward.
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, SECOND, 10, false);
        out.extend(feed(&mut rw, TS_WRAP - 5 * SECOND, 10, false));
        assert_eq!(rw.jumps(), 1, "5 s back over the wrap is a jump");
        assert_eq!(out[10].0, out[9].0 + 3600);
        assert_continuous(&out);
        // Folded outputs that cross the wrap themselves stay continuous.
        let mut rw = TimelineRewriter::new();
        let mut out = feed(&mut rw, TS_WRAP - 5 * 3600, 5, false);
        out.extend(feed(&mut rw, 30 * SECOND, 20, false));
        assert_eq!(rw.jumps(), 1);
        assert!(out[24].0 < out[0].0, "the output wrapped");
        assert_continuous(&out);
    }

    #[test]
    fn the_pcr_extension_is_kept_and_pcr_moves_with_pts() {
        let mut rw = TimelineRewriter::new();
        feed(&mut rw, 50 * SECOND, 5, false);
        let mut p = pcr_packet(0x100, 2 * SECOND, false);
        p[6..12].copy_from_slice(
            &Pcr {
                base: 2 * SECOND,
                extension: 123,
            }
            .to_bytes(),
        );
        let p = run(&mut rw, p);
        let pcr = TsPacket::from_slice(&p).unwrap().pcr().unwrap();
        assert_eq!(pcr.extension, 123);
        let shift = (pcr.base + TS_WRAP - 2 * SECOND) % TS_WRAP;
        assert_eq!(shift, rw.offset_90khz());
        let (pts, _) = pes_of(&run(&mut rw, pes_packet(0x101, 2 * SECOND + 54_000, None)));
        assert_eq!(pts, (2 * SECOND + 54_000 + shift) % TS_WRAP);
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(data in prop::collection::vec(any::<u8>(), 0..2000),
                                       syncs in prop::collection::vec(any::<bool>(), 11)) {
            let mut data = data;
            for (i, s) in syncs.iter().enumerate() {
                if *s && i * 188 < data.len() {
                    data[i * 188] = 0x47;
                }
            }
            let mut rw = TimelineRewriter::new();
            let first = rw.rewrite(&data);
            let _ = rw.rewrite(first.as_deref().unwrap_or(&data));
            if let Some(out) = first {
                prop_assert_eq!(out.len(), data.len());
            }
        }

        #[test]
        fn output_is_monotonic_across_arbitrary_jumps(segs in segments()) {
            if let Err(e) = monotonic_across(&segs) {
                prop_assert!(false, "{}", e);
            }
        }
    }
}
