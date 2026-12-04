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
//! - **Notice stream.** A player admitted with a per-viewer limit of `on_limit: "notice"` can
//!   be switched to the notice stream when the limit picks its session: its own task leaves
//!   the shared conversion and converts the notice stream ([`crate::notice::switch`]) with a
//!   [`Converter`] of its own. It starts at the notice's first keyframe (first audio frame
//!   without video) with its `onMetaData` and sequence headers (new sequence headers are how
//!   RTMP changes codec parameters mid-connection), and its time stamps continue right after
//!   the last one sent ([`NOTICE_GAP_MS`] later), so the player never sees time go back. When
//!   the notice ends (`notice_s`) the play ends as usual. A notice stream whose codecs RTMP
//!   cannot carry is not switched to: the session ends with `replaced_by_newer_session` as
//!   with `kill_oldest`, and the log says why.
//!
//! The players are unauthenticated until the server admitted them, and stay under the small
//! message limits of `gammity-rtmp` afterwards: they only send acknowledgements, pings and
//! commands. A second `play` or a `publish` on a player's connection is refused.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_core::access::{NoticeTarget, OnLimit, REASON_REPLACED, supervise};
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
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::notice::{self, NoticeTs};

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
/// How far after the last time stamp sent a notice stream starts (about one video frame), so
/// its first frames never share a time stamp with the frames before the switch.
pub(crate) const NOTICE_GAP_MS: u32 = 40;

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
        // A session the per-viewer limit may switch to a notice stream says so before the
        // limit is enforced (in `supervise`).
        let notice_capable = client
            .decision
            .grant
            .as_ref()
            .and_then(|g| g.limit.as_ref())
            .is_some_and(|l| l.on_limit == OnLimit::Notice && l.notice.is_some());
        let notice = notice_capable.then(|| NoticeCtl {
            requests: session.notice_requests(),
            sessions: self.sessions.clone(),
        });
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
        tokio::spawn(serve(
            client,
            rx,
            session,
            guard,
            notice,
            Arc::clone(&self.stats),
        ));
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
    /// What the player's time stamps start at (0, or after the last one sent before a switch
    /// to a notice stream).
    offset: u32,
    /// The latest time stamp sent.
    last: u32,
    meta: Option<Arc<Msg>>,
    video: Option<Arc<Msg>>,
    audio: Option<Arc<Msg>>,
}

impl Player {
    fn new(stream_id: u32) -> Self {
        Self {
            stream_id,
            started: false,
            base: 0,
            offset: 0,
            last: 0,
            meta: None,
            video: None,
            audio: None,
        }
    }

    /// The player goes on with another conversion (a notice stream): it starts again at that
    /// conversion's next keyframe, with its metadata and sequence headers, and its time stamps
    /// continue after the last one sent.
    fn continue_with_new_source(&mut self) {
        let offset = if self.started {
            self.last.saturating_add(NOTICE_GAP_MS)
        } else {
            self.offset
        };
        *self = Self {
            offset,
            last: offset,
            ..Self::new(self.stream_id)
        };
    }

    fn rebase(&self, ts: u32) -> u32 {
        ts.saturating_sub(self.base).saturating_add(self.offset)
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
        let at = self.offset;
        for header in [self.video.clone(), self.audio.clone()]
            .into_iter()
            .flatten()
        {
            // The headers carry the time stamp of the start (zero, or where a notice stream
            // takes over).
            let at_start = match &header.tag {
                Tag::Video { body, .. } => session.send_play_video(self.stream_id, at, body),
                Tag::Audio { body, .. } => session.send_play_audio(self.stream_id, at, body),
                _ => Ok(()),
            };
            at_start?;
            sess.chunks_sent.inc();
        }
        Ok(())
    }

    fn send(
        &mut self,
        msg: &Msg,
        session: &mut ServerSession,
        sess: &Session,
    ) -> Result<(), gammity_rtmp::RtmpError> {
        match &msg.tag {
            Tag::Video { ts, body } => {
                let ts = self.rebase(*ts);
                self.last = self.last.max(ts);
                session.send_play_video(self.stream_id, ts, body)?;
            }
            Tag::Audio { ts, body } => {
                let ts = self.rebase(*ts);
                self.last = self.last.max(ts);
                session.send_play_audio(self.stream_id, ts, body)?;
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

/// What a player's task needs to switch to a notice stream (`on_limit: "notice"`).
struct NoticeCtl {
    /// Where the per-viewer limit names the notice stream.
    requests: watch::Receiver<Option<NoticeTarget>>,
    sessions: SessionRegistry,
}

/// Waits until the per-viewer limit picks the session for its notice stream; never returns
/// without a control.
async fn notice_wanted(ctl: &mut Option<NoticeCtl>) -> NoticeTarget {
    let Some(c) = ctl.as_mut() else {
        return std::future::pending().await;
    };
    loop {
        if let Some(target) = c.requests.borrow_and_update().clone() {
            return target;
        }
        if c.requests.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// Where a player's tags come from.
enum Feed {
    /// The output's shared conversion.
    Shared(mpsc::Receiver<Arc<Msg>>),
    /// After a switch: the notice stream, converted for this player alone.
    Notice(Box<NoticeFeed>),
}

/// The notice stream of one switched player.
struct NoticeFeed {
    ts: NoticeTs,
    conv: Converter,
    tags: Vec<Tag>,
}

/// One step of a [`Feed`].
enum Step {
    /// The tags to send (from the shared conversion: one).
    Tags(Vec<Arc<Msg>>),
    /// The notice stream has codecs RTMP cannot carry.
    Unsupported(String),
    /// The feed ended.
    End,
}

impl Feed {
    /// The next tags. Cancel safe.
    async fn next(&mut self) -> Step {
        match self {
            Self::Shared(rx) => match rx.recv().await {
                Some(msg) => Step::Tags(vec![msg]),
                None => Step::End,
            },
            Self::Notice(n) => {
                let Some(chunk) = n.ts.recv().await else {
                    return Step::End;
                };
                n.conv.push(&chunk, &mut n.tags);
                if let Readiness::Unsupported(reason) = n.conv.readiness() {
                    return Step::Unsupported(reason.clone());
                }
                Step::Tags(n.tags.drain(..).map(|t| Arc::new(Msg::new(t))).collect())
            }
        }
    }
}

/// Why a notice stream cannot be played over RTMP, judged by its PAT and PMT; `None` when it
/// can or is not known yet.
fn notice_unsupported(sessions: &SessionRegistry, target: &NoticeTarget) -> Option<String> {
    let publisher = sessions.publisher(&target.stream)?;
    let mut conv = Converter::new();
    let mut tags = Vec::new();
    for chunk in publisher.psi.chunks() {
        conv.push(chunk.data(), &mut tags);
    }
    match conv.readiness() {
        Readiness::Unsupported(reason) => Some(reason.clone()),
        _ => None,
    }
}

/// Serves one player until it ends.
#[allow(clippy::too_many_lines)]
async fn serve(
    client: PlayClient,
    rx: mpsc::Receiver<Arc<Msg>>,
    first: Arc<Session>,
    guard: SessionGuard,
    mut notice: Option<NoticeCtl>,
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
    // The session served now: the first one, or the notice session after a switch.
    let mut sess = first;
    let mut guard = Some(guard);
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
    let mut player = Player::new(stream_id);
    let mut feed = Feed::Shared(rx);
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut cancel = sess.cancel_token().clone();
    let ended = 'conn: loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break Ended::Closed,
            () = server_cancel.cancelled() => {
                // The RTMP server restarts (a changed `rtmp` section) or stops.
                sess.close(REASON_SHUTDOWN);
                break Ended::Closed;
            }
            target = notice_wanted(&mut notice) => {
                let Some(ctl) = notice.take() else { continue };
                if let Some(reason) = notice_unsupported(&ctl.sessions, &target) {
                    tracing::warn!(session = %sess.id(), notice = %target.stream, "RTMP player not switched to the notice stream: {reason}; the session ends");
                    sess.close(REASON_REPLACED);
                    break Ended::Closed;
                }
                let Some(ts) = notice::switch(&ctl.sessions, &sess, &target) else {
                    // The old session ended (`replaced_by_newer_session`).
                    break Ended::Closed;
                };
                tracing::info!(session = %sess.id(), notice_session = %ts.session().id(), "RTMP player switched to the notice stream {}", target.stream);
                sess = Arc::clone(ts.session());
                cancel = sess.cancel_token().clone();
                // The old session leaves the registry; the output drops its queue.
                drop(guard.take());
                player.continue_with_new_source();
                feed = Feed::Notice(Box::new(NoticeFeed {
                    ts,
                    conv: Converter::new(),
                    tags: Vec::new(),
                }));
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
                    // A notice session counts the transport stream it reads instead.
                    if matches!(feed, Feed::Shared(_)) {
                        sess.bytes_sent.add(n as u64);
                    }
                    last_progress = Instant::now();
                }
            },
            step = feed.next() => match step {
                Step::Tags(msgs) => {
                    for msg in &msgs {
                        if player.on_msg(msg, &mut session, &sess).is_err() {
                            break 'conn Ended::Gone("protocol error");
                        }
                    }
                    enqueue(&mut pending, &session.take_output(), &mut last_progress);
                    if pending.len() > MAX_PENDING {
                        sess.lag_events.inc();
                        stats.slow_disconnects.inc();
                        sess.close(REASON_SLOW_CONSUMER);
                        break Ended::Closed;
                    }
                }
                Step::Unsupported(reason) => {
                    tracing::warn!(session = %sess.id(), "RTMP player: the notice stream cannot be sent ({reason}); the session ends");
                    sess.close(REASON_STREAM_STOPPED);
                    break Ended::Closed;
                }
                Step::End => break Ended::Output,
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
        // The output ended, or the notice did (its session tells why).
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

    #[test]
    fn a_notice_continues_the_time_stamps_after_the_last_one_sent() {
        let mut p = Player::new(1);
        // Before any switch: counted from the start keyframe.
        p.started = true;
        p.base = 5_000;
        assert_eq!(p.rebase(5_000), 0);
        assert_eq!(p.rebase(6_200), 1_200);
        p.last = 1_240;
        p.continue_with_new_source();
        assert!(!p.started && p.meta.is_none() && p.video.is_none() && p.audio.is_none());
        // The notice's conversion starts its own timeline; its keyframe at 300 becomes the
        // base and is sent right after the last time stamp.
        p.started = true;
        p.base = 300;
        assert_eq!(p.rebase(300), 1_240 + NOTICE_GAP_MS);
        assert_eq!(p.rebase(340), 1_280 + NOTICE_GAP_MS);
        // A frame from before the keyframe (audio) never goes back past the start.
        assert_eq!(p.rebase(100), 1_240 + NOTICE_GAP_MS);
        // A switch before the player started keeps its origin.
        let mut q = Player::new(1);
        q.continue_with_new_source();
        assert_eq!(q.offset, 0);
    }
}
