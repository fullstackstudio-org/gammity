//! Transport stream analyzer.
//!
//! The same [`Analyzer`] runs in two places:
//!
//! - per input, on the raw TS of a source: feed every received chunk with
//!   [`Analyzer::feed_chunk`] (or [`Analyzer::feed`] for raw bytes);
//! - per stream, on the outgoing TS: append an [`AnalyzerStage`] as the last pipeline stage.
//!
//! The analyzer itself is single-threaded state owned by whoever feeds it. What other tasks
//! (API, backup controller) read lives in an [`AnalyzerHandle`]: atomic counters, a per-PID
//! table republished once per bitrate window through `ArcSwap`, the PAT/PMT model on a
//! `watch` channel that is republished only when a section CRC changes, and the full PSI/SI
//! tree ([`psi_tree`]) on a second `watch` channel, republished at most once per window and
//! only when a section CRC changed. The packet path takes no lock and only allocates when a
//! new PID shows up (its state slot) or a PSI/SI section changes.
//!
//! Measured: packets, bitrate (total and per PID, 1 s window), CC errors per PID, sync byte
//! errors, TEI, the scrambled flag (`transport_scrambling_control`), PES errors ([`pes`]),
//! PCR interval, discontinuities and jitter ([`pcr`]), "on air", the PAT/PMT model and the
//! PSI/SI tree (CAT, NIT, SDT, EIT p/f, TDT/TOT), the closed caption channels of video
//! PIDs (the caption data in the first packet of every video PES), and the ETSI TR 101 290
//! indicators ([`tr101290`]), published once per window like the PID table.
//!
//! "On air" means: the PAT and a PMT are known *and* elementary-stream data arrived in the
//! last window. PSI alone does not count, because the stream's PSI carousel keeps sending
//! PAT/PMT while the input is stalled; counting those bytes would keep a dead stream on air.
//!
//! # State budget
//!
//! The measurement state is fixed size per PID: a 16 KiB PID-to-slot array, about 56 bytes
//! per PID seen ([`pids`]) and at most [`pcr::MAX_PCR_PIDS`] PCR trackers of about 130 bytes.
//! With 200 PIDs that is about 30 KiB ([`Analyzer::state_bytes`]). The PSI/SI tree and the
//! section reassembly buffers (4 KiB per PSI/SI PID, allocated on its first section) come on
//! top of that, and so do the TR 101 290 timers per sub-table and the error-rate buckets of
//! an indicator (about 500 bytes, allocated on its first error).

pub mod bitrate;
pub mod cc;
pub mod eit_tap;
pub mod pcr;
pub mod pes;
pub mod pids;
pub mod psi;
pub mod psi_tree;
pub mod tr101290;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arc_swap::{ArcSwap, ArcSwapOption};
use gammity_ts::TsPacket;
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::batch::TsBatch;
use crate::chunk::TsChunk;
use crate::stats::Counter;
use crate::stream::{PacketStage, StageCtx};

pub use bitrate::{BitrateWindow, DEFAULT_WINDOW, bps};
pub use cc::{CcEvent, CcState};
pub use eit_tap::{SectionSubscription, SectionTaps, TapSection, TapStats};
pub use pcr::{PcrEvent, PcrSnapshot, PcrTracker};
pub use pes::{PesEvent, PesState};
pub use pids::PidSnapshot;
pub use psi::{PmtEntry, ProgramFilter, PsiChange, PsiSnapshot, PsiTracker};
pub use psi_tree::{EitPf, PsiTreeSnapshot, SiSnapshot, SiTracker};
pub use tr101290::{
    Indicator, IndicatorSnapshot, IndicatorStatus, TimeBase, Tr101290Scope, Tr101290Snapshot,
};

use pids::{NO_PCR, PidTable};
use psi::PidSet;

/// Shared, lock-free view of one analyzer. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct AnalyzerHandle(Arc<Shared>);

/// Marks an unknown stream time.
const NO_TIME: u64 = u64::MAX;

struct Shared {
    packets: Counter,
    /// Elementary-stream packets (not PSI/SI, not null), for the failover health check.
    es_packets: Counter,
    cc_errors: Counter,
    sync_errors: Counter,
    tei_errors: Counter,
    pes_start_errors: Counter,
    pes_length_errors: Counter,
    pcr_discontinuities: Counter,
    pcr_repetition_errors: Counter,
    /// Gauges, updated when a window closes.
    bitrate_bps: Counter,
    onair: Counter,
    scrambled: Counter,
    /// Largest PCR jitter of any PID in the last window, nanoseconds.
    pcr_jitter_ns: Counter,
    /// TDT/TOT time as Unix seconds (two's complement), or [`NO_TIME`].
    stream_time: Counter,
    pids: ArcSwap<Vec<PidSnapshot>>,
    psi: watch::Sender<Option<Arc<PsiSnapshot>>>,
    tree: watch::Sender<Option<Arc<PsiTreeSnapshot>>>,
    /// SCTE-35 cues (locked only when a cue arrives or is read).
    scte35: std::sync::Mutex<crate::scte35::Scte35Log>,
    /// The TR 101 290 report of the last window that changed it.
    tr101290: ArcSwapOption<Tr101290Snapshot>,
    /// Bumped to ask the analyzer to reset its TR 101 290 counters.
    tr101290_reset: AtomicU64,
}

impl fmt::Debug for AnalyzerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnalyzerHandle")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl Default for AnalyzerHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl AnalyzerHandle {
    /// Creates an empty handle.
    pub fn new() -> Self {
        let stream_time = Counter::default();
        stream_time.set(NO_TIME);
        Self(Arc::new(Shared {
            packets: Counter::default(),
            es_packets: Counter::default(),
            cc_errors: Counter::default(),
            sync_errors: Counter::default(),
            tei_errors: Counter::default(),
            pes_start_errors: Counter::default(),
            pes_length_errors: Counter::default(),
            pcr_discontinuities: Counter::default(),
            pcr_repetition_errors: Counter::default(),
            bitrate_bps: Counter::default(),
            onair: Counter::default(),
            scrambled: Counter::default(),
            pcr_jitter_ns: Counter::default(),
            stream_time,
            pids: ArcSwap::from_pointee(Vec::new()),
            psi: watch::Sender::new(None),
            tree: watch::Sender::new(None),
            scte35: std::sync::Mutex::default(),
            tr101290: ArcSwapOption::empty(),
            tr101290_reset: AtomicU64::new(0),
        }))
    }

    /// The latest TR 101 290 report (`None` before the first window, or when nothing feeds
    /// this handle any more).
    pub fn tr101290(&self) -> Option<Arc<Tr101290Snapshot>> {
        self.0.tr101290.load_full()
    }

    /// Revision of the latest TR 101 290 report (0 when there is none), without cloning it.
    pub fn tr101290_revision(&self) -> u64 {
        self.0.tr101290.load().as_ref().map_or(0, |r| r.revision)
    }

    /// Asks the analyzer to reset its TR 101 290 counters; it does so when its next window
    /// closes (within a second).
    pub fn reset_tr101290(&self) {
        self.0.tr101290_reset.fetch_add(1, Ordering::Relaxed);
    }

    fn scte35_log(&self) -> std::sync::MutexGuard<'_, crate::scte35::Scte35Log> {
        self.0
            .scte35
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The latest SCTE-35 cues, oldest first (see [`crate::scte35`]).
    pub fn scte35_recent(&self) -> Vec<Arc<crate::scte35::Scte35Record>> {
        self.scte35_log().recent()
    }

    /// The SCTE-35 cues recorded after sequence number `seq`, oldest first.
    pub fn scte35_after(&self, seq: u64) -> Vec<Arc<crate::scte35::Scte35Record>> {
        self.scte35_log().after(seq)
    }

    /// Sequence number of the newest SCTE-35 cue (0 when none).
    pub fn scte35_last_seq(&self) -> u64 {
        self.scte35_log().last_seq()
    }

    /// Distinct SCTE-35 sections seen, per command name.
    pub fn scte35_counts(&self) -> Vec<(&'static str, u64)> {
        self.scte35_log().counts()
    }

    /// Copies the counters and the latest published tables.
    pub fn snapshot(&self) -> AnalyzerSnapshot {
        let s = &self.0;
        let time = s.stream_time.get();
        AnalyzerSnapshot {
            packets: s.packets.get(),
            cc_errors: s.cc_errors.get(),
            sync_errors: s.sync_errors.get(),
            tei_errors: s.tei_errors.get(),
            pes_start_errors: s.pes_start_errors.get(),
            pes_length_errors: s.pes_length_errors.get(),
            pcr_discontinuities: s.pcr_discontinuities.get(),
            pcr_repetition_errors: s.pcr_repetition_errors.get(),
            pcr_jitter_ns: s.pcr_jitter_ns.get(),
            stream_time_unix: (time != NO_TIME).then_some(time.cast_signed()),
            bitrate_bps: s.bitrate_bps.get(),
            onair: s.onair.get() != 0,
            scrambled: s.scrambled.get() != 0,
            pids: s.pids.load_full(),
            psi: s.psi.borrow().clone(),
        }
    }

    /// The latest PAT/PMT model, if any was received.
    pub fn psi(&self) -> Option<Arc<PsiSnapshot>> {
        self.0.psi.borrow().clone()
    }

    /// Subscribes to PAT/PMT model changes.
    pub fn subscribe_psi(&self) -> watch::Receiver<Option<Arc<PsiSnapshot>>> {
        self.0.psi.subscribe()
    }

    /// The latest full PSI/SI tree, if any table was received.
    pub fn psi_tree(&self) -> Option<Arc<PsiTreeSnapshot>> {
        self.0.tree.borrow().clone()
    }

    /// Revision of the latest PSI/SI tree (0 when there is none), without cloning it.
    pub fn psi_tree_revision(&self) -> u64 {
        self.0.tree.borrow().as_ref().map_or(0, |t| t.revision)
    }

    /// Subscribes to PSI/SI tree changes.
    pub fn subscribe_psi_tree(&self) -> watch::Receiver<Option<Arc<PsiTreeSnapshot>>> {
        self.0.tree.subscribe()
    }

    /// Latest TDT/TOT time, Unix seconds (without copying the tables).
    pub fn stream_time_unix(&self) -> Option<i64> {
        let time = self.0.stream_time.get();
        (time != NO_TIME).then_some(time.cast_signed())
    }

    /// Packets analyzed (same as the snapshot's `packets`, without copying the tables).
    pub fn packets(&self) -> u64 {
        self.0.packets.get()
    }

    /// Elementary-stream packets analyzed (not PSI/SI, not null packets).
    pub fn es_packets(&self) -> u64 {
        self.0.es_packets.get()
    }

    /// Continuity errors over all PIDs.
    pub fn cc_errors(&self) -> u64 {
        self.0.cc_errors.get()
    }

    /// Whether a scrambled packet was seen in the last closed window.
    pub fn scrambled(&self) -> bool {
        self.0.scrambled.get() != 0
    }

    /// Clears what describes the live signal (bitrate, on air, scrambled, PID table, PSI) when
    /// nothing feeds this handle any more, for example a standby input that was stopped.
    /// Counters stay.
    pub fn clear_live(&self) {
        let s = &self.0;
        s.bitrate_bps.set(0);
        s.onair.set(0);
        s.scrambled.set(0);
        s.pcr_jitter_ns.set(0);
        s.stream_time.set(NO_TIME);
        s.pids.store(Arc::new(Vec::new()));
        s.psi.send_if_modified(|psi| psi.take().is_some());
        s.tree.send_if_modified(|tree| tree.take().is_some());
        s.tr101290.store(None);
    }
}

/// Plain copy of an analyzer's published state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzerSnapshot {
    /// Packets analyzed.
    pub packets: u64,
    /// Continuity errors over all PIDs.
    pub cc_errors: u64,
    /// Packets that did not start with the sync byte.
    pub sync_errors: u64,
    /// Packets with `transport_error_indicator` set.
    pub tei_errors: u64,
    /// PES unit starts without a valid PES header.
    pub pes_start_errors: u64,
    /// PES packets whose payload did not match their declared length.
    pub pes_length_errors: u64,
    /// Unflagged PCR discontinuities over all PIDs.
    pub pcr_discontinuities: u64,
    /// PCR intervals above 40 ms over all PIDs.
    pub pcr_repetition_errors: u64,
    /// Largest PCR jitter of any PID in the last window, nanoseconds.
    pub pcr_jitter_ns: u64,
    /// Latest TDT/TOT time, Unix seconds.
    pub stream_time_unix: Option<i64>,
    /// Total bitrate over the last closed window.
    pub bitrate_bps: u64,
    /// Elementary-stream data (not PSI/SI, not null packets) arrived in the last window and
    /// a PAT plus at least one PMT is known.
    pub onair: bool,
    /// A scrambled packet was seen in the last closed window.
    pub scrambled: bool,
    /// Per-PID table of the last closed window, sorted by PID.
    pub pids: Arc<Vec<PidSnapshot>>,
    /// PAT/PMT model.
    pub psi: Option<Arc<PsiSnapshot>>,
}

/// Per-call totals, added to the shared counters once per batch.
#[derive(Default)]
struct Totals {
    count: u64,
    es: u64,
    cc_errors: u64,
    sync_errors: u64,
    tei: u64,
    pes_start: u64,
    pes_length: u64,
    pcr_disc: u64,
    pcr_rep: u64,
    psi_changed: bool,
    /// TR 101 290 errors per indicator.
    tr: tr101290::Tally,
}

/// The analyzer. See the module docs.
pub struct Analyzer {
    handle: AnalyzerHandle,
    window: BitrateWindow,
    pids: PidTable,
    pcrs: Vec<PcrTracker>,
    psi: PsiTracker,
    si: SiTracker,
    /// Elementary PIDs that carry PES (from the PMTs); others are not PES-checked.
    pes_pids: PidSet,
    /// A PSI/SI section changed since the tree was last published.
    tree_dirty: bool,
    /// Elementary-stream packets in the current window (see [`FIRST_ES_PID`]).
    window_es_packets: u64,
    /// Reference for arrival timestamps.
    epoch: Instant,
    /// Caption detection per video PID.
    captions: Vec<CaptionProbe>,
    /// Scratch space for caption triplets.
    triplets: Vec<gammity_ts::cea608::CcTriplet>,
    /// Section reassembly per SCTE-35 PID of the PMTs.
    scte35: Vec<(u16, gammity_ts::SectionAssembler)>,
    /// The stream clock an SCTE-35 cue is measured against (90 kHz): the PTS of the latest
    /// video PES start, or, as long as no video PTS was seen, the base of the latest PCR.
    /// One word to keep the measurement state small (see [`Analyzer::state_bytes`]).
    clock: CueClock,
    /// TR 101 290 state.
    tr: tr101290::Tr101290,
    /// The part of the multiplex TR 101 290 expects (see [`Analyzer::set_tr101290_scope`]);
    /// `None`: everything. Boxed: it is configuration, and absent for most analyzers.
    tr_scope: Option<Box<tr101290::Tr101290Scope>>,
    /// The reset request of the handle last acted on.
    tr_reset_seen: u64,
    /// Arrival time of the current batch, nanoseconds since `epoch`.
    now_ns: u64,
}

/// The SCTE-35 stream clock in one word: the 33-bit value, bit 63 set when it is a video PTS;
/// all ones when there is none yet.
#[derive(Debug, Clone, Copy)]
struct CueClock(u64);

impl CueClock {
    const NONE: Self = Self(u64::MAX);
    const VIDEO: u64 = 1 << 63;
    const VALUE: u64 = (1 << 33) - 1;

    /// A video PTS: always taken.
    fn video(&mut self, pts: u64) {
        self.0 = Self::VIDEO | (pts & Self::VALUE);
    }

    /// A PCR base: taken until a video PTS was seen.
    fn pcr(&mut self, base: u64) {
        if self.0 == u64::MAX || self.0 & Self::VIDEO == 0 {
            self.0 = base & Self::VALUE;
        }
    }

    fn get(self) -> Option<u64> {
        (self.0 != u64::MAX).then_some(self.0 & Self::VALUE)
    }
}

/// Windows a caption channel stays listed after it was last seen.
const CAPTION_LINGER_WINDOWS: u8 = 10;
/// Video PIDs whose captions are looked for at most.
const MAX_CAPTION_PIDS: usize = 8;

/// Looks for CEA-608/708 data in the first packet of every PES of one video PID.
#[derive(Debug)]
struct CaptionProbe {
    pid: u16,
    codec: gammity_ts::cea608::CcCodec,
    probe: gammity_ts::cea608::ChannelProbe,
    /// Channels seen in the current window.
    window: u8,
    /// Windows since each of the five channel bits was last seen.
    age: [u8; 5],
}

impl CaptionProbe {
    /// The channels seen recently, rolled once per window.
    fn roll(&mut self) -> u8 {
        let mut mask = 0;
        for (bit, age) in self.age.iter_mut().enumerate() {
            if self.window & 1 << bit != 0 {
                *age = 0;
            } else {
                *age = age.saturating_add(1);
            }
            if *age < CAPTION_LINGER_WINDOWS {
                mask |= 1 << bit;
            }
        }
        self.window = 0;
        mask
    }
}

/// First PID that is not reserved for PSI/SI tables (PAT, CAT, NIT, SDT, EIT, TDT, ...).
const FIRST_ES_PID: u16 = 0x0020;
const PID_NULL: u16 = 0x1FFF;
/// PID of the DVB running status table.
const PID_RST: u16 = 0x0013;

impl fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Analyzer")
            .field("pids", &self.pids)
            .field("pcrs", &self.pcrs.len())
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

/// Stream types that carry sections, not PES (private sections, DSM-CC, SCTE-35).
fn carries_pes(stream_type: u8) -> bool {
    !matches!(stream_type, 0x05 | 0x0A..=0x0D | 0x86)
}

impl Analyzer {
    /// Creates an analyzer publishing into `handle`, with the default 1 s window.
    pub fn new(handle: AnalyzerHandle) -> Self {
        Self::with_window(handle, DEFAULT_WINDOW)
    }

    /// Creates an analyzer with a custom bitrate window.
    pub fn with_window(handle: AnalyzerHandle, window: Duration) -> Self {
        Self {
            handle,
            window: BitrateWindow::new(window),
            pids: PidTable::new(),
            pcrs: Vec::new(),
            psi: PsiTracker::new(ProgramFilter::All),
            si: SiTracker::new(),
            pes_pids: PidSet::default(),
            tree_dirty: false,
            window_es_packets: 0,
            epoch: Instant::now(),
            captions: Vec::new(),
            triplets: Vec::new(),
            scte35: Vec::new(),
            clock: CueClock::NONE,
            tr: tr101290::Tr101290::new(),
            tr_scope: None,
            tr_reset_seen: 0,
            now_ns: 0,
        }
    }

    /// The handle this analyzer publishes into.
    pub fn handle(&self) -> &AnalyzerHandle {
        &self.handle
    }

    /// Bytes of measurement state (PID table and PCR trackers), excluding the PSI/SI tree
    /// and the section reassembly buffers. See the module docs.
    pub fn state_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.pids.state_bytes()
            + self.pcrs.capacity() * std::mem::size_of::<PcrTracker>()
            + std::mem::size_of::<PidSet>()
    }

    /// Analyzes a chunk received at `now`.
    pub fn feed_chunk(&mut self, chunk: &TsChunk, now: Instant) {
        self.feed_packets(chunk.packets(), now);
    }

    /// Analyzes raw bytes (whole packets; a trailing partial packet is ignored).
    pub fn feed(&mut self, data: &[u8], now: Instant) {
        self.feed_packets(data.as_chunks::<TS_PACKET_SIZE>().0.iter(), now);
    }

    /// Analyzes a sequence of packets received at `now`.
    pub fn feed_packets<'a>(
        &mut self,
        packets: impl Iterator<Item = &'a [u8; TS_PACKET_SIZE]>,
        now: Instant,
    ) {
        let arrival_ns =
            u64::try_from(now.saturating_duration_since(self.epoch).as_nanos()).unwrap_or(u64::MAX);
        self.now_ns = arrival_ns;
        self.tr.begin_batch(arrival_ns);
        let mut t = Totals::default();
        for raw in packets {
            self.packet(raw, arrival_ns, &mut t);
        }
        // The checks the analyzer already does are TR 101 290 indicators as well.
        for (indicator, n) in [
            (Indicator::SyncByteError, t.sync_errors),
            (Indicator::TransportError, t.tei),
            (Indicator::ContinuityCountError, t.cc_errors),
            (Indicator::PcrRepetitionError, t.pcr_rep),
            (Indicator::PcrDiscontinuityIndicatorError, t.pcr_disc),
        ] {
            if let Some(slot) = t.tr.get_mut(indicator.index()) {
                *slot = slot.saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
            }
        }
        self.tr.batch(t.count, &t.tr, arrival_ns);
        self.window_es_packets = self.window_es_packets.saturating_add(t.es);
        let s = &self.handle.0;
        s.packets.add(t.count);
        for (counter, n) in [
            (&s.es_packets, t.es),
            (&s.cc_errors, t.cc_errors),
            (&s.sync_errors, t.sync_errors),
            (&s.tei_errors, t.tei),
            (&s.pes_start_errors, t.pes_start),
            (&s.pes_length_errors, t.pes_length),
            (&s.pcr_discontinuities, t.pcr_disc),
            (&s.pcr_repetition_errors, t.pcr_rep),
        ] {
            if n > 0 {
                counter.add(n);
            }
        }
        self.window
            .add(t.count.saturating_mul(TS_PACKET_SIZE as u64));
        if t.psi_changed {
            let snap = Arc::new(self.psi.snapshot());
            s.psi.send_replace(Some(snap));
        }
        self.tick(now);
    }

    /// Analyzes one packet.
    #[inline]
    fn packet(&mut self, raw: &[u8; TS_PACKET_SIZE], arrival_ns: u64, t: &mut Totals) {
        t.count += 1;
        self.tr.packet_index += 1;
        if raw[0] != SYNC_BYTE {
            t.sync_errors += 1;
            if self.tr.sync_bad() {
                tr101290::bump(&mut t.tr, Indicator::TsSyncLoss);
            }
            return;
        }
        self.tr.sync_good();
        let p = TsPacket::new(raw);
        if p.tei() {
            t.tei += 1;
            return;
        }
        let pid = p.pid();
        let is_pes = self.pes_pids.contains(pid);
        let idx = self.pids.index(pid);
        let state = &mut self.pids.pids[idx];
        state.packets += 1;
        state.window_packets = state.window_packets.saturating_add(1);
        // The continuity counter of null packets is undefined (ISO/IEC 13818-1, 2.4.3.3); a CBR
        // multiplex often sends them all with the same counter.
        let cc = if pid == PID_NULL {
            CcEvent::Ok
        } else {
            state.cc.check(&p)
        };
        if cc == CcEvent::Error {
            state.cc_errors += 1;
            t.cc_errors += 1;
            state.pes.invalidate();
        }
        if p.is_scrambled() {
            state.window_scrambled = true;
            state.pes.invalidate();
        } else if is_pes && cc != CcEvent::Duplicate {
            match state.pes.push(&p) {
                PesEvent::Ok => {}
                PesEvent::StartError => {
                    state.pes_start_errors = state.pes_start_errors.saturating_add(1);
                    t.pes_start += 1;
                }
                PesEvent::LengthError => {
                    state.pes_length_errors = state.pes_length_errors.saturating_add(1);
                    t.pes_length += 1;
                }
            }
            if p.pusi() && self.tr.wants_pts(pid) && p.payload().is_some_and(tr101290::pes_has_pts)
            {
                self.tr.pts(pid, arrival_ns, &mut t.tr);
            }
        }
        // PCR flag: adaptation field present, at least 7 bytes long, PCR_flag set.
        if raw[3] & 0x20 != 0 && raw[4] >= 7 && raw[5] & 0x10 != 0 {
            let mut slot = state.pcr;
            if slot == NO_PCR && self.pcrs.len() < pcr::MAX_PCR_PIDS {
                // Fits: MAX_PCR_PIDS is below NO_PCR.
                slot = u8::try_from(self.pcrs.len()).unwrap_or(NO_PCR);
                self.pcrs.push(PcrTracker::new(pid));
                state.pcr = slot;
            }
            if let (Some(tracker), Some(value)) = (self.pcrs.get_mut(usize::from(slot)), p.pcr()) {
                self.clock.pcr(value.base);
                let ticks = value.to_27mhz();
                let event = tracker.push(ticks, arrival_ns, raw[5] & 0x80 != 0);
                match event {
                    PcrEvent::Discontinuity => t.pcr_disc += 1,
                    PcrEvent::Repetition => t.pcr_rep += 1,
                    _ => {}
                }
                let continuous = matches!(event, PcrEvent::Ok | PcrEvent::Repetition);
                self.tr
                    .pcr(usize::from(slot), ticks, continuous, arrival_ns, &mut t.tr);
            }
        }
        if p.pusi()
            && !self.captions.is_empty()
            && let Some(c) = self.captions.iter_mut().find(|c| c.pid == pid)
            && let Some(payload) = p.payload()
            && let Ok(h) = gammity_ts::PesHeader::parse(payload)
            && let Some(es) = payload.get(h.payload_offset..)
        {
            if let Some(pts) = h.pts {
                self.clock.video(pts);
            }
            self.triplets.clear();
            gammity_ts::cea608::extract(c.codec, es, &mut self.triplets);
            for t in &self.triplets {
                c.probe.push(t);
            }
            c.window |= c.probe.seen();
            c.probe.clear();
        }
        if self.psi.is_psi_pid(pid) {
            if p.is_scrambled() {
                // PAT and PMT must be sent in the clear.
                let which = if pid == 0 {
                    Indicator::PatError2
                } else {
                    Indicator::PmtError2
                };
                tr101290::bump(&mut t.tr, which);
            }
            let (tr, tally) = (&mut self.tr, &mut t.tr);
            let change = self.psi.push_observed(&p, |pid, section| {
                tr.on_section(pid, section, arrival_ns, tally);
            });
            if change.any() {
                t.psi_changed = true;
                self.on_psi_change();
            }
        } else if self.si.is_si_pid(pid) {
            let (tr, tally) = (&mut self.tr, &mut t.tr);
            self.tree_dirty |= self.si.push_observed(&p, |pid, section| {
                tr.on_section(pid, section, arrival_ns, tally);
            });
        } else if pid == PID_RST {
            self.tr.rst_packet(&p, arrival_ns, &mut t.tr);
        } else if pid >= FIRST_ES_PID && pid != PID_NULL {
            t.es += 1;
            if !self.scte35.is_empty()
                && let Some((_, asm)) = self.scte35.iter_mut().find(|(p, _)| *p == pid)
            {
                let clock = self.clock.get();
                let handle = &self.handle;
                asm.push(&p, |section| {
                    if section.first() == Some(&gammity_ts::scte35::TABLE_ID) {
                        let at = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        handle.scte35_log().push_clocked(pid, section, at, clock);
                    }
                });
            }
        }
    }

    /// Follows a PAT/PMT change: PES PIDs, the NIT PID, and the tree.
    fn on_psi_change(&mut self) {
        self.tree_dirty = true;
        self.si
            .set_nit_pid(self.psi.pat().and_then(gammity_ts::Pat::network_pid));
        self.pes_pids.clear();
        let mut video = Vec::new();
        let mut scte = Vec::new();
        for (_, _, pmt) in self.psi.programs() {
            for es in pmt.iter().flat_map(|p| p.streams.iter()) {
                if gammity_ts::scte35::is_scte35_stream(es) && !scte.contains(&es.pid) {
                    scte.push(es.pid);
                }
                if carries_pes(es.stream_type) {
                    self.pes_pids.insert(es.pid);
                }
                let codec = match es.codec() {
                    gammity_ts::Codec::H264 => gammity_ts::cea608::CcCodec::H264,
                    gammity_ts::Codec::Hevc => gammity_ts::cea608::CcCodec::Hevc,
                    gammity_ts::Codec::Mpeg2Video => gammity_ts::cea608::CcCodec::Mpeg2,
                    _ => continue,
                };
                if video.len() < MAX_CAPTION_PIDS {
                    video.push((es.pid, codec));
                }
            }
        }
        self.tr.set_psi(self.psi_refs(), self.now_ns);
        self.scte35.retain(|(pid, _)| scte.contains(pid));
        for pid in scte {
            if !self.scte35.iter().any(|(p, _)| *p == pid) {
                self.scte35.push((pid, gammity_ts::SectionAssembler::new()));
            }
        }
        self.captions.retain(|c| video.contains(&(c.pid, c.codec)));
        for (pid, codec) in video {
            if !self.captions.iter().any(|c| c.pid == pid) {
                self.captions.push(CaptionProbe {
                    pid,
                    codec,
                    probe: gammity_ts::cea608::ChannelProbe::default(),
                    window: 0,
                    age: [CAPTION_LINGER_WINDOWS; 5],
                });
            }
        }
    }

    /// Sets the part of the multiplex this analyzer is expected to carry (the program an
    /// input selects, a PID filter): TR 101 290 only expects the PIDs of those programs.
    pub fn set_tr101290_scope(&mut self, scope: tr101290::Tr101290Scope) {
        let scope = (scope != tr101290::Tr101290Scope::default()).then(|| Box::new(scope));
        if scope != self.tr_scope {
            self.tr_scope = scope;
            if self.psi.pat().is_some() {
                self.tr.set_psi(self.psi_refs(), self.now_ns);
            }
        }
    }

    /// What TR 101 290 needs to know of the PAT and PMTs. Only the expected programs (the
    /// scope) are timed and expected; the PIDs of every program count as referenced.
    fn psi_refs(&self) -> tr101290::PsiRefs {
        let everything = tr101290::Tr101290Scope::default();
        let scope = self.tr_scope.as_deref().unwrap_or(&everything);
        let mut refs = tr101290::PsiRefs {
            nit_pid: self.psi.pat().and_then(gammity_ts::Pat::network_pid),
            complete: self.psi.pat().is_some(),
            ..tr101290::PsiRefs::default()
        };
        for (number, pmt_pid, pmt) in self.psi.programs() {
            refs.referenced_pids.push(pmt_pid);
            let expected = scope.program(number) && scope.pid(pmt_pid);
            if expected {
                refs.pmt_pids.push(pmt_pid);
            }
            let Some(pmt) = pmt else {
                refs.complete &= !expected;
                continue;
            };
            tr101290::ca_pids(&pmt.program_descriptors, &mut refs.referenced_pids);
            if pmt.pcr_pid != PID_NULL {
                refs.referenced_pids.push(pmt.pcr_pid);
                if expected && scope.pid(pmt.pcr_pid) {
                    refs.expected_pids.push(pmt.pcr_pid);
                }
            }
            for es in &pmt.streams {
                refs.referenced_pids.push(es.pid);
                tr101290::ca_pids(&es.descriptors, &mut refs.referenced_pids);
                // Only video and audio have regular data; SCTE-35, data, subtitles and
                // teletext may stay away for a long time (TR 101 290 1.6 leaves the choice
                // of PIDs to the user).
                if expected
                    && scope.pid(es.pid)
                    && matches!(
                        es.kind(),
                        gammity_ts::StreamKind::Video | gammity_ts::StreamKind::Audio
                    )
                {
                    refs.expected_pids.push(es.pid);
                    refs.pts_pids.push(es.pid);
                }
            }
        }
        refs
    }

    /// Closes the bitrate window when due and publishes the per-PID table (and the PSI/SI
    /// tree when a section changed). Call this periodically too, so a source that stops
    /// sending is seen as off air.
    pub fn tick(&mut self, now: Instant) {
        let Some((elapsed, bytes)) = self.window.roll(now) else {
            return;
        };
        let now_ns =
            u64::try_from(now.saturating_duration_since(self.epoch).as_nanos()).unwrap_or(u64::MAX);
        let reset = self.handle.0.tr101290_reset.load(Ordering::Relaxed);
        if reset != self.tr_reset_seen {
            self.tr_reset_seen = reset;
            self.tr.reset_counts();
        }
        {
            // TR 101 290 per window: PID_error, Unreferenced_PID, CAT_error; before the
            // window counters of the PID table are cleared below.
            let pids = &self.pids;
            let present: Vec<u16> = if self.tr.psi_complete() {
                pids.pids
                    .iter()
                    .filter(|st| st.window_packets > 0 && !self.tr.is_known(st.pid))
                    .map(|st| st.pid)
                    .collect()
            } else {
                Vec::new()
            };
            let scrambled = pids.pids.iter().any(|st| st.window_scrambled);
            let nulls = pids.get(PID_NULL).is_some_and(|st| st.window_packets > 0);
            self.tr.window(
                &tr101290::WindowFacts {
                    now: now_ns,
                    elapsed_ns: u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
                    present: &present,
                    scrambled,
                    bps: bps(bytes, elapsed),
                    null_packets: nulls,
                },
                |pid| pids.get(pid).is_some_and(|st| st.window_packets > 0),
            );
        }
        let mut jitter = 0u64;
        let pcr_stats: Vec<PcrSnapshot> = self
            .pcrs
            .iter_mut()
            .map(|p| {
                let s = p.roll();
                jitter = jitter.max(s.jitter_ns);
                s
            })
            .collect();
        let captions: Vec<(u16, u8)> = self
            .captions
            .iter_mut()
            .map(|c| (c.pid, c.roll()))
            .collect();
        let mut any_scrambled = false;
        let mut table = Vec::with_capacity(self.pids.pids.len());
        for st in &mut self.pids.pids {
            st.bitrate_bps = bps(
                u64::from(st.window_packets) * TS_PACKET_SIZE as u64,
                elapsed,
            );
            st.scrambled = st.window_scrambled;
            any_scrambled |= st.scrambled;
            st.window_packets = 0;
            st.window_scrambled = false;
            table.push(PidSnapshot {
                pid: st.pid,
                packets: st.packets,
                cc_errors: st.cc_errors,
                bitrate_bps: st.bitrate_bps,
                scrambled: st.scrambled,
                pes_start_errors: u64::from(st.pes_start_errors),
                pes_length_errors: u64::from(st.pes_length_errors),
                pcr: pcr_stats.get(usize::from(st.pcr)).copied(),
                captions: captions
                    .iter()
                    .find(|(pid, _)| *pid == st.pid)
                    .map_or(0, |(_, m)| *m),
            });
        }
        table.sort_unstable_by_key(|p| p.pid);
        let has_psi = self.psi.pat().is_some() && self.psi.first_pmt().is_some();
        let es = std::mem::take(&mut self.window_es_packets);
        let s = &self.handle.0;
        // The total bitrate includes PSI (what really goes over the wire); "on air" needs
        // elementary-stream data, so a stalled input with a running PSI carousel is off air.
        s.bitrate_bps.set(bps(bytes, elapsed));
        s.scrambled.set(u64::from(any_scrambled));
        s.onair.set(u64::from(bytes > 0 && es > 0 && has_psi));
        s.pcr_jitter_ns.set(jitter);
        s.stream_time
            .set(self.si.time_unix().map_or(NO_TIME, i64::cast_unsigned));
        s.pids.store(Arc::new(table));
        if std::mem::take(&mut self.tree_dirty) {
            s.tree.send_replace(Some(psi_tree::tree(
                self.psi.snapshot(),
                self.si.snapshot(),
            )));
        }
        if let Some(report) = self.tr.publish(now_ns) {
            s.tr101290.store(Some(Arc::new(report)));
        }
    }

    /// Forgets continuity, PES, PCR and PSI state (for example after an input restart);
    /// counters stay.
    pub fn reset(&mut self) {
        for st in &mut self.pids.pids {
            st.cc.reset();
            st.pes.invalidate();
        }
        for p in &mut self.pcrs {
            p.reset();
        }
        self.psi.reset();
        self.si.reset();
        self.pes_pids.clear();
        self.tr.reset_timing();
    }
}

/// Pipeline stage that analyzes the outgoing TS of a stream. Put it last in the stage chain.
#[derive(Debug)]
pub struct AnalyzerStage {
    analyzer: Analyzer,
}

impl AnalyzerStage {
    /// Creates a stage publishing into `handle`. The handle may outlive an earlier pipeline
    /// of the same stream (restart, hot reload): until this pipeline has seen data, the
    /// stream is not on air, whatever the previous one published.
    pub fn new(handle: AnalyzerHandle) -> Self {
        handle.0.onair.set(0);
        handle.0.bitrate_bps.set(0);
        Self {
            analyzer: Analyzer::new(handle),
        }
    }
}

impl PacketStage for AnalyzerStage {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        self.analyzer.feed_packets(batch.iter(), ctx.now);
    }

    /// Wakes the stage chain when the window is due, so a stream whose input sends nothing
    /// at all still closes its window and is seen as off air.
    fn next_wakeup(&self) -> Option<Instant> {
        self.analyzer.window.due()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::TS_PACKET_SIZE;

    fn pkt(pid: u16, cc: u8, scrambled: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = (pid >> 8) as u8 & 0x1F;
        p[2] = pid as u8;
        p[3] = 0x10 | (cc & 0x0F) | if scrambled { 0x80 } else { 0 };
        p
    }

    #[test]
    fn counts_bitrate_cc_and_scrambling() {
        let h = AnalyzerHandle::new();
        let mut a = Analyzer::new(h.clone());
        let t0 = Instant::now();
        let mut data = Vec::new();
        for cc in 0..10u8 {
            data.extend_from_slice(&pkt(0x100, cc, false));
        }
        // CC jump on 0x101 and a scrambled packet.
        data.extend_from_slice(&pkt(0x101, 0, true));
        data.extend_from_slice(&pkt(0x101, 5, true));
        let mut bad = pkt(0x102, 0, false);
        bad[0] = 0;
        data.extend_from_slice(&bad);
        a.feed(&data, t0);
        a.tick(t0 + Duration::from_secs(1));
        let s = h.snapshot();
        assert_eq!(s.packets, 13);
        assert_eq!(s.cc_errors, 1);
        assert_eq!(s.sync_errors, 1);
        assert!(s.scrambled);
        assert!(!s.onair, "no PSI yet");
        assert_eq!(s.bitrate_bps, 13 * 188 * 8);
        let p100 = s.pids.iter().find(|p| p.pid == 0x100).expect("pid");
        assert_eq!(
            (p100.packets, p100.cc_errors, p100.bitrate_bps),
            (10, 0, 10 * 188 * 8)
        );
        let p101 = s.pids.iter().find(|p| p.pid == 0x101).expect("pid");
        assert_eq!(p101.cc_errors, 1);
        assert!(p101.scrambled);

        // A silent second window: bitrate drops to zero and the scrambled flag clears.
        a.tick(t0 + Duration::from_secs(2));
        let s = h.snapshot();
        assert_eq!(s.bitrate_bps, 0);
        assert!(!s.scrambled);
    }

    fn psi_packets() -> Vec<u8> {
        use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer};
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: 0x1000,
            }],
        )
        .to_section()
        .expect("pat");
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: 0x100,
            program_descriptors: Vec::new(),
            streams: vec![PmtStream {
                stream_type: 0x1B,
                pid: 0x100,
                descriptors: Vec::new(),
            }],
        }
        .to_section()
        .expect("pmt");
        let mut data = Vec::new();
        SectionPacketizer::new(0)
            .expect("pid")
            .packetize(&pat, 0, &mut data);
        SectionPacketizer::new(0x1000)
            .expect("pid")
            .packetize(&pmt, 0, &mut data);
        data
    }

    #[test]
    fn a_source_that_stops_sending_goes_off_air_through_the_wakeup() {
        let h = AnalyzerHandle::new();
        let mut stage = AnalyzerStage::new(h.clone());
        let t0 = Instant::now();
        // PSI plus video: on air.
        let psi = psi_packets();
        stage.analyzer.feed(&psi, t0);
        stage.analyzer.feed(&pkt(0x100, 0, false), t0);
        stage.analyzer.tick(t0 + Duration::from_secs(1));
        assert!(h.snapshot().onair, "on air with PSI and video");
        // Nothing arrives any more: the stage asks to be woken when the window is due and
        // an empty run then closes the window.
        let due = stage
            .next_wakeup()
            .expect("a wakeup while a window is open");
        stage
            .analyzer
            .feed_packets(std::iter::empty(), due + Duration::from_millis(1));
        let due = stage.next_wakeup().expect("the next window");
        stage
            .analyzer
            .feed_packets(std::iter::empty(), due + Duration::from_millis(1));
        assert!(
            !h.snapshot().onair,
            "off air once windows close without data"
        );
    }

    #[test]
    fn a_new_pipeline_starts_off_air() {
        let h = AnalyzerHandle::new();
        h.0.onair.set(1);
        let _stage = AnalyzerStage::new(h.clone());
        assert!(!h.snapshot().onair);
    }

    #[test]
    fn psi_alone_is_not_on_air() {
        let h = AnalyzerHandle::new();
        let mut a = Analyzer::new(h.clone());
        let t0 = Instant::now();
        let psi = psi_packets();
        a.feed(&psi, t0);
        a.feed(&pkt(0x100, 0, false), t0);
        a.tick(t0 + Duration::from_secs(1));
        assert!(h.snapshot().onair, "PSI plus video");

        // Only PSI (a carousel on a stalled input), SI and null packets: off air, while the
        // bitrate still shows the bytes that went out.
        let t1 = t0 + Duration::from_millis(1500);
        a.feed(&psi, t1);
        a.feed(&pkt(0x11, 0, false), t1);
        a.feed(&pkt(0x1FFF, 0, false), t1);
        a.tick(t0 + Duration::from_secs(2));
        let s = h.snapshot();
        assert!(!s.onair, "PSI only");
        assert!(s.bitrate_bps > 0);
    }

    #[test]
    fn null_packets_have_no_continuity_counter() {
        let h = AnalyzerHandle::new();
        let mut a = Analyzer::new(h.clone());
        let t0 = Instant::now();
        for _ in 0..50 {
            a.feed(&pkt(0x1FFF, 0, false), t0);
        }
        assert_eq!(h.cc_errors(), 0);
    }
}
