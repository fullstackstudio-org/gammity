//! RTMP ingest (AD-23, AD-24): publishers (OBS, encoders, ffmpeg) send H.264/H.265 and AAC
//! to the shared RTMP server; listener inputs turn it into an SPTS.
//!
//! - [`RtmpServer`] ([`server`]): one accept loop per `rtmp.listeners` entry (optionally
//!   RTMPS). Every connection gets a task that runs the handshake, `connect` and `publish`
//!   (within [`server::ADMISSION_TIMEOUT`]), admits the publisher (registered name, stream
//!   key, publish policy, one publisher per name) and hands the connection to the source of
//!   the input.
//! - [`RtmpRegistry`] ([`registry`]): publish name to waiting listener source; publishers.
//! - [`RtmpFactory`]: the listener source. While it runs, it registers its publish name and
//!   waits for a publisher; it then drives that connection itself: RTMP messages in, FLV to
//!   TS with [`remux::FlvRemux`] (in this task, under no lock shared with other publishers),
//!   aligned TS chunks out. The status says `waiting for publisher` until one publishes.
//!
//! - Play (AD-69): a listener `rtmp` output registers its play name in the same registry
//!   ([`RtmpRegistry::register_play`]). The server admits a `play` (failed-attempt backoff,
//!   registered name, access policy with protocol `rtmp`) and hands the connection, with the
//!   `play` still pending, to that output as a [`PlayClient`]; the output serves it.
//!
//! Keys and the query of a stream name never appear in a log line; names are logged after
//! the query is cut off.

mod caller;
mod registry;
mod remux;
pub mod server;

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::model::{RtmpInput, RtmpMode};
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, StreamId, TsChunk,
};
use gammity_rtmp::session::CODE_PUBLISH_BAD_NAME;
use gammity_rtmp::{ServerSession, SessionEvent};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

pub use caller::{RtmpCallerFactory, RtmpCallerStats};
pub use registry::{
    PlayGuard, PlayRegistration, RtmpListenerStatus, RtmpNameInfo, RtmpPlayInfo, RtmpPublisherInfo,
    RtmpRegistry, RtmpSnapshot,
};
pub use server::{
    FAILED_PUBLISH_WINDOW, MAX_FAILED_PUBLISHES, RtmpServer, RtmpServerConfig, RtmpServerListener,
    admission_slots,
};
/// The TLS acceptor type of RTMPS listeners.
pub use tokio_rustls::TlsAcceptor;

use crate::InputError;
use registry::{PublisherSlot, Registration};

/// Seconds without media before a publisher counts as stalled, when `timeout_s` is unset.
const DEFAULT_STALL_S: u32 = 5;
/// Largest chunk published on the source bus: 7 packets.
const BUS_CHUNK: usize = 7 * gammity_ts::packet::TS_PACKET_SIZE;
/// Read buffer of a publisher connection.
const READ_BUF: usize = 64 * 1024;
/// Longest a write to a publisher (acknowledgements, pings) may take.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Status of a listener input without a publisher.
pub const WAITING_FOR_PUBLISHER: &str = "waiting for publisher";

/// A byte stream to a client: TCP or TLS over TCP.
pub trait RtmpIo: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> RtmpIo for T {}

/// Counters of one publisher connection; the API reads them from [`RtmpPublisherInfo`].
#[derive(Debug, Default)]
pub struct PublisherStats {
    /// Bytes of audio and video tag bodies received.
    pub bytes: Counter,
    /// Video frames passed on.
    pub video_frames: Counter,
    /// Audio frames passed on.
    pub audio_frames: Counter,
    /// Video keyframes passed on.
    pub keyframes: Counter,
    /// Frames dropped because the publisher sent faster than real time for too long.
    pub dropped_frames: Counter,
    /// Timestamp jumps and codec changes (each marks a discontinuity).
    pub discontinuities: Counter,
    /// Media messages that could not be parsed.
    pub malformed: Counter,
    video_codec: AtomicU8,
    audio_codec: AtomicU8,
}

impl PublisherStats {
    /// The video codec once its header arrived: `h264` or `h265`.
    #[must_use]
    pub fn video_codec(&self) -> Option<&'static str> {
        match self.video_codec.load(Ordering::Relaxed) {
            remux::VIDEO_H264 => Some("h264"),
            remux::VIDEO_H265 => Some("h265"),
            _ => None,
        }
    }

    /// The audio codec once its header arrived: `aac`.
    #[must_use]
    pub fn audio_codec(&self) -> Option<&'static str> {
        match self.audio_codec.load(Ordering::Relaxed) {
            remux::AUDIO_AAC => Some("aac"),
            _ => None,
        }
    }
}

/// Counters of an RTMP listener input; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct RtmpStats {
    /// Publishers that started publishing.
    pub publishers: Counter,
    /// 1 while a publisher is connected, else 0 (gauge).
    pub connected: Counter,
    /// Media bytes received over all publishers.
    pub bytes: Counter,
}

/// A publisher the server admitted, handed to the source of its input.
pub(crate) struct Publisher {
    pub(crate) io: Box<dyn RtmpIo>,
    pub(crate) session: ServerSession,
    pub(crate) slot: PublisherSlot,
    /// Connection limits held for as long as the publisher is connected.
    pub(crate) _permit: server::ConnPermit,
}

impl fmt::Debug for Publisher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Publisher")
            .field("slot", &self.slot)
            .finish_non_exhaustive()
    }
}

/// A player the server admitted (its play name is registered by a running listener output
/// and the access policy let it in), handed to that output. The `play` is still pending on
/// [`PlayClient::stream_id`]: the output answers it with [`ServerSession::accept_play`] or
/// [`ServerSession::reject_play`], and from then on drives the connection itself.
pub struct PlayClient {
    /// The connection (TCP, or TLS over TCP for RTMPS).
    pub io: Box<dyn RtmpIo>,
    /// The RTMP session, with the `play` pending.
    pub session: ServerSession,
    /// Message stream id of the pending `play`.
    pub stream_id: u32,
    /// The play name, without its query.
    pub name: String,
    /// Client address.
    pub remote: std::net::SocketAddr,
    /// Whether it came in over RTMPS.
    pub tls: bool,
    /// What the access policy was asked, for re-checks.
    pub access: gammity_core::access::AccessRequest,
    /// What the access policy answered (user, `max_duration`, `recheck`).
    pub decision: gammity_core::access::Decision,
    /// Connection limits; hold it for as long as the player is connected.
    pub permit: PlayPermit,
    /// Cancelled when the RTMP server stops (a changed `rtmp` section restarts it): the
    /// player must go then.
    pub server_cancel: tokio_util::sync::CancellationToken,
}

/// The connection limits (global and per client network) a player holds; they are given
/// back when it is dropped.
#[derive(Debug)]
pub struct PlayPermit(#[allow(dead_code)] pub(crate) server::ConnPermit);

impl fmt::Debug for PlayClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Neither the query nor the decision (it may carry a user) are shown.
        f.debug_struct("PlayClient")
            .field("name", &self.name)
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

/// Creates RTMP listener sources from an [`RtmpInput`].
#[derive(Debug, Clone)]
pub struct RtmpFactory {
    stream: StreamId,
    input: RtmpInput,
    name: String,
    registry: RtmpRegistry,
    key: SourceKey,
    stats: Arc<RtmpStats>,
}

impl RtmpFactory {
    /// The factory of input `input` of stream `stream`, registering on `registry`.
    pub fn new(
        stream: &str,
        input: &RtmpInput,
        registry: &RtmpRegistry,
    ) -> Result<Self, InputError> {
        if input.mode != RtmpMode::Listener {
            return Err(InputError::Invalid(
                "an RTMP caller input does not use the RTMP server".into(),
            ));
        }
        let name = input.publish_name(stream).to_owned();
        if name.is_empty() || name.contains(['/', '?', '&']) {
            return Err(InputError::Invalid(format!(
                "invalid RTMP publish name {name:?}"
            )));
        }
        let mut key = format!("rtmp://listener/{name}");
        if let Some(secret) = &input.key {
            // A new key restarts the source (and disconnects the publisher), so a revoked
            // key ends the current publish; only a keyed hash goes into the key.
            let mut hasher = crate::secret_hasher();
            secret.raw().hash(&mut hasher);
            key.push_str(&format!(" #{:016x}", hasher.finish()));
        }
        if let Some(timeout) = input.timeout_s {
            key.push_str(&format!("?timeout={timeout}"));
        }
        Ok(Self {
            stream: StreamId::new(stream),
            input: input.clone(),
            name,
            registry: registry.clone(),
            key: SourceKey::public(key),
            stats: Arc::new(RtmpStats::default()),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<RtmpStats> {
        Arc::clone(&self.stats)
    }

    /// The publish name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl SourceFactory for RtmpFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(ListenerSource {
            factory: self.clone(),
            stall: Duration::from_secs(u64::from(
                self.input.timeout_s.unwrap_or(DEFAULT_STALL_S).max(1),
            )),
        }))
    }
}

struct ListenerSource {
    factory: RtmpFactory,
    stall: Duration,
}

#[async_trait]
impl Source for ListenerSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let f = &self.factory;
        let (_registration, mut publishers) = f.registry.register(
            &f.name,
            Registration {
                stream: f.stream.clone(),
                input: f.input.id.clone(),
                key: f.input.key.clone(),
            },
        );
        loop {
            ctx.set_status(SourceStatus::Failed {
                reason: WAITING_FOR_PUBLISHER.to_owned(),
            });
            let publisher = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                p = publishers.recv() => p,
            };
            // The sender lives in the registry entry this source owns.
            let Some(publisher) = publisher else {
                return Err(SourceError::Other("RTMP registration lost".into()));
            };
            let remote = publisher.slot.info().remote;
            info_on_air!(ctx, source = %ctx.key, "RTMP publisher {remote} publishing to {:?}", f.name);
            f.stats.publishers.inc();
            f.stats.connected.set(1);
            let ended = drive(publisher, self.stall, &f.stats, &ctx).await;
            f.stats.connected.set(0);
            match ended {
                Ended::Cancelled => return Ok(()),
                Ended::Lost(reason) => {
                    warn_on_air!(ctx, source = %ctx.key, "RTMP publisher {remote} of {:?}: {reason}", f.name);
                }
            }
        }
    }
}

enum Ended {
    Cancelled,
    Lost(String),
}

/// Serves one publisher until it goes away.
async fn drive(mut p: Publisher, stall: Duration, stats: &RtmpStats, ctx: &SourceCtx) -> Ended {
    let started = std::time::Instant::now();
    let pstats = Arc::clone(p.slot.stats());
    let mut remux = remux::FlvRemux::new(Arc::clone(&pstats), started);
    let mut buf = vec![0u8; READ_BUF];
    let mut deadline = Instant::now() + stall;
    let mut tick = tokio::time::interval(remux::TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut running = false;
    let mut bytes_seen = 0u64;
    let cancelled = p.slot.cancelled().clone();
    let ended = loop {
        // Events the session produced (also the ones buffered during admission).
        let mut got_media = false;
        let mut stopped = false;
        let mut failed = None;
        while let Some(event) = p.session.poll_event() {
            match event {
                SessionEvent::Media(m) => {
                    got_media = true;
                    if let Some(notice) =
                        remux.media(m.kind, m.timestamp_ms, &m.data, std::time::Instant::now())
                    {
                        warn_on_air!(ctx, source = %ctx.key, "RTMP publisher {}: {notice}", p.slot.info().remote);
                    }
                }
                SessionEvent::StreamEnded { .. } => stopped = true,
                // One publish per connection: a second one is refused (left unanswered, the
                // session would wait for a decision and stop reading).
                SessionEvent::PublishRequest { stream_id, .. } => {
                    if let Err(e) = p.session.reject_publish(
                        stream_id,
                        CODE_PUBLISH_BAD_NAME,
                        "this connection is already publishing",
                    ) {
                        failed = Some(format!("protocol error: {e}"));
                    }
                }
                // A publisher connection does not play (and, left unanswered, the session
                // would wait for a decision and stop reading).
                SessionEvent::PlayRequest { stream_id, .. } => {
                    if let Err(e) = p.session.reject_play(
                        stream_id,
                        gammity_rtmp::session::CODE_PLAY_FAILED,
                        "this connection is publishing",
                    ) {
                        failed = Some(format!("protocol error: {e}"));
                    }
                }
                _ => {}
            }
        }
        if let Some(reason) = failed {
            break Ended::Lost(reason);
        }
        if got_media {
            deadline = Instant::now() + stall;
        }
        publish(&mut remux, ctx, &mut running);
        let total = pstats.bytes.get();
        stats.bytes.add(total - bytes_seen);
        bytes_seen = total;
        let out = p.session.take_output();
        if !out.is_empty() {
            match tokio::time::timeout(WRITE_TIMEOUT, p.io.write_all(&out)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => break Ended::Lost(format!("write failed: {e}")),
                Err(_) => break Ended::Lost("write timed out".into()),
            }
        }
        if stopped {
            break Ended::Lost("the publisher stopped publishing".into());
        }
        let wake = remux.next_wake().map(Instant::from_std);
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => break Ended::Cancelled,
            () = cancelled.cancelled() => {
                break Ended::Lost(p.slot.reason().unwrap_or("disconnected").to_owned());
            }
            r = p.io.read(&mut buf) => match r {
                Ok(0) => break Ended::Lost("connection closed".into()),
                Ok(n) => {
                    if let Err(e) = p.session.push(&buf[..n]) {
                        break Ended::Lost(format!("protocol error: {e}"));
                    }
                }
                Err(e) => break Ended::Lost(format!("read failed: {e}")),
            },
            () = sleep_until(wake) => remux.poll(std::time::Instant::now()),
            _ = tick.tick() => remux.poll(std::time::Instant::now()),
            () = tokio::time::sleep_until(deadline) => {
                break Ended::Lost(format!("no media for {} s", stall.as_secs()));
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(200), p.io.shutdown()).await;
    if let Ended::Lost(reason) = &ended {
        p.slot.close(reason);
    }
    ended
}

/// Waits until `at`, or forever without one.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Publishes what the remuxer wrote, in bus-sized zero-copy slices.
fn publish(remux: &mut remux::FlvRemux, ctx: &SourceCtx, running: &mut bool) {
    let Some(mut data) = remux.take_output() else {
        return;
    };
    if !*running {
        *running = true;
        ctx.set_status(SourceStatus::Running);
    }
    let now = std::time::Instant::now();
    while data.len() > BUS_CHUNK {
        ctx.publish(TsChunk::new_unchecked(data.split_to(BUS_CHUNK), now));
    }
    ctx.publish(TsChunk::new_unchecked(data, now));
}

/// Compares two byte strings in constant time (for equal lengths).
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn input(json: serde_json::Value) -> RtmpInput {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn keys_hide_the_stream_key_and_names_default_to_the_stream() {
        let registry = RtmpRegistry::default();
        let plain = RtmpFactory::new(
            "ch1",
            &input(serde_json::json!({ "id": "i", "mode": "listener" })),
            &registry,
        )
        .unwrap();
        assert_eq!(plain.name(), "ch1");
        assert_eq!(plain.key().as_str(), "rtmp://listener/ch1");
        let keyed = RtmpFactory::new(
            "ch1",
            &input(
                serde_json::json!({ "id": "i", "mode": "listener", "name": "obs",
                                       "key": "very-secret-key" }),
            ),
            &registry,
        )
        .unwrap();
        assert!(keyed.key().as_str().starts_with("rtmp://listener/obs #"));
        assert!(!keyed.key().as_str().contains("very-secret-key"));
        assert!(
            RtmpFactory::new(
                "ch1",
                &input(serde_json::json!({ "id": "i", "mode": "listener", "name": "a/b" })),
                &registry,
            )
            .is_err()
        );
    }

    #[test]
    fn constant_time_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
