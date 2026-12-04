//! WebRTC playback over WHEP (AD-66): the `webrtc` output, the registry of their WHEP
//! endpoints and the shared UDP port of the WebRTC server ([`WebRtcServer`]).
//!
//! - **Signalling** is HTTP and lives in the play router: `POST {path}/whep` with an SDP
//!   offer, `201 Created` with the answer and a session URL `{path}/whep/{token}`, `DELETE`
//!   of that URL to end. The router asks the access gate (protocol `webrtc`) first, then
//!   calls [`WebRtcRegistry::offer`].
//! - **Registry.** A `webrtc` output registers its base path in the [`WebRtcRegistry`] while
//!   it runs; the running [`WebRtcServer`] installs itself there too. The lock is only taken
//!   on registration, lookup and when a viewer arrives; never on the media path.
//! - **One demux per output.** The output task owns the [`MediaReader`] that turns the
//!   transport stream into access units and fans every frame, as one shared message, out to
//!   its viewers: the video (H.264, H.265 or AV1) and the first Opus audio track. It keeps the frames since
//!   the last IDR picture (the GOP cache) so a new viewer can start at a keyframe at once.
//!   While nobody watches and the description is complete, only the PAT and PMT are followed.
//! - **Per viewer** ([`session`]): one task with its own str0m `Rtc` (ICE-lite, DTLS-SRTP,
//!   RTP packetisation per RFC 6184 (H.264), RFC 7798 (H.265), the AV1 RTP specification and
//!   RFC 7587 (Opus), NACK retransmission, RTCP), fed by the frames of the output and by the
//!   datagrams the shared port (and the ICE-TCP port) routes to it ([`server`]).
//! - **Slow viewers never block the bus.** The output task only does `try_send`; a viewer
//!   whose queue is full is closed with the reason `slow_consumer`.
//! - **Codecs.** gammity does not transcode for WebRTC. The video goes out in its own codec:
//!   H.264, or H.265 and AV1 to a browser whose offer accepts them (an offer with video that
//!   does not is refused with [`WhepError::CodecNotOffered`]). Other video gives the output
//!   status `unsupported_codec` (point the output at an H.264 rendition); a stream without an
//!   Opus track plays without sound and the output says so in its notes.
//! - **ICE servers** ([`ice`]): the STUN and TURN servers of `webrtc.ice_servers`, with
//!   short-lived TURN credentials, for the `Link` headers of the WHEP answer.

mod crypto;
pub mod ice;
mod sdp;
mod server;
mod session;
mod stun;

#[cfg(any(test, feature = "test-util"))]
pub mod client;

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::model::WebRtcOutput;
use gammity_core::session::{REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED, SessionProtocol};
use gammity_core::stats::Counter;
use gammity_core::{
    NewSession, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId, OutputStatus,
    Session, SessionGuard, SessionRegistry, StreamId,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::MissedTickBehavior;

use crate::OutputBuildError;
use crate::rtsp::media::{AudioCodec, Carrier, Frame, MediaReader, Readiness, VideoCodec};

pub use ice::{IceLink, IceServerConfig};
pub use sdp::{MAX_OFFER, OfferError};
pub use server::{WebRtcServer, WebRtcServerConfig};

/// The last path segment of the WHEP endpoint of an output (`{path}/whep`).
pub const WHEP_SEGMENT: &str = "whep";
/// Prefix of the short WHEP address of a stream (`/whep/{stream}`).
pub const WHEP_ALIAS_PREFIX: &str = "/whep/";
/// Default base path of a `webrtc` output.
const DEFAULT_PATH: &str = "/webrtc/{id}";
/// Frames that may wait in the queue of one viewer.
const VIEWER_QUEUE: usize = 1024;
/// Viewers that may wait for their output at the same time.
const ATTACH_QUEUE: usize = 32;
/// How often the output task looks after its viewers.
const TICK: Duration = Duration::from_secs(1);
/// Most frames kept in the GOP cache.
const MAX_GOP_FRAMES: usize = 2000;
/// Most bytes kept in the GOP cache.
const MAX_GOP_BYTES: usize = 24 << 20;
/// The note of an output whose stream has audio, but none in Opus.
pub const NOTE_AUDIO_UNAVAILABLE: &str = "audio_unavailable";
/// The note of an output whose stream has B-frames.
pub const NOTE_B_FRAMES: &str = "b_frames";

/// Counters of a `webrtc` output; they survive restarts of the output.
#[derive(Debug, Default)]
pub struct WebRtcOutputStats {
    /// Viewers whose offer was answered.
    pub viewers: Counter,
    /// Viewers attached right now (gauge).
    pub connected: Counter,
    /// Frames handed to the viewers (once per frame, whatever the number of viewers).
    pub frames: Counter,
    /// Viewers closed because they did not take the data.
    pub slow_disconnects: Counter,
    /// Keyframe requests (PLI, FIR) from viewers.
    pub keyframe_requests: Counter,
    /// 1 while the stream has codecs WebRTC cannot carry (gauge).
    pub unsupported: Counter,
    /// 1 while the stream has audio, but none in Opus (gauge).
    pub audio_unavailable: Counter,
    /// 1 once the video was seen with B-frames (gauge).
    pub b_frames: Counter,
}

/// Why an offer was not answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhepError {
    /// No WebRTC server runs (no `webrtc` output in the config, or the port failed).
    NotRunning,
    /// The output cannot take viewers right now (starting, or the codecs do not fit).
    Unavailable(String),
    /// A limit is reached: `max_clients` of the output or the limits of `webrtc`.
    Full(&'static str),
    /// The offer is malformed or asks for nothing gammity can send.
    BadOffer(String),
    /// The offer asks for video, but not in the codec of the stream (which gammity does not
    /// transcode): an H.265 stream to a browser without H.265, for example.
    CodecNotOffered(String),
}

impl fmt::Display for WhepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => write!(f, "the WebRTC server is not running"),
            Self::Unavailable(why) => write!(f, "the stream cannot be played now: {why}"),
            Self::Full(what) => write!(f, "too many viewers ({what})"),
            Self::BadOffer(why) | Self::CodecNotOffered(why) => write!(f, "{why}"),
        }
    }
}

/// An SDP offer the play router admitted.
#[derive(Debug, Clone)]
pub struct WhepOffer {
    /// The SDP of the offer.
    pub sdp: String,
    /// The viewer's address (after `http.trusted_proxies`).
    pub remote: SocketAddr,
    /// `User-Agent`, capped.
    pub user_agent: Option<String>,
    /// The user of the access decision.
    pub user: Option<String>,
    /// The query of the WHEP address, already sanitized.
    pub query: Vec<(String, String)>,
}

/// The answer to an offer.
#[derive(Debug)]
pub struct WhepAnswer {
    /// The SDP of the answer.
    pub sdp: String,
    /// The session URL (`{path}/whep/{token}`).
    pub location: String,
    /// The session of the viewer, for `max_duration` and the re-checks of the access gate.
    pub session: Arc<Session>,
}

/// What a WHEP path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhepResource {
    /// The endpoint (`{path}/whep`, or `/whep/{stream}`).
    Endpoint,
    /// A session URL (`{path}/whep/{token}`).
    Session(String),
}

/// The output behind a WHEP path.
#[derive(Clone)]
pub struct WhepTarget {
    /// Stream of the output.
    pub stream: StreamId,
    /// Output id.
    pub output: OutputId,
    /// Base path of the output.
    pub base: String,
    ready: bool,
    attach: mpsc::Sender<AttachRequest>,
}

impl fmt::Debug for WhepTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WhepTarget")
            .field("stream", &self.stream)
            .field("output", &self.output)
            .field("base", &self.base)
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}

/// A registered output, for the API and the embeddable player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebRtcPlayInfo {
    /// The WHEP endpoint (`{path}/whep`).
    pub whep: String,
    /// Stream of the output.
    pub stream: String,
    /// Output id.
    pub output: String,
    /// Notes about the stream ([`NOTE_AUDIO_UNAVAILABLE`], [`NOTE_B_FRAMES`]).
    pub notes: Vec<&'static str>,
}

/// A viewer the router wants to attach to an output.
pub(crate) struct AttachRequest {
    pub(crate) remote: SocketAddr,
    pub(crate) user_agent: Option<String>,
    pub(crate) user: Option<String>,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) reply: oneshot::Sender<Result<Attached, WhepError>>,
}

/// What the output gives a viewer it took.
pub(crate) struct Attached {
    pub(crate) session: Arc<Session>,
    pub(crate) guard: SessionGuard,
    pub(crate) frames: mpsc::Receiver<Arc<Frame>>,
    /// The frames since the last IDR picture (empty: wait for the next one).
    pub(crate) gop: Vec<Arc<Frame>>,
    /// The stream has video (and audio waits for its first keyframe).
    pub(crate) has_video: bool,
    /// The codec of the video (known from the PMT).
    pub(crate) codec: Option<VideoCodec>,
    /// H.264: the `profile-level-id` of the video, when known.
    pub(crate) profile: Option<u32>,
    /// H.265: the `general_profile_idc` of the video, when known.
    pub(crate) hevc_profile: Option<u8>,
    pub(crate) stats: Arc<WebRtcOutputStats>,
}

#[derive(Debug, Default)]
struct Notes {
    audio_unavailable: AtomicBool,
    b_frames: AtomicBool,
}

impl Notes {
    fn list(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.audio_unavailable.load(Ordering::Relaxed) {
            out.push(NOTE_AUDIO_UNAVAILABLE);
        }
        if self.b_frames.load(Ordering::Relaxed) {
            out.push(NOTE_B_FRAMES);
        }
        out
    }
}

struct Entry {
    generation: u64,
    stream: StreamId,
    output: OutputId,
    ready: Arc<AtomicBool>,
    notes: Arc<Notes>,
    attach: mpsc::Sender<AttachRequest>,
}

#[derive(Default)]
struct Inner {
    paths: Mutex<HashMap<String, Entry>>,
    next: AtomicU64,
    server: Mutex<Option<WebRtcServer>>,
}

/// The base paths of the running `webrtc` outputs and the running server; see the module
/// docs. Cheap to clone; clones share the state.
#[derive(Clone, Default)]
pub struct WebRtcRegistry {
    inner: Arc<Inner>,
}

impl fmt::Debug for WebRtcRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebRtcRegistry").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WebRtcRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn register(
        &self,
        base: &str,
        stream: StreamId,
        output: OutputId,
        ready: Arc<AtomicBool>,
        notes: Arc<Notes>,
    ) -> (RegistrationGuard, mpsc::Receiver<AttachRequest>) {
        let (tx, rx) = mpsc::channel(ATTACH_QUEUE);
        let generation = self.inner.next.fetch_add(1, Ordering::Relaxed) + 1;
        lock(&self.inner.paths).insert(
            base.to_owned(),
            Entry {
                generation,
                stream,
                output,
                ready,
                notes,
                attach: tx,
            },
        );
        (
            RegistrationGuard {
                registry: self.clone(),
                base: base.to_owned(),
                generation,
            },
            rx,
        )
    }

    pub(crate) fn set_server(&self, server: Option<WebRtcServer>) {
        *lock(&self.inner.server) = server;
    }

    fn server(&self) -> Option<WebRtcServer> {
        lock(&self.inner.server).clone()
    }

    /// The STUN and TURN servers for a viewer with user `user`, as the running server hands
    /// them out (empty when no server runs or none are configured).
    #[must_use]
    pub fn ice_links(&self, user: Option<&str>) -> Vec<IceLink> {
        self.server().map(|s| s.ice_links(user)).unwrap_or_default()
    }

    /// Whether a WebRTC server runs.
    #[must_use]
    pub fn server_running(&self) -> bool {
        lock(&self.inner.server).is_some()
    }

    fn target(base: &str, e: &Entry) -> WhepTarget {
        WhepTarget {
            stream: e.stream.clone(),
            output: e.output.clone(),
            base: base.to_owned(),
            ready: e.ready.load(Ordering::Relaxed),
            attach: e.attach.clone(),
        }
    }

    /// The output and resource a request path names: `{path}/whep`, `{path}/whep/{token}`
    /// or the short form `/whep/{stream}` (the output of that stream with the lowest path).
    #[must_use]
    pub fn lookup(&self, path: &str) -> Option<(WhepTarget, WhepResource)> {
        let paths = lock(&self.inner.paths);
        if let Some(base) = path
            .strip_suffix(WHEP_SEGMENT)
            .and_then(|p| p.strip_suffix('/'))
            && let Some(e) = paths.get(base)
        {
            return Some((Self::target(base, e), WhepResource::Endpoint));
        }
        if let Some((front, token)) = path.rsplit_once('/')
            && let Some(base) = front
                .strip_suffix(WHEP_SEGMENT)
                .and_then(|p| p.strip_suffix('/'))
            && let Some(e) = paths.get(base)
            && valid_token(token)
        {
            return Some((
                Self::target(base, e),
                WhepResource::Session(token.to_owned()),
            ));
        }
        let stream = path.strip_prefix(WHEP_ALIAS_PREFIX)?;
        if stream.is_empty() || stream.contains('/') {
            return None;
        }
        paths
            .iter()
            .filter(|(_, e)| e.stream.as_str() == stream)
            .min_by(|a, b| a.0.cmp(b.0))
            .map(|(base, e)| (Self::target(base, e), WhepResource::Endpoint))
    }

    /// The WHEP endpoint of stream `stream` for the embeddable player, if it has a
    /// `webrtc` output and a server runs.
    #[must_use]
    pub fn endpoint_of(&self, stream: &str) -> Option<String> {
        if !self.server_running() {
            return None;
        }
        lock(&self.inner.paths)
            .iter()
            .filter(|(_, e)| e.stream.as_str() == stream)
            .map(|(base, _)| format!("{base}/{WHEP_SEGMENT}"))
            .min()
    }

    /// The registered outputs, sorted by path.
    #[must_use]
    pub fn list(&self) -> Vec<WebRtcPlayInfo> {
        let mut out: Vec<WebRtcPlayInfo> = lock(&self.inner.paths)
            .iter()
            .map(|(base, e)| WebRtcPlayInfo {
                whep: format!("{base}/{WHEP_SEGMENT}"),
                stream: e.stream.as_str().to_owned(),
                output: e.output.as_str().to_owned(),
                notes: e.notes.list(),
            })
            .collect();
        out.sort_by(|a, b| a.whep.cmp(&b.whep));
        out
    }

    /// Answers an admitted offer: takes a viewer slot of the server, attaches the viewer to
    /// the output (its session and `max_clients`) and starts its WebRTC session.
    pub async fn offer(
        &self,
        target: &WhepTarget,
        offer: WhepOffer,
    ) -> Result<WhepAnswer, WhepError> {
        sdp::check_offer(&offer.sdp).map_err(|e| WhepError::BadOffer(e.to_string()))?;
        let server = self.server().ok_or(WhepError::NotRunning)?;
        if !target.ready {
            return Err(WhepError::Unavailable(
                "its codecs cannot be sent over WebRTC".to_owned(),
            ));
        }
        let slot = server.admit(offer.remote.ip())?;
        let (reply, answer) = oneshot::channel();
        target
            .attach
            .send(AttachRequest {
                remote: offer.remote,
                user_agent: offer.user_agent.clone(),
                user: offer.user.clone(),
                query: offer.query.clone(),
                reply,
            })
            .await
            .map_err(|_| WhepError::Unavailable("the output stopped".to_owned()))?;
        let attached = answer
            .await
            .map_err(|_| WhepError::Unavailable("the output stopped".to_owned()))??;
        let session = Arc::clone(&attached.session);
        let (sdp, token) = server.start_session(&offer, attached, slot, &target.base)?;
        Ok(WhepAnswer {
            sdp,
            location: format!("{}/{WHEP_SEGMENT}/{token}", target.base),
            session,
        })
    }

    /// Ends the session `token` of the output at `base` (a WHEP `DELETE`). False when there
    /// is no such session.
    #[must_use]
    pub fn close(&self, base: &str, token: &str) -> bool {
        self.server().is_some_and(|s| s.close(base, token))
    }
}

/// A session token: 32 lowercase hex digits.
fn valid_token(token: &str) -> bool {
    token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Keeps a base path registered; dropping it removes the registration (unless a newer one
/// replaced it).
struct RegistrationGuard {
    registry: WebRtcRegistry,
    base: String,
    generation: u64,
}

impl Drop for RegistrationGuard {
    fn drop(&mut self) {
        let mut paths = lock(&self.registry.inner.paths);
        if paths
            .get(&self.base)
            .is_some_and(|e| e.generation == self.generation)
        {
            paths.remove(&self.base);
        }
    }
}

/// Creates `webrtc` outputs from a [`WebRtcOutput`] of stream `stream_id`.
#[derive(Debug, Clone)]
pub struct WebRtcOutputFactory {
    base: String,
    max_clients: Option<usize>,
    registry: WebRtcRegistry,
    sessions: SessionRegistry,
    stream: StreamId,
    output: OutputId,
    stats: Arc<WebRtcOutputStats>,
}

impl WebRtcOutputFactory {
    /// Validates the output configuration; viewers arrive through `registry` and are
    /// recorded in `sessions`.
    pub fn new(
        stream_id: &str,
        cfg: &WebRtcOutput,
        registry: WebRtcRegistry,
        sessions: SessionRegistry,
    ) -> Result<Self, OutputBuildError> {
        let base =
            crate::segmented::base_path(cfg.path.as_deref(), DEFAULT_PATH, stream_id, "WebRTC")?;
        Ok(Self {
            base,
            max_clients: cfg.max_clients.map(|n| n as usize),
            registry,
            sessions,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            stats: Arc::new(WebRtcOutputStats::default()),
        })
    }

    /// The base path (the WHEP endpoint is `{base}/whep`).
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Counters shared by every output this factory creates.
    #[must_use]
    pub fn stats(&self) -> Arc<WebRtcOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for WebRtcOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(WebRtcTask {
            factory: self.clone(),
        }))
    }
}

/// What the output task keeps of a viewer.
struct Handle {
    tx: mpsc::Sender<Arc<Frame>>,
    session: Arc<Session>,
}

/// The frames since the last IDR picture.
#[derive(Default)]
struct GopCache {
    frames: Vec<Arc<Frame>>,
    bytes: usize,
    /// The cache starts at an IDR picture.
    open: bool,
}

impl GopCache {
    fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
        self.open = false;
    }

    fn push(&mut self, frame: &Arc<Frame>, idr: bool) {
        // `idr`: the frame starts a GOP (see [`starts_gop`]).
        if frame.track == 0 && idr {
            self.clear();
            self.open = true;
        }
        if !self.open {
            return;
        }
        self.bytes += frame.data.len();
        self.frames.push(Arc::clone(frame));
        if self.frames.len() > MAX_GOP_FRAMES || self.bytes > MAX_GOP_BYTES {
            // A GOP this long is no fast start anyway; viewers wait for the next one.
            self.clear();
        }
    }
}

struct WebRtcTask {
    factory: WebRtcOutputFactory,
}

/// The per-run state of the output task.
struct Run {
    reader: MediaReader,
    viewers: Vec<Handle>,
    frames: Vec<Frame>,
    gop: GopCache,
    last: Option<Readiness>,
    /// The track id of the Opus audio sent (`1 + n`), if any.
    opus: Option<u8>,
    /// The codec of the video the viewers were given.
    codec: Option<VideoCodec>,
    last_video_pts: Option<i64>,
    notes: Arc<Notes>,
}

#[async_trait]
impl Output for WebRtcTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let ready = Arc::new(AtomicBool::new(true));
        let notes = Arc::new(Notes::default());
        let (_guard, mut incoming) = f.registry.register(
            &f.base,
            f.stream.clone(),
            f.output.clone(),
            Arc::clone(&ready),
            Arc::clone(&notes),
        );
        tracing::info!(stream = %f.stream, output = %f.output, "WHEP endpoint {}/whep registered", f.base);
        ctx.set_status(OutputStatus::Starting);
        let mut run = Run {
            reader: MediaReader::for_carrier(Carrier::WebRtc),
            viewers: Vec::new(),
            frames: Vec::new(),
            gop: GopCache::default(),
            last: None,
            opus: None,
            codec: None,
            last_video_pts: None,
            notes,
        };
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let stopped = loop {
            tokio::select! {
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        run.reader.push(chunk.data(), &mut run.frames);
                        self.on_readiness(&ctx, &ready, &mut run);
                        if run.reader.take_desc_change() {
                            self.on_desc(&mut run);
                        }
                        self.fan_out(&mut run);
                        settle(&mut run);
                    }
                    OutputEvent::Lagged(_) => {
                        // Frames went missing: what the cache holds may not decode.
                        run.gop.clear();
                    }
                    OutputEvent::Closed => break true,
                    OutputEvent::Cancelled => break false,
                },
                Some(request) = incoming.recv() => {
                    self.attach(request, &ctx, &ready, &mut run);
                }
                _ = tick.tick() => {
                    run.viewers.retain(|c| !c.tx.is_closed());
                    f.stats.connected.set(run.viewers.len() as u64);
                    settle(&mut run);
                }
            }
        };
        if stopped {
            for c in &run.viewers {
                c.session.close(REASON_STREAM_STOPPED);
            }
        }
        // Cancelled: the sessions are children of the output's token and end with it.
        Ok(())
    }
}

/// Frames are only made while somebody watches or the description is incomplete.
fn settle(run: &mut Run) {
    if run.viewers.is_empty() && run.reader.desc().complete() {
        run.reader.idle();
        run.gop.clear();
        run.last_video_pts = None;
    } else {
        run.reader.activate();
    }
}

/// Whether the length-prefixed access unit `data` holds an IDR slice.
pub(crate) fn has_idr(data: &[u8]) -> bool {
    crate::rtsp::media::nal_units(data).any(|nal| nal.first().is_some_and(|b| b & 0x1F == 5))
}

/// Whether the length-prefixed access unit `data` holds an H.265 IRAP picture (IDR, CRA or
/// BLA: NAL unit types 16 to 23).
pub(crate) fn has_irap(data: &[u8]) -> bool {
    crate::rtsp::media::nal_units(data).any(|nal| {
        nal.first()
            .is_some_and(|b| (16..=23).contains(&((b >> 1) & 0x3F)))
    })
}

/// Whether a video frame is a picture a decoder can start at: an IDR picture (H.264), an
/// IRAP picture (H.265), a key frame (AV1, which the reader recognised from its OBUs).
pub(crate) fn starts_gop(codec: Option<VideoCodec>, frame: &Frame) -> bool {
    if frame.track != 0 || !frame.key {
        return false;
    }
    match codec {
        Some(VideoCodec::H264) | None => has_idr(&frame.data),
        Some(VideoCodec::H265) => has_irap(&frame.data),
        Some(VideoCodec::Av1) => true,
    }
}

/// The `general_profile_idc` of an H.265 SPS NAL unit (header included): 1 Main, 2 Main 10.
pub(crate) fn hevc_profile_idc(sps: &[u8]) -> Option<u8> {
    // Two bytes of NAL unit header, then sps_video_parameter_set_id (4 bits),
    // sps_max_sub_layers_minus1 (3), sps_temporal_id_nesting_flag (1), then the
    // profile_tier_level: general_profile_space (2), general_tier_flag (1),
    // general_profile_idc (5).
    sps.get(3).map(|b| b & 0x1F)
}

impl WebRtcTask {
    fn on_readiness(&self, ctx: &OutputCtx, ready: &AtomicBool, run: &mut Run) {
        let f = &self.factory;
        let now = run.reader.readiness();
        if run.last.as_ref() == Some(now) {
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
                tracing::info!(stream = %f.stream, output = %f.output, "WebRTC play stopped: {reason}");
                for c in run.viewers.drain(..) {
                    c.session.close(REASON_STREAM_STOPPED);
                }
                run.gop.clear();
            }
            Readiness::Unknown => {
                ready.store(true, Ordering::Relaxed);
                f.stats.unsupported.set(0);
                ctx.set_status(OutputStatus::Starting);
            }
        }
        run.last = Some(now.clone());
    }

    /// The description changed: pick the audio track and update the notes.
    fn on_desc(&self, run: &mut Run) {
        let f = &self.factory;
        let desc = run.reader.desc();
        let opus = desc
            .audio
            .iter()
            .position(|a| a.as_ref().is_some_and(|a| a.codec == AudioCodec::Opus))
            .and_then(|n| u8::try_from(n + 1).ok());
        if opus != run.opus {
            run.opus = opus;
            run.gop.clear();
        }
        // Audio of the PMT that is not Opus: every track known, none in Opus.
        let described = desc.audio.iter().all(Option::is_some);
        let without = opus.is_none() && run.reader.has_any_audio() && described;
        if without != run.notes.audio_unavailable.swap(without, Ordering::Relaxed) {
            f.stats.audio_unavailable.set(u64::from(without));
            if without {
                tracing::warn!(stream = %f.stream, output = %f.output, "WebRTC viewers get no sound: the stream has no Opus audio track (add one with inline transcoding)");
            }
        }
        let codec = run.reader.video_codec();
        if codec != run.codec {
            if run.codec.is_some() && !run.viewers.is_empty() {
                // The viewers negotiated the old codec: they reconnect.
                tracing::info!(stream = %f.stream, output = %f.output, "the video codec changed to {}: WebRTC viewers reconnect", codec.map_or("none", VideoCodec::name));
                for c in run.viewers.drain(..) {
                    c.session.close(REASON_STREAM_STOPPED);
                }
            }
            run.codec = codec;
            run.gop.clear();
        }
    }

    /// Hands the frames to the viewers. Never waits: a viewer that cannot take a frame is
    /// closed.
    fn fan_out(&self, run: &mut Run) {
        let f = &self.factory;
        for frame in run.frames.drain(..) {
            let video = frame.track == 0;
            if !video && Some(frame.track) != run.opus {
                continue;
            }
            if video {
                if let Some(prev) = run.last_video_pts
                    && frame.pts < prev
                    && !run.notes.b_frames.swap(true, Ordering::Relaxed)
                {
                    f.stats.b_frames.set(1);
                    tracing::warn!(stream = %f.stream, output = %f.output, "the video has B-frames: browsers play them over WebRTC, but some stutter; a rendition without B-frames plays smoother");
                }
                run.last_video_pts = Some(frame.pts);
            }
            let idr = video && starts_gop(run.codec, &frame);
            let frame = Arc::new(frame);
            run.gop.push(&frame, idr);
            if run.viewers.is_empty() {
                continue;
            }
            f.stats.frames.inc();
            run.viewers.retain(|c| match c.tx.try_send(Arc::clone(&frame)) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    c.session.lag_events.inc();
                    c.session.close(REASON_SLOW_CONSUMER);
                    f.stats.slow_disconnects.inc();
                    tracing::warn!(stream = %f.stream, output = %f.output, session = %c.session.id(), "WebRTC viewer too slow (queue full), disconnecting");
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
        }
        f.stats.connected.set(run.viewers.len() as u64);
    }

    /// Takes a viewer the router admitted: opens its session and starts feeding it.
    fn attach(&self, request: AttachRequest, ctx: &OutputCtx, ready: &AtomicBool, run: &mut Run) {
        let f = &self.factory;
        let remote = request.remote;
        if !ready.load(Ordering::Relaxed) {
            let _ = request.reply.send(Err(WhepError::Unavailable(
                "its codecs cannot be sent over WebRTC".to_owned(),
            )));
            return;
        }
        let opened = f.sessions.open(
            NewSession {
                stream: f.stream.clone(),
                output: f.output.clone(),
                remote: Some(remote),
                user_agent: request.user_agent,
                protocol: SessionProtocol::WebRtc,
                peer_info: Some("webrtc/udp".to_owned()),
                user: request.user,
                query: request.query,
                parent_cancel: ctx.cancel.clone(),
            },
            f.max_clients,
        );
        let guard = match opened {
            Ok(guard) => guard,
            Err(e) => {
                tracing::warn!(stream = %f.stream, output = %f.output, "WebRTC viewer {remote} refused: {e}");
                let _ = request.reply.send(Err(WhepError::Full("max_clients")));
                return;
            }
        };
        let session = Arc::clone(guard.session());
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        let desc = run.reader.desc();
        let codec = run.reader.video_codec();
        let sps = desc.video.as_ref().and_then(|v| v.sps.first());
        let profile = sps
            .filter(|_| codec == Some(VideoCodec::H264))
            .and_then(|sps| sdp::sps_profile_level_id(sps));
        let hevc_profile = sps
            .filter(|_| codec == Some(VideoCodec::H265))
            .and_then(|sps| hevc_profile_idc(sps));
        let attached = Attached {
            session: Arc::clone(&session),
            guard,
            frames: rx,
            gop: run.gop.frames.clone(),
            has_video: desc.has_video,
            codec,
            profile,
            hevc_profile,
            stats: Arc::clone(&f.stats),
        };
        if request.reply.send(Ok(attached)).is_err() {
            // The request went away while waiting; dropping the answer closed the session.
            return;
        }
        run.viewers.push(Handle { tx, session });
        run.reader.activate();
        f.stats.viewers.inc();
        f.stats.connected.set(run.viewers.len() as u64);
        tracing::info!(stream = %f.stream, output = %f.output, "WebRTC viewer {remote} attached");
    }
}

#[cfg(test)]
mod tests;
