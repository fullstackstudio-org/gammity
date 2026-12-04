//! SCTE-35 ad cues in the core: the cue log the analyzer keeps, and manual cue insertion.
//!
//! # Cue log
//!
//! The [`crate::Analyzer`] reassembles the sections of every SCTE-35 PID of the PMTs it
//! follows (stream type `0x86`, or a `CUEI` registration descriptor) and records every cue in
//! a [`Scte35Log`] in its handle: the last [`RECENT_CUES`] cues and a count per command.
//! Cues are usually sent more than once before their splice time; a section that repeats
//! one of the last few within [`REPEAT_WINDOW_MS`] is not recorded again. `splice_null`
//! heartbeats are counted but not listed.
//!
//! # Insertion
//!
//! With `processing.scte35 { pid, insert: true }` the PSI builder adds an SCTE-35 stream
//! (stream type `0x86`) on `pid` to the regenerated PMT when the input does not already
//! carry one there, plus the `CUEI` registration descriptor in the program loop. A
//! [`Scte35Injector`] (one per stream, kept across pipeline restarts) encodes operator cues
//! ([`CueRequest`], see [`encode_cue`]) and queues them; the [`Scte35InsertStage`] (after
//! `filter_remap`, so it sees output PIDs) sends them on that PID. It owns the continuity
//! counter of the PID (input packets on the same PID are renumbered) and never puts a cue in
//! the middle of an input section. For "now" it uses the PTS of the latest picture (or audio
//! frame) it saw, so the cue lands at a known point of the timeline; before any PTS is known
//! the cue is immediate.
//!
//! # Timestamps
//!
//! PCR restamping (CBR UDP, the MPTS multiplexer) keeps the PCR on the source clock and leaves
//! PTS/DTS alone. With continuous timestamps the `timeline` stage (after this one) shifts PCR,
//! PTS and DTS on an input switch and corrects the `pts_adjustment` of every cue with the same
//! offset, the inserted ones included, so `pts_time + pts_adjustment` stays right in every TS
//! output. The CMAF remux (DASH, HLS-fMP4) moves the timeline again; the segmenter corrects
//! `pts_adjustment` there (`gammity_ts::scte35::adjust_pts`).

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::scte35::{
    self, Cue, PTS_MASK, Payload, Scte35Error, SegmentationDescriptor, SpliceCommand,
    SpliceDescriptor, SpliceInfoSection, SpliceInsert, segmentation_type,
};
use gammity_ts::{PesHeader, SectionPacketizer, StreamKind, TsPacket};

use crate::batch::TsBatch;
use crate::stream::stages::plan;
use crate::stream::{PacketStage, StageCtx};

/// Default PID of an inserted SCTE-35 stream (`processing.scte35.pid`).
pub const DEFAULT_PID: u16 = 0x01F4;
/// Cues kept per log.
pub const RECENT_CUES: usize = 50;
/// A section that repeats a recent one within this time is not recorded again.
pub const REPEAT_WINDOW_MS: u64 = 10_000;
/// Recent sections compared for repeats.
const REPEAT_DEPTH: usize = 8;
/// Cues waiting to be sent at most.
const MAX_QUEUE: usize = 16;
/// Inserted cues remembered, to tell them from the cues of the input ([`Scte35Injector::inserted`]).
const SENT_KEEP: usize = 64;

/// `processing.scte35` on the core side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scte35Spec {
    /// PID of the SCTE-35 stream cues are inserted on.
    pub pid: u16,
    /// Manual insertion is enabled (the PID and PMT entry are created when absent).
    pub insert: bool,
}

impl Default for Scte35Spec {
    fn default() -> Self {
        Self {
            pid: DEFAULT_PID,
            insert: false,
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// One cue seen by an analyzer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scte35Record {
    /// Increases with every recorded cue of one log (starts at 1).
    pub seq: u64,
    /// When it was seen, Unix milliseconds.
    pub at_ms: u64,
    /// PID it came on.
    pub pid: u16,
    /// The parsed section.
    pub section: SpliceInfoSection,
    /// The raw section (table id up to and including the CRC).
    pub raw: Vec<u8>,
    /// The clock of the analyzed stream when the cue was seen (90 kHz, 33 bits): the PTS of
    /// the latest video PES start, else the latest PCR base; `None` before either was seen.
    /// `splice_pts - clock` is how far ahead the splice point was when the cue arrived.
    pub clock: Option<u64>,
}

impl Scte35Record {
    /// Command name (`splice_insert`, `time_signal`, ...; `encrypted` when encrypted).
    pub fn command(&self) -> &'static str {
        self.section
            .command()
            .map_or("encrypted", SpliceCommand::name)
    }

    /// One line for logs and event lists: command, event id, out/in, duration, PTS and the
    /// segmentation types.
    pub fn summary(&self) -> String {
        use std::fmt::Write as _;
        let s = &self.section;
        let mut out = self.command().to_owned();
        if let Some(id) = s.event_id() {
            let _ = write!(out, " event {id}");
        }
        match s.cue() {
            Some(Cue::Out { duration }) => {
                out.push_str(" out");
                if let Some(d) = duration {
                    let _ = write!(out, " {:.3} s", d as f64 / 90_000.0);
                }
            }
            Some(Cue::In) => out.push_str(" in"),
            None => {}
        }
        if let Some(SpliceCommand::Insert(i)) = s.command()
            && i.cancel
        {
            out.push_str(" cancel");
        }
        match s.splice_pts() {
            Some(pts) => {
                let _ = write!(out, " pts {pts}");
            }
            None if matches!(
                s.command(),
                Some(SpliceCommand::Insert(_) | SpliceCommand::TimeSignal(_))
            ) =>
            {
                out.push_str(" immediate");
            }
            None => {}
        }
        for seg in s.segmentations() {
            let _ = write!(
                out,
                "; {} (0x{:02X})",
                scte35::segmentation_type_name(seg.type_id),
                seg.type_id
            );
            let upid = seg.upid.display();
            if !upid.is_empty() {
                let _ = write!(
                    out,
                    " upid {} {upid}",
                    scte35::upid_type_name(seg.upid.upid_type)
                );
            }
        }
        out
    }
}

/// The cue log of one analyzer; see the module docs.
#[derive(Debug, Default)]
pub struct Scte35Log {
    seq: u64,
    recent: VecDeque<Arc<Scte35Record>>,
    counts: BTreeMap<&'static str, u64>,
    repeats: VecDeque<(Vec<u8>, u64)>,
}

impl Scte35Log {
    /// Records a section that arrived on `pid` at `at_ms`. Returns the record when the
    /// section was new (not a repeat, not a heartbeat).
    pub fn push(&mut self, pid: u16, raw: &[u8], at_ms: u64) -> Option<Arc<Scte35Record>> {
        self.push_clocked(pid, raw, at_ms, None)
    }

    /// Like [`Scte35Log::push`], with the stream clock at that moment
    /// ([`Scte35Record::clock`]).
    pub fn push_clocked(
        &mut self,
        pid: u16,
        raw: &[u8],
        at_ms: u64,
        clock: Option<u64>,
    ) -> Option<Arc<Scte35Record>> {
        if self
            .repeats
            .iter()
            .any(|(r, t)| r == raw && at_ms.saturating_sub(*t) < REPEAT_WINDOW_MS)
        {
            return None;
        }
        let section = SpliceInfoSection::parse(raw).ok()?;
        if self.repeats.len() == REPEAT_DEPTH {
            self.repeats.pop_front();
        }
        self.repeats.push_back((raw.to_vec(), at_ms));
        let command = section.command().map_or("encrypted", SpliceCommand::name);
        *self.counts.entry(command).or_default() += 1;
        if matches!(
            section.command(),
            Some(SpliceCommand::Null | SpliceCommand::BandwidthReservation)
        ) {
            return None;
        }
        self.seq += 1;
        let record = Arc::new(Scte35Record {
            seq: self.seq,
            at_ms,
            pid,
            section,
            raw: raw.to_vec(),
            clock,
        });
        if self.recent.len() == RECENT_CUES {
            self.recent.pop_front();
        }
        self.recent.push_back(Arc::clone(&record));
        Some(record)
    }

    /// The recorded cues, oldest first.
    pub fn recent(&self) -> Vec<Arc<Scte35Record>> {
        self.recent.iter().cloned().collect()
    }

    /// The recorded cues with a sequence number above `seq`, oldest first.
    pub fn after(&self, seq: u64) -> Vec<Arc<Scte35Record>> {
        self.recent
            .iter()
            .filter(|r| r.seq > seq)
            .cloned()
            .collect()
    }

    /// Sequence number of the newest cue (0 when none).
    pub fn last_seq(&self) -> u64 {
        self.seq
    }

    /// Distinct sections per command name.
    pub fn counts(&self) -> Vec<(&'static str, u64)> {
        self.counts.iter().map(|(k, v)| (*k, *v)).collect()
    }

    /// Forgets the recent cues (counts stay).
    pub fn clear_recent(&mut self) {
        self.recent.clear();
        self.repeats.clear();
    }
}

/// Out of an ad break, or back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueType {
    /// Start of a break.
    Out,
    /// End of a break.
    In,
}

/// Which command carries an inserted cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CueCommand {
    /// `splice_insert` (the default).
    #[default]
    SpliceInsert,
    /// `time_signal` with a segmentation descriptor (Provider Placement Opportunity
    /// Start/End).
    TimeSignal,
}

/// When an inserted cue takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CueAt {
    /// At the latest picture the inserter saw (immediate when it saw none yet).
    #[default]
    Now,
    /// At this PTS (90 kHz, 33 bits).
    Pts(u64),
}

/// An operator cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CueRequest {
    /// Out or in.
    pub kind: CueType,
    /// Planned break duration (out cues), 90 kHz.
    pub duration_90k: Option<u64>,
    /// Event id; by default a new one for out cues and the last out cue's for in cues.
    pub event_id: Option<u32>,
    /// When.
    pub at: CueAt,
    /// Command.
    pub command: CueCommand,
}

/// What was inserted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertedCue {
    /// The event id used.
    pub event_id: u32,
    /// The splice PTS, `None` for an immediate cue.
    pub pts: Option<u64>,
    /// The section.
    pub section: Vec<u8>,
    /// Command name.
    pub command: &'static str,
    /// PID it goes out on.
    pub pid: u16,
}

/// Why a cue could not be inserted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InsertError {
    /// The output PMT has no SCTE-35 stream on the insert PID (yet): the stream does not
    /// run, its PMT is not known yet, PSI is passed through, or the PID collides.
    #[error(
        "the stream's output has no SCTE-35 stream on PID {0} (stream not running, PMT not known yet, PSI passthrough, or PID collision)"
    )]
    NotReady(u16),
    /// Too many cues are waiting.
    #[error("too many cues waiting to be sent")]
    Busy,
    /// The cue cannot be encoded.
    #[error("{0}")]
    Encode(String),
}

/// Encodes an operator cue (pure). `now_pts` is the PTS used for [`CueAt::Now`] (`None`:
/// immediate). Returns the section and its splice PTS.
///
/// - `splice_insert`: a program splice, `out_of_network_indicator` from the type, the
///   duration as `break_duration` with `auto_return = 0` (the operator sends the return).
/// - `time_signal`: one segmentation descriptor, Provider Placement Opportunity Start (out,
///   with `segmentation_duration`) or End (in), no UPID, delivery not restricted.
pub fn encode_cue(
    req: &CueRequest,
    event_id: u32,
    now_pts: Option<u64>,
) -> Result<(SpliceInfoSection, Option<u64>), Scte35Error> {
    let pts = match req.at {
        CueAt::Now => now_pts.map(|p| p & PTS_MASK),
        CueAt::Pts(p) => Some(p & PTS_MASK),
    };
    let out = req.kind == CueType::Out;
    let duration = if out { req.duration_90k } else { None };
    let section = match req.command {
        CueCommand::SpliceInsert => {
            let mut insert = SpliceInsert::program(event_id, out, pts);
            insert.break_duration = duration.map(|d| scte35::BreakDuration {
                auto_return: false,
                duration: d & PTS_MASK,
            });
            SpliceInfoSection::new(SpliceCommand::Insert(insert))
        }
        CueCommand::TimeSignal => {
            let type_id = if out {
                segmentation_type::PROVIDER_PO_START
            } else {
                segmentation_type::PROVIDER_PO_END
            };
            let mut seg = SegmentationDescriptor::new(event_id, type_id, duration);
            seg.segment_num = 1;
            seg.segments_expected = 1;
            if out {
                seg.sub_segment = Some((0, 0));
            }
            let mut s = SpliceInfoSection::new(SpliceCommand::TimeSignal(pts));
            if let Payload::Clear { descriptors, .. } = &mut s.payload {
                descriptors.push(SpliceDescriptor::Segmentation(seg));
            }
            s
        }
    };
    section.to_bytes()?;
    Ok((section, pts))
}

const NO_PTS: u64 = u64::MAX;

/// What identifies a cue on its way through the pipeline: the `timeline` stage may rewrite
/// `pts_adjustment` (and so the bytes and the CRC), never the command, the event id or the
/// splice time itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CueKey {
    command: &'static str,
    event_id: Option<u32>,
    /// The splice time without `pts_adjustment`.
    splice_time: Option<u64>,
}

impl CueKey {
    fn of(section: &SpliceInfoSection) -> Self {
        Self {
            command: section.command().map_or("encrypted", SpliceCommand::name),
            event_id: section.event_id(),
            splice_time: section
                .splice_pts()
                .map(|p| p.wrapping_sub(section.pts_adjustment) & PTS_MASK),
        }
    }
}

struct InjectorShared {
    pid: u16,
    queue: Mutex<VecDeque<Vec<u8>>>,
    /// The last [`SENT_KEEP`] inserted cues.
    sent: Mutex<VecDeque<CueKey>>,
    last_pts: AtomicU64,
    ready: AtomicBool,
    next_event_id: AtomicU32,
    last_out_id: AtomicU64,
}

/// Manual cue insertion for one stream; see the module docs. Cheap to clone.
#[derive(Clone)]
pub struct Scte35Injector(Arc<InjectorShared>);

impl fmt::Debug for Scte35Injector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scte35Injector")
            .field("pid", &self.0.pid)
            .field("ready", &self.ready())
            .finish_non_exhaustive()
    }
}

impl Scte35Injector {
    /// An injector for `pid`.
    pub fn new(pid: u16) -> Self {
        // Event ids continue from the clock, so they do not repeat after a restart.
        let seed = (unix_ms() / 1000) as u32 & 0x3FFF_FFFF;
        Self(Arc::new(InjectorShared {
            pid,
            queue: Mutex::default(),
            sent: Mutex::default(),
            last_pts: AtomicU64::new(NO_PTS),
            ready: AtomicBool::new(false),
            next_event_id: AtomicU32::new(seed.max(1)),
            last_out_id: AtomicU64::new(u64::MAX),
        }))
    }

    /// The PID cues go out on.
    pub fn pid(&self) -> u16 {
        self.0.pid
    }

    /// Whether the output PMT has the SCTE-35 stream (cues can go out).
    pub fn ready(&self) -> bool {
        self.0.ready.load(Ordering::Relaxed)
    }

    /// PTS of the latest picture the stage saw.
    pub fn last_pts(&self) -> Option<u64> {
        let p = self.0.last_pts.load(Ordering::Relaxed);
        (p != NO_PTS).then_some(p)
    }

    /// Encodes `req` and queues it for the stage.
    pub fn insert(&self, req: &CueRequest) -> Result<InsertedCue, InsertError> {
        if !self.ready() {
            return Err(InsertError::NotReady(self.0.pid));
        }
        let event_id = match (req.event_id, req.kind) {
            (Some(id), _) => id,
            (None, CueType::In) => match self.0.last_out_id.load(Ordering::Relaxed) {
                u64::MAX => self.0.next_event_id.fetch_add(1, Ordering::Relaxed),
                id => id as u32,
            },
            (None, CueType::Out) => self.0.next_event_id.fetch_add(1, Ordering::Relaxed),
        };
        let (section, pts) = encode_cue(req, event_id, self.last_pts())
            .map_err(|e| InsertError::Encode(e.to_string()))?;
        let bytes = section
            .to_bytes()
            .map_err(|e| InsertError::Encode(e.to_string()))?;
        {
            let mut q = self.0.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.len() >= MAX_QUEUE {
                return Err(InsertError::Busy);
            }
            q.push_back(bytes.clone());
        }
        {
            let mut sent = self.0.sent.lock().unwrap_or_else(PoisonError::into_inner);
            if sent.len() >= SENT_KEEP {
                sent.pop_front();
            }
            sent.push_back(CueKey::of(&section));
        }
        if req.kind == CueType::Out {
            self.0
                .last_out_id
                .store(u64::from(event_id), Ordering::Relaxed);
        }
        Ok(InsertedCue {
            event_id,
            pts,
            command: section.command().map_or("unknown", SpliceCommand::name),
            section: bytes,
            pid: self.0.pid,
        })
    }

    /// Whether `section` (a cue seen in the outgoing stream) is one this injector inserted
    /// lately, rather than a cue of the input: the same command, event id and splice time.
    pub fn inserted(&self, section: &SpliceInfoSection) -> bool {
        let key = CueKey::of(section);
        self.0
            .sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&key)
    }

    /// A stage that sends this injector's cues (one per pipeline).
    pub fn stage(&self) -> Scte35InsertStage {
        Scte35InsertStage {
            injector: self.clone(),
            next_cc: None,
            open: 0,
        }
    }

    fn take(&self) -> Vec<Vec<u8>> {
        let mut q = self.0.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.drain(..).collect()
    }
}

/// The insertion stage; see the module docs.
pub struct Scte35InsertStage {
    injector: Scte35Injector,
    /// Counter for the next payload packet on the PID.
    next_cc: Option<u8>,
    /// Bytes still missing of an input section on the PID (no cue goes in before it ends).
    open: usize,
}

impl fmt::Debug for Scte35InsertStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scte35InsertStage")
            .field("injector", &self.injector)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

/// Bytes still missing of the last section that starts in `payload` (a PUSI packet).
fn open_after_pusi(payload: &[u8]) -> usize {
    let Some((&pointer, rest)) = payload.split_first() else {
        return 0;
    };
    let mut cur = rest.get(usize::from(pointer)..).unwrap_or(&[]);
    loop {
        match cur {
            [] | [0xFF, ..] => return 0,
            [_, b1, b2, ..] => {
                let len = 3 + ((usize::from(*b1 & 0x0F) << 8) | usize::from(*b2));
                if len > cur.len() {
                    return len - cur.len();
                }
                cur = &cur[len..];
            }
            // A header split over packets: wait for the next PUSI.
            _ => return usize::MAX,
        }
    }
}

impl PacketStage for Scte35InsertStage {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let pid = self.injector.0.pid;
        let output = plan(ctx).and_then(|p| p.output.as_ref());
        let ready = output.is_some_and(|o| {
            o.pmt
                .streams
                .iter()
                .any(|s| s.pid == pid && scte35::is_scte35_stream(s))
        });
        self.injector.0.ready.store(ready, Ordering::Relaxed);
        let clock = output.and_then(|o| {
            let first = |k: StreamKind| o.pmt.streams.iter().find(|s| s.kind() == k);
            first(StreamKind::Video)
                .or_else(|| first(StreamKind::Audio))
                .map(|s| s.pid)
        });
        for p in batch.iter_mut() {
            let packet = TsPacket::new(p);
            let ppid = packet.pid();
            if Some(ppid) == clock
                && packet.pusi()
                && let Some(pts) = packet
                    .payload()
                    .and_then(|pl| PesHeader::parse(pl).ok())
                    .and_then(|h| h.pts)
            {
                self.injector.0.last_pts.store(pts, Ordering::Relaxed);
            }
            if ppid != pid {
                continue;
            }
            let payload = packet.payload().map(<[u8]>::len);
            let pusi = packet.pusi();
            let open = if pusi {
                packet.payload().map_or(0, open_after_pusi)
            } else {
                self.open.saturating_sub(payload.unwrap_or(0))
            };
            match (payload, self.next_cc) {
                (Some(_), Some(cc)) => {
                    p[3] = (p[3] & 0xF0) | cc;
                    self.next_cc = Some((cc + 1) & 0x0F);
                }
                (Some(_), None) => self.next_cc = Some(((p[3] & 0x0F) + 1) & 0x0F),
                (None, Some(cc)) => p[3] = (p[3] & 0xF0) | (cc.wrapping_sub(1) & 0x0F),
                (None, None) => {}
            }
            self.open = open;
        }
        if !ready || self.open != 0 {
            return;
        }
        let sections = self.injector.take();
        if sections.is_empty() {
            return;
        }
        let Ok(packetizer) = SectionPacketizer::new(pid) else {
            return;
        };
        let mut data = Vec::with_capacity(sections.len() * TS_PACKET_SIZE);
        let mut cc = self.next_cc.unwrap_or(0);
        for s in &sections {
            cc = packetizer.packetize(s, cc, &mut data);
        }
        self.next_cc = Some(cc);
        let at = batch.len();
        if let Err(e) = batch.insert_packets(at, &data) {
            tracing::warn!(error = %e, "could not insert SCTE-35 cue");
        } else {
            tracing::info!(pid, cues = sections.len(), "inserted SCTE-35 cue");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(kind: CueType, command: CueCommand) -> CueRequest {
        CueRequest {
            kind,
            duration_90k: Some(30 * 90_000),
            event_id: None,
            at: CueAt::Now,
            command,
        }
    }

    #[test]
    fn inserted_cues_are_told_from_input_cues() {
        let injector = Scte35Injector::new(DEFAULT_PID);
        injector.0.ready.store(true, Ordering::Relaxed);
        injector.0.last_pts.store(900_000, Ordering::Relaxed);
        let cue = injector
            .insert(&req(CueType::Out, CueCommand::SpliceInsert))
            .unwrap();
        let mut seen = SpliceInfoSection::parse(&cue.section).unwrap();
        assert!(injector.inserted(&seen));
        // The timeline stage moved it: still the inserted cue.
        seen.pts_adjustment = 45_000;
        assert!(injector.inserted(&seen));
        // An input cue with another event id, or the same id at another time, is not.
        let (other, _) = encode_cue(
            &req(CueType::Out, CueCommand::SpliceInsert),
            cue.event_id.wrapping_add(1),
            Some(900_000),
        )
        .unwrap();
        assert!(!injector.inserted(&other));
        let (later, _) = encode_cue(
            &req(CueType::Out, CueCommand::SpliceInsert),
            cue.event_id,
            Some(1_800_000),
        )
        .unwrap();
        assert!(!injector.inserted(&later));
        // A time signal of the same event is another cue.
        let (signal, _) = encode_cue(
            &req(CueType::Out, CueCommand::TimeSignal),
            cue.event_id,
            Some(900_000),
        )
        .unwrap();
        assert!(!injector.inserted(&signal));
    }

    #[test]
    fn splice_insert_encoding() {
        let (s, pts) = encode_cue(
            &req(CueType::Out, CueCommand::SpliceInsert),
            77,
            Some(900_000),
        )
        .unwrap();
        assert_eq!(pts, Some(900_000));
        let bytes = s.to_bytes().unwrap();
        let back = SpliceInfoSection::parse(&bytes).unwrap();
        let Some(SpliceCommand::Insert(i)) = back.command() else {
            panic!("{back:?}")
        };
        assert_eq!(i.event_id, 77);
        assert!(i.out_of_network && !i.immediate);
        assert_eq!(i.program_time, Some(900_000));
        assert_eq!(
            i.break_duration,
            Some(scte35::BreakDuration {
                auto_return: false,
                duration: 2_700_000
            })
        );
        assert_eq!(
            back.cue(),
            Some(Cue::Out {
                duration: Some(2_700_000)
            })
        );

        // In, immediate (no PTS known), duration ignored.
        let (s, pts) = encode_cue(&req(CueType::In, CueCommand::SpliceInsert), 77, None).unwrap();
        assert_eq!(pts, None);
        let Some(SpliceCommand::Insert(i)) = s.command() else {
            panic!()
        };
        assert!(!i.out_of_network && i.immediate && i.break_duration.is_none());
        assert_eq!(s.cue(), Some(Cue::In));

        // An explicit PTS wins over "now" and wraps at 33 bits.
        let r = CueRequest {
            at: CueAt::Pts((1 << 33) + 5),
            ..req(CueType::Out, CueCommand::SpliceInsert)
        };
        assert_eq!(encode_cue(&r, 1, Some(42)).unwrap().1, Some(5));
    }

    #[test]
    fn time_signal_encoding() {
        let (s, pts) =
            encode_cue(&req(CueType::Out, CueCommand::TimeSignal), 9, Some(1234)).unwrap();
        assert_eq!(pts, Some(1234));
        let back = SpliceInfoSection::parse(&s.to_bytes().unwrap()).unwrap();
        assert_eq!(back.command(), Some(&SpliceCommand::TimeSignal(Some(1234))));
        let seg = back.segmentations().next().unwrap();
        assert_eq!(seg.type_id, segmentation_type::PROVIDER_PO_START);
        assert_eq!(seg.duration, Some(2_700_000));
        assert_eq!(seg.event_id, 9);
        assert_eq!(seg.sub_segment, Some((0, 0)));
        let (s, _) = encode_cue(&req(CueType::In, CueCommand::TimeSignal), 9, Some(5)).unwrap();
        let seg = s.segmentations().next().unwrap();
        assert_eq!(seg.type_id, segmentation_type::PROVIDER_PO_END);
        assert_eq!(seg.duration, None);
        assert_eq!(s.cue(), Some(Cue::In));
    }

    #[test]
    fn injector_reuses_the_out_event_id_for_in_and_needs_the_pid() {
        let inj = Scte35Injector::new(500);
        assert_eq!(
            inj.insert(&req(CueType::Out, CueCommand::SpliceInsert)),
            Err(InsertError::NotReady(500))
        );
        inj.0.ready.store(true, Ordering::Relaxed);
        let out = inj
            .insert(&req(CueType::Out, CueCommand::SpliceInsert))
            .unwrap();
        let back = inj
            .insert(&req(CueType::In, CueCommand::SpliceInsert))
            .unwrap();
        assert_eq!(out.event_id, back.event_id);
        let next = inj
            .insert(&req(CueType::Out, CueCommand::SpliceInsert))
            .unwrap();
        assert_ne!(next.event_id, out.event_id);
        assert_eq!(inj.take().len(), 3);
        for _ in 0..MAX_QUEUE {
            inj.insert(&req(CueType::Out, CueCommand::TimeSignal))
                .unwrap();
        }
        assert_eq!(
            inj.insert(&req(CueType::Out, CueCommand::TimeSignal)),
            Err(InsertError::Busy)
        );
    }

    #[test]
    fn log_skips_repeats_and_heartbeats() {
        let mut log = Scte35Log::default();
        let cue = SpliceInfoSection::new(SpliceCommand::Insert(SpliceInsert::program(
            1,
            true,
            Some(1000),
        )))
        .to_bytes()
        .unwrap();
        let null = SpliceInfoSection::new(SpliceCommand::Null)
            .to_bytes()
            .unwrap();
        assert!(log.push(0x1F4, &cue, 1_000).is_some());
        assert!(log.push(0x1F4, &cue, 2_000).is_none(), "repeat");
        assert!(log.push(0x1F4, &null, 2_500).is_none(), "heartbeat");
        assert!(log.push(0x1F4, &cue, 12_000).is_some(), "later again");
        assert!(log.push(0x1F4, b"garbage", 12_001).is_none());
        assert_eq!(log.last_seq(), 2);
        assert_eq!(log.after(1).len(), 1);
        assert_eq!(log.counts(), vec![("splice_insert", 2), ("splice_null", 1)]);
        let r = &log.recent()[0];
        assert_eq!(r.summary(), "splice_insert event 1 out pts 1000");
    }

    #[test]
    fn open_section_tracking() {
        // pointer 0, a 20-byte section, stuffing.
        let mut p = vec![0u8, 0xFC, 0x30, 17];
        p.resize(21, 0);
        p.resize(184, 0xFF);
        assert_eq!(open_after_pusi(&p), 0);
        // A 300-byte section starting at the pointer: 300 - 183 bytes missing.
        let mut q = vec![0u8, 0xFC, 0x31, 0x29];
        q.resize(184, 0);
        assert_eq!(open_after_pusi(&q), 300 - 183);
    }
}
