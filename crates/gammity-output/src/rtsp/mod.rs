//! RTSP playback (AD-69): the RTSP server of gammity ([`RtspServer`], on `rtsp.listeners`)
//! and the `rtsp` output that registers a stream on it. Players, set-top boxes and recorders
//! open `rtsp://host:port/<name>` (or `rtsps://` on a TLS listener).
//!
//! - **Registry.** An `rtsp` output registers its path name in the [`RtspRegistry`] while it
//!   runs. The server looks names up there, asks the access gate (protocol `rtsp`) and, at
//!   `PLAY`, hands the player to the output, which opens its session (`max_clients`) and
//!   from then on feeds it frames. The lock is only taken on registration, lookup and for
//!   the API; never on the media path.
//! - **One demux for all players.** The output task owns the [`media::MediaReader`] that
//!   turns the transport stream into access units; every frame goes, as one shared message,
//!   to the queue of each player. The task keeps the description of the stream (the codec
//!   parameters the SDP needs) up to date in a watch channel the server reads at
//!   `DESCRIBE`. While nobody plays and the description is complete, only the PAT and PMT
//!   are followed.
//! - **Per player** (in the server's connection task, [`session`]): its own SSRC, sequence
//!   numbers and RTP time stamps, the packetisers of [`packetize`], RTCP sender reports
//!   ([`rtcp`]). A player starts at the next video keyframe.
//! - **Slow players never block the bus.** The output task only does `try_send`; a player
//!   whose queue is full, whose socket takes nothing for [`SLOW_STALL`] or whose unsent bytes
//!   pass [`MAX_PENDING`] is closed with the reason `slow_consumer`.
//! - **Notice stream** (`on_limit: "notice"` of the per-viewer limit): a player the limit
//!   picks goes on, on the same connection and RTP session, with the notice stream
//!   ([`notice_feed`] says what fits the SDP, [`session::Player::splice`] how the time line
//!   continues).
//! - **Unsupported codecs.** A stream with codecs RTSP play cannot carry gives the output
//!   status `unsupported_codec`, closes the players and makes the server refuse new ones.

pub(crate) mod media;
mod notice_feed;
mod packetize;
mod rtcp;
mod sdp;
mod server;
mod session;

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::model::RtspOutput;
use gammity_core::session::{REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED, SessionProtocol};
use gammity_core::stats::Counter;
use gammity_core::{
    NewSession, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId, OutputStatus,
    Session, SessionGuard, SessionRegistry, StreamId,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;

use self::media::{Frame, MediaDesc, MediaReader, Readiness};
use crate::OutputBuildError;

pub use server::{RtspListenerStatus, RtspServer, RtspServerConfig, RtspServerListener};

/// Most bytes that may wait for the socket of a TCP player (about 4 s of a 8 Mbit/s stream).
pub(crate) const MAX_PENDING: usize = 4 << 20;
/// Longest the socket of a TCP player may take nothing while bytes wait.
pub(crate) const SLOW_STALL: Duration = Duration::from_secs(5);
/// Frames that may wait in the queue of one player.
const CLIENT_QUEUE: usize = 1024;
/// Players that may wait for their output at the same time.
const ATTACH_QUEUE: usize = 16;
/// How often the output task looks after its players.
const TICK: Duration = Duration::from_secs(1);

/// Counters of an RTSP output; they survive restarts of the output.
#[derive(Debug, Default)]
pub struct RtspOutputStats {
    /// Players that started playing.
    pub players: Counter,
    /// Players connected right now (gauge).
    pub connected: Counter,
    /// Frames handed to the players (once per frame, whatever the number of players).
    pub frames: Counter,
    /// Players closed because they did not take the data.
    pub slow_disconnects: Counter,
    /// 1 while the stream has codecs RTSP play cannot carry (gauge).
    pub unsupported: Counter,
}

/// A player the server wants to attach to an output at its `PLAY`.
pub(crate) struct AttachRequest {
    pub(crate) remote: SocketAddr,
    pub(crate) user_agent: Option<String>,
    pub(crate) user: Option<String>,
    /// The query of the URL, already sanitized.
    pub(crate) query: Vec<(String, String)>,
    /// `rtsp/tcp`, `rtsp/udp` or `rtsps`.
    pub(crate) peer_info: String,
    pub(crate) reply: oneshot::Sender<Result<Attached, AttachError>>,
}

/// Why an output did not take a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachError {
    /// The output serves `max_clients` players.
    Full,
    /// The stream cannot be sent right now.
    Unavailable,
}

/// What the output gives a player it took.
pub(crate) struct Attached {
    pub(crate) session: Arc<Session>,
    pub(crate) guard: SessionGuard,
    pub(crate) frames: mpsc::Receiver<Arc<Frame>>,
    /// The registry of the session (to switch it to a notice stream).
    pub(crate) sessions: SessionRegistry,
}

/// What the server needs about a registered path name.
#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) stream: StreamId,
    pub(crate) output: OutputId,
    /// Whether the output takes new players now.
    pub(crate) ready: bool,
    /// The description of the stream (`None` until a track is known).
    pub(crate) desc: watch::Receiver<Option<Arc<MediaDesc>>>,
    /// Where `PLAY` hands players to.
    pub(crate) attach: mpsc::Sender<AttachRequest>,
}

/// A registered path name, for the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtspPlayInfo {
    /// Path name.
    pub name: String,
    /// Stream of the output.
    pub stream: String,
    /// Output id.
    pub output: String,
}

struct Entry {
    generation: u64,
    stream: StreamId,
    output: OutputId,
    ready: Arc<AtomicBool>,
    desc: watch::Receiver<Option<Arc<MediaDesc>>>,
    attach: mpsc::Sender<AttachRequest>,
}

#[derive(Default)]
struct Inner {
    names: Mutex<HashMap<String, Entry>>,
    next: AtomicU64,
}

/// The path names of the running `rtsp` outputs; see the module docs. Cheap to clone;
/// clones share the state.
#[derive(Clone, Default)]
pub struct RtspRegistry {
    inner: Arc<Inner>,
}

impl fmt::Debug for RtspRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RtspRegistry").finish_non_exhaustive()
    }
}

impl RtspRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.inner
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn register(
        &self,
        name: &str,
        stream: StreamId,
        output: OutputId,
        ready: Arc<AtomicBool>,
        desc: watch::Receiver<Option<Arc<MediaDesc>>>,
    ) -> (RegistrationGuard, mpsc::Receiver<AttachRequest>) {
        let (tx, rx) = mpsc::channel(ATTACH_QUEUE);
        let generation = self.inner.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock().insert(
            name.to_owned(),
            Entry {
                generation,
                stream,
                output,
                ready,
                desc,
                attach: tx,
            },
        );
        (
            RegistrationGuard {
                registry: self.clone(),
                name: name.to_owned(),
                generation,
            },
            rx,
        )
    }

    pub(crate) fn lookup(&self, name: &str) -> Option<Target> {
        self.lock().get(name).map(|e| Target {
            stream: e.stream.clone(),
            output: e.output.clone(),
            ready: e.ready.load(Ordering::Relaxed),
            desc: e.desc.clone(),
            attach: e.attach.clone(),
        })
    }

    /// The registered path names, sorted.
    #[must_use]
    pub fn list(&self) -> Vec<RtspPlayInfo> {
        let mut names: Vec<RtspPlayInfo> = self
            .lock()
            .iter()
            .map(|(name, e)| RtspPlayInfo {
                name: name.clone(),
                stream: e.stream.as_str().to_owned(),
                output: e.output.as_str().to_owned(),
            })
            .collect();
        names.sort_by(|a, b| a.name.cmp(&b.name));
        names
    }
}

/// Keeps a path name registered; dropping it removes the registration (unless a newer one
/// replaced it).
struct RegistrationGuard {
    registry: RtspRegistry,
    name: String,
    generation: u64,
}

impl Drop for RegistrationGuard {
    fn drop(&mut self) {
        let mut names = self.registry.lock();
        if names
            .get(&self.name)
            .is_some_and(|e| e.generation == self.generation)
        {
            names.remove(&self.name);
        }
    }
}

/// Creates `rtsp` outputs from an [`RtspOutput`] of stream `stream_id`.
#[derive(Debug, Clone)]
pub struct RtspOutputFactory {
    name: String,
    max_clients: Option<usize>,
    registry: RtspRegistry,
    sessions: SessionRegistry,
    stream: StreamId,
    output: OutputId,
    stats: Arc<RtspOutputStats>,
}

impl RtspOutputFactory {
    /// Validates the output configuration; players arrive through `registry` and are
    /// recorded in `sessions`.
    pub fn new(
        stream_id: &str,
        cfg: &RtspOutput,
        registry: RtspRegistry,
        sessions: SessionRegistry,
    ) -> Result<Self, OutputBuildError> {
        // An output bound to a rendition of a stream transcoded inline runs on the part
        // (`tv~sd`, AD-75); its default path is the stream the operator configured, as
        // validation counts it, so no internal id reaches a URL.
        let name = cfg.path_name(gammity_config::inline::owner_id(stream_id));
        if name.is_empty() || name.contains(['/', '?', '&', '=']) {
            return Err(OutputBuildError::Invalid(format!(
                "invalid RTSP path name {name:?}"
            )));
        }
        Ok(Self {
            name: name.to_owned(),
            max_clients: cfg.max_clients.map(|n| n as usize),
            registry,
            sessions,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            stats: Arc::new(RtspOutputStats::default()),
        })
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<RtspOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for RtspOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(RtspTask {
            factory: self.clone(),
        }))
    }
}

/// What the output task keeps of a player.
struct Handle {
    tx: mpsc::Sender<Arc<Frame>>,
    session: Arc<Session>,
}

struct RtspTask {
    factory: RtspOutputFactory,
}

#[async_trait]
impl Output for RtspTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let ready = Arc::new(AtomicBool::new(true));
        let (desc_tx, desc_rx) = watch::channel(None);
        let (_guard, mut incoming) = f.registry.register(
            &f.name,
            f.stream.clone(),
            f.output.clone(),
            Arc::clone(&ready),
            desc_rx,
        );
        tracing::info!(stream = %f.stream, output = %f.output, "RTSP path {:?} registered", f.name);
        ctx.set_status(OutputStatus::Starting);
        let mut reader = MediaReader::new();
        let mut clients: Vec<Handle> = Vec::new();
        let mut frames: Vec<Frame> = Vec::new();
        let mut last: Option<Readiness> = None;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let stopped = loop {
            tokio::select! {
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        reader.push(chunk.data(), &mut frames);
                        self.on_readiness(&ctx, &reader, &ready, &mut last, &mut clients);
                        if reader.take_desc_change() {
                            let desc = reader.desc();
                            desc_tx.send_replace(desc.usable().then(|| Arc::new(desc.clone())));
                        }
                        self.fan_out(&mut frames, &mut clients);
                        settle(&mut reader, &clients);
                    }
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed => break true,
                    OutputEvent::Cancelled => break false,
                },
                Some(request) = incoming.recv() => {
                    self.attach(request, &ctx, &ready, &mut reader, &mut clients);
                }
                _ = tick.tick() => {
                    clients.retain(|c| !c.tx.is_closed());
                    f.stats.connected.set(clients.len() as u64);
                    settle(&mut reader, &clients);
                }
            }
        };
        if stopped {
            for c in &clients {
                c.session.close(REASON_STREAM_STOPPED);
            }
        }
        // Cancelled: the sessions are children of the output's token and end with it.
        Ok(())
    }
}

/// Frames are only made while somebody plays or the description is incomplete.
fn settle(reader: &mut MediaReader, clients: &[Handle]) {
    if clients.is_empty() && reader.desc().complete() {
        reader.idle();
    } else {
        reader.activate();
    }
}

impl RtspTask {
    fn on_readiness(
        &self,
        ctx: &OutputCtx,
        reader: &MediaReader,
        ready: &AtomicBool,
        last: &mut Option<Readiness>,
        clients: &mut Vec<Handle>,
    ) {
        let f = &self.factory;
        let now = reader.readiness();
        if last.as_ref() == Some(now) {
            return;
        }
        match now {
            Readiness::Supported => {
                ready.store(true, Ordering::Relaxed);
                f.stats.unsupported.set(0);
                ctx.set_status(OutputStatus::Running);
            }
            Readiness::Unsupported(reason) => {
                ready.store(false, Ordering::Relaxed);
                f.stats.unsupported.set(1);
                ctx.set_status(OutputStatus::UnsupportedCodec {
                    reason: reason.clone(),
                });
                tracing::info!(stream = %f.stream, output = %f.output, "RTSP play stopped: {reason}");
                for c in clients.drain(..) {
                    c.session.close(REASON_STREAM_STOPPED);
                }
            }
            Readiness::Unknown => {
                ready.store(true, Ordering::Relaxed);
                f.stats.unsupported.set(0);
                ctx.set_status(OutputStatus::Starting);
            }
        }
        *last = Some(now.clone());
    }

    /// Hands the frames to the players. Never waits: a player that cannot take a frame is
    /// closed.
    fn fan_out(&self, frames: &mut Vec<Frame>, clients: &mut Vec<Handle>) {
        let f = &self.factory;
        for frame in frames.drain(..) {
            if clients.is_empty() {
                continue;
            }
            f.stats.frames.inc();
            let frame = Arc::new(frame);
            clients.retain(|c| match c.tx.try_send(Arc::clone(&frame)) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    c.session.lag_events.inc();
                    c.session.close(REASON_SLOW_CONSUMER);
                    f.stats.slow_disconnects.inc();
                    tracing::warn!(stream = %f.stream, output = %f.output, session = %c.session.id(), "RTSP player too slow (queue full), disconnecting");
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
        }
        f.stats.connected.set(clients.len() as u64);
    }

    /// Takes a player the server admitted: opens its session and starts feeding it.
    fn attach(
        &self,
        request: AttachRequest,
        ctx: &OutputCtx,
        ready: &AtomicBool,
        reader: &mut MediaReader,
        clients: &mut Vec<Handle>,
    ) {
        let f = &self.factory;
        let remote = request.remote;
        if !ready.load(Ordering::Relaxed) {
            let _ = request.reply.send(Err(AttachError::Unavailable));
            return;
        }
        let opened = f.sessions.open(
            NewSession {
                stream: f.stream.clone(),
                output: f.output.clone(),
                remote: Some(remote),
                user_agent: request.user_agent,
                protocol: SessionProtocol::Rtsp,
                peer_info: Some(request.peer_info),
                user: request.user,
                query: request.query,
                parent_cancel: ctx.cancel.clone(),
            },
            f.max_clients,
        );
        let guard = match opened {
            Ok(guard) => guard,
            Err(e) => {
                tracing::warn!(stream = %f.stream, output = %f.output, "RTSP player {remote} refused: {e}");
                let _ = request.reply.send(Err(AttachError::Full));
                return;
            }
        };
        let session = Arc::clone(guard.session());
        let (tx, rx) = mpsc::channel(CLIENT_QUEUE);
        if request
            .reply
            .send(Ok(Attached {
                session: Arc::clone(&session),
                guard,
                frames: rx,
                sessions: f.sessions.clone(),
            }))
            .is_err()
        {
            // The connection went away while waiting; dropping the answer closed the session.
            return;
        }
        clients.push(Handle { tx, session });
        reader.activate();
        f.stats.players.inc();
        f.stats.connected.set(clients.len() as u64);
        tracing::info!(stream = %f.stream, output = %f.output, "RTSP player {remote} playing");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_lives_as_long_as_its_newest_guard() {
        let registry = RtspRegistry::new();
        let (_tx, desc) = watch::channel(None);
        let reg = |output: &str| {
            registry.register(
                "tv",
                StreamId::new("s"),
                OutputId::new(output),
                Arc::new(AtomicBool::new(true)),
                desc.clone(),
            )
        };
        let (old, _rx) = reg("a");
        assert_eq!(registry.lookup("tv").unwrap().output.as_str(), "a");
        let (new, _rx2) = reg("b");
        drop(old);
        assert_eq!(registry.lookup("tv").unwrap().output.as_str(), "b");
        assert_eq!(registry.list().len(), 1);
        drop(new);
        assert!(registry.lookup("tv").is_none());
    }
}
