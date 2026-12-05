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
//! the clock stays continuous, and the position of the jump is kept in [`Unit::jumps`].
//! Packets get their time when the next PCR arrives.
//!
//! The clock never waits for a PCR without bounds:
//!
//! - when the PCR PID of the PMT carries no PCR for about a second while another PID does, the
//!   cutter follows that other PID (and goes back when the PMT's PID carries PCR again);
//! - when more than [`MAX_UNTIMED_BYTES`] wait for their time (no PCR at all), they are timed
//!   by the estimated bit rate, and the next real PCR counts as a jump.
//!
//! # Units
//!
//! A unit starts at a random access point of the video (an IDR, IRAP or I picture, found by
//! [`KeyframeScanner`] on the first video stream of the PMT) and runs up to the next one. Its
//! *key* is the PTS of that picture: two sources with the same encoder output cut at the same
//! pictures and get the same keys, which is what [`super::merge`] lines them up by. PAT and PMT
//! packets right before the keyframe belong to the unit of the keyframe.
//!
//! Without a clear video stream (radio, or a channel passed on scrambled, whose pictures cannot
//! be read) the cutter is *clock keyed* ([`Cutter::clock_keyed`]): a unit starts at the first
//! PCR packet at or after every half second of PCR time (a fixed grid on the PCR, so every
//! server that receives the same transport cuts at the same packets, wherever it started) and
//! is keyed by that PCR / 300. A jump of the PCR is no crossing: the first cut after one is
//! the next crossing. The first payload packet of the video PID says whether it is scrambled
//! (`transport_scrambling_control` set); a change after that takes [`SCRAMBLE_SWITCH`] payload
//! packets in a row.
//!
//! A unit that grows past ten seconds or the byte cap ([`Cutter::with_cap`]) is cut without a
//! key. A changed PMT (other PIDs after an encoder restart) is followed.
//!
//! A unit is *clean* when no packet in it showed a transport error, a lost chunk on the way in
//! ([`Cutter::gap`]) or a continuity counter error against an earlier packet of the same unit.
//! A counter error across the start of a unit only says that data was lost somewhere around
//! the cut: a whole lost GOP looks exactly like a lost tail of the unit before. That unit keeps
//! its content but gets [`Unit::tail_known`] false: its `next_key` cannot be trusted.
//!
//! A driver that knows where its data does not continue (an HLS segment after a skipped one, a
//! discontinuity tag) puts a [`discontinuity_marker`] packet in front of the new data: the
//! cutter drops the marker, marks a jump right there and treats what follows as after a loss.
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
/// The grid of the units of a clock-keyed source: half a second of PCR (90 kHz ticks of the
/// PCR base).
pub const GRID_90K: u64 = 45_000;
/// Payload packets in a row on the video PID that change whether it counts as scrambled.
pub const SCRAMBLE_SWITCH: u32 = 32;
/// Packets without a PCR of the followed PID after which the source counts as without PCR
/// (about 1.9 MB: well over 100 ms at any bit rate, a few seconds of a radio programme).
const NO_PCR_PACKETS: u64 = 10_000;
/// A unit longer than this is cut without a key.
const MAX_UNIT_TICKS: u64 = 10 * CLOCK_HZ;
/// Default byte cap of a unit (and of the data a cutter holds).
pub const MAX_UNIT_BYTES: usize = 32 << 20;
/// Data waiting for a PCR beyond this is timed by the estimated bit rate.
pub const MAX_UNTIMED_BYTES: usize = 4 << 20;
/// Bit rate assumed before one was measured.
const DEFAULT_RATE_BPS: u64 = 4_000_000;
/// Bounds of the estimated step of a jump.
const MIN_JUMP_STEP: u64 = CLOCK_HZ / 1000;
const MAX_JUMP_STEP: u64 = CLOCK_HZ / 10;
/// Packets without a PCR on the PCR PID (at least) before another PCR PID is followed.
const MIN_PCR_FALLBACK_PACKETS: u64 = 1000;
/// Sentinel for "no counter seen yet".
const UNSET: u8 = 0xFF;
/// Number of PIDs.
const PID_COUNT: usize = 8192;
/// Sentinel for "no packet seen yet".
const NO_INDEX: u64 = u64::MAX;
/// Payload start of a [`discontinuity_marker`].
const MARKER_MAGIC: &[u8; 16] = b"gammity:disc\0\0\0\x01";

/// A null packet that tells the cutter that the data after it does not continue the data before
/// it (see the module documentation). Only the stable source sees it; it never reaches a stream.
#[must_use]
pub fn discontinuity_marker() -> [u8; TS_PACKET_SIZE] {
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
    p[4..20].copy_from_slice(MARKER_MAGIC);
    p
}

fn is_marker(p: &[u8; TS_PACKET_SIZE]) -> bool {
    p[1] & 0x1F == 0x1F && p[2] == 0xFF && &p[4..20] == MARKER_MAGIC
}

/// A GOP (or a stretch of a source without video) with the source time of every packet.
#[derive(Debug, Clone)]
pub struct Unit {
    /// Index of the source in the stable group (0 = the input itself).
    pub source: usize,
    /// PTS (90 kHz) of the random access point the unit starts with, or the PCR / 300 for a
    /// source without video; `None` for the start of a source, forced cuts and pieces that do
    /// not start a unit.
    pub key: Option<u64>,
    /// The key is the PCR / 300 of a grid packet (a clock-keyed source: the unit starts at that
    /// packet), not the PTS of a keyframe.
    pub clock_key: bool,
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
    /// Packets (index into the unit) where the source does not continue: a clock jump or a
    /// discontinuity of the driver.
    pub jumps: Vec<usize>,
    /// When the unit was handed out.
    pub arrived: Instant,
    /// When its first packet was pushed (before `arrived` by as long as the cutter held it,
    /// waiting for the PCR after it).
    pub received: Instant,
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

    /// Whether the source does not continue somewhere inside the unit.
    #[must_use]
    pub fn jump(&self) -> bool {
        !self.jumps.is_empty()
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
    /// The key is a PCR of the grid.
    clock: bool,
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
    cap: usize,
    /// Index of the first packet of every push not handed out yet, with its moment.
    pushes: VecDeque<(u64, Instant)>,
    // PSI
    pat: SectionAssembler,
    pmt_pids: HashMap<u16, SectionAssembler>,
    /// The PMT PID the program is taken from.
    pmt_pid: Option<u16>,
    video: Option<(u16, KeyframeScanner)>,
    /// The SCTE-35 PIDs of the program's PMT.
    scte35: Vec<u16>,
    /// Counts changes of `scte35`.
    scte35_version: u64,
    /// PES starts on the video PID: scanner index, global index.
    video_starts: VecDeque<(u64, u64)>,
    /// PCR PID from the PMT.
    pcr_pid: Option<u16>,
    /// First PCR PID seen (used until the PMT names one).
    first_pcr_pid: Option<u16>,
    /// A PCR PID followed instead of the PMT's, which carries none.
    pcr_override: Option<u16>,
    /// Packets since the last PCR of the followed PID.
    since_pcr: u64,
    /// The PMT has been seen (a clock-keyed source cuts on the PCR grid from then on).
    psi_known: bool,
    /// The video PID counts as scrambled (its pictures cannot be read).
    video_scrambled: bool,
    /// Payload packets in a row on the video PID that disagree with `video_scrambled`.
    scramble_run: u32,
    /// A payload packet of the video PID was seen (it decided `video_scrambled`).
    scramble_known: bool,
    // Time
    last_pcr: Option<u64>,
    clock: u64,
    rate_bps: u64,
    /// Global index of the packet with the last PCR.
    last_pcr_index: Option<u64>,
    /// The next PCR is a jump whatever its step (another clock, or a marked discontinuity).
    force_jump: bool,
    /// Grid cell (PCR base / [`GRID_90K`]) of the last PCR of the followed PID.
    last_grid: Option<u64>,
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
    first_clock: bool,
    cuts: VecDeque<Cut>,
    /// Global indices of packets with a transport error or after a loss (sorted).
    dirty: VecDeque<u64>,
    /// Continuity counter errors (sorted by `at`).
    cc_errs: VecDeque<CcError>,
    /// Global indices of packets where the source does not continue (sorted).
    jumps: VecDeque<u64>,
    /// Next packet is after a loss.
    gap: bool,
    /// Next packet is after a marked discontinuity.
    disc: bool,
    cc: Box<[u8; PID_COUNT]>,
    /// Global index of the last packet of every PID.
    last_index: Box<[u64; PID_COUNT]>,
    cc_errors: u64,
    rate_timed: u64,
}

impl Cutter {
    /// A cutter for source `source` of a stable group.
    #[must_use]
    pub fn new(source: usize) -> Self {
        Self {
            source,
            streaming: false,
            cap: MAX_UNIT_BYTES,
            pushes: VecDeque::new(),
            pat: SectionAssembler::new(),
            pmt_pids: HashMap::new(),
            pmt_pid: None,
            video: None,
            scte35: Vec::new(),
            scte35_version: 0,
            video_starts: VecDeque::new(),
            pcr_pid: None,
            first_pcr_pid: None,
            pcr_override: None,
            since_pcr: 0,
            psi_known: false,
            video_scrambled: false,
            scramble_run: 0,
            scramble_known: false,
            last_pcr: None,
            clock: 0,
            rate_bps: DEFAULT_RATE_BPS,
            last_pcr_index: None,
            force_jump: false,
            last_grid: None,
            data: Vec::new(),
            times: Vec::new(),
            timed: 0,
            first: 0,
            first_starts: false,
            first_key: None,
            first_clock: false,
            cuts: VecDeque::new(),
            dirty: VecDeque::new(),
            cc_errs: VecDeque::new(),
            jumps: VecDeque::new(),
            gap: false,
            disc: false,
            cc: Box::new([UNSET; PID_COUNT]),
            last_index: Box::new([NO_INDEX; PID_COUNT]),
            cc_errors: 0,
            rate_timed: 0,
        }
    }

    /// The cutter in streaming mode: see the module documentation.
    #[must_use]
    pub fn streaming(mut self) -> Self {
        self.streaming = true;
        self
    }

    /// Cuts a unit at `cap` bytes at the latest (so the cutter holds about that much at most).
    #[must_use]
    pub fn with_cap(mut self, cap: usize) -> Self {
        self.cap = cap.max(TS_PACKET_SIZE * 64);
        self
    }

    /// Continuity counter errors seen so far.
    #[must_use]
    pub fn cc_errors(&self) -> u64 {
        self.cc_errors
    }

    /// Packets that were timed by the estimated bit rate because no PCR came.
    #[must_use]
    pub fn rate_timed(&self) -> u64 {
        self.rate_timed
    }

    /// Bytes held (data not handed out yet).
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        self.data.len()
    }

    /// The SCTE-35 PIDs of the program (from the PMT): their cues must follow every fold of
    /// the timestamps ([`super::continuity::Continuity::set_scte35_pids`]).
    #[must_use]
    pub fn scte35_pids(&self) -> &[u16] {
        &self.scte35
    }

    /// Changes whenever [`Cutter::scte35_pids`] does.
    #[must_use]
    pub fn scte35_version(&self) -> u64 {
        self.scte35_version
    }

    /// The video PID of the program, once its PMT is known.
    #[must_use]
    pub fn video_pid(&self) -> Option<u16> {
        self.video.as_ref().map(|(pid, _)| *pid)
    }

    /// The PID whose keyframes start the units: the video PID while it is clear; `None` when
    /// the cutter is clock keyed (or the program is not known yet).
    #[must_use]
    pub fn keyframe_pid(&self) -> Option<u16> {
        self.video_pid().filter(|_| !self.video_scrambled)
    }

    /// Whether the units start on the PCR grid (the program is known and has no clear video);
    /// see the module documentation.
    #[must_use]
    pub fn clock_keyed(&self) -> bool {
        self.psi_known && self.keyframe_pid().is_none()
    }

    /// Whether the video PID counts as scrambled.
    #[must_use]
    pub fn video_scrambled(&self) -> bool {
        self.video_scrambled
    }

    /// Whether the source carries a PCR: false once [`NO_PCR_PACKETS`] packets went by
    /// without one (from the start, or since the last one).
    #[must_use]
    pub fn has_pcr(&self) -> bool {
        self.since_pcr <= NO_PCR_PACKETS
    }

    /// The PID of the program's PMT, once seen.
    #[must_use]
    pub fn pmt_pid(&self) -> Option<u16> {
        self.pmt_pid
    }

    /// Whether the PMT of the program has been seen.
    #[must_use]
    pub fn program_known(&self) -> bool {
        self.psi_known
    }

    /// Data was lost before the next chunk (the unit it falls in is not clean).
    pub fn gap(&mut self) {
        self.gap = true;
    }

    /// Feeds aligned packets; complete units (or pieces, in streaming mode) go to `out`.
    pub fn push(&mut self, packets: &[u8], now: Instant, out: &mut Vec<Unit>) {
        let index = self.index_of_next();
        if self.pushes.back().is_none_or(|&(i, _)| i < index) {
            self.pushes.push_back((index, now));
        } else if let Some(last) = self.pushes.back_mut() {
            // Nothing was counted since the last push (only markers): its packets come now.
            last.1 = now;
        }
        for packet in packets.as_chunks::<TS_PACKET_SIZE>().0 {
            if is_marker(packet) {
                self.disc = true;
                continue;
            }
            self.packet(packet);
        }
        self.time_by_rate();
        self.force_cut();
        self.emit(now, out);
    }

    /// Index of the next packet pushed (markers are not counted): units are handed out in
    /// order and cover every counted packet, so a caller can tell where a unit starts.
    #[must_use]
    pub fn next_index(&self) -> u64 {
        self.index_of_next()
    }

    fn index_of_next(&self) -> u64 {
        self.first + (self.data.len() / TS_PACKET_SIZE) as u64
    }

    fn pending(&self) -> usize {
        self.times.len() - self.timed
    }

    fn packet(&mut self, bytes: &[u8; TS_PACKET_SIZE]) {
        let index = self.index_of_next();
        self.data.extend_from_slice(bytes);
        self.times.push(0);
        self.since_pcr += 1;
        let packet = TsPacket::new(bytes);
        if std::mem::take(&mut self.disc) {
            self.jumps.push_back(index);
            self.force_jump = true;
            self.gap = true;
        }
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
        if let Some((vpid, _)) = &self.video
            && *vpid == pid
            && packet.has_payload()
        {
            self.follow_scrambling(packet.is_scrambled());
        }
        if let Some((vpid, scanner)) = &mut self.video
            && *vpid == pid
            && !self.video_scrambled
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
                self.cut(start, at, info.pts.map(|p| p & PTS_MASK), false);
            }
        }
        if let Some(pcr) = packet.pcr() {
            self.pcr_packet(pid, pcr.to_27mhz(), packet.discontinuity(), index);
        }
    }

    /// The PCR PID followed right now.
    fn active_pcr_pid(&self) -> Option<u16> {
        self.pcr_override.or(self.pcr_pid).or(self.first_pcr_pid)
    }

    fn pcr_packet(&mut self, pid: u16, raw: u64, flagged: bool, index: u64) {
        if self.first_pcr_pid.is_none() {
            self.first_pcr_pid = Some(pid);
        }
        if self.pcr_override.is_some() && self.pcr_pid == Some(pid) {
            // The PMT's PCR PID carries PCR again: back to it.
            self.pcr_override = None;
            self.force_jump = true;
        }
        if self.active_pcr_pid() != Some(pid) {
            let quiet = (self.rate_bps / 8 / TS_PACKET_SIZE as u64).max(MIN_PCR_FALLBACK_PACKETS);
            if self.since_pcr < quiet {
                return;
            }
            // The followed PID has carried no PCR for about a second; this one does.
            self.pcr_override = Some(pid);
            self.force_jump = true;
        }
        self.since_pcr = 0;
        let interval = self.pcr(raw, flagged, index);
        // The grid: a unit starts at the first PCR packet of every new half second of PCR
        // time. It depends on the PCR values only, so every receiver of the same transport
        // cuts at the same packets. A jump of the PCR is no crossing: the first cut after it
        // is the next crossing, a packet every receiver of the new timeline cuts at too.
        let base = (raw / 300) & PTS_MASK;
        let cell = base / GRID_90K;
        let crossed = interval && self.last_grid.is_some_and(|last| last != cell);
        self.last_grid = Some(cell);
        if crossed && self.clock_keyed() {
            self.cut(index, index, Some(base), true);
        }
    }

    /// Follows whether the video PID is scrambled (a payload packet of it, `scrambled` when
    /// its `transport_scrambling_control` is set). The first packet of a video PID decides at
    /// once; a change after that needs [`SCRAMBLE_SWITCH`] packets in a row.
    fn follow_scrambling(&mut self, scrambled: bool) {
        if !std::mem::replace(&mut self.scramble_known, true) {
            self.video_scrambled = scrambled;
            return;
        }
        if scrambled == self.video_scrambled {
            self.scramble_run = 0;
            return;
        }
        self.scramble_run += 1;
        if self.scramble_run >= SCRAMBLE_SWITCH {
            self.scramble_run = 0;
            self.video_scrambled = scrambled;
            self.video_starts.clear();
            if let Some((_, scanner)) = &mut self.video {
                *scanner = KeyframeScanner::new(scanner.codec());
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
            for pid in &pmts {
                self.pmt_pids.entry(*pid).or_default();
            }
            if self.pmt_pid.is_some_and(|p| !pmts.contains(&p)) {
                self.pmt_pid = None;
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
        let video = pmt.streams.iter().find_map(|s| {
            (s.kind() == StreamKind::Video || s.is_av1())
                .then(|| VideoCodec::from_stream(s).map(|c| (s.pid, c)))
                .flatten()
        });
        // The program: the first PMT seen, or one with video when the current one has none.
        // Its PMT is followed when it changes (other PIDs after an encoder restart).
        let take = match self.pmt_pid {
            None => true,
            Some(p) if p == pid => true,
            Some(_) => self.video.is_none() && video.is_some(),
        };
        if !take {
            return;
        }
        self.pmt_pid = Some(pid);
        let scte35: Vec<u16> = pmt
            .streams
            .iter()
            .filter(|s| gammity_ts::scte35::is_scte35_stream(s))
            .map(|s| s.pid)
            .collect();
        if scte35 != self.scte35 {
            self.scte35 = scte35;
            self.scte35_version += 1;
        }
        self.psi_known = true;
        let pcr_pid = (pmt.pcr_pid != PID_NULL).then_some(pmt.pcr_pid);
        if pcr_pid != self.pcr_pid {
            self.pcr_pid = pcr_pid;
            self.pcr_override = None;
            self.force_jump = true;
        }
        match video {
            Some((vpid, codec)) => {
                let same = self
                    .video
                    .as_ref()
                    .is_some_and(|(p, s)| *p == vpid && s.codec() == codec);
                if !same {
                    self.video = Some((vpid, KeyframeScanner::new(codec)));
                    self.video_starts.clear();
                    self.video_scrambled = false;
                    self.scramble_run = 0;
                    self.scramble_known = false;
                }
            }
            None => {
                self.video = None;
                self.video_scrambled = false;
                self.scramble_run = 0;
                self.scramble_known = false;
            }
        }
    }

    /// A PCR of the followed PID at packet `index`. Returns whether it ended a real interval
    /// (not the first PCR, nor a jump).
    fn pcr(&mut self, raw: u64, flagged: bool, index: u64) -> bool {
        let mut interval = false;
        let pending_from = self.first + self.timed as u64;
        let count = (index + 1).saturating_sub(pending_from);
        let force = std::mem::take(&mut self.force_jump);
        let step = match self.last_pcr {
            None => 0,
            Some(last) => {
                let delta = gammity_ts::Pcr::from_27mhz(raw)
                    .signed_ticks_since(gammity_ts::Pcr::from_27mhz(last));
                let bytes = self
                    .last_pcr_index
                    .map_or(count, |l| index.saturating_sub(l))
                    * TS_PACKET_SIZE as u64;
                if force || flagged || delta <= 0 || delta.unsigned_abs() > MAX_PCR_STEP {
                    if self.jumps.back().is_none_or(|&j| j < pending_from) {
                        self.jumps.push_back(index);
                    }
                    self.estimate(count * TS_PACKET_SIZE as u64)
                } else {
                    let delta = delta.unsigned_abs();
                    let rate = bytes * 8 * CLOCK_HZ / delta;
                    // Smoothed; it only sizes the steps that are estimated.
                    self.rate_bps = ((self.rate_bps * 7 + rate) / 8).max(1);
                    interval = true;
                    delta
                }
            }
        };
        self.last_pcr = Some(raw);
        self.last_pcr_index = Some(index);
        self.assign(count as usize, step);
        interval
    }

    /// The step for `bytes` at the estimated bit rate (bounded like the step of a jump).
    fn estimate(&self, bytes: u64) -> u64 {
        (bytes * 8 * CLOCK_HZ / self.rate_bps.max(1)).clamp(MIN_JUMP_STEP, MAX_JUMP_STEP)
    }

    /// Gives the next `count` pending packets their time, spread over `step`.
    fn assign(&mut self, count: usize, step: u64) {
        if count == 0 {
            return;
        }
        let start = self.clock;
        let from = self.timed;
        for k in 0..count {
            if let Some(t) = self.times.get_mut(from + k) {
                *t = start + step * (k as u64 + 1) / count as u64;
            }
        }
        self.clock = start + step;
        self.timed = from + count;
    }

    /// Too much data waits for a PCR: time it by the estimated bit rate.
    fn time_by_rate(&mut self) {
        let pending = self.pending();
        if pending * TS_PACKET_SIZE <= MAX_UNTIMED_BYTES {
            return;
        }
        let ticks = (pending * TS_PACKET_SIZE) as u64 * 8 * CLOCK_HZ / self.rate_bps.max(1);
        self.rate_timed += pending as u64;
        self.assign(pending, ticks);
        // The next real PCR re-anchors the clock.
        self.force_jump = true;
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
    fn cut(&mut self, at: u64, decided_at: u64, key: Option<u64>, clock: bool) {
        if at < self.first {
            return;
        }
        if at == self.first {
            if self.cuts.is_empty() {
                // The data being collected starts right here.
                self.first_starts = true;
                self.first_key = key;
                self.first_clock = clock;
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
            clock,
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
        if span > MAX_UNIT_TICKS || bytes > self.cap {
            let at = self.first + self.timed as u64 - 1;
            self.cut(at, at, None, false);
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
                self.first_clock = c.clock;
                continue;
            }
            let end = self.times[len];
            let data: Vec<u8> = self.data.drain(..len * TS_PACKET_SIZE).collect();
            let times: Vec<u64> = self.times.drain(..len).collect();
            self.timed -= len;
            let start = self.first;
            let end_index = start + len as u64;
            self.first = end_index;
            while self.pushes.get(1).is_some_and(|&(i, _)| i <= start) {
                self.pushes.pop_front();
            }
            let received = self.pushes.front().map_or(now, |&(_, at)| at);

            let mut clean = take_range(&mut self.dirty, start, end_index).is_empty();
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
            let jumps = take_range(&mut self.jumps, start, end_index)
                .into_iter()
                .map(|i| (i - start) as usize)
                .collect();
            let unit_start = self.first_starts;
            let key = if unit_start { self.first_key } else { None };
            let clock_key = key.is_some() && self.first_clock;
            match cut {
                Some(c) => {
                    self.cuts.pop_front();
                    self.first_starts = true;
                    self.first_key = c.key;
                    self.first_clock = c.clock;
                }
                None => {
                    self.first_starts = false;
                    self.first_key = None;
                    self.first_clock = false;
                }
            }
            out.push(Unit {
                source: self.source,
                key,
                clock_key,
                next_key: cut.and_then(|c| c.key),
                data,
                times,
                end,
                clean,
                tail_known,
                unit_start,
                jumps,
                arrived: now,
                received,
            });
        }
    }
}

/// Removes the entries below `end` from a sorted queue; returns those at or after `start`.
fn take_range(queue: &mut VecDeque<u64>, start: u64, end: u64) -> Vec<u64> {
    let mut hit = Vec::new();
    while let Some(&i) = queue.front() {
        if i >= end {
            break;
        }
        if i >= start {
            hit.push(i);
        }
        queue.pop_front();
    }
    hit
}
