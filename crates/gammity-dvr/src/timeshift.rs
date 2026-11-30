//! Feeds of archived TS to an HTTP client (AD-19, task 10.4): a *paced* timeshift stream that
//! follows the archive as it grows, and an *unpaced* export of a fixed list of segments.
//!
//! Both feeds read one segment at a time (a segment is a byte range of an extent, so memory is
//! bounded by the largest segment) and hand the bytes to a bounded [`mpsc`] channel read by the
//! HTTP response body. Nothing here busy-waits: pacing is `sleep_until` per segment and the
//! wait at the live edge is a sleep of [`FeedOptions::poll`] per round, both cancel-aware.
//!
//! The slow-consumer rule has two parts, like the live HTTP-TS output:
//!
//! - a chunk that cannot be queued for [`FeedOptions::stall`] (the client does not read) ends
//!   the feed with [`End::SlowConsumer`]; this bounds the write buffer to the channel's
//!   capacity;
//! - a paced feed whose client takes more than [`FeedOptions::max_lag`] longer than the
//!   playback schedule to receive a segment (a client that reads slower than real time) ends
//!   the same way. Waiting for the archive never counts as lag: the schedule is re-anchored
//!   after such a wait.
//!
//! At a gap (a segment flagged `gap_before` or `discontinuity`) the feed inserts one TS packet
//! with `discontinuity_indicator` on the PCR PID of the segment that follows, so a decoder
//! resets its clock recovery instead of seeing a PCR jump as an error. Time holes are not
//! waited for: the schedule counts recorded media time only.

use std::future::Future;
use std::io;
use std::time::Duration;

use bytes::Bytes;
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE, TsPacket, discontinuity_packet};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

use crate::reader::{ArchiveReader, SegmentMeta};

/// How far back from a requested start the newest segment still counts as "the start" when
/// the request points at or beyond the end of the archive (a timeshift of 0 seconds).
pub const LIVE_LOOKBACK_MS: i64 = 60_000;
/// How far ahead [`SegmentSource::next`] looks for the following segment before it checks for
/// a later recorded range (a hole in the archive).
pub const NEXT_WINDOW_MS: i64 = 60_000;

/// Where a feed gets its segments from: an [`ArchiveReader`], or a fake in tests.
pub trait SegmentSource: Send + Sync + 'static {
    /// The segment a stream that starts at `from_ms` begins with: the one containing `from_ms`;
    /// else the first one after it (the start is in a hole or before the archive); else the
    /// newest one when it ended at most [`LIVE_LOOKBACK_MS`] before `from_ms` (the start is at
    /// the live edge). `None` when there is nothing to start with.
    fn first(&self, from_ms: i64) -> impl Future<Output = io::Result<Option<SegmentMeta>>> + Send;

    /// The segment after `prev`, the nearest later one, also across a hole. `None` when there
    /// is none yet (the live edge: wait and ask again).
    fn next(
        &self,
        prev: &SegmentMeta,
    ) -> impl Future<Output = io::Result<Option<SegmentMeta>>> + Send;

    /// The bytes of a segment; `None` when its extent was removed meanwhile.
    fn read(&self, meta: &SegmentMeta) -> impl Future<Output = io::Result<Option<Bytes>>> + Send;
}

impl SegmentSource for ArchiveReader {
    async fn first(&self, from_ms: i64) -> io::Result<Option<SegmentMeta>> {
        if let Some(m) = self
            .segments_async(from_ms, from_ms)
            .await?
            .into_iter()
            .next()
        {
            return Ok(Some(m));
        }
        // In a hole or before the archive: the first range that ends after `from_ms`.
        let ranges = self.ranges_async().await?;
        if let Some(r) = ranges.iter().find(|r| r.end_ms > from_ms) {
            let at = r.start_ms.max(from_ms);
            if let Some(m) = self.segments_async(at, at).await?.into_iter().next() {
                return Ok(Some(m));
            }
            return Ok(self
                .segments_async(at, at + NEXT_WINDOW_MS)
                .await?
                .into_iter()
                .next());
        }
        // Beyond the end of the archive: the live edge.
        let recent = self
            .segments_async(from_ms - LIVE_LOOKBACK_MS, from_ms)
            .await?;
        Ok(recent.into_iter().next_back())
    }

    async fn next(&self, prev: &SegmentMeta) -> io::Result<Option<SegmentMeta>> {
        let end = prev.end_ms();
        let window = self.segments_async(end, end + NEXT_WINDOW_MS).await?;
        if let Some(m) = window.into_iter().find(|m| m.start_ms > prev.start_ms) {
            return Ok(Some(m));
        }
        // Nothing within the window: a hole, or the live edge.
        let ranges = self.ranges_async().await?;
        let Some(r) = ranges.iter().find(|r| r.start_ms >= end) else {
            return Ok(None);
        };
        Ok(self
            .segments_async(r.start_ms, r.start_ms + NEXT_WINDOW_MS)
            .await?
            .into_iter()
            .find(|m| m.start_ms > prev.start_ms))
    }

    async fn read(&self, meta: &SegmentMeta) -> io::Result<Option<Bytes>> {
        self.read_async(*meta).await
    }
}

/// Tuning of a feed. [`FeedOptions::default`] is what the server uses; tests shorten nothing
/// (they use a paused clock).
#[derive(Debug, Clone, Copy)]
pub struct FeedOptions {
    /// Sleep between two looks for new segments at the live edge.
    pub poll: Duration,
    /// A chunk that cannot be queued for this long ends the feed as a slow consumer.
    pub stall: Duration,
    /// A paced feed ends as a slow consumer when a segment arrives this much later than
    /// scheduled.
    pub max_lag: Duration,
    /// Largest chunk handed to the channel.
    pub chunk: usize,
}

impl Default for FeedOptions {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(500),
            stall: Duration::from_secs(5),
            max_lag: Duration::from_secs(10),
            chunk: 256 * 1024,
        }
    }
}

/// Why a feed ended.
#[derive(Debug)]
pub enum End {
    /// All segments were sent (exports only; a timeshift feed never finishes by itself).
    Finished,
    /// The receiving side of the channel was dropped: the client left.
    ClientGone,
    /// The cancel token fired (session closed, `max_duration`, access revoked, shutdown).
    Cancelled,
    /// The client does not read fast enough, see the module docs.
    SlowConsumer,
    /// Reading the archive failed.
    Failed(io::Error),
}

/// A feed's channel and cancel token.
struct Link<'a> {
    tx: &'a mpsc::Sender<Bytes>,
    cancel: &'a CancellationToken,
    opts: FeedOptions,
}

impl Link<'_> {
    /// Queues `data` in chunks. `Err` is the end of the feed.
    async fn send(&self, data: Bytes) -> Result<(), End> {
        let mut at = 0;
        while at < data.len() {
            let to = (at + self.opts.chunk.max(TS_PACKET_SIZE)).min(data.len());
            let chunk = data.slice(at..to);
            at = to;
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(End::Cancelled),
                sent = timeout(self.opts.stall, self.tx.send(chunk)) => match sent {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Err(End::ClientGone),
                    Err(_) => return Err(End::SlowConsumer),
                },
            }
        }
        Ok(())
    }

    /// Sleeps until `at`, or until the feed must end.
    async fn sleep_until(&self, at: Instant) -> Result<(), End> {
        self.pause(sleep_until(at)).await
    }

    async fn pause(&self, wait: impl Future<Output = ()>) -> Result<(), End> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(End::Cancelled),
            () = self.tx.closed() => Err(End::ClientGone),
            () = wait => Ok(()),
        }
    }
}

/// The packet that marks a discontinuity in front of `data` (the start of a segment): an
/// adaptation-field-only packet with `discontinuity_indicator` on the PCR PID of the segment,
/// with the continuity counter the packet before the first PCR packet of that PID would have
/// had. `None` when the data has no PCR packet (or is not aligned TS).
#[must_use]
pub fn discontinuity_before(data: &[u8]) -> Option<Bytes> {
    for bytes in data.as_chunks::<TS_PACKET_SIZE>().0 {
        if bytes[0] != SYNC_BYTE {
            return None;
        }
        let packet = TsPacket::new(bytes);
        if packet.pcr().is_some() {
            // A packet without payload repeats the counter of its predecessor.
            let cc = if packet.has_payload() {
                packet.cc().wrapping_sub(1) & 0x0F
            } else {
                packet.cc()
            };
            let built = discontinuity_packet(packet.pid(), cc).ok()?;
            return Some(Bytes::copy_from_slice(&built));
        }
    }
    None
}

fn media_duration(meta: &SegmentMeta) -> Duration {
    Duration::from_micros(u64::from(meta.duration_90k) * 1_000_000 / 90_000)
}

/// Streams the archive from `first` onwards at 1x: `first` at once, then every segment when
/// the media time before it has played, following the archive as it grows. Runs until the
/// client leaves, `cancel` fires, the client is too slow or reading fails.
pub async fn run_timeshift<S: SegmentSource>(
    source: &S,
    first: SegmentMeta,
    tx: &mpsc::Sender<Bytes>,
    cancel: &CancellationToken,
    opts: FeedOptions,
) -> End {
    match timeshift(source, first, Link { tx, cancel, opts }).await {
        Ok(never) => match never {},
        Err(end) => end,
    }
}

async fn timeshift<S: SegmentSource>(
    source: &S,
    first: SegmentMeta,
    link: Link<'_>,
) -> Result<std::convert::Infallible, End> {
    let mut cur = first;
    let mut sent_any = false;
    let mut skipped = false;
    // When the segment in hand is due: the media time before it has played by then.
    let mut due = Instant::now();
    loop {
        match source.read(&cur).await {
            Ok(Some(data)) => {
                link.sleep_until(due).await?;
                if sent_any
                    && (skipped || cur.gap_before || cur.discontinuity)
                    && let Some(marker) = discontinuity_before(&data)
                {
                    link.send(marker).await?;
                }
                skipped = false;
                link.send(data).await?;
                sent_any = true;
                if Instant::now() > due + link.opts.max_lag {
                    return Err(End::SlowConsumer);
                }
                due += media_duration(&cur);
            }
            // The extent was removed meanwhile: the next segment follows a hole.
            Ok(None) => skipped = true,
            Err(e) => return Err(End::Failed(e)),
        }
        let mut waited = false;
        loop {
            match source.next(&cur).await {
                Ok(Some(next)) => {
                    cur = next;
                    break;
                }
                Ok(None) => {
                    waited = true;
                    link.pause(sleep(link.opts.poll)).await?;
                }
                Err(e) => return Err(End::Failed(e)),
            }
        }
        if waited {
            // Waiting for the archive is not lag: the next segment is due now.
            due = Instant::now();
        }
    }
}

/// Sends `metas` as fast as the client reads them, then ends. A segment whose extent was
/// removed is skipped (the next one gets a discontinuity marker).
pub async fn run_export<S: SegmentSource>(
    source: &S,
    metas: &[SegmentMeta],
    tx: &mpsc::Sender<Bytes>,
    cancel: &CancellationToken,
    opts: FeedOptions,
) -> End {
    let link = Link { tx, cancel, opts };
    match export(source, metas, &link).await {
        Ok(()) => End::Finished,
        Err(end) => end,
    }
}

async fn export<S: SegmentSource>(
    source: &S,
    metas: &[SegmentMeta],
    link: &Link<'_>,
) -> Result<(), End> {
    let mut sent_any = false;
    let mut skipped = false;
    for meta in metas {
        let data = match source.read(meta).await {
            Ok(Some(d)) => d,
            Ok(None) => {
                skipped = true;
                continue;
            }
            Err(e) => return Err(End::Failed(e)),
        };
        if link.cancel.is_cancelled() {
            return Err(End::Cancelled);
        }
        if sent_any
            && (skipped || meta.gap_before || meta.discontinuity)
            && let Some(marker) = discontinuity_before(&data)
        {
            link.send(marker).await?;
        }
        skipped = false;
        link.send(data).await?;
        sent_any = true;
    }
    Ok(())
}

#[cfg(test)]
#[path = "timeshift_tests.rs"]
mod tests;
