//! Local TS file source, paced on the PCR timestamps, optionally looping.
//!
//! # Pacing
//!
//! The file is split into segments that each end on a packet carrying the PCR of the (first
//! seen) PCR PID. A segment lasts as long as the PCR difference to the previous segment, and its
//! packets are spread evenly over that time. The source wakes at most once per
//! [`PACE_QUANTUM`] and then publishes every packet that is due at once (in chunks of 7
//! packets), so a high-bitrate file costs one wake-up per few milliseconds rather than one per
//! 7 packets. Time is scheduled from the end of the previous segment (not
//! from "now"), so sleeping jitter does not accumulate; only when the task fell more than
//! 250 ms behind is the clock reset.
//!
//! PCR steps that are zero-length or longer than one second (a splice, a wrap that is not
//! one) count as a jump: the segment then lasts a nominal 40 ms and `pcr_jumps` is incremented.
//!
//! # Looping and the discontinuity signal
//!
//! At the end of the file the source starts over (`loop: true`). The PCR timeline jumps back at
//! the wrap, but the stream stays continuous at the transport level:
//!
//! - PCR: the first PCR-carrying packet of EVERY PCR PID (not only the pacing PID, so also the
//!   other programs of an MPTS) in every pass after the first has the `discontinuity_indicator`
//!   set in its adaptation field;
//! - continuity counters: after the first pass every PID continues counting where it left off
//!   (a per-PID offset is added to the original counters, in place on the slab; the first pass
//!   is untouched and passes through zero-copy). Packets without payload do not advance the
//!   counter, as the standard requires, so a looped file shows no CC error at the wrap;
//! - out of band: [`FileStats::loops`] counts the completed passes.
//!
//! Without `loop` the source plays the file once, sets the status to `Stopped` and then idles
//! until it is cancelled (returning would make the registry restart it).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::BytesMut;
use gammity_config::model::{FileInput, FilePace};
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_ts::aligner::TsAligner;
use gammity_ts::packet::{
    AdaptationFieldControl, PID_NULL, TS_PACKET_SIZE, TsPacket, set_cc, set_discontinuity,
};
use gammity_ts::pcr::{PCR_HZ, Pcr};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::{AlignStats, AlignerSync, InputError, SLAB_SIZE};

/// Chunks are cut in multiples of this many packets where possible (one stream bus chunk).
const PACKETS_PER_CHUNK: usize = 7;
/// The source wakes at most once per this long to publish what is due.
const PACE_QUANTUM: Duration = Duration::from_millis(4);
/// A PCR step longer than this is a jump rather than a real interval.
const MAX_PCR_STEP: Duration = Duration::from_secs(1);
/// Duration assumed for a segment after a PCR jump.
const NOMINAL_STEP: Duration = Duration::from_millis(40);
/// When the schedule is this far behind real time, the clock is reset instead of bursting.
const MAX_LAG: Duration = Duration::from_millis(250);
/// Waits shorter than this are skipped (the chunk goes out a little early).
const SLEEP_FLOOR: Duration = Duration::from_millis(1);
/// A file that has no PCR in its first bytes cannot be paced.
const MAX_BYTES_BEFORE_PCR: usize = 16 * 1024 * 1024;

/// Counters of a file source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct FileStats {
    /// Completed passes over the file that were followed by a new one (`loop: true`).
    pub loops: Counter,
    /// Segments whose PCR step was unusable (see the module documentation).
    pub pcr_jumps: Counter,
    /// TS alignment counters.
    pub align: AlignStats,
}

/// Creates file sources from a [`FileInput`].
#[derive(Debug, Clone)]
pub struct FileFactory {
    path: PathBuf,
    looped: bool,
    key: SourceKey,
    stats: Arc<FileStats>,
    t2mi: Option<(gammity_config::model::T2mi, Arc<gammity_core::T2miSlot>)>,
}

impl FileFactory {
    /// Validates the input and builds the factory. The file itself is opened when the source starts.
    pub fn new(input: &FileInput) -> Result<Self, InputError> {
        if input.path.trim().is_empty() {
            return Err(InputError::Invalid("file path is empty".into()));
        }
        let FilePace::Pcr = input.pace;
        let path = std::path::absolute(&input.path)
            .map_err(|e| InputError::Invalid(format!("invalid path: {e}")))?;
        let mut key = format!(
            "file://{}{}",
            path.display(),
            if input.looped { "" } else { "?loop=off" }
        );
        if let Some(t2mi) = &input.t2mi {
            key.push(if input.looped { '?' } else { '&' });
            key.push_str(&format!("t2mi={}", t2mi.key()));
        }
        Ok(Self {
            path,
            looped: input.looped,
            // A local path and the loop flag: nothing secret.
            key: SourceKey::public(key),
            stats: Arc::new(FileStats::default()),
            t2mi: input.t2mi.map(|t| (t, gammity_core::T2miSlot::new())),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<FileStats> {
        Arc::clone(&self.stats)
    }
}

impl SourceFactory for FileFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(FileSource {
            path: self.path.clone(),
            looped: self.looped,
            stats: Arc::clone(&self.stats),
            sched_end: Instant::now(),
            last_publish: None,
            last_pcr: None,
            pcr_pid: None,
            looping: LoopFixer::new(),
            t2mi: self
                .t2mi
                .as_ref()
                .map(|(t, slot)| gammity_core::T2miStage::new(t.pid, t.plp, Arc::clone(slot))),
        }))
    }

    fn t2mi_slot(&self) -> Option<Arc<gammity_core::T2miSlot>> {
        self.t2mi.as_ref().map(|(_, slot)| Arc::clone(slot))
    }
}

struct FileSource {
    path: PathBuf,
    looped: bool,
    stats: Arc<FileStats>,
    /// When the segment that was scheduled last ends.
    sched_end: Instant,
    /// When the last chunk was published (wake-ups are at least [`PACE_QUANTUM`] apart).
    last_publish: Option<Instant>,
    last_pcr: Option<Pcr>,
    pcr_pid: Option<u16>,
    /// Per-pass rewriting of continuity counters and PCR discontinuity flags.
    looping: LoopFixer,
    /// Decapsulates T2-MI before pacing and publishing, so the pacing follows the PCR of the
    /// inner stream; `None` without a `t2mi` setting.
    t2mi: Option<gammity_core::T2miStage>,
}

/// Number of distinct PIDs (13 bits).
const PID_COUNT: usize = 0x2000;
/// Marker for "no value yet" in the per-PID tables (valid counters are 0..=15).
const UNSET: u8 = 0xFF;

/// Makes the passes after the first one continue the first (the HLS input uses it at every
/// discontinuity in the same way): it flags the first PCR packet of
/// every PCR PID with a discontinuity and shifts the continuity counters of every PID so they
/// count on across the wrap. Fixed-size tables, so there is no per-packet allocation.
pub(crate) struct LoopFixer {
    /// True from the second pass on.
    rewrite: bool,
    /// Counter the next payload packet of each PID must carry ([`UNSET`] = PID not seen yet).
    next: Box<[u8; PID_COUNT]>,
    /// Counter offset of each PID in this pass ([`UNSET`] = not decided yet).
    offset: Box<[u8; PID_COUNT]>,
    /// PIDs whose PCR discontinuity was already flagged in this pass.
    flagged: Box<[bool; PID_COUNT]>,
    /// Whether the first PCR of a pass gets the discontinuity flag (off when the caller keeps
    /// the timeline continuous itself, as the image input does).
    flag_pcr: bool,
}

impl LoopFixer {
    pub(crate) fn new() -> Self {
        Self {
            rewrite: false,
            next: Box::new([UNSET; PID_COUNT]),
            offset: Box::new([UNSET; PID_COUNT]),
            flagged: Box::new([false; PID_COUNT]),
            flag_pcr: true,
        }
    }

    /// Continues the counters only; no discontinuity flags (the timeline does not jump).
    pub(crate) fn counters_only() -> Self {
        Self {
            flag_pcr: false,
            ..Self::new()
        }
    }

    /// Called at the start of every pass after the first one.
    pub(crate) fn next_pass(&mut self) {
        self.rewrite = true;
        self.offset.fill(UNSET);
        self.flagged.fill(false);
    }

    /// Processes one aligned packet in place (just before it is published).
    pub(crate) fn process(&mut self, packet: &mut [u8]) {
        let Some(view) = TsPacket::from_slice(packet) else {
            return;
        };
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
        if self.rewrite && self.flag_pcr && has_pcr && !self.flagged[pid] {
            self.flagged[pid] = true;
            // Err/false cannot happen for a packet that carries a PCR.
            let _ = set_discontinuity(packet, true);
        }
        if afc == AdaptationFieldControl::Reserved {
            return;
        }
        let mut out = cc;
        if self.rewrite {
            if self.offset[pid] == UNSET {
                // A payload packet must carry `next`; one without payload repeats the counter
                // of the last payload packet.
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
        self.next[pid] = (out + 1) & 0x0F;
    }
}

#[async_trait]
impl Source for FileSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        loop {
            let file = File::open(&self.path).await.map_err(|e| {
                SourceError::Other(format!("cannot open {}: {e}", self.path.display()))
            })?;
            ctx.set_status(SourceStatus::Running);
            if !self.play(file, &ctx).await? {
                return Ok(());
            }
            if !self.looped {
                ctx.set_status(SourceStatus::Stopped);
                ctx.cancel.cancelled().await;
                return Ok(());
            }
            self.stats.loops.inc();
            self.looping.next_pass();
        }
    }
}

/// Position of the next PCR packet of `pid` (or of any PID while unlocked), scanning from
/// packet index `from`.
fn find_pcr(buf: &[u8], from: usize, pid: Option<u16>) -> Option<(usize, u16, Pcr)> {
    buf.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .enumerate()
        .skip(from)
        .find_map(|(i, raw)| {
            let packet = TsPacket::new(raw);
            let pcr = packet.pcr()?;
            pid.is_none_or(|p| p == packet.pid())
                .then(|| (i, packet.pid(), pcr))
        })
}

fn ticks_to_duration(ticks: u64) -> Duration {
    // 1 tick = 1000/27 ns; `ticks` is below one second's worth here, so this cannot overflow.
    Duration::from_nanos(ticks.saturating_mul(1000) / (PCR_HZ / 1_000_000))
}

impl FileSource {
    /// Plays the file once. Returns `Ok(false)` when cancelled, `Ok(true)` at the end of the file.
    async fn play(&mut self, mut file: File, ctx: &SourceCtx) -> Result<bool, SourceError> {
        self.last_pcr = None;
        self.pcr_pid = None;
        if let Some(stage) = &mut self.t2mi {
            stage.reset();
        }
        let mut aligner = TsAligner::new();
        let mut aligner_sync = AlignerSync::default();
        let mut raw = BytesMut::with_capacity(SLAB_SIZE);
        // Aligned packets that are not published yet.
        let mut pending = BytesMut::with_capacity(2 * SLAB_SIZE);
        let mut scanned = 0usize;
        let mut eof = false;

        loop {
            if let Some((index, pid, pcr)) = find_pcr(&pending, scanned, self.pcr_pid) {
                self.pcr_pid = Some(pid);
                let n = index + 1;
                if !self.emit_segment(&mut pending, n, pcr, ctx).await {
                    return Ok(false);
                }
                scanned = 0;
                continue;
            }
            scanned = pending.len() / TS_PACKET_SIZE;

            if eof {
                break;
            }
            if self.last_pcr.is_none() && pending.len() > MAX_BYTES_BEFORE_PCR {
                return Err(SourceError::Other(format!(
                    "no PCR found in the first {MAX_BYTES_BEFORE_PCR} bytes of {}, cannot pace",
                    self.path.display()
                )));
            }

            raw.clear();
            let read = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(false),
                r = file.read_buf(&mut raw) => r?,
            };
            if read == 0 {
                eof = true;
            } else {
                let t2mi = &mut self.t2mi;
                aligner.push(&raw, |run| match t2mi {
                    Some(stage) => pending.extend_from_slice(stage.decap(run.packets())),
                    None => pending.extend_from_slice(run.packets()),
                });
                aligner_sync.sync(&aligner, &self.stats.align);
            }
        }

        // End of file: the packets after the last PCR go out right away.
        if self.last_pcr.is_none() {
            return Err(SourceError::Other(format!(
                "{} contains no PCR (or no TS packets), cannot pace",
                self.path.display()
            )));
        }
        let n = pending.len() / TS_PACKET_SIZE;
        let end = self.sched_end;
        Ok(self.emit(&mut pending, n, end, Duration::ZERO, ctx).await)
    }

    /// Schedules and publishes the first `n` pending packets, the last of which carries `pcr`.
    async fn emit_segment(
        &mut self,
        pending: &mut BytesMut,
        n: usize,
        pcr: Pcr,
        ctx: &SourceCtx,
    ) -> bool {
        let now = Instant::now();
        if self.sched_end + MAX_LAG < now {
            self.sched_end = now;
        }
        let span = match self.last_pcr {
            // First PCR of the pass: no time reference yet, what came before goes out at once.
            None => Duration::ZERO,
            Some(prev) => {
                let step = ticks_to_duration(pcr.ticks_since(prev));
                if step > MAX_PCR_STEP {
                    self.stats.pcr_jumps.inc();
                    NOMINAL_STEP
                } else {
                    step
                }
            }
        };
        let start = self.sched_end;
        self.sched_end = start + span;
        self.last_pcr = Some(pcr);
        self.emit(pending, n, start, span, ctx).await
    }

    /// Publishes `n` packets spread evenly over `span` starting at `start`: wakes when the
    /// next packet is due (but not sooner than [`PACE_QUANTUM`] after the last publication)
    /// and publishes everything due by then. False on cancel.
    async fn emit(
        &mut self,
        pending: &mut BytesMut,
        n: usize,
        start: Instant,
        span: Duration,
        ctx: &SourceCtx,
    ) -> bool {
        let mut sent = 0usize;
        while sent < n {
            let mut upto = n;
            if !span.is_zero() {
                let wake = due_at(start, span, sent + 1, n)
                    .max(self.last_publish.map_or(start, |t| t + PACE_QUANTUM));
                if wake > Instant::now() + SLEEP_FLOOR {
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return false,
                        () = tokio::time::sleep_until(wake) => {}
                    }
                }
                upto = due_by(start, span, n, Instant::now() + SLEEP_FLOOR);
                // At least one packet; whole groups of 7 where the segment allows.
                let count = upto.saturating_sub(sent).max(1);
                upto = (sent + count.div_ceil(PACKETS_PER_CHUNK) * PACKETS_PER_CHUNK).min(n);
            }
            let mut data = pending.split_to((upto - sent) * TS_PACKET_SIZE);
            for packet in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
                self.looping.process(packet);
            }
            // Published as bus-sized chunks (zero-copy slices), in one go.
            let mut rest = data.freeze();
            let recv = std::time::Instant::now();
            while rest.len() > PACKETS_PER_CHUNK * TS_PACKET_SIZE {
                let head = rest.split_to(PACKETS_PER_CHUNK * TS_PACKET_SIZE);
                ctx.publish(TsChunk::new_unchecked(head, recv));
            }
            ctx.publish(TsChunk::new_unchecked(rest, recv));
            self.last_publish = Some(Instant::now());
            sent = upto;
        }
        !ctx.cancel.is_cancelled()
    }
}

/// When packet number `k` (1-based) of `n` spread over `span` from `start` is due.
fn due_at(start: Instant, span: Duration, k: usize, n: usize) -> Instant {
    // Nanosecond counts of a sub-second span fit in u64 comfortably.
    let offset = span.as_nanos() * k as u128 / n.max(1) as u128;
    start + Duration::from_nanos(u64::try_from(offset).unwrap_or(u64::MAX))
}

/// How many of the `n` packets spread over `span` from `start` are due at `now`.
fn due_by(start: Instant, span: Duration, n: usize, now: Instant) -> usize {
    let elapsed = now.saturating_duration_since(start).as_nanos();
    let due = elapsed * n as u128 / span.as_nanos().max(1);
    usize::try_from(due).unwrap_or(usize::MAX).min(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_conversion() {
        assert_eq!(ticks_to_duration(27_000_000), Duration::from_secs(1));
        assert_eq!(ticks_to_duration(27_000), Duration::from_millis(1));
    }

    /// A packet with payload only (`pcr: false`) or with an adaptation field carrying a PCR.
    fn pkt(pid: u16, cc: u8, payload: bool, pcr: bool) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        let afc = match (pcr, payload) {
            (false, true) => 0x10,
            (false, false) => 0x20,
            (true, true) => 0x30,
            (true, false) => 0x20,
        };
        p[3] = afc | cc;
        if pcr {
            p[4] = 7;
            p[5] = 0x10;
            p[6..12].copy_from_slice(&[0, 0, 0, 0, 0x7E, 0]);
        } else if !payload {
            p[4] = 183;
            p[5] = 0;
        }
        p
    }

    fn run(fix: &mut LoopFixer, mut p: [u8; TS_PACKET_SIZE]) -> [u8; TS_PACKET_SIZE] {
        fix.process(&mut p);
        p
    }

    #[test]
    fn wrap_flags_the_first_pcr_of_every_pcr_pid() {
        let mut fix = LoopFixer::new();
        // First pass: untouched.
        for pid in [0x100, 0x200] {
            let p = run(&mut fix, pkt(pid, 0, true, true));
            assert!(
                !TsPacket::new(&p).discontinuity(),
                "first pass is not flagged"
            );
        }
        fix.next_pass();
        for pid in [0x100, 0x200] {
            let first = run(&mut fix, pkt(pid, 0, true, true));
            assert!(
                TsPacket::new(&first).discontinuity(),
                "pid {pid:#x} flagged"
            );
            let second = run(&mut fix, pkt(pid, 1, true, true));
            assert!(
                !TsPacket::new(&second).discontinuity(),
                "only the first PCR"
            );
        }
        // Non-PCR packets never get the flag.
        let plain = run(&mut fix, pkt(0x101, 0, true, false));
        assert!(!TsPacket::new(&plain).discontinuity());
        // A further wrap flags again.
        fix.next_pass();
        let again = run(&mut fix, pkt(0x200, 0, true, true));
        assert!(TsPacket::new(&again).discontinuity());
    }

    #[test]
    fn counters_continue_across_the_wrap() {
        let mut fix = LoopFixer::new();
        // Pass 1 of the file: video 0..=4 (the last one without payload), audio 0..=2.
        for cc in 0..4 {
            run(&mut fix, pkt(0x100, cc, true, false));
        }
        run(&mut fix, pkt(0x100, 3, false, false));
        for cc in 0..=2 {
            run(&mut fix, pkt(0x101, cc, true, false));
        }
        fix.next_pass();
        // Pass 2 restarts at 0 and must continue after 3 resp. 2.
        let mut v = Vec::new();
        for cc in 0..3 {
            v.push(TsPacket::new(&run(&mut fix, pkt(0x100, cc, true, false))).cc());
        }
        assert_eq!(v, [4, 5, 6]);
        let a = run(&mut fix, pkt(0x101, 0, true, false));
        assert_eq!(TsPacket::new(&a).cc(), 3);
        // Third pass: video ended at 6 -> next is 7; the PID that starts with a payload-less
        // packet repeats the counter of the previous payload packet.
        fix.next_pass();
        let first = run(&mut fix, pkt(0x100, 0, false, false));
        assert_eq!(
            TsPacket::new(&first).cc(),
            6,
            "payload-less repeats the last counter"
        );
        let next = run(&mut fix, pkt(0x100, 1, true, false));
        assert_eq!(TsPacket::new(&next).cc(), 7);
    }

    #[test]
    fn null_packets_and_untouched_first_pass() {
        let mut fix = LoopFixer::new();
        let original = pkt(0x100, 9, true, false);
        assert_eq!(
            run(&mut fix, original),
            original,
            "first pass is not rewritten"
        );
        fix.next_pass();
        let null = pkt(0x1FFF, 5, true, false);
        assert_eq!(run(&mut fix, null), null, "null packets are left alone");
    }

    #[test]
    fn key_distinguishes_loop() {
        let mk = |looped: bool| {
            let i: FileInput = serde_json::from_value(
                serde_json::json!({ "id": "f", "path": "/x/a.ts", "loop": looped }),
            )
            .unwrap();
            FileFactory::new(&i).unwrap().key().to_string()
        };
        assert_eq!(mk(true), "file:///x/a.ts");
        assert_eq!(mk(false), "file:///x/a.ts?loop=off");
    }
}
