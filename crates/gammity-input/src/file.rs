//! Local TS file source, paced on the PCR timestamps, optionally looping.
//!
//! # Pacing
//!
//! The file is split into segments that each end on a packet carrying the PCR of the (first
//! seen) PCR PID. A segment lasts as long as the PCR difference to the previous segment, and its
//! packets are spread evenly over that time, in chunks of at most 7 packets. Time is scheduled
//! from the end of the previous segment (not from "now"), so sleeping jitter does not
//! accumulate; only when the task fell more than 250 ms behind is the clock reset.
//!
//! PCR steps that are zero-length or longer than one second (a splice, a wrap that is not
//! one) count as a jump: the segment then lasts a nominal 40 ms and `pcr_jumps` is incremented.
//!
//! # Looping and the discontinuity signal
//!
//! At the end of the file the source starts over (`loop: true`). The new pass has a different
//! PCR/CC timeline, so the loop is signalled in two ways that the stream can use:
//!
//! - in band: the first PCR packet of every pass after the first has the
//!   `discontinuity_indicator` set in its adaptation field;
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
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket, set_discontinuity};
use gammity_ts::pcr::{PCR_HZ, Pcr};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::{AlignStats, AlignerSync, InputError, SLAB_SIZE};

/// Packets per published chunk (matches the stream bus limit).
const PACKETS_PER_CHUNK: usize = 7;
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
        let key = format!(
            "file://{}{}",
            path.display(),
            if input.looped { "" } else { "?loop=off" }
        );
        Ok(Self {
            path,
            looped: input.looped,
            key: SourceKey::new(key),
            stats: Arc::new(FileStats::default()),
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
            last_pcr: None,
            pcr_pid: None,
            mark_discontinuity: false,
        }))
    }
}

struct FileSource {
    path: PathBuf,
    looped: bool,
    stats: Arc<FileStats>,
    /// When the segment that was scheduled last ends.
    sched_end: Instant,
    last_pcr: Option<Pcr>,
    pcr_pid: Option<u16>,
    /// Set the discontinuity indicator on the next PCR packet (first pass after a loop).
    mark_discontinuity: bool,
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
            self.mark_discontinuity = true;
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
                if std::mem::take(&mut self.mark_discontinuity) {
                    let at = index * TS_PACKET_SIZE;
                    if let Some(p) = pending.get_mut(at..at + TS_PACKET_SIZE) {
                        // Err/false cannot happen for a packet that carries a PCR.
                        let _ = set_discontinuity(p, true);
                    }
                }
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
                aligner.push(&raw, |run| pending.extend_from_slice(run.packets()));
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

    /// Publishes `n` packets spread evenly over `span` starting at `start`. False on cancel.
    async fn emit(
        &self,
        pending: &mut BytesMut,
        n: usize,
        start: Instant,
        span: Duration,
        ctx: &SourceCtx,
    ) -> bool {
        let mut sent = 0usize;
        while sent < n {
            let count = (n - sent).min(PACKETS_PER_CHUNK);
            sent += count;
            if !span.is_zero() {
                // Nanosecond counts of a sub-second span fit in u64 comfortably.
                let offset = span.as_nanos() * sent as u128 / n as u128;
                let due = start + Duration::from_nanos(u64::try_from(offset).unwrap_or(u64::MAX));
                if due > Instant::now() + SLEEP_FLOOR {
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return false,
                        () = tokio::time::sleep_until(due) => {}
                    }
                }
            }
            let data = pending.split_to(count * TS_PACKET_SIZE).freeze();
            ctx.publish(TsChunk::new_unchecked(data, std::time::Instant::now()));
        }
        !ctx.cancel.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_conversion() {
        assert_eq!(ticks_to_duration(27_000_000), Duration::from_secs(1));
        assert_eq!(ticks_to_duration(27_000), Duration::from_millis(1));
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
