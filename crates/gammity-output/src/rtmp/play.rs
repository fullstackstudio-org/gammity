//! RTMP play (AD-69): the `listener` mode of the `rtmp` output.
//!
//! The output registers its play name in the [`RtmpRegistry`] of the RTMP server and waits
//! for players. The server admits a player (name, access policy with protocol `rtmp`, failed
//! attempt backoff, connection limits) and hands the connection over with its `play` still
//! pending; this output opens a session (`max_clients`), answers the `play` and serves the
//! player from then on.
//!
//! - **One conversion for all players.** The output task owns the [`Converter`] (the same tag
//!   builder as the push output). Every tag goes, as one shared message, to the queue of each
//!   player. While nobody plays, the converter only follows the PAT and PMT.
//! - **Late joiners.** The task remembers the latest `onMetaData` and the latest video and
//!   audio sequence headers. A new player is first sent those, then every tag; its own task
//!   starts sending at the next video keyframe (at the first audio frame for a stream
//!   without video): `onMetaData`, the sequence headers, then the frames, with time stamps
//!   counted from the keyframe (video and audio share the origin, so lip sync is kept).
//! - **Slow players never block the bus.** Players have their own task and queue; the output
//!   task only does `try_send`. A player whose queue is full, whose socket takes nothing for
//!   [`SLOW_STALL`] or whose unsent bytes pass [`MAX_PENDING`] is closed with the reason
//!   `slow_consumer`.
//! - **Unsupported codecs.** A stream with codecs RTMP cannot carry gives the output status
//!   `unsupported_codec`, closes the players and makes the server refuse new ones until the
//!   stream fits again.
//! - **SCTE-35.** With `ad_markers: "cue_point"` the converter turns cues into `Tag::Cue`;
//!   every started player gets them as `onCuePoint` data messages.
//!
//! The players are unauthenticated until the server admitted them, and stay under the small
//! message limits of `gammity-rtmp` afterwards: they only send acknowledgements, pings and
//! commands. A second `play` or a `publish` on a player's connection is refused.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_core::access::supervise;
use gammity_core::rtmp_play::{PlayClient, PlayRegistration, RtmpIo, RtmpPlayRegistry};
use gammity_core::session::{
    REASON_CLIENT_CLOSED, REASON_SHUTDOWN, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED,
    SessionProtocol, sanitize_query,
};
use gammity_core::{
    NewSession, Output, OutputCtx, OutputError, OutputEvent, OutputId, OutputStatus, Session,
    SessionGuard, SessionRegistry, StreamId,
};
use gammity_rtmp::session::{CODE_PLAY_FAILED, CODE_PUBLISH_UNAUTHORIZED};
use gammity_rtmp::{DataMessage, ServerSession, SessionEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use super::convert::{Converter, Readiness, Tag};
use super::{MAX_PENDING, READ_BUF, RtmpOutputStats, SLOW_STALL, TICK, count, enqueue};

/// The `onStatus` text of a player that asked for `tracks` or `alang`.
const TRACKS_UNSUPPORTED: &str =
    "a tracks or alang selection is not supported on RTMP play (use HTTP-TS or HLS)";
/// The `onStatus` text of a player with a malformed `tracks` or `alang`.
const TRACKS_INVALID: &str = "invalid tracks or alang value";

/// Messages that may wait in the queue of one player.
const CLIENT_QUEUE: usize = 512;
/// Longest a refused player gets to read the refusal.
const REFUSAL_WRITE: Duration = Duration::from_secs(1);

/// What a tag is, for the start of a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Meta,
    VideoHeader,
    VideoKey,
    VideoInter,
    AudioHeader,
    AudioRaw,
    Cue,
    Other,
}

/// One tag, shared by all players.
#[derive(Debug)]
struct Msg {
    kind: Kind,
    tag: Tag,
}

impl Msg {
    fn new(tag: Tag) -> Self {
        Self {
            kind: classify(&tag),
            tag,
        }
    }

    fn ts(&self) -> u32 {
        match &self.tag {
            Tag::Video { ts, .. } | Tag::Audio { ts, .. } | Tag::Cue { ts, .. } => *ts,
            Tag::Metadata(_) => 0,
        }
    }
}

fn classify(tag: &Tag) -> Kind {
    match tag {
        Tag::Metadata(_) => Kind::Meta,
        Tag::Cue { .. } => Kind::Cue,
        Tag::Video { body, .. } => {
            let Some(&b0) = body.first() else {
                return Kind::Other;
            };
            let (key, packet) = if b0 & 0x80 != 0 {
                // Enhanced RTMP: IsExHeader, frame type (3 bits), packet type (4 bits).
                let packet = match b0 & 0x0f {
                    0 => 0,
                    1 | 3 => 1,
                    _ => return Kind::Other,
                };
                ((b0 >> 4) & 0x7 == 1, packet)
            } else {
                // Classic: frame type (4 bits), codec id (4 bits), then the AVC packet type.
                match body.get(1) {
                    Some(0) => (false, 0),
                    Some(1) => (b0 >> 4 == 1, 1),
                    _ => return Kind::Other,
                }
            };
            match (packet, key) {
                (0, _) => Kind::VideoHeader,
                (_, true) => Kind::VideoKey,
                _ => Kind::VideoInter,
            }
        }
        Tag::Audio { body, .. } => match (body.first().map(|b| b >> 4), body.get(1)) {
            (Some(10), Some(0)) => Kind::AudioHeader,
            (Some(10), Some(1)) => Kind::AudioRaw,
            _ => Kind::Other,
        },
    }
}

/// The latest metadata and sequence headers, sent first to a player that joins.
#[derive(Debug, Default)]
struct Cache {
    meta: Option<Arc<Msg>>,
    video: Option<Arc<Msg>>,
    audio: Option<Arc<Msg>>,
}

impl Cache {
    fn note(&mut self, msg: &Arc<Msg>) {
        match msg.kind {
            Kind::Meta => self.meta = Some(Arc::clone(msg)),
            Kind::VideoHeader => self.video = Some(Arc::clone(msg)),
            Kind::AudioHeader => self.audio = Some(Arc::clone(msg)),
            _ => {}
        }
    }

    fn snapshot(&self) -> impl Iterator<Item = &Arc<Msg>> {
        [&self.meta, &self.video, &self.audio].into_iter().flatten()
    }
}

/// What the output task keeps of a player.
struct Handle {
    tx: mpsc::Sender<Arc<Msg>>,
    session: Arc<Session>,
}

/// The listener output.
pub(super) struct PlayTask {
    pub(super) name: String,
    pub(super) max_clients: Option<usize>,
    pub(super) cues: bool,
    pub(super) registry: RtmpPlayRegistry,
    pub(super) sessions: SessionRegistry,
    pub(super) stream: StreamId,
    pub(super) output: OutputId,
    pub(super) stats: Arc<RtmpOutputStats>,
}

#[async_trait]
impl Output for PlayTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let ready = Arc::new(AtomicBool::new(true));
        let (_guard, mut incoming) = self.registry.register(
            &self.name,
            PlayRegistration {
                stream: self.stream.clone(),
                output: self.output.as_str().to_owned(),
                ready: Arc::clone(&ready),
            },
        );
        tracing::info!(stream = %self.stream, output = %self.output, "RTMP play name {:?} registered", self.name);
        ctx.set_status(OutputStatus::Starting);
        let mut conv = Converter::new().with_cues(self.cues);
        conv.idle();
        let mut cache = Cache::default();
        let mut clients: Vec<Handle> = Vec::new();
        let mut tags: Vec<Tag> = Vec::new();
        let mut counted = (0, 0, 0);
        let mut last: Option<Readiness> = None;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let stopped = loop {
            tokio::select! {
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        conv.push(chunk.data(), &mut tags);
                        self.on_readiness(&ctx, &conv, &ready, &mut last, &mut clients);
                        self.fan_out(&mut tags, &mut clients, &mut cache);
                        counted = count(&self.stats, &conv, counted);
                        self.settle(&mut conv, &clients, &mut cache);
                    }
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed => break true,
                    OutputEvent::Cancelled => break false,
                },
                Some(client) = incoming.recv() => {
                    self.attach(client, &ctx, &ready, &mut conv, &mut cache, &mut clients);
                }
                _ = tick.tick() => {
                    clients.retain(|c| !c.tx.is_closed());
                    self.settle(&mut conv, &clients, &mut cache);
                }
            }
        };
        if stopped {
            // The stream ended: the players are told and go.
            for c in &clients {
                c.session.close(REASON_STREAM_STOPPED);
            }
        }
        // Cancelled: the sessions are children of the output's token and end with it.
        Ok(())
    }
}

impl PlayTask {
    /// Follows what the converter says about the codecs: the status, whether the server may
    /// admit players, and the players when the stream cannot be sent.
    fn on_readiness(
        &self,
        ctx: &OutputCtx,
        conv: &Converter,
        ready: &AtomicBool,
        last: &mut Option<Readiness>,
        clients: &mut Vec<Handle>,
    ) {
        let now = conv.readiness();
        if last.as_ref() == Some(now) {
            return;
        }
        match now {
            Readiness::Supported => {
                ready.store(true, Ordering::Relaxed);
                self.stats.unsupported.set(0);
                ctx.set_status(OutputStatus::Running);
            }
            Readiness::Unsupported(reason) => {
                ready.store(false, Ordering::Relaxed);
                self.stats.unsupported.set(1);
                ctx.set_status(OutputStatus::UnsupportedCodec {
                    reason: reason.clone(),
                });
                tracing::info!(stream = %self.stream, output = %self.output, "RTMP play stopped: {reason}");
                for c in clients.drain(..) {
                    c.session.close(REASON_STREAM_STOPPED);
                }
            }
            Readiness::Unknown => {
                ready.store(true, Ordering::Relaxed);
                self.stats.unsupported.set(0);
                ctx.set_status(OutputStatus::Starting);
            }
        }
        *last = Some(now.clone());
    }

    /// Hands the tags to the players. Never waits: a player that cannot take a tag is closed.
    fn fan_out(&self, tags: &mut Vec<Tag>, clients: &mut Vec<Handle>, cache: &mut Cache) {
        for tag in tags.drain(..) {
            let msg = Arc::new(Msg::new(tag));
            if msg.kind == Kind::Cue {
                self.stats.cue_points.inc();
            }
            cache.note(&msg);
            clients.retain(|c| match c.tx.try_send(Arc::clone(&msg)) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    c.session.lag_events.inc();
                    c.session.close(REASON_SLOW_CONSUMER);
                    self.stats.slow_disconnects.inc();
                    tracing::warn!(stream = %self.stream, output = %self.output, session = %c.session.id(), "RTMP player too slow (queue full), disconnecting");
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
        }
        self.stats.connected.set(clients.len() as u64);
    }

    /// Without players the converter only follows the PMT.
    fn settle(&self, conv: &mut Converter, clients: &[Handle], cache: &mut Cache) {
        self.stats.connected.set(clients.len() as u64);
        if clients.is_empty() {
            conv.idle();
            *cache = Cache::default();
        }
    }

    /// Takes a player the server admitted: opens its session, answers its `play` and starts
    /// its task.
    fn attach(
        &self,
        client: PlayClient,
        ctx: &OutputCtx,
        ready: &AtomicBool,
        conv: &mut Converter,
        cache: &mut Cache,
        clients: &mut Vec<Handle>,
    ) {
        let remote = client.remote;
        if !ready.load(Ordering::Relaxed) {
            tracing::debug!(stream = %self.stream, output = %self.output, "RTMP player {remote} refused: the stream cannot be sent");
            refuse(client, "stream not found");
            return;
        }
        // RTMP carries one video and one audio track from a conversion that every player
        // shares, so a track selection cannot be honoured: say so instead of sending all tracks.
        let value = |key: &str| {
            client
                .access
                .query
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        match crate::tracks::parse(value("tracks"), value("alang")) {
            Ok(selection) if selection.is_empty() => {}
            Ok(_) => {
                tracing::debug!(stream = %self.stream, output = %self.output, "RTMP player {remote} refused: tracks selection");
                refuse(client, TRACKS_UNSUPPORTED);
                return;
            }
            Err(_) => {
                refuse(client, TRACKS_INVALID);
                return;
            }
        }
        let raw_query = client
            .access
            .query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let opened = self.sessions.open(
            NewSession {
                stream: self.stream.clone(),
                output: self.output.clone(),
                remote: Some(remote),
                user_agent: None,
                protocol: SessionProtocol::Rtmp,
                peer_info: Some(if client.tls { "rtmps" } else { "rtmp" }.to_owned()),
                user: client.decision.user.clone(),
                query: sanitize_query(&raw_query),
                parent_cancel: ctx.cancel.clone(),
            },
            self.max_clients,
        );
        let guard = match opened {
            Ok(guard) => guard,
            Err(e) => {
                tracing::warn!(stream = %self.stream, output = %self.output, "RTMP player {remote} refused: {e}");
                refuse(client, "stream not available");
                return;
            }
        };
        let session = Arc::clone(guard.session());
        supervise(
            self.sessions.access(),
            &client.access,
            &client.decision,
            &session,
        );
        if clients.is_empty() {
            // The first player: start the conversion over, so it begins with the metadata,
            // the sequence headers and a keyframe, on a timeline that starts at zero.
            conv.restart();
            *cache = Cache::default();
        }
        let (tx, rx) = mpsc::channel(CLIENT_QUEUE);
        for msg in cache.snapshot() {
            let _ = tx.try_send(Arc::clone(msg));
        }
        clients.push(Handle {
            tx,
            session: Arc::clone(&session),
        });
        self.stats.players.inc();
        self.stats.connected.set(clients.len() as u64);
        tracing::info!(stream = %self.stream, output = %self.output, session = %session.id(), "RTMP player {remote} connected");
        tokio::spawn(serve(client, rx, session, guard, Arc::clone(&self.stats)));
    }
}

/// Answers a player that cannot be served: an `onStatus` error, then the connection ends.
fn refuse(client: PlayClient, description: &'static str) {
    tokio::spawn(async move {
        let PlayClient {
            mut io,
            mut session,
            stream_id,
            ..
        } = client;
        let _ = session.reject_play(
            stream_id,
            gammity_rtmp::session::CODE_PLAY_NOT_FOUND,
            description,
        );
        let out = session.take_output();
        let _ = tokio::time::timeout(REFUSAL_WRITE, async {
            let _ = io.write_all(&out).await;
            let _ = io.shutdown().await;
        })
        .await;
    });
}

/// The state of one player: where it is in the stream and what it was last told.
struct Player {
    stream_id: u32,
    started: bool,
    /// The time stamp (of the converter's timeline) the player counts from.
    base: u32,
    meta: Option<Arc<Msg>>,
    video: Option<Arc<Msg>>,
    audio: Option<Arc<Msg>>,
}

impl Player {
    fn rebase(&self, ts: u32) -> u32 {
        ts.saturating_sub(self.base)
    }

    /// Takes one tag; what the player is to receive is written to `session`.
    fn on_msg(
        &mut self,
        msg: &Arc<Msg>,
        session: &mut ServerSession,
        sess: &Session,
    ) -> Result<(), gammity_rtmp::RtmpError> {
        match msg.kind {
            Kind::Meta => self.meta = Some(Arc::clone(msg)),
            Kind::VideoHeader => {
                self.video = Some(Arc::clone(msg));
                if self.started {
                    self.send(msg, session, sess)?;
                }
            }
            Kind::AudioHeader => {
                self.audio = Some(Arc::clone(msg));
                if self.started {
                    self.send(msg, session, sess)?;
                }
            }
            Kind::VideoKey => {
                if !self.started && self.video.is_some() {
                    self.start(msg.ts(), session, sess)?;
                }
                if self.started {
                    self.send(msg, session, sess)?;
                }
            }
            Kind::AudioRaw => {
                // A stream without video starts at its first audio frame.
                if !self.started && self.video.is_none() && self.audio.is_some() {
                    self.start(msg.ts(), session, sess)?;
                }
                if self.started {
                    self.send(msg, session, sess)?;
                }
            }
            Kind::VideoInter | Kind::Cue => {
                if self.started {
                    self.send(msg, session, sess)?;
                }
            }
            Kind::Other => {}
        }
        Ok(())
    }

    /// The first keyframe (or audio frame) came: tell the player what it needs to decode.
    fn start(
        &mut self,
        ts: u32,
        session: &mut ServerSession,
        sess: &Session,
    ) -> Result<(), gammity_rtmp::RtmpError> {
        self.base = ts;
        self.started = true;
        if let Some(Tag::Metadata(value)) = self.meta.as_ref().map(|m| &m.tag) {
            session.send_play_data(self.stream_id, &DataMessage::OnMetaData(value.clone()))?;
        }
        for header in [self.video.clone(), self.audio.clone()]
            .into_iter()
            .flatten()
        {
            // The headers carry the time stamp of the start, so they are at zero.
            let at_start = match &header.tag {
                Tag::Video { body, .. } => session.send_play_video(self.stream_id, 0, body),
                Tag::Audio { body, .. } => session.send_play_audio(self.stream_id, 0, body),
                _ => Ok(()),
            };
            at_start?;
            sess.chunks_sent.inc();
        }
        Ok(())
    }

    fn send(
        &self,
        msg: &Msg,
        session: &mut ServerSession,
        sess: &Session,
    ) -> Result<(), gammity_rtmp::RtmpError> {
        match &msg.tag {
            Tag::Video { ts, body } => {
                session.send_play_video(self.stream_id, self.rebase(*ts), body)?;
            }
            Tag::Audio { ts, body } => {
                session.send_play_audio(self.stream_id, self.rebase(*ts), body)?;
            }
            Tag::Cue { cue, .. } => {
                session.send_play_data(self.stream_id, &cue.data(self.base))?;
            }
            Tag::Metadata(_) => return Ok(()),
        }
        sess.chunks_sent.inc();
        Ok(())
    }
}

/// How a player's connection ended.
enum Ended {
    /// The session was closed (the output stopped, an administrator, a re-check, the
    /// maximum duration, a slow consumer); the reason is in the session.
    Closed,
    /// The queue was closed: the output ended.
    Output,
    /// The player went away or broke the protocol.
    Gone(&'static str),
}

/// Serves one player until it ends.
async fn serve(
    client: PlayClient,
    mut rx: mpsc::Receiver<Arc<Msg>>,
    sess: Arc<Session>,
    guard: SessionGuard,
    stats: Arc<RtmpOutputStats>,
) {
    let PlayClient {
        io,
        mut session,
        stream_id,
        permit,
        server_cancel,
        ..
    } = client;
    // The connection limits are held until the player is gone.
    let _permit = permit;
    if session.accept_play(stream_id).is_err() {
        sess.close(REASON_CLIENT_CLOSED);
        drop(guard);
        return;
    }
    let (mut rd, mut wr) = tokio::io::split::<Box<dyn RtmpIo>>(io);
    let mut rbuf = vec![0u8; READ_BUF];
    let mut last_progress = Instant::now();
    let mut pending: Vec<u8> = Vec::new();
    enqueue(&mut pending, &session.take_output(), &mut last_progress);
    let mut player = Player {
        stream_id,
        started: false,
        base: 0,
        meta: None,
        video: None,
        audio: None,
    };
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let cancel = sess.cancel_token().clone();
    let ended = 'conn: loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break Ended::Closed,
            () = server_cancel.cancelled() => {
                // The RTMP server restarts (a changed `rtmp` section) or stops.
                sess.close(REASON_SHUTDOWN);
                break Ended::Closed;
            }
            r = rd.read(&mut rbuf) => match r {
                Ok(0) => break Ended::Gone("closed by the player"),
                Ok(n) => {
                    if session.push(&rbuf[..n]).is_err() {
                        break Ended::Gone("protocol error");
                    }
                    while let Some(event) = session.poll_event() {
                        match event {
                            // One play per connection, and a player does not publish.
                            SessionEvent::PlayRequest { stream_id, .. } => {
                                let _ = session.reject_play(stream_id, CODE_PLAY_FAILED, "already playing");
                            }
                            SessionEvent::PublishRequest { stream_id, .. } => {
                                let _ = session.reject_publish(stream_id, CODE_PUBLISH_UNAUTHORIZED, "this connection is playing");
                            }
                            SessionEvent::StreamEnded { .. } => break 'conn Ended::Gone("the player stopped"),
                            _ => {}
                        }
                    }
                    enqueue(&mut pending, &session.take_output(), &mut last_progress);
                }
                Err(_) => break Ended::Gone("read failed"),
            },
            w = wr.write(&pending), if !pending.is_empty() => match w {
                Ok(0) | Err(_) => break Ended::Gone("write failed"),
                Ok(n) => {
                    pending.drain(..n);
                    sess.bytes_sent.add(n as u64);
                    last_progress = Instant::now();
                }
            },
            msg = rx.recv() => match msg {
                Some(msg) => {
                    if player.on_msg(&msg, &mut session, &sess).is_err() {
                        break Ended::Gone("protocol error");
                    }
                    enqueue(&mut pending, &session.take_output(), &mut last_progress);
                    if pending.len() > MAX_PENDING {
                        sess.lag_events.inc();
                        stats.slow_disconnects.inc();
                        sess.close(REASON_SLOW_CONSUMER);
                        break Ended::Closed;
                    }
                }
                None => break Ended::Output,
            },
            _ = tick.tick() => {
                if !pending.is_empty() && last_progress.elapsed() >= SLOW_STALL {
                    sess.lag_events.inc();
                    stats.slow_disconnects.inc();
                    sess.close(REASON_SLOW_CONSUMER);
                    break Ended::Closed;
                }
            }
        }
    };
    match ended {
        Ended::Gone(why) => {
            sess.close(REASON_CLIENT_CLOSED);
            tracing::debug!(session = %sess.id(), "RTMP player ended: {why}");
        }
        Ended::Output => sess.close(REASON_STREAM_STOPPED),
        Ended::Closed => {}
    }
    // A polite end gets a moment to go out; a broken connection does not.
    if !matches!(ended, Ended::Gone(_)) {
        if player.started {
            let _ = session.end_play(stream_id);
        }
        pending.extend_from_slice(&session.take_output());
        let _ = tokio::time::timeout(Duration::from_millis(300), wr.write_all(&pending)).await;
    }
    let _ = tokio::time::timeout(Duration::from_millis(200), wr.shutdown()).await;
    drop(guard);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_rtmp::{VideoCodec, VideoFrameType, VideoPacket};

    fn video(packet: &VideoPacket, enhanced: bool) -> Tag {
        Tag::Video {
            ts: 0,
            body: packet.to_vec(enhanced).unwrap(),
        }
    }

    #[test]
    fn tags_are_classified_by_their_headers() {
        let header = |codec| VideoPacket::SequenceStart {
            codec,
            config: bytes::Bytes::from_static(&[1, 2, 3]),
        };
        let frame = |codec, frame_type| VideoPacket::CodedFrames {
            codec,
            frame_type,
            composition_time_ms: 0,
            data: bytes::Bytes::from_static(&[0, 0, 0, 1, 9]),
        };
        for (enhanced, codec) in [(false, VideoCodec::Avc), (true, VideoCodec::Hevc)] {
            assert_eq!(
                classify(&video(&header(codec), enhanced)),
                Kind::VideoHeader
            );
            assert_eq!(
                classify(&video(&frame(codec, VideoFrameType::Key), enhanced)),
                Kind::VideoKey
            );
            assert_eq!(
                classify(&video(&frame(codec, VideoFrameType::Inter), enhanced)),
                Kind::VideoInter
            );
        }
        let audio = |body: &[u8]| Tag::Audio {
            ts: 0,
            body: body.to_vec(),
        };
        assert_eq!(classify(&audio(&[0xaf, 0, 0x12, 0x10])), Kind::AudioHeader);
        assert_eq!(classify(&audio(&[0xaf, 1, 9, 9])), Kind::AudioRaw);
        assert_eq!(classify(&audio(&[0x2f, 1, 9, 9])), Kind::Other);
        assert_eq!(classify(&audio(&[])), Kind::Other);
        assert_eq!(
            classify(&Tag::Video {
                ts: 0,
                body: vec![]
            }),
            Kind::Other
        );
    }
}
