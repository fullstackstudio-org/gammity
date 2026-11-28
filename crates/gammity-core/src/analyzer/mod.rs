//! Transport stream analyzer (v1).
//!
//! The same [`Analyzer`] runs in two places:
//!
//! - per input, on the raw TS of a source: feed every received chunk with
//!   [`Analyzer::feed_chunk`] (or [`Analyzer::feed`] for raw bytes);
//! - per stream, on the outgoing TS: append an [`AnalyzerStage`] as the last pipeline stage.
//!
//! The analyzer itself is single-threaded state owned by whoever feeds it. What other tasks
//! (API, backup controller) read lives in an [`AnalyzerHandle`]: atomic counters, a per-PID
//! table republished once per bitrate window through `ArcSwap`, and the PAT/PMT model on a
//! `watch` channel that is republished only when a section CRC changes. The packet path
//! takes no lock and only allocates when a new PID shows up (its state slot) or the PSI
//! changes.
//!
//! v1 measures: packets, bitrate (total and per PID, 1 s window), CC errors per PID, sync
//! byte errors, TEI, the scrambled flag (`transport_scrambling_control`), "on air" and the
//! PAT/PMT model.
//!
//! "On air" means: the PAT and a PMT are known *and* elementary-stream data arrived in the
//! last window. PSI alone does not count, because the stream's PSI carousel keeps sending
//! PAT/PMT while the input is stalled; counting those bytes would keep a dead stream on air.

pub mod bitrate;
pub mod cc;
pub mod eit_tap;
pub mod psi;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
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
pub use psi::{PmtEntry, ProgramFilter, PsiChange, PsiSnapshot, PsiTracker};

/// Per-PID statistics as published once per window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidSnapshot {
    /// The PID.
    pub pid: u16,
    /// Packets since the analyzer started.
    pub packets: u64,
    /// Continuity errors since the analyzer started.
    pub cc_errors: u64,
    /// Bitrate over the last closed window, in bits per second.
    pub bitrate_bps: u64,
    /// Whether a scrambled packet was seen in the last closed window.
    pub scrambled: bool,
}

/// Shared, lock-free view of one analyzer. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct AnalyzerHandle(Arc<Shared>);

struct Shared {
    packets: Counter,
    /// Elementary-stream packets (not PSI/SI, not null), for the failover health check.
    es_packets: Counter,
    cc_errors: Counter,
    sync_errors: Counter,
    tei_errors: Counter,
    /// Gauges, updated when a window closes.
    bitrate_bps: Counter,
    onair: Counter,
    scrambled: Counter,
    pids: ArcSwap<Vec<PidSnapshot>>,
    psi: watch::Sender<Option<Arc<PsiSnapshot>>>,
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
        Self(Arc::new(Shared {
            packets: Counter::default(),
            es_packets: Counter::default(),
            cc_errors: Counter::default(),
            sync_errors: Counter::default(),
            tei_errors: Counter::default(),
            bitrate_bps: Counter::default(),
            onair: Counter::default(),
            scrambled: Counter::default(),
            pids: ArcSwap::from_pointee(Vec::new()),
            psi: watch::Sender::new(None),
        }))
    }

    /// Copies the counters and the latest published tables.
    pub fn snapshot(&self) -> AnalyzerSnapshot {
        let s = &self.0;
        AnalyzerSnapshot {
            packets: s.packets.get(),
            cc_errors: s.cc_errors.get(),
            sync_errors: s.sync_errors.get(),
            tei_errors: s.tei_errors.get(),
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
        s.pids.store(Arc::new(Vec::new()));
        s.psi.send_if_modified(|psi| psi.take().is_some());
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

/// State of one PID seen by the analyzer.
#[derive(Debug, Clone, Copy, Default)]
struct PidState {
    pid: u16,
    cc: CcState,
    packets: u64,
    cc_errors: u64,
    window_packets: u64,
    window_scrambled: bool,
    bitrate_bps: u64,
    scrambled: bool,
}

const NO_SLOT: u16 = u16::MAX;

/// The analyzer. See the module docs.
pub struct Analyzer {
    handle: AnalyzerHandle,
    window: BitrateWindow,
    /// PID -> index into `pids` (`NO_SLOT` when not seen yet).
    slots: Box<[u16; 0x2000]>,
    pids: Vec<PidState>,
    psi: PsiTracker,
    /// Elementary-stream packets in the current window (see [`is_es_pid`]).
    window_es_packets: u64,
}

/// First PID that is not reserved for PSI/SI tables (PAT, CAT, NIT, SDT, EIT, TDT, ...).
const FIRST_ES_PID: u16 = 0x0020;
const PID_NULL: u16 = 0x1FFF;

impl fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Analyzer")
            .field("pids", &self.pids.len())
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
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
            slots: Box::new([NO_SLOT; 0x2000]),
            pids: Vec::new(),
            psi: PsiTracker::new(ProgramFilter::All),
            window_es_packets: 0,
        }
    }

    /// The handle this analyzer publishes into.
    pub fn handle(&self) -> &AnalyzerHandle {
        &self.handle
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
        let mut count = 0u64;
        let mut cc_errors = 0u64;
        let mut sync_errors = 0u64;
        let mut tei = 0u64;
        let mut psi_changed = false;
        let mut es = 0u64;
        for raw in packets {
            count += 1;
            if raw[0] != SYNC_BYTE {
                sync_errors += 1;
                continue;
            }
            let p = TsPacket::new(raw);
            if p.tei() {
                tei += 1;
                continue;
            }
            let pid = p.pid();
            let state = self.state(pid);
            state.packets += 1;
            state.window_packets += 1;
            if p.is_scrambled() {
                state.window_scrambled = true;
            }
            if state.cc.check(&p) == CcEvent::Error {
                state.cc_errors += 1;
                cc_errors += 1;
            }
            if self.psi.is_psi_pid(pid) {
                psi_changed |= self.psi.push(&p).any();
            } else if pid >= FIRST_ES_PID && pid != PID_NULL {
                es += 1;
            }
        }
        self.window_es_packets = self.window_es_packets.saturating_add(es);
        let s = &self.handle.0;
        s.packets.add(count);
        if es > 0 {
            s.es_packets.add(es);
        }
        if cc_errors > 0 {
            s.cc_errors.add(cc_errors);
        }
        if sync_errors > 0 {
            s.sync_errors.add(sync_errors);
        }
        if tei > 0 {
            s.tei_errors.add(tei);
        }
        self.window.add(count.saturating_mul(TS_PACKET_SIZE as u64));
        if psi_changed {
            let snap = Arc::new(self.psi.snapshot());
            s.psi.send_replace(Some(snap));
        }
        self.tick(now);
    }

    /// Closes the bitrate window when due and publishes the per-PID table. Call this
    /// periodically too, so a source that stops sending is seen as off air.
    pub fn tick(&mut self, now: Instant) {
        let Some((elapsed, bytes)) = self.window.roll(now) else {
            return;
        };
        let mut any_scrambled = false;
        let mut table = Vec::with_capacity(self.pids.len());
        for st in &mut self.pids {
            st.bitrate_bps = bps(st.window_packets * TS_PACKET_SIZE as u64, elapsed);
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
        s.pids.store(Arc::new(table));
    }

    /// Forgets continuity and PSI state (for example after an input restart); counters stay.
    pub fn reset(&mut self) {
        for st in &mut self.pids {
            st.cc.reset();
        }
        self.psi.reset();
    }

    fn state(&mut self, pid: u16) -> &mut PidState {
        let idx = usize::from(pid & 0x1FFF);
        let slot = self.slots.get(idx).copied().unwrap_or(NO_SLOT);
        let slot = if slot == NO_SLOT {
            let new = u16::try_from(self.pids.len()).unwrap_or(NO_SLOT - 1);
            self.pids.push(PidState {
                pid,
                ..PidState::default()
            });
            if let Some(s) = self.slots.get_mut(idx) {
                *s = new;
            }
            new
        } else {
            slot
        };
        let last = self.pids.len() - 1;
        let i = usize::from(slot).min(last);
        &mut self.pids[i]
    }
}

/// Pipeline stage that analyzes the outgoing TS of a stream. Put it last in the stage chain.
#[derive(Debug)]
pub struct AnalyzerStage {
    analyzer: Analyzer,
}

impl AnalyzerStage {
    /// Creates a stage publishing into `handle`.
    pub fn new(handle: AnalyzerHandle) -> Self {
        Self {
            analyzer: Analyzer::new(handle),
        }
    }
}

impl PacketStage for AnalyzerStage {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        self.analyzer.feed_packets(batch.iter(), ctx.now);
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
}
