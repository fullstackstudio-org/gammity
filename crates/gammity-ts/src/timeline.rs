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
//!   When a stream jumped alone (the PCR went on without a jump), the PCR lands ahead by the
//!   fold afterwards; that move of the reference is not counted as elapsed time for the
//!   samples taken between the fold and that PCR, so they do not fold again.
//! - A natural wrap of the 33-bit clock is not a jump: distances are taken the short way
//!   around the wrap.
//! - `discontinuity_indicator` is cleared on output: after the rewrite there is no
//!   discontinuity left for the consumer to see.
//!
//! Packets that cannot be parsed (no sync byte, `transport_error_indicator`, an invalid
//! adaptation field, a scrambled payload, a PES header that does not fit the packet) keep their
//! timestamps; the rewriter never panics on arbitrary input. OPCR, ESCR and timestamps inside
//! payloads are not touched, with one exception: the SCTE-35 sections of the PIDs given to
//! [`TimelineRewriter::set_scte35_pids`]. A cue carries splice times on the timeline of its
//! source, so when the video is shifted by the offset the cue must be too: the offset in effect
//! when the section starts is added to its `pts_adjustment` (33-bit, modulo 2^33, outside the
//! encrypted part, so encrypted sections work as well) and the `CRC_32` is recomputed. Sections
//! over several packets and several sections in one packet are handled; a section is left alone
//! when the offset is zero, when the first 9 bytes of it do not fit its first packet, or when it
//! is not a `splice_info_section`.

use std::collections::HashMap;

use crate::crc::{crc32_mpeg2, crc32_mpeg2_update};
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

/// `table_id` of a SCTE-35 `splice_info_section`.
const SPLICE_TABLE_ID: u8 = 0xFC;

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
    /// How much further the offset of `last_out` had moved than the offset `ref_at` was
    /// taken with (27 MHz, signed): non-zero for a sample taken after a fold and before the
    /// next PCR.
    ref_lag: i64,
    /// The offset (90 kHz) `last_out` was taken with.
    offset_at: u64,
    /// PCR samples, and PCR samples whose input jumped, when the last sample was taken.
    pcr_samples: u64,
    pcr_input_jumps: u64,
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

/// Where a SCTE-35 PID is in its sections.
#[derive(Debug, Default)]
struct CueState {
    last_cc: Option<u8>,
    /// Inside a section that continues in the next packet.
    active: bool,
    /// The section is being rewritten (`pts_adjustment` shifted, CRC recomputed).
    modify: bool,
    /// Bytes of the section seen, and its total length.
    idx: usize,
    len: usize,
    /// CRC of the (rewritten) section bytes so far.
    crc: u32,
}

impl CueState {
    /// Consumes the section bytes of `p[*cur..end]`; rewrites the CRC bytes when they are in
    /// that range. Returns whether the packet changed.
    fn feed(&mut self, p: &mut [u8], cur: &mut usize, end: usize) -> bool {
        let n = (self.len - self.idx).min(end.saturating_sub(*cur));
        let data_n = (self.len - 4).saturating_sub(self.idx).min(n);
        let mut changed = false;
        if self.modify {
            if let Some(data) = p.get(*cur..*cur + data_n) {
                self.crc = crc32_mpeg2_update(self.crc, data);
            }
            let crc = self.crc.to_be_bytes();
            for k in data_n..n {
                let j = self.idx + k - (self.len - 4);
                if let (Some(b), Some(c)) = (p.get_mut(*cur + k), crc.get(j)) {
                    changed |= *b != *c;
                    *b = *c;
                }
            }
            changed |= data_n > 0;
        }
        self.idx += n;
        *cur += n;
        if self.idx >= self.len {
            self.active = false;
        }
        changed
    }
}

/// Rewrites PCR, PTS and DTS so the timeline never jumps; see the module docs.
#[derive(Debug, Default)]
pub struct TimelineRewriter {
    /// SCTE-35 PIDs whose sections follow the offset.
    cues: HashMap<u16, CueState>,
    /// Offset added to every timestamp, 90 kHz ticks modulo 2^33.
    offset: u64,
    pids: HashMap<u16, PidState>,
    /// Latest PCR output, 27 MHz (the program reference).
    reference: Option<u64>,
    /// The offset `reference` was taken with (90 kHz).
    reference_offset: u64,
    /// PCR samples taken, and how many of them jumped in the input.
    pcr_samples: u64,
    pcr_input_jumps: u64,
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

    /// The PIDs that carry SCTE-35 sections (from the PMT of the source): their cues follow
    /// the offset, see the module docs. Replaces the earlier set.
    pub fn set_scte35_pids(&mut self, pids: &[u16]) {
        self.cues.retain(|pid, _| pids.contains(pid));
        for &pid in pids {
            self.cues.entry(pid).or_default();
        }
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
            let mut cue = *packet;
            let cue_changed = self.scte35_packet(&mut cue);
            if edit.is_empty() && !cue_changed {
                continue;
            }
            let buf = out.get_or_insert_with(|| data.to_vec());
            let at = i * TS_PACKET_SIZE;
            if let Some(p) = buf.get_mut(at..at + TS_PACKET_SIZE) {
                if cue_changed {
                    p.copy_from_slice(&cue);
                }
                edit.apply(p);
            }
        }
        out
    }

    /// Rewrites one packet in place; returns whether it changed.
    pub fn process_packet(&mut self, packet: &mut [u8]) -> bool {
        let edit = self.plan(packet);
        let cue_changed = self.scte35_packet(packet);
        if edit.is_empty() {
            return cue_changed;
        }
        edit.apply(packet);
        true
    }

    /// Shifts the SCTE-35 sections of a packet on a cue PID by the current offset; returns
    /// whether the packet changed. Must run after `plan`, which may have folded a jump.
    fn scte35_packet(&mut self, packet: &mut [u8]) -> bool {
        if self.cues.is_empty() {
            return false;
        }
        let Some(view) = TsPacket::from_slice(packet) else {
            return false;
        };
        if !view.has_sync() {
            return false;
        }
        let (pid, pusi, cc) = (view.pid(), view.pusi(), view.cc());
        let bad = view.tei() || view.is_scrambled();
        let start = view.payload().map(|p| TS_PACKET_SIZE - p.len());
        let offset = self.offset;
        let Some(st) = self.cues.get_mut(&pid) else {
            return false;
        };
        let Some(start) = start.filter(|_| !bad) else {
            if bad {
                st.active = false;
            }
            return false;
        };
        if let Some(last) = st.last_cc {
            if cc == last {
                return false; // a duplicate
            }
            if cc != (last + 1) & 0x0F {
                st.active = false;
            }
        }
        st.last_cc = Some(cc);
        let mut cur = start;
        let mut changed = false;
        if pusi {
            let Some(&pointer) = packet.get(start) else {
                return false;
            };
            let tail_end = (start + 1 + usize::from(pointer)).min(TS_PACKET_SIZE);
            if st.active {
                let mut at = start + 1;
                changed |= st.feed(packet, &mut at, tail_end);
                // The section should have ended before the next one starts.
                st.active = false;
            }
            cur = tail_end;
        } else if !st.active {
            return false;
        }
        while cur < TS_PACKET_SIZE {
            if st.active {
                changed |= st.feed(packet, &mut cur, TS_PACKET_SIZE);
                continue;
            }
            // A section starts here only after a pointer field.
            if !pusi || packet[cur] == 0xFF || cur + 3 > TS_PACKET_SIZE {
                break;
            }
            let len =
                3 + ((usize::from(packet[cur + 1] & 0x0F) << 8) | usize::from(packet[cur + 2]));
            if len < 4 {
                break;
            }
            st.len = len;
            st.idx = 0;
            st.active = true;
            // Fixed part up to and including `pts_adjustment`: 9 bytes, and a CRC to follow.
            st.modify = packet[cur] == SPLICE_TABLE_ID
                && offset != 0
                && len >= 3 + 11 + 4
                && cur + 9 <= TS_PACKET_SIZE;
            if st.modify {
                let old = ((u64::from(packet[cur + 4]) & 0x01) << 32)
                    | u64::from(u32::from_be_bytes([
                        packet[cur + 5],
                        packet[cur + 6],
                        packet[cur + 7],
                        packet[cur + 8],
                    ]));
                let new = (old + offset) % TS_WRAP;
                packet[cur + 4] = (packet[cur + 4] & 0xFE) | (new >> 32) as u8;
                packet[cur + 5..cur + 9]
                    .copy_from_slice(&((new & 0xFFFF_FFFF) as u32).to_be_bytes());
                st.crc = crc32_mpeg2(&[]);
                changed = true;
            }
        }
        changed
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
        let (pcr_samples, pcr_input_jumps) = (self.pcr_samples, self.pcr_input_jumps);
        // How far the offset moved since the latest PCR was taken (27 MHz, signed): folds that
        // other streams triggered in between.
        let offset_now = self.offset;
        let since = move |then: u64| {
            let d = (offset_now + TS_WRAP - then) % TS_WRAP;
            let d = if d > TS_WRAP / 2 {
                d as i64 - TS_WRAP as i64
            } else {
                d as i64
            };
            d * TICKS_PER_90K as i64
        };
        let moved = since(self.reference_offset);
        // Whether this PCR sample jumped in the input (before any fold).
        let mut input_jumped = false;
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
                        let mut e = signed(now, then);
                        // A sample taken after a fold and before the next PCR has its output
                        // on the new offset and its reference on the old one. When the PCR
                        // then went on without jumping itself, the reference moved by the
                        // fold as well: that is no elapsed time.
                        if pcr_samples != clock.pcr_samples
                            && pcr_input_jumps == clock.pcr_input_jumps
                        {
                            e -= clock.ref_lag;
                        }
                        Some(e.max(0).unsigned_abs())
                    }
                    (Kind::Pes, Some(_), None) => None,
                    _ => Some(0),
                };
                let mut expected = elapsed.map(|e| (clock.last_out + e) % PCR_WRAP);
                if kind == Kind::Pcr {
                    input_jumped = is_jump(signed(input, clock.last_in), flagged);
                    // A PCR that goes on in the input after another stream folded lands ahead
                    // (or behind) by that fold: expected there, not a jump of its own (else a
                    // stream that jumped alone by more than the limits folds again and again).
                    if !input_jumped {
                        expected = Some(
                            (clock.last_out as i64 + moved).rem_euclid(PCR_WRAP as i64) as u64,
                        );
                    }
                }
                // A PES stream that did not jump itself lands ahead by the folds other streams
                // made since its last sample (and since the latest PCR, when the reference
                // already moved with the folds before): no jump either.
                let extra = match kind {
                    Kind::Pes if pcr_samples != clock.pcr_samples => moved,
                    Kind::Pes => since(clock.offset_at),
                    Kind::Pcr => 0,
                };
                let without_folds =
                    expected.map(|e| (e as i64 + extra).rem_euclid(PCR_WRAP as i64) as u64);
                if let Some(expected) = expected
                    && is_jump(signed(out, expected), flagged)
                    && (extra == 0
                        || without_folds.is_none_or(|w| is_jump(signed(out, w), flagged)))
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
                input_jumped = kind == Kind::Pcr;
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
        let lag = (self.offset + TS_WRAP - self.reference_offset) % TS_WRAP;
        let lag = if lag > TS_WRAP / 2 {
            lag as i64 - TS_WRAP as i64
        } else {
            lag as i64
        };
        *slot = Some(Clock {
            last_in: input,
            last_out: out,
            step,
            ref_at: reference,
            ref_lag: lag * TICKS_PER_90K as i64,
            offset_at: self.offset,
            pcr_samples,
            pcr_input_jumps,
            epoch: self.jumps,
        });
        if kind == Kind::Pcr {
            state.flagged = false;
            self.reference = Some(out);
            self.reference_offset = self.offset;
            self.pcr_samples += 1;
            if input_jumped {
                self.pcr_input_jumps += 1;
            }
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

    // ---- SCTE-35 cues follow the offset -------------------------------------------------

    use crate::crc::crc32_mpeg2;
    use crate::scte35::{SpliceCommand, SpliceInfoSection};

    const CUE_PID: u16 = 0x1F4;

    fn time_signal(pts: u64, adjustment: u64) -> Vec<u8> {
        let mut s = SpliceInfoSection::new(SpliceCommand::TimeSignal(Some(pts)));
        s.pts_adjustment = adjustment;
        s.to_bytes().unwrap()
    }

    /// A section long enough to need several packets.
    fn long_cue(adjustment: u64) -> Vec<u8> {
        let mut s = SpliceInfoSection::new(SpliceCommand::Private {
            identifier: 0x4355_4549,
            data: vec![0x5A; 400],
        });
        s.pts_adjustment = adjustment;
        s.to_bytes().unwrap()
    }

    /// `sections` packed behind one pointer field, the packets of `pid`, from counter `cc`.
    fn cue_packets(pid: u16, sections: &[&[u8]], cc: &mut u8) -> Vec<[u8; TS_PACKET_SIZE]> {
        let body: Vec<u8> = std::iter::once(0).chain(sections.concat()).collect();
        let mut out = Vec::new();
        for (i, chunk) in body.chunks(184).enumerate() {
            let mut p = [0xFF; TS_PACKET_SIZE];
            p[..4].copy_from_slice(&[
                0x47,
                (if i == 0 { 0x40 } else { 0 }) | (pid >> 8) as u8,
                pid as u8,
                0x10 | *cc,
            ]);
            p[4..4 + chunk.len()].copy_from_slice(chunk);
            *cc = (*cc + 1) & 0x0F;
            out.push(p);
        }
        out
    }

    /// The sections back out of the packets (one pointer field, as `cue_packets` writes).
    fn sections_back(packets: &[[u8; TS_PACKET_SIZE]], count: usize) -> Vec<Vec<u8>> {
        let mut bytes: Vec<u8> = Vec::new();
        for (i, p) in packets.iter().enumerate() {
            bytes.extend_from_slice(&p[if i == 0 { 5 } else { 4 }..]);
        }
        let mut out = Vec::new();
        let mut rest = &bytes[..];
        for _ in 0..count {
            let len = 3 + ((usize::from(rest[1] & 0x0F) << 8) | usize::from(rest[2]));
            out.push(rest[..len].to_vec());
            rest = &rest[len..];
        }
        out
    }

    fn rewriter_with_fold() -> TimelineRewriter {
        let mut rw = TimelineRewriter::new();
        rw.set_scte35_pids(&[CUE_PID]);
        feed(&mut rw, 10 * SECOND, 5, false);
        // The source starts over: the fold shifts everything after it.
        feed(&mut rw, 2 * SECOND, 5, false);
        assert!(rw.offset_90khz() != 0);
        rw
    }

    #[test]
    fn a_cue_follows_the_offset_of_a_fold() {
        let mut rw = rewriter_with_fold();
        let offset = rw.offset_90khz();
        let (pts, adj) = (3 * SECOND, 1_000);
        let mut cc = 0;
        let mut packets = cue_packets(CUE_PID, &[&time_signal(pts, adj)], &mut cc);
        assert_eq!(packets.len(), 1);
        assert!(rw.process_packet(&mut packets[0]));
        let got = &sections_back(&packets, 1)[0];
        assert_eq!(crc32_mpeg2(got), 0, "the CRC is valid");
        let parsed = SpliceInfoSection::parse(got).unwrap();
        assert_eq!(parsed.pts_adjustment, (adj + offset) % TS_WRAP);
        // The effective splice time moved with the video, by exactly the offset.
        assert_eq!(parsed.splice_pts().unwrap(), (pts + adj + offset) % TS_WRAP);
        // And the video of the same moment: source PTS `pts + adj` becomes that.
        let (video, _) = pes_of(&run(&mut rw, pes_packet(0x100, pts + adj, None)));
        assert_eq!(video, parsed.splice_pts().unwrap());
    }

    #[test]
    fn cues_pass_untouched_without_an_offset_and_on_other_pids() {
        let mut rw = TimelineRewriter::new();
        rw.set_scte35_pids(&[CUE_PID]);
        let mut cc = 0;
        let mut packets = cue_packets(CUE_PID, &[&time_signal(1000, 5)], &mut cc);
        let before = packets.clone();
        assert!(!rw.process_packet(&mut packets[0]));
        assert_eq!(packets, before);
        let mut rw = rewriter_with_fold();
        let mut other = cue_packets(0x1F5, &[&time_signal(1000, 5)], &mut cc);
        let before = other.clone();
        assert!(!rw.process_packet(&mut other[0]));
        assert_eq!(other, before);
    }

    #[test]
    fn a_section_over_several_packets_and_two_in_one_packet_are_rewritten() {
        let mut rw = rewriter_with_fold();
        let offset = rw.offset_90khz();
        // A 33-bit wrap of the adjustment.
        let adj = TS_WRAP - 10;
        let long = long_cue(adj);
        let mut cc = 0;
        let mut packets = cue_packets(CUE_PID, &[&long], &mut cc);
        assert!(packets.len() > 2);
        for p in &mut packets {
            assert!(rw.process_packet(p));
        }
        let got = &sections_back(&packets, 1)[0];
        assert_eq!(crc32_mpeg2(got), 0);
        let parsed = SpliceInfoSection::parse(got).unwrap();
        assert_eq!(parsed.pts_adjustment, (adj + offset) % TS_WRAP);
        assert_eq!(got.len(), long.len());

        let (a, b) = (time_signal(100, 1), time_signal(200, 2));
        let mut packets = cue_packets(CUE_PID, &[&a, &b], &mut cc);
        assert_eq!(packets.len(), 1);
        assert!(rw.process_packet(&mut packets[0]));
        let both = sections_back(&packets, 2);
        for (got, adj) in both.iter().zip([1, 2]) {
            assert_eq!(crc32_mpeg2(got), 0);
            let parsed = SpliceInfoSection::parse(got).unwrap();
            assert_eq!(parsed.pts_adjustment, (adj + offset) % TS_WRAP);
        }
    }

    #[test]
    fn an_encrypted_section_is_shifted_too() {
        let mut rw = rewriter_with_fold();
        let offset = rw.offset_90khz();
        let mut section = time_signal(100, 7);
        // encrypted_packet = 1, algorithm 1: the bytes after `pts_adjustment` are the encrypted
        // part (the CRC of the section is still the last four bytes).
        section[4] |= 0x80 | (1 << 1);
        let at = section.len() - 4;
        let crc = crc32_mpeg2(&section[..at]);
        section[at..].copy_from_slice(&crc.to_be_bytes());
        let mut cc = 0;
        let mut packets = cue_packets(CUE_PID, &[&section], &mut cc);
        assert!(rw.process_packet(&mut packets[0]));
        let got = &sections_back(&packets, 1)[0];
        assert_eq!(crc32_mpeg2(got), 0);
        assert_eq!(
            got[4] & 0xFE,
            section[4] & 0xFE,
            "the encryption fields stay"
        );
        let adj = ((u64::from(got[4]) & 1) << 32)
            | u64::from(u32::from_be_bytes([got[5], got[6], got[7], got[8]]));
        assert_eq!(adj, (7 + offset) % TS_WRAP);
        assert_eq!(&got[9..got.len() - 4], &section[9..section.len() - 4]);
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
    fn a_jump_of_one_stream_alone_is_folded_once_and_not_again_and_again() {
        for back_s in [3, 9, 15, 20] {
            one_stream_jumps_alone(back_s);
        }
    }

    fn one_stream_jumps_alone(back_s: u64) {
        // The audio jumps back on its own; video and PCR go on (a source whose tracks do not
        // jump together, as at a failover after the audio of the old input looped). The fold
        // shifts every stream: the PCR then lands ahead by the fold, and a video picture
        // sampled between the fold and that PCR must not take that for elapsed time (which
        // made it fold again, and every following picture after it).
        let mut rw = TimelineRewriter::new();
        let start = 30 * SECOND;
        let out = feed(&mut rw, start, 50, false);
        let mut t = start + 50 * 3600;
        let back = back_s * SECOND;
        let (audio, _) = pes_of(&run(&mut rw, pes_packet(0x101, t + 54_000 - back, None)));
        assert_eq!(rw.jumps(), 1, "{back_s} s");
        assert!(signed(audio * 300, out[49].2 * 300) > 0);
        let offset = rw.offset_90khz();
        // A picture right after the fold, before the next PCR.
        let (_, dts) = pes_of(&run(
            &mut rw,
            pes_packet(0x100, t + 52_200, Some(t + 45_000)),
        ));
        let mut last_dts = dts.unwrap();
        for _ in 0..100 {
            t += 3600;
            run(&mut rw, pcr_packet(0x100, t, false));
            let (_, dts) = pes_of(&run(
                &mut rw,
                pes_packet(0x100, t + 52_200, Some(t + 45_000)),
            ));
            run(&mut rw, pes_packet(0x101, t + 54_000 - back, None));
            let dts = dts.unwrap();
            assert_eq!(
                signed(dts * 300, last_dts * 300),
                3600 * 300,
                "{back_s} s: video steps on"
            );
            last_dts = dts;
        }
        assert_eq!(rw.jumps(), 1, "{back_s} s: folded again");
        assert_eq!(rw.offset_90khz(), offset, "{back_s} s");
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
