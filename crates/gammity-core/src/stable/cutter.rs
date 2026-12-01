//! Cuts the packets of one source into [`Unit`]s (GOPs) and gives every packet a time on the
//! source's own clock.
//!
//! # Time
//!
//! Every packet gets a time in 27 MHz ticks on a clock that only moves forward: the PCR of the
//! program's PCR PID (from the PMT; the first PCR PID seen until the PMT is known) is followed,
//! and the packets between two PCRs are spread evenly over the interval. A PCR step that is not
//! a real interval (zero or negative, longer than one second, or a PCR with the
//! `discontinuity_indicator`) is a *jump*: the step is estimated from the bit rate instead, so
//! the clock stays continuous, and the unit is marked [`Unit::jump`]. Packets get their time
//! when the next PCR arrives.
//!
//! # Units
//!
//! A unit starts at a random access point of the video (an IDR, IRAP or I picture, found by
//! [`KeyframeScanner`] on the first video stream of the PMT) and runs up to the next one. Its
//! *key* is the PTS of that picture: two sources with the same encoder output cut at the same
//! pictures and get the same keys, which is what [`super::merge`] lines them up by. PAT and PMT
//! packets right before the keyframe belong to the unit of the keyframe. Without a video
//! stream (radio), a unit is cut every half second at a PCR packet and keyed by the PCR. A
//! unit that grows past ten seconds or [`MAX_UNIT_BYTES`] is cut without a key.
//!
//! A unit is *clean* when no packet in it showed a transport error, a lost chunk on the way in
//! ([`Cutter::gap`]) or a continuity counter error against an earlier packet of the same unit.
//! A counter error across the start of a unit only says that data was lost somewhere around
//! the cut: a whole lost GOP looks exactly like a lost tail of the unit before. That unit keeps
//! its content but gets [`Unit::tail_known`] false: its `next_key` cannot be trusted.
//!
//! In *streaming* mode (a single source, no merge) the cutter does not wait for a unit to be
//! complete: it hands out pieces as soon as their packets have their time (one PCR interval
//! late). A piece that starts a unit has [`Unit::unit_start`] set; the delay buffer only skips
//! forward to such a piece.

use std::collections::{HashMap, VecDeque};

use gammity_ts::packet::{AdaptationFieldControl, PID_NULL, TS_PACKET_SIZE};
use gammity_ts::{KeyframeScanner, Pat, Pmt, SectionAssembler, StreamKind, TsPacket, VideoCodec};
use tokio::time::Instant;

/// Ticks per second of the source clock (the PCR clock).
pub const CLOCK_HZ: u64 = 27_000_000;
/// PTS values wrap at 2^33.
const PTS_MASK: u64 = (1 << 33) - 1;
/// A PCR step longer than this is a jump, not an interval.
const MAX_PCR_STEP: u64 = CLOCK_HZ;
/// Interval of the units of a source without video.
const AUDIO_UNIT: u64 = CLOCK_HZ / 2;
/// A unit longer than this is cut without a key.
const MAX_UNIT_TICKS: u64 = 10 * CLOCK_HZ;
/// A unit larger than this is cut without a key.
pub const MAX_UNIT_BYTES: usize = 32 << 20;
/// Bit rate assumed for the step of a jump before one was measured.
const DEFAULT_RATE_BPS: u64 = 4_000_000;
/// Bounds of the estimated step of a jump.
const MIN_JUMP_STEP: u64 = CLOCK_HZ / 1000;
const MAX_JUMP_STEP: u64 = CLOCK_HZ / 10;
/// Sentinel for "no counter seen yet".
const UNSET: u8 = 0xFF;
/// Number of PIDs.
const PID_COUNT: usize = 8192;
/// Sentinel for "no packet seen yet".
const NO_INDEX: u64 = u64::MAX;

/// A GOP (or a stretch of a source without video) with the source time of every packet.
#[derive(Debug, Clone)]
pub struct Unit {
    /// Index of the source in the stable group (0 = the input itself).
    pub source: usize,
    /// PTS (90 kHz) of the random access point the unit starts with, or the PCR / 300 for a
    /// source without video; `None` for the start of a source, forced cuts and pieces that do
    /// not start a unit.
    pub key: Option<u64>,
    /// Key of the unit that follows in the same source.
    pub next_key: Option<u64>,
    /// Aligned TS packets.
    pub data: Vec<u8>,
    /// Source time of every packet (27 MHz, continuous).
    pub times: Vec<u64>,
    /// Source time at which the data after this unit starts.
    pub end: u64,
    /// No continuity error, transport error or loss inside the unit.
    pub clean: bool,
    /// No loss was seen at the end of the unit, so `next_key` is the unit that really follows.
    pub tail_known: bool,
    /// The data starts a unit (a keyframe, or a cut of a source without video).
    pub unit_start: bool,
    /// The source clock jumped inside the unit.
    pub jump: bool,
    /// When the unit was handed out.
    pub arrived: Instant,
}

impl Unit {
    /// Number of packets.
    #[must_use]
    pub fn packets(&self) -> usize {
        self.data.len() / TS_PACKET_SIZE
    }

    /// Duration on the source clock (27 MHz ticks).
    #[must_use]
    pub fn duration(&self) -> u64 {
        self.times
            .first()
            .map_or(0, |&first| self.end.saturating_sub(first))
    }
}

/// A cut that is decided but not emitted yet.
#[derive(Debug, Clone, Copy)]
struct Cut {
    /// Global index of the first packet of the new unit.
    at: u64,
    /// Global index of the packet that decided the cut (the keyframe's PES start).
    decided_at: u64,
    key: Option<u64>,
}

/// A continuity counter error: at packet `at`, against the earlier packet `prev` of the PID.
#[derive(Debug, Clone, Copy)]
struct CcError {
    at: u64,
    prev: u64,
}

/// Cuts one source into units; see the module documentation.
#[derive(Debug)]
pub struct Cutter {
    source: usize,
    streaming: bool,
    // PSI
    pat: SectionAssembler,
    pmt_pids: HashMap<u16, SectionAssembler>,
    video: Option<(u16, KeyframeScanner)>,
    /// PES starts on the video PID: scanner index, global index.
    video_starts: VecDeque<(u64, u64)>,
    /// PCR PID from the PMT.
    pcr_pid: Option<u16>,
    /// First PCR PID seen (used until the PMT names one).
    first_pcr_pid: Option<u16>,
    /// The PMT has been seen (a source without video cuts on the PCR from then on).
    psi_known: bool,
    // Time
    last_pcr: Option<u64>,
    clock: u64,
    rate_bps: u64,
    /// Global index of the packet with the last PCR.
    last_pcr_index: Option<u64>,
    /// Clock of the last cut of a source without video.
    last_audio_cut: Option<u64>,
    // Open data
    data: Vec<u8>,
    times: Vec<u64>,
    /// Leading packets of `data` that have their time.
    timed: usize,
    /// Global index of the first packet in `data`.
    first: u64,
    /// The data at `first` starts a unit, with this key.
    first_starts: bool,
    first_key: Option<u64>,
    cuts: VecDeque<Cut>,
    /// Global indices of packets with a transport error or after a loss (sorted).
    dirty: VecDeque<u64>,
    /// Continuity counter errors (sorted by `at`).
    cc_errs: VecDeque<CcError>,
    /// Global indices of packets where the clock jumped (sorted).
    jumps: VecDeque<u64>,
    /// Next packet of the next chunk is after a loss.
    gap: bool,
    cc: Box<[u8; PID_COUNT]>,
    /// Global index of the last packet of every PID.
    last_index: Box<[u64; PID_COUNT]>,
    cc_errors: u64,
}

impl Cutter {
    /// A cutter for source `source` of a stable group.
    #[must_use]
    pub fn new(source: usize) -> Self {
        Self {
            source,
            streaming: false,
            pat: SectionAssembler::new(),
            pmt_pids: HashMap::new(),
            video: None,
            video_starts: VecDeque::new(),
            pcr_pid: None,
            first_pcr_pid: None,
            psi_known: false,
            last_pcr: None,
            clock: 0,
            rate_bps: DEFAULT_RATE_BPS,
            last_pcr_index: None,
            last_audio_cut: None,
            data: Vec::new(),
            times: Vec::new(),
            timed: 0,
            first: 0,
            first_starts: false,
            first_key: None,
            cuts: VecDeque::new(),
            dirty: VecDeque::new(),
            cc_errs: VecDeque::new(),
            jumps: VecDeque::new(),
            gap: false,
            cc: Box::new([UNSET; PID_COUNT]),
            last_index: Box::new([NO_INDEX; PID_COUNT]),
            cc_errors: 0,
        }
    }

    /// The cutter in streaming mode: see the module documentation.
    #[must_use]
    pub fn streaming(mut self) -> Self {
        self.streaming = true;
        self
    }

    /// Continuity counter errors seen so far.
    #[must_use]
    pub fn cc_errors(&self) -> u64 {
        self.cc_errors
    }

    /// Bytes held (data not handed out yet).
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        self.data.len()
    }

    /// Data was lost before the next chunk (the unit it falls in is not clean).
    pub fn gap(&mut self) {
        self.gap = true;
    }

    /// Feeds aligned packets; complete units (or pieces, in streaming mode) go to `out`.
    pub fn push(&mut self, packets: &[u8], now: Instant, out: &mut Vec<Unit>) {
        for packet in packets.as_chunks::<TS_PACKET_SIZE>().0 {
            self.packet(packet);
        }
        self.force_cut();
        self.emit(now, out);
    }

    fn index_of_next(&self) -> u64 {
        self.first + (self.data.len() / TS_PACKET_SIZE) as u64
    }

    fn packet(&mut self, bytes: &[u8; TS_PACKET_SIZE]) {
        let index = self.index_of_next();
        self.data.extend_from_slice(bytes);
        self.times.push(0);
        let packet = TsPacket::new(bytes);
        if self.gap {
            self.gap = false;
            self.mark_dirty(index);
            // A loss right at a cut may have taken the tail of the unit before.
            self.cc_errs.push_back(CcError { at: index, prev: 0 });
            // Counters after a loss do not continue the ones before it.
            self.cc.fill(UNSET);
        }
        if !packet.has_sync() || packet.tei() {
            self.mark_dirty(index);
            return;
        }
        let pid = packet.pid();
        if pid == PID_NULL {
            return;
        }
        self.check_cc(&packet, index);
        if pid == 0 {
            self.psi_pat(&packet);
        } else if self.pmt_pids.contains_key(&pid) {
            self.psi_pmt(pid, &packet);
        }
        if let Some((vpid, scanner)) = &mut self.video
            && *vpid == pid
        {
            if packet.pusi() {
                self.video_starts.push_back((scanner.packets(), index));
                if self.video_starts.len() > 8 {
                    self.video_starts.pop_front();
                }
            }
            if let Some(info) = scanner.push(&packet)
                && info.is_random_access_point()
                && let Some(&(_, at)) = self
                    .video_starts
                    .iter()
                    .find(|(s, _)| *s == info.pes_start_packet)
            {
                let start = self.psi_before(at);
                self.cut(start, at, info.pts.map(|p| p & PTS_MASK));
            }
        }
        if let Some(pcr) = packet.pcr() {
            if self.first_pcr_pid.is_none() {
                self.first_pcr_pid = Some(pid);
            }
            if self.pcr_pid.or(self.first_pcr_pid) == Some(pid) {
                let raw = pcr.to_27mhz();
                self.pcr(raw, packet.discontinuity(), index);
                if self.psi_known && self.video.is_none() {
                    let due = self
                        .last_audio_cut
                        .is_none_or(|last| self.clock.saturating_sub(last) >= AUDIO_UNIT);
                    if due {
                        self.last_audio_cut = Some(self.clock);
                        self.cut(index, index, Some((raw / 300) & PTS_MASK));
                    }
                }
            }
        }
    }

    fn check_cc(&mut self, packet: &TsPacket<'_>, index: u64) {
        let pid = usize::from(packet.pid());
        if packet.afc() == AdaptationFieldControl::Reserved {
            return;
        }
        let cc = packet.cc();
        let last = self.cc[pid];
        let prev = std::mem::replace(&mut self.last_index[pid], index);
        if packet.has_payload() {
            // A payload packet that neither continues nor repeats the counter.
            if last != UNSET && cc != (last + 1) & 0x0F && cc != last && !packet.discontinuity() {
                self.cc_errors += 1;
                self.cc_errs.push_back(CcError { at: index, prev });
            }
            self.cc[pid] = cc;
        } else if last == UNSET {
            self.cc[pid] = cc;
        }
    }

    fn mark_dirty(&mut self, index: u64) {
        if self.dirty.back() != Some(&index) {
            self.dirty.push_back(index);
        }
    }

    fn psi_pat(&mut self, packet: &TsPacket<'_>) {
        let mut pmts = Vec::new();
        self.pat.push(packet, |section| {
            if let Ok(pat) = Pat::parse(section) {
                pmts.extend(
                    pat.programs()
                        .filter(|e| e.program_number != 0)
                        .map(|e| e.pid),
                );
            }
        });
        if !pmts.is_empty() {
            self.pmt_pids.retain(|pid, _| pmts.contains(pid));
            for pid in pmts {
                self.pmt_pids.entry(pid).or_default();
            }
        }
    }

    fn psi_pmt(&mut self, pid: u16, packet: &TsPacket<'_>) {
        let Some(asm) = self.pmt_pids.get_mut(&pid) else {
            return;
        };
        let mut found = None;
        asm.push(packet, |section| {
            if let Ok(pmt) = Pmt::parse(section) {
                found = Some(pmt);
            }
        });
        let Some(pmt) = found else {
            return;
        };
        // The first program with a video stream decides (or the first program at all).
        if self.psi_known && self.video.is_some() {
            return;
        }
        let video = pmt.streams.iter().find_map(|s| {
            (s.kind() == StreamKind::Video)
                .then(|| VideoCodec::from_codec(s.codec()).map(|c| (s.pid, c)))
                .flatten()
        });
        if !self.psi_known || video.is_some() {
            self.psi_known = true;
            if pmt.pcr_pid != PID_NULL {
                self.pcr_pid = Some(pmt.pcr_pid);
            }
            if let Some((vpid, codec)) = video {
                self.video = Some((vpid, KeyframeScanner::new(codec)));
                self.video_starts.clear();
            }
        }
    }

    /// A PCR of the pacing PID at packet `index`.
    fn pcr(&mut self, raw: u64, flagged: bool, index: u64) {
        let pending_from = self.first + self.timed as u64;
        let count = (index + 1).saturating_sub(pending_from);
        let step = match self.last_pcr {
            None => 0,
            Some(last) => {
                let delta = gammity_ts::Pcr::from_27mhz(raw)
                    .signed_ticks_since(gammity_ts::Pcr::from_27mhz(last));
                let bytes = self
                    .last_pcr_index
                    .map_or(count, |l| index.saturating_sub(l))
                    * TS_PACKET_SIZE as u64;
                if flagged || delta <= 0 || delta.unsigned_abs() > MAX_PCR_STEP {
                    self.jumps.push_back(index);
                    (bytes * 8 * CLOCK_HZ / self.rate_bps.max(1))
                        .clamp(MIN_JUMP_STEP, MAX_JUMP_STEP)
                } else {
                    let delta = delta.unsigned_abs();
                    let rate = bytes * 8 * CLOCK_HZ / delta;
                    // Smoothed; it only sizes the step of a jump.
                    self.rate_bps = (self.rate_bps * 7 + rate) / 8;
                    delta
                }
            }
        };
        self.last_pcr = Some(raw);
        self.last_pcr_index = Some(index);
        if count == 0 {
            return;
        }
        let start = self.clock;
        let from = self.timed;
        for k in 0..count as usize {
            if let Some(t) = self.times.get_mut(from + k) {
                *t = start + step * (k as u64 + 1) / count;
            }
        }
        self.clock = start + step;
        self.timed = from + count as usize;
    }

    /// The first of the PAT/PMT packets right before packet `at` (or `at` itself); never
    /// before data already handed out or an earlier cut.
    fn psi_before(&self, at: u64) -> u64 {
        let floor = self
            .cuts
            .back()
            .map_or(self.first, |c| c.at + 1)
            .max(self.first);
        let mut start = at;
        while start > floor {
            let local = (start - 1 - self.first) as usize * TS_PACKET_SIZE;
            let Some(bytes) = self.data.get(local..local + TS_PACKET_SIZE) else {
                break;
            };
            let pid = (u16::from(bytes[1] & 0x1F) << 8) | u16::from(bytes[2]);
            if pid == 0 || self.pmt_pids.contains_key(&pid) {
                start -= 1;
            } else {
                break;
            }
        }
        start
    }

    /// Decides a cut before packet `at` (global index), found at packet `decided_at`.
    fn cut(&mut self, at: u64, decided_at: u64, key: Option<u64>) {
        if at < self.first {
            return;
        }
        if at == self.first {
            if self.cuts.is_empty() {
                // The data being collected starts right here.
                self.first_starts = true;
                self.first_key = key;
            }
            return;
        }
        if self.cuts.back().is_some_and(|c| c.at >= at) {
            return;
        }
        self.cuts.push_back(Cut {
            at,
            decided_at,
            key,
        });
    }

    /// Cuts a unit that grew too long (no keyframe found).
    fn force_cut(&mut self) {
        let open_from = self.cuts.back().map_or(self.first, |c| c.at);
        let local = (open_from - self.first) as usize;
        if self.timed <= local + 1 {
            return;
        }
        let span = self.times[self.timed - 1].saturating_sub(self.times[local]);
        let bytes = (self.timed - local) * TS_PACKET_SIZE;
        if span > MAX_UNIT_TICKS || bytes > MAX_UNIT_BYTES {
            let at = self.first + self.timed as u64 - 1;
            self.cut(at, at, None);
        }
    }

    fn emit(&mut self, now: Instant, out: &mut Vec<Unit>) {
        loop {
            // The first packet after the piece must have its time too (it gives `end`).
            let (len, cut) = match self.cuts.front().copied() {
                Some(c) if ((c.at - self.first) as usize) < self.timed => {
                    ((c.at - self.first) as usize, Some(c))
                }
                _ if self.streaming && self.timed >= 2 => (self.timed - 1, None),
                _ => break,
            };
            if len == 0 {
                // Only a cut at the very start: it names the unit that starts there.
                let Some(c) = cut else { break };
                self.cuts.pop_front();
                self.first_starts = true;
                self.first_key = c.key;
                continue;
            }
            let end = self.times[len];
            let data: Vec<u8> = self.data.drain(..len * TS_PACKET_SIZE).collect();
            let times: Vec<u64> = self.times.drain(..len).collect();
            self.timed -= len;
            let start = self.first;
            let end_index = start + len as u64;
            self.first = end_index;

            let mut clean = !take_range(&mut self.dirty, start, end_index);
            while let Some(e) = self.cc_errs.front().copied() {
                if e.at >= end_index {
                    break;
                }
                self.cc_errs.pop_front();
                if e.prev != NO_INDEX && e.prev >= start {
                    clean = false;
                }
            }
            // A loss between the cut and the keyframe that decided it: the tail of this unit
            // may be gone.
            let tail_known = cut.is_none_or(|c| {
                !self
                    .cc_errs
                    .iter()
                    .take_while(|e| e.at <= c.decided_at)
                    .any(|e| e.prev < end_index)
            });
            let jump = take_range(&mut self.jumps, start, end_index);
            let unit_start = self.first_starts;
            let key = if unit_start { self.first_key } else { None };
            match cut {
                Some(c) => {
                    self.cuts.pop_front();
                    self.first_starts = true;
                    self.first_key = c.key;
                }
                None => {
                    self.first_starts = false;
                    self.first_key = None;
                }
            }
            out.push(Unit {
                source: self.source,
                key,
                next_key: cut.and_then(|c| c.key),
                data,
                times,
                end,
                clean,
                tail_known,
                unit_start,
                jump,
                arrived: now,
            });
        }
    }
}

/// Removes the entries below `end` from a sorted queue; true when one was at or after `start`.
fn take_range(queue: &mut VecDeque<u64>, start: u64, end: u64) -> bool {
    let mut hit = false;
    while let Some(&i) = queue.front() {
        if i >= end {
            break;
        }
        hit |= i >= start;
        queue.pop_front();
    }
    hit
}
