//! Replay of a capture file (pcap or pcapng): the TS of one UDP or RTP flow in it, paced on the
//! capture timestamps, optionally looping. Feeds the stream like a [`crate::file`] input.
//!
//! # Which flow
//!
//! `flow` names the destination `address:port` of the datagrams to replay. Without it the first
//! datagram in the file that carries MPEG-TS (whole 188-byte packets behind the UDP header or
//! behind an RTP header) picks the flow; every other flow is ignored. The pick is kept over
//! loops, so every pass replays the same flow.
//!
//! # Pacing
//!
//! A datagram leaves at `start + (its timestamp - the timestamp of the first datagram of the
//! pass)`. The source wakes at most once per [`PACE_QUANTUM`] and publishes everything that is
//! due, as the file input does. A pause in the capture longer than [`MAX_GAP`] is shortened to
//! that (and counted in `gaps_capped`), so a capture with a hole does not stall the stream. When
//! the schedule falls more than [`MAX_LAG`] behind real time the clock is reset instead of
//! bursting.
//!
//! # Looping
//!
//! Like the file input: after the first pass the continuity counters keep counting across the
//! wrap and the first PCR of every PCR PID carries the discontinuity flag, and
//! [`PcapStats::loops`] counts the completed passes. Without `loop` the source sets the status
//! to `Stopped` at the end and idles until cancelled.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::BytesMut;
use gammity_config::model::PcapInput;
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_ts::aligner::TsAligner;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::pcap::{PcapReader, decode_udp, ts_in_payload};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::file::LoopFixer;
use crate::{AlignStats, AlignerSync, InputError, SLAB_SIZE};

/// Chunks are cut in multiples of this many packets where possible (one stream bus chunk).
const PACKETS_PER_CHUNK: usize = 7;
/// The source wakes at most once per this long to publish what is due.
const PACE_QUANTUM: Duration = Duration::from_millis(4);
/// A pause in the capture longer than this is replayed as this long.
pub const MAX_GAP: Duration = Duration::from_secs(5);
/// When the schedule is this far behind real time, the clock is reset instead of bursting.
const MAX_LAG: Duration = Duration::from_millis(250);
/// Waits shorter than this are skipped (the datagram goes out a little early).
const SLEEP_FLOOR: Duration = Duration::from_millis(1);

/// Counters of a pcap source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct PcapStats {
    /// Completed passes over the file that were followed by a new one (`loop: true`).
    pub loops: Counter,
    /// Datagrams of the replayed flow that were published.
    pub datagrams: Counter,
    /// Frames that were not part of the replayed flow, not UDP, or carried no TS.
    pub skipped: Counter,
    /// Pauses in the capture that were shortened to [`MAX_GAP`].
    pub gaps_capped: Counter,
    /// TS alignment counters.
    pub align: AlignStats,
}

/// Creates pcap sources from a [`PcapInput`].
#[derive(Debug, Clone)]
pub struct PcapFactory {
    path: PathBuf,
    flow: Option<SocketAddr>,
    looped: bool,
    key: SourceKey,
    stats: Arc<PcapStats>,
}

impl PcapFactory {
    /// Validates the input and builds the factory. The file itself is opened when the source
    /// starts.
    pub fn new(input: &PcapInput) -> Result<Self, InputError> {
        if input.path.trim().is_empty() {
            return Err(InputError::Invalid("capture file path is empty".into()));
        }
        let flow = input.flow_addr().map_err(InputError::Invalid)?;
        let path = std::path::absolute(&input.path)
            .map_err(|e| InputError::Invalid(format!("invalid path: {e}")))?;
        let mut key = format!("pcap://{}", path.display());
        let mut sep = '?';
        if let Some(flow) = flow {
            key.push_str(&format!("{sep}flow={flow}"));
            sep = '&';
        }
        if !input.looped {
            key.push_str(&format!("{sep}loop=off"));
        }
        Ok(Self {
            path,
            flow,
            looped: input.looped,
            // A local path, the flow and the loop flag: nothing secret.
            key: SourceKey::public(key),
            stats: Arc::new(PcapStats::default()),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<PcapStats> {
        Arc::clone(&self.stats)
    }
}

impl SourceFactory for PcapFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(PcapSource {
            path: self.path.clone(),
            wanted: self.flow,
            selected: self.flow,
            looped: self.looped,
            stats: Arc::clone(&self.stats),
            fixer: LoopFixer::new(),
            base: Instant::now(),
            last_publish: None,
            last_due: Instant::now(),
            last_gap: Duration::from_millis(1),
        }))
    }
}

struct PcapSource {
    path: PathBuf,
    /// The flow from the config, if any.
    wanted: Option<SocketAddr>,
    /// The flow being replayed: `wanted`, or the first flow with TS in the file.
    selected: Option<SocketAddr>,
    looped: bool,
    stats: Arc<PcapStats>,
    fixer: LoopFixer,
    /// When the first datagram of the current pass is due.
    base: Instant,
    last_publish: Option<Instant>,
    /// When the last datagram of the previous pass was due.
    last_due: Instant,
    /// The pause between the last two datagrams, used as the pause at the wrap.
    last_gap: Duration,
}

/// Pass-local pacing state.
struct Pass {
    first_ts: Option<u64>,
    prev_ts: u64,
    /// Nanoseconds cut out of the timeline by shortened pauses.
    skew: u64,
}

#[async_trait]
impl Source for PcapSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        self.base = Instant::now();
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
            self.fixer.next_pass();
            // The next pass starts one typical pause after the last datagram of this one.
            self.base = self.last_due + self.last_gap;
        }
    }
}

impl PcapSource {
    /// Plays the file once. `Ok(false)` when cancelled, `Ok(true)` at the end of the file.
    async fn play(&mut self, mut file: File, ctx: &SourceCtx) -> Result<bool, SourceError> {
        let mut reader = PcapReader::new();
        let mut aligner = TsAligner::new();
        let mut aligner_sync = AlignerSync::default();
        let mut raw = BytesMut::with_capacity(SLAB_SIZE);
        let mut pass = Pass {
            first_ts: None,
            prev_ts: 0,
            skew: 0,
        };
        let mut eof = false;
        loop {
            let record = reader
                .next_record()
                .map_err(|e| SourceError::Other(format!("{}: {e}", self.path.display())))?;
            let Some(record) = record else {
                if eof {
                    break;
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
                    reader.push(&raw);
                }
                continue;
            };
            let Some(datagram) = decode_udp(record.linktype, &record.data) else {
                self.stats.skipped.inc();
                continue;
            };
            if self.selected.is_some_and(|f| f != datagram.dst) {
                self.stats.skipped.inc();
                continue;
            }
            let Some(packets) = ts_in_payload(datagram.payload) else {
                self.stats.skipped.inc();
                continue;
            };
            if self.selected.is_none() {
                tracing::info!(
                    path = %self.path.display(),
                    flow = %datagram.dst,
                    "pcap input: replaying the first flow that carries TS"
                );
                self.selected = Some(datagram.dst);
            }
            if !self.pace(&mut pass, record.ts_ns, ctx).await {
                return Ok(false);
            }
            let mut data = BytesMut::with_capacity(packets.len());
            aligner.push(packets, |run| data.extend_from_slice(run.packets()));
            aligner_sync.sync(&aligner, &self.stats.align);
            for packet in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
                self.fixer.process(packet);
            }
            let recv = std::time::Instant::now();
            let mut rest = data.freeze();
            while rest.len() > PACKETS_PER_CHUNK * TS_PACKET_SIZE {
                let head = rest.split_to(PACKETS_PER_CHUNK * TS_PACKET_SIZE);
                ctx.publish(TsChunk::new_unchecked(head, recv));
            }
            if !rest.is_empty() {
                ctx.publish(TsChunk::new_unchecked(rest, recv));
            }
            self.stats.datagrams.inc();
            self.last_publish = Some(Instant::now());
        }
        if self.selected.is_none() || pass.first_ts.is_none() {
            return Err(SourceError::Other(match self.wanted {
                Some(flow) => format!("{} has no datagrams with TS to {flow}", self.path.display()),
                None => format!(
                    "{} has no UDP or RTP flow that carries MPEG-TS",
                    self.path.display()
                ),
            }));
        }
        Ok(true)
    }

    /// Waits until the datagram captured at `ts_ns` is due. False on cancel.
    async fn pace(&mut self, pass: &mut Pass, ts_ns: u64, ctx: &SourceCtx) -> bool {
        // The first datagram of a pass is due at `base`.
        let first = *pass.first_ts.get_or_insert(ts_ns);
        if pass.prev_ts == 0 {
            pass.prev_ts = ts_ns;
        }
        let gap = ts_ns.saturating_sub(pass.prev_ts);
        let max_gap = u64::try_from(MAX_GAP.as_nanos()).unwrap_or(u64::MAX);
        if gap > max_gap {
            pass.skew += gap - max_gap;
            self.stats.gaps_capped.inc();
        }
        if ts_ns >= pass.prev_ts {
            self.last_gap = Duration::from_nanos(gap.min(max_gap)).min(Duration::from_millis(100));
            pass.prev_ts = ts_ns;
        }
        let rel = ts_ns.saturating_sub(first).saturating_sub(pass.skew);
        let mut due = self.base + Duration::from_nanos(rel);
        let now = Instant::now();
        if due + MAX_LAG < now {
            // Far behind (a stalled task, a paused process): continue from now.
            self.base += now - due;
            due = now;
        }
        self.last_due = due;
        if due > now + SLEEP_FLOOR {
            let wake = due.max(self.last_publish.map_or(due, |t| t + PACE_QUANTUM));
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return false,
                () = tokio::time::sleep_until(wake) => {}
            }
        }
        !ctx.cancel.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(extra: &serde_json::Value) -> PcapInput {
        let mut v = serde_json::json!({ "id": "p", "path": "/x/a.pcap" });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn key_distinguishes_flow_and_loop() {
        let key = |extra| PcapFactory::new(&input(&extra)).unwrap().key().to_string();
        assert_eq!(key(serde_json::json!({})), "pcap:///x/a.pcap");
        assert_eq!(
            key(serde_json::json!({ "flow": "239.1.1.1:5000", "loop": false })),
            "pcap:///x/a.pcap?flow=239.1.1.1:5000&loop=off"
        );
    }

    #[test]
    fn a_bad_flow_is_refused() {
        let err = PcapFactory::new(&input(&serde_json::json!({ "flow": "nope" })));
        assert!(err.is_err());
    }
}
